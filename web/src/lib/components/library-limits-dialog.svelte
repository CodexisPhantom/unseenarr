<script lang="ts">
	import { untrack } from 'svelte';
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import FieldError from '#lib/components/field-error.svelte';
	import { Button } from '#lib/components/ui/button/index.js';
	import { Checkbox } from '#lib/components/ui/checkbox/index.js';
	import * as Dialog from '#lib/components/ui/dialog/index.js';
	import * as Field from '#lib/components/ui/field/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import type { components } from '#lib/api/schema.js';
	import { applyError, problemError } from '#lib/problem-errors.js';

	type Library = components['schemas']['Library'];
	type LibraryRequestLimits = components['schemas']['LibraryRequestLimits'];

	type Patch = {
		maxOpenPerUser?: number | null;
		expiryDays?: number | null;
	};

	let {
		open = $bindable(false),
		library
	}: { open: boolean; library: Library | null } = $props();

	const limits = createQuery(() => ({
		queryKey: ['library-request-limits', library?.id],
		enabled: open && library !== null,
		retry: false,
		queryFn: async () => {
			if (!library) throw new Error('No library selected.');
			const { data, error } = await api.GET('/api/v1/libraries/{id}/request-limits', {
				params: { path: { id: library.id } }
			});
			if (!data) throw new Error(error?.detail ?? 'The request limits could not be loaded.');
			return data;
		}
	}));

	let useDefaultMax = $state(true);
	let useDefaultExpiry = $state(true);
	let maxOpenPerUser = $state<number | null>(20);
	let expiryDays = $state<number | null>(7);
	let loaded: LibraryRequestLimits | null = null;
	let shownId: number | null = null;
	let failure = $state('');
	let fieldErrors = $state<Record<string, string>>({});

	$effect(() => {
		const id = open && library ? library.id : null;
		const data = limits.data;
		if (id === null) {
			shownId = null;
			loaded = null;
			return;
		}
		if (shownId !== id) {
			shownId = id;
			loaded = null;
		}
		if (!data || loaded === data) return;
		untrack(() => {
			if (loaded === null) {
				useDefaultMax = data.maxOpenPerUser === null;
				useDefaultExpiry = data.expiryDays === null;
				maxOpenPerUser = data.maxOpenPerUser ?? data.globalMaxOpenPerUser;
				expiryDays = data.expiryDays ?? data.globalExpiryDays;
				failure = '';
				fieldErrors = {};
			} else {
				if (useDefaultMax) maxOpenPerUser = data.globalMaxOpenPerUser;
				if (useDefaultExpiry) expiryDays = data.globalExpiryDays;
			}
			loaded = data;
		});
	});

	function clearFieldError(field: 'maxOpenPerUser' | 'expiryDays') {
		if (fieldErrors[field] === undefined) return;
		const next = { ...fieldErrors };
		delete next[field];
		fieldErrors = next;
	}

	const invalidMax = $derived(
		!useDefaultMax && (typeof maxOpenPerUser !== 'number' || !Number.isFinite(maxOpenPerUser))
	);
	const invalidExpiry = $derived(
		!useDefaultExpiry && (typeof expiryDays !== 'number' || !Number.isFinite(expiryDays))
	);
	const hasInvalidNumber = $derived(invalidMax || invalidExpiry);

	const patch = $derived.by(() => {
		const current = limits.data;
		const body: Patch = {};
		if (!current) return body;
		if (useDefaultMax) {
			if (current.maxOpenPerUser !== null) body.maxOpenPerUser = null;
		} else if (
			!invalidMax &&
			typeof maxOpenPerUser === 'number' &&
			current.maxOpenPerUser !== maxOpenPerUser
		) {
			body.maxOpenPerUser = maxOpenPerUser;
		}
		if (useDefaultExpiry) {
			if (current.expiryDays !== null) body.expiryDays = null;
		} else if (
			!invalidExpiry &&
			typeof expiryDays === 'number' &&
			current.expiryDays !== expiryDays
		) {
			body.expiryDays = expiryDays;
		}
		return body;
	});
	const dirty = $derived(Object.keys(patch).length > 0);

	const queryClient = useQueryClient();
	const save = createMutation(() => ({
		mutationFn: async ({ id, body }: { id: number; body: Patch }) => {
			const { data, error } = await api.PUT('/api/v1/libraries/{id}/request-limits', {
				params: { path: { id } },
				body
			});
			if (error) throw problemError(error);
			return data;
		},
		onSuccess: async (_data, variables) => {
			failure = '';
			fieldErrors = {};
			await queryClient.invalidateQueries({
				queryKey: ['library-request-limits', variables.id]
			});
			if (library?.id === variables.id) open = false;
		},
		onError: (error) => {
			const applied = applyError(error, { fields: ['maxOpenPerUser', 'expiryDays'] });
			fieldErrors = applied.fields;
			failure = applied.formError;
		}
	}));
</script>

<Dialog.Root bind:open>
	<Dialog.Content class="sm:max-w-lg">
		<Dialog.Header>
			<Dialog.Title>Request limits for {library?.name ?? 'library'}</Dialog.Title>
			<Dialog.Description>
				Set open-request limits for this library only. Leave a field on the global default to
				use the values under Settings, Requests.
			</Dialog.Description>
		</Dialog.Header>

		{#if limits.isPending}
			<p class="text-sm text-muted-foreground">Loading…</p>
		{:else if limits.isError}
			<p class="text-sm text-destructive">{limits.error.message}</p>
		{:else if limits.data}
			{@const current = limits.data}
			<form
				class="grid gap-4"
				onsubmit={(event) => {
					event.preventDefault();
					if (!dirty || hasInvalidNumber || save.isPending || !library) return;
					save.mutate({ id: library.id, body: patch });
				}}
			>
				<Field.FieldGroup class="gap-4">
					<Field.Field
						data-invalid={Boolean(
							fieldErrors.maxOpenPerUser ?? (invalidMax ? 'Enter a number.' : undefined)
						)}
					>
						<Field.FieldLabel for="library-max-open">
							Open requests per user
						</Field.FieldLabel>
						{#if useDefaultMax}
							<Input
								id="library-max-open"
								type="number"
								value={current.globalMaxOpenPerUser}
								class="w-32 tabular-nums"
								disabled
							/>
						{:else}
							<Input
								id="library-max-open"
								type="number"
								step="1"
								min="0"
								max="1000000"
								class="w-32 tabular-nums"
								aria-invalid={invalidMax}
								bind:value={maxOpenPerUser}
								oninput={() => clearFieldError('maxOpenPerUser')}
							/>
						{/if}
						<FieldError
							message={fieldErrors.maxOpenPerUser ?? (invalidMax ? 'Enter a number.' : undefined)}
						/>
						<Label class="gap-2 font-normal">
							<Checkbox
								aria-label="Use the global default for open requests"
								checked={useDefaultMax}
								onCheckedChange={(on) => {
									useDefaultMax = on === true;
									clearFieldError('maxOpenPerUser');
								}}
								disabled={save.isPending}
							/>
							Use the global default
						</Label>
						<Field.FieldDescription>
							Zero is unlimited. The global setting is {current.globalMaxOpenPerUser}.
						</Field.FieldDescription>
					</Field.Field>

					<Field.Field
						data-invalid={Boolean(
							fieldErrors.expiryDays ?? (invalidExpiry ? 'Enter a number.' : undefined)
						)}
					>
						<Field.FieldLabel for="library-expiry">Request expiry, in days</Field.FieldLabel>
						{#if useDefaultExpiry}
							<Input
								id="library-expiry"
								type="number"
								value={current.globalExpiryDays}
								class="w-32 tabular-nums"
								disabled
							/>
						{:else}
							<Input
								id="library-expiry"
								type="number"
								step="1"
								min="0"
								max="3650"
								class="w-32 tabular-nums"
								aria-invalid={invalidExpiry}
								bind:value={expiryDays}
								oninput={() => clearFieldError('expiryDays')}
							/>
						{/if}
						<FieldError
							message={fieldErrors.expiryDays ?? (invalidExpiry ? 'Enter a number.' : undefined)}
						/>
						<Label class="gap-2 font-normal">
							<Checkbox
								aria-label="Use the global default for request expiry"
								checked={useDefaultExpiry}
								onCheckedChange={(on) => {
									useDefaultExpiry = on === true;
									clearFieldError('expiryDays');
								}}
								disabled={save.isPending}
							/>
							Use the global default
						</Label>
						<Field.FieldDescription>
							Applied when a request is created. Zero means requests never expire. The global
							setting is {current.globalExpiryDays} days.
						</Field.FieldDescription>
					</Field.Field>
				</Field.FieldGroup>

				{#if failure}
					<p role="alert" class="text-sm text-destructive">{failure}</p>
				{/if}

				<Dialog.Footer>
					<Button type="button" variant="outline" onclick={() => (open = false)}>Cancel</Button>
					<Button type="submit" disabled={!dirty || hasInvalidNumber || save.isPending}>
						Save
					</Button>
				</Dialog.Footer>
			</form>
		{:else}
			<p class="text-sm text-destructive">The request limits could not be loaded.</p>
		{/if}
	</Dialog.Content>
</Dialog.Root>
