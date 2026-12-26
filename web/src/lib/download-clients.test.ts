import { describe, expect, it } from 'vite-plus/test';
import { draftOf, draftProblem, kindName, requestBody, type DownloadClient } from './download-clients.js';

const client: DownloadClient = {
  id: 1,
  name: 'qBittorrent',
  kind: 'qbittorrent',
  url: 'http://qbittorrent:8080',
  username: 'admin',
  hasPassword: true,
  passwordMustBeReentered: false,
  hasApiKey: false,
  apiKeyMustBeReentered: false,
  category: 'movies',
  remotePath: null,
  localPath: null,
  enabled: false,
  removeCompleted: false,
  priority: 10,
  unhealthy: false,
  tags: [],
  createdAt: '2026-11-25T00:00:00.000Z'
};

const sabnzbd: DownloadClient = { ...client, id: 2, name: 'SAB', kind: 'sabnzbd' };

describe('draftOf', () => {
  it('starts a new client with the Radarr category and enabled', () => {
    expect(draftOf(null)).toMatchObject({ kind: 'qbittorrent', category: 'radarr', enabled: true, password: '', removeCompleted: false, priority: 25 });
  });

  it('copies an existing client and never the password', () => {
    expect(draftOf(client)).toEqual({
      kind: 'qbittorrent',
      name: 'qBittorrent',
      url: 'http://qbittorrent:8080',
      username: 'admin',
      password: '',
      apiKey: '',
      category: 'movies',
      remotePath: '',
      localPath: '',
      enabled: false,
      removeCompleted: false,
      priority: 10
    });
  });

  it('round-trips removeCompleted', () => {
    expect(draftOf({ ...client, removeCompleted: true }).removeCompleted).toBe(true);
  });

  it('round-trips priority', () => {
    expect(draftOf(client).priority).toBe(10);
    expect(requestBody({ ...draftOf(client), priority: 5 }, true).priority).toBe(5);
  });

  it('copies a sabnzbd kind', () => {
    expect(draftOf(sabnzbd).kind).toBe('sabnzbd');
  });
});

describe('requestBody', () => {
  it('leaves empty optional fields out of a new client', () => {
    const body = requestBody({ ...draftOf(null), name: ' A ', url: 'http://q' }, false);
    expect(body).toMatchObject({ name: 'A', kind: 'qbittorrent', username: undefined, remotePath: undefined, removeCompleted: false });
    expect(body.password).toBeUndefined();
  });

  it('clears fields on an edit and keeps the password when it is empty', () => {
    const draft = { ...draftOf(client), username: '', remotePath: '', localPath: '' };
    const body = requestBody(draft, true);
    expect(body).toMatchObject({ username: '', remotePath: '', localPath: '' });
    expect(body.password).toBeUndefined();
    expect(requestBody({ ...draft, password: 'new' }, true).password).toBe('new');
    expect(body.apiKey).toBeUndefined();
    expect(requestBody({ ...draft, apiKey: 'qbt_new' }, true).apiKey).toBe('qbt_new');
  });

  it('builds a new sabnzbd body without credentials and with the kind', () => {
    const body = requestBody(
      { ...draftOf(null), kind: 'sabnzbd', name: 'S', url: 'http://s', apiKey: 'key1' },
      false
    );
    expect(body).toMatchObject({ kind: 'sabnzbd', username: undefined, password: undefined, apiKey: 'key1', removeCompleted: false });
  });

  it('leaves the kind out of an edited sabnzbd body', () => {
    const body = requestBody({ ...draftOf(sabnzbd), apiKey: 'key1' }, true);
    expect(body.kind).toBeUndefined();
    expect(body.username).toBeUndefined();
    expect(body.password).toBeUndefined();
    expect(body.apiKey).toBe('key1');
  });

  it('forces removeCompleted off for sabnzbd', () => {
    const body = requestBody({ ...draftOf(sabnzbd), removeCompleted: true }, true);
    expect(body.removeCompleted).toBe(false);
  });

  it('refuses to build a body with an invalid priority', () => {
    expect(() => requestBody({ ...draftOf(null), priority: null }, true)).toThrow('Priority');
    expect(() => requestBody({ ...draftOf(null), priority: 0 }, true)).toThrow('Priority');
  });
});

describe('draftProblem', () => {
  it('refuses a priority outside 1 to 50', () => {
    for (const priority of [0, 51, 2.5, null]) {
      expect(draftProblem({ ...draftOf(null), priority }, false)).not.toBe('');
    }
    expect(draftProblem({ ...draftOf(null), priority: 1 }, false)).toBe('');
    expect(draftProblem({ ...draftOf(null), priority: 50 }, false)).toBe('');
  });

  it('wants both mapping paths or neither', () => {
    expect(draftProblem({ ...draftOf(null), remotePath: '/a' }, false)).not.toBe('');
    expect(draftProblem({ ...draftOf(null), localPath: '/b' }, false)).not.toBe('');
    expect(draftProblem({ ...draftOf(null), remotePath: '/a', localPath: '/b' }, false)).toBe('');
    expect(draftProblem(draftOf(null), false)).toBe('');
  });

  it('needs an API key for a new sabnzbd client only', () => {
    expect(draftProblem({ ...draftOf(null), kind: 'sabnzbd', apiKey: '' }, false)).toBe(
      'SABnzbd needs its API key.'
    );
    expect(
      draftProblem({ ...draftOf(null), kind: 'sabnzbd', apiKey: 'key1' }, false)
    ).toBe('');
    expect(draftProblem({ ...draftOf(sabnzbd), apiKey: '' }, true)).toBe('');
    expect(draftProblem({ ...draftOf(null), apiKey: '' }, false)).toBe('');
  });

  it('needs a category for both kinds', () => {
    expect(draftProblem({ ...draftOf(null), category: ' ' }, false)).toBe(
      'Category must not be empty.'
    );
    expect(
      draftProblem({ ...draftOf(null), kind: 'sabnzbd', apiKey: 'k', category: '' }, false)
    ).toBe('Category must not be empty.');
    expect(draftProblem({ ...draftOf(client), category: '' }, true)).toBe(
      'Category must not be empty.'
    );
  });

  it('still enforces the mapping rule', () => {
    expect(
      draftProblem({ ...draftOf(null), kind: 'sabnzbd', apiKey: 'k', remotePath: '/a' }, false)
    ).not.toBe('');
  });
});

describe('kindName', () => {
  it('names both kinds', () => {
    expect(kindName('sabnzbd')).toBe('SABnzbd');
    expect(kindName('qbittorrent')).toBe('qBittorrent');
    expect(kindName('other')).toBe('qBittorrent');
  });
});
