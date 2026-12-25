// @vitest-environment jsdom
import { cleanup, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import { session } from '#lib/session.svelte.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';
import ImportPage from './+page.svelte';

vi.mock('$app/paths', () => ({
	resolve: (path: string) => (path.startsWith('/') ? path : `/${path}`)
}));
vi.mock('$app/state', () => ({
	page: { url: new URL('http://localhost/import') }
}));
vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), POST: vi.fn() }
}));

const get = vi.mocked(api.GET);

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
		permissions: ['import:run', 'settings:read', 'profiles:read'],
		scopedPermissions: []
	};
});

afterEach(() => {
	cleanup();
	session.me = null;
	vi.clearAllMocks();
});

describe('ImportPage', () => {
	it('does not ask for a root folder while root folders load', async () => {
		get.mockImplementation((async (path: string) => {
			if (path === '/api/v1/root-folders') return await new Promise(() => {});
			if (path === '/api/v1/quality-profiles')
				return {
					data: [{ id: 10, name: 'HD-1080p', mediaKind: 'movie' }],
					error: undefined
				};
			throw new Error(`Unexpected GET ${path}`);
		}) as never);

		render(ImportPage, {}, { wrapper: QueryWrapper });

		expect(await screen.findByRole('combobox', { name: 'Root folder' })).toBeTruthy();
		expect(await screen.findByText('Loading…')).toBeTruthy();
		expect(
			screen.queryByText('Add a movie root folder in the settings first.')
		).toBeNull();
	});
});
