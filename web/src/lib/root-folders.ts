const UNITS = ['B', 'KB', 'MB', 'GB', 'TB', 'PB'];

/** What a root folder holds, in words a user picks from. */
export function mediaKindLabel(mediaKind: string): string {
	if (mediaKind === 'show') return 'TV shows';
	if (mediaKind === 'movie') return 'Movies';
	return mediaKind;
}

/** A size in bytes for a table cell, with 1024 as the step: `1.5 GB`. */
export function formatBytes(bytes: number | null | undefined): string {
  if (bytes === null || bytes === undefined || !Number.isFinite(bytes) || bytes < 0) return '—';
  let value = bytes;
  let unit = 0;
  while (value >= 1024 && unit < UNITS.length - 1) {
    value /= 1024;
    unit += 1;
  }
  const digits = unit === 0 || value >= 100 ? 0 : 1;
  return `${value.toFixed(digits)} ${UNITS[unit]}`;
}
