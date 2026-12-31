// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import type { DefinitionItem } from '#lib/definitions.js';
import type { Indexer, IndexerStatistics } from '#lib/indexers.js';
import { session } from '#lib/session.svelte.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';
import IndexersPage from './+page.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), POST: vi.fn(), DELETE: vi.fn() }
}));

const get = vi.mocked(api.GET);
const post = vi.mocked(api.POST);

const statistics: IndexerStatistics = {
	period: 'day',
	since: '2026-11-24T00:00:00.000Z',
	indexers: [
		{
			indexerId: 1,
			indexerName: 'Tracker',
			queries: 4,
			grabs: 2,
			failures: 1,
			averageAnswerMs: 42.5,
			imports: 1,
			currentHour: { queries: 1, grabs: 0 },
			currentDay: { queries: 4, grabs: 2 }
		}
	]
};

const indexer: Indexer = {
	id: 1,
	name: 'Tracker',
	kind: 'torznab',
	url: 'http://prowlarr:9696/1/api',
	hasApiKey: true,
	apiKeyMustBeReentered: false,
	categories: [2000, 2040],
	tvCategories: [5000],
	priority: 10,
	proxyId: null,
	minimumDelaySeconds: 0,
	queryLimit: 0,
	queryLimitPeriod: 'day',
	grabLimit: 0,
	grabLimitPeriod: 'day',
	requestTimeoutSeconds: 30,
	consecutiveFailures: 0,
	backoffUntil: null,
	enabled: true,
	enableRss: true,
	enableAutomaticSearch: true,
	enableInteractiveSearch: true,
	preferMagnet: true,
	tags: [],
	createdAt: '2026-11-25T00:00:00.000Z'
};

const definition: DefinitionItem = {
	id: 'tracker',
	name: 'Tracker',
	description: 'A tracker',
	schemaVersion: 11,
	source: 'custom',
	status: 'active',
	replacedBy: null,
	contentHash: 'abc',
	sourceCommit: null,
	updatedAt: '2026-12-27T00:00:00.000Z',
	canRollback: false,
	indexers: []
};

beforeEach(async () => {
	await setup();
	session.me = {
		user: {
			id: 'u1',
			name: 'Owner',
			email: 'owner@example.com',
			twoFactorEnabled: false,
			twoFactorRequired: false
		},
		roles: [],
		isOwner: true,
		permissions: ['indexers:read', 'indexers:manage'],
		scopedPermissions: []
	};
});

afterEach(() => {
	cleanup();
	session.me = null;
	vi.clearAllMocks();
});

describe('IndexersPage', () => {
	it('shows a message when the test request fails', async () => {
		get.mockImplementation((async (path: string) => {
			if (path === '/api/v1/indexers') return { data: [indexer], error: undefined };
			if (path === '/api/v1/tags') return { data: [], error: undefined };
			if (path === '/api/v1/definitions')
				return { data: { definitions: [], errors: [], lastSyncAt: null }, error: undefined };
			if (path === '/api/v1/indexers/statistics')
				return { data: statistics, error: undefined };
			throw new Error(`Unexpected GET ${path}`);
		}) as never);
		post.mockRejectedValue(new Error('Network unavailable'));
		render(IndexersPage, {}, { wrapper: QueryWrapper });
		await screen.findAllByText('Tracker');
		expect(screen.getByText('RSS')).toBeTruthy();
		expect(screen.getByText('Automatic')).toBeTruthy();
		expect(screen.getByText('Interactive')).toBeTruthy();

		await fireEvent.click(screen.getByRole('button', { name: 'Test' }));

		expect(await screen.findByText('Network unavailable')).toBeTruthy();
		expect(screen.getByRole('status').textContent).toContain('Network unavailable');
	});

	it('shows a custom definition and updates on demand', async () => {
		get.mockImplementation((async (path: string) => {
			if (path === '/api/v1/indexers') return { data: [], error: undefined };
			if (path === '/api/v1/tags') return { data: [], error: undefined };
			if (path === '/api/v1/definitions')
				return {
					data: { definitions: [definition], errors: [], lastSyncAt: null },
					error: undefined
				};
			throw new Error(`Unexpected GET ${path}`);
		}) as never);
		post.mockResolvedValue({
			data: {
				changed: true,
				added: 1,
				updated: 0,
				removed: 0,
				replaced: 0,
				unchanged: 0,
				errors: 0,
				commit: null,
				lastSyncAt: '2026-12-27T00:00:00.000Z'
			},
			error: undefined
		} as never);
		render(IndexersPage, {}, { wrapper: QueryWrapper });

		expect(await screen.findByText('Custom')).toBeTruthy();
		await fireEvent.click(screen.getByRole('button', { name: 'Update now' }));

		expect(await screen.findByText('1 added')).toBeTruthy();
	});

	it('shows statistics and current limit use per indexer', async () => {
		get.mockImplementation((async (path: string) => {
			if (path === '/api/v1/indexers') return { data: [indexer], error: undefined };
			if (path === '/api/v1/tags') return { data: [], error: undefined };
			if (path === '/api/v1/indexers/statistics')
				return { data: statistics, error: undefined };
			throw new Error(`Unexpected GET ${path}`);
		}) as never);
		render(IndexersPage, {}, { wrapper: QueryWrapper });

		expect(await screen.findByText('42.5 ms')).toBeTruthy();
		expect(screen.getByText('1 query, 0 grabs')).toBeTruthy();
		expect(screen.getByText('4 queries, 2 grabs')).toBeTruthy();
		const statsCall = get.mock.calls.find(
			(call) => call[0] === '/api/v1/indexers/statistics'
		);
		expect(statsCall?.[1]).toEqual({ params: { query: { period: 'day' } } });
	});
});
