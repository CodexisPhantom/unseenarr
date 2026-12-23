import type { components } from './api/schema.js';

export type ImportSource = components['schemas']['ImportSource'];

export interface Draft {
  name: string;
  url: string;
  /** Empty keeps the stored API key. */
  apiKey: string;
}

/** The form values for the import source being edited. */
export function draftOf(source: ImportSource | null): Draft {
  return {
    name: source?.name ?? '',
    url: source?.url ?? '',
    apiKey: ''
  };
}

/** Why the edit cannot be saved, or an empty string. */
export function draftProblem(draft: Draft): string {
  if (draft.name.trim() === '') return 'Enter a name.';
  if (draft.url.trim() === '') return 'Enter the URL.';
  return '';
}

/**
 * The request body for an edit. An empty API key is left out, which keeps the
 * stored key. The kind, order and import map are not sent.
 */
export function patchBody(draft: Draft) {
  const apiKey = draft.apiKey.trim();
  return {
    name: draft.name.trim(),
    url: draft.url.trim(),
    ...(apiKey ? { apiKey } : {})
  };
}
