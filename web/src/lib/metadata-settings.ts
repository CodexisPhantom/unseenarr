import type { components } from './api/schema.js';

export type TmdbSettings = components['schemas']['TmdbSettings'];
export type TvdbSettings = components['schemas']['TvdbSettings'];

export interface TmdbDraft {
	/** Empty keeps the stored key. The key itself is never returned. */
	apiKey: string;
	language: string;
}

export function tmdbDraftOf(settings: TmdbSettings): TmdbDraft {
	return { apiKey: '', language: settings.language };
}

/**
 * The fields to send: only what changed, and never a field that an
 * environment variable sets. Empty means there is nothing to save.
 */
export function tmdbChanges(draft: TmdbDraft, settings: TmdbSettings) {
	const body: { apiKey?: string; language?: string } = {};
	const apiKey = draft.apiKey.trim();
	if (apiKey && !settings.overridden.includes('apiKey')) body.apiKey = apiKey;
	const language = draft.language.trim();
	if (language !== settings.language && !settings.overridden.includes('language')) {
		body.language = language;
	}
	return body;
}

export interface TvdbDraft {
	/** Empty keeps the stored key. */
	apiKey: string;
	/** The provider asked first: `tmdb` or `tvdb`. */
	firstProvider: string;
}

export function tvdbDraftOf(settings: TvdbSettings): TvdbDraft {
	return { apiKey: '', firstProvider: settings.providerOrder[0] ?? 'tmdb' };
}

/** The full order for a first provider; the other one is the fallback. */
export function providerOrder(firstProvider: string): string[] {
	return firstProvider === 'tvdb' ? ['tvdb', 'tmdb'] : ['tmdb', 'tvdb'];
}

export function tvdbChanges(draft: TvdbDraft, settings: TvdbSettings) {
	const body: { apiKey?: string; providerOrder?: string[] } = {};
	const apiKey = draft.apiKey.trim();
	if (apiKey && !settings.overridden.includes('apiKey')) body.apiKey = apiKey;
	const order = providerOrder(draft.firstProvider);
	if (
		order.join(',') !== settings.providerOrder.join(',') &&
		!settings.overridden.includes('providerOrder')
	) {
		body.providerOrder = order;
	}
	return body;
}

/** One line about the key of a metadata provider. */
export function apiKeyNote(settings: {
	hasApiKey: boolean;
	apiKeyMustBeReentered: boolean;
}): string {
	if (settings.apiKeyMustBeReentered) {
		return 'The stored API key cannot be read. Enter it again.';
	}
	if (settings.hasApiKey) {
		return 'An API key is set. Leave the field empty to keep it.';
	}
	return 'No API key is set.';
}
