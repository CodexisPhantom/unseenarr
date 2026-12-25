<script lang="ts">
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import {
		duplicateShowTargets,
		episodeLabels,
		pickQualityProfile,
		remainingShowRows,
		selectId,
		selectedShowItems,
		showAdoptable,
		showQualityProfiles,
		showReviewRows,
		showStatusNames,
		summarizeShows,
		unmatchedFileCount,
		withShowMatch,
		type AdoptFailure,
		type ShowReviewRow,
		type ShowSummary
	} from '#lib/show-adopt.js';
	import { monitorNewItemsNames, monitorOptionNames, type ShowLookup } from '#lib/shows.js';
	import ShowAdoptMatchDialog from '#lib/components/show-adopt-match-dialog.svelte';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import { Checkbox } from '#lib/components/ui/checkbox/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import * as Select from '#lib/components/ui/select/index.js';
	import { Switch } from '#lib/components/ui/switch/index.js';
	import * as Table from '#lib/components/ui/table/index.js';
	import { formatBytes, rootFoldersForKind } from '#lib/root-folders.js';
	import { session } from '#lib/session.svelte.js';

	const canReadProfiles = $derived(session.can('profiles:read'));

	const rootFolders = createQuery(() => ({
		queryKey: ['root-folders'],
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/root-folders');
			if (!data) throw new Error(error?.detail ?? 'The root folders could not be loaded.');
			return data;
		}
	}));
	const profiles = createQuery(() => ({
		queryKey: ['quality-profiles'],
		enabled: canReadProfiles,
		retry: false,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/quality-profiles');
			if (!data) {
				throw new Error(error?.detail ?? error?.title ?? 'The profiles could not be loaded.');
			}
			return data;
		}
	}));

	let rootFolderId = $state<number | null>(null);
	let profileChoice = $state<number | null>(null);
	let monitored = $state(true);
	let monitorOption = $state('all');
	let monitorNewItems = $state('all');
	let rows = $state<ShowReviewRow[]>([]);
	let scannedRoot = $state<number | null>(null);
	let failure = $state('');
	let summary = $state<ShowSummary | null>(null);
	let failures = $state<AdoptFailure[]>([]);
	let fixing = $state<number | null>(null);
	let fixOpen = $state(false);

	const showRootFolders = $derived(rootFoldersForKind(rootFolders.data ?? [], 'show'));

	// Default to the first root folder once it loads.
	$effect(() => {
		if (rootFolderId === null && showRootFolders.length) rootFolderId = showRootFolders[0].id;
	});

	const showProfiles = $derived(showQualityProfiles(profiles.data ?? []));
	const selectedProfile = $derived(pickQualityProfile(profileChoice, showProfiles));
	const profileId = $derived(selectedProfile?.id ?? null);
	const profileLocked = $derived(
		profiles.isPending || profiles.isError || showProfiles.length === 0
	);
	const profileLabel = $derived(
		selectedProfile?.name ??
			(profiles.isPending
				? 'Loading…'
				: profiles.isError
					? 'Profiles unavailable'
					: showProfiles.length === 0
						? 'No show profile'
						: 'Choose a profile')
	);

	const selected = $derived(selectedShowItems(rows));
	const repeated = $derived(duplicateShowTargets(rows));
	const selectable = $derived(rows.filter(showAdoptable));
	const allSelected = $derived(selectable.length > 0 && selectable.every((row) => row.include));
	const someSelected = $derived(selectable.some((row) => row.include));

	const queryClient = useQueryClient();
	const scan = createMutation(() => ({
		mutationFn: async (id: number) => {
			const { data, error } = await api.POST('/api/v1/library/shows/scan', {
				body: { rootFolderId: id }
			});
			if (!data) throw new Error(error?.detail ?? error?.title ?? 'The scan failed.');
			return { id, data };
		},
		onSuccess: ({ id, data }) => {
			failure = '';
			summary = null;
			failures = [];
			scannedRoot = id;
			rows = showReviewRows(data.folders);
		},
		onError: (error) => (failure = error.message)
	}));

	const adopt = createMutation(() => ({
		mutationFn: async () => {
			if (scannedRoot === null) throw new Error('Choose a root folder.');
			if (canReadProfiles && profileId === null) throw new Error('Choose a quality profile.');
			const { data, error } = await api.POST('/api/v1/library/shows/adopt', {
				body: {
					rootFolderId: scannedRoot,
					...(canReadProfiles && profileId !== null
						? { qualityProfileIds: [profileId] }
						: {}),
					monitored,
					monitorOption,
					monitorNewItems,
					shows: selected
				}
			});
			if (!data) throw new Error(error?.detail ?? error?.title ?? 'The adoption failed.');
			return data;
		},
		onSuccess: (result) => {
			failure = '';
			summary = summarizeShows(result, rows.length - selected.length);
			failures = result.failed;
			rows = remainingShowRows(rows, result);
			void queryClient.invalidateQueries({ queryKey: ['shows'] });
			void queryClient.invalidateQueries({ queryKey: ['root-folders'] });
		},
		onError: (error) => (failure = error.message)
	}));

	function setAll(on: boolean) {
		rows = rows.map((row) => (showAdoptable(row) ? { ...row, include: on } : row));
	}

	function setInclude(index: number, on: boolean) {
		rows[index] = { ...rows[index], include: on };
	}

	function fix(show: ShowLookup) {
		if (fixing === null) return;
		rows[fixing] = withShowMatch(rows[fixing], show);
	}

	function badgeVariant(row: ShowReviewRow) {
		if (row.corrected) return 'default' as const;
		return row.folder.status === 'matched' ? ('secondary' as const) : ('outline' as const);
	}

	const rootPath = $derived(showRootFolders.find((folder) => folder.id === rootFolderId)?.path);
</script>

<div class="mt-4 flex flex-wrap items-end gap-2">
	<div class="grid gap-2">
		<Label for="adopt-show-root">Root folder</Label>
		<Select.Root
			type="single"
			value={rootFolderId === null ? '' : String(rootFolderId)}
			onValueChange={(value) => (rootFolderId = selectId(value))}
		>
			<Select.Trigger id="adopt-show-root" class="w-72 max-w-full font-mono text-xs">
				{rootPath ?? (rootFolders.isPending ? 'Loading…' : 'Choose a root folder')}
			</Select.Trigger>
			<Select.Content>
				{#each showRootFolders as folder (folder.id)}
					<Select.Item value={String(folder.id)} label={folder.path} />
				{/each}
			</Select.Content>
		</Select.Root>
	</div>
	<Button
		disabled={rootFolderId === null || scan.isPending}
		onclick={() => rootFolderId !== null && scan.mutate(rootFolderId)}
	>
		{scan.isPending ? 'Scanning…' : 'Scan'}
	</Button>
</div>
{#if rootFolders.isError}
	<p role="alert" class="mt-2 text-sm text-destructive">{rootFolders.error.message}</p>
{:else if rootFolders.isSuccess && showRootFolders.length === 0}
	<p class="mt-2 text-sm text-muted-foreground">Add a show root folder in the settings first.</p>
{/if}

{#if failure}
	<p role="alert" class="mt-4 text-sm text-destructive">{failure}</p>
{/if}

{#if summary}
	<section class="mt-4 rounded-lg border p-4" aria-labelledby="adopt-show-summary">
		<h2 id="adopt-show-summary" class="font-semibold">Adoption finished</h2>
		<p class="mt-1 text-sm">
			{summary.adopted}
			{summary.adopted === 1 ? 'show' : 'shows'} adopted with {summary.files}
			{summary.files === 1 ? 'file' : 'files'}
			{#if summary.unmatchedFiles > 0}
				({summary.unmatchedFiles} {summary.unmatchedFiles === 1 ? 'file matched' : 'files matched'} no
				episode and {summary.unmatchedFiles === 1 ? 'was' : 'were'} not stored)
			{/if}, {summary.failed} failed, {summary.skipped} left out.
		</p>
		{#if failures.length > 0}
			<ul class="mt-2 grid gap-1 text-sm">
				{#each failures as item (item.folderName)}
					<li>
						<code class="break-all">{item.folderName}</code>:
						<span class="text-destructive">{item.message}</span>
					</li>
				{/each}
			</ul>
		{/if}
	</section>
{/if}

{#if scannedRoot !== null && !scan.isPending}
	{#if rows.length === 0}
		<p class="mt-4 text-muted-foreground">
			{summary ? 'No folder is left to review.' : 'No new folder found in this root folder.'}
		</p>
	{:else}
		<div class="mt-6 flex flex-wrap items-end gap-4">
			{#if canReadProfiles}
				<div class="grid gap-2">
					<Label for="adopt-show-profile">Quality profile</Label>
					<Select.Root
						type="single"
						value={profileId === null ? '' : String(profileId)}
						disabled={profileLocked}
						onValueChange={(value) => (profileChoice = selectId(value))}
					>
						<Select.Trigger id="adopt-show-profile" class="w-56" disabled={profileLocked}>
							{profileLabel}
						</Select.Trigger>
						<Select.Content>
							<Select.Group>
								{#each showProfiles as profile (profile.id)}
									<Select.Item value={String(profile.id)} label={profile.name} />
								{/each}
							</Select.Group>
						</Select.Content>
					</Select.Root>
					{#if profiles.isPending}
						<p class="max-w-56 text-xs text-muted-foreground">Loading show quality profiles…</p>
					{:else if profiles.isError}
						<div class="grid max-w-56 gap-2">
							<p role="alert" class="text-xs text-destructive">{profiles.error.message}</p>
							<Button
								variant="outline"
								size="sm"
								disabled={profiles.isFetching}
								onclick={() => void profiles.refetch()}
							>
								Retry
							</Button>
						</div>
					{:else if showProfiles.length === 0}
						<p class="max-w-56 text-xs text-muted-foreground">
							No show quality profile exists. Add one under Settings, Profiles before adopting
							shows.
						</p>
					{/if}
				</div>
			{:else}
				<div class="grid gap-2">
					<Label>Quality profile</Label>
					<p class="max-w-56 text-xs text-muted-foreground">
						Choosing a profile needs <code>profiles:read</code>. The default show profile will be
						used.
					</p>
				</div>
			{/if}
			<Label class="gap-2 pb-2 font-normal">
				<Switch bind:checked={monitored} />
				Monitored
			</Label>
			<div class="grid gap-2">
				<Label for="adopt-show-monitor-option">Episodes</Label>
				<Select.Root type="single" bind:value={monitorOption}>
					<Select.Trigger id="adopt-show-monitor-option" class="w-52">
						{monitorOptionNames[monitorOption] ?? monitorOption}
					</Select.Trigger>
					<Select.Content>
						{#each Object.entries(monitorOptionNames) as [value, label] (value)}
							<Select.Item {value} {label} />
						{/each}
					</Select.Content>
				</Select.Root>
			</div>
			<div class="grid gap-2">
				<Label for="adopt-show-monitor-new-items">New items</Label>
				<Select.Root type="single" bind:value={monitorNewItems}>
					<Select.Trigger id="adopt-show-monitor-new-items" class="w-52">
						{monitorNewItemsNames[monitorNewItems] ?? monitorNewItems}
					</Select.Trigger>
					<Select.Content>
						{#each Object.entries(monitorNewItemsNames) as [value, label] (value)}
							<Select.Item {value} {label} />
						{/each}
					</Select.Content>
				</Select.Root>
			</div>
			<div class="ms-auto flex items-center gap-3 pb-1">
				<span class="text-sm text-muted-foreground">
					{selected.length} of {rows.length} selected
				</span>
				<Button
					disabled={selected.length === 0 ||
						(canReadProfiles && profileId === null) ||
						adopt.isPending}
					onclick={() => adopt.mutate()}
				>
					{adopt.isPending ? 'Adopting…' : `Adopt ${selected.length}`}
				</Button>
			</div>
		</div>
		{#if repeated.size > 0}
			<p class="mt-2 text-sm text-destructive">
				More than one selected folder points at the same show. Only the first can be adopted.
			</p>
		{/if}

		<Table.Root class="mt-4">
			<Table.Header>
				<Table.Row>
					<Table.Head class="w-10">
						<Checkbox
							aria-label="Select all"
							checked={allSelected}
							indeterminate={someSelected && !allSelected}
							disabled={selectable.length === 0}
							onCheckedChange={(on) => setAll(on === true)}
						/>
					</Table.Head>
					<Table.Head>Folder</Table.Head>
					<Table.Head>Match</Table.Head>
					<Table.Head>Video files</Table.Head>
					<Table.Head class="text-end">Actions</Table.Head>
				</Table.Row>
			</Table.Header>
			<Table.Body>
				{#each rows as row, index (row.folder.folderName)}
					<Table.Row>
						<Table.Cell>
							<Checkbox
								aria-label={`Adopt ${row.folder.folderName}`}
								checked={row.include}
								disabled={!showAdoptable(row)}
								onCheckedChange={(on) => setInclude(index, on === true)}
							/>
						</Table.Cell>
						<Table.Cell class="font-mono text-xs break-all">{row.folder.folderName}</Table.Cell>
						<Table.Cell>
							{#if row.tmdbId !== null || row.tvdbId !== null}
								<span class="font-medium">{row.matchTitle}</span>
								<span class="text-muted-foreground">({row.matchYear ?? '—'})</span>
							{:else}
								<span class="text-muted-foreground">—</span>
							{/if}
							<Badge variant={badgeVariant(row)} class="ms-2">
								{row.corrected ? 'Corrected' : showStatusNames[row.folder.status]}
							</Badge>
						</Table.Cell>
						<Table.Cell class="text-xs">
							{#if row.folder.files.length === 0}
								<span class="text-muted-foreground">None</span>
							{:else}
								<ul class="grid max-h-48 gap-1 overflow-y-auto">
									{#each row.folder.files as file (file.relativePath)}
										{@const labels = episodeLabels(file)}
										<li>
											<span class="font-mono break-all">{file.relativePath}</span>
											{#if labels}
												<span class="text-muted-foreground">
													({labels}) {formatBytes(file.size)}
												</span>
											{:else}
												<span class="text-destructive">No episode matched — not stored</span>
											{/if}
										</li>
									{/each}
								</ul>
								{#if unmatchedFileCount(row.folder) > 0}
									<p class="mt-1 text-muted-foreground">
										{unmatchedFileCount(row.folder)} of {row.folder.files.length} files match no
										episode and will not be stored.
									</p>
								{/if}
							{/if}
						</Table.Cell>
						<Table.Cell class="text-end">
							{#if session.can('library:add') && row.folder.files.length > 0}
								<Button variant="outline" size="sm" onclick={() => {
									fixing = index;
									fixOpen = true;
								}}>
									{row.tmdbId === null && row.tvdbId === null ? 'Find match' : 'Change match'}
								</Button>
							{/if}
						</Table.Cell>
					</Table.Row>
				{/each}
			</Table.Body>
		</Table.Root>
	{/if}
{/if}

{#if fixing !== null && rows[fixing]}
	<ShowAdoptMatchDialog
		bind:open={fixOpen}
		folderName={rows[fixing].folder.folderName}
		term={rows[fixing].folder.title}
		onselect={fix}
	/>
{/if}
