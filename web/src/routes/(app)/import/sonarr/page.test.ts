// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import { session } from '#lib/session.svelte.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';
import SonarrImportPage from './+page.svelte';

vi.mock('$app/paths', () => ({
	resolve: (path: string) => (path.startsWith('/') ? path : `/${path}`)
}));
vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), POST: vi.fn(), DELETE: vi.fn(), PATCH: vi.fn() }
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
		permissions: ['import:run'],
		scopedPermissions: []
	};
});

afterEach(() => {
	cleanup();
	session.me = null;
	vi.clearAllMocks();
});

describe('SonarrImportPage', () => {
	it('names the target quality profile select', async () => {
		get.mockImplementation((async (path: string) => {
			if (path === '/api/v1/import-sources') return { data: [], error: undefined };
			if (path === '/api/v1/quality-profiles') {
				return {
					data: [{ id: 11, name: 'HD-720p', mediaKind: 'show' }],
					error: undefined
				};
			}
			throw new Error(`Unexpected GET ${path}`);
		}) as never);

		render(SonarrImportPage, {}, { wrapper: QueryWrapper });
		const toggle = await screen.findByRole('switch', {
			name: /Give every show one quality profile/
		});
		await fireEvent.click(toggle);

		expect(await screen.findByRole('combobox', { name: 'Quality profile' })).toBeTruthy();
	});

	it('describes resources of a source of another kind', async () => {
		get.mockImplementation((async (path: string) => {
			if (path === '/api/v1/import-sources') {
				return {
					data: [
						{
							id: 9,
							kind: 'radarr',
							name: 'Radarr',
							url: 'http://radarr:7878',
							hasApiKey: true,
							apiKeyMustBeReentered: false,
							targetQualityProfileId: null,
							remotePath: null,
							localPath: null,
							position: 1,
							resources: ['rootFolders', 'movies'],
							importQualityDefinitions: false,
							lastImportAt: null,
							createdAt: '2026-12-20T12:00:00.000Z'
						}
					],
					error: undefined
				};
			}
			if (path === '/api/v1/quality-profiles') return { data: [], error: undefined };
			throw new Error(`Unexpected GET ${path}`);
		}) as never);

		render(SonarrImportPage, {}, { wrapper: QueryWrapper });
		expect(await screen.findByText('Root folders, Movies')).toBeTruthy();
	});
});
