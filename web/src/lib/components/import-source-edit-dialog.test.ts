// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import ImportSourceEditDialog from '#lib/components/import-source-edit-dialog.svelte';
import type { ImportSource } from '#lib/import-sources.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), PATCH: vi.fn() }
}));

const get = vi.mocked(api.GET);
const patch = vi.mocked(api.PATCH);

const profiles = [
	{ id: 10, name: 'HD-1080p', mediaKind: 'movie' },
	{ id: 11, name: 'Ultra-HD', mediaKind: 'movie' },
	{ id: 12, name: 'Shows HD', mediaKind: 'show' }
];

afterEach(cleanup);
beforeEach(async () => {
	await setup();
	vi.clearAllMocks();
	get.mockResolvedValue({ data: profiles, error: undefined } as never);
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

const prowlarr: ImportSource = {
	...source,
	id: 4,
	kind: 'prowlarr',
	name: 'Prowlarr',
	url: 'http://prowlarr:9696',
	resources: ['indexers']
};

function radarrBody(overrides: Record<string, unknown> = {}) {
	return {
		name: 'Radarr',
		url: 'http://radarr:7878',
		resources: ['rootFolders'],
		targetQualityProfileId: null,
		remotePath: null,
		localPath: null,
		importQualityDefinitions: false,
		...overrides
	};
}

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

async function chooseProfile(label: string) {
	const trigger = screen.getByRole('combobox', { name: 'Quality profile' });
	await fireEvent.pointerDown(trigger, { button: 0, pointerType: 'mouse' });
	const option = await screen.findByRole('option', { name: label });
	await fireEvent.pointerDown(option, { pointerType: 'mouse', clientX: 0, clientY: 0 });
	await fireEvent.pointerUp(option, { pointerType: 'mouse', clientX: 0, clientY: 0 });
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
				body: { ...radarrBody(), apiKey: 'fresh-key' }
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
				body: radarrBody({ name: 'Main' })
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

	it('marks invalid fields and labels the resource checkbox group', async () => {
		const form = await renderDialog(source);
		expect(screen.getByRole('group', { name: 'Resources' })).toBeTruthy();
		const name = screen.getByLabelText('Name');
		expect(name.getAttribute('aria-invalid')).toBe('false');
		await fireEvent.input(name, { target: { value: '   ' } });
		expect(name.getAttribute('aria-invalid')).toBe('true');
		expect(name.closest('[data-slot="field"]')?.getAttribute('data-invalid')).toBe('true');
		expect(form.textContent).toContain('Enter a name.');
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
				body: radarrBody({ url: 'http://elsewhere:7878', apiKey: 'fresh-key' })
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

	it('changes the target quality profile', async () => {
		patch.mockResolvedValue({ data: source } as never);
		const form = await renderDialog(source);
		const toggle = await screen.findByRole('switch', {
			name: /Give every movie one quality profile/
		});
		await vi.waitFor(() => expect((toggle as HTMLButtonElement).disabled).toBe(false));
		await fireEvent.click(toggle);
		expect(screen.getByRole('combobox', { name: 'Quality profile' }).textContent).toContain(
			'HD-1080p'
		);
		expect(screen.queryByText('Shows HD')).toBeNull();

		await chooseProfile('Ultra-HD');
		await fireEvent.submit(form);

		await vi.waitFor(() =>
			expect(patch).toHaveBeenCalledWith('/api/v1/import-sources/{id}', {
				params: { path: { id: 3 } },
				body: radarrBody({ targetQualityProfileId: 11 })
			})
		);
	});

	it('clears a stored target profile and path mapping', async () => {
		patch.mockResolvedValue({ data: source } as never);
		const configured = {
			...source,
			targetQualityProfileId: 10,
			remotePath: '/movies',
			localPath: 'D:/Movies'
		};
		const form = await renderDialog(configured);
		await fireEvent.click(
			screen.getByRole('switch', { name: /Give every movie one quality profile/ })
		);
		await fireEvent.click(
			screen.getByRole('switch', { name: /The source sees the files under another path/ })
		);
		await fireEvent.submit(form);

		await vi.waitFor(() =>
			expect(patch).toHaveBeenCalledWith('/api/v1/import-sources/{id}', {
				params: { path: { id: 3 } },
				body: radarrBody()
			})
		);
	});

	it('sends both paths when path mapping is switched on', async () => {
		patch.mockResolvedValue({ data: source } as never);
		const form = await renderDialog(source);
		await fireEvent.click(
			screen.getByRole('switch', { name: /The source sees the files under another path/ })
		);
		await fireEvent.submit(form);
		expect(screen.getByText('Enter the path on the source.')).toBeTruthy();
		expect(screen.getByText('Enter the path on this machine.')).toBeTruthy();
		expect(patch).not.toHaveBeenCalled();

		await fireEvent.input(screen.getByLabelText('Path on the source'), {
			target: { value: ' /movies ' }
		});
		await fireEvent.input(screen.getByLabelText('Path on this machine'), {
			target: { value: ' D:/Movies ' }
		});
		await fireEvent.submit(form);

		await vi.waitFor(() =>
			expect(patch).toHaveBeenCalledWith('/api/v1/import-sources/{id}', {
				params: { path: { id: 3 } },
				body: radarrBody({ remotePath: '/movies', localPath: 'D:/Movies' })
			})
		);
	});

	it('changes resource groups and quality size import', async () => {
		patch.mockResolvedValue({ data: source } as never);
		const form = await renderDialog(source);
		await fireEvent.click(await screen.findByRole('checkbox', { name: 'Indexers' }));
		await fireEvent.click(
			screen.getByRole('switch', {
				name: /Apply the source's quality sizes to the global limits/
			})
		);
		await fireEvent.submit(form);

		await vi.waitFor(() =>
			expect(patch).toHaveBeenCalledWith('/api/v1/import-sources/{id}', {
				params: { path: { id: 3 } },
				body: radarrBody({
					resources: ['rootFolders', 'indexers'],
					importQualityDefinitions: true
				})
			})
		);
	});

	it('edits a Prowlarr source with only the Prowlarr settings', async () => {
		patch.mockResolvedValue({ data: prowlarr } as never);
		get.mockClear();
		const form = await renderDialog(prowlarr);
		expect(screen.queryByRole('switch', { name: /Give every/ })).toBeNull();
		expect(
			screen.queryByRole('switch', { name: /The source sees the files under another path/ })
		).toBeNull();
		expect(
			screen.queryByRole('switch', { name: /quality sizes/ })
		).toBeNull();
		expect(screen.getByRole('checkbox', { name: 'Indexers' })).toBeTruthy();
		await fireEvent.input(screen.getByLabelText('Name'), {
			target: { value: 'Prowlarr renamed' }
		});
		await fireEvent.submit(form);

		await vi.waitFor(() =>
			expect(patch).toHaveBeenCalledWith('/api/v1/import-sources/{id}', {
				params: { path: { id: 4 } },
				body: {
					name: 'Prowlarr renamed',
					url: 'http://prowlarr:9696',
					resources: ['indexers'],
					targetQualityProfileId: null,
					remotePath: null,
					localPath: null,
					importQualityDefinitions: false
				}
			})
		);
		expect(get).not.toHaveBeenCalled();
	});

	it('uses show profiles and leaves Radarr-only settings out for a Sonarr source', async () => {
		const sonarr: ImportSource = {
			...source,
			id: 5,
			kind: 'sonarr',
			name: 'Sonarr',
			url: 'http://sonarr:8989',
			resources: ['rootFolders', 'series']
		};
		patch.mockResolvedValue({ data: sonarr } as never);
		const form = await renderDialog(sonarr);
		const toggle = await screen.findByRole('switch', {
			name: /Give every show one quality profile/
		});
		await vi.waitFor(() => expect((toggle as HTMLButtonElement).disabled).toBe(false));
		await fireEvent.click(toggle);
		expect(
			screen.queryByRole('switch', { name: /quality sizes/ })
		).toBeNull();
		await fireEvent.submit(form);

		await vi.waitFor(() =>
			expect(patch).toHaveBeenCalledWith('/api/v1/import-sources/{id}', {
				params: { path: { id: 5 } },
				body: {
					name: 'Sonarr',
					url: 'http://sonarr:8989',
					resources: ['rootFolders', 'series'],
					targetQualityProfileId: 12,
					remotePath: null,
					localPath: null,
					importQualityDefinitions: false
				}
			})
		);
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
