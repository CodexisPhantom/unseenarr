// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import MovieSearchDialog from '#lib/components/movie-search-dialog.svelte';
import type { Movie } from '#lib/library.js';
import type { MovieReleases, Release } from '#lib/releases.js';
import { session, type Permission } from '#lib/session.svelte.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), POST: vi.fn() }
}));

const get = vi.mocked(api.GET);
const post = vi.mocked(api.POST);

const movie: Movie = {
	id: 3,
	tmdbId: 603,
	title: 'The Matrix',
	sortTitle: 'matrix',
	year: 1999,
	monitored: true,
	minimumAvailability: 'released',
	folderName: 'The Matrix (1999)',
	rootFolderId: 1,
	status: 'released',
	tags: [],
	profiles: [{ id: 5, qualityProfileId: 10, isPrimary: true }],
	addedAt: '2026-01-01T00:00:00.000Z',
	updatedAt: '2026-01-01T00:00:00.000Z'
};

function signIn(permissions: Permission[]) {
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
		permissions,
		scopedPermissions: permissions.map((permission) => ({ permission, libraryIds: null }))
	};
}

function movieReleases(releases: Release[]): MovieReleases {
	return {
		movieId: 3,
		movieProfileId: 5,
		qualityProfileId: 10,
		releases,
		indexerErrors: []
	};
}

function release(id: string, overrides: Partial<Release> = {}): Release {
	return {
		id,
		guid: id,
		title: 'The.Matrix.1999.1080p.BluRay.x264-GRP',
		indexerId: 1,
		indexerName: 'Alpha',
		sources: [
			{
				id,
				guid: id,
				indexerId: 1,
				indexerName: 'Alpha',
				freeleech: false,
				accepted: true,
				rejections: []
			}
		],
		qualityId: 7,
		qualityName: 'Bluray-1080p',
		size: 1000,
		seeders: 10,
		leechers: 0,
		publishedAt: null,
		ageHours: 5,
		protocol: 'torrent',
		languages: ['en'],
		releaseGroup: 'GRP',
		edition: null,
		proper: false,
		repack: false,
		accepted: true,
		rejections: [],
		customFormats: [],
		score: {
			rank: 1,
			qualityRank: 1,
			customFormatScore: 0,
			revision: 1,
			indexerPriority: 25,
			seederScore: 1,
			preferredSizeDistance: null
		},
		...overrides
	};
}

beforeEach(async () => {
	await setup();
});

afterEach(() => {
	cleanup();
	session.me = null;
	vi.clearAllMocks();
});

describe('MovieSearchDialog', () => {
	it('shows the other indexer sources of a grouped release', async () => {
		signIn(['release:grab']);
		const grouped = release('alpha-source', {
			sources: [
				{
					id: 'alpha-source',
					guid: 'alpha-guid',
					indexerId: 1,
					indexerName: 'Alpha',
					freeleech: true,
					accepted: true,
					rejections: []
				},
				{
					id: 'beta-source',
					guid: 'beta-guid',
					indexerId: 2,
					indexerName: 'Beta',
					freeleech: false,
					accepted: true,
					rejections: []
				},
				{
					id: 'gamma-source',
					guid: 'gamma-guid',
					indexerId: 3,
					indexerName: 'Gamma',
					freeleech: false,
					accepted: false,
					rejections: [{ code: 'quality_not_allowed', reason: 'Quality is not allowed' }]
				},
				{
					id: 'delta-source',
					guid: 'delta-guid',
					indexerId: 4,
					indexerName: 'Delta',
					freeleech: false,
					accepted: false,
					rejections: [{ code: 'too_large', reason: 'Larger than the maximum' }]
				}
			]
		});
		get.mockResolvedValue({
			data: movieReleases([grouped]),
			error: undefined,
			response: { status: 200 }
		} as never);
		post.mockResolvedValue({
			data: { downloadId: 1, downloadClientId: 2, clientDownloadId: 'abc' },
			error: undefined,
			response: { status: 200 }
		} as never);

		render(
			MovieSearchDialog,
			{
				props: {
					open: true,
					movie,
					profileNames: [{ id: 5, name: 'HD-1080p' }]
				}
			},
			{ wrapper: QueryWrapper }
		);

		expect(await screen.findByText('Also on Beta')).toBeTruthy();
		expect(screen.getByText('Also on Gamma')).toBeTruthy();
		expect(screen.getByText('Also on Delta')).toBeTruthy();
		expect(screen.getAllByText('Rejected')).toHaveLength(2);
		expect(screen.getByText('Quality is not allowed')).toBeTruthy();
		expect(screen.getByText('Larger than the maximum')).toBeTruthy();
		expect(screen.queryByText(/Also on Alpha/)).toBeNull();
		await fireEvent.click(screen.getByRole('button', { name: /^Grab / }));
		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledExactlyOnceWith('/api/v1/releases/grab', {
				body: { id: 'alpha-source' }
			})
		);
	});

	it('shows the reason when a release is under the indexer minimum seeders', async () => {
		signIn(['release:grab']);
		const rejected = release('few-seeders', {
			accepted: false,
			rejections: [
				{
					code: 'too_few_seeders',
					reason: 'Torrent has fewer seeders than the configured minimum'
				}
			]
		});
		get.mockResolvedValue({
			data: movieReleases([rejected]),
			error: undefined,
			response: { status: 200 }
		} as never);

		render(
			MovieSearchDialog,
			{
				props: {
					open: true,
					movie,
					profileNames: [{ id: 5, name: 'HD-1080p' }]
				}
			},
			{ wrapper: QueryWrapper }
		);

		expect(
			await screen.findByText('Torrent has fewer seeders than the configured minimum')
		).toBeTruthy();
		expect(screen.getAllByText('Rejected').length).toBeGreaterThan(0);
		const grab = screen.getByRole('button', { name: /^Grab / });
		expect(grab.hasAttribute('disabled')).toBe(true);
	});

	it('shows the limit reset time in local time', async () => {
		signIn([]);
		const availableAgain = '2026-12-31T12:00:00.000Z';
		get.mockResolvedValue({
			data: {
				...movieReleases([]),
				indexerErrors: [
					{
						indexerId: 1,
						indexerName: 'Alpha',
						message: 'Query limit reached',
						availableAgain
					}
				]
			},
			error: undefined,
			response: { status: 200 }
		} as never);
		render(
			MovieSearchDialog,
			{
				props: {
					open: true,
					movie,
					profileNames: [{ id: 5, name: 'HD-1080p' }]
				}
			},
			{ wrapper: QueryWrapper }
		);
		expect(
			await screen.findByText(`Available again ${new Date(availableAgain).toLocaleString()}`)
		).toBeTruthy();
	});
});
