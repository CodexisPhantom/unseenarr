import { describe, expect, it } from "vite-plus/test";
import {
  duplicateShowTargets,
  episodeLabels,
  pickQualityProfile,
  remainingShowRows,
  selectId,
  selectedShowItems,
  showAdoptable,
  showQualityProfiles,
  showReviewRows,
  summarizeShows,
  unmatchedFileCount,
  withShowMatch,
  type ShowAdoptResult,
  type ShowScanFolder,
} from "./show-adopt.js";
import type { ShowLookup } from "./shows.js";

function folder(patch: Partial<ShowScanFolder>): ShowScanFolder {
  return {
    folderName: "Test Show",
    title: "Test Show",
    year: null,
    status: "matched",
    tmdbId: 1001,
    tvdbId: 2001,
    matchTitle: "Test Show",
    matchYear: 2020,
    posterPath: null,
    seasonFolder: true,
    files: [
      {
        relativePath: "Season 1/Test Show - S01E01 - Pilot WEBDL-1080p.mkv",
        size: 3000,
        episodes: [{ seasonNumber: 1, episodeNumber: 1 }],
      },
      {
        relativePath: "Season 1/random extras.mkv",
        size: 100,
        episodes: [],
      },
    ],
    ...patch,
  } as ShowScanFolder;
}

const unmatched = folder({
  folderName: "Mystery Show",
  title: "Mystery Show",
  status: "unmatched",
  tmdbId: null,
  tvdbId: null,
  matchTitle: null,
  matchYear: null,
});
const noVideo = folder({
  folderName: "Empty Show",
  status: "noVideo",
  tmdbId: null,
  tvdbId: null,
  matchTitle: null,
  matchYear: null,
  files: [],
});
const tvdbOnly = folder({ folderName: "Flat Show", tmdbId: null, tvdbId: 2002 });

describe("showQualityProfiles", () => {
  it("keeps only show profiles for the adoption picker", () => {
    const profiles = [
      { id: 1, name: "HD-1080p", mediaKind: "movie" },
      { id: 2, name: "Any", mediaKind: "show" },
      { id: 3, name: "Kids", mediaKind: "show" },
    ];
    expect(showQualityProfiles(profiles).map((profile) => profile.id)).toEqual([2, 3]);
  });
});

describe("selectId and pickQualityProfile", () => {
  it("maps the empty select value to null", () => {
    expect(selectId("")).toBeNull();
    expect(selectId("12")).toBe(12);
  });

  it("keeps a chosen profile when offered and falls back to the first", () => {
    const profiles = [
      { id: 2, name: "Any" },
      { id: 3, name: "Kids" },
    ];
    expect(pickQualityProfile(3, profiles)?.id).toBe(3);
    expect(pickQualityProfile(9, profiles)?.id).toBe(2);
    expect(pickQualityProfile(3, [])).toBeNull();
  });
});

describe("showReviewRows", () => {
  it("selects only confident matches", () => {
    const rows = showReviewRows([folder({}), unmatched, noVideo, tvdbOnly]);
    expect(rows.map((row) => row.include)).toEqual([true, false, false, true]);
  });

  it("selects nothing for an empty scan", () => {
    expect(showReviewRows([])).toEqual([]);
  });
});

describe("showAdoptable", () => {
  it("needs a video file and a TMDB or TVDB match", () => {
    const [matched, none, empty, flat] = showReviewRows([
      folder({}),
      unmatched,
      noVideo,
      tvdbOnly,
    ]);
    expect(showAdoptable(matched)).toBe(true);
    expect(showAdoptable(none)).toBe(false);
    expect(showAdoptable(empty)).toBe(false);
    expect(showAdoptable(flat)).toBe(true);
  });
});

describe("withShowMatch", () => {
  const lookup = {
    tmdbId: 1002,
    tvdbId: 2002,
    title: "Flat Show",
    year: 2020,
    posterPath: null,
  } as ShowLookup;

  it("replaces the match and selects the row", () => {
    const [row] = showReviewRows([unmatched]);
    const fixed = withShowMatch(row, lookup);
    expect(fixed).toMatchObject({
      tmdbId: 1002,
      tvdbId: 2002,
      matchTitle: "Flat Show",
      include: true,
      corrected: true,
    });
    expect(showAdoptable(fixed)).toBe(true);
  });

  it("sends both ids of a corrected match", () => {
    const [row] = showReviewRows([folder({})]);
    expect(selectedShowItems([withShowMatch(row, lookup)])).toEqual([
      { folderName: "Test Show", tmdbId: 1002, tvdbId: 2002 },
    ]);
  });

  it("keeps a TVDB-only match usable", () => {
    const [row] = showReviewRows([unmatched]);
    const fixed = withShowMatch(row, { ...lookup, tmdbId: 0 } as ShowLookup);
    expect(fixed.tmdbId).toBeNull();
    expect(selectedShowItems([fixed])).toEqual([
      { folderName: "Mystery Show", tvdbId: 2002 },
    ]);
  });
});

describe("selectedShowItems", () => {
  it("skips unselected and unadoptable rows", () => {
    const rows = showReviewRows([folder({}), unmatched, tvdbOnly]);
    rows[1].include = true;
    expect(selectedShowItems(rows)).toEqual([
      { folderName: "Test Show", tmdbId: 1001, tvdbId: 2001 },
      { folderName: "Flat Show", tvdbId: 2002 },
    ]);
  });
});

describe("duplicateShowTargets", () => {
  it("flags a show chosen twice, by TMDB or TVDB id", () => {
    const rows = showReviewRows([folder({}), folder({ folderName: "Test Show copy" })]);
    expect([...duplicateShowTargets(rows)]).toEqual(["tmdb:1001"]);
  });

  it("ignores unselected rows", () => {
    const rows = showReviewRows([folder({}), folder({ folderName: "Test Show copy" })]);
    rows[1].include = false;
    expect(duplicateShowTargets(rows).size).toBe(0);
  });
});

describe("episodeLabels and unmatchedFileCount", () => {
  it("labels episodes and counts files without one", () => {
    const [show] = showReviewRows([folder({})]);
    expect(episodeLabels(show.folder.files[0])).toBe("S01E01");
    expect(episodeLabels(show.folder.files[1])).toBe("");
    expect(unmatchedFileCount(show.folder)).toBe(1);
    expect(unmatchedFileCount(noVideo)).toBe(0);
  });
});

describe("summarizeShows and remainingShowRows", () => {
  const result: ShowAdoptResult = {
    adopted: [
      { folderName: "Test Show", showId: 1, fileCount: 5, unmatchedFileCount: 2 },
    ],
    failed: [{ folderName: "Flat Show", code: "show_exists", message: "exists" }],
  };

  it("counts adopted, failed, skipped and unmatched files", () => {
    expect(summarizeShows(result, 3)).toEqual({
      adopted: 1,
      failed: 1,
      skipped: 3,
      files: 5,
      unmatchedFiles: 2,
    });
  });

  it("keeps the folders that were not adopted, deselected", () => {
    const rows = showReviewRows([folder({}), tvdbOnly]);
    const left = remainingShowRows(rows, result);
    expect(left.map((row) => row.folder.folderName)).toEqual(["Flat Show"]);
    expect(left[0].include).toBe(false);
  });
});
