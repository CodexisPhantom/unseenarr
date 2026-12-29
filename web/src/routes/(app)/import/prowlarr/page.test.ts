// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import type { ImportSource } from '#lib/import-sources.js';
import { session } from '#lib/session.svelte.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';
import ProwlarrImportPage from './+page.svelte';

vi.mock('$app/paths', () => ({
	resolve: (path: string) => (path.startsWith('/') ? path : `/${path}`)
}));
vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), POST: vi.fn(), DELETE: vi.fn(), PATCH: vi.fn() }
}));

const get = vi.mocked(api.GET);
const post = vi.mocked(api.POST);

const source: ImportSource = {
	id: 4,
	kind: 'prowlarr',
	name: 'Prowlarr',
	url: 'http://prowlarr:9696',
	hasApiKey: true,
	apiKeyMustBeReentered: false,
	targetQualityProfileId: null,
	remotePath: null,
	localPath: null,
	position: 1,
	resources: ['indexers'],
	importQualityDefinitions: false,
	lastImportAt: null,
	createdAt: '2026-12-20T12:00:00.000Z'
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
		permissions: ['import:run'],
		scopedPermissions: []
	};
});

afterEach(() => {
	cleanup();
	session.me = null;
	vi.clearAllMocks();
});

describe('ProwlarrImportPage', () => {
	it('tests and adds a Prowlarr source', async () => {
		get.mockResolvedValue({ data: [], error: undefined } as never);
		post.mockImplementation((async (path: string) => {
			if (path === '/api/v1/import-sources/test') {
				return {
					data: { appName: 'Prowlarr', instanceName: 'Docker', version: '2.3.0.5236' },
					error: undefined
				};
			}
			if (path === '/api/v1/import-sources') {
				return { data: source, error: undefined };
			}
			throw new Error(`Unexpected POST ${path}`);
		}) as never);

		render(ProwlarrImportPage, {}, { wrapper: QueryWrapper });
		await fireEvent.input(await screen.findByLabelText('Name'), {
			target: { value: 'Prowlarr' }
		});
		await fireEvent.input(screen.getByLabelText('URL'), {
			target: { value: 'http://prowlarr:9696' }
		});
		await fireEvent.input(screen.getByLabelText('API key'), {
			target: { value: 'fixture-key' }
		});
		await fireEvent.click(screen.getByRole('button', { name: 'Test connection' }));

		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/import-sources/test', {
				body: {
					kind: 'prowlarr',
					url: 'http://prowlarr:9696',
					apiKey: 'fixture-key'
				}
			})
		);
		expect(await screen.findByText('Prowlarr 2.3.0.5236 · Docker')).toBeTruthy();

		post.mockClear();
		await fireEvent.click(screen.getByRole('button', { name: 'Save source' }));
		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/import-sources', {
				body: {
					kind: 'prowlarr',
					name: 'Prowlarr',
					url: 'http://prowlarr:9696',
					apiKey: 'fixture-key',
					resources: ['indexers']
				}
			})
		);
		await vi.waitFor(() =>
			expect((screen.getByLabelText('Name') as HTMLInputElement).value).toBe('')
		);
	});

	it('previews and runs a Prowlarr source', async () => {
		get.mockResolvedValue({ data: [source], error: undefined } as never);
		const report = {
			indexers: { created: 2, matched: 1, skipped: 0 },
			notes: ['Prowlarr import']
		};
		post.mockImplementation((async (path: string) => {
			if (path === '/api/v1/import-sources/{id}/preview') {
				return { data: report, error: undefined };
			}
			if (path === '/api/v1/import-sources/{id}/run') {
				return { data: { ...report, notes: [] }, error: undefined };
			}
			throw new Error(`Unexpected POST ${path}`);
		}) as never);

		render(ProwlarrImportPage, {}, { wrapper: QueryWrapper });
		await screen.findByText('Prowlarr');
		const importButton = screen.getByRole('button', { name: 'Import' }) as HTMLButtonElement;
		expect(importButton.disabled).toBe(true);

		await fireEvent.click(screen.getByRole('button', { name: 'Preview' }));
		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/import-sources/{id}/preview', {
				params: { path: { id: 4 } }
			})
		);
		expect(await screen.findByText('Preview · Prowlarr')).toBeTruthy();
		expect(screen.getByText('Indexers')).toBeTruthy();
		expect(screen.getByText('Prowlarr import')).toBeTruthy();
		expect(
			(screen.getByRole('button', { name: 'Import' }) as HTMLButtonElement).disabled
		).toBe(false);

		await fireEvent.click(screen.getByRole('button', { name: 'Run import' }));
		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/import-sources/{id}/run', {
				params: { path: { id: 4 } }
			})
		);
		expect(await screen.findByText('Import finished · Prowlarr')).toBeTruthy();
	});
});
