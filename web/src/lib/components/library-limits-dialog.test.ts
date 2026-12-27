// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import LibraryLimitsDialog from '#lib/components/library-limits-dialog.svelte';
import type { components } from '#lib/api/schema.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), PUT: vi.fn() }
}));

const get = vi.mocked(api.GET);
const put = vi.mocked(api.PUT);

type Library = components['schemas']['Library'];
type LibraryRequestLimits = components['schemas']['LibraryRequestLimits'];

const library: Library = {
	id: 1,
	name: 'Movies',
	rootFolderIds: [],
	createdAt: '2026-01-01T00:00:00.000Z',
	updatedAt: '2026-01-01T00:00:00.000Z'
};

const defaults: LibraryRequestLimits = {
	maxOpenPerUser: null,
	expiryDays: null,
	globalMaxOpenPerUser: 20,
	globalExpiryDays: 7,
	effectiveMaxOpenPerUser: 20,
	effectiveExpiryDays: 7
};

afterEach(() => {
	cleanup();
	vi.clearAllMocks();
});

beforeEach(async () => {
	await setup();
});

async function renderWith(current: LibraryRequestLimits = defaults) {
	get.mockResolvedValue({ data: current, error: undefined } as never);
	put.mockResolvedValue({ data: current, error: undefined } as never);
	render(LibraryLimitsDialog, { props: { open: true, library } }, { wrapper: QueryWrapper });
	await screen.findByLabelText('Open requests per user');
	return current;
}

function formOf() {
	const form = screen.getByRole('button', { name: 'Save' }).closest('form');
	if (!form) throw new Error('The request limits form did not render.');
	return form;
}

describe('LibraryLimitsDialog', () => {
	it('shows the global defaults while no override is set', async () => {
		await renderWith();
		const max = screen.getByLabelText('Open requests per user') as HTMLInputElement;
		const expiry = screen.getByLabelText('Request expiry, in days') as HTMLInputElement;
		expect(max.disabled).toBe(true);
		expect(max.value).toBe('20');
		expect(expiry.disabled).toBe(true);
		expect(expiry.value).toBe('7');
		expect(
			(
				screen.getByLabelText('Use the global default for open requests') as HTMLInputElement
			).getAttribute('aria-checked')
		).toBe('true');
		expect((screen.getByRole('button', { name: 'Save' }) as HTMLButtonElement).disabled).toBe(
			true
		);
	});

	it('sets a limit and sends only the changed field', async () => {
		await renderWith();
		await fireEvent.click(screen.getByLabelText('Use the global default for open requests'));
		const max = screen.getByLabelText('Open requests per user') as HTMLInputElement;
		expect(max.disabled).toBe(false);
		await fireEvent.input(max, { target: { value: '5' } });
		await fireEvent.submit(formOf());

		await vi.waitFor(() =>
			expect(put).toHaveBeenCalledWith('/api/v1/libraries/{id}/request-limits', {
				params: { path: { id: 1 } },
				body: { maxOpenPerUser: 5 }
			})
		);
	});

	it('shows stored overrides and sends null to remove them', async () => {
		await renderWith({
			...defaults,
			maxOpenPerUser: 5,
			expiryDays: 30,
			effectiveMaxOpenPerUser: 5,
			effectiveExpiryDays: 30
		});
		expect((screen.getByLabelText('Open requests per user') as HTMLInputElement).value).toBe('5');
		expect((screen.getByLabelText('Request expiry, in days') as HTMLInputElement).value).toBe(
			'30'
		);
		expect((screen.getByRole('button', { name: 'Save' }) as HTMLButtonElement).disabled).toBe(
			true
		);

		await fireEvent.click(screen.getByLabelText('Use the global default for open requests'));
		await fireEvent.click(screen.getByLabelText('Use the global default for request expiry'));
		await fireEvent.submit(formOf());

		await vi.waitFor(() =>
			expect(put).toHaveBeenCalledWith('/api/v1/libraries/{id}/request-limits', {
				params: { path: { id: 1 } },
				body: { maxOpenPerUser: null, expiryDays: null }
			})
		);
	});

	it('blocks Save and shows an error while a custom limit is empty', async () => {
		await renderWith();
		await fireEvent.click(screen.getByLabelText('Use the global default for request expiry'));
		await fireEvent.input(screen.getByLabelText('Request expiry, in days'), {
			target: { value: '' }
		});

		expect(await screen.findByText('Enter a number.')).toBeTruthy();
		expect((screen.getByRole('button', { name: 'Save' }) as HTMLButtonElement).disabled).toBe(
			true
		);
		await fireEvent.submit(formOf());
		expect(put).not.toHaveBeenCalled();
	});
});
