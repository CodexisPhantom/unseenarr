import type { components } from './api/schema.js';

export type IndexerApp = components['schemas']['IndexerApp'];
export type NewIndexerApp = components['schemas']['NewIndexerApp'];
export type IndexerAppPatch = components['schemas']['IndexerAppPatch'];
export type IndexerSyncSettings = components['schemas']['IndexerSyncSettings'];
export type SyncReport = components['schemas']['SyncReport'];
export type BulkSyncReport = components['schemas']['BulkSyncReport'];
export type TakeoverPreview = components['schemas']['TakeoverPreview'];
export type TakeoverCandidate = components['schemas']['TakeoverCandidate'];
export type TakeoverRequest = components['schemas']['TakeoverRequest'];
export type TakeoverReport = components['schemas']['TakeoverReport'];

export type AppKind =
  | 'radarr'
  | 'sonarr'
  | 'lidarr'
  | 'readarr'
  | 'whisparr'
  | 'mylar3'
  | 'lazylibrarian';
export type SyncLevel = 'off' | 'add_remove' | 'full';

export const APP_KINDS: readonly { value: AppKind; label: string; defaultCategories: number[] }[] = [
  {
    value: 'radarr',
    label: 'Radarr',
    defaultCategories: [2000, 2010, 2020, 2030, 2040, 2045, 2050, 2060, 2070, 2080, 2090]
  },
  {
    value: 'sonarr',
    label: 'Sonarr',
    defaultCategories: [5000, 5010, 5020, 5030, 5040, 5045, 5050, 5070, 5090]
  },
  {
    value: 'lidarr',
    label: 'Lidarr',
    defaultCategories: [3000, 3010, 3030, 3040, 3050, 3060]
  },
  {
    value: 'readarr',
    label: 'Readarr',
    defaultCategories: [3030, 7000, 7010, 7020, 7030, 7040, 7050, 7060]
  },
  {
    value: 'whisparr',
    label: 'Whisparr',
    defaultCategories: [6000, 6010, 6020, 6030, 6040, 6045, 6050, 6070, 6080, 6090]
  },
  {
    value: 'mylar3',
    label: 'Mylar3',
    defaultCategories: [7030]
  },
  {
    value: 'lazylibrarian',
    label: 'LazyLibrarian',
    defaultCategories: [3030, 7000, 7010, 7020, 7030, 7040, 7050, 7060]
  }
];

export const SYNC_LEVELS: readonly { value: SyncLevel; label: string }[] = [
  { value: 'off', label: 'Off' },
  { value: 'add_remove', label: 'Add and remove only' },
  { value: 'full', label: 'Full' }
];

export function isAppKind(value: string): value is AppKind {
  return APP_KINDS.some((kind) => kind.value === value);
}

export function appKindLabel(kind: string): string {
  return APP_KINDS.find((candidate) => candidate.value === kind)?.label ?? kind;
}

export function defaultCategories(kind: AppKind): number[] {
  return [...(APP_KINDS.find((candidate) => candidate.value === kind)?.defaultCategories ?? [])];
}

export function isSyncLevel(value: string): value is SyncLevel {
  return SYNC_LEVELS.some((level) => level.value === value);
}

export function syncLevelLabel(level: string): string {
  return SYNC_LEVELS.find((candidate) => candidate.value === level)?.label ?? level;
}

/** Category ids in a comma or space separated list, or undefined when an entry is not a number. */
export function parseCategories(text: string): number[] | undefined {
  const entries = text.split(/[\s,]+/).filter(Boolean);
  if (!entries.every((entry) => /^\d+$/.test(entry))) return undefined;
  const ids = entries.map(Number);
  return [...new Set(ids)];
}

export function formatCategories(categories: readonly number[]): string {
  return categories.join(', ');
}

export interface AppDraft {
  name: string;
  kind: AppKind;
  url: string;
  apiKey: string;
  categories: string;
  tags: number[];
  syncLevel: SyncLevel;
}

export function appDraftOf(app: IndexerApp | null): AppDraft {
  const kind = app && isAppKind(app.kind) ? app.kind : 'radarr';
  return {
    name: app?.name ?? '',
    kind,
    url: app?.url ?? '',
    apiKey: '',
    categories: app ? formatCategories(app.categories) : formatCategories(defaultCategories(kind)),
    tags: [...(app?.tags ?? [])],
    syncLevel: app && isSyncLevel(app.syncLevel) ? app.syncLevel : 'off'
  };
}

/** Field errors for the app form, keyed by field. */
export function appErrors(draft: AppDraft, app: IndexerApp | null = null): Record<string, string> {
  const errors: Record<string, string> = {};
  if (draft.name.trim() === '') errors.name = 'Enter a name.';
  if (!isAppKind(draft.kind)) errors.kind = 'Choose an app kind.';
  if (draft.url.trim() === '') {
    errors.url = 'Enter the URL.';
  } else if (app && draft.url.trim() !== app.url.trim() && draft.apiKey.trim() === '') {
    errors.apiKey = 'Enter the API key again to change the URL.';
  }
  if (!app && draft.apiKey.trim() === '') errors.apiKey = 'Enter the API key.';
  if (parseCategories(draft.categories) === undefined) {
    errors.categories = 'Use whole category ids separated by commas.';
  }
  if (!isSyncLevel(draft.syncLevel)) errors.syncLevel = 'Choose a sync level.';
  return errors;
}

export function appFormProblem(draft: AppDraft, app: IndexerApp | null = null): string {
  return Object.values(appErrors(draft, app))[0] ?? '';
}

/** The body for a new app entry. */
export function newAppBody(draft: AppDraft): NewIndexerApp {
  return {
    kind: draft.kind,
    name: draft.name.trim(),
    url: draft.url.trim(),
    apiKey: draft.apiKey.trim(),
    categories: parseCategories(draft.categories) ?? defaultCategories(draft.kind),
    tags: [...draft.tags],
    syncLevel: draft.syncLevel
  };
}

/** The body for an app edit. An empty key keeps the stored key. */
export function appPatchBody(draft: AppDraft): IndexerAppPatch {
  const apiKey = draft.apiKey.trim();
  return {
    name: draft.name.trim(),
    url: draft.url.trim(),
    categories: parseCategories(draft.categories) ?? [],
    tags: [...draft.tags],
    syncLevel: draft.syncLevel,
    ...(apiKey ? { apiKey } : {})
  };
}

export interface ProfileDraft {
  enableRss: boolean;
  enableAutomaticSearch: boolean;
  enableInteractiveSearch: boolean;
  /** Null leaves the field of an existing feed alone. */
  minimumSeeders: number | null;
}

export const MAX_MINIMUM_SEEDERS = 1_000_000;

export function profileDraftOf(settings: IndexerSyncSettings): ProfileDraft {
  return {
    enableRss: settings.enableRss,
    enableAutomaticSearch: settings.enableAutomaticSearch,
    enableInteractiveSearch: settings.enableInteractiveSearch,
    minimumSeeders: settings.minimumSeeders ?? null
  };
}

/** Errors for the sync profile form. */
export function profileErrors(draft: ProfileDraft): Record<string, string> {
  const errors: Record<string, string> = {};
  const value = draft.minimumSeeders;
  if (
    value !== null &&
    (typeof value !== 'number' ||
      !Number.isInteger(value) ||
      value < 0 ||
      value > MAX_MINIMUM_SEEDERS)
  ) {
    errors.minimumSeeders = `Enter a whole number from 0 to ${MAX_MINIMUM_SEEDERS}, or leave it empty.`;
  }
  return errors;
}

/** Only the changed settings fields, leaving out fields the environment sets. */
export function profileChanges(
  draft: ProfileDraft,
  settings: IndexerSyncSettings
): components['schemas']['IndexerSyncSettingsPatch'] {
  const body: components['schemas']['IndexerSyncSettingsPatch'] = {};
  if (draft.enableRss !== settings.enableRss && !settings.overridden.includes('enableRss')) {
    body.enableRss = draft.enableRss;
  }
  if (
    draft.enableAutomaticSearch !== settings.enableAutomaticSearch &&
    !settings.overridden.includes('enableAutomaticSearch')
  ) {
    body.enableAutomaticSearch = draft.enableAutomaticSearch;
  }
  if (
    draft.enableInteractiveSearch !== settings.enableInteractiveSearch &&
    !settings.overridden.includes('enableInteractiveSearch')
  ) {
    body.enableInteractiveSearch = draft.enableInteractiveSearch;
  }
  const value = draft.minimumSeeders;
  if (
    (value === null || Number.isFinite(value)) &&
    value !== (settings.minimumSeeders ?? null) &&
    !settings.overridden.includes('minimumSeeders')
  ) {
    body.minimumSeeders = value;
  }
  return body;
}

/** One line for a sync report. */
export function syncReportText(report: SyncReport): string {
  const parts: string[] = [];
  const labels: [number, string, string][] = [
    [report.created, 'added', 'added'],
    [report.updated, 'updated', 'updated'],
    [report.removed, 'removed', 'removed'],
    [report.unchanged, 'unchanged', 'unchanged']
  ];
  for (const [count, singular, plural] of labels) {
    if (count > 0) parts.push(`${count} ${count === 1 ? singular : plural}`);
  }
  const summary = parts.length > 0 ? parts.join(', ') : 'No feeds changed';
  const notes = report.notes.length > 0 ? ` ${report.notes.join(' ')}` : '';
  return `${summary}.${notes}`;
}

export interface SyncResultRow {
  appId: number;
  ok: boolean;
  text: string;
}

/** One result row per app in a bulk sync answer. */
export function bulkSyncResults(report: BulkSyncReport): SyncResultRow[] {
  return report.apps.map((app) => ({
    appId: app.appId,
    ok: app.ok,
    text: app.ok && app.report
      ? syncReportText(app.report)
      : app.error ?? 'The sync failed.'
  }));
}

/** A stable selection id for a takeover candidate in any app kind. */
export function takeoverCandidateId(candidate: TakeoverCandidate): string {
  return candidate.appIndexerKey ?? String(candidate.appIndexerId);
}

/** The takeover request body for the selected candidate ids. */
export function takeoverRequestBody(
  candidates: readonly TakeoverCandidate[],
  selected: readonly string[]
): TakeoverRequest {
  const chosen = candidates.filter((candidate) =>
    selected.includes(takeoverCandidateId(candidate))
  );
  const keys = chosen
    .map((candidate) => candidate.appIndexerKey)
    .filter((key): key is string => Boolean(key));
  if (keys.length > 0) return { appIndexerKeys: keys };
  return { appIndexerIds: chosen.map((candidate) => candidate.appIndexerId) };
}

/** One line after a takeover. */
export function takeoverText(report: TakeoverReport): string {
  const count = report.takenOver;
  const names = report.names.length > 0 ? ` ${report.names.join(', ')}.` : '';
  const failures = report.errors?.length ? ` Failed: ${report.errors.join(' ')}` : '';
  const notes = report.notes.length > 0 ? ` ${report.notes.join(' ')}` : '';
  return `Took over ${count} ${count === 1 ? 'feed' : 'feeds'}.${names}${failures}${notes}`;
}
