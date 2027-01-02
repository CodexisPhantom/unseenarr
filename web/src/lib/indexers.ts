import type { components } from './api/schema.js';

export type Indexer = components['schemas']['Indexer'];
export type IndexerTestResult = components['schemas']['IndexerTestResult'];
export type IndexerStatistics = components['schemas']['IndexerStatistics'];
export type IndexerStat = components['schemas']['IndexerStat'];
export type IndexerLimitUse = components['schemas']['LimitUse'];
export type IndexerKind = 'torznab' | 'newznab';
export type LimitPeriod = 'hour' | 'day';
export type SeedRule = 'either' | 'both';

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
    if (rounded < 1000) return `${rounded} ms`;
  }
  return `${Math.round(milliseconds / 100) / 10} s`;
}

/** Query and grab counts for one limit window, with each configured limit. */
export function formatLimitUse(use: IndexerLimitUse): string {
  const queries = `${use.queries} ${use.queries === 1 ? 'query' : 'queries'}${
    use.queryLimit > 0 ? ` (${use.queryLimit}/${use.queryPeriod})` : ''
  }`;
  const grabs = `${use.grabs} ${use.grabs === 1 ? 'grab' : 'grabs'}${
    use.grabLimit > 0 ? ` (${use.grabLimit}/${use.grabPeriod})` : ''
  }`;
  return `${queries}, ${grabs}`;
}

export const INDEXER_KINDS: readonly { value: IndexerKind; label: string }[] = [
  { value: 'torznab', label: 'Torznab' },
  { value: 'newznab', label: 'Newznab' }
];

export const INDEXER_LIMIT_PERIODS: readonly { value: LimitPeriod; label: string }[] = [
  { value: 'hour', label: 'Per hour' },
  { value: 'day', label: 'Per day' }
];

export const SEED_RULES: readonly { value: SeedRule; label: string }[] = [
  { value: 'both', label: 'Both ratio and time' },
  { value: 'either', label: 'Either ratio or time' }
];

export function isSeedRule(value: string): value is SeedRule {
  return value === 'either' || value === 'both';
}

export function isLimitPeriod(value: string): value is LimitPeriod {
  return value === 'hour' || value === 'day';
}

export function limitPeriodLabel(period: string): string {
  return period === 'hour' ? 'Per hour' : 'Per day';
}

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
  /** Maximum queries per period. 0 means no limit. */
  queryLimit: number | null;
  /** The window the query limit counts over. */
  queryLimitPeriod: LimitPeriod;
  /** Maximum grabs per period. 0 means no limit. */
  grabLimit: number | null;
  /** The window the grab limit counts over. */
  grabLimitPeriod: LimitPeriod;
  /** Request timeout in seconds, 1 to 300. */
  requestTimeoutSeconds: number | null;
  /** Releases below this many seeders are rejected. Null keeps the search setting. */
  minimumSeeders: number | null;
  /** Stop seeding at this ratio. Null keeps the download client's global rule. */
  seedRatio: number | null;
  /** Stop seeding after this many minutes. Null keeps the client's global rule. */
  seedTimeMinutes: number | null;
  /** Seed time for season packs in minutes. Null falls back to `seedTimeMinutes`. */
  seasonPackSeedTimeMinutes: number | null;
  /** How a seeding obligation combines the ratio and seed time minimums. */
  seedRule: SeedRule;
  /** Add a magnet link when a release has both a magnet and a torrent file. */
  preferMagnet: boolean;
  enabled: boolean;
  /** Fetch releases from this indexer during RSS sync. */
  enableRss: boolean;
  /** Search this indexer for missing titles, new adds and failed downloads. */
  enableAutomaticSearch: boolean;
  /** Show this indexer's releases in manual search. */
  enableInteractiveSearch: boolean;
  /** Use this indexer as a target for cross-seeding. */
  enableCrossSeed: boolean;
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
    queryLimit: indexer?.queryLimit ?? 0,
    queryLimitPeriod:
      indexer && isLimitPeriod(indexer.queryLimitPeriod) ? indexer.queryLimitPeriod : 'day',
    grabLimit: indexer?.grabLimit ?? 0,
    grabLimitPeriod:
      indexer && isLimitPeriod(indexer.grabLimitPeriod) ? indexer.grabLimitPeriod : 'day',
    requestTimeoutSeconds: indexer?.requestTimeoutSeconds ?? 30,
    minimumSeeders: indexer?.minimumSeeders ?? null,
    seedRatio: indexer?.seedRatio ?? null,
    seedTimeMinutes: indexer?.seedTimeMinutes ?? null,
    seasonPackSeedTimeMinutes: indexer?.seasonPackSeedTimeMinutes ?? null,
    seedRule: indexer && isSeedRule(indexer.seedRule) ? indexer.seedRule : 'both',
    preferMagnet: indexer?.preferMagnet ?? true,
    enabled: indexer?.enabled ?? true,
    enableRss: indexer?.enableRss ?? true,
    enableAutomaticSearch: indexer?.enableAutomaticSearch ?? true,
    enableInteractiveSearch: indexer?.enableInteractiveSearch ?? true,
    enableCrossSeed: indexer?.kind === 'newznab' ? false : (indexer?.enableCrossSeed ?? false)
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

function validLimit(value: number | null): value is number {
  return value !== null && Number.isInteger(value) && value >= 0 && value <= 1_000_000;
}

function validRequestTimeoutSeconds(value: number | null): value is number {
  return value !== null && Number.isInteger(value) && value >= 1 && value <= 300;
}
const MAX_WHOLE_NUMBER = 2_147_483_647;

function validOptionalWholeNumber(value: number | null): boolean {
  return value === null || (Number.isInteger(value) && value >= 0 && value <= MAX_WHOLE_NUMBER);
}

function validOptionalRatio(value: number | null): boolean {
  return value === null || (Number.isFinite(value) && value >= 0);
}

/** Why the seed goal fields cannot be saved, or an empty string. */
function seedGoalProblem(draft: Draft): string {
  if (!isSeedRule(draft.seedRule)) {
    return 'Seed obligation rule is both or either.';
  }
  if (!validOptionalWholeNumber(draft.minimumSeeders)) {
    return 'Minimum seeders is a whole number from 0 to 2147483647, or empty.';
  }
  if (!validOptionalRatio(draft.seedRatio)) {
    return 'Seed ratio is a number of 0 or more, or empty.';
  }
  if (!validOptionalWholeNumber(draft.seedTimeMinutes)) {
    return 'Seed time is a whole number of minutes from 0 to 2147483647, or empty.';
  }
  if (!validOptionalWholeNumber(draft.seasonPackSeedTimeMinutes)) {
    return 'Season pack seed time is a whole number of minutes from 0 to 2147483647, or empty.';
  }
  return '';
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
  if (!validLimit(draft.queryLimit)) {
    return 'Query limit is a whole number from 0 to 1000000.';
  }
  if (!validLimit(draft.grabLimit)) {
    return 'Grab limit is a whole number from 0 to 1000000.';
  }
  if (!validRequestTimeoutSeconds(draft.requestTimeoutSeconds)) {
    return 'Request timeout is a whole number of seconds from 1 to 300.';
  }
  const goalProblem = seedGoalProblem(draft);
  if (goalProblem) return goalProblem;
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
  const queryLimit = draft.queryLimit;
  const grabLimit = draft.grabLimit;
  const requestTimeoutSeconds = draft.requestTimeoutSeconds;
  if (!validPriority(priority)) {
    throw new Error('Priority is a whole number from 1 to 50.');
  }
  if (!validMinimumDelaySeconds(minimumDelaySeconds)) {
    throw new Error('Minimum delay is a whole number of seconds from 0 to 86400.');
  }
  if (!validLimit(queryLimit)) {
    throw new Error('Query limit is a whole number from 0 to 1000000.');
  }
  if (!validLimit(grabLimit)) {
    throw new Error('Grab limit is a whole number from 0 to 1000000.');
  }
  if (!validRequestTimeoutSeconds(requestTimeoutSeconds)) {
    throw new Error('Request timeout is a whole number of seconds from 1 to 300.');
  }
  const goalProblem = seedGoalProblem(draft);
  if (goalProblem) throw new Error(goalProblem);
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
    queryLimit,
    queryLimitPeriod: draft.queryLimitPeriod,
    grabLimit,
    grabLimitPeriod: draft.grabLimitPeriod,
    requestTimeoutSeconds,
    minimumSeeders: draft.minimumSeeders,
    seedRatio: draft.seedRatio,
    seedTimeMinutes: draft.seedTimeMinutes,
    seasonPackSeedTimeMinutes: draft.seasonPackSeedTimeMinutes,
    seedRule: draft.seedRule,
    preferMagnet: draft.preferMagnet,
    enabled: draft.enabled,
    enableRss: draft.enableRss,
    enableAutomaticSearch: draft.enableAutomaticSearch,
    enableInteractiveSearch: draft.enableInteractiveSearch,
    enableCrossSeed: draft.enableCrossSeed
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
