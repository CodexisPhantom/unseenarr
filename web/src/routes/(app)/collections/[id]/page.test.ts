// @vitest-environment jsdom
import { cleanup, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import { session } from '#lib/session.svelte.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';
import CollectionPage from './+page.svelte';

vi.mock('$app/paths', () => ({
	resolve: (path: string) => (path.startsWith('/') ? path : `/${path}`)
}));
vi.mock('$app/state', () => ({
	page: { params: { id: '1' }, url: new URL('http://localhost/collections/1') }
}));
vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), PATCH: vi.fn() }
}));

const get = vi.mocked(api.GET);

const detail = {
	id: 1,
	tmdbId: 2344,
	title: 'The Matrix Collection',
	sortTitle: 'matrix collection',
	overview: null,
	posterPath: null,
	monitored: false,
	rootFolderId: null,
	qualityProfileId: null,
	minimumAvailability: 'released',
	movieCount: 0,
	addedAt: '2026-01-01T00:00:00.000Z',
	updatedAt: '2026-01-01T00:00:00.000Z',
	movies: [],
	missing: []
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
		permissions: ['library:read', 'library:edit', 'settings:read', 'profiles:read'],
		scopedPermissions: []
	};
});

afterEach(() => {
	cleanup();
	session.me = null;
	vi.clearAllMocks();
});

describe('CollectionPage', () => {
	it('names the media kind in the missing setup message', async () => {
		get.mockImplementation((async (path: string) => {
			if (path === '/api/v1/collections/{id}')
				return { data: detail, error: undefined, response: { status: 200 } };
			if (path === '/api/v1/root-folders') return { data: [], error: undefined };
			if (path === '/api/v1/quality-profiles') return { data: [], error: undefined };
			throw new Error(`Unexpected GET ${path}`);
		}) as never);

		render(CollectionPage, {}, { wrapper: QueryWrapper });

		const message = await screen.findByText(
			/Add a movie root folder and a movie quality profile in/
		);
		expect(message.textContent).toContain(
			'Add a movie root folder and a movie quality profile in Settings before monitoring this collection.'
		);
	});
});
