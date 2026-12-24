// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import ImportSection from '#lib/components/import-section.svelte';
import { session } from '#lib/session.svelte.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), PUT: vi.fn() }
}));

const get = vi.mocked(api.GET);
const put = vi.mocked(api.PUT);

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
		permissions: ['settings:read', 'settings:manage'],
		scopedPermissions: []
	};
});

const settings = {
	useHardlinks: true,
	skipFreeSpaceCheck: false,
	extraFileExtensions: 'srt',
	filesystemWarning: null,
	overridden: ['useHardlinks']
};

async function renderSection(value = settings) {
	get.mockResolvedValue({ data: value, error: undefined } as never);
	render(ImportSection, {}, { wrapper: QueryWrapper });
	await screen.findByLabelText('Subtitle extensions');
	const form = document.querySelector('form');
	if (!form) throw new Error('The import form did not render.');
	return form;
}

describe('import-section', () => {
	it('saves only changed fields when another field is overridden', async () => {
		put.mockResolvedValue({
			data: { ...settings, extraFileExtensions: 'srt,ass' },
			error: undefined
		} as never);
		const form = await renderSection();

		expect(screen.getByText('Set by an environment variable')).toBeTruthy();
		await fireEvent.input(screen.getByLabelText('Subtitle extensions'), {
			target: { value: 'srt,ass' }
		});
		await fireEvent.submit(form);

		await vi.waitFor(() =>
			expect(put).toHaveBeenCalledWith('/api/v1/settings/import', {
				body: { extraFileExtensions: 'srt,ass' }
			})
		);
	});

	it('leaves Save disabled and sends no PUT when nothing changed', async () => {
		const form = await renderSection();

		expect(
			(screen.getByRole('button', { name: 'Save' }) as HTMLButtonElement).disabled
		).toBe(true);
		await fireEvent.submit(form);
		expect(put).not.toHaveBeenCalled();
	});

	it('shows the environment variable named by a refused save', async () => {
		put.mockResolvedValue({
			data: undefined,
			error: {
				type: 'https://unseenarr.invalid/problems/setting_overridden',
				title: 'Conflict',
				status: 409,
				code: 'setting_overridden',
				detail: 'Change UNSEENARR_SETTING_IMPORT_EXTRA_FILE_EXTENSIONS in the environment instead.'
			}
		} as never);
		const form = await renderSection({ ...settings, overridden: [] });

		await fireEvent.input(screen.getByLabelText('Subtitle extensions'), {
			target: { value: 'srt,ass' }
		});
		await fireEvent.submit(form);

		expect(
			await screen.findByText(
				'Change UNSEENARR_SETTING_IMPORT_EXTRA_FILE_EXTENSIONS in the environment instead.'
			)
		).toBeTruthy();
	});
});
