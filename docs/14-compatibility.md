# 14 Sonarr/Radarr compatibility

Status: reviewed (2026-11-16). Scope decision: ADR 0008.

"Compatible" means the four layers below. Anything not listed is not promised.

## A. On disk

| Item | V1 (movies) | Later |
|---|---|---|
| Adopt an existing library in place | Radarr | Sonarr (M8) |
| Default naming equals upstream defaults | Yes | TV |
| Template tokens accepted | See [09-filesystem.md](09-filesystem.md) | TV tokens |
| Names rendered from a template | Same as Radarr, except `{Release Group}` without a group (`Unseenarr`, not `Radarr`), `{MediaInfo ...}` read from the release name (files are not probed), Windows-unsafe characters and device names (replaced on every platform), and the `:` token options (refused) | TV |
| Hardlink behaviour | Same | Same |
| qBittorrent category convention | Category per client, reused on import | Same |

## B. Concepts and names

V1: quality names and ids, quality definitions, quality profiles with
cutoff, upgrades, language and custom format scores, custom formats in
Radarr's JSON format, root folders, tags (also on indexers and download
clients), collections, monitored, minimum availability. Release parsing
agrees with Radarr on the table in
[07-release-scoring.md](07-release-scoring.md).

TRaSH guides: built in, V1 ([07-release-scoring.md](07-release-scoring.md)).
Recyclarr: M11. The endpoints are listed under "Recyclarr endpoints" in section D.

## C. Import from running instances

Read-only against the source. Safe to re-run (`import_map` table).

The import clients use `import.request_timeout_seconds` (default 300) for each
source request and keep the 10 s connect timeout. Radarr and Sonarr do not page
their list endpoints, so `GET /movie` and `GET /series` are read as JSON array
streams, one item at a time, instead of one `Vec`. A source run reads its
selected resource groups in order and one run per source at a time is allowed:
a second `POST /api/v1/import-sources/{id}/run` answers `409 import_running`,
while separate sources can run together. A preview runs the same path with
writes suppressed, reports the same notes and counts what a run would do.

| Radarr resource | Endpoint | Becomes in Unseenarr |
|---|---|---|
| Root folders | `GET /rootfolder` | Root folder with the same path (path mapping if mounts differ) |
| Quality profiles | `GET /qualityprofile` | Quality profile with language, custom format scores and score limits |
| Custom formats | `GET /customformat` | Custom format, matched by name; the JSON is stored unchanged |
| Quality definitions | `GET /qualitydefinition` | Size limits per quality; applied only when the user ticks it, because the table is global |
| Collections | `GET /collection` | Collection matched by `tmdbId`, with its monitored state |
| Tags | `GET /tag` | Tag, matched by label |
| Movies | `GET /movie` | Movie matched by `tmdbId`, with path, monitored, minimum availability, tags; existing file adopted in place |
| Indexers | `GET /indexer` | Torznab indexers only; secrets are masked upstream, so entries arrive disabled |
| Download clients | `GET /downloadclient` | qBittorrent only; password must be re-entered |

Prowlarr (`kind` `prowlarr`, `GET /api/v1/indexer`): one Torznab indexer
per torrent indexer and one Newznab indexer per usenet indexer, each at
`<prowlarr>/<indexerId>/api` with the import source's Prowlarr API key.
The original definition is not rebuilt: Prowlarr masks the indexer's key
and Cardigann definitions sign in with a login Unseenarr does not model.
Prowlarr reports one category list; ids 5000 to 5999 become the indexer's
TV categories and the rest become its movie categories. Imported entries
arrive enabled and are safe to re-run.
A Prowlarr source has no quality definitions and imports the `indexers`
group only; it is ordered with all other sources. The page is
`/import/prowlarr`, with preview and run, the ↑/↓ order, Edit and the
report; `POST /import-sources/test` accepts a `kind` of `prowlarr`.

Sonarr (`kind` `sonarr`, #97) reads the same way, with shows in place of
movies:

| Sonarr resource | Endpoint | Becomes in Unseenarr |
|---|---|---|
| Root folders | `GET /rootfolder` | Root folder with the same path (path mapping if mounts differ) |
| Quality profiles | `GET /qualityprofile` | Show quality profile; Sonarr quality ids are translated to Unseenarr's, and custom format scores are not imported |
| Tags | `GET /tag` | Tag, matched by label |
| Series | `GET /series` plus `GET /episode?seriesId=` with its episode files | Show matched by TMDB id, else TVDB id, with seasons, episodes and episode files adopted in place; the source's monitored flags and series type are kept |
| Indexers | `GET /indexer` | Torznab indexers only; secrets are masked upstream, so entries arrive disabled; movie and TV categories are kept |
| Download clients | `GET /downloadclient` | qBittorrent only (`tvCategory`); password must be re-entered |

Imported Radarr and Sonarr indexers arrive disabled with an empty API key, and
their imported qBittorrent clients arrive disabled without a password or API
key. The API reports `hasApiKey: false` or `hasPassword: false`, and the report
notes that the user must enter the secret and enable the entry before use. An
import never tests the masked source credential. Radarr, Sonarr and Prowlarr
imports copy `enableRss`, `enableAutomaticSearch` and
`enableInteractiveSearch` from the source indexer.

The page is `/import/sonarr`, with the same shape as the Radarr page: saved
sources with preview and re-run, the ↑/↓ order, a per-source list of
resource groups and the report. `POST /import-sources/test` takes a `kind`
of `sonarr` for these sources. A show present in two instances is merged
like a movie in two instances: one show profile per instance with that
instance's files adopted, the first source provides the monitored state,
root folder and folder name, and tags are the union. Each file is placed
from its full path after path mapping. A file of the second instance in a
different folder stays where it is and is recorded with its mapped full
path, and the report names it. A file outside the show folder must be an
absolute file path without `..`; otherwise it is left out and named. If
both instances map to the same quality profile, the show gets one show
profile and keeps the managed selection from
[09-filesystem.md](09-filesystem.md#adopting-a-sonarr-library); equal sizes
keep the earlier source's file. The other files stay unmanaged. Two
instances that share a show folder can report the same `relative_path`
under different quality profiles. One episode file row has one path per
show, so the earlier source keeps the file and the show profile imported
later gets no file for that path. The report adds a note naming the show
and the path. A show on the import exclusion list that is not already in
the library is skipped instead of imported, in a preview and a run alike,
and the report names it. Merging a show that is already in the library is
not an add and is unaffected.
Custom formats and quality definitions are not imported from Sonarr.

A show created from Sonarr stores TVDB as its numbering provider when Sonarr
reports a TVDB id, even when it also reports a TMDB id, because the imported
seasons and episodes use TVDB numbering. A show with no TVDB id stores TMDB.
When an import creates at least one TVDB-numbered show and no usable TVDB key
is configured, the report includes a note. A metadata refresh needs the TVDB
key. Without it the refresh reports a failure and leaves the TVDB-numbered
shows unchanged. It does not renumber them from TMDB.

Import lists are not imported from a running Radarr or Sonarr: a migrating
user recreates each list in Unseenarr (the items themselves already came
over with the library), and import exclusions keep a sync from re-adding
what the user deleted on purpose (design, ADR 0014).

Several instances: each import source has a target quality profile. All
movies from that source get that profile, or keep their mapped profile if no
target is set.

The page is `/import/radarr`: the saved sources with their preview and re-run,
the ↑/↓ order, a per-source list of resource groups, the quality-sizes switch
and the report. `POST /import-sources/test` checks a connection without saving
it, `POST /import-sources/{id}/preview` counts a run without writing, and
`PATCH /import-sources/order` stores the source order.

A movie present in two instances is merged by `tmdbId`, and nothing is lost:

- The movie gets one movie profile per instance, each with the file that
  instance had. This is the 1080p-and-4K case that needed two instances.
- The first imported source provides the primary profile, the root folder,
  the folder name and the monitored state. The import page lets the user
  order the sources.
- Tags are the union. Minimum availability is the earliest of the two.
- If both instances map to the same quality profile, the movie gets one
  movie profile; the larger file becomes its file and the other is adopted
  as an unmanaged file. Equal file sizes keep the earlier source's file as
  the managed file and adopt the other as unmanaged.
- If the two instances keep the movie in different folders, the file of the
  second one stays at its mapped full path. A file outside the movie folder
  must be an absolute file path without `..`, its root folder must have been
  imported as a movie root folder, and the path must lie in a movie root
  folder; otherwise it is left out. The report names the movie and the file.
  The file can be listed, rescanned and deleted where it is. Deleting it stays
  inside the movie root folders the caller may delete in. A root folder in
  another library without `library:delete` answers `404`, and a path outside
  all movie root folders answers `409 file_outside_library`; both change
  nothing. The Radarr compatible API returns the stored full path as
  `movieFile.path` without joining it to the movie folder. Rows stored with a
  full path before this rule are handled the same way. Upgrading a managed file
  stored outside the movie folder leaves the old file on disk as an unmanaged
  file.
- Reordering the sources changes later imports only. It does not change the
  primary profile, root folder, folder name or monitored state already stored
  for an existing movie.

The paths a source reports are not trusted:

- A new root folder is added only when the caller holds `settings:manage` for
  the default library. The path must be absolute, without `..`, not the top of
  a filesystem, and must not overlap another root folder. The folder does not
  have to exist yet. A refused folder is counted as skipped and named in the
  report, and the movies and shows in it are skipped.
- A movie or show whose folder name is not a plain name is skipped.
- A file path from the source is not trusted. A relative path that is
  absolute or contains `..` is not used. Radarr records a new movie's file
  with no usable relative path by its name. On a merge, Radarr stores the
  file relative to the movie folder when its mapped full path is inside,
  and keeps it at its mapped full path when outside, its root folder was
  imported as a movie root folder and the path lies in a movie root folder;
  otherwise the file is left out. A merged Radarr file with no full path is
  left out. Sonarr resolves every file from its full path after path mapping:
  inside the show folder it is stored relative to it, outside it is stored at
  its mapped full path. A mapped path outside the folder that is not absolute,
  is a bare root or contains `..` is left out, as is a Sonarr file with no
  full path. The report names every file left out.

A movie on the import exclusion list that is not already in the library is
skipped instead of imported, in a preview and a run alike, and the report
names it. Merging a movie that is already in the library is not an add and
is unaffected. A show or movie whose folder is the same as, inside, or around another
show or movie folder in the same root folder, ignoring case and path
separator, is skipped in a preview and a run alike and named in the report.

A preview writes no library row, no `import_map` row, no `lastImportAt` value
and no audit row, and it does not call TMDB for a new collection. A preview
and a run that fail while reading the source both answer
`502 import_source_failed`, unless the stored API key cannot be read: both
answer `409 import_source_api_key_unreadable` and the key is entered again
with `PATCH /api/v1/import-sources/{id}`. A failed run does not roll back: writes made before
the failed source request stay committed with their `import_map` rows, and
`lastImportAt` changes only after a run finishes. Re-running matches the
committed rows and continues with the rest.

`DELETE /api/v1/import-sources/{id}` deletes the source and its `import_map`
rows. Every imported root folder, quality profile, custom format, tag,
collection, movie, show, indexer and download client stays in the library.
Adding the same URL and name again starts with an empty map; matching by
provider id, name or profile signature finds the existing rows and creates
nothing twice. A renamed collision uses the source name (`<name> (<source
name>)`), so a new source name can create another profile or custom format.

Custom formats with the same name and different conditions in two instances:
the first source wins, the second is imported as `<name> (<source name>)`
and reported.

Bazarr settings: not in V1, decided in the subtitles design (M10).

## D. API for companion tools

Base: `/radarr/api/v3`. Auth: `X-Api-Key` header or `?apikey=` query, backed
by Unseenarr API keys (session cookies are not accepted on the compat API). Paths
are matched case-insensitively. Fields without a value in Unseenarr are returned
with a default, never omitted. Unimplemented endpoints (after API-key
authentication) return `501` with `{ "message": "Not implemented", "method": ..., "path": ... }`
and log one `warn` entry with method and path. Errors use Radarr-style JSON
bodies (`application/json`): `401` returns `{ "error": "Unauthorized" }`,
`403` returns `{ "message": "Forbidden", "description": ..., "requiredPermission": ... }`,
`404` returns `{ "message": "NotFound" }`, `409` returns
`{ "message": ... }`, and `400` validation errors return
an array of `{ propertyName, errorMessage, attemptedValue, severity, errorCode }`.
That includes request bodies that fail to parse (malformed JSON, a wrong field
type, an unknown enum value such as a bad `minimumAvailability`): they return a
one-element array whose `propertyName` is the failing field path where the
parser reports one (empty for a whole-body failure, for example when the body
is not JSON at all), whose `attemptedValue` is the JSON value at that path when
the body is readable JSON, and whose `errorCode` is `JsonParseValidator`. A
native validation problem without an `errors[]` list (the Recyclarr custom
format and quality profile writes) is mapped the same way, with the native
problem code as `errorCode`. A path id that is not an integer returns the
same array shape with `propertyName` `id`. The Radarr and Sonarr deletes
answer `409` while the movie or show has active downloads, with each release
title and its state listed in the message (docs/05-api.md, "Deleting movies
and shows").

V1 client: Seerr. Endpoint list taken from Seerr's source,
`seerr-team/seerr` branch `develop` at commit `fc53b3d` (2026-11-15):
`server/api/servarr/base.ts`, `server/api/servarr/radarr.ts`.

| Method and path | Status | Client | Permission |
|---|---|---|---|
| `GET /system/status` | V1 | Seerr connection test | `settings:read` |
| `GET /qualityprofile` | V1 | Seerr | `profiles:read` |
| `GET /rootfolder` | V1 | Seerr | `settings:read` |
| `GET /tag` | V1 | Seerr | `library:read` |
| `POST /tag` | V1 | Seerr (tag per requester) | `library:edit` |
| `PUT /tag/{id}` | V1 | Seerr | `library:edit` |
| `GET /movie` | V1 | Seerr library scan | `library:read` |
| `GET /movie?tmdbId=` | V1 | Seerr | `library:read` |
| `GET /movie/{id}` | V1 | Seerr availability sync | `library:read` |
| `GET /movie/lookup?term=tmdb:{id}` | V1 | Seerr, before every add | `library:read` |
| `GET /movie/lookup?term=imdb:{id}`, `?term=<text>` | V1 | Title and IMDb id searches by other tools | `library:read` |
| `POST /movie` | V1 | Seerr request | `library:add` |
| `PUT /movie` | V1 | Seerr re-monitor | `library:edit` |
| `PUT /movie/{id}` | V1 | Tools that use the upstream form | `library:edit` |
| `PUT /movie/editor` | #354 | Bulk edit tools | `library:edit` |
| `DELETE /movie/{id}` | V1 | Seerr remove | `library:delete` |
| `POST /command` (`MoviesSearch`) | V1 | Seerr | `search:run` |
| `POST /command` (`RefreshMonitoredDownloads`) | V1 | Seerr download tracker | `queue:read` |
| `GET /queue` | V1 | Seerr download tracker | `queue:read` |
| `GET /queue/status`, `/queue/details` | #114 | Homepage queue block | `queue:read` |
| `GET /health` | #114 | Homarr, Homepage | `settings:read` |
| `GET /diskspace` | #114 | Homarr, Homepage | `settings:read` |
| `GET /calendar` | #114 | Homarr calendar, Homepage | `library:read` |
| `GET /wanted/missing` | #114 | Homarr missing widget | `library:read` |
| `GET /history` | #114 | Dashboards | `queue:read` |
| `GET /radarr/feed/v3/calendar/radarr.ics` | #114 | Calendar apps (ICS) | `library:read` |
| Recyclarr endpoints (custom formats, quality profiles, quality definitions) | M11 | Recyclarr | `profiles:read`, `profiles:manage` |
| `/notification`, `/config/*`, `/indexer`, `/downloadclient` writes | Never | | |
| `/sonarr/api/v3/*` | M8 | Seerr | See the Sonarr table below |
| `/radarr/<slug>/api/v3/*`, `/sonarr/<slug>/api/v3/*` | #691 | Seerr entries for separate HD, 4K and anime profiles | Same permissions as the unnamed route they mirror |

`POST /movie` with `addOptions.searchForMovie = true` also needs
`search:run` in the movie's library. Decided: the add succeeds and the search
is skipped with one `warn` log line when the key lacks `search:run` there
(one route, one permission; the search is a side effect, not the operation,
verified in M6).

`GET /movie/lookup` accepts `tmdb:{id}`, `imdb:{id}` and plain text titles,
resolved through TMDB like the native `GET /api/v1/movies/lookup`. A
`tvdb:` term returns an empty list, because movies have no TVDB ids. A
movie in the visible library is returned as its library resource. Other
results carry no `id` field. An empty or malformed term returns a `400`
validation array on `term`. Text and IMDb results come from provider
search summaries, so an outside result has an empty `genres` list and its
`imdbId` is set only for an `imdb:` term.

`PUT /movie/{id}` is the upstream form of `PUT /movie`. The path id is
authoritative. A body id that disagrees with the path is a `400`
validation error on `id`. The `moveFiles` query flag is accepted and
ignored.

The native request flow (ADR 0013, #139) does not change this table. Seerr
approves in Seerr and then posts the approved title; Unseenarr adds it
directly under the key's `library:add`. No compat endpoint creates a native
request, and a key with `requests:create` but without `library:add` gets 403
here and creates nothing (#398 pins both). The bypass is the design: the
compat caller acts for Seerr's own approval, with a dedicated, revocable key
whose permission subset the Owner chose. Owners who want every add approved
inside Unseenarr must not give a long-lived key `library:add` — Seerr then
cannot add at all. The alternative, returning a pending request where Seerr
expects a movie resource, would break its availability sync.

`POST /command` is the one multi-permission route: the route gate accepts
`search:run` or `queue:read`, and the handler enforces the permission for the
command name (`search:run` for `MoviesSearch`, `queue:read` for
`RefreshMonitoredDownloads`), returning `403` naming the missing permission.
Any other command name returns `501` JSON. A handled command returns `201`
with a queued `CommandResource` whose `id` is `0` (there is no command store
and no `GET /command/{id}` polling); the work runs in a spawned task, as
search-on-add does. `MoviesSearch` processes at most
`search.missing_run_limit` ids from `movieIds` in order, spaced by
`search.missing_search_delay_ms`; the rest are skipped with one `warn` line.
An unknown id, or one outside the key's libraries, is skipped with a `warn`
log line. `RefreshMonitoredDownloads` polls the download clients once, at most
once per `compat.refresh_interval_seconds`; a call inside the interval returns
the queued command without another poll. `0` for that setting turns the floor
off.

`GET /queue` returns one page (`page`, `pageSize`, `sortKey`,
`sortDirection`; defaults page 1, size 10) of active downloads with live
client progress, newest grab first unless sorted. Compat `/queue`,
`/queue/status` and `/queue/details` reuse live client status for
`compat.refresh_interval_seconds` (default 5, `0` turns the cache off).
Every paged dashboard
read (`/queue`, `/wanted/missing`, `/history` on both mounts) caps
`pageSize` at 500: a larger value is a `400` validation error on
`pageSize`, the same bound the native history and audit listings use
(the pinned upstream documents state no bound). History filtering,
ordering and paging happen in the database, so `totalRecords` counts
exactly the rows the filters and the caller's library scope admit. `sizeleft` follows the
live progress and `timeleft` is the client's ETA. Stored states map as
follows:

| Stored state | `status` | `trackedDownloadStatus` | `trackedDownloadState` |
|---|---|---|---|
| `queued` | `queued` | `ok` | `downloading` |
| `downloading` | `downloading` | `ok` | `downloading` |
| `paused` | `paused` | `ok` | `downloading` |
| `completed` | `completed` | `ok` | `importPending` |
| `importing` | `completed` | `ok` | `importing` |
| `importFailed` | `failed` | `error` | `importBlocked` |

`customFormatScore` is the stored score; `customFormats` is empty (matched
formats are not recomputed for downloads). Final states (`imported`,
`failed`, `removed`) are not listed, as in the native queue.

Dashboard reads (#114, endpoint lists from Homarr's Radarr integration and
Homepage's `radarr` widget): `GET /queue/status` counts the same records
(`totalCount` all, `count` with a movie, `unknownCount` without, and the
error/warning flags split the same way, as upstream counts them) and
`GET /queue/details` returns them all unpaged. `GET /health` returns only
the checks that are not passing (the database not answering, a root folder
in the caller's scope not accessible), so an empty list is healthy.
`GET /diskspace` returns one entry per such root folder: the free and
total space of its disk, both zero while it is not accessible. `GET
/calendar` returns the movies with a cinema, digital or physical release
in the window (`start`/`end`, defaulting to today and today plus two days),
monitored ones unless `unmonitored=true`, narrowed by the `tags` labels
when sent, ordered by those three dates. `GET /wanted/missing` pages the
movies whose primary profile has no file: `monitored` matches upstream
exactly (true lists only monitored movies, false only unmonitored ones;
default true), sorted by sort title unless `sortKey` names `year` or a
release date. `GET /history` pages movie history newest first
(`sortDirection=ascending` reverses): stored `grabbed`, `imported` and
`failed` read `grabbed`, `downloadFolderImported` and `downloadFailed`;
`deleted` reads `movieFileDeleted`; `blocklisted` has no Radarr name and
reads `unknown` with its payload kept in `data`. `sourceTitle` and `quality` come from the payload, `downloadId`
is the download client's id (read from the download row when the payload
kept only the internal id), and `languages`, `customFormats`,
`customFormatScore` and `qualityCutoffNotMet` take their defaults (not
stored per history row). `eventType` takes the pinned enum integers,
`downloadId` and `movieIds` (comma-separated) filter, and
`includeMovie=true` embeds the movie. The ICS feed at
`/radarr/feed/v3/calendar/radarr.ics` (`pastDays`/`futureDays` default
7/28, plus `tags`, `unmonitored` and `releaseTypes`) carries one event per
release type in the window, `TENTATIVE` while the movie is only announced;
the key may ride in `?apikey=` as calendar apps send it.

### Sonarr endpoints (M8)

Base: `/sonarr/api/v3`, same auth and rules as above. Endpoint list taken from
Seerr's source, `seerr-team/seerr` branch `develop` at commit `3f3fee5`
(2026-11-23): `server/api/servarr/base.ts` and `server/api/servarr/sonarr.ts`.
Every call Seerr makes to Sonarr is in the table. Paths shared with Radarr
(`base.ts`) come first.

| Method and path | Status | Client | Permission |
|---|---|---|---|
| `GET /system/status` | M8 | Seerr connection test | `settings:read` |
| `GET /qualityProfile` | M8 | Seerr | `profiles:read` |
| `GET /rootfolder` | M8 | Seerr | `settings:read` |
| `GET /tag` | M8 | Seerr | `library:read` |
| `POST /tag` | M8 | Seerr (tag per requester) | `library:edit` |
| `PUT /tag/{id}` | M8 | Seerr | `library:edit` |
| `GET /queue` (`includeSeries`, `includeEpisode`) | #114 | Seerr download tracker, Homarr, Homepage | `queue:read` |
| `GET /queue/status`, `/queue/details` | #114 | Homepage queue block | `queue:read` |
| `GET /health` | #114 | Homarr, Homepage | `settings:read` |
| `GET /diskspace` | #114 | Homarr, Homepage | `settings:read` |
| `GET /calendar` | #114 | Homarr calendar, Homepage | `library:read` |
| `GET /wanted/missing` | #114 | Homarr missing widget, Homepage | `library:read` |
| `GET /history` | #114 | Dashboards | `queue:read` |
| `GET /sonarr/feed/v3/calendar/sonarr.ics` | #114 | Calendar apps (ICS) | `library:read` |
| `POST /command` (`RefreshMonitoredDownloads`) | M8 | Seerr download tracker | `queue:read` |
| `GET /series` | M8 | Seerr library scan | `library:read` |
| `GET /series?tvdbId=` | M8 | Seerr | `library:read` |
| `GET /series/{id}` | M8 | Seerr availability sync | `library:read` |
| `GET /series/lookup?term=tvdb:{id}` | M8 | Seerr, before every add | `library:read` |
| `GET /series/lookup?term=<title>` | M8 | Seerr | `library:read` |
| `GET /series/lookup?term=tmdb:{id}`, `?term=imdb:{id}` | M8 | Same providers as the native shows lookup | `library:read` |
| `POST /series` | M8 | Seerr request | `library:add` |
| `PUT /series` | M8 | Seerr, request for a series already in the library | `library:edit` |
| `PUT /series/editor` | #354 | Bulk edit tools | `library:edit` |
| `POST /seasonpass` | #354 | Bulk season monitoring tools | `library:edit` |
| `DELETE /series/{id}?deleteFiles=true&addImportExclusion=false` | M8 | Seerr remove | `library:delete` |
| `GET /episode?seriesId=` | M8 | Seerr, after a series update | `library:read` |
| `GET /episode/{id}` | #367 | Tools that use the upstream form | `library:read` |
| `PUT /episode/monitor` | M8 | Seerr, re-monitor requested seasons | `library:edit` |
| `POST /command` (`MissingEpisodeSearch`, `seriesId`) | M8 | Seerr | `search:run` |
| `GET /languageprofile` | M8 (`200`, `[]`) | Seerr settings page | `profiles:read` |

Notes:

- Seerr asks for `/qualityProfile` with that capitalisation. Paths are
  case-insensitive here, so one route serves it.
- `GET /series/lookup` accepts `tvdb:{id}`, plain titles (Seerr's two
  forms), and `tmdb:{id}` and `imdb:{id}`, resolved through the same ordered
  metadata providers as the native `GET /api/v1/shows/lookup`; a series
  already in the visible library is returned as its library resource, other
  results carry `id` 0. An empty or malformed term returns a `400`
  validation array on `term`.
- `POST /series` with `addOptions.searchForMissingEpisodes = true` or
  `addOptions.searchForCutoffUnmetEpisodes = true` also needs `search:run`
  in the show's library. With it, the add succeeds and Unseenarr searches
  the show's wanted episodes in a spawned task. Without it, the add succeeds
  and the search is skipped with one `warn` log line.
- Sonarr v4 has no language profiles. `GET /languageprofile` returns `200`
  with an empty JSON list (`[]`). Seerr reads the list and does not log a
  failed call. Series resources report `languageProfileId: 0` while no
  language profile exists.
- `POST /command` is the one multi-permission route on the Sonarr mount: the
  route gate accepts `search:run` or `queue:read`, and the handler enforces
  the permission for the command name (`search:run` for
  `MissingEpisodeSearch`, `queue:read` for `RefreshMonitoredDownloads`).
  Any other command name returns `501` JSON. A handled command returns `201`
  with a queued `CommandResource` whose `id` is `0`, and the work runs in a
  spawned task. `MissingEpisodeSearch` with `seriesId` searches the wanted
  episodes of that show; without `seriesId` it searches every monitored
  show. Both forms stop after `search.missing_run_limit` TV searches and
  space them by `search.missing_search_delay_ms`. An unknown series, or one
  outside the key's libraries, is skipped with a `warn` log line.
  `RefreshMonitoredDownloads` polls the download clients once, at most once
  per `compat.refresh_interval_seconds`, like the Radarr command.
- Seerr sends `monitorNewItems` and `seriesType` (`standard`, `daily`,
  `anime`) on `POST /series`. `monitorNewItems`, `seriesType` and
  `seasonFolder` are stored on the show.
- A series resource reports the show's primary show profile as
  `qualityProfileId`, its `show_tags` ids as `tags`, its `show_aliases`
  titles as `alternateTitles`, and `0` for `languageProfileId` while
  `/languageprofile` is an empty stub. `originalLanguage` stays
  `{ id: 0, name: "Unknown" }` because show metadata stores no original
  language. `alternateTitles` lists the aliases stored from the metadata
  provider and those added by a user.
  `GET /qualityprofile` lists only show quality profiles. `POST /series`
  requires `qualityProfileId` to name an existing show quality profile; an
  unknown or movie profile id returns a `400` validation error on
  `qualityProfileId` and stores nothing. The store still attaches a show's
  profiles and tags (see [05-api.md](05-api.md)).
- `GET /episode` needs a positive `seriesId` (`400` otherwise).
  `seasonNumber`, a comma-separated `episodeIds` list and `episodeFileId`
  narrow the list; `includeEpisodeFile` and `includeSeries` default to
  false, as Seerr's light list expects, and `includeImages` is accepted and
  ignored because episode images are not stored. `GET /episode/{id}`
  returns one episode with its managed episode file embedded and
  `series: null`.
- A Sonarr `QualityProfileResource` lists every show custom format in
  `formatItems` with this profile's score (`0` when unassigned), as Radarr
  profiles do. An episode file's `customFormats` are the show custom
  formats matched by its scene name (or file name when no scene name is
  stored) under the show's primary profile, and `customFormatScore` is
  their sum. `releaseType` is `singleEpisode` for a file linked to one
  episode and `multiEpisode` for a file linked to two or more.
  `qualityCutoffNotMet` is true when the file quality ranks below the
  primary profile's cutoff quality or its custom format score is below
  `cutoffFormatScore`.
- `/series` with a `PUT` body carries the whole resource. Seerr changes only
  `monitored`, `tags` and the season list; Unseenarr applies `monitored`,
  `monitorNewItems`, `seriesType`, `seasonFolder` and the season list
  (each season flag cascades to its episodes). `qualityProfileId` and
  `tags` are accepted and ignored on a single update: series resources
  read back the stored values. The show change and the season list are
  stored in one transaction. A season number the series does not have returns a `400`
  validation array on `seasons` and changes nothing.
- `POST /series`: unless `addOptions.monitor` is sent, the `seasons` list
  decides which seasons and episodes start out monitored (an explicit
  `addOptions.monitor` wins over the list); those overrides are stored in
  the same transaction as the show itself. A duplicate TVDB id returns a
  `400` validation array (`SeriesExistsValidator`). A folder name that equals,
  contains or sits inside another show or movie folder in the same root
  folder, ignoring case and path separator, returns a `400` validation
  array on `folderName`.
- `DELETE /series/{id}` with `addImportExclusion=true` puts the show on the
  import exclusion list (see Known differences); with `deleteFiles=true` the
  library record is removed first and the show folder discarded after it
  (compat handler only; the native shows delete discards first and is
  unchanged), unless another show or movie still references that folder or
  a folder inside it. A failed
  discard leaves an orphan folder on disk, logged as an `error` with its
  path, and the removal still succeeds. Both compat
  deletes check the root folder before changing the library. When the root
  folder is unavailable they return 500 with a `message` naming the root
  folder and change nothing.
- The pinned Sonarr OpenAPI document is `v5.0.0.3041` (commit `03f822c`,
  `src/Sonarr.Api.V3/openapi.json`), stored as
  `fixtures/sonarr/openapi-5.0.0.3041.json`. `SONARR_VERSION` in
  `arr-compat::sonarr` matches that version, DTOs live in
  `arr-compat::sonarr::dto`, mapping in `arr-compat::sonarr::map`, and
  `crates/arr-compat/tests/sonarr_schema.rs` checks every serialised resource
  against the pinned schema (with `EpisodeResource.episodeFile`,
  `EpisodeResource.series`, `QueueResource.series`, `QueueResource.episode`,
  and `QualityProfileQualityItemResource.quality` allowed as `null` when
  absent). Quality ids translate bidirectionally across the four differing TV
  qualities listed in [07-release-scoring.md](07-release-scoring.md). The
  contract inventory is `COMPAT_ENDPOINTS` in `arr-compat::sonarr` (with the
  ICS feed inventoried in `FEED_ENDPOINTS`, which has no JSON fixture):
  every implemented route above has a row and, where it answers JSON, a
  fixture under `fixtures/sonarr` (shaped from the pinned schema until
  `scripts/record_sonarr.py` records a real Sonarr of the pinned version).
  `UNIMPLEMENTED_ENDPOINTS` is empty and stays available for a future `501`
  row (#96, [12-testing.md](12-testing.md)). `GET /queue` and `POST /command`
  left that list when #114 and #98 implemented them.
- Dashboard reads (#114, endpoint lists from Homarr's Sonarr integration
  and Homepage's `sonarr` widget) mirror the Radarr ones: `GET /health`
  and `/diskspace` from the database and the root folders in scope;
  `GET /queue` pages show downloads with the Radarr state mapping above
  (a season pack reads as its first episode; `seriesId`/`episodeId` are
  always sent and the `series`/`episode` objects only with
  `includeSeries`/`includeEpisode`), with `/queue/status` and
  `/queue/details` counting and listing the same records; `GET /calendar`
  returns episodes whose `airDateUtc` is in the window (today to today
  plus two days by default), monitored ones unless `unmonitored=true`,
  earliest first, embedding series and episode files only when asked
  (`includeEpisodeImages` is accepted and stays empty: episode images
  are not stored); `GET /wanted/missing` pages episodes without a file
  (`monitored=true` means episode and series monitored, false the rest,
  as upstream filters them; default sort `airDateUtc`). A `tags` filter
  on calendar or the feed matches nothing, and `wanted/missing` ignores
  the parameter: these dashboard reads do not filter shows by their tags.
  `GET /history` follows the Radarr history rules above, but lists only show
  rows. A deleted movie keeps `media_kind = movie`, so its rows never appear
  on the Sonarr mount. A deleted show keeps `media_kind = show`, so its rows
  stay in the Sonarr history with the ids the payload resolves or 0; episode
  and series ids come from the payload, then from the download and its
  episodes, else 0; `includeEpisode`/`includeSeries` embed them; `seriesIds`,
  `episodeId`, `eventType` and `downloadId` filter. Stored `deleted` reads
  `episodeFileDeleted`. The Radarr history filter is unchanged. The ICS feed at `/sonarr/feed/v3/calendar/sonarr.ics`
  (`pastDays`/`futureDays` 7/28, `unmonitored`, `premieresOnly`,
  `asAllDay`) carries one event per episode in the window, tentative
  until the episode has a file.

### Webhook payloads

Notification targets with kind `radarr_webhook` or `sonarr_webhook` receive
the same payload shape those applications send to their own webhook
notification: a companion tool that already parses Radarr or Sonarr webhooks
needs no new parser. The plain `webhook` kind keeps the Unseenarr-internal
payload, and `discord` keeps the one-line text.

| Internal event | Arr payload |
|---|---|
| `grabbed` | `Grab` |
| `imported` | `Download` with `isUpgrade: false` |
| `imported`, replacing an existing file | `Download` with `isUpgrade: true` and `deletedFiles` |
| `failed` | Not sent to arr kinds (selecting `failed` for an arr kind is a 422 at create and update time) |
| `POST /api/v1/settings/notifications/{id}/test` | `Test` |

Every arr payload carries `applicationUrl`: the origin and sub-path of
`UNSEENARR_BASE_URL`, empty when no base URL is configured. There is no
`Upgrade` event type: an upgrade is a `Download` payload with
`isUpgrade: true`, and the `webhook-upgrade.json` fixtures are Download
payloads.

Key sets and JSON types were reconstructed field-for-field from the
upstream Radarr/Sonarr `develop` payload classes in
`src/NzbDrone.Core/Notifications/Webhook/` (`WebhookPayload.cs`,
`WebhookGrabPayload.cs`, `WebhookImportPayload.cs`, `WebhookMovie.cs`,
`WebhookSeries.cs`, `WebhookEpisode.cs`, `WebhookMovieFile.cs` and
`WebhookEpisodeFile.cs` with their media-info variants, `WebhookRelease.cs`,
`WebhookGrabbedRelease.cs`, `WebhookCustomFormatInfo.cs`, `WebhookImage.cs`
and the remote variants). Upstream publishes no JSON fixtures for these
payloads: the Grab values in `fixtures/radarr/webhook-*.json` and
`fixtures/sonarr/webhook-*.json` follow the shape of the real capture in
Radarr issue #10029, and the Test bodies use the `BuildTestPayload`
constants. The contract test `crates/arr-compat/tests/webhook.rs` pins the
shapes.

A second pass compared every payload class with the builders. All
top-level keys of `Grab` and `Download` match, and so do the nested
objects: `movie` (13 keys) and `series` (17), `remoteMovie`, `episodes`,
`release` (10 keys for both apps), the import `release` (Radarr
`WebhookGrabbedRelease`; Sonarr adds `releaseType`), `movieFile` and
`episodeFile`, `deletedFiles` entries (the file shape plus
`recycleBinPath`), `customFormatInfo`, `image` (`coverType`, `url`,
`remoteUrl`), language (`id`, `name`) and `mediaInfo` (the nine keys).
`eventType` is a string enum (`Grab`, `Download`, `Test`).

Unverified or defaulted upstream details, kept visible until a capture
confirms them: the webhook serializer is outside the payload classes, so
null handling and enum conversion cannot be read off them.
- Null versus absent: Unseenarr sends `deletedFiles` as `null` (not absent)
  when the import is not an upgrade, and `null` for unset `downloadClient`,
  `downloadClientType`, `downloadId`, `filePath` and `airDateUtc`.
- Upstream `BuildTestPayload` returns a Grab payload with only some fields
  set (Radarr: `movie`, `remoteMovie`, `release`; Sonarr: `series`,
  `episodes`), so its unset download-client and custom-format properties
  are null. Unseenarr's Test body carries only the fields upstream sets.
- Enum fields: `eventType` is forced to PascalCase by an attribute on the
  enum; `coverType`, series `type` and `releaseType` inherit the global
  converter (upstream's API wire names are `poster`, `standard`,
  `singleEpisode`). Unseenarr sends `coverType` and `type` as those strings
  but `releaseType` as the enum's integer (1 for `singleEpisode`).
- `dateAdded` and `airDateUtc` are upstream `DateTime` values; Unseenarr
  sends the stored timestamp string.
- `downloadClientType` only special-cases `qbittorrent` to `qBittorrent`
  and `sabnzbd` to `SABnzbd`; `releaseGroup`, `indexerFlags` and custom
  format names default to empty (not stored); `languages` come from the
  stored file; `mediaInfo` defaults (`0`, `""`, `[]`) because files are not
  probed, and `height`/`width` are always `0` (not probed). Live payloads also default
what is not loaded: movie `genres` are the stored labels (empty for movies
added before they were stored), Sonarr `tags` are always `[]`
today, `originalLanguage` is `{id: 0, name: "Unknown"}` (no language is
stored on a movie or a show), and `deletedFiles` entries send
`languages: []`, the default `mediaInfo`, `sourcePath: ""` and
`recycleBinPath: ""` (the replaced file's stored languages and media are not
carried through). Sonarr targets receive `Grab` for episode grabs and one
`Download` per imported episode file, with `isUpgrade` and `deletedFiles`
when the file replaces an existing one; a movie download for a Sonarr
target is dropped with a warning, and an episode download for a Radarr
target likewise.

### Recyclarr endpoints (M11)

Endpoint list taken from Recyclarr's source (`recyclarr/recyclarr`, `src/Recyclarr.Api.Radarr/`: `CustomFormatApi.cs`, `QualityProfileApi.cs`, `QualityDefinitionApi.cs`, `SettingsApi.cs`). Base `/radarr/api/v3`, same auth and rules as above.

| Method and path | Status | Permission |
|---|---|---|
| `GET /system/status` | V1 | `settings:read` |
| `GET /language` | M11 | `profiles:read` |
| `GET /qualityprofile` | V1 | `profiles:read` |
| `GET /qualityprofile/schema` | M11 | `profiles:read` |
| `GET /qualityprofile/{id}` | M11 | `profiles:read` |
| `POST /qualityprofile` | M11 | `profiles:manage` |
| `PUT /qualityprofile/{id}` | M11 | `profiles:manage` |
| `GET /customformat` | M11 | `profiles:read` |
| `GET /customformat/{id}` | M11 | `profiles:read` |
| `POST /customformat` | M11 | `profiles:manage` |
| `PUT /customformat/{id}` | M11 | `profiles:manage` |
| `DELETE /customformat/{id}` | M11 | `profiles:manage` |
| `GET /qualitydefinition` | M11 | `profiles:read` |
| `PUT /qualitydefinition/update` | M11 | `profiles:manage` |
| `GET /customformat/schema` | M11 | `profiles:read` |
| `GET/PUT /config/mediamanagement`, `GET/PUT /config/naming` | Not implemented (501) | |

Notes:

- Recyclarr's version check reads only `version` from `GET /system/status`. It needs Radarr 5.9.0.9049 or later for the higher quality-definition limits (2000/1999); `system/status` reports the pinned 7.0.3.10918, so those limits apply.
- Recyclarr uses the unnamed `/radarr/api/v3` address. `POST /qualityprofile` on a named address is refused with a `400` message because the address reads only the profiles assigned to it.
- `GET /customformat/schema` returns the supported specification implementations and field definitions from `arr-compat` for Recyclarr's custom format sync.
- `config/mediamanagement` and `config/naming` belong to Recyclarr's separate media-management and naming sync features. A sync of custom formats, quality profiles and quality definitions never calls them, so they keep the 501 fallback.
- `DELETE /qualityprofile/{id}` and `PUT /qualitydefinition/{id}` exist in Radarr but Recyclarr does not call them; they are not implemented.
- Custom format specifications keep their Radarr metadata (through the native `extra` fields). A specification that cannot be parsed is returned with its readable name, implementation, negate, required and field name/value pairs instead of being dropped.
- Quality profile `formatItems` lists every custom format with this profile's score (zero when unassigned). `items` keep Radarr's order and quality ids; the member `allowed` flags of a group collapse to the group's flag because Unseenarr stores one flag per group.
- Quality definitions use Radarr's top-level id and weight = position + 1; `quality.id` is Radarr's quality id. Sizes are MB per minute of runtime; `null` means no limit or no preference.
- A movie file's `customFormats` are the formats that match its file name and metadata and `customFormatScore` is their sum in the movie's primary profile. A queue record carries only the download's stored `customFormatScore`; its `customFormats` list is empty.
- A real Recyclarr run was not possible here (no .NET SDK; Docker exists but no live server and config to point it at). Idempotence is covered by `recyclarr_sync_sequence_is_idempotent` in `crates/api/tests/radarr_recyclarr.rs`, which replays the request sequence twice and asserts the second pass writes nothing.

## Field mapping: Radarr MovieResource

| Radarr field | Unseenarr source |
|---|---|
| `id` | `movies.id` |
| `title`, `originalTitle`, `sortTitle`, `year`, `overview`, `runtime` | same columns |
| `tmdbId`, `imdbId` | `tmdb_id`, `imdb_id` |
| `titleSlug` | TMDB id as string |
| `path` | root folder path + `folder_name` |
| `rootFolderPath` | root folder path |
| `folderName` | same as `path` |
| `qualityProfileId` | `quality_profile_id` |
| `monitored`, `minimumAvailability` | same columns |
| `isAvailable` | computed from release dates and minimum availability |
| `hasFile`, `movieFile` | from `movie_files`; `movieFile.mediaInfo` defaults when unknown |
| `status` | `tba`, `announced`, `inCinemas`, `released` from TMDB dates |
| `added` | `added_at` |
| `tags` | tag ids |
| `images`, `ratings`, `genres`, `studio`, `certification`, `youTubeTrailerId`, `website`, `collection`, `popularity`, `statistics` | value if stored, otherwise the schema default (empty list, empty string, zero) |

`genres` are stored when a movie is added or refreshed, from the TMDB
details. A movie added before that storage existed reports `[]` until a
metadata refresh fills the column.

`system/status` returns `appName: "Radarr"`, `urlBase: "/radarr"` and a fixed
Radarr version: the version of the Radarr release whose OpenAPI document and
recorded responses are pinned for the contract tests. One constant in
`arr-compat`, raised together with the pinned schema. A client that reads
the version then sees exactly the API it was told about. Unseenarr's own
version is in `GET /api/v1/health`.

### Pinned schema and DTOs

The pinned OpenAPI document is Radarr `v7.0.3.10918` (commit `af772b0`,
`src/Radarr.Api.V3/openapi.json`), stored as
`fixtures/radarr/openapi-7.0.3.10918.json`. `RADARR_VERSION` in
`arr-compat` is that version; a test fails if the file name and the constant
differ. The DTOs are in `arr-compat::radarr::dto`, the mapping in
`arr-compat::radarr::map`. They cover the compat resources and the import
resources: `MovieResource`, `MovieFileResource`, `QualityProfileResource`,
`RootFolderResource`, `TagResource`, `QueueResource` with paging,
`CommandResource`, `SystemResource`, `CollectionResource`, `CustomFormatResource`,
`IndexerResource`, `DownloadClientResource` and `QualityDefinitionResource`.
The contract test validates every one of them against the pinned schema.
`arr-compat` does not read the database, so the mapping takes plain `*View`
structs that `api` fills from the `db` models.

Rules the contract test (`crates/arr-compat/tests/schema.rs`) checks:

- Every property of the schema is in the output, none is added. The upstream
  document has no `required` lists; the test demands all properties anyway.
- A value Unseenarr lacks is the default: empty string, zero, empty list,
  `false`, `0001-01-01T00:00:00Z` for a date-time that cannot be null, and
  `null` where the schema is `nullable` (for example `inCinemas`, `hasFile`).
- Four objects are `null` instead of a made-up default: `movieFile` of a
  movie without a file, `collection`, `movie` of a queue record without a
  movie, and `quality` of a quality group. Radarr leaves them out; Unseenarr
  sends `null` so that the key is present. The schema does not mark them
  nullable; the test lists them.
- Quality profile `language` uses Radarr's language ids (`any` is -1,
  `original` is -2, `en` is 1; a code Unseenarr cannot place is 0, `Unknown`).
- `minimumAvailability` on input: `tba` means `announced`, `deleted` is
  rejected. Missing means `released`, as in Unseenarr's own API.
- Input bodies are read leniently: unknown fields are ignored and every
  field is optional until an operation needs it (`MovieRequest::into_add`
  needs `tmdbId`, `qualityProfileId` and `rootFolderPath`; `into_update`
  needs `id`). `movieIds` of `POST /command` is not in the upstream `Command`
  schema and is read from its own struct.

`qualityProfileId`, `hasFile` and `movieFile` describe the primary movie
profile. Other profiles and unmanaged files are not visible through the
compat API in V1. The Radarr quality profile endpoints, movie add and movie
edits use only movie profiles. A show profile id on an add or edit returns a
`400` validation error on `qualityProfileId`; `GET /qualityprofile/{id}` and
`PUT /qualityprofile/{id}` return `404` for a show profile.

### Root folder resources

`GET /rootfolder` on both mounts reads the `root_folders` rows of the
mount's kind (movie for Radarr, show for Sonarr) in the caller's
`settings:read` scope:

| Field | Source |
|---|---|
| `id`, `path` | `root_folders.id`, `root_folders.path` |
| `accessible` | true when the folder is readable as a directory |
| `freeSpace` | bytes available to the server on the folder's filesystem (`fs4` available space), null when inaccessible or the query fails |
| `totalSpace` | Sonarr only: total bytes of that filesystem (`fs4` total space), null when inaccessible or the query fails |
| `unmappedFolders` | direct subdirectories on disk whose name matches no stored folder name, compared without regard to case and sorted by name; `name`, `path` (root joined with name), `relativePath` (name). On the Radarr mount the stored names are `movies.folder_name`; on the Sonarr mount they are `shows.folder_name` |

A folder that cannot be read does not fail the whole response. It is
listed with `accessible: false`, null space values and an empty
`unmappedFolders` list. A database failure returns `500`. The Sonarr
`/health` and `/diskspace` reads use the same show folder names for
`unmappedFolders`; `/diskspace` reports zero space for an inaccessible
folder.

Root folder resources are mapped above. Quality profile, tag and queue resources
follow the pinned schema and fixtures.

### Named compatibility addresses (#691)

A named address mounts the Radarr or Sonarr API at `/radarr/<slug>/api/v3` or
`/sonarr/<slug>/api/v3`, and its calendar feed at `/radarr/<slug>/feed/v3` or
`/sonarr/<slug>/feed/v3`. In Seerr, enter the URL base `/radarr/<slug>` or
`/sonarr/<slug>`. Each address has one media kind (Radarr is `movie`, Sonarr is
`show`) and one or more quality profiles of that kind, ordered. A quality
profile belongs to at most one address. The unnamed `/radarr/api/v3` and
`/sonarr/api/v3` mounts keep their existing behaviour and show every profile of
their kind.

Manage addresses under Settings, Server addresses (needs `settings:manage`), or
through `/api/v1/compat-addresses` (all methods need `settings:manage`). The
page creates and edits an address, orders its profiles, and copies the URL base
and profile names for Seerr. Removing a profile from an address or deleting the
address touches no title and no file.

Every route under a named address uses the same permission as the unnamed
route, and an unknown slug answers `404` to an authenticated key (`401` without
one). `GET /system/status` reports the address URL base, such as `/radarr/4k` or
`/sonarr/hd`. The address narrows
the API to its profiles and files:

- `GET /qualityprofile` lists only the address's profiles, in address order.
  An add or editor update whose `qualityProfileId` is outside the address
  returns a `400` validation error on `qualityProfileId`.
- List, get and lookup report a title as present when it has at least one of
  the address's profiles. A title with none is absent from the list and lookup
  returns the outside-library result (or `404` on `GET /movie/{id}` or
  `GET /series/{id}`).
- `hasFile` is true when any of the address's profiles on the title has a
  file. The resource shows the address profile with a file first, then the
  address order; `movieFile` or the episode file shown is that profile's file.
  On Sonarr the series resource keeps one selected profile for
  `qualityProfileId` and its season counts, while episode views
  (`GET /episode`, `GET /episode/{id}`), calendar files, `wanted/missing` and
  `MissingEpisodeSearch` treat an episode as having a file when any of the
  address's show profiles has one.
- `POST /movie` or `POST /series` for a title that has none of the address's
  profiles attaches the requested profile to the existing title and returns
  the title (`201`) instead of failing as a duplicate. Only the profile is
  attached: shared fields and tags stay as stored. A title that already has an
  address profile still answers the duplicate `400`.
- `DELETE /movie/{id}` or `DELETE /series/{id}` detaches only the address's
  profiles from the title. With `deleteFiles=true` it removes only their
  managed files and leaves other profiles and files in place. The title itself
  is deleted only when no profile remains. Removing an address profile changes
  no title and no file.
- `GET /queue`, `/queue/details`, `/queue/status`, `/history` and the search
  commands (`MoviesSearch`, `MissingEpisodeSearch`) and search-on-add cover
  all of the address's profiles and no others. The same scoping applies to
  the dashboard reads and the calendar/wanted views under the address.
- `PUT /movie` and the editors attach a profile from the address as non-primary
  as before, and on a named address refuse a profile the address does not
  offer. On a named address the editors attach the profile without changing
  which profile is primary; the unnamed mounts keep promoting it to primary.
- `POST /qualityprofile` is refused on a named address with a `400` message
  because a new profile is not assigned to that address. Use the unnamed
  `/radarr/api/v3` address for Recyclarr. History rows are attributed to a
  named address only by the `qualityProfileId` recorded when the row was
  written; a row with no recorded profile stays out of every address.

## E. Torznab and Newznab feeds

Each saved Torznab, Newznab or Cardigann indexer is served as a
Prowlarr-compatible per-indexer feed at `/prowlarr/{id}/api`. The feed takes
the API key in `?apikey=` or `X-Api-Key` and needs `search:run` on that key. Feeds support
`t=caps`, `t=search`, `t=tvsearch`, `t=movie`, `t=music` and `t=book`. Music
and book searches use the indexer's text search after checking that the
indexer advertises that mode. A request without a query or id returns the
latest releases, sent upstream with the requested mode when the indexer
advertises it and plain search otherwise. Caps mirror the indexer's own
modes, limits, retention and categories, with both `music-search` and
`audio-search` carrying the music mode.

Feed item links point at `/prowlarr/{id}/download` with a signed, encrypted
target that carries the path id and the id of the key that minted the link.
A link minted for one key is refused for another key and after that key is
revoked. Downloads need `release:grab`. A changed, mismatched or expired link
is refused, an expired one with `410`. The file is fetched through the
indexer's client, proxy, pacing and timeout. Tracker URLs, tracker keys and
magnet links never appear in the feed; the guid is a stable hash of the
upstream guid.

Errors use Newznab XML `<error code="..." description="..."/>`: `100` for a
missing or invalid key, `102` for a missing permission, `200` for a missing
`t`, `201` for an invalid parameter or link, `202` for an unknown function or
indexer, `203` for a mode the indexer cannot serve, `410` for a disabled
indexer or expired link, and `429` with `Retry-After` for a reached limit,
an active back-off or a retryable upstream failure. A refused parameter or
permission does not count as an indexer failure.

Feed requests count in the indexer limits and history. One feed request
reserves one query when it reaches the indexer, and a download reserves one
grab when it reaches the indexer or a magnet redirect. A cached caps reply,
an unsupported request and a local URL error do not spend quota, and a cached
caps reply does not clear a back-off. Upstream caps, search and RSS calls
write history rows with the calling app parsed from the `User-Agent` or
`X-Prowlarr-Client` header value (`sonarr`, `radarr`, `lidarr`, `readarr`,
`whisparr`, `prowlarr` or `other`). A download writes one grab row for each
attempt that reaches the indexer, with its outcome; a local refusal before
the request writes none. The API key stays out of access logs: the request
log records the path only.

## F. Prowlarr v1 API

Base: `/prowlarr/api/v1`. Tools enter `http://host:port/prowlarr` as the
Prowlarr URL. Auth: `X-Api-Key` header or `?apikey=` query, backed by
Unseenarr API keys. Session cookies are not accepted, and the key stays out
of access logs because the request log records the path only. Errors use
Prowlarr-style JSON `{ "message": ..., "description": ... }`: `401` for a
missing or invalid key, `403` for a missing permission, `400` for a bad
parameter or when every selected indexer is unavailable, `404` for an
unknown path or an unsupported method and `500` for an internal error.
Unsupported endpoints and methods answer `404`, never an empty success.

Paths are matched case-insensitively. The subset is read-only: indexer and
search writes are not served.

| Method and path | Permission | Response |
|---|---|---|
| `GET /system/status` | `indexers:read` | Prowlarr `SystemResource`; reports `appName: "Prowlarr"`, the pinned version and `urlBase` |
| `GET /indexer` | `indexers:read` | Prowlarr `IndexerResource` list, ordered by name |
| `GET /indexer/{id}` | `indexers:read` | One `IndexerResource`; `404` when the id is unknown or not an integer |
| `GET /indexerstatus` | `indexers:read` | `IndexerStatusResource` list of indexers with an active back-off |
| `GET /search` | `search:run` | `ReleaseResource` list |

The pinned upstream document is Prowlarr `v3.2.1.5871` (commit
`51c6aab6474b4c24578b015a620e46743ea5d78b`, `src/Prowlarr.Api.V1/openapi.json`),
stored as `fixtures/prowlarr/openapi-3.2.1.5871.json`. `PROWLARR_VERSION` in
`arr-compat` is that version, and a test fails when the file name and the
constant differ. The contract test in `crates/arr-compat/tests/prowlarr_schema.rs`
validates `SystemResource`, `IndexerResource`, `Field`,
`IndexerCapabilityResource`, `IndexerCategory`, `IndexerStatusResource` and
`ReleaseResource` against that document. Every property is present; two
objects Prowlarr itself leaves out, `IndexerResource.message` and
`IndexerResource.status`, are `null`.

The pinned Prowlarr document removed the per-indexer `enableRss`,
`enableAutomaticSearch` and `enableInteractiveSearch` properties from the
indexer resource. The import client still reads them from older Prowlarr
instances; responses here do not send them. The API searches every enabled
indexer it selects, as Prowlarr does. The per-indexer Unseenarr search
switches govern Unseenarr's own searches, not this API.

### Supported tools

Sources checked on 2027-01-01 against each project's published tag:

| Tool | Version and source | Endpoints used |
|---|---|---|
| Comet | `v2.59.0`, `g0ldyy/comet` commit `a3b75ec` | `GET /indexer`, `GET /indexerstatus`, `GET /search` |
| Prowlarr Search Plugin for qBittorrent | `v2.4`, `MANCrimSon/prowlarr-qbittorrent-plugin` commit `64610fb` | `GET /indexer`, `GET /search` |
| Prow Station | `v1.0.0`, `marinfrankovic/prowlarr-download-station` commit `52ab7d8` | `GET /indexer`, `GET /search` |
| n8n community node | `n8n-nodes-prowlarr` `v0.1.4`, `Izakun/n8n-nodes-prowlarr` commit `d85060e` | `GET /system/status`, `GET /indexer`, `GET /indexer/{id}`, `GET /search` |

Comet reads the indexer list and blocked statuses to discover torrent
indexers, then searches each with `query`, `type=search` and repeated
`indexerIds`. It reads `guid`, `title`, `seeders`, `size`, `indexer`,
`infoHash`, `downloadUrl` and `infoUrl`. Its `GET /health` and `POST /command`
operations are outside this subset and answer `404`. The n8n node's health
and command operations are outside this subset and answer `404` too.

The qBittorrent plugin reads `enable`, `supportsSearch`, `protocol`,
`priority`, `capabilities.categories`, `name` and `id` from the indexer
list, then searches one indexer or all torrents with `indexerIds=-2`. It
reads `title`, `indexer`, `indexerFlags`, `magnetUrl`, `downloadUrl`,
`infoHash`, `size`, `seeders`, `leechers`, `infoUrl`, `commentUrl`, `guid`,
`publishDate`, `protocol` and `categories` from each release. Prow Station
verifies the connection with `GET /indexer?apikey=`, then searches with
`type=search`, `limit=100`, `query` and repeated `indexerIds`.

### Indexer resources and masking

`GET /indexer` and `GET /indexer/{id}` map each saved indexer to Prowlarr's
`IndexerResource`. The `fields` list holds `baseUrl` with the stored URL,
`apiKey` with privacy `apiKey`, and `categories` with the sorted union of the
stored movie and TV categories. When a key is stored, the `apiKey` field
value is `********`, the value Prowlarr's `SchemaBuilder` uses for privacy
levels `apiKey` and `password`; the encrypted column value never leaves the
server. An indexer with no key stores an empty value.

Other mapped properties are `id`, `name`, `implementationName` (`Torznab`,
`Newznab` or `Cardigann`) and `configContract` (`TorznabSettings`,
`NewznabSettings` or `CardigannSettings`), `infoLink`, `tags`,
`definitionName` (the stored definition id, else the lowercase kind),
`enable` from the enabled switch, `protocol` (`torrent` for Torznab and
Cardigann, `usenet` for Newznab), `privacy` (the definition's `type` for
Cardigann mapped to Prowlarr values, otherwise `private`), `priority`,
`downloadClientId: 0`, `appProfileId: 1`, `added` from `created_at`,
`sortName` as the normalized name, `indexerUrls` with the stored URL,
`supportsRss: true`, `supportsSearch: true`, `supportsPagination: true`,
`redirect` and `supportsRedirect` true for Newznab, and `capabilities` with
the standard category tree built from the stored categories. The limits,
search parameter lists and `supportsRawSearch` of `capabilities` come from
the cached capabilities of the indexer, or from the definition for a
Cardigann indexer. Without cached capabilities they stay empty and
`supportsRawSearch` is false; listing indexers never contacts an indexer for
them. A Cardigann
indexer also carries the definition's `description`, `language` and
`encoding`, its `definitionFile` field and an advanced `minimumSeeders`
field. `message` and `status` are `null`; `presets` and `legacyUrls` are
empty.

### Search

`GET /search` takes `query`, `type`, `indexerIds`, `categories`, `limit` and
`offset`; names are matched case-insensitively and repeated or comma-separated
values are accepted for `indexerIds` and `categories`. `type` is `search` by
default and accepts `movie`, `tvsearch`, `music` and `book`; another value
uses the basic text search, as Prowlarr does. A missing or empty `query`
returns the latest releases in the requested mode when the indexer advertises
it. Music and book requests return no rows from an indexer that does not
advertise that mode.

`indexerIds` selects enabled indexers by id. `-1` selects every enabled
Usenet indexer and `-2` every enabled Torrent indexer, alone or with ids.
With no `indexerIds` every enabled indexer is searched. A list that selects
no enabled indexer answers `400` with `Search failed due to all selected
indexers being unavailable`. `categories` holds positive Newznab category ids;
an empty list searches every category. `limit` and `offset` are non-negative.
`offset` goes to the indexer only when a `limit` is given or the caps
advertise a page size; without either the indexer receives neither. A
requested `limit` is clamped to the indexer's advertised maximum and a
`limit` of `0` returns an empty list without a request.

Indexers are searched in parallel. Releases without a non-blank download or
magnet URL are dropped before duplicates are chosen. Duplicate upstream guids
keep the source with the higher priority, which is the lower `priority`
number. A failing,
backed-off or over-limit indexer contributes no rows and does not fail the
response, which keeps whatever other indexers found. Search requests count in
the indexer limits and write indexer history with the calling app parsed
from the `User-Agent` or `X-Prowlarr-Client` header value. Retryable failures
record a back-off, and `GET /indexerstatus` reports the indexer with its
`disabledTill` until then.

Each `ReleaseResource` has `id: 0`, a stable hashed `guid`, `title`,
`sortTitle`, `age`, `ageHours` and `ageMinutes` from the publish date, `size`,
`files`, `grabs`, `indexerId`, `indexer`, `imdbId` as a number without the
`tt` prefix, `tmdbId`, zero `tvdbId` and `tvMazeId`, an RFC 3339
`publishDate`, `categories` with standard names and Prowlarr `indexerFlags`
names (`G_Freeleech`, `G_Internal`, `Nuked` and the rest). `commentUrl` and
`posterUrl` are `null`. `infoHash` is lowercase, `seeders` and `leechers`
come from the indexer, `protocol` is `torrent` or `usenet`, `fileName` is
the title with `.torrent` or `.nzb`, and `downloadClientId` is `null`.

`downloadUrl` and `magnetUrl` are signed links to
`/prowlarr/{id}/download` carrying the same encrypted ticket as section E.
The ticket names the key that minted it, so a download needs
`release:grab` on that key; a magnet link answers `302` to the magnet.
`infoUrl` is the download proxy link so clients such as Comet that need a
non-empty details link still work. Tracker URLs, tracker keys, upstream
keys and raw magnet links never appear in the JSON response.

### Manual check

Tool: Prowlarr Search Plugin for qBittorrent `v2.4` (`prowlarr.py`).

Setup: a local Unseenarr built from this branch, an API key with
`indexers:read`, `search:run` and `release:grab`, and one Torznab indexer
pointing at a local fake indexer serving caps, a search feed and a
`.torrent` file. The plugin's `prowlarr.json` held
`http://127.0.0.1:17979/prowlarr` and the key. The published plugin was run
standalone with `python3 prowlarr.py Matrix all` because qBittorrent's
nova3 runtime is not installed here.

Result: the plugin read `GET /indexer`, found the fake indexer, searched it
with `GET /search?query=Matrix&type=search&indexerIds=1`, and printed
`The.Matrix.1999.1080p.BluRay.x264-GRP [Fake Indexer] (8589934592 B)` with a
proxy link on the Unseenarr host. The output contained neither the upstream
key nor the tracker passkey. Fetching the returned `downloadUrl` returned
`200 application/x-bittorrent` with the fake torrent bytes. The integration
tests cover the endpoints and parameters these four tools use.
## G. Indexer sync

Each saved Torznab, Newznab or Cardigann indexer is served at
`/prowlarr/{id}/api`. A Cardigann indexer is synced as a Torznab torrent
feed. Issue #733 adds its feed to Sonarr, Radarr, Lidarr, Readarr and
Whisparr through the indexer endpoints of each app, and issue #734 adds it to
Mylar3 and LazyLibrarian through their provider commands. Only those
endpoints and commands are written. Sonarr, Radarr and Whisparr use
`GET/POST /api/v3/indexer` and `PUT/DELETE /api/v3/indexer/{id}`; Lidarr and
Readarr use `GET/POST /api/v1/indexer` and `PUT/DELETE /api/v1/indexer/{id}`.
Mylar3 and LazyLibrarian use `GET /api` with `cmd=listProviders` or
`listNabProviders`, `addProvider`, `changeProvider` and `delProvider`, passing
the app key as the `apikey` query parameter and provider fields as query
parameters. Every request carries `Unseenarr/<version>`. No other setting,
quality profile, library item, file or command in the app is written.

An app entry has `kind` (`radarr`, `sonarr`, `lidarr`, `readarr`, `whisparr`,
`mylar3` or `lazylibrarian`), `name`, `url`, the app's API key, categories,
local indexer tag ids and a sync level: `off`, `add_remove` or `full`. The
app key is stored
encrypted and never returned. Creating an app entry also creates a dedicated
Unseenarr API key owned by an enabled Owner with `search:run` and
`release:grab`, stores it encrypted, and uses it as the `apiKey` of every feed
it adds to that app. Deleting the app entry revokes that key. Responses never
carry either key; `hasApiKey`, `apiKeyMustBeReentered` and
`feedKeyMustBeReentered` report whether the stored keys can be decrypted.

The feed URL of local indexer `{id}` is `<base>/prowlarr/{id}/`, with
`apiPath` `/api` on the five arr apps, including Sonarr. Mylar3 and
LazyLibrarian store the full provider host `<base>/prowlarr/{id}/api`.
`<base>` comes from
`UNSEENARR_BASE_URL` including its sub-path; without it, a manual sync or
takeover takes the request origin and stores it so the scheduled task can use
the same base. The origin follows the same `Host` and trusted-proxy
`X-Forwarded-Proto` rules as the per-indexer feeds. The `indexer_sync.sync`
task runs every hour. Sync, takeover, and app entry update and delete runs are
serialized by one lock shared by the task and the endpoints, so two runs
cannot create the same feed twice or change an app entry in the middle of a
sync.

The sync profile holds the three search switches and an optional minimum
seeders value. Every synced feed of the five arr apps gets `enableRss`,
`enableAutomaticSearch` and `enableInteractiveSearch` from the profile. When
the profile sets `minimumSeeders`, the feed gets that value; when it is
blank, an existing feed keeps its own value and a new feed gets 0. Mylar3
and LazyLibrarian provider answers have no search switches and no minimum
seeders field, so the sync manages their name, provider type, host, API key,
categories and enabled flag, and leaves their other provider settings alone.
Mylar3 commands use the provider id from `listProviders` as `prov_id` on
`changeProvider` and `delProvider`, and pass a newznab provider's `uid` back
on `changeProvider` so changing categories keeps it. LazyLibrarian keeps only
categories in 3000 to 3999 and 7000 to 7999, so the sync filters the
categories it sends to that range and a second run sends no write.

A local indexer is selected for an app when it is enabled, shares one of the
app entry's tags unless that list is empty, and has at least one category
the app entry lists unless that list is empty. The categories sent to the app
are the selected indexer's categories filtered by the app categories. Sonarr
receives only TV categories in `categories`, and 5070 in `animeCategories`;
movie categories are never sent to Sonarr. The default category lists are
Prowlarr's: Radarr 2000, 2010, 2020, 2030, 2040, 2045, 2050, 2060, 2070,
2080 and 2090; Sonarr 5000, 5010, 5020, 5030, 5040, 5045, 5050, 5070 and
5090; Lidarr 3000, 3010, 3030, 3040, 3050 and 3060; Readarr 3030, 7000, 7010,
7020, 7030, 7040, 7050 and 7060; Whisparr 6000, 6010, 6020, 6030, 6040, 6045,
6050, 6070, 6080 and 6090; Mylar3 7030; LazyLibrarian 3030, 7000, 7010, 7020,
7030, 7040, 7050 and 7060.

Ownership is stored per app in `indexer_app_links`: each row records the app
indexer id or, for Mylar3 and LazyLibrarian, the provider type and name, and
the local indexer id, kept after a local indexer is deleted. A feed is linked
only after Unseenarr created it or after the user took it over, so the app
never changes an indexer it did not create or take over. Changing an app
entry's URL to another app instance clears its links in the same lock as the
update, and before any update or delete the remote `baseUrl` path must end in
`/prowlarr/<local indexer id>/`, or the remote host path must end in
`/prowlarr/<local indexer id>/api` for the two book apps. A linked identity
that now belongs to a user's own indexer drops its link, changes nothing and
records a note. An app sync:

- `off` makes no request and changes nothing.
- `add_remove` adds missing linked feeds and removes feeds whose local
  indexer was deleted, disabled or no longer matches the app. It never
  updates an existing feed.
- `full` also updates a linked feed when a field Unseenarr manages changed.
  An update sends the existing resource back with only the managed fields
  changed, keeping the priority, tags, download client, other field values
  and unknown keys the user changed in the app. For Mylar3 and LazyLibrarian
  `changeProvider` sends only the managed provider parameters, so priority,
  seed settings and other provider settings stay as the app stored them.
  A Mylar3 case-only rename changes the provider name through `prov_id`. A
  masked `apiKey` of `********` from a GET counts as equal to the stored feed
  key, so a second run sends no write, while any real update sends the real
  key.

Managed fields of the five arr apps are the name, implementation, protocol,
config contract, the three search switches, `baseUrl`, `apiPath`, `apiKey`,
`categories`, Sonarr `animeCategories` and `minimumSeeders` on Torznab feeds
when the profile sets it. Newznab feeds never get `minimumSeeders`. Managed
fields of Mylar3 and LazyLibrarian are the provider type, name, host, API
key, categories and enabled flag. A field the app kind does not know is not
sent. A second run with the same local indexers and profile sends no write. A
refused feed is recorded as an error with the other errors of the same run,
and the remaining feeds still sync. A 400 validation error on create or
update of an arr app is retried once with `forceSave=true`; a name validation
error is not retried and is recorded with a clear note. A missing provider on
delete counts as already removed, and syncing stops early only on an
unavailable app or a refused API key. The app is recorded as failed when any
feed failed, with those messages; syncing every app continues with the other
apps, so an offline app does not stop the sync of the others. A single app
sync answers `502 indexer_app_failed` when it fails, and a stored key that
cannot be decrypted answers `409 indexer_app_key_unreadable`.

Takeover lists feeds in the app that Prowlarr created. A feed is recognized
when its `baseUrl` for an arr app, or its host for Mylar3 and LazyLibrarian,
belongs to a configured Prowlarr import source and points at a positive
indexer id path with a slash boundary after the source path. The local
indexer comes from that source's `import_map`, with the local indexer name as
a fallback. The preview
(`GET /api/v1/indexer-apps/{id}/takeover-preview`) changes nothing and marks
as not takeable feeds without a matching local indexer, feeds whose local
indexer is already synced to the app, feeds whose local indexer is not
selected for the app entry, and book-app feeds whose provider type differs
from their local indexer. When two feeds map to the same local indexer, the
preview adds a note that the user may choose one of them. Arr candidates use
`appIndexerIds` and Mylar3 or LazyLibrarian candidates carry an
`appIndexerKey` of provider type and name. The takeover
(`POST /api/v1/indexer-apps/{id}/takeover`) accepts `appIndexerIds`
or `appIndexerKeys`, rejects two selected feeds with the same local indexer
before any write, changes only the selected feeds, turns each into this
server's feed, and links it as taken over. Feeds not selected and feeds the
user created stay unchanged. When one feed fails, the response reports the
feeds taken over and the errors, and the audit event records what changed.
All feeds failing answer `502 indexer_app_failed`.

The page is `/settings/indexer-sync`, with the app entries, the sync profile
and the takeover preview. Its endpoints and the sync profile settings need
`indexers:manage`. Tests use the indexer list fixtures in
`fixtures/indexer_sync/` for each of the seven apps, shaped from recorded
answers, and fake apps that mirror how the real apps answer; no test contacts
a real app.

## Known differences

- One Unseenarr serves what used to be several instances. A companion tool that
  needs "4K server" and "1080p server" entries points both at Unseenarr and
  chooses a different quality profile (or uses named addresses for separate
  profiles and statuses).
- Ids differ from the imported instances.
- A movie or show can have several profiles and files. The unnamed compat
  mount shows the primary profile and its file. A named address shows the
  address's profile and file, preferring a profile with a file and then the
  address order.
- Custom formats are exposed through the Recyclarr compat endpoints (M11); movie
  resources still show no custom formats, only movie files do.
- On the Radarr mount, commands other than `MoviesSearch` and
  `RefreshMonitoredDownloads` return 501. On the Sonarr mount, commands other
  than `MissingEpisodeSearch` and `RefreshMonitoredDownloads` return 501.
  Command resources carry `id: 0` and no `GET /command/{id}` polling; Seerr
  follows progress through `GET /queue` instead.
- Queue deletes are not implemented (out of scope for #79); downloads are
  removed through Unseenarr's own queue.
- History `languages` and `quality` filters are not applied on either
  mount; the listed history parameters are. A Sonarr history row whose
  payload and download kept no episode or series id reads both as 0.
- `PUT /movie` and `PUT /movie/{id}` ignore `rootFolderPath` and the
  `moveFiles` flag: the root folder is set once at add time (V1 limitation).
  The bulk editors below keep that rule.
- `PUT /movie/editor` and `PUT /series/editor` (#354) apply one change to
  many items in one transaction per request (docs/05-api.md, "Bulk
  editing"). `qualityProfileId` sets the primary profile, attaching it
  first when an item does not have it yet; an attach needs `library:add`
  in the item's library. On a named address the editor attaches the profile
  as non-primary and keeps the current primary. That differs from
  `PUT /movie`, which attaches a new profile as non-primary for the Seerr
  second server flow. `tags`
  follows `applyTags` (`add`, `remove` or `replace`; absent means
  `replace`). `rootFolderPath`, `moveFiles`, `deleteFiles` and
  `addImportExclusion` on the editor resource are accepted and ignored,
  as are `language` and `addImportListExclusion` on the series editor;
  `seriesType` and `seasonFolder` there are set on every series, as on
  `PUT /series`. The upstream bulk
  deletes (`DELETE /movie/editor`, `DELETE /series/editor`) are not
  implemented.
- `POST /seasonpass` (#354) sets the monitored flag of each listed series
  and of each listed season, cascading to episodes. `monitoringOptions`
  is accepted and ignored: Unseenarr has no episode-level monitoring
  rule to apply from it. Every listed season must exist on its series;
  validation runs before any write and every entry is applied in one
  transaction, so a failed entry changes nothing.
- A duplicate `POST /movie` (TMDB id already in the library) returns a `400`
  Radarr validation array (`MovieExistsValidator`), not a `409`. On a named
  address an existing title with none of the address's profiles attaches the
  requested one instead. `POST /series` follows the same rule.
- Compat adds bypass the native request flow (ADR 0013): `POST /movie` on
  the Radarr mount and `POST /series` on the Sonarr mount add directly
  under a key holding `library:add`, as Seerr needs, and they never create
  a native request. A key with `requests:create` but without `library:add`
  gets 403 on both adds and creates nothing. Give Seerr a dedicated key
  with only the permission subset it needs, and revoke the key when Seerr
  no longer uses it. Whoever holds that key can add without approval
  inside Unseenarr. Native requests live only on `/api/v1/requests`; a
  title added through the compat API fulfils a pending native request for
  it instead of duplicating the title.
- Seerr sends its API key as `?apikey=` on every compat request. Unseenarr's
  own logs never record it (the 501 `warn` line carries method and path
  only), but a reverse proxy that logs full URLs does; keep Seerr-to-Unseenarr
  traffic on a trusted network and strip the query string in proxy logs
  where possible ([13-deployment.md](13-deployment.md), "Seerr (Radarr server)").
- Import exclusions (#355): deleting a movie or show with
  `addImportExclusion=true` (compat or native delete) records the title by
  TMDB id (movies; shows by TMDB or TVDB id). Every add path consults the
  list: native adds return `409` (`movie_excluded`/`show_excluded`), compat
  adds return a `400` validation array (`ImportExclusionValidator` on
  `tmdbId`/`tvdbId`), an instance import or library adoption reports a
  title that is not already in the library as skipped, and a monitored
  collection leaves it out. The list is
  managed natively (`GET`/`DELETE /api/v1/import-exclusions`); the compat
  `/importexclusion` management endpoints are not implemented, and a
  source instance's own exclusions are not imported.
- Import lists are a post-V1 design (ADR 0014) and not scheduled: there is
  no import list entity, client, sync task, settings or UI yet. The Radarr
  and Sonarr compat import list routes are not implemented and keep the
  `501` fallback; instance import does not import list definitions from a
  source instance.

## Decisions (2026-11-15)

- Custom formats: V1. TRaSH guides: V1, built in. Recyclarr: after V1, shipped in M11.
- Merge rule for a movie in two instances: both kept as movie profiles, see
  section C.
- `system/status` reports the pinned Radarr version.
- Bazarr settings import: not in V1.

## Seerr second-server behavior (verified)

Source: `seerr-team/seerr` at `fc53b3d`, `server/api/servarr/base.ts` and
`server/api/servarr/radarr.ts` (checked by librarian). Verified facts:

- Existence check before every add is `GET /movie/lookup?term=tmdb:{id}`.
  Seerr never uses `GET /movie?tmdbId=` or a `GET` by TMDB id for this.
- `POST /movie` sends the full lookup resource plus `profileId` duplicated
  from `qualityProfileId`, `titleSlug` as the TMDB id string, the year, and
  `addOptions.searchForMovie`.
- A movie with `hasFile == true` is never written to.
- A monitored movie without a file is never written to either; Seerr sends a
  separate `MoviesSearch` command instead (`POST /command`).
- An unmonitored movie is re-monitored with `PUT /movie` carrying the whole
  resource (no `/{id}`): `monitored`, `tags` as the union of both sides, and
  `addOptions`. The compat `PUT` accepts the whole resource and applies
  `monitored`, `minimumAvailability`, `tags` (replaced) and
  `qualityProfileId` (attached as a non-primary second profile).
- Removal is `DELETE /movie/{id}?deleteFiles=true&addImportExclusion=false`;
  a `404` is swallowed. Seerr always sends `addImportExclusion=false`, so a
  Seerr removal alone never excludes; with the parameter `true` the compat
  delete records the exclusion (see Known differences).
- Seerr does no validation-error parsing: a duplicate `POST` fails
  generically on its side.
- A "4K server" entry pointing at Unseenarr runs the same flow against that
  server entry. It does NOT re-`POST` an existing movie: the second profile
  arrives only through the `PUT`-unmonitored path above, is added
  non-primary, the primary profile is unchanged, and it stays invisible in
  `MovieResource` (primary only).

Unseenarr's chosen semantics (not Seerr-verified, Radarr-contract precedent;
see the `MovieExistsValidator` fixture in `crates/api/tests/radarr.rs`):
a duplicate `POST /movie` returns `400` with a Radarr validation array.

Live verification (#84): the servarr client files at Seerr v3.5.2 (the
latest release when checked, 2026-11-12) are identical to the `fc53b3d`
source above, so the endpoint table in section D still matches the client
call for call. A live run of v3.5.2 (`ghcr.io/seerr-team/seerr:v3.5.2`)
against Unseenarr built from `8ddc2cf` passed Seerr's connection test and
library scan with no 501 logged; the availability-sync job could not run
in that bootstrap environment (its lookup endpoints answered correctly
when called directly), and the request, search and progress steps need
the operator's own TMDB and indexer credentials, so they are recorded as
not run there (their exact request sequences stay covered by the replay
tests named in the record). Run record and re-run instructions:
[seerr-manual-test.md](seerr-manual-test.md).

The Sonarr TV flow checklist (#98) is in the "Sonarr TV checklist" section of
[seerr-manual-test.md](seerr-manual-test.md). The replayed TV request,
search-on-add and command sequences are in `crates/api/tests/sonarr.rs`.
