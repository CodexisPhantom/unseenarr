import type { components } from './api/schema.js';
import type { Permission } from './session.svelte.js';

export type BlocklistItem = components['schemas']['BlocklistItem'];

/** Both blocklist endpoints require `queue:manage`. */
export const BLOCKLIST_PERMISSION: Permission = 'queue:manage';

/** The blocklist section is only shown to users who may manage the queue. */
export function canManageBlocklist(permissions: readonly Permission[]): boolean {
	return permissions.includes(BLOCKLIST_PERMISSION);
}

/** The local day an entry was added, or a dash. */
export function blocklistDate(createdAt: string): string {
	if (!createdAt) return '-';
	if (createdAt.length <= 10) return createdAt;
	const date = new Date(createdAt);
	if (Number.isNaN(date.getTime())) return createdAt.slice(0, 10);
	return date.toLocaleDateString();
}

/** Newest first, then by id so equal timestamps keep a stable order. */
export function sortBlocklist(items: readonly BlocklistItem[]): BlocklistItem[] {
	return [...items].sort((a, b) => {
		if (a.createdAt !== b.createdAt) return a.createdAt < b.createdAt ? 1 : -1;
		return b.id - a.id;
	});
}

/** The stored reason, or a generic line when the server left it empty. */
export function blocklistReason(reason: string): string {
	return reason.trim() || 'The release failed.';
}

/** The movie or show a row belongs to. */
export function blocklistTitle(item: BlocklistItem): string {
	return item.movieTitle ?? item.showTitle ?? 'Unknown title';
}

/** The year of the movie or show a row belongs to, when it has one. */
export function blocklistYear(item: BlocklistItem): number | null {
	return item.movieYear ?? item.showYear ?? null;
}
