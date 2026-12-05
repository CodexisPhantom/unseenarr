<script lang="ts">
	import RotateCwIcon from '@lucide/svelte/icons/rotate-cw';
	import SearchIcon from '@lucide/svelte/icons/search';
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import NoAccess from '#lib/components/no-access.svelte';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import { Checkbox } from '#lib/components/ui/checkbox/index.js';
	import * as Dialog from '#lib/components/ui/dialog/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Switch } from '#lib/components/ui/switch/index.js';
	import * as Table from '#lib/components/ui/table/index.js';
	import { session } from '#lib/session.svelte.js';
	import {
		applyItems,
		changeActionLabel,
		changeActionVariant,
		changeSummary,
		effectiveChanges,
		groupGuideItems,
		guideKinds,
		guideKey,
		hiddenSelectionCount,
		kindLabel,
		matchesGuideQuery,
		stateBadgeVariant,
		stateLabel,
		syncSummary,
		toggleSelected,
		updatedLabel,
		type AppliedChange,
		type GuideItem
	} from '#lib/trash-guides.js';

	const read = $derived(session.can('profiles:read'));
	const manage = $derived(session.can('profiles:manage'));
	const canSync = $derived(session.can('system:tasks'));

	const guides = createQuery(() => ({
		queryKey: ['trash-guides'],
		enabled: read,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/trash-guides');
			if (!data) throw new Error(error?.detail ?? 'The guides could not be loaded.');
			return data;
		}
	}));

	const queryClient = useQueryClient();

	let search = $state('');
	let kind = $state('all');
	let selected = $state<string[]>([]);
	let keepInSync = $state<Record<string, boolean>>({});
	let notice = $state('');
	let previewOpen = $state(false);
	let planned = $state<AppliedChange[] | null>(null);

	const items = $derived(guides.data ?? []);
	const kinds = $derived(guideKinds(items));
	const filtered = $derived(items.filter((entry) => matchesGuideQuery(entry, search, kind)));
	const groups = $derived(groupGuideItems(filtered));
	const hiddenSelected = $derived(hiddenSelectionCount(selected, filtered.map(guideKey)));
	const selectedItems = $derived(items.filter((entry) => selected.includes(guideKey(entry))));
	const allVisibleSelected = $derived(
		filtered.length > 0 && filtered.every((entry) => selected.includes(guideKey(entry)))
	);
	const plannedChanges = $derived(planned ? effectiveChanges(planned) : []);
	const plannedCount = $derived(plannedChanges.length);

	const keepsInSync = (entry: GuideItem) => keepInSync[guideKey(entry)] ?? entry.keepInSync;

	function setKeepInSync(entry: GuideItem, value: boolean) {
		keepInSync = { ...keepInSync, [guideKey(entry)]: value };
	}

	function toggleAllVisible() {
		const keys = filtered.map(guideKey);
		selected = allVisibleSelected ? [] : [...new Set([...selected, ...keys])];
	}

	const plan = createMutation(() => ({
		mutationFn: async (chosen: GuideItem[]) => {
			const { data, error } = await api.POST('/api/v1/trash-guides/apply', {
				body: { dryRun: true, items: applyItems(chosen, keepInSync) }
			});
			if (!data) throw new Error(error?.detail ?? 'The preview could not be built.');
			return data;
		},
		onSuccess: (result) => {
			planned = result.changes;
			previewOpen = true;
		}
	}));

	const applyNow = createMutation(() => ({
		mutationFn: async () => {
			const { data, error } = await api.POST('/api/v1/trash-guides/apply', {
				body: { dryRun: false, items: applyItems(selectedItems, keepInSync) }
			});
			if (!data) throw new Error(error?.detail ?? 'The guides could not be applied.');
			return data;
		},
		onSuccess: (result) => {
			const applied = effectiveChanges(result.changes).length;
			previewOpen = false;
			planned = null;
			selected = [];
			keepInSync = {};
			notice =
				applied === 0
					? 'Nothing needed a change.'
					: `Applied ${applied} ${applied === 1 ? 'change' : 'changes'}.`;
			queryClient.invalidateQueries({ queryKey: ['trash-guides'] });
		}
	}));

	const sync = createMutation(() => ({
		mutationFn: async () => {
			const { data, error } = await api.POST('/api/v1/trash-guides/sync');
			if (!data) throw new Error(error?.detail ?? 'The guides could not be synced.');
			return data;
		},
		onSuccess: (result) => {
			notice = syncSummary(result);
			queryClient.invalidateQueries({ queryKey: ['trash-guides'] });
		}
	}));
</script>

<svelte:head>
	<title>TRaSH guides · Unseenarr</title>
</svelte:head>

{#if !read}
	<NoAccess anyOf={['profiles:read']} />
{:else}
	<div class="flex flex-wrap items-start justify-between gap-4">
		<div>
			<h1 class="text-2xl font-semibold">TRaSH guides</h1>
			<p class="mt-1 max-w-2xl text-sm text-muted-foreground">
				Quality profiles and custom formats maintained by the TRaSH guides. Select items to see
				every change before anything is applied.
			</p>
		</div>
		{#if canSync}
			<Button
				type="button"
				variant="outline"
				disabled={sync.isPending}
				onclick={() => sync.mutate()}
			>
				<RotateCwIcon class={['size-4', sync.isPending && 'animate-spin']} />
				{sync.isPending ? 'Syncing…' : 'Sync now'}
			</Button>
		{/if}
	</div>

	{#if notice}
		<p class="mt-4 rounded-md border bg-muted/40 px-3 py-2 text-sm" role="status">{notice}</p>
	{/if}
	{#if plan.error}
		<p class="mt-4 text-sm text-destructive" role="alert">{plan.error.message}</p>
	{/if}
	{#if sync.error}
		<p class="mt-4 text-sm text-destructive" role="alert">{sync.error.message}</p>
	{/if}

	{#if guides.isPending}
		<p class="mt-6 text-muted-foreground">Loading…</p>
	{:else if guides.isError}
		<p class="mt-6 text-destructive" role="alert">{guides.error.message}</p>
	{:else if items.length === 0}
		<div class="mt-6 rounded-lg border border-dashed p-6">
			<p class="font-medium">No guide items yet</p>
			<p class="mt-1 text-sm text-muted-foreground">
				Sync the guides to download the quality profiles and custom formats.
			</p>
			{#if canSync}
				<Button class="mt-4" type="button" disabled={sync.isPending} onclick={() => sync.mutate()}>
					{sync.isPending ? 'Syncing…' : 'Sync now'}
				</Button>
			{/if}
		</div>
	{:else}
		<div class="mt-6 flex flex-wrap items-center gap-2">
			<div class="relative min-w-56 flex-1 sm:max-w-sm">
				<SearchIcon
					class="pointer-events-none absolute top-1/2 left-2.5 size-4 -translate-y-1/2 text-muted-foreground"
				/>
				<Input
					class="pl-8"
					placeholder="Search guides"
					aria-label="Search guides"
					bind:value={search}
				/>
			</div>
			<div class="flex flex-wrap gap-1" role="group" aria-label="Filter by kind">
				<Button
					type="button"
					size="sm"
					variant={kind === 'all' ? 'default' : 'outline'}
					aria-pressed={kind === 'all'}
					onclick={() => (kind = 'all')}
				>
					All
				</Button>
				{#each kinds as entry (entry)}
					<Button
						type="button"
						size="sm"
						variant={kind === entry ? 'default' : 'outline'}
						aria-pressed={kind === entry}
						onclick={() => (kind = entry)}
					>
						{kindLabel(entry)}
					</Button>
				{/each}
			</div>
			{#if manage}
				<div class="ms-auto flex items-center gap-2">
					{#if hiddenSelected > 0}
						<span class="text-sm text-muted-foreground">
							{hiddenSelected} selected outside the current filter
						</span>
					{/if}
					<Button
						type="button"
						variant="ghost"
						size="sm"
						disabled={filtered.length === 0}
						onclick={toggleAllVisible}
					>
						{allVisibleSelected ? 'Clear selection' : 'Select all'}
					</Button>
					<Button
						type="button"
						disabled={selectedItems.length === 0 || plan.isPending}
						onclick={() => plan.mutate(selectedItems)}
					>
						{plan.isPending ? 'Building preview…' : `Preview changes (${selectedItems.length})`}
					</Button>
				</div>
			{/if}
		</div>

		{#if filtered.length === 0}
			<div class="mt-6 rounded-lg border border-dashed p-6">
				<p class="font-medium">No guides match</p>
				<p class="mt-1 text-sm text-muted-foreground">Try another name or clear the filters.</p>
				<Button
					class="mt-4"
					type="button"
					variant="outline"
					onclick={() => {
						search = '';
						kind = 'all';
					}}
				>
					Clear filters
				</Button>
			</div>
		{:else}
			{#each groups as group (group.kind)}
				<section class="mt-8">
					<div class="flex items-baseline justify-between gap-4">
						<h2 class="text-lg font-medium">{group.label}</h2>
						<span class="text-sm text-muted-foreground tabular-nums">{group.items.length}</span>
					</div>
					<Table.Root class="mt-3">
						<Table.Header>
							<Table.Row>
								{#if manage}
									<Table.Head class="w-10"><span class="sr-only">Select</span></Table.Head>
								{/if}
								<Table.Head>Guide</Table.Head>
								<Table.Head class="w-40">State</Table.Head>
								{#if manage}
									<Table.Head class="w-28">Keep in sync</Table.Head>
								{/if}
								<Table.Head class="w-32">Updated</Table.Head>
							</Table.Row>
						</Table.Header>
						<Table.Body>
							{#each group.items as entry (guideKey(entry))}
								{@const key = guideKey(entry)}
								<Table.Row>
									{#if manage}
										<Table.Cell>
											<Checkbox
												checked={selected.includes(key)}
												aria-label={`Select ${entry.name}`}
												onCheckedChange={() => (selected = toggleSelected(selected, key))}
											/>
										</Table.Cell>
									{/if}
									<Table.Cell>
										<span class="font-medium">{entry.name}</span>
										{#if entry.description}
											<p class="mt-0.5 max-w-prose text-sm text-muted-foreground">
												{entry.description}
											</p>
										{/if}
									</Table.Cell>
									<Table.Cell>
										<Badge variant={stateBadgeVariant(entry.state)}>
											{stateLabel(entry.state)}
										</Badge>
									</Table.Cell>
									{#if manage}
										<Table.Cell>
											<Switch
												checked={keepsInSync(entry)}
												aria-label={`Keep ${entry.name} in sync`}
												onCheckedChange={(value) => setKeepInSync(entry, value)}
											/>
										</Table.Cell>
									{/if}
									<Table.Cell class="text-sm text-muted-foreground">
										{updatedLabel(entry.updatedAt)}
									</Table.Cell>
								</Table.Row>
							{/each}
						</Table.Body>
					</Table.Root>
				</section>
			{/each}
		{/if}
	{/if}
{/if}

<Dialog.Root bind:open={previewOpen}>
	<Dialog.Content class="max-h-[90svh] overflow-y-auto sm:max-w-xl">
		<Dialog.Header>
			<Dialog.Title>Preview changes</Dialog.Title>
			<Dialog.Description>
				{planned ? changeSummary(planned) : 'Building the plan…'} Nothing is applied yet.
			</Dialog.Description>
		</Dialog.Header>

		{#if planned}
			{#if planned.length === 0}
				<p class="text-sm text-muted-foreground">These items are already up to date.</p>
			{:else}
				<ul class="divide-y rounded-md border">
					{#each planned as entry (guideKey(entry))}
						<li class="flex items-start gap-3 px-3 py-2">
							<Badge variant={changeActionVariant(entry.action)}>
								{changeActionLabel(entry.action)}
							</Badge>
							<div class="min-w-0">
								<p class="font-medium">{entry.name}</p>
								<p class="text-sm text-muted-foreground">
									{kindLabel(entry.kind)}{entry.reason ? ` · ${entry.reason}` : ''}
								</p>
							</div>
						</li>
					{/each}
				</ul>
			{/if}
		{/if}

		{#if applyNow.error}
			<p class="mt-3 text-sm text-destructive" role="alert">{applyNow.error.message}</p>
		{/if}

		<Dialog.Footer>
			<Button type="button" variant="outline" onclick={() => (previewOpen = false)}>
				Cancel
			</Button>
			<Button
				type="button"
				disabled={plannedCount === 0 || applyNow.isPending}
				onclick={() => applyNow.mutate()}
			>
				{applyNow.isPending
					? 'Applying…'
					: `Apply ${plannedCount} ${plannedCount === 1 ? 'change' : 'changes'}`}
			</Button>
		</Dialog.Footer>
	</Dialog.Content>
</Dialog.Root>
