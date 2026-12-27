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
	signIn(['ai:manage']);
});

function mockPending(initial: AiApproval[]) {
	let approvals = [...initial];
	get.mockImplementation(async () => ({ data: approvals, error: undefined }) as never);
	post.mockImplementation(async (path: string, options: { params: { path: { id: number } } }) => {
		const id = options.params.path.id;
		const approval = approvals.find((candidate) => candidate.id === id);
		if (!approval) throw new Error(`Unknown approval ${id}`);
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
		await vi.waitFor(() => expect(screen.queryByRole('heading', { name: 'set_monitored' })).toBeNull());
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
		await vi.waitFor(() => expect(screen.queryByRole('heading', { name: 'set_monitored' })).toBeNull());
	});

	it('shows a refusal and refreshes the list', async () => {
		mockPending([chatApproval]);
		post.mockResolvedValue({
			data: undefined,
			error: { detail: 'The approval belongs to another user.' }
		} as never);
		render(AiApprovals, {}, { wrapper: QueryWrapper });
		await screen.findByRole('heading', { name: 'set_monitored' });

		await fireEvent.click(screen.getByRole('button', { name: 'Approve set_monitored 5' }));

		const alert = await screen.findByRole('alert');
		expect(alert.textContent).toBe('The approval belongs to another user.');
		await vi.waitFor(() => expect(get).toHaveBeenCalledTimes(2));
		expect(screen.getByRole('heading', { name: 'set_monitored' })).toBeTruthy();
	});

	it('shows the empty state', async () => {
		mockPending([]);
		render(AiApprovals, {}, { wrapper: QueryWrapper });

		expect(await screen.findByText('No pending approvals')).toBeTruthy();
	});

	it('shows the load error', async () => {
		get.mockResolvedValue({
			data: undefined,
			error: { detail: 'Pending approvals could not be loaded.' }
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
