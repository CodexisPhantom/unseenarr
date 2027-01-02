// @vitest-environment jsdom
import { cleanup, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import type { QueueItem } from '#lib/queue.js';
import { session } from '#lib/session.svelte.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';
import ActivityPage from './+page.svelte';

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
	api: { GET: vi.fn(), DELETE: vi.fn(), POST: vi.fn() }
}));

const get = vi.mocked(api.GET);

const active: QueueItem = {
	id: 5,
	movieId: 42,
	movieTitle: 'The Matrix',
	movieYear: 1999,
	showId: null,
	showTitle: null,
	episodeIds: [],
	movieProfileId: null,
	downloadClientId: 1,
	downloadClientName: 'qBit',
	releaseTitle: 'The.Matrix.1999.1080p.BluRay',
	qualityId: 7,
	customFormatScore: 0,
	size: 10_000_000,
	progress: 0.5,
	speed: 1000,
	eta: 120,
	state: 'downloading',
	error: null,
	failureReason: null,
	grabbedAt: '2026-12-27T00:00:00.000Z',
	relatedCrossSeeds: [
		{
			id: 9,
			sourceDownloadId: 5,
			releaseTitle: 'The.Matrix.1999.1080p.BluRay.x264-TARGET',
			indexerId: 2,
			indexerName: 'Target',
			state: 'seeding',
			reason: null,
			matchKind: 'exact',
			torrentHash: 'abc',
			savePath: null
		}
	]
};

beforeEach(async () => {
	await setup();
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
		permissions: ['queue:read'],
		scopedPermissions: []
	};
	get.mockImplementation((async (path: string) => {
		if (path === '/api/v1/queue') {
			return { data: [active], error: undefined, response: { status: 200 } };
		}
		if (path === '/api/v1/history') {
			return {
				data: { items: [], page: 1, pageSize: 50, total: 0 },
				error: undefined,
				response: { status: 200 }
			};
		}
		throw new Error(`Unexpected GET ${path}`);
	}) as never);
});

afterEach(() => {
	cleanup();
	session.me = null;
	vi.clearAllMocks();
});

describe('ActivityPage', () => {
	it('shows related cross-seed torrents with their download', async () => {
		render(ActivityPage, {}, { wrapper: QueryWrapper });

		expect(await screen.findByText('The Matrix')).toBeTruthy();
		expect(screen.getByText('Related cross-seeds')).toBeTruthy();
		expect(screen.getByText('The.Matrix.1999.1080p.BluRay.x264-TARGET')).toBeTruthy();
		expect(screen.getByText('Target')).toBeTruthy();
		expect(screen.getAllByText('Seeding').length).toBeGreaterThan(0);
	});

	it('shows the fallback reason for a rejected cross-seed without one', async () => {
		get.mockImplementation((async (path: string) => {
			if (path === '/api/v1/queue') {
				return {
					data: [
						{
							...active,
							relatedCrossSeeds: [
								{ ...active.relatedCrossSeeds[0], state: 'rejected', reason: null }
							]
						}
					],
					error: undefined,
					response: { status: 200 }
				};
			}
			if (path === '/api/v1/history') {
				return {
					data: { items: [], page: 1, pageSize: 50, total: 0 },
					error: undefined,
					response: { status: 200 }
				};
			}
			throw new Error(`Unexpected GET ${path}`);
		}) as never);
		render(ActivityPage, {}, { wrapper: QueryWrapper });

		expect(await screen.findByText('No reason recorded')).toBeTruthy();
	});
});
