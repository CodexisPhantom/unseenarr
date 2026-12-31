import { describe, expect, it } from 'vite-plus/test';
import {
	filterDefinitions,
	schemaLabel,
	sourceLabel,
	sourceTone,
	statusLabel,
	statusTone,
	syncSummary,
	usedByLabel,
	type DefinitionItem
} from './definitions.js';

const definition: DefinitionItem = {
	id: 'tracker',
	name: 'Tracker',
	description: 'A tracker',
	schemaVersion: 11,
	source: 'custom',
	status: 'active',
	replacedBy: null,
	contentHash: 'abc',
	sourceCommit: null,
	shadowsDownloaded: false,
	updatedAt: '2026-12-27T00:00:00.000Z',
	canRollback: true,
	indexers: [{ id: 2, name: 'Main tracker' }]
};

describe('definition labels', () => {
	it('names each source and gives custom the stronger badge', () => {
		expect(sourceLabel('custom')).toBe('Custom');
		expect(sourceLabel('downloaded')).toBe('Downloaded');
		expect(sourceLabel('imported')).toBe('Imported');
		expect(sourceTone('custom')).toBe('default');
		expect(sourceTone('downloaded')).toBe('secondary');
	});

	it('names the status and replacement', () => {
		expect(statusLabel({ status: 'active', replacedBy: null })).toBe('Active');
		expect(statusLabel({ status: 'removed', replacedBy: null })).toBe('Removed');
		expect(statusLabel({ status: 'replaced', replacedBy: 'new' })).toBe('Replaced by new');
		expect(statusTone('active')).toBe('outline');
		expect(statusTone('removed')).toBe('destructive');
	});

	it('names the schema and the indexers that use a definition', () => {
		expect(schemaLabel(12)).toBe('v12');
		expect(usedByLabel(definition)).toBe('Main tracker');
		expect(usedByLabel({ indexers: [] })).toBe('None');
	});

	it('summarises what an update changed', () => {
		expect(
			syncSummary({
				changed: true,
				added: 2,
				updated: 1,
				removed: 1,
				replaced: 1,
				unchanged: 10,
				errors: 1,
				commit: 'abc',
				lastSyncAt: null
			})
		).toBe('2 added, 1 updated, 1 removed, 1 replaced, 1 failed to parse');
		expect(
			syncSummary({
				changed: false,
				added: 0,
				updated: 0,
				removed: 0,
				replaced: 0,
				unchanged: 10,
				errors: 0,
				commit: 'abc',
				lastSyncAt: null
			})
		).toBe('No change.');
	});

	it('filters by id or name', () => {
		const other = { ...definition, id: 'other', name: 'Other tracker' };
		expect(filterDefinitions([definition, other], 'oth')).toEqual([other]);
		expect(filterDefinitions([definition, other], 'TRACKER')).toHaveLength(2);
		expect(filterDefinitions([definition, other], '  ')).toHaveLength(2);
	});
});
