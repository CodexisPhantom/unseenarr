<script lang="ts">
	import { resolve } from '$app/paths';
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import NoAccess from '#lib/components/no-access.svelte';
	import { Button } from '#lib/components/ui/button/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import * as Select from '#lib/components/ui/select/index.js';
	import * as Table from '#lib/components/ui/table/index.js';
	import {
		filterTargets,
		manualImportPayload,
		manualRowsReady,
		type ManualImportResult,
		type ManualKind,
		type ManualRow
	} from '#lib/manual-import.js';
	import { problemError } from '#lib/problem-errors.js';
	import { formatBytes } from '#lib/root-folders.js';
	import { session } from '#lib/session.svelte.js';
	import { episodeCode, seasonLabel, type Show } from '#lib/shows.js';

	const allowed = $derived(session.can('import:run'));
	const readLibrary = $derived(session.can('library:read'));

	let kind = $state<ManualKind>('movie');
	let folderPath = $state('');
	let scannedPath = $state<string | null>(null);
	let rows = $state<ManualRow[]>([]);
	let search = $state('');
	let failure = $state('');
	let summary = $state<ManualImportResult | null>(null);

	const movies = createQuery(() => ({
		queryKey: ['movies'],
		enabled: allowed && readLibrary && kind === 'movie',
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/movies');
			if (!data) throw problemError(error, 'The movies could not be loaded.');
			return data;
		}
	}));
	const shows = createQuery(() => ({
		queryKey: ['shows'],
		enabled: allowed && readLibrary && kind === 'show',
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/shows');
			if (!data) throw problemError(error, 'The shows could not be loaded.');
			return data;
		}
	}));

	const movieList = $derived(movies.data ?? []);
	const showList = $derived(shows.data ?? []);
	const filteredMovies = $derived(filterTargets(movieList, search));
	const filteredShows = $derived(filterTargets(showList, search));

	function setKind(next: ManualKind) {
		if (next === kind) return;
		kind = next;
		rows = [];
		scannedPath = null;
		summary = null;
		failure = '';
		search = '';
	}

	const scan = createMutation(() => ({
		mutationFn: async () => {
			const { data, error } = await api.POST('/api/v1/import/manual/scan', {
				body: { path: folderPath.trim(), mediaKind: kind }
			});
			if (!data) throw problemError(error, 'The folder could not be scanned.');
			return data;
		},
		onSuccess: (data) => {
			failure = '';
			summary = null;
			scannedPath = data.path;
			search = '';
			rows = data.files.map((file) => ({ file, targetId: null, episodeIds: [] }));
		},
		onError: (error) => (failure = error.message)
	}));

	const queryClient = useQueryClient();
	const run = createMutation(() => ({
		mutationFn: async () => {
			if (!scannedPath) throw new Error('Scan a folder first.');
			if (!manualRowsReady(kind, rows)) {
				throw new Error('Choose a target for every file and at least one episode for each show file.');
			}
			const { data, error } = await api.POST('/api/v1/import/manual', {
				body: manualImportPayload(scannedPath, kind, rows)
			});
			if (!data) throw problemError(error, 'The files could not be imported.');
			return data;
		},
		onSuccess: (result) => {
			failure = '';
			summary = result;
			const failedPaths = new Set(result.failed.map((item) => item.path));
			rows = rows.filter((row) => failedPaths.has(row.file.path));
			void queryClient.invalidateQueries({ queryKey: ['movies'] });
			void queryClient.invalidateQueries({ queryKey: ['shows'] });
			void queryClient.invalidateQueries({ queryKey: ['root-folders'] });
		},
		onError: (error) => (failure = error.message)
	}));

	function setTarget(index: number, value: string) {
		const targetId = value === '' ? null : Number(value);
		rows = rows.map((row, position) =>
			position === index ? { ...row, targetId, episodeIds: [] } : row
		);
	}

	function setEpisodes(index: number, event: Event) {
		const select = event.currentTarget as HTMLSelectElement;
		const episodeIds = Array.from(select.selectedOptions).map((option) => Number(option.value));
		rows = rows.map((row, position) =>
			position === index ? { ...row, episodeIds } : row
		);
	}

	function selectedShow(row: ManualRow): Show | null {
		return showList.find((show) => show.id === row.targetId) ?? null;
	}

	function movieLabel(id: number | null): string {
		const movie = movieList.find((entry) => entry.id === id);
		return movie ? `${movie.title} (${movie.year})` : 'Choose a movie';
	}

	function showLabel(id: number | null): string {
		const show = showList.find((entry) => entry.id === id);
		return show ? `${show.title} (${show.year})` : 'Choose a show';
	}

	const ready = $derived(readLibrary && manualRowsReady(kind, rows) && !run.isPending);
</script>

<svelte:head>
	<title>Import files · Unseenarr</title>
</svelte:head>

{#if !allowed}
	<NoAccess anyOf={['import:run']} />
{:else}
	<p class="text-sm">
		<a class="underline" href={resolve('import')}>← Import</a>
	</p>
	<h1 class="mt-1 text-2xl font-semibold">Import files from a folder</h1>
	<p class="mt-1 max-w-2xl text-sm text-muted-foreground">
		Import video files that no download client knows. The folder must be inside a root folder or
		a download client's local path. Source files stay where they are; placement, sidecars and the
		normal quality and overwrite checks apply.
	</p>

	<div class="mt-4 flex flex-wrap items-end gap-2">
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
		<div class="grid flex-1 gap-2 sm:min-w-80">
			<Label for="manual-folder">Folder path</Label>
			<Input
				id="manual-folder"
				placeholder="/downloads/Some Release"
				bind:value={folderPath}
				onkeydown={(event) => {
					if (event.key === 'Enter' && folderPath.trim() && !scan.isPending) {
						event.preventDefault();
						scan.mutate();
					}
				}}
			/>
		</div>
		<Button
			type="button"
			disabled={!folderPath.trim() || scan.isPending}
			onclick={() => scan.mutate()}
		>
			{scan.isPending ? 'Scanning…' : 'Scan'}
		</Button>
	</div>
	{#if !readLibrary}
		<p class="mt-2 max-w-2xl text-sm text-muted-foreground">
			Choosing the target title needs <code>library:read</code>. Ask an administrator to grant
			it.
		</p>
	{/if}
	{#if failure}
		<p role="alert" class="mt-3 text-sm text-destructive">{failure}</p>
	{/if}

	{#if summary}
		<section class="mt-4 rounded-lg border p-4" aria-labelledby="manual-import-summary">
			<h2 id="manual-import-summary" class="font-semibold">Import finished</h2>
			<p class="mt-1 text-sm">
				{summary.imported.length}
				{summary.imported.length === 1 ? 'file' : 'files'} imported, {summary.failed.length}
				failed.
			</p>
			{#if summary.failed.length > 0}
				<ul class="mt-2 grid gap-1 text-sm">
					{#each summary.failed as item (item.path)}
						<li>
							<code class="break-all">{item.path}</code>:
							<span class="text-destructive">{item.message}</span>
						</li>
					{/each}
				</ul>
			{/if}
		</section>
	{/if}

	{#if scannedPath !== null && !scan.isPending}
		{#if rows.length === 0}
			<p class="mt-4 text-muted-foreground">
				{summary ? 'No file is left to import.' : 'No video files found in this folder.'}
			</p>
		{:else}
			<div class="mt-6 flex flex-wrap items-end justify-between gap-3">
				<div class="grid gap-2 sm:min-w-72">
					<Label for="manual-target-search">Filter targets</Label>
					<Input
						id="manual-target-search"
						type="search"
						placeholder="Search the library"
						bind:value={search}
					/>
				</div>
				<Button type="button" disabled={!ready} onclick={() => run.mutate()}>
					{run.isPending ? 'Importing…' : `Import ${rows.length} ${rows.length === 1 ? 'file' : 'files'}`}
				</Button>
			</div>
			<p class="mt-2 text-xs text-muted-foreground">
				Folder: <code class="break-all">{scannedPath}</code>
			</p>

			<Table.Root class="mt-4">
				<Table.Header>
					<Table.Row>
						<Table.Head>File</Table.Head>
						<Table.Head class="w-72">{kind === 'movie' ? 'Movie' : 'Show'}</Table.Head>
						{#if kind === 'show'}
							<Table.Head>Episodes</Table.Head>
						{/if}
					</Table.Row>
				</Table.Header>
				<Table.Body>
					{#each rows as row, index (row.file.path)}
						{@const show = selectedShow(row)}
						<Table.Row>
							<Table.Cell class="align-top">
								<p class="break-all font-medium">{row.file.name}</p>
								<p class="break-all text-xs text-muted-foreground">{row.file.path}</p>
								<p class="mt-1 flex flex-wrap gap-2 text-xs text-muted-foreground">
									<span>{formatBytes(row.file.size)}</span>
									<span>{row.file.qualityName}</span>
								</p>
							</Table.Cell>
							<Table.Cell class="align-top">
								{#if kind === 'movie'}
									{#if movies.isPending}
										<p class="text-sm text-muted-foreground">Loading movies…</p>
									{:else if movies.isError}
										<p role="alert" class="text-sm text-destructive">{movies.error.message}</p>
									{:else}
										<Select.Root
											type="single"
											value={row.targetId === null ? '' : String(row.targetId)}
											onValueChange={(value) => setTarget(index, value)}
										>
											<Select.Trigger
												class="w-full"
												aria-label={`Movie for ${row.file.name}`}
											>
												{movieLabel(row.targetId)}
											</Select.Trigger>
											<Select.Content>
												{#each filteredMovies as movie (movie.id)}
													<Select.Item
														value={String(movie.id)}
														label={`${movie.title} (${movie.year})`}
													/>
												{/each}
											</Select.Content>
										</Select.Root>
									{/if}
								{:else if shows.isPending}
									<p class="text-sm text-muted-foreground">Loading shows…</p>
								{:else if shows.isError}
									<p role="alert" class="text-sm text-destructive">{shows.error.message}</p>
								{:else}
									<Select.Root
										type="single"
										value={row.targetId === null ? '' : String(row.targetId)}
										onValueChange={(value) => setTarget(index, value)}
									>
										<Select.Trigger
											class="w-full"
											aria-label={`Show for ${row.file.name}`}
										>
											{showLabel(row.targetId)}
										</Select.Trigger>
										<Select.Content>
											{#each filteredShows as entry (entry.id)}
												<Select.Item
													value={String(entry.id)}
													label={`${entry.title} (${entry.year})`}
												/>
											{/each}
										</Select.Content>
									</Select.Root>
								{/if}
							</Table.Cell>
							{#if kind === 'show'}
								<Table.Cell class="align-top">
									{#if show}
										<select
											multiple
											size={Math.min(8, Math.max(3, show.seasons.reduce((total, season) => total + season.episodes.length, 0)))}
											aria-label={`Episodes for ${row.file.name}`}
											class="w-full min-w-64 rounded-md border border-input bg-background p-1 text-sm"
											onchange={(event) => setEpisodes(index, event)}
										>
											{#each show.seasons as season (season.seasonNumber)}
												<optgroup label={seasonLabel(season.seasonNumber)}>
													{#each season.episodes as episode (episode.id)}
														<option
															value={episode.id}
															selected={row.episodeIds.includes(episode.id)}
														>
															{episodeCode(episode)} {episode.title}
														</option>
													{/each}
												</optgroup>
											{/each}
										</select>
										<p class="mt-1 text-xs text-muted-foreground">
											{row.episodeIds.length === 0
												? 'Choose one or more episodes.'
												: `${row.episodeIds.length} ${row.episodeIds.length === 1 ? 'episode' : 'episodes'} chosen.`}
										</p>
									{:else}
										<p class="text-sm text-muted-foreground">Choose a show first.</p>
									{/if}
								</Table.Cell>
							{/if}
						</Table.Row>
					{/each}
				</Table.Body>
			</Table.Root>
		{/if}
	{/if}
{/if}
