import { describe, expect, it } from 'vite-plus/test';
import {
	COLON_OPTIONS,
	MULTI_EPISODE_OPTIONS,
	changes,
	draftOf,
	previewBody,
	type NamingSettings
} from './naming.js';

const base: NamingSettings = {
	movieFolder: '{Movie Title} ({Release Year})',
	movieFile: '{Movie Title} ({Release Year}) {Quality Full}',
	renameMovies: false,
	showFolder: '{Series Title}',
	seasonFolder: 'Season {season}',
	specialsFolder: 'Specials',
	episodeStandard:
		'{Series Title} - S{season:00}E{episode:00} - {Episode Title} {Quality Full}',
	episodeDaily: '{Series Title} - {Air-Date} - {Episode Title} {Quality Full}',
	episodeAnime: '{Series Title} - S{season:00}E{episode:00} - {Episode Title} {Quality Full}',
	multiEpisodeStyle: 'prefixed_range',
	renameEpisodes: false,
	replaceIllegalCharacters: true,
	colonReplacement: 'smart',
	overridden: []
};

describe('changes', () => {
	it('sends nothing for an untouched form', () => {
		expect(changes(draftOf(base), base)).toEqual({});
	});

	it('sends only the changed fields', () => {
		const draft = {
			...draftOf(base),
			movieFolder: '{Movie Title}',
			renameMovies: true,
			colonReplacement: 'dash',
			showFolder: '{Series TitleYear}',
			multiEpisodeStyle: 'scene',
			renameEpisodes: true
		};
		expect(changes(draft, base)).toEqual({
			movieFolder: '{Movie Title}',
			renameMovies: true,
			colonReplacement: 'dash',
			showFolder: '{Series TitleYear}',
			multiEpisodeStyle: 'scene',
			renameEpisodes: true
		});
	});

	it('leaves out a field that the environment sets', () => {
		const settings = { ...base, overridden: ['movieFolder', 'renameMovies', 'showFolder'] };
		const draft = {
			...draftOf(base),
			movieFolder: '{Movie Title}',
			renameMovies: true,
			showFolder: '{Series TitleYear}'
		};
		expect(changes(draft, settings)).toEqual({});
	});
});

describe('previewBody', () => {
	it('sends the draft templates, switches and colon rule, unsaved', () => {
		const draft = {
			...draftOf(base),
			movieFolder: '{Movie CleanTitle}',
			replaceIllegalCharacters: false,
			colonReplacement: 'delete'
		};
		expect(previewBody(draft)).toEqual({
			movieFolder: '{Movie CleanTitle}',
			movieFile: base.movieFile,
			showFolder: base.showFolder,
			seasonFolder: base.seasonFolder,
			specialsFolder: base.specialsFolder,
			episodeStandard: base.episodeStandard,
			episodeDaily: base.episodeDaily,
			episodeAnime: base.episodeAnime,
			multiEpisodeStyle: base.multiEpisodeStyle,
			replaceIllegalCharacters: false,
			colonReplacement: 'delete'
		});
	});
});

describe('MULTI_EPISODE_OPTIONS', () => {
	it('offers every multi-episode style the server accepts, prefixed range first', () => {
		expect(MULTI_EPISODE_OPTIONS.map((option) => option.value)).toEqual([
			'prefixed_range',
			'extend',
			'duplicate',
			'repeat',
			'scene',
			'range'
		]);
	});
});

describe('COLON_OPTIONS', () => {
	it('offers every colon rule the server accepts, smart first', () => {
		expect(COLON_OPTIONS.map((option) => option.value)).toEqual([
			'smart',
			'delete',
			'dash',
			'spaceDash',
			'spaceDashSpace'
		]);
	});
});
