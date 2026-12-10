import { describe, expect, it } from 'vitest';
import {
	credentialsRemovalPatch,
	cutoffLabel,
	draftOf,
	draftPayload,
	draftProblem,
	isLanguageCode,
	itemLabel,
	itemsSummary,
	moveDraftItem,
	newDraftItem,
	problemMessage,
	removeDraftItem,
	scanFinishedMessage,
	settingsChanges,
	settingsDraftOf,
	settingsProblem,
	sortSubtitles,
	sourceLabel,
	type Draft,
	type LanguageProfile,
	type MovieSubtitle,
	type SubtitleSettings
} from './subtitles.js';

const profile: LanguageProfile = {
	id: 3,
	name: 'English and French',
	items: [
		{ language: 'en', kind: 'normal' },
		{ language: 'en', kind: 'hi' },
		{ language: 'fr', kind: 'forced' }
	],
	cutoff: 1,
	createdAt: '2026-01-01T00:00:00Z',
	updatedAt: '2026-01-02T00:00:00Z'
};

const settings: SubtitleSettings = {
	defaultProfileId: 3,
	minimumScore: 60,
	excludeMachineTranslated: true,
	hasApiKey: true,
	apiKeyMustBeReentered: false,
	hasCredentials: true
};

describe('labels', () => {
	it('names an item with its kind only when the kind is not normal', () => {
		expect(itemLabel({ language: 'en', kind: 'normal' })).toBe('en');
		expect(itemLabel({ language: 'en', kind: 'hi' })).toBe('en (hearing impaired)');
		expect(itemLabel({ language: 'fr', kind: 'forced' })).toBe('fr (forced)');
		expect(itemsSummary(profile.items)).toBe('en, en (hearing impaired), fr (forced)');
	});

	it('names the cutoff item, or every item without a cutoff', () => {
		expect(cutoffLabel(profile)).toBe('en (hearing impaired)');
		expect(cutoffLabel({ ...profile, cutoff: null })).toBe('Every item');
		expect(cutoffLabel({ ...profile, cutoff: 9 })).toBe('—');
	});

	it('names where a subtitle came from', () => {
		expect(sourceLabel({ provider: 'opensubtitles' })).toBe('opensubtitles');
		expect(sourceLabel({ provider: null })).toBe('On disk');
	});

	it('reports a finished scan that found nothing', () => {
		expect(scanFinishedMessage(0)).toBe('Scan finished, no subtitles found.');
		expect(scanFinishedMessage(2)).toBe('');
	});
});

describe('sortSubtitles', () => {
	const subtitle = (movieFileId: number, relativePath: string): MovieSubtitle => ({
		id: movieFileId * 100 + relativePath.length,
		movieFileId,
		language: 'en',
		kind: 'normal',
		relativePath,
		provider: null,
		score: null,
		addedAt: '2026-01-01T00:00:00Z'
	});

	it('orders by movie file, then by name, with unknown files last', () => {
		const rows = [
			subtitle(9, 'b.en.srt'),
			subtitle(2, 'z.en.srt'),
			subtitle(1, 'a.fr.srt'),
			subtitle(1, 'a.en.srt')
		];
		expect(sortSubtitles(rows, [1, 2]).map((row) => row.relativePath)).toEqual([
			'a.en.srt',
			'a.fr.srt',
			'z.en.srt',
			'b.en.srt'
		]);
	});
});

describe('isLanguageCode', () => {
	it('accepts the stored form and rejects everything else', () => {
		for (const ok of ['en', 'pt-BR']) expect(isLanguageCode(ok)).toBe(true);
		for (const no of ['EN', 'eng', 'pt-br', 'en-', 'e1', 'en-US-x', ''])
			expect(isLanguageCode(no)).toBe(false);
	});
});

describe('draftProblem', () => {
	const draft = (overrides: Partial<Draft>): Draft => ({
		name: 'English',
		items: [newDraftItem()],
		cutoff: null,
		...overrides
	});

	it('accepts a plain profile', () => {
		expect(draftProblem(draft({}))).toBe('');
		expect(draftProblem(draftOf(profile))).toBe('');
	});

	it('names the first broken rule', () => {
		expect(draftProblem(draft({ name: ' ' }))).toContain('name');
		expect(draftProblem(draft({ items: [] }))).toContain('at least one');
		expect(draftProblem(draft({ items: [newDraftItem('EN')] }))).toContain('language code');
		expect(
			draftProblem(draft({ items: [newDraftItem(), newDraftItem()] }))
		).toContain('repeats');
		expect(draftProblem(draft({ cutoff: 1 }))).toContain('cutoff');
	});
});

describe('moving and removing items', () => {
	const base = draftOf(profile);

	it('keeps the cutoff on its item when the list moves', () => {
		expect(moveDraftItem(base, 1, 0).cutoff).toBe(0);
		expect(moveDraftItem(base, 0, 2).cutoff).toBe(0);
		expect(moveDraftItem(base, 2, 0).cutoff).toBe(2);
		expect(moveDraftItem({ ...base, cutoff: null }, 0, 2).cutoff).toBeNull();
	});

	it('shifts or clears the cutoff when an item is removed', () => {
		expect(removeDraftItem(base, 0).cutoff).toBe(0);
		expect(removeDraftItem(base, 1).cutoff).toBeNull();
		expect(removeDraftItem(base, 2).cutoff).toBe(1);
	});

	it('gives every draft item a stable unique id that follows the item', () => {
		const ids = base.items.map((item) => item.id);
		expect(new Set(ids).size).toBe(ids.length);
		expect(ids.every((id) => id !== '')).toBe(true);
		expect(moveDraftItem(base, 0, 2).items.map((item) => item.id)).toEqual([
			ids[1],
			ids[2],
			ids[0]
		]);
		expect(removeDraftItem(base, 1).items.map((item) => item.id)).toEqual([ids[0], ids[2]]);
		expect(newDraftItem().id).not.toBe(newDraftItem().id);
	});

	it('keeps row ids out of the payload and trims the name and languages', () => {
		const payload = draftPayload({ ...base, name: '  English and French  ' });
		expect(payload).toEqual({
			name: 'English and French',
			items: profile.items,
			cutoff: profile.cutoff
		});
		expect(payload.items.every((item) => !('id' in item))).toBe(true);
	});
});

describe('problemMessage', () => {
	it('joins field errors and falls back to the detail', () => {
		expect(
			problemMessage({
				errors: [
					{ field: 'items', message: 'must hold at least one item' },
					{ field: 'name', message: 'must not be empty' }
				]
			})
		).toBe('items: must hold at least one item; name: must not be empty');
		expect(problemMessage({ detail: 'Nope.' })).toBe('Nope.');
		expect(problemMessage({})).toBe('The request failed.');
	});
});

describe('settings changes', () => {
	it('sends nothing for an untouched form and never sends empty secrets', () => {
		const draft = settingsDraftOf(settings);
		expect(settingsChanges(draft, settings)).toEqual({});
	});

	it('sends changed fields and trimmed new secrets', () => {
		const draft = {
			...settingsDraftOf(settings),
			defaultProfileId: null,
			minimumScore: 80,
			excludeMachineTranslated: false,
			apiKey: '  key  ',
			username: ' user ',
			password: ''
		};
		expect(settingsChanges(draft, settings)).toEqual({
			defaultProfileId: null,
			minimumScore: 80,
			excludeMachineTranslated: false,
			apiKey: 'key',
			username: 'user'
		});
	});

	it('clears both stored credentials, even a lone username or password', () => {
		expect(credentialsRemovalPatch()).toEqual({ username: '', password: '' });
	});

	it('flags a minimum score outside 0 to 100', () => {
		const draft = settingsDraftOf(settings);
		expect(settingsProblem({ ...draft, minimumScore: 101 })).toContain('Minimum score');
		expect(settingsProblem({ ...draft, minimumScore: 60 })).toBe('');
	});
});
