<script lang="ts">
	import { createMutation, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import FieldError from '#lib/components/field-error.svelte';
	import { showBulkBody, showEditHasChanges, type BulkShowEdit } from '#lib/bulk-edit.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import { Checkbox } from '#lib/components/ui/checkbox/index.js';
	import * as Dialog from '#lib/components/ui/dialog/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import * as Select from '#lib/components/ui/select/index.js';
	import { monitorNewItemsNames, seriesTypeNames } from '#lib/shows.js';
	import { applyError, problemError } from '#lib/problem-errors.js';

	type Tag = { id: number; label: string };
	type Choice = { id: number; name: string };

	let {
		open = $bindable(false),
		ids,
		tags,
		profiles,
		seasonNumbers,
		onsaved
	}: {
		open: boolean;
		ids: readonly number[];
		tags: readonly Tag[];
		/** Show quality profiles to offer as the new primary profile. */
		profiles: readonly Choice[];
		/** Season numbers present on at least one selected show, without specials. */
		seasonNumbers: readonly number[];
		onsaved?: () => void;
	} = $props();

	let monitoredChoice = $state('');
	let monitorNewItems = $state('');
	let seriesType = $state('');
	let profileId = $state('');
	let addTagIds = $state<number[]>([]);
	let removeTagIds = $state<number[]>([]);
	let seasonChoices = $state<Record<number, string>>({});
	let failure = $state('');
	let fieldErrors = $state<Record<string, string>>({});

	// Start from no changes each time the dialog opens.
	$effect(() => {
		if (!open) return;
		monitoredChoice = '';
		monitorNewItems = '';
		seriesType = '';
		profileId = '';
		addTagIds = [];
		removeTagIds = [];
		seasonChoices = Object.fromEntries(seasonNumbers.map((number) => [number, '']));
		failure = '';
		fieldErrors = {};
	});

	const edit = $derived<BulkShowEdit>({
		...(monitoredChoice === '' ? {} : { monitored: monitoredChoice === 'true' }),
		...(monitorNewItems === '' ? {} : { monitorNewItems }),
		...(seriesType === '' ? {} : { seriesType }),
		...(profileId === '' ? {} : { qualityProfileId: Number(profileId) }),
		addTags: addTagIds,
		removeTags: removeTagIds,
		seasons: Object.entries(seasonChoices)
			.filter(([, choice]) => choice !== '')
			.map(([number, choice]) => ({
				seasonNumber: Number(number),
				monitored: choice === 'true'
			}))
			.sort((a, b) => a.seasonNumber - b.seasonNumber)
	});
	const hasChanges = $derived(showEditHasChanges(edit));

	const queryClient = useQueryClient();
	const save = createMutation(() => ({
		mutationFn: async () => {
			const { error } = await api.POST('/api/v1/shows/bulk-edit', {
				body: showBulkBody(ids, edit)
			});
			if (error) throw problemError(error);
		},
		onSuccess: async () => {
			await queryClient.invalidateQueries({ queryKey: ['shows'] });
			onsaved?.();
			open = false;
		},
		onError: (error) => {
			const applied = applyError(error, {
				fields: [
					'monitored',
					'monitorNewItems',
					'seriesType',
					'qualityProfileId',
					'seasons',
					'addTags',
					'removeTags'
				]
			});
			fieldErrors = applied.fields;
			failure = applied.formError;
		}
	}));

	function toggle(list: number[], id: number, on: boolean): number[] {
		return on ? [...list, id] : list.filter((tag) => tag !== id);
	}

	function monitoredLabel(choice: string): string {
		if (choice === '') return 'Leave unchanged';
		return choice === 'true' ? 'Monitored' : 'Not monitored';
	}
</script>

<Dialog.Root bind:open>
	<Dialog.Content class="max-h-[90svh] overflow-y-auto sm:max-w-md">
		<Dialog.Header>
			<Dialog.Title>Edit {ids.length} shows</Dialog.Title>
			<Dialog.Description>
				The same change applies to every selected show, or to none of them. Folders
				and root folders do not change.
			</Dialog.Description>
		</Dialog.Header>
		<form
			class="grid gap-4"
			onsubmit={(event) => {
				event.preventDefault();
				save.mutate();
			}}
		>
			<div class="grid gap-2">
				<Label for="bulk-show-monitored">Monitored</Label>
				<Select.Root type="single" bind:value={monitoredChoice}>
					<Select.Trigger id="bulk-show-monitored" class="w-full">
						{monitoredLabel(monitoredChoice)}
					</Select.Trigger>
					<Select.Content>
						<Select.Item value="" label="Leave unchanged" />
						<Select.Item value="true" label="Monitored" />
						<Select.Item value="false" label="Not monitored" />
					</Select.Content>
				</Select.Root>
				<FieldError message={fieldErrors.monitored} />
			</div>
			<div class="grid gap-2">
				<Label for="bulk-show-new-items">Monitor new items</Label>
				<Select.Root type="single" bind:value={monitorNewItems}>
					<Select.Trigger id="bulk-show-new-items" class="w-full">
						{monitorNewItems === ''
							? 'Leave unchanged'
							: (monitorNewItemsNames[monitorNewItems] ?? monitorNewItems)}
					</Select.Trigger>
					<Select.Content>
						<Select.Item value="" label="Leave unchanged" />
						{#each Object.entries(monitorNewItemsNames) as [value, label] (value)}
							<Select.Item {value} {label} />
						{/each}
					</Select.Content>
				</Select.Root>
				<FieldError message={fieldErrors.monitorNewItems} />
			</div>
			<div class="grid gap-2">
				<Label for="bulk-show-series-type">Series type</Label>
				<Select.Root type="single" bind:value={seriesType}>
					<Select.Trigger id="bulk-show-series-type" class="w-full">
						{seriesType === ''
							? 'Leave unchanged'
							: (seriesTypeNames[seriesType] ?? seriesType)}
					</Select.Trigger>
					<Select.Content>
						<Select.Group>
							<Select.Item value="" label="Leave unchanged" />
							{#each Object.entries(seriesTypeNames) as [value, label] (value)}
								<Select.Item {value} {label} />
							{/each}
						</Select.Group>
					</Select.Content>
				</Select.Root>
				<FieldError message={fieldErrors.seriesType} />
			</div>
			{#if profiles.length > 0}
				<div class="grid gap-2">
					<Label for="bulk-show-profile">Primary quality profile</Label>
					<Select.Root type="single" bind:value={profileId}>
						<Select.Trigger id="bulk-show-profile" class="w-full">
							{profileId === ''
								? 'Leave unchanged'
								: (profiles.find((choice) => choice.id === Number(profileId))?.name ??
									'Leave unchanged')}
						</Select.Trigger>
						<Select.Content>
							<Select.Item value="" label="Leave unchanged" />
							{#each profiles as choice (choice.id)}
								<Select.Item value={String(choice.id)} label={choice.name} />
							{/each}
						</Select.Content>
					</Select.Root>
					<FieldError message={fieldErrors.qualityProfileId} />
					<p class="text-xs text-muted-foreground">
						A profile a show does not have yet is attached and made primary.
					</p>
				</div>
			{/if}
			{#if seasonNumbers.length > 0}
				<fieldset class="grid gap-2">
					<legend class="mb-1 text-sm font-medium">Seasons</legend>
					<p class="text-xs text-muted-foreground">
						Applies to each show that has the season, with its episodes.
					</p>
					{#each seasonNumbers as number (number)}
						<div class="flex items-center justify-between gap-4">
							<Label for="bulk-season-{number}">Season {number}</Label>
							<Select.Root
								type="single"
								value={seasonChoices[number] ?? ''}
								onValueChange={(value) => (seasonChoices[number] = value)}
							>
								<Select.Trigger id="bulk-season-{number}" class="w-44">
									{monitoredLabel(seasonChoices[number] ?? '')}
								</Select.Trigger>
								<Select.Content>
									<Select.Item value="" label="Leave unchanged" />
									<Select.Item value="true" label="Monitored" />
									<Select.Item value="false" label="Not monitored" />
								</Select.Content>
							</Select.Root>
						</div>
					{/each}
					<FieldError message={fieldErrors.seasons} />
				</fieldset>
			{/if}
			{#if tags.length > 0}
				<fieldset class="grid gap-2">
					<legend class="mb-1 text-sm font-medium">Add tags</legend>
					{#each tags as tag (tag.id)}
						<Label class="gap-2 font-normal">
							<Checkbox
								checked={addTagIds.includes(tag.id)}
								onCheckedChange={(on) => (addTagIds = toggle(addTagIds, tag.id, on === true))}
							/>
							{tag.label}
						</Label>
					{/each}
					<FieldError message={fieldErrors.addTags} />
				</fieldset>
				<fieldset class="grid gap-2">
					<legend class="mb-1 text-sm font-medium">Remove tags</legend>
					{#each tags as tag (tag.id)}
						<Label class="gap-2 font-normal">
							<Checkbox
								checked={removeTagIds.includes(tag.id)}
								onCheckedChange={(on) =>
									(removeTagIds = toggle(removeTagIds, tag.id, on === true))}
							/>
							{tag.label}
						</Label>
					{/each}
					<FieldError message={fieldErrors.removeTags} />
				</fieldset>
			{/if}
			{#if failure}
				<p role="alert" class="text-sm text-destructive">{failure}</p>
			{/if}
			<Dialog.Footer>
				<Button type="button" variant="outline" onclick={() => (open = false)}>Cancel</Button>
				<Button type="submit" disabled={save.isPending || !hasChanges}>
					Apply to {ids.length} {ids.length === 1 ? 'show' : 'shows'}
				</Button>
			</Dialog.Footer>
		</form>
	</Dialog.Content>
</Dialog.Root>
