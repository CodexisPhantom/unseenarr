import type { components } from './api/schema.js';
import {
	applyError,
	applyProblem,
	problemFromError,
	type AppliedProblem,
	type Problem
} from './problem-errors.js';

export type MediaRequest = components['schemas']['MediaRequest'];
export type RequestLookupItem = components['schemas']['RequestLookupItem'];
export type RequestOptions = components['schemas']['RequestOptions'];
export type RequestRootFolder = components['schemas']['RequestRootFolder'];
export type RequestQualityProfile = components['schemas']['RequestQualityProfile'];
export type NewMediaRequest = components['schemas']['NewMediaRequest'];

export type RequestBadgeVariant = 'default' | 'secondary' | 'destructive' | 'outline';

export interface RequestTarget {
	targetKind?: string;
	tmdbId?: number | null;
	tvdbId?: number | null;
	libraryId?: number | null;
}

const STATE_LABELS: Record<string, string> = {
	pending: 'Pending',
	approved: 'Approved',
	denied: 'Denied',
	cancelled: 'Cancelled',
	expired: 'Expired',
	fulfilled: 'Fulfilled',
	failed: 'Failed'
};

export function requestStateLabel(state: string): string {
	return STATE_LABELS[state] ?? state;
}

export function requestStateBadgeVariant(state: string): RequestBadgeVariant {
	switch (state) {
		case 'pending':
			return 'default';
		case 'denied':
		case 'failed':
			return 'destructive';
		case 'fulfilled':
			return 'secondary';
		default:
			return 'outline';
	}
}

export function requestKindLabel(kind: string): string {
	if (kind === 'movie') return 'Movie';
	if (kind === 'show') return 'TV show';
	return kind;
}

export function requestLookupYear(
	item: Pick<RequestLookupItem, 'year' | 'releaseDate' | 'firstAirDate'>
): number | null {
	if (item.year != null) return item.year;
	const date = item.releaseDate ?? item.firstAirDate;
	const year = Number(date?.slice(0, 4));
	return Number.isInteger(year) && year > 0 ? year : null;
}

export function formatRequestDate(value: string | null | undefined): string {
	return value ? value.slice(0, 10) : '';
}

/** The denial or failure reason a requester reads, labelled by the state it explains. */
export function requestReason(
	request: Pick<MediaRequest, 'denyReason' | 'failureReason'>
): { label: 'Denied' | 'Failed'; text: string } | null {
	const denied = request.denyReason?.trim();
	if (denied) return { label: 'Denied', text: denied };
	const failed = request.failureReason?.trim();
	if (failed) return { label: 'Failed', text: failed };
	return null;
}

function isOpenState(state: string): boolean {
	return state === 'pending' || state === 'approved' || state === 'failed';
}

/** The caller's open request for the same title and library, when it is in `requests`. */
export function matchingOpenRequest(
	requests: readonly MediaRequest[],
	target: RequestTarget
): MediaRequest | undefined {
	if (!target.targetKind) return undefined;
	if (target.libraryId == null) return undefined;
	return requests.find((request) => {
		if (!isOpenState(request.state)) return false;
		if (request.targetKind !== target.targetKind) return false;
		if (request.libraryId !== target.libraryId) return false;
		if (target.tmdbId != null && request.tmdbId === target.tmdbId) return true;
		if (target.tvdbId != null && request.tvdbId === target.tvdbId) return true;
		return false;
	});
}

const CONFLICT_CODES = new Set(['request_limit_reached', 'request_already_open', 'already_in_library']);

/** A conflict from `POST /requests`, naming the open request's state when it is the caller's. */
export function requestConflictMessage(
	problem: Problem,
	existing: readonly MediaRequest[] = [],
	target: RequestTarget = {}
): string {
	switch (problem.code) {
		case 'request_limit_reached':
			return 'This library has reached your open request limit. Cancel a pending request or wait for a decision.';
		case 'request_already_open': {
			const match = matchingOpenRequest(existing, target);
			return match
				? `A request for this title is already open in this library (${requestStateLabel(match.state)}).`
				: 'A request for this title is already open in this library. Check My requests for its state.';
		}
		case 'already_in_library':
			return 'This title is already in the library.';
		default:
			return problem.detail?.trim() || problem.title.trim() || 'The request could not be created.';
	}
}

/** Maps a creation failure to field errors and one visible form line. */
export function requestCreateFailure(
	error: unknown,
	existing: readonly MediaRequest[] = [],
	target: RequestTarget = {}
): AppliedProblem {
	const problem = problemFromError(error);
	if (!problem) return applyError(error);
	const applied = applyProblem(
		problem,
		{ fields: ['rootFolderId', 'qualityProfileId', 'message', 'tmdbId', 'tvdbId'] },
		'The request could not be created.'
	);
	if (CONFLICT_CODES.has(problem.code)) {
		return { ...applied, formError: requestConflictMessage(problem, existing, target) };
	}
	return applied;
}

export function rootFoldersForKind(options: RequestOptions, kind: string): RequestRootFolder[] {
	return options.rootFolders.filter((folder) => folder.mediaKind === kind);
}

export function profilesForKind(options: RequestOptions, kind: string): RequestQualityProfile[] {
	return options.qualityProfiles.filter((profile) => profile.mediaKind === kind);
}

/** The body of `POST /requests`, omitting absent optional choices. */
export function newRequestPayload(
	result: RequestLookupItem,
	rootFolderId: number,
	qualityProfileId: number | null,
	message: string
): NewMediaRequest {
	const payload: NewMediaRequest = {
		targetKind: result.targetKind,
		tmdbId: result.tmdbId,
		rootFolderId
	};
	if (result.targetKind === 'show' && result.tvdbId != null) payload.tvdbId = result.tvdbId;
	if (qualityProfileId !== null) payload.qualityProfileId = qualityProfileId;
	const trimmed = message.trim();
	if (trimmed) payload.message = trimmed;
	return payload;
}
