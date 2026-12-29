import { describe, expect, it } from 'vite-plus/test';
import {
  describeSourceResources,
  draftErrors,
  draftOf,
  draftProblem,
  patchBody,
  resourceDisabled,
  resourceGroupsFor,
  toggleResource,
  type ImportSource
} from './import-sources.js';

const source: ImportSource = {
  id: 3,
  kind: 'radarr',
  name: 'Radarr',
  url: 'http://radarr:7878',
  hasApiKey: true,
  apiKeyMustBeReentered: false,
  targetQualityProfileId: null,
  remotePath: null,
  localPath: null,
  position: 1,
  resources: ['rootFolders'],
  importQualityDefinitions: false,
  lastImportAt: null,
  createdAt: '2026-12-20T12:00:00.000Z'
};

const prowlarr: ImportSource = {
  ...source,
  id: 4,
  kind: 'prowlarr',
  name: 'Prowlarr',
  url: 'http://prowlarr:9696',
  resources: ['indexers']
};

describe('draftOf', () => {
  it('copies every editable field and never the key', () => {
    expect(draftOf(source)).toEqual({
      name: 'Radarr',
      url: 'http://radarr:7878',
      apiKey: '',
      targetQualityProfileId: null,
      usePaths: false,
      remotePath: '',
      localPath: '',
      resources: ['rootFolders'],
      importQualityDefinitions: false
    });
    expect(
      draftOf({
        ...source,
        targetQualityProfileId: 7,
        remotePath: '/movies',
        localPath: 'D:/Movies',
        importQualityDefinitions: true
      })
    ).toMatchObject({
      targetQualityProfileId: 7,
      usePaths: true,
      remotePath: '/movies',
      localPath: 'D:/Movies',
      importQualityDefinitions: true
    });
  });

  it('starts blank without a source', () => {
    expect(draftOf(null)).toEqual({
      name: '',
      url: '',
      apiKey: '',
      targetQualityProfileId: null,
      usePaths: false,
      remotePath: '',
      localPath: '',
      resources: [],
      importQualityDefinitions: false
    });
  });
});

describe('draftProblem', () => {
  it('needs a name and a URL', () => {
    const draft = draftOf(source);
    expect(draftProblem({ ...draft, name: '   ' })).toBe('Enter a name.');
    expect(draftProblem({ ...draft, url: '   ' })).toBe('Enter the URL.');
    expect(draftProblem(draft)).toBe('');
  });

  it('allows editing without a new key when the stored key is unreadable', () => {
    const draft = draftOf({ ...source, hasApiKey: false, apiKeyMustBeReentered: true });
    expect(draftProblem(draft, source)).toBe('');
    expect(draftProblem({ ...draft, apiKey: 'fresh-key' }, source)).toBe('');
  });

  it('requires the API key when the URL changes', () => {
    const draft = draftOf(source);
    const moved = { ...draft, url: 'http://elsewhere:7878' };
    expect(draftProblem(moved, source)).toBe('Enter the API key again to change the URL.');
    expect(draftErrors(moved, source)).toEqual({
      apiKey: 'Enter the API key again to change the URL.'
    });
    expect(draftProblem({ ...moved, apiKey: 'fresh-key' }, source)).toBe('');
    expect(draftProblem({ ...draft, url: ` ${source.url} ` }, source)).toBe('');
  });

  it('needs both paths when path mapping is on', () => {
    const draft = draftOf(source);
    const mapped = { ...draft, usePaths: true };
    expect(draftProblem(mapped, source)).toBe('Enter the path on the source.');
    expect(draftErrors(mapped, source)).toEqual({
      remotePath: 'Enter the path on the source.',
      localPath: 'Enter the path on this machine.'
    });
    expect(draftProblem({ ...mapped, remotePath: '/movies' }, source)).toBe(
      'Enter the path on this machine.'
    );
    expect(
      draftProblem({ ...mapped, remotePath: ' /movies ', localPath: ' D:/Movies ' }, source)
    ).toBe('');
  });

  it('needs at least one resource', () => {
    const draft = draftOf(source);
    expect(draftErrors({ ...draft, resources: [] }, source)).toEqual({
      resources: 'Choose at least one resource.'
    });
    expect(draftProblem({ ...draft, resources: [] }, source)).toBe(
      'Choose at least one resource.'
    );
  });

  it('does not check paths for a Prowlarr source', () => {
    const draft = { ...draftOf(prowlarr), usePaths: true };
    expect(draftProblem(draft, prowlarr)).toBe('');
  });
});

describe('patchBody', () => {
  it('trims text and leaves an empty API key out for a Radarr source', () => {
    const body = patchBody(
      {
        ...draftOf(source),
        name: ' Main ',
        url: ' http://radarr:7878 ',
        apiKey: '   '
      }
    );
    expect(body).toEqual({
      name: 'Main',
      url: 'http://radarr:7878',
      resources: ['rootFolders'],
      targetQualityProfileId: null,
      remotePath: null,
      localPath: null,
      importQualityDefinitions: false
    });
    expect('apiKey' in body).toBe(false);
  });

  it('sends a new API key when one is entered', () => {
    expect(patchBody({ ...draftOf(source), apiKey: ' fresh-key ' }).apiKey).toBe('fresh-key');
  });

  it('sends every Radarr setting and trims paths', () => {
    const body = patchBody(
      {
        ...draftOf(source),
        targetQualityProfileId: 7,
        usePaths: true,
        remotePath: ' /movies ',
        localPath: ' D:/Movies ',
        importQualityDefinitions: true
      }
    );
    expect(body).toMatchObject({
      targetQualityProfileId: 7,
      remotePath: '/movies',
      localPath: 'D:/Movies',
      importQualityDefinitions: true
    });
  });

  it('sends a way to clear target profile and path mapping', () => {
    const configured = {
      ...source,
      targetQualityProfileId: 7,
      remotePath: '/movies',
      localPath: 'D:/Movies'
    };
    const body = patchBody({
      ...draftOf(configured),
      targetQualityProfileId: null,
      usePaths: false
    });
    expect(body.targetQualityProfileId).toBeNull();
    expect(body.remotePath).toBeNull();
    expect(body.localPath).toBeNull();
  });

  it('sends the default Radarr-only fields for a Sonarr source', () => {
    const sonarr: ImportSource = {
      ...source,
      id: 5,
      kind: 'sonarr',
      name: 'Sonarr',
      url: 'http://sonarr:8989',
      resources: ['rootFolders', 'series']
    };
    const body = patchBody(draftOf(sonarr));
    expect(body).toEqual({
      name: 'Sonarr',
      url: 'http://sonarr:8989',
      resources: ['rootFolders', 'series'],
      targetQualityProfileId: null,
      remotePath: null,
      localPath: null,
      importQualityDefinitions: false
    });
  });

  it('sends the default fields for a Prowlarr source', () => {
    const body = patchBody({ ...draftOf(prowlarr), name: ' Indexers ' });
    expect(body).toEqual({
      name: 'Indexers',
      url: 'http://prowlarr:9696',
      resources: ['indexers'],
      targetQualityProfileId: null,
      remotePath: null,
      localPath: null,
      importQualityDefinitions: false
    });
  });
});

describe('resource helpers', () => {
  it('lists the groups each kind can import', () => {
    expect(resourceGroupsFor('radarr').map((group) => group.value)).toContain('movies');
    expect(resourceGroupsFor('sonarr').map((group) => group.value)).toContain('series');
    expect(resourceGroupsFor('prowlarr')).toEqual([{ value: 'indexers', label: 'Indexers' }]);
  });

  it('describes the groups of any kind', () => {
    expect(describeSourceResources({ kind: 'radarr', resources: ['movies', 'tags'] })).toBe(
      'Tags, Movies'
    );
    expect(describeSourceResources({ kind: 'prowlarr', resources: ['indexers'] })).toBe(
      'All resources'
    );
    expect(describeSourceResources({ kind: 'prowlarr', resources: [] })).toBe('Nothing');
  });

  it('keeps root folders and quality profiles with the media group', () => {
    expect(toggleResource('radarr', [], 'movies', true, false)).toEqual([
      'movies',
      'rootFolders',
      'qualityProfiles'
    ]);
    expect(toggleResource('sonarr', [], 'series', true, true)).toEqual([
      'series',
      'rootFolders'
    ]);
    expect(resourceDisabled('radarr', ['movies', 'rootFolders'], 'rootFolders', false)).toBe(
      true
    );
    expect(resourceDisabled('radarr', ['movies', 'rootFolders'], 'qualityProfiles', true)).toBe(
      false
    );
    expect(resourceDisabled('prowlarr', ['indexers'], 'indexers', false)).toBe(false);
  });
});
