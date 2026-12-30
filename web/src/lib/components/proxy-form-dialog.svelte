<script lang="ts">
	import { createMutation, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import FieldError from '#lib/components/field-error.svelte';
	import { Button } from '#lib/components/ui/button/index.js';
	import * as Dialog from '#lib/components/ui/dialog/index.js';
	import * as Field from '#lib/components/ui/field/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Switch } from '#lib/components/ui/switch/index.js';
	import { applyError, problemError } from '#lib/problem-errors.js';
	import {
		createBody,
		draftOf,
		draftProblem,
		overrideVariable,
		patchBody,
		summary,
		type Draft,
		type Proxy
	} from '#lib/proxy.js';

	let {
		open = $bindable(false),
		proxy
	}: { open: boolean; proxy: Proxy | null } = $props();

	let draft = $state<Draft>(draftOf(null));
	let failure = $state('');
	let fieldErrors = $state<Record<string, string>>({});

	const queryClient = useQueryClient();

	// Start from the proxy being edited, or from a new one.
	$effect(() => {
		if (!open) return;
		draft = draftOf(proxy);
		failure = '';
		fieldErrors = {};
	});

	const problem = $derived(draftProblem(draft, proxy !== null));
	const note = $derived(proxy ? summary(proxy) : '');
	const overridden = $derived(proxy?.overridden ?? []);
	const nameLocked = $derived(overridden.length > 0);
	const urlLocked = $derived(overridden.includes('url'));
	const bypassLocked = $derived(overridden.includes('bypassLocal'));
	const patch = $derived(proxy ? patchBody(draft, proxy) : null);
	const nothingToSave = $derived(patch !== null && Object.keys(patch).length === 0);

	const save = createMutation(() => ({
		mutationFn: async () => {
			const { error } = proxy
			? await api.PATCH('/api/v1/proxies/{id}', {
					params: { path: { id: proxy.id } },
					body: patchBody(draft, proxy)
				})
				: await api.POST('/api/v1/proxies', { body: createBody(draft) });
			if (error) throw problemError(error);
		},
		onSuccess: async () => {
			await queryClient.invalidateQueries({ queryKey: ['proxies'] });
			await queryClient.invalidateQueries({ queryKey: ['indexers'] });
			open = false;
		},
		onError: (error) => {
			const applied = applyError(error, { fields: ['name', 'url', 'bypassLocal'] });
			fieldErrors = applied.fields;
			failure = applied.formError;
		}
	}));
</script>

<Dialog.Root bind:open>
	<Dialog.Content class="max-h-[90svh] overflow-y-auto sm:max-w-xl">
		<Dialog.Header>
			<Dialog.Title>{proxy ? `Edit ${proxy.name}` : 'New proxy'}</Dialog.Title>
			<Dialog.Description>
				A proxy for indexer traffic. Requests to local addresses skip it unless you turn that off.
			</Dialog.Description>
		</Dialog.Header>
		<form
			class="grid gap-4"
			onsubmit={(event) => {
				event.preventDefault();
				if (!problem) save.mutate();
			}}
		>
			<Field.FieldGroup class="gap-4">
				<Field.Field data-invalid={Boolean(fieldErrors.name)}>
					<Field.FieldLabel for="proxy-name">Name</Field.FieldLabel>
					<Input
						id="proxy-name"
						required
						maxlength={64}
						readonly={nameLocked}
						aria-invalid={Boolean(fieldErrors.name)}
						bind:value={draft.name}
					/>
					<FieldError message={fieldErrors.name} />
					{#if nameLocked}
						<Field.Description>
							Managed by the environment; the name cannot be changed while the proxy environment
							variables are set.
						</Field.Description>
					{/if}
				</Field.Field>
				<Field.Field data-invalid={Boolean(fieldErrors.url)}>
					<Field.FieldLabel for="proxy-url">Proxy URL</Field.FieldLabel>
					<Input
						id="proxy-url"
						type="text"
						autocomplete="off"
						class="font-mono"
						required={proxy === null}
						readonly={urlLocked}
						aria-invalid={Boolean(fieldErrors.url)}
						placeholder="socks5://user:password@proxy.example:1080"
						bind:value={draft.url}
					/>
					<FieldError message={fieldErrors.url} />
					{#if proxy && proxy.urlMustBeReentered}
						<p class="text-sm text-destructive">
							The stored URL cannot be read.
						</p>
					{:else if proxy && proxy.urlInvalid}
						<p class="text-sm text-destructive">The stored URL is not valid.</p>
					{:else if note}
						<Field.Description>
							Stored: <code>{note}</code>{#if !urlLocked}. Leave the field empty to keep it.{/if}
						</Field.Description>
					{/if}
					{#if urlLocked}
						<Field.Description>
							Set by <code>{overrideVariable('url')}</code>. Remove the variable to change it.
						</Field.Description>
					{:else}
						{#if proxy && (proxy.urlMustBeReentered || proxy.urlInvalid)}
							<Field.Description>Enter a new URL to replace it.</Field.Description>
						{/if}
						<Field.Description>
							HTTP, HTTPS, SOCKS4, SOCKS5 and SOCKS5h URLs with optional credentials.
						</Field.Description>
					{/if}
				</Field.Field>
				<Field.Field orientation="horizontal">
					<Field.Content class="gap-0.5">
						<Field.FieldLabel for="proxy-bypass-local">
							Skip the proxy for local addresses
						</Field.FieldLabel>
						<Field.Description>
							{#if bypassLocked}
								Set by <code>{overrideVariable('bypassLocal')}</code>. Remove the variable to change
								it.
							{:else}
								Local names and private, loopback or link-local addresses connect directly.
							{/if}
						</Field.Description>
					</Field.Content>
					<Switch
						id="proxy-bypass-local"
						disabled={bypassLocked}
						bind:checked={draft.bypassLocal}
					/>
				</Field.Field>
				<FieldError message={fieldErrors.bypassLocal} />
			</Field.FieldGroup>
			{#if failure}
				<p role="alert" class="text-sm text-destructive">{failure}</p>
			{/if}
			<Dialog.Footer>
				<Button type="button" variant="outline" onclick={() => (open = false)}>Cancel</Button>
				<Button type="submit" disabled={save.isPending || problem !== '' || nothingToSave}>
					Save
				</Button>
			</Dialog.Footer>
		</form>
	</Dialog.Content>
</Dialog.Root>
