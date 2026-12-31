// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup, waitFor, within } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import type { Indexer } from '#lib/indexers.js';
import { session } from '#lib/session.svelte.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';
import IndexersPage from './+page.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), POST: vi.fn(), DELETE: vi.fn() }
}));

const get = vi.mocked(api.GET);
const post = vi.mocked(api.POST);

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
	consecutiveFailures: 0,
	backoffUntil: null,
	enabled: true,
	enableRss: true,
	enableAutomaticSearch: true,
	enableInteractiveSearch: true,
	tags: [],
	createdAt: '2026-11-25T00:00:00.000Z'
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
			throw new Error(`Unexpected GET ${path}`);
		}) as never);
		post.mockRejectedValue(new Error('Network unavailable'));
		render(IndexersPage, {}, { wrapper: QueryWrapper });
		await screen.findByText('Tracker');
		expect(screen.getByText('RSS')).toBeTruthy();
		expect(screen.getByText('Automatic')).toBeTruthy();
		expect(screen.getByText('Interactive')).toBeTruthy();

		await fireEvent.click(screen.getByRole('button', { name: 'Test' }));

		expect(await screen.findByText('Network unavailable')).toBeTruthy();
		expect(screen.getByRole('status').textContent).toContain('Network unavailable');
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

	it('hides bulk actions without indexers:manage', async () => {
		mockIndexers([indexer]);
		session.me = { ...session.me!, permissions: ['indexers:read'] };
		render(IndexersPage, {}, { wrapper: QueryWrapper });
		await screen.findByText('Tracker');
		expect(screen.queryByRole('button', { name: 'Bulk edit' })).toBeNull();
	});
});
