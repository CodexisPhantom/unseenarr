import { describe, expect, it } from 'vite-plus/test';
import {
  createBody,
  draftOf,
  draftProblem,
  overrideVariable,
  patchBody,
  summary,
  type Proxy
} from './proxy.js';

const base: Proxy = {
  id: 1,
  name: 'Work',
  address: 'socks5h://proxy.example:1080',
  hasCredentials: true,
  urlMustBeReentered: false,
  urlInvalid: false,
  bypassLocal: true,
  indexerCount: 0,
  overridden: []
};

describe('draftOf', () => {
  it('starts a new proxy with the local bypass on and an empty URL', () => {
    expect(draftOf(null)).toEqual({ name: '', url: '', bypassLocal: true });
  });

  it('copies the stored name and switch, and never the URL', () => {
    expect(draftOf({ ...base, name: 'Home', bypassLocal: false })).toEqual({
      name: 'Home',
      url: '',
      bypassLocal: false
    });
  });
});

describe('draftProblem', () => {
  it('wants a name and, for a new proxy, a URL', () => {
    expect(draftProblem(draftOf(null), false)).toBe('Enter a name.');
    expect(draftProblem({ name: 'Work', url: '', bypassLocal: true }, false)).toBe(
      'Enter the proxy URL.'
    );
    expect(draftProblem({ name: 'Work', url: '', bypassLocal: true }, true)).toBe('');
    expect(draftProblem({ name: 'Work', url: 'http://proxy:3128', bypassLocal: true }, false)).toBe(
      ''
    );
  });
});

describe('createBody and patchBody', () => {
  it('trims the name and URL on create', () => {
    expect(
      createBody({ name: ' Work ', url: ' http://proxy:3128 ', bypassLocal: false })
    ).toEqual({
      name: 'Work',
      url: 'http://proxy:3128',
      bypassLocal: false
    });
  });

  it('leaves the stored URL out of an edit when the field is empty', () => {
    expect(patchBody({ name: 'Work', url: '', bypassLocal: true })).toEqual({
      name: 'Work',
      bypassLocal: true
    });
    expect(patchBody({ name: 'Work', url: ' socks5://proxy:1080 ', bypassLocal: false })).toEqual(
      {
        name: 'Work',
        url: 'socks5://proxy:1080',
        bypassLocal: false
      }
    );
  });

  it('omits overridden fields and the name of an environment-managed proxy', () => {
    expect(
      patchBody(
        { name: 'Default', url: '', bypassLocal: true },
        { ...base, name: 'Default', overridden: ['url'] }
      )
    ).toEqual({ bypassLocal: true });
    expect(
      patchBody(
        { name: 'Default', url: '', bypassLocal: false },
        { ...base, name: 'Default', overridden: ['url', 'bypassLocal'] }
      )
    ).toEqual({});
    expect(
      patchBody(
        { name: 'Default', url: 'http://proxy:3128', bypassLocal: true },
        { ...base, name: 'Default', overridden: ['bypassLocal'] }
      )
    ).toEqual({ url: 'http://proxy:3128' });
  });
});

describe('summary', () => {
  it('shows the address and whether credentials are stored', () => {
    expect(summary(base)).toBe('socks5h://proxy.example:1080 (with credentials)');
    expect(summary({ ...base, hasCredentials: false })).toBe('socks5h://proxy.example:1080');
  });

  it('is empty without an address and asks for the URL when it cannot be read', () => {
    expect(summary({ ...base, address: null })).toBe('');
    expect(summary({ ...base, address: null, urlMustBeReentered: true })).toContain('Enter it again');
    expect(summary({ ...base, address: null, urlInvalid: true })).toBe(
      'The stored proxy URL is not valid. Enter it again.'
    );
  });

  it('names the environment variable behind an overridden field', () => {
    expect(overrideVariable('url')).toBe('UNSEENARR_SETTING_PROXY_URL');
    expect(overrideVariable('bypassLocal')).toBe('UNSEENARR_SETTING_PROXY_BYPASS_LOCAL');
  });
});
