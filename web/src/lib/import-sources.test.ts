import { describe, expect, it } from 'vite-plus/test';
import { draftErrors, draftOf, draftProblem, patchBody, type ImportSource } from './import-sources.js';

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

describe('draftOf', () => {
  it('copies the name and URL and never the key', () => {
    expect(draftOf(source)).toEqual({
      name: 'Radarr',
      url: 'http://radarr:7878',
      apiKey: ''
    });
  });

  it('starts blank without a source', () => {
    expect(draftOf(null)).toEqual({ name: '', url: '', apiKey: '' });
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
});

describe('patchBody', () => {
  it('trims text and leaves an empty API key out', () => {
    const body = patchBody({ name: ' Main ', url: ' http://radarr:7878 ', apiKey: '   ' });
    expect(body).toEqual({ name: 'Main', url: 'http://radarr:7878' });
    expect('apiKey' in body).toBe(false);
  });

  it('sends a new API key when one is entered', () => {
    expect(
      patchBody({ name: 'Main', url: 'http://radarr:7878', apiKey: ' fresh-key ' }).apiKey
    ).toBe('fresh-key');
  });
});
