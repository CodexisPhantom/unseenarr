import { describe, expect, it } from 'vite-plus/test';
import type { MonitoredFilter } from './library.js';
import {
	defaultOpenSeason,
	episodeCode,
	existingShow,
	filesForEpisode,
	isValidShowId,
	matchesShow,
	monitorNewItemsNames,
	monitorOptionNames,
	monitoredEpisodes,
	noShowFilters,
	searchSummaryText,
	seasonLabel,
	showLookupYear,
	unattachedShowProfiles,
	visibleShows,
	withEpisodeMonitored,
	withSeasonMonitored,
	withShowMonitored,
	type Episode,
	type Season,
	type Show,
	type ShowLookup
} from './shows.js';

function episode(patch: Partial<Episode>): Episode {
	return {
		id: 1,
		seasonNumber: 1,
		episodeNumber: 1,
		title: 'Episode',
		monitored: true,
		...patch
	} as Episode;
}

function season(patch: Partial<Season>): Season {
	return {
		seasonNumber: 1,
		monitored: true,
		episodes: [episode({})],
		...patch
	} as Season;
}

function show(patch: Partial<Show>): Show {
	return {
		id: 1,
		tmdbId: 1,
		tvdbId: null,
		title: 'Show',
		sortTitle: 'show',
		year: 2000,
		monitored: true,
		monitorNewItems: 'all',
		seasons: [],
		addedAt: '2026-01-01T00:00:00Z',
		...patch
	} as Show;
}

const matrix = show({ id: 1, title: 'The Matrix', sortTitle: 'matrix', year: 1999 });
const alien = show({
	id: 2,
	title: 'Alien',
	sortTitle: 'alien',
	year: 1979,
	monitored: false,
	addedAt: '2026-03-01T00:00:00Z',
	tmdbId: 2,
	tvdbId: 20
});
const dune = show({
	id: 3,
	title: 'Dune',
	sortTitle: 'dune',
	originalTitle: 'Duna',
	addedAt: '2026-02-01T00:00:00Z',
	tmdbId: null,
	tvdbId: 30
});
const all = [matrix, alien, dune];

describe('isValidShowId', () => {
	it('accepts positive integers only', () => {
		expect(isValidShowId(1)).toBe(true);
		expect(isValidShowId(0)).toBe(false);
		expect(isValidShowId(-1)).toBe(false);
		expect(isValidShowId(1.5)).toBe(false);
		expect(isValidShowId(Number.NaN)).toBe(false);
		expect(isValidShowId(Number.POSITIVE_INFINITY)).toBe(false);
	});
});

describe('matchesShow', () => {
	it('lets everything through without filters', () => {
		expect(all.every((s) => matchesShow(s, noShowFilters))).toBe(true);
	});

	it('filters by text on title, original title and year, ignoring case', () => {
		const ids = (text: string) =>
			visibleShows(all, { ...noShowFilters, text }, 'title', 'asc').map((s) => s.id);
		expect(ids(' MATRIX ')).toEqual([1]);
		expect(ids('duna')).toEqual([3]);
		expect(ids('1979')).toEqual([2]);
		expect(ids('nope')).toEqual([]);
	});

	it('filters by monitored state', () => {
		const ids = (monitored: MonitoredFilter) =>
			visibleShows(all, { ...noShowFilters, monitored }, 'title', 'asc').map((s) => s.id);
		expect(ids('monitored')).toEqual([3, 1]);
		expect(ids('unmonitored')).toEqual([2]);
	});
});

describe('visibleShows', () => {
	const order = (key: 'title' | 'year' | 'added', direction: 'asc' | 'desc') =>
		visibleShows(all, noShowFilters, key, direction).map((s) => s.id);

	it('sorts by title without the leading article, by year and by date added', () => {
		expect(order('title', 'asc')).toEqual([2, 3, 1]);
		expect(order('title', 'desc')).toEqual([1, 3, 2]);
		expect(order('year', 'asc')).toEqual([2, 1, 3]);
		expect(order('added', 'desc')).toEqual([2, 3, 1]);
	});

	it('leaves the input alone', () => {
		const input = [matrix, alien];
		visibleShows(input, noShowFilters, 'year', 'desc');
		expect(input).toEqual([matrix, alien]);
	});
});

describe('seasonLabel and episodeCode', () => {
	it('names specials and numbered seasons', () => {
		expect(seasonLabel(0)).toBe('Specials');
		expect(seasonLabel(1)).toBe('Season 1');
		expect(seasonLabel(12)).toBe('Season 12');
	});

	it('builds two-digit codes, keeping longer numbers', () => {
		expect(episodeCode({ seasonNumber: 1, episodeNumber: 2 })).toBe('S01E02');
		expect(episodeCode({ seasonNumber: 0, episodeNumber: 10 })).toBe('S00E10');
		expect(episodeCode({ seasonNumber: 12, episodeNumber: 105 })).toBe('S12E105');
	});
});

describe('monitoredEpisodes', () => {
	it('counts monitored episodes', () => {
		const s = season({
			episodes: [
				episode({ id: 1, monitored: true }),
				episode({ id: 2, monitored: false }),
				episode({ id: 3, monitored: true })
			]
		});
		expect(monitoredEpisodes(s)).toBe(2);
		expect(monitoredEpisodes(season({ episodes: [] }))).toBe(0);
	});
});

describe('defaultOpenSeason', () => {
	it('opens the newest numbered season', () => {
		const s = show({
			seasons: [season({ seasonNumber: 0 }), season({ seasonNumber: 2 }), season({ seasonNumber: 1 })]
		});
		expect(defaultOpenSeason(s)).toBe(2);
	});

	it('falls back to specials, then to null', () => {
		expect(defaultOpenSeason(show({ seasons: [season({ seasonNumber: 0 })] }))).toBe(0);
		expect(defaultOpenSeason(show({ seasons: [] }))).toBeNull();
	});
});

describe('existingShow', () => {
	const lookup = (patch: Partial<ShowLookup>): ShowLookup =>
		({ tmdbId: 2, title: 'Alien', originalTitle: 'Alien', overview: '', ...patch }) as ShowLookup;

	it('matches by TMDB id first', () => {
		expect(existingShow(all, lookup({ tvdbId: 30 }))?.id).toBe(2);
	});

	it('falls back to TVDB id when TMDB id matches nothing', () => {
		expect(existingShow(all, lookup({ tmdbId: 99, tvdbId: 30 }))?.id).toBe(3);
	});

	it('is undefined for a new show', () => {
		expect(existingShow(all, lookup({ tmdbId: 99, tvdbId: 99 }))).toBeUndefined();
		expect(existingShow(all, lookup({ tmdbId: 99, tvdbId: null }))).toBeUndefined();
	});
});

describe('showLookupYear', () => {
	const base = { tmdbId: 1, title: 't', originalTitle: 't', overview: '' } as ShowLookup;
	it('prefers year, then the first air date', () => {
		expect(showLookupYear({ ...base, year: 1999, firstAirDate: '2001-01-01' })).toBe(1999);
		expect(showLookupYear({ ...base, firstAirDate: '2001-05-02' })).toBe(2001);
		expect(showLookupYear({ ...base, firstAirDate: 'nope' })).toBeNull();
		expect(showLookupYear(base)).toBeNull();
	});
});

describe('monitor choices', () => {
	it('names every backend monitor option', () => {
		expect(Object.keys(monitorOptionNames).sort()).toEqual(['all', 'future', 'missing', 'none']);
		expect(Object.keys(monitorNewItemsNames).sort()).toEqual(['all', 'none']);
	});
});

describe('monitored patches', () => {
	const base = show({
		seasons: [
			season({
				seasonNumber: 1,
				monitored: true,
				episodes: [episode({ id: 1, monitored: true }), episode({ id: 2, monitored: true })]
			}),
			season({ seasonNumber: 2, monitored: false, episodes: [episode({ id: 3, monitored: false })] })
		]
	});

	it('withShowMonitored copies', () => {
		const next = withShowMonitored(base, false);
		expect(next.monitored).toBe(false);
		expect(base.monitored).toBe(true);
	});

	it('withSeasonMonitored sets the season and its episodes only', () => {
		const next = withSeasonMonitored(base, 1, false);
		expect(next.seasons[0]?.monitored).toBe(false);
		expect(next.seasons[0]?.episodes.every((e) => !e.monitored)).toBe(true);
		expect(next.seasons[1]?.monitored).toBe(false);
		expect(next.seasons[1]?.episodes[0]?.monitored).toBe(false);
		expect(base.seasons[0]?.monitored).toBe(true);
		expect(base.seasons[0]?.episodes[0]?.monitored).toBe(true);
	});

	it('withEpisodeMonitored sets one episode only', () => {
		const next = withEpisodeMonitored(base, 3, true);
		expect(next.seasons[1]?.episodes[0]?.monitored).toBe(true);
		expect(next.seasons[1]?.monitored).toBe(false);
		expect(next.seasons[0]?.episodes[0]?.monitored).toBe(true);
		expect(base.seasons[1]?.episodes[0]?.monitored).toBe(false);
	});
});

describe('unattachedShowProfiles', () => {
	it('offers show-kind profiles the show does not have yet', () => {
		const target = show({
			profiles: [{ id: 9, qualityProfileId: 2, isPrimary: true }]
		});
		const offered = unattachedShowProfiles(
			[
				{ id: 1, mediaKind: 'movie' },
				{ id: 2, mediaKind: 'show' },
				{ id: 3, mediaKind: 'show' },
				{ id: 4 }
			],
			target
		);
		expect(offered.map((profile) => profile.id)).toEqual([3]);
	});
});

describe('searchSummaryText', () => {
	it('counts searched episodes and grabbed releases', () => {
		expect(searchSummaryText({ searched: 1, grabbed: 1 })).toBe(
			'Searched 1 episode and grabbed 1 release.'
		);
		expect(searchSummaryText({ searched: 3, grabbed: 0 })).toBe(
			'Searched 3 episodes and grabbed 0 releases.'
		);
	});
});

describe('filesForEpisode', () => {
	const files = [
		{ id: 1, episodeIds: [11, 12] },
		{ id: 2, episodeIds: [12] },
		{ id: 3, episodeIds: [13] }
	];

	it('returns a multi-episode file for each episode it covers', () => {
		expect(filesForEpisode(files, 11).map((file) => file.id)).toEqual([1]);
		expect(filesForEpisode(files, 12).map((file) => file.id)).toEqual([1, 2]);
	});

	it('returns nothing for an episode without a file', () => {
		expect(filesForEpisode(files, 99)).toEqual([]);
	});
});
