import { describe, expect, it } from 'vite-plus/test';
import {
	changedNumber,
	downloadChanges,
	downloadDraftOf,
	importChanges,
	importDraftOf,
	recycleBinChanges,
	recycleBinDraftOf,
	requestChanges,
	requestDraftOf,
	searchChanges,
	searchDraftOf,
	taskChanges,
	taskDraftOf,
	type DownloadSettings,
	type ImportSettings,
	type RecycleBinSettings,
	type RequestSettings,
	type SearchSettings,
	type TaskSettings
} from './settings-forms.js';

const search: SearchSettings = {
	minimumSeeders: 1,
	missingRunLimit: 10,
	missingSearchDelayMs: 1000,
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

const recycleBin: RecycleBinSettings = {
	path: '',
	retentionDays: 7,
	cleanupIntervalHours: 24,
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
			searchChanges({ minimumSeeders: 3, missingRunLimit: 5, missingSearchDelayMs: 250 }, settings)
		).toEqual({
			missingRunLimit: 5,
			missingSearchDelayMs: 250
		});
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

describe('recycleBinChanges', () => {
	it('sends changed fields only and skips overridden fields', () => {
		expect(recycleBinChanges(recycleBinDraftOf(recycleBin), recycleBin)).toEqual({});
		const settings = { ...recycleBin, overridden: ['path'] };
		expect(
			recycleBinChanges({ path: '/data/bin', retentionDays: 14, cleanupIntervalHours: 6 }, settings)
		).toEqual({ retentionDays: 14, cleanupIntervalHours: 6 });
	});
});
