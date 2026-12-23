// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import ImportSourceEditDialog from '#lib/components/import-source-edit-dialog.svelte';
import type { ImportSource } from '#lib/import-sources.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { PATCH: vi.fn() }
}));

const patch = vi.mocked(api.PATCH);

afterEach(cleanup);
beforeEach(async () => {
	await setup();
	vi.clearAllMocks();
});

const source: ImportSource = {
	id: 3,
	kind: 'radarr',
	name: 'Radarr',
	url: 'http://radarr:7878',
	hasApiKey: true,
	apiKeyMustBeReentered: false,
	targetQualityProfileId: null,
	remotePath: null,
	localPath: null,
	position: 1,
	resources: ['rootFolders'],
	importQualityDefinitions: false,
	lastImportAt: null,
	createdAt: '2026-12-20T12:00:00.000Z'
};

async function renderDialog(value: ImportSource) {
	render(ImportSourceEditDialog, { props: { open: true, source: value } }, { wrapper: QueryWrapper });
	await screen.findByLabelText('Name');
	const form = document.querySelector('form');
	if (!form) throw new Error('The import source form did not render.');
	return form;
}

describe('import-source-edit-dialog', () => {
	it('flags an unreadable stored key and accepts a new key', async () => {
		patch.mockResolvedValue({
			data: { ...source, hasApiKey: true, apiKeyMustBeReentered: false }
		} as never);
		const form = await renderDialog({
			...source,
			hasApiKey: false,
			apiKeyMustBeReentered: true
		});
		expect(
			screen.getByText('The stored API key cannot be read. Enter it again.')
		).toBeTruthy();
		await fireEvent.input(screen.getByLabelText('API key'), {
			target: { value: 'fresh-key' }
		});
		await fireEvent.submit(form);

		await vi.waitFor(() =>
			expect(patch).toHaveBeenCalledWith('/api/v1/import-sources/{id}', {
				params: { path: { id: 3 } },
				body: {
					name: 'Radarr',
					url: 'http://radarr:7878',
					apiKey: 'fresh-key'
				}
			})
		);
	});

	it('keeps the stored key when the key field is left empty', async () => {
		patch.mockResolvedValue({ data: source } as never);
		const form = await renderDialog(source);
		expect(screen.getByLabelText('API key').getAttribute('placeholder')).toBe(
			'Leave empty to keep the stored key'
		);
		await fireEvent.input(screen.getByLabelText('Name'), { target: { value: 'Main' } });
		await fireEvent.submit(form);

		await vi.waitFor(() =>
			expect(patch).toHaveBeenCalledWith('/api/v1/import-sources/{id}', {
				params: { path: { id: 3 } },
				body: { name: 'Main', url: 'http://radarr:7878' }
			})
		);
	});

	it('refuses a blank name without calling the API and shows server field errors', async () => {
		patch.mockResolvedValue({
			data: undefined,
			error: {
				type: 'https://unseenarr.invalid/problems/validation',
				title: 'Validation failed',
				status: 422,
				code: 'validation',
				detail: 'Validation failed',
				errors: [{ field: 'url', message: 'must be a valid URL' }]
			}
		} as never);
		const form = await renderDialog(source);
		await fireEvent.input(screen.getByLabelText('Name'), { target: { value: '   ' } });
		await fireEvent.submit(form);
		expect(screen.getByText('Enter a name.')).toBeTruthy();
		expect(patch).not.toHaveBeenCalled();

		await fireEvent.input(screen.getByLabelText('Name'), { target: { value: 'Main' } });
		await fireEvent.submit(form);
		expect(await screen.findByText('must be a valid URL')).toBeTruthy();
		expect(screen.getByRole('button', { name: 'Save' })).toBeTruthy();
	});
});
