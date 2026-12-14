# 0014 Import lists

Status: accepted (2026-12-14). Design issue #462. Post-V1 and not scheduled:
no milestone. Implementation follows in separate issues (tables and
permissions; Trakt client and sync; API; settings page), to be filed when
scheduled. Until then no import list entity, client, sync task, settings or
UI exist (docs/01-product.md).

## Context

A user moving from Radarr or Sonarr adds the movies and shows on lists such
as Trakt, IMDb and Letterboxd by hand, one by one. Radarr and Sonarr import
lists keep a library in step with such a list. In Unseenarr #353 recorded
the deferral and #462 asked for the design before any list code: which
services come first and how each is read, what a sync does with items that
left the remote list, which quality profile, root folder, tags and
monitored state a list assigns, how a mixed list splits between the movie
and show libraries, and how an item resolves when the list gives no id the
TMDB, TVDB or IMDb lookup can use.

Two existing mechanisms shape the answers. A monitored collection adds its
missing movies with stored defaults and never touches movies that left the
collection (docs/05-api.md, "Collections"). Deleting a movie or show with
the exclusion option records its provider ids in `import_exclusions`, and
every add path refuses or skips it afterwards (docs/04-database.md).

## Decision

### Services first, and how each is read

- **Trakt first, and the only service of the first implementation.** Trakt
  public lists are read through the official Trakt API at the fixed host
  `https://api.trakt.tv`, with the `trakt-api-version: 2` and
  `trakt-api-key` headers. The client id is the Owner's own, in the
  `trakt.client_id` setting (secret, `settings:manage`, environment
  override like every other setting); no shared client id is shipped, as
  with TMDB (#44). A list is named by its Trakt list id or its trakt.tv URL
  (`/lists/{id}` or `/users/{user}/lists/{slug}`); the server normalises it
  to the id or `user/slug` and never fetches the entered URL, so the list
  address is not an SSRF surface. The API host is fixed
  (`https://api.trakt.tv`) and requests go through the shared outbound
  client's URL check. Pagination is followed to the end; a 429 backs off
  with `Retry-After` (3 retries, waits capped at 10 s, as for TMDB). Only
  public lists: a Trakt account's own watchlist and private lists need an
  OAuth user token, and storing one is out of scope.
- **IMDb and Letterboxd are not read against any sync.** Neither offers an
  official API that a self-hosted household app may use to read other
  people's lists: IMDb sells datasets commercially (docs/08-integrations.md)
  and the Letterboxd API is issued to partners. So Unseenarr stores no
  IMDb or Letterboxd username, password or cookie and scrapes no list
  page. A later service is admitted only when all three hold: an official
  or otherwise supported read path a self-hosted app can use without the
  service password or a partner credential; items that name their media
  kind and carry TMDB, TVDB or IMDb ids, or enough title and year for the
  strict resolution below; and public lists readable without the list
  owner's account token. A file the user exported themselves from IMDb or
  Letterboxd would meet the first bar; if it is ever built it is a one-off
  import, not a recurring sync, and is a separate future issue. Until
  then, those lists stay manual, as today.

### What a sync does with items that left the list

- **Nothing. A sync is add-only.** An item that is no longer on the remote
  list keeps its monitored state, tags, profiles and files exactly as they
  are. A sync never unmonitors, removes or deletes files, and never
  modifies an item that is already in the library (no retagging, no profile
  attach, no monitored change). The list is one of several ways an item
  can arrive, and the library is the user's, not the list's.
- The previous successful sync's items are kept as a snapshot
  (`import_list_items`, docs/04-database.md). A sync report names the items
  that left since the previous snapshot, for visibility only. An item in
  two lists stands in both snapshots; leaving one list changes nothing.
- Only a complete, successful fetch replaces the snapshot and clears
  `last_error`. A failed fetch (or a failed provider call while resolving)
  adds nothing, keeps the old snapshot and `last_sync_at`, records
  `last_error`, and fails the run. The next scheduled run retries.
- The import exclusion list is honoured like every add path: an excluded
  item is skipped and reported. Deleting a list-added movie without the
  exclusion lets the next sync add it again while it is still on the remote
  list; that is the accepted meaning of add-only sync, and the exclusion
  is the mechanism that keeps it out.

### Defaults a list assigns

- A list stores one default pair per media kind: a root folder and a
  quality profile for movies, and one for shows. Each pair is fully set or
  empty, the pair's profile and folder must be of the item's kind, and
  every list needs at least one full pair (enabled or not; `enabled` only
  gates the scheduled run). An item whose kind has no pair is skipped and
  reported (`no_defaults`); a pair is never guessed, because the root
  folder also fixes the item's library.
- Shared defaults: the list's tags (existing tag ids, applied at add time
  to either kind), `monitored` (default true), `minimum_availability` for
  movies (`announced`, `inCinemas` or `released`; default `released`), and
  for shows both the add form's monitoring option (`all`, `future`,
  `missing` or `none`; default `all`) and `monitor_new_items` (`all` or
  `none`; default `all`). The monitoring option sets the initial episode
  flags at add time; `monitor_new_items` controls whether later episodes
  and seasons are monitored.
- An added item goes through the normal add logic with those defaults, so
  naming, collection linking, the exclusion check and folder conflicts
  behave exactly as for a manual add: one profile (the list's, as the
  primary), the list's tags, the list's monitored choices. Afterwards the
  item is an ordinary movie or show; the list keeps no claim on it (see
  above). Deleting a stored root folder or profile nulls that column: as
  long as the pair is incomplete the kind is skipped and reported
  (`no_defaults`) until the pair is repaired or cleared, and the other
  kind carries on.

### A list that mixes movies and shows

- The service item's own type decides: Trakt `movie` items become movies,
  Trakt `show` items become shows, each under its kind's pair, possibly in
  different libraries. An item of an unknown type is never assigned a kind
  by guessing from its title.
- Trakt `season` and `episode` items are skipped and reported
  (`unsupported_type`): one episode entry does not add a whole show. The
  same outcome covers an item whose type is unknown.
- A show is added by the normal show add, so its numbering provider is the
  first provider in `metadata.provider_order` that knows it, and stays
  fixed for life (docs/03-domain-model.md).

### How an item resolves without a usable id

Resolution uses the existing provider lookups only, trying the ids the item
carries in this order and falling through when a lookup has no match:

- Movies: TMDB id; else IMDb id through TMDB's find-by-external-id; else
  strict title search.
- Shows: TMDB id; else TVDB id; else IMDb id; else strict title search,
  through the show provider lookups in `metadata.provider_order`.

The service's own id (a Trakt id or slug) is not a lookup key -- Unseenarr
has no Trakt metadata provider -- it is kept only as the snapshot's
identity for the item. An id the providers do not know is not a sync
failure: the item falls through to the next step.

Strict title search means: search by the item's title, keep the candidates
whose title or original title matches exactly (case-insensitive, every run
of non-alphanumeric characters collapsed to one space, leading and
trailing spaces dropped, the blocklist normalisation of
docs/06-state-machines.md) and, when the item gives a year, whose year
equals it (a candidate with no year does not match). The item resolves
only when exactly one candidate remains. No candidate leaves the outcome
`unresolved` with reason `no_match`, several leave it `unresolved` with
reason `ambiguous`; either way the item is recorded in the snapshot with
the reason, retried on the next sync, and never added on a best guess. A
provider failure that is not "not found" (unauthorised, rate limited,
unavailable) aborts the sync before anything is added, as a failed fetch
does. Resolution ends with the provider details of every resolved item
already fetched, so applying a sync only writes rows; an unexpected
database error there aborts the remaining items, and the ones already
added stay (the next sync finds them present).

Two add-path gates apply unchanged at apply time. A movie is added only
when TMDB marks it `released` or `announced` (the monitored-collection
rule); any other status is reported `deferred` and retried next sync. A
folder name already taken, or an excluded item, is skipped and reported.
One item's skip never blocks the others.

### Sync run, permissions and scope

- The scheduled task is `lists.sync` on
  `tasks.lists_sync_interval_hours` (default 24); the scheduled run skips
  disabled lists. A manual run
  (`POST /import-lists/{id}/sync`) runs the same code for one list,
  disabled or not -- the manual run is the explicit act -- and
  answers with the report: counts and per-item outcomes (`added`,
  `present`, `excluded`, `no_defaults`, `unsupported_type`, `deferred`,
  `unresolved` with its reason `no_match` or `ambiguous`, `folder_taken`),
  plus the kind, title and year of the items that left the list since the
  previous snapshot. A missing Trakt client id answers 409
  `trakt_not_configured` before any fetch; a Trakt or provider failure
  answers 502 with nothing applied. In a scheduled run one list's failure
  does not stop the others.
- Two planned permissions, `lists:read` and `lists:manage`, join the
  catalog with the implementation (they are not in the catalog table of
  docs/15-permissions.md yet). Both are scoped per library and apply to the
  libraries a list's pairs target. To create or change a list, or run one
  by hand (`POST /import-lists/{id}/sync`), a caller also needs
  `library:add` in every library the saved pairs target -- the sync adds
  movies and shows, so it may not widen what the caller could add by hand.
  Delete and test need only `lists:manage`; when a pair moves, the caller
  needs `lists:manage` in the old and the new target libraries.
  `lists:read` follows the same all-targets rule for visibility. The
  scheduled sync runs as the system, like the monitored-collection
  refresh, and re-checks only that the stored pairs still exist and match
  their kind; running the task through the tasks API is that system run,
  not a manual sync of one list. The Member and Read-only role templates
  remain unchanged. The Admin template pre-fills every permission in the
  catalog, so it includes these permissions for roles created after they
  join the catalog; existing roles are unchanged. Until another role is
  actually granted `lists:*`, only the Owner manages lists.
- Every add a sync makes writes the normal `movie.created` / `show.created`
  audit row with the import list id in its data, and publishes the usual
  changed events. List create, change, delete and sync write
  `import_list.*` audit rows; secrets are never in them.

## Relation to the compat API and instance import

The Radarr and Sonarr compat APIs gain no import list endpoints in the
first implementation; their `501` fallback for unknown routes is
unchanged, and Seerr is unaffected. Instance import does not import list
definitions from a running Radarr or Sonarr: a migrating user recreates
each list in Unseenarr (the items themselves already came over with the
library), and the exclusion list keeps a sync from re-adding what the user
deleted on purpose.

## Consequences

- Trakt is the only synced service at first; IMDb and Letterboxd lists
  remain manual until a service meets the three bars above. That is a
  stated trade-off, not an oversight: the alternative used upstream --
  storing the user's service password and scraping list pages -- is ruled
  out by the security model (docs/11-security.md).
- Add-only sync is safe against a bad or partial remote answer by
  construction, and a list can never delete or unmonitor library items.
  The cost is the mirror image: removing an item from the remote list does
  not remove it here, and deleting it here does not stick while it stays
  on the list unless the delete also excludes it.
- The snapshot table holds one row per item of the last successful sync
  per list; it is replaced wholesale, never appended.
- The Trakt client follows the house integration rules: shared `reqwest`
  client, recorded JSON fixtures served by `wiremock`, no test calls the
  real Trakt (docs/08-integrations.md, docs/12-testing.md).
