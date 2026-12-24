<script lang="ts">
	import { untrack } from 'svelte';
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import FieldError from '#lib/components/field-error.svelte';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import { applyError, problemError } from '#lib/problem-errors.js';
	import { session } from '#lib/session.svelte.js';
	import {
		REQUEST_NUMBER_FIELDS,
		numberFieldErrors,
		requestChanges,
		requestDraftOf,
		syncDraft,
		type RequestDraft,
		type RequestSettings
	} from '#lib/settings-forms.js';

	const manage = $derived(session.can('settings:manage'));

	const settings = createQuery(() => ({
		queryKey: ['request-settings'],
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/settings/requests');
			if (!data) throw new Error(error?.detail ?? 'The request settings could not be loaded.');
			return data;
		}
	}));

	let draft = $state<RequestDraft>({ maxOpenPerUser: 20, expiryDays: 7 });
	let loaded: RequestSettings | null = null;
	let failure = $state('');
	let fieldErrors = $state<Record<string, string>>({});

	$effect(() => {
		const data = settings.data;
		if (!data) return;
		draft = untrack(() => syncDraft(draft, loaded, data, requestDraftOf, requestChanges));
		loaded = data;
	});

	const missingFields = $derived(settings.data ? numberFieldErrors(draft, REQUEST_NUMBER_FIELDS) : {});
	const hasEmptyNumber = $derived(Object.keys(missingFields).length > 0);
	const body = $derived(settings.data ? requestChanges(draft, settings.data) : {});
	const dirty = $derived(Object.keys(body).length > 0);

	const queryClient = useQueryClient();
	const save = createMutation(() => ({
		mutationFn: async (patch: { maxOpenPerUser?: number; expiryDays?: number }) => {
			const { data, error } = await api.PUT('/api/v1/settings/requests', { body: patch });
			if (error) throw problemError(error);
			return data;
		},
		onSuccess: (saved) => {
			if (saved) {
				draft = requestDraftOf(saved);
				loaded = saved;
			}
			failure = '';
			fieldErrors = {};
		},
		onError: (error) => {
			const applied = applyError(error, { fields: REQUEST_NUMBER_FIELDS });
			fieldErrors = applied.fields;
			failure = applied.formError;
		},
		onSettled: () => queryClient.invalidateQueries({ queryKey: ['request-settings'] })
	}));
</script>

<section aria-labelledby="requests-settings-title">
	<h2 id="requests-settings-title" class="text-lg font-semibold">Requests</h2>
	<p class="mt-1 text-sm text-muted-foreground">
		Defaults for every library. A library's request limits override both values when set.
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
				if (!dirty || hasEmptyNumber || save.isPending) return;
				save.mutate(body);
			}}
		>
			<div class="grid gap-2">
				<Label for="requests-max-open">Open requests per user, per library</Label>
				<Input
					id="requests-max-open"
					type="number"
					step="1"
					min="0"
					max="1000000"
					class="w-32 tabular-nums"
					disabled={!manage || current.overridden.includes('maxOpenPerUser')}
					bind:value={draft.maxOpenPerUser}
				/>
				<FieldError message={fieldErrors.maxOpenPerUser ?? missingFields.maxOpenPerUser} />
				<p class="text-xs text-muted-foreground">Zero is unlimited.</p>
				{#if current.overridden.includes('maxOpenPerUser')}
					<Badge variant="secondary" class="w-fit">Set by an environment variable</Badge>
				{/if}
			</div>
			<div class="grid gap-2">
				<Label for="requests-expiry">Request expiry, in days</Label>
				<Input
					id="requests-expiry"
					type="number"
					step="1"
					min="0"
					max="3650"
					class="w-32 tabular-nums"
					disabled={!manage || current.overridden.includes('expiryDays')}
					bind:value={draft.expiryDays}
				/>
				<FieldError message={fieldErrors.expiryDays ?? missingFields.expiryDays} />
				<p class="text-xs text-muted-foreground">
					Applied when a request is created. Zero means requests never expire.
				</p>
				{#if current.overridden.includes('expiryDays')}
					<Badge variant="secondary" class="w-fit">Set by an environment variable</Badge>
				{/if}
			</div>
			{#if failure}
				<p role="alert" class="text-sm text-destructive">{failure}</p>
			{/if}
			{#if manage}
				<Button type="submit" class="w-fit" disabled={!dirty || hasEmptyNumber || save.isPending}>
					Save
				</Button>
			{/if}
		</form>
	{/if}
</section>
