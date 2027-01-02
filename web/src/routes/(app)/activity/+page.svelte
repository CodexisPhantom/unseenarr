<script lang="ts">
	import { resolve } from '$app/paths';
	import {
		createMutation,
		createQuery,
		keepPreviousData,
		useQueryClient
	} from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import { pageCount } from '#lib/audit.js';
	import {
		blocklistDate,
		blocklistReason,
		blocklistTitle,
		blocklistYear,
		canManageBlocklist,
		sortBlocklist,
		type BlocklistItem
	} from '#lib/blocklist.js';
	import {
		eventBadgeVariant,
		eventLabel,
		historyDate,
		historyDetail,
		historyRelease,
		historyTitle
	} from '#lib/history.js';
	import NoAccess from '#lib/components/no-access.svelte';
	import QueueMatchDialog from '#lib/components/queue-match-dialog.svelte';
	import QueueMatchShowDialog from '#lib/components/queue-match-show-dialog.svelte';
	import QueueRemoveDialog from '#lib/components/queue-remove-dialog.svelte';
	import * as AlertDialog from '#lib/components/ui/alert-dialog/index.js';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import * as Table from '#lib/components/ui/table/index.js';
	import {
		crossSeedReason,
		crossSeedStateBadgeVariant,
		crossSeedStateLabel
	} from '#lib/cross-seed.js';
	import { qualityName } from '#lib/profiles.js';
	import {
		canMatchToMovie,
		canMatchToShow,
		canShowMatchAction,
		formatEta,
		formatSpeed,
		failureReasonLabel,
		progressPercent,
		stateBadgeVariant,
		stateLabel,
		type QueueItem
	} from '#lib/queue.js';
	import { formatBytes } from '#lib/root-folders.js';
	import { session } from '#lib/session.svelte.js';

	const read = $derived(session.can('queue:read'));
	const manage = $derived(canManageBlocklist(session.me?.permissions ?? []));
	const canMatch = $derived(canShowMatchAction(session.me?.permissions ?? []));

	const queue = createQuery(() => ({
		queryKey: ['queue'],
		enabled: read,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/queue');
			if (!data) throw new Error(error?.detail ?? 'The activity queue could not be loaded.');
			return data;
		}
	}));

	const queryClient = useQueryClient();
	const retry = createMutation(() => ({
		mutationFn: async (item: QueueItem) => {
			const { data, error } = await api.POST('/api/v1/queue/{id}/retry', {
				params: { path: { id: item.id } }
			});
			if (!data) throw new Error(error?.detail ?? 'The import could not be retried.');
			return data;
		},
		onSettled: async () => {
			await queryClient.invalidateQueries({ queryKey: ['queue'] });
		}
	}));

	const blocklist = createQuery(() => ({
		queryKey: ['blocklist'],
		enabled: manage,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/blocklist');
			if (!data) throw new Error(error?.detail ?? 'The blocklist could not be loaded.');
			return data;
		}
	}));

	const blocklistRows = $derived(blocklist.data ? sortBlocklist(blocklist.data) : []);

	const unblock = createMutation(() => ({
		mutationFn: async (item: BlocklistItem) => {
			const { error } = await api.DELETE('/api/v1/blocklist/{id}', {
				params: { path: { id: item.id } }
			});
			if (error) {
				throw new Error(error.detail ?? 'The release could not be removed from the blocklist.');
			}
		},
		onSettled: async () => {
			await queryClient.invalidateQueries({ queryKey: ['blocklist'] });
		}
	}));

	const HISTORY_PAGE_SIZE = 50;

	let historyPage = $state(1);
	let historyEvent = $state('');

	const history = createQuery(() => ({
		queryKey: ['history', historyPage, historyEvent],
		enabled: read,
		placeholderData: keepPreviousData,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/history', {
				params: {
					query: {
						page: historyPage,
						pageSize: HISTORY_PAGE_SIZE,
						event: historyEvent || undefined
					}
				}
			});
			if (!data) throw new Error(error?.detail ?? 'The history could not be loaded.');
			return data;
		}
	}));

	const historyPages = $derived(pageCount(history.data?.total ?? 0, HISTORY_PAGE_SIZE));

	/** A new event filter starts on the first page. */
	function historyFiltered(event: string) {
		historyEvent = event;
		historyPage = 1;
	}

	let removing = $state<QueueItem | null>(null);
	let removeOpen = $state(false);
	let matching = $state<QueueItem | null>(null);
	let matchOpen = $state(false);
	let matchingShow = $state<QueueItem | null>(null);
	let matchShowOpen = $state(false);
	let unblocking = $state<BlocklistItem | null>(null);

	function openRemove(item: QueueItem) {
		removing = item;
		removeOpen = true;
	}

	function openMatch(item: QueueItem) {
		matching = item;
		matchOpen = true;
	}

	function openShowMatch(item: QueueItem) {
		matchingShow = item;
		matchShowOpen = true;
	}
</script>

<svelte:head>
	<title>Activity · Unseenarr</title>
</svelte:head>

{#if !read}
	<NoAccess anyOf={['queue:read']} />
{:else}
	<div class="flex flex-wrap items-center justify-between gap-2">
		<h1 class="text-2xl font-semibold">
			Activity
			{#if queue.data}
				<span class="text-base font-normal text-muted-foreground">
					{queue.data.length === 1 ? '1 active download' : `${queue.data.length} active downloads`}
				</span>
			{/if}
		</h1>
	</div>

	{#if retry.isError}
		<p role="alert" class="mt-4 text-destructive">{retry.error.message}</p>
	{/if}

	{#if queue.isPending}
		<p class="mt-4 text-muted-foreground">Loading…</p>
	{:else if queue.isError}
		<p role="alert" class="mt-4 text-destructive">{queue.error.message}</p>
	{:else if queue.data.length === 0}
		<p class="mt-4 text-muted-foreground">No active downloads.</p>
	{:else}
		<Table.Root class="mt-4">
			<Table.Header>
				<Table.Row>
					<Table.Head>Title</Table.Head>
					<Table.Head>Release</Table.Head>
					<Table.Head>Client</Table.Head>
					<Table.Head class="w-44">Progress</Table.Head>
					<Table.Head class="text-end">Speed</Table.Head>
					<Table.Head class="text-end">ETA</Table.Head>
					<Table.Head>State</Table.Head>
					{#if manage}
						<Table.Head class="text-end">Actions</Table.Head>
					{/if}
				</Table.Row>
			</Table.Header>
			<Table.Body>
				{#each queue.data as item (item.id)}
					{@const percent = progressPercent(item.progress)}
					{@const title = item.showTitle ?? item.movieTitle ?? ''}
					<Table.Row>
						<Table.Cell class="font-medium">
							{#if item.movieId !== null}
								<a
									class="underline-offset-4 hover:underline"
									href={resolve('/(app)/library/[id]', { id: String(item.movieId) })}
								>
									{title}
								</a>
								<span class="text-xs text-muted-foreground">({item.movieYear})</span>
							{:else}
								{title}
							{/if}
						</Table.Cell>
						<Table.Cell class="max-w-xs">
							<div class="truncate" title={item.releaseTitle}>{item.releaseTitle}</div>
							<div class="mt-0.5 flex items-center gap-1.5 text-xs text-muted-foreground">
								<Badge variant="outline" class="text-xs">{qualityName(item.qualityId)}</Badge>
								<span>{formatBytes(item.size)}</span>
							</div>
						</Table.Cell>
						<Table.Cell>{item.downloadClientName ?? '—'}</Table.Cell>
						<Table.Cell>
							<div class="flex items-center gap-2">
								<div
									class="h-2 flex-1 overflow-hidden rounded-full bg-secondary"
									role="progressbar"
									aria-label={`Progress for ${title}`}
									aria-valuemin={0}
									aria-valuemax={100}
									aria-valuenow={percent}
								>
									<div
										class="h-full bg-primary transition-[width] duration-300"
										style:width={`${percent}%`}
									></div>
								</div>
								<span class="w-10 text-end text-xs tabular-nums text-muted-foreground">
									{percent}%
								</span>
							</div>
						</Table.Cell>
						<Table.Cell class="text-end tabular-nums">{formatSpeed(item.speed)}</Table.Cell>
						<Table.Cell class="text-end tabular-nums">{formatEta(item.eta)}</Table.Cell>
						<Table.Cell>
							<Badge variant={stateBadgeVariant(item.state)}>{stateLabel(item.state)}</Badge>
							{#if item.error}
								<p class="mt-1 max-w-xs truncate text-xs text-destructive" title={item.error}>
									{item.error}
								</p>
							{/if}
							{#if item.failureReason}
								<p class="mt-1 max-w-xs text-xs text-muted-foreground">
									{failureReasonLabel(item.failureReason)}
								</p>
							{/if}
						</Table.Cell>
						{#if manage}
							<Table.Cell class="text-end">
								<div class="flex flex-wrap items-center justify-end gap-2">
									{#if item.state === 'importFailed'}
										<Button
											variant="outline"
											size="sm"
											disabled={retry.isPending}
											onclick={() => retry.mutate(item)}
										>
											Retry
										</Button>
									{/if}
									{#if canMatch && canMatchToMovie(item)}
										<Button variant="outline" size="sm" onclick={() => openMatch(item)}>
											Match to movie
										</Button>
									{/if}
									{#if canMatch && canMatchToShow(item)}
										<Button variant="outline" size="sm" onclick={() => openShowMatch(item)}>
											Match files
										</Button>
									{/if}
									<Button variant="outline" size="sm" onclick={() => openRemove(item)}>
										Remove
									</Button>
								</div>
							</Table.Cell>
						{/if}
					</Table.Row>
					{#if item.relatedCrossSeeds.length > 0}
						<Table.Row class="bg-muted/30">
							<Table.Cell colspan={manage ? 8 : 7}>
								<div class="flex flex-col gap-1 ps-4">
									<span class="text-xs font-medium text-muted-foreground">
										Related cross-seeds
									</span>
									{#each item.relatedCrossSeeds as related (`cross-${related.id}`)}
										<div class="flex flex-wrap items-center gap-2 text-xs">
											<span class="font-medium">{related.releaseTitle}</span>
											<span class="text-muted-foreground">{related.indexerName}</span>
											<Badge variant={crossSeedStateBadgeVariant(related.state)}>
												{crossSeedStateLabel(related.state)}
											</Badge>
											{#if related.reason || related.state === 'rejected'}
												<span class="text-muted-foreground">
													{crossSeedReason({ state: related.state, reason: related.reason })}
												</span>
											{/if}
										</div>
									{/each}
								</div>
							</Table.Cell>
						</Table.Row>
					{/if}
				{/each}
			</Table.Body>
		</Table.Root>
	{/if}

	<section class="mt-10" aria-labelledby="history-heading">
		<h2 id="history-heading" class="text-xl font-semibold">
			History
			{#if history.data}
				<span class="text-sm font-normal text-muted-foreground">
					{history.data.total === 1 ? '1 event' : `${history.data.total} events`}
				</span>
			{/if}
		</h2>
		<p class="mt-1 text-sm text-muted-foreground">
			Grabbed, imported, failed, blocklisted and deleted files, newest first.
		</p>

		<div class="mt-4 flex flex-wrap items-end gap-3">
			<label class="text-sm" for="history-event">
				<span class="block text-muted-foreground">Event</span>
			</label>
			<select
				id="history-event"
				class="h-9 rounded-md border border-input bg-background px-3 text-sm"
				value={historyEvent}
				onchange={(event) => historyFiltered(event.currentTarget.value)}
			>
				<option value="">All events</option>
				<option value="grabbed">Grabbed</option>
				<option value="imported">Imported</option>
				<option value="failed">Failed</option>
				<option value="blocklisted">Blocklisted</option>
				<option value="deleted">Deleted</option>
			</select>
		</div>

		{#if history.isPending}
			<p class="mt-4 text-muted-foreground">Loading…</p>
		{:else if history.isError}
			<p role="alert" class="mt-4 text-destructive">{history.error.message}</p>
		{:else if history.data.items.length === 0}
			<p class="mt-4 text-muted-foreground">No history entries.</p>
		{:else}
			<Table.Root class="mt-4">
				<Table.Header>
					<Table.Row>
						<Table.Head class="w-36">When</Table.Head>
						<Table.Head>Title</Table.Head>
						<Table.Head>Event</Table.Head>
						<Table.Head>Release</Table.Head>
						<Table.Head>Details</Table.Head>
					</Table.Row>
				</Table.Header>
				<Table.Body>
					{#each history.data.items as item (item.id)}
						<Table.Row>
							<Table.Cell class="whitespace-nowrap tabular-nums">
								{historyDate(item.createdAt)}
							</Table.Cell>
							<Table.Cell class="font-medium">
								{#if item.movieId !== null}
									<a
										class="underline-offset-4 hover:underline"
										href={resolve('/(app)/library/[id]', { id: String(item.movieId) })}
									>
										{historyTitle(item)}
									</a>
									{#if item.movieYear !== null}
										<span class="text-xs text-muted-foreground">({item.movieYear})</span>
									{/if}
								{:else}
									{historyTitle(item)}
								{/if}
							</Table.Cell>
							<Table.Cell>
								<Badge variant={eventBadgeVariant(item.event)}>{eventLabel(item.event)}</Badge>
							</Table.Cell>
							<Table.Cell class="max-w-xs">
								{#if historyRelease(item)}
									<div class="truncate" title={historyRelease(item) ?? undefined}>
										{historyRelease(item)}
									</div>
								{:else}
									—
								{/if}
							</Table.Cell>
							<Table.Cell class="max-w-xs">
								{#if historyDetail(item)}
									<div class="truncate" title={historyDetail(item) ?? undefined}>
										{historyDetail(item)}
									</div>
								{:else}
									—
								{/if}
							</Table.Cell>
						</Table.Row>
					{/each}
				</Table.Body>
			</Table.Root>
			<div class="mt-4 flex items-center gap-3 text-sm">
				<Button
					variant="outline"
					size="sm"
					disabled={historyPage <= 1}
					onclick={() => (historyPage -= 1)}
				>
					Previous
				</Button>
				<span>Page {historyPage} of {historyPages}</span>
				<Button
					variant="outline"
					size="sm"
					disabled={historyPage >= historyPages}
					onclick={() => (historyPage += 1)}
				>
					Next
				</Button>
			</div>
		{/if}
	</section>

	{#if manage}
		<section class="mt-10" aria-labelledby="blocklist-heading">
			<h2 id="blocklist-heading" class="text-xl font-semibold">
				Blocklist
				{#if blocklist.data}
					<span class="text-sm font-normal text-muted-foreground">
						{blocklist.data.length === 1
							? '1 rejected release'
							: `${blocklist.data.length} rejected releases`}
					</span>
				{/if}
			</h2>
			<p class="mt-1 text-sm text-muted-foreground">
				Releases that failed stay out of searches until removed here.
			</p>

			{#if unblock.isError}
				<p role="alert" class="mt-4 text-destructive">{unblock.error.message}</p>
			{/if}

			{#if blocklist.isPending}
				<p class="mt-4 text-muted-foreground">Loading…</p>
			{:else if blocklist.isError}
				<p role="alert" class="mt-4 text-destructive">{blocklist.error.message}</p>
			{:else if blocklistRows.length === 0}
				<p class="mt-4 text-muted-foreground">No releases are blocked.</p>
			{:else}
				<Table.Root class="mt-4">
					<Table.Header>
						<Table.Row>
							<Table.Head>Title</Table.Head>
							<Table.Head>Release</Table.Head>
							<Table.Head>Reason</Table.Head>
							<Table.Head class="w-28">Added</Table.Head>
							<Table.Head class="text-end">Actions</Table.Head>
						</Table.Row>
					</Table.Header>
					<Table.Body>
						{#each blocklistRows as item (item.id)}
							<Table.Row>
								<Table.Cell class="font-medium">
									{#if item.movieId != null}
										<a
											class="underline-offset-4 hover:underline"
											href={resolve('/(app)/library/[id]', { id: String(item.movieId) })}
										>
											{blocklistTitle(item)}
										</a>
									{:else if item.showId != null}
										<a
											class="underline-offset-4 hover:underline"
											href={resolve('/(app)/shows/[id]', { id: String(item.showId) })}
										>
											{blocklistTitle(item)}
										</a>
									{:else}
										{blocklistTitle(item)}
									{/if}
									{#if blocklistYear(item) != null}
										<span class="text-xs text-muted-foreground">({blocklistYear(item)})</span>
									{/if}
								</Table.Cell>
								<Table.Cell class="max-w-xs">
									<div class="truncate" title={item.releaseTitle}>{item.releaseTitle}</div>
								</Table.Cell>
								<Table.Cell class="max-w-xs">
									<div class="truncate" title={blocklistReason(item.reason)}>
										{blocklistReason(item.reason)}
									</div>
								</Table.Cell>
								<Table.Cell class="tabular-nums">{blocklistDate(item.createdAt)}</Table.Cell>
								<Table.Cell class="text-end">
									<Button
										variant="outline"
										size="sm"
										disabled={unblock.isPending}
										onclick={() => (unblocking = item)}
									>
										Remove
									</Button>
								</Table.Cell>
							</Table.Row>
						{/each}
					</Table.Body>
				</Table.Root>
			{/if}
		</section>
	{/if}

	{#if manage}
		<QueueRemoveDialog bind:open={removeOpen} item={removing} />
		{#if canMatch}
			<QueueMatchDialog bind:open={matchOpen} item={matching} />
			<QueueMatchShowDialog bind:open={matchShowOpen} item={matchingShow} />
		{/if}
		<AlertDialog.Root
			open={unblocking !== null}
			onOpenChange={(open) => !open && (unblocking = null)}
		>
			<AlertDialog.Content>
				<AlertDialog.Header>
					<AlertDialog.Title>Remove this release from the blocklist?</AlertDialog.Title>
					<AlertDialog.Description>
						{#if unblocking}
							<code class="break-all">{unblocking.releaseTitle}</code> becomes a candidate for
							{blocklistTitle(unblocking)} ({blocklistYear(unblocking)}) again.
						{/if}
					</AlertDialog.Description>
				</AlertDialog.Header>
				<AlertDialog.Footer>
					<AlertDialog.Cancel>Cancel</AlertDialog.Cancel>
					<AlertDialog.Action
						onclick={() => {
							if (unblocking) unblock.mutate(unblocking);
							unblocking = null;
						}}
					>
						Remove
					</AlertDialog.Action>
				</AlertDialog.Footer>
			</AlertDialog.Content>
		</AlertDialog.Root>
	{/if}
{/if}
