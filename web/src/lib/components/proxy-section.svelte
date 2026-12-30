<script lang="ts">
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import ProxyFormDialog from '#lib/components/proxy-form-dialog.svelte';
	import * as AlertDialog from '#lib/components/ui/alert-dialog/index.js';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import * as Field from '#lib/components/ui/field/index.js';
	import * as Select from '#lib/components/ui/select/index.js';
	import * as Table from '#lib/components/ui/table/index.js';
	import type { Proxy } from '#lib/proxy.js';
	import { session } from '#lib/session.svelte.js';

	const manage = $derived(session.can('settings:manage'));

	const proxies = createQuery(() => ({
		queryKey: ['proxies'],
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/proxies');
			if (!data) throw new Error(error?.detail ?? 'The proxies could not be loaded.');
			return data;
		}
	}));

	let editing = $state<Proxy | null>(null);
	let formOpen = $state(false);
	let removing = $state<Proxy | null>(null);
	let replacement = $state('none');
	let failure = $state('');
	/** The last test result per proxy id: what it learned, or the problem text. */
	let results = $state<Record<number, { ok: boolean; text: string }>>({});
	let testing = $state<number | null>(null);

	const otherProxies = $derived(
		(proxies.data ?? []).filter((proxy) => proxy.id !== removing?.id)
	);
	const replacementOptions = $derived([
		{ value: 'none', label: 'No proxy (connect directly)' },
		...otherProxies.map((proxy) => ({ value: String(proxy.id), label: proxy.name }))
	]);
	const replacementLabel = $derived(
		replacementOptions.find((option) => option.value === replacement)?.label ??
			'No proxy (connect directly)'
	);

	const queryClient = useQueryClient();
	const test = createMutation(() => ({
		mutationFn: async (proxy: Proxy) => {
			testing = proxy.id;
			const { data, error } = await api.POST('/api/v1/proxies/{id}/test', {
				params: { path: { id: proxy.id } },
				body: {}
			});
			results[proxy.id] = data
				? {
						ok: true,
						text: `The proxy carried a request. The target answered HTTP ${data.status}.`
					}
				: { ok: false, text: error?.detail ?? error?.title ?? 'The test failed.' };
		},
		onError: (error, proxy) => {
			results[proxy.id] = { ok: false, text: error.message || 'The test failed.' };
		},
		onSettled: () => (testing = null)
	}));
	const remove = createMutation(() => ({
		mutationFn: async ({
			proxy,
			replacementProxyId
		}: {
			proxy: Proxy;
			replacementProxyId: number | null;
		}) => {
			const { error } = await api.DELETE('/api/v1/proxies/{id}', {
				params: { path: { id: proxy.id } },
				body: { replacementProxyId }
			});
			if (error) throw new Error(error.detail ?? error.title);
		},
		onSuccess: () => (failure = ''),
		onError: (error) => (failure = error.message),
		onSettled: async () => {
			await queryClient.invalidateQueries({ queryKey: ['proxies'] });
			await queryClient.invalidateQueries({ queryKey: ['indexers'] });
		}
	}));

	function openForm(proxy: Proxy | null) {
		editing = proxy;
		formOpen = true;
	}

	function openRemove(proxy: Proxy) {
		replacement = 'none';
		removing = proxy;
	}

	function confirmRemove() {
		if (!removing) return;
		const replacementProxyId = replacement === 'none' ? null : Number(replacement);
		remove.mutate({ proxy: removing, replacementProxyId });
		removing = null;
	}
</script>

<section aria-labelledby="proxy-title">
	<div class="flex items-center justify-between gap-4">
		<h2 id="proxy-title" class="text-lg font-semibold">Proxies</h2>
		{#if manage}
			<Button size="sm" onclick={() => openForm(null)}>Add proxy</Button>
		{/if}
	</div>
	<p class="mt-1 text-sm text-muted-foreground">
		Each indexer can send its requests through one of these proxies, so that the indexer does not
		see this server's address. HTTP, HTTPS, SOCKS4, SOCKS5 and SOCKS5h are supported. TMDB,
		download clients and imports never use a proxy.
	</p>

	{#if failure}
		<p role="alert" class="mt-4 text-sm text-destructive">{failure}</p>
	{/if}

	{#if proxies.isPending}
		<p class="mt-4 text-muted-foreground">Loading…</p>
	{:else if proxies.isError}
		<p class="mt-4 text-destructive">{proxies.error.message}</p>
	{:else if proxies.data.length === 0}
		<p class="mt-4 text-muted-foreground">No proxy yet.</p>
	{:else}
		<Table.Root class="mt-4">
			<Table.Header>
				<Table.Row>
					<Table.Head>Name</Table.Head>
					<Table.Head>Address</Table.Head>
					<Table.Head>Local addresses</Table.Head>
					<Table.Head>Indexers</Table.Head>
					{#if manage}<Table.Head class="text-end">Actions</Table.Head>{/if}
				</Table.Row>
			</Table.Header>
			<Table.Body>
				{#each proxies.data as proxy (proxy.id)}
					<Table.Row>
						<Table.Cell>
							{proxy.name}
							{#if proxy.hasCredentials}
								<Badge variant="secondary" class="ms-2">Credentials</Badge>
							{/if}
							{#if proxy.urlMustBeReentered}
								<Badge variant="destructive" class="ms-2">URL must be re-entered</Badge>
							{/if}
							{#if proxy.urlInvalid}
								<Badge variant="destructive" class="ms-2">Invalid URL</Badge>
							{/if}
							{#if proxy.overridden.length > 0}
								<Badge variant="secondary" class="ms-2">Set by environment</Badge>
							{/if}
							{#if results[proxy.id]}
								<p
									role="status"
									class="mt-1 text-xs {results[proxy.id].ok
										? 'text-muted-foreground'
										: 'text-destructive'}"
								>
									{results[proxy.id].text}
								</p>
							{/if}
						</Table.Cell>
						<Table.Cell class="font-mono text-xs">
							{proxy.address ?? '—'}
						</Table.Cell>
						<Table.Cell>
							{proxy.bypassLocal ? 'Connect directly' : 'Always proxied'}
						</Table.Cell>
						<Table.Cell>{proxy.indexerCount}</Table.Cell>
						{#if manage}
							<Table.Cell>
								<div class="flex justify-end gap-2">
									<Button
										variant="outline"
										size="sm"
										disabled={test.isPending}
										onclick={() => test.mutate(proxy)}
									>
										{testing === proxy.id ? 'Testing…' : 'Test'}
									</Button>
									<Button variant="outline" size="sm" onclick={() => openForm(proxy)}>
										Edit
									</Button>
									<Button
										variant="outline"
										size="sm"
										disabled={proxy.overridden.length > 0}
										title={proxy.overridden.length > 0
											? 'Set by the environment; remove the environment variables first.'
											: undefined}
										onclick={() => openRemove(proxy)}
									>
										Remove
									</Button>
								</div>
							</Table.Cell>
						{/if}
					</Table.Row>
				{/each}
			</Table.Body>
		</Table.Root>
	{/if}
</section>

{#if manage}
	<ProxyFormDialog bind:open={formOpen} proxy={editing} />

	<AlertDialog.Root open={removing !== null} onOpenChange={(open) => !open && (removing = null)}>
		<AlertDialog.Content>
			<AlertDialog.Header>
				<AlertDialog.Title>Remove this proxy?</AlertDialog.Title>
				<AlertDialog.Description>
					{#if (removing?.indexerCount ?? 0) > 0}
						{removing?.indexerCount}
						{removing?.indexerCount === 1 ? 'indexer uses' : 'indexers use'} this proxy. Choose where
						their requests go.
					{:else}
						No indexer uses this proxy.
					{/if}
				</AlertDialog.Description>
			</AlertDialog.Header>
			{#if (removing?.indexerCount ?? 0) > 0}
				<Field.FieldGroup class="gap-2">
					<Field.Field>
						<Field.FieldLabel for="proxy-replacement">Assign its indexers to</Field.FieldLabel>
						<Select.Root type="single" bind:value={replacement}>
							<Select.Trigger id="proxy-replacement" class="w-full">
								{replacementLabel}
							</Select.Trigger>
							<Select.Content>
								{#each replacementOptions as option (option.value)}
									<Select.Item value={option.value} label={option.label} />
								{/each}
							</Select.Content>
						</Select.Root>
					</Field.Field>
				</Field.FieldGroup>
			{/if}
			<AlertDialog.Footer>
				<AlertDialog.Cancel>Cancel</AlertDialog.Cancel>
				<AlertDialog.Action onclick={confirmRemove}>Remove</AlertDialog.Action>
			</AlertDialog.Footer>
		</AlertDialog.Content>
	</AlertDialog.Root>
{/if}
