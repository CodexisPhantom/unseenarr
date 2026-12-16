<script lang="ts">
	import { resolve } from '$app/paths';
	import { createQuery } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import NoAccess from '#lib/components/no-access.svelte';
	import RequestCreateDialog from '#lib/components/request-create-dialog.svelte';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { posterUrl } from '#lib/library.js';
	import {
		requestKindLabel,
		requestLookupYear,
		requestStateBadgeVariant,
		requestStateLabel,
		type MediaRequest,
		type RequestLookupItem
	} from '#lib/requests.js';
	import { session } from '#lib/session.svelte.js';

	const canCreate = $derived(session.can('requests:create'));

	type MediaKind = 'movie' | 'show';
	let kind = $state<MediaKind>('movie');
	let draft = $state('');
	let term = $state('');
	let picked = $state<RequestLookupItem | null>(null);
	let dialogOpen = $state(false);
	let created = $state<MediaRequest | null>(null);

	function setKind(next: MediaKind) {
		if (next === kind) return;
		kind = next;
		picked = null;
		dialogOpen = false;
		created = null;
	}

	// Search shortly after typing stops; Enter searches at once.
	$effect(() => {
		const next = draft.trim();
		const timer = setTimeout(() => (term = next), 400);
		return () => clearTimeout(timer);
	});

	const options = createQuery(() => ({
		queryKey: ['request-options'],
		enabled: canCreate,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/requests/options');
			if (!data) throw new Error(error?.detail ?? 'The request form could not be loaded.');
			return data;
		}
	}));
	const mine = createQuery(() => ({
		queryKey: ['my-requests'],
		enabled: canCreate,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/me/requests');
			if (!data) throw new Error(error?.detail ?? 'Your requests could not be loaded.');
			return data;
		}
	}));
	const results = createQuery(() => ({
		queryKey: ['request-lookup', kind, term],
		enabled: canCreate && term !== '',
		retry: false,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/requests/lookup', {
				params: { query: { targetKind: kind, term } }
			});
			if (!data) throw new Error(error?.detail ?? error?.title ?? 'The search failed.');
			return data;
		}
	}));

	function choose(result: RequestLookupItem) {
		picked = result;
		dialogOpen = true;
	}
</script>

<svelte:head>
	<title>Request a title · Unseenarr</title>
</svelte:head>

{#if !canCreate}
	<NoAccess anyOf={['requests:create']} />
{:else}
	<p class="text-sm">
		<a class="underline underline-offset-4" href={resolve('my-requests')}>← My requests</a>
	</p>
	<div class="mt-2 flex flex-wrap items-center justify-between gap-2">
		<h1 class="text-2xl font-semibold">Request a title</h1>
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
	<p class="mt-1 text-sm text-muted-foreground">
		Find a title, choose a folder in one of your libraries and send it to an approver.
	</p>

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
			aria-label={kind === 'show' ? 'Search for a show to request' : 'Search for a movie to request'}
			bind:value={draft}
		/>
	</form>

	{#if options.isError}
		<p role="alert" class="mt-4 text-sm text-destructive">{options.error.message}</p>
	{/if}

	{#if created}
		<div role="status" class="mt-4 flex flex-wrap items-center gap-2 border bg-card p-3 text-sm">
			<span>
				Requested {created.title}{created.year ? ` (${created.year})` : ''}.
			</span>
			<Badge variant={requestStateBadgeVariant(created.state)}>
				{requestStateLabel(created.state)}
			</Badge>
			<a class="underline underline-offset-4" href={resolve('my-requests')}>View my requests</a>
		</div>
	{/if}

	{#if term === ''}
		<p class="mt-4 text-muted-foreground">
			Type a title to search for a {requestKindLabel(kind).toLowerCase()}.
		</p>
	{:else if results.isPending || results.isFetching}
		<p class="mt-4 text-muted-foreground">Searching…</p>
	{:else if results.isError}
		<p role="alert" class="mt-4 text-sm text-destructive">{results.error.message}</p>
	{:else if results.data.length === 0}
		<p class="mt-4 text-muted-foreground">No {requestKindLabel(kind).toLowerCase()} matches “{term}”.</p>
	{:else}
		<ul class="mt-4 grid gap-4">
			{#each results.data as result (result.tmdbId)}
				{@const poster = posterUrl(result.posterPath, 154)}
				{@const year = requestLookupYear(result)}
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
						<div class="mt-auto">
							<Button
								size="sm"
								disabled={!options.data}
								onclick={() => choose(result)}
							>
								Request
							</Button>
						</div>
					</div>
				</li>
			{/each}
		</ul>
	{/if}

	{#if picked && options.data}
		<RequestCreateDialog
			bind:open={dialogOpen}
			result={picked}
			options={options.data}
			existing={mine.data ?? []}
			oncreated={(request) => (created = request)}
		/>
	{/if}
{/if}
