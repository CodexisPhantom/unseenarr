// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import SearchSection from '#lib/components/search-section.svelte';
import type { SearchSettings } from '#lib/settings-forms.js';
import { session } from '#lib/session.svelte.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), PUT: vi.fn() }
}));

const get = vi.mocked(api.GET);
const put = vi.mocked(api.PUT);

const settings: SearchSettings = {
	minimumSeeders: 1,
	missingRunLimit: 10,
	missingSearchDelayMs: 1000,
	rankAutomaticIndexers: true,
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

async function renderWith(current: SearchSettings = settings) {
	get.mockResolvedValue({ data: current, error: undefined } as never);
	put.mockResolvedValue({ data: current, error: undefined } as never);
	render(SearchSection, {}, { wrapper: QueryWrapper });
	await screen.findByLabelText('Minimum seeders');
}

function formOf() {
	const form = screen.getByRole('button', { name: 'Save' }).closest('form');
	if (!form) throw new Error('The search form did not render.');
	return form;
}

describe('SearchSection', () => {
	it('sends only the changed fields', async () => {
		await renderWith();
		await fireEvent.input(screen.getByLabelText('Minimum seeders'), {
			target: { value: '4' }
		});
		await fireEvent.submit(formOf());

		await vi.waitFor(() =>
			expect(put).toHaveBeenCalledWith('/api/v1/settings/search', {
				body: { minimumSeeders: 4 }
			})
		);
	});

	it('disables overridden fields and saves the others', async () => {
		await renderWith({ ...settings, overridden: ['minimumSeeders'] });
		expect((screen.getByLabelText('Minimum seeders') as HTMLInputElement).disabled).toBe(true);
		expect(screen.getAllByText('Set by an environment variable').length).toBe(1);

		await fireEvent.input(screen.getByLabelText('Wanted items per missing-search run'), {
			target: { value: '5' }
		});
		await fireEvent.submit(formOf());

		await vi.waitFor(() =>
			expect(put).toHaveBeenCalledWith('/api/v1/settings/search', {
				body: { missingRunLimit: 5 }
			})
		);
	});

	it('sends the changed indexer ranking switch', async () => {
		await renderWith();
		await fireEvent.click(screen.getByLabelText('Rank indexers for automatic searches'));
		await fireEvent.submit(formOf());

		await vi.waitFor(() =>
			expect(put).toHaveBeenCalledWith('/api/v1/settings/search', {
				body: { rankAutomaticIndexers: false }
			})
		);
	});

	it('blocks Save and shows an error while a number input is empty', async () => {
		await renderWith();
		await fireEvent.input(screen.getByLabelText('Minimum seeders'), {
			target: { value: '4' }
		});
		await fireEvent.input(screen.getByLabelText('Pause between searches, in milliseconds'), {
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
		const input = screen.getByLabelText('Minimum seeders') as HTMLInputElement;
		await fireEvent.input(input, { target: { value: '4' } });

		get.mockResolvedValue({
			data: { ...settings, minimumSeeders: 9 },
			error: undefined
		} as never);
		window.dispatchEvent(new Event('visibilitychange'));
		await vi.waitFor(() => expect(get).toHaveBeenCalledTimes(2));
		await new Promise((resolve) => setTimeout(resolve, 50));
		expect(input.value).toBe('4');
	});

	it('resets the draft from the saved response', async () => {
		await renderWith();
		const input = screen.getByLabelText('Minimum seeders') as HTMLInputElement;
		const saved = { ...settings, minimumSeeders: 5 };
		get.mockResolvedValue({ data: saved, error: undefined } as never);
		put.mockResolvedValue({ data: saved, error: undefined } as never);
		await fireEvent.input(input, { target: { value: '4' } });
		await fireEvent.submit(formOf());
		await vi.waitFor(() => expect(put).toHaveBeenCalled());
		await vi.waitFor(() => expect(input.value).toBe('5'));
	});

	it('adopts new settings when the draft is unchanged', async () => {
		await renderWith();
		const input = screen.getByLabelText('Minimum seeders') as HTMLInputElement;

		get.mockResolvedValue({
			data: { ...settings, minimumSeeders: 9 },
			error: undefined
		} as never);
		window.dispatchEvent(new Event('visibilitychange'));
		await vi.waitFor(() => expect(input.value).toBe('9'));
	});
});
