// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import { approvalExpiry, type AiApproval } from '#lib/ai.js';
import AiApprovals from '#lib/components/ai-approvals.svelte';
import { session } from '#lib/session.svelte.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), POST: vi.fn() }
}));

const get = vi.mocked(api.GET);
const post = vi.mocked(api.POST);

const iso = '2026-12-20T12:00:00.000Z';

const chatApproval: AiApproval = {
	id: 5,
	threadId: 1,
	userId: 'u1',
	tool: 'set_monitored',
	arguments: { target: 'movie', id: 42, monitored: false },
	effectiveArguments: { target: 'movie', id: 42, monitored: false },
	status: 'pending',
	createdAt: iso,
	expiresAt: '2026-12-21T12:00:00.000Z',
	decidedAt: null,
	decidedBy: null,
	error: null
};

const ruleApproval: AiApproval = {
	id: 9,
	threadId: 4,
	userId: 'u2',
	tool: 'remove_queue_item',
	arguments: { id: 7 },
	effectiveArguments: { id: 7, removeFromClient: true, blocklist: false },
	status: 'pending',
	createdAt: iso,
	expiresAt: '2026-12-21T12:00:00.000Z',
	decidedAt: null,
	decidedBy: null,
	error: null
};

function forbidden(permission: string) {
	return {
		type: 'https://unseenarr.invalid/problems/forbidden',
		title: 'Permission denied',
		status: 403,
		code: 'forbidden',
		detail: `missing permission \`${permission}\``,
		requiredPermission: permission
	};
}

function notFound() {
	return {
		type: 'https://unseenarr.invalid/problems/not_found',
		title: 'Not found',
		status: 404,
		code: 'not_found'
	};
}

function signIn(permissions: string[]) {
	session.me = {
		user: {
			id: 'u1',
			name: 'Manager',
			email: 'manager@example.com',
			twoFactorEnabled: false,
			twoFactorRequired: false
		},
		roles: [],
		isOwner: false,
		permissions: permissions as never,
		scopedPermissions: []
	};
}

afterEach(() => {
	cleanup();
	session.me = null;
	vi.clearAllMocks();
});

beforeEach(async () => {
	await setup();
	signIn(['ai:manage', 'ai:chat']);
});

function mockPending(initial: AiApproval[]) {
	let approvals = [...initial];
	get.mockImplementation(async () => {
		if (!session.can('ai:manage')) {
			return { data: undefined, error: forbidden('ai:manage') } as never;
		}
		return { data: approvals, error: undefined } as never;
	});
	post.mockImplementation(async (path: string, options: { params: { path: { id: number } } }) => {
		if (!session.can('ai:chat')) {
			return { data: undefined, error: forbidden('ai:chat') } as never;
		}
		const id = options.params.path.id;
		const approval = approvals.find((candidate) => candidate.id === id);
		if (!approval || approval.userId !== session.me?.user.id) {
			return { data: undefined, error: notFound() } as never;
		}
		approvals = approvals.filter((candidate) => candidate.id !== id);
		return {
			data: { ...approval, status: path.endsWith('/approve') ? 'approved' : 'denied' },
			error: undefined
		} as never;
	});
}

describe('AiApprovals', () => {
	it('lists chat and scheduled rule approvals with arguments', async () => {
		mockPending([chatApproval, ruleApproval]);
		render(AiApprovals, {}, { wrapper: QueryWrapper });

		expect(await screen.findByRole('heading', { name: 'set_monitored' })).toBeTruthy();
		expect(screen.getByRole('heading', { name: 'remove_queue_item' })).toBeTruthy();
		expect(screen.getByText('Thread 1')).toBeTruthy();
		expect(screen.getByText('Thread 4')).toBeTruthy();
		expect(screen.getByText('User u2')).toBeTruthy();
		expect(screen.getByText(/"removeFromClient": true/)).toBeTruthy();
		expect(screen.getAllByText(approvalExpiry(chatApproval.expiresAt))).toHaveLength(2);
	});

	it('enables decisions only for the owner and shows other rows read-only', async () => {
		mockPending([chatApproval, ruleApproval]);
		render(AiApprovals, {}, { wrapper: QueryWrapper });
		await screen.findByRole('heading', { name: 'set_monitored' });

		expect(screen.getByRole('button', { name: 'Approve set_monitored 5' })).toBeTruthy();
		expect(screen.getByRole('button', { name: 'Deny set_monitored 5' })).toBeTruthy();
		expect(screen.queryByRole('button', { name: 'Approve remove_queue_item 9' })).toBeNull();
		expect(screen.queryByRole('button', { name: 'Deny remove_queue_item 9' })).toBeNull();
		expect(screen.getByText('Read only')).toBeTruthy();
		expect(
			screen.getByText('Only the thread owner can approve or deny this request.')
		).toBeTruthy();
	});

	it('lists every row read-only without ai:chat', async () => {
		signIn(['ai:manage']);
		mockPending([chatApproval, ruleApproval]);
		render(AiApprovals, {}, { wrapper: QueryWrapper });
		await screen.findByRole('heading', { name: 'set_monitored' });

		expect(screen.queryByRole('button', { name: /Approve/ })).toBeNull();
		expect(screen.queryByRole('button', { name: /Deny/ })).toBeNull();
		expect(screen.getAllByText('Read only')).toHaveLength(2);
		expect(
			screen.getAllByText('Approving or denying needs the ai:chat permission.')
		).toHaveLength(2);
	});

	it('approves through the same route as the chat and removes the row', async () => {
		mockPending([chatApproval, ruleApproval]);
		render(AiApprovals, {}, { wrapper: QueryWrapper });
		await screen.findByRole('heading', { name: 'set_monitored' });

		await fireEvent.click(screen.getByRole('button', { name: 'Approve set_monitored 5' }));

		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/ai/approvals/{id}/approve', {
				params: { path: { id: 5 } }
			})
		);
		expect(await screen.findByText('set_monitored was approved and run.')).toBeTruthy();
		await vi.waitFor(() =>
			expect(screen.queryByRole('heading', { name: 'set_monitored' })).toBeNull()
		);
		expect(screen.getByRole('heading', { name: 'remove_queue_item' })).toBeTruthy();
	});

	it('denies through the same route as the chat and removes the row', async () => {
		mockPending([chatApproval]);
		render(AiApprovals, {}, { wrapper: QueryWrapper });
		await screen.findByRole('heading', { name: 'set_monitored' });

		await fireEvent.click(screen.getByRole('button', { name: 'Deny set_monitored 5' }));

		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/ai/approvals/{id}/deny', {
				params: { path: { id: 5 } }
			})
		);
		expect(await screen.findByText('set_monitored was denied.')).toBeTruthy();
		await vi.waitFor(() =>
			expect(screen.queryByRole('heading', { name: 'set_monitored' })).toBeNull()
		);
	});

	it('shows a real 403 refusal and refreshes the list', async () => {
		mockPending([chatApproval]);
		post.mockResolvedValue({ data: undefined, error: forbidden('library:edit') } as never);
		const { container } = render(AiApprovals, {}, { wrapper: QueryWrapper });
		await screen.findByRole('heading', { name: 'set_monitored' });

		await fireEvent.click(screen.getByRole('button', { name: 'Approve set_monitored 5' }));

		const alert = await screen.findByRole('alert');
		expect(alert.textContent).toBe('missing permission `library:edit`');
		expect(container.querySelector('[aria-live="polite"]')?.textContent).toBe('');
		await vi.waitFor(() => expect(get).toHaveBeenCalledTimes(2));
		expect(screen.getByRole('heading', { name: 'set_monitored' })).toBeTruthy();
	});

	it('shows a real 404 refusal and refreshes the list', async () => {
		mockPending([chatApproval]);
		post.mockResolvedValue({ data: undefined, error: notFound() } as never);
		render(AiApprovals, {}, { wrapper: QueryWrapper });
		await screen.findByRole('heading', { name: 'set_monitored' });

		await fireEvent.click(screen.getByRole('button', { name: 'Approve set_monitored 5' }));

		const alert = await screen.findByRole('alert');
		expect(alert.textContent).toBe('Not found');
		await vi.waitFor(() => expect(get).toHaveBeenCalledTimes(2));
		expect(screen.getByRole('heading', { name: 'set_monitored' })).toBeTruthy();
	});

	it('clears the previous announcement when a new decision starts', async () => {
		const secondApproval: AiApproval = {
			...ruleApproval,
			id: 10,
			threadId: 2,
			userId: 'u1'
		};
		const approvals = [chatApproval, secondApproval];
		let release!: () => void;
		const waiting = new Promise<void>((resolve) => {
			release = resolve;
		});
		get.mockImplementation(async () => ({ data: [...approvals], error: undefined }) as never);
		post.mockImplementation(async (_path: string, options: { params: { path: { id: number } } }) => {
			const id = options.params.path.id;
			const approval = approvals.find((candidate) => candidate.id === id);
			if (!approval) return { data: undefined, error: notFound() } as never;
			if (id === 10) await waiting;
			return {
				data: { ...approval, status: id === 5 ? 'approved' : 'denied' },
				error: undefined
			} as never;
		});
		const { container } = render(AiApprovals, {}, { wrapper: QueryWrapper });
		await screen.findByRole('heading', { name: 'set_monitored' });

		await fireEvent.click(screen.getByRole('button', { name: 'Approve set_monitored 5' }));
		expect(await screen.findByText('set_monitored was approved and run.')).toBeTruthy();
		await fireEvent.click(screen.getByRole('button', { name: 'Deny remove_queue_item 10' }));
		expect(container.querySelector('[aria-live="polite"]')?.textContent).toBe('');
		release();
		expect(await screen.findByText('remove_queue_item was denied.')).toBeTruthy();
	});

	it('shows the empty state', async () => {
		mockPending([]);
		render(AiApprovals, {}, { wrapper: QueryWrapper });

		expect(await screen.findByText('No pending approvals')).toBeTruthy();
	});

	it('shows the load error', async () => {
		get.mockResolvedValue({
			data: undefined,
			error: { title: 'Internal server error', status: 500, code: 'internal' }
		} as never);
		render(AiApprovals, {}, { wrapper: QueryWrapper });

		expect(await screen.findByText('Pending approvals could not be loaded.')).toBeTruthy();
	});

	it('shows no access without ai:manage and does not load the list', async () => {
		signIn(['ai:chat']);
		render(AiApprovals, {}, { wrapper: QueryWrapper });

		expect(await screen.findByText('No access')).toBeTruthy();
		expect(get).not.toHaveBeenCalled();
	});
});
