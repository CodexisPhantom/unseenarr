import type { components } from './api/schema.js';
import { testSummary } from './indexers.js';

export type IndexerBulkPatch = components['schemas']['IndexerBulkPatch'];
export type IndexerDeleted = components['schemas']['IndexerDeleted'];
export type IndexerTestOutcome = components['schemas']['IndexerTestOutcome'];

export interface IndexerBulkEdit {
	enabled?: boolean;
	priority?: number;
	proxyId?: number | null;
	enableRss?: boolean;
	enableAutomaticSearch?: boolean;
	enableInteractiveSearch?: boolean;
	addTags?: number[];
	removeTags?: number[];
}

export function indexerEditHasChanges(edit: IndexerBulkEdit): boolean {
	return (
		edit.enabled !== undefined ||
		edit.priority !== undefined ||
		edit.proxyId !== undefined ||
		edit.enableRss !== undefined ||
		edit.enableAutomaticSearch !== undefined ||
		edit.enableInteractiveSearch !== undefined ||
		(edit.addTags?.length ?? 0) > 0 ||
		(edit.removeTags?.length ?? 0) > 0
	);
}

export function indexerBulkBody(
	ids: readonly number[],
	edit: IndexerBulkEdit
): { ids: number[] } & IndexerBulkPatch {
	const body: { ids: number[] } & IndexerBulkPatch = { ids: [...ids] };
	if (edit.enabled !== undefined) body.enabled = edit.enabled;
	if (edit.priority !== undefined) body.priority = edit.priority;
	if (edit.proxyId !== undefined) body.proxyId = edit.proxyId;
	if (edit.enableRss !== undefined) body.enableRss = edit.enableRss;
	if (edit.enableAutomaticSearch !== undefined) {
		body.enableAutomaticSearch = edit.enableAutomaticSearch;
	}
	if (edit.enableInteractiveSearch !== undefined) {
		body.enableInteractiveSearch = edit.enableInteractiveSearch;
	}
	if (edit.addTags && edit.addTags.length > 0) body.addTags = [...edit.addTags];
	if (edit.removeTags && edit.removeTags.length > 0) body.removeTags = [...edit.removeTags];
	return body;
}

export function indexerBulkDeleteBody(ids: readonly number[]): { ids: number[] } {
	return { ids: [...ids] };
}

/** The row message for one indexer in a bulk test. */
export function indexerTestOutcome(outcome: IndexerTestOutcome): { ok: boolean; text: string } {
	if (outcome.result) return { ok: true, text: testSummary(outcome.result) };
	return {
		ok: false,
		text: outcome.problem?.detail ?? outcome.problem?.title ?? 'The test failed.'
	};
}

export function indexerBulkDeleteSummary(deleted: readonly { name: string }[]): string {
	if (deleted.length === 0) return 'Deleted no indexers.';
	const names = deleted.map((indexer) => indexer.name).join(', ');
	return `Deleted ${deleted.length} ${deleted.length === 1 ? 'indexer' : 'indexers'}: ${names}.`;
}
