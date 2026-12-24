// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import ImportSection from '#lib/components/import-section.svelte';
import type { ImportSettings } from '#lib/settings-forms.js';
import { session } from '#lib/session.svelte.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), PUT: vi.fn() }
}));

const get = vi.mocked(api.GET);
const put = vi.mocked(api.PUT);

const settings: ImportSettings = {
	useHardlinks: true,
	skipFreeSpaceCheck: false,
	extraFileExtensions: 'srt,ass',
	requestTimeoutSeconds: 300,
	filesystemWarning: null,
	overridden: []
};

const overriddenSettings: ImportSettings = {
	...settings,
	extraFileExtensions: 'srt',
	overridden: ['useHardlinks']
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
		permissions: ['settings:read', 'settings:manage'],
		scopedPermissions: []
	};
});

async function renderWith(current: ImportSettings = settings) {
	get.mockResolvedValue({ data: current, error: undefined } as never);
	put.mockResolvedValue({ data: current, error: undefined } as never);
	render(ImportSection, {}, { wrapper: QueryWrapper });
	await screen.findByLabelText('Import source timeout, in seconds');
}

function formOf() {
	const form = screen.getByRole('button', { name: 'Save' }).closest('form');
	if (!form) throw new Error('The import form did not render.');
	return form;
}

describe('ImportSection', () => {
	it('sends only the changed timeout', async () => {
		await renderWith();
		await fireEvent.input(screen.getByLabelText('Import source timeout, in seconds'), {
			target: { value: '45' }
		});
		await fireEvent.submit(formOf());

		await vi.waitFor(() =>
			expect(put).toHaveBeenCalledWith('/api/v1/settings/import', {
				body: { requestTimeoutSeconds: 45 }
			})
		);
	});

	it('blocks Save and shows an error while the timeout is empty', async () => {
		await renderWith();
		await fireEvent.input(screen.getByLabelText('Import source timeout, in seconds'), {
			target: { value: '' }
		});

		expect((screen.getByRole('button', { name: 'Save' }) as HTMLButtonElement).disabled).toBe(
			true
		);
		expect(await screen.findByText('Enter a number.')).toBeTruthy();
		await fireEvent.submit(formOf());
		expect(put).not.toHaveBeenCalled();
	});

	it('keeps unsaved edits when the query refetches', async () => {
		await renderWith();
		const input = screen.getByLabelText('Import source timeout, in seconds') as HTMLInputElement;
		await fireEvent.input(input, { target: { value: '45' } });

		get.mockResolvedValue({
			data: { ...settings, requestTimeoutSeconds: 120 },
			error: undefined
		} as never);
		window.dispatchEvent(new Event('visibilitychange'));
		await vi.waitFor(() => expect(get).toHaveBeenCalledTimes(2));
		await new Promise((resolve) => setTimeout(resolve, 50));
		expect(input.value).toBe('45');
	});

	it('saves only changed fields when another field is overridden', async () => {
		await renderWith(overriddenSettings);
		put.mockResolvedValue({
			data: { ...overriddenSettings, extraFileExtensions: 'srt,ass' },
			error: undefined
		} as never);

		expect(screen.getByText('Set by an environment variable')).toBeTruthy();
		await fireEvent.input(screen.getByLabelText('Subtitle extensions'), {
			target: { value: 'srt,ass' }
		});
		await fireEvent.submit(formOf());

		await vi.waitFor(() =>
			expect(put).toHaveBeenCalledWith('/api/v1/settings/import', {
				body: { extraFileExtensions: 'srt,ass' }
			})
		);
	});

	it('leaves Save disabled and sends no PUT when nothing changed', async () => {
		await renderWith(overriddenSettings);

		expect(
			(screen.getByRole('button', { name: 'Save' }) as HTMLButtonElement).disabled
		).toBe(true);
		await fireEvent.submit(formOf());
		expect(put).not.toHaveBeenCalled();
	});

	it('shows the environment variable named by a refused save', async () => {
		await renderWith({ ...overriddenSettings, overridden: [] });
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

		await fireEvent.input(screen.getByLabelText('Subtitle extensions'), {
			target: { value: 'srt,ass' }
		});
		await fireEvent.submit(formOf());

		expect(
			await screen.findByText(
				'Change UNSEENARR_SETTING_IMPORT_EXTRA_FILE_EXTENSIONS in the environment instead.'
			)
		).toBeTruthy();
	});
});
