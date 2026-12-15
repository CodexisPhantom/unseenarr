import { describe, expect, it } from 'vite-plus/test';
import {
	configsFailed,
	effectiveSearchOnAdd,
	loadChoices,
	lookupYear,
	pickId,
	saveChoices,
	type MovieLookup
} from './add.js';

function memory(initial?: string) {
	const data = new Map<string, string>();
	if (initial !== undefined) data.set('unseenarr.add.choices', initial);
	return {
		getItem: (key: string) => data.get(key) ?? null,
		setItem: (key: string, value: string) => void data.set(key, value)
	};
}

describe('remembered choices', () => {
	it('returns what was saved', () => {
		const store = memory();
		saveChoices({ rootFolderId: 2, qualityProfileId: 7 }, store);
		expect(loadChoices(store)).toEqual({ rootFolderId: 2, qualityProfileId: 7 });
	});

	it('returns nulls for nothing, junk or an unusable store', () => {
		const none = { rootFolderId: null, qualityProfileId: null };
		expect(loadChoices(memory())).toEqual(none);
		expect(loadChoices(memory('{not json'))).toEqual(none);
		expect(loadChoices(memory('{"rootFolderId":"a","qualityProfileId":1.5}'))).toEqual(none);
		expect(loadChoices(null)).toEqual(none);
	});

	it('does not throw when the store refuses a write', () => {
		const full = {
			getItem: () => null,
			setItem: () => {
				throw new Error('quota');
			}
		};
		expect(() => saveChoices({ rootFolderId: 1, qualityProfileId: 1 }, full)).not.toThrow();
		expect(() => saveChoices({ rootFolderId: 1, qualityProfileId: 1 }, null)).not.toThrow();
	});
});

describe('pickId', () => {
	it('keeps a remembered id that is still offered', () => {
		expect(pickId(2, [1, 2, 3])).toBe(2);
	});
	it('falls back to the first offered id', () => {
		expect(pickId(9, [1, 2])).toBe(1);
		expect(pickId(null, [4])).toBe(4);
	});
	it('is null when nothing is offered', () => {
		expect(pickId(1, [])).toBeNull();
	});
});

describe('configsFailed', () => {
	it('flags a failed root-folder or profile query for movies', () => {
		expect(configsFailed('movie', true, false)).toBe(true);
		expect(configsFailed('movie', false, true)).toBe(true);
		expect(configsFailed('movie', true, true)).toBe(true);
	});

	it('ignores the profile query for shows', () => {
		expect(configsFailed('show', false, true)).toBe(false);
		expect(configsFailed('show', true, true)).toBe(true);
	});

	it('is false while nothing failed', () => {
		expect(configsFailed('movie', false, false)).toBe(false);
		expect(configsFailed('show', false, false)).toBe(false);
	});
});

describe('effectiveSearchOnAdd', () => {
	it('is true only when monitored, requested and allowed to search', () => {
		expect(effectiveSearchOnAdd(true, true, true)).toBe(true);
	});
	it('is false without `search:run`, even when requested', () => {
		expect(effectiveSearchOnAdd(true, true, false)).toBe(false);
	});
	it('is false for an unmonitored movie or an unrequested search', () => {
		expect(effectiveSearchOnAdd(false, true, true)).toBe(false);
		expect(effectiveSearchOnAdd(true, false, true)).toBe(false);
	});
});

describe('lookupYear', () => {
	const base = { tmdbId: 1, title: 't', originalTitle: 't', overview: '' } as MovieLookup;
	it('prefers year, then the release date', () => {
		expect(lookupYear({ ...base, year: 1999, releaseDate: '2001-01-01' })).toBe(1999);
		expect(lookupYear({ ...base, releaseDate: '2001-05-02' })).toBe(2001);
		expect(lookupYear(base)).toBeNull();
	});
});
