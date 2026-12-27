<script lang="ts">
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import { approvalArguments, approvalExpiry, type AiApproval } from '#lib/ai.js';
	import NoAccess from '#lib/components/no-access.svelte';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import { Skeleton } from '#lib/components/ui/skeleton/index.js';
	import { session } from '#lib/session.svelte.js';

	const allowed = $derived(session.can('ai:manage'));
	const queryClient = useQueryClient();

	const approvals = createQuery(() => ({
		queryKey: ['ai-pending-approvals'],
		enabled: allowed,
		retry: false,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/ai/approvals');
			if (!data) throw new Error(error?.detail ?? 'Pending approvals could not be loaded.');
			return data;
		}
	}));

	let failure = $state('');
	let announcement = $state('');
	let deciding = $state<{ id: number; action: 'approve' | 'deny' } | null>(null);

	const decide = createMutation(() => ({
		mutationFn: async (input: {
			approval: AiApproval;
			decision: 'approve' | 'deny';
		}) => {
			const { data, error } =
				input.decision === 'approve'
					? await api.POST('/api/v1/ai/approvals/{id}/approve', {
							params: { path: { id: input.approval.id } }
						})
					: await api.POST('/api/v1/ai/approvals/{id}/deny', {
							params: { path: { id: input.approval.id } }
						});
			if (!data) {
				throw new Error(error?.detail ?? error?.title ?? 'The approval could not be updated.');
			}
			return { ...input, data };
		},
		onSuccess: async ({ approval, decision }) => {
			deciding = null;
			failure = '';
			announcement =
				decision === 'approve'
					? `${approval.tool} was approved and run.`
					: `${approval.tool} was denied.`;
			await queryClient.invalidateQueries({ queryKey: ['ai-pending-approvals'] });
		},
		onError: async (error) => {
			deciding = null;
			failure = error.message;
			await queryClient.invalidateQueries({ queryKey: ['ai-pending-approvals'] });
		}
	}));

	function canDecide(approval: AiApproval): boolean {
		return session.can('ai:chat') && approval.userId === session.me?.user.id;
	}

	function readOnlyReason(approval: AiApproval): string {
		if (!session.can('ai:chat')) return 'Approving or denying needs the ai:chat permission.';
		if (approval.userId !== session.me?.user.id) {
			return 'Only the thread owner can approve or deny this request.';
		}
		return '';
	}

	function decideApproval(approval: AiApproval, decision: 'approve' | 'deny') {
		if (decide.isPending) return;
		failure = '';
		announcement = '';
		deciding = { id: approval.id, action: decision };
		decide.mutate({ approval, decision });
	}
</script>

<svelte:head>
	<title>Pending approvals · Unseenarr</title>
</svelte:head>

{#if !allowed}
	<NoAccess anyOf={['ai:manage']} />
{:else}
	<div>
		<h1 class="text-2xl font-semibold">Pending approvals</h1>
		<p class="mt-1 max-w-2xl text-sm text-muted-foreground">
			Tool calls from assistant chats and automation rules wait here until a person approves or
			denies them. Each request expires after 24 hours.
		</p>
	</div>

	<p class="sr-only" aria-live="polite">{announcement}</p>
	{#if failure}
		<p role="alert" class="mt-4 text-sm text-destructive">{failure}</p>
	{/if}

	{#if approvals.isPending}
		<div class="mt-6 grid gap-3">
			<Skeleton class="h-32 w-full" />
			<Skeleton class="h-32 w-full" />
		</div>
	{:else if approvals.isError}
		<p role="alert" class="mt-6 text-sm text-destructive">{approvals.error.message}</p>
	{:else if approvals.data.length === 0}
		<div class="mt-6 rounded-xl border border-dashed p-8">
			<p class="font-heading text-lg font-medium">No pending approvals</p>
			<p class="mt-1 text-sm text-muted-foreground">
				Mutating and destructive assistant tool calls appear here when one needs a decision.
			</p>
		</div>
	{:else}
		<ul class="mt-6 grid gap-3">
			{#each approvals.data as approval (approval.id)}
				{@const decidable = canDecide(approval)}
				<li class="rounded-xl border bg-card p-4">
					<header class="flex flex-wrap items-center justify-between gap-2">
						<div class="flex flex-wrap items-center gap-2">
							<h2 class="text-sm font-medium">{approval.tool}</h2>
							<Badge variant="secondary">Waiting</Badge>
							{#if !decidable}
								<Badge variant="outline">Read only</Badge>
							{/if}
						</div>
						<p class="text-xs text-muted-foreground">{approvalExpiry(approval.expiresAt)}</p>
					</header>
					<p class="mt-1 flex flex-wrap gap-x-3 gap-y-1 text-xs text-muted-foreground">
						<span>Thread {approval.threadId}</span>
						<span>User {approval.userId}</span>
					</p>
					<div class="mt-3 flex flex-col gap-1">
						<p class="text-xs font-medium text-muted-foreground">Exact arguments</p>
						<pre class="max-h-40 overflow-auto rounded-md bg-muted p-2 text-xs"
							>{approvalArguments(approval.arguments)}</pre
						>
					</div>
					{#if approval.effectiveArguments != null}
						<div class="mt-3 flex flex-col gap-1">
							<p class="text-xs font-medium text-muted-foreground">Effective arguments</p>
							<pre class="max-h-40 overflow-auto rounded-md bg-muted p-2 text-xs"
								>{approvalArguments(approval.effectiveArguments)}</pre
							>
						</div>
					{/if}
					{#if decidable}
						<div class="mt-3 flex flex-wrap justify-end gap-2">
							<Button
								variant="outline"
								size="sm"
								disabled={decide.isPending}
								aria-label={`Deny ${approval.tool} ${approval.id}`}
								onclick={() => decideApproval(approval, 'deny')}
							>
								{deciding?.id === approval.id && deciding.action === 'deny'
									? 'Denying…'
									: 'Deny'}
							</Button>
							<Button
								size="sm"
								disabled={decide.isPending}
								aria-label={`Approve ${approval.tool} ${approval.id}`}
								onclick={() => decideApproval(approval, 'approve')}
							>
								{deciding?.id === approval.id && deciding.action === 'approve'
									? 'Approving…'
									: 'Approve'}
							</Button>
						</div>
					{:else}
						<p class="mt-3 text-xs text-muted-foreground">{readOnlyReason(approval)}</p>
					{/if}
				</li>
			{/each}
		</ul>
	{/if}
{/if}
