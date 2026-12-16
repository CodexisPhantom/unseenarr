<script lang="ts">
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import NoAccess from '#lib/components/no-access.svelte';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import * as Dialog from '#lib/components/ui/dialog/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import { Textarea } from '#lib/components/ui/textarea/index.js';
	import {
		formatRequestDate,
		requestKindLabel,
		requestReason,
		requestStateBadgeVariant,
		requestStateLabel,
		type MediaRequest
	} from '#lib/requests.js';
	import { session } from '#lib/session.svelte.js';

	const canApprove = $derived(session.can('requests:approve'));

	const requests = createQuery(() => ({
		queryKey: ['requests'],
		enabled: canApprove,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/requests');
			if (!data) throw new Error(error?.detail ?? 'The requests could not be loaded.');
			return data;
		}
	}));

	let notice = $state('');
	let failure = $state('');
	let denying = $state<MediaRequest | null>(null);
	let denyReason = $state('');
	let denyError = $state('');

	const queryClient = useQueryClient();
	const invalidate = () =>
		Promise.all([
			queryClient.invalidateQueries({ queryKey: ['requests'] }),
			queryClient.invalidateQueries({ queryKey: ['my-requests'] })
		]);

	const approve = createMutation(() => ({
		mutationFn: async (request: MediaRequest) => {
			const { data, error } = await api.POST('/api/v1/requests/{id}/approve', {
				params: { path: { id: request.id } }
			});
			if (!data) {
				throw new Error(error?.detail ?? error?.title ?? 'The request could not be approved.');
			}
			return data;
		},
		onSuccess: (updated) => {
			if (updated.state === 'failed') {
				notice = '';
				failure = `${updated.title} was approved but fulfilment failed: ${updated.failureReason ?? 'no reason given'}`;
			} else {
				failure = '';
				notice = `${updated.title} was approved and added to the library.`;
			}
		},
		onError: (error) => {
			notice = '';
			failure = error.message;
		},
		onSettled: () => invalidate()
	}));

	const retry = createMutation(() => ({
		mutationFn: async (request: MediaRequest) => {
			const { data, error } = await api.POST('/api/v1/requests/{id}/retry-fulfilment', {
				params: { path: { id: request.id } }
			});
			if (!data) {
				throw new Error(error?.detail ?? error?.title ?? 'The request could not be retried.');
			}
			return data;
		},
		onSuccess: (updated) => {
			if (updated.state === 'failed') {
				notice = '';
				failure = `Fulfilment of ${updated.title} failed again: ${updated.failureReason ?? 'no reason given'}`;
			} else {
				failure = '';
				notice = `${updated.title} was added to the library.`;
			}
		},
		onError: (error) => {
			notice = '';
			failure = error.message;
		},
		onSettled: () => invalidate()
	}));

	const deny = createMutation(() => ({
		mutationFn: async (request: MediaRequest) => {
			const reason = denyReason.trim();
			const { data, error } = await api.POST('/api/v1/requests/{id}/deny', {
				params: { path: { id: request.id } },
				body: { reason: reason === '' ? null : reason }
			});
			if (!data) {
				throw new Error(error?.detail ?? error?.title ?? 'The request could not be denied.');
			}
			return data;
		},
		onSuccess: (updated) => {
			failure = '';
			notice = `${updated.title} was denied.`;
			denying = null;
			denyReason = '';
			denyError = '';
		},
		onError: (error) => (denyError = error.message),
		onSettled: () => invalidate()
	}));

	function closeDeny() {
		if (deny.isPending) return;
		denying = null;
		denyReason = '';
		denyError = '';
	}
</script>

<svelte:head>
	<title>Requests · Unseenarr</title>
</svelte:head>

{#if !canApprove}
	<NoAccess anyOf={['requests:approve']} />
{:else}
	<div>
		<h1 class="text-2xl font-semibold">Requests</h1>
		<p class="mt-1 text-sm text-muted-foreground">
			Requests from your libraries. Approving adds the title; denying leaves a reason the
			requester can read.
		</p>
	</div>

	{#if notice}
		<p role="status" class="mt-4 text-sm">{notice}</p>
	{/if}
	{#if failure}
		<p role="alert" class="mt-4 text-sm text-destructive">{failure}</p>
	{/if}

	{#if requests.isPending}
		<p class="mt-4 text-muted-foreground">Loading…</p>
	{:else if requests.isError}
		<p role="alert" class="mt-4 text-sm text-destructive">{requests.error.message}</p>
	{:else if requests.data.length === 0}
		<p class="mt-8 text-muted-foreground">No requests for your libraries.</p>
	{:else}
		<ul class="mt-4 grid gap-3">
			{#each requests.data as request (request.id)}
				{@const reason = requestReason(request)}
				{@const approving = approve.isPending && approve.variables?.id === request.id}
				{@const retrying = retry.isPending && retry.variables?.id === request.id}
				<li class="border bg-card p-4">
					<div class="flex flex-wrap items-start justify-between gap-2">
						<div class="min-w-0">
							<div class="flex flex-wrap items-center gap-2">
								<h2 class="font-heading text-base font-medium">
									{request.title}{request.year ? ` (${request.year})` : ''}
								</h2>
								<Badge variant="outline">{requestKindLabel(request.targetKind)}</Badge>
							</div>
							<p class="mt-1 flex flex-wrap gap-x-3 gap-y-1 text-xs text-muted-foreground">
								<span>From {request.requesterName}</span>
								<span>Requested {formatRequestDate(request.createdAt)}</span>
								{#if request.qualityProfileName}
									<span>Profile {request.qualityProfileName}</span>
								{/if}
								{#if request.decidedByName && request.decidedAt}
									<span>
										{requestStateLabel(request.state)} by {request.decidedByName} on
										{formatRequestDate(request.decidedAt)}
									</span>
								{/if}
							</p>
						</div>
						<Badge variant={requestStateBadgeVariant(request.state)}>
							{requestStateLabel(request.state)}
						</Badge>
					</div>
					{#if request.message}
						<p class="mt-3 text-sm text-muted-foreground">{request.message}</p>
					{/if}
					{#if reason}
						<p class="mt-3 text-sm text-destructive">
							<span class="font-medium">{reason.label}:</span>
							{reason.text}
						</p>
					{/if}
					{#if request.state === 'pending'}
						<div class="mt-3 flex flex-wrap justify-end gap-2">
							<Button
								variant="outline"
								size="sm"
								disabled={deny.isPending || approving}
								onclick={() => {
									denyError = '';
									denyReason = '';
									denying = request;
								}}
							>
								Deny
							</Button>
							<Button
								size="sm"
								disabled={approving || deny.isPending}
								onclick={() => approve.mutate(request)}
							>
								{approving ? 'Approving…' : 'Approve'}
							</Button>
						</div>
					{:else if request.state === 'failed'}
						<div class="mt-3 flex justify-end">
							<Button
								variant="outline"
								size="sm"
								disabled={retrying}
								onclick={() => retry.mutate(request)}
							>
								{retrying ? 'Retrying…' : 'Retry fulfilment'}
							</Button>
						</div>
					{/if}
				</li>
			{/each}
		</ul>
	{/if}

	<Dialog.Root open={denying !== null} onOpenChange={(open) => !open && closeDeny()}>
		<Dialog.Content class="sm:max-w-md">
			<Dialog.Header>
				<Dialog.Title>Deny request for {denying?.title}?</Dialog.Title>
				<Dialog.Description>
					The requester sees this decision and the reason you give.
				</Dialog.Description>
			</Dialog.Header>
			<form
				class="grid gap-4"
				onsubmit={(event) => {
					event.preventDefault();
					if (denying) deny.mutate(denying);
				}}
			>
				<div class="grid gap-2">
					<Label for="deny-reason">Reason (optional)</Label>
					<Textarea
						id="deny-reason"
						rows={3}
						placeholder="Why the request is denied"
						bind:value={denyReason}
					/>
				</div>
				{#if denyError}
					<p role="alert" class="text-sm text-destructive">{denyError}</p>
				{/if}
				<Dialog.Footer>
					<Button type="button" variant="outline" disabled={deny.isPending} onclick={closeDeny}>
						Cancel
					</Button>
					<Button type="submit" variant="destructive" disabled={deny.isPending}>
						{deny.isPending ? 'Denying…' : 'Deny request'}
					</Button>
				</Dialog.Footer>
			</form>
		</Dialog.Content>
	</Dialog.Root>
{/if}
