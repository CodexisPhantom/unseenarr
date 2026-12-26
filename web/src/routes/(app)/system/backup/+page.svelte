<script lang="ts">
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import * as AlertDialog from '#lib/components/ui/alert-dialog/index.js';
	import FieldError from '#lib/components/field-error.svelte';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import * as Table from '#lib/components/ui/table/index.js';
	import { formatBytes, formatTimestamp } from '#lib/logs.js';
	import { applyError, problemError } from '#lib/problem-errors.js';
	import { session } from '#lib/session.svelte.js';
	import type { components } from '#lib/api/schema.js';

	type Backup = components['schemas']['BackupInfo'];

	const allowed = $derived(session.can('system:backup'));
	const canReadSettings = $derived(session.can('settings:read'));
	const canManageSettings = $derived(session.can('settings:manage'));

	const queryClient = useQueryClient();

	const backups = createQuery(() => ({
		queryKey: ['backups'],
		enabled: allowed,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/backups');
			if (!data) throw new Error(error?.detail ?? error?.title ?? 'The backups could not be loaded.');
			return data;
		}
	}));

	let failure = $state('');
	let downloading = $state<string | null>(null);
	let restoring = $state<Backup | null>(null);
	let deleting = $state<Backup | null>(null);

	const create = createMutation(() => ({
		mutationFn: async () => {
			const { error } = await api.POST('/api/v1/backups');
			if (error) throw new Error(error.detail ?? error.title);
		},
		onSuccess: () => (failure = ''),
		onError: (error) => (failure = error.message),
		onSettled: () => queryClient.invalidateQueries({ queryKey: ['backups'] })
	}));

	const restore = createMutation(() => ({
		mutationFn: async (id: string) => {
			const { error } = await api.POST('/api/v1/backups/{id}/restore', {
				params: { path: { id } }
			});
			if (error) throw new Error(error.detail ?? error.title);
		},
		onSuccess: () => (failure = ''),
		onError: (error) => (failure = error.message),
		onSettled: () => queryClient.invalidateQueries({ queryKey: ['backups'] })
	}));

	const remove = createMutation(() => ({
		mutationFn: async (id: string) => {
			const { error } = await api.DELETE('/api/v1/backups/{id}', { params: { path: { id } } });
			if (error) throw new Error(error.detail ?? error.title);
		},
		onSuccess: () => (failure = ''),
		onError: (error) => (failure = error.message),
		onSettled: () => queryClient.invalidateQueries({ queryKey: ['backups'] })
	}));

	const busy = $derived(create.isPending || restore.isPending || remove.isPending);

	async function download(id: string) {
		downloading = id;
		try {
			const { data, error } = await api.GET('/api/v1/backups/{id}', {
				params: { path: { id } },
				parseAs: 'blob'
			});
			if (error || !data) {
				failure = error?.detail ?? error?.title ?? 'The backup could not be downloaded.';
				return;
			}
			failure = '';
			const url = URL.createObjectURL(data);
			const anchor = document.createElement('a');
			anchor.href = url;
			anchor.download = id;
			document.body.appendChild(anchor);
			anchor.click();
			anchor.remove();
			URL.revokeObjectURL(url);
		} finally {
			downloading = null;
		}
	}

	const settings = createQuery(() => ({
		queryKey: ['backup-settings'],
		enabled: canReadSettings,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/settings/backup');
			if (!data) throw new Error(error?.detail ?? error?.title ?? 'The settings could not be loaded.');
			return data;
		}
	}));

	let draft = $state<{ intervalHours: number | null; retention: number | null }>({
		intervalHours: 24,
		retention: 7
	});
	let settingsFailure = $state('');
	let settingsFieldErrors = $state<Record<string, string>>({});

	$effect(() => {
		if (settings.data) {
			draft = {
				intervalHours: settings.data.intervalHours,
				retention: settings.data.retention
			};
		}
	});

	/** An emptied number input binds as `null`: it is not a change. */
	function changed(value: unknown, saved: number): value is number {
		return typeof value === 'number' && Number.isFinite(value) && value !== saved;
	}

	const dirty = $derived(
		settings.data
			? changed(draft.intervalHours, settings.data.intervalHours) ||
					changed(draft.retention, settings.data.retention)
			: false
	);

	const save = createMutation(() => ({
		mutationFn: async (patch: { intervalHours?: number; retention?: number }) => {
			const { error } = await api.PUT('/api/v1/settings/backup', { body: patch });
			if (error) throw problemError(error);
		},
		onSuccess: () => {
			settingsFailure = '';
			settingsFieldErrors = {};
		},
		onError: (error) => {
			const applied = applyError(error, { fields: ['intervalHours', 'retention'] });
			settingsFieldErrors = applied.fields;
			settingsFailure = applied.formError;
		},
		onSettled: () => queryClient.invalidateQueries({ queryKey: ['backup-settings'] })
	}));

	function submit() {
		const current = settings.data;
		if (!current) return;
		const patch: { intervalHours?: number; retention?: number } = {};
		const intervalHours = draft.intervalHours;
		const retention = draft.retention;
		if (changed(intervalHours, current.intervalHours)) patch.intervalHours = intervalHours;
		if (changed(retention, current.retention)) patch.retention = retention;
		if (Object.keys(patch).length > 0) save.mutate(patch);
	}
</script>

<svelte:head>
	<title>Backups · Unseenarr</title>
</svelte:head>

<div class="flex items-center justify-between">
	<h1 class="text-2xl font-semibold">Backups</h1>
	{#if allowed}
		<Button disabled={create.isPending} onclick={() => create.mutate()}>Back up now</Button>
	{/if}
</div>
<p class="mt-1 text-sm text-muted-foreground">
	A backup is a consistent copy of the SQLite database. A restore applies on the next restart.
</p>

{#if !allowed && !canReadSettings}
	<p class="mt-4 text-muted-foreground">You do not have access to backups.</p>
{/if}

{#if allowed}
	{#if backups.data?.pendingRestore}
		<p
			role="status"
			class="mt-4 rounded-md border border-destructive p-3 text-sm font-medium text-destructive"
		>
			Restore of {backups.data.pendingRestore} is pending. Restart Unseenarr to apply it.
		</p>
	{/if}

	{#if failure}
		<p role="alert" class="mt-4 text-sm text-destructive">{failure}</p>
	{/if}

	{#if backups.isPending}
		<p class="mt-4 text-muted-foreground">Loading…</p>
	{:else if backups.isError}
		<p class="mt-4 text-destructive">{backups.error.message}</p>
	{:else if backups.data.items.length === 0}
		<p class="mt-4 text-muted-foreground">No backups yet.</p>
	{:else}
		<Table.Root class="mt-4">
			<Table.Header>
				<Table.Row>
					<Table.Head>Created</Table.Head>
					<Table.Head>Size</Table.Head>
					<Table.Head class="text-end">Actions</Table.Head>
				</Table.Row>
			</Table.Header>
			<Table.Body>
				{#each backups.data.items as backup (backup.id)}
					<Table.Row>
						<Table.Cell class="whitespace-nowrap">{formatTimestamp(backup.createdAt)}</Table.Cell>
						<Table.Cell>{formatBytes(backup.sizeBytes)}</Table.Cell>
						<Table.Cell class="space-x-2 text-end">
							<Button
								variant="outline"
								size="sm"
								disabled={downloading !== null}
								onclick={() => download(backup.id)}
							>
								Download
							</Button>
							<Button
								variant="outline"
								size="sm"
								disabled={busy}
								onclick={() => (restoring = backup)}
							>
								Restore
							</Button>
							<Button
								variant="outline"
								size="sm"
								disabled={busy}
								onclick={() => (deleting = backup)}
							>
								Delete
							</Button>
						</Table.Cell>
					</Table.Row>
				{/each}
			</Table.Body>
		</Table.Root>
	{/if}
{/if}

{#if canReadSettings}
	<section aria-labelledby="backup-settings-title" class="mt-8">
		<h2 id="backup-settings-title" class="text-lg font-semibold">Schedule</h2>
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
					submit();
				}}
			>
				<label class="text-sm">
					<span class="block text-muted-foreground">Interval (hours)</span>
					<span class="flex items-center gap-2">
						<Input
							class="w-32"
							type="number"
							required
							min={1}
							max={8760}
							bind:value={draft.intervalHours}
							disabled={!canManageSettings || current.overridden.includes('intervalHours')}
						/>
						{#if current.overridden.includes('intervalHours')}
							<Badge variant="secondary">Set by an environment variable</Badge>
						{/if}
					</span>
					<FieldError message={settingsFieldErrors.intervalHours} />
				</label>
				<label class="text-sm">
					<span class="block text-muted-foreground">Backups to keep</span>
					<span class="flex items-center gap-2">
						<Input
							class="w-32"
							type="number"
							required
							min={1}
							max={100}
							bind:value={draft.retention}
							disabled={!canManageSettings || current.overridden.includes('retention')}
						/>
						{#if current.overridden.includes('retention')}
							<Badge variant="secondary">Set by an environment variable</Badge>
						{/if}
					</span>
					<FieldError message={settingsFieldErrors.retention} />
				</label>
				{#if settingsFailure}
					<p role="alert" class="text-sm text-destructive">{settingsFailure}</p>
				{/if}
				{#if canManageSettings}
					<div>
						<Button type="submit" disabled={!dirty || save.isPending}>Save</Button>
					</div>
				{/if}
			</form>
		{/if}
	</section>
{/if}

<AlertDialog.Root open={restoring !== null} onOpenChange={(open) => !open && (restoring = null)}>
	<AlertDialog.Content>
		<AlertDialog.Header>
			<AlertDialog.Title>Restore this backup?</AlertDialog.Title>
			<AlertDialog.Description>
				On the next restart, Unseenarr moves the current database aside as a safety copy and
				replaces it with this backup. Changes made since the backup are lost. The backup must come
				from an instance with the same secret.
			</AlertDialog.Description>
		</AlertDialog.Header>
		<AlertDialog.Footer>
			<AlertDialog.Cancel>Cancel</AlertDialog.Cancel>
			<AlertDialog.Action
				onclick={() => {
					if (restoring) restore.mutate(restoring.id);
					restoring = null;
				}}
			>
				Restore
			</AlertDialog.Action>
		</AlertDialog.Footer>
	</AlertDialog.Content>
</AlertDialog.Root>

<AlertDialog.Root open={deleting !== null} onOpenChange={(open) => !open && (deleting = null)}>
	<AlertDialog.Content>
		<AlertDialog.Header>
			<AlertDialog.Title>Delete this backup?</AlertDialog.Title>
			<AlertDialog.Description>This cannot be undone.</AlertDialog.Description>
		</AlertDialog.Header>
		<AlertDialog.Footer>
			<AlertDialog.Cancel>Cancel</AlertDialog.Cancel>
			<AlertDialog.Action
				onclick={() => {
					if (deleting) remove.mutate(deleting.id);
					deleting = null;
				}}
			>
				Delete
			</AlertDialog.Action>
		</AlertDialog.Footer>
	</AlertDialog.Content>
</AlertDialog.Root>
