<script lang="ts">
	import { resolve } from '$app/paths';
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import * as Table from '#lib/components/ui/table/index.js';
	import {
		crossSeedItemTitle,
		crossSeedMatchKindLabel,
		crossSeedReason,
		crossSeedSourceTitle,
		crossSeedStateBadgeVariant,
		crossSeedStateLabel
	} from '#lib/cross-seed.js';
	import { session } from '#lib/session.svelte.js';

	const canScan = $derived(session.can('system:tasks'));

	const matches = createQuery(() => ({
		queryKey: ['cross-seed-matches'],
		refetchInterval: 30_000,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/cross-seeds');
			if (!data) throw new Error(error?.detail ?? 'The cross-seed matches could not be loaded.');
			return data;
		}
	}));

	const sources = createQuery(() => ({
		queryKey: ['cross-seed-sources'],
		refetchInterval: 30_000,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/cross-seeds/sources');
			if (!data) throw new Error(error?.detail ?? 'The cross-seed sources could not be loaded.');
			return data;
		}
	}));

	let failure = $state('');
	let notice = $state('');

	const queryClient = useQueryClient();
	const scan = createMutation(() => ({
		mutationFn: async (downloadId: number | null) => {
			const body = downloadId === null ? {} : { downloadId };
			const { data, error } = await api.POST('/api/v1/cross-seeds/scan', { body });
			if (!data) throw new Error(error?.detail ?? 'The cross-seed scan could not run.');
			return data;
		},
		onSuccess: (result) => {
			failure = '';
			const count = result.scanned;
			notice = `Scanned ${count} ${count === 1 ? 'download' : 'downloads'}.`;
		},
		onError: (error) => {
			notice = '';
			failure = error.message || 'The cross-seed scan could not run.';
		},
		onSettled: async () => {
			await Promise.all([
				queryClient.invalidateQueries({ queryKey: ['cross-seed-matches'] }),
				queryClient.invalidateQueries({ queryKey: ['cross-seed-sources'] }),
				queryClient.invalidateQueries({ queryKey: ['queue'] }),
				queryClient.invalidateQueries({ queryKey: ['seeding'] }),
				queryClient.invalidateQueries({ queryKey: ['tasks'] })
			]);
		}
	}));

	function scanning(downloadId: number | null): boolean {
		return scan.isPending && scan.variables === downloadId;
	}

	function timeText(value: string | null | undefined): string {
		if (!value) return 'Never';
		const parsed = new Date(value);
		if (Number.isNaN(parsed.getTime())) return value;
		return parsed.toLocaleString();
	}
</script>

<section aria-labelledby="cross-seed-results-title">
	<div class="flex flex-wrap items-start justify-between gap-3">
		<div>
			<h2 id="cross-seed-results-title" class="text-lg font-semibold">Results</h2>
			<p class="mt-1 max-w-3xl text-sm text-muted-foreground">
				Matches found for completed downloads. A rejected match shows why it did not continue.
			</p>
		</div>
		{#if canScan}
			<Button
				size="sm"
				disabled={scan.isPending}
				onclick={() => scan.mutate(null)}
			>
				{scanning(null) ? 'Scanning…' : 'Scan all'}
			</Button>
		{/if}
	</div>

	{#if failure}
		<p role="alert" class="mt-4 text-sm text-destructive">{failure}</p>
	{/if}
	{#if notice}
		<p role="status" class="mt-4 text-sm text-muted-foreground">{notice}</p>
	{/if}

	<h3 class="mt-6 text-base font-semibold">Downloads</h3>
	{#if sources.isPending}
		<p class="mt-2 text-muted-foreground">Loading…</p>
	{:else if sources.isError}
		<p role="alert" class="mt-2 text-destructive">{sources.error.message}</p>
	{:else if sources.data.length === 0}
		<p class="mt-2 text-sm text-muted-foreground">
			No finished download is ready to cross-seed yet.
		</p>
	{:else}
		<Table.Root class="mt-2">
			<Table.Header>
				<Table.Row>
					<Table.Head>Title</Table.Head>
					<Table.Head>Release</Table.Head>
					<Table.Head>Client</Table.Head>
					<Table.Head>Last scanned</Table.Head>
					<Table.Head>Matches</Table.Head>
					{#if canScan}
						<Table.Head class="text-end">Actions</Table.Head>
					{/if}
				</Table.Row>
			</Table.Header>
			<Table.Body>
				{#each sources.data as source (source.downloadId)}
					<Table.Row>
						<Table.Cell class="font-medium">
							{#if source.movieId !== null}
								<a
									class="underline-offset-4 hover:underline"
									href={resolve('/(app)/library/[id]', { id: String(source.movieId) })}
								>
									{crossSeedSourceTitle(source)}
								</a>
							{:else if source.showId !== null}
								<a
									class="underline-offset-4 hover:underline"
									href={resolve('/(app)/shows/[id]', { id: String(source.showId) })}
								>
									{crossSeedSourceTitle(source)}
								</a>
							{:else}
								{crossSeedSourceTitle(source)}
							{/if}
						</Table.Cell>
						<Table.Cell class="max-w-xs">
							<div class="truncate" title={source.releaseTitle}>{source.releaseTitle}</div>
						</Table.Cell>
						<Table.Cell>{source.downloadClientName ?? '—'}</Table.Cell>
						<Table.Cell>{timeText(source.scannedAt)}</Table.Cell>
						<Table.Cell>
							{source.matchCount}
							{#if source.rejectedCount > 0}
								<span class="text-xs text-muted-foreground">
									({source.rejectedCount} rejected)
								</span>
							{/if}
						</Table.Cell>
						{#if canScan}
							<Table.Cell class="text-end">
								<Button
									variant="outline"
									size="sm"
									disabled={scan.isPending}
									aria-label={`Scan ${crossSeedSourceTitle(source)} (download ${source.downloadId})`}
									onclick={() => scan.mutate(source.downloadId)}
								>
									{scanning(source.downloadId) ? 'Scanning…' : 'Scan'}
								</Button>
							</Table.Cell>
						{/if}
					</Table.Row>
				{/each}
			</Table.Body>
		</Table.Root>
	{/if}

	<h3 class="mt-8 text-base font-semibold">
		Matches
		{#if matches.data}
			<span class="text-sm font-normal text-muted-foreground">
				{matches.data.length === 1 ? '1 match' : `${matches.data.length} matches`}
			</span>
		{/if}
	</h3>
	{#if matches.isPending}
		<p class="mt-2 text-muted-foreground">Loading…</p>
	{:else if matches.isError}
		<p role="alert" class="mt-2 text-destructive">{matches.error.message}</p>
	{:else if matches.data.length === 0}
		<p class="mt-2 text-sm text-muted-foreground">No cross-seed matches yet.</p>
	{:else}
		<div class="mt-2 overflow-x-auto">
			<Table.Root>
				<Table.Header>
					<Table.Row>
						<Table.Head>Source</Table.Head>
						<Table.Head>Target tracker</Table.Head>
						<Table.Head>Target release</Table.Head>
						<Table.Head>Match</Table.Head>
						<Table.Head>State</Table.Head>
						<Table.Head>Reason</Table.Head>
					</Table.Row>
				</Table.Header>
				<Table.Body>
					{#each matches.data as item (item.id)}
						<Table.Row>
							<Table.Cell class="max-w-xs">
								<div class="font-medium">
									{#if item.movieId !== null}
										<a
											class="underline-offset-4 hover:underline"
											href={resolve('/(app)/library/[id]', { id: String(item.movieId) })}
										>
											{crossSeedItemTitle(item)}
										</a>
									{:else if item.showId !== null}
										<a
											class="underline-offset-4 hover:underline"
											href={resolve('/(app)/shows/[id]', { id: String(item.showId) })}
										>
											{crossSeedItemTitle(item)}
										</a>
									{:else}
										{crossSeedItemTitle(item)}
									{/if}
								</div>
								<div class="truncate text-xs text-muted-foreground" title={item.sourceReleaseTitle}>
									{item.sourceReleaseTitle}
								</div>
							</Table.Cell>
							<Table.Cell>{item.targetIndexerName}</Table.Cell>
							<Table.Cell class="max-w-xs">
								<div class="truncate" title={item.targetReleaseTitle}>
									{item.targetReleaseTitle}
								</div>
							</Table.Cell>
							<Table.Cell>{crossSeedMatchKindLabel(item.matchKind)}</Table.Cell>
							<Table.Cell>
								<Badge variant={crossSeedStateBadgeVariant(item.state)}>
									{crossSeedStateLabel(item.state)}
								</Badge>
							</Table.Cell>
							<Table.Cell class="max-w-xs text-xs text-muted-foreground">
								{crossSeedReason(item)}
							</Table.Cell>
						</Table.Row>
					{/each}
				</Table.Body>
			</Table.Root>
		</div>
	{/if}
</section>
