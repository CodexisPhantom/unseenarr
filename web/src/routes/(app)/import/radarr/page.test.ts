// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import { session } from '#lib/session.svelte.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';
import RadarrImportPage from './+page.svelte';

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

describe('RadarrImportPage', () => {
	it('names the target quality profile select', async () => {
		get.mockImplementation((async (path: string) => {
			if (path === '/api/v1/import-sources') return { data: [], error: undefined };
			if (path === '/api/v1/quality-profiles') {
				return {
					data: [{ id: 10, name: 'HD-1080p', mediaKind: 'movie' }],
					error: undefined
				};
			}
			throw new Error(`Unexpected GET ${path}`);
		}) as never);

		render(RadarrImportPage, {}, { wrapper: QueryWrapper });
		const toggle = await screen.findByRole('switch', {
			name: /Give every movie one quality profile/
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
							id: 8,
							kind: 'sonarr',
							name: 'Sonarr',
							url: 'http://sonarr:8989',
							hasApiKey: true,
							apiKeyMustBeReentered: false,
							targetQualityProfileId: null,
							remotePath: null,
							localPath: null,
							position: 1,
							resources: ['rootFolders', 'series'],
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

		render(RadarrImportPage, {}, { wrapper: QueryWrapper });
		expect(await screen.findByText('Root folders, Series')).toBeTruthy();
	});
});
