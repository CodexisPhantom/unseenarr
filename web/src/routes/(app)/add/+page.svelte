<script lang="ts">
	import { page } from '$app/state';
	import { resolve } from '$app/paths';
	import { createQuery } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import { configsFailed, lookupYear, type MovieLookup } from '#lib/add.js';
	import MovieAddDialog from '#lib/components/movie-add-dialog.svelte';
	import NoAccess from '#lib/components/no-access.svelte';
	import ShowAddDialog from '#lib/components/show-add-dialog.svelte';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { posterUrl, type Movie } from '#lib/library.js';
	import { qualityProfilesForKind, rootFoldersForKind } from '#lib/root-folders.js';
	import { session } from '#lib/session.svelte.js';
	import { existingShow, showLookupYear, type Show, type ShowLookup } from '#lib/shows.js';

	const add = $derived(session.can('library:add'));
	const canReadRootFolders = $derived(session.can('settings:read'));
	const canReadProfiles = $derived(session.can('profiles:read'));

	type MediaKind = 'movie' | 'show';
	let kind = $state<MediaKind>(page.url.searchParams.get('type') === 'show' ? 'show' : 'movie');

	let draft = $state('');
	let term = $state('');
	let picked = $state<MovieLookup | null>(null);
	let pickedShow = $state<ShowLookup | null>(null);
	let dialogOpen = $state(false);
	let showDialogOpen = $state(false);
	let added = $state<Movie | null>(null);
	let addedShow = $state<Show | null>(null);

	function setKind(next: MediaKind) {
		if (next === kind) return;
		kind = next;
		picked = null;
		pickedShow = null;
		dialogOpen = false;
		showDialogOpen = false;
		added = null;
		addedShow = null;
	}

	// Search shortly after typing stops; Enter searches at once.
	$effect(() => {
		const next = draft.trim();
		const timer = setTimeout(() => (term = next), 400);
		return () => clearTimeout(timer);
	});

	const results = createQuery(() => ({
		queryKey: ['lookup', term],
		enabled: add && kind === 'movie' && term !== '',
		retry: false,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/movies/lookup', {
				params: { query: { term } }
			});
			if (!data) throw new Error(error?.detail ?? 'The search failed.');
			return data;
		}
	}));
	const showResults = createQuery(() => ({
		queryKey: ['show-lookup', term],
		enabled: add && kind === 'show' && term !== '',
		retry: false,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/shows/lookup', {
				params: { query: { term } }
			});
			if (!data) throw new Error(error?.detail ?? 'The search failed.');
			return data;
		}
	}));
	const movies = createQuery(() => ({
		queryKey: ['movies'],
		enabled: session.can('library:read') && kind === 'movie',
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/movies');
			if (!data) throw new Error(error?.detail ?? 'The library could not be loaded.');
			return data;
		}
	}));
	const shows = createQuery(() => ({
		queryKey: ['shows'],
		enabled: session.can('library:read') && kind === 'show',
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/shows');
			if (!data) throw new Error(error?.detail ?? 'The library could not be loaded.');
			return data;
		}
	}));
	const rootFolders = createQuery(() => ({
		queryKey: ['root-folders'],
		enabled: add && canReadRootFolders,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/root-folders');
			if (!data) throw new Error(error?.detail ?? 'The root folders could not be loaded.');
			return data;
		}
	}));
	const profiles = createQuery(() => ({
		queryKey: ['quality-profiles'],
		enabled: add && canReadProfiles,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/quality-profiles');
			if (!data) throw new Error(error?.detail ?? 'The profiles could not be loaded.');
			return data;
		}
	}));
	const tags = createQuery(() => ({
		queryKey: ['tags'],
		enabled: add && session.can('library:read'),
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/tags');
			if (!data) throw new Error(error?.detail ?? 'The tags could not be loaded.');
			return data;
		}
	}));

	const movieRootFolders = $derived(rootFoldersForKind(rootFolders.data ?? [], 'movie'));
	const showRootFolders = $derived(rootFoldersForKind(rootFolders.data ?? [], 'show'));
	const movieProfiles = $derived(qualityProfilesForKind(profiles.data ?? [], 'movie'));
	const showProfiles = $derived(qualityProfilesForKind(profiles.data ?? [], 'show'));

	/** The library movie for each TMDB id already added. */
	const inLibrary = $derived(new Map((movies.data ?? []).map((movie) => [movie.tmdbId, movie])));

	const missing = $derived(
		kind === 'show'
			? canReadRootFolders
				? []
				: ['settings:read']
			: [
					canReadRootFolders ? null : 'settings:read',
					canReadProfiles ? null : 'profiles:read'
				].filter((permission) => permission !== null)
	);
	const ready = $derived(
		kind === 'show'
			? showRootFolders.length > 0
			: movieRootFolders.length > 0 && movieProfiles.length > 0
	);
	const checkedReady = $derived(
		(kind === 'show' ? rootFolders.isSuccess : rootFolders.isSuccess && profiles.isSuccess) && !ready
	);
	const failedConfigs = $derived(configsFailed(kind, rootFolders.isError, profiles.isError));

	function retryConfigs() {
		if (rootFolders.isError) void rootFolders.refetch();
		if (kind === 'movie' && profiles.isError) void profiles.refetch();
	}

	function choose(result: MovieLookup) {
		picked = result;
		dialogOpen = true;
	}

	function chooseShow(result: ShowLookup) {
		pickedShow = result;
		showDialogOpen = true;
	}
</script>

<svelte:head>
	<title>{kind === 'show' ? 'Add a show' : 'Add a movie'} · Unseenarr</title>
</svelte:head>

{#if !add}
	<NoAccess anyOf={['library:add']} />
{:else}
	<div class="flex flex-wrap items-center justify-between gap-2">
		<h1 class="text-2xl font-semibold">{kind === 'show' ? 'Add a show' : 'Add a movie'}</h1>
		<div class="flex gap-1" role="group" aria-label="Media type">
			<Button
				size="sm"
				variant={kind === 'movie' ? 'default' : 'outline'}
				aria-pressed={kind === 'movie'}
				onclick={() => setKind('movie')}
			>
				Movies
			</Button>
			<Button
				size="sm"
				variant={kind === 'show' ? 'default' : 'outline'}
				aria-pressed={kind === 'show'}
				onclick={() => setKind('show')}
			>
				TV shows
			</Button>
		</div>
	</div>

	<form
		class="mt-4"
		onsubmit={(event) => {
			event.preventDefault();
			term = draft.trim();
		}}
	>
		<Input
			class="w-full sm:max-w-md"
			type="search"
			placeholder={kind === 'show'
				? 'Title, tmdb:1396, tvdb:81189 or imdb:tt0903747'
				: 'Title, tmdb:603 or imdb:tt0133093'}
			aria-label={kind === 'show' ? 'Search for a show' : 'Search for a movie'}
			bind:value={draft}
		/>
	</form>

	{#if missing.length > 0}
		<p class="mt-4 text-sm text-muted-foreground">
			Choosing a root folder{kind === 'movie' ? ' and a quality profile' : ''} needs
			{#each missing as permission, index (permission)}{index > 0 ? ' and ' : ''}<code
					>{permission}</code
				>{/each}. Ask an administrator to grant {missing.length > 1 ? 'them' : 'it'}.
		</p>
	{:else if failedConfigs}
		<div class="mt-4 space-y-2">
			<div role="alert" class="space-y-1 text-sm text-destructive">
				{#if rootFolders.isError}
					<p>{rootFolders.error.message}</p>
				{/if}
				{#if kind === 'movie' && profiles.isError}
					<p>{profiles.error.message}</p>
				{/if}
			</div>
			<p class="text-sm text-muted-foreground">
				Add is disabled until the configuration can be loaded.
			</p>
			<Button variant="outline" size="sm" onclick={retryConfigs}>Retry</Button>
		</div>
	{:else if checkedReady}
		<p class="mt-4 text-sm text-muted-foreground">
			Add {kind === 'show' ? 'a show root folder' : 'a movie root folder and a movie quality profile'} in
			Settings before adding {kind === 'show' ? 'shows' : 'movies'}.
		</p>
	{/if}

	{#if kind === 'movie' && added}
		<p role="status" class="mt-4 text-sm">
			Added
			<a
				class="underline"
				href={resolve('/(app)/library/[id]', { id: String(added.id) })}
			>
				{added.title}
			</a>
			to the library.
		</p>
	{:else if kind === 'show' && addedShow}
		<p role="status" class="mt-4 text-sm">
			Added
			<a
				class="underline"
				href={resolve('/(app)/shows/[id]', { id: String(addedShow.id) })}
			>
				{addedShow.title}
			</a>
			to the library.
		</p>
	{/if}

	{#if kind === 'movie'}
		{#if term === ''}
			<p class="mt-4 text-muted-foreground">Type a title to search TMDB.</p>
		{:else if results.isPending}
			<p class="mt-4 text-muted-foreground">Searching…</p>
		{:else if results.isError}
			<p role="alert" class="mt-4 text-destructive">{results.error.message}</p>
		{:else if results.data.length === 0}
			<p class="mt-4 text-muted-foreground">No movie matches “{term}”.</p>
		{:else}
			<ul class="mt-4 grid gap-4">
				{#each results.data as result (result.tmdbId)}
					{@const poster = posterUrl(result.posterPath, 154)}
					{@const existing = inLibrary.get(result.tmdbId)}
					{@const year = lookupYear(result)}
					<li class="flex gap-4 rounded-lg border p-3">
						{#if poster}
							<img
								src={poster}
								alt=""
								loading="lazy"
								decoding="async"
								width="154"
								height="231"
								class="aspect-[2/3] w-20 shrink-0 rounded-md bg-muted object-cover sm:w-24"
							/>
						{:else}
							<div
								class="flex aspect-[2/3] w-20 shrink-0 items-center justify-center rounded-md bg-muted p-1 text-center text-xs text-muted-foreground sm:w-24"
							>
								No poster
							</div>
						{/if}
						<div class="flex min-w-0 flex-1 flex-col gap-2">
							<div>
								<h2 class="font-medium">
									{result.title}
									{#if year}<span class="font-normal text-muted-foreground">({year})</span>{/if}
								</h2>
								{#if result.originalTitle && result.originalTitle !== result.title}
									<p class="text-xs text-muted-foreground">{result.originalTitle}</p>
								{/if}
							</div>
							{#if result.overview}
								<p class="line-clamp-3 text-sm text-muted-foreground">{result.overview}</p>
							{/if}
							<div class="mt-auto flex items-center gap-2">
								{#if existing}
									<Badge variant="secondary">Already in library</Badge>
									<a
										class="text-sm underline"
										href={resolve('/(app)/library/[id]', { id: String(existing.id) })}
									>
										Open
									</a>
								{:else}
									<Button size="sm" disabled={!ready} onclick={() => choose(result)}>Add</Button>
								{/if}
							</div>
						</div>
					</li>
				{/each}
			</ul>
		{/if}
	{:else}
		{#if term === ''}
			<p class="mt-4 text-muted-foreground">Type a title to search TMDB and TVDB.</p>
		{:else if showResults.isPending}
			<p class="mt-4 text-muted-foreground">Searching…</p>
		{:else if showResults.isError}
			<p role="alert" class="mt-4 text-destructive">{showResults.error.message}</p>
		{:else if showResults.data.length === 0}
			<p class="mt-4 text-muted-foreground">No show matches “{term}”.</p>
		{:else}
			<ul class="mt-4 grid gap-4">
				{#each showResults.data as result (result.tmdbId)}
					{@const poster = posterUrl(result.posterPath, 154)}
					{@const existing = existingShow(shows.data ?? [], result)}
					{@const year = showLookupYear(result)}
					<li class="flex gap-4 rounded-lg border p-3">
						{#if poster}
							<img
								src={poster}
								alt=""
								loading="lazy"
								decoding="async"
								width="154"
								height="231"
								class="aspect-[2/3] w-20 shrink-0 rounded-md bg-muted object-cover sm:w-24"
							/>
						{:else}
							<div
								class="flex aspect-[2/3] w-20 shrink-0 items-center justify-center rounded-md bg-muted p-1 text-center text-xs text-muted-foreground sm:w-24"
							>
								No poster
							</div>
						{/if}
						<div class="flex min-w-0 flex-1 flex-col gap-2">
							<div>
								<h2 class="font-medium">
									{result.title}
									{#if year}<span class="font-normal text-muted-foreground">({year})</span>{/if}
									{#if result.status}<span class="font-normal text-muted-foreground capitalize">({result.status})</span>{/if}
								</h2>
								{#if result.originalTitle && result.originalTitle !== result.title}
									<p class="text-xs text-muted-foreground">{result.originalTitle}</p>
								{/if}
							</div>
							{#if result.overview}
								<p class="line-clamp-3 text-sm text-muted-foreground">{result.overview}</p>
							{/if}
							<div class="mt-auto flex items-center gap-2">
								{#if existing}
									<Badge variant="secondary">Already in library</Badge>
									<a
										class="text-sm underline"
										href={resolve('/(app)/shows/[id]', { id: String(existing.id) })}
									>
										Open
									</a>
								{:else}
									<Button size="sm" disabled={!ready} onclick={() => chooseShow(result)}>Add</Button>
								{/if}
							</div>
						</div>
					</li>
				{/each}
			</ul>
		{/if}
	{/if}

	{#if kind === 'movie' && picked && rootFolders.data && profiles.data}
		<MovieAddDialog
			bind:open={dialogOpen}
			result={picked}
			rootFolders={movieRootFolders}
			profiles={movieProfiles}
			tags={tags.data ?? []}
			onadded={(movie) => (added = movie)}
		/>
	{/if}
	{#if kind === 'show' && pickedShow && rootFolders.data}
		<ShowAddDialog
			bind:open={showDialogOpen}
			result={pickedShow}
			rootFolders={showRootFolders}
			profiles={showProfiles}
			tags={tags.data ?? []}
			onadded={(show) => (addedShow = show)}
		/>
	{/if}
{/if}
