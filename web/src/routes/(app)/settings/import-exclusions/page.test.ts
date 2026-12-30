// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup, within } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import { session } from '#lib/session.svelte.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';
import ImportExclusionsPage from './+page.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), DELETE: vi.fn() }
}));

const get = vi.mocked(api.GET);
const del = vi.mocked(api.DELETE);

const matrix = {
	id: 1,
	kind: 'movie',
	tmdbId: 603,
	tvdbId: null,
	title: 'The Matrix',
	createdAt: '2026-12-05T14:30:00.000Z'
};

const expanse = {
	id: 2,
	kind: 'show',
	tmdbId: 63639,
	tvdbId: 280619,
	title: 'The Expanse',
	createdAt: '2026-12-06T09:00:00.000Z'
};

function signIn(permissions: string[]) {
	session.me = {
		user: {
			id: 'u1',
			name: 'Member',
			email: 'member@example.com',
			twoFactorEnabled: false,
			twoFactorRequired: false
		},
		roles: [],
		isOwner: false,
		permissions: permissions as never,
		scopedPermissions: []
	};
}

function mockList(answer: () => { data?: unknown; error?: unknown }) {
	get.mockImplementation((async (path: string) => {
		if (path === '/api/v1/import-exclusions') return answer();
		throw new Error(`Unexpected GET ${path}`);
	}) as never);
}

beforeEach(async () => {
	await setup();
});

afterEach(() => {
	cleanup();
	session.me = null;
	vi.clearAllMocks();
});

describe('import exclusions page', () => {
	it('requires library:read to show the page', async () => {
		signIn(['import:run']);
		render(ImportExclusionsPage, {}, { wrapper: QueryWrapper });
		expect(await screen.findByRole('heading', { name: 'No access' })).toBeTruthy();
		expect(screen.getByText('library:read')).toBeTruthy();
		expect(get).not.toHaveBeenCalled();
	});

	it('lists exclusions with kind, provider ids and date', async () => {
		signIn(['library:read', 'library:delete']);
		mockList(() => ({ data: [matrix, expanse], error: undefined }));
		render(ImportExclusionsPage, {}, { wrapper: QueryWrapper });

		expect(await screen.findByText('The Matrix')).toBeTruthy();
		expect(screen.getByText('The Expanse')).toBeTruthy();
		expect(screen.getByText('Movie')).toBeTruthy();
		expect(screen.getByText('TV show')).toBeTruthy();
		expect(screen.getByText('TMDB 603')).toBeTruthy();
		expect(screen.getByText('TMDB 63639, TVDB 280619')).toBeTruthy();
		expect(screen.getByText('2026-12-05')).toBeTruthy();
		expect(screen.getByText('2026-12-06')).toBeTruthy();
	});

	it('removes an exclusion after confirmation and reloads the list', async () => {
		signIn(['library:read', 'library:delete']);
		let items = [matrix, expanse];
		mockList(() => ({ data: items, error: undefined }));
		del.mockImplementation((async () => {
			items = [expanse];
			return { data: undefined, error: undefined };
		}) as never);
		render(ImportExclusionsPage, {}, { wrapper: QueryWrapper });

		const row = (await screen.findByText('The Matrix')).closest('tr');
		if (!row) throw new Error('The exclusion row did not render.');
		await fireEvent.click(within(row).getByRole('button', { name: 'Remove' }));

		const dialog = await screen.findByRole('alertdialog');
		expect(within(dialog).getByText('Remove this exclusion?')).toBeTruthy();
		expect(within(dialog).getByText('Unseenarr can add The Matrix again.')).toBeTruthy();
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Cancel' }));
		await vi.waitFor(() => expect(screen.queryByRole('alertdialog')).toBeNull());
		expect(del).not.toHaveBeenCalled();

		await fireEvent.click(within(row).getByRole('button', { name: 'Remove' }));
		const confirming = await screen.findByRole('alertdialog');
		await fireEvent.click(within(confirming).getByRole('button', { name: 'Remove' }));

		await vi.waitFor(() =>
			expect(del).toHaveBeenCalledExactlyOnceWith('/api/v1/import-exclusions/{id}', {
				params: { path: { id: 1 } }
			})
		);
		await vi.waitFor(() => expect(screen.queryByText('The Matrix')).toBeNull());
		expect(screen.getByText('The Expanse')).toBeTruthy();
	});

	it('keeps the exclusion when removal is refused', async () => {
		signIn(['library:read', 'library:delete']);
		mockList(() => ({ data: [matrix], error: undefined }));
		del.mockResolvedValue({
			data: undefined,
			error: { title: 'Forbidden', detail: 'The exclusion could not be removed.' }
		} as never);
		render(ImportExclusionsPage, {}, { wrapper: QueryWrapper });

		const row = (await screen.findByText('The Matrix')).closest('tr');
		if (!row) throw new Error('The exclusion row did not render.');
		await fireEvent.click(within(row).getByRole('button', { name: 'Remove' }));
		const dialog = await screen.findByRole('alertdialog');
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Remove' }));

		const alert = await screen.findByRole('alert');
		expect(alert.textContent).toContain('The exclusion could not be removed.');
		expect(screen.getByText('The Matrix')).toBeTruthy();
	});

	it('clears a previous failure when the next removal starts', async () => {
		signIn(['library:read', 'library:delete']);
		mockList(() => ({ data: [matrix, expanse], error: undefined }));
		del.mockResolvedValueOnce({
			data: undefined,
			error: { title: 'Forbidden', detail: 'The exclusion could not be removed.' }
		} as never);
		let answer!: (value: unknown) => void;
		del.mockReturnValueOnce(new Promise((resolve) => (answer = resolve)) as never);
		render(ImportExclusionsPage, {}, { wrapper: QueryWrapper });

		const matrixRow = (await screen.findByText('The Matrix')).closest('tr');
		if (!matrixRow) throw new Error('The Matrix row did not render.');
		await fireEvent.click(within(matrixRow).getByRole('button', { name: 'Remove' }));
		const first = await screen.findByRole('alertdialog');
		await fireEvent.click(within(first).getByRole('button', { name: 'Remove' }));
		const alert = await screen.findByRole('alert');
		expect(alert.textContent).toContain('The exclusion could not be removed.');

		const expanseRow = screen.getByText('The Expanse').closest('tr');
		if (!expanseRow) throw new Error('The Expanse row did not render.');
		await fireEvent.click(within(expanseRow).getByRole('button', { name: 'Remove' }));
		const second = await screen.findByRole('alertdialog');
		expect(within(second).getByText('Unseenarr can add The Expanse again.')).toBeTruthy();
		await fireEvent.click(within(second).getByRole('button', { name: 'Remove' }));
		await vi.waitFor(() => expect(del).toHaveBeenCalledTimes(2));
		expect(screen.queryByRole('alert')).toBeNull();

		answer({ data: undefined, error: undefined });
		await vi.waitFor(() =>
			expect(
				screen
					.getAllByRole('button', { name: 'Remove' })
					.every((button) => !button.hasAttribute('disabled'))
			).toBe(true)
		);
	});

	it('hides Remove without library:delete and explains why', async () => {
		signIn(['library:read']);
		mockList(() => ({ data: [matrix], error: undefined }));
		render(ImportExclusionsPage, {}, { wrapper: QueryWrapper });

		expect(await screen.findByText('The Matrix')).toBeTruthy();
		expect(screen.queryByRole('button', { name: 'Remove' })).toBeNull();
		expect(screen.queryByRole('columnheader', { name: 'Actions' })).toBeNull();
		expect(screen.getByText(/Removing an exclusion needs/).textContent).toContain('library:delete');
	});

	it('shows the empty state when nothing is excluded', async () => {
		signIn(['library:read', 'library:delete']);
		mockList(() => ({ data: [], error: undefined }));
		render(ImportExclusionsPage, {}, { wrapper: QueryWrapper });

		expect(await screen.findByText('No titles are excluded from imports.')).toBeTruthy();
	});

	it('shows the load error', async () => {
		signIn(['library:read']);
		mockList(() => ({
			data: undefined,
			error: { title: 'Internal Server Error', detail: 'The import exclusions could not be loaded.' }
		}));
		render(ImportExclusionsPage, {}, { wrapper: QueryWrapper });

		const alert = await screen.findByRole('alert');
		expect(alert.textContent).toContain('The import exclusions could not be loaded.');
	});
});
