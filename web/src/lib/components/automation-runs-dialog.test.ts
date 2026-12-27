// @vitest-environment jsdom
import { cleanup, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import AutomationRunsDialog from '#lib/components/automation-runs-dialog.svelte';
import type { AiRule, AiRuleRun } from '#lib/automations.js';
import { session, type Permission } from '#lib/session.svelte.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';

vi.mock('$app/paths', () => ({
	resolve: (path: string) => `/${path}`
}));
vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn() }
}));

const get = vi.mocked(api.GET);
const iso = '2026-12-20T12:00:00.000Z';
const rule: AiRule = {
	id: 3,
	name: 'Nightly',
	enabled: true,
	eventKind: 'schedule',
	schedule: '0 3 * * *',
	nextRunAt: '2026-12-21T03:00:00.000Z',
	filters: {},
	promptTemplate: 'Run',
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

const baseRun: Omit<AiRuleRun, 'id' | 'status'> = {
	ruleId: 3,
	eventId: null,
	threadId: null,
	dedupeKey: 'schedule:2026-12-20T03:00:00.000Z',
	dueAt: iso,
	startedAt: iso,
	finishedAt: null,
	output: null,
	error: null,
	reason: null,
	createdAt: iso
};

function signIn(id: string, permissions: Permission[]) {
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
		permissions,
		scopedPermissions: []
	};
}

afterEach(() => {
	cleanup();
	session.me = null;
});
beforeEach(async () => {
	await setup();
	vi.clearAllMocks();
});

describe('automation runs dialog', () => {
	it('shows status, time, output, errors, skip reasons and the thread link', async () => {
		signIn('u1', ['ai:chat']);
		get.mockResolvedValue({
			data: [
				{ ...baseRun, id: 1, status: 'ok', threadId: 9, output: 'Plain <b>output</b>.' },
				{ ...baseRun, id: 2, status: 'failed', error: 'The provider failed.' },
				{ ...baseRun, id: 3, status: 'skipped', reason: 'cooldown' }
			],
			error: undefined
		} as never);
		render(
			AutomationRunsDialog,
			{ props: { open: true, rule } },
			{ wrapper: QueryWrapper }
		);

		expect(await screen.findByText('Plain <b>output</b>.')).toBeTruthy();
		expect(screen.getByText('The provider failed.')).toBeTruthy();
		expect(screen.getByText('cooldown')).toBeTruthy();
		expect(screen.getByText('Ok')).toBeTruthy();
		expect(screen.getByText('Failed')).toBeTruthy();
		expect(screen.getByText('Skipped')).toBeTruthy();
		const link = screen.getByRole('link', { name: 'Open Assistant thread' });
		expect(link.getAttribute('href')).toBe('/assistant?thread=9');
		expect(get).toHaveBeenCalledWith('/api/v1/ai/rules/{id}/runs', {
			params: { path: { id: 3 } }
		});
	});

	it('shows an empty state when the rule has no runs', async () => {
		get.mockResolvedValue({ data: [], error: undefined } as never);
		render(
			AutomationRunsDialog,
			{ props: { open: true, rule } },
			{ wrapper: QueryWrapper }
		);
		expect(await screen.findByText('No runs yet.')).toBeTruthy();
	});

	it('hides the thread link for non-creators and viewers without ai:chat', async () => {
		get.mockResolvedValue({
			data: [{ ...baseRun, id: 1, status: 'ok', threadId: 9 }],
			error: undefined
		} as never);
		signIn('u2', ['ai:chat']);
		render(
			AutomationRunsDialog,
			{ props: { open: true, rule } },
			{ wrapper: QueryWrapper }
		);
		expect(await screen.findByText('Ok')).toBeTruthy();
		expect(screen.queryByRole('link', { name: 'Open Assistant thread' })).toBeNull();

		cleanup();
		signIn('u1', []);
		render(
			AutomationRunsDialog,
			{ props: { open: true, rule } },
			{ wrapper: QueryWrapper }
		);
		expect(await screen.findByText('Ok')).toBeTruthy();
		expect(screen.queryByRole('link', { name: 'Open Assistant thread' })).toBeNull();
	});
});
