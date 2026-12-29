// @vitest-environment jsdom
import { QueryClient } from '@tanstack/svelte-query';
import { cleanup, fireEvent, render, screen, setup, within } from '@testing-library/svelte';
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
const patch = vi.mocked(api.PATCH);
const del = vi.mocked(api.DELETE);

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

const radarrSource: ImportSource = {
	...source,
	id: 3,
	kind: 'radarr',
	name: 'Radarr',
	url: 'http://radarr:7878',
	resources: ['movies']
};

const secondProwlarr: ImportSource = {
	...source,
	id: 5,
	name: 'Prowlarr 2',
	url: 'http://prowlarr2:9696'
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
		await screen.findByText('http://prowlarr:9696');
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

	it('shows each kind and only previews Prowlarr sources on this page', async () => {
		get.mockResolvedValue({ data: [radarrSource, source], error: undefined } as never);

		render(ProwlarrImportPage, {}, { wrapper: QueryWrapper });
		const radarrRow = (await screen.findByText('http://radarr:7878')).closest('tr');
		if (!radarrRow) throw new Error('The Radarr source row did not render.');
		expect(within(radarrRow).getByText('Radarr', { selector: '[data-slot="badge"]' })).toBeTruthy();
		expect(within(radarrRow).queryByRole('button', { name: 'Preview' })).toBeNull();
		expect(within(radarrRow).queryByRole('button', { name: 'Import' })).toBeNull();
		expect(
			within(radarrRow).getByRole('link', { name: 'Open Radarr import' }).getAttribute('href')
		).toBe('/import/radarr');

		const prowlarrRow = screen.getByText('http://prowlarr:9696').closest('tr');
		if (!prowlarrRow) throw new Error('The Prowlarr source row did not render.');
		expect(within(prowlarrRow).getByText('Prowlarr', { selector: '[data-slot="badge"]' })).toBeTruthy();
		expect(within(prowlarrRow).getByRole('button', { name: 'Preview' })).toBeTruthy();
		expect(within(prowlarrRow).getByRole('button', { name: 'Import' })).toBeTruthy();
	});

	it('edits, reorders and removes a source', async () => {
		get.mockResolvedValue({ data: [source, secondProwlarr], error: undefined } as never);
		patch.mockResolvedValue({ data: undefined, error: undefined } as never);
		del.mockResolvedValue({ data: undefined, error: undefined } as never);

		render(ProwlarrImportPage, {}, { wrapper: QueryWrapper });
		await screen.findByText('http://prowlarr2:9696');
		await fireEvent.click(screen.getByRole('button', { name: 'Move Prowlarr down' }));
		await vi.waitFor(() =>
			expect(patch).toHaveBeenCalledWith('/api/v1/import-sources/order', {
				body: { ids: [5, 4] }
			})
		);

		await fireEvent.click(screen.getByRole('button', { name: 'Edit Prowlarr' }));
		const dialog = await screen.findByRole('dialog');
		expect(await within(dialog).findByText('Edit Prowlarr')).toBeTruthy();
		expect((within(dialog).getByLabelText('Name') as HTMLInputElement).value).toBe('Prowlarr');
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Cancel' }));
		await vi.waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());

		const row = screen.getByText('http://prowlarr:9696').closest('tr');
		if (!row) throw new Error('The Prowlarr source row did not render.');
		await fireEvent.click(within(row).getByRole('button', { name: 'Remove' }));
		const confirm = await screen.findByRole('alertdialog');
		await fireEvent.click(within(confirm).getByRole('button', { name: 'Remove' }));
		await vi.waitFor(() =>
			expect(del).toHaveBeenCalledWith('/api/v1/import-sources/{id}', {
				params: { path: { id: 4 } }
			})
		);
	});

	it('reports a failed source list load', async () => {
		get.mockResolvedValue({
			data: undefined,
			error: { detail: 'The import sources are unavailable.' }
		} as never);
		const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });

		render(ProwlarrImportPage, {}, { wrapper: QueryWrapper, wrapperProps: { client } });
		const alert = await screen.findByRole('alert');
		expect(alert.textContent).toContain('The import sources are unavailable.');
	});

	it('reports an action failure', async () => {
		get.mockResolvedValue({ data: [source], error: undefined } as never);
		post.mockResolvedValue({
			data: undefined,
			error: { title: 'Bad gateway', detail: 'Prowlarr refused the connection.' }
		} as never);

		render(ProwlarrImportPage, {}, { wrapper: QueryWrapper });
		await screen.findByText('http://prowlarr:9696');
		await fireEvent.click(screen.getByRole('button', { name: 'Preview' }));
		const alert = await screen.findByRole('alert');
		expect(alert.textContent).toContain('Prowlarr refused the connection.');
	});

	it('shows no access without import:run', async () => {
		session.me!.permissions = ['library:read'];

		render(ProwlarrImportPage, {}, { wrapper: QueryWrapper });
		expect(await screen.findByRole('heading', { name: 'No access' })).toBeTruthy();
		expect(get).not.toHaveBeenCalled();
	});
});
