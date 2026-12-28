# Seerr manual verification (#84, #98)

The manual checklists that M6 and M8 are done by (docs/12-testing.md, "Not
tested automatically"): a real Seerr against a real Unseenarr, driven by
hand. Groups A to C cover the Radarr server (#84). The "Sonarr TV checklist"
section covers the Sonarr server (#98). This page is also the run-record
artefact: the Seerr version and every 501 logged during a run are recorded
in "Run record" at the bottom, with a decision for each one. Update that
table on every run; do not record a run anywhere else.

Out of scope: automating this test.

User setup (creating the Seerr API key, adding a server to Seerr) is in
[13-deployment.md](13-deployment.md), "Seerr (Radarr server)" and
"Seerr (Sonarr server)". The endpoint table and known differences are in
[14-compatibility.md](14-compatibility.md).

## Prerequisites

Named inputs, because the checklist is split by what each group needs:

| Input | Needed for | How to provide it |
|---|---|---|
| Docker with Compose | Everything | Run from the repository root |
| Your own TMDB API key | Group B, T-B and TV lookup | `TMDB_API_KEY=...` in the shell for Unseenarr (the compose file passes it as `UNSEENARR_SETTING_TMDB_API_KEY`; an empty value overrides nothing), and the same kind of key entered in Seerr's general settings. There is no shared key (docs/08). A TVDB key is an optional fallback for shows TMDB does not know |
| An indexer and the qBittorrent client configured in Unseenarr | Group C and T-C (search, progress) | The test compose file (`docker-compose.seerr.yml`) provides the client container at `http://qbittorrent:8080`, where qBittorrent runs as its own service with no Gluetun in front. The example stack reaches qBittorrent through Gluetun instead. The indexer is yours to add in Unseenarr (Settings > Indexers) |
| A Seerr admin account | Everything | Seerr creates its first admin from a Plex, Jellyfin or Emby sign-in during its own setup. The recorded #84 run had no media server available and seeded a throwaway admin instead; that shortcut is a run-environment detail, not part of this checklist |

Groups A and B also exercise the Seerr behaviours docs/14 records from
Seerr's source: the tag created per requester, the `PUT` re-monitor, the
second-server profile attach, the delete with `deleteFiles=true`, and the
`searchForMovie`-without-`search:run` warn-skip. Each step below names the
call and the API-key permission it depends on.

## Start the stack

```bash
docker compose -f docker-compose.seerr.yml up --build
```

The Unseenarr image builds from this checkout, so the run tests the code in
the tree, not a release image. No release image is published yet. Ports
bind `127.0.0.1` only
(`UNSEENARR_PORT`, `SEERR_PORT` and `QBITTORRENT_PORT` override the host
side). On a fresh data volume, create the library and download folders once
(the app user cannot write to a root-owned volume):

```bash
docker compose -f docker-compose.seerr.yml exec --user root unseenarr \
  sh -c 'mkdir -p /data/movies /data/shows /data/torrents && chown -R "$PUID:$PGID" /data'
```

Then finish first setup in Unseenarr at `http://localhost:7979`, add the
root folders `/data/movies` and `/data/shows` (Settings, Root folders
section), and create the dedicated Seerr API key as in docs/13. Finish
Seerr's own setup at `http://localhost:5055`, enter your TMDB key in its
general settings, and add the Unseenarr Radarr and Sonarr servers as in
docs/13. From inside the compose network the hostname is `unseenarr`, the
port is `7979`, and the URL bases are `/radarr` and `/sonarr`; from another
host use the host name or LAN address with the published port.

Reset everything between runs with
`docker compose -f docker-compose.seerr.yml down -v`.

## Checklist

Group A needs no TMDB key and no indexer.

### A. Connection and library

- [ ] **A1 Test passes.** In Seerr, Test the new Radarr server. Seerr calls
  `GET /system/status`, `GET /qualityProfile`, `GET /rootfolder` and
  `GET /tag` with the key as `?apikey=`. The status answers
  `appName: "Radarr"` and `urlBase: "/radarr"`; the profile and root folder
  lists are offered for selection.
- [ ] **A2 Library scan.** Trigger Seerr's library sync for the server (its
  scheduled media sync does the same). It reads `GET /movie` without error;
  a title already in Unseenarr's library appears in Seerr as in-library.
- [ ] **A3 Availability sync.** A title in the library is reported available
  by Seerr after a sync, through `GET /movie/lookup?term=tmdb:{id}` and
  `GET /movie/{id}`. Seerr's availability-sync job needs its media-server
  admin configured (see Prerequisites); without one it exits before any
  Radarr call.
- [ ] **A4 501 sweep (group A).** No `unimplemented compat endpoint` warn
  line in the Unseenarr log (System > Logs, or `docker compose -f
  docker-compose.seerr.yml logs unseenarr`). Any line fails the run until
  "501 decisions" below gives it a decision.

### B. Request flow

Needs a TMDB key in both apps. The lookup before every add is
`GET /movie/lookup?term=tmdb:{id}`; with no TMDB key configured in
Unseenarr it answers 500, which is a missing prerequisite, not a Seerr
difference.

- [ ] **B1 Request a new movie.** Request a film that is not in the library
  from Seerr, with search on. Seerr looks it up, posts `POST /movie`, and
  the title appears monitored in Unseenarr and as requested/processing in
  Seerr.
- [ ] **B2 Tag per requester.** The requester gets a tag: Seerr creates it
  with `POST /tag` (the key needs `library:edit`) and the movie carries it
  in Unseenarr.
- [ ] **B3 `searchForMovie` without `search:run`.** Remove `search:run`
  from the Seerr key and request another new monitored title with search
  on. The add still succeeds in Seerr and in Unseenarr, the search is
  skipped, and Unseenarr logs one `warn` line for the skipped search.
  Restore `search:run` afterwards.
- [ ] **B4 Re-monitor by `PUT`.** Request a title that is already in the
  library but unmonitored, without a file. Seerr sends the whole resource
  with `PUT /movie`; the title is monitored in Unseenarr afterwards and
  keeps the union of its tags.
- [ ] **B5 Second-server profile attach.** Add a second Seerr Radarr server
  entry (the 4K one) pointing at the same Unseenarr with a different
  quality profile, then use it to request an existing unmonitored title.
  The re-monitor attaches the second profile non-primary: the native movie
  page shows both profiles, and `GET /movie` still reports the primary.
- [ ] **B6 Delete with `deleteFiles=true`.** Remove a title through Seerr.
  It sends `DELETE /movie/{id}?deleteFiles=true&addImportExclusion=false`:
  the record leaves Unseenarr and its folder is discarded, and the title
  does not land on the import exclusion list (it can be requested again).

### C. Search and progress

Needs an indexer and the download client configured in Unseenarr. A tracked
download only exists once Unseenarr has grabbed a release for the title;
adding a torrent to qBittorrent by hand does not create one, so this group
cannot be seeded from the client container alone.

- [ ] **C1 Search runs.** A requested, monitored title with search on is
  searched in Unseenarr (`POST /command` with `MoviesSearch`, which the
  add or Seerr sends) and a suitable release is grabbed when the indexer
  offers one.
- [ ] **C2 Progress in Seerr.** While the download runs, Seerr's download
  tracker shows the title progressing (`RefreshMonitoredDownloads` plus
  `GET /queue`, with live `sizeleft` and status). After import, Seerr's
  availability sync shows the title available.

## Sonarr TV checklist

This checklist covers the Sonarr server flow (#98). Use the same Seerr key
and Unseenarr instance as the Radarr groups. Each step names the call and
the API-key permission it needs.

### T-A. Connection and library

- [ ] **T-A1 Test passes.** In Seerr, Test the Sonarr server. Seerr calls
  `GET /system/status` and `GET /rootfolder` (`settings:read`),
  `GET /qualityProfile` and `GET /languageprofile` (`profiles:read`), and
  `GET /tag` (`library:read`) with the key as `?apikey=`. The status answers
  `appName: "Sonarr"` and `urlBase: "/sonarr"`. `GET /languageprofile`
  answers `200` with an empty list `[]` and logs no warning. The quality
  profile and root folder lists are offered for selection.
- [ ] **T-A2 Library scan.** Trigger Seerr's library sync for the Sonarr
  server. It reads `GET /series` (`library:read`) without error; a show
  already in Unseenarr's library appears in Seerr as in-library.
- [ ] **T-A3 Availability sync.** A show in the library is reported available
  by Seerr after a sync, through `GET /series/lookup?term=tvdb:{id}`,
  `GET /series/{id}`, `GET /series?tvdbId=` and `GET /episode?seriesId=`
  (`library:read`). As with the Radarr server, the availability-sync job
  needs its media-server admin configured.
- [ ] **T-A4 501 sweep.** No `unimplemented compat endpoint` warn line for
  the Sonarr mount in the Unseenarr log. Any line fails the run until "501
  decisions" below gives it a decision.

### T-B. Request flow

- [ ] **T-B1 Request a new season.** Request a show and one season that is
  not in the library, with search on. Seerr looks it up with
  `GET /series/lookup?term=tvdb:{id}` (`library:read`), creates the
  requester tag with `POST /tag` (`library:edit`), and posts `POST /series`
  (`library:add`) with the requested season monitored. The show appears in
  Unseenarr with its seasons and episodes monitored for the request, and as
  requested or processing in Seerr.
- [ ] **T-B2 `searchForMissingEpisodes` without `search:run`.** Remove
  `search:run` from the Seerr key and request another new monitored season
  with search on. The add still succeeds in Seerr and Unseenarr, the search
  is skipped, and Unseenarr logs one `warn` line for the skipped search.
  Restore `search:run` afterwards.
- [ ] **T-B3 Re-monitor an existing series.** Request a season of a show that
  is already in the library but unmonitored. Seerr sends `GET /series` and
  `GET /series/{id}` (`library:read`), `PUT /series` (`library:edit`), then
  `GET /episode?seriesId=` (`library:read`) and `PUT /episode/monitor`
  (`library:edit`) for the requested season. The show and requested episodes
  are monitored in Unseenarr afterwards. The tags in the `PUT /series` body
  are ignored, so the show keeps its stored tags.
- [ ] **T-B4 Delete with `deleteFiles=true`.** Remove a show through Seerr.
  After `GET /series/lookup?term=tvdb:{id}` (`library:read`), Seerr sends
  `DELETE /series/{id}?deleteFiles=true&addImportExclusion=false`
  (`library:delete`). The record leaves Unseenarr and its folder is
  discarded; the show does not land on the import exclusion list.

### T-C. Search and progress

Needs the indexer and download client from the prerequisites. The Seerr key
needs `search:run` in the show root folder's library for any search, and
`queue:read` for the download tracker.

- [ ] **T-C1 Search runs.** With search on, the search-on-add path of
  `POST /series` or a `POST /command` with `MissingEpisodeSearch`
  (`search:run`) searches the requested season in Unseenarr and grabs a
  suitable release when the indexer offers one. Seerr sends
  `MissingEpisodeSearch` with `seriesId` when a show that already exists is
  requested with search on.
- [ ] **T-C2 Progress in Seerr.** While the download runs, Seerr's download
  tracker calls `POST /command` with `RefreshMonitoredDownloads`
  (`queue:read`) and then `GET /queue?includeEpisode=true` (`queue:read`).
  The show or episode appears progressing with live `sizeleft` and status.
  After import, Seerr's availability sync through `GET /series/{id}` shows
  the episode available.

## Named addresses checklist (#691)

This checklist covers the named Radarr and Sonarr addresses. Repeat it after
a change to `/radarr/<slug>`, `/sonarr/<slug>`, the settings page, or the
profile scoping of library, queue, history and search reads.

Setup: in Unseenarr, under Settings, Server addresses, create four addresses.
For movies, one holds the HD profile and the Anime HD profile, and one holds
the 4K profile. For shows, do the same with the show profiles. In Seerr add
one Radarr server per movie address and one Sonarr server per show address,
with the URL bases `/radarr/<slug>` and `/sonarr/<slug>` from Copy for Seerr,
the same host, port and Seerr API key. Mark one movie entry and one show entry
as default.

- [ ] **D1 Connection profiles are scoped.** Test each Seerr entry. Each
  Radarr entry offers only its address's movie profiles, in the order set on
  the settings page; each Sonarr entry offers only its address's show
  profiles in that order. A profile used by one address is not offered on
  another address.
- [ ] **D2 HD and 4K movie requests.** Request an HD movie through the HD
  entry and the same movie through the 4K entry, or request a title already
  in the library through the 4K entry. Unseenarr holds both movie profiles;
  `GET /movie` on each address reports the title with its own profile, file
  and `hasFile`. Seerr shows each entry's own status after a scan and
  availability sync. Deleting the title through one address detaches only
  that address's profile and removes only its file; the other address keeps
  its title, profile and file.
- [ ] **D3 HD and 4K show requests.** Request an HD show through the HD entry
  and the same show through the 4K entry, or request an existing show through
  the 4K entry. Each Sonarr address reports the show with its own
  `qualityProfileId`, seasons and episode files. Each entry's status updates
  after a scan and sync. Deleting through one address keeps the other
  address's profile and episode files.
- [ ] **D4 Anime request gets the anime profile.** Request an anime movie or
  show through an address whose profile list holds both the normal and the
  anime profile, choosing the anime profile in Seerr. Unseenarr attaches the
  anime profile, and the address shows that profile and its file; the normal
  profile is not used for that request.
- [ ] **D5 Add on an address without its profile attaches instead of
  duplicating.** With a title that exists only under the HD profile, request
  it through the 4K address. Seerr receives `201` and the title gains the 4K
  profile; it does not fail as a duplicate. A second add on the same address
  reports the duplicate.
- [ ] **D6 Queue, history and search stay within the address.** With an HD and
  a 4K download for the same title, `GET /queue`, `GET /history` and a
  `MoviesSearch` or `MissingEpisodeSearch` on the 4K address cover only the
  4K profile, and the HD address covers only the HD profile. A search on one
  address does not grab a file for the other address's profile.

The automated replay tests for this checklist are in
`crates/api/tests/compat_addresses.rs`: address CRUD and profile ownership,
one-profile and two-profile listing, lookup, add attach, partial and full
delete, and movie/show queue and history scoping. The live Seerr run is still
pending; add its row to "Run record" below once it has been done.

## 501 decisions

Unimplemented compat endpoints answer 501 and log one `warn` with the
method and path (`unimplemented compat endpoint`); the log line never
contains the `?apikey=` value. Sweep the log after each group and record
every distinct method and path in "Run record". A 501 that comes from a
checklist step is unexpected and fails the run: fix it, or file a follow-up
issue and record the decision here before calling the run done.

`GET /languageprofile` on the Sonarr mount is not a 501 candidate: it
answers `200` with an empty list `[]`.

Candidates known in advance (docs/14, section D). None of these is called
by the checklists above; if one appears anyway, it is still recorded, with
the decision it already has:

| Method and path | Decision |
|---|---|
| `GET /movie/lookup?term=<text>` | Expected. "Later" in docs/14 (dashboards); Seerr only ever sends `tmdb:{id}` |
| `GET /health`, `/diskspace`, `/calendar`, `/wanted/missing` | Expected. "Later" in docs/14 (Homarr, Homepage); Seerr does not call them on a Radarr entry |
| `POST /command` with any other name | Expected. Only `MoviesSearch` and `MissingEpisodeSearch` for search, and `RefreshMonitoredDownloads` for the download tracker, are implemented (docs/14) |
| Queue deletes | Expected. Not implemented, out of scope (docs/14, Known differences) |
| `GET`/`PUT /config/mediamanagement`, `/config/naming` | Expected. Recyclarr's separate sync features keep the 501 fallback (docs/14) |
| `/notification`, `/config/*`, `/indexer`, `/downloadclient` writes | Expected. "Never" in docs/14; Seerr does not call them on a Radarr or Sonarr entry |

## Run record

One row per run. "Logged 501s" lists every distinct method and path from
the sweep, or `none`; a path already decided above still gets named.

| Date | Unseenarr | Seerr | Result | Logged 501s (decision) | Notes |
|---|---|---|---|---|---|
| 2026-12-11 | built locally from this checkout at `8ddc2cf` (this change adds no runtime code) | v3.5.2 (`ghcr.io/seerr-team/seerr:v3.5.2`, commit `18a90b4`, latest release 2026-11-12) | A1 pass, A2 pass, A3 partial, A4 pass; B and C not run | none | A1: Seerr's own test endpoint returned 200 with `urlBase: /radarr`, the 6 seeded profiles, root folder `/data/movies` and no tags. A2: the `radarr-scan` job logged `Saved new media: The Matrix` and `Radarr scan complete` with no Radarr errors. A3: `GET /movie/lookup?term=tmdb:603` and `GET /movie/{id}` answered 200 with the library resource when called with Seerr's key, but Seerr's availability-sync job exited before any Radarr call (`An admin is not configured`) because the bootstrap admin had no media server behind it, so the job itself was not exercised live. The download-sync job ran repeatedly with no Seerr errors, and its protocol calls answered directly (`GET /queue?includeEpisode=true` 200, `RefreshMonitoredDownloads` 201); progress display (C2) needs a grab and was not run. Run-environment shortcuts, not part of the checklist: Seerr's first admin was seeded into the throwaway container's database (no Plex/Jellyfin/Emby available), and one movie was seeded into Unseenarr's database (no TMDB key for a native add). B and C were blocked on inputs: no TMDB key existed in the environment (a lookup for a title outside the library answers 500, as designed) and no indexer credentials; their exact request sequences are covered by the replay tests in `crates/api/tests/radarr_movies.rs` (`seerr_request_sequence_test_lookup_add_command_queue`, `put_movie_updates_monitored_tags_and_second_profile`, `post_movie_with_search_requested_succeeds_with_and_without_search_run`) and `crates/api/tests/radarr_command_queue.rs`. Docker 29.10.1; host ports were overridden for the run (17979/15055/18080, 8080 was already in use on the host), compose defaults unchanged |

B1–B6 and C1–C2 still need one run with the maintainer's own TMDB and
indexer credentials; add its row above rather than editing this one.

The Sonarr TV checklist (T-A1 to T-C2) has not been run live yet. Its
request, search-on-add and command calls are covered by the replay tests in
`crates/api/tests/sonarr.rs`: `seerr_sonarr_request_sequence_lookup_add_sync_update_delete`,
`series_add_with_search_for_missing_episodes_searches_and_grabs` and
`missing_episode_search_command_searches_the_series`. Add the live run as
its own row above once it has been done.
