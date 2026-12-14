import type { components } from './api/schema.js';

export type NamingSettings = components['schemas']['NamingSettings'];
export type NamingPreview = components['schemas']['NamingPreview'];

export interface NamingDraft {
	movieFolder: string;
	movieFile: string;
	renameMovies: boolean;
	showFolder: string;
	seasonFolder: string;
	specialsFolder: string;
	episodeStandard: string;
	episodeDaily: string;
	episodeAnime: string;
	multiEpisodeStyle: string;
	renameEpisodes: boolean;
	replaceIllegalCharacters: boolean;
	colonReplacement: string;
}

export const COLON_OPTIONS = [
	{ value: 'smart', label: 'Smart' },
	{ value: 'delete', label: 'Delete' },
	{ value: 'dash', label: 'Dash' },
	{ value: 'spaceDash', label: 'Space dash' },
	{ value: 'spaceDashSpace', label: 'Space dash space' }
] as const;

export const MULTI_EPISODE_OPTIONS = [
	{ value: 'prefixed_range', label: 'Prefixed range' },
	{ value: 'extend', label: 'Extend' },
	{ value: 'duplicate', label: 'Duplicate' },
	{ value: 'repeat', label: 'Repeat' },
	{ value: 'scene', label: 'Scene' },
	{ value: 'range', label: 'Range' }
] as const;

const TEXT_FIELDS = [
	'movieFolder',
	'movieFile',
	'showFolder',
	'seasonFolder',
	'specialsFolder',
	'episodeStandard',
	'episodeDaily',
	'episodeAnime',
	'multiEpisodeStyle',
	'colonReplacement'
] as const;

const FLAG_FIELDS = ['renameMovies', 'renameEpisodes', 'replaceIllegalCharacters'] as const;

export function draftOf(settings: NamingSettings): NamingDraft {
	return {
		movieFolder: settings.movieFolder,
		movieFile: settings.movieFile,
		renameMovies: settings.renameMovies,
		showFolder: settings.showFolder,
		seasonFolder: settings.seasonFolder,
		specialsFolder: settings.specialsFolder,
		episodeStandard: settings.episodeStandard,
		episodeDaily: settings.episodeDaily,
		episodeAnime: settings.episodeAnime,
		multiEpisodeStyle: settings.multiEpisodeStyle,
		renameEpisodes: settings.renameEpisodes,
		replaceIllegalCharacters: settings.replaceIllegalCharacters,
		colonReplacement: settings.colonReplacement
	};
}

/**
 * The fields to send: only what changed, and never a field that an
 * environment variable sets. Empty means there is nothing to save.
 * Sending only the changes matters for overridden fields: the server
 * refuses a request that touches one, even with the same value.
 */
export function changes(draft: NamingDraft, settings: NamingSettings) {
	const body: Partial<NamingDraft> = {};
	for (const field of TEXT_FIELDS) {
		if (draft[field] !== settings[field] && !settings.overridden.includes(field)) {
			body[field] = draft[field];
		}
	}
	for (const field of FLAG_FIELDS) {
		if (draft[field] !== settings[field] && !settings.overridden.includes(field)) {
			body[field] = draft[field];
		}
	}
	return body;
}

/** The preview request for the draft: the unsaved templates included. */
export function previewBody(draft: NamingDraft) {
	return {
		movieFolder: draft.movieFolder,
		movieFile: draft.movieFile,
		showFolder: draft.showFolder,
		seasonFolder: draft.seasonFolder,
		specialsFolder: draft.specialsFolder,
		episodeStandard: draft.episodeStandard,
		episodeDaily: draft.episodeDaily,
		episodeAnime: draft.episodeAnime,
		multiEpisodeStyle: draft.multiEpisodeStyle,
		replaceIllegalCharacters: draft.replaceIllegalCharacters,
		colonReplacement: draft.colonReplacement
	};
}
