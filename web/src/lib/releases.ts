import type { components } from './api/schema.js';

export type Release = components['schemas']['Release'];
export type TvRelease = components['schemas']['TvRelease'];
export type ReleaseSource = components['schemas']['ReleaseSource'];
export type MovieReleases = components['schemas']['MovieReleases'];
export type TvReleases = components['schemas']['TvReleases'];
export type Problem = components['schemas']['Problem'];

/** The source fields the search dialogs read. */
export type ReleaseSourceLike = Pick<
	ReleaseSource,
	'id' | 'indexerName' | 'accepted' | 'rejections'
>;

/** The fields every scored release of a manual search carries. */
export interface ReleaseLike {
	id: string;
	title: string;
	indexerName: string;
	sources?: readonly ReleaseSourceLike[];
	qualityId: number;
	qualityName: string;
	size?: number | null;
	seeders?: number | null;
	ageHours?: number | null;
	accepted: boolean;
	rejections: readonly { code: string; reason: string }[];
	score: { customFormatScore: number };
}

export type SortKey = 'title' | 'indexer' | 'quality' | 'size' | 'seeders' | 'age' | 'score';
export type SortDirection = 'asc' | 'desc';

/** The value of a release in a column. `null` means the indexer did not report it. */
const value: Record<SortKey, (release: ReleaseLike) => string | number | null> = {
	title: (r) => r.title.toLowerCase(),
	indexer: (r) => r.indexerName.toLowerCase(),
	quality: (r) => r.qualityId,
	size: (r) => r.size ?? null,
	seeders: (r) => r.seeders ?? null,
	age: (r) => r.ageHours ?? null,
	score: (r) => r.score.customFormatScore
};

/**
 * The releases in the order of `key`. Without a key the order stays as the
 * server ranked it. A missing value sorts last in both directions. Never
 * changes `releases`.
 */
export function sortReleases<T extends ReleaseLike>(
	releases: readonly T[],
	key: SortKey | null,
	direction: SortDirection
): T[] {
	if (key === null) return [...releases];
	const sign = direction === 'asc' ? 1 : -1;
	const read = value[key];
	return releases
		.map((release, index) => ({ release, index, sortValue: read(release) }))
		.sort((a, b) => {
			if (a.sortValue === null || b.sortValue === null) {
				if (a.sortValue === b.sortValue) return a.index - b.index;
				return a.sortValue === null ? 1 : -1;
			}
			const order = a.sortValue < b.sortValue ? -1 : a.sortValue > b.sortValue ? 1 : 0;
			return sign * order || a.index - b.index;
		})
		.map((entry) => entry.release);
}

/** The qualities that occur in `releases`, best first. */
export function qualityChoices(releases: readonly ReleaseLike[]): { id: number; name: string }[] {
	const found = new Map<number, string>();
	for (const release of releases) found.set(release.qualityId, release.qualityName);
	return [...found].map(([id, name]) => ({ id, name })).sort((a, b) => b.id - a.id);
}

/** The releases of one quality, or all of them for `null`. */
export function filterByQuality<T extends ReleaseLike>(
	releases: readonly T[],
	qualityId: number | null
): T[] {
	return qualityId === null
		? [...releases]
		: releases.filter((release) => release.qualityId === qualityId);
}

/** The reasons a release is rejected, one per line. */
export function rejectionText(release: Pick<ReleaseLike, 'rejections'>): string {
	return release.rejections.map((rejection) => rejection.reason).join('\n');
}

/** The other indexer sources of a grouped release, in server order. */
export function otherSources(
	release: Pick<ReleaseLike, 'id' | 'sources'>
): ReleaseSourceLike[] {
	return (release.sources ?? []).filter((source) => source.id !== release.id);
}

/** The local time an indexer limit opens again, when the error carries one. */
export function availableAgainText(availableAgain: string | null | undefined): string {
	if (!availableAgain) return '';
	const date = new Date(availableAgain);
	return Number.isNaN(date.getTime()) ? '' : date.toLocaleString();
}

/** `45 min`, `5 h`, `12 d` or `3 y`, or a dash. */
export function formatAge(hours: number | null | undefined): string {
	if (hours === null || hours === undefined || !Number.isFinite(hours) || hours < 0) return '—';
	if (hours < 1) return `${Math.round(hours * 60)} min`;
	if (hours < 48) return `${Math.floor(hours)} h`;
	const days = hours / 24;
	if (days < 730) return `${Math.floor(days)} d`;
	return `${Math.floor(days / 365)} y`;
}

/** `+500`, `-100` or `0`. */
export function formatScore(score: number): string {
	return score > 0 ? `+${score}` : String(score);
}

/**
 * Whether the Grab button stays disabled: a grabbed release has spent its
 * cache id, any pending grab blocks a second one, and the server refuses a
 * release the profile rejected (422), so the button never invites that error.
 */
export function isGrabDisabled(
	release: Pick<ReleaseLike, 'accepted'>,
	grabbed: boolean,
	grabPending: boolean
): boolean {
	return grabbed || grabPending || !release.accepted;
}

/** The Grab button text for its current state. */
export function grabLabel(grabbed: boolean, pending: boolean): string {
	if (grabbed) return 'Grabbed';
	if (pending) return 'Grabbing…';
	return 'Grab';
}

/**
 * The inline message for a failed grab. A field error reads cleaner than the
 * 422 detail (`id the quality profile rejected this release`), then detail,
 * then title. Without a problem the status still says what to do next.
 */
export function grabProblemMessage(problem: Problem | undefined, status: number): string {
	const field = problem?.errors?.find((entry) => entry.message.trim() !== '');
	if (field) {
		const message = field.message.trim();
		const sentence = message.charAt(0).toUpperCase() + message.slice(1);
		return /[.!?]$/.test(sentence) ? sentence : `${sentence}.`;
	}
	const detail = problem?.detail?.trim();
	if (detail) return detail;
	const title = problem?.title?.trim();
	if (title) return title;
	switch (status) {
		case 403:
			return 'You do not have permission to grab releases.';
		case 404:
			return 'This release is no longer available. Search again.';
		case 409:
			return 'A download is already active for this profile, or no download client serves this release.';
		case 422:
			return 'The quality profile rejected this release.';
		case 502:
			return 'The download client did not accept this release.';
		default:
			return 'The release could not be grabbed.';
	}
}
