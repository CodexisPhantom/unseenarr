import { describe, expect, it } from 'vite-plus/test';
import {
	blocklistDate,
	blocklistReason,
	blocklistTitle,
	blocklistYear,
	canManageBlocklist,
	sortBlocklist,
	type BlocklistItem
} from './blocklist.js';

function sample(overrides: Partial<BlocklistItem> = {}): BlocklistItem {
	return {
		id: 1,
		movieId: 42,
		movieTitle: 'The Matrix',
		movieYear: 1999,
		releaseTitle: 'The.Matrix.1999.1080p.BluRay',
		reason: 'The import failed',
		indexerId: 3,
		createdAt: '2026-12-05T10:00:00.000Z',
		...overrides
	};
}

describe('canManageBlocklist', () => {
	it('requires queue:manage', () => {
		expect(canManageBlocklist(['queue:manage'])).toBe(true);
		expect(canManageBlocklist(['queue:read', 'library:read'])).toBe(false);
		expect(canManageBlocklist([])).toBe(false);
	});
});

describe('blocklistDate', () => {
	it('shows the local day of the creation timestamp', () => {
		for (const iso of [
			'2026-12-05T00:30:00.000Z',
			'2026-12-05T23:30:00.000Z',
			'2026-12-05T00:30:00.000+05:00',
			'2026-12-05T23:30:00.000-05:00'
		]) {
			expect(blocklistDate(iso)).toBe(new Date(iso).toLocaleDateString());
		}
		expect(blocklistDate('2026-12-05')).toBe('2026-12-05');
	});

	it('falls back to a dash for an empty value and the date part for an invalid timestamp', () => {
		expect(blocklistDate('')).toBe('-');
		expect(blocklistDate('2026-13-40T00:00:00.000Z')).toBe('2026-13-40');
	});
});

describe('sortBlocklist', () => {
	it('orders newest first and breaks ties by id', () => {
		const older = sample({ id: 1, createdAt: '2026-12-01T10:00:00.000Z' });
		const newer = sample({ id: 2, createdAt: '2026-12-05T10:00:00.000Z' });
		const sameDay = sample({ id: 3, createdAt: '2026-12-05T10:00:00.000Z' });

		expect(sortBlocklist([older, sameDay, newer]).map((item) => item.id)).toEqual([3, 2, 1]);
	});

	it('does not mutate the input list', () => {
		const items = [
			sample({ id: 1, createdAt: '2026-12-01T10:00:00.000Z' }),
			sample({ id: 2, createdAt: '2026-12-05T10:00:00.000Z' })
		];

		sortBlocklist(items);

		expect(items.map((item) => item.id)).toEqual([1, 2]);
	});
});

describe('blocklistTitle and blocklistYear', () => {
	it('name the movie of a movie row', () => {
		const item = sample();
		expect(blocklistTitle(item)).toBe('The Matrix');
		expect(blocklistYear(item)).toBe(1999);
	});

	it('name the show of a show row', () => {
		const item = sample({
			movieId: null,
			movieTitle: null,
			movieYear: null,
			showId: 7,
			showTitle: 'Example Show',
			showYear: 2026
		});
		expect(blocklistTitle(item)).toBe('Example Show');
		expect(blocklistYear(item)).toBe(2026);
	});

	it('fall back when neither target is named', () => {
		const item = sample({ movieId: null, movieTitle: null, movieYear: null });
		expect(blocklistTitle(item)).toBe('Unknown title');
		expect(blocklistYear(item)).toBeNull();
	});
});

describe('blocklistReason', () => {
	it('returns the stored reason', () => {
		expect(blocklistReason('The import failed')).toBe('The import failed');
	});

	it('falls back to a generic line for a blank reason', () => {
		expect(blocklistReason('   ')).toBe('The release failed.');
	});
});
