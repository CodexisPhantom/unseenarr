# 02 Architecture overview

Status: reviewed (2026-11-16).

## Components and containers

| Container | Contains | Network |
|---|---|---|
| `unseenarr` | One binary: API, embedded UI, scheduler, SQLite file | LAN or reverse proxy |
| `gluetun` | VPN tunnel | Internet through VPN |
| `qbittorrent` | Torrent client, uses the `gluetun` network | Behind VPN |
| `sabnzbd` | Usenet client (M9) | Direct |

Unseenarr talks to metadata providers (TMDB and TVDB), indexers and download
clients directly, not through the VPN. Named HTTP, HTTPS, SOCKS4, SOCKS5 or
SOCKS5h proxies can be assigned to indexers
([08-integrations.md](08-integrations.md)).

```mermaid
flowchart LR
  Browser --> Unseenarr
  Seerr -->|/radarr/api/v3 and /sonarr/api/v3| Unseenarr
  Unseenarr --> SQLite[(SQLite)]
  Unseenarr --> Metadata[TMDB and TVDB]
  Unseenarr --> Indexers[Torznab and Newznab indexers]
  Unseenarr --> QB[qBittorrent]
  Unseenarr --> SAB[SABnzbd]
  QB --- Gluetun
  Unseenarr --> Media[/media and downloads volume/]
  QB --> Media
```

## URL space

```
/                   UI (static files embedded in the binary, SPA fallback)
/api/v1/...         Unseenarr API. OpenAPI is the source of truth.
/api/auth/...       Better Auth RS endpoints
/mcp                MCP Streamable HTTP (Authorization: Bearer API key)
/radarr/api/v3/...  Radarr-compatible subset
/sonarr/api/v3/...  Sonarr-compatible subset (M8)
```

Radarr and Sonarr both use `/api/v3` with overlapping paths. External tools
are configured with URL base `/radarr` or `/sonarr`.

## Crates

| Crate | Contains | May depend on |
|---|---|---|
| `core` | Domain logic, permission catalog, parsing, scoring, custom formats, traits for storage, metadata providers and external services | nothing in the workspace |
| `definitions` | Cardigann definition model, parser, template engine, filters, selector layer and coded tracker clients | `core` |
| `tools` | Tool catalog, input schemas, required permission, risk class and executor trait for the AI agent and MCP | `core` |
| `ai` | AI provider trait, streaming clients (OpenAI-compatible and Ollama) and the tool loop | `core`, `tools` |
| `db` | SeaORM entities, generated auth schema, queries, migrations | `core` |
| `arr-compat` | Radarr/Sonarr v3 DTOs, mapping to and from core types, import client | `core` |
| `api` | Axum routes, SSE, OpenAPI, auth wiring, permission extractor, static files, `main`, tool executor | `core`, `db`, `arr-compat`, `definitions`, `tools`, `ai` |

Rules:
- `core` has no HTTP server code and no SeaORM types.
- `tools` depends on `core` only and has no HTTP code. `api` implements its executor and runs tools through the `/api/v1` router in process.
- `arr-compat` never touches the database. `api` connects it to `db`.
- `definitions` has no HTTP server, database or route code. Its only allowed
  workspace dependency is `core`.
- Only `api` knows about Axum and builds the Better Auth instance. `db`
  depends on `better-auth` (feature `seaorm2` only) because the generated
  auth schema needs its derives.

`core` holds the HTTP clients for TMDB, TVDB, Torznab, Newznab, qBittorrent,
SABnzbd and OpenSubtitles. The AI provider clients live in `ai`. The arr
import and compat clients live in `arr-compat`. There is no separate
`integrations` crate.

## Request flow: add a movie until it is in the library

```mermaid
sequenceDiagram
  participant UI
  participant API
  participant Core
  participant DB
  participant TMDB
  participant IDX as Indexer
  participant QB as qBittorrent
  UI->>API: POST /api/v1/movies (session cookie)
  API->>API: resolve session to user
  API->>DB: load roles and permissions for this request
  API->>API: require library:add, else 403
  API->>Core: add movie
  Core->>TMDB: fetch metadata
  Core->>DB: insert movie and its profile (wanted item: missing)
  API-->>UI: 201 movie
  Note over Core: scheduler or "search now"
  Core->>IDX: Torznab search
  Core->>Core: parse and score releases
  Core->>QB: add torrent with category
  Core->>DB: download record (grabbed)
  loop polling
    Core->>QB: status
    Core-->>UI: SSE download.progress
  end
  Core->>Core: import: hardlink into movie folder
  Core->>DB: movie file, wanted item: available
  Core-->>UI: SSE movie.updated
```

Every request is authenticated by a session cookie or an API key, then
checked against exactly one permission. See [15-permissions.md](15-permissions.md).

## Startup order

1. Read configuration.
2. Open SQLite and run migrations.
3. Build the Better Auth instance (it validates entities, not the database).
4. Recover in-flight downloads ([06-state-machines.md](06-state-machines.md)).
5. Start the scheduler and the HTTP server.

## Shutdown order

One cancellation token is created at startup and shared by the HTTP
server's signal handler, the scheduler and every SSE stream (issue #374).
On SIGTERM or Ctrl-C:

1. The token is cancelled and HTTP graceful shutdown begins at the same time.
2. SSE streams end, so idle connections do not hold the server open.
3. Scheduler loops wake from their sleep; a task run in flight is
   interrupted and recorded as `failed` (`Interrupted by shutdown.`),
   never left at `running`. No new run starts after this point; a
   run-now request answered in this window gets 503 `shutting_down`.
4. In-flight HTTP requests drain, then the HTTP server stops.
5. The scheduler's tracked loops and run-now executions are awaited for
   up to 10 seconds. Anything still alive after that is aborted (the
   wait for it to unwind is bounded again), and any row still at
   `running` is marked `failed` before the process exits, including a
   run that panicked or could not store its result on the clean path.
   The sweep is bounded too; a row it cannot reach is recovered by the
   startup sweep on the next boot. Work spawned directly by request
   handlers (search-on-add, the `*arr` compat commands) is not tracked
   here: it has no task row, and the runtime dropping the remaining
   tasks at exit is what stops it. The queued indexer limit counter
   writes are flushed before the runtime ends, so a restart keeps the
   last counts.
