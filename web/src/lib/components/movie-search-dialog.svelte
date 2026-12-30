<script lang="ts">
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
	import * as Tooltip from '#lib/components/ui/tooltip/index.js';
	import type { Movie } from '#lib/library.js';
	import {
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
		type Release,
		type SortDirection,
		type SortKey
	} from '#lib/releases.js';
	import { formatBytes } from '#lib/root-folders.js';
	import { session } from '#lib/session.svelte.js';

	type Choice = { id: number; name: string };

	let {
		open = $bindable(false),
		movie,
		profileNames
	}: {
		open: boolean;
		movie: Movie;
		/** The quality profiles of this movie, by movie profile id. */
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

	let profileId = $state(0);
	let qualityId = $state<number | null>(null);
	let sortKey = $state<SortKey | null>(null);
	let direction = $state<SortDirection>('asc');
	let grabbedIds = $state<string[]>([]);
	let grabFailures = $state<Record<string, string>>({});
	let grabbedTitle = $state('');

	const canGrab = $derived(session.can('release:grab'));

	// Start from the primary profile and the server's ranking each time the dialog opens.
	$effect(() => {
		if (!open) return;
		profileId = movie.profiles.find((profile) => profile.isPrimary)?.id ?? movie.profiles[0]?.id ?? 0;
		qualityId = null;
		sortKey = null;
		direction = 'asc';
		grabbedIds = [];
		grabFailures = {};
		grabbedTitle = '';
	});

	const search = createQuery(() => ({
		queryKey: ['movie', movie.id, 'releases', profileId],
		enabled: open && profileId !== 0,
		retry: false,
		gcTime: 0,
		refetchOnWindowFocus: false,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/movies/{id}/releases', {
				params: { path: { id: movie.id }, query: { profileId } }
			});
			if (!data) throw new Error(error?.detail ?? error?.title ?? 'The search failed.');
			return data;
		}
	}));

	const queryClient = useQueryClient();
	const grab = createMutation(() => ({
		mutationFn: async (release: Release) => {
			const { data, error, response } = await api.POST('/api/v1/releases/grab', {
				body: { id: release.id }
			});
			if (!data) throw new Error(grabProblemMessage(error, response.status));
			return data;
		},
		onSuccess: async (_data, release) => {
			if (!grabbedIds.includes(release.id)) grabbedIds = [...grabbedIds, release.id];
			grabFailures[release.id] = '';
			grabbedTitle = release.title;
			await queryClient.invalidateQueries({ queryKey: ['queue'] });
		},
		onError: (error, release) => {
			grabFailures[release.id] = error.message;
		}
	}));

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
			<Dialog.Title>Search releases for {movie.title}</Dialog.Title>
			<Dialog.Description>
				Every indexer answers. A rejected release shows why.{#if canGrab}
					Grabbing sends a release to a download client.{/if}
			</Dialog.Description>
		</Dialog.Header>

		<div class="flex flex-wrap items-end gap-4">
			{#if profileNames.length > 1}
				<div class="grid gap-2">
					<Label for="search-profile">Profile</Label>
					<Select.Root
						type="single"
						value={String(profileId)}
						onValueChange={(value) => {
							profileId = Number(value);
							qualityId = null;
						}}
					>
						<Select.Trigger id="search-profile" class="w-56">
							{profileNames.find((choice) => choice.id === profileId)?.name ?? ''}
						</Select.Trigger>
						<Select.Content>
							{#each profileNames as choice (choice.id)}
								<Select.Item value={String(choice.id)} label={choice.name} />
							{/each}
						</Select.Content>
					</Select.Root>
				</div>
			{/if}
			<div class="grid gap-2">
				<Label for="search-quality">Quality</Label>
				<Select.Root
					type="single"
					value={qualityId === null ? 'all' : String(qualityId)}
					onValueChange={(value) => (qualityId = value === 'all' ? null : Number(value))}
				>
					<Select.Trigger id="search-quality" class="w-56" disabled={qualities.length === 0}>
						{qualities.find((quality) => quality.id === qualityId)?.name ?? 'All qualities'}
					</Select.Trigger>
					<Select.Content>
						<Select.Item value="all" label="All qualities" />
						{#each qualities as quality (quality.id)}
							<Select.Item value={String(quality.id)} label={quality.name} />
						{/each}
					</Select.Content>
				</Select.Root>
			</div>
			<Button variant="outline" onclick={() => search.refetch()} disabled={search.isFetching}>
				Search again
			</Button>
		</div>

		{#if search.isError}
			<p role="alert" class="text-sm text-destructive">{search.error.message}</p>
		{/if}
		{#if search.data && search.data.indexerErrors.length > 0}
			<ul role="alert" class="grid gap-1 rounded-md border border-destructive/40 p-3 text-sm text-destructive">
				{#each search.data.indexerErrors as problem (problem.indexerId)}
					<li><strong>{problem.indexerName}</strong>: {problem.message}</li>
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
			<Tooltip.Provider>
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
									<div class="mt-1 flex flex-wrap gap-1">
										{#if !release.accepted}
											<Tooltip.Root>
												<Tooltip.Trigger>
													{#snippet child({ props })}
														<Badge variant="destructive" {...props} tabindex={0}>Rejected</Badge>
													{/snippet}
												</Tooltip.Trigger>
												<Tooltip.Content class="whitespace-pre-line">
													{rejectionText(release)}
												</Tooltip.Content>
											</Tooltip.Root>
										{/if}
										{#each release.customFormats as format (format.name)}
											<Badge variant="secondary">{format.name} {formatScore(format.score)}</Badge>
										{/each}
									</div>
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
										{#if !release.accepted}
											<p class="mt-1 text-xs text-muted-foreground">Rejected</p>
										{/if}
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
			</Tooltip.Provider>
		{/if}
	</Dialog.Content>
</Dialog.Root>
