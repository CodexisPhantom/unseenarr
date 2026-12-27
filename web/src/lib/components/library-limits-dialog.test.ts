// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { QueryClient } from '@tanstack/svelte-query';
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
	const view = render(
		LibraryLimitsDialog,
		{ props: { open: true, library } },
		{ wrapper: QueryWrapper }
	);
	await screen.findByLabelText('Open requests per user');
	return view;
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

	it('keeps the dialog open and invalidates the saved library when the library changes while saving', async () => {
		const invalidate = vi.spyOn(QueryClient.prototype, 'invalidateQueries');
		get.mockResolvedValue({ data: defaults, error: undefined } as never);
		let resolvePut: (value: unknown) => void = () => {};
		put.mockReturnValue(
			new Promise((resolve) => {
				resolvePut = resolve;
			}) as never
		);
		const view = render(
			LibraryLimitsDialog,
			{ props: { open: true, library } },
			{ wrapper: QueryWrapper }
		);
		await screen.findByLabelText('Open requests per user');
		await fireEvent.click(screen.getByLabelText('Use the global default for open requests'));
		await fireEvent.input(screen.getByLabelText('Open requests per user'), {
			target: { value: '5' }
		});
		await fireEvent.submit(formOf());
		await vi.waitFor(() =>
			expect(put).toHaveBeenCalledWith('/api/v1/libraries/{id}/request-limits', {
				params: { path: { id: 1 } },
				body: { maxOpenPerUser: 5 }
			})
		);
		await view.rerender({ open: true, library: { ...library, id: 2, name: 'Shows' } });
		expect(screen.getByText('Request limits for Shows')).toBeTruthy();
		resolvePut({ data: defaults, error: undefined });
		await vi.waitFor(() =>
			expect(invalidate).toHaveBeenCalledWith({
				queryKey: ['library-request-limits', 1]
			})
		);
		expect(screen.getByText('Request limits for Shows')).toBeTruthy();
		expect(screen.queryByText('Request limits for Movies')).toBeNull();
	});

	it('refreshes fields using defaults when newer global values arrive', async () => {
		get.mockResolvedValueOnce({ data: defaults, error: undefined } as never);
		const newer: LibraryRequestLimits = {
			...defaults,
			globalMaxOpenPerUser: 30,
			globalExpiryDays: 10,
			effectiveMaxOpenPerUser: 30,
			effectiveExpiryDays: 10
		};
		get.mockResolvedValue({ data: newer, error: undefined } as never);
		put.mockResolvedValue({ data: newer, error: undefined } as never);
		const view = render(
			LibraryLimitsDialog,
			{ props: { open: true, library } },
			{ wrapper: QueryWrapper }
		);
		const max = (await screen.findByLabelText(
			'Open requests per user'
		)) as HTMLInputElement;
		expect(max.value).toBe('20');
		await view.rerender({ open: false, library });
		await view.rerender({ open: true, library });
		await vi.waitFor(() =>
			expect(
				(screen.getByLabelText('Open requests per user') as HTMLInputElement).value
			).toBe('30')
		);
		await fireEvent.click(screen.getByLabelText('Use the global default for open requests'));
		await fireEvent.click(screen.getByLabelText('Use the global default for request expiry'));
		expect((screen.getByLabelText('Open requests per user') as HTMLInputElement).value).toBe(
			'30'
		);
		expect((screen.getByLabelText('Request expiry, in days') as HTMLInputElement).value).toBe(
			'10'
		);
	});

	it('clears a field error when its checkbox toggles or its input changes', async () => {
		await renderWith();
		const invalid = {
			type: 'https://unseenarr.invalid/problems/validation',
			title: 'Validation failed',
			status: 422,
			code: 'validation',
			errors: [{ field: 'maxOpenPerUser', message: 'must be between 0 and 1000000' }]
		};
		put.mockResolvedValue({ data: undefined, error: invalid } as never);
		await fireEvent.click(screen.getByLabelText('Use the global default for open requests'));
		const max = screen.getByLabelText('Open requests per user') as HTMLInputElement;
		await fireEvent.input(max, { target: { value: '1000001' } });
		await fireEvent.submit(formOf());
		expect(await screen.findByText('must be between 0 and 1000000')).toBeTruthy();
		await fireEvent.input(max, { target: { value: '100' } });
		await vi.waitFor(() =>
			expect(screen.queryByText('must be between 0 and 1000000')).toBeNull()
		);
		await fireEvent.submit(formOf());
		expect(await screen.findByText('must be between 0 and 1000000')).toBeTruthy();
		await fireEvent.click(screen.getByLabelText('Use the global default for open requests'));
		expect(screen.queryByText('must be between 0 and 1000000')).toBeNull();
	});
});
