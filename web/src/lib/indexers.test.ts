import { describe, expect, it } from 'vite-plus/test';
import {
  createRequestBody,
  draftOf,
  draftProblem,
  formatAnswerMs,
  formatLimitUse,
  INDEXER_KINDS,
  INDEXER_PERIODS,
  indexerKindLabel,
  indexerUrlPlaceholder,
  isIndexerKind,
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
  consecutiveFailures: 0,
  backoffUntil: null,
  enabled: false,
  enableRss: true,
  enableAutomaticSearch: true,
  enableInteractiveSearch: true,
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
    expect(formatAnswerMs(1000)).toBe('1 s');
    expect(formatAnswerMs(1250)).toBe('1.3 s');
    expect(formatLimitUse({ queries: 1, grabs: 0 })).toBe('1 query, 0 grabs');
    expect(formatLimitUse({ queries: 4, grabs: 2 })).toBe('4 queries, 2 grabs');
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
      enabled: true,
      enableRss: true,
      enableAutomaticSearch: true,
      enableInteractiveSearch: true,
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
      enabled: false,
      enableRss: true,
      enableAutomaticSearch: true,
      enableInteractiveSearch: true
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
      enabled: true,
      enableRss: true,
      enableAutomaticSearch: true,
      enableInteractiveSearch: true
    });
    expect(draftOf({ ...indexer, kind: 'unknown' }).kind).toBe('torznab');
  });

  it('copies the stored proxy assignment', () => {
    expect(draftOf({ ...indexer, proxyId: 7 }).proxyId).toBe(7);
    expect(draftOf({ ...indexer, proxyId: null }).proxyId).toBeNull();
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
  });

  it('sends numbers and trims text, and includes kind on create', () => {
    expect(
      requestBody({
        ...draftOf(indexer),
        name: ' A ',
        priority: 5,
        proxyId: 7,
        minimumDelaySeconds: 300
      })
    ).toMatchObject({
      name: 'A',
      priority: 5,
      proxyId: 7,
      minimumDelaySeconds: 300,
      categories: [2000, 2040],
      enabled: false,
      enableRss: true,
      enableAutomaticSearch: true,
      enableInteractiveSearch: true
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
      enabled: true,
      enableRss: true,
      enableAutomaticSearch: true,
      enableInteractiveSearch: true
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
