# 07 Release parsing and scoring

Status: reviewed (2026-11-16). Movies, with the TV rules in their own section
below (M7).

## Parsed fields

| Field | Example values |
|---|---|
| `title` | `The Matrix` |
| `year` | `1999` |
| `resolution` | 480p, 576p, 720p, 1080p, 2160p |
| `source` | CAM, TELESYNC, TELECINE, DVDSCR, DVD, HDTV, WEBDL, WEBRip, Bluray, Remux, BR-DISK |
| `quality` | Derived from source and resolution, a Radarr quality name |
| `codec` | x264, x265, AV1, XviD |
| `audio` | AAC, AC3, EAC3, DTS, DTS-HD MA, TrueHD, Atmos |
| `hdr` | HDR10, HDR10+, DV |
| `release_group` | `SPARKS` |
| `edition` | Director's Cut, Extended, IMAX, Remastered |
| `proper`, `repack`, `version` | revision of the same release |
| `languages` | From tags such as `FRENCH`, `MULTI`; default: unknown |
| `hardcoded_subs`, `3d` | flags |

## Qualities

Same names and order as Radarr, lowest to highest. Verify this list against
Radarr's `GET /api/v3/qualitydefinition` before implementing.

```
Unknown, WORKPRINT, CAM, TELESYNC, TELECINE, REGIONAL, DVDSCR, SDTV, DVD,
DVD-R, WEBDL-480p, WEBRip-480p, Bluray-480p, Bluray-576p, HDTV-720p,
WEBDL-720p, WEBRip-720p, Bluray-720p, HDTV-1080p, WEBDL-1080p, WEBRip-1080p,
Bluray-1080p, Remux-1080p, HDTV-2160p, WEBDL-2160p, WEBRip-2160p,
Bluray-2160p, Remux-2160p, BR-DISK, Raw-HD
```

Quality ids match Radarr's ids so the compat API can return them unchanged.

## Quality definitions (size limits)

As in Radarr: each quality has a minimum, a preferred and a maximum size in
megabytes per minute of runtime. The table is seeded with Radarr's defaults
and editable (`profiles:manage`). Instance import and the TRaSH guide's
quality sizes can overwrite it. A release whose size is outside minimum and
maximum is rejected. A movie without a known runtime skips the check.

The seed is the answer of `GET /api/v3/qualitydefinition` from a new Radarr
7.0.3, recorded in `fixtures/radarr/qualitydefinition.json`; a test compares
every row with it. Radarr gives no preferred size and no maximum from
Bluray-1080p up (no limit). Sizes are megabytes of 1024 x 1024 bytes per
minute. The check lives in `core` (`SizeLimits::check`); using it in
rejection and scoring is a separate issue. The API validates a change: the
minimum is 0 or more, the maximum is above 0 and not below the minimum, and
the preferred size lies between them. A change that fails validation is
refused with a 422 and nothing is stored; instance import skips a
definition whose limits fail validation instead of storing it.

A quality profile may also store its own limits per quality in
`quality_sizes`. A quality in that list uses the profile's limits instead
of the shared definition; qualities absent from it keep the shared limits.
A profile without its own sizes therefore uses the shared definitions.
Search, RSS sync and grab scoring use the effective limits of the profile
they score for.

## Quality profile

- An ordered list of qualities or quality groups, each allowed or not.
- `cutoff`: the quality at which upgrades stop.
- `upgradeAllowed`: whether a better release replaces an existing file.
- `language`: `any`, `original`, or one language, as in Radarr. Default
  `any`. Validation accepts only the ISO 639-1 codes Radarr lists, plus
  `nb` for Norwegian. A code outside that list could never be satisfied
  by a tagged release. Finer language preferences are expressed with
  language conditions in custom formats, which is how the TRaSH guides
  do it.
- Custom format scores: one score per custom format, default 0.
- `minFormatScore`: releases with a lower total score are rejected.
- `cutoffFormatScore`: upgrades for score stop when the file reaches it.
- `minUpgradeFormatScore`: smallest score gain that counts as an upgrade.
- `protocolPreference`: `none`, `prefer_usenet`, `prefer_torrent`,
  `only_usenet` or `only_torrent`. A profile with no preference inherits
  the global `scoring.protocol_preference` setting (docs/10). The stored
  column is null in that case, and an explicit `none` on a profile beats
  a global preference that is not `none`.
- `qualitySizes`: optional size limits per quality, each with `minSize`,
  `preferredSize` and `maxSize`. An empty list uses the shared
  `quality_definitions`. A show profile may set sizes only for TV
  qualities. The profile editor shows each quality's effective limits and
  whether they come from the profile or the shared definitions.

Groups need at least two qualities, a unique name, and an id of 1000 or
more. The profile editor edits the language and the format scores, and it
can form, rename and split groups, in the same dialog.

## Custom formats

Same model and JSON format as Radarr, so that formats exported from Radarr
and published by the TRaSH guides load unchanged. `fields` deserialize from
both Radarr's list form (`[{"name": "value", "value": 1080}]`) and the TRaSH
guide map form (`{"value": 1080}`), and serialize in the list form.

- A custom format is a name and a list of conditions (specifications).
- Each condition has a type, a value, `negate` and `required`.
- Matching is Radarr's rule: every required condition must match, and
  conditions are grouped by their `implementation` string. Each group needs
  at least one match, and a matching required condition counts toward its
  group, so a group of required conditions must have all of them match. A
  format with no conditions matches every release. `negate` flips one
  condition's own result before grouping.
- Condition types in V1 for a movie format: release title (regex), release
  group (regex), edition (regex), language, source, resolution, quality
  modifier (remux and others), size, indexer flag, year. A show format has
  the same list without edition, quality modifier and year, plus release
  type. Regexes use `fancy-regex`, because the
  guide data uses look-ahead and look-behind. A pattern matches
  case-insensitively and unanchored; an empty pattern matches nothing, and a
  pattern that does not compile does not match and does not panic.
- The flags of a release come from its indexer response
  ([08-integrations.md](08-integrations.md)). A release whose indexer sends
  no flag attributes carries no flags. Unseenarr has no per-indexer flag
  setting, so a flag is never attributed to a release that its indexer did
  not flag. The custom format test endpoint is the exception: it takes
  caller supplied flags.
- Validation rejects a condition whose type is not in the list for the kind
  of the format (the 422 field names the specification index), because the
  matcher would silently never match it, negated or not. A release type
  condition on a movie format is rejected there. So is an edition, quality
  modifier or year condition on a show format. Validation also rejects a
  release type condition whose value is not a known release type. It also
  rejects an empty regex pattern and size or year ranges that admit no
  release: size needs the maximum above the minimum (the lower bound is
  exclusive), and year needs the maximum at least the minimum and above 0.
- The total score of a release for a profile is the sum of the scores of the
  matching formats.
- Formats with `includeWhenRenaming` appear in the `{Custom Formats}` naming
  token.
- A test endpoint takes a release name and returns the matching formats and
  the score per profile.

### Indexer flags on existing files

The indexer flags of a grabbed release are stored on the `downloads` row and
copied to the `movie_files` or `episode_files` row the import records
(migration `m0051_indexer_flags`, [04-database.md](04-database.md)). Scoring
an existing file uses those stored flags, so an imported file scores the same
as the release it came from. An empty stored list means the release had no
flags.

Re-importing an existing file fills its null flags and keeps stored flags; a
release claim or promotion replaces the stored flags with those of the
claiming release.

A file with a null `indexer_flags` column has unknown flags: rows created
before the migration, files adopted from disk, and files from a Radarr or
Sonarr import whose `indexerFlags` was absent or unreadable. When the
comparison reaches a file with unknown flags, `IndexerFlagSpecification`
conditions are ignored on both sides of that comparison: the condition
neither matches nor blocks, a format made only of flag conditions does not
match, and a format with other conditions is judged on those conditions
alone. A TV release covering several episodes is compared against each
covered file with the release score that matches whether that file's flags
are known. The release's reported score ignores flag conditions when any
covered existing file has unknown flags. The same unknown rule applies when
the release is scored for the compat API and when a grab rechecks a cached
release.

## TRaSH guides

Unseenarr reads the JSON that the TRaSH guides publish in their repository
(custom formats, custom format groups, quality profiles with score sets,
quality sizes for Radarr). Verify the paths and file formats when the issue
is implemented.

- A scheduled task downloads the guide data and stores it locally.
- The guide browser lists everything with its description, searchable by
  name and by purpose (for example "HDR", "unwanted", "French audio").
- Applying shows a preview first: which custom formats are created or
  changed, which scores change in which profile, which quality sizes change.
- An applied item can be kept in sync. When the guide changes, the task
  updates synced items and reports what changed. Items the user edited are
  not overwritten; the user sees the difference and chooses.
- The data and its licence stay with the TRaSH guides project; the UI links
  to the guide page of each item.

## Rejection rules (in order)

1. The title or year does not match the movie.
2. Quality is not allowed in the profile.
3. The release is on the blocklist (normalized title match, see
   [06-state-machines.md](06-state-machines.md#blocklist)).
4. Size is outside the quality definition limits.
5. Language does not satisfy the profile language. A release name without a
   language tag counts as the movie's original language (verify against
   Radarr).
6. The custom format score is below `minFormatScore`.
7. The movie profile already has a file and upgrades are off, or both the
   quality cutoff and the format score cutoff are met.
8. The release is not better than the existing file.
9. The indexer has tags and shares none with the movie.
10. The protocol preference allows only the other protocol.
11. The release is a Usenet release older than the retention limit. The
    limit is the smaller positive value of the configured
    `scoring.retention_days` setting and the retention the indexer
    advertises in its Newznab caps. Zero or an absent value sets no limit
    on that side. A release with no posting date skips this rule.
12. The torrent reports fewer seeders than the configured minimum
    (`too_few_seeders`, see [10-configuration.md](10-configuration.md)).
    An indexer's own `minimumSeeders` wins over the configured
    `search.minimum_seeders` when set, and `0` turns the check off for that
    indexer. Usenet releases and torrents with no seeder count skip this
    rule.
13. The NZB is password protected (`password_protected`, see the Usenet
    note below). Torrents and NZBs without the flag skip this rule.

A rejected release is still listed in manual search, with its reasons.

## Scoring (accepted releases)

Compare in this order, first difference wins:

1. Quality rank in the profile.
2. Custom format score.
3. Revision: repack/proper version, higher wins.
4. Protocol preference: a release of the preferred protocol wins.
5. Indexer priority.
6. Protocol health, on one shared badness scale. A torrent counts by its
   seeders on a log scale, more is healthier. A Usenet release counts by
   its age on a log scale, newer is healthier, and an unknown age is the
   unhealthiest value. Both metrics saturate at a bucket of 6 (over
   300000 seeders, or an age over 36 years), so neither protocol wins
   every mixed comparison under no preference: a torrent with many
   seeders beats an old NZB, and a new NZB beats a torrent with few
   seeders.
7. Size, closest to the preferred size of the quality definition; larger
   wins when no preferred size is set.

Verify this order against Radarr's decision comparer before implementing.

## Grouping sources

One search result can have several indexer sources, as tracked by issue #736.
Sources share a result when they come from different indexers, use the same
protocol and revision, and one of these holds:

- both report the same non-empty info hash;
- at least one reports no info hash, their normalised release titles match,
  and their sizes lie within 5 percent of the larger size.

Normalisation follows the blocklist title rule: lowercase, with alphanumeric
runs separated by one space. A missing or zero size on either side prevents
grouping by title. Two different info hashes never group. A PROPER or REPACK
never groups with the original because the revision differs. Torrent and
Usenet sources never share a result.

Grouping is direct, not transitive: a source joins the first result whose
every source it matches. A result holds at most one source from each indexer
and at most one distinct info hash. A chain of releases whose neighbouring
sizes are close, or a source without a hash between two different hashes,
does not put the ends into one result.

The result carries the facts of its chosen source. An accepted source beats a
rejected one. Among sources of equal acceptance, the higher quality rank
wins, then the higher custom format score, then the higher coverage value
(the covered episode count in a season search, the negated covered count in
an episode search, and 0 for a movie), then the lower indexer priority, then
the higher seeder count, then a freeleech source with `G_Freeleech`, flag 1.
A tie keeps the scored order. Results are ranked again by the chosen source's
score, so a result's order follows the source that was chosen.

Every source is cached under its own release id, and a grab tries the chosen
source first and then the other accepted sources of the group in order
(docs/06-state-machines.md). The result's `id` is the
chosen source's id. Its `sources` list holds every source of the group,
chosen source first, with the source id, guid, indexer, size, seeders,
leechers, freeleech flag, accepted flag and rejection reasons. RSS sync does
not group sources: it scores and grabs each indexer's items as separate
candidates. Only manual movie and TV release searches group sources.

## Upgrade rules

A release upgrades the file of a movie profile when `upgradeAllowed` is on
and one of these is true:

- the existing quality is below the cutoff and the release has a higher
  quality rank;
- the quality is the same, the existing format score is below
  `cutoffFormatScore`, and the release scores at least
  `minUpgradeFormatScore` more;
- the quality and score are the same and the release is a higher revision.

## Missing search order

The scheduler records `last_search_at` on each wanted item: a movie
profile on its `movie_profiles` row, and a show profile on an
`episode_profile_searches` row for each episode and show profile pair
(migration `m0050_show_profile_search_order`). The episode's
`episodes.last_search_at` mirrors the latest search, and a show with no
linked show profile reads it directly. The column is null until the first
search. Each run orders every wanted item of a monitored movie or show by:

1. Never-searched items first (`last_search_at` null).
2. Oldest `last_search_at` first.
3. Episode items before movie profiles. Within episodes the tie breaks by
   show sort title, season number, episode number, primary profile first,
   show profile id and episode id. Within movie profiles it breaks by movie
   sort title, primary profile first, profile id and movie id.

The order is one list across movie profiles and the episode items of every
show profile. A run takes up to `search.missing_run_limit` items from the
front. Each episode and show profile pair is its own item, so a show with two
profiles uses two turns and the run limit counts searches, not shows. It writes
the item's search time when its search is attempted, whether or not an indexer returns an
acceptable release, so an item that finds nothing moves to the back for the
next cycle instead of holding the front. An item skipped before any search
(before minimum availability, no longer wanted, already downloading or in
flight) keeps its previous time. Because the times are stored in the
database, the order survives a restart.

When every episode of a season is wanted, the season pack is searched only
on the turn of the season's first wanted episode, and only when no wanted
episode of that season has an active download. The first wanted episode's
search time is written before the season search call. A grabbed pack marks
only the wanted episodes its release covers with the new search time and
skips them for the rest of the run. The other wanted episodes keep their own
turns. If no pack is grabbed, or the grabbed release does not cover the
current episode, that episode is searched on its own in the same item turn.

One item turn can make up to two indexer searches, the season search and the
episode search. Both count in `summary.searched`. When the season search
reaches the run limit, the current episode's own search still runs, so the
run can exceed the limit by at most one search. An episode is never stamped
and then left unsearched because of the limit.

## Automatic indexer ranking

Automatic searches (missing search, search on add, retry after a failed
download and compat search commands) rank indexers by past results when
`search.rank_automatic_indexers` is on (`true` by default). Manual searches
never use the ranking, and turning the setting off restores the previous
behaviour of querying every eligible indexer in one group.

Each automatic search records one outcome per queried indexer: the media kind
(`movie` or `show`), the best accepted release quality, whether any release
came back, whether one was accepted, and whether an accepted release met both
the quality cutoff and `cutoffFormatScore`. Ranking weights cutoff hits more
than accepted matches, accepted matches more than raw results, and a quality
at or above the cutoff of the current profile more than one below it. The
grade is computed against the current profile quality cutoff: accepted rows
whose quality is at or above that cutoff count as cutoff hits. Stored history
has no format score per row, so with a non-zero `cutoffFormatScore` an
accepted row at or above the quality cutoff counts as a cutoff hit even when
its format score was below the cutoff. Ties break by the indexer priority
(lower wins) and then name. The counters live in `indexer_ranking`
(docs/04-database.md).

Indexers are queried in groups:

- A new indexer is in the first group for its first 3 automatic searches, so
  it builds a record even when a better indexer would already meet the
  cutoff.
- An indexer with no returned result for 7 days gets a test search, at most
  once per 24 hours. It joins the first group of that search.
- The other indexers are ordered by grade, score, priority and name, then
  split into groups of at most 4 indexers. Each group runs in parallel.

The first group is not limited to 4 indexers: every indexer due a trial or test
search joins it together, so a fresh install or a long quiet period can query
several indexers in parallel. The 4-indexer limit applies to the ranked groups.

After a group answers, if any accepted release meets both the quality cutoff
and `cutoffFormatScore`, the search stops. Later indexers are not queried and
the log names each one with the reason that an earlier group met the cutoff.
Every other skip logs its reason too: back-off, a reached limit, a reserved
share, unreadable settings or an unusable kind.

While the setting is on, automatic searches, RSS polls and automatic grabs keep
part of a query or grab limit free for manual searches and grabs. A limit of 2
or more keeps a fifth of the limit rounded down, with at least one slot. For
example, a limit of 10 keeps 2 slots for manual use and lets automatic searches
use 8. The skip message names the limit and the reserved share. A limit of 1
keeps no reserve. Prowlarr feed searches and downloads requested by a calling
app count as manual use and can spend the whole limit.

## Implementation notes

The rules live in `crates/core/src/scoring.rs`, including the blocklist
(rule 3), the format score rule (rule 6) and the custom format score step
of the comparison (step 2). All three upgrade paths above are implemented
there: a higher quality rank while the existing file is below the quality
cutoff, a format score gain of at least `minUpgradeFormatScore` while the
existing score is below `cutoffFormatScore`, and a higher revision at the
same quality and score. Choices the doc left open:

- `rank` lists every rule a release breaks, in the order above, and sorts
  accepted releases before rejected ones. A rejected release is ordered like
  an accepted one, so manual search stays stable.
- Releases are compared by their position in the profile; the members of a
  quality group are equal. Indexer priority is 1 to 50 and a lower number
  wins. Seeders are rounded on a `log10(seeders + 1)` scale. The title and the
  guid end every tie, so the order does not depend on the input order.
- A release is equal to the existing file when its position in the profile
  and its revision are the same. It is not an upgrade. When the existing file
  is at or above the cutoff, only a higher revision of the same quality
  replaces it; every other release is rejected with "cutoff met".
- Title match ignores case and punctuation, folds diacritics and drops a
  leading whole word "the", so a TMDB title with an accent (`Amélie Poulain`,
  `Beyoncé Movie`) matches the unaccented scene name (`Amelie Poulain`,
  `Beyonce Movie`). The same rule applies to TV title matching,
  leading-episode file matching (`tv_release::title_matches_show`) and
  confident library adoption matches (`library::same_title`). A release
  without a year matches; a release with another year does not.
- Release-group extraction mirrors the TV parser: repost suffixes after the
  group (`-NTb-Obfuscated`, `-NTb-rp`) are stripped, a two-part hyphen ending
  (`-YTS-MX`) is one group, a trailing language word after the group
  (`-SKGTV English`) does not hide it, and a trailing tag (codec, source,
  audio, HDR, resolution, revision or language) or a pure number is no group.
  A bracket group may contain spaces, dots, underscores and hyphens
  (`[YTS.MX]`, `[My Group]`); a bracket tag is no group.
- A release with no language tag counts as the original language of the
  movie or show. A `MULTI` release satisfies any language.
- A movie stores its original language (`movies.original_language`, from
  TMDB at add and refresh time, migration m0037). A show stores it too
  (`shows.original_language`, from TMDB or TVDB at add and refresh time,
  migration m0059). Rows added before the migration hold null until a
  refresh fills the column, and scoring then gives an untagged release the
  benefit of the doubt. The parser reads the English name tag of every
  language Radarr lists, so every code profile validation accepts can be
  satisfied by a tagged release. TVDB sends ISO 639-2 codes, which are
  stored as their ISO 639-1 form.
- A quality without size limits, a release without a size and a movie without
  a runtime skip the size check.
- `search.minimum_seeders` (default 1 in [10-configuration.md](10-configuration.md),
  0 turns the check off) rejects a torrent that reports fewer seeders with
  `too_few_seeders`. Usenet releases and torrents with no seeder count skip
  the check, because neither can be shown to be below the minimum. The check
  runs in manual search, missing search and RSS sync for movies and for TV,
  and a hand grab does not override it.
- Usenet (M9): `Candidate` accepts either a torrent (`torznab::Release`) or a
  Usenet release (`newznab::NzbRelease`) via `ReleaseRef`. `ProtocolPreference`
  (`None`, `PreferUsenet`, `PreferTorrent`, `OnlyUsenet`, `OnlyTorrent`) can be
  resolved per profile with a global fallback via `ProtocolPreference::resolve`.
  The profile value is the `protocol_preference` column on
  `quality_profiles` (null inherits), the global value is the
  `scoring.protocol_preference` setting, and manual search, the missing
  search and RSS sync all pass the resolved preference into scoring.
  - Rejection: `OnlyUsenet` / `OnlyTorrent` reject the other protocol with
    `protocol_not_allowed`. The retention limit for one release is the
    smaller positive value of the configured `scoring.retention_days`
    setting and the retention the indexer advertises in its Newznab caps
    (`Candidate::indexer_retention_days`, threaded from the caps of the
    indexer that returned the release). When a limit applies and `now` is
    supplied, a Usenet release whose age in whole hours (from `usenetdate`,
    falling back to `pubDate`) exceeds the limit times 24 is rejected with
    `retention_exceeded`; torrents and releases without a timestamp skip
    the retention check. The same two rules apply to TV releases as rules
    14 and 15 below.
  - Password protected NZBs are rejected with code `password_protected`
    (movie rule 13, TV rule 17). The Newznab `password` attribute is a
    flag (0 or 1 in the recorded feeds), not the password itself, so
    Unseenarr has no password to pass to SABnzbd. A protected release is
    never sent to the client. It fails at search with its reason listed,
    and the next best accepted release is grabbed instead of downloading
    an NZB that cannot unpack and then taking the blocklist path.
    Torrents and NZBs without the flag are not affected.
  - Scoring: protocol preference breaks ties right after revision and
    before indexer priority (for TV, right after the coverage step).
    Protocol health uses one shared badness scale (step 6 above) for
    movies and TV alike, so the order stays total when both protocols
    mix. Within one protocol the scale keeps the old order: seeders for
    torrents, age in hours on a `log10(age_hours + 1)` scale for Usenet
    (smaller/newer wins; known age beats unknown), and releases in the
    same bucket fall through to size.

## Test table

Every row is asserted by `crates/core/src/release/tests.rs`. Expected values
follow Radarr's parsing rules. No live Radarr `/api/v3/parse` recording is
stored in the repository, so a row found to differ in a real Radarr should be
corrected here and in the test together.

| Release name | Title | Year | Quality | Group | Notes |
|---|---|---|---|---|---|
| `The.Matrix.1999.1080p.BluRay.x264-SPARKS` | The Matrix | 1999 | Bluray-1080p | SPARKS | |
| `The.Matrix.1999.2160p.UHD.BluRay.REMUX.HDR.HEVC.TrueHD.7.1.Atmos-FGT` | The Matrix | 1999 | Remux-2160p | FGT | HDR10, Atmos |
| `Dune.Part.Two.2024.2160p.WEB-DL.DDP5.1.Atmos.DV.HDR.H.265-FLUX` | Dune Part Two | 2024 | WEBDL-2160p | FLUX | DV, HDR10 |
| `Dune.Part.Two.2024.1080p.WEBRip.x265.10bit.AAC5.1-GROUP` | Dune Part Two | 2024 | WEBRip-1080p | GROUP | |
| `Oppenheimer.2023.IMAX.1080p.BluRay.REMUX.AVC.DTS-HD.MA.5.1-TRiToN` | Oppenheimer | 2023 | Remux-1080p | TRiToN | edition IMAX |
| `Blade.Runner.1982.The.Final.Cut.720p.BluRay.x264-AMIABLE` | Blade Runner | 1982 | Bluray-720p | AMIABLE | edition The Final Cut |
| `Some.Movie.2023.REPACK.1080p.WEB.H264-NAISU` | Some Movie | 2023 | WEBDL-1080p | NAISU | repack, bare `WEB` |
| `Some.Movie.2023.PROPER.720p.HDTV.x264-GROUP` | Some Movie | 2023 | HDTV-720p | GROUP | proper |
| `Some.Movie.2024.HDCAM.x264-GROUP` | Some Movie | 2024 | CAM | GROUP | |
| `Some.Movie.2024.TS.XviD-GROUP` | Some Movie | 2024 | TELESYNC | GROUP | |
| `Some.Movie.2010.DVDRip.XviD-GROUP` | Some Movie | 2010 | DVD | GROUP | |
| `Some.Movie.2015.COMPLETE.BLURAY-GROUP` | Some Movie | 2015 | BR-DISK | GROUP | |
| `Le.Fabuleux.Destin.d.Amelie.Poulain.2001.FRENCH.1080p.BluRay.x264-GROUP` | Le Fabuleux Destin d Amelie Poulain | 2001 | Bluray-1080p | GROUP | language French |
| `2001.A.Space.Odyssey.1968.1080p.BluRay.x264-GROUP` | 2001 A Space Odyssey | 1968 | Bluray-1080p | GROUP | year-like title |
| `Some Movie (2019) [1080p] [BluRay] [YTS.MX]` | Some Movie | 2019 | Bluray-1080p | YTS.MX | bracket style |
| `Some.Movie.2019.1080p.x264-GROUP` | Some Movie | 2019 | Unknown | GROUP | resolution without source |
| `Some.Movie.2019.1080p.WEB-DL.x264-NTb-Obfuscated` | Some Movie | 2019 | WEBDL-1080p | NTb | repost suffix stripped |
| `Some.Movie.2019.1080p.BluRay.x264-YTS-MX` | Some Movie | 2019 | Bluray-1080p | YTS-MX | two-part group |
| `Some Movie (2019) [1080p] [BluRay] [My Group]` | Some Movie | 2019 | Bluray-1080p | My Group | bracket group with space |

## TV (M7)

Release names for shows. Everything above applies unless this section
changes it. Expected values are verified against Sonarr's parsing rules (see
"TV test table" below). No live Sonarr `/api/v3/parse` recording is stored in
the repository.

### Parsed fields for TV

These are added to the fields of the first table. `edition` does not apply.
A year in the name is the show's year; it tells shows with the same title
apart.

| Field | Example values |
|---|---|
| `title` | `The Expanse`, `Doctor Who` (a year in the name goes to `year`) |
| `season` | `3`; `0` for the specials; a list for a multi-season pack |
| `episodes` | `[4]`, `[4, 5]`, `[4, 5, 6]` |
| `absolute_episodes` | `[112]`, `[5, 6, 7, 8]` (anime) |
| `air_date` | `2024-05-17` (daily) |
| `release_type` | `episode`, `multi_episode`, `season_pack`, `multi_season_pack` |
| `version` | `2` for `v2` in an anime name; same role as `proper` and `repack` |
| `hash` | `ABCD1234`, the CRC32 that anime groups put in brackets |

Forms the parser reads:

| Form | Example | Result |
|---|---|---|
| Season and episode | `S03E04`, `3x04` | season 3, episode 4 |
| Several episodes in one release | `S03E04E05`, `S03E04-E06`, `S03E04-06` | season 3, episodes 4 to 5 or 4 to 6, `multi_episode` |
| Season pack | `S03`, `Season.3`, `S03.COMPLETE` | season 3, no episodes, `season_pack` |
| Several seasons | `S01-S03` | `multi_season_pack` |
| Special | `S00E01` | season 0, episode 1 |
| Air date | `2024.05.17`, `2024-05-17` | `air_date` |
| Anime, absolute | `[Group] Show - 112 [1080p]` | `absolute_episodes` 112 |
| Anime, revision | `[Group] Show - 112v2 [1080p]` | absolute 112, `version` 2 |
| Anime, range or batch | `[Group] Show - 05-08`, `[Group] Show (01-28) [BD 1080p]` | absolute range; a batch is a `season_pack` over the episodes in the range |

Matching a parsed name to the show's episodes:

1. Find the show by its normalised title (lower case, no punctuation, no
   leading "the", no year) among its title, original title and its aliases.
   A year in the name must equal the show's year. This is the movie rule, with
   aliases. An alias shared with another show's title, original title or
   alias is not used in RSS matching, manual search or import matching, so
   the release matches neither show at random.
2. Find the episodes by the series type: season and episode number for
   `standard` (and for any show when the name has them), air date for `daily`,
   absolute number for `anime`. A name that matches no episode is rejected
   with the reason. When an alias ends in a season marker such as `II`, `S2`,
   `Season 2` or `2nd Season` and its base matches a show title, original title
   or another alias, the release is matched by that season and episode instead
   of its absolute number.
3. A name with a season and no episode is a season pack of that season.

The target rules for a season in the show title and for scene mappings are in
[Anime season and scene numbering](#anime-season-and-scene-numbering). The TV
test table below asserts the parser as it is now. The design table in that
section gives the target values for #793 and #795.

### Qualities for TV

One `Quality` enum in `core` serves movies and shows, with the ids of
Radarr, which is what the V1 tables store. A show profile may allow only
these qualities: `Unknown`, `SDTV`, `DVD`, `WEBDL-480p`, `WEBRip-480p`,
`Bluray-480p`, `Bluray-576p`, `HDTV-720p`, `WEBDL-720p`, `WEBRip-720p`,
`Bluray-720p`, `HDTV-1080p`, `WEBDL-1080p`, `WEBRip-1080p`, `Bluray-1080p`,
`Remux-1080p`, `HDTV-2160p`, `WEBDL-2160p`, `WEBRip-2160p`, `Bluray-2160p`,
`Remux-2160p`, `Raw-HD`. The movie-only qualities (`WORKPRINT`, `CAM`,
`TELESYNC`, `TELECINE`, `REGIONAL`, `DVDSCR`, `DVD-R`, `BR-DISK`) are never
parsed from a TV name and never offered in a show profile.

Default order of a new show profile, lowest to highest, as Sonarr's default
quality definitions weigh them (a slash joins qualities of equal weight, which
Sonarr groups): `Unknown`, `SDTV`, `WEBRip-480p` / `WEBDL-480p`, `DVD`,
`Bluray-480p`, `Bluray-576p`, `HDTV-720p`, `HDTV-1080p`, `Raw-HD`,
`WEBRip-720p` / `WEBDL-720p`, `Bluray-720p`, `WEBRip-1080p` / `WEBDL-1080p`,
`Bluray-1080p`, `Remux-1080p`, `HDTV-2160p`, `WEBRip-2160p` / `WEBDL-2160p`,
`Bluray-2160p`, `Remux-2160p`. The order differs from the movie order above
(for example `HDTV-1080p` is above `Bluray-720p` there and below it here).
Source: `Quality.cs` in Sonarr, read on 2026-11-25. Check it against
`GET /api/v3/qualitydefinition` of a new Sonarr, as for movies.

Quality ids: Sonarr and Radarr give the same id to every quality they share,
except four. Unseenarr stores Radarr's ids. The Sonarr compat layer translates
these four in both directions:

| Quality (Sonarr's name) | Unseenarr and Radarr id | Sonarr id |
|---|---|---|
| `Bluray-480p` | 20 | 13 |
| `Bluray-576p` | 21 | 22 |
| `Remux-1080p` (`Bluray-1080p Remux`) | 30 | 20 |
| `Remux-2160p` (`Bluray-2160p Remux`) | 31 | 21 |

Both tables come from the two `Quality.cs` files read on 2026-11-25. The
translation table lives in `arr-compat`. A test there asserts the four pairs
in both directions.

### Quality definitions for TV

The `show` rows of `quality_definitions` carry the defaults from Sonarr's
`DefaultQualityDefinitions` in its source, at Radarr quality ids. A test in
`crates/db/src/quality_definitions.rs` compares every show row with those
values. No recording of `GET /api/v3/qualitydefinition` from a live Sonarr
backs this table yet, so there is no `fixtures/sonarr/qualitydefinition.json`.
Units and validation are as for movies (megabytes per minute, editable with
`profiles:manage`).

The size of a release is divided by the runtime of the episodes it covers:
`size / (sum of runtimes)`. For a pack that is the average per episode, which
is Sonarr's rule. The runtime of an episode is its own, else the show's; a
covered episode without any runtime skips the check. A show profile's own
`qualitySizes` replace the shared TV definitions for the qualities they
list, as they do for movies.

### Custom formats for TV

Custom formats of kind `show` use the same model and JSON. The conditions of
Sonarr are: release title, release group, language, source, resolution, size,
indexer flag and release type (`episode`, `multi_episode`, `season_pack`,
`multi_season_pack`). Edition, year and quality modifier are movie conditions
and do not exist for shows. A profile scores only formats of its own kind.

The release type condition takes a Sonarr release type id or name. It matches
the release type the TV parser assigns to the release name. TV scoring adds
up the scores of the matching show formats. That total feeds rule 10 below,
the per-episode upgrade checks and the comparison order, as in movie scoring.
An existing episode file counts with the score its stored facts produce under
the same formats. A movie format never scores a TV release, and a show format
never scores a movie release.

### Rejection rules for TV (in order)

Replaces the list for movies when the target is an episode.

1. The title does not match the show or an alias, or the year differs.
2. The name matches no episode of the show (numbering, air date or absolute
   number). The reason names which.
3. The release is a multi-season pack (grabbed by hand only), or a split
   episode such as `S01E01A`.
4. A covered episode is not a wanted episode of the profile: unmonitored,
   not aired, or already has a file the release would not upgrade. This is
   why a pack for a season with unwanted episodes is rejected. Sonarr
   accepts such a pack when it upgrades enough episodes; Unseenarr takes the
   simpler rule and downloads those episodes one by one.
5. A covered episode is in an active download of the same show profile.
6. Quality is not allowed in the profile.
7. The release is on the blocklist of the show.
8. Size is outside the quality definition limits (rule above).
9. Language does not satisfy the profile language.
10. The custom format score is below `minFormatScore`.
11. The profile has a file for a covered episode and upgrades are off, or
    both cutoffs are met.
12. The release is not better than the files it replaces, or a file on disk
    covers more episodes than the release (a single episode never replaces a
    multi-episode file).
13. The indexer has tags and shares none with the show.
14. The protocol preference allows only the other protocol.
15. The release is a Usenet release older than the retention limit (the
    movie rule 11, with the same configured and advertised limits).
16. The torrent reports fewer seeders than `search.minimum_seeders`
    (`too_few_seeders`). Usenet releases and torrents with no seeder count
    skip this rule.
17. The NZB is password protected (the movie rule 13). A protected
    season pack is rejected as a whole.

A rejected release is still listed in manual search, with its reasons. A
hand grab may override rules 3 and 4 (a multi-season pack, a pack that covers
unwanted episodes); it never overrides rule 5, because two active downloads
of one profile cannot cover the same episode. It does not override rule 16
either, or rule 17, because Unseenarr has no password to give SABnzbd.

### Season search

For each show profile and season, the missing search does this:

1. When every episode of the season is a wanted episode of the profile, search
   for the season and take the best accepted release. A pack wins over
   several single-episode releases of equal rank.
2. Otherwise, or when step 1 finds nothing acceptable, search for each wanted
   episode on its own.

Scoring uses the order for movies, with one step added after the revision:
in a season search the release that covers more of the wanted episodes wins;
in an episode search the release that covers fewer wins. The protocol
preference step follows the coverage step, as the movie order puts it after
the revision. Verify against Sonarr's decision comparer. A revision
(`proper`, `repack`, anime `v2`) counts as for movies.

The search after a failed show download uses the show profile of the failed
download. When every episode of the season is wanted for that profile, it
searches the season pack first and falls back to each failed episode, as
the missing search does.

### Upgrade rules for TV

The upgrade rules for movies apply per episode and per show profile. A release
that covers several episodes is an upgrade only when it upgrades every one of
them (or fills a missing one). After an import, a file that no longer covers
any episode of its profile is deleted; a multi-episode file that still covers
another episode stays.

### TV test table

Expected values verified against Sonarr's parsing rules (`Parser.cs`,
`QualityParser.cs`, `ReleaseGroupParser.cs` and `Quality.cs` on Sonarr
`develop`). In Sonarr, a resolution without a source tag (such as `(1080p)` or
`[720p]` in anime releases) maps to `HDTV-1080p` / `HDTV-720p` (or `SDTV` for
480p/540p/576p). Every row is asserted by `crates/core/src/tv_release/tests.rs`.

| Release name | Title | Numbering | Quality | Group | Notes |
|---|---|---|---|---|---|
| `The.Expanse.S03E04.1080p.WEB-DL.DD5.1.H.264-GROUP` | The Expanse | S03E04 | WEBDL-1080p | GROUP | |
| `The.Expanse.S03E04E05.1080p.WEB-DL.DD5.1.H.264-GROUP` | The Expanse | S03E04, E05 | WEBDL-1080p | GROUP | multi-episode |
| `The.Expanse.S03E04-E06.720p.HDTV.x264-GROUP` | The Expanse | S03E04 to E06 | HDTV-720p | GROUP | multi-episode, range |
| `The.Expanse.S03E04-06.720p.HDTV.x264-GROUP` | The Expanse | S03E04 to E06 | HDTV-720p | GROUP | multi-episode, short range |
| `The.Expanse.3x04.720p.HDTV.x264-GROUP` | The Expanse | S03E04 | HDTV-720p | GROUP | `3x04` form |
| `The.Expanse.S03E04.PROPER.1080p.WEB.H264-GROUP` | The Expanse | S03E04 | WEBDL-1080p | GROUP | proper, bare `WEB` |
| `The.Expanse.S03E04.REPACK.2160p.WEB-DL.DDP5.1.Atmos.DV.HDR.H.265-GROUP` | The Expanse | S03E04 | WEBDL-2160p | GROUP | repack, DV, HDR10, Atmos |
| `The.Expanse.S03E04.1080p.BluRay.x264-GROUP` | The Expanse | S03E04 | Bluray-1080p | GROUP | |
| `The.Expanse.S03E04.2160p.UHD.BluRay.REMUX.HDR.HEVC-GROUP` | The Expanse | S03E04 | Remux-2160p | GROUP | HDR10, x265, Sonarr calls it `Bluray-2160p Remux` |
| `The.Expanse.S03E04.1080p.BluRay.REMUX.AVC.DTS-HD.MA.5.1-GROUP` | The Expanse | S03E04 | Remux-1080p | GROUP | x264, Sonarr calls it `Bluray-1080p Remux` |
| `The.Expanse.S03E04.HDTV.x264-GROUP` | The Expanse | S03E04 | SDTV | GROUP | |
| `The.Expanse.S03E04.DVDRip.XviD-GROUP` | The Expanse | S03E04 | DVD | GROUP | |
| `The.Expanse.S03E04.WEBRip.x264-GROUP` | The Expanse | S03E04 | WEBRip-480p | GROUP | no resolution |
| `The.Expanse.S03E04.WEB-DL.x264-GROUP` | The Expanse | S03E04 | WEBDL-480p | GROUP | no resolution |
| `The.Expanse.S03E04.480p.BluRay.x264-GROUP` | The Expanse | S03E04 | Bluray-480p | GROUP | |
| `The.Expanse.S03E04.576p.BluRay.x264-GROUP` | The Expanse | S03E04 | Bluray-576p | GROUP | |
| `The.Expanse.S03E04.720p.BluRay.x264-GROUP` | The Expanse | S03E04 | Bluray-720p | GROUP | |
| `The.Expanse.S03E04.2160p.UHD.BluRay.x265-GROUP` | The Expanse | S03E04 | Bluray-2160p | GROUP | x265 |
| `The.Expanse.S03E04.720p.WEBRip.x264-GROUP` | The Expanse | S03E04 | WEBRip-720p | GROUP | |
| `The.Expanse.S03E04.1080p.AMZN.WEBRip.DDP5.1.x264-NTb` | The Expanse | S03E04 | WEBRip-1080p | NTb | |
| `The.Expanse.S03E04.2160p.NF.WEBRip.DDP5.1.x265-FLUX` | The Expanse | S03E04 | WEBRip-2160p | FLUX | x265 |
| `The.Expanse.S03E04.1080p.HDTV.x264-GROUP` | The Expanse | S03E04 | HDTV-1080p | GROUP | |
| `The.Expanse.S03E04.2160p.HDTV.x265-GROUP` | The Expanse | S03E04 | HDTV-2160p | GROUP | x265 |
| `The.Expanse.S03E04.1080i.HDTV.DD5.1.MPEG2-TrollHD` | The Expanse | S03E04 | Raw-HD | TrollHD | MPEG2 HDTV |
| `The.Expanse.S03E04.Raw-HD.ts` | The Expanse | S03E04 | Raw-HD | | Raw-HD tag |
| `The.Expanse.S03.E04.1080p.WEB-DL.x264-GROUP` | The Expanse | S03E04 | WEBDL-1080p | GROUP | dot between season and episode |
| `The Expanse - S03 - E04 - 720p.HDTV.x264-GROUP` | The Expanse | S03E04 | HDTV-720p | GROUP | separated season and episode |
| `The.Expanse.S03.Ep.04.1080p.BluRay.x264-GROUP` | The Expanse | S03E04 | Bluray-1080p | GROUP | `Ep.` form |
| `The.Expanse.Season.3.Episode.04.1080p.WEB-DL.x264-GROUP` | The Expanse | S03E04 | WEBDL-1080p | GROUP | `Season Episode` form |
| `The.Expanse.S03.04.1080p.BDRip.x264-GROUP` | The Expanse | S03E04 | Bluray-1080p | GROUP | `S03.04` form |
| `The.Expanse.103.720p.HDTV.x264-DIMENSION` | The Expanse | S01E03 | HDTV-720p | DIMENSION | SEE numbering |
| `The.Expanse.1013.720p.HDTV.x264-DIMENSION` | The Expanse | S10E13 | HDTV-720p | DIMENSION | SSEE numbering |
| `The.Expanse.S2016E14.720p.HDTV.x264-GROUP` | The Expanse | S2016E14 | HDTV-720p | GROUP | 4-digit year season |
| `The.Expanse.S03E115.DVDRip.XviD-OSiTV` | The Expanse | S03E115 | DVD | OSiTV | 3-digit episode |
| `S03E09.720p.HDTV.x264-GROUP` | | S03E09 | HDTV-720p | GROUP | no title |
| `The.Expanse.S03E04.S03E05.720p.HDTV.x264-DIMENSION` | The Expanse | S03E04, E05 | HDTV-720p | DIMENSION | multi-episode, repeated SxxExx |
| `The.Expanse.S03E04.E05.1080p.WEB-DL.x264-GROUP` | The Expanse | S03E04, E05 | WEBDL-1080p | GROUP | multi-episode, separated E |
| `The.Expanse.S03E04-05-06.1080p.BluRay.x264-GROUP` | The Expanse | S03E04 to E06 | Bluray-1080p | GROUP | multi-episode, triple dash |
| `The.Expanse.2x04.2x05.720p.BluRay-FUTV` | The Expanse | S02E04, E05 | Bluray-720p | FUTV | multi-episode, repeated NxEE |
| `The.Expanse.2x04-06.720p.HDTV.x264-GROUP` | The Expanse | S02E04 to E06 | HDTV-720p | GROUP | multi-episode, NxEE range |
| `The.Expanse.S01E99-100.1080p.WEB-DL.x264-GROUP` | The Expanse | S01E99, E100 | WEBDL-1080p | GROUP | multi-episode, 2 to 3 digits |
| `The.Expanse.Season.01.Episode.05-06.720p.WEB-DL.x264-GROUP` | The Expanse | S01E05, E06 | WEBDL-720p | GROUP | multi-episode, word range |
| `The.Expanse.S01E01A.1080p.WEB-DL.x264-GROUP` | The Expanse | S01E01 | WEBDL-1080p | GROUP | split episode |
| `The.Expanse.S06E01b.Fade.Out.1080p.DSNP.WEB-DL.AAC2.0.H.264-FLUX` | The Expanse | S06E01 | WEBDL-1080p | FLUX | split episode |
| `The.Expanse.S01E01.Part.1.1080p.WEB-DL.x264-GROUP` | The Expanse | S01E01 | WEBDL-1080p | GROUP | split episode, part 1 |
| `The.Expanse.S01E01.Part2.720p.HDTV.x264-GROUP` | The Expanse | S01E01 | HDTV-720p | GROUP | split episode, part 2 |
| `Doctor.Who.2005.S01E01.1080p.WEB-DL.x264-GROUP` | Doctor Who | S01E01 | WEBDL-1080p | GROUP | year 2005 |
| `Doctor.Who.(2005).S01E01.1080p.BluRay.x264-GROUP` | Doctor Who | S01E01 | Bluray-1080p | GROUP | year 2005, parenthesised year |
| `24.S01E01.720p.HDTV.x264-GROUP` | 24 | S01E01 | HDTV-720p | GROUP | numeric title |
| `1923.S01E01.1080p.WEB-DL.x264-GROUP` | 1923 | S01E01 | WEBDL-1080p | GROUP | year-like numeric title |
| `1923.2022.S01E01.1080p.WEB-DL.x264-GROUP` | 1923 | S01E01 | WEBDL-1080p | GROUP | year 2022, numeric title with year |
| `Shameless.US.S02E03.1080p.WEB-DL.x264-GROUP` | Shameless US | S02E03 | WEBDL-1080p | GROUP | country suffix |
| `Brooklyn.Nine-Nine.S01E01.1080p.BluRay.x264-GROUP` | Brooklyn Nine-Nine | S01E01 | Bluray-1080p | GROUP | hyphenated title |
| `The.Expanse.S00E01.1080p.WEB-DL.x264-GROUP` | The Expanse | S00E01 | WEBDL-1080p | GROUP | special |
| `The.Expanse.S00E01E02.1080p.BluRay.x264-GROUP` | The Expanse | S00E01, E02 | Bluray-1080p | GROUP | special, multi-episode |
| `[Impatience] Show - 0x01 [720p][34073169].mkv` | Show | S00E01 | HDTV-720p | Impatience | special, hash 34073169 |
| `Series Title S01E11.5 [SP] [1080p].mkv` | Series Title | S01E11 | HDTV-1080p | | special, decimal SP |
| `[DeadFish] Frieren - 01 - OVA [BD][720p][AAC]` | Frieren | absolute 1 | Bluray-720p | DeadFish | special, OVA |
| `The.Expanse.S03.1080p.BluRay.x264-GROUP` | The Expanse | S03 | Bluray-1080p | GROUP | season pack |
| `The.Expanse.Season.3.1080p.BluRay.x264-GROUP` | The Expanse | S03 | Bluray-1080p | GROUP | season pack, `Season.3` form |
| `The.Expanse.S03.COMPLETE.720p.WEB-DL.x264-GROUP` | The Expanse | S03 | WEBDL-720p | GROUP | season pack |
| `The.Expanse.Saison.3.FRENCH.720p.HDTV.x264-GROUP` | The Expanse | S03 | HDTV-720p | GROUP | season pack, language French |
| `The.Expanse.Stagione.3.ITALIAN.720p.HDTV.x264-GROUP` | The Expanse | S03 | HDTV-720p | GROUP | season pack, language Italian |
| `The.Expanse.S2014.720p.HDTV.x264-ME` | The Expanse | S2014 | HDTV-720p | ME | season pack, 4-digit season |
| `[Vivid] Frieren S01 [Web][MKV][h264][1080p][AAC 2.0]` | Frieren | S01 | WEBDL-1080p | Vivid | season pack, anime S01 |
| `[Judas] Frieren (Season 1) [BD 1080p] [Batch]` | Frieren | S01 | Bluray-1080p | Judas | season pack, anime Season 1 |
| `The.Expanse.S01-S03.1080p.BluRay.x264-GROUP` | The Expanse | S01 to S03 | Bluray-1080p | GROUP | multi-season, hand grab only |
| `The.Expanse.S01-05.1080p.WEB-DL.x264-GROUP` | The Expanse | S01 to S05 | WEBDL-1080p | GROUP | multi-season, short range |
| `The.Expanse.Season.01-04.720p.BluRay.x264-GROUP` | The Expanse | S01 to S04 | Bluray-720p | GROUP | multi-season, word range |
| `The.Expanse.Season.01.-.Season.03.1080p.BluRay.x264-GROUP` | The Expanse | S01 to S03 | Bluray-1080p | GROUP | multi-season, repeated Season |
| `The.Expanse.S01.S02.S03.1080p.WEB-DL.x264-GROUP` | The Expanse | S01 to S03 | WEBDL-1080p | GROUP | multi-season, explicit list |
| `[Group] Frieren S01-S03 (BD 1080p)` | Frieren | S01 to S03 | Bluray-1080p | Group | multi-season, anime |
| `The.Expanse.S02.Part.1.1080p.NF.WEBRip.DD5.1.x264-NTb` | The Expanse | S02 | WEBRip-1080p | NTb | partial season part 1 |
| `The.Expanse.S07.Vol.1.1080p.BluRay.x264-GROUP` | The Expanse | S07 | Bluray-1080p | GROUP | partial season part 1 |
| `The.Expanse.S06.P2.1080p.BluRay.x265-GROUP` | The Expanse | S06 | Bluray-1080p | GROUP | partial season part 2 |
| `The.Daily.Show.2024.05.17.1080p.WEB.h264-GROUP` | The Daily Show | 2024-05-17 | WEBDL-1080p | GROUP | daily |
| `Late.Night.2024-05-17.720p.HDTV.x264-GROUP` | Late Night | 2024-05-17 | HDTV-720p | GROUP | daily, dashes |
| `The.Daily.Show.2024.05.17.Guest.Name.720p.HDTV.x264-GROUP` | The Daily Show | 2024-05-17 | HDTV-720p | GROUP | daily with a guest |
| `The.Daily.Show.2024.05.17.Part.2.720p.HULU.WEBRip.x264-GROUP` | The Daily Show | 2024-05-17 | WEBRip-720p | GROUP | daily, part 2 |
| `The.Daily.Show.20240517.720p.WEBRip.x264-GROUP` | The Daily Show | 2024-05-17 | WEBRip-720p | GROUP | daily, compact YYYYMMDD |
| `The.Daily.Show.140722.720p.HDTV.x264-YesTV` | The Daily Show | 2014-07-22 | HDTV-720p | YesTV | daily, 6-digit YYMMDD |
| `The.Daily.Show.30-04-2024.HDTV.1080p.H264-GROUP` | The Daily Show | 2024-04-30 | HDTV-1080p | GROUP | daily, DD-MM-YYYY |
| `The_Series_US_04.28.2014_hdtv.x264-GROUP.mp4` | The Series US | 2014-04-28 | SDTV | GROUP | daily, MM.DD.YYYY |
| `2020.A.Late.Talk.Show.2012.16.02.PDTV.XviD-C4TV` | 2020 A Late Talk Show | 2012-02-16 | SDTV | C4TV | daily, swapped month/day |
| `The.Daily.Show.5th.Mar.2025.1080p.WEB-DL.x264-GROUP` | The Daily Show | 2025-03-05 | WEBDL-1080p | GROUP | daily, short month |
| `[SubsPlease] Frieren - 12 (1080p) [ABCD1234].mkv` | Frieren | absolute 12 | HDTV-1080p | SubsPlease | hash ABCD1234, resolution without source |
| `[SubsPlease] Frieren - 12v2 (1080p) [ABCD1234].mkv` | Frieren | absolute 12 | HDTV-1080p | SubsPlease | version 2, hash ABCD1234 |
| `[SubsPlease] Frieren - 12v3 (1080p) [1234ABCD].mkv` | Frieren | absolute 12 | HDTV-1080p | SubsPlease | version 3, hash 1234ABCD |
| `[Group] One Piece - 1085 [1080p][HEVC]` | One Piece | absolute 1085 | HDTV-1080p | Group | x265, large absolute number |
| `[Group] Frieren - 05-08 [720p]` | Frieren | absolute 5 to 8 | HDTV-720p | Group | multi-episode, absolute range |
| `[Group] Frieren (01-28) [BD 1080p] [Batch]` | Frieren | absolute 1 to 28 | Bluray-1080p | Group | batch |
| `[Erai-raws] Jujutsu Kaisen - 01 ~ 12 [1080p]` | Jujutsu Kaisen | absolute 1 to 12 | HDTV-1080p | Erai-raws | multi-episode, tilde range |
| `[HatSubs] One Piece (1017-1088) (WEB 1080p)` | One Piece | absolute 1017 to 1088 | WEBDL-1080p | HatSubs | multi-episode, 4-digit range |
| `[BakeSubs] 86 - 01 [1080p][D40A9E55].mkv` | 86 | absolute 1 | HDTV-1080p | BakeSubs | hash D40A9E55, numeric anime title |
| `[HorribleSubs] Mob Psycho 100 S2 - 07 [720p].mkv` | Mob Psycho 100 S2 | absolute 7 | HDTV-720p | HorribleSubs | anime season in title |
| `[Shark-Raws] One Piece #957 (1280x720 x264 AAC).mp4` | One Piece | absolute 957 | HDTV-720p | Shark-Raws | `#` episode form |
| `[Exiled-Destiny] Bleach Ep01 (D2201EC5).mkv` | Bleach | absolute 1 | HDTV-720p | Exiled-Destiny | hash D2201EC5, extension fallback |
| `[Kaleido-subs] Frieren - 12 (S01E12) (WEB 1080p HEVC) [1ADD8F6D]` | Frieren | S01E12, absolute 12 | WEBDL-1080p | Kaleido-subs | hash 1ADD8F6D, x265, dual numbering |
| `[SubDESU]_Show_One_07_(1280x720_x264-AAC)_[6B7FD717]` | Show One | absolute 7 | HDTV-720p | SubDESU | hash 6B7FD717, underscores |
| `One.Piece.E1135.GERMAN.1080p.WEBRip.x264-GROUP` | One Piece | absolute 1135 | WEBRip-1080p | GROUP | language German, 4-digit E |
| `Frieren.S01E12.1080p.WEB-DL.AAC2.0.H.264-GROUP` | Frieren | S01E12 | WEBDL-1080p | GROUP | anime with season numbering |
| `Dix.pour.cent.S05E03.FRENCH.1080p.WEB.H264-GROUP` | Dix pour cent | S05E03 | WEBDL-1080p | GROUP | language French |
| `Some.Show.S01E01.MULTi.1080p.WEB.H264-GROUP` | Some Show | S01E01 | WEBDL-1080p | GROUP | language Multi |
| `Dark.S01E01.GERMAN.1080p.NF.WEB-DL.DDP5.1.H.264-GROUP` | Dark | S01E01 | WEBDL-1080p | GROUP | language German |
| `The.Expanse.S03E04.REPACK2.1080p.AMZN.WEB-DL.DDP5.1.H.264-NTb` | The Expanse | S03E04 | WEBDL-1080p | NTb | repack, version 3 |
| `The.Expanse.S03E04.RERIP.720p.BluRay.x264-DEMAND` | The Expanse | S03E04 | Bluray-720p | DEMAND | repack, version 2 |
| `The.Expanse.S03E04.1080p.x264-GROUP` | The Expanse | S03E04 | HDTV-1080p | GROUP | bare 1080p maps to HDTV-1080p |
| `The.Expanse.S03E04.480p.x264-GROUP` | The Expanse | S03E04 | SDTV | GROUP | bare 480p maps to SDTV |
| `The.Expanse.S03E04.x264-GROUP` | The Expanse | S03E04 | SDTV | GROUP | bare x264 maps to SDTV |
| `The.Expanse.S03E04.CAM.XviD-GROUP` | The Expanse | S03E04 | Unknown | GROUP | movie-only CAM ignored |
| `[www.Torrenting.com] - The.Expanse.S03E04.720p.HDTV.x264-DIMENSION` | The Expanse | S03E04 | HDTV-720p | DIMENSION | website prefix stripped |
| `The.Expanse.S03E04.1080p.WEB-DL.x264-NTb-Obfuscated` | The Expanse | S03E04 | WEBDL-1080p | NTb | repost suffix stripped |
| `Band.of.Brothers.Part.01.1080p.BluRay.x264-GROUP` | Band of Brothers | S01E01 | Bluray-1080p | GROUP | mini-series Part 01 |
| `The.Expanse.S03E04.HC.1080p.WEBRip.AV1-GROUP` | The Expanse | S03E04 | WEBRip-1080p | GROUP | hardcoded subs, AV1 |

## Anime season and scene numbering

Decided in #699. Follow-up issues: #793 for the title season, #794 for TheXEM
storage and refresh, #795 for scene matching, #796 for manual corrections and
#797 for the anime numbering provider default. The domain design is in
[03-domain-model.md](03-domain-model.md#scene-numbering).

The TV test table above asserts the stateless `tv_release::parse()`. It stays
as it is because `parse()` does not know the show and leaves title-season
suffixes in the title. The show-matched and scene-matching tables below give
the target values for #793 and #795. The Rust doc test reads only the TV test
table and stops at the next `##` heading, so it does not read these tables.

### Season in the show title

A season suffix at the end of the show title sets the season without a
mapping service. The forms are `S<n>`, `Season <n>`, `1st Season` to
`10th Season`, the words `First Season` to `Tenth Season` and uppercase Roman
numerals `II` to `X`, where `II` is 2 and `X` is 10. A single `I` and
lowercase Roman letters are not season markers.

- The suffix applies to an anime single-episode name with one episode number
  and no season token, such as `[Group] Show S2 - 07`, `[Group] Show 2nd
  Season - 07` or `[Group] Show II - 07`. Season packs keep the current
  `match_single_season` rules, which #793 does not change. The forms
  `2nd Season [Batch]` and `II [Batch]` are not handled by #793.
- `tv_release::parse()` stays stateless. It does not strip the suffix because
  it cannot know which show the release is for. The show-matched resolver in
  `crates/core/src/tv_release.rs` takes the parsed release with the show's
  title, original title and aliases. When the base title matches one of them,
  it strips the suffix, sets `title` to the base title, sets `seasons` to the
  suffix number, moves the episode number from `absolute_episodes` to
  `episodes` and leaves `absolute_episodes` empty.
- The resolver strips the suffix before year extraction, or runs
  `clean_tv_title` again on the base title, so `Ranma 1-2 (2024) 2nd Season -
  04` gets title `Ranma 1-2` and year 2024.
- The suffix applies only when the base title matches a show title, original
  title or alias. An alias that ends in a season marker supplies that season
  (#693). The alias `Mob Psycho 100 II` maps episode 7 to season 2 episode 7,
  not season 1 episode 7. A name that matches only with the suffix stays as
  it is.
- A bare number (`Show 2 - 07`), `Part 2`, `Cour 2`, `Final Season` and
  `(Season 2) - 33` keep their current parser rules. In particular
  `(Season 2) - 33` stays season 2 with absolute 33, as in Sonarr.
- `scoring::evaluate_tv` in `crates/core/src/scoring.rs` resolves the parsed
  release against `TvContext::show` before `same_show` and
  `matched_episode_ids`. `matches_show` in `crates/api/src/rss.rs` resolves
  it against the show and aliases before comparing the title and year, and
  RSS uses the resolved release for `matched_episode_ids`. Both use the
  resolved release for title matching and episode coverage.
- Matching tries the scene mapping first when `use_scene_numbering` is on,
  then the provider's season and episode. If neither has the episode the
  release is rejected by rule 2. A title-season release never falls back to
  an absolute number.

### Scene numbering matching

TheXEM rows and manual corrections map scene season, episode and absolute
number to provider episodes. See [03-domain-model.md](03-domain-model.md#scene-numbering)
for the source, the limits on its use, storage, refresh and manual edits.
Matching a release to episodes does this in order:

1. Match the title and year as in TV rule 1.
2. When `use_scene_numbering` is on and the show has a visible mapping, try the
   scene coordinates first. A visible mapping has a non-null `episode_id`, and
   its source is `manual` or `xem` with `scene.thexem_enabled` true.
3. For a parsed season and episode, match the row with that scene season and
   scene episode. For a season pack, cover every episode with a visible row
   for that scene season; when no row exists for that season, use the
   provider season.
4. For an absolute-only name, match rows with that `scene_absolute`. Use the
   result only when every matching row points to the same episode. Zero rows
   or rows for more than one episode fall through to provider numbering.
5. If no scene mapping matched, use provider numbering. That is season and
   episode for a parsed season and episode, air date for `daily`, or absolute
   number for `anime`. A title season from the resolver is season and episode,
   so it uses the provider season and episode.

The resulting episode set feeds the rejection rules, season-search coverage,
upgrade checks and scoring unchanged. Rule 2 names whether scene numbering or
provider numbering found no episode. The `WrongEpisode` reason is static
today, and #795 changes it to name the numbering. The same matching runs in
manual search, missing search, RSS sync, import match and grab recheck. With
`use_scene_numbering` off, matching ignores every mapping of the show, while a
refresh still stores them.

TheXEM rows checked on 2026-12-27 from
`https://thexem.info/map/all?id=<tvdb_id>&origin=tvdb`:

| Show | TVDB id | Scene key | Provider episode |
|---|---|---|---|
| Fairy Tail | 114801 | S01E49 | S02E01 |
| Mob Psycho 100 | 307375 | S02E07, absolute 7 | S02E07, absolute 19 |
| Ranma 1-2 (2024) | 451479 | S02E04, absolute 4 | S02E04, absolute 16 |

The Mob Psycho 100 and Ranma rows show scene absolute numbers that repeat in
later seasons. The absolute-only rule skips such a conflict and falls through
to provider numbering.

#### Scene matching table

Target values for #795. The release names were checked on Nyaa on 2026-12-28
and the provider episodes come from the TheXEM rows above.

| Release name | Show | Parsed numbering | Provider episode | Notes |
|---|---|---|---|---|
| `[HorribleSubs] Fairy Tail S2 - 49 [1080p].mkv` | Fairy Tail | S02E49 | S05E49 | `S2` in the title; TheXEM maps scene S02E49 to TVDB S05E49 |
| `[HorribleSubs] Fairy Tail - 49 [720p].mkv` | Fairy Tail | absolute 49 | S02E01 | absolute-only; scene absolute 49 repeats in S01E49, S02E49 and S03E49, so it falls through to provider absolute 49 (TVDB S02E01); TheXEM maps scene S01E49 to TVDB S02E01 |
| `[HorribleSubs] Mob Psycho 100 - 07 [720p].mkv` | Mob Psycho 100 | absolute 7 | S01E07 | absolute-only; scene absolute 7 repeats in S01E07, S02E07 and S03E07, so it falls through to provider absolute 7 (TVDB S01E07) |

#### Show-matched test table

Target values for #793 after show-matched title-season resolution. Every row
uses a real release name. The Rust doc test does not read this table.

| Release name | Title | Year | Numbering | Quality | Group | Notes |
|---|---|---|---|---|---|---|
| `[HorribleSubs] Mob Psycho 100 S2 - 07 [720p].mkv` | Mob Psycho 100 |  | S02E07 | HDTV-720p | HorribleSubs | `S2` in the title |
| `[SubsPlease] Ao Ashi S2 - 05 (1080p) [6DCF3E95].mkv` | Ao Ashi |  | S02E05 | HDTV-1080p | SubsPlease | `S2` in the title, hash 6DCF3E95 |
| `[Erai-raws] Kingdom 3rd Season - 20 [720p][Multiple Subtitle][4A0812CE].mkv` | Kingdom |  | S03E20 | HDTV-720p | Erai-raws | `3rd Season` in the title, hash 4A0812CE |
| `[Erai-raws] Ranma 1-2 (2024) 2nd Season - 04 [1080p][Multiple Subtitle].mkv` | Ranma 1-2 | 2024 | S02E04 | HDTV-1080p | Erai-raws | `2nd Season` in the title, year 2024 |
| `[Erai-raws] Tate no Yuusha no Nariagari Season 2 - 13 END [480p][Multiple Subtitle][88FBE91D].mkv` | Tate no Yuusha no Nariagari |  | S02E13 | SDTV | Erai-raws | `Season 2` in the title, `END` ignored, hash 88FBE91D |
| `[LowPower-Raws] Mob Psycho 100 II - 07 (BD 1080P x264 FLACx2)` | Mob Psycho 100 |  | S02E07 | Bluray-1080p | LowPower-Raws | Roman `II` in the title |
| `[Erai-raws] Diamond no Ace: Act II Second Season - 07 [1080p CR WEB-DL AVC AAC][MultiSub][907620A3]` | Diamond no Ace: Act II |  | S02E07 | WEBDL-1080p | Erai-raws | word ordinal `Second Season`, hash 907620A3 |
| `[FFA] One Room Third Season - 01 [1080p][HEVC][Multiple Subtitle].mkv` | One Room |  | S03E01 | HDTV-1080p | FFA | word ordinal `Third Season` |
| `[绿茶字幕组] 青之箱 第二季 / Ao no Hako S2 [05][WebRip][1080p][简繁日内封]` | 青之箱 第二季 / Ao no Hako |  | S02E05 | WEBRip-1080p | 绿茶字幕组 | bilingual alias, `S2` in the title, `[05]` form |
| `[E-HARO Raws] Monogatari Series 2nd Season ep.07 [BD1080 x264 FLAC]` | Monogatari Series |  | S02E07 | Bluray-1080p | E-HARO Raws | `2nd Season` in the title, `ep.07` form |
| `[Lilith-Raws] Dungeon ni Deai wo Motomeru no wa Machigatteiru Darou ka S04 - 12 [Baha][WEB-DL][1080p][AVC AAC][CHT][MP4].mp4` | Dungeon ni Deai wo Motomeru no wa Machigatteiru Darou ka |  | S04E12 | WEBDL-1080p | Lilith-Raws | `S04` in the title |

## Decisions (2026-11-15)

- Size limits reuse Radarr's quality definitions.
- Language: profile language as in Radarr, plus language conditions in custom
  formats. This keeps instance import and the TRaSH guides lossless; a
  separate preferred list would be a second, incompatible mechanism.
- Custom formats and the TRaSH guide browser are in V1.
