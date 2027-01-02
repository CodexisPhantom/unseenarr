<script lang="ts">
	import { untrack } from 'svelte';
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import FieldError from '#lib/components/field-error.svelte';
	import NoAccess from '#lib/components/no-access.svelte';
	import * as AlertDialog from '#lib/components/ui/alert-dialog/index.js';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import { Checkbox } from '#lib/components/ui/checkbox/index.js';
	import * as Dialog from '#lib/components/ui/dialog/index.js';
	import * as Field from '#lib/components/ui/field/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import * as Select from '#lib/components/ui/select/index.js';
	import { Switch } from '#lib/components/ui/switch/index.js';
	import * as Table from '#lib/components/ui/table/index.js';
	import {
		APP_KINDS,
		SYNC_LEVELS,
		appDraftOf,
		appErrors,
		appFormProblem,
		appKindLabel,
		appPatchBody,
		bulkSyncResults,
		defaultCategories,
		formatCategories,
		isAppKind,
		isSyncLevel,
		newAppBody,
		profileChanges,
		profileDraftOf,
		profileErrors,
		syncLevelLabel,
		syncReportText,
		takeoverCandidateId,
		takeoverRequestBody,
		takeoverText,
		type AppDraft,
		type IndexerApp,
		type IndexerSyncSettings,
		type ProfileDraft,
		type SyncReport,
		type TakeoverCandidate,
		type TakeoverPreview
	} from '#lib/indexer-sync.js';
	import { applyError, problemError } from '#lib/problem-errors.js';
	import { session } from '#lib/session.svelte.js';
	import type { Tag } from '#lib/tags.js';

	const manage = $derived(session.can('indexers:manage'));
	const queryClient = useQueryClient();

	const apps = createQuery(() => ({
		queryKey: ['indexer-apps'],
		enabled: manage,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/indexer-apps');
			if (!data) throw new Error(error?.detail ?? 'The app entries could not be loaded.');
			return data;
		}
	}));
	const tags = createQuery(() => ({
		queryKey: ['tags'],
		enabled: manage,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/tags');
			if (!data) throw new Error(error?.detail ?? 'The tags could not be loaded.');
			return data;
		}
	}));
	const settings = createQuery(() => ({
		queryKey: ['indexer-sync-settings'],
		enabled: manage,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/settings/indexer-sync');
			if (!data) throw new Error(error?.detail ?? 'The sync profile could not be loaded.');
			return data;
		}
	}));

	let failure = $state('');
	let notice = $state('');
	let results = $state<Record<number, { ok: boolean; text: string }>>({});
	let syncingIds = $state<number[]>([]);

	const syncOne = createMutation(() => ({
		mutationFn: async (app: IndexerApp) => {
			syncingIds = [...new Set([...syncingIds, app.id])];
			const { data, error } = await api.POST('/api/v1/indexer-apps/{id}/sync', {
				params: { path: { id: app.id } }
			});
			if (!data) throw problemError(error, error?.title ?? 'The sync failed.');
			return data;
		},
		onSuccess: (report: SyncReport, app) => {
			failure = '';
			notice = '';
			results = { ...results, [app.id]: { ok: true, text: syncReportText(report) } };
		},
		onError: (error, app) => {
			results = {
				...results,
				[app.id]: { ok: false, text: error.message || 'The sync failed.' }
			};
		},
		onSettled: async (_data, _error, app) => {
			syncingIds = syncingIds.filter((id) => id !== app.id);
			await queryClient.invalidateQueries({ queryKey: ['indexer-apps'] });
		}
	}));

	const syncAll = createMutation(() => ({
		mutationFn: async () => {
			const { data, error } = await api.POST('/api/v1/indexer-apps/sync');
			if (!data) throw problemError(error, error?.title ?? 'The sync failed.');
			return data;
		},
		onSuccess: (report) => {
			failure = '';
			const rows = bulkSyncResults(report);
			const next: Record<number, { ok: boolean; text: string }> = { ...results };
			for (const row of rows) next[row.appId] = { ok: row.ok, text: row.text };
			results = next;
			const failed = rows.filter((row) => !row.ok).length;
			notice =
				failed > 0
					? `${failed} ${failed === 1 ? 'app' : 'apps'} failed. See the rows below.`
					: 'Every app synced.';
		},
		onError: (error) => {
			notice = '';
			failure = error.message || 'The sync failed.';
		},
		onSettled: () => queryClient.invalidateQueries({ queryKey: ['indexer-apps'] })
	}));

	// App form dialog.
	let formOpen = $state(false);
	let editing = $state<IndexerApp | null>(null);
	let draft = $state<AppDraft>(appDraftOf(null));
	let formFailure = $state('');
	let fieldErrors = $state<Record<string, string>>({});
	let touched = $state<Record<string, boolean>>({});
	let submitTried = $state(false);

	function openForm(app: IndexerApp | null) {
		editing = app;
		draft = appDraftOf(app);
		formFailure = '';
		fieldErrors = {};
		touched = {};
		submitTried = false;
		formOpen = true;
	}

	function touch(field: string) {
		touched = { ...touched, [field]: true };
	}

	function appFieldError(field: string): string | undefined {
		if (fieldErrors[field]) return fieldErrors[field];
		if (submitTried || touched[field]) return draftErrors[field];
		return undefined;
	}

	function toggleDraftTag(id: number, on: boolean) {
		touch('tags');
		draft.tags = on
			? [...draft.tags.filter((tagId) => tagId !== id), id]
			: draft.tags.filter((tagId) => tagId !== id);
	}

	const saveApp = createMutation(() => ({
		mutationFn: async ({ app, draft }: { app: IndexerApp | null; draft: AppDraft }) => {
			const { error } = app
				? await api.PATCH('/api/v1/indexer-apps/{id}', {
						params: { path: { id: app.id } },
						body: appPatchBody(draft)
					})
				: await api.POST('/api/v1/indexer-apps', { body: newAppBody(draft) });
			if (error) throw problemError(error, 'The app entry could not be saved.');
		},
		onSuccess: async () => {
			formFailure = '';
			fieldErrors = {};
			formOpen = false;
			await queryClient.invalidateQueries({ queryKey: ['indexer-apps'] });
		},
		onError: (error) => {
			const applied = applyError(error, {
				fields: ['name', 'kind', 'url', 'apiKey', 'categories', 'tags', 'syncLevel']
			});
			fieldErrors = applied.fields;
			formFailure = applied.formError;
		}
	}));

	// App removal.
	let removing = $state<IndexerApp | null>(null);
	const remove = createMutation(() => ({
		mutationFn: async (app: IndexerApp) => {
			const { error } = await api.DELETE('/api/v1/indexer-apps/{id}', {
				params: { path: { id: app.id } }
			});
			if (error) throw new Error(error.detail ?? error.title);
		},
		onSuccess: (_data, app) => {
			failure = '';
			notice = '';
			const next = { ...results };
			delete next[app.id];
			results = next;
		},
		onError: (error) => (failure = error.message),
		onSettled: () => queryClient.invalidateQueries({ queryKey: ['indexer-apps'] })
	}));

	// Sync profile.
	let profileDraft = $state<ProfileDraft>({
		enableRss: true,
		enableAutomaticSearch: true,
		enableInteractiveSearch: true,
		minimumSeeders: null
	});
	let loaded: IndexerSyncSettings | null = null;
	let profileFailure = $state('');
	let profileFieldErrors = $state<Record<string, string>>({});

	$effect(() => {
		const data = settings.data;
		if (!data) return;
		profileDraft = untrack(() => {
			if (loaded && Object.keys(profileChanges(profileDraft, loaded)).length > 0) {
				return profileDraft;
			}
			return profileDraftOf(data);
		});
		loaded = data;
	});

	const profileProblem = $derived(profileErrors(profileDraft));
	const hasProfileProblem = $derived(Object.keys(profileProblem).length > 0);
	const profileBody = $derived(settings.data ? profileChanges(profileDraft, settings.data) : {});
	const profileDirty = $derived(Object.keys(profileBody).length > 0);

	const saveProfile = createMutation(() => ({
		mutationFn: async (patch: ReturnType<typeof profileChanges>) => {
			const { data, error } = await api.PUT('/api/v1/settings/indexer-sync', { body: patch });
			if (error) throw problemError(error);
			return data;
		},
		onSuccess: (saved) => {
			if (saved) {
				profileDraft = profileDraftOf(saved);
				loaded = saved;
			}
			profileFailure = '';
			profileFieldErrors = {};
		},
		onError: (error) => {
			const applied = applyError(error, {
				fields: ['enableRss', 'enableAutomaticSearch', 'enableInteractiveSearch', 'minimumSeeders']
			});
			profileFieldErrors = applied.fields;
			profileFailure = applied.formError;
		},
		onSettled: () => queryClient.invalidateQueries({ queryKey: ['indexer-sync-settings'] })
	}));

	// Takeover preview and apply.
	let previewOpen = $state(false);
	let previewApp = $state<IndexerApp | null>(null);
	let preview = $state<TakeoverPreview | null>(null);
	let previewSelected = $state<string[]>([]);
	let previewFailure = $state('');
	let previewLoading = $state(false);

	const loadPreview = createMutation(() => ({
		mutationFn: async (app: IndexerApp) => {
			previewLoading = true;
			const { data, error } = await api.GET('/api/v1/indexer-apps/{id}/takeover-preview', {
				params: { path: { id: app.id } }
			});
			if (!data) throw problemError(error, 'The takeover preview failed.');
			return data;
		},
		onSuccess: (data, app) => {
			if (!previewOpen || previewApp?.id !== app.id) return;
			preview = data;
			previewSelected = data.candidates
				.filter((candidate) => candidate.canTakeOver)
				.map(takeoverCandidateId);
		},
		onError: (error, app) => {
			if (!previewOpen || previewApp?.id !== app.id) return;
			previewFailure = error.message || 'The takeover preview failed.';
		},
		onSettled: (_data, _error, app) => {
			if (!previewOpen || previewApp?.id !== app.id) return;
			previewLoading = false;
		}
	}));

	function openTakeover(app: IndexerApp) {
		previewApp = app;
		preview = null;
		previewSelected = [];
		previewFailure = '';
		previewOpen = true;
		loadPreview.mutate(app);
	}

	function togglePreview(id: string, on: boolean) {
		previewSelected = on
			? [...previewSelected.filter((candidate) => candidate !== id), id]
			: previewSelected.filter((candidate) => candidate !== id);
	}

	const takeover = createMutation(() => ({
		mutationFn: async ({
			app,
			candidates,
			ids
		}: {
			app: IndexerApp;
			candidates: TakeoverCandidate[];
			ids: string[];
		}) => {
			const { data, error } = await api.POST('/api/v1/indexer-apps/{id}/takeover', {
				params: { path: { id: app.id } },
				body: takeoverRequestBody(candidates, ids)
			});
			if (!data) throw problemError(error, 'The takeover failed.');
			return data;
		},
		onSuccess: (report) => {
			failure = '';
			previewFailure = '';
			notice = takeoverText(report);
			previewOpen = false;
			void queryClient.invalidateQueries({ queryKey: ['indexer-apps'] });
		},
		onError: (error) => (previewFailure = error.message || 'The takeover failed.')
	}));

	const draftErrors = $derived(appErrors(draft, editing));
	const appProblem = $derived(appFormProblem(draft, editing));

	function tagLabel(tagId: number): string {
		return (tags.data ?? []).find((tag: Tag) => tag.id === tagId)?.label ?? `#${tagId}`;
	}

	function syncAllText(): string {
		return syncAll.isPending ? 'Syncing…' : 'Sync all';
	}
</script>

<svelte:head>
	<title>Indexer sync · Unseenarr</title>
</svelte:head>

{#if !manage}
	<NoAccess anyOf={['indexers:manage']} />
{:else}
	<div class="flex flex-wrap items-start justify-between gap-4">
		<div>
			<h1 class="text-2xl font-semibold">Indexer sync</h1>
			<p class="mt-1 max-w-3xl text-sm text-muted-foreground">
				Push the feeds of this server to Sonarr, Radarr, Lidarr, Readarr, Whisparr, Mylar3 and
				LazyLibrarian. The sync only changes feeds it created or that you took over after a
				preview; every other setting in the app stays as it is.
			</p>
		</div>
		<Button disabled={syncAll.isPending || apps.isPending} onclick={() => syncAll.mutate()}>
			{syncAllText()}
		</Button>
	</div>

	{#if failure}
		<p role="alert" class="mt-4 text-sm text-destructive">{failure}</p>
	{/if}
	{#if notice}
		<p role="status" class="mt-4 text-sm text-muted-foreground">{notice}</p>
	{/if}

	<div class="mt-8 flex items-center justify-between gap-4">
		<div>
			<h2 class="text-lg font-semibold">Apps</h2>
			<p class="mt-1 text-sm text-muted-foreground">
				Categories narrow which local indexers and categories go to the app. Tags do the same for
				local indexers; no tag syncs every enabled indexer.
			</p>
		</div>
		<Button variant="outline" onclick={() => openForm(null)}>Add app</Button>
	</div>

	{#if apps.isPending}
		<p class="mt-4 text-muted-foreground">Loading apps…</p>
	{:else if apps.isError}
		<p role="alert" class="mt-4 text-sm text-destructive">{apps.error.message}</p>
	{:else if apps.data.length === 0}
		<p class="mt-4 text-muted-foreground">No app entry yet.</p>
	{:else}
		<Table.Root class="mt-4">
			<Table.Header>
				<Table.Row>
					<Table.Head>App</Table.Head>
					<Table.Head>URL</Table.Head>
					<Table.Head>Categories</Table.Head>
					<Table.Head>Tags</Table.Head>
					<Table.Head>Sync level</Table.Head>
					<Table.Head>Last sync</Table.Head>
					<Table.Head class="text-end">Actions</Table.Head>
				</Table.Row>
			</Table.Header>
			<Table.Body>
				{#each apps.data as app (app.id)}
					<Table.Row>
						<Table.Cell>
							<span class="font-medium">{app.name}</span>
							<Badge variant="outline" class="ms-2">{appKindLabel(app.kind)}</Badge>
							{#if app.apiKeyMustBeReentered}
								<Badge variant="destructive" class="ms-2">API key must be re-entered</Badge>
							{/if}
							{#if app.feedKeyMustBeReentered}
								<Badge variant="destructive" class="ms-2">Feed key must be re-entered</Badge>
							{/if}
							{#if results[app.id]}
								<p
									role="status"
									class="mt-1 max-w-md text-xs {results[app.id].ok
										? 'text-muted-foreground'
										: 'text-destructive'}"
								>
									{results[app.id].text}
								</p>
							{/if}
						</Table.Cell>
						<Table.Cell class="font-mono text-xs">{app.url}</Table.Cell>
						<Table.Cell class="font-mono text-xs">
							{app.categories.length > 0 ? app.categories.join(', ') : 'All'}
						</Table.Cell>
						<Table.Cell class="text-xs">
							{app.tags.length > 0 ? app.tags.map(tagLabel).join(', ') : 'All'}
						</Table.Cell>
						<Table.Cell>
							<Badge variant={app.syncLevel === 'off' ? 'secondary' : 'default'}>
								{syncLevelLabel(app.syncLevel)}
							</Badge>
						</Table.Cell>
						<Table.Cell class="text-xs">
							{#if app.lastSyncStatus === 'failed'}
								<span class="text-destructive">{app.lastSyncError ?? 'Failed'}</span>
							{:else if app.lastSyncAt}
								<span class="text-muted-foreground">
									{new Date(app.lastSyncAt).toLocaleString()} · {app.lastSyncStatus ?? 'ok'}
								</span>
							{:else}
								<span class="text-muted-foreground">Never</span>
							{/if}
						</Table.Cell>
						<Table.Cell class="whitespace-nowrap">
							<div class="flex justify-end gap-2">
								<Button
									variant="outline"
									size="sm"
									disabled={syncingIds.includes(app.id) || syncAll.isPending}
									onclick={() => syncOne.mutate(app)}
								>
									{syncingIds.includes(app.id) ? 'Syncing…' : 'Sync'}
								</Button>
								<Button variant="outline" size="sm" onclick={() => openTakeover(app)}>
									Take over
								</Button>
								<Button variant="outline" size="sm" onclick={() => openForm(app)}>Edit</Button>
								<Button variant="outline" size="sm" onclick={() => (removing = app)}>Remove</Button>
							</div>
						</Table.Cell>
					</Table.Row>
				{/each}
			</Table.Body>
		</Table.Root>
	{/if}

	<section class="mt-10" aria-labelledby="sync-profile-title">
		<h2 id="sync-profile-title" class="text-lg font-semibold">Sync profile</h2>
		<p class="mt-1 max-w-3xl text-sm text-muted-foreground">
			The search switches and minimum seeders every synced feed gets. A blank minimum seeders leaves
			the field of an existing feed alone and gives a new feed 0.
		</p>

		{#if settings.isPending}
			<p class="mt-4 text-muted-foreground">Loading sync profile…</p>
		{:else if settings.isError}
			<p role="alert" class="mt-4 text-sm text-destructive">{settings.error.message}</p>
		{:else}
			{@const current = settings.data}
			<form
				class="mt-4 max-w-2xl"
				onsubmit={(event) => {
					event.preventDefault();
					if (!profileDirty || hasProfileProblem || saveProfile.isPending) return;
					saveProfile.mutate(profileBody);
				}}
			>
				<Field.FieldGroup class="gap-4">
					<Field.Field orientation="horizontal" class="items-start">
						<Switch
							id="sync-enable-rss"
							disabled={current.overridden.includes('enableRss')}
							bind:checked={profileDraft.enableRss}
						/>
						<Field.Content>
							<Field.FieldLabel for="sync-enable-rss">RSS</Field.FieldLabel>
							{#if current.overridden.includes('enableRss')}
								<Badge variant="secondary" class="w-fit">Set by an environment variable</Badge>
							{/if}
						</Field.Content>
					</Field.Field>
					<Field.Field orientation="horizontal" class="items-start">
						<Switch
							id="sync-enable-automatic"
							disabled={current.overridden.includes('enableAutomaticSearch')}
							bind:checked={profileDraft.enableAutomaticSearch}
						/>
						<Field.Content>
							<Field.FieldLabel for="sync-enable-automatic">Automatic search</Field.FieldLabel>
							{#if current.overridden.includes('enableAutomaticSearch')}
								<Badge variant="secondary" class="w-fit">Set by an environment variable</Badge>
							{/if}
						</Field.Content>
					</Field.Field>
					<Field.Field orientation="horizontal" class="items-start">
						<Switch
							id="sync-enable-interactive"
							disabled={current.overridden.includes('enableInteractiveSearch')}
							bind:checked={profileDraft.enableInteractiveSearch}
						/>
						<Field.Content>
							<Field.FieldLabel for="sync-enable-interactive">Interactive search</Field.FieldLabel>
							{#if current.overridden.includes('enableInteractiveSearch')}
								<Badge variant="secondary" class="w-fit">Set by an environment variable</Badge>
							{/if}
						</Field.Content>
					</Field.Field>
					<Field.Field
						data-invalid={Boolean(
							profileFieldErrors.minimumSeeders ?? profileProblem.minimumSeeders
						)}
						class="max-w-xs"
					>
						<Field.FieldLabel for="sync-minimum-seeders">Minimum seeders</Field.FieldLabel>
						<Input
							id="sync-minimum-seeders"
							type="number"
							min="0"
							max="1000000"
							step="1"
							placeholder="App default"
							class="w-32 tabular-nums"
							disabled={current.overridden.includes('minimumSeeders')}
							bind:value={profileDraft.minimumSeeders}
						/>
						<FieldError
							message={profileFieldErrors.minimumSeeders ?? profileProblem.minimumSeeders}
						/>
						{#if current.overridden.includes('minimumSeeders')}
							<Badge variant="secondary" class="w-fit">Set by an environment variable</Badge>
						{/if}
					</Field.Field>
				</Field.FieldGroup>
				{#if profileFailure}
					<p role="alert" class="mt-4 text-sm text-destructive">{profileFailure}</p>
				{/if}
				<Button
					type="submit"
					class="mt-4 w-fit"
					disabled={!profileDirty || hasProfileProblem || saveProfile.isPending}
				>
					Save sync profile
				</Button>
			</form>
		{/if}
	</section>

	<Dialog.Root bind:open={formOpen}>
		<Dialog.Content class="max-h-[90svh] overflow-y-auto sm:max-w-xl">
			<Dialog.Header>
				<Dialog.Title>{editing ? `Edit ${editing.name}` : 'Add app'}</Dialog.Title>
				<Dialog.Description>
					The app's own URL and API key let the sync read and write its indexer endpoints. The
					key is stored encrypted and never shown again.
				</Dialog.Description>
			</Dialog.Header>
			<form
				class="grid gap-4"
				onsubmit={(event) => {
					event.preventDefault();
					submitTried = true;
					if (appProblem) return;
					saveApp.mutate({
						app: editing,
						draft: { ...draft, tags: [...draft.tags] }
					});
				}}
			>
				<Field.FieldGroup class="gap-4">
					<Field.Field data-invalid={Boolean(appFieldError('name'))}>
						<Field.FieldLabel for="indexer-app-name">Name</Field.FieldLabel>
						<Input
							id="indexer-app-name"
							bind:value={draft.name}
							oninput={() => touch('name')}
						/>
						<FieldError message={appFieldError('name')} />
					</Field.Field>
					<Field.Field data-invalid={Boolean(appFieldError('kind'))}>
						<Field.FieldLabel for="indexer-app-kind">Kind</Field.FieldLabel>
						{#if editing}
							<Input id="indexer-app-kind" value={appKindLabel(editing.kind)} disabled />
						{:else}
							<Select.Root
								type="single"
								value={draft.kind}
								onValueChange={(value) => {
									touch('kind');
									if (isAppKind(value)) {
										draft.kind = value;
										draft.categories = formatCategories(defaultCategories(value));
									}
								}}
							>
								<Select.Trigger id="indexer-app-kind" class="w-full">
									{appKindLabel(draft.kind)}
								</Select.Trigger>
								<Select.Content>
									{#each APP_KINDS as option (option.value)}
										<Select.Item value={option.value} label={option.label} />
									{/each}
								</Select.Content>
							</Select.Root>
						{/if}
						<FieldError message={appFieldError('kind')} />
					</Field.Field>
					<Field.Field data-invalid={Boolean(appFieldError('url'))}>
						<Field.FieldLabel for="indexer-app-url">URL</Field.FieldLabel>
						<Input
							id="indexer-app-url"
							placeholder="http://radarr:7878"
							bind:value={draft.url}
							oninput={() => touch('url')}
						/>
						<FieldError message={appFieldError('url')} />
					</Field.Field>
					<Field.Field data-invalid={Boolean(appFieldError('apiKey'))}>
						<Field.FieldLabel for="indexer-app-api-key">API key</Field.FieldLabel>
						<Input
							id="indexer-app-api-key"
							type="password"
							autocomplete="off"
							class="font-mono"
							placeholder={editing ? 'Leave empty to keep the stored key' : 'Enter the API key'}
							bind:value={draft.apiKey}
							oninput={() => touch('apiKey')}
						/>
						<FieldError message={appFieldError('apiKey')} />
						{#if editing && draft.url.trim() !== editing.url.trim()}
							<p class="text-xs text-muted-foreground">
								Changing the URL needs the API key again.
							</p>
						{/if}
					</Field.Field>
					<Field.Field data-invalid={Boolean(appFieldError('categories'))}>
						<Field.FieldLabel for="indexer-app-categories">Categories</Field.FieldLabel>
						<Input
							id="indexer-app-categories"
							placeholder="2000, 2040"
							class="font-mono"
							bind:value={draft.categories}
							oninput={() => touch('categories')}
						/>
						<FieldError message={appFieldError('categories')} />
						<p class="text-xs text-muted-foreground">
							Category ids to send. Empty syncs every category of an enabled indexer.
						</p>
					</Field.Field>
					<Field.Field data-invalid={Boolean(appFieldError('syncLevel'))}>
						<Field.FieldLabel for="indexer-app-sync-level">Sync level</Field.FieldLabel>
						<Select.Root
							type="single"
							value={draft.syncLevel}
							onValueChange={(value) => {
								touch('syncLevel');
								if (isSyncLevel(value)) draft.syncLevel = value;
							}}
						>
							<Select.Trigger id="indexer-app-sync-level" class="w-full">
								{syncLevelLabel(draft.syncLevel)}
							</Select.Trigger>
							<Select.Content>
								{#each SYNC_LEVELS as option (option.value)}
									<Select.Item value={option.value} label={option.label} />
								{/each}
							</Select.Content>
						</Select.Root>
						<FieldError message={appFieldError('syncLevel')} />
						<p class="text-xs text-muted-foreground">
							Off changes nothing. Add and remove only adds missing feeds and removes stale ones.
							Full also updates the fields Unseenarr manages.
						</p>
					</Field.Field>
					<Field.FieldSet data-invalid={Boolean(appFieldError('tags'))}>
						<Field.FieldLegend variant="label">Tags</Field.FieldLegend>
						{#if (tags.data ?? []).length === 0}
							<p class="text-xs text-muted-foreground">No tags yet.</p>
						{:else}
							<div class="flex flex-wrap gap-3">
								{#each tags.data ?? [] as tag (tag.id)}
									<label class="flex items-center gap-2 text-sm">
										<Checkbox
											checked={draft.tags.includes(tag.id)}
											onCheckedChange={(on) => toggleDraftTag(tag.id, on === true)}
											aria-label={`Tag ${tag.label}`}
										/>
										{tag.label}
									</label>
								{/each}
							</div>
						{/if}
						<FieldError message={appFieldError('tags')} />
						<Field.Description>
							No tag syncs every enabled indexer. With tags, only indexers sharing one sync.
						</Field.Description>
					</Field.FieldSet>
				</Field.FieldGroup>
				{#if formFailure}
					<p role="alert" class="text-sm text-destructive">{formFailure}</p>
				{/if}
				<div class="flex justify-end gap-2">
					<Button type="button" variant="outline" onclick={() => (formOpen = false)}>
						Cancel
					</Button>
					<Button type="submit" disabled={saveApp.isPending}>
						{saveApp.isPending ? 'Saving…' : editing ? 'Save' : 'Add app'}
					</Button>
				</div>
			</form>
		</Dialog.Content>
	</Dialog.Root>

	<Dialog.Root bind:open={previewOpen}>
		<Dialog.Content class="max-h-[90svh] overflow-y-auto sm:max-w-2xl">
			<Dialog.Header>
				<Dialog.Title>Take over Prowlarr feeds</Dialog.Title>
				<Dialog.Description>
					Select the feeds Prowlarr created for {previewApp?.name ?? 'this app'}. Each becomes a
					feed of this server and later syncs manage it. Nothing changes until you confirm.
				</Dialog.Description>
			</Dialog.Header>
			{#if previewFailure}
				<p role="alert" class="text-sm text-destructive">{previewFailure}</p>
			{/if}
			{#if previewLoading || loadPreview.isPending}
				<p class="text-sm text-muted-foreground">Reading the app's indexers…</p>
			{:else if preview && preview.candidates.length === 0}
				<p class="text-sm text-muted-foreground">No Prowlarr-created feed was found.</p>
			{:else if preview}
				<Table.Root>
					<Table.Header>
						<Table.Row>
							<Table.Head class="w-10"><span class="sr-only">Select</span></Table.Head>
							<Table.Head>Feed</Table.Head>
							<Table.Head>URL</Table.Head>
							<Table.Head>Local indexer</Table.Head>
						</Table.Row>
					</Table.Header>
					<Table.Body>
						{#each preview.candidates as candidate (takeoverCandidateId(candidate))}
							<Table.Row>
								<Table.Cell>
									<Checkbox
										checked={previewSelected.includes(takeoverCandidateId(candidate))}
										disabled={!candidate.canTakeOver}
										onCheckedChange={(on) =>
											togglePreview(takeoverCandidateId(candidate), on === true)}
										aria-label={`Select ${candidate.name}`}
									/>
								</Table.Cell>
								<Table.Cell>{candidate.name}</Table.Cell>
								<Table.Cell class="font-mono text-xs">
									{candidate.baseUrl ?? 'Unknown'}
								</Table.Cell>
								<Table.Cell class="text-xs">
									{candidate.localIndexerName ?? 'No matching local indexer'}
								</Table.Cell>
							</Table.Row>
						{/each}
					</Table.Body>
				</Table.Root>
				{#each preview.notes as note (note)}
					<p class="text-xs text-muted-foreground">{note}</p>
				{/each}
			{/if}
			<div class="flex justify-end gap-2">
				<Button type="button" variant="outline" onclick={() => (previewOpen = false)}>
					Cancel
				</Button>
				<Button
					type="button"
					disabled={
						!previewApp ||
						previewSelected.length === 0 ||
						takeover.isPending ||
						previewLoading ||
						loadPreview.isPending
					}
					onclick={() => {
						if (previewApp) {
							takeover.mutate({
								app: previewApp,
								candidates: preview?.candidates ?? [],
								ids: previewSelected
							});
						}
					}}
				>
					{takeover.isPending ? 'Taking over…' : 'Take over selected'}
				</Button>
			</div>
		</Dialog.Content>
	</Dialog.Root>

	<AlertDialog.Root open={removing !== null} onOpenChange={(open) => !open && (removing = null)}>
		<AlertDialog.Content>
			<AlertDialog.Header>
				<AlertDialog.Title>Remove this app entry?</AlertDialog.Title>
				<AlertDialog.Description>
					Unseenarr stops syncing {removing?.name}. Feeds already in the app stay there, and the
					feed API key it generated is revoked.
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
{/if}
