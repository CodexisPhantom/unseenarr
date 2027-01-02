// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import QueueMatchShowDialog from '#lib/components/queue-match-show-dialog.svelte';
import type { QueueItem } from '#lib/queue.js';
import type { Show } from '#lib/shows.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), POST: vi.fn() }
}));

const get = vi.mocked(api.GET);
const post = vi.mocked(api.POST);

const item: QueueItem = {
	id: 5,
	movieId: null,
	movieTitle: null,
	movieYear: null,
	showId: 7,
	showTitle: 'Example Show',
	episodeIds: [],
	movieProfileId: null,
	downloadClientId: null,
	downloadClientName: null,
	releaseTitle: 'unparseable.release.name',
	qualityId: 7,
	customFormatScore: 0,
	size: 100,
	progress: 1,
	speed: 0,
	eta: null,
	state: 'importFailed',
	error: 'no match',
	failureReason: 'noMatch',
	grabbedAt: '2026-12-05T14:30:00.000Z',
	relatedCrossSeeds: []
};

const show: Show = {
	id: 7,
	tmdbId: 1399,
	tvdbId: 78804,
	title: 'Example Show',
	originalTitle: null,
	sortTitle: 'example show',
	year: 2026,
	overview: null,
	runtime: 60,
	status: 'continuing',
	seriesType: 'standard',
	network: null,
	posterPath: null,
	folderName: 'Example Show',
	rootFolderId: 1,
	seasonFolder: true,
	monitored: true,
	monitorNewItems: 'all',
	tags: [],
	profiles: [],
	aliases: [],
	seasons: [
		{
			seasonNumber: 1,
			monitored: true,
			episodes: [
				{
					id: 101,
					seasonNumber: 1,
					episodeNumber: 1,
					title: 'Episode 1',
					airDate: '2026-01-01',
					runtime: 60,
					monitored: true
				},
				{
					id: 102,
					seasonNumber: 1,
					episodeNumber: 2,
					title: 'Episode 2',
					airDate: '2026-01-02',
					runtime: 60,
					monitored: true
				}
			]
		}
	],
	addedAt: '2026-01-01T00:00:00.000Z',
	updatedAt: '2026-01-01T00:00:00.000Z'
};

beforeEach(async () => {
	await setup();
	vi.clearAllMocks();
	get.mockImplementation((async (path: string) => {
		if (path === '/api/v1/queue/{id}/files') {
			return {
				data: {
					downloadId: 5,
					releaseTitle: item.releaseTitle,
					movieId: null,
					showId: 7,
					showTitle: 'Example Show',
					files: [
						{ path: 'first.mkv', name: 'first.mkv', size: 50, episodeIds: [] },
						{ path: 'second.mkv', name: 'second.mkv', size: 50, episodeIds: [] }
					]
				},
				error: undefined
			};
		}
		if (path === '/api/v1/shows') return { data: [show], error: undefined };
		throw new Error(`Unexpected GET ${path}`);
	}) as never);
	post.mockResolvedValue({ data: { id: 5, state: 'imported' }, error: undefined } as never);
});

afterEach(() => {
	cleanup();
	vi.restoreAllMocks();
});

function chooseEpisodes(label: string, ids: number[]) {
	const select = screen.getByLabelText(label) as HTMLSelectElement;
	for (const option of Array.from(select.options)) {
		option.selected = ids.includes(Number(option.value));
	}
	select.dispatchEvent(new Event('change', { bubbles: true }));
}

describe('QueueMatchShowDialog', () => {
	it('maps each file to episodes and posts the show match', async () => {
		render(
			QueueMatchShowDialog,
			{ props: { open: true, item } },
			{ wrapper: QueryWrapper }
		);
		expect(await screen.findByLabelText('Episodes for first.mkv')).toBeTruthy();
		expect(await screen.findByRole('button', { name: 'Example Show (2026)' })).toBeTruthy();

		chooseEpisodes('Episodes for first.mkv', [101]);
		chooseEpisodes('Episodes for second.mkv', [102]);
		await fireEvent.click(screen.getByRole('button', { name: 'Match and import' }));

		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/queue/{id}/match', {
				params: { path: { id: 5 } },
				body: {
					showId: 7,
					files: [
						{ path: 'first.mkv', episodeIds: [101] },
						{ path: 'second.mkv', episodeIds: [102] }
					]
				}
			})
		);
	});

	it('keeps the submit disabled until every file has an episode', async () => {
		render(
			QueueMatchShowDialog,
			{ props: { open: true, item } },
			{ wrapper: QueryWrapper }
		);
		const button = (await screen.findByRole('button', {
			name: 'Match and import'
		})) as HTMLButtonElement;
		expect(button.disabled).toBe(true);
		await screen.findByLabelText('Episodes for first.mkv');
		chooseEpisodes('Episodes for first.mkv', [101]);
		expect(button.disabled).toBe(true);
		chooseEpisodes('Episodes for second.mkv', [102]);
		await vi.waitFor(() => expect(button.disabled).toBe(false));
	});
});
