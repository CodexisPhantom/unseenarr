// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import { session } from '#lib/session.svelte.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';
import AddPage from './+page.svelte';

vi.mock('$app/paths', () => ({
	resolve: (path: string) => (path.startsWith('/') ? path : `/${path}`)
}));
vi.mock('$app/state', () => ({
	page: { url: new URL('http://localhost/add') }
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
		permissions: ['library:add', 'settings:read', 'profiles:read'],
		scopedPermissions: []
	};
});

afterEach(() => {
	cleanup();
	session.me = null;
	vi.clearAllMocks();
});

describe('AddPage', () => {
	it('names the media kind in the missing setup message', async () => {
		get.mockImplementation((async (path: string) => {
			const respond = (data: unknown) =>
				new Promise((resolve) =>
					setTimeout(() => resolve({ data, error: undefined }), 0)
				);
			if (path === '/api/v1/root-folders') return await respond([]);
			if (path === '/api/v1/quality-profiles') return await respond([]);
			throw new Error(`Unexpected GET ${path}`);
		}) as never);

		render(AddPage, {}, { wrapper: QueryWrapper });

		expect(
			await screen.findByText(
				'Add a movie root folder and a movie quality profile in Settings before adding movies.'
			)
		).toBeTruthy();

		await fireEvent.click(screen.getByRole('button', { name: 'TV shows' }));

		expect(
			await screen.findByText('Add a show root folder in Settings before adding shows.')
		).toBeTruthy();
	});
});
