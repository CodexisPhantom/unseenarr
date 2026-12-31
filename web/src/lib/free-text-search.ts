import type { components } from './api/schema.js';
import { withBase } from './base-path.js';

export type FreeTextRelease = components['schemas']['FreeTextRelease'];
export type IndexerStreamEvent = components['schemas']['IndexerStreamEvent'];
export type SearchDoneEvent = components['schemas']['SearchDoneEvent'];
export type LibraryMatch = components['schemas']['LibraryMatch'];
export type FreeTextSearchOptions = components['schemas']['FreeTextSearchOptions'];
export type FreeTextSearchParams = {
	query: string;
	categoryId: number | null;
	indexerId: number | null;
};

export type FreeTextSortKey = 'title' | 'indexer' | 'size' | 'age' | 'seeders';
export type SortDirection = 'asc' | 'desc';

export interface FreeTextFilters {
	indexerId: number | null;
	minSeeders: number | null;
	maxAgeDays: number | null;
	maxSizeGb: number | null;
}

export const EMPTY_FILTERS: FreeTextFilters = {
	indexerId: null,
	minSeeders: null,
	maxAgeDays: null,
	maxSizeGb: null
};

/** The server-sent event stream URL for a free-text search. */
export function searchStreamUrl(params: FreeTextSearchParams): string {
	const search = new URLSearchParams();
	search.set('query', params.query.trim());
	if (params.categoryId !== null) search.set('categories', String(params.categoryId));
	if (params.indexerId !== null) search.set('indexerIds', String(params.indexerId));
	return withBase(`/api/v1/releases/search?${search.toString()}`);
}

function parseJsonObject(raw: string): Record<string, unknown> | null {
	try {
		const value: unknown = JSON.parse(raw);
		return value !== null && typeof value === 'object' ? (value as Record<string, unknown>) : null;
	} catch {
		return null;
	}
}

/** Parses one `indexer` SSE event; null when the payload does not fit. */
export function parseIndexerEvent(raw: string): IndexerStreamEvent | null {
	const value = parseJsonObject(raw);
	if (
		!value ||
		typeof value.indexerId !== 'number' ||
		typeof value.indexerName !== 'string' ||
		!Array.isArray(value.releases)
	) {
		return null;
	}
	// SAFETY: the checks above require the fields the schema declares.
	return value as unknown as IndexerStreamEvent;
}

/** Parses the `done` SSE event; null when the payload does not fit. */
export function parseDoneEvent(raw: string): SearchDoneEvent | null {
	const value = parseJsonObject(raw);
	if (!value || typeof value.indexers !== 'number') return null;
	// SAFETY: the checks above require the fields the schema declares.
	return value as unknown as SearchDoneEvent;
}

/** Parses a non-negative number input; null for blank or invalid text. */
export function optionalNumber(raw: string | number | null | undefined): number | null {
	if (typeof raw === 'number') return Number.isFinite(raw) && raw >= 0 ? raw : null;
	if (typeof raw !== 'string') return null;
	const trimmed = raw.trim();
	if (trimmed === '') return null;
	const value = Number(trimmed);
	return Number.isFinite(value) && value >= 0 ? value : null;
}

function matchesFilters(release: FreeTextRelease, filters: FreeTextFilters): boolean {
	if (filters.indexerId !== null && release.indexerId !== filters.indexerId) return false;
	if (filters.minSeeders !== null) {
		if (release.seeders == null || release.seeders < filters.minSeeders) return false;
	}
	if (filters.maxAgeDays !== null) {
		if (release.ageHours == null || release.ageHours > filters.maxAgeDays * 24) return false;
	}
	if (filters.maxSizeGb !== null) {
		if (release.size == null || release.size > filters.maxSizeGb * 1024 ** 3) return false;
	}
	return true;
}

/** The releases passing every active filter, in their current order. */
export function filterReleases(
	releases: readonly FreeTextRelease[],
	filters: FreeTextFilters
): FreeTextRelease[] {
	return releases.filter((release) => matchesFilters(release, filters));
}

const sortValue = {
	title: (release: FreeTextRelease) => release.title.toLowerCase(),
	indexer: (release: FreeTextRelease) => release.indexerName.toLowerCase(),
	size: (release: FreeTextRelease) => release.size ?? null,
	age: (release: FreeTextRelease) => release.ageHours ?? null,
	seeders: (release: FreeTextRelease) => release.seeders ?? null
};

/** The releases sorted by one column; missing values sort last in both directions. */
export function sortReleases(
	releases: readonly FreeTextRelease[],
	key: FreeTextSortKey | null,
	direction: SortDirection
): FreeTextRelease[] {
	if (key === null) return [...releases];
	const sign = direction === 'asc' ? 1 : -1;
	const read = sortValue[key];
	return releases
		.map((release, index) => ({ release, index, value: read(release) }))
		.sort((a, b) => {
			if (a.value === null || b.value === null) {
				if (a.value === b.value) return a.index - b.index;
				return a.value === null ? 1 : -1;
			}
			const order = a.value < b.value ? -1 : a.value > b.value ? 1 : 0;
			return sign * order || a.index - b.index;
		})
		.map((entry) => entry.release);
}

/** The label of a library match button. */
export function matchLabel(match: LibraryMatch): string {
	return `${match.kind === 'movie' ? 'Movie' : 'Show'}: ${match.title} (${match.year})`;
}

/** Indexer ids present in the results, for the indexer filter. */
export function resultIndexers(
	releases: readonly FreeTextRelease[]
): { id: number; name: string }[] {
	const found = new Map<number, string>();
	for (const release of releases) found.set(release.indexerId, release.indexerName);
	return [...found]
		.map(([id, name]) => ({ id, name }))
		.sort((a, b) => a.name.localeCompare(b.name) || a.id - b.id);
}
