<script lang="ts">
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import DefinitionsSection from '#lib/components/definitions-section.svelte';
	import IndexerBulkDeleteDialog from '#lib/components/indexer-bulk-delete-dialog.svelte';
	import IndexerBulkEditDialog from '#lib/components/indexer-bulk-edit-dialog.svelte';
	import IndexerFormDialog from '#lib/components/indexer-form-dialog.svelte';
	import NoAccess from '#lib/components/no-access.svelte';
	import * as AlertDialog from '#lib/components/ui/alert-dialog/index.js';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import { Checkbox } from '#lib/components/ui/checkbox/index.js';
	import * as Field from '#lib/components/ui/field/index.js';
	import * as Select from '#lib/components/ui/select/index.js';
	import * as Table from '#lib/components/ui/table/index.js';
	import {
		indexerBulkDeleteSummary,
		indexerTestOutcome,
		type IndexerDeleted
	} from '#lib/indexer-bulk.js';
	import {
		INDEXER_PERIODS,
		formatAnswerMs,
		formatLimitUse,
		indexerKindLabel,
		testSummary,
		type Indexer,
		type IndexerPeriod
	} from '#lib/indexers.js';
	import { session } from '#lib/session.svelte.js';
	import { cn } from '#lib/utils.js';

	const read = $derived(session.can('indexers:read'));
	const manage = $derived(session.can('indexers:manage'));

	const indexers = createQuery(() => ({
		queryKey: ['indexers'],
		enabled: read,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/indexers');
			if (!data) throw new Error(error?.detail ?? 'The indexers could not be loaded.');
			return data;
		}
	}));

	const tags = createQuery(() => ({
		queryKey: ['tags'],
		enabled: read,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/tags');
			if (!data) throw new Error(error?.detail ?? 'The tags could not be loaded.');
			return data;
		}
	}));

	const proxies = createQuery(() => ({
		queryKey: ['proxies'],
		enabled: read && session.can('settings:read'),
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/proxies');
			if (!data) throw new Error(error?.detail ?? 'The proxies could not be loaded.');
			return data;
		}
	}));

	let period = $state<IndexerPeriod>('day');
	const periodLabel = $derived(
		INDEXER_PERIODS.find((option) => option.value === period)?.label ?? 'Last 24 hours'
	);
	const statistics = createQuery(() => ({
		queryKey: ['indexer-statistics', period],
		enabled: read,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/indexers/statistics', {
				params: { query: { period } }
			});
			if (!data) throw new Error(error?.detail ?? 'The indexer statistics could not be loaded.');
			return data;
		}
	}));

	let editing = $state<Indexer | null>(null);
	let formOpen = $state(false);
	let removing = $state<Indexer | null>(null);
	let failure = $state('');
	let selecting = $state(false);
	let selected = $state<number[]>([]);
	let bulkOpen = $state(false);
	let deleteOpen = $state(false);
	let deleteStatus = $state('');
	/** The last test result per indexer id: what it learned, or the problem text. */
	let results = $state<Record<number, { ok: boolean; text: string }>>({});
	let testing = $state<number | null>(null);

	const queryClient = useQueryClient();
	const test = createMutation(() => ({
		mutationFn: async (indexer: Indexer) => {
			testing = indexer.id;
			const { data, error } = await api.POST('/api/v1/indexers/{id}/test', {
				params: { path: { id: indexer.id } }
			});
			results[indexer.id] = data
				? { ok: true, text: testSummary(data) }
				: { ok: false, text: error?.detail ?? error?.title ?? 'The test failed.' };
		},
		onError: (error, indexer) => {
			results[indexer.id] = { ok: false, text: error.message || 'The test failed.' };
		},
		onSettled: async () => {
			testing = null;
			void queryClient.invalidateQueries({ queryKey: ['indexer-statistics'] });
			await queryClient.invalidateQueries({ queryKey: ['indexers'] });
		}
	}));
	const remove = createMutation(() => ({
		mutationFn: async (indexer: Indexer) => {
			const { error } = await api.DELETE('/api/v1/indexers/{id}', {
				params: { path: { id: indexer.id } }
			});
			if (error) throw new Error(error.detail ?? error.title);
		},
		onSuccess: () => (failure = ''),
		onError: (error) => (failure = error.message),
		onSettled: async () => {
			void queryClient.invalidateQueries({ queryKey: ['indexer-statistics'] });
			await queryClient.invalidateQueries({ queryKey: ['indexers'] });
		}
	}));
	const bulkTest = createMutation(() => ({
		mutationFn: async (ids: number[]) => {
			const { data, error } = await api.POST('/api/v1/indexers/test', {
				body: { ids: [...ids] }
			});
			if (!data) throw new Error(error?.detail ?? error?.title ?? 'The test failed.');
			return data;
		},
		onSuccess: (outcomes) => {
			failure = '';
			const next = { ...results };
			for (const outcome of outcomes) next[outcome.id] = indexerTestOutcome(outcome);
			results = next;
		},
		onError: (error) => (failure = error.message || 'The test failed.'),
		onSettled: async () => {
			void queryClient.invalidateQueries({ queryKey: ['indexer-statistics'] });
			await queryClient.invalidateQueries({ queryKey: ['indexers'] });
		}
	}));

	const selectedIndexers = $derived(
		(indexers.data ?? []).filter((indexer) => selected.includes(indexer.id))
	);
	const selectedIds = $derived(selectedIndexers.map((indexer) => indexer.id));
	const allSelected = $derived(
		(indexers.data?.length ?? 0) > 0 &&
			(indexers.data ?? []).every((indexer) => selected.includes(indexer.id))
	);
	const someSelected = $derived(selectedIds.length > 0 && !allSelected);

	function setSelecting(next: boolean) {
		selecting = next;
		if (!next) selected = [];
	}

	function setAllSelected(checked: boolean) {
		selected = checked ? (indexers.data ?? []).map((indexer) => indexer.id) : [];
	}

	function toggleSelected(id: number, checked: boolean) {
		selected = checked
			? [...selected.filter((candidate) => candidate !== id), id]
			: selected.filter((candidate) => candidate !== id);
	}

	function onDeleted(deleted: IndexerDeleted[]) {
		deleteStatus = indexerBulkDeleteSummary(deleted);
		selected = [];
		selecting = false;
	}

	function openForm(indexer: Indexer | null) {
		editing = indexer;
		formOpen = true;
	}
</script>

<svelte:head>
	<title>Indexers · Unseenarr</title>
</svelte:head>

{#if !read}
	<NoAccess anyOf={['indexers:read']} />
{:else}
	<div class="flex items-center justify-between gap-4">
		<h1 class="text-2xl font-semibold">Indexers</h1>
		{#if manage}
			<div class="flex items-center gap-2">
				<Button
					variant={selecting ? 'default' : 'outline'}
					aria-pressed={selecting}
					onclick={() => setSelecting(!selecting)}
				>
					Bulk edit
				</Button>
				<Button onclick={() => openForm(null)}>Add indexer</Button>
			</div>
		{/if}
	</div>
	<p class="mt-1 text-sm text-muted-foreground">
		Unseenarr searches these Torznab and Newznab indexers for releases. A lower priority number wins
		when two releases tie.
	</p>

	{#if failure}
		<p role="alert" class="mt-4 text-sm text-destructive">{failure}</p>
	{/if}
	{#if deleteStatus}
		<p role="status" class="mt-2 text-sm text-muted-foreground">{deleteStatus}</p>
	{/if}

	{#if selecting}
		<div class="mt-4 flex flex-wrap items-center gap-2">
			<Checkbox
				checked={allSelected}
				indeterminate={someSelected}
				aria-label="Select all indexers"
				onCheckedChange={(on) => setAllSelected(on === true)}
			/>
			<span class="text-sm text-muted-foreground">{selectedIds.length} selected</span>
			<Button size="sm" disabled={selectedIds.length === 0} onclick={() => (bulkOpen = true)}>
				Edit selected
			</Button>
			<Button
				size="sm"
				variant="outline"
				disabled={selectedIds.length === 0 || bulkTest.isPending || test.isPending}
				onclick={() => bulkTest.mutate(selectedIds)}
			>
				{bulkTest.isPending ? 'Testing…' : 'Test all'}
			</Button>
			<Button
				size="sm"
				variant="destructive"
				disabled={selectedIds.length === 0}
				onclick={() => {
					deleteStatus = '';
					deleteOpen = true;
				}}
			>
				Delete selected
			</Button>
			<Button size="sm" variant="outline" onclick={() => setSelecting(false)}>Done</Button>
		</div>
	{/if}

	{#if indexers.isPending}
		<p class="mt-4 text-muted-foreground">Loading…</p>
	{:else if indexers.isError}
		<p class="mt-4 text-destructive">{indexers.error.message}</p>
	{:else if indexers.data.length === 0}
		<p class="mt-4 text-muted-foreground">No indexer yet.</p>
	{:else}
		<Table.Root class="mt-4">
			<Table.Header>
				<Table.Row>
					{#if selecting && manage}
						<Table.Head class="w-10"><span class="sr-only">Select</span></Table.Head>
					{/if}
					<Table.Head>Name</Table.Head>
					<Table.Head>Kind</Table.Head>
					<Table.Head>URL</Table.Head>
					<Table.Head>Proxy</Table.Head>
					<Table.Head>Categories</Table.Head>
					<Table.Head>TV categories</Table.Head>
					<Table.Head>Tags</Table.Head>
					<Table.Head>Priority</Table.Head>
					<Table.Head>Uses</Table.Head>
					{#if manage}<Table.Head class="text-end">Actions</Table.Head>{/if}
				</Table.Row>
			</Table.Header>
			<Table.Body>
				{#each indexers.data as indexer (indexer.id)}
					<Table.Row>
						{#if selecting && manage}
							<Table.Cell>
								<Checkbox
									checked={selected.includes(indexer.id)}
									onCheckedChange={(on) => toggleSelected(indexer.id, on === true)}
									aria-label={`Select ${indexer.name}`}
								/>
							</Table.Cell>
						{/if}
						<Table.Cell>
							{indexer.name}
							{#if !indexer.enabled}<Badge variant="secondary" class="ms-2">Disabled</Badge>{/if}
							{#if indexer.backoffUntil && new Date(indexer.backoffUntil).getTime() > Date.now()}
								<Badge variant="secondary" class="ms-2">
									Backed off after {indexer.consecutiveFailures}
									{indexer.consecutiveFailures === 1 ? 'failure' : 'failures'} until {new Date(
										indexer.backoffUntil
									).toLocaleString()}
								</Badge>
							{/if}
							{#if indexer.apiKeyMustBeReentered}
								<Badge variant="destructive" class="ms-2">API key must be re-entered</Badge>
							{/if}
							{#if results[indexer.id]}
								<p
									role="status"
									class="mt-1 text-xs {results[indexer.id].ok
										? 'text-muted-foreground'
										: 'text-destructive'}"
								>
									{results[indexer.id].text}
								</p>
							{/if}
						</Table.Cell>
						<Table.Cell>
							<Badge variant="outline">{indexerKindLabel(indexer.kind)}</Badge>
						</Table.Cell>
						<Table.Cell class="font-mono text-xs">{indexer.url}</Table.Cell>
						<Table.Cell class="text-xs">
							{proxies.data?.find((proxy) => proxy.id === indexer.proxyId)?.name ??
								(indexer.proxyId === null ? 'None' : `#${indexer.proxyId}`)}
						</Table.Cell>
						<Table.Cell class="font-mono text-xs">{indexer.categories.join(', ')}</Table.Cell>
						<Table.Cell class="font-mono text-xs">{indexer.tvCategories.join(', ')}</Table.Cell>
						<Table.Cell class="text-xs">
							{indexer.tags
								.map((tagId) => tags.data?.find((tag) => tag.id === tagId)?.label ?? `#${tagId}`)
								.join(', ')}
						</Table.Cell>
						<Table.Cell>{indexer.priority}</Table.Cell>
						<Table.Cell>
							<div class={cn('flex flex-wrap gap-1', !indexer.enabled && 'opacity-50')}>
								{#if indexer.enableRss}<Badge variant="outline">RSS</Badge>{/if}
								{#if indexer.enableAutomaticSearch}<Badge variant="outline">Automatic</Badge>{/if}
								{#if indexer.enableInteractiveSearch}<Badge variant="outline">Interactive</Badge>{/if}
								{#if indexer.kind !== 'newznab' && indexer.enableCrossSeed}<Badge variant="outline">Cross-seed</Badge>{/if}
								{#if !indexer.enableRss && !indexer.enableAutomaticSearch && !indexer.enableInteractiveSearch && !(indexer.kind !== 'newznab' && indexer.enableCrossSeed)}
									<span class="text-xs text-muted-foreground">None</span>
								{/if}
							</div>
						</Table.Cell>
						{#if manage}
							<Table.Cell class="space-x-2 text-end">
								<Button
									variant="outline"
									size="sm"
									disabled={test.isPending || bulkTest.isPending}
									onclick={() => test.mutate(indexer)}
								>
									{testing === indexer.id ? 'Testing…' : 'Test'}
								</Button>
								<Button variant="outline" size="sm" onclick={() => openForm(indexer)}>Edit</Button>
								<Button variant="outline" size="sm" onclick={() => (removing = indexer)}>
									Remove
								</Button>
							</Table.Cell>
						{/if}
					</Table.Row>
				{/each}
			</Table.Body>
		</Table.Root>
	{/if}

	<div class="mt-8 flex flex-wrap items-end justify-between gap-4">
		<div>
			<h2 class="text-lg font-semibold">Statistics</h2>
			<p class="mt-1 text-sm text-muted-foreground">
				Requests, grabs and failures from the indexer history. Current limit use counts queries and
				grabs in the current UTC hour and day. Limits count Unseenarr operations, not the HTTP
				requests one operation makes to the tracker. The average answer time includes failed rows,
				and imports come from downloads that ended in imported.
			</p>
		</div>
		<Field.Field class="w-44">
			<Field.FieldLabel for="indexer-statistics-period">Period</Field.FieldLabel>
			<Select.Root
				type="single"
				value={period}
				onValueChange={(value) => {
					if (value) period = value as IndexerPeriod;
				}}
			>
				<Select.Trigger id="indexer-statistics-period" class="w-full">
					{periodLabel}
				</Select.Trigger>
				<Select.Content>
					<Select.Group>
						{#each INDEXER_PERIODS as option (option.value)}
							<Select.Item value={option.value} label={option.label} />
						{/each}
					</Select.Group>
				</Select.Content>
			</Select.Root>
		</Field.Field>
	</div>

	{#if statistics.isPending}
		<p class="mt-4 text-muted-foreground">Loading statistics…</p>
	{:else if statistics.isError}
		<p class="mt-4 text-sm text-destructive">{statistics.error.message}</p>
	{:else if statistics.data.indexers.length > 0}
		<Table.Root class="mt-4">
			<Table.Header>
				<Table.Row>
					<Table.Head>Indexer</Table.Head>
					<Table.Head>Queries</Table.Head>
					<Table.Head>Grabs</Table.Head>
					<Table.Head>Failures</Table.Head>
					<Table.Head>Average answer</Table.Head>
					<Table.Head>Imports</Table.Head>
					<Table.Head>This hour</Table.Head>
					<Table.Head>Today</Table.Head>
				</Table.Row>
			</Table.Header>
			<Table.Body>
				{#each statistics.data.indexers as stat (stat.indexerId)}
					<Table.Row>
						<Table.Cell>{stat.indexerName}</Table.Cell>
						<Table.Cell>{stat.queries}</Table.Cell>
						<Table.Cell>{stat.grabs}</Table.Cell>
						<Table.Cell>{stat.failures}</Table.Cell>
						<Table.Cell>{formatAnswerMs(stat.averageAnswerMs)}</Table.Cell>
						<Table.Cell>{stat.imports}</Table.Cell>
						<Table.Cell class="text-xs">{formatLimitUse(stat.currentHour)}</Table.Cell>
						<Table.Cell class="text-xs">{formatLimitUse(stat.currentDay)}</Table.Cell>
					</Table.Row>
				{/each}
			</Table.Body>
		</Table.Root>
	{/if}

	{#if manage}
		<IndexerFormDialog
			bind:open={formOpen}
			indexer={editing}
			tags={tags.data ?? []}
			proxies={proxies.data ?? []}
		/>
		<IndexerBulkEditDialog
			bind:open={bulkOpen}
			ids={selectedIds}
			tags={tags.data ?? []}
			proxies={proxies.data ?? []}
			onsaved={() => setSelecting(false)}
		/>
		<IndexerBulkDeleteDialog
			bind:open={deleteOpen}
			indexers={selectedIndexers}
			ondeleted={onDeleted}
		/>
	{/if}

	<AlertDialog.Root open={removing !== null} onOpenChange={(open) => !open && (removing = null)}>
		<AlertDialog.Content>
			<AlertDialog.Header>
				<AlertDialog.Title>Remove this indexer?</AlertDialog.Title>
				<AlertDialog.Description>
					Unseenarr no longer searches {removing?.name}.
				</AlertDialog.Description>
			</AlertDialog.Header>
			<AlertDialog.Footer>
				<AlertDialog.Cancel>Cancel</AlertDialog.Cancel>
				<AlertDialog.Action
					onclick={() => {
						if (removing) remove.mutate(removing);
						removing = null;
					}}
				>
					Remove
				</AlertDialog.Action>
			</AlertDialog.Footer>
		</AlertDialog.Content>
	</AlertDialog.Root>

	<DefinitionsSection />
{/if}
