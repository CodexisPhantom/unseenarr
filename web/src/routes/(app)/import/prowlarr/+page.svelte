<script lang="ts">
	import { resolve } from '$app/paths';
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import ImportSourceEditDialog from '#lib/components/import-source-edit-dialog.svelte';
	import FieldError from '#lib/components/field-error.svelte';
	import NoAccess from '#lib/components/no-access.svelte';
	import * as AlertDialog from '#lib/components/ui/alert-dialog/index.js';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import * as Table from '#lib/components/ui/table/index.js';
	import {
		describeSourceResources,
		type ImportSource
	} from '#lib/import-sources.js';
	import { applyError, problemError } from '#lib/problem-errors.js';
	import {
		allResources,
		moveItem,
		reportRows,
		totals,
		type Report
	} from '#lib/prowlarr-import.js';
	import { session } from '#lib/session.svelte.js';

	const allowed = $derived(session.can('import:run'));
	const queryClient = useQueryClient();

	const sources = createQuery(() => ({
		queryKey: ['import-sources'],
		enabled: allowed,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/import-sources');
			if (!data) throw new Error(error?.detail ?? 'The import sources could not be loaded.');
			return data;
		}
	}));

	let name = $state('');
	let url = $state('');
	let apiKey = $state('');
	const resources = allResources();

	let failure = $state('');
	let fieldErrors = $state<Record<string, string>>({});
	let connection = $state<{ appName: string; instanceName: string; version: string } | null>(null);
	let report = $state<Report | null>(null);
	let reportName = $state('');
	let previewed = $state<number | null>(null);
	let importMode = $state<'preview' | 'run' | null>(null);
	let removing = $state<{ id: number; name: string } | null>(null);
	let editing = $state<ImportSource | null>(null);
	let editOpen = $state(false);

	const rows = $derived(report ? reportRows(report) : []);
	const sum = $derived(report ? totals(report) : null);

	const test = createMutation(() => ({
		mutationFn: async () => {
			const { data, error } = await api.POST('/api/v1/import-sources/test', {
				body: { kind: 'prowlarr', url: url.trim(), apiKey: apiKey.trim() }
			});
			if (!data) throw problemError(error, 'The source did not answer.');
			return data;
		},
		onSuccess: (data) => {
			failure = '';
			fieldErrors = {};
			connection = data;
		},
		onError: (error) => {
			connection = null;
			const applied = applyError(error, { fields: ['url', 'apiKey'] });
			fieldErrors = applied.fields;
			failure = applied.formError;
		}
	}));

	const create = createMutation(() => ({
		mutationFn: async () => {
			const { data, error } = await api.POST('/api/v1/import-sources', {
				body: {
					kind: 'prowlarr',
					name: name.trim(),
					url: url.trim(),
					apiKey: apiKey.trim(),
					resources
				}
			});
			if (!data) throw problemError(error, 'The source could not be saved.');
			return data;
		},
		onSuccess: () => {
			failure = '';
			fieldErrors = {};
			connection = null;
			name = '';
			url = '';
			apiKey = '';
			void queryClient.invalidateQueries({ queryKey: ['import-sources'] });
		},
		onError: (error) => {
			const applied = applyError(error, {
				fields: ['name', 'url', 'apiKey', 'resources']
			});
			fieldErrors = applied.fields;
			failure = applied.formError;
		}
	}));

	const remove = createMutation(() => ({
		mutationFn: async (id: number) => {
			const { error } = await api.DELETE('/api/v1/import-sources/{id}', {
				params: { path: { id } }
			});
			if (error) throw new Error(error.detail ?? error.title);
		},
		onSuccess: () => {
			failure = '';
			report = null;
			previewed = null;
			void queryClient.invalidateQueries({ queryKey: ['import-sources'] });
		},
		onError: (error) => {
			fieldErrors = {};
			failure = error.message;
		}
	}));

	const reorder = createMutation(() => ({
		mutationFn: async (ids: number[]) => {
			const { error } = await api.PATCH('/api/v1/import-sources/order', { body: { ids } });
			if (error) throw new Error(error.detail ?? error.title);
		},
		onSuccess: () => {
			failure = '';
			void queryClient.invalidateQueries({ queryKey: ['import-sources'] });
		},
		onError: (error) => {
			fieldErrors = {};
			failure = error.message;
		}
	}));

	const importer = createMutation(() => ({
		mutationFn: async ({ id, run }: { id: number; run: boolean }) => {
			const { data, error } = run
				? await api.POST('/api/v1/import-sources/{id}/run', { params: { path: { id } } })
				: await api.POST('/api/v1/import-sources/{id}/preview', { params: { path: { id } } });
			if (!data) throw new Error(error?.detail ?? error?.title ?? 'The import failed.');
			return { id, run, data };
		},
		onSuccess: ({ id, run, data }) => {
			failure = '';
			report = data;
			reportName = sources.data?.find((source) => source.id === id)?.name ?? '';
			previewed = run ? null : id;
			if (run) {
				for (const key of ['indexers', 'import-sources']) {
					void queryClient.invalidateQueries({ queryKey: [key] });
				}
			}
			importMode = null;
		},
		onError: (error) => {
			failure = error.message;
			importMode = null;
		}
	}));

	function order(ids: number[], from: number, to: number) {
		reorder.mutate(moveItem(ids, from, to));
	}

	function requestImport(id: number, run: boolean) {
		const source = sources.data?.find((item) => item.id === id);
		if (!source || source.kind !== 'prowlarr') return;
		importMode = run ? 'run' : 'preview';
		importer.mutate({ id, run });
	}

	function sourceKindLabel(kind: ImportSource['kind']): string {
		if (kind === 'radarr') return 'Radarr';
		if (kind === 'sonarr') return 'Sonarr';
		return 'Prowlarr';
	}

	function sourceImportHref(kind: ImportSource['kind']): string {
		return kind === 'radarr' ? resolve('import/radarr') : resolve('import/sonarr');
	}

	function lastImport(at: string | null | undefined) {
		return at === null || at === undefined ? 'Never' : new Date(at).toLocaleString();
	}
</script>

<svelte:head>
	<title>Prowlarr import · Unseenarr</title>
</svelte:head>

{#if !allowed}
	<NoAccess anyOf={['import:run']} />
{:else}
	<h1 class="text-2xl font-semibold">Import from Prowlarr</h1>
	<p class="mt-1 max-w-2xl text-sm text-muted-foreground">
		Read every indexer from a running Prowlarr and add it as a Torznab or Newznab indexer. A
		source keeps a map of what it already imported, so running it again creates nothing twice.
		Preview first: a preview counts everything a run would do without writing. <a
			class="underline underline-offset-4"
			href={resolve('import')}>Adopt a library instead</a
		>, or <a class="underline underline-offset-4" href={resolve('import/radarr')}>import from Radarr</a>,
		or <a class="underline underline-offset-4" href={resolve('import/sonarr')}>import from Sonarr</a>.
	</p>

	{#if sources.isError}
		<p role="alert" class="mt-4 text-sm text-destructive">{sources.error.message}</p>
	{/if}
	{#if failure}
		<p role="alert" class="mt-4 text-sm text-destructive">{failure}</p>
	{/if}
	{#if importer.isPending}
		<p role="status" aria-live="polite" class="mt-4 text-sm text-muted-foreground">
			{importMode === 'run' ? 'Import in progress…' : 'Counting changes…'}
		</p>
	{/if}

	<h2 class="mt-8 font-semibold">Sources</h2>
	{#if sources.isPending}
		<p class="mt-2 text-sm text-muted-foreground">Loading…</p>
	{:else if !sources.data?.length}
		<p class="mt-2 text-sm text-muted-foreground">No source yet. Add one below.</p>
	{:else}
		<Table.Root class="mt-2">
			<Table.Header>
				<Table.Row>
					<Table.Head>Name</Table.Head>
					<Table.Head>URL</Table.Head>
					<Table.Head>Resources</Table.Head>
					<Table.Head>Last import</Table.Head>
					<Table.Head class="text-end">Actions</Table.Head>
				</Table.Row>
			</Table.Header>
			<Table.Body>
				{#each sources.data as source, index (source.id)}
					<Table.Row>
						<Table.Cell>
							<span class="font-medium">{source.name}</span>
							<Badge variant="outline" class="ms-2">{sourceKindLabel(source.kind)}</Badge>
							{#if source.apiKeyMustBeReentered}
								<Badge variant="destructive" class="ms-2">API key must be re-entered</Badge>
							{/if}
						</Table.Cell>
						<Table.Cell class="font-mono text-xs break-all">{source.url}</Table.Cell>
						<Table.Cell class="text-sm">{describeSourceResources(source)}</Table.Cell>
						<Table.Cell class="text-sm">{lastImport(source.lastImportAt)}</Table.Cell>
						<Table.Cell class="text-end">
							<div class="flex flex-wrap justify-end gap-2">
								<Button
									variant="ghost"
									size="sm"
									aria-label={`Move ${source.name} up`}
									disabled={index === 0 || reorder.isPending}
									onclick={() =>
										order(
											sources.data.map((item) => item.id),
											index,
											index - 1
										)}
								>
									↑
								</Button>
								<Button
									variant="ghost"
									size="sm"
									aria-label={`Move ${source.name} down`}
									disabled={index === sources.data.length - 1 || reorder.isPending}
									onclick={() =>
										order(
											sources.data.map((item) => item.id),
											index,
											index + 1
										)}
								>
									↓
								</Button>
								{#if source.kind === 'prowlarr'}
									<Button
										variant="outline"
										size="sm"
										disabled={importer.isPending}
										onclick={() => requestImport(source.id, false)}
									>
										Preview
									</Button>
									<Button
										size="sm"
										disabled={importer.isPending || previewed !== source.id}
										title={previewed === source.id ? '' : 'Preview this source first.'}
										onclick={() => requestImport(source.id, true)}
									>
										Import
									</Button>
								{:else}
									<Button
										variant="outline"
										size="sm"
										href={sourceImportHref(source.kind)}
									>
										Open {sourceKindLabel(source.kind)} import
									</Button>
								{/if}
								<Button
									variant="outline"
									size="sm"
									aria-label={`Edit ${source.name}`}
									onclick={() => {
										editing = source;
										editOpen = true;
									}}
								>
									Edit
								</Button>
								<Button
									variant="ghost"
									size="sm"
									onclick={() => (removing = { id: source.id, name: source.name })}
								>
									Remove
								</Button>
							</div>
						</Table.Cell>
					</Table.Row>
				{/each}
			</Table.Body>
		</Table.Root>
	{/if}

	<section class="mt-8 rounded-lg border p-4" aria-labelledby="prowlarr-add">
		<h2 id="prowlarr-add" class="font-semibold">Add a source</h2>
		<div class="mt-3 grid gap-4 sm:grid-cols-2">
			<div class="grid gap-2">
				<Label for="prowlarr-name">Name</Label>
				<Input id="prowlarr-name" bind:value={name} placeholder="Prowlarr" />
				<FieldError message={fieldErrors.name} />
			</div>
			<div class="grid gap-2">
				<Label for="prowlarr-url">URL</Label>
				<Input id="prowlarr-url" bind:value={url} placeholder="http://prowlarr:9696" />
				<FieldError message={fieldErrors.url} />
			</div>
			<div class="grid gap-2">
				<Label for="prowlarr-key">API key</Label>
				<Input id="prowlarr-key" type="password" bind:value={apiKey} autocomplete="off" />
				<FieldError message={fieldErrors.apiKey} />
			</div>
			<div class="grid content-start gap-2">
				<p class="text-sm text-muted-foreground">
					A Prowlarr source imports indexers only. Imported indexers keep Prowlarr's search
					settings and use the Prowlarr API key.
				</p>
				<FieldError message={fieldErrors.resources} />
			</div>
		</div>
		<div class="mt-4 flex flex-wrap items-center gap-2">
			<Button
				variant="outline"
				disabled={url.trim() === '' || apiKey.trim() === '' || test.isPending}
				onclick={() => test.mutate()}
			>
				{test.isPending ? 'Testing…' : 'Test connection'}
			</Button>
			<Button
				disabled={name.trim() === '' ||
					url.trim() === '' ||
					apiKey.trim() === '' ||
					create.isPending}
				onclick={() => create.mutate()}
			>
				{create.isPending ? 'Saving…' : 'Save source'}
			</Button>
			{#if connection}
				<span class="text-sm text-muted-foreground">
					{connection.appName} {connection.version}
					{connection.instanceName ? `· ${connection.instanceName}` : ''}
				</span>
			{/if}
		</div>
	</section>

	{#if report && sum}
		<section class="mt-8 rounded-lg border p-4" aria-labelledby="prowlarr-report">
			<div class="flex flex-wrap items-center justify-between gap-2">
				<h2 id="prowlarr-report" class="font-semibold">
					{previewed === null ? 'Import finished' : 'Preview'} · {reportName}
				</h2>
				<span class="text-sm text-muted-foreground">
					{sum.created} created, {sum.matched} already there, {sum.skipped} left out
				</span>
			</div>
			{#if rows.length === 0}
				<p class="mt-2 text-sm text-muted-foreground">Nothing to import.</p>
			{:else}
				<Table.Root class="mt-3">
					<Table.Header>
						<Table.Row>
							<Table.Head>Resource</Table.Head>
							<Table.Head class="text-end">Created</Table.Head>
							<Table.Head class="text-end">Already there</Table.Head>
							<Table.Head class="text-end">Left out</Table.Head>
						</Table.Row>
					</Table.Header>
					<Table.Body>
						{#each rows as row (row.group)}
							<Table.Row>
								<Table.Cell>{row.label}</Table.Cell>
								<Table.Cell class="text-end tabular-nums">{row.created}</Table.Cell>
								<Table.Cell class="text-end tabular-nums">{row.matched}</Table.Cell>
								<Table.Cell class="text-end tabular-nums">{row.skipped}</Table.Cell>
							</Table.Row>
						{/each}
					</Table.Body>
				</Table.Root>
			{/if}
			{#if report.notes.length > 0}
				<h3 class="mt-4 text-sm font-medium">Notes</h3>
				<ul class="mt-1 grid gap-1 text-sm text-muted-foreground">
					{#each report.notes as note, index (index)}
						<li>{note}</li>
					{/each}
				</ul>
			{/if}
			{#if previewed !== null}
				<div class="mt-4 flex items-center gap-2">
					<Button
						disabled={importer.isPending}
						onclick={() => previewed !== null && requestImport(previewed, true)}
					>
						{importer.isPending ? 'Importing…' : 'Run import'}
					</Button>
					<span class="text-xs text-muted-foreground">Nothing has been written yet.</span>
				</div>
			{/if}
		</section>
	{/if}

	<AlertDialog.Root open={removing !== null} onOpenChange={(open) => !open && (removing = null)}>
		<AlertDialog.Content>
			<AlertDialog.Header>
				<AlertDialog.Title>Remove this source?</AlertDialog.Title>
				<AlertDialog.Description>
					Unseenarr removes {removing?.name} and its import map. The indexers it imported stay.
				</AlertDialog.Description>
			</AlertDialog.Header>
			<AlertDialog.Footer>
				<AlertDialog.Cancel>Cancel</AlertDialog.Cancel>
				<AlertDialog.Action
					onclick={() => {
						if (removing) remove.mutate(removing.id);
						removing = null;
					}}
				>
					Remove
				</AlertDialog.Action>
			</AlertDialog.Footer>
		</AlertDialog.Content>
	</AlertDialog.Root>

	<ImportSourceEditDialog
		bind:open={editOpen}
		source={editing}
		onsaved={() => (failure = '')}
	/>
{/if}
