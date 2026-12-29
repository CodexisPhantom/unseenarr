<script lang="ts">
	import { resolve } from '$app/paths';
	import { createQuery } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import { distinctSeasonNumbers, toggleId } from '#lib/bulk-edit.js';
	import { bulkDeleteSummary, type BulkDeleteResult } from '#lib/bulk-delete.js';
	import BulkDeleteDialog from '#lib/components/bulk-delete-dialog.svelte';
	import LibrarySwitch from '#lib/components/library-switch.svelte';
	import NoAccess from '#lib/components/no-access.svelte';
	import ShowBulkEditDialog from '#lib/components/show-bulk-edit-dialog.svelte';
	import ShowMonitoredSwitch from '#lib/components/show-monitored-switch.svelte';
	import { Button } from '#lib/components/ui/button/index.js';
	import { Checkbox } from '#lib/components/ui/checkbox/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import * as Select from '#lib/components/ui/select/index.js';
	import { posterUrl, type MonitoredFilter, type SortDirection, type SortKey } from '#lib/library.js';
	import { session } from '#lib/session.svelte.js';
	import { noShowFilters, visibleShows, type ShowFilters } from '#lib/shows.js';

	/** Cards added each time the end of the list scrolls into view. */
	const CHUNK = 60;

	const read = $derived(session.can('library:read'));

	const shows = createQuery(() => ({
		queryKey: ['shows'],
		enabled: read,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/shows');
			if (!data) throw new Error(error?.detail ?? 'The shows could not be loaded.');
			return data;
		}
	}));
	const canEdit = $derived(session.can('library:edit'));
	const tags = createQuery(() => ({
		queryKey: ['tags'],
		enabled: read && canEdit,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/tags');
			if (!data) throw new Error(error?.detail ?? 'The tags could not be loaded.');
			return data;
		}
	}));
	const profiles = createQuery(() => ({
		queryKey: ['quality-profiles'],
		enabled: read && canEdit && session.can('profiles:read'),
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/quality-profiles');
			if (!data) throw new Error(error?.detail ?? 'The profiles could not be loaded.');
			return data;
		}
	}));

	let filters = $state<ShowFilters>({ ...noShowFilters });
	let sort = $state<SortKey>('title');
	let direction = $state<SortDirection>('asc');
	let failure = $state('');
	let shown = $state(CHUNK);
	let end = $state<HTMLElement | null>(null);
	let selecting = $state(false);
	let selected = $state<number[]>([]);
	let bulkOpen = $state(false);
	let deleteOpen = $state(false);
	let deleteStatus = $state('');

	const rows = $derived(visibleShows(shows.data ?? [], filters, sort, direction));
	const page = $derived(rows.slice(0, shown));
	const canDelete = $derived(session.can('library:delete'));
	const canSelect = $derived(canEdit || canDelete);
	const showProfiles = $derived(
		(profiles.data ?? [])
			.filter((profile) => profile.mediaKind === 'show')
			.map((profile) => ({ id: profile.id, name: profile.name }))
	);
	const seasonNumbers = $derived(
		distinctSeasonNumbers((shows.data ?? []).filter((show) => selected.includes(show.id)))
	);
	const allFilteredSelected = $derived(
		rows.length > 0 && rows.every((show) => selected.includes(show.id))
	);

	function setSelecting(next: boolean) {
		selecting = next;
		if (!next) selected = [];
	}

	function setAllFiltered(checked: boolean) {
		selected = checked ? rows.map((show) => show.id) : [];
	}

	function onDeleted(result: BulkDeleteResult) {
		deleteStatus = bulkDeleteSummary('show', result);
		if (result.refused.length > 0) {
			selected = result.refused.map((item) => item.id);
		} else {
			selected = [];
			selecting = false;
		}
	}

	// A new filter or sort starts at the top again.
	$effect(() => {
		void [filters.text, filters.monitored, sort, direction];
		shown = CHUNK;
	});

	// Show more when the end marker comes near the viewport.
	$effect(() => {
		if (!end) return;
		const watcher = new IntersectionObserver(
			(entries) => {
				if (entries.some((entry) => entry.isIntersecting)) shown += CHUNK;
			},
			{ rootMargin: '600px' }
		);
		watcher.observe(end);
		return () => watcher.disconnect();
	});

	const sortNames: Record<SortKey, string> = { title: 'Title', year: 'Year', added: 'Date added' };
	const monitoredNames: Record<MonitoredFilter, string> = {
		all: 'Any state',
		monitored: 'Monitored',
		unmonitored: 'Not monitored'
	};

	function seasonCount(show: { seasons: { seasonNumber: number }[] }): number {
		return show.seasons.filter((season) => season.seasonNumber > 0).length;
	}
</script>

<svelte:head>
	<title>TV shows · Unseenarr</title>
</svelte:head>

{#if !read}
	<NoAccess anyOf={['library:read']} />
{:else}
	<div class="flex flex-wrap items-center justify-between gap-2">
		<h1 class="text-2xl font-semibold">
			TV shows
			{#if shows.data}
				<span class="text-base font-normal text-muted-foreground">
					{rows.length === shows.data.length
						? `${rows.length} shows`
						: `${rows.length} of ${shows.data.length} shows`}
				</span>
			{/if}
		</h1>
		<div class="flex flex-wrap items-center gap-2">
			<LibrarySwitch current="shows" />
			{#if canSelect}
				<Button
					size="sm"
					variant={selecting ? 'default' : 'outline'}
					aria-pressed={selecting}
					onclick={() => setSelecting(!selecting)}
				>
					Bulk edit
				</Button>
			{/if}
			{#if session.can('library:add')}
				<Button size="sm" href={`${resolve('add')}?type=show`}>Add a show</Button>
			{/if}
		</div>
	</div>

	<div class="mt-4 flex flex-wrap items-center gap-2">
		<Input
			class="w-full sm:w-64"
			type="search"
			placeholder="Filter by title or year"
			aria-label="Filter by title or year"
			bind:value={filters.text}
		/>
		<Select.Root type="single" bind:value={filters.monitored}>
			<Select.Trigger class="w-40" aria-label="Monitored state">
				{monitoredNames[filters.monitored]}
			</Select.Trigger>
			<Select.Content>
				{#each Object.entries(monitoredNames) as [value, label] (value)}
					<Select.Item {value} {label} />
				{/each}
			</Select.Content>
		</Select.Root>
		<Select.Root type="single" bind:value={sort}>
			<Select.Trigger class="w-36" aria-label="Sort by">{sortNames[sort]}</Select.Trigger>
			<Select.Content>
				{#each Object.entries(sortNames) as [value, label] (value)}
					<Select.Item {value} {label} />
				{/each}
			</Select.Content>
		</Select.Root>
		<Button
			variant="outline"
			size="sm"
			aria-label={direction === 'asc' ? 'Ascending' : 'Descending'}
			onclick={() => (direction = direction === 'asc' ? 'desc' : 'asc')}
		>
			{direction === 'asc' ? 'A → Z' : 'Z → A'}
		</Button>
	</div>

	{#if selecting}
		<div class="mt-4 flex flex-wrap items-center gap-2">
			<Label class="gap-2 font-normal">
				<Checkbox
					checked={allFilteredSelected}
					onCheckedChange={(on) => setAllFiltered(on === true)}
				/>
				Select all filtered
			</Label>
			<span class="text-sm text-muted-foreground">{selected.length} selected</span>
			{#if canEdit}
				<Button size="sm" disabled={selected.length === 0} onclick={() => (bulkOpen = true)}>
					Edit selected
				</Button>
			{/if}
			{#if canDelete}
				<Button
					size="sm"
					variant="destructive"
					disabled={selected.length === 0}
					onclick={() => {
						deleteStatus = '';
						deleteOpen = true;
					}}
				>
					Delete selected
				</Button>
			{/if}
			<Button size="sm" variant="outline" onclick={() => setSelecting(false)}>Done</Button>
		</div>
	{/if}

	{#if failure}
		<p role="alert" class="mt-4 text-sm text-destructive">{failure}</p>
	{/if}
	{#if deleteStatus}
		<p role="status" class="mt-2 text-sm text-muted-foreground">{deleteStatus}</p>
	{/if}

	{#if shows.isPending}
		<p class="mt-4 text-muted-foreground">Loading…</p>
	{:else if shows.isError}
		<p class="mt-4 text-destructive">{shows.error.message}</p>
	{:else if shows.data.length === 0}
		<p class="mt-4 text-muted-foreground">
			No shows yet.
			{#if session.can('library:add')}
				<Button variant="link" size="sm" class="h-auto p-0 align-baseline text-sm" href={`${resolve('add')}?type=show`}>
					Add a show
				</Button>.
			{/if}
		</p>
	{:else if rows.length === 0}
		<p class="mt-4 text-muted-foreground">No show matches the filters.</p>
	{:else}
		<ul class="mt-4 grid grid-cols-2 gap-4 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5 xl:grid-cols-6">
			{#each page as show (show.id)}
				{@const poster = posterUrl(show.posterPath)}
				{@const seasons = seasonCount(show)}
				<li class="card relative flex flex-col gap-2">
					{#if selecting}
						<Checkbox
							class="absolute left-2 top-2 z-10 bg-background"
							checked={selected.includes(show.id)}
							onCheckedChange={() => (selected = toggleId(selected, show.id))}
							aria-label={`Select ${show.title}`}
						/>
					{/if}
					<a href={resolve('/(app)/shows/[id]', { id: String(show.id) })} class="block overflow-hidden rounded-lg border bg-muted">
						{#if poster}
							<img
								src={poster}
								alt={show.title}
								loading="lazy"
								decoding="async"
								width="342"
								height="513"
								class="aspect-[2/3] w-full object-cover"
							/>
						{:else}
							<div
								class="flex aspect-[2/3] items-center justify-center p-2 text-center text-sm text-muted-foreground"
							>
								{show.title}
							</div>
						{/if}
					</a>
					<div class="flex items-start justify-between gap-2">
						<div class="min-w-0">
							<a href={resolve('/(app)/shows/[id]', { id: String(show.id) })} class="block truncate text-sm font-medium" title={show.title}>
								{show.title}
							</a>
							<span class="text-xs text-muted-foreground">
								{show.year}{seasons > 0 ? ` · ${seasons} ${seasons === 1 ? 'season' : 'seasons'}` : ''}
							</span>
						</div>
						<ShowMonitoredSwitch {show} onerror={(message) => (failure = message)} />
					</div>
				</li>
			{/each}
		</ul>
	{/if}

	{#if page.length < rows.length}
		<div bind:this={end} class="h-8" aria-hidden="true"></div>
	{/if}

	<ShowBulkEditDialog
		bind:open={bulkOpen}
		ids={selected}
		onsaved={() => {
			selected = [];
			selecting = false;
		}}
		tags={tags.data ?? []}
		profiles={showProfiles}
		{seasonNumbers}
	/>
	<BulkDeleteDialog
		bind:open={deleteOpen}
		kind="show"
		ids={selected}
		ondeleted={onDeleted}
	/>
{/if}

<style>
	/* A card far below the viewport costs no layout or paint until it is near. */
	.card {
		content-visibility: auto;
		contain-intrinsic-size: auto 340px;
	}
</style>
