# 01 Product brief

Status: reviewed (2026-11-16), amended 2026-12-27.

## Problem

A typical media server runs Sonarr, Radarr, Prowlarr and Bazarr, often with
two instances of Sonarr and Radarr for 1080p and 4K. That is six services with
separate settings, databases, updates and accounts, and none of them has real
multi-user permissions.

## Goals

- One app replaces Sonarr, Radarr and Bazarr. It replaces Prowlarr,
  including its indexer definitions and the trackers Prowlarr implements in
  code (ADR 0016, #701): indexers, search, RSS, Torznab and Newznab feeds,
  migration from Prowlarr and indexer sync to companion apps.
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
- Writing to Sonarr, Radarr or other apps beyond the indexer sync of
  ADR 0016, or reading an app's SQLite database. The Prowlarr migration of
  ADR 0016 reads only an uploaded Prowlarr backup or database.
- Running Sonarr/Radarr plugins or custom scripts.
- Managing music, books or other media types in Unseenarr. Serving their
  categories to other apps through feeds, search or indexer sync does not
  add a media type (ADR 0016).
- Public sign-up or multi-tenant hosting.

Confirmed in the review of 2026-11-16. Amended 2026-12-27 by ADR 0016 to add
Prowlarr replacement, its narrow exceptions and the open definition source
and licence decision.

## Target user

One household. The Owner runs the server. A few family members or friends
have accounts with limited roles, for example "can add movies, cannot change
settings".

## Shipped scope

Milestones M0 to M11 are shipped. They contain:

- Accounts: Owner setup, login, roles, per-user grants, API keys, an audit
  log, ownership transfer, per-library access scoping.
- Library: movies from TMDB, TV shows from TMDB and TVDB, collections, tags,
  root folders, several quality profiles and files per title, adoption of
  existing Radarr and Sonarr libraries in place.
- Search: Torznab and Newznab indexers with named proxies assigned per indexer, quality
  profiles with size limits, custom formats, manual search with scored
  results.
- Download and import: qBittorrent and SABnzbd, a live queue, import with
  Radarr naming, sidecar subtitles, OpenSubtitles downloads, removal of
  torrents after seeding.
- Automation: scheduler, RSS sync, automatic search, upgrades, blocklist, a
  built-in TRaSH guides browser, a log viewer, notifications, backups.
- Compatibility: import from running Radarr, Sonarr and Prowlarr instances,
  the Radarr and Sonarr API subsets that Seerr needs, and the Recyclarr
  endpoints.
- Operations: one Docker image, with publication to two registries pending
  the first successful release; integration secrets encrypted at rest;
  two-factor authentication and passkeys; a request and approval flow; a
  recycle bin; sub-path hosting.

V1 itself was milestones M0 to M6. Still out of scope: delay profiles and
import lists (design: ADR 0014, #462).

## Features by milestone

| Milestone | Features |
|---|---|
| M0 | Workspace, app shell, embedded UI, CI, Docker image, OpenAPI client, auth spike, docs |
| M1 | Owner setup, login, roles, per-user grants, users, API keys, permission on every route, audit log, ownership transfer |
| M2 | Add movie from TMDB, several profiles and files per movie, collections, tags, root folders, quality profiles, encrypted secrets, adopt Radarr folder |
| M3 | Torznab indexers, proxy, SSRF check on outbound URLs, quality size limits, custom formats, manual search, scored results |
| M4 | qBittorrent handoff, live queue, import with Radarr naming, sidecar subtitles, removal after seeding |
| M5 | Scheduler, RSS sync, automatic search, upgrades, blocklist, new movies of monitored collections, TRaSH guides, log viewer |
| M6 | Import from Radarr, `/radarr/api/v3` subset, Seerr verified, image publication pending the first successful release |
| M7 | Shows, seasons, episodes, season packs, TVDB as a second metadata provider |
| M8 | Adopt and import Sonarr, `/sonarr/api/v3` subset |
| M9 | Newznab, SABnzbd |
| M10 | Subtitles from OpenSubtitles |
| M11 | Notifications, backup/restore, 2FA/passkeys, Prowlarr import, Recyclarr support, library scoping, request flow, recycle bin, sub-path hosting, user docs |

## Decisions (2026-11-15)

- Custom formats are part of V1 ([07-release-scoring.md](07-release-scoring.md)).
- TRaSH guides are part of V1 as a built-in browser: search the guide, read
  what each custom format and profile does, preview the changes, apply them,
  and keep them in sync. The goal is that the guides are easier to find and
  use than with Radarr plus Recyclarr. Recyclarr's compat write endpoints
  shipped in M11.
- Requests and approvals shipped in M11: ADR 0013 (#139, 2026-12-10), with
  #395 (tables and permissions), #396 (endpoints), #397 (pages) and #398
  (compat bypass tests). The compat API stays a direct add under `library:add`.
- An AI agent (chat and event rules) and an MCP server are designed in
  ADR 0015 (#518, 2026-12-20) and shipped in wave 5. The app ships AI
  providers, chat threads with streaming and the Assistant page, the tool
  catalog and its in-process executor, the tool loop, the approval flow,
  event rules, token budgets, chat retention, the MCP server and their
  documentation. The agent runs the existing API operations with the
  caller's permissions and holds mutating AI actions for approval.
- Import lists are designed post-V1 (ADR 0014, #462): Trakt public lists
  come first, read through the Trakt API with the Owner's client id; IMDb
  and Letterboxd are not read against any sync until they meet the bars in
  the ADR. A sync only adds: items that left the remote list and items
  already in the library are left alone. Each item gets its kind's stored
  root folder, quality profile, tags and monitored choices; a mixed list
  splits by the item's type; an item resolves through the provider ids it
  gives, else the strict one-candidate title search. Implementation issues
  are to be filed when scheduled; no import list entity, client, sync
  task, settings or UI exist until then.
- Metadata comes from pluggable providers, not from one fixed source. V1 ships
  the TMDB provider behind a provider trait, and TVDB shipped with TV in M7.
  TMDB, IMDb and TVDB ids keep their own columns because the compat API
  needs them. Ids from further providers go in a child table added with that
  provider.
- Prowlarr replacement is designed in ADR 0016 (#701, 2026-12-27).
  Unseenarr runs Cardigann definitions and coded tracker clients, serves
  Torznab and Newznab feeds, syncs indexers to companion apps and migrates
  indexers from an uploaded Prowlarr backup or database. Music, book and
  other categories can be served to other apps without adding a media type.
  The definition source and licence decision is proposed and open until the
  Prowlarr maintainers answer. The remote source stays off until then and no
  deadline turns it on. No definitions are bundled.

## Open questions

- Which metadata providers after TMDB and TVDB (IMDb datasets, Trakt, AniDB)?
  Kept open on purpose. Current features need no third provider. The provider
  trait and the child id table make a new provider an addition, so the choice
  can wait for the feature that needs it.
- Delay profiles, as in Radarr and Sonarr, are out of V1 and have no
  milestone. Automatic search and RSS grab the best accepted release at
  once. Building them needs a design first. The design has to settle the
  profile fields, the per-protocol delays and the preferred protocol, how a
  profile applies to a movie or show, and whether the wait applies only to
  automatic grabs or also rejects releases in manual search. #100 deferred
  the question, and #352 records that deferral here. No delay-profile code
  or settings exist until that design is agreed.
