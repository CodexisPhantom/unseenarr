<script lang="ts">
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import FieldError from '#lib/components/field-error.svelte';
	import { effectiveSearchOnAdd, loadChoices, pickId, saveChoices } from '#lib/add.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import { Checkbox } from '#lib/components/ui/checkbox/index.js';
	import * as Dialog from '#lib/components/ui/dialog/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import * as Select from '#lib/components/ui/select/index.js';
	import { Switch } from '#lib/components/ui/switch/index.js';
	import {
		monitorNewItemsNames,
		monitorOptionNames,
		seriesTypeNames,
		showLookupYear,
		type Show,
		type ShowLookup
	} from '#lib/shows.js';
	import { session } from '#lib/session.svelte.js';
	import { applyError, problemError } from '#lib/problem-errors.js';

	type RootFolder = { id: number; path: string; libraryId: number; accessible: boolean };
	type Profile = { id: number; name: string };
	type Tag = { id: number; label: string };

	let {
		open = $bindable(false),
		result,
		rootFolders,
		profiles = [],
		tags = [],
		onadded
	}: {
		open: boolean;
		result: ShowLookup;
		rootFolders: readonly RootFolder[];
		profiles?: readonly Profile[];
		tags?: readonly Tag[];
		onadded: (show: Show) => void;
	} = $props();

	let rootFolderId = $state<number | null>(null);
	let profileId = $state<number | null>(null);
	let tagIds = $state<number[]>([]);
	let monitored = $state(true);
	let searchOnAdd = $state(false);
	let seasonFolder = $state(true);
	let seriesTypeChoice = $state<string | null>(null);
	let monitorOption = $state('all');
	let monitorNewItems = $state('all');
	let failure = $state('');
	let fieldErrors = $state<Record<string, string>>({});

	// Start from the remembered folder each time the dialog opens.
	$effect(() => {
		if (!open) return;
		rootFolderId = pickId(
			loadChoices().rootFolderId,
			rootFolders.map((folder) => folder.id)
		);
		profileId = pickId(
			null,
			profiles.map((profile) => profile.id)
		);
		tagIds = [];
		monitored = true;
		searchOnAdd = false;
		seasonFolder = true;
		seriesTypeChoice = null;
		monitorOption = 'all';
		monitorNewItems = 'all';
		failure = '';
		fieldErrors = {};
	});

	// A `tmdb:` lookup already carries the details used for series type
	// detection. Other lookups only carry a summary, so fetch the details.
	const fromTmdbLookup = $derived(result.status !== null && result.status !== undefined);
	const details = createQuery(() => ({
		queryKey: ['show-details', result.tmdbId],
		enabled: open && !fromTmdbLookup,
		retry: false,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/shows/lookup', {
				params: { query: { term: `tmdb:${result.tmdbId}` } }
			});
			if (!data)
				throw new Error(error?.detail ?? error?.title ?? 'The show details could not be loaded.');
			return data[0] ?? null;
		}
	}));
	const knownDetails = $derived(fromTmdbLookup ? result : (details.data ?? null));
	const seriesType = $derived(
		seriesTypeChoice ?? knownDetails?.proposedSeriesType ?? 'standard'
	);

	// Searching at once needs `search:run` in the selected folder's library;
	// without it the switch is hidden and nothing is sent.
	const selectedRootFolder = $derived(rootFolders.find((folder) => folder.id === rootFolderId));
	const canSearch = $derived(
		selectedRootFolder !== undefined &&
			session.canInLibrary('search:run', selectedRootFolder.libraryId)
	);

	const queryClient = useQueryClient();
	const add = createMutation(() => ({
		mutationFn: async () => {
			if (rootFolderId === null) {
				throw new Error('Choose a root folder.');
			}
			const seriesTypeForBody = seriesTypeChoice ?? knownDetails?.proposedSeriesType ?? null;
			const { data, error } = await api.POST('/api/v1/shows', {
				body: {
					tmdbId: result.tmdbId,
					rootFolderId,
					qualityProfileIds: profileId === null ? [] : [profileId],
					tags: tagIds,
					monitored,
					searchOnAdd: effectiveSearchOnAdd(monitored, searchOnAdd, canSearch),
					seasonFolder,
					monitorOption,
					monitorNewItems,
					...(seriesTypeForBody === null ? {} : { seriesType: seriesTypeForBody })
				}
			});
			if (!data) throw problemError(error, 'The show could not be added.');
			return data;
		},
		onSuccess: async (show) => {
			// Keep the remembered quality profile for movie adds.
			saveChoices({ rootFolderId, qualityProfileId: loadChoices().qualityProfileId });
			await queryClient.invalidateQueries({ queryKey: ['shows'] });
			open = false;
			onadded(show);
		},
		onError: (error) => {
			const applied = applyError(error, {
				fields: ['rootFolderId', 'monitorOption', 'monitorNewItems', 'seriesType', 'tags'],
				aliases: { qualityProfileIds: 'profileId' }
			});
			fieldErrors = applied.fields;
			failure = applied.formError;
		}
	}));

	function toggleTag(id: number, on: boolean) {
		tagIds = on ? [...tagIds, id] : tagIds.filter((tag) => tag !== id);
	}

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
				<FieldError message={fieldErrors.rootFolderId} />
			</div>
			{#if profiles.length > 0}
				<div class="grid gap-2">
					<Label for="add-show-profile">Quality profile</Label>
					<Select.Root
						type="single"
						value={profileId === null ? '' : String(profileId)}
						onValueChange={(value) => (profileId = Number(value))}
					>
						<Select.Trigger id="add-show-profile" class="w-full">
							{profiles.find((profile) => profile.id === profileId)?.name ?? 'Choose a profile'}
						</Select.Trigger>
						<Select.Content>
							{#each profiles as profile (profile.id)}
								<Select.Item value={String(profile.id)} label={profile.name} />
							{/each}
						</Select.Content>
					</Select.Root>
					<FieldError message={fieldErrors.profileId} />
				</div>
			{/if}
			{#if tags.length > 0}
				<fieldset class="grid gap-2">
					<legend class="mb-1 text-sm font-medium">Tags</legend>
					{#each tags as tag (tag.id)}
						<Label class="gap-2 font-normal">
							<Checkbox
								checked={tagIds.includes(tag.id)}
								onCheckedChange={(on) => toggleTag(tag.id, on === true)}
							/>
							{tag.label}
						</Label>
					{/each}
					<FieldError message={fieldErrors.tags} />
				</fieldset>
			{/if}
			<div class="flex items-center justify-between gap-4">
				<Label for="add-show-monitored">Monitored</Label>
				<Switch
					id="add-show-monitored"
					bind:checked={monitored}
					onCheckedChange={(on) => {
						if (on !== true) searchOnAdd = false;
					}}
				/>
			</div>
			{#if canSearch}
				<div class="flex items-center justify-between gap-4">
					<Label for="add-show-search-on-add">Search when added</Label>
					<Switch
						id="add-show-search-on-add"
						checked={monitored && searchOnAdd}
						onCheckedChange={(on) => (searchOnAdd = monitored && on === true)}
						disabled={!monitored}
						aria-describedby={!monitored ? 'add-show-search-on-add-hint' : undefined}
					/>
				</div>
				{#if !monitored}
					<p id="add-show-search-on-add-hint" class="text-sm text-muted-foreground">
						Search on add needs a monitored show.
					</p>
				{/if}
			{/if}
			<div class="flex items-center justify-between gap-4">
				<Label for="add-show-season-folder">Season folders</Label>
				<Switch id="add-show-season-folder" bind:checked={seasonFolder} />
			</div>
			<div class="grid gap-2">
				<Label for="add-show-series-type">Series type</Label>
				<Select.Root
					type="single"
					value={seriesType}
					onValueChange={(value) => (seriesTypeChoice = value)}
				>
					<Select.Trigger id="add-show-series-type" class="w-full">
						{seriesTypeNames[seriesType] ?? seriesType}
					</Select.Trigger>
					<Select.Content>
						<Select.Group>
							{#each Object.entries(seriesTypeNames) as [value, label] (value)}
								<Select.Item {value} {label} />
							{/each}
						</Select.Group>
					</Select.Content>
				</Select.Root>
				<FieldError message={fieldErrors.seriesType} />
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
				<FieldError message={fieldErrors.monitorOption} />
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
				<FieldError message={fieldErrors.monitorNewItems} />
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
