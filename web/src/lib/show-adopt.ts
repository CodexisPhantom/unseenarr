import type { components } from "./api/schema.js";
import type { AdoptFailure } from "./adopt.js";
import type { ShowLookup } from "./shows.js";

export type { AdoptFailure };
export type ShowScanFolder = components["schemas"]["ShowScanFolder"];
export type ShowScanStatus = components["schemas"]["ShowScanStatus"];
export type ShowScanFile = components["schemas"]["ShowScanFile"];
export type ShowAdoptItem = components["schemas"]["ShowAdoptItem"];
export type ShowAdoptResult = components["schemas"]["ShowAdoptResult"];

/** The show-kind quality profiles the adoption picker can choose from. */
export function showQualityProfiles<T extends { mediaKind: string }>(
  profiles: readonly T[],
): T[] {
  return profiles.filter((profile) => profile.mediaKind === "show");
}

/** A select value as an id, or null for the empty value. */
export function selectId(value: string): number | null {
  if (value === "") return null;
  const id = Number(value);
  return Number.isInteger(id) ? id : null;
}

/** The chosen profile when it is still offered, else the first offered, else null. */
export function pickQualityProfile<T extends { id: number }>(
  choice: number | null,
  profiles: readonly T[],
): T | null {
  return profiles.find((profile) => profile.id === choice) ?? profiles[0] ?? null;
}

/** A scanned show folder as the user reviews it: the proposed match, which can change. */
export interface ShowReviewRow {
  folder: ShowScanFolder;
  tmdbId: number | null;
  tvdbId: number | null;
  matchTitle: string | null;
  matchYear: number | null;
  posterPath: string | null;
  /** Chosen for adoption. */
  include: boolean;
  /** The user replaced the proposed match. */
  corrected: boolean;
}

export const showStatusNames: Record<ShowScanStatus, string> = {
  matched: "Matched",
  unmatched: "No match",
  duplicate: "Already in library",
  noVideo: "No video file",
};

/** Only a confident match is selected up front; the rest need a decision. */
export function showReviewRows(folders: readonly ShowScanFolder[]): ShowReviewRow[] {
  return folders.map((folder) => ({
    folder,
    tmdbId: folder.tmdbId ?? null,
    tvdbId: folder.tvdbId ?? null,
    matchTitle: folder.matchTitle ?? null,
    matchYear: folder.matchYear ?? null,
    posterPath: folder.posterPath ?? null,
    include: folder.status === "matched",
    corrected: false,
  }));
}

/** A folder can be adopted when it has a video file and a show to attach it to. */
export function showAdoptable(row: ShowReviewRow): boolean {
  return row.folder.files.length > 0 && (row.tmdbId !== null || row.tvdbId !== null);
}

/** Replaces the match of a row with a lookup result and selects the row. */
export function withShowMatch(row: ShowReviewRow, show: ShowLookup): ShowReviewRow {
  return {
    ...row,
    tmdbId: show.tmdbId > 0 ? show.tmdbId : null,
    tvdbId: show.tvdbId ?? null,
    matchTitle: show.title,
    matchYear: show.year ?? null,
    posterPath: show.posterPath ?? null,
    include: row.folder.files.length > 0,
    corrected: true,
  };
}

/** The rows that the next adopt call sends: the chosen ids of selected rows. */
export function selectedShowItems(rows: readonly ShowReviewRow[]): ShowAdoptItem[] {
  return rows
    .filter((row) => row.include && showAdoptable(row))
    .map((row) => ({
      folderName: row.folder.folderName,
      ...(row.tmdbId !== null ? { tmdbId: row.tmdbId } : {}),
      ...(row.tvdbId !== null ? { tvdbId: row.tvdbId } : {}),
    }));
}

function identity(row: ShowReviewRow): string | null {
  if (row.tmdbId !== null) return `tmdb:${row.tmdbId}`;
  if (row.tvdbId !== null) return `tvdb:${row.tvdbId}`;
  return null;
}

/** Other selected rows that point at the same show: only the first can be adopted. */
export function duplicateShowTargets(rows: readonly ShowReviewRow[]): Set<string> {
  const seen = new Set<string>();
  const repeated = new Set<string>();
  for (const row of rows) {
    if (!row.include || !showAdoptable(row)) continue;
    const key = identity(row);
    if (key === null) continue;
    if (seen.has(key)) repeated.add(key);
    seen.add(key);
  }
  return repeated;
}

/** `S01E01, S01E02` for the episodes a file covers, or nothing when it matches none. */
export function episodeLabels(file: ShowScanFile): string {
  return file.episodes
    .map(
      (episode) =>
        `S${String(episode.seasonNumber).padStart(2, "0")}E${String(episode.episodeNumber).padStart(2, "0")}`,
    )
    .join(", ");
}

/** How many of a folder's files match no episode and will not be stored. */
export function unmatchedFileCount(folder: ShowScanFolder): number {
  return folder.files.filter((file) => file.episodes.length === 0).length;
}

export interface ShowSummary {
  adopted: number;
  failed: number;
  /** Folders left out of the request. */
  skipped: number;
  files: number;
  unmatchedFiles: number;
}

export function summarizeShows(result: ShowAdoptResult, skipped: number): ShowSummary {
  return {
    adopted: result.adopted.length,
    failed: result.failed.length,
    skipped,
    files: result.adopted.reduce((total, show) => total + show.fileCount, 0),
    unmatchedFiles: result.adopted.reduce(
      (total, show) => total + show.unmatchedFileCount,
      0,
    ),
  };
}

/** The rows that stay on screen after an adopt: everything not adopted. */
export function remainingShowRows(
  rows: readonly ShowReviewRow[],
  result: ShowAdoptResult,
): ShowReviewRow[] {
  const adopted = new Set(result.adopted.map((show) => show.folderName));
  return rows
    .filter((row) => !adopted.has(row.folder.folderName))
    .map((row) => ({ ...row, include: false }));
}
