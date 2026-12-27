// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import ShowBulkEditDialog from '#lib/components/show-bulk-edit-dialog.svelte';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { POST: vi.fn() }
}));

const post = vi.mocked(api.POST);

beforeEach(async () => {
	await setup();
	post.mockResolvedValue({ data: [], error: undefined } as never);
});

afterEach(() => {
	cleanup();
	vi.clearAllMocks();
});

describe('show-bulk-edit-dialog', () => {
	it('sends the chosen series type for every selected show', async () => {
		const onsaved = vi.fn();
		render(
			ShowBulkEditDialog,
			{
				props: {
					open: true,
					ids: [4, 5],
					tags: [],
					profiles: [],
					seasonNumbers: [],
					onsaved
				}
			},
			{ wrapper: QueryWrapper }
		);

		const trigger = await screen.findByRole('combobox', { name: 'Series type' });
		await fireEvent.pointerDown(trigger, { button: 0, pointerType: 'mouse' });
		const option = await screen.findByRole('option', { name: 'Anime' });
		await fireEvent.pointerDown(option, { pointerType: 'mouse', clientX: 0, clientY: 0 });
		await fireEvent.pointerUp(option, { pointerType: 'mouse', clientX: 0, clientY: 0 });
		await fireEvent.click(screen.getByRole('button', { name: 'Apply to 2 shows' }));

		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/shows/bulk-edit', {
				body: { ids: [4, 5], seriesType: 'anime' }
			})
		);
		await vi.waitFor(() => expect(onsaved).toHaveBeenCalled());
	});
});
