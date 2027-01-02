<p align="center">
  <img src="web/static/readme-banner.png" alt="Unseenarr: your media, handled out of sight.">
</p>

<h1 align="center">Movies, shows, indexers and subtitles in one app</h1>

<p align="center">
  Unseenarr is a self-hosted replacement for Sonarr, Radarr and Bazarr.<br>
  One container, one port, one SQLite file.
</p>

<p align="center">
  <a href="https://github.com/CodexisPhantom/unseenarr/actions/workflows/ci.yml"><img src="https://github.com/CodexisPhantom/unseenarr/actions/workflows/ci.yml/badge.svg?branch=main" alt="CI status"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0-e11d2e" alt="License: AGPL-3.0"></a>
  <img src="https://img.shields.io/badge/status-pre--release-555" alt="Status: pre-release">
</p>

<p align="center">
  <a href="#quick-start">Quick start</a> ·
  <a href="#switch-from-radarr-and-sonarr">Switch from Radarr and Sonarr</a> ·
  <a href="docs/user-guide.md">User guide</a>
</p>

## What it replaces

| You run today | In Unseenarr |
|---|---|
| Radarr and Sonarr | Movies and TV shows side by side, with automatic search and upgrades |
| Extra instances for 4K | Several quality profiles on the same title |
| Bazarr | Subtitles from OpenSubtitles |
| Recyclarr | TRaSH guides built in: browse, preview, apply and keep in sync |
| Prowlarr | Direct Torznab and Newznab feeds. Other indexers still go through Prowlarr |

You also get:

- **Accounts for the household.** Roles, per-library access, and requests you
  approve or deny.
- **Secure sign-in.** Two-factor authentication and passkeys.
- **An optional AI assistant.** Use Ollama or any OpenAI-compatible provider, or
  connect your own client to the MCP server. Deletes always wait for your
  approval.
- **Less upkeep.** Scheduled backups, plus Discord and webhook notifications.

Unseenarr does not download or play media. It works with your existing
qBittorrent or SABnzbd.

## Quick start

You need Docker with Compose, a [TMDB](https://www.themoviedb.org/) API key and
an indexer. There is no published image yet, so the first start builds from
source and takes several minutes.

```bash
git clone https://github.com/CodexisPhantom/unseenarr.git
cd unseenarr
cp docker-compose.example.yml docker-compose.yml
```

Edit `docker-compose.yml` to set your user IDs, `/data` folder and VPN provider,
then start it:

```bash
docker compose up -d --build
```

Open <http://localhost:7979> and create the Owner account. The
[user guide](docs/user-guide.md#install-with-docker-compose) covers folder
permissions, download clients and your first movie.

## Switch from Radarr and Sonarr

- **Keep your files where they are.** Unseenarr adopts your existing folders
  without moving or renaming anything.
- **Bring your setup.** Import profiles, tags and titles from running Radarr and
  Sonarr instances. The import only reads from them.
- **Keep your tools.** Seerr works for movies and shows. Recyclarr works through
  the Radarr-compatible API.

You can run both side by side until you are ready. Pause automatic searches in
Unseenarr while you do, so both apps don't grab the same release. Follow the
steps for
[Radarr](docs/user-guide.md#migrate-from-radarr) or
[Sonarr](docs/user-guide.md#migrate-from-sonarr), and check the
[compatibility notes](docs/14-compatibility.md) for what the APIs cover.

## Documentation

- [User guide](docs/user-guide.md): setup, migration and daily use
- [Configuration](docs/10-configuration.md): settings and environment variables
- [Deployment](docs/13-deployment.md): reverse proxies, upgrades and backups
- [Security](docs/11-security.md) and [permissions](docs/15-permissions.md)
- [Product scope](docs/01-product.md): what has shipped and what is out of scope

## Contributing

Unseenarr is built with Rust and SvelteKit. Start with
[CONTRIBUTING.md](CONTRIBUTING.md) and the
[architecture overview](docs/02-architecture.md). Report vulnerabilities
through [SECURITY.md](SECURITY.md).

## License

[AGPL-3.0](LICENSE)
