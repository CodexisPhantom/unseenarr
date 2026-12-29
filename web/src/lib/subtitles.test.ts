import { describe, expect, it } from 'vite-plus/test';
import {
	candidateFlags,
	candidateKey,
	credentialsRemovalPatch,
	cutoffLabel,
	downloadBody,
	downloadLabel,
	downloadedMessage,
	draftOf,
	draftPayload,
	draftProblem,
	fileHasSubtitle,
	formatRating,
	isDownloadDisabled,
	isLanguageCode,
	itemLabel,
	itemsSummary,
	missingSubtitles,
	moveDraftItem,
	newDraftItem,
	problemMessage,
	removeDraftItem,
	scanFinishedMessage,
	searchLanguageProblem,
	settingsChanges,
	settingsDraftOf,
	settingsProblem,
	sortSubtitles,
	sourceLabel,
	subtitleFileId,
	wantedItems,
	type Draft,
	type LanguageProfile,
	type Subtitle,
	type SubtitleCandidate,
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
	hasCredentials: true,
	overridden: []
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
	const subtitle = (movieFileId: number, relativePath: string): Subtitle => ({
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

	it('orders episode subtitles by episode file', () => {
		const episodeSubtitle = (episodeFileId: number, relativePath: string): Subtitle => ({
			id: episodeFileId * 100 + relativePath.length,
			episodeFileId,
			language: 'en',
			kind: 'normal',
			relativePath,
			provider: null,
			score: null,
			addedAt: '2026-01-01T00:00:00Z'
		});
		const rows = [
			episodeSubtitle(9, 'b.en.srt'),
			episodeSubtitle(2, 'z.en.srt'),
			episodeSubtitle(1, 'a.en.srt')
		];
		expect(sortSubtitles(rows, [1, 2]).map((row) => row.relativePath)).toEqual([
			'a.en.srt',
			'z.en.srt',
			'b.en.srt'
		]);
	});
});

describe('subtitleFileId', () => {
	it('reads whichever file id the subtitle has', () => {
		expect(subtitleFileId({ movieFileId: 4, episodeFileId: null })).toBe(4);
		expect(subtitleFileId({ movieFileId: null, episodeFileId: 9 })).toBe(9);
		expect(subtitleFileId({})).toBeNull();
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
		expect(draftProblem(draft({ items: [newDraftItem(), newDraftItem()] }))).toContain('repeats');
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

	it('never sends a field the environment sets', () => {
		const overridden: SubtitleSettings = {
			...settings,
			overridden: [
				'defaultProfileId',
				'minimumScore',
				'excludeMachineTranslated',
				'apiKey',
				'username',
				'password'
			]
		};
		const draft = {
			...settingsDraftOf(settings),
			defaultProfileId: null,
			minimumScore: 80,
			excludeMachineTranslated: false,
			apiKey: 'new-key',
			username: 'new-user',
			password: 'new-pass'
		};
		expect(settingsChanges(draft, overridden)).toEqual({});
		expect(
			settingsChanges(draft, { ...settings, overridden: ['minimumScore', 'password'] })
		).toEqual({
			defaultProfileId: null,
			excludeMachineTranslated: false,
			apiKey: 'new-key',
			username: 'new-user'
		});
	});

	it('clears both stored credentials, even a lone username or password', () => {
		expect(credentialsRemovalPatch(settings)).toEqual({ username: '', password: '' });
	});

	it('leaves an overridden credential out of the removal patch', () => {
		expect(credentialsRemovalPatch({ ...settings, overridden: ['username'] })).toEqual({
			password: ''
		});
		expect(credentialsRemovalPatch({ ...settings, overridden: ['username', 'password'] })).toEqual(
			{}
		);
	});

	it('flags a minimum score outside 0 to 100', () => {
		const draft = settingsDraftOf(settings);
		expect(settingsProblem({ ...draft, minimumScore: 101 })).toContain('Minimum score');
		expect(settingsProblem({ ...draft, minimumScore: 60 })).toBe('');
		expect(settingsProblem({ ...draft, minimumScore: null })).toContain('Minimum score');
	});

	it('does not send an emptied minimum score', () => {
		const draft = { ...settingsDraftOf(settings), minimumScore: null };
		expect(settingsChanges(draft, settings)).toEqual({});
	});
});

describe('manual search candidates', () => {
	const candidate: SubtitleCandidate = {
		providerId: '12345',
		language: 'en',
		kind: 'normal',
		release: 'Movie.2024.1080p.mkv',
		score: 92,
		hashMatch: true,
		trusted: false,
		downloadCount: 42,
		rating: 4.666,
		machineTranslated: false
	};

	it('names a candidate by provider, language and kind', () => {
		expect(candidateKey(candidate)).toBe('12345|en|normal');
		expect(downloadBody(candidate)).toEqual({
			providerId: '12345',
			language: 'en',
			kind: 'normal'
		});
	});

	it('lists only the flags a candidate has, in a fixed order', () => {
		expect(candidateFlags(candidate)).toEqual(['Hash match']);
		expect(candidateFlags({ ...candidate, hashMatch: false })).toEqual([]);
		expect(candidateFlags({ ...candidate, trusted: true, machineTranslated: true })).toEqual([
			'Hash match',
			'Trusted',
			'Machine translated'
		]);
	});

	it('sees the subtitle a file already has, by language and kind', () => {
		const existing: Subtitle[] = [
			{
				id: 1,
				movieFileId: 7,
				language: 'en',
				kind: 'normal',
				relativePath: 'Movie.en.srt',
				provider: null,
				score: null,
				addedAt: '2026-01-01T00:00:00Z'
			}
		];
		expect(fileHasSubtitle(existing, 7, 'en', 'normal')).toBe(true);
		expect(fileHasSubtitle(existing, 7, 'en', 'hi')).toBe(false);
		expect(fileHasSubtitle(existing, 7, 'fr', 'normal')).toBe(false);
		expect(fileHasSubtitle(existing, 8, 'en', 'normal')).toBe(false);
		expect(fileHasSubtitle([], 7, 'en', 'normal')).toBe(false);
	});

	it('sees an episode subtitle by its episode file', () => {
		const existing: Subtitle[] = [
			{
				id: 2,
				episodeFileId: 11,
				language: 'fr',
				kind: 'forced',
				relativePath: 'Pilot.fr.forced.srt',
				provider: null,
				score: null,
				addedAt: '2026-01-01T00:00:00Z'
			}
		];
		expect(fileHasSubtitle(existing, 11, 'fr', 'forced')).toBe(true);
		expect(fileHasSubtitle(existing, 11, 'fr', 'normal')).toBe(false);
		expect(fileHasSubtitle(existing, 12, 'fr', 'forced')).toBe(false);
	});

	it('disables Download once downloaded, while pending, or already present', () => {
		expect(isDownloadDisabled(false, false, false)).toBe(false);
		expect(isDownloadDisabled(true, false, false)).toBe(true);
		expect(isDownloadDisabled(false, true, false)).toBe(true);
		expect(isDownloadDisabled(false, false, true)).toBe(true);
		expect(downloadLabel(false, false)).toBe('Download');
		expect(downloadLabel(false, true)).toBe('Downloading…');
		expect(downloadLabel(true, true)).toBe('Downloaded');
	});

	it('formats a rating and confirms a download by its file name', () => {
		expect(formatRating(4.666)).toBe('4.7');
		expect(formatRating(5)).toBe('5.0');
		expect(formatRating(Number.NaN)).toBe('—');
		expect(downloadedMessage({ relativePath: 'Movie.en.srt' } as Subtitle)).toBe(
			'Downloaded Movie.en.srt.'
		);
	});

	it('accepts an empty or well-formed language filter only', () => {
		expect(searchLanguageProblem('')).toBe('');
		expect(searchLanguageProblem('  ')).toBe('');
		expect(searchLanguageProblem('en')).toBe('');
		expect(searchLanguageProblem(' pt-BR ')).toBe('');
		expect(searchLanguageProblem('EN')).toContain('language code');
		expect(searchLanguageProblem('english')).toContain('language code');
	});
});

describe('missing subtitles', () => {
	const subtitles: Subtitle[] = [
		{
			id: 1,
			episodeFileId: 7,
			language: 'en',
			kind: 'normal',
			relativePath: 'Pilot.en.srt',
			provider: null,
			score: null,
			addedAt: '2026-01-01T00:00:00Z'
		},
		{
			id: 2,
			episodeFileId: 8,
			language: 'en',
			kind: 'normal',
			relativePath: 'Second.en.srt',
			provider: null,
			score: null,
			addedAt: '2026-01-01T00:00:00Z'
		}
	];

	it('lists the wanted items only up to the cutoff', () => {
		expect(wantedItems(profile)).toEqual(profile.items.slice(0, 2));
		expect(wantedItems({ ...profile, cutoff: null })).toEqual(profile.items);
		expect(wantedItems({ ...profile, cutoff: -1 })).toEqual([]);
	});

	it('lists the wanted items a file does not have yet', () => {
		expect(missingSubtitles(profile, subtitles, 7)).toEqual([{ language: 'en', kind: 'hi' }]);
		expect(missingSubtitles({ ...profile, cutoff: null }, subtitles, 8)).toEqual([
			{ language: 'en', kind: 'hi' },
			{ language: 'fr', kind: 'forced' }
		]);
	});

	it('reports nothing without a language profile', () => {
		expect(missingSubtitles(null, subtitles, 7)).toEqual([]);
		expect(missingSubtitles(undefined, subtitles, 7)).toEqual([]);
	});
});
