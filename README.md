![Unseenarr: your media, handled out of sight.](web/static/readme-banner.png)

# Unseenarr

One self-hosted app that replaces Sonarr, Radarr and Bazarr, including
multiple Sonarr/Radarr instances, and replaces Prowlarr's role for Torznab
and Newznab feeds. It does not replace Prowlarr's indexer definitions. A
Prowlarr indexer can be added or imported as a feed that still goes through
Prowlarr. Status: pre-release and under active development. Shipped
milestones M0 to M11 cover movies and TV shows, Torrent and Usenet
downloads, accounts and library scoping, Radarr and Sonarr compatibility,
subtitles, notifications, backups, two-factor authentication, requests, and
sub-path hosting.

Install and set up from the [user guide](docs/user-guide.md). It covers the
compose file, first setup, migration from Radarr and Sonarr, Seerr, roles and
API keys, notifications, two-factor authentication, backups, reverse
proxies, and troubleshooting.

## Goal

- One binary, one port, one SQLite file.
- Multi-user from the start: the first account is the Owner, everyone else
  only has what the Owner grants through roles.
- Compatible with an existing Sonarr/Radarr setup: same folders, same download
  clients, same companion tools.

Unseenarr does not replace the download or VPN layer. qBittorrent, SABnzbd and
Gluetun stay separate containers that Unseenarr drives through their APIs.

## Architecture

| Part | Choice |
|---|---|
| Backend | Rust, Axum, Tokio, SeaORM 2 on SQLite |
| Auth | Better Auth RS for authentication, app-owned roles and permissions |
| API types | utoipa generates OpenAPI, openapi-typescript generates the client |
| Live updates | Server-Sent Events |
| Frontend | SvelteKit 3, Svelte 5, Tailwind v4, shadcn-svelte, static build |
| Packaging | Frontend embedded in the binary with rust-embed, small Docker image |

```
crates/api/         Axum routes, SSE, OpenAPI, auth wiring, permission extractor
crates/core/        domain logic, no HTTP
crates/db/          SeaORM entities, queries, migrations
crates/arr-compat/  Sonarr/Radarr v3 DTOs, mapping, import client
crates/ai/          AI provider trait and streaming clients (OpenAI-compatible and Ollama)
crates/tools/       tool catalog for the AI agent and MCP
web/                SvelteKit app
docs/               design documents
```

URL space:

```
/                   UI
/api/v1/...         Unseenarr API
/api/auth/...       authentication endpoints
/radarr/api/v3/...  Radarr-compatible subset
/sonarr/api/v3/...  Sonarr-compatible subset
```

Details: [docs/02-architecture.md](docs/02-architecture.md).

## Compatibility statement

"Compatible" means four things, each with a limited scope
([docs/14-compatibility.md](docs/14-compatibility.md)):

1. **On disk**: adopt an existing Radarr/Sonarr library in place. Same default
   naming, same template tokens, same hardlink behaviour.
2. **Concepts**: same quality names, quality profiles, root folders, tags,
   monitored state and minimum availability.
3. **Import**: one-way, read-only import from running Radarr/Sonarr instances.
4. **API**: the subset of the v3 API that companion tools need. Seerr uses
   `/radarr` and `/sonarr`; Recyclarr uses the Radarr custom format, quality
   profile and quality definition endpoints.

Not goals: a 100% drop-in v3 API, writing back to Sonarr/Radarr, reading their
databases, running their plugins or custom scripts.

## Roadmap

| Milestone | Result | Status |
|---|---|---|
| M0 Foundation | Workspace, app shell, embedded UI, CI, Docker image, auth spike, design docs | Shipped |
| M1 Accounts and permissions | Owner setup, login, roles, users, API keys, audit log | Shipped |
| M2 Movies library | Add movies from TMDB, collections, quality profiles, adopt a Radarr folder | Shipped |
| M3 Search | Torznab indexers, custom formats, manual search, scored results | Shipped |
| M4 Download and import | qBittorrent, live progress, Radarr-compatible import | Shipped |
| M5 Automation | Scheduler, RSS sync, automatic search, TRaSH guides | Shipped |
| M6 Radarr compatibility | Import from Radarr, `/radarr/api/v3`, Seerr works | Shipped |
| **V1 line** | **movies, torrents, qBittorrent, accounts, custom formats, Radarr compatibility** | **Shipped** |
| M7 TV shows | Shows, seasons, episodes, season packs | Shipped |
| M8 Sonarr compatibility | Adopt and import Sonarr, `/sonarr/api/v3` | Shipped |
| M9 Usenet | Newznab and SABnzbd | Shipped |
| M10 Subtitles | OpenSubtitles | Shipped |
| M11 Polish | Notifications, backup/restore, 2FA/passkeys, Prowlarr import API, Recyclarr endpoints, library scoping, requests, recycle bin, sub-path hosting, user docs | Shipped |

Not built: import lists (post-V1 design, ADR 0014) and delay profiles (no design
yet).

## Documentation

- [User guide](docs/user-guide.md): install, first run, migration, daily
  operation, the AI assistant and rules, and the MCP server.
- [Configuration reference](docs/10-configuration.md): environment variables
  and settings.
- [Deployment and operations](docs/13-deployment.md): compose examples,
  reverse proxies, upgrades, logging, and backups.
- [Security notes](docs/11-security.md) and
  [permissions](docs/15-permissions.md): accounts, API keys, and the audit log.
- [Compatibility](docs/14-compatibility.md): what the Radarr and Sonarr APIs
  cover, and known differences.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md).
