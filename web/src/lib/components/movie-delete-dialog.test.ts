// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup, within } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { goto } from '$app/navigation';
import { api } from '#lib/api/client.js';
import MovieDeleteDialog from '#lib/components/movie-delete-dialog.svelte';
import type { Movie } from '#lib/library.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';

vi.mock('$app/navigation', () => ({ goto: vi.fn() }));
vi.mock('$app/paths', () => ({
	resolve: (path: string) => (path.startsWith('/') ? path : `/${path}`)
}));
vi.mock('#lib/api/client.js', () => ({
	api: { DELETE: vi.fn() }
}));

const del = vi.mocked(api.DELETE);

const movie: Movie = {
	id: 42,
	tmdbId: 603,
	title: 'The Matrix',
	sortTitle: 'matrix',
	year: 1999,
	monitored: true,
	minimumAvailability: 'released',
	status: 'released',
	folderName: 'The Matrix (1999)',
	rootFolderId: 1,
	tags: [],
	addedAt: '2026-01-01T00:00:00.000Z',
	updatedAt: '2026-01-01T00:00:00.000Z',
	profiles: []
};

async function renderDialog() {
	render(MovieDeleteDialog, { props: { open: true, movie } }, { wrapper: QueryWrapper });
	return screen.findByRole('alertdialog');
}

beforeEach(async () => {
	await setup();
	del.mockResolvedValue({ data: undefined, error: undefined } as never);
});

afterEach(() => {
	cleanup();
	vi.clearAllMocks();
});

describe('MovieDeleteDialog', () => {
	it('sends addImportExclusion=true when Exclude from imports is ticked', async () => {
		const dialog = await renderDialog();
		await fireEvent.click(
			within(dialog).getByRole('checkbox', { name: /Exclude from imports/ })
		);
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Delete' }));

		await vi.waitFor(() => expect(goto).toHaveBeenCalledWith('/library'));
		expect(del).toHaveBeenCalledExactlyOnceWith('/api/v1/movies/{id}', {
			params: { path: { id: 42 }, query: { deleteFiles: false, addImportExclusion: true } }
		});
	});

	it('sends both options when both boxes are ticked', async () => {
		const dialog = await renderDialog();
		await fireEvent.click(
			within(dialog).getByRole('checkbox', { name: /Also delete the movie folder/ })
		);
		await fireEvent.click(
			within(dialog).getByRole('checkbox', { name: /Exclude from imports/ })
		);
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Delete' }));

		await vi.waitFor(() => expect(goto).toHaveBeenCalledWith('/library'));
		expect(del).toHaveBeenCalledExactlyOnceWith('/api/v1/movies/{id}', {
			params: { path: { id: 42 }, query: { deleteFiles: true, addImportExclusion: true } }
		});
	});

	it('keeps the dialog open when the delete is refused', async () => {
		del.mockResolvedValue({
			data: undefined,
			error: { title: 'Conflict', detail: 'The movie has active downloads.' }
		} as never);
		const dialog = await renderDialog();
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Delete' }));

		const alert = await within(dialog).findByRole('alert');
		expect(alert.textContent).toContain('The movie has active downloads.');
		expect(screen.getByRole('alertdialog')).toBe(dialog);
		expect(goto).not.toHaveBeenCalled();
	});
});
