import { describe, expect, it } from 'vite-plus/test';
import type { Movie } from './library.js';
import type { Show } from './shows.js';
import {
	canMatchToMovie,
	canMatchToShow,
	canShowMatchAction,
	hasEpisodeMapping,
	downloadBadgeLabel,
	downloadsForMovie,
	failureReasonLabel,
	formatEta,
	formatSpeed,
	matchableMovies,
	matchableShows,
	movieOptionLabel,
	showOptionLabel,
	patchQueueProgress,
	progressPercent,
	stateBadgeVariant,
	stateLabel,
	type QueueItem
} from './queue.js';

describe('failureReasonLabel', () => {
	it('names every reason code', () => {
		for (const reason of ['pathMissing', 'diskFull', 'collision', 'noVideo', 'noMatch', 'other']) {
			expect(failureReasonLabel(reason)).toBeTruthy();
		}
	});

	it('falls back to the generic text for an unknown code', () => {
		expect(failureReasonLabel('somethingElse')).toBe('The import failed');
	});

	it('returns null when the download carries no reason', () => {
		expect(failureReasonLabel(null)).toBeNull();
		expect(failureReasonLabel(undefined)).toBeNull();
	});
});

function sampleItem(overrides: Partial<QueueItem> = {}): QueueItem {
	return {
		id: 1,
		movieId: 42,
		movieTitle: 'The Matrix',
		movieYear: 1999,
		showId: null,
		showTitle: null,
		episodeIds: [],
		movieProfileId: 7,
		downloadClientId: 3,
		downloadClientName: 'qBit',
		releaseTitle: 'The.Matrix.1999.1080p.BluRay',
		qualityId: 7,
		customFormatScore: 0,
		size: 10_000_000_000,
		progress: 0.25,
		speed: 1_048_576,
		eta: 180,
		state: 'downloading',
		error: null,
		grabbedAt: '2026-11-26T12:00:00.000Z',
		failureReason: null,
		relatedCrossSeeds: [],
		...overrides
	};
}

describe('queue helpers', () => {
	it('formats progress percentages with clamping', () => {
		expect(progressPercent(0)).toBe(0);
		expect(progressPercent(0.426)).toBe(43);
		expect(progressPercent(1)).toBe(100);
		expect(progressPercent(-0.5)).toBe(0);
		expect(progressPercent(1.5)).toBe(100);
		expect(progressPercent(Number.NaN)).toBe(0);
	});

	it('formats download speeds', () => {
		expect(formatSpeed(0)).toBe('—');
		expect(formatSpeed(-10)).toBe('—');
		expect(formatSpeed(null)).toBe('—');
		expect(formatSpeed(512)).toBe('512 B/s');
		expect(formatSpeed(1024 * 1024 * 12.5)).toBe('12.5 MB/s');
	});

	it('formats ETA values', () => {
		expect(formatEta(null)).toBe('—');
		expect(formatEta(-1)).toBe('—');
		expect(formatEta(0)).toBe('0s');
		expect(formatEta(45)).toBe('45s');
		expect(formatEta(120)).toBe('2m');
		expect(formatEta(125)).toBe('2m 5s');
		expect(formatEta(3600)).toBe('1h');
		expect(formatEta(3665)).toBe('1h 1m');
	});

	it('maps states to labels and badge variants', () => {
		expect(stateLabel('queued')).toBe('Queued');
		expect(stateLabel('downloading')).toBe('Downloading');
		expect(stateLabel('paused')).toBe('Paused');
		expect(stateLabel('completed')).toBe('Completed');
		expect(stateLabel('importing')).toBe('Importing');
		expect(stateLabel('importFailed')).toBe('Import failed');
		expect(stateLabel('custom')).toBe('custom');

		expect(stateBadgeVariant('downloading')).toBe('default');
		expect(stateBadgeVariant('importing')).toBe('default');
		expect(stateBadgeVariant('completed')).toBe('secondary');
		expect(stateBadgeVariant('importFailed')).toBe('destructive');
		expect(stateBadgeVariant('queued')).toBe('outline');
	});

	it('patches live progress from SSE without mutating original items', () => {
		const first = sampleItem({ id: 1, progress: 0.2, speed: 500, eta: 200, state: 'downloading' });
		const second = sampleItem({ id: 2, movieId: 99, progress: 0.1 });
		const items = [first, second];

		const updated = patchQueueProgress(items, {
			id: 1,
			progress: 0.75,
			speed: 2_000_000,
			eta: 45,
			state: 'downloading'
		});

		expect(updated[0]?.progress).toBe(0.75);
		expect(updated[0]?.speed).toBe(2_000_000);
		expect(updated[0]?.eta).toBe(45);
		expect(updated[1]).toBe(second);
		expect(first.progress).toBe(0.2);

		// Partial payloads preserve existing speed/eta/state.
		const partial = patchQueueProgress(updated, { id: 1, progress: 0.9 });
		expect(partial[0]?.progress).toBe(0.9);
		expect(partial[0]?.speed).toBe(2_000_000);
		expect(partial[0]?.eta).toBe(45);
		expect(partial[0]?.state).toBe('downloading');
	});

	it('offers a match only for a failed movie import', () => {
		expect(canMatchToMovie(sampleItem({ state: 'importFailed' }))).toBe(true);
		// A show download has no movie to match to.
		expect(
			canMatchToMovie(
				sampleItem({ state: 'importFailed', movieId: null, showId: 9, showTitle: 'A Show' })
			)
		).toBe(false);
		expect(canMatchToMovie(sampleItem({ state: 'downloading' }))).toBe(false);
		expect(canMatchToMovie(sampleItem({ state: 'importing' }))).toBe(false);
		expect(canMatchToMovie(sampleItem({ state: 'completed' }))).toBe(false);
	});

	it('offers the show match for a failed TV import', () => {
		expect(
			canMatchToShow(
				sampleItem({ state: 'importFailed', movieId: null, showId: 9, showTitle: 'A Show' })
			)
		).toBe(true);
		expect(canMatchToShow(sampleItem({ state: 'importFailed' }))).toBe(false);
		expect(
			canMatchToShow(sampleItem({ state: 'downloading', movieId: null, showId: 9 }))
		).toBe(false);
	});

	it('filters downloads for a movie and builds badge labels', () => {
		const a = sampleItem({ id: 1, movieId: 42, progress: 0.64, state: 'downloading' });
		const b = sampleItem({ id: 2, movieId: 99, state: 'importing' });
		expect(downloadsForMovie([a, b], 42)).toEqual([a]);
		expect(downloadsForMovie([a, b], 7)).toEqual([]);

		expect(downloadBadgeLabel(a)).toBe('Downloading · 64%');
		expect(downloadBadgeLabel(b)).toBe('Importing');
	});
});

function sampleMovie(overrides: Partial<Movie> = {}): Movie {
	return {
		addedAt: '2026-01-01T00:00:00.000Z',
		folderName: 'The Matrix (1999)',
		id: 42,
		minimumAvailability: 'released',
		monitored: true,
		profiles: [],
		rootFolderId: 1,
		sortTitle: 'matrix',
		status: 'released',
		tags: [],
		title: 'The Matrix',
		tmdbId: 603,
		updatedAt: '2026-01-01T00:00:00.000Z',
		year: 1999,
		...overrides
	};
}

describe('canShowMatchAction', () => {
	it('requires both queue management and library read access', () => {
		expect(canShowMatchAction(['queue:manage', 'library:read'])).toBe(true);
		expect(canShowMatchAction(['queue:manage'])).toBe(false);
		expect(canShowMatchAction(['library:read'])).toBe(false);
		expect(canShowMatchAction([])).toBe(false);
	});
});

describe('matchableMovies', () => {
	const matrix = sampleMovie({ id: 42, title: 'The Matrix', year: 1999 });
	const reloaded = sampleMovie({
		id: 43,
		title: 'The Matrix Reloaded',
		year: 2003,
		originalTitle: 'The Matrix Reloaded'
	});
	const other = sampleMovie({ id: 44, title: 'Spirited Away', year: 2001, sortTitle: 'spirited away' });
	const movies = [matrix, reloaded, other];

	it('lists every movie but the current one when nothing is searched', () => {
		expect(matchableMovies(movies, '', 42)).toEqual([reloaded, other]);
		expect(matchableMovies(movies, '  ', null)).toEqual(movies);
	});

	it('matches title, original title and year, case-insensitively', () => {
		expect(matchableMovies(movies, 'matrix', null)).toEqual([matrix, reloaded]);
		expect(matchableMovies(movies, 'MATRIX RELOADED', null)).toEqual([reloaded]);
		expect(matchableMovies(movies, '2001', null)).toEqual([other]);
		expect(matchableMovies(movies, 'spirited', 42)).toEqual([other]);
	});

	it('finds nothing for an unmatched search', () => {
		expect(matchableMovies(movies, 'unknown', null)).toEqual([]);
	});

	it('labels a picker row with title and year', () => {
		expect(movieOptionLabel(matrix)).toBe('The Matrix (1999)');
	});
});

function sampleShow(overrides: Partial<Show> = {}): Show {
	return {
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
		seasons: [],
		addedAt: '2026-01-01T00:00:00.000Z',
		updatedAt: '2026-01-01T00:00:00.000Z',
		...overrides
	};
}

describe('show match helpers', () => {
	const example = sampleShow({ id: 7, title: 'Example Show', year: 2026 });
	const other = sampleShow({ id: 8, title: 'Another Show', originalTitle: 'Alt', year: 2020 });

	it('lists shows in library order and filters by title, original title and year', () => {
		expect(matchableShows([example, other], '')).toEqual([example, other]);
		expect(matchableShows([example, other], '  example ')).toEqual([example]);
		expect(matchableShows([example, other], 'alt')).toEqual([other]);
		expect(matchableShows([example, other], '2020')).toEqual([other]);
		expect(matchableShows([example, other], 'missing')).toEqual([]);
	});

	it('labels a show picker row with title and year', () => {
		expect(showOptionLabel(example)).toBe('Example Show (2026)');
	});

	it('needs at least one episode for every file', () => {
		const files = [{ path: 'a.mkv' }, { path: 'b.mkv' }];
		expect(hasEpisodeMapping(files, {})).toBe(false);
		expect(hasEpisodeMapping([], {})).toBe(false);
		expect(hasEpisodeMapping(files, { 'a.mkv': [1], 'b.mkv': [] })).toBe(false);
		expect(hasEpisodeMapping(files, { 'a.mkv': [1], 'b.mkv': [2, 3] })).toBe(true);
	});
});
