import type { components } from './api/schema.js';
import { formatTimestamp } from './logs.js';
import type { Permission } from './session.svelte.js';

export type HistoryItem = components['schemas']['HistoryItem'];
export type HistoryPage = components['schemas']['HistoryPage'];

/** The history endpoint requires `queue:read`, like the queue. */
export const HISTORY_PERMISSION: Permission = 'queue:read';

/** The history section is only shown to users who may read the queue. */
export function canReadHistory(permissions: readonly Permission[]): boolean {
	return permissions.includes(HISTORY_PERMISSION);
}

const EVENT_LABELS: Record<string, string> = {
	grabbed: 'Grabbed',
	imported: 'Imported',
	failed: 'Failed',
	blocklisted: 'Blocklisted',
	deleted: 'Deleted'
};

/** Human-readable label for a history event. */
export function eventLabel(event: string): string {
	if (EVENT_LABELS[event]) return EVENT_LABELS[event];
	const text = event.replace(/[._]/g, ' ');
	return text.charAt(0).toUpperCase() + text.slice(1);
}

export type BadgeVariant = 'default' | 'secondary' | 'destructive' | 'outline';

/** Visual badge variant for a history event. */
export function eventBadgeVariant(event: string): BadgeVariant {
	switch (event) {
		case 'failed':
		case 'blocklisted':
			return 'destructive';
		case 'imported':
			return 'default';
		case 'grabbed':
			return 'secondary';
		default:
			return 'outline';
	}
}

function dataText(data: HistoryItem['data'], key: string): string | null {
	if (data === null || typeof data !== 'object') return null;
	// The schema types the free-form payload as an empty record (as on the
	// audit log); the writers always store string fields in it.
	const value = (data as Record<string, unknown>)[key];
	return typeof value === 'string' && value.trim() ? value : null;
}

/** The movie or show a row belongs to, from the joined fields or the payload. */
export function historyTitle(item: HistoryItem): string {
	return (
		item.movieTitle ??
		item.showTitle ??
		dataText(item.data, 'movieTitle') ??
		dataText(item.data, 'showTitle') ??
		'Unknown title'
	);
}

/** The release a row is about, when the payload recorded one. */
export function historyRelease(item: HistoryItem): string | null {
	return dataText(item.data, 'releaseTitle');
}

/**
 * The line under the release: why a download failed or was blocklisted, and
 * where an imported file landed. Null when the payload holds neither.
 */
export function historyDetail(item: HistoryItem): string | null {
	return (
		dataText(item.data, 'message') ??
		dataText(item.data, 'error') ??
		dataText(item.data, 'reason') ??
		dataText(item.data, 'relativePath')
	);
}

/** A stored timestamp in local time, or a dash. */
export function historyDate(createdAt: string): string {
	if (!createdAt) return '-';
	if (createdAt.length <= 10) return createdAt;
	return formatTimestamp(createdAt);
}
