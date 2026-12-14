<script lang="ts">
	import { createMutation } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import FieldError from '#lib/components/field-error.svelte';
	import type { ShowLookup } from '#lib/shows.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import * as Dialog from '#lib/components/ui/dialog/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { posterUrl } from '#lib/library.js';
	import { applyError, problemError } from '#lib/problem-errors.js';

	let {
		open = $bindable(false),
		folderName,
		term,
		onselect
	}: {
		open: boolean;
		folderName: string;
		/** The search text to start with. */
		term: string;
		onselect: (show: ShowLookup) => void;
	} = $props();

	let text = $state('');
	let results = $state<ShowLookup[] | null>(null);
	let failure = $state('');
	let fieldErrors = $state<Record<string, string>>({});

	const search = createMutation(() => ({
		mutationFn: async (value: string) => {
			const { data, error } = await api.GET('/api/v1/shows/lookup', {
				params: { query: { term: value } }
			});
			if (!data) throw problemError(error, 'The search failed.');
			return data;
		},
		onSuccess: (data) => {
			failure = '';
			fieldErrors = {};
			results = data;
		},
		onError: (error) => {
			const applied = applyError(error, { fields: ['term'] });
			fieldErrors = applied.fields;
			failure = applied.formError;
		}
	}));

	// Start from the folder's title each time the dialog opens.
	$effect(() => {
		if (!open) return;
		text = term;
		results = null;
		failure = '';
		fieldErrors = {};
		if (term.trim()) search.mutate(term.trim());
	});

	function choose(show: ShowLookup) {
		onselect(show);
		open = false;
	}
</script>

<Dialog.Root bind:open>
	<Dialog.Content class="max-h-[90svh] overflow-y-auto sm:max-w-lg">
		<Dialog.Header>
			<Dialog.Title>Choose the show</Dialog.Title>
			<Dialog.Description>
				For the folder <code class="break-all">{folderName}</code>. Search by title, or use
				<code>tmdb:1396</code>, <code>tvdb:81189</code> or <code>imdb:tt0903747</code>.
			</Dialog.Description>
		</Dialog.Header>
		<form
			class="flex gap-2"
			onsubmit={(event) => {
				event.preventDefault();
				if (text.trim()) search.mutate(text.trim());
			}}
		>
			<Input aria-label="Search shows" placeholder="Title, tmdb:, tvdb: or imdb:" bind:value={text} />
			<Button type="submit" disabled={search.isPending || !text.trim()}>Search</Button>
		</form>
		<FieldError class="mt-2 text-sm text-destructive" message={fieldErrors.term} />
		{#if failure}
			<p role="alert" class="text-sm text-destructive">{failure}</p>
		{/if}
		{#if search.isPending}
			<p class="text-sm text-muted-foreground">Searching…</p>
		{:else if results && results.length === 0}
			<p class="text-sm text-muted-foreground">Nothing found.</p>
		{:else if results}
			<ul class="grid gap-2">
				{#each results as show (`${show.tmdbId}:${show.tvdbId ?? ''}:${show.title}`)}
					{@const poster = posterUrl(show.posterPath, 92)}
					<li>
						<button
							type="button"
							class="flex w-full gap-3 rounded-lg border p-2 text-start hover:bg-muted"
							onclick={() => choose(show)}
						>
							{#if poster}
								<img
									src={poster}
									alt=""
									width="46"
									height="69"
									loading="lazy"
									class="h-[69px] w-[46px] shrink-0 rounded object-cover"
								/>
							{:else}
								<div class="h-[69px] w-[46px] shrink-0 rounded bg-muted"></div>
							{/if}
							<span class="min-w-0">
								<span class="block font-medium">
									{show.title}
									<span class="font-normal text-muted-foreground">({show.year ?? '—'})</span>
								</span>
								<span class="line-clamp-2 text-xs text-muted-foreground">{show.overview}</span>
							</span>
						</button>
					</li>
				{/each}
			</ul>
		{/if}
	</Dialog.Content>
</Dialog.Root>
