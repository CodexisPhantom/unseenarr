<script lang="ts">
	import { createMutation, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import {
		PROVIDER_KINDS,
		providerCreateBody,
		providerDraftOf,
		providerDraftProblem,
		providerKindLabel,
		providerUpdateBody,
		type AiProvider,
		type ProviderDraft,
		type ProviderKind
	} from '#lib/ai.js';
	import FieldError from '#lib/components/field-error.svelte';
	import { Button } from '#lib/components/ui/button/index.js';
	import { Checkbox } from '#lib/components/ui/checkbox/index.js';
	import * as Dialog from '#lib/components/ui/dialog/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import * as Select from '#lib/components/ui/select/index.js';
	import { Switch } from '#lib/components/ui/switch/index.js';
	import { applyError, problemError } from '#lib/problem-errors.js';

	let {
		open = $bindable(false),
		provider
	}: { open: boolean; provider: AiProvider | null } = $props();

	let draft = $state<ProviderDraft>(providerDraftOf(null));
	let failure = $state('');
	let fieldErrors = $state<Record<string, string>>({});

	const queryClient = useQueryClient();

	$effect(() => {
		if (!open) return;
		draft = providerDraftOf(provider);
		failure = '';
		fieldErrors = {};
	});

	const problem = $derived(providerDraftProblem(draft));
	const urlPlaceholder = $derived(
		draft.kind === 'ollama' ? 'http://ollama:11434' : 'https://api.openai.com/v1'
	);

	const save = createMutation(() => ({
		mutationFn: async () => {
			const { error } = provider
				? await api.PATCH('/api/v1/ai/providers/{id}', {
						params: { path: { id: provider.id } },
						body: providerUpdateBody(draft)
					})
				: await api.POST('/api/v1/ai/providers', { body: providerCreateBody(draft) });
			if (error) throw problemError(error);
		},
		onSuccess: async () => {
			await queryClient.invalidateQueries({ queryKey: ['ai-providers'] });
			open = false;
		},
		onError: (error) => {
			const applied = applyError(error, { fields: ['name', 'kind', 'url', 'model', 'apiKey'] });
			fieldErrors = applied.fields;
			failure = applied.formError;
		}
	}));
</script>

<Dialog.Root bind:open>
	<Dialog.Content class="max-h-[90svh] overflow-y-auto sm:max-w-xl">
		<Dialog.Header>
			<Dialog.Title>{provider ? `Edit ${provider.name}` : 'New AI provider'}</Dialog.Title>
			<Dialog.Description>
				The assistant talks to this endpoint. The API key is stored encrypted and never shown
				again.
			</Dialog.Description>
		</Dialog.Header>
		<form
			class="grid gap-4"
			onsubmit={(event) => {
				event.preventDefault();
				if (!problem) save.mutate();
			}}
		>
			<div class="grid gap-4 sm:grid-cols-2">
				<div class="grid gap-2">
					<Label for="ai-provider-name">Name</Label>
					<Input id="ai-provider-name" required maxlength={64} bind:value={draft.name} />
					<FieldError message={fieldErrors.name} />
				</div>
				<div class="grid gap-2">
					<Label for="ai-provider-kind">Kind</Label>
					{#if provider}
						<Input id="ai-provider-kind" value={providerKindLabel(provider.kind)} disabled />
					{:else}
						<Select.Root
							type="single"
							value={draft.kind}
							onValueChange={(value) => {
								if (value === 'openai_compatible' || value === 'ollama') {
									draft.kind = value as ProviderKind;
								}
							}}
						>
							<Select.Trigger id="ai-provider-kind" class="w-full">
								{providerKindLabel(draft.kind)}
							</Select.Trigger>
							<Select.Content>
								<Select.Group>
									{#each PROVIDER_KINDS as option (option.value)}
										<Select.Item value={option.value} label={option.label} />
									{/each}
								</Select.Group>
							</Select.Content>
						</Select.Root>
					{/if}
					<FieldError message={fieldErrors.kind} />
				</div>
			</div>
			<p class="text-xs text-muted-foreground">
				{PROVIDER_KINDS.find((option) => option.value === draft.kind)?.hint}
			</p>
			<div class="grid gap-2">
				<Label for="ai-provider-url">API URL</Label>
				<Input
					id="ai-provider-url"
					type="url"
					autocomplete="off"
					required
					placeholder={urlPlaceholder}
					class="font-mono"
					bind:value={draft.url}
				/>
				<FieldError message={fieldErrors.url} />
				<p class="text-xs text-muted-foreground">
					No query string or fragment. Private and local addresses are allowed; link-local
					addresses are refused.
				</p>
			</div>
			<div class="grid gap-2">
				<Label for="ai-provider-model">Model</Label>
				<Input
					id="ai-provider-model"
					required
					autocomplete="off"
					placeholder={draft.kind === 'ollama' ? 'llama3.2' : 'gpt-4o-mini'}
					class="font-mono"
					bind:value={draft.model}
				/>
				<FieldError message={fieldErrors.model} />
			</div>
			<div class="grid gap-2">
				<Label for="ai-provider-key">API key</Label>
				<Input
					id="ai-provider-key"
					type="password"
					autocomplete="off"
					placeholder={provider?.hasApiKey ? 'Leave empty to keep the stored key' : 'Optional'}
					class="font-mono"
					bind:value={draft.apiKey}
					oninput={() => (draft.clearApiKey = false)}
				/>
				<FieldError message={fieldErrors.apiKey} />
				{#if provider?.apiKeyMustBeReentered}
					<p class="text-sm text-destructive">
						The stored API key cannot be read. Enter it again.
					</p>
				{/if}
				{#if provider?.hasApiKey || provider?.apiKeyMustBeReentered}
					<Label class="items-center gap-2 font-normal">
						<Checkbox
							checked={draft.clearApiKey}
							disabled={draft.apiKey.trim() !== ''}
							onCheckedChange={(checked) => (draft.clearApiKey = checked === true)}
						/>
						Remove the stored API key
					</Label>
				{/if}
			</div>
			<div class="flex items-center justify-between gap-4">
				<Label for="ai-provider-enabled">Enabled</Label>
				<Switch id="ai-provider-enabled" bind:checked={draft.enabled} />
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
