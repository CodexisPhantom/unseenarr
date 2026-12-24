<script lang="ts">
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import NoAccess from '#lib/components/no-access.svelte';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import * as Table from '#lib/components/ui/table/index.js';
	import { session } from '#lib/session.svelte.js';
	import { cn } from '#lib/utils.js';
	import {
		patchTaskStatus,
		taskIntervalLabel,
		taskLastRunLabel,
		taskStatusBadgeVariant,
		taskStatusLabel,
		type TaskStatus
	} from '#lib/tasks.js';

	const allowed = $derived(session.can('system:tasks'));

	const tasks = createQuery(() => ({
		queryKey: ['tasks'],
		enabled: allowed,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/tasks');
			if (!data) throw new Error(error?.detail ?? 'The tasks could not be loaded.');
			return data;
		}
	}));

	const queryClient = useQueryClient();
	const run = createMutation(() => ({
		mutationFn: async (name: string) => {
			const { data, error } = await api.POST('/api/v1/tasks/{name}/run', {
				params: { path: { name } }
			});
			if (!data) throw new Error(error?.detail ?? 'The task could not be started.');
			return data;
		},
		onSuccess: (updated: TaskStatus) => {
			queryClient.setQueryData<TaskStatus[]>(['tasks'], (current) =>
				current ? patchTaskStatus(current, updated) : current
			);
		},
		onSettled: () => queryClient.invalidateQueries({ queryKey: ['tasks'] })
	}));
</script>

<svelte:head><title>Tasks · Unseenarr</title></svelte:head>

{#if !allowed}
	<NoAccess anyOf={['system:tasks']} />
{:else}
	<h1 class="text-2xl font-semibold">Tasks</h1>
	<p class="mt-1 text-sm text-muted-foreground">
		Background jobs, when they last ran and how they ended. Run one now to skip the wait.
	</p>

	{#if tasks.isPending}
		<p class="mt-4 text-muted-foreground">Loading…</p>
	{:else if tasks.isError}
		<p class="mt-4 text-destructive" role="alert">{tasks.error.message}</p>
	{:else if tasks.data.length === 0}
		<p class="mt-4 text-muted-foreground">No tasks are registered.</p>
	{:else}
		{#if run.error}
			<p class="mt-4 text-destructive" role="alert">{run.error.message}</p>
		{/if}
		<Table.Root class="mt-4">
			<Table.Caption class="sr-only">Scheduled tasks</Table.Caption>
			<Table.Header>
				<Table.Row>
					<Table.Head>Task</Table.Head>
					<Table.Head>Interval</Table.Head>
					<Table.Head>Last run</Table.Head>
					<Table.Head>Status</Table.Head>
					<Table.Head>Detail</Table.Head>
					<Table.Head>Actions</Table.Head>
				</Table.Row>
			</Table.Header>
			<Table.Body>
				{#each tasks.data as task (task.name)}
					{@const running = task.lastStatus === 'running'}
					{@const failed = task.lastStatus === 'failed'}
					<Table.Row>
						<Table.Cell class="font-medium">{task.name}</Table.Cell>
						<Table.Cell>{taskIntervalLabel(task.intervalSeconds)}</Table.Cell>
						<Table.Cell>{taskLastRunLabel(task.lastRunAt)}</Table.Cell>
						<Table.Cell>
							<Badge variant={taskStatusBadgeVariant(task.lastStatus)}>
								{taskStatusLabel(task.lastStatus)}
							</Badge>
						</Table.Cell>
						<Table.Cell
							class={cn(
								'max-w-xs truncate',
								failed ? 'text-destructive' : 'text-muted-foreground'
							)}
							title={task.lastError ?? ''}
						>
							{task.lastError ?? ''}
						</Table.Cell>
						<Table.Cell>
							<Button
								type="button"
								size="sm"
								variant="outline"
								aria-label={running ? `${task.name} is running` : `Run ${task.name} now`}
								disabled={running || (run.isPending && run.variables === task.name)}
								onclick={() => run.mutate(task.name)}
							>
								{running ? 'Running…' : 'Run now'}
							</Button>
						</Table.Cell>
					</Table.Row>
				{/each}
			</Table.Body>
		</Table.Root>
	{/if}
{/if}
