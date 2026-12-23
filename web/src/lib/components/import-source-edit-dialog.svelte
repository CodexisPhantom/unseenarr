<script lang="ts">
	import { createMutation, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import FieldError from '#lib/components/field-error.svelte';
	import { Button } from '#lib/components/ui/button/index.js';
	import * as Dialog from '#lib/components/ui/dialog/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import {
		draftOf,
		draftProblem,
		patchBody,
		type Draft,
		type ImportSource
	} from '#lib/import-sources.js';
	import { applyError, problemError } from '#lib/problem-errors.js';

	let {
		open = $bindable(false),
		source
	}: { open: boolean; source: ImportSource | null } = $props();

	let draft = $state<Draft>(draftOf(null));
	let failure = $state('');
	let fieldErrors = $state<Record<string, string>>({});

	const queryClient = useQueryClient();

	// Start from the source being edited.
	$effect(() => {
		if (!open) return;
		draft = draftOf(source);
		failure = '';
		fieldErrors = {};
	});

	const problem = $derived(draftProblem(draft));

	const save = createMutation(() => ({
		mutationFn: async () => {
			if (!source) throw new Error('No import source was chosen.');
			const { error } = await api.PATCH('/api/v1/import-sources/{id}', {
				params: { path: { id: source.id } },
				body: patchBody(draft)
			});
			if (error) throw problemError(error);
		},
		onSuccess: async () => {
			await queryClient.invalidateQueries({ queryKey: ['import-sources'] });
			open = false;
		},
		onError: (error) => {
			const applied = applyError(error, { fields: ['name', 'url', 'apiKey'] });
			fieldErrors = applied.fields;
			failure = applied.formError;
		}
	}));
</script>

<Dialog.Root bind:open>
	<Dialog.Content class="max-h-[90svh] overflow-y-auto sm:max-w-xl">
		<Dialog.Header>
			<Dialog.Title>{source ? `Edit ${source.name}` : 'Edit import source'}</Dialog.Title>
			<Dialog.Description>
				Change the name, URL or API key. The source keeps its id, position and import map.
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
				<Label for="import-source-name">Name</Label>
				<Input id="import-source-name" required maxlength={64} bind:value={draft.name} />
				<FieldError message={fieldErrors.name} />
			</div>
			<div class="grid gap-2">
				<Label for="import-source-url">URL</Label>
				<Input
					id="import-source-url"
					required
					type="url"
					placeholder="http://radarr:7878"
					bind:value={draft.url}
				/>
				<FieldError message={fieldErrors.url} />
			</div>
			<div class="grid gap-2">
				<Label for="import-source-api-key">API key</Label>
				<Input
					id="import-source-api-key"
					type="password"
					autocomplete="off"
					class="font-mono"
					placeholder={source?.hasApiKey
						? 'Leave empty to keep the stored key'
						: 'Enter the API key'}
					bind:value={draft.apiKey}
				/>
				<FieldError message={fieldErrors.apiKey} />
				{#if source?.apiKeyMustBeReentered}
					<p class="text-sm text-destructive">
						The stored API key cannot be read. Enter it again.
					</p>
				{:else if source?.hasApiKey}
					<p class="text-xs text-muted-foreground">
						The stored key is unchanged. Type a new key to replace it.
					</p>
				{/if}
			</div>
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
