import { describe, expect, it } from 'vite-plus/test';
import {
	EMPTY_FILTERS,
	filterReleases,
	matchLabel,
	optionalNumber,
	parseDoneEvent,
	parseIndexerEvent,
	resultIndexers,
	searchStreamUrl,
	sortReleases,
	type FreeTextRelease
} from './free-text-search.js';

function release(id: string, overrides: Partial<FreeTextRelease> = {}): FreeTextRelease {
	return {
		id,
		guid: id,
		title: `Release ${id}`,
		indexerId: 1,
		indexerName: 'Alpha',
		size: 1024 ** 3,
		seeders: 10,
		leechers: 0,
		publishedAt: null,
		ageHours: 24,
		protocol: 'torrent',
		categories: [2000],
		grabs: null,
		files: null,
		freeleech: false,
		passwordProtected: false,
		libraryMatches: [],
		...overrides
	};
}

const ids = (releases: readonly FreeTextRelease[]) => releases.map((entry) => entry.id);

describe('searchStreamUrl', () => {
	it('builds the query with only the selected filters', () => {
		expect(searchStreamUrl({ query: ' matrix ', categoryId: 2000, indexerId: 4 })).toBe(
			'/api/v1/releases/search?query=matrix&categories=2000&indexerIds=4'
		);
		expect(searchStreamUrl({ query: 'dune', categoryId: null, indexerId: null })).toBe(
			'/api/v1/releases/search?query=dune'
		);
	});
});

describe('SSE parsing', () => {
	it('accepts a well-formed indexer event and rejects other JSON', () => {
		expect(
			parseIndexerEvent(
				JSON.stringify({ indexerId: 1, indexerName: 'Alpha', releases: [], error: null })
			)
		).toMatchObject({ indexerId: 1, indexerName: 'Alpha', releases: [] });
		expect(parseIndexerEvent('not json')).toBeNull();
		expect(parseIndexerEvent(JSON.stringify({ indexerId: 1 }))).toBeNull();
		expect(parseIndexerEvent(JSON.stringify(null))).toBeNull();
	});

	it('parses the done event and rejects invalid payloads', () => {
		expect(parseDoneEvent(JSON.stringify({ indexers: 2 }))).toEqual({ indexers: 2 });
		expect(parseDoneEvent(JSON.stringify({ indexers: 'two' }))).toBeNull();
		expect(parseDoneEvent('nope')).toBeNull();
	});
});

describe('filters', () => {
	const a = release('a', { indexerId: 1, seeders: 5, ageHours: 12, size: 1024 ** 3 });
	const b = release('b', { indexerId: 2, seeders: null, ageHours: null, size: null });
	const c = release('c', { indexerId: 1, seeders: 50, ageHours: 240, size: 5 * 1024 ** 3 });

	it('keeps everything with no filters', () => {
		expect(ids(filterReleases([a, b, c], EMPTY_FILTERS))).toEqual(['a', 'b', 'c']);
	});

	it('filters by indexer, seeders, age and size', () => {
		expect(ids(filterReleases([a, b, c], { ...EMPTY_FILTERS, indexerId: 1 }))).toEqual([
			'a',
			'c'
		]);
		expect(ids(filterReleases([a, b, c], { ...EMPTY_FILTERS, minSeeders: 10 }))).toEqual(['c']);
		expect(ids(filterReleases([a, b, c], { ...EMPTY_FILTERS, maxAgeDays: 1 }))).toEqual(['a']);
		expect(ids(filterReleases([a, b, c], { ...EMPTY_FILTERS, maxSizeGb: 2 }))).toEqual(['a']);
	});

	it('parses numeric inputs and ignores blanks or negatives', () => {
		expect(optionalNumber(' 5 ')).toBe(5);
		expect(optionalNumber(7)).toBe(7);
		expect(optionalNumber(null)).toBeNull();
		expect(optionalNumber('')).toBeNull();
		expect(optionalNumber('-1')).toBeNull();
		expect(optionalNumber('abc')).toBeNull();
	});
});

describe('sorting', () => {
	const a = release('a', { title: 'B movie', indexerName: 'Beta', seeders: 5, size: 300 });
	const b = release('b', { title: 'a movie', indexerName: 'Alpha', seeders: null, size: 100 });
	const c = release('c', { title: 'C movie', indexerName: 'Gamma', seeders: 50, size: 200 });

	it('keeps the arrival order without a key', () => {
		expect(ids(sortReleases([c, a, b], null, 'asc'))).toEqual(['c', 'a', 'b']);
	});

	it('sorts numbers and strings in both directions', () => {
		expect(ids(sortReleases([a, b, c], 'size', 'desc'))).toEqual(['a', 'c', 'b']);
		expect(ids(sortReleases([a, b, c], 'title', 'asc'))).toEqual(['b', 'a', 'c']);
		expect(ids(sortReleases([a, b, c], 'indexer', 'asc'))).toEqual(['b', 'a', 'c']);
	});

	it('puts missing values last in both directions', () => {
		expect(ids(sortReleases([a, b, c], 'seeders', 'asc'))).toEqual(['a', 'c', 'b']);
		expect(ids(sortReleases([a, b, c], 'seeders', 'desc'))).toEqual(['c', 'a', 'b']);
	});
});

describe('labels and indexer choices', () => {
	it('labels movie and show matches', () => {
		expect(matchLabel({ kind: 'movie', id: 1, title: 'The Matrix', year: 1999 })).toBe(
			'Movie: The Matrix (1999)'
		);
		expect(matchLabel({ kind: 'show', id: 2, title: 'Severance', year: 2022 })).toBe(
			'Show: Severance (2022)'
		);
	});

	it('lists each result indexer once, sorted by name', () => {
		expect(
			resultIndexers([
				release('a', { indexerId: 2, indexerName: 'Beta' }),
				release('b', { indexerId: 1, indexerName: 'Alpha' }),
				release('c', { indexerId: 2, indexerName: 'Beta' })
			])
		).toEqual([
			{ id: 1, name: 'Alpha' },
			{ id: 2, name: 'Beta' }
		]);
	});
});
