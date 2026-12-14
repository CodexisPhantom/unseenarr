<script lang="ts">
	import ExternalLinkIcon from '@lucide/svelte/icons/external-link';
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
	import { Label } from '#lib/components/ui/label/index.js';
	import * as Select from '#lib/components/ui/select/index.js';
	import { Switch } from '#lib/components/ui/switch/index.js';
	import * as Table from '#lib/components/ui/table/index.js';
	import { session } from '#lib/session.svelte.js';
	import { mediaKindLabel } from '#lib/root-folders.js';
	import {
		applyItems,
		effectiveTargetProfileId,
		selectedProfileMediaKinds,
		changeActionLabel,
		changeActionVariant,
		changeReasonLabel,
		changeSummary,
		diffLines,
		effectiveChanges,
		groupGuideItems,
		guideKinds,
		guideKey,
		hasDiff,
		hiddenSelectionCount,
		kindLabel,
		lastSyncLabel,
		matchesGuideQuery,
		scoreChangeLabel,
		selectionHasChangedLocally,
		sizeChangeLabel,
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

	const profiles = createQuery(() => ({
		queryKey: ['quality-profiles'],
		enabled: manage,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/quality-profiles');
			if (!data) throw new Error(error?.detail ?? 'The quality profiles could not be loaded.');
			return data;
		}
	}));

	const queryClient = useQueryClient();

	let search = $state('');
	let kind = $state('all');
	let selected = $state<string[]>([]);
	let keepInSync = $state<Record<string, boolean>>({});
	// The existing profile a guide profile overwrites, or null to create one.
	let targetProfileId = $state<number | null>(null);
	// Replace items changed locally with the guide version instead of skipping them.
	let overwriteLocal = $state(false);
	let notice = $state('');
	let previewOpen = $state(false);
	let planned = $state<AppliedChange[] | null>(null);
	let diffItem = $state<GuideItem | null>(null);
	let diffOpen = $state(false);

	const items = $derived(guides.data?.items ?? []);
	const lastSyncAt = $derived(guides.data?.lastSyncAt ?? null);
	const kinds = $derived(guideKinds(items));
	const filtered = $derived(items.filter((entry) => matchesGuideQuery(entry, search, kind)));
	const groups = $derived(groupGuideItems(filtered));
	const hiddenSelected = $derived(hiddenSelectionCount(selected, filtered.map(guideKey)));
	const selectedItems = $derived(items.filter((entry) => selected.includes(guideKey(entry))));
	const allVisibleSelected = $derived(
		filtered.length > 0 && filtered.every((entry) => selected.includes(guideKey(entry)))
	);
	const plannedHasChangedLocally = $derived(
		planned?.some((entry) => entry.reason === 'changed_locally') ?? false
	);
	const plannedChanges = $derived(planned ? effectiveChanges(planned) : []);
	const plannedCount = $derived(plannedChanges.length);
	const selectedHasChangedLocally = $derived(selectionHasChangedLocally(selectedItems));
	const selectedHasProfile = $derived(
		selectedItems.some((entry) => entry.kind === 'quality_profile')
	);
	const selectedProfileKinds = $derived(selectedProfileMediaKinds(selectedItems));
	const targetKind = $derived(
		selectedProfileKinds.length === 1 ? selectedProfileKinds[0] : null
	);
	const targetProfiles = $derived(
		targetKind ? (profiles.data ?? []).filter((profile) => profile.mediaKind === targetKind) : []
	);
	const effectiveTarget = $derived(
		effectiveTargetProfileId(selectedItems, profiles.data ?? [], targetProfileId)
	);
	const diffRows = $derived(
		diffItem
			? diffLines(
					diffItem.appliedLocal,
					diffItem.state === 'update_available' ? diffItem.guideData : diffItem.currentLocal
				)
			: []
	);
	$effect(() => {
		if (!selectedHasChangedLocally && overwriteLocal) overwriteLocal = false;
	});

	const diffAfterLabel = $derived(
		diffItem?.state === 'update_available' ? 'Guide update' : 'Current local'
	);

	function openDiff(entry: GuideItem) {
		diffItem = entry;
		diffOpen = true;
	}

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
				body: {
					dryRun: true,
					items: applyItems(
						chosen,
						keepInSync,
						effectiveTargetProfileId(chosen, profiles.data ?? [], targetProfileId),
						overwriteLocal
					)
				}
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
				body: {
					dryRun: false,
					items: applyItems(selectedItems, keepInSync, effectiveTarget, overwriteLocal)
				}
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
			targetProfileId = null;
			overwriteLocal = false;
			notice =
				applied === 0
					? 'Nothing needed a change.'
					: `Applied ${applied} ${applied === 1 ? 'change' : 'changes'}.`;
			queryClient.invalidateQueries({ queryKey: ['trash-guides'] });
			queryClient.invalidateQueries({ queryKey: ['quality-profiles'] });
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
			<p class="mt-1 text-sm text-muted-foreground">{lastSyncLabel(lastSyncAt)}</p>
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

		{#if manage && selectedHasProfile}
			{#if targetKind}
				<div class="mt-4 flex max-w-xl flex-wrap items-end gap-3">
					<div class="grid flex-1 gap-1.5">
						<Label for="trash-guide-target">Target quality profile</Label>
						<Select.Root
							type="single"
							value={effectiveTarget === null ? 'new' : String(effectiveTarget)}
							onValueChange={(value) =>
								(targetProfileId = value === 'new' ? null : Number(value))}
						>
							<Select.Trigger id="trash-guide-target" class="w-full">
								{targetProfiles.find((profile) => profile.id === effectiveTarget)?.name ??
									'Create new profile'}
							</Select.Trigger>
							<Select.Content>
								<Select.Item value="new" label="Create new profile" />
								{#each targetProfiles as profile (profile.id)}
									<Select.Item value={String(profile.id)} label={profile.name} />
								{/each}
							</Select.Content>
						</Select.Root>
						{#if profiles.isError}
							<p class="text-xs text-destructive">{profiles.error.message}</p>
						{/if}
					</div>
					<p class="pb-1 text-sm text-muted-foreground">
						A chosen profile keeps its name and takes the guide settings and scores.
					</p>
				</div>
			{:else}
				<p class="mt-4 max-w-xl text-sm text-muted-foreground">
					The selected guide profiles cover movies and TV shows. Apply them without a target
					profile to create each one.
				</p>
			{/if}
		{/if}

		{#if manage && selectedHasChangedLocally}
			<div class="mt-4 flex max-w-xl items-start justify-between gap-3">
				<div class="grid gap-1">
					<Label for="trash-guide-overwrite">Overwrite local changes</Label>
					<p class="text-sm text-muted-foreground">
						Changed-locally items use the guide version instead of being skipped. The preview
						lists every change before anything is applied.
					</p>
				</div>
				<Switch id="trash-guide-overwrite" bind:checked={overwriteLocal} />
			</div>
		{/if}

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
										<span class="ms-2 text-sm text-muted-foreground">
											{mediaKindLabel(entry.mediaKind)}
										</span>
										{#if entry.trashUrl}
											<!-- External guide page; the API only serves validated https://trash-guides.info URLs. -->
											<!-- eslint-disable svelte/no-navigation-without-resolve -->
											<a
												class="ms-2 inline-flex items-center gap-1 text-sm text-muted-foreground underline-offset-4 hover:text-foreground hover:underline"
												href={entry.trashUrl}
												target="_blank"
												rel="noreferrer"
											>
												Guide
												<ExternalLinkIcon class="size-3.5" />
											</a>
											<!-- eslint-enable svelte/no-navigation-without-resolve -->
										{/if}
										{#if entry.description}
											<p class="mt-0.5 max-w-prose text-sm text-muted-foreground">
												{entry.description}
											</p>
										{/if}
									</Table.Cell>
									<Table.Cell>
										<div class="flex flex-col items-start gap-1">
											<Badge variant={stateBadgeVariant(entry.state)}>
												{stateLabel(entry.state)}
											</Badge>
											{#if hasDiff(entry)}
												<Button
													type="button"
													variant="ghost"
													size="sm"
													class="-ms-2 px-2"
													onclick={() => openDiff(entry)}
												>
													View differences
												</Button>
											{/if}
										</div>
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
				{#if plannedHasChangedLocally}
					<p class="mb-3 text-sm text-muted-foreground">
						Items marked Changed locally are skipped. Cancel, turn on Overwrite local changes
						above the list, and preview again to replace them with the guide version.
					</p>
				{/if}
				<ul class="divide-y rounded-md border">
					{#each planned as entry (guideKey(entry))}
						<li class="flex items-start gap-3 px-3 py-2">
							<Badge variant={changeActionVariant(entry.action)}>
								{changeActionLabel(entry.action)}
							</Badge>
							<div class="min-w-0">
								<p class="font-medium">{entry.name}</p>
								<p class="text-sm text-muted-foreground">
									{kindLabel(entry.kind)} · {mediaKindLabel(
										entry.mediaKind
									)}{entry.reason ? ` · ${changeReasonLabel(entry.reason)}` : ''}
								</p>
								{#if entry.scoreChanges.length > 0}
									<ul class="mt-1 space-y-0.5 text-sm tabular-nums">
										{#each entry.scoreChanges as score (score.trashId)}
											<li>{scoreChangeLabel(score)}</li>
										{/each}
									</ul>
								{/if}
								{#if entry.sizeChanges.length > 0}
									<ul class="mt-1 space-y-0.5 text-sm tabular-nums">
										{#each entry.sizeChanges as size (size.qualityId)}
											<li>{sizeChangeLabel(size)}</li>
										{/each}
									</ul>
								{/if}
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

<Dialog.Root bind:open={diffOpen}>
	<Dialog.Content class="max-h-[90svh] overflow-y-auto sm:max-w-xl">
		<Dialog.Header>
			<Dialog.Title>Differences</Dialog.Title>
			<Dialog.Description>
				{diffItem ? `${diffItem.name} · ${stateLabel(diffItem.state)}` : ''}
			</Dialog.Description>
		</Dialog.Header>

		{#if diffItem}
			{#if diffRows.length === 0}
				<p class="text-sm text-muted-foreground">
					No differences between the applied copy and {diffAfterLabel.toLowerCase()}.
				</p>
			{:else}
				<div class="grid grid-cols-[1fr_1fr] gap-x-4 gap-y-1 text-sm">
					<p class="font-medium">Applied when last synced</p>
					<p class="font-medium">{diffAfterLabel}</p>
					{#each diffRows as row (row.path)}
						<div class="min-w-0">
							<p class="font-mono text-xs break-all text-muted-foreground">{row.path}</p>
							<p class="font-mono text-xs break-all">{row.before}</p>
						</div>
						<p class="min-w-0 font-mono text-xs break-all">{row.after}</p>
					{/each}
				</div>
			{/if}
		{/if}

		<Dialog.Footer>
			<Button type="button" variant="outline" onclick={() => (diffOpen = false)}>Close</Button>
		</Dialog.Footer>
	</Dialog.Content>
</Dialog.Root>
