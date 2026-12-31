// @vitest-environment jsdom
import { QueryClient } from '@tanstack/svelte-query';
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import DefinitionsSection from '#lib/components/definitions-section.svelte';
import { session } from '#lib/session.svelte.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), POST: vi.fn(), PUT: vi.fn() }
}));

const get = vi.mocked(api.GET);
const post = vi.mocked(api.POST);
const put = vi.mocked(api.PUT);

const definition = {
	id: 'alpha',
	name: 'Alpha',
	description: 'A definition',
	schemaVersion: 11,
	source: 'custom',
	status: 'active',
	replacedBy: null,
	contentHash: 'hash',
	sourceCommit: null,
	shadowsDownloaded: true,
	updatedAt: '2026-01-01T00:00:00.000Z',
	canRollback: true,
	indexers: []
};

const definitions = {
	definitions: [definition],
	errors: [
		{
			source: 'custom',
			file: 'bad.yml',
			definitionId: 'bad',
			message: 'bad yaml',
			createdAt: '2026-01-01T00:00:00.000Z'
		}
	],
	lastSyncAt: '2026-01-01T00:00:00.000Z'
};

const settings = {
	remoteEnabled: false,
	commitsUrl: 'https://api.github.com/repos/Prowlarr/Indexers/commits/master',
	archiveUrl: 'https://codeload.github.com/Prowlarr/Indexers/zip',
	customFolder: '/config/definitions',
	syncIntervalHours: 24,
	overridden: []
};

afterEach(() => {
	cleanup();
	session.me = null;
	vi.clearAllMocks();
});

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
		permissions: [
			'indexers:read',
			'indexers:manage',
			'settings:read',
			'settings:manage'
		],
		scopedPermissions: []
	};
});

function mockQueries(
	definitionData = definitions,
	settingsData: Record<string, unknown> = settings
) {
	get.mockImplementation(async (path: string) => {
		if (path === '/api/v1/definitions') {
			return { data: definitionData, error: undefined } as never;
		}
		if (path === '/api/v1/settings/definitions') {
			return { data: settingsData, error: undefined } as never;
		}
		return { data: undefined, error: { detail: 'not found' } } as never;
	});
}

function formOf() {
	const form = screen.getByRole('button', { name: 'Save' }).closest('form');
	if (!form) throw new Error('The definition source form did not render.');
	return form;
}

describe('definitions-section', () => {
	it('shows a shadowed download, the error list and rolls back', async () => {
		mockQueries();
		post.mockResolvedValue({ data: definition, error: undefined } as never);
		render(DefinitionsSection, {}, { wrapper: QueryWrapper });

		expect(await screen.findByText('Alpha')).toBeTruthy();
		expect(screen.getByText('Shadows a downloaded definition')).toBeTruthy();
		expect(screen.getByText('bad.yml')).toBeTruthy();
		expect(screen.getByText(/bad yaml/)).toBeTruthy();

		await fireEvent.click(screen.getByRole('button', { name: 'Roll back' }));
		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/definitions/{id}/rollback', {
				params: { path: { id: 'alpha' } }
			})
		);
		expect(await screen.findByText('Restored the previous version.')).toBeTruthy();
	});

	it('keeps unsaved edits on refetch and shows save errors and success near the form', async () => {
		const client = new QueryClient();
		mockQueries();
		render(DefinitionsSection, {}, { wrapper: QueryWrapper, wrapperProps: { client } });
		const folder = await screen.findByLabelText('Custom folder');
		const commits = screen.getByLabelText('Commits URL') as HTMLInputElement;
		const archive = screen.getByLabelText('Archive URL') as HTMLInputElement;
		expect(commits.value).toBe(settings.commitsUrl);
		expect(archive.value).toBe(settings.archiveUrl);

		await fireEvent.input(folder, { target: { value: '/new/folder' } });
		mockQueries(definitions, { ...settings, syncIntervalHours: 12 });
		await client.invalidateQueries({ queryKey: ['definition-settings'] });
		await vi.waitFor(() =>
			expect(
				get.mock.calls.filter((call) => call[0] === '/api/v1/settings/definitions').length
			).toBeGreaterThan(1)
		);
		await vi.waitFor(() => expect((folder as HTMLInputElement).value).toBe('/new/folder'));

		put.mockResolvedValue({
			data: undefined,
			error: {
				type: 'https://unseenarr.invalid/problems/conflict',
				title: 'Conflict',
				status: 409,
				code: 'setting_overridden',
				detail: 'The environment sets this setting'
			}
		} as never);
		expect((screen.getByRole('button', { name: 'Save' }) as HTMLButtonElement).disabled).toBe(
			false
		);
		expect((folder as HTMLInputElement).value).toBe('/new/folder');
		expect((screen.getByRole('button', { name: 'Save' }) as HTMLButtonElement).disabled).toBe(
			false
		);
		await fireEvent.submit(formOf());
		expect(await screen.findByText('The environment sets this setting')).toBeTruthy();
		expect(formOf().textContent).toContain('The environment sets this setting');

		put.mockResolvedValue({
			data: undefined,
			error: {
				type: 'https://unseenarr.invalid/problems/validation',
				title: 'Validation failed',
				status: 422,
				code: 'validation',
				detail: 'Validation failed',
				errors: [{ field: 'commitsUrl', message: 'must be an https URL or empty for the default' }]
			}
		} as never);
		await fireEvent.input(commits, { target: { value: 'http://bad.test/commits' } });
		await fireEvent.submit(formOf());
		expect(await screen.findByText('must be an https URL or empty for the default')).toBeTruthy();
		expect(commits.getAttribute('aria-invalid')).toBe('true');

		put.mockResolvedValue({ data: settings, error: undefined } as never);
		await fireEvent.input(commits, { target: { value: settings.commitsUrl } });
		await fireEvent.submit(formOf());
		expect(await screen.findByText('Saved the definition source.')).toBeTruthy();
	});
});
