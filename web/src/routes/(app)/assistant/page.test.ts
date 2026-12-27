// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import { approvalExpiry, type AiApproval, type AiThread, type AiThreadDetail } from '#lib/ai.js';
import { session } from '#lib/session.svelte.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';
import AssistantPage from './+page.svelte';

const appState = vi.hoisted(() => ({ url: new URL('http://localhost/assistant') }));
const navigation = vi.hoisted(() => ({
	handlers: [] as ((navigation: { to: { url: URL } | null }) => void)[]
}));
vi.mock('$app/navigation', () => ({
	afterNavigate: (handler: (navigation: { to: { url: URL } | null }) => void) => {
		navigation.handlers.push(handler);
	}
}));
vi.mock('$app/paths', () => ({
	resolve: (path: string) => (path.startsWith('/') ? path : `/${path}`)
}));
vi.mock('$app/state', () => ({
	page: {
		get url() {
			return appState.url;
		}
	}
}));
vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), POST: vi.fn(), DELETE: vi.fn() }
}));

const get = vi.mocked(api.GET);
const post = vi.mocked(api.POST);

type Listener = (event: MessageEvent<string>) => void;

class MockEventSource {
	static instances: MockEventSource[] = [];
	readonly url: string;
	onopen: ((event: Event) => void) | null = null;
	onerror: ((event: Event) => void) | null = null;
	closed = false;
	private listeners = new Map<string, Set<Listener>>();

	constructor(url: string) {
		this.url = url;
		MockEventSource.instances.push(this);
	}

	addEventListener(type: string, listener: Listener): void {
		let bucket = this.listeners.get(type);
		if (!bucket) {
			bucket = new Set();
			this.listeners.set(type, bucket);
		}
		bucket.add(listener);
	}

	close(): void {
		this.closed = true;
	}

	emitError(): void {
		this.onerror?.(new Event('error'));
	}

	emitPart(part: unknown): void {
		const event = { data: JSON.stringify(part) } as MessageEvent<string>;
		for (const listener of this.listeners.get('part') ?? []) listener(event);
	}
}

const originalEventSource = globalThis.EventSource;
const iso = '2026-12-20T12:00:00.000Z';
const thread: AiThread = {
	id: 1,
	title: 'Chat',
	providerId: null,
	createdAt: iso,
	updatedAt: iso
};
const emptyDetail: AiThreadDetail = {
	...thread,
	lastSeq: 0,
	inProgress: false,
	messages: []
};
const pendingApproval: AiApproval = {
	id: 5,
	threadId: 1,
	userId: 'u1',
	tool: 'set_monitored',
	arguments: { target: 'movie', id: 42, monitored: false },
	status: 'pending',
	createdAt: iso,
	expiresAt: '2026-12-21T12:00:00.000Z',
	decidedAt: null,
	decidedBy: null,
	error: null
};

function mockApi(
	detail: AiThreadDetail = emptyDetail,
	probeStatus = 200,
	approvals: AiApproval[] | (() => AiApproval[]) = [],
	approvalsError?: { detail?: string; title?: string }
) {
	let detailCalls = 0;
	const approvalsList = typeof approvals === 'function' ? approvals : () => approvals;
	get.mockImplementation((async (path: string) => {
		if (path === '/api/v1/ai/threads') {
			return { data: [thread], error: undefined, response: { status: 200 } };
		}
		if (path === '/api/v1/ai/threads/{id}') {
			detailCalls += 1;
			if (detailCalls === 1) {
				return { data: detail, error: undefined, response: { status: 200 } };
			}
			return {
				data: probeStatus === 200 ? detail : undefined,
				error: probeStatus === 200 ? undefined : { title: 'Problem' },
				response: { status: probeStatus }
			};
		}
		if (path === '/api/v1/ai/threads/{id}/approvals') {
			if (approvalsError) {
				return { data: undefined, error: approvalsError, response: { status: 500 } };
			}
			return { data: approvalsList(), error: undefined, response: { status: 200 } };
		}
		throw new Error(`Unexpected GET ${path}`);
	}) as never);
}

afterEach(() => {
	cleanup();
	vi.useRealTimers();
	vi.unstubAllGlobals();
	globalThis.EventSource = originalEventSource;
	appState.url = new URL('http://localhost/assistant');
	navigation.handlers = [];
	session.me = null;
	vi.clearAllMocks();
});
beforeEach(async () => {
	await setup();
	MockEventSource.instances = [];
	globalThis.EventSource = MockEventSource as unknown as typeof EventSource;
	session.me = {
		user: {
			id: 'u1',
			name: 'Member',
			email: 'member@example.com',
			twoFactorEnabled: false,
			twoFactorRequired: false
		},
		roles: [],
		isOwner: false,
		permissions: ['ai:chat'],
		scopedPermissions: []
	};
});

async function openThread() {
	render(AssistantPage, {}, { wrapper: QueryWrapper });
	await vi.waitFor(() => expect(MockEventSource.instances).toHaveLength(1));
	return MockEventSource.instances[0]!;
}

function navigateTo(href: string) {
	const url = new URL(href);
	appState.url = url;
	navigation.handlers.at(-1)?.({ to: { url } });
}

describe('assistant page', () => {
	it('sends on Enter, holds the composer from the queued turn, and announces completion', async () => {
		mockApi();
		post.mockResolvedValue({
			data: { seq: 1, role: 'user', kind: 'message', content: 'hello', createdAt: iso }
		} as never);
		const source = await openThread();
		const textarea = screen.getByLabelText('Message') as HTMLTextAreaElement;

		await fireEvent.input(textarea, { target: { value: 'hello' } });
		await fireEvent.keyDown(textarea, { key: 'Enter', shiftKey: true });
		await fireEvent.keyDown(textarea, { key: 'Enter', isComposing: true });
		expect(post).not.toHaveBeenCalled();

		await fireEvent.keyDown(textarea, { key: 'Enter' });
		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/ai/threads/{id}/messages', {
				params: { path: { id: 1 } },
				body: { content: 'hello' }
			})
		);
		expect(await screen.findByText('hello')).toBeTruthy();
		expect(await screen.findByText('Writing…')).toBeTruthy();
		expect(textarea.disabled).toBe(true);
		expect(
			screen.getByText('The assistant is replying. You can send another message when it finishes.')
		).toBeTruthy();
		expect(document.querySelector('[aria-busy="true"]')).toBeTruthy();

		source.emitPart({
			seq: 2,
			role: 'assistant',
			kind: 'delta',
			content: 'Hel',
			createdAt: iso
		});
		expect(await screen.findByText('Hel')).toBeTruthy();
		source.emitPart({
			seq: 3,
			role: 'assistant',
			kind: 'done',
			content: '',
			createdAt: iso
		});
		expect(await screen.findByText('The reply is complete.')).toBeTruthy();
		expect(screen.queryByText('Writing…')).toBeNull();
		expect(textarea.disabled).toBe(false);
		expect(screen.getByText('Enter sends. Shift+Enter adds a new line.')).toBeTruthy();
		expect(document.querySelector('[aria-busy="false"]')).toBeTruthy();

		post.mockResolvedValue({
			data: { seq: 4, role: 'user', kind: 'message', content: 'again', createdAt: iso }
		} as never);
		await fireEvent.input(textarea, { target: { value: 'again' } });
		await fireEvent.keyDown(textarea, { key: 'Enter' });
		await vi.waitFor(() => expect(post).toHaveBeenCalledTimes(2));
	});

	it('shows the pending state from ThreadDetail.inProgress before the first delta', async () => {
		mockApi({
			...emptyDetail,
			lastSeq: 1,
			inProgress: true,
			messages: [
				{ role: 'user', content: 'hello', state: 'complete', createdAt: iso }
			]
		});
		const source = await openThread();
		const textarea = screen.getByLabelText('Message') as HTMLTextAreaElement;

		expect(await screen.findByText('Writing…')).toBeTruthy();
		expect(textarea.disabled).toBe(true);

		source.emitPart({
			seq: 2,
			role: 'assistant',
			kind: 'error',
			content: 'The provider is not available.',
			createdAt: iso
		});
		expect(await screen.findByText('The reply failed.')).toBeTruthy();
		expect(screen.getByText('The provider is not available.')).toBeTruthy();
		expect(textarea.disabled).toBe(false);
	});

	it('probes the thread after an SSE error and stops retrying on 403', async () => {
		mockApi(emptyDetail, 403);
		const source = await openThread();
		vi.useFakeTimers();
		source.emitError();
		await vi.advanceTimersByTimeAsync(0);

		expect(get).toHaveBeenCalledWith('/api/v1/ai/threads/{id}', {
			params: { path: { id: 1 } }
		});
		expect(screen.getByText('You no longer have access to the assistant.')).toBeTruthy();
		await vi.advanceTimersByTimeAsync(60_000);
		expect(MockEventSource.instances).toHaveLength(1);
		expect(source.closed).toBe(true);
	});

	it('stops retrying on 404 and stops the stream on 401', async () => {
		mockApi(emptyDetail, 404);
		const source = await openThread();
		vi.useFakeTimers();
		source.emitError();
		await vi.advanceTimersByTimeAsync(0);

		expect(screen.getByText('This chat no longer exists.')).toBeTruthy();
		await vi.advanceTimersByTimeAsync(60_000);
		expect(MockEventSource.instances).toHaveLength(1);

		vi.useRealTimers();
		cleanup();
		MockEventSource.instances = [];
		mockApi(emptyDetail, 401);
		const second = await openThread();
		vi.useFakeTimers();
		second.emitError();
		await vi.advanceTimersByTimeAsync(0);
		expect(get).toHaveBeenLastCalledWith('/api/v1/ai/threads/{id}', {
			params: { path: { id: 1 } }
		});
		await vi.advanceTimersByTimeAsync(60_000);
		expect(MockEventSource.instances).toHaveLength(1);
		expect(second.closed).toBe(true);
	});

	it('reconnects with backoff when the thread probe still succeeds', async () => {
		mockApi(emptyDetail, 200);
		const source = await openThread();
		vi.useFakeTimers();
		source.emitError();
		await vi.advanceTimersByTimeAsync(0);
		expect(MockEventSource.instances).toHaveLength(1);

		await vi.advanceTimersByTimeAsync(1_000);
		expect(MockEventSource.instances).toHaveLength(2);
	});

	it('lists a pending approval with exact arguments and approves it', async () => {
		let approvals: AiApproval[] = [pendingApproval];
		mockApi(emptyDetail, 200, () => approvals);
		post.mockImplementation((async (path: string) => {
			if (path === '/api/v1/ai/approvals/{id}/approve') {
				approvals = [
					{
						...pendingApproval,
						status: 'approved',
						decidedAt: iso,
						decidedBy: 'u1'
					}
				];
				return { data: approvals[0], error: undefined, response: { status: 200 } };
			}
			throw new Error(`Unexpected POST ${path}`);
		}) as never);
		await openThread();

		expect(await screen.findByText('Approval needed')).toBeTruthy();
		expect(screen.getByText('set_monitored')).toBeTruthy();
		expect(screen.getByText(/"monitored": false/)).toBeTruthy();
		expect(screen.getByText(approvalExpiry(pendingApproval.expiresAt))).toBeTruthy();
		await fireEvent.click(screen.getByRole('button', { name: 'Approve set_monitored 5' }));
		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/ai/approvals/{id}/approve', {
				params: { path: { id: 5 } }
			})
		);
		expect(await screen.findByText('set_monitored was approved and run.')).toBeTruthy();
		await vi.waitFor(() => expect(screen.queryByText('Approval needed')).toBeNull());
	});

	it('denies a pending approval and shows refusal errors', async () => {
		let approvals: AiApproval[] = [pendingApproval];
		mockApi(emptyDetail, 200, () => approvals);
		post.mockResolvedValueOnce({
			data: undefined,
			error: { title: 'Permission denied', detail: 'missing permission `library:edit`' },
			response: { status: 403 }
		} as never);
		await openThread();

		await screen.findByText('Approval needed');
		await fireEvent.click(screen.getByRole('button', { name: 'Approve set_monitored 5' }));
		expect(await screen.findByRole('alert')).toHaveProperty(
			'textContent',
			'missing permission `library:edit`'
		);
		expect(screen.getByRole('button', { name: 'Approve set_monitored 5' })).toBeTruthy();

		post.mockImplementationOnce((async (path: string) => {
			if (path === '/api/v1/ai/approvals/{id}/deny') {
				approvals = [{ ...pendingApproval, status: 'denied', decidedAt: iso, decidedBy: 'u1' }];
				return { data: approvals[0], error: undefined, response: { status: 200 } };
			}
			throw new Error(`Unexpected POST ${path}`);
		}) as never);
		await fireEvent.click(screen.getByRole('button', { name: 'Deny set_monitored 5' }));
		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/ai/approvals/{id}/deny', {
				params: { path: { id: 5 } }
			})
		);
		expect(await screen.findByText('set_monitored was denied.')).toBeTruthy();
		await vi.waitFor(() => expect(screen.queryByText('Approval needed')).toBeNull());
	});

	it('refreshes pending approvals when a turn finishes', async () => {
		let approvals: AiApproval[] = [];
		mockApi(emptyDetail, 200, () => approvals);
		const source = await openThread();
		expect(screen.queryByText('Approval needed')).toBeNull();

		approvals = [pendingApproval];
		source.emitPart({
			seq: 1,
			role: 'assistant',
			kind: 'done',
			content: '',
			createdAt: iso
		});
		expect(await screen.findByText('Approval needed')).toBeTruthy();
	});

	it('shows exact and effective arguments with defaults', async () => {
		const remove: AiApproval = {
			...pendingApproval,
			id: 7,
			tool: 'remove_queue_item',
			arguments: { id: 9 },
			effectiveArguments: { id: 9, removeFromClient: true, blocklist: false }
		};
		mockApi(emptyDetail, 200, [remove]);
		await openThread();

		expect(await screen.findByText('Exact arguments')).toBeTruthy();
		expect(screen.getByText('Effective arguments')).toBeTruthy();
		expect(screen.getAllByText(/"id": 9/)).toHaveLength(2);
		expect(screen.getByText(/"removeFromClient": true/)).toBeTruthy();
	});

	it('shows decided approvals with their status and safe error', async () => {
		const decided: AiApproval[] = [
			{
				...pendingApproval,
				id: 10,
				tool: 'grab_release',
				status: 'approved',
				error: 'the tool failed'
			},
			{
				...pendingApproval,
				id: 11,
				status: 'denied',
				error: 'missing permission `library:edit`'
			},
			{
				...pendingApproval,
				id: 12,
				status: 'expired'
			}
		];
		mockApi(emptyDetail, 200, decided);
		await openThread();

		expect(await screen.findByText('Decided actions')).toBeTruthy();
		expect(screen.getByText('Approved')).toBeTruthy();
		expect(screen.getByText('Denied')).toBeTruthy();
		expect(screen.getByText('Expired')).toBeTruthy();
		expect(screen.getByText('the tool failed')).toBeTruthy();
		expect(screen.getByText('missing permission `library:edit`')).toBeTruthy();
	});

	it('surfaces a failed approved call and announces the error', async () => {
		let approvals: AiApproval[] = [pendingApproval];
		mockApi(emptyDetail, 200, () => approvals);
		const message = 'The approved tool call failed.';
		post.mockImplementation((async (path: string) => {
			if (path === '/api/v1/ai/approvals/{id}/approve') {
				approvals = [
					{
						...pendingApproval,
						status: 'approved',
						decidedAt: iso,
						decidedBy: 'u1',
						error: 'the tool failed'
					}
				];
				return {
					data: undefined,
					error: { code: 'ai_tool_failed', title: message },
					response: { status: 409 }
				};
			}
			throw new Error(`Unexpected POST ${path}`);
		}) as never);
		await openThread();

		await fireEvent.click(screen.getByRole('button', { name: 'Approve set_monitored 5' }));
		expect(await screen.findByRole('alert')).toHaveProperty('textContent', message);
		expect(document.querySelector('[aria-live="polite"]')?.textContent).toBe(message);
		expect(await screen.findByText('the tool failed')).toBeTruthy();
	});

	it('renders an alert when the approvals query fails', async () => {
		mockApi(emptyDetail, 200, [], { detail: 'Pending approvals could not be loaded.' });
		await openThread();

		const alert = await screen.findByRole('alert');
		expect(alert.textContent).toBe('Pending approvals could not be loaded.');
	});

	it('gives two pending approvals of one tool distinct action labels', async () => {
		let approvals: AiApproval[] = [
			pendingApproval,
			{ ...pendingApproval, id: 6, arguments: { target: 'movie', id: 43, monitored: true } }
		];
		mockApi(emptyDetail, 200, () => approvals);
		post.mockImplementation((async (path: string, options: { params?: { path?: { id?: number } } }) => {
			if (path === '/api/v1/ai/approvals/{id}/approve') {
				const id = options.params?.path?.id;
				const updated = approvals.find((approval) => approval.id === id)!;
				approvals = approvals.map((approval) =>
					approval.id === id
						? { ...approval, status: 'approved', decidedAt: iso, decidedBy: 'u1' }
						: approval
				);
				return { data: updated, error: undefined, response: { status: 200 } };
			}
			throw new Error(`Unexpected POST ${path}`);
		}) as never);
		await openThread();

		expect(await screen.findByRole('button', { name: 'Approve set_monitored 5' })).toBeTruthy();
		expect(screen.getByRole('button', { name: 'Approve set_monitored 6' })).toBeTruthy();
		expect(screen.getByRole('button', { name: 'Deny set_monitored 5' })).toBeTruthy();
		expect(screen.getByRole('button', { name: 'Deny set_monitored 6' })).toBeTruthy();
		await fireEvent.click(screen.getByRole('button', { name: 'Approve set_monitored 6' }));
		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/ai/approvals/{id}/approve', {
				params: { path: { id: 6 } }
			})
		);
	});

	it('opens the thread named by the ?thread query parameter', async () => {
		appState.url = new URL('http://localhost/assistant?thread=2');
		const second: AiThread = { ...thread, id: 2, title: 'Second chat' };
		const secondDetail: AiThreadDetail = {
			...second,
			lastSeq: 1,
			inProgress: false,
			messages: [
				{
					role: 'assistant',
					content: 'Second reply',
					state: 'complete',
					createdAt: iso
				}
			]
		};
		const detailParams: number[] = [];
		get.mockImplementation((async (
			path: string,
			options?: { params?: { path?: { id?: number } } }
		) => {
			if (path === '/api/v1/ai/threads') {
				return { data: [thread, second], error: undefined, response: { status: 200 } };
			}
			if (path === '/api/v1/ai/threads/{id}') {
				const id = options?.params?.path?.id;
				detailParams.push(id ?? 0);
				return {
					data: id === 2 ? secondDetail : emptyDetail,
					error: undefined,
					response: { status: 200 }
				};
			}
			if (path === '/api/v1/ai/threads/{id}/approvals') {
				return { data: [], error: undefined, response: { status: 200 } };
			}
			throw new Error(`Unexpected GET ${path}`);
		}) as never);

		render(AssistantPage, {}, { wrapper: QueryWrapper });
		expect(await screen.findByText('Second reply')).toBeTruthy();
		expect(detailParams).toContain(2);
		expect(MockEventSource.instances[0]?.url).toContain('/api/v1/ai/threads/2/stream');
	});

	it('follows ?thread changes after a client-side navigation', async () => {
		appState.url = new URL('http://localhost/assistant?thread=1');
		const secondThread: AiThread = { ...thread, id: 2, title: 'Second chat' };
		const firstDetail: AiThreadDetail = {
			...emptyDetail,
			lastSeq: 1,
			messages: [
				{ role: 'assistant', content: 'First reply', state: 'complete', createdAt: iso }
			]
		};
		const secondDetail: AiThreadDetail = {
			...emptyDetail,
			...secondThread,
			lastSeq: 1,
			messages: [
				{ role: 'assistant', content: 'Second reply', state: 'complete', createdAt: iso }
			]
		};
		get.mockImplementation((async (
			path: string,
			options?: { params?: { path?: { id?: number } } }
		) => {
			if (path === '/api/v1/ai/threads') {
				return { data: [thread, secondThread], error: undefined, response: { status: 200 } };
			}
			if (path === '/api/v1/ai/threads/{id}') {
				const id = options?.params?.path?.id;
				return {
					data: id === 2 ? secondDetail : firstDetail,
					error: undefined,
					response: { status: 200 }
				};
			}
			if (path === '/api/v1/ai/threads/{id}/approvals') {
				return { data: [], error: undefined, response: { status: 200 } };
			}
			throw new Error(`Unexpected GET ${path}`);
		}) as never);

		render(AssistantPage, {}, { wrapper: QueryWrapper });
		expect(await screen.findByText('First reply')).toBeTruthy();
		navigateTo('http://localhost/assistant?thread=2');
		expect(await screen.findByText('Second reply')).toBeTruthy();
		expect(MockEventSource.instances.at(-1)?.url).toContain('/api/v1/ai/threads/2/stream');
	});
});
