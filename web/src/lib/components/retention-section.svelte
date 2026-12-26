<script lang="ts">
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import FieldError from '#lib/components/field-error.svelte';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import { applyError, problemError } from '#lib/problem-errors.js';
	import { session } from '#lib/session.svelte.js';

	const manage = $derived(session.can('settings:manage'));

	const settings = createQuery(() => ({
		queryKey: ['retention-settings'],
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/settings/retention');
			if (!data) throw new Error(error?.detail ?? 'The retention settings could not be loaded.');
			return data;
		}
	}));

	let draft = $state<{
		auditLogRetentionDays: number | null;
		historyRetentionDays: number | null;
		chatRetentionDays: number | null;
	}>({
		auditLogRetentionDays: 0,
		historyRetentionDays: 0,
		chatRetentionDays: 90
	});
	let failure = $state('');
	let fieldErrors = $state<Record<string, string>>({});

	$effect(() => {
		if (settings.data) {
			draft = {
				auditLogRetentionDays: settings.data.auditLogRetentionDays,
				historyRetentionDays: settings.data.historyRetentionDays,
				chatRetentionDays: settings.data.chatRetentionDays
			};
		}
	});

	/** An emptied number input binds as `null`: it is not a change. */
	function changed(value: unknown, saved: number): value is number {
		return typeof value === 'number' && Number.isFinite(value) && value !== saved;
	}

	const dirty = $derived(
		settings.data
			? changed(draft.auditLogRetentionDays, settings.data.auditLogRetentionDays) ||
					changed(draft.historyRetentionDays, settings.data.historyRetentionDays) ||
					changed(draft.chatRetentionDays, settings.data.chatRetentionDays)
			: false
	);

	const queryClient = useQueryClient();
	const save = createMutation(() => ({
		mutationFn: async (patch: {
			auditLogRetentionDays?: number;
			historyRetentionDays?: number;
			chatRetentionDays?: number;
		}) => {
			const { error } = await api.PUT('/api/v1/settings/retention', { body: patch });
			if (error) throw problemError(error);
		},
		onSuccess: () => {
			failure = '';
			fieldErrors = {};
		},
		onError: (error) => {
			const applied = applyError(error, {
				fields: ['auditLogRetentionDays', 'historyRetentionDays', 'chatRetentionDays']
			});
			fieldErrors = applied.fields;
			failure = applied.formError;
		},
		onSettled: () => queryClient.invalidateQueries({ queryKey: ['retention-settings'] })
	}));

	function submit() {
		const current = settings.data;
		if (!current) return;
		const patch: {
			auditLogRetentionDays?: number;
			historyRetentionDays?: number;
			chatRetentionDays?: number;
		} = {};
		const audit = draft.auditLogRetentionDays;
		const history = draft.historyRetentionDays;
		const chat = draft.chatRetentionDays;
		if (changed(audit, current.auditLogRetentionDays)) patch.auditLogRetentionDays = audit;
		if (changed(history, current.historyRetentionDays)) patch.historyRetentionDays = history;
		if (changed(chat, current.chatRetentionDays)) patch.chatRetentionDays = chat;
		if (Object.keys(patch).length > 0) save.mutate(patch);
	}
</script>

<section aria-labelledby="retention-title">
	<h2 id="retention-title" class="text-lg font-semibold">Retention</h2>
	<p class="mt-1 text-sm text-muted-foreground">
		How long audit log and history rows and AI chats are kept. Zero keeps every row or chat.
		A value above zero deletes older rows or chats once a day and when this setting changes.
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
				submit();
			}}
		>
			<div class="grid gap-2">
				<Label for="retention-audit-log">Audit log rows kept for, in days</Label>
				<Input
					id="retention-audit-log"
					type="number"
					min="0"
					max="3650"
					disabled={!manage || current.overridden.includes('auditLogRetentionDays')}
					bind:value={draft.auditLogRetentionDays}
				/>
				<FieldError message={fieldErrors.auditLogRetentionDays} />
				{#if current.overridden.includes('auditLogRetentionDays')}
					<Badge variant="secondary">Set by an environment variable</Badge>
				{/if}
			</div>
			<div class="grid gap-2">
				<Label for="retention-history">History rows kept for, in days</Label>
				<Input
					id="retention-history"
					type="number"
					min="0"
					max="3650"
					disabled={!manage || current.overridden.includes('historyRetentionDays')}
					bind:value={draft.historyRetentionDays}
				/>
				<FieldError message={fieldErrors.historyRetentionDays} />
				{#if current.overridden.includes('historyRetentionDays')}
					<Badge variant="secondary">Set by an environment variable</Badge>
				{/if}
			</div>
			<div class="grid gap-2">
				<Label for="retention-chat">AI chats kept for, in days</Label>
				<Input
					id="retention-chat"
					type="number"
					min="0"
					max="3650"
					disabled={!manage || current.overridden.includes('chatRetentionDays')}
					bind:value={draft.chatRetentionDays}
				/>
				<FieldError message={fieldErrors.chatRetentionDays} />
				{#if current.overridden.includes('chatRetentionDays')}
					<Badge variant="secondary">Set by an environment variable</Badge>
				{/if}
			</div>
			{#if failure}
				<p role="alert" class="text-sm text-destructive">{failure}</p>
			{/if}
			{#if manage}
				<Button type="submit" disabled={!dirty || save.isPending}>Save</Button>
			{/if}
		</form>
	{/if}
</section>
