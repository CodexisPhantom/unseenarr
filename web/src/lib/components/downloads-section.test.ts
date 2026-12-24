// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import DownloadsSection from '#lib/components/downloads-section.svelte';
import type { DownloadSettings } from '#lib/settings-forms.js';
import { session } from '#lib/session.svelte.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), PUT: vi.fn() }
}));

const get = vi.mocked(api.GET);
const put = vi.mocked(api.PUT);

const settings: DownloadSettings = {
	stalledTimeoutMinutes: 360,
	compatRefreshIntervalSeconds: 5,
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
		permissions: ['settings:read', 'settings:manage'],
		scopedPermissions: []
	};
});

async function renderWith(current: DownloadSettings = settings) {
	get.mockResolvedValue({ data: current, error: undefined } as never);
	put.mockResolvedValue({ data: current, error: undefined } as never);
	render(DownloadsSection, {}, { wrapper: QueryWrapper });
	await screen.findByLabelText('Stall timeout, in minutes');
}

function formOf() {
	const form = screen.getByRole('button', { name: 'Save' }).closest('form');
	if (!form) throw new Error('The downloads form did not render.');
	return form;
}

describe('DownloadsSection', () => {
	it('sends only the changed fields', async () => {
		await renderWith();
		await fireEvent.input(screen.getByLabelText('Compatibility API refresh, in seconds'), {
			target: { value: '30' }
		});
		await fireEvent.submit(formOf());

		await vi.waitFor(() =>
			expect(put).toHaveBeenCalledWith('/api/v1/settings/downloads', {
				body: { compatRefreshIntervalSeconds: 30 }
			})
		);
	});

	it('disables overridden fields and saves the others', async () => {
		await renderWith({ ...settings, overridden: ['stalledTimeoutMinutes'] });
		expect(
			(screen.getByLabelText('Stall timeout, in minutes') as HTMLInputElement).disabled
		).toBe(true);
		expect(screen.getAllByText('Set by an environment variable').length).toBe(1);

		await fireEvent.input(screen.getByLabelText('Compatibility API refresh, in seconds'), {
			target: { value: '12' }
		});
		await fireEvent.submit(formOf());

		await vi.waitFor(() =>
			expect(put).toHaveBeenCalledWith('/api/v1/settings/downloads', {
				body: { compatRefreshIntervalSeconds: 12 }
			})
		);
	});

	it('blocks Save and shows an error while a number input is empty', async () => {
		await renderWith();
		await fireEvent.input(screen.getByLabelText('Compatibility API refresh, in seconds'), {
			target: { value: '12' }
		});
		await fireEvent.input(screen.getByLabelText('Stall timeout, in minutes'), {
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
		const input = screen.getByLabelText('Stall timeout, in minutes') as HTMLInputElement;
		await fireEvent.input(input, { target: { value: '60' } });

		get.mockResolvedValue({
			data: { ...settings, stalledTimeoutMinutes: 90 },
			error: undefined
		} as never);
		window.dispatchEvent(new Event('visibilitychange'));
		await vi.waitFor(() => expect(get).toHaveBeenCalledTimes(2));
		await new Promise((resolve) => setTimeout(resolve, 50));
		expect(input.value).toBe('60');
	});

	it('adopts new settings when the draft is unchanged', async () => {
		await renderWith();
		const input = screen.getByLabelText('Stall timeout, in minutes') as HTMLInputElement;

		get.mockResolvedValue({
			data: { ...settings, stalledTimeoutMinutes: 90 },
			error: undefined
		} as never);
		window.dispatchEvent(new Event('visibilitychange'));
		await vi.waitFor(() => expect(input.value).toBe('90'));
	});
});
