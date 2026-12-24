import type { components } from './api/schema.js';

export type SearchSettings = components['schemas']['SearchSettings'];
export type DownloadSettings = components['schemas']['DownloadSettings'];
export type TaskSettings = components['schemas']['TaskSettings'];
export type RequestSettings = components['schemas']['RequestSettings'];
export type ImportSettings = components['schemas']['ImportSettings'];
export type RecycleBinSettings = components['schemas']['RecycleBinSettings'];

export interface SearchDraft {
	minimumSeeders: number;
	missingRunLimit: number;
	missingSearchDelayMs: number;
}

export function searchDraftOf(settings: SearchSettings): SearchDraft {
	return {
		minimumSeeders: settings.minimumSeeders,
		missingRunLimit: settings.missingRunLimit,
		missingSearchDelayMs: settings.missingSearchDelayMs
	};
}

/** Only the changed fields, leaving out fields that the environment sets. */
export function searchChanges(draft: SearchDraft, settings: SearchSettings) {
	const body: {
		minimumSeeders?: number;
		missingRunLimit?: number;
		missingSearchDelayMs?: number;
	} = {};
	if (
		changedNumber(draft.minimumSeeders, settings.minimumSeeders) &&
		!settings.overridden.includes('minimumSeeders')
	) {
		body.minimumSeeders = draft.minimumSeeders;
	}
	if (
		changedNumber(draft.missingRunLimit, settings.missingRunLimit) &&
		!settings.overridden.includes('missingRunLimit')
	) {
		body.missingRunLimit = draft.missingRunLimit;
	}
	if (
		changedNumber(draft.missingSearchDelayMs, settings.missingSearchDelayMs) &&
		!settings.overridden.includes('missingSearchDelayMs')
	) {
		body.missingSearchDelayMs = draft.missingSearchDelayMs;
	}
	return body;
}

export interface DownloadDraft {
	stalledTimeoutMinutes: number;
	compatRefreshIntervalSeconds: number;
}

export function downloadDraftOf(settings: DownloadSettings): DownloadDraft {
	return {
		stalledTimeoutMinutes: settings.stalledTimeoutMinutes,
		compatRefreshIntervalSeconds: settings.compatRefreshIntervalSeconds
	};
}

/** Only the changed fields, leaving out fields that the environment sets. */
export function downloadChanges(draft: DownloadDraft, settings: DownloadSettings) {
	const body: {
		stalledTimeoutMinutes?: number;
		compatRefreshIntervalSeconds?: number;
	} = {};
	if (
		changedNumber(draft.stalledTimeoutMinutes, settings.stalledTimeoutMinutes) &&
		!settings.overridden.includes('stalledTimeoutMinutes')
	) {
		body.stalledTimeoutMinutes = draft.stalledTimeoutMinutes;
	}
	if (
		changedNumber(draft.compatRefreshIntervalSeconds, settings.compatRefreshIntervalSeconds) &&
		!settings.overridden.includes('compatRefreshIntervalSeconds')
	) {
		body.compatRefreshIntervalSeconds = draft.compatRefreshIntervalSeconds;
	}
	return body;
}

export interface TaskDraft {
	paused: boolean;
	rssSyncIntervalMinutes: number;
	missingSearchIntervalHours: number;
	metadataRefreshIntervalHours: number;
	subtitleSearchIntervalHours: number;
	diskScanIntervalHours: number;
	requestsExpireIntervalHours: number;
	trashSyncIntervalHours: number;
}

export function taskDraftOf(settings: TaskSettings): TaskDraft {
	return {
		paused: settings.paused,
		rssSyncIntervalMinutes: settings.rssSyncIntervalMinutes,
		missingSearchIntervalHours: settings.missingSearchIntervalHours,
		metadataRefreshIntervalHours: settings.metadataRefreshIntervalHours,
		subtitleSearchIntervalHours: settings.subtitleSearchIntervalHours,
		diskScanIntervalHours: settings.diskScanIntervalHours,
		requestsExpireIntervalHours: settings.requestsExpireIntervalHours,
		trashSyncIntervalHours: settings.trashSyncIntervalHours
	};
}

const TASK_NUMBER_FIELDS = [
	'rssSyncIntervalMinutes',
	'missingSearchIntervalHours',
	'metadataRefreshIntervalHours',
	'subtitleSearchIntervalHours',
	'diskScanIntervalHours',
	'requestsExpireIntervalHours',
	'trashSyncIntervalHours'
] as const;

/** Only the changed fields, leaving out fields that the environment sets. */
export function taskChanges(draft: TaskDraft, settings: TaskSettings) {
	const body: Partial<TaskDraft> = {};
	if (draft.paused !== settings.paused && !settings.overridden.includes('paused')) {
		body.paused = draft.paused;
	}
	for (const field of TASK_NUMBER_FIELDS) {
		if (changedNumber(draft[field], settings[field]) && !settings.overridden.includes(field)) {
			body[field] = draft[field];
		}
	}
	return body;
}

export interface RequestDraft {
	maxOpenPerUser: number;
	expiryDays: number;
}

export function requestDraftOf(settings: RequestSettings): RequestDraft {
	return {
		maxOpenPerUser: settings.maxOpenPerUser,
		expiryDays: settings.expiryDays
	};
}

/** Only the changed fields, leaving out fields that the environment sets. */
export function requestChanges(draft: RequestDraft, settings: RequestSettings) {
	const body: { maxOpenPerUser?: number; expiryDays?: number } = {};
	if (
		changedNumber(draft.maxOpenPerUser, settings.maxOpenPerUser) &&
		!settings.overridden.includes('maxOpenPerUser')
	) {
		body.maxOpenPerUser = draft.maxOpenPerUser;
	}
	if (
		changedNumber(draft.expiryDays, settings.expiryDays) &&
		!settings.overridden.includes('expiryDays')
	) {
		body.expiryDays = draft.expiryDays;
	}
	return body;
}

export interface ImportDraft {
	useHardlinks: boolean;
	skipFreeSpaceCheck: boolean;
	extraFileExtensions: string;
	requestTimeoutSeconds: number;
}

export function importDraftOf(settings: ImportSettings): ImportDraft {
	return {
		useHardlinks: settings.useHardlinks,
		skipFreeSpaceCheck: settings.skipFreeSpaceCheck,
		extraFileExtensions: settings.extraFileExtensions,
		requestTimeoutSeconds: settings.requestTimeoutSeconds
	};
}

/** Only the changed fields, leaving out fields that the environment sets. */
export function importChanges(draft: ImportDraft, settings: ImportSettings) {
	const body: {
		useHardlinks?: boolean;
		skipFreeSpaceCheck?: boolean;
		extraFileExtensions?: string;
		requestTimeoutSeconds?: number;
	} = {};
	if (
		draft.useHardlinks !== settings.useHardlinks &&
		!settings.overridden.includes('useHardlinks')
	) {
		body.useHardlinks = draft.useHardlinks;
	}
	if (
		draft.skipFreeSpaceCheck !== settings.skipFreeSpaceCheck &&
		!settings.overridden.includes('skipFreeSpaceCheck')
	) {
		body.skipFreeSpaceCheck = draft.skipFreeSpaceCheck;
	}
	if (
		draft.extraFileExtensions !== settings.extraFileExtensions &&
		!settings.overridden.includes('extraFileExtensions')
	) {
		body.extraFileExtensions = draft.extraFileExtensions;
	}
	if (
		changedNumber(draft.requestTimeoutSeconds, settings.requestTimeoutSeconds) &&
		!settings.overridden.includes('requestTimeoutSeconds')
	) {
		body.requestTimeoutSeconds = draft.requestTimeoutSeconds;
	}
	return body;
}

export interface RecycleBinDraft {
	path: string;
	retentionDays: number;
	cleanupIntervalHours: number;
}

export function recycleBinDraftOf(settings: RecycleBinSettings): RecycleBinDraft {
	return {
		path: settings.path,
		retentionDays: settings.retentionDays,
		cleanupIntervalHours: settings.cleanupIntervalHours
	};
}

/** Only the changed fields, leaving out fields that the environment sets. */
export function recycleBinChanges(draft: RecycleBinDraft, settings: RecycleBinSettings) {
	const body: { path?: string; retentionDays?: number; cleanupIntervalHours?: number } = {};
	if (draft.path !== settings.path && !settings.overridden.includes('path')) {
		body.path = draft.path;
	}
	if (
		changedNumber(draft.retentionDays, settings.retentionDays) &&
		!settings.overridden.includes('retentionDays')
	) {
		body.retentionDays = draft.retentionDays;
	}
	if (
		changedNumber(draft.cleanupIntervalHours, settings.cleanupIntervalHours) &&
		!settings.overridden.includes('cleanupIntervalHours')
	) {
		body.cleanupIntervalHours = draft.cleanupIntervalHours;
	}
	return body;
}

/** An emptied number input binds as `null`: it is not a change. */
export function changedNumber(value: unknown, saved: number): value is number {
	return typeof value === 'number' && Number.isFinite(value) && value !== saved;
}
