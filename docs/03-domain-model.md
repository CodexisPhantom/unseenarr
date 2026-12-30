# 03 Domain model and glossary

Status: reviewed (2026-11-16). Terms match Sonarr/Radarr unless the "Differs" column says so.

## Entities

| Term | Meaning | Differs from Sonarr/Radarr |
|---|---|---|
| Movie | A film identified by its TMDB id. Has a root folder, one or more quality profiles, tags, monitored state and minimum availability. | Radarr: exactly one profile |
| Movie profile | One quality profile attached to a movie. Holds at most one file. One of them is the primary profile. | New. Replaces a second Radarr instance |
| Collection | A TMDB collection (for example a film series). Can be monitored: its missing movies are added automatically. | No |
| Metadata provider | A source of titles, dates, images and ids. TMDB and TVDB. | Upstream has one fixed source |
| Show, season, episode | TV entities, defined in [TV (M7)](#tv-m7). | Radarr/Sonarr say "series"; the compat API keeps "series" |
| Library | A named group of root folders. Every root folder belongs to one library, and access grants, requests and lists can be scoped to libraries. Deleting a library requires it to have no root folders or requests. | New. Upstream has no library scoping |
| Root folder | A directory that contains one folder per movie or show. | No |
| Quality | A named source and resolution pair, for example `Bluray-1080p`. | No |
| Quality profile | Allowed qualities in order, a cutoff, a language, custom format scores, and whether upgrades are allowed. | Also replaces separate instances |
| Quality definition | Minimum, preferred and maximum size per minute for one quality. | No |
| Custom format | A named set of conditions on a release (name pattern, source, resolution, language, size and others). A quality profile gives each custom format a score. | No |
| TRaSH guide | The community guide that publishes custom formats, score sets and quality sizes. Unseenarr reads its published JSON. | Upstream needs Recyclarr or manual import |
| Tag | A label on items, indexers and download clients. | No |
| Monitored | Unseenarr searches for the item. | No |
| Minimum availability | Earliest release stage at which to search: `announced`, `inCinemas`, `released`. | No |
| Wanted item | A monitored movie profile that has no file or whose file is below cutoff. | No separate name upstream |
| Indexer | A search source: a Torznab or Newznab endpoint, a tracker described by a Cardigann definition, or a built-in tracker client. | Managed in Unseenarr, not in Prowlarr |
| Release | One search result from an indexer: a name, a size, a download link. Nothing is downloaded yet. | No |
| Grab | The act of sending a release to a download client. | No |
| Download | A release that a download client is handling. Has progress and a state. | Upstream calls this a "queue item" |
| File | A media file inside the library, linked to a movie or episode. A movie can have several: one per movie profile, plus unmanaged files found on disk. | Upstream: "movie file", one per movie |
| Import | Hardlink, copy or rename of a finished download into the library. | No |
| Adopt | Register existing library files without moving them. | Upstream: "library import" |
| Instance import | One-way copy of settings and items from a running Radarr/Sonarr. | New |
| Import list | A watched list on an external service (Trakt first, ADR 0014) whose items a sync adds to the library. Add-only: the list never modifies or removes library items. Post-V1 design. | New |
| Import list item | One item of the last successful sync of an import list: its service ids, resolved provider ids and outcome. The snapshot a sync replaces wholesale. | New |
| Download client | qBittorrent or SABnzbd. | No |
| Subtitle | A subtitle file next to a media file, with a language and a kind (normal, hearing impaired or forced). Imported with the video, or downloaded from OpenSubtitles. | Bazarr, not Radarr or Sonarr |
| Language profile | A named, ordered list of wanted subtitles (language and kind) with an optional cutoff. A movie or a show has at most one. | Bazarr: "language profile" |
| Subtitle provider | A source of subtitles. OpenSubtitles. | Bazarr: "provider" |
| Blocklist | Releases that failed and must not be grabbed again. | No |
| Request | A native account's ask to add one movie or show that is not in the library yet. Approved requests are fulfilled through the normal add; the request itself adds nothing. Design: ADR 0013. | New. Seerr holds its own requests |
| Requester | The user who created a request. | New |
| Approver | A user with `requests:approve` who decides a request. Never the requester, except the Owner. | New |
| User | An account. | Upstream has one user |
| Owner | Built-in role with every permission. | New |
| Role | A named set of permissions, created at runtime. | New |
| Permission | A fixed `resource:action` string defined in code. | New |
| Direct grant | A permission given to one user without a role. | New |
| Audit log | A record of who changed what: sign-ins, users, roles, keys, settings, integrations, deletions. | New |
| API key | A secret that belongs to a user, limited to a subset of that user's permissions. | Upstream has one global key |

## Release, download, file

- A **release** exists on an indexer. Unseenarr stores it only when grabbed.
- A **download** exists in a download client. It ends when imported, failed or removed.
- A **file** exists in the library. It outlives its download.

## Relationships

```mermaid
erDiagram
  LIBRARY ||--o{ ROOT_FOLDER : groups
  ROOT_FOLDER ||--o{ MOVIE : contains
  COLLECTION ||--o{ MOVIE : groups
  MOVIE ||--|{ MOVIE_PROFILE : has
  QUALITY_PROFILE ||--o{ MOVIE_PROFILE : "applies to"
  MOVIE_PROFILE ||--o| MOVIE_FILE : holds
  LANGUAGE_PROFILE ||--o{ MOVIE : "wants subtitles for"
  MOVIE_FILE ||--o{ SUBTITLE : has
  MOVIE ||--o{ MOVIE_FILE : has
  QUALITY_PROFILE ||--o{ CUSTOM_FORMAT_SCORE : scores
  CUSTOM_FORMAT ||--o{ CUSTOM_FORMAT_SCORE : ""
  MOVIE ||--o{ DOWNLOAD : "is target of"
  INDEXER ||--o{ DOWNLOAD : "is source of"
  DOWNLOAD_CLIENT ||--o{ DOWNLOAD : handles
  USER }o--o{ ROLE : has
  ROLE ||--o{ PERMISSION : grants
  USER ||--o{ API_KEY : owns
  USER ||--o{ DIRECT_GRANT : has
```

## Collections and monitoring

- A monitored collection adds its missing released or announced movies
  with its defaults (root folder, quality profile, minimum
  availability), when it is switched on and on every metadata refresh.
  Each new movie's folder name comes from the movie folder template
  ([09-filesystem.md](09-filesystem.md#naming-templates)).
- A movie deleted with an import exclusion is not re-added; one deleted
  without an exclusion counts as missing again and is re-added. A movie
  that leaves the TMDB collection stays in the library as it is.
- A monitored collection whose defaults were deleted adds nothing and
  fails its refresh until the defaults are set again
  ([05-api.md](05-api.md#collections)).

## Several files per movie

Decided 2026-11-15, see ADR 0010.

- A movie has one or more movie profiles, for example `HD-1080p` and
  `Ultra-HD`. Each movie profile is searched, downloaded and upgraded on its
  own and holds at most one file.
- The first profile is the primary profile. The Radarr-compatible API shows
  the primary profile and its file, because Radarr's resource has room for
  one.
- Files found on disk that belong to no profile (a second cut, an old copy)
  are kept as unmanaged files. Unseenarr lists them and never upgrades or
  deletes them on its own.
- A disk rescan reconciles the movie folders with the stored files: files
  gone from disk are removed, and new files fill profiles that have no
  file or stay unmanaged. See [09-filesystem.md](09-filesystem.md#rescanning-disk).
- Editions are a property of a file, not a separate slot. To keep two
  editions on purpose, use two profiles or leave one unmanaged.

## Subtitles (M10)

Decided in the subtitles design, see [08-integrations.md](08-integrations.md)
for the provider and [09-filesystem.md](09-filesystem.md) for the names.

- A **language profile** lists the subtitles a movie wants, in order: each
  item is a language (`en`, `fr`, `pt-BR`) and a kind. The kinds are
  `normal`, `hi` (hearing impaired, SDH) and `forced` (foreign parts only).
  The optional **cutoff** is an item: once that item and every item before
  it exist, Unseenarr stops looking. Without a cutoff Unseenarr looks for every
  item.
- A movie has one language profile, or none (no subtitles wanted). The
  setting `subtitles.default_profile_id` gives the profile of a new movie.
  The profile belongs to the movie, not to its movie profiles: a 1080p and a
  2160p file of the same movie get the same languages.
- A **subtitle** belongs to a movie file and is unique for its language and
  kind. A file has at most one subtitle per language and kind.
  Embedded subtitle tracks are not read or listed in V1.
- A subtitle is **wanted** when the movie is monitored, has a language
  profile and a file, and an item of the profile up to the cutoff has no
  subtitle yet. For a show the same rule applies per episode file: the
  show is monitored, has a language profile, and at least one episode the
  file covers is monitored (a file with no episode link is still wanted).
- Subtitle files found next to a video are subtitles too: they are
  recorded at import, by a library scan and by a disk rescan, with no
  provider. A downloaded subtitle never replaces one that was imported or
  added by the user.
- Replacing the video file keeps its subtitles: they are renamed with the
  new file. A subtitle that came from a provider is searched again only when
  the user asks. Not for V1: syncing subtitles to a new cut of the film.

## TV (M7)

Decided in the TV design. Tables are in [04-database.md](04-database.md),
the state of an episode in [06-state-machines.md](06-state-machines.md),
release names in [07-release-scoring.md](07-release-scoring.md) and file
names in [09-filesystem.md](09-filesystem.md). TV follows the movie model
unless this section says otherwise.

### Terms

| Term | Meaning | Differs from Sonarr |
|---|---|---|
| Show | A TV series identified by a provider id (TVDB or TMDB). Has a root folder, one or more show profiles, tags, a series type, a monitored state and a language profile. | Sonarr: "series", exactly one profile. The compat API keeps "series" |
| Series type | `standard`, `daily` or `anime`. Decides how a release name is matched to episodes and which naming template is used. | No |
| Season | A numbered group of episodes of one show, with a monitored flag. Season 0 holds the specials. | No |
| Episode | One instalment, identified by show, season number and episode number. Has an air date, a title, a runtime, a monitored flag and an optional absolute number. | No |
| Absolute number | The running count of regular episodes across seasons. Anime release names use it. TVDB gives it. For a TMDB show it is derived by counting the regular episodes in season order, so the column is empty only for specials the provider does not number. | No |
| Scene mapping | A stored link from one scene numbering key (scene season, episode and optional absolute number) to one episode. TheXEM supplies mappings and manual corrections override them. | New table. Sonarr stores scene numbers on the episode row |
| Show profile | One quality profile attached to a show. Holds at most one file per episode. One of them is the primary profile. | New. Same idea as a movie profile |
| Episode file | A media file in the library. It covers one episode, or several when the file is a multi-episode release. | Same |
| Multi-episode release | One release and one file that cover two or more consecutive episodes of a season (`S01E01E02`). | Same |
| Season pack | One release with one file per episode, for the episodes of a season. One download, many files. | Same |
| Wanted episode | A monitored, aired episode of a monitored show that has no file for a show profile, or whose file is below that profile's cutoff. | No separate name upstream |

```mermaid
erDiagram
  ROOT_FOLDER ||--o{ SHOW : contains
  SHOW ||--|{ SEASON : has
  SEASON ||--|{ EPISODE : has
  SHOW ||--|{ SHOW_PROFILE : has
  QUALITY_PROFILE ||--o{ SHOW_PROFILE : "applies to"
  SHOW_PROFILE ||--o{ EPISODE_FILE : holds
  EPISODE }o--o{ EPISODE_FILE : "covered by"
  LANGUAGE_PROFILE ||--o{ SHOW : "wants subtitles for"
  EPISODE_FILE ||--o{ SUBTITLE : has
  SHOW ||--o{ DOWNLOAD : "is target of"
  DOWNLOAD }o--o{ EPISODE : feeds
```

### Several profiles per show

ADR 0010 applies to shows. Without it the TV half of Unseenarr would still need
the second Sonarr instance for 4K.

- A show has one or more show profiles. Each (episode, show profile) pair is
  its own wanted item: searched, downloaded and upgraded on its own, with at
  most one managed file.
- The first show profile is the primary profile. The Sonarr-compatible API
  shows the primary profile and its files.
- A file stored with no profile is unmanaged: listed, never upgraded or
  deleted automatically. Adoption and instance import give each episode a
  managed file of the profile it belongs to, and the others stay unmanaged
  ([09-filesystem.md](09-filesystem.md#adopting-a-sonarr-library),
  [14-compatibility.md](14-compatibility.md)).
- The managed files of one show profile are a non-overlapping selection that
  covers every episode a non-overlapping selection can cover. When two
  selections cover as many episodes, the one with the larger files wins. A
  multi-episode file counts for every episode it covers.
- A download targets one show profile. A season pack feeds the wanted items of
  that profile only.

### Metadata provider and numbering

The question was "TMDB only, or TVDB as well". **TVDB as well.** The
provider trait and the TVDB client shipped in M7 (#134); this section
settles what that means for the model.

- Sonarr, its libraries and the TRaSH guides identify a show by its TVDB id and
  number its episodes in TVDB's aired order. Seerr calls Sonarr with
  `tvdbId` (`GET /series?tvdbId=`, `GET /series/lookup?term=tvdb:{id}`), see
  [14-compatibility.md](14-compatibility.md).
- Release names follow the same numbering. TVDB gives the absolute number
  and the stored value is the provider one. TMDB has none and its season
  split differs from TVDB for many shows, so a TMDB show stores the running
  count over its own regular seasons as the absolute number, in season and
  episode order, with the specials (season 0) left out (#356). The TVDB API
  reference lists `absoluteNumber` on an episode
  (https://thetvdb.github.io/v4-api/), and the TMDB episode details reference
  lists `season_number` and `episode_number` and no absolute number
  (https://developer.themoviedb.org/reference/tv-episode-details). Both
  links were checked on 2026-12-27. No live provider API call ran here, as no
  keys are configured; the field claims come from the reference docs, the
  recorded TVDB fixture `fixtures/tvdb/episodes_default.json` and the TMDB
  client, which leaves the field empty.
- TMDB stays: it is the provider of V1, it needs no extra key and it knows
  shows that TVDB lacks.

Rules:

- A show stores `tvdb_id`, `tmdb_id` and `imdb_id`. At least one of
  `tvdb_id` and `tmdb_id` is set. The ids of the other provider are filled
  from the provider's external ids when it gives them; they feed the compat
  API and lookups by that id.
- The show has one **numbering provider**, `shows.metadata_provider`. Its
  seasons, episode numbers, absolute numbers and air dates are the ones
  Unseenarr stores, and the ones a release name is matched against.
- For a normal add, not a Sonarr import, the numbering provider is chosen
  when the show is added: the first provider in the provider order (a
  setting, see #134) that knows the show. The default order is TMDB, then
  TVDB (`metadata.provider_order`); set `tvdb,tmdb` to number a new show by
  TVDB when TVDB knows it. A provider with no key configured is skipped.
- A new show with `series_type = anime` uses a separate order,
  `metadata.anime_provider_order`, default `tvdb,tmdb`. TVDB numbers the new
  anime show when it has a key and knows the show, else TMDB. The normal
  `metadata.provider_order` stays in force for other series types. The skip
  and fallback rules are the same. TVDB is first for anime because TheXEM
  maps scene numbering to TVDB and TVDB supplies `absolute_number` (#699).
  A later series type change does not change the numbering provider.
- A show imported from Sonarr is numbered by TVDB when Sonarr reports a TVDB
  id, even when Sonarr also reports a TMDB id, because Sonarr's seasons and
  episodes are TVDB's. A show with no TVDB id is numbered by TMDB. With no
  usable TVDB key configured the import still stores TVDB for a TVDB-numbered
  show, and the report notes this when the import creates at least one such
  show. A refresh needs the TVDB key. Without it the refresh leaves the show
  unchanged and reports a failure. It never renumbers the show from TMDB.
- Lookups fall back to the next provider when one fails. A refresh does not:
  it asks the numbering provider only. Another provider could number the same
  show differently, and renumbering episodes would detach their files.
- A lookup by `tvdb:{id}` in a library without TVDB access goes through
  TMDB's find by external id.
- The alternative titles that the provider knows (TMDB's alternative titles
  and TVDB's aliases) are stored as `show_aliases` rows with source
  `metadata` on add and refresh. Provider aliases with fewer than three
  letters or digits after title normalization are dropped: they match too
  many unrelated release names. A user with `library:edit` adds and removes
  aliases; those rows have source `user`. A refresh replaces only metadata
  rows and keeps the user's aliases. Alias duplicates are compared without
  regard to case, and adding an alias with only a different case is refused
  or promotes the provider row to a user alias. Matching uses the title,
  original title and aliases. An alias that collides with another show's
  title, original title or alias is ignored in RSS matching, manual search
  and import matching, so neither show is chosen at random. An alias that
  ends in a season marker, such as `Mob Psycho 100 II`, resolves to that
  season. Manual and missing TV searches send the show title and up to three
  unambiguous aliases as text queries when the indexer searches by title, not
  by id. For an anime show they also send plain title searches when the
  indexer advertises `q` in its `search` mode: the title and the absolute
  episode number padded to at least two digits for an episode search with a
  positive absolute number, and the title alone for a season search above 0
  so a batch release still matches. Results of all queries merge by GUID.
- Not for V1: changing the numbering provider of an existing show, TVDB's
  DVD and other orders, TMDB episode groups.

### Series types and numbering

| Series type | A release name is matched by | Example |
|---|---|---|
| `standard` | Season and episode number | `Show.S01E02.1080p.WEB-DL-GRP` |
| `daily` | Air date | `Show.2024.05.17.720p.HDTV-GRP` |
| `anime` | Absolute number, or season and episode number when the name has them. A season named in the show title sets the season. | `[Group] Show - 12 [1080p]`, `[Group] Show S2 - 07 [1080p]` |

- Matching tries a scene mapping first when the show has one and
  `use_scene_numbering` is on (see [Scene numbering](#scene-numbering)), then
  uses the numbering of the show's provider. A release that matches no
  episode by either numbering is rejected.
- An anime release that has only an absolute number matches the episode with
  that `absolute_number`, for TVDB and TMDB shows alike, because TMDB shows
  store a derived count. An absolute number no episode carries, for example
  a special with no number, matches nothing and the release is rejected.
- Season 0 is the specials. They are never monitored by the monitoring
  options of the add form; the user monitors them by hand.

### Season in the show title

Yes, these forms need no mapping service. The suffix at the end of the show
title names the season:

| Form in the show title | Season |
|---|---|
| `S2`, `S04` | the number after `S` |
| `Season 2`, `Season 02` | the number after `Season` |
| `1st Season` to `10th Season` | the ordinal |
| `First Season` to `Tenth Season` | the word ordinal |
| `II` to `X` | uppercase Roman numeral, `II` is 2 and `X` is 10 |

A single `I` and lowercase Roman numerals are not season markers.

The suffix applies to an anime single-episode name with no season token, such
as `[Group] Show S2 - 07`, `[Group] Show 2nd Season - 07` or
`[Group] Show II - 07`. Season packs keep the current `match_single_season`
rules, including `S2 [Batch]`. #793 does not change `match_single_season` and
does not add `2nd Season [Batch]` or `II [Batch]`.

`tv_release::parse()` stays stateless. It knows no show, so it leaves a
title-season suffix in `title` and keeps the episode number in
`absolute_episodes`. Show-matched title-season resolution lives in
`crates/core/src/tv_release.rs` and takes the parsed release with the show's
title, original title and aliases. When the base title matches one of those
names, it returns a copy with `title` set to the base title, `seasons` set to
the suffix number, `episodes` set to the episode number and
`absolute_episodes` empty. The resolver strips the suffix before year
extraction, or runs `clean_tv_title` again on the base title, so
`Ranma 1-2 (2024) 2nd Season - 04` gets title `Ranma 1-2` and year 2024.

- The suffix applies only when the base title matches a show title, original
  title or alias. An alias that ends with a season suffix supplies that
  season (#693). The alias `Mob Psycho 100 II` makes episode 7 season 2
  episode 7, not season 1 episode 7. A title that matches only with the suffix
  keeps the suffix and gets no title season.
- A bare number (`Show 2 - 07`), `Part 2`, `Cour 2`, `Final Season` and the
  parenthesized `(Season 2) - 33` form keep their current parser rules. The
  parenthesized form keeps Sonarr's reading of season 2 with absolute 33.
- The season is local to the show title, not an absolute number. Matching uses
  season and episode, with the scene mapping first when it is on. If the show
  has no episode there, the release matches nothing. It does not fall back to
  the absolute number.
- `scoring::evaluate_tv` in `crates/core/src/scoring.rs` resolves the parsed
  release against `TvContext::show` before `same_show` and
  `matched_episode_ids`. `matches_show` in `crates/api/src/rss.rs` resolves
  it against the show and aliases before comparing the title and year, and
  RSS uses the resolved release for `matched_episode_ids`. Both callers use
  the resolved release for title matching and episode coverage.
- The parser details, the stateless parse expectations and the real release
  names with show-matched expectations are in
  [07-release-scoring.md](07-release-scoring.md#anime-season-and-scene-numbering).
  The title-season resolution follows #793.

### Scene numbering

[TheXEM](https://thexem.info/) is the source Sonarr uses. Its API documentation
at https://thexem.info/doc describes `GET /map/single`, `GET /map/all` and
`GET /map/allNames`. Sonarr calls `GET /map/havemap?origin=tvdb` and
`GET /map/all?id=<tvdb_id>&origin=tvdb` in
[XemProxy.cs](https://github.com/Sonarr/Sonarr/blob/develop/src/NzbDrone.Core/DataAugmentation/Xem/XemProxy.cs)
and applies the result in
[XemService.cs](https://github.com/Sonarr/Sonarr/blob/develop/src/NzbDrone.Core/DataAugmentation/Xem/XemService.cs).
A row carries `scene` and `tvdb` objects, each with `season`, `episode` and
`absolute`. The site and Sonarr source were checked on 2026-12-27.

May we use it? Yes, for live per-show lookups, with limits.

- The site documents the API without an API key. The older upstream repository
  README says the hosted service is completely free to use
  (https://github.com/NMe84/xem). The current site source repository carries
  GPLv2 (https://github.com/thezoggy/xem).
- No terms of service or licence for the mapping data itself were found on
  the site, in `/doc` or in `/faq`. This design uses live lookups only. It has
  no bulk download, bundled snapshot or redistribution of the data. Store only
  the mappings of shows in the user's library. Link to the show on TheXEM and
  credit TheXEM in the UI. If the terms later forbid this use,
  `scene.thexem_enabled` turns the calls off and matching ignores `xem` rows
  while manual rows stay.
- The site warns that it is under development and can break, and its FAQ says
  the internal XEM id changes when a draft is published. Key requests by the
  show's TVDB id, never the XEM id. An API failure is a warning for that show
  and keeps the stored mappings.

Storage:

- Table `scene_mappings` holds one row per scene key of a show: `id`,
  `show_id` (FK cascade), `episode_id` (FK cascade, nullable),
  `scene_season`, `scene_episode`, `scene_absolute` (nullable), `source`
  (`xem` or `manual`, an enum in Rust) and `updated_at`.
  `CHECK (source = 'manual' OR episode_id IS NOT NULL)` keeps the null
  `episode_id` marker to manual rows. `unique(show_id, scene_season,
  scene_episode)` and an index on `(show_id, scene_absolute)` support lookup.
  A null `episode_id` marks a manual row that disables a scene key. Deleting a
  show or an episode deletes its rows.
- A show has `use_scene_numbering` bool, default true. If it is off, matching
  ignores every mapping of the show and provider numbering applies. Refresh
  still stores mappings while it is off. The Sonarr-compatible series
  resource exposes this as `useSceneNumbering`; #794 maps the column to that
  field.
- A manual row with the same scene key as an XEM row overrides it.

Refresh:

- The scheduled metadata refresh of each continuing show also refreshes scene
  mappings when the show has `metadata_provider = tvdb`, a `tvdb_id`,
  `series_type` `anime` or `standard` and `scene.thexem_enabled` true. Daily
  shows are skipped because they match on air date. The setting
  `scene.thexem_enabled` defaults to true. A per-show refresh endpoint does
  not exist yet; #794 adds it, and #796 adds a scene mapping refresh for one
  show. The per-show endpoint follows the same rules.
- One refresh run fetches `/map/havemap?origin=tvdb` once and keeps the list in
  memory for at most three hours. A show whose TVDB id is not in the list has
  its `xem` rows deleted and gets no `/map/all` call. For a listed show the
  refresh calls `/map/all?id=<tvdb_id>&origin=tvdb`.
- In one transaction the refresh replaces the `source = xem` rows of the show.
  It inserts a row for each mapping whose TVDB season and episode match a
  stored episode, updates changed scene values and deletes keys TheXEM no
  longer returns. It skips an all-zero row, a row for an episode that is not
  stored yet, a duplicate scene key and a key occupied by a manual row.
  `/map/all` rows with `tvdb_2` or another destination are ignored. Unmapped
  episodes are not extrapolated.
- An HTTP error, an invalid answer or a failed `havemap` call keeps the
  existing `xem` rows and records a non-fatal error on the refresh run. The
  provider metadata refresh still succeeds.

Manual correction:

- The show page and API show the mappings of a show. A user with
  `library:edit` turns `use_scene_numbering` on or off, changes the target
  episode of a scene key, adds a scene key for an episode, disables a key or
  resets a key to TheXEM.
- An edit writes a `source = manual` row for the scene key. Adding or changing
  a key replaces an XEM row on that key; refresh never changes or deletes a
  manual row. Disabling a key writes a manual row with a null `episode_id`,
  which matching ignores; refresh keeps it. Reset deletes the manual row and
  the next refresh restores the XEM row, if TheXEM has one.
- Manual rows work for TMDB-numbered shows too, where no XEM row exists.

Follow-up issues: season in the title #793, TheXEM storage and refresh #794,
scene matching #795, manual correction #796 and the anime provider default
#797.

### Monitoring and the wanted episode

- Show, season and episode each have a monitored flag. An episode is searched
  only when its show and the episode are monitored.
- Setting the season flag sets the flag of all its episodes. It also decides
  new episodes: after a refresh adds an episode, the episode is monitored when
  the show's `monitor_new_items` is `all` and its season is monitored.
  A new season is monitored when `monitor_new_items` is `all`. The compat API
  names the field `monitorNewItems`.
- The add form (and `POST /series` through `addOptions.monitor`) sets the
  flags once, then forgets the choice:

  | Option | Monitors |
  |---|---|
  | `all` | Every episode except the specials |
  | `future` | Every episode that has not aired yet, except the specials |
  | `missing` | Every episode without a file, except the specials. Differs from `all` once existing files are adopted |
  | `none` | Nothing |

  Sonarr's enum has more values (`existing`, `firstSeason`, `lastSeason`,
  `pilot`, `recent`, `monitorSpecials`, `unmonitorSpecials`, `skip`). They
  are not offered; the compat API answers 400 and names the value.

- An episode is **aired** when its `air_date_utc` is in the past, or when that
  is null and its `air_date` is before today (UTC). The air date replaces
  minimum availability: an unaired episode, or one without an air date
  (to be announced), is not a wanted episode.
- A wanted episode is not searched while it is covered by an active download
  of the same show profile.

### Refresh

A scheduled task asks the numbering provider for each continuing show (and on
demand). It adds new episodes and seasons, and updates titles, air dates,
runtimes and numbers. An episode that the provider no longer lists is deleted
when it has no file and no active download; otherwise it stays, is
unmonitored and keeps its numbers.

### Subtitles for TV

The language profile belongs to the show, as it belongs to the movie, and a
subtitle belongs to an episode file (`subtitles.episode_file_id`). The rules of
[the subtitles section](#subtitles-m10) apply per episode file. Table changes
come with the subtitle migration, see
[04-database.md](04-database.md#tv-tables-m7).

### TV decisions (2026-11-25)

- TVDB as well as TMDB. A show has one numbering provider, kept for life.
- Shows get several profiles and files, as movies do (ADR 0010).
- Series types `standard`, `daily` and `anime`, as Sonarr. Absolute numbers
  are stored, from the provider when it gives them and derived for TMDB
  shows (#356), and are used for matching anime names.
- The monitoring options of the add form are `all`, `future`, `missing` and
  `none`.
- An unaired episode is never wanted. There is no minimum availability for TV.
- TVDB access (#134, shipped): the settings ask only for the project's API
  key (`tvdb.api_key`); no subscriber PIN is entered or sent (see
  [08-integrations.md](08-integrations.md)).

### TV open questions

- Multi-season packs. Sonarr grabs them only by hand; so do the TV rules in
  [07-release-scoring.md](07-release-scoring.md).

### Anime numbering decisions (2026-12-27)

Decided in #699. The details are above under "Metadata provider and
numbering", "Season in the show title" and "Scene numbering".

- A season named in the show title is parsed without a service: `S2`,
  `Season 2`, `1st Season` to `10th Season`, `First Season` to `Tenth Season`
  and `II` to `X` set the season when the base title matches. `parse()` stays
  stateless; a show-matched resolver in `tv_release` strips the suffix.
- TheXEM supplies scene mappings through live per-show lookups. Unseenarr
  stores them in `scene_mappings`, refreshes them on the scheduled refresh and
  through the per-show refresh endpoint added in #794, and lets
  `library:edit` override them by hand. No bulk mirror or redistribution.
- A new anime show defaults to TVDB numbering when TVDB has a key and knows
  the show, then TMDB.

## Requests and approvals (M11)

Decided in the request design (#139, ADR 0013). Tables in
[04-database.md](04-database.md), states in [06-state-machines.md](06-state-machines.md),
routes in [05-api.md](05-api.md), permissions in [15-permissions.md](15-permissions.md).
Implemented in #395 (tables and permissions), #396 (endpoints), #397 (pages)
and #398 (compat bypass tests).

- A **request** targets one movie (by TMDB id) or one show (by TVDB or TMDB id)
  that is not in the library. It snapshots the title and ids from the lookup,
  and carries a root folder, an optional quality profile and an optional
  message from the requester. The root folder fixes the request's library.
- A request adds nothing by itself. Approval fulfils it through the same add
  logic as a direct add, under the approver's `library:add` at that moment.
  A request for a quality profile on a title already in the library is out of
  scope; that stays a direct add.
- The requester is a native account with `requests:create` in the library.
  Seerr users are not synced into accounts, and Seerr requests are not
  imported. A title added through Seerr meanwhile fulfils a pending native
  request for it instead of duplicating it.
- A fulfilled request links to the movie or show it added (or found already
  present). Denied, cancelled and expired requests link to nothing.

## Import lists (post-V1 design)

Decided in the import list design (#462, ADR 0014). Tables in
[04-database.md](04-database.md), routes in [05-api.md](05-api.md), the sync
run in [06-state-machines.md](06-state-machines.md), the Trakt client in
[08-integrations.md](08-integrations.md), settings in
[10-configuration.md](10-configuration.md), permissions in
[15-permissions.md](15-permissions.md). No milestone and no implementation
issue is filed yet.

- An **import list** watches one list on one service. Trakt public lists
  are the only service of the first implementation; IMDb and Letterboxd
  are not read until a service meets the bars in ADR 0014 (no scraping, no
  stored service password). The list reference is normalised from the
  Trakt list id or URL the user enters; the Trakt client id is the
  install-wide `trakt.client_id` setting.
- A **sync** fetches the whole remote list, resolves every item, then adds
  the missing ones through the normal add logic. It is add-only: an item
  that left the remote list, and every item already in the library, is
  left exactly as it is. The last successful sync's items stay in
  `import_list_items` as the snapshot the next sync compares against; the
  report names what left, and that is all that happens to it.
- Each list stores its defaults per media kind -- a root folder and a
  quality profile for movies, one for shows -- plus shared tags, monitored
  state, a movie minimum availability and the show's initial and future
  monitoring choices. The initial option sets episode flags at add time;
  the future choice controls new episodes and seasons. Every list needs at
  least one complete pair; a kind with no complete pair is skipped and
  reported, never guessed.
- A mixed list splits by the service item's type: movies go to the movie
  pair, shows to the show pair. Season and episode items are skipped and
  reported (`unsupported_type`).
- An item resolves through the provider ids it gives, in the order of ADR
  0014, then through the strict one-candidate title search; an item that
  cannot be resolved stays in the snapshot as `unresolved` with its reason.
  The exclusion list applies, as on every add path.

## Decisions (2026-11-15)

- One movie can have several files: yes, through movie profiles.
- Collections are an entity in V1.

## Open questions

None. The Seerr second-server case is settled in
[14-compatibility.md](14-compatibility.md), "Seerr second-server behavior (verified)":
a movie that already exists gets the second profile through `PUT /movie`,
attached as a non-primary profile.
