<script lang="ts">
	import { createQuery } from '@tanstack/svelte-query';
	import { resolve } from '$app/paths';
	import { api } from '#lib/api/client.js';
	import {
		canEditRule,
		runStatusLabel,
		runStatusVariant,
		runTime,
		type AiRule
	} from '#lib/automations.js';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import * as Dialog from '#lib/components/ui/dialog/index.js';
	import { session } from '#lib/session.svelte.js';

	let {
		open = $bindable(false),
		rule
	}: { open: boolean; rule: AiRule | null } = $props();

	const runs = createQuery(() => ({
		queryKey: ['ai-rule-runs', rule?.id],
		enabled: open && rule !== null,
		queryFn: async () => {
			if (!rule) throw new Error('No rule selected.');
			const { data, error } = await api.GET('/api/v1/ai/rules/{id}/runs', {
				params: { path: { id: rule.id } }
			});
			if (!data) throw new Error(error?.detail ?? 'The runs could not be loaded.');
			return data;
		}
	}));

	const canOpenThread = $derived(
		rule !== null && canEditRule(rule, session.me?.user.id) && session.can('ai:chat')
	);
</script>

<Dialog.Root bind:open>
	<Dialog.Content class="max-h-[90svh] overflow-y-auto sm:max-w-3xl">
		<Dialog.Header>
			<Dialog.Title>Runs{rule ? `: ${rule.name}` : ''}</Dialog.Title>
			<Dialog.Description>
				Each run shows its status, time and any output, error or skip reason.
			</Dialog.Description>
		</Dialog.Header>

		{#if runs.isPending}
			<p class="text-sm text-muted-foreground">Loading runs…</p>
		{:else if runs.isError}
			<p role="alert" class="text-sm text-destructive">{runs.error.message}</p>
		{:else if runs.data.length === 0}
			<p class="text-sm text-muted-foreground">No runs yet.</p>
		{:else}
			<div class="flex flex-col gap-3">
				{#each runs.data as run (run.id)}
					<article class="flex flex-col gap-2 rounded-lg border p-3 text-sm">
						<header class="flex flex-wrap items-center justify-between gap-2">
							<div class="flex flex-wrap items-center gap-2">
								<Badge variant={runStatusVariant(run.status)}>{runStatusLabel(run.status)}</Badge>
								<time class="text-xs text-muted-foreground" datetime={run.startedAt ?? run.dueAt}>
									{runTime(run)}
								</time>
							</div>
							{#if run.threadId != null && canOpenThread}
								<a
									class="text-xs font-medium underline underline-offset-4"
									href={`${resolve('assistant')}?thread=${run.threadId}`}
								>
									Open Assistant thread
								</a>
							{/if}
						</header>
						{#if run.output}
							<div class="flex flex-col gap-1">
								<p class="text-xs font-medium text-muted-foreground">Output</p>
								<p class="whitespace-pre-wrap break-words">{run.output}</p>
							</div>
						{/if}
						{#if run.error}
							<div class="flex flex-col gap-1">
								<p class="text-xs font-medium text-muted-foreground">Error</p>
								<p class="text-destructive">{run.error}</p>
							</div>
						{/if}
						{#if run.reason}
							<div class="flex flex-col gap-1">
								<p class="text-xs font-medium text-muted-foreground">Skip reason</p>
								<p>{run.reason}</p>
							</div>
						{/if}
					</article>
				{/each}
			</div>
		{/if}
	</Dialog.Content>
</Dialog.Root>
