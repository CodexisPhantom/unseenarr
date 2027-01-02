import type { components } from './api/schema.js';
import type { BadgeVariant } from './queue.js';

export type CrossSeedSettings = components['schemas']['CrossSeedSettings'];
export type CrossSeedSettingsPatch = components['schemas']['CrossSeedSettingsPatch'];
export type CrossSeedIndexer = components['schemas']['CrossSeedIndexer'];
export type CrossSeedItem = components['schemas']['CrossSeedItem'];
export type CrossSeedSource = components['schemas']['CrossSeedSource'];
export type CrossSeedScanRequest = components['schemas']['CrossSeedScanRequest'];
export type CrossSeedScanResult = components['schemas']['CrossSeedScanResult'];

const STATE_LABELS: Record<string, string> = {
	adding: 'Adding',
	seeding: 'Seeding',
	incomplete: 'Incomplete',
	rejected: 'Rejected',
	failed: 'Failed'
};

/** Human-readable label for a cross-seed state. */
export function crossSeedStateLabel(state: string): string {
	return STATE_LABELS[state] ?? state;
}

/** Visual badge variant for a cross-seed state. */
export function crossSeedStateBadgeVariant(state: string): BadgeVariant {
	switch (state) {
		case 'seeding':
			return 'default';
		case 'adding':
		case 'incomplete':
			return 'secondary';
		case 'rejected':
		case 'failed':
			return 'destructive';
		default:
			return 'outline';
	}
}

const MATCH_KIND_LABELS: Record<string, string> = {
	exact: 'Exact',
	renamed: 'Renamed',
	partial: 'Partial',
	'no match': 'No match'
};

/** Human-readable label for a file match kind, or a dash when none. */
export function crossSeedMatchKindLabel(kind: string | null | undefined): string {
	if (!kind) return '—';
	return MATCH_KIND_LABELS[kind] ?? kind;
}

/**
 * Reason text for one match. A rejected match without a stored reason says so
 * instead of hiding the row's state.
 */
export function crossSeedReason(item: Pick<CrossSeedItem, 'state' | 'reason'>): string {
	if (item.reason) return item.reason;
	return item.state === 'rejected' ? 'No reason recorded' : '—';
}

/** The movie or show title of the source, falling back to its release name. */
export function crossSeedItemTitle(item: CrossSeedItem): string {
	return item.showTitle ?? item.movieTitle ?? item.sourceReleaseTitle;
}

/** `showTitle` or `movieTitle` for a source download, falling back to its release name. */
export function crossSeedSourceTitle(
	source: Pick<CrossSeedSource, 'showTitle' | 'movieTitle' | 'releaseTitle'>
): string {
	return source.showTitle ?? source.movieTitle ?? source.releaseTitle;
}

export interface CrossSeedDraft {
	enabled: boolean;
	indexerIds: number[];
	categories: string;
	tag: string;
	scanIntervalHours: number | null;
}

export function crossSeedDraftOf(settings: CrossSeedSettings): CrossSeedDraft {
	return {
		enabled: settings.enabled,
		indexerIds: [...settings.indexerIds],
		categories: settings.categories.join(', '),
		tag: settings.tag,
		scanIntervalHours: settings.scanIntervalHours
	};
}

/** The category ids in the text, or undefined when an entry is not a whole number. */
export function parseCrossSeedCategories(text: string): number[] | undefined {
	const entries = text.split(/[\s,]+/).filter(Boolean);
	if (!entries.every((entry) => /^\d+$/.test(entry))) return undefined;
	const ids = entries.map(Number);
	if (ids.some((id) => !Number.isInteger(id) || id < 0 || id > 1_000_000)) return undefined;
	return [...new Set(ids)];
}

export function formatCrossSeedCategories(categories: readonly number[]): string {
	return categories.join(', ');
}

export const MAX_SCAN_INTERVAL_HOURS = 8760;

/** Client-side problems of the cross-seed settings draft, keyed by field. */
export function crossSeedFieldErrors(draft: CrossSeedDraft): Record<string, string> {
	const errors: Record<string, string> = {};
	if (parseCrossSeedCategories(draft.categories) === undefined) {
		errors.categories = 'Enter comma-separated whole-number category ids.';
	}
	const tag = draft.tag.trim();
	if (!tag) {
		errors.tag = 'Enter a tag.';
	} else if (tag.includes(',')) {
		errors.tag = 'The tag cannot contain commas.';
	} else if ([...tag].length > 64) {
		errors.tag = 'Use at most 64 characters.';
	}
	const hours = draft.scanIntervalHours;
	if (typeof hours !== 'number' || !Number.isFinite(hours)) {
		errors.scanIntervalHours = 'Enter a number.';
	} else if (!Number.isInteger(hours) || hours < 1 || hours > MAX_SCAN_INTERVAL_HOURS) {
		errors.scanIntervalHours = `Enter a whole number from 1 to ${MAX_SCAN_INTERVAL_HOURS}.`;
	}
	return errors;
}

function sameIds(left: readonly number[], right: readonly number[]): boolean {
	const a = [...left].sort((first, second) => first - second);
	const b = [...right].sort((first, second) => first - second);
	return a.length === b.length && a.every((value, index) => value === b[index]);
}

/** Only the changed fields, leaving out fields the environment sets. */
export function crossSeedSettingsChanges(
	draft: CrossSeedDraft,
	settings: CrossSeedSettings
): CrossSeedSettingsPatch {
	const body: CrossSeedSettingsPatch = {};
	if (draft.enabled !== settings.enabled && !settings.overridden.includes('enabled')) {
		body.enabled = draft.enabled;
	}
	if (!sameIds(draft.indexerIds, settings.indexerIds)) {
		body.indexerIds = [...draft.indexerIds].sort((first, second) => first - second);
	}
	const categories = parseCrossSeedCategories(draft.categories);
	if (
		categories !== undefined &&
		!sameIds(categories, settings.categories) &&
		!settings.overridden.includes('categories')
	) {
		body.categories = categories;
	}
	const tag = draft.tag.trim();
	if (tag !== settings.tag && !settings.overridden.includes('tag')) {
		body.tag = tag;
	}
	if (
		typeof draft.scanIntervalHours === 'number' &&
		draft.scanIntervalHours !== settings.scanIntervalHours &&
		!settings.overridden.includes('scanIntervalHours')
	) {
		body.scanIntervalHours = draft.scanIntervalHours;
	}
	return body;
}
