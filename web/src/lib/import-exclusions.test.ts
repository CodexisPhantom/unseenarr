import { describe, expect, it } from 'vite-plus/test';
import { kindLabel, providerIds } from './import-exclusions.js';

describe('kindLabel', () => {
	it('names movies and shows', () => {
		expect(kindLabel('movie')).toBe('Movie');
		expect(kindLabel('show')).toBe('TV show');
	});

	it('keeps an unknown kind as the server sent it', () => {
		expect(kindLabel('season')).toBe('season');
	});
});

describe('providerIds', () => {
	it('lists a movie TMDB id', () => {
		expect(providerIds({ tmdbId: 603, tvdbId: null })).toBe('TMDB 603');
	});

	it('lists both ids of a show', () => {
		expect(providerIds({ tmdbId: 63639, tvdbId: 280619 })).toBe('TMDB 63639, TVDB 280619');
	});

	it('lists a TVDB id alone', () => {
		expect(providerIds({ tmdbId: null, tvdbId: 280619 })).toBe('TVDB 280619');
	});

	it('shows a dash when neither id is present', () => {
		expect(providerIds({})).toBe('—');
	});
});
