<script lang="ts">
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import AiProviderFormDialog from '#lib/components/ai-provider-form-dialog.svelte';
	import * as AlertDialog from '#lib/components/ui/alert-dialog/index.js';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import * as Table from '#lib/components/ui/table/index.js';
	import { providerKindLabel, type AiProvider } from '#lib/ai.js';
	import { cn } from '#lib/utils.js';
	import { SvelteSet } from 'svelte/reactivity';

	const providers = createQuery(() => ({
		queryKey: ['ai-providers'],
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/ai/providers');
			if (!data) throw new Error(error?.detail ?? 'The AI providers could not be loaded.');
			return data;
		}
	}));

	let editing = $state<AiProvider | null>(null);
	let formOpen = $state(false);
	let removing = $state<AiProvider | null>(null);
	let failure = $state('');
	let testingIds = new SvelteSet<number>();
	let results = $state<Record<number, { ok: boolean; text: string }>>({});

	const queryClient = useQueryClient();
	const test = createMutation(() => ({
		mutationFn: async (provider: AiProvider) => {
			const { data, error } = await api.POST('/api/v1/ai/providers/{id}/test', {
				params: { path: { id: provider.id } }
			});
			results[provider.id] = data
				? { ok: true, text: data.message }
				: { ok: false, text: error?.detail ?? error?.title ?? 'The test failed.' };
		},
		onMutate: (provider) => {
			failure = '';
			testingIds.add(provider.id);
		},
		onError: (error, provider) => {
			results[provider.id] = { ok: false, text: error.message || 'The test failed.' };
		},
		onSettled: (_data, _error, provider) => {
			testingIds.delete(provider.id);
		}
	}));
	const remove = createMutation(() => ({
		mutationFn: async (provider: AiProvider) => {
			const { error } = await api.DELETE('/api/v1/ai/providers/{id}', {
				params: { path: { id: provider.id } }
			});
			if (error) throw new Error(error.detail ?? error.title);
		},
		onSuccess: () => (failure = ''),
		onError: (error) => (failure = error.message),
		onSettled: () => queryClient.invalidateQueries({ queryKey: ['ai-providers'] })
	}));

	function openForm(provider: AiProvider | null) {
		editing = provider;
		formOpen = true;
	}
</script>

<section aria-labelledby="ai-providers-title">
	<div class="flex flex-wrap items-center justify-between gap-3">
		<div>
			<h2 id="ai-providers-title" class="text-lg font-semibold">AI providers</h2>
			<p class="mt-1 text-sm text-muted-foreground">
				The assistant sends chat messages to one of these endpoints. Cloud providers receive the
				titles and states returned by the user's tools.
			</p>
		</div>
		<Button size="sm" onclick={() => openForm(null)}>Add provider</Button>
	</div>

	{#if failure}
		<p role="alert" class="mt-4 text-sm text-destructive">{failure}</p>
	{/if}

	{#if providers.isPending}
		<p class="mt-4 text-muted-foreground">Loading…</p>
	{:else if providers.isError}
		<p class="mt-4 text-destructive">{providers.error.message}</p>
	{:else if providers.data.length === 0}
		<p class="mt-4 text-muted-foreground">No AI provider yet.</p>
	{:else}
		<Table.Root class="mt-4">
			<Table.Header>
				<Table.Row>
					<Table.Head>Name</Table.Head>
					<Table.Head>Kind</Table.Head>
					<Table.Head>Model</Table.Head>
					<Table.Head>URL</Table.Head>
					<Table.Head class="text-end">Actions</Table.Head>
				</Table.Row>
			</Table.Header>
			<Table.Body>
				{#each providers.data as provider (provider.id)}
					{@const result = results[provider.id]}
					<Table.Row>
						<Table.Cell>
							{provider.name}
							{#if !provider.enabled}
								<Badge variant="secondary" class="ms-2">Disabled</Badge>
							{/if}
							{#if provider.apiKeyMustBeReentered}
								<Badge variant="destructive" class="ms-2">Key must be re-entered</Badge>
							{/if}
							{#if result}
								<p
									role="status"
									class={cn(
										'mt-1 text-xs',
										result.ok ? 'text-muted-foreground' : 'text-destructive'
									)}
								>
									{result.text}
								</p>
							{/if}
						</Table.Cell>
						<Table.Cell>
							<Badge variant="outline">{providerKindLabel(provider.kind)}</Badge>
						</Table.Cell>
						<Table.Cell class="font-mono text-xs">{provider.model}</Table.Cell>
						<Table.Cell class="font-mono text-xs">{provider.url}</Table.Cell>
						<Table.Cell>
							<div class="flex justify-end gap-2">
								<Button
									variant="outline"
									size="sm"
									disabled={testingIds.has(provider.id)}
									onclick={() => test.mutate(provider)}
								>
									{testingIds.has(provider.id) ? 'Testing…' : 'Test'}
								</Button>
								<Button variant="outline" size="sm" onclick={() => openForm(provider)}>
									Edit
								</Button>
								<Button variant="outline" size="sm" onclick={() => (removing = provider)}>
									Remove
								</Button>
							</div>
						</Table.Cell>
					</Table.Row>
				{/each}
			</Table.Body>
		</Table.Root>
	{/if}
</section>

<AiProviderFormDialog bind:open={formOpen} provider={editing} />

<AlertDialog.Root open={removing !== null} onOpenChange={(open) => !open && (removing = null)}>
	<AlertDialog.Content>
		<AlertDialog.Header>
			<AlertDialog.Title>Remove this AI provider?</AlertDialog.Title>
			<AlertDialog.Description>
				Chats that chose {removing?.name} use the first enabled provider unless you pick one.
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
