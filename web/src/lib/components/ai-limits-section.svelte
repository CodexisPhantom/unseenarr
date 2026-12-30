<script lang="ts">
	import { untrack } from 'svelte';
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import FieldError from '#lib/components/field-error.svelte';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import * as Field from '#lib/components/ui/field/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { applyError, problemError } from '#lib/problem-errors.js';
	import { session } from '#lib/session.svelte.js';
	import {
		AI_NUMBER_FIELDS,
		aiChanges,
		aiDraftOf,
		numberFieldErrors,
		syncDraft,
		type AiDraft,
		type AiSettings
	} from '#lib/settings-forms.js';

	const manage = $derived(session.can('settings:manage'));

	const settings = createQuery(() => ({
		queryKey: ['ai-settings'],
		retry: false,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/settings/ai');
			if (!data) throw new Error(error?.detail ?? 'The AI limits could not be loaded.');
			return data;
		}
	}));

	let draft = $state<AiDraft>({
		dailyTokenCap: 1_000_000,
		providerTimeoutSeconds: 60,
		maxToolIterations: 8,
		maxToolCallsPerTurn: 16,
		maxTokensPerTurn: 250_000
	});
	let loaded: AiSettings | null = null;
	let failure = $state('');
	let fieldErrors = $state<Record<string, string>>({});

	$effect(() => {
		const data = settings.data;
		if (!data) return;
		draft = untrack(() => syncDraft(draft, loaded, data, aiDraftOf, aiChanges));
		loaded = data;
	});

	const missingFields = $derived(settings.data ? numberFieldErrors(draft, AI_NUMBER_FIELDS) : {});
	const hasEmptyNumber = $derived(Object.keys(missingFields).length > 0);
	const body = $derived(settings.data ? aiChanges(draft, settings.data) : {});
	const dirty = $derived(Object.keys(body).length > 0);

	function mergeSaved(current: AiDraft, submitted: AiDraft, saved: AiSettings): AiDraft {
		const next = aiDraftOf(saved);
		for (const field of AI_NUMBER_FIELDS) {
			if (current[field] !== submitted[field]) next[field] = current[field];
		}
		return next;
	}

	const queryClient = useQueryClient();
	const save = createMutation(() => ({
		mutationFn: async (input: {
			patch: {
				dailyTokenCap?: number;
				providerTimeoutSeconds?: number;
				maxToolIterations?: number;
				maxToolCallsPerTurn?: number;
				maxTokensPerTurn?: number;
			};
			submitted: AiDraft;
		}) => {
			const { data, error } = await api.PUT('/api/v1/settings/ai', {
				body: input.patch
			});
			if (error) throw problemError(error);
			return { saved: data, submitted: input.submitted };
		},
		onSuccess: ({ saved, submitted }) => {
			if (saved) {
				draft = mergeSaved(draft, submitted, saved);
				loaded = saved;
			}
			failure = '';
			fieldErrors = {};
		},
		onError: (error) => {
			const applied = applyError(error, { fields: AI_NUMBER_FIELDS });
			fieldErrors = applied.fields;
			failure = applied.formError;
		},
		onSettled: () => queryClient.invalidateQueries({ queryKey: ['ai-settings'] })
	}));
</script>

<section aria-labelledby="ai-limits-title">
	<h2 id="ai-limits-title" class="text-lg font-semibold">AI limits</h2>
	<p class="mt-1 text-sm text-muted-foreground">
		Budgets and turn limits for every assistant chat and automation rule. A daily token cap of zero
		is unlimited.
	</p>

	{#if settings.isPending}
		<p class="mt-4 text-muted-foreground">Loading…</p>
	{:else if settings.isError}
		<p class="mt-4 text-destructive">{settings.error.message}</p>
	{:else}
		{@const current = settings.data}
		<form
			class="mt-4 max-w-xl"
			onsubmit={(event) => {
				event.preventDefault();
				if (!dirty || hasEmptyNumber || save.isPending) return;
				save.mutate({ patch: body, submitted: { ...draft } });
			}}
		>
			<Field.FieldGroup class="gap-4">
				<Field.Field
					data-invalid={Boolean(fieldErrors.dailyTokenCap ?? missingFields.dailyTokenCap)}
				>
					<Field.FieldLabel for="ai-daily-token-cap">Daily token cap</Field.FieldLabel>
					<Input
						id="ai-daily-token-cap"
						type="number"
						step="1"
						min="0"
						max="100000000"
						class="w-40 tabular-nums"
						aria-invalid={Boolean(fieldErrors.dailyTokenCap ?? missingFields.dailyTokenCap)}
						disabled={!manage || current.overridden.includes('dailyTokenCap')}
						bind:value={draft.dailyTokenCap}
					/>
					<FieldError message={fieldErrors.dailyTokenCap ?? missingFields.dailyTokenCap} />
					<Field.Description>
						Tokens across all AI turns each UTC day. Zero means unlimited.
					</Field.Description>
					{#if current.overridden.includes('dailyTokenCap')}
						<Badge variant="secondary" class="w-fit">Set by an environment variable</Badge>
					{/if}
				</Field.Field>
				<Field.Field
					data-invalid={Boolean(
						fieldErrors.providerTimeoutSeconds ?? missingFields.providerTimeoutSeconds
					)}
				>
					<Field.FieldLabel for="ai-provider-timeout">
						Provider timeout, in seconds
					</Field.FieldLabel>
					<Input
						id="ai-provider-timeout"
						type="number"
						step="1"
						min="1"
						max="300"
						class="w-40 tabular-nums"
						aria-invalid={Boolean(
							fieldErrors.providerTimeoutSeconds ?? missingFields.providerTimeoutSeconds
						)}
						disabled={!manage || current.overridden.includes('providerTimeoutSeconds')}
						bind:value={draft.providerTimeoutSeconds}
					/>
					<FieldError
						message={fieldErrors.providerTimeoutSeconds ?? missingFields.providerTimeoutSeconds}
					/>
					<Field.Description>Longest a single provider call may take.</Field.Description>
					{#if current.overridden.includes('providerTimeoutSeconds')}
						<Badge variant="secondary" class="w-fit">Set by an environment variable</Badge>
					{/if}
				</Field.Field>
				<Field.Field
					data-invalid={Boolean(fieldErrors.maxToolIterations ?? missingFields.maxToolIterations)}
				>
					<Field.FieldLabel for="ai-max-tool-iterations">
						Tool iterations per turn
					</Field.FieldLabel>
					<Input
						id="ai-max-tool-iterations"
						type="number"
						step="1"
						min="1"
						max="32"
						class="w-40 tabular-nums"
						aria-invalid={Boolean(
							fieldErrors.maxToolIterations ?? missingFields.maxToolIterations
						)}
						disabled={!manage || current.overridden.includes('maxToolIterations')}
						bind:value={draft.maxToolIterations}
					/>
					<FieldError
						message={fieldErrors.maxToolIterations ?? missingFields.maxToolIterations}
					/>
					<Field.Description>
						Most tool rounds in one turn. After this many, the final request offers no tools.
					</Field.Description>
					{#if current.overridden.includes('maxToolIterations')}
						<Badge variant="secondary" class="w-fit">Set by an environment variable</Badge>
					{/if}
				</Field.Field>
				<Field.Field
					data-invalid={Boolean(
						fieldErrors.maxToolCallsPerTurn ?? missingFields.maxToolCallsPerTurn
					)}
				>
					<Field.FieldLabel for="ai-max-tool-calls">Tool calls per turn</Field.FieldLabel>
					<Input
						id="ai-max-tool-calls"
						type="number"
						step="1"
						min="1"
						max="64"
						class="w-40 tabular-nums"
						aria-invalid={Boolean(
							fieldErrors.maxToolCallsPerTurn ?? missingFields.maxToolCallsPerTurn
						)}
						disabled={!manage || current.overridden.includes('maxToolCallsPerTurn')}
						bind:value={draft.maxToolCallsPerTurn}
					/>
					<FieldError
						message={fieldErrors.maxToolCallsPerTurn ?? missingFields.maxToolCallsPerTurn}
					/>
					<Field.Description>Most tool calls in one turn.</Field.Description>
					{#if current.overridden.includes('maxToolCallsPerTurn')}
						<Badge variant="secondary" class="w-fit">Set by an environment variable</Badge>
					{/if}
				</Field.Field>
				<Field.Field
					data-invalid={Boolean(fieldErrors.maxTokensPerTurn ?? missingFields.maxTokensPerTurn)}
				>
					<Field.FieldLabel for="ai-max-tokens">Tokens per turn</Field.FieldLabel>
					<Input
						id="ai-max-tokens"
						type="number"
						step="1"
						min="1"
						max="10000000"
						class="w-40 tabular-nums"
						aria-invalid={Boolean(
							fieldErrors.maxTokensPerTurn ?? missingFields.maxTokensPerTurn
						)}
						disabled={!manage || current.overridden.includes('maxTokensPerTurn')}
						bind:value={draft.maxTokensPerTurn}
					/>
					<FieldError
						message={fieldErrors.maxTokensPerTurn ?? missingFields.maxTokensPerTurn}
					/>
					<Field.Description>Most tokens in one turn.</Field.Description>
					{#if current.overridden.includes('maxTokensPerTurn')}
						<Badge variant="secondary" class="w-fit">Set by an environment variable</Badge>
					{/if}
				</Field.Field>
			</Field.FieldGroup>
			{#if failure}
				<p role="alert" class="mt-4 text-sm text-destructive">{failure}</p>
			{/if}
			{#if manage}
				<Button type="submit" class="mt-4" disabled={!dirty || hasEmptyNumber || save.isPending}>
					Save
				</Button>
			{/if}
		</form>
	{/if}
</section>
