import { describe, expect, it } from 'vite-plus/test';
import {
	allResources,
	describeResources,
	moveItem,
	reportRows,
	totals,
	type Report
} from './prowlarr-import.js';

const none = { created: 0, matched: 0, skipped: 0 };

function report(overrides: Partial<Report> = {}): Report {
	return {
		indexers: none,
		notes: [],
		...overrides
	};
}

describe('reportRows', () => {
	it('keeps the indexer row when it did something', () => {
		const rows = reportRows(
			report({
				indexers: { created: 2, matched: 1, skipped: 0 }
			})
		);
		expect(rows).toEqual([
			{ group: 'indexers', label: 'Indexers', created: 2, matched: 1, skipped: 0 }
		]);
	});

	it('is empty when nothing was found', () => {
		expect(reportRows(report())).toEqual([]);
	});
});

describe('totals', () => {
	it('sums every row', () => {
		expect(
			totals(report({ indexers: { created: 2, matched: 3, skipped: 1 } }))
		).toEqual({ created: 2, matched: 3, skipped: 1 });
	});
});

describe('moveItem', () => {
	it('moves down and up', () => {
		expect(moveItem(['a', 'b', 'c'], 0, 2)).toEqual(['b', 'c', 'a']);
		expect(moveItem(['a', 'b', 'c'], 2, 0)).toEqual(['c', 'a', 'b']);
	});

	it('leaves the list alone when the move is not possible', () => {
		const items = ['a', 'b'];
		expect(moveItem(items, 1, 1)).toBe(items);
		expect(moveItem(items, -1, 0)).toBe(items);
		expect(moveItem(items, 0, 2)).toBe(items);
	});
});

describe('describeResources', () => {
	it('names all, none, or the chosen group', () => {
		expect(describeResources(allResources())).toBe('All resources');
		expect(describeResources([])).toBe('Nothing');
		expect(describeResources(['indexers'])).toBe('All resources');
		expect(describeResources(['other'])).toBe('Nothing');
	});
});
