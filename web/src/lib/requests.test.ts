import { describe, expect, it } from 'vite-plus/test';
import type { Problem } from './problem-errors.js';
import {
	formatRequestDate,
	matchingOpenRequest,
	newRequestPayload,
	profilesForKind,
	requestConflictMessage,
	requestCreateFailure,
	requestKindLabel,
	requestLookupYear,
	requestReason,
	requestStateBadgeVariant,
	requestStateLabel,
	rootFoldersForKind,
	type MediaRequest,
	type RequestLookupItem,
	type RequestOptions
} from './requests.js';

function problem(code: string, detail = 'Conflict'): Problem {
	return {
		type: `https://unseenarr.invalid/problems/${code}`,
		title: 'Conflict',
		status: 409,
		code,
		detail
	};
}

function request(overrides: Partial<MediaRequest> = {}): MediaRequest {
	return {
		id: 1,
		targetKind: 'movie',
		title: 'The Matrix',
		libraryId: 2,
		requesterName: 'Member',
		state: 'pending',
		createdAt: '2026-12-10T12:00:00.000Z',
		updatedAt: '2026-12-10T12:00:00.000Z',
		tmdbId: 603,
		...overrides
	};
}

function lookup(overrides: Partial<RequestLookupItem> = {}): RequestLookupItem {
	return {
		targetKind: 'movie',
		tmdbId: 603,
		title: 'The Matrix',
		originalTitle: 'The Matrix',
		overview: '',
		...overrides
	};
}

const options: RequestOptions = {
	rootFolders: [
		{ id: 1, path: '/movies', mediaKind: 'movie', libraryId: 2, accessible: true },
		{ id: 2, path: '/shows', mediaKind: 'show', libraryId: 3, accessible: false }
	],
	qualityProfiles: [
		{ id: 10, name: 'HD-1080p', mediaKind: 'movie' },
		{ id: 11, name: 'Any', mediaKind: 'show' }
	]
};

describe('request state helpers', () => {
	it('labels and styles every state', () => {
		expect(requestStateLabel('pending')).toBe('Pending');
		expect(requestStateLabel('failed')).toBe('Failed');
		expect(requestStateLabel('waiting')).toBe('waiting');
		expect(requestStateBadgeVariant('pending')).toBe('default');
		expect(requestStateBadgeVariant('denied')).toBe('destructive');
		expect(requestStateBadgeVariant('failed')).toBe('destructive');
		expect(requestStateBadgeVariant('fulfilled')).toBe('secondary');
		expect(requestStateBadgeVariant('cancelled')).toBe('outline');
	});

	it('names the media kind and formats dates', () => {
		expect(requestKindLabel('movie')).toBe('Movie');
		expect(requestKindLabel('show')).toBe('TV show');
		expect(requestKindLabel('episode')).toBe('episode');
		expect(formatRequestDate('2026-12-10T12:00:00.000Z')).toBe('2026-12-10');
		expect(formatRequestDate(null)).toBe('');
	});

	it('takes a lookup year from the date when year is missing', () => {
		expect(requestLookupYear({ year: 1999, releaseDate: '2001-01-01', firstAirDate: null })).toBe(1999);
		expect(requestLookupYear({ year: null, releaseDate: '1999-03-31', firstAirDate: null })).toBe(1999);
		expect(requestLookupYear({ year: null, releaseDate: null, firstAirDate: '2020-01-01' })).toBe(2020);
		expect(requestLookupYear({ year: null, releaseDate: null, firstAirDate: null })).toBeNull();
	});

	it('returns a trimmed deny or failure reason labelled with its state', () => {
		expect(requestReason({ denyReason: ' Not now ', failureReason: null })).toEqual({
			label: 'Denied',
			text: 'Not now'
		});
		expect(requestReason({ denyReason: null, failureReason: ' No profile ' })).toEqual({
			label: 'Failed',
			text: 'No profile'
		});
		expect(requestReason({ denyReason: ' ', failureReason: null })).toBeNull();
	});
});

describe('request conflicts', () => {
	it('finds an open request of the caller for the same title and library', () => {
		const pending = request();
		const otherLibrary = request({ id: 2, libraryId: 9 });
		const closed = request({ id: 3, state: 'fulfilled' });
		const requests = [pending, otherLibrary, closed];
		expect(matchingOpenRequest(requests, { targetKind: 'movie', tmdbId: 603, libraryId: 2 })).toBe(
			pending
		);
		expect(matchingOpenRequest(requests, { targetKind: 'movie', tmdbId: 603, libraryId: 9 })).toBe(
			otherLibrary
		);
		expect(
			matchingOpenRequest(requests, { targetKind: 'movie', tmdbId: 603, libraryId: 99 })
		).toBeUndefined();
		expect(matchingOpenRequest(requests, { targetKind: 'show', tmdbId: 603, libraryId: 2 })).toBeUndefined();
		expect(matchingOpenRequest(requests, { tmdbId: 603, libraryId: 2 })).toBeUndefined();
	});

	it('matches a show by either provider id', () => {
		const failed = request({ targetKind: 'show', tmdbId: 1001, tvdbId: 81189, state: 'failed' });
		expect(
			matchingOpenRequest([failed], { targetKind: 'show', tvdbId: 81189, libraryId: 2 })
		).toBe(failed);
	});

	it('names the open request state in the duplicate message', () => {
		const pending = request({ state: 'pending' });
		const target = { targetKind: 'movie', tmdbId: 603, libraryId: 2 };
		expect(requestConflictMessage(problem('request_already_open'), [pending], target)).toBe(
			'A request for this title is already open in this library (Pending).'
		);
		expect(requestConflictMessage(problem('request_already_open'), [], target)).toBe(
			'A request for this title is already open in this library. Check My requests for its state.'
		);
	});

	it('explains the limit and already-in-library conflicts', () => {
		expect(requestConflictMessage(problem('request_limit_reached'))).toContain('open request limit');
		expect(requestConflictMessage(problem('already_in_library'))).toBe(
			'This title is already in the library.'
		);
		expect(requestConflictMessage(problem('invalid_request_state', 'request is cancelled'))).toBe(
			'request is cancelled'
		);
		expect(requestConflictMessage(problem('other', ''))).toBe('Conflict');
	});

	it('keeps field errors and swaps in conflict text', () => {
		const fieldProblem: Problem = {
			type: 'https://unseenarr.invalid/problems/validation',
			title: 'Validation failed',
			status: 422,
			code: 'validation',
			errors: [{ field: 'rootFolderId', message: 'is required' }]
		};
		const fieldFailure = requestCreateFailure(
			Object.assign(new Error('Validation failed'), { cause: fieldProblem })
		);
		expect(fieldFailure).toEqual({
			fields: { rootFolderId: 'is required' },
			formError: ''
		});

		const conflictFailure = requestCreateFailure(
			Object.assign(new Error('Conflict'), { cause: problem('already_in_library') })
		);
		expect(conflictFailure.formError).toBe('This title is already in the library.');
		expect(requestCreateFailure(new Error('offline')).formError).toBe('offline');
	});
});

describe('request form options', () => {
	it('filters root folders and profiles by media kind', () => {
		expect(rootFoldersForKind(options, 'movie').map((folder) => folder.id)).toEqual([1]);
		expect(rootFoldersForKind(options, 'show').map((folder) => folder.id)).toEqual([2]);
		expect(profilesForKind(options, 'movie').map((profile) => profile.id)).toEqual([10]);
		expect(profilesForKind(options, 'show').map((profile) => profile.id)).toEqual([11]);
	});

	it('builds the create body with only the choices given', () => {
		expect(newRequestPayload(lookup(), 4, null, '  ')).toEqual({
			targetKind: 'movie',
			tmdbId: 603,
			rootFolderId: 4
		});
		expect(
			newRequestPayload(lookup({ targetKind: 'show', tmdbId: 1001, tvdbId: 81189 }), 5, 11, ' please ')
		).toEqual({
			targetKind: 'show',
			tmdbId: 1001,
			tvdbId: 81189,
			rootFolderId: 5,
			qualityProfileId: 11,
			message: 'please'
		});
	});
});
