import { describe, expect, it } from 'vite-plus/test';
import {
  APP_KINDS,
  SYNC_LEVELS,
  appDraftOf,
  appErrors,
  appFormProblem,
  appKindLabel,
  appPatchBody,
  bulkSyncResults,
  defaultCategories,
  formatCategories,
  isAppKind,
  isSyncLevel,
  newAppBody,
  parseCategories,
  profileChanges,
  profileDraftOf,
  profileErrors,
  syncLevelLabel,
  syncReportText,
  takeoverCandidateId,
  takeoverRequestBody,
  takeoverText,
  type BulkSyncReport,
  type IndexerApp,
  type IndexerSyncSettings,
  type SyncReport,
  type TakeoverCandidate,
  type TakeoverReport
} from './indexer-sync.js';

const app: IndexerApp = {
  id: 1,
  kind: 'radarr',
  name: 'Radarr',
  url: 'http://radarr:7878',
  hasApiKey: true,
  apiKeyMustBeReentered: false,
  feedKeyMustBeReentered: false,
  categories: [2000, 2040],
  tags: [3],
  syncLevel: 'full',
  lastSyncAt: null,
  lastSyncStatus: null,
  lastSyncError: null,
  createdAt: '2026-12-28T00:00:00.000Z'
};

const settings: IndexerSyncSettings = {
  enableRss: true,
  enableAutomaticSearch: true,
  enableInteractiveSearch: true,
  minimumSeeders: null,
  overridden: []
};

describe('indexer sync kinds and levels', () => {
  it('lists all seven app kinds with defaults and labels', () => {
    expect(APP_KINDS.map((kind) => kind.value)).toEqual([
      'radarr',
      'sonarr',
      'lidarr',
      'readarr',
      'whisparr',
      'mylar3',
      'lazylibrarian'
    ]);
    expect(isAppKind('sonarr')).toBe(true);
    expect(isAppKind('bazarr')).toBe(false);
    expect(appKindLabel('lidarr')).toBe('Lidarr');
    expect(appKindLabel('mylar3')).toBe('Mylar3');
    expect(appKindLabel('lazylibrarian')).toBe('LazyLibrarian');
    expect(appKindLabel('other')).toBe('other');
    expect(defaultCategories('sonarr')).toEqual([5000, 5010, 5020, 5030, 5040, 5045, 5050, 5070, 5090]);
    expect(defaultCategories('mylar3')).toEqual([7030]);
    expect(defaultCategories('lazylibrarian')).toEqual([
      3030, 7000, 7010, 7020, 7030, 7040, 7050, 7060
    ]);
    expect(defaultCategories('sonarr')).not.toBe(defaultCategories('sonarr'));
  });

  it('labels sync levels', () => {
    expect(SYNC_LEVELS.map((level) => level.value)).toEqual(['off', 'add_remove', 'full']);
    expect(isSyncLevel('add_remove')).toBe(true);
    expect(isSyncLevel('disabled')).toBe(false);
    expect(syncLevelLabel('full')).toBe('Full');
    expect(syncLevelLabel('other')).toBe('other');
  });

  it('parses and formats category lists', () => {
    expect(parseCategories('2000, 2040 2000')).toEqual([2000, 2040]);
    expect(parseCategories('')).toEqual([]);
    expect(parseCategories('2000, films')).toBeUndefined();
    expect(formatCategories([2000, 2040])).toBe('2000, 2040');
  });
});

describe('app form drafts and bodies', () => {
  it('starts a new app with the kind defaults and off sync level', () => {
    const draft = appDraftOf(null);
    expect(draft.kind).toBe('radarr');
    expect(draft.categories).toBe('2000, 2010, 2020, 2030, 2040, 2045, 2050, 2060, 2070, 2080, 2090');
    expect(draft.syncLevel).toBe('off');
    expect(draft.apiKey).toBe('');
    expect(appErrors(draft).name).toBeTruthy();
    expect(appErrors(draft).url).toBeTruthy();
    expect(appErrors(draft).apiKey).toBeTruthy();
    expect(appFormProblem(draft)).toBeTruthy();
  });

  it('starts an edit from the stored app without the key', () => {
    const draft = appDraftOf(app);
    expect(draft).toEqual({
      name: 'Radarr',
      kind: 'radarr',
      url: 'http://radarr:7878',
      apiKey: '',
      categories: '2000, 2040',
      tags: [3],
      syncLevel: 'full'
    });
    expect(appErrors(draft, app)).toEqual({});
    expect(appFormProblem(draft, app)).toBe('');
  });

  it('requires the key again only when the URL changes on edit', () => {
    const draft = appDraftOf(app);
    draft.url = 'http://radarr:7879';
    expect(appErrors(draft, app).apiKey).toBe('Enter the API key again to change the URL.');
    draft.apiKey = 'new-key';
    expect(appErrors(draft, app)).toEqual({});
  });

  it('remembers the key when the URL stays the same', () => {
    const draft = appDraftOf(app);
    draft.name = 'Radarr 4K';
    expect(appErrors(draft, app)).toEqual({});
  });

  it('rejects a malformed category list', () => {
    const draft = appDraftOf(null);
    draft.name = 'Radarr';
    draft.url = 'http://radarr:7878';
    draft.apiKey = 'key';
    draft.categories = '2000, nope';
    expect(appErrors(draft).categories).toBeTruthy();
  });

  it('builds create and patch bodies', () => {
    const draft = appDraftOf(null);
    draft.name = ' Radarr ';
    draft.url = ' http://radarr:7878 ';
    draft.apiKey = ' key ';
    draft.syncLevel = 'full';
    draft.tags = [2];
    expect(newAppBody(draft)).toEqual({
      kind: 'radarr',
      name: 'Radarr',
      url: 'http://radarr:7878',
      apiKey: 'key',
      categories: [2000, 2010, 2020, 2030, 2040, 2045, 2050, 2060, 2070, 2080, 2090],
      tags: [2],
      syncLevel: 'full'
    });

    const edit = appDraftOf(app);
    edit.name = 'Radarr 4K';
    expect(appPatchBody(edit)).toEqual({
      name: 'Radarr 4K',
      url: 'http://radarr:7878',
      categories: [2000, 2040],
      tags: [3],
      syncLevel: 'full'
    });
    edit.apiKey = 'new-key';
    expect(appPatchBody(edit).apiKey).toBe('new-key');
  });
});

describe('sync profile form', () => {
  it('reads and clears the optional minimum seeders', () => {
    expect(profileDraftOf(settings)).toEqual({
      enableRss: true,
      enableAutomaticSearch: true,
      enableInteractiveSearch: true,
      minimumSeeders: null
    });
    expect(profileDraftOf({ ...settings, minimumSeeders: 7 }).minimumSeeders).toBe(7);
    expect(profileErrors({ ...profileDraftOf(settings), minimumSeeders: 7 })).toEqual({});
    expect(profileErrors({ ...profileDraftOf(settings), minimumSeeders: null })).toEqual({});
    expect(profileErrors({ ...profileDraftOf(settings), minimumSeeders: 1.5 }).minimumSeeders).toBeTruthy();
    expect(profileErrors({ ...profileDraftOf(settings), minimumSeeders: -1 }).minimumSeeders).toBeTruthy();
  });

  it('sends only changed profile fields and respects overrides', () => {
    const draft = profileDraftOf(settings);
    expect(profileChanges(draft, settings)).toEqual({});
    draft.enableRss = false;
    draft.minimumSeeders = 12;
    expect(profileChanges(draft, settings)).toEqual({ enableRss: false, minimumSeeders: 12 });
    expect(
      profileChanges(draft, { ...settings, overridden: ['enableRss', 'minimumSeeders'] })
    ).toEqual({});
    draft.enableRss = true;
    draft.minimumSeeders = 7;
    expect(
      profileChanges(draft, { ...settings, minimumSeeders: 7 })
    ).toEqual({});
    draft.minimumSeeders = null;
    expect(profileChanges(draft, { ...settings, minimumSeeders: 7 })).toEqual({
      minimumSeeders: null
    });
  });
});

describe('sync results', () => {
  const report: SyncReport = {
    appId: 1,
    appName: 'Radarr',
    kind: 'radarr',
    created: 1,
    updated: 2,
    removed: 0,
    unchanged: 4,
    skipped: 1,
    notes: ['Added Tracker.']
  };

  it('formats a single report', () => {
    expect(syncReportText(report)).toBe(
      '1 added, 2 updated, 4 unchanged. Added Tracker.'
    );
    expect(
      syncReportText({ ...report, created: 0, updated: 0, removed: 1, unchanged: 0, notes: [] })
    ).toBe('1 removed.');
    expect(
      syncReportText({ ...report, created: 0, updated: 0, removed: 0, unchanged: 0, notes: [] })
    ).toBe('No feeds changed.');
  });

  it('formats bulk sync outcomes with errors', () => {
    const bulk: BulkSyncReport = {
      apps: [
        { appId: 1, appName: 'Radarr', ok: true, error: null, report },
        { appId: 2, appName: 'Sonarr', ok: false, error: 'offline', report: null }
      ]
    };
    expect(bulkSyncResults(bulk)).toEqual([
      { appId: 1, ok: true, text: '1 added, 2 updated, 4 unchanged. Added Tracker.' },
      { appId: 2, ok: false, text: 'offline' }
    ]);
  });

  it('identifies takeover candidates by id or provider key', () => {
    const arr: TakeoverCandidate = {
      appIndexerId: 7,
      name: 'Tracker',
      implementation: 'Torznab',
      protocol: 'torrent',
      baseUrl: 'http://prowlarr:9696/1/',
      localIndexerId: 1,
      localIndexerName: 'Tracker',
      canTakeOver: true
    };
    const book: TakeoverCandidate = {
      appIndexerId: 0,
      appIndexerKey: 'torznab:Book Tracker',
      name: 'Book Tracker',
      implementation: 'Torznab',
      protocol: 'torrent',
      baseUrl: 'http://prowlarr:9696/1/api',
      localIndexerId: 2,
      localIndexerName: 'Book Tracker',
      canTakeOver: true
    };
    expect(takeoverCandidateId(arr)).toBe('7');
    expect(takeoverCandidateId(book)).toBe('torznab:Book Tracker');
    expect(takeoverRequestBody([arr, book], ['7'])).toEqual({ appIndexerIds: [7] });
    expect(takeoverRequestBody([arr, book], ['torznab:Book Tracker'])).toEqual({
      appIndexerKeys: ['torznab:Book Tracker']
    });
  });

  it('formats a takeover report', () => {
    const report: TakeoverReport = {
      takenOver: 1,
      names: ['Tracker'],
      notes: ['Kept priority.'],
      errors: []
    };
    expect(takeoverText(report)).toBe('Took over 1 feed. Tracker. Kept priority.');
    expect(takeoverText({ takenOver: 0, names: [], notes: [], errors: [] })).toBe('Took over 0 feeds.');
    expect(
      takeoverText({
        takenOver: 1,
        names: ['Tracker'],
        notes: [],
        errors: ['Could not take over Other: The app already has an indexer with this name']
      })
    ).toBe(
      'Took over 1 feed. Tracker. Failed: Could not take over Other: The app already has an indexer with this name'
    );
  });
});
