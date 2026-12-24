// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import RequestsSection from '#lib/components/requests-section.svelte';
import type { RequestSettings } from '#lib/settings-forms.js';
import { session } from '#lib/session.svelte.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), PUT: vi.fn() }
}));

const get = vi.mocked(api.GET);
const put = vi.mocked(api.PUT);

const settings: RequestSettings = {
	maxOpenPerUser: 20,
	expiryDays: 7,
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

async function renderWith(current: RequestSettings = settings) {
	get.mockResolvedValue({ data: current, error: undefined } as never);
	put.mockResolvedValue({ data: current, error: undefined } as never);
	render(RequestsSection, {}, { wrapper: QueryWrapper });
	await screen.findByLabelText('Open requests per user, per library');
}

function formOf() {
	const form = screen.getByRole('button', { name: 'Save' }).closest('form');
	if (!form) throw new Error('The requests form did not render.');
	return form;
}

describe('RequestsSection', () => {
	it('sends only the changed fields', async () => {
		await renderWith();
		await fireEvent.input(screen.getByLabelText('Request expiry, in days'), {
			target: { value: '14' }
		});
		await fireEvent.submit(formOf());

		await vi.waitFor(() =>
			expect(put).toHaveBeenCalledWith('/api/v1/settings/requests', {
				body: { expiryDays: 14 }
			})
		);
	});

	it('disables overridden fields and saves the others', async () => {
		await renderWith({ ...settings, overridden: ['maxOpenPerUser'] });
		expect(
			(screen.getByLabelText('Open requests per user, per library') as HTMLInputElement).disabled
		).toBe(true);
		expect(screen.getAllByText('Set by an environment variable').length).toBe(1);

		await fireEvent.input(screen.getByLabelText('Request expiry, in days'), {
			target: { value: '3' }
		});
		await fireEvent.submit(formOf());

		await vi.waitFor(() =>
			expect(put).toHaveBeenCalledWith('/api/v1/settings/requests', {
				body: { expiryDays: 3 }
			})
		);
	});

	it('blocks Save and shows an error while a number input is empty', async () => {
		await renderWith();
		await fireEvent.input(screen.getByLabelText('Request expiry, in days'), {
			target: { value: '3' }
		});
		await fireEvent.input(screen.getByLabelText('Open requests per user, per library'), {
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
		const input = screen.getByLabelText('Request expiry, in days') as HTMLInputElement;
		await fireEvent.input(input, { target: { value: '14' } });

		get.mockResolvedValue({
			data: { ...settings, expiryDays: 30 },
			error: undefined
		} as never);
		window.dispatchEvent(new Event('visibilitychange'));
		await vi.waitFor(() => expect(get).toHaveBeenCalledTimes(2));
		await new Promise((resolve) => setTimeout(resolve, 50));
		expect(input.value).toBe('14');
	});

	it('adopts new settings when the draft is unchanged', async () => {
		await renderWith();
		const input = screen.getByLabelText('Request expiry, in days') as HTMLInputElement;

		get.mockResolvedValue({
			data: { ...settings, expiryDays: 30 },
			error: undefined
		} as never);
		window.dispatchEvent(new Event('visibilitychange'));
		await vi.waitFor(() => expect(input.value).toBe('30'));
	});
});
