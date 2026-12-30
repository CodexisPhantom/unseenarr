// @vitest-environment jsdom
import { QueryClient } from '@tanstack/svelte-query';
import { cleanup, fireEvent, render, screen, setup, within } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import BulkDeleteDialog from '#lib/components/bulk-delete-dialog.svelte';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { POST: vi.fn() }
}));

const post = vi.mocked(api.POST);

beforeEach(async () => {
	await setup();
	post.mockResolvedValue({
		data: {
			deleted: [
				{ id: 1, title: 'Alpha' },
				{ id: 2, title: 'Beta' }
			],
			refused: []
		},
		error: undefined
	} as never);
});

afterEach(() => {
	cleanup();
	vi.clearAllMocks();
});

describe('bulk-delete-dialog', () => {
	it('shows the count and file state, and deletes the selected movies', async () => {
		const ondeleted = vi.fn();
		const client = new QueryClient();
		client.setQueryData(['movie', 1], { id: 1 });
		client.setQueryData(['movies'], []);
		client.setQueryData(['import-exclusions'], []);
		render(
			BulkDeleteDialog,
			{ props: { open: true, kind: 'movie', ids: [1, 2], ondeleted } },
			{ wrapper: QueryWrapper, wrapperProps: { client } }
		);

		const dialog = await screen.findByRole('alertdialog');
		expect(within(dialog).getByText('Delete 2 movies?')).toBeTruthy();
		expect(
			within(dialog).getByText(/The movie folders and their files stay on disk/)
		).toBeTruthy();
		const boxes = within(dialog).getAllByRole('checkbox');
		expect(boxes).toHaveLength(2);
		expect(boxes.map((box) => box.getAttribute('aria-checked'))).toEqual(['false', 'false']);

		await fireEvent.click(within(dialog).getByRole('button', { name: 'Delete' }));

		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/movies/bulk-delete', {
				body: { ids: [1, 2], deleteFiles: false, addImportExclusion: false }
			})
		);
		await vi.waitFor(() =>
			expect(ondeleted).toHaveBeenCalledWith({
				deleted: [
					{ id: 1, title: 'Alpha' },
					{ id: 2, title: 'Beta' }
				],
				refused: []
			})
		);
		expect(client.getQueryData(['movie', 1])).toBeUndefined();
		expect(client.getQueryState(['movies'])?.isInvalidated).toBe(true);
		expect(client.getQueryState(['import-exclusions'])?.isInvalidated).toBe(false);
	});

	it('sends delete files and import exclusion choices for shows', async () => {
		const ondeleted = vi.fn();
		const client = new QueryClient();
		client.setQueryData(['import-exclusions'], []);
		render(
			BulkDeleteDialog,
			{ props: { open: true, kind: 'show', ids: [7], ondeleted } },
			{ wrapper: QueryWrapper, wrapperProps: { client } }
		);

		const dialog = await screen.findByRole('alertdialog');
		expect(within(dialog).getByText('Delete 1 show?')).toBeTruthy();
		const boxes = within(dialog).getAllByRole('checkbox');
		await fireEvent.click(boxes[0]);
		await fireEvent.click(boxes[1]);
		expect(boxes.map((box) => box.getAttribute('aria-checked'))).toEqual(['true', 'true']);
		expect(
			within(dialog).getByText(
				/The show folder and its files will also be deleted from disk/
			)
		).toBeTruthy();
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Delete' }));

		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/shows/bulk-delete', {
				body: { ids: [7], deleteFiles: true, addImportExclusion: true }
			})
		);
		await vi.waitFor(() =>
			expect(client.getQueryState(['import-exclusions'])?.isInvalidated).toBe(true)
		);
	});

	it('stays open with the problem when the request fails', async () => {
		post.mockResolvedValue({
			data: undefined,
			error: {
				status: 404,
				title: 'Not found',
				detail: 'No such movie'
			}
		} as never);
		render(
			BulkDeleteDialog,
			{ props: { open: true, kind: 'movie', ids: [1] } },
			{ wrapper: QueryWrapper }
		);

		const dialog = await screen.findByRole('alertdialog');
		await fireEvent.click(within(dialog).getAllByRole('checkbox')[0]);
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Delete' }));
		expect(await within(dialog).findByText('No such movie')).toBeTruthy();
		expect(screen.getByRole('alertdialog')).toBe(dialog);

		await fireEvent.click(within(dialog).getByRole('button', { name: 'Cancel' }));
		await vi.waitFor(() => expect(screen.queryByRole('alertdialog')).toBeNull());
	});
});
