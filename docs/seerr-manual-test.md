# Seerr manual verification (#84)

The manual checklist that M6 is done by (docs/12-testing.md, "Not tested
automatically"): a real Seerr against a real Unseenarr, driven by hand. This
page is also the run-record artefact: the Seerr version and every 501 logged
during a run are recorded in "Run record" at the bottom, with a decision for
each one. Update that table on every run; do not record a run anywhere else.

Out of scope: the Sonarr side of Seerr (M8) and automating this test.

User setup (creating the Seerr API key, adding the server to Seerr) is in
[13-deployment.md](13-deployment.md), "Seerr (Radarr server)". The endpoint
table and known differences are in [14-compatibility.md](14-compatibility.md).

## Prerequisites

Named inputs, because the checklist is split by what each group needs:

| Input | Needed for | How to provide it |
|---|---|---|
| Docker with Compose | Everything | Run from the repository root |
| Your own TMDB API key | Group B (lookup, request) | `TMDB_API_KEY=...` in the shell for Unseenarr (the compose file passes it as `UNSEENARR_SETTING_TMDB_API_KEY`; an empty value overrides nothing), and the same kind of key entered in Seerr's general settings. There is no shared key (docs/08) |
| An indexer and the qBittorrent client configured in Unseenarr | Group C (search, progress) | The test compose file (`docker-compose.seerr.yml`) provides the client container at `http://qbittorrent:8080`, where qBittorrent runs as its own service with no Gluetun in front. The example stack reaches qBittorrent through Gluetun instead. The indexer is yours to add in Unseenarr (Settings > Indexers) |
| A Seerr admin account | Everything | Seerr creates its first admin from a Plex, Jellyfin or Emby sign-in during its own setup. The recorded #84 run had no media server available and seeded a throwaway admin instead; that shortcut is a run-environment detail, not part of this checklist |

Groups A and B also exercise the Seerr behaviours docs/14 records from
Seerr's source: the tag created per requester, the `PUT` re-monitor, the
second-server profile attach, the delete with `deleteFiles=true`, and the
`searchForMovie`-without-`search:run` warn-skip. Each step below names the
call it depends on.

## Start the stack

```bash
docker compose -f docker-compose.seerr.yml up --build
```

The Unseenarr image builds from this checkout, so the run tests the code in
the tree, not the published image. Ports bind `127.0.0.1` only
(`UNSEENARR_PORT`, `SEERR_PORT` and `QBITTORRENT_PORT` override the host
side). On a fresh data volume, create the library and download folders once
(the app user cannot write to a root-owned volume):

```bash
docker compose -f docker-compose.seerr.yml exec --user root unseenarr \
  sh -c 'mkdir -p /data/movies /data/torrents && chown -R "$PUID:$PGID" /data'
```

Then finish first setup in Unseenarr at `http://localhost:7979`, add the
root folder `/data/movies` (Settings, Root folders section), and create the
dedicated Seerr API key as in docs/13. Finish Seerr's own setup at
`http://localhost:5055`, enter your TMDB key in its general settings, and
add the Unseenarr Radarr server as in docs/13 (hostname `unseenarr`, port
`7979` and URL base `/radarr` from inside the compose network; from another
host, the host name or LAN address with the published port).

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

## 501 decisions

Unimplemented compat endpoints answer 501 and log one `warn` with the
method and path (`unimplemented compat endpoint`); the log line never
contains the `?apikey=` value. Sweep the log after each group and record
every distinct method and path in "Run record". A 501 that comes from a
checklist step is unexpected and fails the run: fix it, or file a follow-up
issue and record the decision here before calling the run done.

Candidates known in advance (docs/14, section D). None of these is called
by the checklist above; if one appears anyway, it is still recorded, with
the decision it already has:

| Method and path | Decision |
|---|---|
| `GET /movie/lookup?term=<text>` | Expected. "Later" in docs/14 (dashboards); Seerr only ever sends `tmdb:{id}` |
| `GET /health`, `/diskspace`, `/calendar`, `/wanted/missing` | Expected. "Later" in docs/14 (Homarr, Homepage); Seerr does not call them on a Radarr entry |
| `POST /command` with any other name | Expected. Only `MoviesSearch` and `RefreshMonitoredDownloads` are implemented (docs/14) |
| Queue deletes | Expected. Not implemented, out of scope (docs/14, Known differences) |
| `GET`/`PUT /config/mediamanagement`, `/config/naming` | Expected. Recyclarr's separate sync features keep the 501 fallback (docs/14) |
| `/notification`, `/config/*`, `/indexer`, `/downloadclient` writes | Expected. "Never" in docs/14; Seerr does not call them on a Radarr entry |

## Run record

One row per run. "Logged 501s" lists every distinct method and path from
the sweep, or `none`; a path already decided above still gets named.

| Date | Unseenarr | Seerr | Result | Logged 501s (decision) | Notes |
|---|---|---|---|---|---|
| 2026-12-11 | built locally from this checkout at `8ddc2cf` (this change adds no runtime code) | v3.5.2 (`ghcr.io/seerr-team/seerr:v3.5.2`, commit `18a90b4`, latest release 2026-11-12) | A1 pass, A2 pass, A3 partial, A4 pass; B and C not run | none | A1: Seerr's own test endpoint returned 200 with `urlBase: /radarr`, the 6 seeded profiles, root folder `/data/movies` and no tags. A2: the `radarr-scan` job logged `Saved new media: The Matrix` and `Radarr scan complete` with no Radarr errors. A3: `GET /movie/lookup?term=tmdb:603` and `GET /movie/{id}` answered 200 with the library resource when called with Seerr's key, but Seerr's availability-sync job exited before any Radarr call (`An admin is not configured`) because the bootstrap admin had no media server behind it, so the job itself was not exercised live. The download-sync job ran repeatedly with no Seerr errors, and its protocol calls answered directly (`GET /queue?includeEpisode=true` 200, `RefreshMonitoredDownloads` 201); progress display (C2) needs a grab and was not run. Run-environment shortcuts, not part of the checklist: Seerr's first admin was seeded into the throwaway container's database (no Plex/Jellyfin/Emby available), and one movie was seeded into Unseenarr's database (no TMDB key for a native add). B and C were blocked on inputs: no TMDB key existed in the environment (a lookup for a title outside the library answers 500, as designed) and no indexer credentials; their exact request sequences are covered by the replay tests in `crates/api/tests/radarr_movies.rs` (`seerr_request_sequence_test_lookup_add_command_queue`, `put_movie_updates_monitored_tags_and_second_profile`, `post_movie_with_search_requested_succeeds_with_and_without_search_run`) and `crates/api/tests/radarr_command_queue.rs`. Docker 29.10.1; host ports were overridden for the run (17979/15055/18080, 8080 was already in use on the host), compose defaults unchanged |

B1–B6 and C1–C2 still need one run with the maintainer's own TMDB and
indexer credentials; add its row above rather than editing this one.
