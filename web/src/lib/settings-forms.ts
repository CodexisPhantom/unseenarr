import type { components } from './api/schema.js';

export type SearchSettings = components['schemas']['SearchSettings'];
export type DownloadSettings = components['schemas']['DownloadSettings'];
export type TaskSettings = components['schemas']['TaskSettings'];
export type RequestSettings = components['schemas']['RequestSettings'];
export type ImportSettings = components['schemas']['ImportSettings'];
export type RetentionSettings = components['schemas']['RetentionSettings'];
export type AiSettings = components['schemas']['AiSettings'];

export type NumberInput = number | null;

export const EMPTY_NUMBER_MESSAGE = 'Enter a number.';

/** Errors for number inputs that are empty or not finite. */
export function numberFieldErrors<K extends string>(
	values: Record<K, number | null | undefined>,
	fields: readonly K[]
): Partial<Record<K, string>> {
	const errors: Partial<Record<K, string>> = {};
	for (const field of fields) {
		const value = values[field];
		if (typeof value !== 'number' || !Number.isFinite(value)) {
			errors[field] = EMPTY_NUMBER_MESSAGE;
		}
	}
	return errors;
}

/**
 * Replaces the draft with the next settings snapshot unless the draft still
 * has unsaved edits against the previous snapshot.
 */
export function syncDraft<TDraft, TSettings>(
	draft: TDraft,
	previous: TSettings | null,
	next: TSettings,
	draftOf: (settings: TSettings) => TDraft,
	changes: (draft: TDraft, settings: TSettings) => object
): TDraft {
	if (previous && Object.keys(changes(draft, previous)).length > 0) {
		return draft;
	}
	return draftOf(next);
}

export interface SearchDraft {
	minimumSeeders: NumberInput;
	missingRunLimit: NumberInput;
	missingSearchDelayMs: NumberInput;
	rankAutomaticIndexers: boolean;
}

export const SEARCH_NUMBER_FIELDS = [
	'minimumSeeders',
	'missingRunLimit',
	'missingSearchDelayMs'
] as const;

export function searchDraftOf(settings: SearchSettings): SearchDraft {
	return {
		minimumSeeders: settings.minimumSeeders,
		missingRunLimit: settings.missingRunLimit,
		missingSearchDelayMs: settings.missingSearchDelayMs,
		rankAutomaticIndexers: settings.rankAutomaticIndexers
	};
}

/** Only the changed fields, leaving out fields that the environment sets. */
export function searchChanges(draft: SearchDraft, settings: SearchSettings) {
	const body: {
		minimumSeeders?: number;
		missingRunLimit?: number;
		missingSearchDelayMs?: number;
		rankAutomaticIndexers?: boolean;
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
	if (
		draft.rankAutomaticIndexers !== settings.rankAutomaticIndexers &&
		!settings.overridden.includes('rankAutomaticIndexers')
	) {
		body.rankAutomaticIndexers = draft.rankAutomaticIndexers;
	}
	return body;
}

export interface DownloadDraft {
	stalledTimeoutMinutes: NumberInput;
	compatRefreshIntervalSeconds: NumberInput;
}

export const DOWNLOAD_NUMBER_FIELDS = [
	'stalledTimeoutMinutes',
	'compatRefreshIntervalSeconds'
] as const;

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
	rssSyncIntervalMinutes: NumberInput;
	missingSearchIntervalHours: NumberInput;
	metadataRefreshIntervalHours: NumberInput;
	subtitleSearchIntervalHours: NumberInput;
	diskScanIntervalHours: NumberInput;
	requestsExpireIntervalHours: NumberInput;
	trashSyncIntervalHours: NumberInput;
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

export const TASK_NUMBER_FIELDS = [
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
		const value = draft[field];
		if (changedNumber(value, settings[field]) && !settings.overridden.includes(field)) {
			body[field] = value;
		}
	}
	return body;
}

export interface RequestDraft {
	maxOpenPerUser: NumberInput;
	expiryDays: NumberInput;
}

export const REQUEST_NUMBER_FIELDS = ['maxOpenPerUser', 'expiryDays'] as const;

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
	requestTimeoutSeconds: NumberInput;
}

export const IMPORT_NUMBER_FIELDS = ['requestTimeoutSeconds'] as const;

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

export interface RetentionDraft {
	auditLogRetentionDays: NumberInput;
	historyRetentionDays: NumberInput;
	indexerHistoryRetentionDays: NumberInput;
	chatRetentionDays: NumberInput;
	eventsRetentionDays: NumberInput;
	ruleRunRetentionDays: NumberInput;
}

export const RETENTION_NUMBER_FIELDS = [
	'auditLogRetentionDays',
	'historyRetentionDays',
	'indexerHistoryRetentionDays',
	'chatRetentionDays',
	'eventsRetentionDays',
	'ruleRunRetentionDays'
] as const;

export function retentionDraftOf(settings: RetentionSettings): RetentionDraft {
	return {
		auditLogRetentionDays: settings.auditLogRetentionDays,
		historyRetentionDays: settings.historyRetentionDays,
		indexerHistoryRetentionDays: settings.indexerHistoryRetentionDays,
		chatRetentionDays: settings.chatRetentionDays,
		eventsRetentionDays: settings.eventsRetentionDays,
		ruleRunRetentionDays: settings.ruleRunRetentionDays
	};
}

/** Only the changed fields, leaving out fields that the environment sets. */
export function retentionChanges(draft: RetentionDraft, settings: RetentionSettings) {
	const body: {
		auditLogRetentionDays?: number;
		historyRetentionDays?: number;
		indexerHistoryRetentionDays?: number;
		chatRetentionDays?: number;
		eventsRetentionDays?: number;
		ruleRunRetentionDays?: number;
	} = {};
	for (const field of RETENTION_NUMBER_FIELDS) {
		const value = draft[field];
		if (changedNumber(value, settings[field]) && !settings.overridden.includes(field)) {
			body[field] = value;
		}
	}
	return body;
}

export interface AiDraft {
	dailyTokenCap: NumberInput;
	providerTimeoutSeconds: NumberInput;
	maxToolIterations: NumberInput;
	maxToolCallsPerTurn: NumberInput;
	maxTokensPerTurn: NumberInput;
}

export const AI_NUMBER_FIELDS = [
	'dailyTokenCap',
	'providerTimeoutSeconds',
	'maxToolIterations',
	'maxToolCallsPerTurn',
	'maxTokensPerTurn'
] as const;

export function aiDraftOf(settings: AiSettings): AiDraft {
	return {
		dailyTokenCap: settings.dailyTokenCap,
		providerTimeoutSeconds: settings.providerTimeoutSeconds,
		maxToolIterations: settings.maxToolIterations,
		maxToolCallsPerTurn: settings.maxToolCallsPerTurn,
		maxTokensPerTurn: settings.maxTokensPerTurn
	};
}

/** Only the changed fields, leaving out fields that the environment sets. */
export function aiChanges(draft: AiDraft, settings: AiSettings) {
	const body: {
		dailyTokenCap?: number;
		providerTimeoutSeconds?: number;
		maxToolIterations?: number;
		maxToolCallsPerTurn?: number;
		maxTokensPerTurn?: number;
	} = {};
	for (const field of AI_NUMBER_FIELDS) {
		const value = draft[field];
		if (changedNumber(value, settings[field]) && !settings.overridden.includes(field)) {
			body[field] = value;
		}
	}
	return body;
}

/** An emptied number input binds as `null`: it is not a change. */
export function changedNumber(value: unknown, saved: number): value is number {
	return typeof value === 'number' && Number.isFinite(value) && value !== saved;
}
