<script lang="ts">
	import { createMutation, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import { loadChoices, pickId, saveChoices } from '#lib/add.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import * as Dialog from '#lib/components/ui/dialog/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import * as Select from '#lib/components/ui/select/index.js';
	import { Switch } from '#lib/components/ui/switch/index.js';
	import {
		monitorNewItemsNames,
		monitorOptionNames,
		showLookupYear,
		type Show,
		type ShowLookup
	} from '#lib/shows.js';

	type RootFolder = { id: number; path: string; accessible: boolean };

	let {
		open = $bindable(false),
		result,
		rootFolders,
		onadded
	}: {
		open: boolean;
		result: ShowLookup;
		rootFolders: readonly RootFolder[];
		onadded: (show: Show) => void;
	} = $props();

	let rootFolderId = $state<number | null>(null);
	let monitored = $state(true);
	let monitorOption = $state('all');
	let monitorNewItems = $state('all');
	let failure = $state('');

	// Start from the remembered folder each time the dialog opens.
	$effect(() => {
		if (!open) return;
		rootFolderId = pickId(
			loadChoices().rootFolderId,
			rootFolders.map((folder) => folder.id)
		);
		monitored = true;
		monitorOption = 'all';
		monitorNewItems = 'all';
		failure = '';
	});

	const queryClient = useQueryClient();
	const add = createMutation(() => ({
		mutationFn: async () => {
			if (rootFolderId === null) {
				throw new Error('Choose a root folder.');
			}
			const { data, error } = await api.POST('/api/v1/shows', {
				body: {
					tmdbId: result.tmdbId,
					rootFolderId,
					monitored,
					monitorOption,
					monitorNewItems
				}
			});
			if (!data) throw new Error(error?.detail ?? error?.title ?? 'The show could not be added.');
			return data;
		},
		onSuccess: async (show) => {
			// Keep the remembered quality profile for movie adds.
			saveChoices({ rootFolderId, qualityProfileId: loadChoices().qualityProfileId });
			await queryClient.invalidateQueries({ queryKey: ['shows'] });
			open = false;
			onadded(show);
		},
		onError: (error) => (failure = error.message)
	}));

	const year = $derived(showLookupYear(result));
</script>

<Dialog.Root bind:open>
	<Dialog.Content class="max-h-[90svh] overflow-y-auto sm:max-w-md">
		<Dialog.Header>
			<Dialog.Title>Add {result.title}{year ? ` (${year})` : ''}</Dialog.Title>
			<Dialog.Description>Choose where the show lives and which episodes to monitor.</Dialog.Description>
		</Dialog.Header>
		<form
			class="grid gap-4"
			onsubmit={(event) => {
				event.preventDefault();
				add.mutate();
			}}
		>
			<div class="grid gap-2">
				<Label for="add-show-root-folder">Root folder</Label>
				<Select.Root
					type="single"
					value={rootFolderId === null ? '' : String(rootFolderId)}
					onValueChange={(value) => (rootFolderId = Number(value))}
				>
					<Select.Trigger id="add-show-root-folder" class="w-full">
						{rootFolders.find((folder) => folder.id === rootFolderId)?.path ?? 'Choose a folder'}
					</Select.Trigger>
					<Select.Content>
						{#each rootFolders as folder (folder.id)}
							<Select.Item
								value={String(folder.id)}
								label={folder.accessible ? folder.path : `${folder.path} (not accessible)`}
							/>
						{/each}
					</Select.Content>
				</Select.Root>
			</div>
			<div class="flex items-center justify-between gap-4">
				<Label for="add-show-monitored">Monitored</Label>
				<Switch id="add-show-monitored" bind:checked={monitored} />
			</div>
			<div class="grid gap-2">
				<Label for="add-show-monitor-option">Episodes</Label>
				<Select.Root type="single" bind:value={monitorOption}>
					<Select.Trigger id="add-show-monitor-option" class="w-full">
						{monitorOptionNames[monitorOption] ?? monitorOption}
					</Select.Trigger>
					<Select.Content>
						{#each Object.entries(monitorOptionNames) as [value, label] (value)}
							<Select.Item {value} {label} />
						{/each}
					</Select.Content>
				</Select.Root>
			</div>
			<div class="grid gap-2">
				<Label for="add-show-monitor-new-items">New items</Label>
				<Select.Root type="single" bind:value={monitorNewItems}>
					<Select.Trigger id="add-show-monitor-new-items" class="w-full">
						{monitorNewItemsNames[monitorNewItems] ?? monitorNewItems}
					</Select.Trigger>
					<Select.Content>
						{#each Object.entries(monitorNewItemsNames) as [value, label] (value)}
							<Select.Item {value} {label} />
						{/each}
					</Select.Content>
				</Select.Root>
			</div>
			{#if failure}
				<p role="alert" class="text-sm text-destructive">{failure}</p>
			{/if}
			<Dialog.Footer>
				<Button type="button" variant="outline" onclick={() => (open = false)}>Cancel</Button>
				<Button type="submit" disabled={add.isPending || rootFolderId === null}>
					Add show
				</Button>
			</Dialog.Footer>
		</form>
	</Dialog.Content>
</Dialog.Root>
