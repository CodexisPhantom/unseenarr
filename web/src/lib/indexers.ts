import type { components } from './api/schema.js';

export type Indexer = components['schemas']['Indexer'];
export type IndexerTestResult = components['schemas']['IndexerTestResult'];
export type IndexerStatistics = components['schemas']['IndexerStatistics'];
export type IndexerStat = components['schemas']['IndexerStat'];
export type IndexerLimitUse = components['schemas']['LimitUse'];
export type IndexerKind = 'torznab' | 'newznab';

export const INDEXER_PERIODS = [
  { value: 'hour', label: 'Last hour' },
  { value: 'day', label: 'Last 24 hours' },
  { value: 'week', label: 'Last 7 days' },
  { value: 'month', label: 'Last 30 days' },
  { value: 'all', label: 'All time' }
] as const;

export type IndexerPeriod = (typeof INDEXER_PERIODS)[number]['value'];

/** One line for an average answer time: milliseconds below a second. */
export function formatAnswerMs(milliseconds: number): string {
  if (!Number.isFinite(milliseconds) || milliseconds <= 0) return '0 ms';
  if (milliseconds < 1000) {
    const rounded = Math.round(milliseconds * 10) / 10;
    return `${rounded} ms`;
  }
  return `${Math.round(milliseconds / 100) / 10} s`;
}

/** Query and grab counts for one limit window. */
export function formatLimitUse(use: IndexerLimitUse): string {
  const queries = `${use.queries} ${use.queries === 1 ? 'query' : 'queries'}`;
  const grabs = `${use.grabs} ${use.grabs === 1 ? 'grab' : 'grabs'}`;
  return `${queries}, ${grabs}`;
}

export const INDEXER_KINDS: readonly { value: IndexerKind; label: string }[] = [
  { value: 'torznab', label: 'Torznab' },
  { value: 'newznab', label: 'Newznab' }
];

export function isIndexerKind(value: string): value is IndexerKind {
  return value === 'torznab' || value === 'newznab';
}

export function indexerKindLabel(kind: string): string {
  if (kind === 'newznab') return 'Newznab';
  if (kind === 'torznab') return 'Torznab';
  return kind;
}

export function indexerUrlPlaceholder(kind: IndexerKind): string {
  return kind === 'newznab' ? 'https://api.nzbgeek.info/api' : 'http://prowlarr:9696/1/api';
}

export interface Draft {
  name: string;
  kind: IndexerKind;
  url: string;
  /** Empty keeps the stored API key when editing. */
  apiKey: string;
  /** Torznab or Newznab category ids, separated by commas or spaces. */
  categories: string;
  /** Torznab category ids for shows. Empty: TV search uses `categories`. */
  tvCategories: string;
  /** Tag ids. Empty: the indexer serves every movie and show. */
  tags: number[];
  priority: number | null;
  /** The proxy for this indexer's traffic. Null connects directly. */
  proxyId: number | null;
  /** Minimum seconds between requests to this indexer (and floor on the back-off wait). */
  minimumDelaySeconds: number | null;
  enabled: boolean;
  /** Fetch releases from this indexer during RSS sync. */
  enableRss: boolean;
  /** Search this indexer for missing titles, new adds and failed downloads. */
  enableAutomaticSearch: boolean;
  /** Show this indexer's releases in manual search. */
  enableInteractiveSearch: boolean;
}

/** The form values for a new indexer, or for the indexer being edited. */
export function draftOf(indexer: Indexer | null): Draft {
  return {
    name: indexer?.name ?? '',
    kind: indexer && isIndexerKind(indexer.kind) ? indexer.kind : 'torznab',
    url: indexer?.url ?? '',
    apiKey: '',
    categories: indexer?.categories.join(', ') ?? '2000',
    tvCategories: indexer?.tvCategories.join(', ') ?? '',
    tags: [...(indexer?.tags ?? [])],
    priority: indexer?.priority ?? 25,
    proxyId: indexer?.proxyId ?? null,
    minimumDelaySeconds: indexer?.minimumDelaySeconds ?? 0,
    enabled: indexer?.enabled ?? true,
    enableRss: indexer?.enableRss ?? true,
    enableAutomaticSearch: indexer?.enableAutomaticSearch ?? true,
    enableInteractiveSearch: indexer?.enableInteractiveSearch ?? true
  };
}

/** The category ids in the text, or undefined when an entry is not a whole number. */
export function parseCategories(text: string): number[] | undefined {
  const entries = text.split(/[\s,]+/).filter(Boolean);
  if (!entries.every((entry) => /^\d+$/.test(entry))) return undefined;
  return entries.map(Number);
}

function validPriority(priority: number | null): priority is number {
  return priority !== null && Number.isInteger(priority) && priority >= 1 && priority <= 50;
}

function validMinimumDelaySeconds(value: number | null): value is number {
  return value !== null && Number.isInteger(value) && value >= 0 && value <= 86400;
}

/** Why the form cannot be saved, or an empty string. */
export function draftProblem(draft: Draft, editing: boolean): string {
  if (!isIndexerKind(draft.kind)) {
    return 'Choose Torznab or Newznab.';
  }
  if (parseCategories(draft.categories) === undefined) {
    return 'Categories are whole numbers separated by commas, for example 2000, 2040.';
  }
  if (parseCategories(draft.tvCategories) === undefined) {
    return 'TV categories are whole numbers separated by commas, for example 5000.';
  }
  if (!validPriority(draft.priority)) {
    return 'Priority is a whole number from 1 to 50.';
  }
  if (!validMinimumDelaySeconds(draft.minimumDelaySeconds)) {
    return 'Minimum delay is a whole number of seconds from 0 to 86400.';
  }
  if (!editing && draft.apiKey.trim() === '') return 'Enter the API key.';
  return '';
}

/**
 * The request body for an update. The API key is left out when it is empty,
 * which keeps the stored key on an edit. Requires `draftProblem` to report no
 * problem and throws when the priority or minimum delay is invalid.
 */
export function requestBody(draft: Draft) {
  const priority = draft.priority;
  const minimumDelaySeconds = draft.minimumDelaySeconds;
  if (!validPriority(priority)) {
    throw new Error('Priority is a whole number from 1 to 50.');
  }
  if (!validMinimumDelaySeconds(minimumDelaySeconds)) {
    throw new Error('Minimum delay is a whole number of seconds from 0 to 86400.');
  }
  const apiKey = draft.apiKey.trim();
  return {
    name: draft.name.trim(),
    url: draft.url.trim(),
    apiKey: apiKey ? apiKey : undefined,
    categories: parseCategories(draft.categories) ?? [],
    tvCategories: parseCategories(draft.tvCategories) ?? [],
    tags: draft.tags,
    priority,
    proxyId: draft.proxyId,
    minimumDelaySeconds,
    enabled: draft.enabled,
    enableRss: draft.enableRss,
    enableAutomaticSearch: draft.enableAutomaticSearch,
    enableInteractiveSearch: draft.enableInteractiveSearch
  };
}

/** The request body for creating an indexer, including kind and API key. */
export function createRequestBody(draft: Draft) {
  return {
    ...requestBody(draft),
    kind: draft.kind,
    apiKey: draft.apiKey.trim()
  };
}

/** One line for what a passed test learned. */
export function testSummary(result: IndexerTestResult): string {
  const searches = [
    result.movieSearch && 'movie search',
    result.tvSearch && 'TV search',
    result.textSearch && 'text search',
    result.imdbId && 'IMDb id',
    result.tmdbId && 'TMDB id',
    result.tvdbId && 'TVDB id'
  ].filter(Boolean);
  const count = result.categories.length;
  return `Connected. ${searches.length ? searches.join(', ') : 'No search mode'}; ${count} ${
    count === 1 ? 'category' : 'categories'
  }.`;
}
