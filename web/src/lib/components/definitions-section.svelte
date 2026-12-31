<script lang="ts">
	import { untrack } from 'svelte';
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import FieldError from '#lib/components/field-error.svelte';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import { Switch } from '#lib/components/ui/switch/index.js';
	import * as Table from '#lib/components/ui/table/index.js';
	import {
		filterDefinitions,
		schemaLabel,
		sourceLabel,
		sourceTone,
		statusLabel,
		statusTone,
		syncSummary,
		usedByLabel,
		type DefinitionItem,
		type DefinitionSettings
	} from '#lib/definitions.js';
	import { applyError, problemError } from '#lib/problem-errors.js';
	import { session } from '#lib/session.svelte.js';

	const read = $derived(session.can('indexers:read'));
	const manage = $derived(session.can('indexers:manage'));
	const settingsRead = $derived(session.can('settings:read'));
	const settingsManage = $derived(session.can('settings:manage'));

	const definitions = createQuery(() => ({
		queryKey: ['definitions'],
		enabled: read,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/definitions');
			if (!data) throw new Error(error?.detail ?? 'The definitions could not be loaded.');
			return data;
		}
	}));

	const settings = createQuery(() => ({
		queryKey: ['definition-settings'],
		enabled: settingsRead,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/settings/definitions');
			if (!data) throw new Error(error?.detail ?? 'The definition settings could not be loaded.');
			return data;
		}
	}));

	const queryClient = useQueryClient();
	let failure = $state('');
	let notice = $state('');
	let search = $state('');

	const shown = $derived(filterDefinitions(definitions.data?.definitions ?? [], search));
	const errors = $derived(definitions.data?.errors ?? []);

	const update = createMutation(() => ({
		mutationFn: async () => {
			const { data, error } = await api.POST('/api/v1/definitions/sync');
			if (error) throw new Error(error.detail ?? error.title);
			return data;
		},
		onSuccess: (result) => {
			failure = '';
			notice = result ? syncSummary(result) : '';
		},
		onError: (error) => {
			notice = '';
			failure = error.message || 'The update failed.';
		},
		onSettled: () => {
			queryClient.invalidateQueries({ queryKey: ['definitions'] });
			queryClient.invalidateQueries({ queryKey: ['definition-settings'] });
		}
	}));

	let rollingBack = $state<string | null>(null);
	const rollback = createMutation(() => ({
		mutationFn: async (definition: DefinitionItem) => {
			rollingBack = definition.id;
			const { error } = await api.POST('/api/v1/definitions/{id}/rollback', {
				params: { path: { id: definition.id } }
			});
			if (error) throw new Error(error.detail ?? error.title);
		},
		onSuccess: () => {
			failure = '';
			notice = 'Restored the previous version.';
		},
		onError: (error) => {
			notice = '';
			failure = error.message || 'The rollback failed.';
		},
		onSettled: () => {
			rollingBack = null;
			queryClient.invalidateQueries({ queryKey: ['definitions'] });
		}
	}));

	type Draft = { remoteEnabled: boolean; customFolder: string; syncIntervalHours: number };
	let draft = $state<Draft>({ remoteEnabled: false, customFolder: '', syncIntervalHours: 24 });
	let loaded: DefinitionSettings | null = null;
	let fieldErrors = $state<Record<string, string>>({});

	$effect(() => {
		const data = settings.data;
		if (!data) return;
		draft = untrack(() => ({
			remoteEnabled: data.remoteEnabled,
			customFolder: data.customFolder,
			syncIntervalHours: data.syncIntervalHours
		}));
		loaded = data;
	});

	const changes = $derived.by(() => {
		const body: Partial<Draft> = {};
		if (!loaded) return body;
		if (draft.remoteEnabled !== loaded.remoteEnabled) body.remoteEnabled = draft.remoteEnabled;
		if (draft.customFolder !== loaded.customFolder) body.customFolder = draft.customFolder;
		if (draft.syncIntervalHours !== loaded.syncIntervalHours) {
			body.syncIntervalHours = draft.syncIntervalHours;
		}
		return body;
	});
	const dirty = $derived(Object.keys(changes).length > 0);

	const save = createMutation(() => ({
		mutationFn: async (patch: Partial<Draft>) => {
			const { data, error } = await api.PUT('/api/v1/settings/definitions', { body: patch });
			if (error) throw problemError(error);
			return data;
		},
		onSuccess: (saved) => {
			if (saved) {
				draft = {
					remoteEnabled: saved.remoteEnabled,
					customFolder: saved.customFolder,
					syncIntervalHours: saved.syncIntervalHours
				};
				loaded = saved;
			}
			failure = '';
			fieldErrors = {};
		},
		onError: (error) => {
			const applied = applyError(error, {
				fields: ['customFolder', 'syncIntervalHours', 'commitsUrl', 'archiveUrl']
			});
			fieldErrors = applied.fields;
			failure = applied.formError;
		},
		onSettled: () => queryClient.invalidateQueries({ queryKey: ['definition-settings'] })
	}));
</script>

{#if read}
	<section aria-labelledby="definitions-title" class="mt-10">
		<div class="flex flex-wrap items-center justify-between gap-4">
			<h2 id="definitions-title" class="text-lg font-semibold">Definitions</h2>
			{#if manage}
				<Button
					variant="outline"
					size="sm"
					disabled={update.isPending}
					onclick={() => update.mutate()}
				>
					{update.isPending ? 'Updating…' : 'Update now'}
				</Button>
			{/if}
		</div>
		<p class="mt-1 text-sm text-muted-foreground">
			Definitions describe trackers that do not offer Torznab or Newznab. A definition in the
			custom folder takes priority over a downloaded one with the same id.
		</p>

		{#if notice}
			<p role="status" class="mt-3 text-sm text-muted-foreground">{notice}</p>
		{/if}
		{#if failure}
			<p role="alert" class="mt-3 text-sm text-destructive">{failure}</p>
		{/if}

		{#if definitions.isPending}
			<p class="mt-4 text-muted-foreground">Loading…</p>
		{:else if definitions.isError}
			<p class="mt-4 text-destructive">{definitions.error.message}</p>
		{:else if definitions.data.definitions.length === 0}
			<p class="mt-4 text-muted-foreground">
				No definition is stored. Point the custom folder below at a folder of definition files,
				or turn on downloading updates.
			</p>
		{:else}
			<div class="mt-4 max-w-sm">
				<Label for="definitions-filter" class="sr-only">Filter definitions</Label>
				<Input id="definitions-filter" placeholder="Filter definitions" bind:value={search} />
			</div>
			<Table.Root class="mt-3">
				<Table.Header>
					<Table.Row>
						<Table.Head>Name</Table.Head>
						<Table.Head>Source</Table.Head>
						<Table.Head>Schema</Table.Head>
						<Table.Head>Status</Table.Head>
						<Table.Head>Used by</Table.Head>
						<Table.Head>Updated</Table.Head>
						{#if manage}<Table.Head class="text-end">Actions</Table.Head>{/if}
					</Table.Row>
				</Table.Header>
				<Table.Body>
					{#each shown as definition (definition.id)}
						<Table.Row>
							<Table.Cell>
								{definition.name}
								<span class="ms-1 font-mono text-xs text-muted-foreground">{definition.id}</span>
							</Table.Cell>
							<Table.Cell>
								<Badge variant={sourceTone(definition.source)}>
									{sourceLabel(definition.source)}
								</Badge>
							</Table.Cell>
							<Table.Cell class="font-mono text-xs">
								{schemaLabel(definition.schemaVersion)}
							</Table.Cell>
							<Table.Cell>
								<Badge variant={statusTone(definition.status)}>
									{statusLabel(definition)}
								</Badge>
							</Table.Cell>
							<Table.Cell class="text-xs">{usedByLabel(definition)}</Table.Cell>
							<Table.Cell class="text-xs">
								{new Date(definition.updatedAt).toLocaleString()}
							</Table.Cell>
							{#if manage}
								<Table.Cell class="text-end">
									{#if definition.canRollback}
										<Button
											variant="outline"
											size="sm"
											disabled={rollback.isPending}
											onclick={() => rollback.mutate(definition)}
										>
											{rollingBack === definition.id ? 'Rolling back…' : 'Roll back'}
										</Button>
									{/if}
								</Table.Cell>
							{/if}
						</Table.Row>
					{/each}
				</Table.Body>
			</Table.Root>
			{#if shown.length === 0}
				<p class="mt-3 text-sm text-muted-foreground">No definition matches the filter.</p>
			{/if}
		{/if}

		{#if errors.length > 0}
			<div class="mt-6">
				<h3 class="text-sm font-semibold">Files that failed to parse</h3>
				<ul class="mt-2 space-y-1 text-sm">
					{#each errors as error, index (`${error.source}:${error.file}:${index}`)}
						<li class="text-destructive">
							<span class="font-mono text-xs">{error.file}</span>: {error.message}
						</li>
					{/each}
				</ul>
			</div>
		{/if}
	</section>

	{#if settingsRead}
		<section aria-labelledby="definitions-source-title" class="mt-10">
			<h2 id="definitions-source-title" class="text-lg font-semibold">Definition source</h2>
			<p class="mt-1 text-sm text-muted-foreground">
				Where definitions come from. Downloaded updates stay off until the definition licence
				question is answered.
			</p>
			{#if settings.isPending}
				<p class="mt-4 text-muted-foreground">Loading…</p>
			{:else if settings.isError}
				<p class="mt-4 text-destructive">{settings.error.message}</p>
			{:else}
				{@const current = settings.data}
				<form
					class="mt-4 grid max-w-xl gap-4"
					onsubmit={(event) => {
						event.preventDefault();
						if (!dirty || save.isPending) return;
						save.mutate(changes);
					}}
				>
					<div class="flex items-start gap-3">
						<Switch
							id="definitions-remote-enabled"
							bind:checked={draft.remoteEnabled}
							disabled={!settingsManage || current.overridden.includes('remoteEnabled')}
						/>
						<div class="grid gap-1">
							<Label for="definitions-remote-enabled">Download definition updates</Label>
							<p class="text-xs text-muted-foreground">
								Download new definitions from the source when one is published.
							</p>
							{#if current.overridden.includes('remoteEnabled')}
								<Badge variant="secondary" class="w-fit">Set by an environment variable</Badge>
							{/if}
						</div>
					</div>
					<div class="grid gap-2">
						<Label for="definitions-custom-folder">Custom folder</Label>
						<Input
							id="definitions-custom-folder"
							placeholder="/config/definitions"
							disabled={!settingsManage || current.overridden.includes('customFolder')}
							bind:value={draft.customFolder}
						/>
						<FieldError message={fieldErrors.customFolder} />
						<p class="text-xs text-muted-foreground">
							Absolute path to a folder of definition files. Its files take priority over
							downloaded ones. Leave empty for none.
						</p>
						{#if current.overridden.includes('customFolder')}
							<Badge variant="secondary" class="w-fit">Set by an environment variable</Badge>
						{/if}
					</div>
					<div class="grid gap-2">
						<Label for="definitions-sync-interval">Update interval, in hours</Label>
						<Input
							id="definitions-sync-interval"
							type="number"
							step="1"
							min="1"
							max="8760"
							class="w-32 tabular-nums"
							disabled={!settingsManage || current.overridden.includes('syncIntervalHours')}
							bind:value={draft.syncIntervalHours}
						/>
						<FieldError message={fieldErrors.syncIntervalHours} />
						{#if current.overridden.includes('syncIntervalHours')}
							<Badge variant="secondary" class="w-fit">Set by an environment variable</Badge>
						{/if}
					</div>
					{#if settingsManage}
						<Button type="submit" class="w-fit" disabled={!dirty || save.isPending}>
							Save
						</Button>
					{/if}
				</form>
			{/if}
		</section>
	{/if}
{/if}
