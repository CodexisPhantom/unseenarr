# 08 External integration contracts

Status: reviewed (2026-11-16). Verify every endpoint against the provider's current
documentation when its client changes.

All clients use one shared `reqwest` client with a 10 s connect timeout and a
30 s total timeout, a user agent `Unseenarr/<version>`, and typed errors that map
to HTTP 502 in our API. Import source clients keep the 10 s connect timeout and
use `import.request_timeout_seconds` (default 300, docs/10) for the total
timeout of each source request. Every user-entered URL passes the outbound URL
check in [11-security.md](11-security.md). Tests use recorded fixtures served by
a local mock HTTP server (`wiremock`). No test calls the real service.

## Metadata providers

`core` defines a metadata provider trait: search, lookup by id, details,
collection details. TMDB and TVDB implement it. Keys live in settings
(`tmdb.api_key`, `tvdb.api_key`);
`metadata.provider_order` (default `tmdb,tvdb`) sets the lookup order with
fallback to the next provider. The rest of the code depends on the trait only.

## TMDB (M2)

| | |
|---|---|
| Endpoints | `GET /3/search/movie`, `GET /3/search/tv`, `GET /3/movie/{id}?append_to_response=external_ids,release_dates`, `GET /3/tv/{id}?append_to_response=external_ids,alternative_titles`, `GET /3/tv/{id}/season/{season_number}`, `GET /3/find/{external_id}` (`external_source=imdb_id` or `tvdb_id`), `GET /3/collection/{id}` |
| Auth | The Owner's own key (`tmdb.api_key`, stored encrypted, or the `UNSEENARR_SETTING_TMDB_API_KEY` override). A value starting `eyJ` is a v4 read access token and is sent as a Bearer token; any other value is a v3 key and is sent as the `api_key` query parameter |
| Rate limits | About 40 requests per second per IP; back off on 429 with `Retry-After` (3 retries, waits capped at 10 s) |
| Failure | Add fails with 502. A refresh asks the numbering provider only; on a provider error it keeps the stored metadata. Without a key for it the refresh leaves the show unchanged and reports a failure |
| Mock | JSON fixtures per endpoint (`fixtures/tmdb/`) |

`GET /3/configuration` is not called: poster URLs use the fixed image host
`https://image.tmdb.org/t/p/...` in the UI and the compat API, so no
configuration answer is needed.

No shared TMDB key is shipped (decided, #44): the Owner enters their own
key, and lookups answer 409 `tmdb_not_configured` until one is set.

## TVDB

| | |
|---|---|
| Endpoints | `POST /login`, `GET /search?query=&type=series`, `GET /search/remoteid/{imdb_id}`, `GET /series/{id}/extended`, `GET /series/{id}/episodes/default?season=&page=` |
| Auth | The Owner's TVDB API key (`tvdb.api_key`, stored encrypted, or the `UNSEENARR_SETTING_TVDB_API_KEY` override) is sent once to `POST /login` as `{"apikey": ...}`; the token it returns is sent as a Bearer token on every later call. Only the API key is entered and sent: no subscriber PIN |
| Token cache | The client is cached in `AppState`, keyed by the configured key and base URL, so repeated lookups, adds and refreshes reuse the token. Clones of the client share the token. Changing the key in settings builds a fresh client on the next call. A 401 on a call logs in again once and repeats the call; a second 401 is `Unauthorized` |
| Rate limits | Back off on 429 with `Retry-After` (3 retries, waits capped at 10 s, as for TMDB) |
| Failure | In a lookup the next provider in `metadata.provider_order` is tried; the last provider's error is the answer (502). A refresh asks the numbering provider only. Without a key for it the refresh leaves the show unchanged and reports a failure |
| Mock | JSON fixtures (`fixtures/tvdb/`): login, search, series extended, episodes default, remote id |

Season episodes follow `links.next` page by page, at most 21 pages.

## Torznab (M3)

| | |
|---|---|
| Endpoints | `?t=caps`, `?t=movie&imdbid=&tmdbid=&q=`, `?t=tvsearch&tvdbid=&imdbid=&tmdbid=&season=&ep=&q=`, `?t=search&q=`, RSS: `?t=movie` without query |
| Auth | `apikey` query parameter |
| Rate limits | Per indexer; `minimum_delay_seconds` (default 0, at most 86400 with the indexer) spaces requests to that indexer and floors the back-off wait; back off on 429 and 5xx |
| Failure | Skip the indexer for this search, record the error, and back it off (see below); a failing indexer never fails the whole search |
| Mock | XML fixtures: caps, results with `torznab:attr`, error response |

Use only the search modes and parameters that `caps` advertises.

Implementation notes (`torznab.rs`):

- Capability fallback: a mode counts only when `available="yes"`. The API
  caches the parsed caps of each indexer in memory for one hour (issue #702).
  Movie search, TV search, missing search and RSS sync reuse the cached
  answer. The indexer test reads `t=caps` fresh and drops the cached entry.
  Editing the indexer URL, kind or API key drops the entry, and a failed caps
  request is not cached. The cache is not stored across restarts. Movie
  search tries `imdbid`, then `tmdbid`, then `q` with `year` only when the
  mode supports it. A
  `movie-search` mode that cannot serve the query falls back to `search`
  with the title and year in `q`. TV search tries `tvdbid`, then `imdbid`,
  then `tmdbid`, then `q`; `season` and `ep` go only to a mode that
  advertises them. A `tv-search` mode with `q` but neither `season` nor
  `ep` gets the `SxxExx` or `Sxx` token in `q`; without a `tv-search` mode
  the plain `search` mode gets the token. RSS uses `movie` when advertised,
  else `search`. A query no advertised mode can serve fails with
  `Unsupported` and does not back the indexer off.
- Categories: `categories` goes in the comma-separated `cat` parameter
  when non-empty. An empty list sends no `cat`, which searches every
  category. TV search uses `tv_categories` when non-empty and falls back
  to `categories` when it is empty. When a TV search falls back to a title
  query, it queries the show title and up to three unambiguous alternative
  titles, deduplicated by normalized title, and merges the results by GUID.
  For an anime show, a TV search also sends plain `t=search` queries when the
  indexer advertises `q` in its `search` mode. An episode search sends
  `{title} {absolute}` with the absolute number padded to at least two digits.
  A season search for season 1 or later sends `{title}` alone, so a batch
  release without a season token still matches; season 0 and episodes without
  a positive absolute number send no such extra query. Both use the same
  capped title list and merge results by GUID, so one indexer receives at
  most four extra title searches and three alternative-title TV queries per
  search. A failed extra query stops the remaining extra queries for that
  indexer and keeps the results already gathered. These plain title searches
  can match a release of another show with the same title and no year; they
  do not filter by show identity.
  RSS fetches with the deduplicated union
  of `categories` and `tv_categories`, so a feed that serves movies and
  shows requests both category sets. Free-text search sends `t=search` with
  `q` and the query's category ids, or no `cat` when every category is
  searched. Free-text results are cached with their download links on the
  server, at most 100 per indexer answer. A grab with no library match goes
  to the download client under its own `unseenarr-search` category and is
  never read by the importer. Configured ids are sent as given and
  are not filtered against the caps category list.
- Paging (issue #726): the caps `<limits max= default=/>` sets the page size.
  A positive default is clamped to the max; when only one is set, that value
  is used. Search and RSS requests then carry `limit`, and a request for a
  later page also carries `offset`. Caps without a positive limit are not
  paged, and their search and RSS requests carry neither parameter. RSS sync
  reads pages until one is empty, every item on a page was already seen on an
  earlier page, the page contains the last seen GUID, or it has read 10
  pages. Without a last seen GUID it reads one page to set the marker. Page
  requests share the indexer's request pacer, so
  `minimum_delay_seconds` spaces them. Newznab follows the same rules.
- Duplicate GUIDs: when a feed repeats a GUID, the first item wins and
  later copies are dropped.
- Derives indexer flags as Radarr does. A `downloadvolumefactor` of 0 names
  `G_Freeleech` (1), 0.25 names `G_Freeleech75` (256), 0.5 names
  `G_Halfleech` (2) and 0.75 names `G_Freeleech25` (512). An
  `uploadvolumefactor` of 2 names `G_DoubleUpload` (4). A `tag` attribute of
  `internal` names `G_Internal` (32) and `scene` names `G_Scene` (128), case
  aside. A missing or unreadable factor counts as 1 and names no flag.
  Scoring passes these flags to indexer flag conditions (see
  [07-release-scoring.md](07-release-scoring.md)).

Back-off after failures (issue #336), shared with Newznab: a retryable
failure (HTTP 429 or a `<error code="429">` element, a 5xx answer or an
`<error>` code of 500 or more, or no answer at all) increments the
indexer's `consecutive_failures` and sets `backoff_until` (migration
`m0039_indexer_backoff`). The wait is the indexer's `Retry-After` when it
gave one, else 60 s doubling per consecutive failure; either way the
indexer's `minimum_delay_seconds` floors the wait and no wait is longer
than 86400 s. The minimum delay also spaces every request to the indexer:
caps, search, RSS and test calls wait until `minimum_delay_seconds` have
passed since the previous request to that indexer, across concurrent
manual searches, missing-search runs and RSS sync. While `backoff_until`
is in the future, manual movie and TV search, the missing search and RSS
sync skip the indexer without a request; a manual search reports the skip
in that indexer's `indexerErrors` entry (with `backoffUntil` and
`consecutiveFailures` alongside) and an RSS run includes it in its failure
list. A skip is not a new failure and does not extend the wait. A success
resets both fields. Failures that waiting cannot fix (a refused API key,
an unreadable stored key or categories, a proxy that cannot be built, a
request the indexer's caps cannot serve) never count. Editing the
indexer's URL, kind or API key clears the back-off, and the indexer test
endpoint runs even while backed off and records its outcome like a search.

The three search switches from issue #722 select what an indexer is used
for: `enable_rss` for RSS sync, `enable_automatic_search` for missing
search, search on add, the retry after a failed download and compat
search commands, and `enable_interactive_search` for manual movie and TV
release lists. The overall `enabled` switch gates all three. A flow skips
an indexer with its switch off without sending a request, and the skip is
not an error or a back-off.

The per-indexer `enable_cross_seed` switch (issue #746, off by default) makes
the indexer a target for cross-seeding completed downloads. Cross-seed
searches count as automatic queries, and fetching a target release file counts
as a grab, so both stay inside the same query and grab limits and the manual
reserve of automatic ranking. The source indexer is never a target.

Request history (issue #723, docs/04-database.md, docs/05-api.md): every
caps fetch, search request, RSS fetch, client add attempt and indexer test
writes one row to `indexer_history` with the indexer, kind, source, result
count, duration, outcome and time. A grab row is written only when a
download client add is attempted; refusals before that, including a failed
release file fetch, write no row. Fetching the release file is part of the
grab and is not a separate history row.
Indexers make no login request. No key, cookie, passkey or download URL is
stored. Writes pass through a bounded queue to one background writer and
never slow or fail a search or grab.

Query and grab limits (issue #724): each indexer may cap its queries and its
grabs per fixed UTC hour or day. The windows start at the beginning of the
hour or day; `query_limit_period` and `grab_limit_period` are `hour` or `day`
and a limit of 0 means no limit. A query is one Unseenarr operation: a movie,
TV or text search including its caps fetch, extra title queries and pages,
one RSS fetch across all pages, or one indexer test. One reservation covers
every HTTP request that operation makes, so limits count Unseenarr operations
and not tracker requests. A grab is one release sent to a download client,
including fetching its release file; a refusal before any request reaches the
indexer does not use a slot. The current window counts are held in memory
behind one lock, so requests that arrive together cannot pass a limit
together and a held database write lock never slows a search. Both the UTC
hour and day windows are counted in memory. When a limit is set, each change
is written to `indexer_usage` (migration `m0067_indexer_limits`), one row per
indexer and kind holding the configured period, by one background writer, and
startup loads those rows back, so a restart keeps that count. An indexer
without a limit keeps no stored count, so its count starts over on restart.
Graceful shutdown flushes the queued counter writes.

When a query limit is reached, search flows skip that indexer without a
request, RSS sync lists the skip as a failure message, and the indexer test
answers 429 `indexer_query_limit`; the message names the limit, the period
and the UTC instant the window ends. A movie or TV search reports the skip
in the indexer's `indexerErrors` entry with `availableAgain` set to that
instant. A grab limit refuses the grab before anything is sent with 429
`indexer_grab_limit` and the same kind of detail. A reached limit is not an
indexer failure: it adds nothing to `consecutive_failures`, never sets or
extends `backoff_until` and never clears them either. Deleting an indexer
drops its counters. Changing a limit's period drops its stored count, so the
new window starts over at the first request; letting a window pass also starts
over.

Automatic searches also rank and group indexers (`search.rank_automatic_indexers`,
see [07-release-scoring.md](07-release-scoring.md), "Automatic indexer
ranking"). While the setting is on, automatic queries, RSS polls and automatic
grabs keep part of an indexer's limit free for manual searches and grabs: a
limit of 2 or more keeps a fifth rounded down, at least one slot. The skip
message names the reserved share. Manual searches and grabs still use the
whole limit. Prowlarr feed searches and downloads by the calling app use the
whole limit, like manual searches and grabs.

The indexer's `request_timeout_seconds` (1 to 300, default 30) bounds every
request made through its client: caps, search, RSS, test and the release
file download. A request that times out fails as unavailable and follows
the back-off rules above.

The API key travels in the `apikey` query parameter, as the protocol
requires, so no error text may carry the request URL. Indexer error
descriptions, HTTP error body snippets and transport errors have the
configured key replaced with `[redacted]` before they reach an API response
or a log line (the same scrubbing the Newznab client applies), so a hostile
or faulty endpoint that echoes `apikey=...` cannot leak the write-only
secret into caller-visible errors or downloadable log files.

Proxy: a list of named proxies in the `proxies` table (issue #719). Each proxy
has a name, a URL with optional credentials and a switch that lets local
addresses bypass it, on by default. Each indexer picks one proxy, or none. The
chosen proxy applies to every request the indexer makes: caps, search, test,
and download. TMDB, download clients and import sources are never
proxied. With no proxy assigned the indexer connects directly. The migration
moved the former global proxy into the list as `Default` and assigned the
indexers whose use switch was on to it; indexers whose switch was off keep no
proxy.

The legacy environment overrides `UNSEENARR_SETTING_PROXY_URL` and
`UNSEENARR_SETTING_PROXY_BYPASS_LOCAL` still win at startup and update the
`Default` proxy (docs/10-configuration.md). While one of them is set, the
`Default` proxy response lists the affected field in `overridden` (`url` or
`bypassLocal`); changing that field, renaming `Default` or deleting `Default`
is refused with 409 `setting_overridden`.

Details: the URL is `http://`, `https://`, `socks4://`, `socks5://` or
`socks5h://`, with optional `user:password@`, stored encrypted in
`proxies.url` and never returned (the API shows the address without
credentials). `urlMustBeReentered` means the stored URL cannot be decrypted;
`urlInvalid` means it decrypts but is not a valid proxy URL. SOCKS5 always
lets the proxy resolve names, so `socks5://` is
stored and shown as `socks5h://`; SOCKS4 resolves the target name locally.
"Local" for the bypass means a private, loopback or link-local address,
`localhost`, a name without a dot (a container name) and the suffixes `.local`,
`.lan`, `.internal` and `.home.arpa`. The system proxy variables (`HTTP_PROXY`
and others) are ignored for indexer traffic. When an assigned proxy cannot be
used (its row is missing, its URL cannot be read or is invalid, or the proxy
does not answer), the indexer fails; it never falls back to a direct
connection. Through a proxy the target name is resolved by the proxy, so the
check on resolved addresses does not apply to it; the check on the URL itself
still does.

Deleting a proxy that indexers use needs a replacement: another proxy, or
`null` to clear their assignment. The delete request names the replacement in
its JSON body; a delete with no replacement is refused with 409
`proxy_in_use`.

## TRaSH guides (M5)

| | |
|---|---|
| Source | The JSON files in the public TRaSH-Guides GitHub repository (Radarr and Sonarr custom formats, custom format groups, quality profiles, quality sizes) |
| Auth | None |
| Rate limits | One download of the repository archive per sync; default once a day; conditional request so an unchanged guide costs nothing |
| Failure | Keep the stored copy; report the error on the task |
| Mock | A small copy of the guide folder as fixtures |

The guide repository publishes one JSON file per item below
`docs/json/radarr/` and `docs/json/sonarr/`, in the same folder layout.
The Radarr tree stores as media kind `movie` and the Sonarr tree as `show`
(issue #364). The two trees publish separate files, so the same trash id
may exist once per media kind, and uniqueness is per media kind, kind and
trash id:

| Folder | Kind | Fields used |
|---|---|---|
| `cf/` | `custom_format` | `trash_id`, `name`, `trash_scores` (score set name or `default` to an integer score), `includeCustomFormatWhenRenaming`, `specifications` (each with `name`, `implementation`, `negate`, `required` and `fields` as a map of field name to value) |
| `cf-groups/` | `cf_group` | `trash_id`, `name`, `trash_description`, `custom_formats` (`name`, `trash_id`, `required`), `quality_profiles.include` (profile name to profile trash id) |
| `quality-profiles/` | `quality_profile` | `trash_id`, `name`, `trash_description`, `trash_score_set` (optional score set name; absent uses `default` scores), `upgradeAllowed`, `cutoff` (quality or group name), `minFormatScore`, `cutoffFormatScore`, `minUpgradeFormatScore`, `language`, `items` (quality name, `allowed`, optional nested `items` for a group), `formatItems` (format name to custom format trash id), `trash_quality_definition` (optional map of size set type to quality size trash id) |
| `quality-size/` | `quality_size` | `trash_id`, `type`, `qualities` (quality name, `min`, `preferred`, `max` in megabytes per minute). The file has no `name`; the file stem is the stored name |

Groups are browse-only in both trees: applying one would write scores into
profiles, and those scores belong to the profile apply in the same tree.
Applying a group returns a `skip` change with reason `browse_only`.

Sync sends one conditional request to
`https://api.github.com/repos/TRaSH-Guides/Guides/commits/master` with the
stored ETag. `304 Not Modified` skips the archive download and re-applies
kept-in-sync items whose computed guide hash changed; the same re-apply runs
when the latest commit matches the stored commit. A new commit downloads
`https://codeload.github.com/TRaSH-Guides/Guides/zip/{sha}` once. The codeload
archive does not answer `If-None-Match`, so the conditional request is on the
commits endpoint. Every item is stored in `trash_guide_items` with its media
kind, kind, trash id, name, description, raw JSON and the guide commit.

Applying is a plan followed by an execution: the plan lists `create`,
`update` and `skip` changes and is returned unchanged for a dry run. Applying a
custom format creates or updates it; applying a quality profile creates the
custom formats it references when they are missing, sets their scores, and
sets the profile's own quality sizes when the guide profile's
`trash_quality_definition` names a synced quality size set;
applying a quality size overwrites the listed quality definitions. The custom formats a profile apply creates inherit the
profile's keep-in-sync flag. Each referenced format's score is read from the
profile's `trash_score_set` entry in `trash_scores`, then `default`, then 0.
Quality names resolve in the naming of the
item's own tree: a Sonarr item names `Bluray-2160p Remux` where a Radarr
item names `Remux-2160p`, and both resolve to the stored quality id. The
Sonarr compat layer maps that id back to Sonarr's on output. An unknown
name in the item's tree is an invalid guide item, never a guess at the
other tree. An applied
item can be kept in sync: the task re-applies it when the guide changed, and an
item whose local copy no longer equals the snapshot taken at apply time is
reported as `changed_locally` and never overwritten by a sync; only an
explicit apply that chooses to overwrite (below) replaces it.

The browser-facing shapes carry the fields the preview and difference views
need (issue #131):

- `GET /api/v1/trash-guides` returns `{ items, lastSyncAt }`. `lastSyncAt` is
  the last completed sync (scheduled or manual), recorded on every successful
  sync and never on a failed download. Each item carries `mediaKind`
  (`movie` or `show`) and `trashUrl` when its guide JSON has one: the parser
  keeps it only for HTTPS URLs on `trash-guides.info`, and the API re-checks
  it before serving it. An apply item carries `mediaKind` too (default
  `movie`), and an apply change is identified by media kind, kind and trash
  id.
- A profile change in the apply plan lists every score it sets that differs
  (`scoreChanges`: format trash id and name, old score or `null` for a new
  profile/format, new score), so a dry run previews each created format and
  each changed score before anything is written.
- A quality-size change in the apply plan lists every size it sets that
differs (`sizeChanges`: quality id and name, old and new min/preferred/max,
with `null` for an absent limit). Non-size changes carry an empty list.
- An apply item may carry `force`: a `changed_locally` item is replaced
with the guide version instead of skipped. Only an explicit apply sets it;
the scheduled and manual sync re-apply never does, so a sync never
overwrites local edits.
- A `quality_profile` apply item may carry `targetProfileId`: the guide
  profile is written onto that existing local profile, which keeps its name
  and gains the guide's trash id linkage. Without it the profile is created
  (or updated through its existing trash id link). A target on any other kind
  is a validation error; an unknown target is `404`; a target whose media
  kind differs from the guide item's is a validation error; a guide item
  already linked to a different profile reports `target_taken`.
- Items in `changed_locally` or `update_available` state carry `appliedLocal`
  (the snapshot from the last apply), `currentLocal` (the local object now)
  and, for `update_available`, `guideData` (the new guide content). All three
  use the same snapshot shape per kind, so the browser can diff them field by
  field. Other items carry `null` to keep the list payload small.

## Indexer definitions (issue #712)

| | |
|---|---|
| Source | The `Prowlarr/Indexers` Git repository at a pinned commit (`definitions/v12` and `definitions/v11`), a user-supplied custom folder, and definitions imported by migration (#735) |
| Auth | None |
| Rate limits | One conditional commits request and one archive download per update when the commit changed; off by default until the licence answer in ADR 0016 |
| Failure | Keep the stored definitions and the recorded commit; report the error on the task and as 502 `definitions_unavailable` on the manual route |
| Mock | A small archive and folder of definitions in the tests |

Definitions live in the `definitions` table; the app reads them from there at
startup and for searches, so a run without network uses the stored files. The
update sends `Unseenarr/<version>` as its User-Agent.

When the remote source is enabled, the updater sends one conditional request
to the commits endpoint (`If-None-Match` from the stored ETag), then, when the
commit changed, downloads `{archiveUrl}/{commit}` once. The commit id must be
40 hex characters. The archive has the repository layout; a file under
`definitions/v12` is parsed with schema 12 and a file under `definitions/v11`
with schema 11. An id present in both uses the v12 file; v11 covers the ids
with no v12 file. The archive is refused when it is corrupt, holds more than
2,000 entries, unpacks past 64 MiB, has an entry over 1 MiB, or holds a
symlink, a duplicate entry or an entry that leaves the archive directory. A
downloaded archive is capped at 16 MiB and the stored definitions at 32 MiB.
A failed or partial download changes nothing.

The custom folder, when set, is read on every update, at most 8 levels deep
and up to 2,000 definition files. Files under `v12` are parsed with schema 12
and files under `v11` with schema 11; a flat file is tried as v11 and then as
v12. A custom definition with the same id as a downloaded one wins and the
definition list reports `source: "custom"`. When the custom file is removed,
the latest downloaded copy takes over. A rollback of a custom definition
holds until the custom file content changes.

A file that cannot be read or fails to parse is reported in
`definition_errors` with its file and reason, and the stored definition stays
in use. A definition that disappears from a refreshed source keeps its stored
copy and is marked `removed`. A definition named in another definition's
`replaces` is marked `replaced`. Both report the indexers that still use
them. The last working version of each definition is kept for rollback.

## Definition search engine (issue #710)

A saved public Cardigann definition runs through the same `Indexer` trait as
Torznab and Newznab. `caps` comes from the definition's `caps` block, using
the category mapping and search modes from issue #709. Movie, TV, text and
latest-release queries build one request per selected `search.paths` entry:

- `keywordsfilters` clean the keywords before templates run. `search.inputs`
  and path `inputs` are rendered in order; a path that does not inherit top
  level inputs uses only its own. A `$raw` input is rendered with URL
  escaping, split on `&` and added to the same query collection, so Prowlarr's
  second encoding step applies to it too. An empty input is skipped unless
  `allowEmptyInputs` is set. `queryseparator` joins GET query pairs, and a GET
  URL already sent in the same search is skipped.
- Query and POST form values are URL-encoded in the definition's `encoding`;
  names are sent as the definition writes them, as in Prowlarr. Path
  templates keep UTF-8 URL encoding. Characters the encoding cannot represent
  become `?` before the percent encoding. An unknown encoding fails as a `Definition` error.
- Paths are chosen by mapping the query's Newznab categories to tracker
  categories, falling back to the definition's default categories. A path's
  `categories` filter selects or excludes it the way Prowlarr does.
- `method: post` sends an `application/x-www-form-urlencoded` body; every
  other method is GET unless it is neither `get` nor `post`, which is refused.
- `followredirect` is per path. A redirect is followed at most five times,
  each hop must match the allowlist and the outbound URL check, and an HTTPS
  URL never redirects to HTTP. Without `followredirect` a 3xx answer fails.
  An origin match compares scheme, host and port. Custom headers stay on that
  origin, or on an HTTP to HTTPS upgrade of the same host on the default
  ports. Another origin keeps only `User-Agent` and `Content-Type`.
- `headers` are templated with the same request variables. A `User-Agent`
  header replaces `Unseenarr/<version>`, except one containing `Prowlarr`,
  which is refused and replaced by the default. Forbidden headers, a name or
  value over its limit, or more than 16 headers fail before anything is sent.
- `search.error` blocks are checked on every answer. A matching block returns
  the tracker's message as a `Definition` error, never an empty result. On a
  5xx answer the same message is part of the retryable HTTP failure. HTTP 401
  and 403 check the error blocks first and return `Definition(message)` when
  one matches, otherwise `ApiKey`. HTTP 429 returns `RateLimited`.

`requestDelay` is capped at 10 seconds between requests and 60 seconds per
operation, and it is the lower bound of the spacing: the indexer's
`minimum_delay_seconds` wins when it is larger. Both share the per-indexer
pacer used by Torznab. One operation makes at most 20 requests, each URL is at
most 8 KiB, and every response body is capped at 4 MiB.

The engine builds a host allowlist when the indexer is constructed. Entries
match scheme, host and port and hold the chosen base URL, absolute request
URLs in the definition and URLs named by user settings. A literal loopback or
private address in a definition is refused unless it matches the base URL or
a user setting. Requests, redirect hops and release download URLs must match
an entry and pass the outbound URL check; a proxy does not bypass either.
Error text and logs scrub secret settings, secret query parameters from the
request and answer URLs, and values of custom headers whose name is secret.
Other custom header values are not scrubbed. A definition with a login block
is refused until issue #716.

Download pages resolve at grab time, not during search (issue #711). When a
definition has a `download` block, the release's download link is the page URL.
The engine sets `.DownloadUri` from that URL and renders download headers with
those variables. A `before` request runs first, with a path template or a
`pathselector` read from the download page, its own method, inputs and
`queryseparator`. `download.infohash` reads a hash and title from the before
response when `usebeforeresponse` is set, otherwise from the download page, and
builds a magnet link. `download.selectors` are tried in order on the download
page, and the first matching link resolves against the page URL. A missing
selector fails the grab with a message that names the indexer. Every request,
resolved link and redirect passes the host allowlist and outbound URL check.
Definitions whose links already point to the file need no `download` block.

## Saved definition indexers (issue #713)

A Cardigann indexer row carries a `definition_id`, a base URL and a JSON
`settings` object. The setup routes validate the settings against the stored
definition before saving or testing: every key must be an input field, text
and password fields without a default are required, select values must be
one of the definition's options and checkbox values are boolean. A missing
required value answers 422 and names `settings.<name>`. The settings a user
supplies are stored; defaults stay in the definition.

Secret settings are password fields and names that look like secrets
(`password`, `apikey`, `token`, `cookie`, `secret` and similar). Their values
are encrypted at rest with the ADR 0011 key and never appear in a response,
audit row, log line or `Debug` output. A response lists only non-secret
settings. Omitting a secret on update keeps its stored ciphertext. The
engine and the test route decrypt the stored settings before building the
definition indexer.

If a supplied or stored base URL matches one of the definition's
`legacylinks`, creating or updating the indexer moves it to the current
first link in `links`; the engine also resolves a legacy base URL when it
builds the client. A backup is a copy of the database and holds the
encrypted settings, so a restore with the same `UNSEENARR_SECRET` keeps
definition indexers working.

## Prowlarr per-indexer feeds (issue #731)

Each saved indexer is served at `/prowlarr/{id}/api` with caps, search,
tvsearch, movie, music and book, and its release links at
`/prowlarr/{id}/download`. The feed mirrors Prowlarr's per-indexer answer:
caps follow the indexer's modes, limits, retention and categories, and items
carry `torznab:attr` or `newznab:attr` metadata with a signed proxy link in
place of the tracker URL. Music and book requests use the text search mode.
Downloads fetch the file through the indexer's client, proxy and pacer.
Limits, back-off and history apply to feed requests, and history names the
calling app as the source. Feed searches and downloads use the whole limit,
like manual searches and grabs, and do not keep the manual reserve. See
[14-compatibility.md](14-compatibility.md), section E.

## Prowlarr v1 API (issue #732)

A read-only subset of Prowlarr's v1 API is served at `/prowlarr/api/v1` for
companion tools that read the indexer list or search through Prowlarr's own
API instead of a Torznab feed. It serves `GET /system/status`, `GET
/indexer`, `GET /indexer/{id}`, `GET /indexerstatus` and `GET /search`. The
API key is accepted as `X-Api-Key` or `?apikey=`, requires `indexers:read`
for the reads and `search:run` for search, and download links need
`release:grab` like the per-indexer feeds. Secret indexer fields carry
Prowlarr's `********` mask. Search runs the selected enabled indexers in
parallel, applies limits, back-off and history, returns signed proxy links
instead of tracker URLs, and leaves unsupported paths and methods at `404`.
The supported tools, endpoint table, mapped fields and pinned OpenAPI
schema are in [14-compatibility.md](14-compatibility.md), section F.

## Newznab (M9)

| | |
|---|---|
| Endpoints | `?t=caps`, `?t=movie&imdbid=&tmdbid=&q=&extended=1`, `?t=tvsearch&tvdbid=&imdbid=&tmdbid=&season=&ep=&q=&extended=1`, `?t=search&q=&extended=1`, RSS: `?t=movie&extended=1` without query |
| Auth | `apikey` query parameter |
| Rate limits | Per indexer; back off on HTTP 429 and XML error codes 429, 500 and 501 (honoring `Retry-After` when present), through the same per-indexer back-off and `minimum_delay_seconds` spacing as Torznab above |
| Failure | Skip the indexer for this search and back it off on retryable failures; XML codes 100–109 or HTTP 401/403 map to `ApiKey` and do not back the indexer off |
| Mock | XML fixtures from two indexers (NZBgeek and DrunkenSlug): caps, movie results with NZB enclosures and `newznab:attr`, credential and rate-limit errors |

Implementation notes (`newznab.rs`):

- Same capability cache, fallback, category selection, paging and duplicate
  GUID rules as Torznab above. Passes `extended=1` on every search and RSS
  request so indexers include `newznab:attr` metadata. Movie search prefers
  `imdbid` without `tt`, then `tmdbid`, then title search. TV search sends
  `t=tvsearch` with `tvdbid`, `imdbid`, `tmdbid`, `season` and `ep` only
  when the advertised `tv-search` mode supports them, uses the same title
  fallback and alternative-title queries as Torznab when no id or TV mode is
  available, and sends the same anime title searches as Torznab.
- Picks the `application/x-nzb` `<enclosure>` (falling back to an untyped
  enclosure, then `<link>`) and ignores non-NZB attachments such as cover
  images. Items without an NZB address are skipped.
- Parses `newznab:attr` fields (`size`, `category`, `grabs`, `usenetdate`,
  `imdb`, `tmdbid`, `files`, `poster`, `group`, `password`) and computes
  `age_hours` / `age_days` from `usenetdate` (falling back to `pubDate`).
  The `password` attribute is a flag in the recorded feeds (0 and 1, also
  read as yes/no and true/false). It is not the password itself.
  `password_protected` is `true` only when the flag says so. Scoring
  rejects a protected NZB with `password_protected` (see
  [07-release-scoring.md](07-release-scoring.md)), so SABnzbd is never
  sent one and no password parameter is passed on add. A protected NZB
  therefore never reaches the unpack step, where it would fail and take
  the blocklist path.
- Derives indexer flags as Radarr does. A `prematch` or `haspretime`
  attribute of 1 names `G_Scene` (128). A `nuked` attribute of 1 names
  `Nuked` (2048). Scoring passes these flags to indexer flag conditions.
- Indexer rows accept `kind = "newznab"` alongside `"torznab"`, share the same
  write-only encrypted `api_key` and outbound proxy rules, and validate via a
  fresh `t=caps` followed by an RSS fetch with `limit=1`.

### Release file fetch

When a grabbed release has no magnet link, Unseenarr fetches its `.torrent` or
NZB file itself through the indexer client, with the indexer's proxy, pacer
and error scrubbing, instead of sending the address to qBittorrent or
SABnzbd. The address from the feed is fetched as given; no API key is added
to it. The request URL and every redirect pass the outbound URL check in
[11-security.md](11-security.md). A download may follow a redirect to another
host, for example from Prowlarr or Jackett to a tracker or CDN, at most 5
hops. It never downgrades HTTPS to HTTP, keeps the resolved-address guard on
every hop, and does not forward indexer credentials, cookies or a Referer
header to another host. The body is capped at 4 MiB (`MAX_RESPONSE_BYTES`)
before buffering, and a non-2xx answer is read only as an 8 KiB prefix to
classify an indexer error element. A redirect to a `magnet:` link returns
that link, and a torrent grab sends the magnet to qBittorrent. A body that is
not a bencoded torrent (v1, v2 or hybrid) or an `<nzb>` document fails the
grab before any download client is called: an HTML login or error page
answers 502 `release_file_invalid`, and any other invalid body answers 502
`release_file_malformed`. A transport, URL or size failure answers 502
`release_download_failed` and also adds nothing to a client. A failed grab
keeps the cached release usable until it expires. RSS sync keeps its feed
marker for `release_download_failed` and `release_file_invalid` answers, so a
transient login page is retried, but not for a malformed release file.

The info hash read from a `.torrent` is qBittorrent's TorrentID: the SHA-1 of
the bencoded `info` dictionary for a v1 torrent, and the first 20 bytes of its
SHA-256 (40 hex characters) for a v2 or hybrid torrent.

## qBittorrent (M4)

| | |
|---|---|
| Endpoints (WebUI API v2) | `POST /api/v2/auth/login`, `GET /api/v2/app/version`, `POST /api/v2/torrents/add`, `GET /api/v2/torrents/info?category=`, `GET /api/v2/torrents/properties`, `POST /api/v2/torrents/delete`, `GET /api/v2/torrents/categories`, `POST /api/v2/torrents/createCategory`, `POST /api/v2/torrents/recheck`, `POST /api/v2/torrents/start` (`resume` before 5), `GET /api/v2/app/preferences` |
| Auth | API key (qBittorrent 5.2 or later): `Authorization: Bearer qbt_...` on every request, no login. Otherwise a cookie session from username and password (`SID` before 5.2, `QBT_SID_<port>` from 5.2 on, sent back under its own name); log in again on 403. When a client has a key, the key wins |
| Rate limits | None; poll every 5 s while downloads are active, 60 s when idle |
| Failure | See retries in [06-state-machines.md](06-state-machines.md) |
| Mock | JSON fixtures; one integration test may use a real qBittorrent container (not in default CI) |

Torrents are identified by info hash. The category is how Unseenarr finds its
own torrents.

Rules of the client in `core` (`qbittorrent.rs`):

- Every torrent call takes the category of the download client and refuses an
  empty one, because an empty category filter means the torrents that have no
  category. A torrent in another category, or in none, is never listed. A
  delete or a properties call for its hash does nothing: the hashes sent to
  qBittorrent are the ones found in our category, never the caller's text.
- Add sends a magnet link as form field `urls`, or uploads a `.torrent` file
  as multipart field `torrents` with `category`, and sets nothing else. The
  save path is left to qBittorrent, and Unseenarr reads `content_path` from
  the torrent list. The category is created when `torrents/categories` does
  not have it, without a save path. Release grabs fetch a torrent file
  through the indexer and upload it, so the indexer URL and its key never
  reach qBittorrent (see "Release file fetch" above). The info hash is read
  from the `.torrent`: SHA-1 of the bencoded `info` dictionary for a v1
  torrent, and the first 20 bytes of its SHA-256, 40 hex characters, for a
  v2 or hybrid torrent, which is the TorrentID qBittorrent reports as
  `hash`. The parsed hash finds a listed torrent and is stored as
  `client_download_id`. A magnet link gives its info hash at once. A grab
  whose add call gives no hash, such as a magnet without a usable btih,
  polls the category listing until the torrent appears, by info hash when
  the release has one and otherwise by exact name. A torrent that never
  appears gets its entry deleted by its known info hash when it has one, so
  it does not stay in the category untracked. The delete keeps its files.
  The `add` helper still accepts an http(s) torrent URL through the
  forwarded URL check in [11-security.md](11-security.md); release grabs do
  not use that path.
- `add_existing` adds a `.torrent` file on top of files that already exist.
  An empty save path or an info hash that is not 40 hex characters is refused
  before any call. The client lists the category and refuses the add with a
  release error when the hash is already there, because qBittorrent answers
  `Ok.` to a duplicate add. It uploads the file as multipart field `torrents`
  with `savepath`, `category`, `tags`, `contentLayout` (`Original`,
  `Subfolder` or `NoSubfolder`), `autoTMM=false` and the stopped parameter of
  the client's version: `paused=true` on qBittorrent 4 and `stopped=true` on
  qBittorrent 5. The major version comes from `app/version` on every call, so
  an upgrade between calls uses the new parameter names. The client then
  finds the torrent in the category listing and calls `torrents/recheck` with
  that hash unless the state is `checkingUP` or `checkingDL`. It lists the
  category until `checkingUP`, `checkingDL` or a complete torrent appears;
  `checkingResumeData` does not count as the recheck having started. Once a
  check is running it waits until the torrent leaves `checkingUP`,
  `checkingDL` and `checkingResumeData`, for a deadline of 10 minutes. After
  a grace period of 5 seconds a non-checking state is accepted, for a tiny
  torrent that finished before the first listing saw checking. Up to three consecutive
  transient listing errors are retried. A torrent is complete only when
  progress is a finite value of at least 1.0 and the state is `pausedUP` or
  `stoppedUP`. Every other state, including `error`, `missingFiles`,
  `moving` and `allocating`, is never started; a settled state returns
  incomplete with its progress and `moving` or `allocating` is polled until
  it settles or the deadline passes. A complete torrent is started only when
  the caller asks for it, with `torrents/resume` on qBittorrent 4 and
  `torrents/start` on qBittorrent 5; otherwise it stays stopped. No call in
  this flow starts a torrent that is not complete, so it never downloads
  data. The recheck and start calls use the hash from the category listing,
  never the caller's text.
- A release with both a magnet link and a torrent address uses the magnet
  link by default. An indexer with `prefer_magnet` on also uses its magnet
  link when a torrent address is present, and an indexer with it off fetches
  the torrent file instead.
- After adding a torrent, a grab sends the indexer's `seed_ratio` and
  `seed_time_minutes` (or `season_pack_seed_time_minutes` for a season pack
  when set) to qBittorrent with `torrents/setShareLimits`. An unset goal is
  sent as -2, which keeps the client's global limit, and an indexer with no
  goal sends no share limit call.
- A torrent grab also stores the seeding obligation on the download row. The
  minimums come from `minimumratio` and `minimumseedtime` in the Torznab
  feed, else from the literal `text` or `case` `*` field of a definition
  linked to the indexer. The indexer's `seed_ratio`, `seed_time_minutes` (or
  `season_pack_seed_time_minutes` for a season pack) and `seed_rule` override
  them. `seed_rule` is `both` (default) or `either`. With `both`, a ratio and
  a time minimum are both required; with `either`, one is enough. A seed time
  minimum uses the client-reported `seeding_time` and counts only while the
  client reports the torrent complete and seeding or stopped after seeding.
- A torrent in `moving`, `checkingUP`, `checkingDL` or `checkingResumeData` is
  an active download. The poller keeps it in `Downloading`, not completed and
  not lost, and does not count its time toward the stall limit.
- The session cookie is kept between calls and sent back under the name
  qBittorrent gave it: `SID` before 5.2, `QBT_SID_<port>` from 5.2 on. A login
  with no cookie works when qBittorrent bypasses authentication for the
  address. A 403 on a call logs in again once and repeats the call; a second
  403 is `Credentials`. An API key never logs in.
- Seeding finished, for the per-client `remove_completed` option, means:
  progress is complete, the torrent state is `pausedUP` or `stoppedUP`, and
  a limit set in qBittorrent is reached. The ratio limit wins first, then the
  seeding time limit. A per-torrent limit of -2 means the global max ratio or
  max seeding time from app preferences. A limit of -1, or no limit, never
  finishes. qBittorrent reports `seeding_time` in seconds and the per-torrent
  and global seeding time limits in minutes; Unseenarr converts the limits to
  seconds before comparing them. The download poller checks every imported
  torrent of a client
  with the option on, on each poll, and deletes a finished torrent only
  after listing it again in the same call, so a torrent that resumed seeding
  since the first listing is left alone. A torrent with an open seeding
  obligation on any row for it, including a non-null obligation that cannot
  be decoded, is never deleted, even when the client reports seeding finished.
  With the option off no delete call is sent for an imported torrent.

## SABnzbd (M9)

| | |
|---|---|
| Endpoints (`/api?output=json&apikey=`) | `mode=queue`, `mode=history`, `mode=addurl`, `mode=addfile`, `mode=version` |
| Auth | API key in the `apikey` query parameter on every call |
| Rate limits | None; poll while downloads are active, 60 s when idle |
| Failure | An HTTP 401 names the key; anything else is unavailable |
| Mock | JSON fixtures per endpoint |

- Add uploads an NZB file with `mode=addfile` as a POST multipart form: the
  file data is the part `name`, `cat` and optional `nzbname` go in the
  query, and the first of `nzo_ids` is returned. Release grabs fetch the NZB
  themselves through the indexer client and validate it as an `<nzb>`
  document, so the indexer URL and its key never reach SABnzbd (see "Release
  file fetch" above). An HTML or other non-NZB answer fails the grab before
  SABnzbd is called. The `mode=addurl` helper remains available: Unseenarr
  checks its http(s) URL with the forwarded URL check in
  [11-security.md](11-security.md), because SABnzbd fetches the file itself
  and a hostile indexer could point it at an internal address. SABnzbd
  follows redirects itself after that check, so a redirect to a blocked
  address cannot be stopped here (see [11-security.md](11-security.md)); a
  release grab does not use `addurl`. An empty category is refused at save
  time, at test time and on every call. No password is sent: password
  protected NZBs are rejected at scoring and never grabbed (see the Newznab
  notes above).
- A queue slot in a post-processing status (`Verifying`, `QuickCheck`,
  `Repairing`, `Extracting`, `Unpacking`, `Moving`, `Running`,
  `Postprocessing`) is an active download. The poller keeps the download in
  `Downloading` and does not count its time toward the stall limit.
  `Fetching` and `Grabbing` are active download phases and do count. A
  history slot counts the same way when the job is no longer in the queue:
  `Completed` completes the download, `Failed` fails it with
  `fail_message`, and any other status stays in progress.
- Queue and history take `cat` and keep only the slots of that category.
- Delete finds our ids first and deletes queue ids with
  `mode=queue&name=delete&value=&del_files=`, history ids with
  `mode=history&name=delete&value=&archive=0&del_files=` (`archive=0` fully
  removes the slot; the default archives). `del_files=1` when files go too.
- A wrong key is HTTP 401.

## Cross-seeding

Completed torrents added by Unseenarr are matched on the other enabled
indexers with `enable_cross_seed` on, using their search results when a
download completes, RSS results for older downloads, and the slow scheduled
scan `cross_seed.scan` (every six hours, up to five source torrents per run;
the interval is `tasks.cross_seed_scan_interval_hours`). The global
`cross_seed.enabled` switch gates all of them; turning it off leaves existing
torrents and rows unchanged. `cross_seed.categories`, when set, replaces the
target indexer's categories in cross-seed searches. The web UI shows the
settings, the match list with each reason, and a scan action for one source or
every source.

The download poll and RSS sync only queue the work for one background worker
and return at once. The worker stops with shutdown. The completion search
covers only source downloads whose `completed_at` is at or after the target
indexer's `cross_seed_enabled_at`, so turning the switch on does not search
the whole history at once.

The target release file is fetched through the target indexer's client, proxy,
pacer and history, then compared with the source files by
`core::torrent_match`. A torrent already present in any category of the client
is rejected as already in the client. A release whose reported size is more
than two percent from the source size is skipped before the fetch; rounding is
tolerated because the file match and the recheck still decide.

Only an `exact` or `renamed` match continues. The torrent is uploaded stopped
with `add_existing_stopped` on top of the existing files with `contentLayout`
`NoSubfolder` and the configured `cross_seed.tag` (default `cross-seed`). An
`exact` match uses the source
content folder (the parent folder for a single-file torrent); a `renamed`
match is hardlinked into `.cross-seed/<info hash>` and that folder is the save
path. For a folder source the link folder sits beside the source folder; for
a single-file source it sits in the holder folder of the source file. Remote
paths from the client keep the client's separator style through
`import_sources::remote_parent` and `remote_join`.

The client lock covers only the stopped upload and the listing. qBittorrent
then rechecks the torrent without that lock, through `settle_existing`, and
only a complete torrent in `pausedUP` or `stoppedUP` is started; a torrent
under 100% stays stopped. When the client is already checking the files
(`checkingUP` or `checkingDL`), that check is waited for without sending
another recheck. A restart or temporary
client failure between the stopped add and the recheck leaves the row `adding`
and is settled by a later run; an unavailable client or recheck timeout keeps
it `adding`, a missing torrent deletes the row so a later scan or RSS run can
try again, and a final refusal marks it `failed`.

The checked release is stored before the add in `cross_seeds` with the target
indexer, GUID, match kind and seeding obligation. The obligation uses the same
feed, definition and indexer rules as a normal grab, and the target indexer's
share limits are sent with `torrents/setShareLimits`. A failed release fetch
does not store the checked row, so a later run can retry; a fetched release
that is rejected or added is never fetched again. An upload answer `Fails.`
is a final rejection; a rejected answer to the recheck or start call is not.
A missing torrent after the add deletes the row so a later run can check the
release again. The renamed link folder is removed when the add fails for
good, when the client cannot be used, or when recovery deletes a missing
torrent, but not while the client still lists the torrent or its state is
unknown. Cleanup checks all categories of the client first, refuses paths
outside `.cross-seed/<40-char hash>`, removes only regular files that this
code hardlinked, never follows symbolic links, never touches the source files
and removes only empty folders. A torrent found in another category is marked
`failed` and keeps its row and links; a failed listing also keeps the links. A renamed target outside the client's mapped `remote_path` is
rejected; `remote_parent` returns `None` for a UNC share root. RSS skips a
backed-off target indexer and queues feeds only when an indexer has
cross-seeding on, up to a small newest-first maximum. A successful torrent
download clears the indexer back-off. The completion search excludes the
source indexer and records it as searched only after at least one query ran.
Recovery settles `adding` rows even when the target indexer is disabled or has
its cross-seed switch off, and still applies that indexer's share limits.

Deleting torrents with their files goes through
`QbClient::delete_keeping_shared_files`. It lists all torrents of the client,
including other categories, and a torrent whose files overlap another torrent
that stays in the client has only its entry deleted. A failed full listing
deletes no files, and the delete calls still act only on torrents of
Unseenarr's category.

## Subtitle providers

`core` defines a subtitle provider trait; OpenSubtitles is the only
implementation and other providers are out of scope. The rest of the code
depends on the trait only.

```rust
trait SubtitleProvider: Send + Sync {
    /// Candidates for one movie, best provider order first. No quota used.
    async fn search(&self, query: &SubtitleQuery) -> Result<Vec<SubtitleCandidate>, SubtitleError>;
    /// The subtitle file of one candidate. Uses one unit of quota.
    async fn download(&self, id: &str) -> Result<DownloadedSubtitle, SubtitleError>;
}
```

- `SubtitleQuery`: TMDB id, IMDb id, title, year, the languages and kinds
  wanted, the 64-bit OpenSubtitles hash of the video file, and the file name.
- `SubtitleCandidate`: the provider's id, language, kind, release name,
  whether the hash matched, whether the uploader is trusted, download count,
  rating, and whether it is machine or AI translated.
- `DownloadedSubtitle`: the bytes, the file extension, and the quota left
  and when it resets, when the provider says so.
- `SubtitleError`: `NotFound`, `Unauthorized` (bad API key or login),
  `QuotaExhausted { resets_at }`, `RateLimited` (still limited after the
  retries) and `Unavailable(String)`. They map to HTTP 502, except
  `QuotaExhausted`, which maps to 429 with the reset time.

Scoring of candidates (below) is in `core`, not in the provider, so that a
second provider needs no new scoring code.

## OpenSubtitles (M10)

| | |
|---|---|
| Endpoints (REST API v1, `https://api.opensubtitles.com/api/v1`) | `POST /login`, `GET /subtitles`, `POST /download` |
| Auth | A consumer API key in the `Api-Key` header on every request, and the bearer token that `/login` returns for downloads. The user enters their own API key, username and password in settings (stored encrypted). Unseenarr ships no shared key. |
| Search | By `tmdb_id`, `languages`, `moviehash`, `hearing_impaired` and `foreign_parts_only`. A search uses no download quota. |
| Download quota | Each `POST /download` uses one unit. The answer carries the units left and the reset time; Unseenarr keeps them and never hard-codes a number, because the quota depends on the account level and the provider changes it. At zero, downloads stop until the reset time and the next scheduled run tries again. A 429 on a download is treated the same way. |
| Rate limits | Search and download calls go through one limiter, a minimum delay between calls (default 1 s). On 429, honor `Retry-After`, else back off. |
| Failure | A failed search leaves the subtitle wanted and records the error on the task. A bad API key or login disables the provider and shows an error in settings until it is changed. |
| Mock | JSON fixtures: search results, a login answer, a download answer, a quota-exhausted answer |

Implementation notes (`opensubtitles.rs`, trait in `subtitle_provider.rs`):

- A search sends `tmdb_id`, else `imdb_id`, else `query` and `year`, plus
  `moviehash`, `languages` and `type=movie`. The kinds wanted become
  `hearing_impaired` and `foreign_parts_only` (`only` or `exclude`; the
  default `include` is not sent). Parameters are sorted by name, as the
  provider asks for its cache. Only the first page (50 results) is read. A
  query with no id, title or hash makes no call.
- A candidate's id is the `file_id` of its first file, which is what
  `POST /download` takes. A result with no file or no language is dropped.
  The kind is `forced` when `foreign_parts_only`, else `hi` when
  `hearing_impaired`, else `normal`.
- Search needs only the `Api-Key`. The login runs on the first download;
  the token is kept, and one HTTP 401 on a download makes the client log in
  again once. A missing username or password is `Unauthorized` without a call.
- The quota is kept from the `remaining` and `reset_time_utc` fields of each
  download answer. `quota()` returns it so the caller can store it
  (`subtitles.opensubtitles.quota`) and give it back with `with_quota()`.
  With none left, `download` returns `QuotaExhausted` without a request until
  the reset time. HTTP 406 is the provider's "download count exceeded". A 429
  on a download that the retries (three, honoring `Retry-After`) did not
  clear is treated the same way. When an answer gives no reset time, the
  client assumes one hour.
- The answer to `POST /download` holds a `link` to the file. The client
  fetches it through the outbound check, without the key or the token.
- The `base_url` that `/login` returns (for VIP accounts) is ignored; the
  configured base URL is used.
- The fixtures in `fixtures/opensubtitles/` are written by hand from the
  public API documentation as known when this was written. The documentation
  site could not be read and no real account was used. Check the field names
  against a real answer before the first release.

### Which subtitle is chosen

A candidate is rejected when its kind is not the one the profile item asks
for, or when it is machine or AI translated (setting
`subtitles.exclude_machine_translated`, default on). The others get a score
out of 100:

| Match | Points |
|---|---|
| Same TMDB id (always true for a search by id) | 40 |
| Hash of the video file matches | 30 |
| Release group in the file name equals the candidate's | 12 |
| Source (`Bluray`, `WEBDL` and so on) equals | 8 |
| Resolution equals | 5 |
| Uploader is trusted by the provider | 5 |

The best candidate at or above `subtitles.minimum_score` (default 60) is
downloaded. A tie goes to the higher download count. Below the minimum the
subtitle stays wanted and the manual search in the UI lists every
candidate with its score. A hash match plus the TMDB id is enough (70); the
id plus the release group and the source is enough (60); the id alone is not.

### Manual search, download and delete

One movie file or episode file at a time, all under `subtitles:manage` (and the caller's
library scope, as for the scan). The episode routes mirror the movie ones:
`GET /shows/{id}/subtitles`, `PUT /shows/{id}/language-profile`,
`POST /shows/{id}/subtitles/scan`,
`GET /shows/{id}/files/{fid}/subtitles/search`,
`POST /shows/{id}/files/{fid}/subtitles/download` and
`DELETE /shows/{id}/subtitles/{sid}`. An episode search also sends the
season and episode number of the first episode the file covers, so the
provider answers for that episode and not for another one of the show:

| Route | Does |
|---|---|
| `GET /movies/{id}/files/{fid}/subtitles/search?language=&kind=` | Every candidate the provider offers for the file, with its score, best first (ties by download count). `language` and `kind` are optional filters and are validated. No download quota is used. |
| `POST /movies/{id}/files/{fid}/subtitles/download` | Downloads the candidate named by `providerId`, `language` and `kind`, writes it next to the video and records the row with the score from the search. |
| `DELETE /movies/{id}/subtitles/{sid}` | Removes the subtitle file and its row (see [09-filesystem.md](09-filesystem.md)). |

A manual search lists every candidate, also below `subtitles.minimum_score`
and machine or AI translated ones: the score is shown so the user can judge.
Downloading is the explicit choice, so it does not apply the minimum score or
the machine-translation exclusion. The candidate is looked up again with the
given language and kind; one that is not a candidate for them is a 422 on
`providerId`. When the file already has a subtitle for that language and kind
the answer is 409 `subtitle_exists`, before any quota is spent, and a file on
disk is never overwritten. A missing provider configuration is 409
`subtitle_provider_not_configured`. Provider failures are 502 with a
`subtitle_provider_*` code; an exhausted download quota is 429
`subtitle_quota_exhausted` with the reset time in the detail, and the quota is
stored so later downloads stop until it resets, as for the automatic fetch.

Deleting a subtitle does not change what the language profile wants: while
the item is still wanted, the scheduled fetch may download a subtitle for it
again. The same deletion rule applies to an episode subtitle: the file is
discarded like a deleted episode file (recycle bin when one is set, erased
when it is not) and the row goes last. This settles the deletion behaviour
for episode subtitles in the same way as for movies.

### Download flow

1. For a wanted item, search with the movie's ids and the hash of the file.
2. Score the candidates and take the best one at or above the minimum.
3. `POST /download`, write the file next to the video with the name in
   [09-filesystem.md](09-filesystem.md), through a temporary file and a
   rename, and add the `subtitles` row.
4. Run after an import, and on the schedule
   `tasks.subtitle_search_interval_hours` (default 24) for items still wanted.
   A movie is searched at most once per run per item. Episode files follow
   the same flow after a show import and on the schedule, searched with
   the show's ids and the episode's season and episode number.

## Trakt (import lists, post-V1 design)

Designed in the import list design (#462, ADR 0014). Not built yet; verify
the endpoints against Trakt's current API documentation when the Trakt
client issue is implemented, as with every client here.

| | |
|---|---|
| Endpoints | List items by list id (and by user and list slug for a user's public lists), paged; the list's own metadata for the test call |
| Auth | The Owner's Trakt client id (`trakt.client_id`, stored encrypted, or the `UNSEENARR_SETTING_TRAKT_CLIENT_ID` override) in the `trakt-api-key` header, with `trakt-api-version: 2`. No shared client id is shipped. No OAuth user token: public lists only |
| Rate limits | Back off on 429 with `Retry-After` (3 retries, waits capped at 10 s, as for TMDB) |
| Failure | A missing client id fails before any fetch (409 `trakt_not_configured` natively). Any page failing fails the whole sync before anything is added (docs/06-state-machines.md). A refused client id is reported on the list and the task, never retried silently |
| Mock | JSON fixtures (`fixtures/trakt/`): a paged list answer with movie, show and skipped season/episode items, an empty list, a rate-limit answer |

Rules:

- The host is fixed (`https://api.trakt.tv`). The user enters a Trakt list
  id or a trakt.tv list URL (`/lists/{id}` or `/users/{user}/lists/{slug}`);
  the client normalises it to the id or `user/slug` and never fetches the
  entered URL. The shared outbound client's URL check applies to the API
  requests, and the indexer proxy never applies (Trakt is not indexer
  traffic).
- An item carries its type (`movie`, `show`, `season`, `episode`) and,
  for movies and shows, the external ids Trakt knows (TMDB, IMDb, TVDB
  and Trakt's own). The type decides the library; the ids feed the
  resolution order of ADR 0014. Trakt ids are snapshot identity only,
  never a metadata lookup.
- A user's public list is read by its user and slug (`user/slug` is the
  stored reference). A Trakt account's watchlist needs that user's OAuth
  token and is out of scope, as are private lists.

### IMDb and Letterboxd lists

Not read. Neither service offers an official API a self-hosted app may use
to read other people's lists (IMDb's developer offer is commercial
datasets; Letterboxd's API is issued to partners), so there is no client,
no stored service credential and no scraping. The bars a later service
must meet are in ADR 0014; a user-exported file from either service is the
only path that meets them today, as a future one-off import, not a sync.

## Radarr as import source (M6)

| | |
|---|---|
| Endpoints (v3, read-only) | `GET /api/v3/system/status`, `/movie`, `/collection`, `/rootfolder`, `/qualityprofile`, `/qualitydefinition`, `/customformat`, `/tag`, `/indexer`, `/downloadclient` |
| Auth | `X-Api-Key` header |
| Rate limits | None |
| Timeout and size | Each request uses `import.request_timeout_seconds` (default 300). `GET /movie` is parsed as a JSON array stream, one movie at a time, and is never collected into one `Vec` |
| Failure | The run stops with `502 import_source_failed`, or `409 import_source_api_key_unreadable` when the stored key cannot be read and must be entered again. Writes already made stay and their `import_map` rows are kept. `lastImportAt` changes only after a completed run. A re-run is safe |
| Mock | Recorded responses from a real Radarr, shared with the contract tests |

The client exposes one `GET` method for each of the ten listed endpoints and no
write method. Each method has a fixture test.

Radarr masks secret fields in `/indexer` and `/downloadclient` responses.
Imported indexers arrive disabled with an empty API key. Imported download
clients are qBittorrent only and arrive disabled without a password or API key.
The API reports `hasApiKey: false` on each imported indexer and `hasPassword:
false` on each imported client, and the report notes that the user must enter
the secret and enable the entry before use. An import never tests the masked
credential. Imported indexers keep the source's `enableRss`,
`enableAutomaticSearch` and `enableInteractiveSearch` values.

## Sonarr (M8)

| | |
|---|---|
| Endpoints (v3, read-only) | `GET /api/v3/system/status`, `/series`, `/episode` (`includeEpisodeFile=true`), `/rootfolder`, `/qualityprofile`, `/tag`, `/indexer`, `/downloadclient` |
| Auth | `X-Api-Key` header |
| Rate limits | None |
| Timeout and size | Each request uses `import.request_timeout_seconds` (default 300). `GET /series` is parsed as a JSON array stream, one series at a time, and is never collected into one `Vec` |
| Failure | The run stops with `502 import_source_failed`, or `409 import_source_api_key_unreadable` when the stored key cannot be read and must be entered again. Writes already made stay and their `import_map` rows are kept. `lastImportAt` changes only after a completed run. A re-run is safe |
| Mock | Fixtures in `fixtures/sonarr/`, shaped from the pinned Sonarr OpenAPI document until `scripts/record_sonarr.py` records a real instance |

Read-only against Sonarr. Imports root folders, show quality profiles, tags,
series with episodes and episode files, indexers and download clients. Custom
formats and quality definitions are not imported. Imported indexers keep the
source's `enableRss`, `enableAutomaticSearch` and `enableInteractiveSearch`
values. The page is `/import/sonarr`; the mapping is in
[14-compatibility.md](14-compatibility.md), section C.

## Prowlarr as import source (M11)

| | |
|---|---|
| Endpoints (v1, read-only) | `GET /api/v1/indexer`, `GET /api/v1/system/status` |
| Auth | `X-Api-Key` header |
| Rate limits | None |
| Failure | The run stops with `502 import_source_failed` and is safe to re-run |
| Mock | Fixture `fixtures/prowlarr/indexer.json`, shaped after the v1 answer |

Every Prowlarr indexer becomes one indexer here: a torrent indexer
becomes Torznab, a usenet indexer becomes Newznab. Both point at
Prowlarr's per-indexer feed, `<prowlarr>/<indexerId>/api`, and carry the
import source's Prowlarr API key as their key. Imported indexers arrive
enabled and keep the source's `enableRss`, `enableAutomaticSearch` and
`enableInteractiveSearch` values.

The original definition is not rebuilt: Prowlarr masks each indexer's own
key, and a Cardigann definition signs in with a user name and password
that Unseenarr does not model. The feed also keeps Prowlarr's category
mapping. Prowlarr tags are not imported; they are Prowlarr ids and need
endpoints outside this issue.

The page is `/import/prowlarr`: saved sources with preview and run, the
↑/↓ order, Edit for every setting the source kind accepts and the report.
`POST /import-sources/test` accepts a `kind` of `prowlarr` for these
sources.

## Companion app indexer sync (issues #733, #734)

| App | Indexer endpoints |
|---|---|
| Radarr, Sonarr, Whisparr | `GET/POST /api/v3/indexer`, `PUT/DELETE /api/v3/indexer/{id}` |
| Lidarr, Readarr | `GET/POST /api/v1/indexer`, `PUT/DELETE /api/v1/indexer/{id}` |
| Mylar3 | `GET /api?cmd=listProviders`, `addProvider`, `changeProvider`, `delProvider` |
| LazyLibrarian | `GET /api?cmd=listNabProviders`, `addProvider`, `changeProvider`, `delProvider` |

The arr apps use the app's `X-Api-Key` header. Mylar3 and LazyLibrarian pass
the app key as `apikey` and provider fields as query parameters on `GET
/api`. The sync writes only those endpoints and commands and sends
`Unseenarr/<version>` as the User-Agent. It adds arr feeds at
`<base>/prowlarr/{id}/` with `apiPath` `/api`, and Mylar3 or LazyLibrarian
providers with host `<base>/prowlarr/{id}/api`, using the per-app feed API
key. It updates only the fields it manages; all other fields stay as the app
stored them. Sonarr gets TV categories in `categories` and 5070 in
`animeCategories`, never movie categories. `minimumSeeders` is sent only on
Torznab feeds of arr apps, not on Newznab. Arr apps mask `apiKey` as `********`
on GET; the sync treats that as equal to the stored key. A 400 validation
error on an arr write is retried once with `forceSave=true`, except a name
validation error. Tests use the indexer list fixtures in
`fixtures/indexer_sync/`, shaped from recorded answers, and fake apps that
mirror how the real apps answer, never a real app.
[14-compatibility.md](14-compatibility.md) section F describes the
ownership, takeover preview and idempotence rules.

## Notifications (M11)

Target kinds are decided (#109): exactly the four below, with Discord as
the one chat provider in V1. There is no other chat provider catalog.
The target URL often carries a secret token, so it is stored encrypted
and write-only (ADR 0011, [11-security.md](11-security.md)); no response,
log line or audit row shows it.

| Kind | Payload | Selectable events |
|---|---|---|
| `webhook` | The Unseenarr payload (`event` plus the movie or show, release or request fields, and message) | `grabbed`, `imported`, `failed`, `request_created`, `request_approved`, `request_denied`, `request_fulfilled`, `seeding_stopped`, `seeding_disappeared` |
| `discord` | One line of text (`Failed <title>: <message>` and so on) | `grabbed`, `imported`, `failed`, `request_created`, `request_approved`, `request_denied`, `request_fulfilled`, `seeding_stopped`, `seeding_disappeared` |
| `radarr_webhook` | The Radarr `Grab`, `Download` and `Test` shapes ([14-compatibility.md](14-compatibility.md)) | `grabbed`, `imported` |
| `sonarr_webhook` | The Sonarr `Grab`, `Download` and `Test` shapes ([14-compatibility.md](14-compatibility.md)) | `grabbed`, `imported` |

Selecting `failed` or a request event for an arr kind is a 422 at create and
update time: those payload shapes have no such form, so the delivery could only
have been dropped silently. A target row stored before that check still skips
them at queue time and refuses an update that keeps them until the events are
fixed.

Delivery is queued in `notification_deliveries` (see
[04-database.md](04-database.md)): the `notifications.deliver` task sends
due rows every `tasks.notifications_delivery_interval_seconds` seconds
(default 15, at most 50 per run), a failed send waits
`notifications.retry_seconds` (default 60) multiplied by the number of
attempts made, and a delivery is dropped after `notifications.max_attempts`
(default 3) failed sends ([10-configuration.md](10-configuration.md) lists
the keys).
Every arr payload carries `applicationUrl`, the origin and sub-path of
`UNSEENARR_BASE_URL`, empty when no base URL is configured, so a
companion tool can link back to this instance.

## Decisions (2026-11-15)

- Optional proxy for indexer traffic: yes, in V1.
- Bazarr settings import: not in V1. Decided in the subtitles design: it is
  not practical enough to build. A Bazarr language profile has a few items
  that a user recreates in a minute, its provider logins are secrets that
  cannot be read back, and the part that matters, the subtitle files, is
  already adopted from disk because Bazarr and Unseenarr both name them
  `<video>.<language>[.hi|.forced].srt`. Bazarr's own API was not checked.
- Subtitle providers: OpenSubtitles only in V1, behind a trait.
