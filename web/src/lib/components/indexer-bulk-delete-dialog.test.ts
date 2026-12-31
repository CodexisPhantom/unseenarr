// @vitest-environment jsdom
import { QueryClient } from '@tanstack/svelte-query';
import { cleanup, fireEvent, render, screen, setup, within } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import IndexerBulkDeleteDialog from '#lib/components/indexer-bulk-delete-dialog.svelte';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { POST: vi.fn() }
}));

const post = vi.mocked(api.POST);
const indexers = [
	{ id: 1, name: 'Alpha' },
	{ id: 2, name: 'Beta' }
];

beforeEach(async () => {
	await setup();
	post.mockResolvedValue({
		data: [
			{ id: 1, name: 'Alpha' },
			{ id: 2, name: 'Beta' }
		],
		error: undefined
	} as never);
});

afterEach(() => {
	cleanup();
	vi.clearAllMocks();
});

describe('indexer-bulk-delete-dialog', () => {
	it('confirms, deletes the selected indexers and reports them', async () => {
		const ondeleted = vi.fn();
		const client = new QueryClient();
		client.setQueryData(['indexers'], []);
		client.setQueryData(['indexer-statistics'], {});
		render(
			IndexerBulkDeleteDialog,
			{ props: { open: true, indexers, ondeleted } },
			{ wrapper: QueryWrapper, wrapperProps: { client } }
		);

		const dialog = await screen.findByRole('alertdialog');
		expect(within(dialog).getByText('Delete 2 indexers?')).toBeTruthy();
		expect(within(dialog).getByText(/Alpha, Beta/)).toBeTruthy();
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Delete' }));

		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/indexers/bulk-delete', {
				body: { ids: [1, 2] }
			})
		);
		await vi.waitFor(() =>
			expect(ondeleted).toHaveBeenCalledWith([
				{ id: 1, name: 'Alpha' },
				{ id: 2, name: 'Beta' }
			])
		);
		expect(client.getQueryState(['indexers'])?.isInvalidated).toBe(true);
		expect(client.getQueryState(['indexer-statistics'])?.isInvalidated).toBe(true);
	});

	it('uses singular copy for one indexer', async () => {
		render(
			IndexerBulkDeleteDialog,
			{ props: { open: true, indexers: [{ id: 1, name: 'Alpha' }] } },
			{ wrapper: QueryWrapper }
		);
		const dialog = await screen.findByRole('alertdialog');
		expect(within(dialog).getByText('Delete 1 indexer?')).toBeTruthy();
		expect(within(dialog).getByText(/stops searching it/)).toBeTruthy();
	});

	it('shows why a delete failed and stays open', async () => {
		post.mockResolvedValue({
			data: undefined,
			error: { title: 'No such indexer', detail: 'No indexer has id 9.', code: 'not_found' }
		} as never);
		render(
			IndexerBulkDeleteDialog,
			{ props: { open: true, indexers: [{ id: 9, name: 'Missing' }] } },
			{ wrapper: QueryWrapper }
		);

		const dialog = await screen.findByRole('alertdialog');
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Delete' }));
		expect(await within(dialog).findByText('No indexer has id 9.')).toBeTruthy();
		expect(screen.getByRole('alertdialog')).toBeTruthy();
	});
});
