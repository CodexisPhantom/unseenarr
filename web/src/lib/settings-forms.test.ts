import { describe, expect, it } from 'vite-plus/test';
import {
	AI_NUMBER_FIELDS,
	EMPTY_NUMBER_MESSAGE,
	SEARCH_NUMBER_FIELDS,
	aiChanges,
	aiDraftOf,
	changedNumber,
	downloadChanges,
	downloadDraftOf,
	importChanges,
	importDraftOf,
	numberFieldErrors,
	requestChanges,
	requestDraftOf,
	retentionChanges,
	retentionDraftOf,
	searchChanges,
	searchDraftOf,
	syncDraft,
	taskChanges,
	taskDraftOf,
	type AiSettings,
	type DownloadSettings,
	type ImportSettings,
	type RequestSettings,
	type RetentionSettings,
	type SearchSettings,
	type TaskSettings
} from './settings-forms.js';

const search: SearchSettings = {
	minimumSeeders: 1,
	missingRunLimit: 10,
	missingSearchDelayMs: 1000,
	rankAutomaticIndexers: true,
	overridden: []
};

const downloads: DownloadSettings = {
	stalledTimeoutMinutes: 360,
	compatRefreshIntervalSeconds: 5,
	overridden: []
};

const tasks: TaskSettings = {
	paused: false,
	rssSyncIntervalMinutes: 30,
	missingSearchIntervalHours: 24,
	metadataRefreshIntervalHours: 24,
	subtitleSearchIntervalHours: 24,
	diskScanIntervalHours: 24,
	requestsExpireIntervalHours: 24,
	trashSyncIntervalHours: 24,
	overridden: []
};

const requests: RequestSettings = {
	maxOpenPerUser: 20,
	expiryDays: 7,
	overridden: []
};

const importSettings: ImportSettings = {
	useHardlinks: true,
	skipFreeSpaceCheck: false,
	extraFileExtensions: 'srt,ass',
	requestTimeoutSeconds: 300,
	filesystemWarning: null,
	overridden: []
};

const retention: RetentionSettings = {
	auditLogRetentionDays: 0,
	historyRetentionDays: 0,
	indexerHistoryRetentionDays: 0,
	chatRetentionDays: 90,
	eventsRetentionDays: 0,
	ruleRunRetentionDays: 0,
	overridden: []
};

const ai: AiSettings = {
	dailyTokenCap: 1_000_000,
	providerTimeoutSeconds: 60,
	maxToolIterations: 8,
	maxToolCallsPerTurn: 16,
	maxTokensPerTurn: 100_000,
	overridden: []
};

describe('changedNumber', () => {
	it('accepts only finite numbers that differ from the saved value', () => {
		expect(changedNumber(3, 1)).toBe(true);
		expect(changedNumber(1, 1)).toBe(false);
		expect(changedNumber(null, 1)).toBe(false);
		expect(changedNumber(Number.NaN, 1)).toBe(false);
	});
});

describe('searchChanges', () => {
	it('sends nothing for an untouched form', () => {
		expect(searchChanges(searchDraftOf(search), search)).toEqual({});
	});

	it('sends only the changed field and ignores overrides', () => {
		const settings = { ...search, overridden: ['minimumSeeders'] };
		expect(
			searchChanges(
				{
					minimumSeeders: 3,
					missingRunLimit: 5,
					missingSearchDelayMs: 250,
					rankAutomaticIndexers: true
				},
				settings
			)
		).toEqual({
			missingRunLimit: 5,
			missingSearchDelayMs: 250
		});
	});

	it('sends a changed ranking switch and respects its override', () => {
		expect(
			searchChanges({ ...searchDraftOf(search), rankAutomaticIndexers: false }, search)
		).toEqual({ rankAutomaticIndexers: false });
		const overridden = { ...search, overridden: ['rankAutomaticIndexers'] };
		expect(
			searchChanges({ ...searchDraftOf(overridden), rankAutomaticIndexers: false }, overridden)
		).toEqual({});
	});
});

describe('downloadChanges', () => {
	it('sends only the changed field and ignores overrides', () => {
		expect(downloadChanges(downloadDraftOf(downloads), downloads)).toEqual({});
		const settings = { ...downloads, overridden: ['stalledTimeoutMinutes'] };
		expect(
			downloadChanges({ stalledTimeoutMinutes: 0, compatRefreshIntervalSeconds: 30 }, settings)
		).toEqual({ compatRefreshIntervalSeconds: 30 });
	});
});

describe('taskChanges', () => {
	it('sends nothing for an untouched form', () => {
		expect(taskChanges(taskDraftOf(tasks), tasks)).toEqual({});
	});

	it('sends the pause and changed intervals, skipping overridden fields', () => {
		const settings = { ...tasks, overridden: ['paused', 'diskScanIntervalHours'] };
		const draft = {
			...taskDraftOf(tasks),
			paused: true,
			rssSyncIntervalMinutes: 15,
			diskScanIntervalHours: 6,
			trashSyncIntervalHours: 12
		};
		expect(taskChanges(draft, settings)).toEqual({
			rssSyncIntervalMinutes: 15,
			trashSyncIntervalHours: 12
		});
	});
});

describe('requestChanges', () => {
	it('sends only changed fields that are not overridden', () => {
		expect(requestChanges(requestDraftOf(requests), requests)).toEqual({});
		const settings = { ...requests, overridden: ['maxOpenPerUser'] };
		expect(requestChanges({ maxOpenPerUser: 0, expiryDays: 0 }, settings)).toEqual({
			expiryDays: 0
		});
	});
});

describe('importChanges', () => {
	it('sends nothing for an untouched form', () => {
		expect(importChanges(importDraftOf(importSettings), importSettings)).toEqual({});
	});

	it('sends changed flags, extensions and timeout, leaving out overrides', () => {
		const settings = { ...importSettings, overridden: ['requestTimeoutSeconds'] };
		expect(
			importChanges(
				{
					useHardlinks: false,
					skipFreeSpaceCheck: true,
					extraFileExtensions: 'srt',
					requestTimeoutSeconds: 45
				},
				settings
			)
		).toEqual({
			useHardlinks: false,
			skipFreeSpaceCheck: true,
			extraFileExtensions: 'srt'
		});
	});
});

describe('retentionChanges', () => {
	it('sends nothing for an untouched form', () => {
		expect(retentionChanges(retentionDraftOf(retention), retention)).toEqual({});
	});

	it('sends only changed non-overridden fields', () => {
		const settings = { ...retention, overridden: ['historyRetentionDays'] };
		expect(
			retentionChanges(
				{
					auditLogRetentionDays: 30,
					historyRetentionDays: 7,
					indexerHistoryRetentionDays: 9,
					chatRetentionDays: 14,
					eventsRetentionDays: 21,
					ruleRunRetentionDays: 11
				},
				settings
			)
		).toEqual({
			auditLogRetentionDays: 30,
			indexerHistoryRetentionDays: 9,
			chatRetentionDays: 14,
			eventsRetentionDays: 21,
			ruleRunRetentionDays: 11
		});
	});
});

describe('aiChanges', () => {
	it('sends nothing for an untouched form', () => {
		expect(aiChanges(aiDraftOf(ai), ai)).toEqual({});
	});

	it('sends only changed non-overridden fields', () => {
		const settings = { ...ai, overridden: ['providerTimeoutSeconds'] };
		expect(
			aiChanges(
				{
					dailyTokenCap: 5000,
					providerTimeoutSeconds: 30,
					maxToolIterations: 4,
					maxToolCallsPerTurn: 6,
					maxTokensPerTurn: 2000
				},
				settings
			)
		).toEqual({ dailyTokenCap: 5000, maxToolIterations: 4, maxToolCallsPerTurn: 6, maxTokensPerTurn: 2000 });
	});

	it('reports empty AI number fields', () => {
		expect(
			numberFieldErrors({ ...aiDraftOf(ai), dailyTokenCap: null }, AI_NUMBER_FIELDS)
		).toEqual({ dailyTokenCap: EMPTY_NUMBER_MESSAGE });
	});
});

describe('numberFieldErrors', () => {
	it('reports empty and non-finite number inputs', () => {
		const draft = { minimumSeeders: 1, missingRunLimit: null, missingSearchDelayMs: Number.NaN };
		expect(numberFieldErrors(draft, SEARCH_NUMBER_FIELDS)).toEqual({
			missingRunLimit: EMPTY_NUMBER_MESSAGE,
			missingSearchDelayMs: EMPTY_NUMBER_MESSAGE
		});
	});

	it('accepts a complete number draft', () => {
		expect(numberFieldErrors(searchDraftOf(search), SEARCH_NUMBER_FIELDS)).toEqual({});
	});
});

describe('syncDraft', () => {
	const next = { ...search, minimumSeeders: 5 };

	it('keeps a dirty draft when the settings refetch', () => {
		const draft = { ...searchDraftOf(search), missingRunLimit: 4 };
		expect(syncDraft(draft, search, next, searchDraftOf, searchChanges)).toBe(draft);
	});

	it('adopts the new settings when the draft is unchanged', () => {
		expect(
			syncDraft(searchDraftOf(search), search, next, searchDraftOf, searchChanges)
		).toEqual(searchDraftOf(next));
	});

	it('loads the first settings snapshot', () => {
		expect(
			syncDraft(
				{
					minimumSeeders: null,
					missingRunLimit: null,
					missingSearchDelayMs: null,
					rankAutomaticIndexers: true
				},
				null,
				search,
				searchDraftOf,
				searchChanges
			)
		).toEqual(searchDraftOf(search));
	});
});
