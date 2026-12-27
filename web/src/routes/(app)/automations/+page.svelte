<script lang="ts">
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import {
		canEditRule,
		canToggleRule,
		ruleNextRunLabel,
		ruleTriggerLabel,
		type AiRule
	} from '#lib/automations.js';
	import AutomationFormDialog from '#lib/components/automation-form-dialog.svelte';
	import AutomationRunsDialog from '#lib/components/automation-runs-dialog.svelte';
	import NoAccess from '#lib/components/no-access.svelte';
	import * as AlertDialog from '#lib/components/ui/alert-dialog/index.js';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import { Switch } from '#lib/components/ui/switch/index.js';
	import * as Table from '#lib/components/ui/table/index.js';
	import { session } from '#lib/session.svelte.js';

	const allowed = $derived(session.can('ai:manage'));
	const userId = $derived(session.me?.user.id);

	const rules = createQuery(() => ({
		queryKey: ['ai-rules'],
		enabled: allowed,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/ai/rules');
			if (!data) throw new Error(error?.detail ?? 'The AI rules could not be loaded.');
			return data;
		}
	}));

	let editing = $state<AiRule | null>(null);
	let formOpen = $state(false);
	let formReadOnly = $state(false);
	let viewingRuns = $state<AiRule | null>(null);
	let runsOpen = $state(false);
	let removing = $state<AiRule | null>(null);
	let failure = $state('');
	let notice = $state('');

	const queryClient = useQueryClient();

	const toggle = createMutation(() => ({
		mutationFn: async (input: { rule: AiRule; enabled: boolean }) => {
			const { data, error } = await api.PATCH('/api/v1/ai/rules/{id}', {
				params: { path: { id: input.rule.id } },
				body: { enabled: input.enabled }
			});
			if (!data) {
				throw new Error(error?.detail ?? error?.title ?? 'The rule could not be updated.');
			}
			return data;
		},
		onSuccess: async () => {
			failure = '';
			notice = '';
			await queryClient.invalidateQueries({ queryKey: ['ai-rules'] });
		},
		onError: async (error) => {
			failure = error.message;
			await queryClient.invalidateQueries({ queryKey: ['ai-rules'] });
		}
	}));

	const runNow = createMutation(() => ({
		mutationFn: async (rule: AiRule) => {
			const { data, error } = await api.POST('/api/v1/ai/rules/{id}/run', {
				params: { path: { id: rule.id } }
			});
			if (!data) {
				throw new Error(error?.detail ?? error?.title ?? 'The run could not be queued.');
			}
			return data;
		},
		onSuccess: async (_run, rule) => {
			failure = '';
			notice = `Run queued for ${rule.name}.`;
			await queryClient.invalidateQueries({ queryKey: ['ai-rule-runs', rule.id] });
		},
		onError: (error) => (failure = error.message)
	}));

	const remove = createMutation(() => ({
		mutationFn: async (rule: AiRule) => {
			const { error } = await api.DELETE('/api/v1/ai/rules/{id}', {
				params: { path: { id: rule.id } }
			});
			if (error) throw new Error(error.detail ?? error.title);
		},
		onSuccess: () => {
			failure = '';
			notice = '';
		},
		onError: (error) => (failure = error.message),
		onSettled: () => queryClient.invalidateQueries({ queryKey: ['ai-rules'] })
	}));

	function openForm(rule: AiRule | null, readOnly: boolean) {
		editing = rule;
		formReadOnly = readOnly;
		formOpen = true;
	}

	function openRuns(rule: AiRule) {
		viewingRuns = rule;
		runsOpen = true;
	}

	function setEnabled(rule: AiRule, enabled: boolean) {
		if (!canToggleRule(rule, userId) || toggle.isPending) return;
		toggle.mutate({ rule, enabled });
	}
</script>

<svelte:head>
	<title>Automations · Unseenarr</title>
</svelte:head>

{#if !allowed}
	<NoAccess anyOf={['ai:manage']} />
{:else}
	<div class="flex flex-wrap items-center justify-between gap-4">
		<div>
			<h1 class="text-2xl font-semibold">Automations</h1>
			<p class="mt-1 text-sm text-muted-foreground">
				Run AI rules on a domain event or a cron schedule. Schedules use UTC.
			</p>
		</div>
		<Button onclick={() => openForm(null, false)}>Add automation</Button>
	</div>

	{#if failure}
		<p role="alert" class="mt-4 text-sm text-destructive">{failure}</p>
	{/if}
	{#if notice}
		<p role="status" class="mt-4 text-sm text-muted-foreground">{notice}</p>
	{/if}

	{#if rules.isPending}
		<p class="mt-4 text-muted-foreground">Loading…</p>
	{:else if rules.isError}
		<p role="alert" class="mt-4 text-destructive">{rules.error.message}</p>
	{:else if rules.data.length === 0}
		<p class="mt-4 text-muted-foreground">No automation yet.</p>
	{:else}
		<Table.Root class="mt-4">
			<Table.Header>
				<Table.Row>
					<Table.Head>Name</Table.Head>
					<Table.Head>Trigger</Table.Head>
					<Table.Head>Enabled</Table.Head>
					<Table.Head class="text-end">Actions</Table.Head>
				</Table.Row>
			</Table.Header>
			<Table.Body>
				{#each rules.data as rule (rule.id)}
					{@const editable = canEditRule(rule, userId)}
					<Table.Row>
						<Table.Cell>
							<span class="font-medium">{rule.name}</span>
							{#if !editable}
								<Badge variant="outline" class="ms-2">Read only</Badge>
							{/if}
							{#if !rule.enabled}
								<Badge variant="secondary" class="ms-2">Disabled</Badge>
							{/if}
						</Table.Cell>
						<Table.Cell>
							<span class="font-mono text-xs">{ruleTriggerLabel(rule)}</span>
							{#if rule.eventKind === 'schedule' && ruleNextRunLabel(rule)}
								<span class="block text-xs text-muted-foreground">{ruleNextRunLabel(rule)}</span>
							{/if}
						</Table.Cell>
						<Table.Cell>
							<Switch
								checked={rule.enabled}
								disabled={!canToggleRule(rule, userId) ||
									(toggle.isPending && toggle.variables?.rule.id === rule.id)}
								aria-label={`Enable ${rule.name}`}
								onCheckedChange={(checked) => setEnabled(rule, checked === true)}
							/>
						</Table.Cell>
						<Table.Cell>
							<div class="flex flex-wrap justify-end gap-2">
								{#if editable}
									<Button variant="outline" size="sm" onclick={() => openForm(rule, false)}>
										Edit
									</Button>
								{:else}
									<Button variant="outline" size="sm" onclick={() => openForm(rule, true)}>
										View
									</Button>
								{/if}
								<Button variant="outline" size="sm" onclick={() => openRuns(rule)}>Runs</Button>
								{#if rule.eventKind === 'schedule' && editable}
									<Button
										variant="outline"
										size="sm"
										disabled={!rule.enabled || runNow.isPending}
										onclick={() => runNow.mutate(rule)}
									>
										Run now
									</Button>
								{/if}
								<Button variant="outline" size="sm" onclick={() => (removing = rule)}>
									Delete
								</Button>
							</div>
						</Table.Cell>
					</Table.Row>
				{/each}
			</Table.Body>
		</Table.Root>
	{/if}
{/if}

<AutomationFormDialog bind:open={formOpen} rule={editing} readOnly={formReadOnly} />
<AutomationRunsDialog bind:open={runsOpen} rule={viewingRuns} />

<AlertDialog.Root open={removing !== null} onOpenChange={(open) => !open && (removing = null)}>
	<AlertDialog.Content>
		<AlertDialog.Header>
			<AlertDialog.Title>Delete this automation?</AlertDialog.Title>
			<AlertDialog.Description>
				{removing ? `“${removing.name}” and its runs are deleted.` : ''}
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
				Delete
			</AlertDialog.Action>
		</AlertDialog.Footer>
	</AlertDialog.Content>
</AlertDialog.Root>
