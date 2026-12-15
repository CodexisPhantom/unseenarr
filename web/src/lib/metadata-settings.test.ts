import { describe, expect, it } from 'vite-plus/test';
import {
	apiKeyNote,
	providerOrder,
	tmdbChanges,
	tmdbDraftOf,
	tvdbChanges,
	tvdbDraftOf,
	type TmdbSettings,
	type TvdbSettings
} from './metadata-settings.js';

const tmdb: TmdbSettings = {
	hasApiKey: true,
	apiKeyMustBeReentered: false,
	language: 'en-US',
	overridden: []
};

const tvdb: TvdbSettings = {
	hasApiKey: false,
	apiKeyMustBeReentered: false,
	providerOrder: ['tmdb', 'tvdb'],
	overridden: []
};

describe('tmdbChanges', () => {
	it('sends nothing for an untouched form', () => {
		expect(tmdbChanges(tmdbDraftOf(tmdb), tmdb)).toEqual({});
	});

	it('sends a new key and language, trimmed', () => {
		const draft = { apiKey: '  abc123 ', language: 'de-DE' };
		expect(tmdbChanges(draft, tmdb)).toEqual({ apiKey: 'abc123', language: 'de-DE' });
	});

	it('leaves out a field that the environment sets', () => {
		const settings = { ...tmdb, overridden: ['apiKey', 'language'] };
		const draft = { apiKey: 'abc123', language: 'de-DE' };
		expect(tmdbChanges(draft, settings)).toEqual({});
	});
});

describe('tvdbChanges', () => {
	it('sends nothing for an untouched form', () => {
		expect(tvdbChanges(tvdbDraftOf(tvdb), tvdb)).toEqual({});
	});

	it('sends the swapped order when the first provider changes', () => {
		const draft = { apiKey: '', firstProvider: 'tvdb' };
		expect(tvdbChanges(draft, tvdb)).toEqual({ providerOrder: ['tvdb', 'tmdb'] });
	});

	it('leaves out fields that the environment sets', () => {
		const settings: TvdbSettings = { ...tvdb, overridden: ['providerOrder'] };
		const draft = { apiKey: ' key ', firstProvider: 'tvdb' };
		expect(tvdbChanges(draft, settings)).toEqual({ apiKey: 'key' });
	});

	it('builds each order with both providers exactly once', () => {
		expect(providerOrder('tmdb')).toEqual(['tmdb', 'tvdb']);
		expect(providerOrder('tvdb')).toEqual(['tvdb', 'tmdb']);
		expect(providerOrder('other')).toEqual(['tmdb', 'tvdb']);
	});
});

describe('apiKeyNote', () => {
	it('tells the three states of a stored key apart', () => {
		expect(apiKeyNote({ hasApiKey: true, apiKeyMustBeReentered: false })).toContain('is set');
		expect(apiKeyNote({ hasApiKey: false, apiKeyMustBeReentered: false })).toBe(
			'No API key is set.'
		);
		expect(apiKeyNote({ hasApiKey: false, apiKeyMustBeReentered: true })).toContain(
			'Enter it again'
		);
	});
});
