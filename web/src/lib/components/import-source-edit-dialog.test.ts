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

function deferred<T>() {
	let resolve!: (value: T) => void;
	const promise = new Promise<T>((fulfil) => {
		resolve = fulfil;
	});
	return { promise, resolve };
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
		expect(screen.getByLabelText('API key').getAttribute('aria-describedby')).toContain(
			'import-source-api-key-hint'
		);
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

	it('asks for the API key again when the URL changes', async () => {
		patch.mockResolvedValue({ data: source } as never);
		const form = await renderDialog(source);
		expect(screen.getByText('The stored key is unchanged. Type a new key to replace it.')).toBeTruthy();
		await fireEvent.input(screen.getByLabelText('URL'), {
			target: { value: 'http://elsewhere:7878' }
		});
		expect(
			screen.getByText('Changing the URL requires entering the API key again.')
		).toBeTruthy();
		expect(screen.getByText('Enter the API key again to change the URL.')).toBeTruthy();
		expect((screen.getByRole('button', { name: 'Save' }) as HTMLButtonElement).disabled).toBe(
			true
		);
		await fireEvent.input(screen.getByLabelText('API key'), {
			target: { value: 'fresh-key' }
		});
		expect((screen.getByRole('button', { name: 'Save' }) as HTMLButtonElement).disabled).toBe(
			false
		);
		await fireEvent.submit(form);

		await vi.waitFor(() =>
			expect(patch).toHaveBeenCalledWith('/api/v1/import-sources/{id}', {
				params: { path: { id: 3 } },
				body: {
					name: 'Radarr',
					url: 'http://elsewhere:7878',
					apiKey: 'fresh-key'
				}
			})
		);
	});

	it('shows the current field problem instead of an old failure', async () => {
		patch.mockResolvedValue({
			data: undefined,
			error: {
				type: 'https://unseenarr.invalid/problems/import_running',
				title: 'Conflict',
				status: 409,
				code: 'import_running',
				detail: 'An import of this source is already running'
			}
		} as never);
		const form = await renderDialog(source);
		await fireEvent.submit(form);
		expect(await screen.findByText('An import of this source is already running')).toBeTruthy();
		await fireEvent.input(screen.getByLabelText('Name'), { target: { value: '   ' } });
		expect(await screen.findByText('Enter a name.')).toBeTruthy();
		expect(screen.queryByText('An import of this source is already running')).toBeNull();
	});

	it('disables Cancel and ignores a pending save for another source', async () => {
		const pending = deferred<{ data: ImportSource }>();
		const saved = vi.fn();
		patch.mockReturnValue(pending.promise as never);
		const view = render(
			ImportSourceEditDialog,
			{ props: { open: true, source, onsaved: saved } },
			{ wrapper: QueryWrapper }
		);
		await screen.findByLabelText('Name');
		const form = document.querySelector('form');
		if (!form) throw new Error('The import source form did not render.');
		await fireEvent.input(screen.getByLabelText('Name'), { target: { value: 'Main' } });
		await fireEvent.submit(form);
		await vi.waitFor(() => expect(patch).toHaveBeenCalled());
		await vi.waitFor(() =>
			expect((screen.getByRole('button', { name: 'Cancel' }) as HTMLButtonElement).disabled).toBe(
				true
			)
		);

		const other = { ...source, id: 4, name: 'Other', url: 'http://other:7878' };
		await view.rerender({ open: false, source });
		await view.rerender({ open: true, source: other });
		await screen.findByText('Edit Other');
		pending.resolve({ data: { ...source, name: 'Main' } });
		await new Promise((resolve) => setTimeout(resolve, 10));
		expect(screen.getByText('Edit Other')).toBeTruthy();
		expect(saved).not.toHaveBeenCalled();
	});

	it('does not write a failed save into another source dialog', async () => {
		const pending = deferred<{
			data: undefined;
			error: {
				type: string;
				title: string;
				status: number;
				code: string;
				detail: string;
			};
		}>();
		patch.mockReturnValue(pending.promise as never);
		const view = render(
			ImportSourceEditDialog,
			{ props: { open: true, source } },
			{ wrapper: QueryWrapper }
		);
		await screen.findByLabelText('Name');
		const form = document.querySelector('form');
		if (!form) throw new Error('The import source form did not render.');
		await fireEvent.submit(form);
		await vi.waitFor(() => expect(patch).toHaveBeenCalled());

		const other = { ...source, id: 5, name: 'Other', url: 'http://other:7878' };
		await view.rerender({ open: false, source });
		await view.rerender({ open: true, source: other });
		await screen.findByText('Edit Other');
		pending.resolve({
			data: undefined,
			error: {
				type: 'https://unseenarr.invalid/problems/import_running',
				title: 'Conflict',
				status: 409,
				code: 'import_running',
				detail: 'An import of this source is already running'
			}
		});
		await new Promise((resolve) => setTimeout(resolve, 10));
		expect(screen.queryByText('An import of this source is already running')).toBeNull();
		expect(screen.getByText('Edit Other')).toBeTruthy();
	});
});
