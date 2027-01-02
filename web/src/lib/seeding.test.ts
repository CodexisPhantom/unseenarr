import { describe, expect, it } from 'vite-plus/test';
import {
  formatRatio,
  formatSeedTime,
  ratioProgress,
  remainingText,
  seedTimeProgress,
  seedingItemTitle,
  seedingReasonLabel,
  seedingStatusBadgeVariant,
  seedingStatusLabel,
  type SeedingItem
} from './seeding.js';

function sampleItem(overrides: Partial<SeedingItem> = {}): SeedingItem {
  return {
    id: 1,
    movieId: 42,
    movieTitle: 'The Matrix',
    movieYear: 1999,
    showId: null,
    showTitle: null,
    releaseTitle: 'The.Matrix.1999.1080p.BluRay',
    downloadClientId: 1,
    downloadClientName: 'qBit',
    indexerId: 2,
    indexerName: 'Alpha',
    torrentHash: 'abc',
    status: 'open',
    reason: null,
    torrentState: 'uploading',
    ratio: 0.75,
    seedingTimeSeconds: 1800,
    minimumRatio: 1.5,
    minimumSeedTimeSeconds: 7200,
    rule: 'both',
    remainingRatio: 0.75,
    remainingSeedTimeSeconds: 5400,
    ...overrides
  };
}

describe('seeding helpers', () => {
  it('labels statuses and picks badge variants', () => {
    expect(seedingStatusLabel('open')).toBe('Open');
    expect(seedingStatusLabel('met')).toBe('Met');
    expect(seedingStatusLabel('atRisk')).toBe('At risk');
    expect(seedingStatusLabel('unknown')).toBe('Unknown');
    expect(seedingStatusLabel('custom')).toBe('custom');
    expect(seedingStatusBadgeVariant('open')).toBe('default');
    expect(seedingStatusBadgeVariant('met')).toBe('secondary');
    expect(seedingStatusBadgeVariant('atRisk')).toBe('destructive');
    expect(seedingStatusBadgeVariant('unknown')).toBe('outline');
  });

  it('explains reasons and falls back to the raw value', () => {
    expect(seedingReasonLabel('paused')).toContain('paused');
    expect(seedingReasonLabel('stopped')).toContain('stopped');
    expect(seedingReasonLabel('missing')).toContain('no longer');
    expect(seedingReasonLabel('unreachable')).toContain('could not be reached');
    expect(seedingReasonLabel('other')).toBe('other');
    expect(seedingReasonLabel(null)).toBeNull();
  });

  it('uses the show or movie title for the item', () => {
    expect(seedingItemTitle(sampleItem())).toBe('The Matrix');
    expect(
      seedingItemTitle(
        sampleItem({
          movieId: null,
          movieTitle: null,
          movieYear: null,
          showId: 7,
          showTitle: 'Example Show'
        })
      )
    ).toBe('Example Show');
    expect(seedingItemTitle(sampleItem({ movieId: null, movieTitle: null }))).toBe(
      'The.Matrix.1999.1080p.BluRay'
    );
  });

  it('formats ratios and seeding times', () => {
    expect(formatRatio(1.5)).toBe('1.5');
    expect(formatRatio(0.756)).toBe('0.76');
    expect(formatRatio(null)).toBe('—');
    expect(formatSeedTime(0)).toBe('0s');
    expect(formatSeedTime(45)).toBe('45s');
    expect(formatSeedTime(90)).toBe('1m 30s');
    expect(formatSeedTime(1800)).toBe('30m');
    expect(formatSeedTime(5400)).toBe('1h 30m');
    expect(formatSeedTime(26 * 3600)).toBe('1d 2h');
    expect(formatSeedTime(null)).toBe('—');
  });

  it('shows client value against the minimum and what is left', () => {
    const item = sampleItem();
    expect(ratioProgress(item)).toBe('0.75 / 1.5');
    expect(seedTimeProgress(item)).toBe('30m / 2h');
    expect(remainingText(item)).toBe('ratio 0.75, time 1h 30m');
    expect(remainingText(sampleItem({ remainingRatio: 0, remainingSeedTimeSeconds: null }))).toBe(
      'ratio 0'
    );
    expect(remainingText(sampleItem({ remainingRatio: null, remainingSeedTimeSeconds: null }))).toBe(
      '—'
    );
    expect(ratioProgress(sampleItem({ ratio: null, minimumRatio: null }))).toBe('—');
    expect(ratioProgress(sampleItem({ ratio: null, minimumRatio: 1 }))).toBe('— / 1');
    expect(ratioProgress(sampleItem({ minimumRatio: null }))).toBe('0.75');
    expect(seedTimeProgress(sampleItem({ seedingTimeSeconds: null, minimumSeedTimeSeconds: null }))).toBe(
      '—'
    );
    expect(
      seedTimeProgress(sampleItem({ seedingTimeSeconds: null, minimumSeedTimeSeconds: 60 }))
    ).toBe('— / 1m');
    expect(seedTimeProgress(sampleItem({ minimumSeedTimeSeconds: null }))).toBe('30m');
  });
});
