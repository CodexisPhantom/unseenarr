import type { components } from './api/schema.js';

export type TaskStatus = components['schemas']['TaskStatus'];
export type TaskBadgeVariant = 'destructive' | 'default' | 'secondary' | 'outline';

/** Formats a task interval in seconds as a human-readable "Every ..." label. */
export function taskIntervalLabel(seconds: number): string {
	if (!Number.isFinite(seconds) || seconds <= 0) return '—';
	const value = Math.round(seconds);
	const units: Array<[number, string]> = [
		[86_400, 'day'],
		[3_600, 'hour'],
		[60, 'minute']
	];
	for (const [size, unit] of units) {
		if (value % size === 0) {
			const count = value / size;
			return `Every ${count === 1 ? unit : `${count} ${unit}s`}`;
		}
	}
	return `Every ${value === 1 ? 'second' : `${value} seconds`}`;
}

/** Formats the last-run timestamp, or "Never" when the task has not run. */
export function taskLastRunLabel(lastRunAt: string | null | undefined): string {
	if (!lastRunAt) return 'Never';
	const parsed = new Date(lastRunAt);
	if (Number.isNaN(parsed.getTime())) return lastRunAt;
	return parsed.toLocaleString();
}

/** Human-readable label for a task status (`null` before the first run). */
export function taskStatusLabel(status: string | null | undefined): string {
	switch (status) {
		case 'running':
			return 'Running';
		case 'ok':
			return 'OK';
		case 'failed':
			return 'Failed';
		case 'skipped':
			return 'Skipped';
		case null:
		case undefined:
		case '':
			return 'Never run';
		default:
			return status;
	}
}

/** Maps a task status to a shadcn-svelte badge variant. */
export function taskStatusBadgeVariant(status: string | null | undefined): TaskBadgeVariant {
	switch (status) {
		case 'running':
			return 'secondary';
		case 'ok':
			return 'default';
		case 'failed':
			return 'destructive';
		case 'skipped':
			return 'outline';
		default:
			return 'outline';
	}
}

/** Replaces one task in a cached list with the version returned by the API. */
export function patchTaskStatus(tasks: TaskStatus[], updated: TaskStatus): TaskStatus[] {
	return tasks.map((task) => (task.name === updated.name ? updated : task));
}
