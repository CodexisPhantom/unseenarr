import type { components } from './api/schema.js';

export type ImportExclusion = components['schemas']['ImportExclusion'];

/** How the kind of an exclusion is named in the UI. */
export function kindLabel(kind: string): string {
	if (kind === 'movie') return 'Movie';
	if (kind === 'show') return 'TV show';
	return kind;
}

/** The provider ids of an exclusion as one line, for example `TMDB 603, TVDB 280619`. */
export function providerIds(item: Pick<ImportExclusion, 'tmdbId' | 'tvdbId'>): string {
	const parts: string[] = [];
	if (item.tmdbId != null) parts.push(`TMDB ${item.tmdbId}`);
	if (item.tvdbId != null) parts.push(`TVDB ${item.tvdbId}`);
	return parts.length > 0 ? parts.join(', ') : '—';
}
