import type { components } from './api/schema.js';
import type { DownloadProgressEvent } from './events.svelte.js';
import type { Movie } from './library.js';
import type { Show } from './shows.js';
import type { Permission } from './session.svelte.js';
import { formatBytes } from './root-folders.js';

export type QueueItem = components['schemas']['QueueItem'];

const STATE_LABELS: Record<string, string> = {
	queued: 'Queued',
	downloading: 'Downloading',
	paused: 'Paused',
	completed: 'Completed',
	importing: 'Importing',
	importFailed: 'Import failed'
};

export type BadgeVariant = 'default' | 'secondary' | 'destructive' | 'outline';

/** Human-readable label for a queue download state. */
export function stateLabel(state: string): string {
	return STATE_LABELS[state] ?? state;
}

/** Visual badge variant for a queue download state. */
export function stateBadgeVariant(state: string): BadgeVariant {
	switch (state) {
		case 'downloading':
		case 'importing':
			return 'default';
		case 'completed':
			return 'secondary';
		case 'importFailed':
			return 'destructive';
		default:
			return 'outline';
	}
}

/** Clamps a `0..1` progress fraction to an integer percentage `0..100`. */
export function progressPercent(progress: number): number {
	if (!Number.isFinite(progress)) return 0;
	return Math.round(Math.min(1, Math.max(0, progress)) * 100);
}

/** Formats bytes per second as e.g. `12.5 MB/s`, or a dash when idle. */
export function formatSpeed(bytesPerSecond: number | null | undefined): string {
	if (
		bytesPerSecond === null ||
		bytesPerSecond === undefined ||
		!Number.isFinite(bytesPerSecond) ||
		bytesPerSecond <= 0
	) {
		return '—';
	}
	return `${formatBytes(bytesPerSecond)}/s`;
}

/** Formats remaining seconds as e.g. `1h 12m`, `4m 20s`, or `35s`. */
export function formatEta(seconds: number | null | undefined): string {
	if (
		seconds === null ||
		seconds === undefined ||
		!Number.isFinite(seconds) ||
		seconds < 0
	) {
		return '—';
	}
	const total = Math.round(seconds);
	if (total < 60) return `${total}s`;
	const minutes = Math.floor(total / 60);
	const remSeconds = total % 60;
	if (minutes < 60) {
		return remSeconds > 0 ? `${minutes}m ${remSeconds}s` : `${minutes}m`;
	}
	const hours = Math.floor(minutes / 60);
	const remMinutes = minutes % 60;
	return remMinutes > 0 ? `${hours}h ${remMinutes}m` : `${hours}h`;
}

/**
 * Applies an incoming `download.progress` SSE payload to a cached queue list
 * without mutating the input array.
 */
export function patchQueueProgress(
	items: readonly QueueItem[],
	event: DownloadProgressEvent
): QueueItem[] {
	let changed = false;
	const next = items.map((item) => {
		if (item.id !== event.id) return item;
		changed = true;
		return {
			...item,
			progress: event.progress,
			speed: event.speed ?? item.speed,
			eta: event.eta !== undefined ? event.eta : item.eta,
			state: event.state ?? item.state
		};
	});
	return changed ? next : [...items];
}

const FAILURE_REASON_LABELS: Record<string, string> = {
	pathMissing: 'The download’s source path is missing',
	diskFull: 'Not enough free space to import the download',
	collision: 'Another file already exists at the target path',
	noVideo: 'The download holds no movie video file',
	noMatch: 'No file in the download matched an episode or movie',
	other: 'The import failed'
};

/** Readable text for a stored import failure reason code, or null when none. */
export function failureReasonLabel(reason: string | null | undefined): string | null {
	if (!reason) return null;
	return FAILURE_REASON_LABELS[reason] ?? FAILURE_REASON_LABELS.other;
}

/**
 * True when the download can be matched to a different movie: a failed
 * movie import. Show downloads have no movie to match to (the match
 * endpoint only points movie downloads elsewhere), so they only get Retry.
 */
export function canMatchToMovie(item: QueueItem): boolean {
	return item.state === 'importFailed' && item.movieId !== null;
}

/**
 * True when the download can be matched to a show: a failed TV import whose
 * files can be mapped to episodes by hand.
 */
export function canMatchToShow(item: QueueItem): boolean {
	return item.state === 'importFailed' && item.showId !== null;
}

/** The match action needs queue management and library access for its picker. */
export function canShowMatchAction(permissions: readonly Permission[]): boolean {
	return permissions.includes('queue:manage') && permissions.includes('library:read');
}

/** Shows matching the search text, in library order. */
export function matchableShows(shows: readonly Show[], query: string): Show[] {
	const text = query.trim().toLowerCase();
	if (!text) return [...shows];
	return shows.filter((show) =>
		`${show.title} ${show.originalTitle ?? ''} ${show.year}`.toLowerCase().includes(text)
	);
}

/** `Title (Year)` for a show picker or episode mapping row. */
export function showOptionLabel(show: Pick<Show, 'title' | 'year'>): string {
	return `${show.title} (${show.year})`;
}

/** True when every file has at least one episode chosen. */
export function hasEpisodeMapping(
	files: readonly { path: string }[],
	selections: Readonly<Record<string, readonly number[] | undefined>>
): boolean {
	return (
		files.length > 0 && files.every((file) => (selections[file.path]?.length ?? 0) > 0)
	);
}

/**
 * Movies a failed download can be matched to: the ones matching the search
 * text, without the movie it already points at (matching to the same movie
 * is what Retry does). Order is kept; the library arrives by sort title.
 */
export function matchableMovies(
	movies: readonly Movie[],
	query: string,
	currentMovieId: number | null
): Movie[] {
	const text = query.trim().toLowerCase();
	return movies.filter((movie) => {
		if (movie.id === currentMovieId) return false;
		if (!text) return true;
		return `${movie.title} ${movie.originalTitle ?? ''} ${movie.year}`
			.toLowerCase()
			.includes(text);
	});
}

/** `Title (Year)` for a movie picker row. */
export function movieOptionLabel(movie: Movie): string {
	return `${movie.title} (${movie.year})`;
}

/** Active downloads belonging to a single movie. */
export function downloadsForMovie(items: readonly QueueItem[], movieId: number): QueueItem[] {
	return items.filter((item) => item.movieId === movieId);
}

/** Short label for the movie detail page download badge. */
export function downloadBadgeLabel(item: QueueItem): string {
	const label = stateLabel(item.state);
	if (item.state === 'downloading' || item.state === 'paused') {
		return `${label} · ${progressPercent(item.progress)}%`;
	}
	return label;
}
