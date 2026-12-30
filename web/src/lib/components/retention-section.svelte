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
		RETENTION_NUMBER_FIELDS,
		numberFieldErrors,
		retentionChanges,
		retentionDraftOf,
		syncDraft,
		type RetentionDraft,
		type RetentionSettings
	} from '#lib/settings-forms.js';

	const manage = $derived(session.can('settings:manage'));

	const settings = createQuery(() => ({
		queryKey: ['retention-settings'],
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/settings/retention');
			if (!data) throw new Error(error?.detail ?? 'The retention settings could not be loaded.');
			return data;
		}
	}));

	let draft = $state<RetentionDraft>({
		auditLogRetentionDays: 0,
		historyRetentionDays: 0,
		indexerHistoryRetentionDays: 0,
		chatRetentionDays: 90,
		eventsRetentionDays: 0,
		ruleRunRetentionDays: 0
	});
	let loaded: RetentionSettings | null = null;
	let failure = $state('');
	let fieldErrors = $state<Record<string, string>>({});

	$effect(() => {
		const data = settings.data;
		if (!data) return;
		draft = untrack(() => syncDraft(draft, loaded, data, retentionDraftOf, retentionChanges));
		loaded = data;
	});

	const missingFields = $derived(
		settings.data ? numberFieldErrors(draft, RETENTION_NUMBER_FIELDS) : {}
	);
	const hasEmptyNumber = $derived(Object.keys(missingFields).length > 0);
	const body = $derived(settings.data ? retentionChanges(draft, settings.data) : {});
	const dirty = $derived(Object.keys(body).length > 0);

	const queryClient = useQueryClient();
	const save = createMutation(() => ({
		mutationFn: async (patch: {
			auditLogRetentionDays?: number;
			historyRetentionDays?: number;
			indexerHistoryRetentionDays?: number;
			chatRetentionDays?: number;
			eventsRetentionDays?: number;
			ruleRunRetentionDays?: number;
		}) => {
			const { data, error } = await api.PUT('/api/v1/settings/retention', { body: patch });
			if (error) throw problemError(error);
			return data;
		},
		onSuccess: (saved) => {
			if (saved) {
				draft = retentionDraftOf(saved);
				loaded = saved;
			}
			failure = '';
			fieldErrors = {};
		},
		onError: (error) => {
			const applied = applyError(error, {
				fields: RETENTION_NUMBER_FIELDS
			});
			fieldErrors = applied.fields;
			failure = applied.formError;
		},
		onSettled: () => queryClient.invalidateQueries({ queryKey: ['retention-settings'] })
	}));
</script>

<section aria-labelledby="retention-title">
	<h2 id="retention-title" class="text-lg font-semibold">Retention</h2>
	<p class="mt-1 text-sm text-muted-foreground">
		How long audit log rows, history rows, indexer history rows, AI chats, events and AI rule runs
		are kept. Zero keeps every row or chat. A value above zero deletes older rows or chats once a
		day and when this setting changes. Pending and running AI rule runs are never deleted.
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
				save.mutate(body);
			}}
		>
			<Field.FieldGroup class="gap-4">
				<Field.Field
					data-invalid={Boolean(
						fieldErrors.auditLogRetentionDays ?? missingFields.auditLogRetentionDays
					)}
				>
					<Field.FieldLabel for="retention-audit-log">
						Audit log rows kept for, in days
					</Field.FieldLabel>
					<Input
						id="retention-audit-log"
						type="number"
						min="0"
						max="3650"
						aria-invalid={Boolean(
							fieldErrors.auditLogRetentionDays ?? missingFields.auditLogRetentionDays
						)}
						disabled={!manage || current.overridden.includes('auditLogRetentionDays')}
						bind:value={draft.auditLogRetentionDays}
					/>
					<FieldError
						message={fieldErrors.auditLogRetentionDays ?? missingFields.auditLogRetentionDays}
					/>
					{#if current.overridden.includes('auditLogRetentionDays')}
						<Badge variant="secondary">Set by an environment variable</Badge>
					{/if}
				</Field.Field>
				<Field.Field
					data-invalid={Boolean(
						fieldErrors.historyRetentionDays ?? missingFields.historyRetentionDays
					)}
				>
					<Field.FieldLabel for="retention-history">
						History rows kept for, in days
					</Field.FieldLabel>
					<Input
						id="retention-history"
						type="number"
						min="0"
						max="3650"
						aria-invalid={Boolean(
							fieldErrors.historyRetentionDays ?? missingFields.historyRetentionDays
						)}
						disabled={!manage || current.overridden.includes('historyRetentionDays')}
						bind:value={draft.historyRetentionDays}
					/>
					<FieldError
						message={fieldErrors.historyRetentionDays ?? missingFields.historyRetentionDays}
					/>
					{#if current.overridden.includes('historyRetentionDays')}
						<Badge variant="secondary">Set by an environment variable</Badge>
					{/if}
				</Field.Field>
				<Field.Field
					data-invalid={Boolean(
						fieldErrors.indexerHistoryRetentionDays ??
							missingFields.indexerHistoryRetentionDays
					)}
				>
					<Field.FieldLabel for="retention-indexer-history">
						Indexer history rows kept for, in days
					</Field.FieldLabel>
					<Input
						id="retention-indexer-history"
						type="number"
						min="0"
						max="3650"
						aria-invalid={Boolean(
							fieldErrors.indexerHistoryRetentionDays ??
								missingFields.indexerHistoryRetentionDays
						)}
						disabled={!manage || current.overridden.includes('indexerHistoryRetentionDays')}
						bind:value={draft.indexerHistoryRetentionDays}
					/>
					<FieldError
						message={fieldErrors.indexerHistoryRetentionDays ??
							missingFields.indexerHistoryRetentionDays}
					/>
					{#if current.overridden.includes('indexerHistoryRetentionDays')}
						<Badge variant="secondary">Set by an environment variable</Badge>
					{/if}
				</Field.Field>
				<Field.Field
					data-invalid={Boolean(
						fieldErrors.chatRetentionDays ?? missingFields.chatRetentionDays
					)}
				>
					<Field.FieldLabel for="retention-chat">AI chats kept for, in days</Field.FieldLabel>
					<Input
						id="retention-chat"
						type="number"
						min="0"
						max="3650"
						aria-invalid={Boolean(
							fieldErrors.chatRetentionDays ?? missingFields.chatRetentionDays
						)}
						disabled={!manage || current.overridden.includes('chatRetentionDays')}
						bind:value={draft.chatRetentionDays}
					/>
					<FieldError
						message={fieldErrors.chatRetentionDays ?? missingFields.chatRetentionDays}
					/>
					{#if current.overridden.includes('chatRetentionDays')}
						<Badge variant="secondary">Set by an environment variable</Badge>
					{/if}
				</Field.Field>
				<Field.Field
					data-invalid={Boolean(
						fieldErrors.eventsRetentionDays ?? missingFields.eventsRetentionDays
					)}
				>
					<Field.FieldLabel for="retention-events">Events kept for, in days</Field.FieldLabel>
					<Input
						id="retention-events"
						type="number"
						min="0"
						max="3650"
						aria-invalid={Boolean(
							fieldErrors.eventsRetentionDays ?? missingFields.eventsRetentionDays
						)}
						disabled={!manage || current.overridden.includes('eventsRetentionDays')}
						bind:value={draft.eventsRetentionDays}
					/>
					<FieldError
						message={fieldErrors.eventsRetentionDays ?? missingFields.eventsRetentionDays}
					/>
					{#if current.overridden.includes('eventsRetentionDays')}
						<Badge variant="secondary">Set by an environment variable</Badge>
					{/if}
				</Field.Field>
				<Field.Field
					data-invalid={Boolean(
						fieldErrors.ruleRunRetentionDays ?? missingFields.ruleRunRetentionDays
					)}
				>
					<Field.FieldLabel for="retention-rule-runs">
						AI rule runs kept for, in days
					</Field.FieldLabel>
					<Input
						id="retention-rule-runs"
						type="number"
						min="0"
						max="3650"
						aria-invalid={Boolean(
							fieldErrors.ruleRunRetentionDays ?? missingFields.ruleRunRetentionDays
						)}
						disabled={!manage || current.overridden.includes('ruleRunRetentionDays')}
						bind:value={draft.ruleRunRetentionDays}
					/>
					<FieldError
						message={fieldErrors.ruleRunRetentionDays ?? missingFields.ruleRunRetentionDays}
					/>
					{#if current.overridden.includes('ruleRunRetentionDays')}
						<Badge variant="secondary">Set by an environment variable</Badge>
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
