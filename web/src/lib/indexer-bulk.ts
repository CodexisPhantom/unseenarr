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
	enableCrossSeed?: boolean;
	queryLimit?: number;
	queryLimitPeriod?: 'hour' | 'day';
	grabLimit?: number;
	grabLimitPeriod?: 'hour' | 'day';
	requestTimeoutSeconds?: number;
	minimumSeeders?: number | null;
	seedRatio?: number | null;
	seedTimeMinutes?: number | null;
	seasonPackSeedTimeMinutes?: number | null;
	preferMagnet?: boolean;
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
		edit.enableCrossSeed !== undefined ||
		edit.queryLimit !== undefined ||
		edit.queryLimitPeriod !== undefined ||
		edit.grabLimit !== undefined ||
		edit.grabLimitPeriod !== undefined ||
		edit.requestTimeoutSeconds !== undefined ||
		edit.minimumSeeders !== undefined ||
		edit.seedRatio !== undefined ||
		edit.seedTimeMinutes !== undefined ||
		edit.seasonPackSeedTimeMinutes !== undefined ||
		edit.preferMagnet !== undefined ||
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
	if (edit.queryLimit !== undefined) body.queryLimit = edit.queryLimit;
	if (edit.queryLimitPeriod !== undefined) body.queryLimitPeriod = edit.queryLimitPeriod;
	if (edit.grabLimit !== undefined) body.grabLimit = edit.grabLimit;
	if (edit.grabLimitPeriod !== undefined) body.grabLimitPeriod = edit.grabLimitPeriod;
	if (edit.requestTimeoutSeconds !== undefined) {
		body.requestTimeoutSeconds = edit.requestTimeoutSeconds;
	}
	if (edit.minimumSeeders !== undefined) body.minimumSeeders = edit.minimumSeeders;
	if (edit.seedRatio !== undefined) body.seedRatio = edit.seedRatio;
	if (edit.seedTimeMinutes !== undefined) body.seedTimeMinutes = edit.seedTimeMinutes;
	if (edit.seasonPackSeedTimeMinutes !== undefined) {
		body.seasonPackSeedTimeMinutes = edit.seasonPackSeedTimeMinutes;
	}
	if (edit.preferMagnet !== undefined) body.preferMagnet = edit.preferMagnet;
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
