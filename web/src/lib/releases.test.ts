import { describe, expect, it } from 'vite-plus/test';
import {
	filterByQuality,
	formatAge,
	formatScore,
	grabLabel,
	grabProblemMessage,
	isGrabDisabled,
	otherSources,
	availableAgainText,
	qualityChoices,
	rejectionText,
	sortReleases,
	type Problem,
	type Release,
	type ReleaseSource,
	type TvRelease
} from './releases.js';

function source(
	id: string,
	indexerName = 'Indexer',
	overrides: Partial<ReleaseSource> = {}
): ReleaseSource {
	return {
		id,
		guid: id,
		indexerId: 1,
		indexerName,
		freeleech: false,
		accepted: true,
		rejections: [],
		...overrides
	};
}

function release(id: string, overrides: Partial<Release> = {}): Release {
	return {
		id,
		guid: id,
		title: id,
		indexerId: 1,
		indexerName: 'Indexer',
		sources: [source(id)],
		qualityId: 7,
		qualityName: 'Bluray-1080p',
		size: 1000,
		seeders: 10,
		leechers: 0,
		publishedAt: null,
		ageHours: 5,
		protocol: 'torrent',
		languages: ['en'],
		releaseGroup: null,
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

const ids = <T extends { id: string }>(releases: readonly T[]) => releases.map((r) => r.id);

describe('sortReleases', () => {
	const a = release('a', { size: 300, seeders: 5, title: 'B movie' });
	const b = release('b', { size: 100, seeders: null, title: 'a movie' });
	const c = release('c', { size: 200, seeders: 50, title: 'C movie' });

	it('keeps the server order without a key', () => {
		expect(ids(sortReleases([c, a, b], null, 'asc'))).toEqual(['c', 'a', 'b']);
	});

	it('sorts by a number in both directions', () => {
		expect(ids(sortReleases([a, b, c], 'size', 'asc'))).toEqual(['b', 'c', 'a']);
		expect(ids(sortReleases([a, b, c], 'size', 'desc'))).toEqual(['a', 'c', 'b']);
	});

	it('puts a missing value last in both directions', () => {
		expect(ids(sortReleases([a, b, c], 'seeders', 'asc'))).toEqual(['a', 'c', 'b']);
		expect(ids(sortReleases([a, b, c], 'seeders', 'desc'))).toEqual(['c', 'a', 'b']);
	});

	it('sorts titles without regard to case', () => {
		expect(ids(sortReleases([a, b, c], 'title', 'asc'))).toEqual(['b', 'a', 'c']);
	});

	it('sorts by custom format score and keeps ties in server order', () => {
		const high = release('high', { score: { ...a.score, customFormatScore: 500 } });
		expect(ids(sortReleases([a, high, c], 'score', 'desc'))).toEqual(['high', 'a', 'c']);
	});

	it('does not change the input', () => {
		const input = [a, b, c];
		sortReleases(input, 'size', 'asc');
		expect(ids(input)).toEqual(['a', 'b', 'c']);
	});
});

describe('quality filter', () => {
	const hd = release('hd', { qualityId: 7, qualityName: 'Bluray-1080p' });
	const uhd = release('uhd', { qualityId: 19, qualityName: 'WEBDL-2160p' });
	const hd2 = release('hd2', { qualityId: 7, qualityName: 'Bluray-1080p' });

	it('lists each quality once, best first', () => {
		expect(qualityChoices([hd, uhd, hd2])).toEqual([
			{ id: 19, name: 'WEBDL-2160p' },
			{ id: 7, name: 'Bluray-1080p' }
		]);
	});

	it('keeps one quality, or everything for null', () => {
		expect(ids(filterByQuality([hd, uhd, hd2], 7))).toEqual(['hd', 'hd2']);
		expect(ids(filterByQuality([hd, uhd, hd2], null))).toEqual(['hd', 'uhd', 'hd2']);
	});
});

describe('otherSources', () => {
	it('lists the sources other than the chosen one', () => {
		const grouped = release('alpha-source', {
			sources: [
				source('alpha-source', 'Alpha', { freeleech: true }),
				source('beta-source', 'Beta'),
				source('gamma-source', 'Gamma', {
					accepted: false,
					rejections: [{ code: 'quality_not_allowed', reason: 'Quality is not allowed' }]
				}),
				source('delta-source', 'Delta', {
					accepted: false,
					rejections: [
						{ code: 'too_small', reason: 'Smaller than the minimum' },
						{ code: 'blocklisted', reason: 'On the blocklist' }
					]
				})
			]
		});
		const others = otherSources(grouped);
		expect(others.map((entry) => entry.indexerName)).toEqual(['Beta', 'Gamma', 'Delta']);
		expect(others.map((entry) => entry.accepted)).toEqual([true, false, false]);
		expect(rejectionText(others[1])).toBe('Quality is not allowed');
		expect(rejectionText(others[2])).toBe('Smaller than the minimum\nOn the blocklist');
	});

	it('returns no other sources for a single source release', () => {
		expect(otherSources(release('only'))).toEqual([]);
	});
});

describe('formatting', () => {
	it('joins the rejection reasons', () => {
		const rejected = release('r', {
			accepted: false,
			rejections: [
				{ code: 'quality_not_allowed', reason: 'Quality is not allowed' },
				{ code: 'too_large', reason: 'Larger than the maximum' }
			]
		});
		expect(rejectionText(rejected)).toBe('Quality is not allowed\nLarger than the maximum');
	});

	it('shows an age in the nearest unit', () => {
		expect(formatAge(0.5)).toBe('30 min');
		expect(formatAge(5.9)).toBe('5 h');
		expect(formatAge(72)).toBe('3 d');
		expect(formatAge(24 * 800)).toBe('2 y');
		expect(formatAge(null)).toBe('—');
	});

	it('signs a score', () => {
		expect(formatScore(500)).toBe('+500');
		expect(formatScore(-100)).toBe('-100');
		expect(formatScore(0)).toBe('0');
	});
});

describe('grab button state', () => {
	it('enables an accepted release that was not grabbed', () => {
		expect(isGrabDisabled(release('a'), false, false)).toBe(false);
	});

	it('disables a rejected release, the server refuses those with 422', () => {
		expect(isGrabDisabled(release('a', { accepted: false }), false, false)).toBe(true);
	});

	it('disables a grabbed release and every release while a grab is pending', () => {
		expect(isGrabDisabled(release('a'), true, false)).toBe(true);
		expect(isGrabDisabled(release('a'), false, true)).toBe(true);
	});

	it('labels the button for each state', () => {
		expect(grabLabel(false, false)).toBe('Grab');
		expect(grabLabel(false, true)).toBe('Grabbing…');
		expect(grabLabel(true, false)).toBe('Grabbed');
	});
});

describe('grabProblemMessage', () => {
	function problem(overrides: Partial<Problem> = {}): Problem {
		return {
			type: 'https://unseenarr.invalid/problems/test',
			title: 'Problem',
			status: 500,
			code: 'test',
			...overrides
		};
	}

	it('shows the field message of a 422 instead of its raw detail', () => {
		const value = problem({
			status: 422,
			detail: 'id the quality profile rejected this release',
			errors: [{ field: 'id', message: 'the quality profile rejected this release' }]
		});
		expect(grabProblemMessage(value, 422)).toBe('The quality profile rejected this release.');
	});

	it('shows the detail when there is no field error', () => {
		const value = problem({ status: 403, detail: 'missing permission `release:grab`', errors: [] });
		expect(grabProblemMessage(value, 403)).toBe('missing permission `release:grab`');
	});

	it('shows the title of a 409 conflict and a 502 client failure', () => {
		expect(
			grabProblemMessage(
				problem({ status: 409, title: 'The movie profile already has an active download' }),
				409
			)
		).toBe('The movie profile already has an active download');
		expect(
			grabProblemMessage(
				problem({ status: 502, title: 'The download client did not accept the release' }),
				502
			)
		).toBe('The download client did not accept the release');
	});

	it('falls back by status without a problem', () => {
		expect(grabProblemMessage(undefined, 403)).toBe('You do not have permission to grab releases.');
		expect(grabProblemMessage(undefined, 404)).toBe(
			'This release is no longer available. Search again.'
		);
		expect(grabProblemMessage(undefined, 409)).toContain('already active');
		expect(grabProblemMessage(undefined, 409)).not.toContain('movie');
		expect(grabProblemMessage(undefined, 422)).toBe('The quality profile rejected this release.');
		expect(grabProblemMessage(undefined, 502)).toBe(
			'The download client did not accept this release.'
		);
		expect(grabProblemMessage(undefined, 500)).toBe('The release could not be grabbed.');
	});
});

describe('TV releases', () => {
	const first: TvRelease = {
		id: 'first',
		guid: 'first',
		title: 'Pilot.S01E01',
		indexerId: 1,
		indexerName: 'Indexer',
		sources: [source('first')],
		qualityId: 7,
		qualityName: 'WEBDL-1080p',
		size: 1000,
		seeders: 10,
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
		releaseType: 'episode'
	};
	const rejected: TvRelease = {
		...first,
		id: 'rejected',
		guid: 'rejected',
		sources: [source('rejected')],
		title: 'Pilot.S01E01.BAD',
		accepted: false,
		rejections: [{ code: 'quality_not_allowed', reason: 'Quality is not allowed' }]
	};

	it('sorts, filters and formats them with the shared helpers', () => {
		expect(qualityChoices([first]).map((choice) => choice.name)).toEqual(['WEBDL-1080p']);
		expect(ids(filterByQuality([first], 7))).toEqual(['first']);
		expect(ids(sortReleases([rejected, first], 'title', 'asc'))).toEqual(['first', 'rejected']);
		expect(rejectionText(rejected)).toBe('Quality is not allowed');
		expect(isGrabDisabled(rejected, false, false)).toBe(true);
	});
});

describe('available again', () => {
	it('shows the reset time in local time when the error carries one', () => {
		expect(availableAgainText(null)).toBe('');
		expect(availableAgainText('not a date')).toBe('');
		const iso = '2026-12-31T12:00:00.000Z';
		expect(availableAgainText(iso)).toBe(new Date(iso).toLocaleString());
	});
});
