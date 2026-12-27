<script lang="ts">
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import * as Dialog from '#lib/components/ui/dialog/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import { problemError } from '#lib/problem-errors.js';
	import {
		hasEpisodeMapping,
		matchableShows,
		showOptionLabel,
		type QueueItem
	} from '#lib/queue.js';
	import { episodeCode, seasonLabel } from '#lib/shows.js';

	let {
		open = $bindable(false),
		item
	}: {
		open: boolean;
		item: QueueItem | null;
	} = $props();

	// How many shows the picker lists at once; searching narrows it further.
	const RESULT_LIMIT = 25;

	let search = $state('');
	let selectedShowId = $state<number | null>(null);
	let selections = $state<Record<string, number[]>>({});
	let failure = $state('');
	let seededFor = $state<number | null>(null);

	$effect(() => {
		if (!open) {
			seededFor = null;
			return;
		}
		const id = item?.id ?? null;
		if (id !== null && seededFor !== null && seededFor !== id) {
			seededFor = null;
			search = '';
			selectedShowId = item?.showId ?? null;
			selections = {};
			failure = '';
		}
		if (open && id !== null && seededFor === null) {
			search = '';
			selectedShowId = item?.showId ?? null;
			selections = {};
			failure = '';
		}
	});

	const files = createQuery(() => ({
		queryKey: ['queue-files', item?.id],
		enabled: open && item !== null,
		retry: false,
		queryFn: async () => {
			if (!item) throw new Error('No download selected.');
			const { data, error } = await api.GET('/api/v1/queue/{id}/files', {
				params: { path: { id: item.id } }
			});
			if (!data) throw problemError(error, 'The download files could not be loaded.');
			return data;
		}
	}));

	$effect(() => {
		const data = files.data;
		const id = item?.id ?? null;
		if (!open || id === null || !data || seededFor === id) return;
		seededFor = id;
		selectedShowId = data.showId ?? item?.showId ?? null;
		selections = Object.fromEntries(
			data.files.map((file) => [file.path, file.episodeIds ?? []])
		);
	});

	const shows = createQuery(() => ({
		queryKey: ['shows'],
		enabled: open && item !== null,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/shows');
			if (!data) throw problemError(error, 'The shows could not be loaded.');
			return data;
		}
	}));

	const showsList = $derived(shows.data ?? []);
	const candidates = $derived(matchableShows(showsList, search));
	const shown = $derived(candidates.slice(0, RESULT_LIMIT));
	const selectedShow = $derived(
		showsList.find((show) => show.id === selectedShowId) ?? null
	);

	function chooseShow(id: number) {
		if (selectedShowId !== id) {
			selections = Object.fromEntries(
				(files.data?.files ?? []).map((file) => [file.path, []])
			);
		}
		selectedShowId = id;
	}

	function updateEpisodes(path: string, event: Event) {
		const select = event.currentTarget as HTMLSelectElement;
		const ids = Array.from(select.selectedOptions).map((option) => Number(option.value));
		selections = { ...selections, [path]: ids };
	}

	function selectedEpisodes(path: string): number[] {
		return selections[path] ?? [];
	}

	const queryClient = useQueryClient();
	const match = createMutation(() => ({
		mutationFn: async () => {
			if (!item || selectedShowId === null || !files.data) {
				throw new Error('Choose a show and episodes.');
			}
			const { data, error } = await api.POST('/api/v1/queue/{id}/match', {
				params: { path: { id: item.id } },
				body: {
					showId: selectedShowId,
					files: files.data.files.map((file) => ({
						path: file.path,
						episodeIds: selectedEpisodes(file.path)
					}))
				}
			});
			if (!data) throw problemError(error, 'The download could not be matched.');
			return data;
		},
		onSuccess: async () => {
			open = false;
			await Promise.all([
				queryClient.invalidateQueries({ queryKey: ['queue'] }),
				queryClient.invalidateQueries({ queryKey: ['history'] }),
				queryClient.invalidateQueries({ queryKey: ['shows'] })
			]);
		},
		onError: (error) => (failure = error.message)
	}));

	const ready = $derived(
		item !== null &&
			selectedShowId !== null &&
			files.data !== undefined &&
			hasEpisodeMapping(files.data.files, selections) &&
			!match.isPending
	);
</script>

<Dialog.Root bind:open>
	<Dialog.Content class="max-h-[90svh] overflow-y-auto sm:max-w-2xl">
		<Dialog.Header>
			<Dialog.Title>Match files to episodes</Dialog.Title>
			<Dialog.Description>
				{#if item}
					Choose the show and the episodes each file of
					<code class="break-all">{item.releaseTitle}</code> covers, then import them.
				{/if}
			</Dialog.Description>
		</Dialog.Header>
		<form
			class="grid gap-4"
			onsubmit={(event) => {
				event.preventDefault();
				if (ready) match.mutate();
			}}
		>
			<div class="grid gap-2">
				<Label for="show-match-search">Show</Label>
				<Input
					id="show-match-search"
					type="search"
					placeholder="Search the library"
					bind:value={search}
				/>
			</div>

			{#if shows.isPending}
				<p class="text-sm text-muted-foreground">Loading shows…</p>
			{:else if shows.isError}
				<p role="alert" class="text-sm text-destructive">{shows.error.message}</p>
			{:else if candidates.length === 0}
				<p class="text-sm text-muted-foreground">
					{search.trim()
						? `No shows match “${search.trim()}”.`
						: 'No shows in the library to match to.'}
				</p>
			{:else}
				<div class="grid max-h-48 gap-1 overflow-y-auto" role="group" aria-label="Shows">
					{#each shown as show (show.id)}
						<Button
							type="button"
							variant={selectedShowId === show.id ? 'secondary' : 'ghost'}
							class="justify-start"
							aria-pressed={selectedShowId === show.id}
							onclick={() => chooseShow(show.id)}
						>
							{showOptionLabel(show)}
						</Button>
					{/each}
				</div>
				{#if candidates.length > shown.length}
					<p class="text-xs text-muted-foreground">
						Showing {shown.length} of {candidates.length} shows. Keep searching to narrow the
						list.
					</p>
				{/if}
			{/if}

			{#if files.isPending}
				<p class="text-sm text-muted-foreground">Loading files…</p>
			{:else if files.isError}
				<p role="alert" class="text-sm text-destructive">{files.error.message}</p>
			{:else if files.data && files.data.files.length === 0}
				<p class="text-sm text-muted-foreground">The download holds no video file to map.</p>
			{:else if files.data}
				<div class="grid gap-4">
					{#each files.data.files as file, index (file.path)}
						{@const chosen = selectedEpisodes(file.path)}
						<div class="grid gap-2 rounded-lg border p-3">
							<div class="flex flex-wrap items-baseline justify-between gap-2">
								<p class="min-w-0 break-all text-sm font-medium">{file.name}</p>
								<p class="text-xs text-muted-foreground">{file.path}</p>
							</div>
							{#if selectedShow}
								<Label for={`match-file-episodes-${index}`}>Episodes for {file.name}</Label>
								<select
									id={`match-file-episodes-${index}`}
									multiple
									size={Math.min(8, Math.max(3, selectedShow.seasons.reduce((total, season) => total + season.episodes.length, 0)))}
									class="w-full rounded-md border border-input bg-background p-1 text-sm"
									onchange={(event) => updateEpisodes(file.path, event)}
								>
									{#each selectedShow.seasons as season (season.seasonNumber)}
										<optgroup label={seasonLabel(season.seasonNumber)}>
											{#each season.episodes as episode (episode.id)}
												<option value={episode.id} selected={chosen.includes(episode.id)}>
													{episodeCode(episode)} {episode.title}
												</option>
											{/each}
										</optgroup>
									{/each}
								</select>
								<p class="text-xs text-muted-foreground">
									{chosen.length === 0
										? 'Choose one or more episodes.'
										: `${chosen.length} ${chosen.length === 1 ? 'episode' : 'episodes'} chosen.`}
								</p>
							{:else}
								<p class="text-sm text-muted-foreground">
									Choose a show above to select its episodes.
								</p>
							{/if}
						</div>
					{/each}
				</div>
			{/if}

			{#if failure}
				<p role="alert" class="text-sm text-destructive">{failure}</p>
			{/if}
			<Dialog.Footer>
				<Button type="button" variant="outline" onclick={() => (open = false)}>Cancel</Button>
				<Button type="submit" disabled={!ready}>
					{match.isPending ? 'Matching…' : 'Match and import'}
				</Button>
			</Dialog.Footer>
		</form>
	</Dialog.Content>
</Dialog.Root>
