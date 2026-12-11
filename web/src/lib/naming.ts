import type { components } from './api/schema.js';

export type NamingSettings = components['schemas']['NamingSettings'];
export type NamingPreview = components['schemas']['NamingPreview'];

export interface NamingDraft {
	movieFolder: string;
	movieFile: string;
	renameMovies: boolean;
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

export function draftOf(settings: NamingSettings): NamingDraft {
	return {
		movieFolder: settings.movieFolder,
		movieFile: settings.movieFile,
		renameMovies: settings.renameMovies,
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
	if (draft.movieFolder !== settings.movieFolder && !settings.overridden.includes('movieFolder')) {
		body.movieFolder = draft.movieFolder;
	}
	if (draft.movieFile !== settings.movieFile && !settings.overridden.includes('movieFile')) {
		body.movieFile = draft.movieFile;
	}
	if (draft.renameMovies !== settings.renameMovies && !settings.overridden.includes('renameMovies')) {
		body.renameMovies = draft.renameMovies;
	}
	if (
		draft.replaceIllegalCharacters !== settings.replaceIllegalCharacters &&
		!settings.overridden.includes('replaceIllegalCharacters')
	) {
		body.replaceIllegalCharacters = draft.replaceIllegalCharacters;
	}
	if (
		draft.colonReplacement !== settings.colonReplacement &&
		!settings.overridden.includes('colonReplacement')
	) {
		body.colonReplacement = draft.colonReplacement;
	}
	return body;
}

/** The preview request for the draft: the unsaved templates included. */
export function previewBody(draft: NamingDraft) {
	return {
		movieFolder: draft.movieFolder,
		movieFile: draft.movieFile,
		replaceIllegalCharacters: draft.replaceIllegalCharacters,
		colonReplacement: draft.colonReplacement
	};
}
