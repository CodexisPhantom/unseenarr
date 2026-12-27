import { describe, expect, it } from 'vite-plus/test';
import {
	filterTargets,
	manualImportPayload,
	manualRowReady,
	manualRowsReady,
	type ManualRow
} from './manual-import.js';

function row(overrides: Partial<ManualRow> = {}): ManualRow {
	return {
		file: {
			path: 'Season 1/episode.mkv',
			name: 'episode.mkv',
			size: 100,
			qualityId: 3,
			qualityName: 'WEBDL-1080p'
		},
		targetId: null,
		episodeIds: [],
		...overrides
	};
}

describe('manual import rows', () => {
	it('needs a target, and episodes for a show', () => {
		expect(manualRowReady('movie', row())).toBe(false);
		expect(manualRowReady('movie', row({ targetId: 1 }))).toBe(true);
		expect(manualRowReady('show', row({ targetId: 1 }))).toBe(false);
		expect(manualRowReady('show', row({ targetId: 1, episodeIds: [2] }))).toBe(true);
	});

	it('needs at least one row and every row ready', () => {
		expect(manualRowsReady('movie', [])).toBe(false);
		expect(manualRowsReady('movie', [row({ targetId: 1 }), row()])).toBe(false);
		expect(manualRowsReady('show', [row({ targetId: 1, episodeIds: [2] })])).toBe(true);
	});

	it('builds the request body for ready rows only', () => {
		const ready = row({
			file: {
				path: 'first.mkv',
				name: 'first.mkv',
				size: 100,
				qualityId: 3,
				qualityName: 'WEBDL-1080p'
			},
			targetId: 9,
			episodeIds: [4, 5]
		});
		const skipped = row();
		expect(manualImportPayload('/downloads/pack', 'show', [ready, skipped])).toEqual({
			path: '/downloads/pack',
			files: [
				{
					path: 'first.mkv',
					targetKind: 'show',
					showId: 9,
					episodeIds: [4, 5]
				}
			]
		});
		expect(manualImportPayload('/downloads/movie', 'movie', [row({ targetId: 3 })])).toEqual({
			path: '/downloads/movie',
			files: [{ path: 'Season 1/episode.mkv', targetKind: 'movie', movieId: 3 }]
		});
	});

	it('filters targets by title, original title and year', () => {
		const items = [
			{ title: 'The Matrix', originalTitle: null, year: 1999 },
			{ title: 'Amelie', originalTitle: 'Le Fabuleux Destin', year: 2001 }
		];
		expect(filterTargets(items, '')).toEqual(items);
		expect(filterTargets(items, 'matrix')).toEqual([items[0]]);
		expect(filterTargets(items, 'fabuleux')).toEqual([items[1]]);
		expect(filterTargets(items, '2001')).toEqual([items[1]]);
		expect(filterTargets(items, 'nothing')).toEqual([]);
	});
});
