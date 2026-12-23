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

/** Field errors for the form values, keyed by field. */
export function draftErrors(
  draft: Draft,
  source: ImportSource | null = null
): Record<string, string> {
  const errors: Record<string, string> = {};
  if (draft.name.trim() === '') errors.name = 'Enter a name.';
  if (draft.url.trim() === '') {
    errors.url = 'Enter the URL.';
  } else if (source && draft.url.trim() !== source.url.trim() && draft.apiKey.trim() === '') {
    errors.apiKey = 'Enter the API key again to change the URL.';
  }
  return errors;
}

/** Why the edit cannot be saved, or an empty string. */
export function draftProblem(draft: Draft, source: ImportSource | null = null): string {
  return Object.values(draftErrors(draft, source))[0] ?? '';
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
