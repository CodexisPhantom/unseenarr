// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup, within } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import type { AiRule } from '#lib/automations.js';
import { session } from '#lib/session.svelte.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';
import AutomationsPage from './+page.svelte';

vi.mock('$app/paths', () => ({
	resolve: (path: string) => (path.startsWith('/') ? path : `/${path}`)
}));
vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), POST: vi.fn(), PATCH: vi.fn(), DELETE: vi.fn() }
}));

const get = vi.mocked(api.GET);
const post = vi.mocked(api.POST);
const patch = vi.mocked(api.PATCH);
const del = vi.mocked(api.DELETE);
const iso = '2026-12-20T12:00:00.000Z';

const eventRule: AiRule = {
	id: 1,
	name: 'Event watcher',
	enabled: true,
	eventKind: 'movie.added',
	schedule: null,
	nextRunAt: null,
	filters: {},
	promptTemplate: 'Added {{title}}',
	providerId: null,
	tools: [],
	autoApprove: [],
	debounceSeconds: 0,
	cooldownSeconds: 0,
	maxRunsPerHour: 60,
	maxTokensPerDay: 100_000,
	createdBy: 'u1',
	createdAt: iso,
	updatedAt: iso
};

const scheduleRule: AiRule = {
	...eventRule,
	id: 2,
	name: 'Scheduled watcher',
	eventKind: 'schedule',
	schedule: '0 3 * * *',
	nextRunAt: '2026-12-21T03:00:00.000Z'
};

const disabledRule: AiRule = {
	...eventRule,
	id: 3,
	name: 'Disabled watcher',
	enabled: false,
	createdBy: 'u1'
};

function signIn(id: string) {
	session.me = {
		user: {
			id,
			name: id,
			email: `${id}@example.com`,
			twoFactorEnabled: false,
			twoFactorRequired: false
		},
		roles: [],
		isOwner: false,
		permissions: ['ai:manage'],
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
	signIn('u1');
});

describe('automations page', () => {
	it('lists rules with triggers and runs a scheduled rule now', async () => {
		get.mockResolvedValue({ data: [eventRule, scheduleRule], error: undefined } as never);
		post.mockResolvedValue({
			data: {
				id: 9,
				ruleId: 2,
				eventId: null,
				threadId: null,
				dedupeKey: 'manual:abc',
				status: 'pending',
				dueAt: iso,
				startedAt: null,
				finishedAt: null,
				output: null,
				error: null,
				reason: null,
				createdAt: iso
			},
			error: undefined
		} as never);

		render(AutomationsPage, {}, { wrapper: QueryWrapper });
		expect(await screen.findByText('Event watcher')).toBeTruthy();
		expect(screen.getByText('movie.added')).toBeTruthy();
		expect(screen.getByText('0 3 * * *')).toBeTruthy();
		expect(screen.getByText(/Next run/)).toBeTruthy();
		const runNow = screen.getAllByRole('button', { name: 'Run now' });
		expect(runNow).toHaveLength(1);
		await fireEvent.click(runNow[0]);

		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/ai/rules/{id}/run', {
				params: { path: { id: 2 } }
			})
		);
		expect(await screen.findByText('Run queued for Scheduled watcher.')).toBeTruthy();
	});

	it('shows rules read-only to a non-creator but allows disabling and deleting', async () => {
		signIn('u2');
		get.mockResolvedValue({ data: [eventRule, disabledRule], error: undefined } as never);
		patch.mockResolvedValue({
			data: { ...eventRule, enabled: false },
			error: undefined
		} as never);
		del.mockResolvedValue({ data: undefined, error: undefined } as never);

		render(AutomationsPage, {}, { wrapper: QueryWrapper });
		expect(await screen.findByText('Event watcher')).toBeTruthy();
		expect(screen.queryByRole('button', { name: 'Edit' })).toBeNull();
		expect(screen.getAllByRole('button', { name: 'View' })).toHaveLength(2);
		expect(screen.getAllByText('Read only')).toHaveLength(2);
		expect(screen.queryByRole('button', { name: 'Run now' })).toBeNull();

		const enabledSwitch = screen.getByRole('switch', { name: 'Enable Event watcher' });
		expect((enabledSwitch as HTMLButtonElement).disabled).toBe(false);
		await fireEvent.click(enabledSwitch);
		await vi.waitFor(() =>
			expect(patch).toHaveBeenCalledWith('/api/v1/ai/rules/{id}', {
				params: { path: { id: 1 } },
				body: { enabled: false }
			})
		);

		const disabledSwitch = screen.getByRole('switch', { name: 'Enable Disabled watcher' });
		expect((disabledSwitch as HTMLButtonElement).disabled).toBe(true);

		const row = screen.getByText('Event watcher').closest('tr');
		if (!row) throw new Error('The rule row did not render.');
		await fireEvent.click(within(row).getByRole('button', { name: 'Delete' }));
		const dialog = await screen.findByRole('alertdialog');
		expect(within(dialog).getByText('Delete this automation?')).toBeTruthy();
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Delete' }));
		await vi.waitFor(() =>
			expect(del).toHaveBeenCalledWith('/api/v1/ai/rules/{id}', {
				params: { path: { id: 1 } }
			})
		);
	});

	it('disables every enable switch while one toggle is saving', async () => {
		get.mockResolvedValue({ data: [eventRule, scheduleRule], error: undefined } as never);
		let resolvePatch: (value: unknown) => void = () => {};
		patch.mockImplementation(
			() =>
				new Promise((resolve) => {
					resolvePatch = resolve;
				}) as never
		);
		render(AutomationsPage, {}, { wrapper: QueryWrapper });
		await screen.findByText('Event watcher');
		await fireEvent.click(screen.getByRole('switch', { name: 'Enable Event watcher' }));
		await vi.waitFor(() =>
			expect(
				(screen.getByRole('switch', { name: 'Enable Event watcher' }) as HTMLButtonElement)
					.disabled
			).toBe(true)
		);
		expect(
			(screen.getByRole('switch', { name: 'Enable Scheduled watcher' }) as HTMLButtonElement)
				.disabled
		).toBe(true);
		resolvePatch({ data: { ...eventRule, enabled: false }, error: undefined });
	});
});
