import { describe, expect, it } from 'vite-plus/test';
import { wantedKey, wantedStateLabel, wantedTarget, type WantedItem } from './wanted.js';

type MovieItem = Extract<WantedItem, { kind: 'movie' }>;
type EpisodeItem = Extract<WantedItem, { kind: 'episode' }>;

const movie: MovieItem = {
	kind: 'movie',
	movieId: 12,
	movieProfileId: 4,
	title: 'The Matrix',
	year: 1999,
	qualityProfileId: 2,
	qualityProfileName: 'HD Movies',
	state: 'missing'
};

const episode: EpisodeItem = {
	kind: 'episode',
	showId: 7,
	showProfileId: 9,
	episodeId: 33,
	title: 'Example Show',
	year: 2020,
	seasonNumber: 1,
	episodeNumber: 2,
	episodeTitle: 'The Second',
	qualityProfileId: 3,
	qualityProfileName: 'TV HD',
	state: 'belowCutoff'
};

describe('wantedKey', () => {
	it('keys a movie by its profile attachment', () => {
		expect(wantedKey(movie)).toBe('movie:12:4');
	});

	it('keys an episode by its show profile, or default when the show has none', () => {
		expect(wantedKey(episode)).toBe('episode:33:9');
		expect(wantedKey({ ...episode, showProfileId: null })).toBe('episode:33:default');
	});
});

describe('wantedTarget', () => {
	it('names the movie profile for a movie row', () => {
		expect(wantedTarget(movie)).toEqual({
			kind: 'movie',
			movieId: 12,
			movieProfileId: 4
		});
	});

	it('names the episode and its show profile for an episode row', () => {
		expect(wantedTarget(episode)).toEqual({
			kind: 'episode',
			episodeId: 33,
			showProfileId: 9
		});
		expect(wantedTarget({ ...episode, showProfileId: null })).toEqual({
			kind: 'episode',
			episodeId: 33,
			showProfileId: null
		});
	});
});

describe('wantedStateLabel', () => {
	it('names the missing and below cutoff states', () => {
		expect(wantedStateLabel('missing')).toBe('Missing');
		expect(wantedStateLabel('belowCutoff')).toBe('Below cutoff');
	});
});
