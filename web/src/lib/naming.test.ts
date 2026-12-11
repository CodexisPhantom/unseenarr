import { describe, expect, it } from 'vitest';
import {
	COLON_OPTIONS,
	changes,
	draftOf,
	previewBody,
	type NamingSettings
} from './naming.js';

const base: NamingSettings = {
	movieFolder: '{Movie Title} ({Release Year})',
	movieFile: '{Movie Title} ({Release Year}) {Quality Full}',
	renameMovies: false,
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
			colonReplacement: 'dash'
		};
		expect(changes(draft, base)).toEqual({
			movieFolder: '{Movie Title}',
			renameMovies: true,
			colonReplacement: 'dash'
		});
	});

	it('leaves out a field that the environment sets', () => {
		const settings = { ...base, overridden: ['movieFolder', 'renameMovies'] };
		const draft = { ...draftOf(base), movieFolder: '{Movie Title}', renameMovies: true };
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
			replaceIllegalCharacters: false,
			colonReplacement: 'delete'
		});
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
