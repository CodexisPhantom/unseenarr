import { describe, expect, it } from 'vite-plus/test';
import {
  createRequestBody,
  draftOf,
  draftProblem,
  formatAnswerMs,
  formatLimitUse,
  INDEXER_KINDS,
  INDEXER_LIMIT_PERIODS,
  INDEXER_PERIODS,
  indexerKindLabel,
  indexerUrlPlaceholder,
  isIndexerKind,
  isLimitPeriod,
  limitPeriodLabel,
  parseCategories,
  requestBody,
  testSummary,
  type Indexer,
  type IndexerKind
} from './indexers.js';

const indexer: Indexer = {
  id: 1,
  name: 'Tracker',
  kind: 'torznab',
  url: 'http://prowlarr:9696/1/api',
  hasApiKey: true,
  apiKeyMustBeReentered: false,
  categories: [2000, 2040],
  tvCategories: [5000],
  priority: 10,
  proxyId: 3,
  minimumDelaySeconds: 0,
  queryLimit: 0,
  queryLimitPeriod: 'day',
  grabLimit: 0,
  grabLimitPeriod: 'day',
  requestTimeoutSeconds: 30,
  minimumSeeders: 3,
  seedRatio: 1.5,
  seedTimeMinutes: 120,
  seasonPackSeedTimeMinutes: 240,
  seedRule: 'both',
  consecutiveFailures: 0,
  backoffUntil: null,
  enabled: false,
  enableRss: true,
  enableAutomaticSearch: true,
  enableInteractiveSearch: true,
  enableCrossSeed: false,
  preferMagnet: true,
  tags: [],
  createdAt: '2026-11-25T00:00:00.000Z'
};

const usenetIndexer: Indexer = {
  ...indexer,
  id: 2,
  name: 'NZBgeek',
  kind: 'newznab',
  url: 'https://api.nzbgeek.info/api',
  priority: 15,
  enabled: true
};

describe('kind helpers', () => {
  it('lists supported kinds, labels, and URL placeholders', () => {
    expect(INDEXER_KINDS).toEqual([
      { value: 'torznab', label: 'Torznab' },
      { value: 'newznab', label: 'Newznab' }
    ]);
    expect(isIndexerKind('torznab')).toBe(true);
    expect(isIndexerKind('newznab')).toBe(true);
    expect(isIndexerKind('rss')).toBe(false);
    expect(indexerKindLabel('torznab')).toBe('Torznab');
    expect(indexerKindLabel('newznab')).toBe('Newznab');
    expect(indexerKindLabel('custom')).toBe('custom');
    expect(indexerUrlPlaceholder('torznab')).toContain('prowlarr');
    expect(indexerUrlPlaceholder('newznab')).toContain('nzbgeek');
  });

  it('lists the limit periods', () => {
    expect(INDEXER_LIMIT_PERIODS).toEqual([
      { value: 'hour', label: 'Per hour' },
      { value: 'day', label: 'Per day' }
    ]);
    expect(isLimitPeriod('hour')).toBe(true);
    expect(isLimitPeriod('day')).toBe(true);
    expect(isLimitPeriod('week')).toBe(false);
    expect(limitPeriodLabel('hour')).toBe('Per hour');
    expect(limitPeriodLabel('day')).toBe('Per day');
  });
});

describe('statistics helpers', () => {
  it('lists the reporting periods', () => {
    expect(INDEXER_PERIODS.map((period) => period.value)).toEqual([
      'hour',
      'day',
      'week',
      'month',
      'all'
    ]);
  });

  it('formats average answer time and limit use', () => {
    expect(formatAnswerMs(0)).toBe('0 ms');
    expect(formatAnswerMs(42.5)).toBe('42.5 ms');
    expect(formatAnswerMs(999.96)).toBe('1 s');
    expect(formatAnswerMs(1000)).toBe('1 s');
    expect(formatAnswerMs(1250)).toBe('1.3 s');
    const unlimited = { queries: 1, grabs: 0, queryLimit: 0, queryPeriod: 'day', grabLimit: 0, grabPeriod: 'day' };
    expect(formatLimitUse(unlimited)).toBe('1 query, 0 grabs');
    expect(
      formatLimitUse({
        queries: 4,
        grabs: 2,
        queryLimit: 10,
        queryPeriod: 'day',
        grabLimit: 5,
        grabPeriod: 'hour'
      })
    ).toBe('4 queries (10/day), 2 grabs (5/hour)');
  });
});

describe('draftOf', () => {
  it('starts a new indexer as torznab with movie categories, priority 25, no proxy and enabled', () => {
    expect(draftOf(null)).toMatchObject({
      kind: 'torznab',
      categories: '2000',
      priority: 25,
      proxyId: null,
      minimumDelaySeconds: 0,
      queryLimit: 0,
      queryLimitPeriod: 'day',
      grabLimit: 0,
      grabLimitPeriod: 'day',
      requestTimeoutSeconds: 30,
      minimumSeeders: null,
      seedRatio: null,
      seedTimeMinutes: null,
      seasonPackSeedTimeMinutes: null,
      seedRule: 'both',
      preferMagnet: true,
      enabled: true,
      enableRss: true,
      enableAutomaticSearch: true,
      enableInteractiveSearch: true,
      enableCrossSeed: false,
      apiKey: ''
    });
  });

  it('copies an existing indexer including kind and never the API key', () => {
    expect(draftOf(indexer)).toEqual({
      name: 'Tracker',
      kind: 'torznab',
      url: 'http://prowlarr:9696/1/api',
      apiKey: '',
      categories: '2000, 2040',
      tvCategories: '5000',
      tags: [],
      priority: 10,
      proxyId: 3,
      minimumDelaySeconds: 0,
      queryLimit: 0,
      queryLimitPeriod: 'day',
      grabLimit: 0,
      grabLimitPeriod: 'day',
      requestTimeoutSeconds: 30,
      minimumSeeders: 3,
      seedRatio: 1.5,
      seedTimeMinutes: 120,
      seasonPackSeedTimeMinutes: 240,
      seedRule: 'both',
      preferMagnet: true,
      enabled: false,
      enableRss: true,
      enableAutomaticSearch: true,
      enableInteractiveSearch: true,
      enableCrossSeed: false,
    });
    expect(draftOf(usenetIndexer)).toEqual({
      name: 'NZBgeek',
      kind: 'newznab',
      url: 'https://api.nzbgeek.info/api',
      apiKey: '',
      categories: '2000, 2040',
      tvCategories: '5000',
      tags: [],
      priority: 15,
      proxyId: 3,
      minimumDelaySeconds: 0,
      queryLimit: 0,
      queryLimitPeriod: 'day',
      grabLimit: 0,
      grabLimitPeriod: 'day',
      requestTimeoutSeconds: 30,
      minimumSeeders: 3,
      seedRatio: 1.5,
      seedTimeMinutes: 120,
      seasonPackSeedTimeMinutes: 240,
      seedRule: 'both',
      preferMagnet: true,
      enabled: true,
      enableRss: true,
      enableAutomaticSearch: true,
      enableInteractiveSearch: true,
      enableCrossSeed: false,
    });
    expect(draftOf({ ...indexer, kind: 'unknown' }).kind).toBe('torznab');
  });

  it('copies the stored proxy assignment', () => {
    expect(draftOf({ ...indexer, proxyId: 7 }).proxyId).toBe(7);
    expect(draftOf({ ...indexer, proxyId: null }).proxyId).toBeNull();
  });

  it('keeps unset seed goals empty and copies the magnet preference', () => {
    expect(
      draftOf({
        ...indexer,
        minimumSeeders: null,
        seedRatio: null,
        seedTimeMinutes: null,
        seasonPackSeedTimeMinutes: null,
        preferMagnet: false
      })
    ).toMatchObject({
      minimumSeeders: null,
      seedRatio: null,
      seedTimeMinutes: null,
      seasonPackSeedTimeMinutes: null,
      seedRule: 'both',
      preferMagnet: false
    });
  });
});

describe('parseCategories', () => {
  it('reads ids separated by commas or spaces', () => {
    expect(parseCategories('2000, 2040 2045')).toEqual([2000, 2040, 2045]);
    expect(parseCategories('')).toEqual([]);
    expect(parseCategories('2000, movies')).toBeUndefined();
    expect(parseCategories('-1')).toBeUndefined();
  });
});

describe('draftProblem', () => {
  it('wants an API key only for a new indexer', () => {
    expect(draftProblem(draftOf(null), false)).not.toBe('');
    expect(draftProblem({ ...draftOf(null), apiKey: 'k' }, false)).toBe('');
    expect(draftProblem({ ...draftOf(null), kind: 'newznab', apiKey: 'k' }, false)).toBe('');
    expect(draftProblem(draftOf(indexer), true)).toBe('');
  });

  it('refuses an unknown kind, a priority outside 1 to 50 and bad categories', () => {
    const draft = draftOf(indexer);
    expect(draftProblem({ ...draft, kind: 'rss' as IndexerKind }, false)).not.toBe('');
    expect(draftProblem({ ...draft, priority: 0 }, true)).not.toBe('');
    expect(draftProblem({ ...draft, priority: 51 }, true)).not.toBe('');
    expect(draftProblem({ ...draft, priority: 2.5 }, true)).not.toBe('');
    expect(draftProblem({ ...draft, priority: null }, true)).not.toBe('');
    expect(draftProblem({ ...draft, categories: 'x' }, true)).not.toBe('');
    for (const minimumDelaySeconds of [-1, 86401, 2.5, null]) {
      expect(draftProblem({ ...draft, minimumDelaySeconds }, true)).not.toBe('');
    }
    expect(draftProblem({ ...draft, minimumDelaySeconds: 86400 }, true)).toBe('');
    expect(draftProblem({ ...draft, minimumDelaySeconds: 0 }, true)).toBe('');
  });

  it('refuses limits outside their bounds and a timeout outside 1 to 300', () => {
    const draft = draftOf(indexer);
    for (const queryLimit of [-1, 1_000_001, 2.5, null]) {
      expect(draftProblem({ ...draft, queryLimit }, true)).not.toBe('');
    }
    for (const grabLimit of [-1, 1_000_001, 2.5, null]) {
      expect(draftProblem({ ...draft, grabLimit }, true)).not.toBe('');
    }
    for (const requestTimeoutSeconds of [0, 301, 2.5, null]) {
      expect(draftProblem({ ...draft, requestTimeoutSeconds }, true)).not.toBe('');
    }
    expect(draftProblem({ ...draft, queryLimit: 0, grabLimit: 0 }, true)).toBe('');
    expect(draftProblem({ ...draft, queryLimit: 100, grabLimit: 5 }, true)).toBe('');
    expect(draftProblem({ ...draft, requestTimeoutSeconds: 30 }, true)).toBe('');
  });
  it('refuses invalid seed goals and accepts empty ones', () => {
    const draft = draftOf(indexer);
    expect(draftProblem({ ...draft, minimumSeeders: -1 }, true)).toContain('Minimum seeders');
    expect(draftProblem({ ...draft, minimumSeeders: 2.5 }, true)).toContain('Minimum seeders');
    expect(draftProblem({ ...draft, minimumSeeders: 2_147_483_648 }, true)).toContain(
      'Minimum seeders'
    );
    expect(draftProblem({ ...draft, seedRatio: -0.5 }, true)).toContain('Seed ratio');
    expect(draftProblem({ ...draft, seedRatio: Number.NaN }, true)).toContain('Seed ratio');
    expect(draftProblem({ ...draft, seedRule: 'all' as never }, true)).toContain('Seed obligation');
    expect(draftProblem({ ...draft, seedTimeMinutes: -1 }, true)).toContain('Seed time');
    expect(draftProblem({ ...draft, seedTimeMinutes: 2_147_483_648 }, true)).toContain('Seed time');
    expect(draftProblem({ ...draft, seasonPackSeedTimeMinutes: -1 }, true)).toContain(
      'Season pack seed time'
    );
    expect(
      draftProblem({ ...draft, seasonPackSeedTimeMinutes: 2_147_483_648 }, true)
    ).toContain('Season pack seed time');
    expect(
      draftProblem(
        {
          ...draft,
          minimumSeeders: null,
          seedRatio: null,
          seedTimeMinutes: null,
          seasonPackSeedTimeMinutes: null
        },
        true
      )
    ).toBe('');
    expect(
      draftProblem(
        {
          ...draft,
          minimumSeeders: 0,
          seedRatio: 0,
          seedTimeMinutes: 0,
          seasonPackSeedTimeMinutes: 0
        },
        true
      )
    ).toBe('');
  });
});

describe('requestBody and createRequestBody', () => {
  it('keeps the stored API key when the field is empty', () => {
    const draft = draftOf(indexer);
    expect(requestBody(draft).apiKey).toBeUndefined();
    expect(requestBody({ ...draft, apiKey: ' token ' }).apiKey).toBe('token');
  });

  it('refuses to build a body with an invalid number', () => {
    expect(() => requestBody({ ...draftOf(indexer), priority: null })).toThrow('Priority');
    expect(() => requestBody({ ...draftOf(indexer), priority: 0 })).toThrow('Priority');
    expect(() =>
      requestBody({ ...draftOf(indexer), minimumDelaySeconds: null })
    ).toThrow('Minimum delay');
    expect(() =>
      requestBody({ ...draftOf(indexer), minimumDelaySeconds: -1 })
    ).toThrow('Minimum delay');
    expect(() => requestBody({ ...draftOf(indexer), queryLimit: null })).toThrow('Query limit');
    expect(() => requestBody({ ...draftOf(indexer), grabLimit: -1 })).toThrow('Grab limit');
    expect(() => requestBody({ ...draftOf(indexer), requestTimeoutSeconds: 0 })).toThrow(
      'Request timeout'
    );
    expect(() => requestBody({ ...draftOf(indexer), seedRatio: -1 })).toThrow('Seed ratio');
    expect(() => requestBody({ ...draftOf(indexer), seedTimeMinutes: -1 })).toThrow('Seed time');
  });

  it('sends numbers and trims text, and includes kind on create', () => {
    expect(
      requestBody({
        ...draftOf(indexer),
        name: ' A ',
        priority: 5,
        proxyId: 7,
        minimumDelaySeconds: 300,
        queryLimit: 100,
        queryLimitPeriod: 'hour',
        grabLimit: 10,
        grabLimitPeriod: 'day',
        requestTimeoutSeconds: 45
      })
    ).toMatchObject({
      name: 'A',
      priority: 5,
      proxyId: 7,
      minimumDelaySeconds: 300,
      queryLimit: 100,
      queryLimitPeriod: 'hour',
      grabLimit: 10,
      grabLimitPeriod: 'day',
      requestTimeoutSeconds: 45,
      categories: [2000, 2040],
      enabled: false,
      enableRss: true,
      enableAutomaticSearch: true,
      enableInteractiveSearch: true,
      enableCrossSeed: false,
    });
    expect(
      createRequestBody({ ...draftOf(usenetIndexer), name: ' Geek ', apiKey: ' nzb-token ' })
    ).toEqual({
      name: 'Geek',
      kind: 'newznab',
      url: 'https://api.nzbgeek.info/api',
      apiKey: 'nzb-token',
      categories: [2000, 2040],
      tvCategories: [5000],
      tags: [],
      priority: 15,
      proxyId: 3,
      minimumDelaySeconds: 0,
      queryLimit: 0,
      queryLimitPeriod: 'day',
      grabLimit: 0,
      grabLimitPeriod: 'day',
      requestTimeoutSeconds: 30,
      minimumSeeders: 3,
      seedRatio: 1.5,
      seedTimeMinutes: 120,
      seasonPackSeedTimeMinutes: 240,
      seedRule: 'both',
      preferMagnet: true,
      enabled: true,
      enableRss: true,
      enableAutomaticSearch: true,
      enableInteractiveSearch: true,
      enableCrossSeed: false,
    });
  });

  it('sends seed goals, null for empty fields and the magnet preference', () => {
    const draft = draftOf(indexer);
    expect(requestBody(draft)).toMatchObject({
      minimumSeeders: 3,
      seedRatio: 1.5,
      seedTimeMinutes: 120,
      seasonPackSeedTimeMinutes: 240,
      seedRule: 'both',
      preferMagnet: true
    });
    expect(
      requestBody({
        ...draft,
        minimumSeeders: null,
        seedRatio: null,
        seedTimeMinutes: null,
        seasonPackSeedTimeMinutes: null,
        preferMagnet: false
      })
    ).toMatchObject({
      minimumSeeders: null,
      seedRatio: null,
      seedTimeMinutes: null,
      seasonPackSeedTimeMinutes: null,
      preferMagnet: false
    });
  });

  it('sends the search switches and defaults them on', () => {
    const draft = draftOf(indexer);
    expect(requestBody({ ...draft, enableRss: false }).enableRss).toBe(false);
    expect(requestBody({ ...draft, enableAutomaticSearch: false }).enableAutomaticSearch).toBe(
      false
    );
    expect(requestBody({ ...draft, enableInteractiveSearch: false }).enableInteractiveSearch).toBe(
      false
    );
  });

  it('sends a changed proxy assignment and keeps the stored one for another edit', () => {
    const draft = draftOf({ ...indexer, proxyId: null });
    expect(requestBody({ ...draft, name: 'Renamed' }).proxyId).toBeNull();
    expect(requestBody({ ...draft, proxyId: 8 }).proxyId).toBe(8);
  });
});

describe('testSummary', () => {
  it('lists the search modes and counts the categories', () => {
    const result = {
      movieSearch: true,
      tvSearch: true,
      textSearch: false,
      imdbId: true,
      tmdbId: false,
      tvdbId: false,
      categories: [{ id: 2000, name: 'Movies' }]
    };
    expect(testSummary(result)).toBe('Connected. movie search, TV search, IMDb id; 1 category.');
    expect(
      testSummary({
        ...result,
        movieSearch: false,
        tvSearch: false,
        imdbId: false,
        categories: []
      })
    ).toBe('Connected. No search mode; 0 categories.');
  });
});

describe('tv categories', () => {
  it('validates and sends the TV categories of a draft', () => {
    const draft = draftOf(indexer);
    expect(draftProblem({ ...draft, tvCategories: '5000, x' }, true)).toBe(
      'TV categories are whole numbers separated by commas, for example 5000.'
    );
    expect(requestBody(draft).tvCategories).toEqual([5000]);
    expect(requestBody({ ...draft, tvCategories: '' }).tvCategories).toEqual([]);
  });
});

describe('tags', () => {
  it('copies the indexer tags and sends the selected ones', () => {
    const tagged: Indexer = { ...indexer, tags: [4, 9] };
    const draft = draftOf(tagged);
    expect(draft.tags).toEqual([4, 9]);
    expect(requestBody(draft).tags).toEqual([4, 9]);
    expect(requestBody({ ...draft, tags: [9] }).tags).toEqual([9]);
  });
});
