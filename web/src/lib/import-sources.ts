import type { components } from './api/schema.js';
import {
  describeResources as describeProwlarrResources,
  resourceGroups as prowlarrResourceGroups
} from './prowlarr-import.js';
import {
  describeResources as describeRadarrResources,
  resourceGroups as radarrResourceGroups
} from './radarr-import.js';
import {
  describeResources as describeSonarrResources,
  resourceGroups as sonarrResourceGroups
} from './sonarr-import.js';

export type ImportSource = components['schemas']['ImportSource'];

/** One import resource group a source can import. */
export interface ResourceGroupOption {
  value: string;
  label: string;
}

/** The resource groups a source of `kind` can import. */
export function resourceGroupsFor(kind: string): readonly ResourceGroupOption[] {
  if (kind === 'prowlarr') return prowlarrResourceGroups;
  if (kind === 'sonarr') return sonarrResourceGroups;
  return radarrResourceGroups;
}

/** The groups a source imports, as a line for its row in a source list. */
export function describeSourceResources(source: Pick<ImportSource, 'kind' | 'resources'>): string {
  if (source.kind === 'prowlarr') return describeProwlarrResources(source.resources);
  if (source.kind === 'sonarr') return describeSonarrResources(source.resources);
  return describeRadarrResources(source.resources);
}

export interface Draft {
  name: string;
  url: string;
  /** Empty keeps the stored API key. */
  apiKey: string;
  targetQualityProfileId: number | null;
  usePaths: boolean;
  remotePath: string;
  localPath: string;
  resources: string[];
  importQualityDefinitions: boolean;
}

/** The form values for the import source being edited. */
export function draftOf(source: ImportSource | null): Draft {
  return {
    name: source?.name ?? '',
    url: source?.url ?? '',
    apiKey: '',
    targetQualityProfileId: source?.targetQualityProfileId ?? null,
    usePaths: source?.remotePath != null || source?.localPath != null,
    remotePath: source?.remotePath ?? '',
    localPath: source?.localPath ?? '',
    resources: source ? [...source.resources] : [],
    importQualityDefinitions: source?.importQualityDefinitions ?? false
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
  if (source && source.kind !== 'prowlarr' && draft.usePaths) {
    if (draft.remotePath.trim() === '') errors.remotePath = 'Enter the path on the source.';
    if (draft.localPath.trim() === '') errors.localPath = 'Enter the path on this machine.';
  }
  if (draft.resources.length === 0) {
    errors.resources = 'Choose at least one resource.';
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
    ...(apiKey ? { apiKey } : {}),
    targetQualityProfileId: draft.targetQualityProfileId,
    remotePath: draft.usePaths ? draft.remotePath.trim() : null,
    localPath: draft.usePaths ? draft.localPath.trim() : null,
    resources: [...draft.resources],
    importQualityDefinitions: draft.importQualityDefinitions
  };
}

/** Whether a resource checkbox cannot be changed while its media group is selected. */
export function resourceDisabled(
  kind: string,
  resources: readonly string[],
  group: string,
  hasTargetProfile: boolean
): boolean {
  const media = kind === 'radarr' ? 'movies' : kind === 'sonarr' ? 'series' : null;
  if (media === null || !resources.includes(media)) return false;
  return group === 'rootFolders' || (group === 'qualityProfiles' && !hasTargetProfile);
}

/** Adds or removes a resource group, keeping the groups its media needs. */
export function toggleResource(
  kind: string,
  resources: readonly string[],
  group: string,
  on: boolean,
  hasTargetProfile: boolean
): string[] {
  const media = kind === 'radarr' ? 'movies' : kind === 'sonarr' ? 'series' : null;
  if (on) {
    const next = [...resources, group];
    if (media !== null && group === media) {
      next.push('rootFolders');
      if (!hasTargetProfile) next.push('qualityProfiles');
    }
    return [...new Set(next)];
  }
  return resources.filter(
    (value) =>
      value !== group &&
      !(
        value === media &&
        (group === 'rootFolders' || (group === 'qualityProfiles' && !hasTargetProfile))
      )
  );
}
