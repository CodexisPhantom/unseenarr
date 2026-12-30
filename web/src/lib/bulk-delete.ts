import type { components } from './api/schema.js';

export type BulkDeleteResult = components['schemas']['BulkDeleteResult'];
export type BulkDeleteKind = 'movie' | 'show';

function nounFor(kind: BulkDeleteKind): string {
	return kind === 'movie' ? 'movie' : 'show';
}

function countLabel(kind: BulkDeleteKind, count: number): string {
	const noun = nounFor(kind);
	return `${count} ${count === 1 ? noun : `${noun}s`}`;
}

function folderAndFiles(kind: BulkDeleteKind, count: number): { folders: string; files: string } {
	const noun = nounFor(kind);
	return count === 1
		? { folders: `${noun} folder`, files: 'its files' }
		: { folders: `${noun} folders`, files: 'their files' };
}

/** Request body for `POST /movies/bulk-delete` and `POST /shows/bulk-delete`. */
export function bulkDeleteBody(
	ids: readonly number[],
	deleteFiles: boolean,
	addImportExclusion: boolean
): { ids: number[]; deleteFiles: boolean; addImportExclusion: boolean } {
	return { ids: [...ids], deleteFiles, addImportExclusion };
}

/** Dialog heading naming the number of selected titles. */
export function bulkDeleteHeading(kind: BulkDeleteKind, count: number): string {
	return `Delete ${countLabel(kind, count)}?`;
}

/** Confirmation text with the number of titles and whether files are deleted. */
export function bulkDeleteDescription(
	kind: BulkDeleteKind,
	count: number,
	deleteFiles: boolean
): string {
	const pronoun = count === 1 ? 'it' : 'them';
	const { folders, files } = folderAndFiles(kind, count);
	const disk = deleteFiles
		? `The ${folders} and ${files} will also be deleted from disk.`
		: `The ${folders} and ${files} stay on disk.`;
	return `Unseenarr forgets ${countLabel(kind, count)}. Removing ${pronoun} from Unseenarr cannot be undone. ${disk}`;
}

/** Checkbox label for the delete files option of a bulk delete. */
export function bulkDeleteCheckboxLabel(kind: BulkDeleteKind, count: number): string {
	const { folders, files } = folderAndFiles(kind, count);
	return `Also delete the ${folders} and ${files} from disk`;
}

/** One line for the page status after a bulk delete, naming deleted and refused titles. */
export function bulkDeleteSummary(kind: BulkDeleteKind, result: BulkDeleteResult): string {
	const parts: string[] = [];
	if (result.deleted.length > 0) {
		const names = result.deleted.map((item) => item.title).join(', ');
		parts.push(`Deleted ${countLabel(kind, result.deleted.length)}: ${names}.`);
	} else {
		parts.push(`Deleted no ${nounFor(kind)}s.`);
	}
	if (result.refused.length > 0) {
		const details = result.refused.map((item) => `${item.title}: ${item.message}`).join(' ');
		parts.push(`Not deleted ${countLabel(kind, result.refused.length)}. ${details}`);
	}
	return parts.join(' ');
}
