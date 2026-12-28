import { describe, expect, it } from 'vite-plus/test';
import {
	distinctSeasonNumbers,
	movieBulkBody,
	movieEditHasChanges,
	showBulkBody,
	showEditHasChanges,
	toggleId
} from './bulk-edit.js';

describe('toggleId', () => {
	it('adds and removes ids', () => {
		expect(toggleId([], 1)).toEqual([1]);
		expect(toggleId([1, 2], 3)).toEqual([1, 2, 3]);
		expect(toggleId([1, 2], 1)).toEqual([2]);
		expect(toggleId([2], 2)).toEqual([]);
	});
});

describe('distinctSeasonNumbers', () => {
	it('collects ascending season numbers across shows and skips specials', () => {
		const shows = [
			{ seasons: [{ seasonNumber: 0 }, { seasonNumber: 2 }, { seasonNumber: 1 }] },
			{ seasons: [{ seasonNumber: 1 }, { seasonNumber: 3 }] },
			{ seasons: [] }
		];
		expect(distinctSeasonNumbers(shows)).toEqual([1, 2, 3]);
		expect(distinctSeasonNumbers([])).toEqual([]);
	});
});

describe('bulk bodies', () => {
	it('sends only the fields the user set, and omits empty tag lists', () => {
		expect(movieBulkBody([1, 2], { monitored: false, addTags: [3], removeTags: [] })).toEqual({
			ids: [1, 2],
			monitored: false,
			addTags: [3]
		});
		expect(
			showBulkBody([4], {
				monitorNewItems: 'none',
				seasons: [{ seasonNumber: 1, monitored: false }]
			})
		).toEqual({
			ids: [4],
			monitorNewItems: 'none',
			seasons: [{ seasonNumber: 1, monitored: false }]
		});
		expect(showBulkBody([4], { seriesType: 'anime' })).toEqual({
			ids: [4],
			seriesType: 'anime'
		});
		expect(movieBulkBody([1], {})).toEqual({ ids: [1] });
	});

	it('reports whether an edit changes anything', () => {
		expect(movieEditHasChanges({})).toBe(false);
		expect(movieEditHasChanges({ addTags: [] })).toBe(false);
		expect(movieEditHasChanges({ monitored: true })).toBe(true);
		expect(showEditHasChanges({ seasons: [] })).toBe(false);
		expect(showEditHasChanges({ qualityProfileId: 9 })).toBe(true);
		expect(showEditHasChanges({ seriesType: 'anime' })).toBe(true);
		expect(
			showEditHasChanges({ seasons: [{ seasonNumber: 1, monitored: true }] })
		).toBe(true);
	});
});
