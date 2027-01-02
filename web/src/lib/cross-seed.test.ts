import { describe, expect, it } from 'vite-plus/test';
import {
	crossSeedDraftOf,
	crossSeedFieldErrors,
	crossSeedItemTitle,
	crossSeedMatchKindLabel,
	crossSeedReason,
	crossSeedSettingsChanges,
	crossSeedSourceTitle,
	crossSeedStateBadgeVariant,
	crossSeedStateLabel,
	formatCrossSeedCategories,
	parseCrossSeedCategories,
	type CrossSeedDraft,
	type CrossSeedItem,
	type CrossSeedSettings,
	type CrossSeedSource
} from './cross-seed.js';

const settings: CrossSeedSettings = {
	enabled: true,
	indexerIds: [2, 1],
	indexers: [
		{ id: 1, name: 'Alpha', kind: 'torznab', enabled: true, selected: true },
		{ id: 2, name: 'Beta', kind: 'cardigann', enabled: false, selected: true }
	],
	categories: [2000, 5000],
	tag: 'cross-seed',
	scanIntervalHours: 6,
	overridden: []
};

function item(overrides: Partial<CrossSeedItem> = {}): CrossSeedItem {
	return {
		id: 1,
		sourceDownloadId: 10,
		sourceReleaseTitle: 'The.Matrix.1999.1080p.BluRay',
		sourceHash: 'abc',
		sourceIndexerId: 1,
		sourceIndexerName: 'Source',
		movieId: 42,
		movieTitle: 'The Matrix',
		movieYear: 1999,
		showId: null,
		showTitle: null,
		showYear: null,
		downloadClientId: 1,
		downloadClientName: 'qBit',
		targetIndexerId: 2,
		targetIndexerName: 'Target',
		targetGuid: 'guid',
		targetReleaseTitle: 'The.Matrix.1999.1080p.BluRay.x264-TARGET',
		targetInfoHash: 'def',
		targetSavePath: null,
		matchKind: 'exact',
		state: 'rejected',
		reason: 'the torrent is already in the client',
		createdAt: '2026-12-27T00:00:00.000Z',
		updatedAt: '2026-12-27T00:00:00.000Z',
		...overrides
	};
}

function source(overrides: Partial<CrossSeedSource> = {}): CrossSeedSource {
	return {
		downloadId: 10,
		movieId: 42,
		movieTitle: 'The Matrix',
		movieYear: 1999,
		showId: null,
		showTitle: null,
		showYear: null,
		releaseTitle: 'The.Matrix.1999.1080p.BluRay',
		downloadClientId: 1,
		downloadClientName: 'qBit',
		sourceHash: 'abc',
		searchedAt: null,
		scannedAt: null,
		matchCount: 2,
		rejectedCount: 1,
		...overrides
	};
}

describe('cross-seed helpers', () => {
	it('labels states and picks badge variants', () => {
		expect(crossSeedStateLabel('seeding')).toBe('Seeding');
		expect(crossSeedStateLabel('adding')).toBe('Adding');
		expect(crossSeedStateLabel('incomplete')).toBe('Incomplete');
		expect(crossSeedStateLabel('rejected')).toBe('Rejected');
		expect(crossSeedStateLabel('failed')).toBe('Failed');
		expect(crossSeedStateLabel('other')).toBe('other');
		expect(crossSeedStateBadgeVariant('seeding')).toBe('default');
		expect(crossSeedStateBadgeVariant('adding')).toBe('secondary');
		expect(crossSeedStateBadgeVariant('rejected')).toBe('destructive');
		expect(crossSeedStateBadgeVariant('failed')).toBe('destructive');
		expect(crossSeedStateBadgeVariant('other')).toBe('outline');
	});

	it('formats match kinds, reasons and titles', () => {
		expect(crossSeedMatchKindLabel('exact')).toBe('Exact');
		expect(crossSeedMatchKindLabel('renamed')).toBe('Renamed');
		expect(crossSeedMatchKindLabel('partial')).toBe('Partial');
		expect(crossSeedMatchKindLabel('no match')).toBe('No match');
		expect(crossSeedMatchKindLabel(null)).toBe('—');
		expect(crossSeedMatchKindLabel('other')).toBe('other');
		expect(crossSeedReason(item())).toBe('the torrent is already in the client');
		expect(crossSeedReason(item({ reason: null }))).toBe('No reason recorded');
		expect(crossSeedReason(item({ state: 'failed', reason: null }))).toBe('—');
		expect(crossSeedItemTitle(item())).toBe('The Matrix');
		expect(
			crossSeedItemTitle(
				item({
					movieId: null,
					movieTitle: null,
					movieYear: null,
					showId: 7,
					showTitle: 'Example Show'
				})
			)
		).toBe('Example Show');
		expect(crossSeedItemTitle(item({ movieId: null, movieTitle: null, movieYear: null }))).toBe(
			'The.Matrix.1999.1080p.BluRay'
		);
		expect(crossSeedSourceTitle(source())).toBe('The Matrix');
		expect(crossSeedSourceTitle(source({ movieId: null, movieTitle: null }))).toBe(
			'The.Matrix.1999.1080p.BluRay'
		);
	});

	it('parses and formats categories', () => {
		expect(parseCrossSeedCategories('')).toEqual([]);
		expect(parseCrossSeedCategories('2000, 5000 2000')).toEqual([2000, 5000]);
		expect(parseCrossSeedCategories('2000, abc')).toBeUndefined();
		expect(parseCrossSeedCategories('-1')).toBeUndefined();
		expect(parseCrossSeedCategories('1000001')).toBeUndefined();
		expect(formatCrossSeedCategories([2000, 5000])).toBe('2000, 5000');
	});

	it('sends only changed settings and respects overrides', () => {
		const draft = crossSeedDraftOf(settings);
		expect(crossSeedSettingsChanges(draft, settings)).toEqual({});
		expect(
			crossSeedSettingsChanges(
				{
					enabled: false,
					indexerIds: [1],
					categories: '5040, 2040',
					tag: ' my-tag ',
					scanIntervalHours: 12
				},
				settings
			)
		).toEqual({
			enabled: false,
			indexerIds: [1],
			categories: [5040, 2040],
			tag: 'my-tag',
			scanIntervalHours: 12
		});
		const overridden: CrossSeedSettings = {
			...settings,
			overridden: ['enabled', 'categories', 'tag', 'scanIntervalHours']
		};
		expect(
			crossSeedSettingsChanges(
				{
					enabled: false,
					indexerIds: [1],
					categories: '5040',
					tag: 'other',
					scanIntervalHours: 12
				},
				overridden
			)
		).toEqual({ indexerIds: [1] });
	});

	it('reports invalid settings fields', () => {
		const clean: CrossSeedDraft = {
			enabled: true,
			indexerIds: [],
			categories: '2000, 5000',
			tag: 'cross-seed',
			scanIntervalHours: 6
		};
		expect(crossSeedFieldErrors(clean)).toEqual({});
		const errors = crossSeedFieldErrors({
			enabled: true,
			indexerIds: [],
			categories: 'abc',
			tag: '',
			scanIntervalHours: null
		});
		expect(Object.keys(errors).toSorted()).toEqual(['categories', 'scanIntervalHours', 'tag']);
		expect(
			crossSeedFieldErrors({
				...clean,
				tag: 'a,b',
				scanIntervalHours: 8761
			})
		).toEqual({
			tag: 'The tag cannot contain commas.',
			scanIntervalHours: 'Enter a whole number from 1 to 8760.'
		});
		expect(crossSeedFieldErrors({ ...clean, tag: '😀'.repeat(64) })).toEqual({});
		expect(crossSeedFieldErrors({ ...clean, tag: '😀'.repeat(65) })).toEqual({
			tag: 'Use at most 64 characters.'
		});
	});
});
