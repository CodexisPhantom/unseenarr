<script lang="ts">
	import { onDestroy } from 'svelte';
	import { createQuery, useQueryClient } from '@tanstack/svelte-query';
	import ArrowDownIcon from '@lucide/svelte/icons/arrow-down';
	import ArrowUpIcon from '@lucide/svelte/icons/arrow-up';
	import { api } from '#lib/api/client.js';
	import NoAccess from '#lib/components/no-access.svelte';
	import * as Alert from '#lib/components/ui/alert/index.js';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import * as Card from '#lib/components/ui/card/index.js';
	import { Checkbox } from '#lib/components/ui/checkbox/index.js';
	import * as Field from '#lib/components/ui/field/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import * as Select from '#lib/components/ui/select/index.js';
	import * as Table from '#lib/components/ui/table/index.js';
	import {
		EMPTY_FILTERS,
		filterReleases,
		matchLabel,
		optionalNumber,
		parseDoneEvent,
		parseIndexerEvent,
		resultIndexers,
		searchStreamUrl,
		sortReleases,
		type FreeTextRelease,
		type FreeTextSortKey,
		type LibraryMatch,
		type SortDirection
	} from '#lib/free-text-search.js';
	import { formatAge, grabProblemMessage } from '#lib/releases.js';
	import { formatBytes } from '#lib/root-folders.js';
	import { session } from '#lib/session.svelte.js';

	const allowed = $derived(session.can('search:run'));
	const canGrab = $derived(session.can('release:grab'));
	const canStandalone = $derived(session.can('queue:manage'));

	let query = $state('');
	let categoryId = $state('all');
	let searchIndexerId = $state('all');

	let releases = $state.raw<FreeTextRelease[]>([]);
	let errors = $state.raw<{ indexerId: number; indexerName: string; message: string }[]>([]);
	let pending = $state(false);
	let finished = $state(false);
	let answered = $state(0);
	let expectedIndexers = $state(0);
	let streamError = $state('');
	let source: EventSource | null = null;

	let filterIndexerId = $state('all');
	let minSeeders = $state('');
	let maxAgeDays = $state('');
	let maxSizeGb = $state('');
	let sortKey = $state<FreeTextSortKey | null>(null);
	let direction = $state<SortDirection>('asc');

	let selected = $state.raw<string[]>([]);
	let grabbing = $state.raw<string[]>([]);
	let grabFailures = $state.raw<Record<string, string>>({});
	let grabbedIds = $state.raw<string[]>([]);
	let grabbedKeys = $state.raw<string[]>([]);
	let statusMessage = $state('');

	const queryClient = useQueryClient();

	const options = createQuery(() => ({
		queryKey: ['free-text-search-options'],
		enabled: allowed,
		retry: false,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/releases/search/options');
			if (!data) throw new Error(error?.detail ?? error?.title ?? 'The search options could not be loaded.');
			return data;
		}
	}));

	const columns: { key: FreeTextSortKey; label: string; end?: boolean }[] = [
		{ key: 'title', label: 'Title' },
		{ key: 'indexer', label: 'Indexer' },
		{ key: 'size', label: 'Size', end: true },
		{ key: 'age', label: 'Age', end: true },
		{ key: 'seeders', label: 'Seeders', end: true }
	];

	const filters = $derived({
		...EMPTY_FILTERS,
		indexerId: filterIndexerId === 'all' ? null : Number(filterIndexerId),
		minSeeders: optionalNumber(minSeeders),
		maxAgeDays: optionalNumber(maxAgeDays),
		maxSizeGb: optionalNumber(maxSizeGb)
	});
	const filtered = $derived(filterReleases(releases, filters));
	const rows = $derived(sortReleases(filtered, sortKey, direction));
	const indexerChoices = $derived(resultIndexers(releases));
	const selectedRows = $derived(
		rows.filter((release) => selected.includes(release.id) && !grabbedIds.includes(release.id))
	);
	const allSelected = $derived(
		rows.length > 0 &&
			rows.every((release) => selected.includes(release.id) || grabbedIds.includes(release.id))
	);

	function grabKey(releaseId: string, match?: LibraryMatch): string {
		return match ? `${releaseId}:${match.kind}:${match.id}` : `${releaseId}:standalone`;
	}

	function closeStream() {
		source?.close();
		source = null;
	}

	onDestroy(closeStream);

	function startSearch() {
		const text = query.trim();
		if (text === '') {
			streamError = 'Enter text to search for.';
			return;
		}
		closeStream();
		releases = [];
		errors = [];
		answered = 0;
		expectedIndexers =
			searchIndexerId === 'all' ? (options.data?.indexers.length ?? 0) : 1;
		finished = false;
		pending = true;
		streamError = '';
		statusMessage = '';
		selected = [];
		grabbedIds = [];
		grabbedKeys = [];
		grabFailures = {};
		filterIndexerId = 'all';
		minSeeders = '';
		maxAgeDays = '';
		maxSizeGb = '';
		sortKey = null;
		direction = 'asc';

		if (typeof EventSource === 'undefined') {
			pending = false;
			streamError = 'This browser cannot stream search results.';
			return;
		}
		const url = searchStreamUrl({
			query: text,
			categoryId: categoryId === 'all' ? null : Number(categoryId),
			indexerId: searchIndexerId === 'all' ? null : Number(searchIndexerId)
		});
		const eventSource = new EventSource(url);
		source = eventSource;
		eventSource.addEventListener('indexer', (event) => {
			if (source !== eventSource) return;
			const data = parseIndexerEvent((event as MessageEvent).data);
			if (!data) return;
			answered += 1;
			if (data.releases.length > 0) releases = [...releases, ...data.releases];
			if (data.error) errors = [...errors, data.error];
		});
		eventSource.addEventListener('done', (event) => {
			if (source !== eventSource) return;
			const done = parseDoneEvent((event as MessageEvent).data);
			if (done) expectedIndexers = done.indexers;
			finished = true;
			pending = false;
			closeStream();
		});
		eventSource.onerror = () => {
			if (source !== eventSource) return;
			closeStream();
			pending = false;
			finished = true;
			streamError = 'The search stream ended before every indexer answered.';
		};
	}

	function stopSearch() {
		closeStream();
		pending = false;
		finished = true;
		statusMessage = 'Search stopped.';
	}

	function sortBy(key: FreeTextSortKey) {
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

	function ariaSort(key: FreeTextSortKey) {
		if (sortKey !== key) return 'none';
		return direction === 'asc' ? 'ascending' : 'descending';
	}

	function toggleSelected(id: string) {
		selected = selected.includes(id)
			? selected.filter((candidate) => candidate !== id)
			: [...selected, id];
	}

	function toggleAll(on: boolean) {
		const ids = rows
			.filter((release) => !grabbedIds.includes(release.id))
			.map((release) => release.id);
		selected = on ? ids : [];
	}

	async function grabOne(release: FreeTextRelease, match?: LibraryMatch): Promise<boolean> {
		const key = grabKey(release.id, match);
		grabbing = [...grabbing, release.id];
		grabFailures = { ...grabFailures, [release.id]: '' };
		try {
			const body = match
				? match.kind === 'movie'
					? { id: release.id, movieId: match.id }
					: { id: release.id, showId: match.id }
				: { id: release.id };
			const { data, error, response } = await api.POST('/api/v1/releases/grab', { body });
			if (!data) {
				grabFailures = {
					...grabFailures,
					[release.id]: grabProblemMessage(error, response.status)
				};
				return false;
			}
			grabbedIds = [...grabbedIds, release.id];
			grabbedKeys = [...grabbedKeys, key];
			selected = selected.filter((id) => id !== release.id);
			statusMessage = match
				? `Grabbed ${release.title} for ${match.title}. Track it in Activity.`
				: `Grabbed ${release.title}. Track it in the download client.`;
			await queryClient.invalidateQueries({ queryKey: ['queue'] });
			return true;
		} finally {
			grabbing = grabbing.filter((id) => id !== release.id);
		}
	}

	async function grabSelected() {
		let successes = 0;
		for (const release of selectedRows) {
			if (await grabOne(release)) successes += 1;
		}
		if (successes > 0) {
			statusMessage = `Grabbed ${successes} release${successes === 1 ? '' : 's'}.`;
		}
	}
</script>

<svelte:head>
	<title>Search · Unseenarr</title>
</svelte:head>

{#if !allowed}
	<NoAccess anyOf={['search:run']} />
{:else}
	<div class="max-w-7xl">
		<h1 class="text-2xl font-semibold">Search</h1>
		<p class="mt-1 max-w-2xl text-sm text-muted-foreground">
			Search every indexer by text, category and indexer. Results appear as each indexer
			answers. Match a result to a library movie or show to import it, or send it straight
			to a download client.
		</p>

		<Card.Root class="mt-4">
			<Card.Content>
				<form onsubmit={(event) => { event.preventDefault(); startSearch(); }}>
					<Field.FieldGroup class="flex flex-row flex-wrap items-end gap-3">
						<Field.Field class="min-w-56 flex-1">
							<Field.FieldLabel for="search-query">Search text</Field.FieldLabel>
							<Input
								id="search-query"
								bind:value={query}
								placeholder="Movie, show, album, book or release name"
							/>
						</Field.Field>
						<Field.Field class="min-w-40">
							<Field.FieldLabel for="search-category">Category</Field.FieldLabel>
							<Select.Root
								type="single"
								value={categoryId}
								onValueChange={(value) => (categoryId = value)}
							>
								<Select.Trigger id="search-category" class="w-48">
									{(options.data?.categories.find((choice) => String(choice.id) === categoryId)
										?.name ?? 'All categories')}
								</Select.Trigger>
								<Select.Content>
									<Select.Group>
										<Select.Item value="all" label="All categories" />
										{#each options.data?.categories ?? [] as category (category.id)}
											<Select.Item value={String(category.id)} label={category.name} />
										{/each}
									</Select.Group>
								</Select.Content>
							</Select.Root>
						</Field.Field>
						<Field.Field class="min-w-40">
							<Field.FieldLabel for="search-indexer">Indexer</Field.FieldLabel>
							<Select.Root
								type="single"
								value={searchIndexerId}
								onValueChange={(value) => (searchIndexerId = value)}
							>
								<Select.Trigger id="search-indexer" class="w-48">
									{(options.data?.indexers.find((choice) => String(choice.id) === searchIndexerId)
										?.name ?? 'All indexers')}
								</Select.Trigger>
								<Select.Content>
									<Select.Group>
										<Select.Item value="all" label="All indexers" />
										{#each options.data?.indexers ?? [] as indexer (indexer.id)}
											<Select.Item value={String(indexer.id)} label={indexer.name} />
										{/each}
									</Select.Group>
								</Select.Content>
							</Select.Root>
						</Field.Field>
						<div class="flex gap-2">
							<Button type="submit" disabled={pending}>
								{pending ? 'Searching…' : 'Search'}
							</Button>
							{#if pending}
								<Button variant="outline" onclick={stopSearch}>Stop</Button>
							{/if}
						</div>
					</Field.FieldGroup>
				</form>
				{#if options.isError}
					<Alert.Root variant="destructive" class="mt-3">
						<Alert.Description>{options.error.message}</Alert.Description>
					</Alert.Root>
				{/if}
			</Card.Content>
		</Card.Root>

		{#if streamError}
			<Alert.Root variant="destructive" class="mt-4">
				<Alert.Description>{streamError}</Alert.Description>
			</Alert.Root>
		{/if}
		{#if errors.length > 0}
			<Alert.Root variant="destructive" class="mt-4">
				<Alert.Description>
					<ul class="grid gap-1">
						{#each errors as problem (problem.indexerId)}
							<li><strong>{problem.indexerName}</strong>: {problem.message}</li>
						{/each}
					</ul>
				</Alert.Description>
			</Alert.Root>
		{/if}
		{#if statusMessage}
			<p role="status" class="mt-4 text-sm text-muted-foreground">{statusMessage}</p>
		{/if}

		{#if pending}
			<p role="status" class="mt-4 text-sm text-muted-foreground">
				Searching… {answered}{#if expectedIndexers > 0}/{expectedIndexers}{/if} answered
			</p>
		{:else if !finished && releases.length === 0}
			<p class="mt-4 text-sm text-muted-foreground">
				Start with a title or release name. Category and indexer narrow the query.
			</p>
		{/if}

		{#if releases.length > 0 || finished}
			<div class="mt-4 flex flex-wrap items-end gap-3">
				<Field.Field class="w-44">
					<Field.FieldLabel for="filter-indexer">Indexer</Field.FieldLabel>
					<Select.Root
						type="single"
						value={filterIndexerId}
						onValueChange={(value) => (filterIndexerId = value)}
					>
						<Select.Trigger id="filter-indexer" class="w-44">
							{indexerChoices.find((choice) => String(choice.id) === filterIndexerId)?.name ??
								'All indexers'}
						</Select.Trigger>
						<Select.Content>
							<Select.Group>
								<Select.Item value="all" label="All indexers" />
								{#each indexerChoices as choice (choice.id)}
									<Select.Item value={String(choice.id)} label={choice.name} />
								{/each}
							</Select.Group>
						</Select.Content>
					</Select.Root>
				</Field.Field>
				<Field.Field class="w-28">
					<Field.FieldLabel for="filter-seeders">Min seeders</Field.FieldLabel>
					<Input id="filter-seeders" type="number" min="0" bind:value={minSeeders} />
				</Field.Field>
				<Field.Field class="w-28">
					<Field.FieldLabel for="filter-age">Max age days</Field.FieldLabel>
					<Input id="filter-age" type="number" min="0" bind:value={maxAgeDays} />
				</Field.Field>
				<Field.Field class="w-28">
					<Field.FieldLabel for="filter-size">Max size GB</Field.FieldLabel>
					<Input id="filter-size" type="number" min="0" bind:value={maxSizeGb} />
				</Field.Field>
				{#if canStandalone && selectedRows.length > 0}
					<Button disabled={grabbing.length > 0} onclick={grabSelected}>
						Grab selected ({selectedRows.length})
					</Button>
				{/if}
			</div>

			{#if releases.length === 0 && finished}
				<p class="mt-4 text-sm text-muted-foreground">No releases matched this search.</p>
			{:else if releases.length === 0 && pending}
				<!-- Results appear here as each indexer answers. -->
			{:else if rows.length === 0}
				<p class="mt-4 text-sm text-muted-foreground">No results pass these filters.</p>
			{:else}
				<Table.Root class="mt-4">
					<Table.Header>
						<Table.Row>
							{#if canStandalone}
								<Table.Head class="w-10">
									<Checkbox
										checked={allSelected}
										onCheckedChange={(on) => toggleAll(on === true)}
										aria-label="Select all results"
									/>
								</Table.Head>
							{/if}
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
											{#if direction === 'asc'}
												<ArrowUpIcon data-icon="inline-end" />
											{:else}
												<ArrowDownIcon data-icon="inline-end" />
											{/if}
										{/if}
									</Button>
								</Table.Head>
							{/each}
							{#if canGrab}
								<Table.Head class="text-end">Grab</Table.Head>
							{/if}
						</Table.Row>
					</Table.Header>
					<Table.Body>
						{#each rows as release (release.id)}
							{@const busy = grabbing.includes(release.id)}
							{@const grabbed = grabbedIds.includes(release.id)}
							<Table.Row>
								{#if canStandalone}
									<Table.Cell>
										<Checkbox
											checked={selected.includes(release.id) || grabbed}
											disabled={grabbed}
											onCheckedChange={() => toggleSelected(release.id)}
											aria-label={`Select ${release.title}`}
										/>
									</Table.Cell>
								{/if}
								<Table.Cell class="max-w-md whitespace-normal break-all font-medium">
									{release.title}
									<div class="mt-1 flex flex-wrap items-center gap-1">
										<Badge variant="outline">{release.protocol}</Badge>
										{#if release.freeleech}
											<Badge variant="secondary">Freeleech</Badge>
										{/if}
										{#if release.passwordProtected}
											<Badge variant="destructive">Password</Badge>
										{/if}
										{#if release.categories.length > 0}
											<span class="text-xs font-normal text-muted-foreground">
												{release.categories.join(', ')}
											</span>
										{/if}
									</div>
									{#if grabFailures[release.id]}
										<p class="mt-1 text-xs font-normal text-destructive">
											{grabFailures[release.id]}
										</p>
									{/if}
								</Table.Cell>
								<Table.Cell>{release.indexerName}</Table.Cell>
								<Table.Cell class="text-end">{formatBytes(release.size)}</Table.Cell>
								<Table.Cell class="text-end">{formatAge(release.ageHours)}</Table.Cell>
								<Table.Cell class="text-end">{release.seeders ?? '—'}</Table.Cell>
								{#if canGrab}
									<Table.Cell class="text-end">
										<div class="flex flex-wrap justify-end gap-1">
											{#each release.libraryMatches as match (`${match.kind}:${match.id}`)}
												<Button
													variant="outline"
													size="xs"
													disabled={busy || grabbed}
													title={matchLabel(match)}
													onclick={() => grabOne(release, match)}
												>
													{#if grabbedKeys.includes(grabKey(release.id, match))}
														Grabbed
													{:else}
														Grab for {match.title} ({match.year})
													{/if}
												</Button>
											{/each}
											{#if canStandalone}
												<Button
													variant={release.libraryMatches.length > 0 ? 'secondary' : 'outline'}
													size="xs"
													disabled={busy || grabbed}
													title="Send to the download client in its own category. The importer will not pick it up."
													onclick={() => grabOne(release)}
												>
													{#if grabbedKeys.includes(grabKey(release.id))}
														Grabbed
													{:else if busy}
														Grabbing…
													{:else}
														Grab
													{/if}
												</Button>
											{/if}
										</div>
									</Table.Cell>
								{/if}
							</Table.Row>
						{/each}
					</Table.Body>
				</Table.Root>
			{/if}
		{/if}
	</div>
{/if}
