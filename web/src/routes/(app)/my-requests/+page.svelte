<script lang="ts">
	import PlusIcon from '@lucide/svelte/icons/plus';
	import { resolve } from '$app/paths';
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import NoAccess from '#lib/components/no-access.svelte';
	import * as AlertDialog from '#lib/components/ui/alert-dialog/index.js';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import {
		formatRequestDate,
		requestKindLabel,
		requestReason,
		requestStateBadgeVariant,
		requestStateLabel,
		type MediaRequest
	} from '#lib/requests.js';
	import { session } from '#lib/session.svelte.js';

	const canCreate = $derived(session.can('requests:create'));

	const requests = createQuery(() => ({
		queryKey: ['my-requests'],
		enabled: canCreate,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/me/requests');
			if (!data) throw new Error(error?.detail ?? 'Your requests could not be loaded.');
			return data;
		}
	}));

	let cancelling = $state<MediaRequest | null>(null);
	let failure = $state('');

	const queryClient = useQueryClient();
	const cancel = createMutation(() => ({
		mutationFn: async (request: MediaRequest) => {
			const { data, error } = await api.POST('/api/v1/requests/{id}/cancel', {
				params: { path: { id: request.id } }
			});
			if (!data) {
				throw new Error(error?.detail ?? error?.title ?? 'The request could not be cancelled.');
			}
			return data;
		},
		onSuccess: () => (failure = ''),
		onError: (error) => (failure = error.message),
		onSettled: () => queryClient.invalidateQueries({ queryKey: ['my-requests'] })
	}));
</script>

<svelte:head>
	<title>My requests · Unseenarr</title>
</svelte:head>

{#if !canCreate}
	<NoAccess anyOf={['requests:create']} />
{:else}
	<div class="flex flex-wrap items-start justify-between gap-3">
		<div>
			<h1 class="text-2xl font-semibold">My requests</h1>
			<p class="mt-1 text-sm text-muted-foreground">
				Titles you asked for that are not in the library yet.
			</p>
		</div>
		<Button href={resolve('my-requests/new')}>
			<PlusIcon data-icon="inline-start" />
			Request a title
		</Button>
	</div>

	{#if failure}
		<p role="alert" class="mt-4 text-sm text-destructive">{failure}</p>
	{/if}

	{#if requests.isPending}
		<p class="mt-4 text-muted-foreground">Loading…</p>
	{:else if requests.isError}
		<p role="alert" class="mt-4 text-sm text-destructive">{requests.error.message}</p>
	{:else if requests.data.length === 0}
		<p class="mt-8 text-muted-foreground">
			You have no requests yet.
			<a class="underline underline-offset-4" href={resolve('my-requests/new')}>
				Request a title
			</a>
			to get started.
		</p>
	{:else}
		<ul class="mt-4 grid gap-3">
			{#each requests.data as request (request.id)}
				{@const reason = requestReason(request)}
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
								<span>Requested {formatRequestDate(request.createdAt)}</span>
								{#if request.qualityProfileName}
									<span>Profile {request.qualityProfileName}</span>
								{/if}
								{#if request.state === 'pending' && request.expiresAt}
									<span>Expires {formatRequestDate(request.expiresAt)}</span>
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
						<div class="mt-3 flex justify-end">
							<Button variant="outline" size="sm" onclick={() => (cancelling = request)}>
								Cancel request
							</Button>
						</div>
					{/if}
				</li>
			{/each}
		</ul>
	{/if}

	<AlertDialog.Root open={cancelling !== null} onOpenChange={(open) => !open && (cancelling = null)}>
		<AlertDialog.Content>
			<AlertDialog.Header>
				<AlertDialog.Title>Cancel request for {cancelling?.title}?</AlertDialog.Title>
				<AlertDialog.Description>
					An approver will not see it anymore. You can request the title again later.
				</AlertDialog.Description>
			</AlertDialog.Header>
			<AlertDialog.Footer>
				<AlertDialog.Cancel>Keep request</AlertDialog.Cancel>
				<AlertDialog.Action
					onclick={() => {
						if (cancelling) cancel.mutate(cancelling);
						cancelling = null;
					}}
				>
					Cancel request
				</AlertDialog.Action>
			</AlertDialog.Footer>
		</AlertDialog.Content>
	</AlertDialog.Root>
{/if}
