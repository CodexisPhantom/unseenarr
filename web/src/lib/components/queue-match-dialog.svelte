<script lang="ts">
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import * as Dialog from '#lib/components/ui/dialog/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import {
		canMatchToMovie,
		matchableMovies,
		movieOptionLabel,
		type QueueItem
	} from '#lib/queue.js';

	let {
		open = $bindable(false),
		item
	}: {
		open: boolean;
		item: QueueItem | null;
	} = $props();

	// How many matches the picker lists at once; searching narrows it further.
	const RESULT_LIMIT = 25;

	let search = $state('');
	let selectedId = $state<number | null>(null);
	let failure = $state('');

	$effect(() => {
		if (!open) return;
		search = '';
		selectedId = null;
		failure = '';
	});

	const movies = createQuery(() => ({
		queryKey: ['movies'],
		enabled: open && item !== null,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/movies');
			if (!data) throw new Error(error?.detail ?? 'The movies could not be loaded.');
			return data;
		}
	}));

	const candidates = $derived(
		item ? matchableMovies(movies.data ?? [], search, item.movieId ?? null) : []
	);
	const shown = $derived(candidates.slice(0, RESULT_LIMIT));
	const selected = $derived(
		selectedId === null
			? null
			: (movies.data?.find((movie) => movie.id === selectedId) ?? null)
	);

	const queryClient = useQueryClient();
	const match = createMutation(() => ({
		mutationFn: async (target: { item: QueueItem; movieId: number }) => {
			const { data, error } = await api.POST('/api/v1/queue/{id}/match', {
				params: { path: { id: target.item.id } },
				body: { movieId: target.movieId }
			});
			if (!data) throw new Error(error?.detail ?? 'The download could not be matched.');
			return data;
		},
		onSuccess: async () => {
			open = false;
			await queryClient.invalidateQueries({ queryKey: ['queue'] });
		},
		onError: (error) => (failure = error.message)
	}));

	const canSubmit = $derived(
		item !== null && canMatchToMovie(item) && selected !== null && !match.isPending
	);
</script>

<Dialog.Root bind:open>
	<Dialog.Content class="max-h-[90svh] overflow-y-auto sm:max-w-xl">
		<Dialog.Header>
			<Dialog.Title>Match to a different movie</Dialog.Title>
			<Dialog.Description>
				{#if item}
					Match <code class="break-all">{item.releaseTitle}</code> to another movie and retry
					its import. It currently points at {item.movieTitle ?? 'its movie'} ({item.movieYear}).
				{/if}
			</Dialog.Description>
		</Dialog.Header>
		<form
			class="grid gap-4"
			onsubmit={(event) => {
				event.preventDefault();
				if (canSubmit && item && selected) match.mutate({ item, movieId: selected.id });
			}}
		>
			<div class="grid gap-2">
				<Label for="match-movie-search">Movie</Label>
				<Input
					id="match-movie-search"
					type="search"
					placeholder="Search the library"
					bind:value={search}
				/>
			</div>

			{#if movies.isPending}
				<p class="text-sm text-muted-foreground">Loading movies…</p>
			{:else if movies.isError}
				<p role="alert" class="text-sm text-destructive">{movies.error.message}</p>
			{:else if candidates.length === 0}
				<p class="text-sm text-muted-foreground">
					{search.trim()
						? `No movies match “${search.trim()}”.`
						: 'No other movies in the library to match to.'}
				</p>
			{:else}
				<div class="grid max-h-64 gap-1 overflow-y-auto" role="group" aria-label="Movies">
					{#each shown as movie (movie.id)}
						<Button
							type="button"
							variant={selectedId === movie.id ? 'secondary' : 'ghost'}
							class="justify-start"
							aria-pressed={selectedId === movie.id}
							onclick={() => (selectedId = movie.id)}
						>
							{movieOptionLabel(movie)}
						</Button>
					{/each}
				</div>
				{#if candidates.length > shown.length}
					<p class="text-xs text-muted-foreground">
						Showing {shown.length} of {candidates.length} movies. Keep searching to narrow the
						list.
					</p>
				{/if}
			{/if}

			{#if selected}
				<p class="text-sm">
					Match to <span class="font-medium">{movieOptionLabel(selected)}</span> and retry the
					import.
				</p>
			{/if}
			{#if failure}
				<p role="alert" class="text-sm text-destructive">{failure}</p>
			{/if}
			<Dialog.Footer>
				<Button type="button" variant="outline" onclick={() => (open = false)}>Cancel</Button>
				<Button type="submit" disabled={!canSubmit}>
					{match.isPending ? 'Matching…' : 'Match to movie'}
				</Button>
			</Dialog.Footer>
		</form>
	</Dialog.Content>
</Dialog.Root>
