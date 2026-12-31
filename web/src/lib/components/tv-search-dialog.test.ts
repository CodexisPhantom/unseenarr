// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import TvSearchDialog from '#lib/components/tv-search-dialog.svelte';
import type { TvReleases, TvRelease } from '#lib/releases.js';
import { session, type Permission } from '#lib/session.svelte.js';
import type { Show } from '#lib/shows.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), POST: vi.fn() }
}));

const get = vi.mocked(api.GET);
const post = vi.mocked(api.POST);

const show: Show = {
	id: 7,
	tmdbId: 1,
	tvdbId: 2,
	title: 'Pilot Show',
	sortTitle: 'pilot show',
	year: 2026,
	monitored: true,
	monitorNewItems: 'all',
	seasonFolder: true,
	status: 'continuing',
	seriesType: 'standard',
	network: 'Network',
	runtime: 45,
	overview: 'Overview',
	posterPath: null,
	originalTitle: null,
	folderName: 'Pilot Show',
	aliases: [],
	tags: [],
	rootFolderId: 1,
	addedAt: '2026-01-01T00:00:00.000Z',
	updatedAt: '2026-01-01T00:00:00.000Z',
	profiles: [
		{ id: 9, qualityProfileId: 10, isPrimary: false },
		{ id: 8, qualityProfileId: 11, isPrimary: true }
	],
	seasons: []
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

function tvRelease(overrides: Partial<TvRelease> = {}): TvRelease {
	const id = overrides.id ?? 'release-1';
	const indexerId = overrides.indexerId ?? 1;
	const indexerName = overrides.indexerName ?? 'Indexer';
	const guid = overrides.guid ?? id;
	return {
		id,
		guid,
		title: 'Pilot.S01E01.1080p',
		indexerId,
		indexerName,
		sources: [
			{
				id,
				guid,
				indexerId,
				indexerName,
				freeleech: false,
				accepted: true,
				rejections: []
			}
		],
		qualityId: 7,
		qualityName: 'WEBDL-1080p',
		size: 1000,
		seeders: 10,
		leechers: 0,
		publishedAt: null,
		ageHours: 5,
		protocol: 'torrent',
		languages: ['en'],
		releaseGroup: null,
		proper: false,
		repack: false,
		accepted: true,
		rejections: [],
		score: {
			rank: 1,
			qualityRank: 1,
			customFormatScore: 0,
			revision: 1,
			indexerPriority: 25,
			seederScore: 1,
			preferredSizeDistance: null
		},
		episodeIds: [101],
		releaseType: 'episode',
		...overrides
	};
}

function tvReleases(overrides: Partial<TvReleases> = {}): TvReleases {
	return {
		showId: 7,
		episodeId: null,
		seasonNumber: null,
		qualityProfileId: 11,
		showProfileId: 8,
		releases: [],
		indexerErrors: [],
		...overrides
	};
}

const profileNames = [
	{ id: 10, name: 'TV SD' },
	{ id: 11, name: 'TV HD' }
];

beforeEach(async () => {
	await setup();
});

afterEach(() => {
	cleanup();
	session.me = null;
	vi.clearAllMocks();
});

describe('TvSearchDialog', () => {
	it('lists episode releases, shows rejection reasons and grabs one', async () => {
		signIn(['release:grab']);
		const accepted = tvRelease({ id: 'ok', title: 'Pilot.S01E01.1080p' });
		const rejected = tvRelease({
			id: 'bad',
			title: 'Pilot.S01E01.BAD',
			accepted: false,
			rejections: [{ code: 'quality_not_allowed', reason: 'Quality is not allowed' }]
		});
		get.mockResolvedValue({
			data: tvReleases({ episodeId: 101, releases: [accepted, rejected] }),
			error: undefined,
			response: { status: 200 }
		} as never);
		post.mockResolvedValue({
			data: { downloadId: 1, downloadClientId: 2, clientDownloadId: 'abc' },
			error: undefined,
			response: { status: 200 }
		} as never);

		render(
			TvSearchDialog,
			{
				props: {
					open: true,
					show,
					target: { kind: 'episode', episodeId: 101, label: 'S01E01 Pilot' },
					profileNames
				}
			},
			{ wrapper: QueryWrapper }
		);

		expect(await screen.findByText('Pilot.S01E01.1080p')).toBeTruthy();
		expect(get).toHaveBeenCalledExactlyOnceWith('/api/v1/episodes/{episode_id}/releases', {
			params: { path: { episode_id: 101 }, query: { profileId: 11 } }
		});
		expect(screen.getByText('Search releases for S01E01 Pilot')).toBeTruthy();
		expect(screen.getByText('Quality is not allowed')).toBeTruthy();
		expect(screen.getByText('Rejected')).toBeTruthy();

		const grab = screen.getByRole('button', { name: 'Grab Pilot.S01E01.1080p' });
		expect(grab.hasAttribute('disabled')).toBe(false);
		const rejectedGrab = screen.getByRole('button', { name: 'Grab Pilot.S01E01.BAD' });
		expect(rejectedGrab.hasAttribute('disabled')).toBe(true);

		await fireEvent.click(grab);
		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledExactlyOnceWith('/api/v1/releases/grab', {
				body: { id: 'ok' }
			})
		);
		const status = await screen.findByRole('status');
		expect(status.textContent).toContain('Grabbed Pilot.S01E01.1080p.');
		await vi.waitFor(() => expect(grab.textContent?.trim()).toBe('Grabbed'));
	});

	it('searches a season and hides Grab without release:grab', async () => {
		signIn([]);
		get.mockResolvedValue({
			data: tvReleases({
				seasonNumber: 2,
				releases: [tvRelease({ id: 'pack', title: 'Pilot.S02.1080p' })]
			}),
			error: undefined,
			response: { status: 200 }
		} as never);

		render(
			TvSearchDialog,
			{
				props: {
					open: true,
					show,
					target: { kind: 'season', seasonNumber: 2, label: 'Season 2' },
					profileNames
				}
			},
			{ wrapper: QueryWrapper }
		);

		expect(await screen.findByText('Pilot.S02.1080p')).toBeTruthy();
		expect(get).toHaveBeenCalledExactlyOnceWith(
			'/api/v1/shows/{id}/seasons/{season_number}/releases',
			{ params: { path: { id: 7, season_number: 2 }, query: { profileId: 11 } } }
		);
		expect(screen.getByRole('combobox', { name: 'Profile' }).textContent).toContain('TV HD');
		expect(screen.queryByRole('button', { name: /^Grab / })).toBeNull();
	});

	it('omits profileId when the show has no profiles and lists indexer errors', async () => {
		signIn([]);
		const availableAgain = '2026-12-31T12:00:00.000Z';
		get.mockResolvedValue({
			data: tvReleases({
				indexerErrors: [
					{
						indexerId: 3,
						indexerName: 'Slow Indexer',
						message: 'timed out',
						availableAgain
					}
				]
			}),
			error: undefined,
			response: { status: 200 }
		} as never);

		render(
			TvSearchDialog,
			{
				props: {
					open: true,
					show: { ...show, profiles: [] },
					target: { kind: 'episode', episodeId: 101, label: 'S01E01 Pilot' },
					profileNames: []
				}
			},
			{ wrapper: QueryWrapper }
		);

		expect(await screen.findByText(/timed out/)).toBeTruthy();
		expect(
			screen.getByText(`Available again ${new Date(availableAgain).toLocaleString()}`)
		).toBeTruthy();
		expect(get).toHaveBeenCalledExactlyOnceWith('/api/v1/episodes/{episode_id}/releases', {
			params: { path: { episode_id: 101 }, query: {} }
		});
		expect(screen.getByText('No release found.')).toBeTruthy();
		expect(screen.queryByRole('combobox', { name: 'Profile' })).toBeNull();
	});

	it('shows the search error message', async () => {
		signIn([]);
		get.mockResolvedValue({
			data: undefined,
			error: { title: 'Not Found', detail: 'No such episode' },
			response: { status: 404 }
		} as never);

		render(
			TvSearchDialog,
			{
				props: {
					open: true,
					show,
					target: { kind: 'episode', episodeId: 999, label: 'S01E99 Missing' },
					profileNames
				}
			},
			{ wrapper: QueryWrapper }
		);

		expect((await screen.findByRole('alert')).textContent).toContain('No such episode');
	});

	async function pick(comboboxName: string, optionName: string) {
		const picker = screen.getByRole('combobox', { name: comboboxName });
		await fireEvent.pointerDown(picker, { button: 0, pointerType: 'mouse' });
		const option = await screen.findByRole('option', { name: optionName });
		await fireEvent.pointerDown(option, { pointerType: 'mouse', clientX: 0, clientY: 0 });
		await fireEvent.pointerUp(option, { pointerType: 'mouse', clientX: 0, clientY: 0 });
	}

	it('switches profile and clears the grab state', async () => {
		signIn(['release:grab']);
		get.mockImplementation((async (_path: string, options: { params?: { query?: { profileId?: number } } }) => {
			const profileId = options?.params?.query?.profileId ?? 11;
			return {
				data: tvReleases({
					episodeId: 101,
					qualityProfileId: profileId,
					releases: [
						tvRelease({
							id: `release-${profileId}`,
							title: `Pilot.S01E01.${profileId}`,
							episodeIds: [101]
						})
					]
				}),
				error: undefined,
				response: { status: 200 }
			};
		}) as never);
		post.mockResolvedValue({
			data: { downloadId: 1, downloadClientId: 2, clientDownloadId: 'abc' },
			error: undefined,
			response: { status: 200 }
		} as never);
		render(
			TvSearchDialog,
			{
				props: {
					open: true,
					show,
					target: { kind: 'episode', episodeId: 101, label: 'S01E01 Pilot' },
					profileNames
				}
			},
			{ wrapper: QueryWrapper }
		);
		expect(await screen.findByText('Pilot.S01E01.11')).toBeTruthy();
		await fireEvent.click(screen.getByRole('button', { name: 'Grab Pilot.S01E01.11' }));
		expect(await screen.findByRole('status')).toBeTruthy();
		await pick('Profile', 'TV SD');
		expect(await screen.findByText('Pilot.S01E01.10')).toBeTruthy();
		expect(get).toHaveBeenCalledWith('/api/v1/episodes/{episode_id}/releases', {
			params: { path: { episode_id: 101 }, query: { profileId: 10 } }
		});
		expect(screen.queryByRole('status')).toBeNull();
		expect(screen.getByRole('button', { name: 'Grab Pilot.S01E01.10' }).textContent?.trim()).toBe(
			'Grab'
		);
	});

	it('filters by quality', async () => {
		signIn([]);
		const hd = tvRelease({
			id: 'hd',
			title: 'Pilot.S01E01.1080p',
			qualityId: 7,
			qualityName: 'WEBDL-1080p'
		});
		const uhd = tvRelease({
			id: 'uhd',
			title: 'Pilot.S01E01.2160p',
			qualityId: 19,
			qualityName: 'WEBDL-2160p'
		});
		get.mockResolvedValue({
			data: tvReleases({ episodeId: 101, releases: [hd, uhd] }),
			error: undefined,
			response: { status: 200 }
		} as never);
		render(
			TvSearchDialog,
			{
				props: {
					open: true,
					show,
					target: { kind: 'episode', episodeId: 101, label: 'S01E01 Pilot' },
					profileNames
				}
			},
			{ wrapper: QueryWrapper }
		);
		expect(await screen.findByText('Pilot.S01E01.1080p')).toBeTruthy();
		await pick('Quality', 'WEBDL-1080p');
		expect(await screen.findByText('Pilot.S01E01.1080p')).toBeTruthy();
		expect(screen.queryByText('Pilot.S01E01.2160p')).toBeNull();
	});

	it('sorts releases from the column headers', async () => {
		signIn([]);
		const b = tvRelease({ id: 'b', title: 'B.S01E01' });
		const a = tvRelease({ id: 'a', title: 'A.S01E01' });
		get.mockResolvedValue({
			data: tvReleases({ episodeId: 101, releases: [b, a] }),
			error: undefined,
			response: { status: 200 }
		} as never);
		render(
			TvSearchDialog,
			{
				props: {
					open: true,
					show,
					target: { kind: 'episode', episodeId: 101, label: 'S01E01 Pilot' },
					profileNames
				}
			},
			{ wrapper: QueryWrapper }
		);
		await screen.findByText('B.S01E01');
		await fireEvent.click(screen.getByRole('button', { name: 'Title' }));
		const rows = () => screen.getAllByRole('row').slice(1).map((row) => row.textContent ?? '');
		await vi.waitFor(() => expect(rows()[0]).toContain('A.S01E01'));
		await fireEvent.click(screen.getByRole('button', { name: 'Title' }));
		await vi.waitFor(() => expect(rows()[0]).toContain('B.S01E01'));
	});

	it('shows the failure of a grab inline', async () => {
		signIn(['release:grab']);
		get.mockResolvedValue({
			data: tvReleases({ episodeId: 101, releases: [tvRelease({ id: 'ok' })] }),
			error: undefined,
			response: { status: 200 }
		} as never);
		post.mockResolvedValue({
			data: undefined,
			error: { title: 'Conflict' },
			response: { status: 409 }
		} as never);
		render(
			TvSearchDialog,
			{
				props: {
					open: true,
					show,
					target: { kind: 'episode', episodeId: 101, label: 'S01E01 Pilot' },
					profileNames
				}
			},
			{ wrapper: QueryWrapper }
		);
		await fireEvent.click(await screen.findByRole('button', { name: 'Grab Pilot.S01E01.1080p' }));
		const alert = await screen.findByRole('alert');
		expect(alert.textContent).toContain('Conflict');
	});

	it('shows the other indexer sources of a grouped release', async () => {
		signIn(['release:grab']);
		const grouped = tvRelease({
			id: 'alpha-source',
			guid: 'alpha-guid',
			indexerId: 1,
			indexerName: 'Alpha',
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
					rejections: [{ code: 'too_small', reason: 'Smaller than the minimum' }]
				},
				{
					id: 'delta-source',
					guid: 'delta-guid',
					indexerId: 4,
					indexerName: 'Delta',
					freeleech: false,
					accepted: false,
					rejections: [{ code: 'indexer_tags_mismatch', reason: 'Tags do not match' }]
				}
			]
		});
		get.mockResolvedValue({
			data: tvReleases({ episodeId: 101, releases: [grouped] }),
			error: undefined,
			response: { status: 200 }
		} as never);
		render(
			TvSearchDialog,
			{
				props: {
					open: true,
					show,
					target: { kind: 'episode', episodeId: 101, label: 'S01E01 Pilot' },
					profileNames
				}
			},
			{ wrapper: QueryWrapper }
		);
		expect(await screen.findByText('Also on Beta')).toBeTruthy();
		expect(screen.getByText('Also on Gamma')).toBeTruthy();
		expect(screen.getByText('Also on Delta')).toBeTruthy();
		expect(screen.getAllByText('Rejected')).toHaveLength(2);
		expect(screen.getByText('Smaller than the minimum')).toBeTruthy();
		expect(screen.getByText('Tags do not match')).toBeTruthy();
		expect(screen.queryByText(/Also on Alpha/)).toBeNull();
	});

	it('ignores a late grab result after the target changes and disables controls while grabbing', async () => {
		signIn(['release:grab']);
		get.mockResolvedValue({
			data: tvReleases({ episodeId: 101, releases: [tvRelease({ id: 'ok' })] }),
			error: undefined,
			response: { status: 200 }
		} as never);
		let resolveGrab!: (value: unknown) => void;
		post.mockImplementation(
			() =>
				new Promise((resolve) => {
					resolveGrab = resolve;
				}) as never
		);
		const rendered = render(
			TvSearchDialog,
			{
				props: {
					open: true,
					show,
					target: { kind: 'episode', episodeId: 101, label: 'S01E01 Pilot' },
					profileNames
				}
			},
			{ wrapper: QueryWrapper }
		);
		await fireEvent.click(await screen.findByRole('button', { name: 'Grab Pilot.S01E01.1080p' }));
		await vi.waitFor(() =>
			expect(
				screen.getByRole('combobox', { name: 'Profile' }).hasAttribute('disabled')
			).toBe(true)
		);
		expect(
			screen.getByRole('button', { name: 'Search again' }).hasAttribute('disabled')
		).toBe(true);
		await rendered.rerender({
			open: true,
			show,
			target: { kind: 'episode', episodeId: 102, label: 'S01E02 Next' },
			profileNames
		});
		resolveGrab({
			data: { downloadId: 1, downloadClientId: 2, clientDownloadId: 'abc' },
			error: undefined,
			response: { status: 200 }
		});
		await new Promise((resolve) => setTimeout(resolve, 20));
		expect(screen.queryByRole('status')).toBeNull();
	});

	it('does not render an empty rejection paragraph', async () => {
		signIn([]);
		get.mockResolvedValue({
			data: tvReleases({
				episodeId: 101,
				releases: [tvRelease({ id: 'bad', accepted: false, rejections: [] })]
			}),
			error: undefined,
			response: { status: 200 }
		} as never);
		render(
			TvSearchDialog,
			{
				props: {
					open: true,
					show,
					target: { kind: 'episode', episodeId: 101, label: 'S01E01 Pilot' },
					profileNames
				}
			},
			{ wrapper: QueryWrapper }
		);
		const badge = await screen.findByText('Rejected');
		const cell = badge.closest('td');
		expect(cell?.querySelector('p.text-destructive')).toBeNull();
	});
});
