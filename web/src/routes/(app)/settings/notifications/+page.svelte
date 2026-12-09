<script lang="ts">
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import NoAccess from '#lib/components/no-access.svelte';
	import NotificationFormDialog from '#lib/components/notification-form-dialog.svelte';
	import * as AlertDialog from '#lib/components/ui/alert-dialog/index.js';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import * as Table from '#lib/components/ui/table/index.js';
	import {
		eventLabel,
		kindLabel,
		testButton,
		testQueuedMessage,
		type NotificationTarget
	} from '#lib/notifications.js';
	import { SvelteSet } from 'svelte/reactivity';
	import { session } from '#lib/session.svelte.js';

	const read = $derived(session.can('settings:read'));
	const manage = $derived(session.can('settings:manage'));

	const targets = createQuery(() => ({
		queryKey: ['notifications'],
		enabled: read,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/settings/notifications');
			if (!data) throw new Error(error?.detail ?? 'The notification targets could not be loaded.');
			return data;
		}
	}));

	let editing = $state<NotificationTarget | null>(null);
	let formOpen = $state(false);
	let removing = $state<NotificationTarget | null>(null);
	let failure = $state('');
	let notice = $state('');
	let testingIds = new SvelteSet<number>();

	const queryClient = useQueryClient();
	const remove = createMutation(() => ({
		mutationFn: async (target: NotificationTarget) => {
			const { error } = await api.DELETE('/api/v1/settings/notifications/{id}', {
				params: { path: { id: target.id } }
			});
			if (error) throw new Error(error.detail ?? error.title);
		},
		onSuccess: () => {
			failure = '';
			notice = '';
		},
		onError: (error) => (failure = error.message),
		onSettled: () => queryClient.invalidateQueries({ queryKey: ['notifications'] })
	}));
	const test = createMutation(() => ({
		mutationFn: async (target: NotificationTarget) => {
			const { error } = await api.POST('/api/v1/settings/notifications/{id}/test', {
				params: { path: { id: target.id } }
			});
			if (error) throw new Error(error.detail ?? error.title);
		},
		onMutate: (target) => {
			failure = '';
			notice = '';
			testingIds.add(target.id);
		},
		onSuccess: (_data, target) => (notice = testQueuedMessage(target.name)),
		onError: (error) => {
			notice = '';
			failure = error.message;
		},
		onSettled: (_data, _error, target) => {
			testingIds.delete(target.id);
		}
	}));

	function openForm(target: NotificationTarget | null) {
		editing = target;
		formOpen = true;
	}
</script>

<svelte:head>
	<title>Notifications · Unseenarr</title>
</svelte:head>

{#if !read}
	<NoAccess anyOf={['settings:read']} />
{:else}
	<div class="flex items-center justify-between gap-4">
		<h1 class="text-2xl font-semibold">Notifications</h1>
		{#if manage}
			<Button onclick={() => openForm(null)}>Add target</Button>
		{/if}
	</div>
	<p class="mt-1 text-sm text-muted-foreground">
		Unseenarr sends one message per event to each target that selects it. A failed delivery is
		retried, up to three attempts.
	</p>

	{#if failure}
		<p role="alert" class="mt-4 text-sm text-destructive">{failure}</p>
	{/if}
	{#if notice}
		<p role="status" class="mt-4 text-sm text-muted-foreground">{notice}</p>
	{/if}

	{#if targets.isPending}
		<p class="mt-4 text-muted-foreground">Loading…</p>
	{:else if targets.isError}
		<p class="mt-4 text-destructive">{targets.error.message}</p>
	{:else if targets.data.length === 0}
		<p class="mt-4 text-muted-foreground">No notification target yet.</p>
	{:else}
		<Table.Root class="mt-4">
			<Table.Header>
				<Table.Row>
					<Table.Head>Name</Table.Head>
					<Table.Head>Type</Table.Head>
					<Table.Head>Events</Table.Head>
					{#if manage}<Table.Head class="text-end">Actions</Table.Head>{/if}
				</Table.Row>
			</Table.Header>
			<Table.Body>
				{#each targets.data as target (target.id)}
					{@const testState = testButton(testingIds, target.id)}
					<Table.Row>
						<Table.Cell>
							{target.name}
							{#if !target.enabled}<Badge variant="secondary" class="ms-2">Disabled</Badge>{/if}
							{#if target.urlMustBeReentered}
								<Badge variant="destructive" class="ms-2">URL must be re-entered</Badge>
							{/if}
						</Table.Cell>
						<Table.Cell>
							<Badge variant="outline">{kindLabel(target.kind)}</Badge>
						</Table.Cell>
						<Table.Cell class="space-x-1">
							{#each target.events as event (event)}
								<Badge variant="outline">{eventLabel(event)}</Badge>
							{/each}
						</Table.Cell>
						{#if manage}
							<Table.Cell class="space-x-2 text-end">
								<Button
									variant="outline"
									size="sm"
									disabled={testState.disabled}
									onclick={() => test.mutate(target)}
								>
									{testState.label}
								</Button>
								<Button variant="outline" size="sm" onclick={() => openForm(target)}>Edit</Button>
								<Button variant="outline" size="sm" onclick={() => (removing = target)}>
									Remove
								</Button>
							</Table.Cell>
						{/if}
					</Table.Row>
				{/each}
			</Table.Body>
		</Table.Root>
	{/if}

	{#if manage}
		<NotificationFormDialog bind:open={formOpen} target={editing} />
	{/if}

	<AlertDialog.Root open={removing !== null} onOpenChange={(open) => !open && (removing = null)}>
		<AlertDialog.Content>
			<AlertDialog.Header>
				<AlertDialog.Title>Remove this target?</AlertDialog.Title>
				<AlertDialog.Description>
					Unseenarr no longer sends messages to {removing?.name}.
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
					Remove
				</AlertDialog.Action>
			</AlertDialog.Footer>
		</AlertDialog.Content>
	</AlertDialog.Root>
{/if}
