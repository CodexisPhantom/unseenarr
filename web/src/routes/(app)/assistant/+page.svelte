<script lang="ts">
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { untrack } from 'svelte';
	import { afterNavigate } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { page } from '$app/state';
	import { api } from '#lib/api/client.js';
	import {
		applyPart,
		approvalArguments,
		approvalExpiry,
		isGenerating,
		parsePart,
		threadStreamUrl,
		threadTime,
		type AiThread,
		type AiThreadMessage
	} from '#lib/ai.js';
	import NoAccess from '#lib/components/no-access.svelte';
	import * as AlertDialog from '#lib/components/ui/alert-dialog/index.js';
	import { Badge, type BadgeVariant } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import * as Card from '#lib/components/ui/card/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Skeleton } from '#lib/components/ui/skeleton/index.js';
	import { Textarea } from '#lib/components/ui/textarea/index.js';
	import { session } from '#lib/session.svelte.js';
	import { cn } from '#lib/utils.js';

	const allowed = $derived(session.can('ai:chat'));
	const queryClient = useQueryClient();

	const threads = createQuery(() => ({
		queryKey: ['ai-threads'],
		enabled: allowed,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/ai/threads');
			if (!data) throw new Error(error?.detail ?? 'Your chats could not be loaded.');
			return data;
		}
	}));

	function threadIdParam(raw: string | null): number | null {
		if (!raw) return null;
		const id = Number(raw);
		return Number.isInteger(id) && id > 0 ? id : null;
	}

	function initialThreadId(): number | null {
		return threadIdParam(page.url.searchParams.get('thread'));
	}

	let selectedId = $state<number | null>(initialThreadId());
	let messages = $state<AiThreadMessage[]>([]);
	let lastSeq = $state(0);
	let loadedThreadId = $state<number | null>(null);
	let streamState = $state<'idle' | 'connecting' | 'live' | 'reconnecting'>('idle');
	let newTitle = $state('');
	let draft = $state('');
	let failure = $state('');
	let removing = $state<AiThread | null>(null);
	let pendingTurn = $state(false);
	let announcement = $state('');
	let deciding = $state<{ id: number; action: 'approve' | 'deny' } | null>(null);

	const detail = createQuery(() => ({
		queryKey: ['ai-thread', selectedId],
		enabled: allowed && selectedId !== null,
		queryFn: async () => {
			if (selectedId === null) throw new Error('No chat selected.');
			const { data, error } = await api.GET('/api/v1/ai/threads/{id}', {
				params: { path: { id: selectedId } }
			});
			if (!data) throw new Error(error?.detail ?? 'The chat could not be loaded.');
			return data;
		}
	}));

	const approvals = createQuery(() => ({
		queryKey: ['ai-approvals', selectedId],
		enabled: allowed && selectedId !== null,
		retry: false,
		queryFn: async () => {
			if (selectedId === null) throw new Error('No chat selected.');
			const { data, error } = await api.GET('/api/v1/ai/threads/{id}/approvals', {
				params: { path: { id: selectedId } }
			});
			if (!data) throw new Error(error?.detail ?? 'Pending approvals could not be loaded.');
			return data;
		}
	}));

	const selectedThread = $derived(
		(threads.data ?? []).find((thread) => thread.id === selectedId) ?? null
	);
	const generating = $derived(pendingTurn || isGenerating(messages));
	const pendingApprovals = $derived(
		(approvals.data ?? []).filter((approval) => approval.status === 'pending')
	);
	const decidedApprovals = $derived(
		(approvals.data ?? []).filter((approval) => approval.status !== 'pending')
	);

	function approvalStatusLabel(status: string): string {
		switch (status) {
			case 'approved':
				return 'Approved';
			case 'denied':
				return 'Denied';
			case 'expired':
				return 'Expired';
			default:
				return status;
		}
	}

	function approvalStatusVariant(status: string): BadgeVariant {
		return status === 'approved' ? 'secondary' : 'destructive';
	}

	function selectThread(id: number | null) {
		selectedId = id;
		loadedThreadId = null;
		messages = [];
		lastSeq = 0;
		pendingTurn = false;
		announcement = '';
		streamState = 'idle';
		draft = '';
		failure = '';
		deciding = null;
	}

	afterNavigate((navigation) => {
		if (!navigation.to) return;
		const id = threadIdParam(navigation.to.url.searchParams.get('thread'));
		if (id !== null && id !== selectedId) selectThread(id);
	});

	type ProbeOutcome = 'retry' | 'stop' | 'forbidden' | 'missing';

	async function probeThread(id: number): Promise<ProbeOutcome> {
		try {
			const { response } = await api.GET('/api/v1/ai/threads/{id}', {
				params: { path: { id } }
			});
			// The API client middleware sends a 401 probe to the login page.
			if (response.status === 401) return 'stop';
			if (response.status === 403) return 'forbidden';
			if (response.status === 404) return 'missing';
			return 'retry';
		} catch {
			return 'retry';
		}
	}

	// Pick the first chat once the list arrives.
	$effect(() => {
		if (!allowed || selectedId !== null) return;
		const first = threads.data?.[0];
		if (first) selectThread(first.id);
	});

	// Load the history once per selected thread, then follow its stream.
	$effect(() => {
		const id = selectedId;
		const data = detail.data;
		if (
			!allowed ||
			id === null ||
			!data ||
			data.id !== id ||
			untrack(() => loadedThreadId) === id
		) {
			return;
		}
		messages = data.messages.map((message) => ({ ...message }));
		lastSeq = data.lastSeq;
		pendingTurn = data.inProgress;
		loadedThreadId = id;

		let currentAfter = data.lastSeq;
		let closed = false;
		let source: EventSource | null = null;
		let retryTimer: ReturnType<typeof setTimeout> | null = null;
		let retryMs = 1_000;

		const connect = () => {
			if (closed || typeof EventSource === 'undefined') return;
			streamState = retryMs > 1_000 ? 'reconnecting' : 'connecting';
			const eventSource = new EventSource(threadStreamUrl(id, currentAfter));
			source = eventSource;
			eventSource.onopen = () => {
				if (source !== eventSource) return;
				streamState = 'live';
				retryMs = 1_000;
			};
			eventSource.onerror = () => {
				if (source !== eventSource) return;
				eventSource.close();
				source = null;
				if (closed) return;
				streamState = 'reconnecting';
				if (retryTimer !== null) return;
				void probeThread(id).then((outcome) => {
					if (closed) return;
					if (outcome !== 'retry') {
						streamState = 'idle';
						if (outcome === 'forbidden') {
							failure = 'You no longer have access to the assistant.';
						} else if (outcome === 'missing') {
							failure = 'This chat no longer exists.';
							void queryClient.invalidateQueries({ queryKey: ['ai-threads'] });
						}
						return;
					}
					const delay = retryMs;
					retryMs = Math.min(retryMs * 2, 30_000);
					retryTimer = setTimeout(() => {
						retryTimer = null;
						connect();
					}, delay);
				});
			};
			eventSource.addEventListener('part', (event) => {
				if (closed) return;
				const part = parsePart((event as MessageEvent).data);
				if (!part) return;
				if (part.seq <= currentAfter) return;
				currentAfter = part.seq;
				if (part.seq <= lastSeq) return;
				lastSeq = part.seq;
				messages = applyPart(messages, part);
				if (part.kind === 'done' || part.kind === 'error') {
					pendingTurn = false;
					announcement = part.kind === 'done' ? 'The reply is complete.' : 'The reply failed.';
					void queryClient.invalidateQueries({ queryKey: ['ai-threads'] });
					void queryClient.invalidateQueries({ queryKey: ['ai-approvals', id] });
				}
			});
		};
		connect();

		return () => {
			closed = true;
			if (retryTimer !== null) clearTimeout(retryTimer);
			source?.close();
			source = null;
		};
	});

	const createThread = createMutation(() => ({
		mutationFn: async () => {
			const title = newTitle.trim();
			const { data, error } = await api.POST('/api/v1/ai/threads', {
				body: title ? { title } : {}
			});
			if (!data) throw new Error(error?.detail ?? error?.title ?? 'The chat could not be started.');
			return data;
		},
		onSuccess: async (thread) => {
			newTitle = '';
			failure = '';
			await queryClient.invalidateQueries({ queryKey: ['ai-threads'] });
			selectThread(thread.id);
		},
		onError: (error) => (failure = error.message)
	}));

	const send = createMutation(() => ({
		mutationFn: async (content: string) => {
			const threadId = selectedId;
			if (threadId === null) throw new Error('No chat selected.');
			const { data, error } = await api.POST('/api/v1/ai/threads/{id}/messages', {
				params: { path: { id: threadId } },
				body: { content }
			});
			if (!data) throw new Error(error?.detail ?? error?.title ?? 'The message could not be sent.');
			return { threadId, part: data };
		},
		onSuccess: ({ threadId, part }) => {
			draft = '';
			failure = '';
			if (threadId === selectedId && loadedThreadId === threadId) {
				if (part.seq > lastSeq) {
					lastSeq = part.seq;
					messages = applyPart(messages, part);
				}
				const last = messages.at(-1);
				if (!last || last.role !== 'assistant' || last.state === 'streaming') {
					pendingTurn = true;
					announcement = '';
				}
			}
			void queryClient.invalidateQueries({ queryKey: ['ai-threads'] });
		},
		onError: (error) => (failure = error.message)
	}));

	const decide = createMutation(() => ({
		mutationFn: async (input: {
			approval: { id: number; tool: string };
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
			await queryClient.invalidateQueries({ queryKey: ['ai-approvals', selectedId] });
		},
		onError: async (error) => {
			deciding = null;
			failure = error.message;
			announcement = error.message;
			await queryClient.invalidateQueries({ queryKey: ['ai-approvals', selectedId] });
		}
	}));

	const remove = createMutation(() => ({
		mutationFn: async (thread: AiThread) => {
			const { error } = await api.DELETE('/api/v1/ai/threads/{id}', {
				params: { path: { id: thread.id } }
			});
			if (error) throw new Error(error.detail ?? error.title);
		},
		onSuccess: async (_data, thread) => {
			failure = '';
			await queryClient.invalidateQueries({ queryKey: ['ai-threads'] });
			if (selectedId === thread.id) selectThread(null);
		},
		onError: (error) => (failure = error.message)
	}));

	function submitMessage() {
		const content = draft.trim();
		if (!content || generating || send.isPending) return;
		send.mutate(content);
	}

	function decideApproval(approval: { id: number; tool: string }, decision: 'approve' | 'deny') {
		if (decide.isPending) return;
		deciding = { id: approval.id, action: decision };
		decide.mutate({ approval, decision });
	}

	function onMessageKeydown(event: KeyboardEvent) {
		if (event.key !== 'Enter' || event.shiftKey || event.isComposing) return;
		event.preventDefault();
		submitMessage();
	}
</script>

<svelte:head>
	<title>Assistant · Unseenarr</title>
</svelte:head>

{#if !allowed}
	<NoAccess anyOf={['ai:chat']} />
{:else}
	<div class="flex min-h-[32rem] flex-col gap-6 lg:h-[calc(100vh-8rem)] lg:flex-row">
		<aside class="flex w-full shrink-0 flex-col gap-4 lg:w-72 lg:border-r lg:pr-4">
			<div>
				<h1 class="text-2xl font-semibold">Assistant</h1>
				<p class="mt-1 text-sm text-muted-foreground">
					Ask about the library and what happened to a title.
				</p>
			</div>
			<form
				class="grid gap-2"
				onsubmit={(event) => {
					event.preventDefault();
					if (!createThread.isPending) createThread.mutate();
				}}
			>
				<Input
					aria-label="Chat title"
					placeholder="New chat"
					maxlength={120}
					bind:value={newTitle}
				/>
				<Button type="submit" size="sm" disabled={createThread.isPending}>New chat</Button>
			</form>
			{#if threads.isPending}
				<div class="grid gap-2">
					<Skeleton class="h-12 w-full" />
					<Skeleton class="h-12 w-full" />
				</div>
			{:else if threads.isError}
				<p role="alert" class="text-sm text-destructive">{threads.error.message}</p>
			{:else if threads.data.length === 0}
				<p class="text-sm text-muted-foreground">
					{#if session.can('ai:manage')}
						No chats yet. Provider settings live in
						<a class="underline underline-offset-4" href={resolve('settings')}>Settings</a>.
					{:else}
						No chats yet. Ask an administrator to set up an AI provider.
					{/if}
				</p>
			{:else}
				<ul class="grid gap-1 overflow-y-auto">
					{#each threads.data as thread (thread.id)}
						<li class="flex items-center gap-1">
							<button
								type="button"
								class={cn(
									'min-w-0 flex-1 rounded-lg px-3 py-2 text-left transition-colors',
									thread.id === selectedId ? 'bg-accent text-accent-foreground' : 'hover:bg-muted'
								)}
								onclick={() => selectThread(thread.id)}
							>
								<span class="block truncate text-sm font-medium">{thread.title}</span>
								<span class="block text-xs text-muted-foreground">
									{threadTime(thread.updatedAt)}
								</span>
							</button>
							<Button
								variant="ghost"
								size="sm"
								aria-label={`Delete ${thread.title}`}
								onclick={() => (removing = thread)}
							>
								Delete
							</Button>
						</li>
					{/each}
				</ul>
			{/if}
		</aside>

		<section class="flex min-h-0 flex-1 flex-col">
			{#if failure}
				<p role="alert" class="mb-3 text-sm text-destructive">{failure}</p>
			{/if}
			{#if selectedId === null}
				<div class="flex flex-1 items-center justify-center rounded-xl border border-dashed p-8 text-center">
					<div class="max-w-sm">
						<p class="font-heading text-lg font-medium">Start a conversation</p>
						<p class="mt-2 text-sm text-muted-foreground">
							Create a chat on the left, or pick one you already started. Replies stream in as
							they arrive.
						</p>
					</div>
				</div>
			{:else if detail.isPending && loadedThreadId !== selectedId}
				<div class="grid gap-3">
					<Skeleton class="h-16 w-2/3" />
					<Skeleton class="h-24 w-3/4 self-end" />
					<Skeleton class="h-16 w-1/2" />
				</div>
			{:else if detail.isError && loadedThreadId !== selectedId}
				<p role="alert" class="text-sm text-destructive">{detail.error.message}</p>
			{:else}
				<header class="flex flex-wrap items-center justify-between gap-3 border-b pb-3">
					<div class="min-w-0">
						<h2 class="truncate font-heading text-lg font-medium">
							{selectedThread?.title ?? detail.data?.title ?? 'Chat'}
						</h2>
						{#if selectedThread}
							<p class="text-xs text-muted-foreground">
								Updated {threadTime(selectedThread.updatedAt)}
							</p>
						{/if}
					</div>
					<div class="flex items-center gap-2">
						{#if streamState === 'reconnecting'}
							<Badge variant="secondary">Reconnecting…</Badge>
						{:else if streamState === 'connecting' && lastSeq === 0}
							<Badge variant="outline">Connecting…</Badge>
						{/if}
						{#if generating}
							<Badge variant="secondary">Writing…</Badge>
						{/if}
					</div>
				</header>

				<p class="sr-only" aria-live="polite">{announcement}</p>
				<div class="flex flex-1 flex-col gap-4 overflow-y-auto py-4" aria-busy={generating}>
					{#if messages.length === 0}
						<p class="text-sm text-muted-foreground">
							Ask a question about the library, an import or a download.
						</p>
					{/if}
					{#each messages as message, index (`${message.role}-${index}`)}
						<article
							class={cn(
								'max-w-[85%] rounded-xl px-4 py-3 text-sm',
								message.role === 'user'
									? 'ml-auto bg-primary text-primary-foreground'
									: 'border bg-card'
							)}
						>
							<p class="mb-1 text-xs font-medium opacity-70">
								{message.role === 'user' ? 'You' : 'Assistant'}
							</p>
							{#if message.content}
								<p class="whitespace-pre-wrap break-words">{message.content}</p>
							{:else if message.state === 'streaming'}
								<p class="text-muted-foreground">Waiting for the reply…</p>
							{/if}
							{#if message.state === 'error'}
								<p
									role="alert"
									class={cn(
										'mt-2 text-xs',
										message.role === 'user' ? 'text-primary-foreground' : 'text-destructive'
									)}
								>
									{message.error ?? 'The reply failed.'}
								</p>
							{/if}
						</article>
					{/each}
					{#if pendingTurn && !isGenerating(messages)}
						<article
							class="max-w-[85%] rounded-xl border bg-card px-4 py-3 text-sm"
							aria-hidden="true"
						>
							<p class="mb-1 text-xs font-medium opacity-70">Assistant</p>
							<p class="text-muted-foreground">Waiting for the reply…</p>
						</article>
					{/if}
				</div>

				{#if approvals.isError}
					<p role="alert" class="mb-3 shrink-0 text-sm text-destructive">
						{approvals.error.message}
					</p>
				{/if}

				{#if pendingApprovals.length > 0}
					<Card.Root class="mb-3 shrink-0">
						<Card.Header>
							<Card.Title>Approval needed</Card.Title>
							<Card.Description>
								These actions have not run. Each waits for your decision and expires after 24
								hours.
							</Card.Description>
						</Card.Header>
						<Card.Content class="flex flex-col gap-3">
							{#each pendingApprovals as approval (approval.id)}
								<div class="flex flex-col gap-2 rounded-lg border p-3">
									<div class="flex flex-wrap items-center justify-between gap-2">
										<p class="text-sm font-medium">{approval.tool}</p>
										<Badge variant="secondary">Waiting</Badge>
									</div>
									<div class="flex flex-col gap-1">
										<p class="text-xs font-medium text-muted-foreground">Exact arguments</p>
										<pre
											class="max-h-40 overflow-auto rounded-md bg-muted p-2 text-xs"
										>{approvalArguments(approval.arguments)}</pre>
									</div>
									{#if approval.effectiveArguments != null}
										<div class="flex flex-col gap-1">
											<p class="text-xs font-medium text-muted-foreground">
												Effective arguments
											</p>
											<pre
												class="max-h-40 overflow-auto rounded-md bg-muted p-2 text-xs"
											>{approvalArguments(approval.effectiveArguments)}</pre>
										</div>
									{/if}
									<div class="flex flex-wrap items-center justify-between gap-2">
										<p class="text-xs text-muted-foreground">
											{approvalExpiry(approval.expiresAt)}
										</p>
										<div class="flex items-center gap-2">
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
									</div>
								</div>
							{/each}
						</Card.Content>
					</Card.Root>
				{/if}

				{#if decidedApprovals.length > 0}
					<Card.Root class="mb-3 shrink-0">
						<Card.Header>
							<Card.Title>Decided actions</Card.Title>
							<Card.Description>
								Approved, denied and expired tool calls from this chat.
							</Card.Description>
						</Card.Header>
						<Card.Content class="flex max-h-56 flex-col gap-2 overflow-y-auto">
							{#each decidedApprovals as approval (approval.id)}
								<div class="flex flex-col gap-1 rounded-lg border p-3">
									<div class="flex flex-wrap items-center justify-between gap-2">
										<p class="text-sm font-medium">{approval.tool}</p>
										<Badge variant={approvalStatusVariant(approval.status)}>
											{approvalStatusLabel(approval.status)}
										</Badge>
									</div>
									{#if approval.error}
										<p class="text-xs text-destructive">{approval.error}</p>
									{/if}
								</div>
							{/each}
						</Card.Content>
					</Card.Root>
				{/if}

				<form
					class="grid gap-2 border-t pt-3"
					onsubmit={(event) => {
						event.preventDefault();
						submitMessage();
					}}
				>
					<label class="sr-only" for="assistant-message">Message</label>
					<Textarea
						id="assistant-message"
						rows={3}
						placeholder="Ask the assistant…"
						maxlength={16000}
						disabled={generating || send.isPending}
						bind:value={draft}
						onkeydown={onMessageKeydown}
					/>
					<div class="flex items-center justify-between gap-3">
						<p class="text-xs text-muted-foreground">
							{generating
								? 'The assistant is replying. You can send another message when it finishes.'
								: 'Enter sends. Shift+Enter adds a new line.'}
						</p>
						<Button
							type="submit"
							disabled={draft.trim() === '' || generating || send.isPending}
						>
							{send.isPending ? 'Sending…' : 'Send'}
						</Button>
					</div>
				</form>
			{/if}
		</section>
	</div>
{/if}

<AlertDialog.Root open={removing !== null} onOpenChange={(open) => !open && (removing = null)}>
	<AlertDialog.Content>
		<AlertDialog.Header>
			<AlertDialog.Title>Delete this chat?</AlertDialog.Title>
			<AlertDialog.Description>
				{removing ? `“${removing.title}” and its messages are deleted.` : ''}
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
