import { describe, expect, it } from 'vite-plus/test';
import {
	indexerBulkBody,
	indexerBulkDeleteBody,
	indexerBulkDeleteSummary,
	indexerEditHasChanges,
	indexerTestOutcome
} from './indexer-bulk.js';

describe('indexer bulk edit', () => {
	it('sends only the fields the user set and omits empty tag lists', () => {
		expect(
			indexerBulkBody([3, 4], {
				enabled: false,
				priority: 5,
				proxyId: null,
				enableRss: false,
				addTags: [1],
				removeTags: []
			})
		).toEqual({
			ids: [3, 4],
			enabled: false,
			priority: 5,
			proxyId: null,
			enableRss: false,
			addTags: [1]
		});
		expect(indexerBulkBody([3], {})).toEqual({ ids: [3] });
		expect(
			indexerBulkBody([3], {
				queryLimit: 100,
				queryLimitPeriod: 'hour',
				grabLimit: 5,
				grabLimitPeriod: 'day',
				requestTimeoutSeconds: 45,
				minimumSeeders: null,
				seedRatio: 1.5,
				seedTimeMinutes: 120,
				seasonPackSeedTimeMinutes: 240,
				preferMagnet: false
			})
		).toEqual({
			ids: [3],
			queryLimit: 100,
			queryLimitPeriod: 'hour',
			grabLimit: 5,
			grabLimitPeriod: 'day',
			requestTimeoutSeconds: 45,
			minimumSeeders: null,
			seedRatio: 1.5,
			seedTimeMinutes: 120,
			seasonPackSeedTimeMinutes: 240,
			preferMagnet: false
		});
	});

	it('reports whether an edit changes anything', () => {
		expect(indexerEditHasChanges({})).toBe(false);
		expect(indexerEditHasChanges({ addTags: [] })).toBe(false);
		expect(indexerEditHasChanges({ enabled: false })).toBe(true);
		expect(indexerEditHasChanges({ proxyId: null })).toBe(true);
		expect(indexerEditHasChanges({ removeTags: [2] })).toBe(true);
		expect(indexerEditHasChanges({ queryLimit: 0 })).toBe(true);
		expect(indexerEditHasChanges({ preferMagnet: false })).toBe(true);
	});
});

describe('indexer bulk test and delete', () => {
	it('summarizes a passed or failed outcome', () => {
		expect(
			indexerTestOutcome({
				id: 1,
				result: {
					movieSearch: true,
					tvSearch: false,
					textSearch: false,
					imdbId: false,
					tmdbId: false,
					tvdbId: false,
					categories: [{ id: 2000, name: 'Movies' }]
				}
			})
		).toEqual({ ok: true, text: 'Connected. movie search; 1 category.' });
		expect(
			indexerTestOutcome({
				id: 2,
				problem: {
					type: 'https://unseenarr.invalid/problems/indexer_api_key_rejected',
					title: 'The indexer refused the API key',
					status: 502,
					code: 'indexer_api_key_rejected',
					detail: 'Check the key.'
				}
			})
		).toEqual({ ok: false, text: 'Check the key.' });
	});

	it('builds the delete body and names the deleted indexers', () => {
		expect(indexerBulkDeleteBody([2, 1])).toEqual({ ids: [2, 1] });
		expect(indexerBulkDeleteSummary([{ name: 'Alpha' }])).toBe('Deleted 1 indexer: Alpha.');
		expect(indexerBulkDeleteSummary([{ name: 'Alpha' }, { name: 'Beta' }])).toBe(
			'Deleted 2 indexers: Alpha, Beta.'
		);
	});
});
