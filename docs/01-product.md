# 01 Product brief

Status: reviewed (2026-11-16).

## Problem

A typical media server runs Sonarr, Radarr, Prowlarr and Bazarr, often with
two instances of Sonarr and Radarr for 1080p and 4K. That is six services with
separate settings, databases, updates and accounts, and none of them has real
multi-user permissions.

## Goals

- One app replaces Sonarr, Radarr, Prowlarr and Bazarr.
- A quality profile on each item replaces multiple instances.
- Existing Sonarr/Radarr users can switch without moving files or
  reconfiguring download clients and companion tools.
- Several accounts with roles the Owner defines.
- One binary, one SQLite file, one Docker image.

## Non-goals (never)

- Downloading: no built-in torrent or Usenet client.
- VPN management.
- Media playback or transcoding.
- A 100% drop-in Sonarr/Radarr v3 API.
- Writing back to Sonarr/Radarr, or reading their SQLite databases.
- Running Sonarr/Radarr plugins or custom scripts.
- Music, books or other media types.
- Public sign-up or multi-tenant hosting.

Confirmed in the review of 2026-11-16.

## Target user

One household. The Owner runs the server. A few family members or friends
have accounts with limited roles, for example "can add movies, cannot change
settings".

## V1

V1 is the result of milestones M0 to M6. It contains:

- Accounts: Owner setup, login, roles, per-user grants, API keys, an audit
  log, ownership transfer.
- Library: movies from TMDB, collections, tags, root folders, several
  quality profiles and files per movie, adoption of an existing Radarr
  library in place.
- Search: Torznab indexers with an optional proxy, quality profiles with
  size limits, custom formats, manual search with scored results.
- Download and import: qBittorrent, a live queue, import with Radarr naming,
  sidecar subtitle files, removal of torrents after seeding.
- Automation: scheduler, RSS sync, automatic search, upgrades, blocklist, a
  built-in TRaSH guides browser, a log viewer.
- Radarr compatibility: import from running Radarr instances and the Radarr
  API subset that Seerr needs.
- Operations: one Docker image, published to two registries; integration
  secrets encrypted at rest.

Leaves out: TV, Usenet, subtitles, notifications, backup UI, 2FA and
passkeys, Prowlarr import, Recyclarr support, a request and approval flow,
per-library access scoping, a recycle bin, sub-path hosting, delay
profiles and import lists (#462).

## Features by milestone

| Milestone | Features |
|---|---|
| M0 | Workspace, app shell, embedded UI, CI, Docker image, OpenAPI client, auth spike, docs |
| M1 | Owner setup, login, roles, per-user grants, users, API keys, permission on every route, audit log, ownership transfer |
| M2 | Add movie from TMDB, several profiles and files per movie, collections, tags, root folders, quality profiles, encrypted secrets, adopt Radarr folder |
| M3 | Torznab indexers, proxy, SSRF check on outbound URLs, quality size limits, custom formats, manual search, scored results |
| M4 | qBittorrent handoff, live queue, import with Radarr naming, sidecar subtitles, removal after seeding |
| M5 | Scheduler, RSS sync, automatic search, upgrades, blocklist, new movies of monitored collections, TRaSH guides, log viewer |
| M6 | Import from Radarr, `/radarr/api/v3` subset, Seerr verified, images published |
| M7 | Shows, seasons, episodes, season packs, TVDB as a second metadata provider |
| M8 | Adopt and import Sonarr, `/sonarr/api/v3` subset |
| M9 | Newznab, SABnzbd |
| M10 | Subtitles from OpenSubtitles |
| M11 | Notifications, backup/restore, 2FA/passkeys, Prowlarr import, Recyclarr support, library scoping, request flow design, recycle bin, sub-path hosting, user docs |

## Decisions (2026-11-15)

- Custom formats are part of V1 ([07-release-scoring.md](07-release-scoring.md)).
- TRaSH guides are part of V1 as a built-in browser: search the guide, read
  what each custom format and profile does, preview the changes, apply them,
  and keep them in sync. The goal is that the guides are easier to find and
  use than with Radarr plus Recyclarr. Recyclarr itself (the compat write
  endpoints it needs) comes after V1.
- Requests and approvals stay in Seerr for now. A flow inside Unseenarr is wanted
  later; its design is ADR 0013 (#139, 2026-12-10), with implementation issues
  #395 (tables and permissions), #396 (endpoints), #397 (pages) and #398
  (compat bypass tests). The compat API stays a direct add under `library:add`.
- Metadata comes from pluggable providers, not from one fixed source. V1 ships
  the TMDB provider behind a provider trait. TVDB is added with TV in M7.
  TMDB, IMDb and TVDB ids keep their own columns because the compat API
  needs them. Ids from further providers go in a child table added with that
  provider.

## Open questions

- Which metadata providers after TMDB and TVDB (IMDb datasets, Trakt, AniDB)?
  Kept open on purpose: no feature before M7 needs a third provider. The
  provider trait and the child id table make a new provider an addition, so
  the choice can wait for the feature that needs it.
- Delay profiles, as in Radarr and Sonarr, are out of V1 and have no
  milestone. Automatic search and RSS grab the best accepted release at
  once. Building them needs a design first. The design has to settle the
  profile fields, the per-protocol delays and the preferred protocol, how a
  profile applies to a movie or show, and whether the wait applies only to
  automatic grabs or also rejects releases in manual search. #100 deferred
  the question, and #352 records that deferral here. No delay-profile code
  or settings exist until that design is agreed.
- Import lists, as in Radarr and Sonarr, are out of V1, are not
  scheduled, and have no milestone. A user moving from Radarr or Sonarr
  has to add the movies and shows on lists such as Trakt, IMDb and
  Letterboxd by hand, one by one. Building lists needs a design first.
  The design has to settle
  which services come first and how the lists of each service are read:
  Trakt lists come from its API and need a client id, while IMDb
  watchlists and Letterboxd lists have no official API to read them
  through. A list can also mix movies and shows. The design has to
  settle what a sync does with items that left the remote list, which
  quality profile, root folder, tags and monitored state a list
  assigns, and how an item resolves when the list gives no id that the
  TMDB, TVDB or IMDb lookup can use. #353 records that deferral here,
  and #462 tracks the post-V1 design. No import list entity, client,
  sync task, settings or UI exist until that design is agreed.
