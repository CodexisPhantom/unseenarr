// @vitest-environment jsdom
import { QueryClient } from '@tanstack/svelte-query';
import { cleanup, fireEvent, render, screen, setup, waitFor, within } from '@testing-library/svelte';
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
			currentHour: {
				queries: 1,
				grabs: 0,
				queryLimit: 0,
				queryPeriod: 'day',
				grabLimit: 0,
				grabPeriod: 'day'
			},
			currentDay: {
				queries: 4,
				grabs: 2,
				queryLimit: 0,
				queryPeriod: 'day',
				grabLimit: 0,
				grabPeriod: 'day'
			}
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
	seedRule: 'both',
	consecutiveFailures: 0,
	backoffUntil: null,
	enabled: true,
	enableRss: true,
	enableAutomaticSearch: true,
	enableInteractiveSearch: true,
	enableCrossSeed: false,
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
	shadowsDownloaded: false,
	updatedAt: '2026-12-27T00:00:00.000Z',
	canRollback: false,
	indexers: []
};

const second: Indexer = {
	...indexer,
	id: 2,
	name: 'Other'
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

	it('switches the statistics period and shows an idle row', async () => {
		const idle = {
			...statistics.indexers[0],
			indexerId: 2,
			indexerName: 'Idle',
			queries: 0,
			grabs: 0,
			failures: 0,
			averageAnswerMs: 0,
			imports: 0,
			currentHour: { ...statistics.indexers[0].currentHour, queries: 0, grabs: 0 },
			currentDay: { ...statistics.indexers[0].currentDay, queries: 0, grabs: 0 }
		};
		get.mockImplementation((async (
			path: string,
			options?: { params?: { query?: { period?: string } } }
		) => {
			if (path === '/api/v1/indexers') return { data: [indexer], error: undefined };
			if (path === '/api/v1/tags') return { data: [], error: undefined };
			if (path === '/api/v1/indexers/statistics') {
				const selected = options?.params?.query?.period ?? 'day';
				return {
					data: {
						...statistics,
						period: selected,
						indexers: [...statistics.indexers, idle]
					},
					error: undefined
				};
			}
			throw new Error(`Unexpected GET ${path}`);
		}) as never);
		render(IndexersPage, {}, { wrapper: QueryWrapper });

		expect(await screen.findByText('Idle')).toBeTruthy();
		expect(screen.getByText('0 ms')).toBeTruthy();
		const trigger = screen.getByRole('combobox', { name: 'Period' });
		await fireEvent.pointerDown(trigger, { button: 0, pointerType: 'mouse' });
		const option = await screen.findByRole('option', { name: 'Last 7 days' });
		await fireEvent.pointerDown(option, { pointerType: 'mouse', clientX: 0, clientY: 0 });
		await fireEvent.pointerUp(option, { pointerType: 'mouse', clientX: 0, clientY: 0 });
		await waitFor(() =>
			expect(get).toHaveBeenCalledWith('/api/v1/indexers/statistics', {
				params: { query: { period: 'week' } }
			})
		);
	});
});

describe('IndexersPage bulk actions', () => {
	function mockIndexers(list: Indexer[]) {
		get.mockImplementation((async (path: string) => {
			if (path === '/api/v1/indexers') return { data: list, error: undefined };
			if (path === '/api/v1/tags') return { data: [], error: undefined };
			throw new Error(`Unexpected GET ${path}`);
		}) as never);
	}

	it('edits the selected indexers with the bulk edit dialog', async () => {
		mockIndexers([indexer, second]);
		post.mockResolvedValue({ data: [], error: undefined } as never);
		render(IndexersPage, {}, { wrapper: QueryWrapper });
		await screen.findByText('Tracker');

		await fireEvent.click(screen.getByRole('button', { name: 'Bulk edit' }));
		await fireEvent.click(screen.getByLabelText('Select Tracker'));
		await fireEvent.click(screen.getByLabelText('Select Other'));
		await fireEvent.click(screen.getByRole('button', { name: 'Edit selected' }));

		const dialog = await screen.findByRole('dialog');
		expect(within(dialog).getByText('Edit 2 indexers')).toBeTruthy();
		await fireEvent.input(within(dialog).getByLabelText('Priority'), {
			target: { value: '5' }
		});
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Apply to 2 indexers' }));

		await waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/indexers/bulk-edit', {
				body: { ids: [1, 2], priority: 5 }
			})
		);
		await waitFor(() => expect(screen.queryByRole('button', { name: 'Edit selected' })).toBeNull());
	});

	it('tests the selected indexers and keeps a failed row next to the rest', async () => {
		mockIndexers([indexer, second]);
		post.mockImplementation((async (path: string) => {
			if (path === '/api/v1/indexers/test') {
				return {
					data: [
						{
							id: 1,
							result: {
								movieSearch: true,
								tvSearch: false,
								textSearch: false,
								imdbId: false,
								tmdbId: false,
								tvdbId: false,
								categories: [{ id: 2000, name: 'Movies' }]
							}
						},
						{
							id: 2,
							problem: {
								type: 'https://unseenarr.invalid/problems/indexer_api_key_rejected',
								title: 'The indexer refused the API key',
								status: 502,
								code: 'indexer_api_key_rejected',
								detail: 'The indexer refused the API key.'
							}
						}
					],
					error: undefined
				};
			}
			throw new Error(`Unexpected POST ${path}`);
		}) as never);
		render(IndexersPage, {}, { wrapper: QueryWrapper });
		await screen.findByText('Tracker');

		await fireEvent.click(screen.getByRole('button', { name: 'Bulk edit' }));
		await fireEvent.click(screen.getByLabelText('Select Tracker'));
		await fireEvent.click(screen.getByLabelText('Select Other'));
		await fireEvent.click(screen.getByRole('button', { name: 'Test all' }));

		await waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/indexers/test', {
				body: { ids: [1, 2] }
			})
		);
		expect(await screen.findByText('Connected. movie search; 1 category.')).toBeTruthy();
		expect(await screen.findByText('The indexer refused the API key.')).toBeTruthy();
	});

	it('deletes the selected indexers after confirmation and reports them', async () => {
		mockIndexers([indexer, second]);
		post.mockImplementation((async (path: string) => {
			if (path === '/api/v1/indexers/bulk-delete') {
				return {
					data: [
						{ id: 1, name: 'Tracker' },
						{ id: 2, name: 'Other' }
					],
					error: undefined
				};
			}
			throw new Error(`Unexpected POST ${path}`);
		}) as never);
		render(IndexersPage, {}, { wrapper: QueryWrapper });
		await screen.findByText('Tracker');

		await fireEvent.click(screen.getByRole('button', { name: 'Bulk edit' }));
		await fireEvent.click(screen.getByLabelText('Select Tracker'));
		await fireEvent.click(screen.getByLabelText('Select Other'));
		await fireEvent.click(screen.getByRole('button', { name: 'Delete selected' }));

		const dialog = await screen.findByRole('alertdialog');
		expect(within(dialog).getByText('Delete 2 indexers?')).toBeTruthy();
		expect(within(dialog).getByText(/Tracker, Other/)).toBeTruthy();
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Delete' }));

		await waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/indexers/bulk-delete', {
				body: { ids: [1, 2] }
			})
		);
		expect(await screen.findByText('Deleted 2 indexers: Tracker, Other.')).toBeTruthy();
		expect(screen.queryByRole('button', { name: 'Delete selected' })).toBeNull();
	});

	it('selects all indexers, labels the checkbox column and clears on Done', async () => {
		mockIndexers([indexer, second]);
		render(IndexersPage, {}, { wrapper: QueryWrapper });
		await screen.findByText('Tracker');

		await fireEvent.click(screen.getByRole('button', { name: 'Bulk edit' }));
		expect(screen.getByText('Select')).toBeTruthy();
		await fireEvent.click(screen.getByLabelText('Select all indexers'));
		expect(screen.getByText('2 selected')).toBeTruthy();
		await fireEvent.click(screen.getByRole('button', { name: 'Done' }));
		expect(screen.queryByText('2 selected')).toBeNull();
		await fireEvent.click(screen.getByRole('button', { name: 'Bulk edit' }));
		expect(screen.getByText('0 selected')).toBeTruthy();
	});

	it('shows a bulk test API failure and clears it on the next success', async () => {
		mockIndexers([indexer, second]);
		post.mockResolvedValueOnce({
			data: undefined,
			error: { title: 'Test failed', detail: 'The test failed badly', code: 'failed' }
		} as never);
		post.mockResolvedValueOnce({
			data: [
				{
					id: 1,
					result: {
						movieSearch: true,
						tvSearch: false,
						textSearch: false,
						imdbId: false,
						tmdbId: false,
						tvdbId: false,
						categories: []
					}
				}
			],
			error: undefined
		} as never);
		render(IndexersPage, {}, { wrapper: QueryWrapper });
		await screen.findByText('Tracker');

		await fireEvent.click(screen.getByRole('button', { name: 'Bulk edit' }));
		await fireEvent.click(screen.getByLabelText('Select Tracker'));
		await fireEvent.click(screen.getByRole('button', { name: 'Test all' }));
		expect(await screen.findByText('The test failed badly')).toBeTruthy();

		await fireEvent.click(screen.getByRole('button', { name: 'Test all' }));
		expect(await screen.findByText('Connected. movie search; 0 categories.')).toBeTruthy();
		await waitFor(() => expect(screen.queryByText('The test failed badly')).toBeNull());
	});

	it('disables Test and Test all while either test runs', async () => {
		mockIndexers([indexer, second]);
		let finish: (value: never) => void = () => {};
		post.mockImplementation(
			() =>
				new Promise((resolve) => {
					finish = resolve as (value: never) => void;
				})
		);
		render(IndexersPage, {}, { wrapper: QueryWrapper });
		await screen.findByText('Tracker');

		await fireEvent.click(screen.getByRole('button', { name: 'Bulk edit' }));
		await fireEvent.click(screen.getByLabelText('Select Tracker'));
		await fireEvent.click(screen.getByRole('button', { name: 'Test all' }));
		await waitFor(() =>
			expect(
				(screen.getByRole('button', { name: 'Testing…' }) as HTMLButtonElement).disabled
			).toBe(true)
		);
		for (const button of screen.getAllByRole('button', { name: 'Test' })) {
			expect((button as HTMLButtonElement).disabled).toBe(true);
		}
		finish({ data: [], error: undefined } as never);
		await waitFor(() => expect(screen.getByRole('button', { name: 'Test all' })).toBeTruthy());
	});

	it('drops a deleted indexer from the active selection', async () => {
		const client = new QueryClient();
		mockIndexers([indexer, second]);
		post.mockResolvedValue({ data: [], error: undefined } as never);
		render(
			IndexersPage,
			{},
			{ wrapper: QueryWrapper, wrapperProps: { client } }
		);
		await screen.findByText('Tracker');

		await fireEvent.click(screen.getByRole('button', { name: 'Bulk edit' }));
		await fireEvent.click(screen.getByLabelText('Select Tracker'));
		await fireEvent.click(screen.getByLabelText('Select Other'));
		expect(screen.getByText('2 selected')).toBeTruthy();
		client.setQueryData(['indexers'], [second]);
		await waitFor(() => expect(screen.getByText('1 selected')).toBeTruthy());
		await fireEvent.click(screen.getByRole('button', { name: 'Test all' }));
		await waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/indexers/test', {
				body: { ids: [2] }
			})
		);
	});

	it('hides bulk actions without indexers:manage', async () => {
		mockIndexers([indexer]);
		session.me = { ...session.me!, permissions: ['indexers:read'] };
		render(IndexersPage, {}, { wrapper: QueryWrapper });
		await screen.findByText('Tracker');
		expect(screen.queryByRole('button', { name: 'Bulk edit' })).toBeNull();
	});

	it('hides the cross-seed badge for newznab indexers', async () => {
		const newznab = { ...indexer, id: 2, name: 'Usenet', kind: 'newznab', enableCrossSeed: true };
		get.mockImplementation((async (path: string) => {
			if (path === '/api/v1/indexers') return { data: [newznab], error: undefined };
			if (path === '/api/v1/tags') return { data: [], error: undefined };
			if (path === '/api/v1/definitions')
				return { data: { definitions: [], errors: [], lastSyncAt: null }, error: undefined };
			if (path === '/api/v1/indexers/statistics')
				return { data: statistics, error: undefined };
			throw new Error(`Unexpected GET ${path}`);
		}) as never);
		render(IndexersPage, {}, { wrapper: QueryWrapper });
		await screen.findAllByText('Usenet');
		expect(screen.queryByText('Cross-seed')).toBeNull();
	});

	it('shows the cross-seed badge for torznab indexers', async () => {
		const torznab = { ...indexer, enableCrossSeed: true };
		get.mockImplementation((async (path: string) => {
			if (path === '/api/v1/indexers') return { data: [torznab], error: undefined };
			if (path === '/api/v1/tags') return { data: [], error: undefined };
			if (path === '/api/v1/definitions')
				return { data: { definitions: [], errors: [], lastSyncAt: null }, error: undefined };
			if (path === '/api/v1/indexers/statistics')
				return { data: statistics, error: undefined };
			throw new Error(`Unexpected GET ${path}`);
		}) as never);
		render(IndexersPage, {}, { wrapper: QueryWrapper });
		await screen.findAllByText('Tracker');
		expect(screen.getByText('Cross-seed')).toBeTruthy();
	});
});
