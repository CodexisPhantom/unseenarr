// @vitest-environment jsdom
import { QueryClient } from '@tanstack/svelte-query';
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
	it('sends addImportExclusion=false by default', async () => {
		const dialog = await renderDialog();
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Delete' }));

		await vi.waitFor(() => expect(goto).toHaveBeenCalledWith('/library'));
		expect(del).toHaveBeenCalledExactlyOnceWith('/api/v1/movies/{id}', {
			params: { path: { id: 42 }, query: { deleteFiles: false, addImportExclusion: false } }
		});
	});

	it('links the exclusion helper text to the checkbox', async () => {
		const dialog = await renderDialog();
		const exclude = within(dialog).getByRole('checkbox', { name: /Exclude from imports/ });
		const id = exclude.getAttribute('aria-describedby');
		expect(id).toBe('movie-import-exclusion-help');
		const help = dialog.querySelector(`#${id}`)?.textContent?.replace(/\s+/g, ' ');
		expect(help).toContain('not added again from any source');
		expect(help).toContain('manual adds and request fulfilment');
	});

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

	it('resets both checkboxes and the error when reopened', async () => {
		del.mockResolvedValue({
			data: undefined,
			error: { title: 'Conflict', detail: 'Still in use.' }
		} as never);
		const view = render(
			MovieDeleteDialog,
			{ props: { open: true, movie } },
			{ wrapper: QueryWrapper }
		);
		const dialog = await screen.findByRole('alertdialog');
		const folder = within(dialog).getByRole('checkbox', {
			name: /Also delete the movie folder/
		});
		const exclude = within(dialog).getByRole('checkbox', { name: /Exclude from imports/ });
		await fireEvent.click(folder);
		await fireEvent.click(exclude);
		expect(folder.getAttribute('aria-checked')).toBe('true');
		expect(exclude.getAttribute('aria-checked')).toBe('true');
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Delete' }));
		expect(await within(dialog).findByText('Still in use.')).toBeTruthy();
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Cancel' }));
		await vi.waitFor(() => expect(screen.queryByRole('alertdialog')).toBeNull());
		await view.rerender({ open: false, movie });
		await view.rerender({ open: true, movie });
		const reopened = await screen.findByRole('alertdialog');
		expect(
			within(reopened)
				.getByRole('checkbox', { name: /Also delete the movie folder/ })
				.getAttribute('aria-checked')
		).toBe('false');
		expect(
			within(reopened)
				.getByRole('checkbox', { name: /Exclude from imports/ })
				.getAttribute('aria-checked')
		).toBe('false');
		expect(within(reopened).queryByText('Still in use.')).toBeNull();
	});

	it('disables both checkboxes while the delete is pending', async () => {
		let answer!: (value: unknown) => void;
		del.mockReturnValue(new Promise((resolve) => (answer = resolve)) as never);
		const dialog = await renderDialog();
		const action = within(dialog).getByRole('button', { name: 'Delete' });
		const checkboxes = within(dialog).getAllByRole('checkbox');
		expect(checkboxes).toHaveLength(2);
		await fireEvent.click(action);
		await vi.waitFor(() => expect(action.hasAttribute('disabled')).toBe(true));
		expect(checkboxes.every((checkbox) => checkbox.hasAttribute('disabled'))).toBe(true);
		answer({ data: undefined, error: undefined });
		await vi.waitFor(() => expect(goto).toHaveBeenCalledWith('/library'));
	});

	it('invalidates import exclusions when the movie is excluded', async () => {
		const client = new QueryClient();
		client.setQueryData(['import-exclusions'], []);
		render(
			MovieDeleteDialog,
			{ props: { open: true, movie } },
			{ wrapper: QueryWrapper, wrapperProps: { client } }
		);
		const dialog = await screen.findByRole('alertdialog');
		await fireEvent.click(
			within(dialog).getByRole('checkbox', { name: /Exclude from imports/ })
		);
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Delete' }));
		await vi.waitFor(() => expect(goto).toHaveBeenCalledWith('/library'));
		expect(client.getQueryState(['import-exclusions'])?.isInvalidated).toBe(true);
	});
});
