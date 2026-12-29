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
	import NoAccess from '#lib/components/no-access.svelte';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import { Checkbox } from '#lib/components/ui/checkbox/index.js';
	import * as Table from '#lib/components/ui/table/index.js';
	import { session } from '#lib/session.svelte.js';
	import { episodeCode, searchSummaryText } from '#lib/shows.js';
	import {
		wantedKey,
		wantedStateLabel,
		wantedTarget,
		type WantedItem,
		type WantedTarget
	} from '#lib/wanted.js';

	const PAGE_SIZE = 50;

	const read = $derived(session.can('library:read'));
	const canSearch = $derived(session.can('search:run'));

	let page = $state(1);
	let selected = $state<string[]>([]);
	let failure = $state('');
	let searchStatus = $state('');

	const wanted = createQuery(() => ({
		queryKey: ['wanted', page],
		enabled: read,
		placeholderData: keepPreviousData,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/wanted', {
				params: { query: { page, pageSize: PAGE_SIZE } }
			});
			if (!data) throw new Error(error?.detail ?? 'The wanted list could not be loaded.');
			return data;
		}
	}));

	const pages = $derived(pageCount(wanted.data?.total ?? 0, PAGE_SIZE));
	const total = $derived(wanted.data?.total ?? 0);
	const currentPage = $derived(Math.min(page, pages));
	const items = $derived(wanted.data?.items ?? []);
	const pageKeys = $derived(items.map(wantedKey));
	const allSelected = $derived(
		pageKeys.length > 0 && pageKeys.every((key) => selected.includes(key))
	);
	const someSelected = $derived(
		pageKeys.some((key) => selected.includes(key)) && !allSelected
	);
	const selectedItems = $derived(items.filter((item) => selected.includes(wantedKey(item))));

	const queryClient = useQueryClient();
	const search = createMutation(() => ({
		mutationFn: async (targets: WantedTarget[]) => {
			const { data, error } = await api.POST('/api/v1/wanted/search', {
				body: { items: targets }
			});
			if (!data) {
				throw new Error(error?.detail ?? error?.title ?? 'The search could not be started.');
			}
			return data;
		},
		onMutate: () => {
			failure = '';
			searchStatus = '';
		},
		onSuccess: async (data) => {
			searchStatus = searchSummaryText(data);
			selected = [];
			await queryClient.invalidateQueries({ queryKey: ['wanted'] });
		},
		onError: (error) => {
			failure = error.message;
		}
	}));

	function goTo(next: number) {
		page = next;
		selected = [];
	}

	$effect(() => {
		const data = wanted.data;
		if (!data) return;
		const last = pageCount(data.total, PAGE_SIZE);
		if (page > last) {
			page = last;
			selected = [];
		}
	});

	function toggle(key: string) {
		selected = selected.includes(key)
			? selected.filter((candidate) => candidate !== key)
			: [...selected, key];
	}

	function togglePage(on: boolean) {
		selected = on ? pageKeys : [];
	}

	function searchOne(item: WantedItem) {
		search.mutate([wantedTarget(item)]);
	}

	function searchSelection() {
		search.mutate(selectedItems.map(wantedTarget));
	}

	function itemLabel(item: WantedItem): string {
		if (item.kind === 'movie') return item.title;
		return `${item.title} ${episodeCode(item)}`;
	}
</script>

<svelte:head>
	<title>Wanted · Unseenarr</title>
</svelte:head>

{#if !read}
	<NoAccess anyOf={['library:read']} />
{:else}
	<div class="flex flex-wrap items-start justify-between gap-3">
		<div>
			<h1 class="text-2xl font-semibold">
				Wanted
				{#if wanted.data}
					<span class="text-base font-normal text-muted-foreground">
						{wanted.data.total === 1 ? '1 item' : `${wanted.data.total} items`}
					</span>
				{/if}
			</h1>
			<p class="mt-1 max-w-2xl text-sm text-muted-foreground">
				Monitored movies and aired episodes with no file, or with a file below their profile
				cutoff. Items the scheduled search has not tried yet come first.
			</p>
		</div>
		{#if canSearch}
			<Button
				size="sm"
				disabled={selectedItems.length === 0 || search.isPending}
				onclick={searchSelection}
			>
				{search.isPending
					? 'Searching…'
					: `Search selected${selectedItems.length > 0 ? ` (${selectedItems.length})` : ''}`}
			</Button>
		{/if}
	</div>

	{#if failure}
		<p role="alert" class="mt-4 text-sm text-destructive">{failure}</p>
	{/if}
	{#if searchStatus}
		<p role="status" class="mt-2 text-sm text-muted-foreground">{searchStatus}</p>
	{/if}

	{#if wanted.isPending}
		<p class="mt-4 text-muted-foreground">Loading…</p>
	{:else if wanted.isError}
		<p role="alert" class="mt-4 text-destructive">{wanted.error.message}</p>
	{:else if total === 0}
		<p class="mt-4 text-muted-foreground">
			No wanted items. Every monitored movie and aired episode has a file at or above its
			profile cutoff.
		</p>
	{:else}
		<Table.Root class="mt-4">
			<Table.Header>
				<Table.Row>
					{#if canSearch}
						<Table.Head class="w-10">
							<Checkbox
								checked={allSelected}
								indeterminate={someSelected}
								onCheckedChange={(on) => togglePage(on === true)}
								aria-label="Select all on this page"
							/>
						</Table.Head>
					{/if}
					<Table.Head>Title</Table.Head>
					<Table.Head>Profile</Table.Head>
					<Table.Head>State</Table.Head>
					{#if canSearch}
						<Table.Head class="text-end">Search</Table.Head>
					{/if}
				</Table.Row>
			</Table.Header>
			<Table.Body>
				{#each items as item (wantedKey(item))}
					<Table.Row>
						{#if canSearch}
							<Table.Cell>
								<Checkbox
									checked={selected.includes(wantedKey(item))}
									onCheckedChange={() => toggle(wantedKey(item))}
									aria-label={`Select ${itemLabel(item)}`}
								/>
							</Table.Cell>
						{/if}
						<Table.Cell class="font-medium">
							{#if item.kind === 'movie'}
								<a
									class="underline-offset-4 hover:underline"
									href={resolve('/(app)/library/[id]', { id: String(item.movieId) })}
								>
									{item.title}
								</a>
								<span class="text-xs text-muted-foreground">({item.year})</span>
							{:else}
								<a
									class="underline-offset-4 hover:underline"
									href={resolve('/(app)/shows/[id]', { id: String(item.showId) })}
								>
									{item.title}
								</a>
								<span class="text-xs text-muted-foreground">({item.year})</span>
								<p class="text-xs font-normal text-muted-foreground">
									{episodeCode(item)} {item.episodeTitle}
								</p>
							{/if}
						</Table.Cell>
						<Table.Cell>{item.qualityProfileName}</Table.Cell>
						<Table.Cell>
							<Badge variant={item.state === 'missing' ? 'outline' : 'secondary'}>
								{wantedStateLabel(item.state)}
							</Badge>
						</Table.Cell>
						{#if canSearch}
							<Table.Cell class="text-end">
								<Button
									variant="outline"
									size="sm"
									disabled={search.isPending}
									aria-label={`Search ${itemLabel(item)}`}
									onclick={() => searchOne(item)}
								>
									Search
								</Button>
							</Table.Cell>
						{/if}
					</Table.Row>
				{/each}
			</Table.Body>
		</Table.Root>
		<div class="mt-4 flex items-center gap-3 text-sm">
			<Button
				variant="outline"
				size="sm"
				disabled={wanted.isFetching || currentPage <= 1}
				onclick={() => goTo(currentPage - 1)}
			>
				Previous
			</Button>
			<span>Page {currentPage} of {pages}</span>
			<Button
				variant="outline"
				size="sm"
				disabled={wanted.isFetching || currentPage >= pages}
				onclick={() => goTo(currentPage + 1)}
			>
				Next
			</Button>
			{#if wanted.isFetching}
				<span role="status" class="text-muted-foreground">Loading…</span>
			{/if}
		</div>
	{/if}
{/if}
