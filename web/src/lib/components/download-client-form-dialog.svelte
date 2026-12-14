<script lang="ts">
	import { createMutation, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import FieldError from '#lib/components/field-error.svelte';
	import { Button } from '#lib/components/ui/button/index.js';
	import * as Dialog from '#lib/components/ui/dialog/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import * as Select from '#lib/components/ui/select/index.js';
	import { Switch } from '#lib/components/ui/switch/index.js';
	import {
		draftOf,
		draftProblem,
		kindName,
		requestBody,
		type Draft,
		type DownloadClient
	} from '#lib/download-clients.js';
	import { applyError, problemError } from '#lib/problem-errors.js';

	let {
		open = $bindable(false),
		client
	}: { open: boolean; client: DownloadClient | null } = $props();

	let draft = $state<Draft>(draftOf(null));
	let failure = $state('');
	let fieldErrors = $state<Record<string, string>>({});

	const queryClient = useQueryClient();

	// Start from the client being edited, or from a new one.
	$effect(() => {
		if (!open) return;
		draft = draftOf(client);
		failure = '';
		fieldErrors = {};
	});

	const problem = $derived(draftProblem(draft, client !== null));

	const save = createMutation(() => ({
		mutationFn: async () => {
			const { error } = client
				? await api.PATCH('/api/v1/download-clients/{id}', {
						params: { path: { id: client.id } },
						body: requestBody(draft, true)
					})
				: await api.POST('/api/v1/download-clients', { body: requestBody(draft, false) });
			if (error) throw problemError(error);
		},
		onSuccess: async () => {
			await queryClient.invalidateQueries({ queryKey: ['download-clients'] });
			open = false;
		},
		onError: (error) => {
			const applied = applyError(error, {
				fields: [
					'name',
					'kind',
					'url',
					'username',
					'password',
					'apiKey',
					'category',
					'priority',
					'remotePath',
					'localPath'
				]
			});
			fieldErrors = applied.fields;
			failure = applied.formError;
		}
	}));
</script>

<Dialog.Root bind:open>
	<Dialog.Content class="max-h-[90svh] overflow-y-auto sm:max-w-xl">
		<Dialog.Header>
			<Dialog.Title>{client ? `Edit ${client.name}` : 'New download client'}</Dialog.Title>
			<Dialog.Description>
				Unseenarr sends releases to qBittorrent or SABnzbd and follows them by category. Save the
				client, then use Test to check the connection.
			</Dialog.Description>
		</Dialog.Header>
		<form
			class="grid gap-4"
			onsubmit={(event) => {
				event.preventDefault();
				if (!problem) save.mutate();
			}}
		>
			<div class="grid gap-2">
				<Label for="client-name">Name</Label>
				<Input id="client-name" required maxlength={64} bind:value={draft.name} />
				<FieldError message={fieldErrors.name} />
			</div>
			<div class="grid gap-2">
				<Label for="client-kind">Client</Label>
				{#if client === null}
					<Select.Root type="single" bind:value={draft.kind}>
						<Select.Trigger id="client-kind" class="w-full">
							{kindName(draft.kind)}
						</Select.Trigger>
						<Select.Content>
							<Select.Item value="qbittorrent" label="qBittorrent" />
							<Select.Item value="sabnzbd" label="SABnzbd" />
						</Select.Content>
					</Select.Root>
				{:else}
					<Input id="client-kind" value={kindName(draft.kind)} disabled />
				{/if}
				<FieldError message={fieldErrors.kind} />
			</div>
			<div class="grid gap-2">
				<Label for="client-url">Address</Label>
				<Input
					id="client-url"
					required
					type="url"
					placeholder={draft.kind === 'sabnzbd' ? 'http://sabnzbd:8080' : 'http://qbittorrent:8080'}
					bind:value={draft.url}
				/>
				<FieldError message={fieldErrors.url} />
			</div>
			{#if draft.kind !== 'sabnzbd'}
				<div class="grid gap-4 sm:grid-cols-2">
					<div class="grid gap-2">
						<Label for="client-username">Username</Label>
						<Input id="client-username" autocomplete="off" bind:value={draft.username} />
						<FieldError message={fieldErrors.username} />
					</div>
					<div class="grid gap-2">
						<Label for="client-password">Password</Label>
						<Input
							id="client-password"
							type="password"
							autocomplete="new-password"
							placeholder={client?.hasPassword ? 'Leave empty to keep it' : ''}
							bind:value={draft.password}
						/>
						<FieldError message={fieldErrors.password} />
					</div>
				</div>
				{#if client?.passwordMustBeReentered}
					<p class="text-sm text-destructive">
						The stored password cannot be read. Enter it again.
					</p>
				{/if}
			{/if}
			<div class="grid gap-2">
				<Label for="client-api-key">API key</Label>
				<Input
					id="client-api-key"
					type="password"
					autocomplete="off"
					required={client === null && draft.kind === 'sabnzbd'}
					placeholder={client?.hasApiKey
						? 'Leave empty to keep it'
						: draft.kind === 'sabnzbd'
							? 'SABnzbd API key'
							: 'qbt_…'}
					class="font-mono"
					bind:value={draft.apiKey}
				/>
				<FieldError message={fieldErrors.apiKey} />
				<p class="text-xs text-muted-foreground">
					{#if draft.kind === 'sabnzbd'}
						SABnzbd: Config, General, API key. Unseenarr needs the key; SABnzbd has no username or
						password.
					{:else}
						qBittorrent 5.2 or later: Options, Web UI, API key. When a key is set, Unseenarr uses it
						and ignores the username and password.
					{/if}
				</p>
			</div>
			{#if client?.apiKeyMustBeReentered}
				<p class="text-sm text-destructive">The stored API key cannot be read. Enter it again.</p>
			{/if}
			<div class="grid gap-2">
				<Label for="client-category">Category</Label>
				<Input id="client-category" required bind:value={draft.category} />
				<FieldError message={fieldErrors.category} />
				<p class="text-xs text-muted-foreground">
					Unseenarr finds its own downloads by this category. Radarr uses <code>radarr</code>.
				</p>
			</div>
			<div class="grid gap-2">
				<Label for="client-priority">Priority</Label>
				<Input
					id="client-priority"
					type="number"
					min={1}
					max={50}
					required
					bind:value={draft.priority}
				/>
				<FieldError message={fieldErrors.priority} />
				<p class="text-xs text-muted-foreground">
					1 to 50. The lower number wins when several clients can serve a movie or show.
				</p>
			</div>
			<fieldset class="grid gap-2">
				<legend class="mb-1 text-sm font-medium">Remote path mapping</legend>
				<p class="text-xs text-muted-foreground">
					Fill both when the client sees the download folder under another path than Unseenarr does.
				</p>
				<div class="grid gap-4 sm:grid-cols-2">
					<Input
						aria-label="Path as the client sees it"
						placeholder="/downloads"
						class="font-mono"
						bind:value={draft.remotePath}
					/>
					<Input
						aria-label="Path as Unseenarr sees it"
						placeholder="/data/downloads"
						class="font-mono"
						bind:value={draft.localPath}
					/>
				</div>
				<FieldError message={fieldErrors.remotePath} />
				<FieldError message={fieldErrors.localPath} />
			</fieldset>
			<div class="flex items-center justify-between gap-4">
				<Label for="client-enabled">Enabled</Label>
				<Switch id="client-enabled" bind:checked={draft.enabled} />
			</div>
			{#if draft.kind !== 'sabnzbd'}
				<div class="flex items-center justify-between gap-4">
					<div class="grid gap-1">
						<Label for="client-remove-completed">Remove completed downloads</Label>
						<p class="text-xs text-muted-foreground">
							After import, delete the torrent and its data from qBittorrent once its seeding limits are
							reached.
						</p>
					</div>
					<Switch id="client-remove-completed" bind:checked={draft.removeCompleted} />
				</div>
			{/if}
			{#if failure || problem}
				<p role="alert" class="text-sm text-destructive">{failure || problem}</p>
			{/if}
			<Dialog.Footer>
				<Button type="button" variant="outline" onclick={() => (open = false)}>Cancel</Button>
				<Button type="submit" disabled={save.isPending || problem !== ''}>Save</Button>
			</Dialog.Footer>
		</form>
	</Dialog.Content>
</Dialog.Root>
