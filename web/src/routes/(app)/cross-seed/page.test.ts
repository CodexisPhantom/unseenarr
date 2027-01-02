// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup, waitFor } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import type {
	CrossSeedItem,
	CrossSeedSettings,
	CrossSeedSource
} from '#lib/cross-seed.js';
import { session } from '#lib/session.svelte.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';
import CrossSeedPage from './+page.svelte';

vi.mock('$app/paths', () => ({
	resolve: (path: string, params?: Record<string, string>) => {
		let resolved = (path.startsWith('/') ? path : `/${path}`).replace('/(app)', '');
		for (const [key, value] of Object.entries(params ?? {})) {
			resolved = resolved.replace(`[${key}]`, value);
		}
		return resolved;
	}
}));
vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), PUT: vi.fn(), POST: vi.fn() }
}));

const get = vi.mocked(api.GET);
const put = vi.mocked(api.PUT);
const post = vi.mocked(api.POST);

const settings: CrossSeedSettings = {
	enabled: true,
	indexerIds: [1],
	indexers: [
		{ id: 1, name: 'Alpha', kind: 'torznab', enabled: true, selected: true },
		{ id: 2, name: 'Beta', kind: 'cardigann', enabled: true, selected: false }
	],
	categories: [2000],
	tag: 'cross-seed',
	scanIntervalHours: 6,
	overridden: []
};

const source: CrossSeedSource = {
	downloadId: 11,
	movieId: 42,
	movieTitle: 'The Matrix',
	movieYear: 1999,
	showId: null,
	showTitle: null,
	showYear: null,
	releaseTitle: 'The.Matrix.1999.1080p.BluRay',
	downloadClientId: 1,
	downloadClientName: 'qBit',
	sourceHash: 'abc',
	searchedAt: null,
	scannedAt: null,
	matchCount: 1,
	rejectedCount: 1
};

const rejected: CrossSeedItem = {
	id: 3,
	sourceDownloadId: 11,
	sourceReleaseTitle: 'The.Matrix.1999.1080p.BluRay',
	sourceHash: 'abc',
	sourceIndexerId: 1,
	sourceIndexerName: 'Alpha',
	movieId: 42,
	movieTitle: 'The Matrix',
	movieYear: 1999,
	showId: null,
	showTitle: null,
	showYear: null,
	downloadClientId: 1,
	downloadClientName: 'qBit',
	targetIndexerId: 2,
	targetIndexerName: 'Target',
	targetGuid: 'guid',
	targetReleaseTitle: 'The.Matrix.1999.1080p.BluRay.x264-TARGET',
	targetInfoHash: 'def',
	targetSavePath: null,
	matchKind: 'partial',
	state: 'rejected',
	reason: 'the torrent is already in the client',
	createdAt: '2026-12-27T00:00:00.000Z',
	updatedAt: '2026-12-27T00:00:00.000Z'
};

function signIn(permissions: string[]) {
	session.me = {
		user: {
			id: 'u1',
			name: 'Owner',
			email: 'owner@example.com',
			twoFactorEnabled: false,
			twoFactorRequired: false
		},
		roles: [],
		isOwner: false,
		permissions: permissions as never,
		scopedPermissions: []
	};
}

function mockGet(
	items: CrossSeedItem[] = [rejected],
	sources: CrossSeedSource[] = [source]
) {
	get.mockImplementation((async (path: string) => {
		if (path === '/api/v1/settings/cross-seed') {
			return { data: settings, error: undefined, response: { status: 200 } };
		}
		if (path === '/api/v1/cross-seeds') {
			return { data: items, error: undefined, response: { status: 200 } };
		}
		if (path === '/api/v1/cross-seeds/sources') {
			return { data: sources, error: undefined, response: { status: 200 } };
		}
		throw new Error(`Unexpected GET ${path}`);
	}) as never);
}

beforeEach(async () => {
	await setup();
	signIn(['queue:read', 'settings:manage', 'system:tasks']);
	mockGet();
	put.mockImplementation((async (_path: string, options?: { body?: unknown }) => {
		const patch = (options?.body ?? {}) as Partial<CrossSeedSettings>;
		return {
			data: { ...settings, ...patch },
			error: undefined,
			response: { status: 200 }
		};
	}) as never);
	post.mockResolvedValue({
		data: { scanned: 1 },
		error: undefined,
		response: { status: 200 }
	} as never);
});

afterEach(() => {
	cleanup();
	session.me = null;
	vi.clearAllMocks();
});

describe('CrossSeedPage', () => {
	it('shows settings, target tracker, source and each rejected reason', async () => {
		render(CrossSeedPage, {}, { wrapper: QueryWrapper });

		expect(await screen.findByRole('heading', { name: 'Settings' })).toBeTruthy();
		expect(await screen.findByText('Target')).toBeTruthy();
		expect(screen.getAllByText('The Matrix').length).toBeGreaterThan(0);
		expect(screen.getByText('Rejected')).toBeTruthy();
		expect(screen.getByText('the torrent is already in the client')).toBeTruthy();
		expect(screen.getByText('Partial')).toBeTruthy();
		expect(screen.getByLabelText('Enable cross-seeding')).toBeTruthy();
		expect(screen.getByLabelText('Cross-seed on Alpha')).toBeTruthy();
	});

	it('saves only changed settings fields', async () => {
		render(CrossSeedPage, {}, { wrapper: QueryWrapper });
		const tag = await screen.findByLabelText('Tag');
		await fireEvent.input(tag, { target: { value: 'my-tag' } });
		const form = screen.getByRole('button', { name: 'Save' }).closest('form');
		if (!form) throw new Error('The cross-seed settings form did not render.');
		await fireEvent.submit(form);

		await waitFor(() =>
			expect(put).toHaveBeenCalledWith('/api/v1/settings/cross-seed', {
				body: { tag: 'my-tag' }
			})
		);
	});

	it('scans one download and the whole list', async () => {
		render(CrossSeedPage, {}, { wrapper: QueryWrapper });
		await screen.findByText('Target');

		await fireEvent.click(screen.getByRole('button', { name: /Scan The Matrix \(download 11\)/ }));
		await waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/cross-seeds/scan', {
				body: { downloadId: 11 }
			})
		);
		expect(await screen.findByText('Scanned 1 download.')).toBeTruthy();

		await fireEvent.click(screen.getByRole('button', { name: 'Scan all' }));
		await waitFor(() =>
			expect(post).toHaveBeenLastCalledWith('/api/v1/cross-seeds/scan', { body: {} })
		);
	});

	it('shows only the settings section to a settings manager', async () => {
		signIn(['settings:manage']);
		render(CrossSeedPage, {}, { wrapper: QueryWrapper });
		await screen.findByRole('heading', { name: 'Settings' });
		expect(screen.queryByRole('heading', { name: 'Results' })).toBeNull();
		expect(screen.queryByRole('button', { name: 'Scan all' })).toBeNull();
		expect(get).toHaveBeenCalledWith('/api/v1/settings/cross-seed');
		expect(get).not.toHaveBeenCalledWith('/api/v1/cross-seeds');
		expect(get).not.toHaveBeenCalledWith('/api/v1/cross-seeds/sources');
	});

	it('shows the fallback reason for a rejected match without one', async () => {
		mockGet([{ ...rejected, reason: null }]);
		render(CrossSeedPage, {}, { wrapper: QueryWrapper });
		expect(await screen.findByText('No reason recorded')).toBeTruthy();
	});

	it('gives each scan button a unique label', async () => {
		mockGet([rejected], [source, { ...source, downloadId: 12 }]);
		render(CrossSeedPage, {}, { wrapper: QueryWrapper });
		expect(
			await screen.findByRole('button', { name: /Scan The Matrix \(download 11\)/ })
		).toBeTruthy();
		expect(screen.getByRole('button', { name: /Scan The Matrix \(download 12\)/ })).toBeTruthy();
	});

	it('shows a 409 setting override error above the form', async () => {
		put.mockResolvedValueOnce({
			data: undefined,
			error: {
				status: 409,
				title: 'The environment sets this setting',
				detail: 'Change UNSEENARR_SETTING_CROSS_SEED_TAG in the environment instead.',
				code: 'setting_overridden'
			},
			response: { status: 409 }
		} as never);
		render(CrossSeedPage, {}, { wrapper: QueryWrapper });
		const tag = await screen.findByLabelText('Tag');
		await fireEvent.input(tag, { target: { value: 'my-tag' } });
		const form = screen.getByRole('button', { name: 'Save' }).closest('form');
		if (!form) throw new Error('The cross-seed settings form did not render.');
		await fireEvent.submit(form);
		expect(
			await screen.findByText(
				'Change UNSEENARR_SETTING_CROSS_SEED_TAG in the environment instead.'
			)
		).toBeTruthy();
	});

	it('shows a 422 field error next to the field', async () => {
		put.mockResolvedValueOnce({
			data: undefined,
			error: {
				status: 422,
				title: 'Validation failed',
				errors: [{ field: 'tag', message: 'must not contain commas' }]
			},
			response: { status: 422 }
		} as never);
		render(CrossSeedPage, {}, { wrapper: QueryWrapper });
		const tag = await screen.findByLabelText('Tag');
		await fireEvent.input(tag, { target: { value: 'my-tag' } });
		const form = screen.getByRole('button', { name: 'Save' }).closest('form');
		if (!form) throw new Error('The cross-seed settings form did not render.');
		await fireEvent.submit(form);
		expect(await screen.findByText('must not contain commas')).toBeTruthy();
	});

	it('hides scan actions without system:tasks and needs an access permission', async () => {
		signIn(['queue:read']);
		render(CrossSeedPage, {}, { wrapper: QueryWrapper });
		await screen.findByText('Target');
		expect(screen.queryByRole('button', { name: 'Scan all' })).toBeNull();
		expect(screen.queryByRole('button', { name: /Scan The Matrix/ })).toBeNull();

		const calls = get.mock.calls.length;
		cleanup();
		signIn([]);
		render(CrossSeedPage, {}, { wrapper: QueryWrapper });
		expect(screen.getByText('No access')).toBeTruthy();
		expect(get).toHaveBeenCalledTimes(calls);
	});
});
