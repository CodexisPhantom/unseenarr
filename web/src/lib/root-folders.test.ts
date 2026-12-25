import { describe, expect, it } from 'vite-plus/test';
import {
  formatBytes,
  mediaKindLabel,
  qualityProfilesForKind,
  rootFoldersForKind
} from './root-folders.js';

describe('formatBytes', () => {
  it('uses binary steps and a short fraction', () => {
    expect(formatBytes(0)).toBe('0 B');
    expect(formatBytes(1023)).toBe('1023 B');
    expect(formatBytes(1536)).toBe('1.5 KB');
    expect(formatBytes(150 * 1024 ** 3)).toBe('150 GB');
    expect(formatBytes(3 * 1024 ** 4)).toBe('3.0 TB');
  });

  it('stops at the largest unit', () => {
    expect(formatBytes(2048 * 1024 ** 5)).toBe('2048 PB');
  });

  it('shows a dash when the size is unknown', () => {
    expect(formatBytes(null)).toBe('—');
    expect(formatBytes(undefined)).toBe('—');
    expect(formatBytes(-1)).toBe('—');
    expect(formatBytes(Number.NaN)).toBe('—');
  });
});

describe('mediaKindLabel', () => {
  it('names the kind a root folder holds', () => {
    expect(mediaKindLabel('movie')).toBe('Movies');
    expect(mediaKindLabel('show')).toBe('TV shows');
    expect(mediaKindLabel('other')).toBe('other');
  });
});

describe('kind pickers', () => {
  const folders = [
    { id: 1, path: '/movies', mediaKind: 'movie' },
    { id: 2, path: '/tv', mediaKind: 'show' },
    { id: 3, path: '/more-movies', mediaKind: 'movie' }
  ];
  const profiles = [
    { id: 10, name: 'HD-1080p', mediaKind: 'movie' },
    { id: 11, name: 'Any', mediaKind: 'show' }
  ];

  it('offers only root folders of the picker kind', () => {
    expect(rootFoldersForKind(folders, 'movie').map((folder) => folder.id)).toEqual([1, 3]);
    expect(rootFoldersForKind(folders, 'show').map((folder) => folder.id)).toEqual([2]);
  });

  it('offers only quality profiles of the picker kind', () => {
    expect(qualityProfilesForKind(profiles, 'movie').map((profile) => profile.id)).toEqual([10]);
    expect(qualityProfilesForKind(profiles, 'show').map((profile) => profile.id)).toEqual([11]);
  });
});
