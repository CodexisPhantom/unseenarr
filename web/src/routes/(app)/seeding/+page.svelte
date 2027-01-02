<script lang="ts">
	import { resolve } from '$app/paths';
	import { createQuery } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import NoAccess from '#lib/components/no-access.svelte';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import * as Table from '#lib/components/ui/table/index.js';
	import {
		SEEDING_FILTERS,
		groupSeedingItems,
		ratioProgress,
		remainingText,
		seedTimeProgress,
		seedingItemKey,
		seedingItemTitle,
		seedingReasonLabel,
		seedingStatusBadgeVariant,
		seedingStatusLabel,
		type SeedingItem,
		type SeedingStatus
	} from '#lib/seeding.js';
	import { session } from '#lib/session.svelte.js';
	import { cn } from '#lib/utils.js';

	const read = $derived(session.can('queue:read'));
	let status = $state<SeedingStatus | ''>('');

	const seeding = createQuery(() => ({
		queryKey: ['seeding', status],
		enabled: read,
		refetchInterval: 30_000,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/seeding', {
				params: { query: status ? { status } : {} }
			});
			if (!data) throw new Error(error?.detail ?? 'The seeding list could not be loaded.');
			return data;
		}
	}));

	function statusChanged(value: string) {
		status = value as SeedingStatus | '';
	}

	function leftText(item: SeedingItem): string {
		return remainingText(item);
	}

	const groups = $derived(groupSeedingItems(seeding.data ?? []));
</script>

<svelte:head>
	<title>Seeding · Unseenarr</title>
</svelte:head>

{#if !read}
	<NoAccess anyOf={['queue:read']} />
{:else}
	<div class="flex flex-wrap items-start justify-between gap-3">
		<div>
			<h1 class="text-2xl font-semibold">
				Seeding
				{#if seeding.data}
					<span class="text-base font-normal text-muted-foreground">
						{seeding.data.length === 1 ? '1 torrent' : `${seeding.data.length} torrents`}
					</span>
				{/if}
			</h1>
			<p class="mt-1 max-w-2xl text-sm text-muted-foreground">
				Torrents Unseenarr added that still have a seeding obligation. Values come from the
				download client.
			</p>
		</div>
		<div class="flex items-end gap-2">
			<label class="text-sm" for="seeding-status">
				<span class="block text-muted-foreground">Status</span>
			</label>
			<select
				id="seeding-status"
				class="h-9 rounded-md border border-input bg-background px-3 text-sm"
				value={status}
				onchange={(event) => statusChanged(event.currentTarget.value)}
			>
				{#each SEEDING_FILTERS as filter (filter.value)}
					<option value={filter.value}>{filter.label}</option>
				{/each}
			</select>
		</div>
	</div>

	{#if seeding.isPending}
		<p class="mt-4 text-muted-foreground">Loading…</p>
	{:else if seeding.isError}
		<p role="alert" class="mt-4 text-destructive">{seeding.error.message}</p>
	{:else if seeding.data.length === 0}
		<p class="mt-4 text-muted-foreground">
			No seeding torrents{status ? ` with status ${seedingStatusLabel(status).toLowerCase()}` : ''}.
		</p>
	{:else}
		<Table.Root class="mt-4">
			<Table.Header>
				<Table.Row>
					<Table.Head>Title</Table.Head>
					<Table.Head>Release</Table.Head>
					<Table.Head>Indexer</Table.Head>
					<Table.Head>Ratio</Table.Head>
					<Table.Head>Seed time</Table.Head>
					<Table.Head>Status</Table.Head>
					<Table.Head>What is left</Table.Head>
				</Table.Row>
			</Table.Header>
			<Table.Body>
				{#each groups as group, groupIndex (group.key)}
					{#each group.items as item, itemIndex (`${group.key}-${seedingItemKey(item)}`)}
						{@const title = seedingItemTitle(item)}
						<Table.Row
							data-cross-seed-group={group.key}
							class={cn(
								groupIndex > 0 && itemIndex === 0 && 'border-t-2 border-border',
								item.crossSeed && 'bg-muted/30'
							)}
						>
							<Table.Cell class="font-medium">
								{#if item.movieId !== null}
									<a
										class="underline-offset-4 hover:underline"
										href={resolve('/(app)/library/[id]', { id: String(item.movieId) })}
									>
										{title}
									</a>
									{#if item.movieYear !== null}
										<span class="text-xs text-muted-foreground">({item.movieYear})</span>
									{/if}
								{:else if item.showId !== null}
									<a
										class="underline-offset-4 hover:underline"
										href={resolve('/(app)/shows/[id]', { id: String(item.showId) })}
									>
										{title}
									</a>
								{:else}
									{title}
								{/if}
								{#if item.crossSeed}
									<Badge variant="outline" class="ms-2">Cross-seed</Badge>
								{/if}
							</Table.Cell>
							<Table.Cell class={cn('max-w-xs', item.crossSeed && 'ps-6')}>
								<div class="truncate" title={item.releaseTitle}>{item.releaseTitle}</div>
								<div class="mt-0.5 text-xs text-muted-foreground">
									{item.downloadClientName}
								</div>
							</Table.Cell>
							<Table.Cell>{item.indexerName ?? '—'}</Table.Cell>
							<Table.Cell class="tabular-nums">{ratioProgress(item)}</Table.Cell>
							<Table.Cell class="tabular-nums">{seedTimeProgress(item)}</Table.Cell>
							<Table.Cell>
								<Badge variant={seedingStatusBadgeVariant(item.status)}>
									{seedingStatusLabel(item.status)}
								</Badge>
								{#if seedingReasonLabel(item.reason)}
									<p class="mt-1 max-w-xs text-xs text-muted-foreground">
										{seedingReasonLabel(item.reason)}
									</p>
								{/if}
							</Table.Cell>
							<Table.Cell class="tabular-nums">{leftText(item)}</Table.Cell>
						</Table.Row>
					{/each}
				{/each}
			</Table.Body>
		</Table.Root>
	{/if}
{/if}
