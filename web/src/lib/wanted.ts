import type { components } from './api/schema.js';

export type WantedPage = components['schemas']['WantedPage'];
export type WantedItem = components['schemas']['WantedItem'];
export type WantedTarget = components['schemas']['WantedTarget'];
export type WantedState = components['schemas']['WantedState'];

/** Stable key of a wanted row, used to track selection. */
export function wantedKey(item: WantedItem): string {
	if (item.kind === 'movie') {
		return `movie:${item.movieId}:${item.movieProfileId}`;
	}
	return `episode:${item.episodeId}:${item.showProfileId ?? 'default'}`;
}

/** The search target the API expects for a wanted row. */
export function wantedTarget(item: WantedItem): WantedTarget {
	if (item.kind === 'movie') {
		return {
			kind: 'movie',
			movieId: item.movieId,
			movieProfileId: item.movieProfileId
		};
	}
	return {
		kind: 'episode',
		episodeId: item.episodeId,
		showProfileId: item.showProfileId
	};
}

/** How a wanted state reads in the table. */
export function wantedStateLabel(state: WantedState): string {
	return state === 'belowCutoff' ? 'Below cutoff' : 'Missing';
}
