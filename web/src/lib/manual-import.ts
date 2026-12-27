import type { components } from './api/schema.js';

export type ManualScanFile = components['schemas']['ManualScanFile'];
export type ManualImportRequest = components['schemas']['ManualImportRequest'];
export type ManualImportResult = components['schemas']['ManualImportResult'];

export type ManualKind = 'movie' | 'show';

export interface ManualRow {
	file: ManualScanFile;
	targetId: number | null;
	episodeIds: number[];
}

/** A row can be imported once it has a target, and episodes for a show. */
export function manualRowReady(kind: ManualKind, row: ManualRow): boolean {
	if (row.targetId === null) return false;
	return kind === 'movie' || row.episodeIds.length > 0;
}

/** Every scanned file needs a target before the import starts. */
export function manualRowsReady(kind: ManualKind, rows: readonly ManualRow[]): boolean {
	return rows.length > 0 && rows.every((row) => manualRowReady(kind, row));
}

/** The request body for the files that are ready to import. */
export function manualImportPayload(
	path: string,
	kind: ManualKind,
	rows: readonly ManualRow[]
): ManualImportRequest {
	return {
		path,
		files: rows.filter((row) => manualRowReady(kind, row)).map((row) =>
			kind === 'movie'
				? {
						path: row.file.path,
						targetKind: 'movie' as const,
						movieId: row.targetId as number
					}
				: {
						path: row.file.path,
						targetKind: 'show' as const,
						showId: row.targetId as number,
						episodeIds: row.episodeIds
					}
		)
	};
}

/** Titles matching a search by title, original title or year. */
export function filterTargets<
	T extends { title: string; originalTitle?: string | null; year: number }
>(items: readonly T[], query: string): T[] {
	const text = query.trim().toLowerCase();
	if (!text) return [...items];
	return items.filter((item) =>
		`${item.title} ${item.originalTitle ?? ''} ${item.year}`.toLowerCase().includes(text)
	);
}
