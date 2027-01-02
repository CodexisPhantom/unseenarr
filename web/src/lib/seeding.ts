import type { components } from './api/schema.js';
import type { BadgeVariant } from './queue.js';

export type SeedingItem = components['schemas']['SeedingItem'];
export type SeedingStatus = SeedingItem['status'];

export const SEEDING_FILTERS: readonly { value: SeedingStatus | ''; label: string }[] = [
  { value: '', label: 'All statuses' },
  { value: 'open', label: 'Open' },
  { value: 'met', label: 'Met' },
  { value: 'atRisk', label: 'At risk' },
  { value: 'unknown', label: 'Unknown' }
];

export function seedingStatusLabel(status: string): string {
  switch (status) {
    case 'open':
      return 'Open';
    case 'met':
      return 'Met';
    case 'atRisk':
      return 'At risk';
    case 'unknown':
      return 'Unknown';
    default:
      return status;
  }
}

export function seedingStatusBadgeVariant(status: string): BadgeVariant {
  switch (status) {
    case 'met':
      return 'secondary';
    case 'atRisk':
      return 'destructive';
    case 'open':
      return 'default';
    default:
      return 'outline';
  }
}

const REASON_LABELS: Record<string, string> = {
  paused: 'The torrent is paused and still has an open seeding obligation.',
  stopped: 'The torrent is stopped and still has an open seeding obligation.',
  missing: 'The torrent is no longer in the download client.',
  unreachable: 'The download client could not be reached.'
};

/** Readable text for why an item is at risk or unknown, or null when none. */
export function seedingReasonLabel(reason: string | null | undefined): string | null {
  if (!reason) return null;
  return REASON_LABELS[reason] ?? reason;
}

/** Title of the movie or show the torrent belongs to. */
export function seedingItemTitle(item: SeedingItem): string {
  return item.showTitle ?? item.movieTitle ?? item.releaseTitle;
}

/** Formats a ratio without trailing zeros, or a dash when unknown. */
export function formatRatio(value: number | null | undefined): string {
  if (value === null || value === undefined || !Number.isFinite(value)) return '—';
  return Number(value.toFixed(2)).toString();
}

/** Formats a seeding time in seconds as days, hours, minutes or seconds. */
export function formatSeedTime(seconds: number | null | undefined): string {
  if (seconds === null || seconds === undefined || !Number.isFinite(seconds) || seconds < 0) {
    return '—';
  }
  const total = Math.round(seconds);
  if (total < 60) return `${total}s`;
  const minutes = Math.floor(total / 60);
  const remSeconds = total % 60;
  if (minutes < 60) return remSeconds > 0 ? `${minutes}m ${remSeconds}s` : `${minutes}m`;
  const hours = Math.floor(minutes / 60);
  const remMinutes = minutes % 60;
  if (hours < 24) {
    return remMinutes > 0 ? `${hours}h ${remMinutes}m` : `${hours}h`;
  }
  const days = Math.floor(hours / 24);
  const remHours = hours % 24;
  return remHours > 0 ? `${days}d ${remHours}h` : `${days}d`;
}

/** Client value and minimum, for example `0.75 / 1.5`. */
export function ratioProgress(item: SeedingItem): string {
  if (item.ratio === null) return item.minimumRatio === null ? '—' : `— / ${formatRatio(item.minimumRatio)}`;
  if (item.minimumRatio === null) return formatRatio(item.ratio);
  return `${formatRatio(item.ratio)} / ${formatRatio(item.minimumRatio)}`;
}

/** Client seeding time and minimum, for example `30m / 2h`. */
export function seedTimeProgress(item: SeedingItem): string {
  if (item.seedingTimeSeconds === null) {
    return item.minimumSeedTimeSeconds === null
      ? '—'
      : `— / ${formatSeedTime(item.minimumSeedTimeSeconds)}`;
  }
  if (item.minimumSeedTimeSeconds === null) return formatSeedTime(item.seedingTimeSeconds);
  return `${formatSeedTime(item.seedingTimeSeconds)} / ${formatSeedTime(item.minimumSeedTimeSeconds)}`;
}

/** What is still needed to meet the obligation. */
export function remainingText(item: SeedingItem): string {
  const parts: string[] = [];
  if (item.remainingRatio !== null) parts.push(`ratio ${formatRatio(item.remainingRatio)}`);
  if (item.remainingSeedTimeSeconds !== null) {
    parts.push(`time ${formatSeedTime(item.remainingSeedTimeSeconds)}`);
  }
  return parts.length > 0 ? parts.join(', ') : '—';
}

/** Stable key for one seeding row: a cross-seed row can share an id with a download row. */
export function seedingItemKey(item: SeedingItem): string {
  return `${item.crossSeed ? 'cross' : 'download'}-${item.id}`;
}

export interface SeedingGroup {
  key: string;
  items: SeedingItem[];
}

/**
 * Groups a source torrent with its cross-seeded targets so related torrents
 * render together. The source comes first; targets follow by id.
 */
export function groupSeedingItems(items: readonly SeedingItem[]): SeedingGroup[] {
  const groups = new Map<string, SeedingItem[]>();
  for (const item of items) {
    const key = `${item.downloadClientId}:${item.sourceHash}`;
    const bucket = groups.get(key);
    if (bucket) bucket.push(item);
    else groups.set(key, [item]);
  }
  return [...groups.entries()].map(([key, group]) => ({
    key,
    items: [...group].sort(
      (left, right) => Number(left.crossSeed) - Number(right.crossSeed) || left.id - right.id
    )
  }));
}
