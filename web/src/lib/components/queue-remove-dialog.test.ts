// @vitest-environment jsdom
import { QueryClient } from '@tanstack/svelte-query';
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import QueueRemoveDialog from '#lib/components/queue-remove-dialog.svelte';
import type { QueueItem } from '#lib/queue.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { DELETE: vi.fn() }
}));

const del = vi.mocked(api.DELETE);

function queueItem(overrides: Partial<QueueItem> = {}): QueueItem {
	return {
		customFormatScore: 0,
		downloadClientId: 1,
		downloadClientName: 'qBit',
		episodeIds: [],
		error: null,
		eta: 90,
		failureReason: null,
		grabbedAt: '2026-12-05T14:30:00.000Z',
		id: 1,
		movieId: 42,
		movieProfileId: null,
		movieTitle: 'The Matrix',
		movieYear: 1999,
		progress: 0.5,
		qualityId: 7,
		relatedCrossSeeds: [],
		releaseTitle: 'The.Matrix.1999.1080p',
		showId: null,
		showTitle: null,
		size: 1000,
		speed: 100,
		state: 'downloading',
		...overrides
	};
}

const showRelease = queueItem({
	id: 2,
	episodeIds: [11],
	movieId: null,
	movieProfileId: null,
	movieTitle: null,
	movieYear: null,
	releaseTitle: 'Example.Show.S01E01.1080p',
	showId: 7,
	showTitle: 'Example Show'
});

async function renderDialog(item: QueueItem) {
	const view = render(QueueRemoveDialog, { props: { open: true, item } }, { wrapper: QueryWrapper });
	await screen.findByRole('button', { name: 'Remove' });
	return view;
}

afterEach(() => {
	cleanup();
	vi.restoreAllMocks();
});

beforeEach(async () => {
	await setup();
	vi.clearAllMocks();
	del.mockResolvedValue({ error: undefined } as never);
});

describe('QueueRemoveDialog', () => {
	it('offers the blocklist option for a show release and sends it', async () => {
		await renderDialog(showRelease);

		const blocklist = screen.getByRole('checkbox', { name: /Add release to blocklist/ });
		expect(blocklist.getAttribute('aria-checked')).toBe('false');

		await fireEvent.click(blocklist);
		await fireEvent.click(screen.getByRole('button', { name: 'Remove' }));

		await vi.waitFor(() =>
			expect(del).toHaveBeenCalledWith('/api/v1/queue/{id}', {
				params: { path: { id: 2 }, query: { removeFromClient: true, blocklist: true } }
			})
		);
	});

	it('reloads the queue, history and blocklist after removing a download', async () => {
		const invalidate = vi.spyOn(QueryClient.prototype, 'invalidateQueries');
		await renderDialog(queueItem());

		await fireEvent.click(screen.getByRole('button', { name: 'Remove' }));

		await vi.waitFor(() => expect(invalidate).toHaveBeenCalledTimes(3));
		expect(invalidate).toHaveBeenCalledWith({ queryKey: ['queue'] });
		expect(invalidate).toHaveBeenCalledWith({ queryKey: ['history'] });
		expect(invalidate).toHaveBeenCalledWith({ queryKey: ['blocklist'] });
	});

	it('warns about an open seeding obligation and sends confirm=true on the second click', async () => {
		del.mockResolvedValueOnce({
			error: {
				code: 'seeding_obligation',
				title: 'The torrent still has an open seeding obligation',
				detail: 'The torrent must meet its seeding obligation before removal: minimum ratio 1.5.'
			}
		} as never);
		await renderDialog(queueItem());

		await fireEvent.click(screen.getByRole('button', { name: 'Remove' }));
		expect(await screen.findByText('Open seeding obligation')).toBeTruthy();
		expect(
			screen.getByText(/minimum ratio 1.5/)
		).toBeTruthy();
		expect(del).toHaveBeenCalledWith('/api/v1/queue/{id}', {
			params: { path: { id: 1 }, query: { removeFromClient: true, blocklist: false } }
		});

		await fireEvent.click(screen.getByRole('button', { name: 'Remove anyway' }));
		await vi.waitFor(() =>
			expect(del).toHaveBeenLastCalledWith('/api/v1/queue/{id}', {
				params: {
					path: { id: 1 },
					query: { removeFromClient: true, blocklist: false, confirm: true }
				}
			})
		);
	});

	it('keeps the seeding obligation warning when the item refreshes with the same id', async () => {
		del.mockResolvedValueOnce({
			error: {
				code: 'seeding_obligation',
				title: 'The torrent still has an open seeding obligation',
				detail: 'The torrent must meet its seeding obligation before removal: minimum ratio 1.5.'
			}
		} as never);
		const view = await renderDialog(queueItem());

		await fireEvent.click(screen.getByRole('button', { name: 'Remove' }));
		expect(await screen.findByText('Open seeding obligation')).toBeTruthy();

		await view.rerender({ open: true, item: queueItem({ progress: 0.6 }) });
		expect(screen.getByText('Open seeding obligation')).toBeTruthy();
		expect(screen.getByRole('button', { name: 'Remove anyway' })).toBeTruthy();

		await view.rerender({ open: true, item: queueItem({ id: 2, progress: 0.6 }) });
		expect(screen.queryByText('Open seeding obligation')).toBeNull();
		expect(screen.getByRole('button', { name: 'Remove' })).toBeTruthy();
	});
});
