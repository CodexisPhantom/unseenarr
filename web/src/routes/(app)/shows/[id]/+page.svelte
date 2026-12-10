<script lang="ts">
	import { page } from '$app/state';
	import { SvelteSet } from 'svelte/reactivity';
	import { resolve } from '$app/paths';
	import ChevronDownIcon from '@lucide/svelte/icons/chevron-down';
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import NoAccess from '#lib/components/no-access.svelte';
	import ShowMonitoredSwitch from '#lib/components/show-monitored-switch.svelte';
	import * as Select from '#lib/components/ui/select/index.js';
	import { Switch } from '#lib/components/ui/switch/index.js';
	import * as Table from '#lib/components/ui/table/index.js';
	import { formatDate, formatRuntime, posterUrl } from '#lib/library.js';
	import { session } from '#lib/session.svelte.js';
	import {
		defaultOpenSeason,
		episodeCode,
		isValidShowId,
		monitorNewItemsNames,
		monitoredEpisodes,
		seasonLabel,
		withEpisodeMonitored,
		withSeasonMonitored,
		type Show
	} from '#lib/shows.js';

	const id = $derived(Number(page.params.id));
	const validId = $derived(isValidShowId(id));
	const read = $derived(session.can('library:read'));
	const edit = $derived(session.can('library:edit'));

	const show = createQuery(() => ({
		queryKey: ['show', id],
		enabled: read && validId,
		retry: false,
		queryFn: async () => {
			const { data, error, response } = await api.GET('/api/v1/shows/{id}', {
				params: { path: { id } }
			});
			if (!data) {
				throw new Error(
					response.status === 404
						? 'This show is not in the library.'
						: (error?.detail ?? 'The show could not be loaded.')
				);
			}
			return data;
		}
	}));

	let failure = $state('');
	const openSeasons = new SvelteSet<number>();
	let openedFor = $state<number | null>(null);

	// Open the newest season the first time a show loads.
	$effect(() => {
		const current = show.data;
		if (!current || openedFor === current.id) return;
		openedFor = current.id;
		const first = defaultOpenSeason(current);
		openSeasons.clear();
		if (first !== null) openSeasons.add(first);
	});

	function toggleSeason(seasonNumber: number) {
		if (openSeasons.has(seasonNumber)) {
			openSeasons.delete(seasonNumber);
		} else {
			openSeasons.add(seasonNumber);
		}
	}

	const queryClient = useQueryClient();

	function patchShow(next: Show) {
		queryClient.setQueryData<Show>(['show', id], next);
		queryClient.setQueryData<Show[]>(['shows'], (list) =>
			list?.map((s) => (s.id === next.id ? next : s))
		);
	}

	function invalidateShow() {
		queryClient.invalidateQueries({ queryKey: ['show', id] });
		queryClient.invalidateQueries({ queryKey: ['shows'] });
	}

	const seasonToggle = createMutation(() => ({
		mutationFn: async (input: { seasonNumber: number; monitored: boolean }) => {
			const { data, error } = await api.PATCH('/api/v1/shows/{id}/seasons/{season_number}', {
				params: { path: { id, season_number: input.seasonNumber } },
				body: { monitored: input.monitored }
			});
			if (!data) throw new Error(error?.detail ?? error?.title ?? 'The season could not be updated.');
			return data;
		},
		onMutate: async (input) => {
			await queryClient.cancelQueries({ queryKey: ['show', id] });
			const previous = queryClient.getQueryData<Show>(['show', id]);
			if (previous) patchShow(withSeasonMonitored(previous, input.seasonNumber, input.monitored));
			return { previous };
		},
		onSuccess: (data) => patchShow(data),
		onError: (error, _input, context) => {
			if (context?.previous) patchShow(context.previous);
			failure = error.message;
		},
		onSettled: invalidateShow
	}));

	const episodeToggle = createMutation(() => ({
		mutationFn: async (input: { episodeId: number; monitored: boolean }) => {
			const { data, error } = await api.PATCH('/api/v1/shows/{id}/episodes/{episode_id}', {
				params: { path: { id, episode_id: input.episodeId } },
				body: { monitored: input.monitored }
			});
			if (!data) throw new Error(error?.detail ?? error?.title ?? 'The episode could not be updated.');
			return data;
		},
		onMutate: async (input) => {
			await queryClient.cancelQueries({ queryKey: ['show', id] });
			const previous = queryClient.getQueryData<Show>(['show', id]);
			if (previous) patchShow(withEpisodeMonitored(previous, input.episodeId, input.monitored));
			return { previous };
		},
		onSuccess: (data) => patchShow(data),
		onError: (error, _input, context) => {
			if (context?.previous) patchShow(context.previous);
			failure = error.message;
		},
		onSettled: invalidateShow
	}));

	const newItems = createMutation(() => ({
		mutationFn: async (monitorNewItems: string) => {
			const { data, error } = await api.PATCH('/api/v1/shows/{id}', {
				params: { path: { id } },
				body: { monitorNewItems }
			});
			if (!data) throw new Error(error?.detail ?? error?.title ?? 'The show could not be updated.');
			return data;
		},
		onMutate: async (monitorNewItems) => {
			await queryClient.cancelQueries({ queryKey: ['show', id] });
			const previous = queryClient.getQueryData<Show>(['show', id]);
			if (previous) patchShow({ ...previous, monitorNewItems });
			return { previous };
		},
		onSuccess: (data) => patchShow(data),
		onError: (error, _value, context) => {
			if (context?.previous) patchShow(context.previous);
			failure = error.message;
		},
		onSettled: invalidateShow
	}));
</script>

<svelte:head>
	<title>{show.data?.title ?? 'Show'} · Unseenarr</title>
</svelte:head>

{#if !read}
	<NoAccess anyOf={['library:read']} />
{:else}
	<p class="text-sm"><a class="underline" href={resolve('shows')}>← TV shows</a></p>

	{#if !validId}
		<p role="alert" class="mt-4 text-destructive">This show was not found</p>
	{:else if show.isPending}
		<p class="mt-4 text-muted-foreground">Loading…</p>
	{:else if show.isError}
		<p class="mt-4 text-destructive">{show.error.message}</p>
	{:else}
		{@const s = show.data}
		{@const poster = posterUrl(s.posterPath)}
		<div class="mt-4 flex flex-col gap-6 sm:flex-row">
			{#if poster}
				<img
					src={poster}
					alt={s.title}
					width="342"
					height="513"
					class="aspect-[2/3] w-48 shrink-0 self-start rounded-lg border object-cover"
				/>
			{/if}
			<div class="min-w-0 flex-1">
				<h1 class="text-2xl font-semibold">
					{s.title} <span class="font-normal text-muted-foreground">({s.year})</span>
				</h1>
				{#if s.originalTitle && s.originalTitle !== s.title}
					<p class="text-sm text-muted-foreground">{s.originalTitle}</p>
				{/if}
				{#if failure}
					<p role="alert" class="mt-2 text-sm text-destructive">{failure}</p>
				{/if}

				<dl class="mt-4 grid grid-cols-[auto_1fr] gap-x-6 gap-y-1 text-sm">
					<dt class="text-muted-foreground">Monitored</dt>
					<dd><ShowMonitoredSwitch show={s} onerror={(message) => (failure = message)} /></dd>
					<dt class="text-muted-foreground">Status</dt>
					<dd class="capitalize">{s.status}</dd>
					<dt class="text-muted-foreground">Network</dt>
					<dd>{s.network ?? '—'}</dd>
					<dt class="text-muted-foreground">Series type</dt>
					<dd class="capitalize">{s.seriesType}</dd>
					<dt class="text-muted-foreground">Runtime</dt>
					<dd>{formatRuntime(s.runtime)}</dd>
					<dt class="text-muted-foreground">New items</dt>
					<dd>
						{#if edit}
							<Select.Root
								type="single"
								value={s.monitorNewItems}
								onValueChange={(value) => newItems.mutate(value)}
							>
								<Select.Trigger class="w-52" aria-label="Monitor new items">
									{monitorNewItemsNames[s.monitorNewItems] ?? s.monitorNewItems}
								</Select.Trigger>
								<Select.Content>
									{#each Object.entries(monitorNewItemsNames) as [value, label] (value)}
										<Select.Item {value} {label} />
									{/each}
								</Select.Content>
							</Select.Root>
						{:else}
							{monitorNewItemsNames[s.monitorNewItems] ?? s.monitorNewItems}
						{/if}
					</dd>
					<dt class="text-muted-foreground">Folder</dt>
					<dd class="break-all"><code>{s.folderName}</code></dd>
				</dl>
				{#if s.overview}
					<p class="mt-4 max-w-prose text-sm">{s.overview}</p>
				{/if}
			</div>
		</div>

		<h2 class="mt-8 text-lg font-semibold">Seasons</h2>
		{#if s.seasons.length === 0}
			<p class="mt-2 text-muted-foreground">No seasons listed.</p>
		{:else}
			<div class="mt-2 grid gap-2">
				{#each s.seasons as season (season.seasonNumber)}
					{@const open = openSeasons.has(season.seasonNumber)}
					<section class="rounded-lg border">
						<div class="flex items-center justify-between gap-2 px-4 py-3">
							<button
								type="button"
								class="flex min-w-0 flex-1 items-center gap-2 text-left"
								aria-expanded={open}
								onclick={() => toggleSeason(season.seasonNumber)}
							>
								<ChevronDownIcon class={`size-4 shrink-0 transition-transform ${open ? 'rotate-180' : ''}`} />
								<span class="font-medium">{seasonLabel(season.seasonNumber)}</span>
								<span class="text-sm text-muted-foreground">
									{monitoredEpisodes(season)} of {season.episodes.length} monitored
								</span>
							</button>
							<Switch
								size="sm"
								aria-label={`Monitor ${seasonLabel(season.seasonNumber)} of ${s.title}`}
								checked={season.monitored}
								disabled={!edit}
								onCheckedChange={(on) =>
									seasonToggle.mutate({ seasonNumber: season.seasonNumber, monitored: on })}
							/>
						</div>
						{#if open}
							{#if season.episodes.length === 0}
								<p class="px-4 pb-3 text-sm text-muted-foreground">No episodes listed.</p>
							{:else}
								<Table.Root>
									<Table.Header>
										<Table.Row>
											<Table.Head>Episode</Table.Head>
											<Table.Head>Title</Table.Head>
											<Table.Head>Air date</Table.Head>
											<Table.Head>Runtime</Table.Head>
											<Table.Head class="text-end">Monitored</Table.Head>
										</Table.Row>
									</Table.Header>
									<Table.Body>
										{#each season.episodes as episode (episode.id)}
											<Table.Row>
												<Table.Cell class="whitespace-nowrap font-medium">
													{episodeCode(episode)}
												</Table.Cell>
												<Table.Cell>
													{episode.title}
													{#if episode.overview}
														<span class="line-clamp-2 text-xs text-muted-foreground">{episode.overview}</span>
													{/if}
												</Table.Cell>
												<Table.Cell class="whitespace-nowrap">{formatDate(episode.airDate)}</Table.Cell>
												<Table.Cell class="whitespace-nowrap">{formatRuntime(episode.runtime)}</Table.Cell>
												<Table.Cell class="text-end">
													<Switch
														size="sm"
														aria-label={`Monitor ${episodeCode(episode)} ${episode.title}`}
														checked={episode.monitored}
														disabled={!edit}
														onCheckedChange={(on) =>
															episodeToggle.mutate({ episodeId: episode.id, monitored: on })}
													/>
												</Table.Cell>
											</Table.Row>
										{/each}
									</Table.Body>
								</Table.Root>
							{/if}
						{/if}
					</section>
				{/each}
			</div>
		{/if}
	{/if}
{/if}
