<script lang="ts">
	import { untrack } from 'svelte';
	import ArrowDownIcon from '@lucide/svelte/icons/arrow-down';
	import ArrowUpIcon from '@lucide/svelte/icons/arrow-up';
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import * as Dialog from '#lib/components/ui/dialog/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import * as Select from '#lib/components/ui/select/index.js';
	import * as Table from '#lib/components/ui/table/index.js';
	import {
		availableAgainText,
		filterByQuality,
		formatAge,
		formatScore,
		grabLabel,
		grabProblemMessage,
		isGrabDisabled,
		otherSources,
		qualityChoices,
		rejectionText,
		sortReleases,
		type SortDirection,
		type SortKey,
		type TvRelease
	} from '#lib/releases.js';
	import { formatBytes } from '#lib/root-folders.js';
	import { session } from '#lib/session.svelte.js';
	import type { Show, TvSearchTarget } from '#lib/shows.js';

	type Choice = { id: number; name: string };

	let {
		open = $bindable(false),
		show,
		target,
		profileNames
	}: {
		open: boolean;
		show: Show;
		target: TvSearchTarget;
		/** The show quality profiles, by quality profile id. */
		profileNames: readonly Choice[];
	} = $props();

	const columns: { key: SortKey; label: string; end?: boolean }[] = [
		{ key: 'title', label: 'Title' },
		{ key: 'indexer', label: 'Indexer' },
		{ key: 'quality', label: 'Quality' },
		{ key: 'size', label: 'Size', end: true },
		{ key: 'seeders', label: 'Seeders', end: true },
		{ key: 'age', label: 'Age', end: true },
		{ key: 'score', label: 'Score', end: true }
	];

	let profileId = $state<number | null>(null);
	let qualityId = $state<number | null>(null);
	let sortKey = $state<SortKey | null>(null);
	let direction = $state<SortDirection>('asc');
	let grabbedIds = $state<string[]>([]);
	let grabFailures = $state<Record<string, string>>({});
	let grabbedTitle = $state('');

	const canGrab = $derived(session.can('release:grab'));
	const defaultProfileId = $derived(
		show.profiles.find((profile) => profile.isPrimary)?.qualityProfileId ??
			show.profiles[0]?.qualityProfileId ??
			null
	);
	const ready = $derived(profileId !== null || defaultProfileId === null);
	let searchGeneration = 0;

	const search = createQuery(() => ({
		queryKey: [
			'show',
			show.id,
			'releases',
			target.kind,
			target.kind === 'episode' ? target.episodeId : target.seasonNumber,
			profileId
		],
		enabled: open && ready,
		retry: false,
		gcTime: 0,
		refetchOnWindowFocus: false,
		queryFn: async () => {
			const query = profileId === null ? {} : { profileId };
			if (target.kind === 'episode') {
				const { data, error } = await api.GET('/api/v1/episodes/{episode_id}/releases', {
					params: { path: { episode_id: target.episodeId }, query }
				});
				if (!data) throw new Error(error?.detail ?? error?.title ?? 'The search failed.');
				return data;
			}
			const { data, error } = await api.GET('/api/v1/shows/{id}/seasons/{season_number}/releases', {
				params: { path: { id: show.id, season_number: target.seasonNumber }, query }
			});
			if (!data) throw new Error(error?.detail ?? error?.title ?? 'The search failed.');
			return data;
		}
	}));

	const queryClient = useQueryClient();
	const grab = createMutation(() => ({
		mutationFn: async (release: TvRelease) => {
			const { data, error, response } = await api.POST('/api/v1/releases/grab', {
				body: { id: release.id }
			});
			if (!data) throw new Error(grabProblemMessage(error, response.status));
			return data;
		},
		onMutate: () => ({ generation: searchGeneration }),
		onSuccess: async (_data, release, context) => {
			if (!context || context.generation !== searchGeneration) return;
			if (!grabbedIds.includes(release.id)) grabbedIds = [...grabbedIds, release.id];
			grabFailures[release.id] = '';
			grabbedTitle = release.title;
			await queryClient.invalidateQueries({ queryKey: ['queue'] });
		},
		onError: (error, release, context) => {
			if (!context || context.generation !== searchGeneration) return;
			grabFailures[release.id] = error.message;
		}
	}));

	function resetGrabState() {
		searchGeneration += 1;
		grabbedIds = [];
		grabFailures = {};
		grabbedTitle = '';
		grab.reset();
	}

	// Start from the primary profile and the server's ranking each time the
	// dialog opens or its target changes. A background show refetch keeps the state.
	$effect(() => {
		if (!open) {
			profileId = null;
			return;
		}
		const targetKey =
			target.kind === 'episode' ? `episode:${target.episodeId}` : `season:${target.seasonNumber}`;
		void targetKey;
		untrack(() => {
			profileId = defaultProfileId;
			qualityId = null;
			sortKey = null;
			direction = 'asc';
			resetGrabState();
		});
	});

	function chooseProfile(value: string) {
		const next = Number(value);
		if (next === profileId) return;
		profileId = next;
		qualityId = null;
		resetGrabState();
	}

	const qualities = $derived(qualityChoices(search.data?.releases ?? []));
	const rows = $derived(
		sortReleases(filterByQuality(search.data?.releases ?? [], qualityId), sortKey, direction)
	);

	function sortBy(key: SortKey) {
		if (sortKey !== key) {
			sortKey = key;
			direction = key === 'title' || key === 'indexer' ? 'asc' : 'desc';
		} else if (direction === 'desc' && key !== 'title' && key !== 'indexer') {
			direction = 'asc';
		} else if (direction === 'asc' && (key === 'title' || key === 'indexer')) {
			direction = 'desc';
		} else {
			sortKey = null;
		}
	}

	function ariaSort(key: SortKey) {
		if (sortKey !== key) return 'none';
		return direction === 'asc' ? 'ascending' : 'descending';
	}
</script>

<Dialog.Root bind:open>
	<Dialog.Content class="max-h-[90svh] overflow-y-auto sm:max-w-6xl">
		<Dialog.Header>
			<Dialog.Title>Search releases for {target.label}</Dialog.Title>
			<Dialog.Description>
				Every indexer answers. A rejected release shows why.{#if canGrab}
					Grabbing sends a release to a download client.{/if}
			</Dialog.Description>
		</Dialog.Header>

		<div class="flex flex-wrap items-end gap-4">
			{#if profileNames.length > 1}
				<div class="grid gap-2">
					<Label for="tv-search-profile">Profile</Label>
					<Select.Root
						type="single"
						value={profileId === null ? '' : String(profileId)}
						onValueChange={chooseProfile}
					>
						<Select.Trigger
							id="tv-search-profile"
							class="w-56"
							disabled={grab.isPending}
						>
							{profileNames.find((choice) => choice.id === profileId)?.name ?? ''}
						</Select.Trigger>
						<Select.Content>
							<Select.Group>
								{#each profileNames as choice (choice.id)}
									<Select.Item value={String(choice.id)} label={choice.name} />
								{/each}
							</Select.Group>
						</Select.Content>
					</Select.Root>
				</div>
			{/if}
			<div class="grid gap-2">
				<Label for="tv-search-quality">Quality</Label>
				<Select.Root
					type="single"
					value={qualityId === null ? 'all' : String(qualityId)}
					onValueChange={(value) => (qualityId = value === 'all' ? null : Number(value))}
				>
					<Select.Trigger id="tv-search-quality" class="w-56" disabled={qualities.length === 0}>
						{qualities.find((quality) => quality.id === qualityId)?.name ?? 'All qualities'}
					</Select.Trigger>
					<Select.Content>
						<Select.Group>
							<Select.Item value="all" label="All qualities" />
							{#each qualities as quality (quality.id)}
								<Select.Item value={String(quality.id)} label={quality.name} />
							{/each}
						</Select.Group>
					</Select.Content>
				</Select.Root>
			</div>
			<Button
				variant="outline"
				onclick={() => {
					resetGrabState();
					search.refetch();
				}}
				disabled={search.isFetching || grab.isPending}
			>
				Search again
			</Button>
		</div>

		{#if search.isError}
			<p role="alert" class="text-sm text-destructive">{search.error.message}</p>
		{/if}
		{#if search.data && search.data.indexerErrors.length > 0}
			<ul role="alert" class="grid gap-1 rounded-md border border-destructive/40 p-3 text-sm text-destructive">
				{#each search.data.indexerErrors as problem (problem.indexerId)}
					<li>
						<strong>{problem.indexerName}</strong>: {problem.message}
						{#if problem.availableAgain}
							<span class="block text-xs">
								Available again {availableAgainText(problem.availableAgain)}
							</span>
						{/if}
					</li>
				{/each}
			</ul>
		{/if}

		{#if grabbedTitle}
			<p role="status" class="text-sm text-muted-foreground">
				Grabbed {grabbedTitle}. Track it in Activity.
			</p>
		{/if}

		{#if search.isFetching}
			<p class="text-sm text-muted-foreground">Searching…</p>
		{:else if search.data}
			<Table.Root>
				<Table.Header>
					<Table.Row>
						{#each columns as column (column.key)}
							<Table.Head class={column.end ? 'text-end' : ''} aria-sort={ariaSort(column.key)}>
								<Button
									variant="ghost"
									size="xs"
									class="-mx-2"
									onclick={() => sortBy(column.key)}
								>
									{column.label}
									{#if sortKey === column.key}
										{#if direction === 'asc'}<ArrowUpIcon />{:else}<ArrowDownIcon />{/if}
									{/if}
								</Button>
							</Table.Head>
						{/each}
						{#if canGrab}
							<Table.Head><span class="sr-only">Grab</span></Table.Head>
						{/if}
					</Table.Row>
				</Table.Header>
				<Table.Body>
					{#each rows as release (release.id)}
						{@const others = otherSources(release)}
						<Table.Row class={release.accepted ? '' : 'opacity-60'}>
							<Table.Cell class="max-w-md whitespace-normal break-all">
								{release.title}
								{#if !release.accepted}
									<div class="mt-1 flex flex-wrap gap-1">
										<Badge variant="destructive">Rejected</Badge>
									</div>
									{#if release.rejections.length > 0}
										<p class="mt-1 whitespace-pre-line text-xs text-destructive">
											{rejectionText(release)}
										</p>
									{/if}
								{/if}
								{#if grabFailures[release.id]}
									<p role="alert" class="mt-1 text-xs text-destructive">
										{grabFailures[release.id]}
									</p>
								{/if}
							</Table.Cell>
							<Table.Cell>
								{release.indexerName}
								{#if others.length > 0}
									<ul class="mt-1 grid gap-1 text-xs text-muted-foreground">
										{#each others as source (source.id)}
											<li>
												<div class="flex flex-wrap items-center gap-1">
													<span>Also on {source.indexerName}</span>
													{#if !source.accepted}
														<Badge variant="destructive" class="px-1 py-0 text-[10px]">
															Rejected
														</Badge>
													{/if}
												</div>
												{#if !source.accepted && source.rejections.length > 0}
													<p class="whitespace-pre-line text-destructive">
														{rejectionText(source)}
													</p>
												{/if}
											</li>
										{/each}
									</ul>
								{/if}
							</Table.Cell>
							<Table.Cell>{release.qualityName}</Table.Cell>
							<Table.Cell class="text-end">{formatBytes(release.size)}</Table.Cell>
							<Table.Cell class="text-end">{release.seeders ?? '—'}</Table.Cell>
							<Table.Cell class="text-end">{formatAge(release.ageHours)}</Table.Cell>
							<Table.Cell class="text-end">{formatScore(release.score.customFormatScore)}</Table.Cell>
							{#if canGrab}
								<Table.Cell class="text-end">
									{@const grabbed = grabbedIds.includes(release.id)}
									<Button
										size="xs"
										disabled={isGrabDisabled(release, grabbed, grab.isPending)}
										aria-label={`Grab ${release.title}`}
										onclick={() => {
											grabFailures[release.id] = '';
											grab.mutate(release);
										}}
									>
										{grabLabel(grabbed, grab.isPending && grab.variables?.id === release.id)}
									</Button>
								</Table.Cell>
							{/if}
						</Table.Row>
					{:else}
						<Table.Row>
							<Table.Cell
								colspan={columns.length + (canGrab ? 1 : 0)}
								class="text-center text-muted-foreground"
							>
								{qualityId === null ? 'No release found.' : 'No release of this quality.'}
							</Table.Cell>
						</Table.Row>
					{/each}
				</Table.Body>
			</Table.Root>
		{/if}
	</Dialog.Content>
</Dialog.Root>
