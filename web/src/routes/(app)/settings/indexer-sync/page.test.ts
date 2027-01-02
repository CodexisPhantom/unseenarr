// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup, waitFor, within } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import type {
	BulkSyncReport,
	IndexerApp,
	IndexerSyncSettings,
	SyncReport,
	TakeoverPreview,
	TakeoverReport
} from '#lib/indexer-sync.js';
import { session } from '#lib/session.svelte.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';
import IndexerSyncPage from './+page.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), POST: vi.fn(), PUT: vi.fn(), PATCH: vi.fn(), DELETE: vi.fn() }
}));

const get = vi.mocked(api.GET);
const post = vi.mocked(api.POST);
const put = vi.mocked(api.PUT);
const patch = vi.mocked(api.PATCH);
const del = vi.mocked(api.DELETE);

const app: IndexerApp = {
	id: 1,
	kind: 'radarr',
	name: 'Radarr',
	url: 'http://radarr:7878',
	hasApiKey: true,
	apiKeyMustBeReentered: false,
	feedKeyMustBeReentered: false,
	categories: [2000, 2040],
	tags: [3],
	syncLevel: 'full',
	lastSyncAt: '2026-12-28T10:00:00.000Z',
	lastSyncStatus: 'ok',
	lastSyncError: null,
	createdAt: '2026-12-27T00:00:00.000Z'
};

const settings: IndexerSyncSettings = {
	enableRss: true,
	enableAutomaticSearch: true,
	enableInteractiveSearch: true,
	minimumSeeders: null,
	overridden: []
};

const report: SyncReport = {
	appId: 1,
	appName: 'Radarr',
	kind: 'radarr',
	created: 1,
	updated: 0,
	removed: 0,
	unchanged: 0,
	skipped: 0,
	notes: ['Added Tracker.']
};

function mockGets(overrides: Partial<Record<string, unknown>> = {}) {
	get.mockImplementation((async (path: string) => {
		if (path in overrides) return { data: overrides[path], error: undefined };
		if (path === '/api/v1/indexer-apps') return { data: [app], error: undefined };
		if (path === '/api/v1/tags') return { data: [{ id: 3, label: 'Synced' }], error: undefined };
		if (path === '/api/v1/settings/indexer-sync') return { data: settings, error: undefined };
		throw new Error(`Unexpected GET ${path}`);
	}) as never);
}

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

describe('IndexerSyncPage', () => {
	it('shows the app entries, tags and sync profile', async () => {
		mockGets();
		render(IndexerSyncPage, {}, { wrapper: QueryWrapper });
		expect((await screen.findAllByText('Radarr')).length).toBeGreaterThan(0);
		expect(screen.getByText('Full')).toBeTruthy();
		expect(screen.getByText('Synced')).toBeTruthy();
		expect(screen.getByText('RSS')).toBeTruthy();
		expect(screen.getByText('Automatic search')).toBeTruthy();
		expect(screen.getByLabelText('Minimum seeders')).toBeTruthy();
	});

	it('syncs all apps and shows each result', async () => {
		mockGets({
			'/api/v1/indexer-apps': [app, { ...app, id: 2, name: 'Sonarr', kind: 'sonarr' }]
		});
		const bulk: BulkSyncReport = {
			apps: [
				{ appId: 1, appName: 'Radarr', ok: true, error: null, report },
				{ appId: 2, appName: 'Sonarr', ok: false, error: 'The app answered HTTP 503', report: null }
			]
		};
		post.mockResolvedValue({ data: bulk, error: undefined } as never);
		render(IndexerSyncPage, {}, { wrapper: QueryWrapper });
		await screen.findAllByText('Radarr');
		await fireEvent.click(screen.getByRole('button', { name: 'Sync all' }));
		expect(await screen.findByText('1 added. Added Tracker.')).toBeTruthy();
		expect(await screen.findByText('The app answered HTTP 503')).toBeTruthy();
		expect(await screen.findByText('1 app failed. See the rows below.')).toBeTruthy();
		expect(post).toHaveBeenCalledWith('/api/v1/indexer-apps/sync');
	});

	it('reports a per-app sync failure on its row', async () => {
		mockGets();
		post.mockResolvedValue({
			data: undefined,
			error: { title: 'Bad gateway', detail: 'The app answered HTTP 503' }
		} as never);
		render(IndexerSyncPage, {}, { wrapper: QueryWrapper });
		await screen.findAllByText('Radarr');
		await fireEvent.click(screen.getByRole('button', { name: 'Sync' }));
		expect(await screen.findByText('The app answered HTTP 503')).toBeTruthy();
		expect(post).toHaveBeenCalledWith('/api/v1/indexer-apps/{id}/sync', {
			params: { path: { id: 1 } }
		});
	});

	it('creates an app entry from the dialog', async () => {
		mockGets();
		post.mockResolvedValue({ data: app, error: undefined } as never);
		render(IndexerSyncPage, {}, { wrapper: QueryWrapper });
		await screen.findAllByText('Radarr');
		await fireEvent.click(screen.getByRole('button', { name: 'Add app' }));
		const dialog = await screen.findByRole('dialog');
		await fireEvent.input(within(dialog).getByLabelText('Name'), { target: { value: 'Radarr 4K' } });
		await fireEvent.input(within(dialog).getByLabelText('URL'), {
			target: { value: 'http://radarr:7878' }
		});
		await fireEvent.input(within(dialog).getByLabelText('API key'), {
			target: { value: 'secret-key' }
		});
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Add app' }));
		await waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/indexer-apps', {
				body: {
					kind: 'radarr',
					name: 'Radarr 4K',
					url: 'http://radarr:7878',
					apiKey: 'secret-key',
					categories: [2000, 2010, 2020, 2030, 2040, 2045, 2050, 2060, 2070, 2080, 2090],
					tags: [],
					syncLevel: 'off'
				}
			})
		);
	});

	it('asks for the key again when the URL changes on edit', async () => {
		mockGets();
		patch.mockResolvedValue({ data: app, error: undefined } as never);
		render(IndexerSyncPage, {}, { wrapper: QueryWrapper });
		await screen.findAllByText('Radarr');
		await fireEvent.click(screen.getByRole('button', { name: 'Edit' }));
		const dialog = await screen.findByRole('dialog');
		await fireEvent.input(within(dialog).getByLabelText('URL'), {
			target: { value: 'http://radarr:7879' }
		});
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Save' }));
		expect(await within(dialog).findByText('Enter the API key again to change the URL.')).toBeTruthy();
		expect(patch).not.toHaveBeenCalled();
		await fireEvent.input(within(dialog).getByLabelText('API key'), {
			target: { value: 'new-key' }
		});
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Save' }));
		await waitFor(() =>
			expect(patch).toHaveBeenCalledWith('/api/v1/indexer-apps/{id}', {
				params: { path: { id: 1 } },
				body: {
					name: 'Radarr',
					url: 'http://radarr:7879',
					categories: [2000, 2040],
					tags: [3],
					syncLevel: 'full',
					apiKey: 'new-key'
				}
			})
		);
	});

	it('previews Prowlarr feeds and takes over the selected ones', async () => {
		mockGets();
		const preview: TakeoverPreview = {
			candidates: [
				{
					appIndexerId: 7,
					name: 'Example Tracker',
					implementation: 'Torznab',
					protocol: 'torrent',
					baseUrl: 'http://prowlarr:9696/1/',
					localIndexerId: 1,
					localIndexerName: 'Example Tracker',
					canTakeOver: true
				},
				{
					appIndexerId: 8,
					name: 'Unknown',
					implementation: 'Torznab',
					protocol: 'torrent',
					baseUrl: 'http://prowlarr:9696/2/',
					localIndexerId: null,
					localIndexerName: null,
					canTakeOver: false
				}
			],
			notes: ['Feed "Unknown" has no matching local indexer.']
		};
		const taken: TakeoverReport = { takenOver: 1, names: ['Example Tracker'], notes: [], errors: [] };
		get.mockImplementation((async (path: string) => {
			if (path === '/api/v1/indexer-apps') return { data: [app], error: undefined };
			if (path === '/api/v1/tags') return { data: [], error: undefined };
			if (path === '/api/v1/settings/indexer-sync') return { data: settings, error: undefined };
			if (path === '/api/v1/indexer-apps/{id}/takeover-preview') {
				return { data: preview, error: undefined };
			}
			throw new Error(`Unexpected GET ${path}`);
		}) as never);
		post.mockResolvedValue({ data: taken, error: undefined } as never);
		render(IndexerSyncPage, {}, { wrapper: QueryWrapper });
		await screen.findAllByText('Radarr');
		await fireEvent.click(screen.getByRole('button', { name: 'Take over' }));
		const dialog = await screen.findByRole('dialog');
		expect((await within(dialog).findAllByText('Example Tracker')).length).toBeGreaterThan(1);
		expect(within(dialog).getByText('No matching local indexer')).toBeTruthy();
		expect(
			within(dialog).getByText('Feed "Unknown" has no matching local indexer.')
		).toBeTruthy();
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Take over selected' }));
		await waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/indexer-apps/{id}/takeover', {
				params: { path: { id: 1 } },
				body: { appIndexerIds: [7] }
			})
		);
		expect(await screen.findByText('Took over 1 feed. Example Tracker.')).toBeTruthy();
	});

	it('takes over a book app feed by its provider key', async () => {
		const mylar = { ...app, kind: 'mylar3', name: 'Mylar3', categories: [7030] };
		mockGets({ '/api/v1/indexer-apps': [mylar] });
		const preview: TakeoverPreview = {
			candidates: [
				{
					appIndexerId: 0,
					appIndexerKey: 'torznab:Book Tracker',
					name: 'Book Tracker',
					implementation: 'Torznab',
					protocol: 'torrent',
					baseUrl: 'http://prowlarr:9696/1/api',
					localIndexerId: 1,
					localIndexerName: 'Book Tracker',
					canTakeOver: true
				}
			],
			notes: []
		};
		const taken: TakeoverReport = { takenOver: 1, names: ['Book Tracker'], notes: [], errors: [] };
		get.mockImplementation((async (path: string) => {
			if (path === '/api/v1/indexer-apps') return { data: [mylar], error: undefined };
			if (path === '/api/v1/tags') return { data: [], error: undefined };
			if (path === '/api/v1/settings/indexer-sync') return { data: settings, error: undefined };
			if (path === '/api/v1/indexer-apps/{id}/takeover-preview') {
				return { data: preview, error: undefined };
			}
			throw new Error(`Unexpected GET ${path}`);
		}) as never);
		post.mockResolvedValue({ data: taken, error: undefined } as never);
		render(IndexerSyncPage, {}, { wrapper: QueryWrapper });
		await screen.findAllByText('Mylar3');
		await fireEvent.click(screen.getByRole('button', { name: 'Take over' }));
		const dialog = await screen.findByRole('dialog');
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Take over selected' }));
		await waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/indexer-apps/{id}/takeover', {
				params: { path: { id: 1 } },
				body: { appIndexerKeys: ['torznab:Book Tracker'] }
			})
		);
	});

	it('saves the sync profile', async () => {
		mockGets();
		put.mockResolvedValue({
			data: { ...settings, minimumSeeders: 12 },
			error: undefined
		} as never);
		render(IndexerSyncPage, {}, { wrapper: QueryWrapper });
		await screen.findAllByText('Radarr');
		await fireEvent.input(screen.getByLabelText('Minimum seeders'), {
			target: { value: 12 }
		});
		await fireEvent.click(screen.getByRole('button', { name: 'Save sync profile' }));
		await waitFor(() =>
			expect(put).toHaveBeenCalledWith('/api/v1/settings/indexer-sync', {
				body: { minimumSeeders: 12 }
			})
		);
	});

	it('removes an app after confirmation', async () => {
		mockGets();
		del.mockResolvedValue({ data: undefined, error: undefined } as never);
		render(IndexerSyncPage, {}, { wrapper: QueryWrapper });
		await screen.findAllByText('Radarr');
		await fireEvent.click(screen.getByRole('button', { name: 'Remove' }));
		const alert = await screen.findByRole('alertdialog');
		await fireEvent.click(within(alert).getByRole('button', { name: 'Remove' }));
		await waitFor(() =>
			expect(del).toHaveBeenCalledWith('/api/v1/indexer-apps/{id}', {
				params: { path: { id: 1 } }
			})
		);
	});

	it('shows the no-access page without indexers:manage', async () => {
		session.me = { ...session.me!, permissions: ['indexers:read'] };
		render(IndexerSyncPage, {}, { wrapper: QueryWrapper });
		expect(screen.queryByText('Indexer sync')).toBeNull();
		expect(get).not.toHaveBeenCalled();
	});

	it('shows client errors in the add app dialog only after touch or submit', async () => {
		mockGets();
		render(IndexerSyncPage, {}, { wrapper: QueryWrapper });
		await screen.findAllByText('Radarr');
		await fireEvent.click(screen.getByRole('button', { name: 'Add app' }));
		const dialog = await screen.findByRole('dialog');
		expect(within(dialog).queryByText('Enter a name.')).toBeNull();
		expect(within(dialog).queryByText('Enter the URL.')).toBeNull();
		expect(within(dialog).queryByText('Enter the API key.')).toBeNull();
		await fireEvent.input(within(dialog).getByLabelText('Name'), { target: { value: 'New' } });
		expect(within(dialog).queryByText('Enter a name.')).toBeNull();
		expect(within(dialog).queryByText('Enter the URL.')).toBeNull();
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Add app' }));
		expect(await within(dialog).findByText('Enter the URL.')).toBeTruthy();
		expect(within(dialog).getByText('Enter the API key.')).toBeTruthy();
		expect(within(dialog).queryByText('Enter a name.')).toBeNull();
	});

	it('tracks syncing apps independently', async () => {
		mockGets({
			'/api/v1/indexer-apps': [app, { ...app, id: 2, name: 'Sonarr', kind: 'sonarr' }]
		});
		const resolvers: (() => void)[] = [];
		post.mockImplementation(
			(() =>
				new Promise((resolve) => {
					resolvers.push(() => resolve({ data: report, error: undefined }));
				})) as never
		);
		render(IndexerSyncPage, {}, { wrapper: QueryWrapper });
		await screen.findAllByText('Radarr');
		const syncButtons = screen.getAllByRole('button', { name: 'Sync' });
		await fireEvent.click(syncButtons[0]);
		await fireEvent.click(syncButtons[1]);
		expect(await screen.findAllByRole('button', { name: 'Syncing…' })).toHaveLength(2);
		for (const resolve of resolvers) resolve();
		await waitFor(() => expect(screen.getAllByRole('button', { name: 'Sync' })).toHaveLength(2));
	});

	it('removing an app clears only its sync result', async () => {
		mockGets({
			'/api/v1/indexer-apps': [app, { ...app, id: 2, name: 'Sonarr', kind: 'sonarr' }]
		});
		const bulk: BulkSyncReport = {
			apps: [
				{ appId: 1, appName: 'Radarr', ok: true, error: null, report },
				{
					appId: 2,
					appName: 'Sonarr',
					ok: true,
					error: null,
					report: { ...report, appId: 2, appName: 'Sonarr', created: 2 }
				}
			]
		};
		post.mockResolvedValue({ data: bulk, error: undefined } as never);
		del.mockResolvedValue({ data: undefined, error: undefined } as never);
		render(IndexerSyncPage, {}, { wrapper: QueryWrapper });
		await screen.findAllByText('Radarr');
		await fireEvent.click(screen.getByRole('button', { name: 'Sync all' }));
		expect(await screen.findByText('1 added. Added Tracker.')).toBeTruthy();
		expect(await screen.findByText('2 added. Added Tracker.')).toBeTruthy();
		const removeButtons = screen.getAllByRole('button', { name: 'Remove' });
		await fireEvent.click(removeButtons[0]);
		const alert = await screen.findByRole('alertdialog');
		await fireEvent.click(within(alert).getByRole('button', { name: 'Remove' }));
		await waitFor(() =>
			expect(del).toHaveBeenCalledWith('/api/v1/indexer-apps/{id}', {
				params: { path: { id: 1 } }
			})
		);
		expect(screen.queryByText('1 added. Added Tracker.')).toBeNull();
		expect(screen.getByText('2 added. Added Tracker.')).toBeTruthy();
	});

	it('ignores a takeover preview answer for a closed dialog', async () => {
		mockGets({
			'/api/v1/indexer-apps': [app, { ...app, id: 2, name: 'Sonarr', kind: 'sonarr' }]
		});
		const resolvers: ((value: unknown) => void)[] = [];
		get.mockImplementation((async (path: string) => {
			if (path === '/api/v1/indexer-apps') {
				return {
					data: [app, { ...app, id: 2, name: 'Sonarr', kind: 'sonarr' }],
					error: undefined
				};
			}
			if (path === '/api/v1/tags') return { data: [], error: undefined };
			if (path === '/api/v1/settings/indexer-sync') return { data: settings, error: undefined };
			if (path === '/api/v1/indexer-apps/{id}/takeover-preview') {
				return new Promise((resolve) => {
					resolvers.push(resolve);
				});
			}
			throw new Error(`Unexpected GET ${path}`);
		}) as never);
		render(IndexerSyncPage, {}, { wrapper: QueryWrapper });
		await screen.findAllByText('Radarr');
		const takeoverButtons = screen.getAllByRole('button', { name: 'Take over' });
		await fireEvent.click(takeoverButtons[0]);
		let dialog = await screen.findByRole('dialog');
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Cancel' }));
		await fireEvent.click(takeoverButtons[1]);
		dialog = await screen.findByRole('dialog');
		const candidate = (id: number, name: string): TakeoverPreview => ({
			candidates: [
				{
					appIndexerId: id,
					name,
					implementation: 'Torznab',
					protocol: 'torrent',
					baseUrl: 'http://prowlarr:9696/1/',
					localIndexerId: 1,
					localIndexerName: name,
					canTakeOver: true
				}
			],
			notes: []
		});
		resolvers[0]({ data: candidate(7, 'Stale'), error: undefined });
		await waitFor(() => expect(within(dialog).queryByText('Stale')).toBeNull());
		resolvers[1]({ data: candidate(8, 'Fresh'), error: undefined });
		expect((await within(dialog).findAllByText('Fresh')).length).toBeGreaterThan(0);
	});
});
