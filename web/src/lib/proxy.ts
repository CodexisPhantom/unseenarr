import type { components } from './api/schema.js';

export type Proxy = components['schemas']['Proxy'];
export type NewProxy = components['schemas']['NewProxy'];
export type ProxyPatch = components['schemas']['ProxyPatch'];

export interface Draft {
  name: string;
  /** Empty keeps the stored proxy URL when editing. */
  url: string;
  bypassLocal: boolean;
}

export function draftOf(proxy: Proxy | null): Draft {
  return {
    name: proxy?.name ?? '',
    url: '',
    bypassLocal: proxy?.bypassLocal ?? true
  };
}

/** Why the form cannot be saved, or an empty string. */
export function draftProblem(draft: Draft, editing: boolean): string {
  if (draft.name.trim() === '') return 'Enter a name.';
  if (!editing && draft.url.trim() === '') return 'Enter the proxy URL.';
  return '';
}

export function createBody(draft: Draft): NewProxy {
  return {
    name: draft.name.trim(),
    url: draft.url.trim(),
    bypassLocal: draft.bypassLocal
  };
}

export function patchBody(draft: Draft): ProxyPatch {
  const url = draft.url.trim();
  return {
    name: draft.name.trim(),
    ...(url ? { url } : {}),
    bypassLocal: draft.bypassLocal
  };
}

/** One line about the stored address, or an empty string. */
export function summary(proxy: Proxy): string {
  if (proxy.urlMustBeReentered) {
    return 'The stored proxy URL cannot be read. Enter it again.';
  }
  if (!proxy.address) return '';
  return proxy.hasCredentials ? `${proxy.address} (with credentials)` : proxy.address;
}
