# 13 Deployment and operations

Status: reviewed (2026-12-06).

## docker-compose example

```yaml
services:
  unseenarr:
    # No image is published yet. Builds from the checkout root.
    build: .
    environment:
      - PUID=1000
      - PGID=1000
      # - UNSEENARR_BASE_URL=https://unseenarr.example.com
    volumes:
      - ./config/unseenarr:/config
      - /data:/data
    ports:
      # Localhost only until first setup is done; see "Reverse proxy" below.
      - "127.0.0.1:7979:7979"
    stop_grace_period: 30s
    restart: unless-stopped

  gluetun:
    # Pinned sidecar tags: bump deliberately, not on every `up`.
    image: qmcgaw/gluetun:v3.41.3
    cap_add: [NET_ADMIN]
    environment:
      - VPN_SERVICE_PROVIDER=...
    ports:
      - "127.0.0.1:8080:8080"   # qBittorrent WebUI, reached by Unseenarr
    restart: unless-stopped

  qbittorrent:
    image: lscr.io/linuxserver/qbittorrent:5.3.1_v2.1.3-ls492
    network_mode: "service:gluetun"
    environment:
      - PUID=1000
      - PGID=1000
      - WEBUI_PORT=8080
    volumes:
      - ./config/qbittorrent:/config
      - /data/torrents:/data/torrents
    restart: unless-stopped

  sabnzbd:
    image: lscr.io/linuxserver/sabnzbd:5.1.3-ls285
    environment:
      - PUID=1000
      - PGID=1000
      - TZ=Europe/Paris
    ports:
      # Localhost only: the SABnzbd WebUI relies on its API key by default.
      - "127.0.0.1:8081:8080"   # SABnzbd WebUI on host 8081; container/compose-network port 8080
    volumes:
      - ./config/sabnzbd:/config
      - /data/usenet:/data/usenet
    restart: unless-stopped
```

The Unseenarr service builds from the checkout root with `build: .`.
No image is published yet. Run `docker compose up -d --build` from that
root. The published ports bind `127.0.0.1` on purpose. Finish first setup at
`http://localhost:7979` before exposing the server anywhere else: while no
user exists, only the setup endpoint answers (see
[11-security.md](11-security.md), "Network exposure"). After setup, widen
the Unseenarr bind for LAN access or put a reverse proxy in front of it.
The qBittorrent and SABnzbd WebUIs stay on localhost: Unseenarr reaches
both over the compose network, and neither WebUI should be on the LAN or
the WAN as published here. Sidecar images are pinned to exact tags; bump
them deliberately and test before restarting the stack.

### SABnzbd (Usenet)

Open the SABnzbd WebUI at `http://localhost:8081` on the Docker host.
Inside the compose network it is port `8080`. The host port binds
`127.0.0.1` only: by default the WebUI is protected by the SABnzbd API key
alone, so do not publish it on the LAN or WAN. From another machine, use
SSH forwarding (`ssh -L 8081:localhost:8081`) or your own authenticated
reverse proxy.

Under Config > Folders, set Temporary Download Folder and Completed
Download Folder inside the shared mount, for example
`/data/usenet/incomplete` and `/data/usenet/complete`.

Unseenarr mounts the host `/data` at `/data`. SABnzbd mounts the host
`/data/usenet` at `/data/usenet`. Both containers therefore see the
completed folder at the same path, so you leave both paths in the remote
path mapping empty with this layout. SABnzbd config (including API key,
categories and folders) lives in `./config/sabnzbd:/config`. Fill in both
paths in the remote path mapping when the client sees the download folder
under another path than Unseenarr does. Leave both paths empty when the
paths match.

Set `PUID` and `PGID` to the IDs of a host user and group that can write
to the `/data` folders. The owner of `/data` is one choice. Run `id` on
the host to find the IDs for that user. Set the same values on Unseenarr,
qBittorrent and SABnzbd. All three write under `/data`. Keep the
incomplete, complete and library folders on the same host filesystem under
`/data`. Unseenarr imports Usenet downloads by move (see
[06-state-machines.md](06-state-machines.md) and
[09-filesystem.md](09-filesystem.md)), so the move stays a rename on one
filesystem.

Under Config > Categories, create the category the client will use, for
example `radarr`. Use the identical category name in Unseenarr.

Under Config > General, copy the API key. SABnzbd needs no
username/password.

Connect in Unseenarr under Settings > Download clients. Add a client. Enter
a name, such as `SABnzbd`, in Name. Set Client to `SABnzbd`. Set Address to
`http://sabnzbd:8080` and enter the API key in API key. Set Category as
above. Leave both paths in the remote path mapping empty for this layout.
Set Enabled on, Save, then Test.

### Seerr (Radarr server)

Seerr manages movies in Unseenarr through the Radarr-compatible API at
`/radarr/api/v3` ([14-compatibility.md](14-compatibility.md), section D).
The manual verification checklist for this flow is
[seerr-manual-test.md](seerr-manual-test.md).

1. Create a dedicated API key for Seerr. Sign in, open API keys from the
   user menu, and create a key named e.g. `Seerr` with exactly these
   permissions:

   | Permission | For |
   |---|---|
   | `settings:read` | The connection test (`system/status`) and the root folder list |
   | `profiles:read` | The quality profile list in the connection test |
   | `library:read` | Library scan, the lookup before every add, availability sync, the tag list |
   | `library:edit` | The tag Seerr creates per requester and renames, and re-monitoring a title already in the library |
   | `library:add` | Adding an approved request (`POST /movie`) |
   | `library:delete` | Removing a title from Seerr |
   | `search:run` | `MoviesSearch`, `MissingEpisodeSearch` and search-on-add. Without it the add still succeeds and the search is skipped with a `warn` log line |
   | `queue:read` | The download tracker (progress in Seerr) |

   The key is shown once; store it in Seerr, not in notes that get shared.
   It is a standing credential: a key holding `library:add` adds titles
   directly, because Seerr has already approved them on its side (the
   native request flow in ADR 0013 does not apply to compat adds). Keep it
   dedicated to Seerr and revoke it when Seerr no longer needs it. A key
   also never exceeds its owner's library scope. Owners who want every add
   approved inside Unseenarr must not give a long-lived key `library:add`;
   Seerr then cannot add at all.

2. Add a root folder in Unseenarr before adding the server in Seerr: Seerr
   offers the root folders and quality profiles Unseenarr reports, and an
   add needs one of each. On a fresh data volume the folder must exist on
   disk first (see [seerr-manual-test.md](seerr-manual-test.md) for the
   `mkdir` step in the test stack).

3. In Seerr, under Settings > Services > Radarr, add a server:

   | Field | Value |
   |---|---|
   | Hostname | Where Seerr can reach Unseenarr: the `unseenarr` service name when both run in one compose network, otherwise the host name or LAN address of the Docker host |
   | Port | `7979` inside the compose network (the published host port from another host) |
   | URL base | `/radarr` |
   | API key | The key from step 1 |
   | Default server (movies) | On, unless this entry is the second "4K" entry for the same Unseenarr; mark only one entry per kind as default |

   Leave SSL off for the plain compose-network address; turn it on only
   when the address is an https endpoint (for example behind the reverse
   proxy below). Click Test: Seerr reads the status, quality profiles,
   root folders and tags, and lists the profiles and folders it found.
   Then Save.

4. Give both apps a TMDB key. Seerr needs its own (General settings) to
   search and resolve titles; Unseenarr needs its own for the lookup
   Seerr performs before every add, unless the title is already in the
   library. In Unseenarr it is the TMDB setting, or the
   `UNSEENARR_SETTING_TMDB_API_KEY` environment override
   ([08-integrations.md](08-integrations.md)); there is no shared key.

The `?apikey=` log note: Seerr sends the API key as an `apikey` query
parameter on every Radarr and Sonarr request, which is why the compat API
accepts `?apikey=` ([11-security.md](11-security.md)). Unseenarr's own logs
never record it. The `warn` line for an unimplemented endpoint carries only
the method and path. But anything between Seerr and Unseenarr that logs full
URLs, above all a reverse proxy's access log, will capture the key.
Keep this traffic on localhost or a trusted LAN, configure the proxy to
log the path without the query string where it allows that, treat existing
logs that contain `/radarr` or `/sonarr` URLs as secret-bearing, and revoke
and re-create the key if such a log leaves the machine.

Expected limits are the known differences in
[14-compatibility.md](14-compatibility.md): Seerr sees the primary quality
profile of a movie or show, commands answer with `id: 0` and no polling
(progress comes through the queue), and searches and downloads still happen
in Unseenarr as usual.

### Seerr (Sonarr server)

Seerr manages shows in Unseenarr through the Sonarr-compatible API at
`/sonarr/api/v3` ([14-compatibility.md](14-compatibility.md), section D).
The TV manual verification checklist is in
[seerr-manual-test.md](seerr-manual-test.md), "Sonarr TV checklist".

1. Use the same dedicated API key and permission list as the Radarr server.
   The connection test uses `settings:read` and `profiles:read`, the library
   scan, lookup, availability sync and episode reads use `library:read`,
   `POST /series` uses `library:add`, tags and monitoring writes use
   `library:edit`, removals use `library:delete`, search on add and
   `MissingEpisodeSearch` use `search:run`, and the download tracker uses
   `queue:read`. Without `search:run` the add still succeeds and the search
   is skipped with one `warn` log line.

2. Add the show root folder in Unseenarr before adding the server in Seerr.
   In the manual test stack, create `/data/shows` alongside `/data/movies`
   with the `mkdir` command in [seerr-manual-test.md](seerr-manual-test.md).

3. In Seerr, under Settings > Services > Sonarr, add a server:

   | Field | Value |
   |---|---|
   | Hostname | Where Seerr can reach Unseenarr: the `unseenarr` service name when both run in one compose network, otherwise the host name or LAN address of the Docker host |
   | Port | `7979` inside the compose network (the published host port from another host) |
   | URL base | `/sonarr` |
   | API key | The key from step 1 |
   | Default server (TV) | On, unless this entry is the second TV entry for the same Unseenarr; mark only one entry per kind as default |

   Leave SSL off for the plain compose-network address; turn it on only when
   the address is an https endpoint. Click Test: Seerr reads the status,
   quality profiles, language profiles, root folders and tags. The status
   answers `appName: "Sonarr"` and `urlBase: "/sonarr"`; `GET /languageprofile`
   answers `200` with an empty list `[]`, not `501`. Seerr lists the show
   profiles and folders it found. Then Save.

4. The TV lookup uses the TMDB key from the Radarr server setup by TVDB id.
   A TVDB key is an optional fallback when TMDB does not know the show. Set
   it in Unseenarr or pass `UNSEENARR_SETTING_TVDB_API_KEY`.

## Reverse proxy

Finish first setup on `http://localhost:7979` before putting a proxy in
front (see the compose example above). Then set the public URL and restart
the container:

```yaml
      - UNSEENARR_BASE_URL=https://unseenarr.example.com
```

`UNSEENARR_BASE_URL` gives secure cookies over https and the origin the
CSRF check compares against (see [10-configuration.md](10-configuration.md)
and [11-security.md](11-security.md)). Use a subdomain. A sub-path such as
`https://unseenarr.example.com/unseenarr` also works: the app serves under
the base URL path, so the proxy must forward the full prefix without
stripping it.

`UNSEENARR_TRUSTED_PROXIES` lists the proxies whose `X-Forwarded-For`
header the app trusts, as comma-separated CIDRs. When the connecting peer
is in the list, the client address is the rightmost untrusted entry of the
header. The audit log and the per-IP login rate limit use that address.
When the peer is not in the list, the header is ignored and the peer
address stands. Forward `Host` unchanged either way. See
[10-configuration.md](10-configuration.md).

### Caddy

With the example compose file (Unseenarr published on the host at
`127.0.0.1:7979`), the whole site is Caddy's automatic https plus one line.
Caddy streams server-sent events without buffering, so `/api/v1/events`
needs no extra configuration:

```text
unseenarr.example.com {
	reverse_proxy 127.0.0.1:7979
}
```

### nginx

```nginx
server {
    listen 443 ssl;
    server_name unseenarr.example.com;

    # ssl_certificate and ssl_certificate_key come from your certbot setup.

    location / {
        proxy_pass http://127.0.0.1:7979;
        proxy_http_version 1.1;
        # $http_host keeps a port that is not the default.
        proxy_set_header Host $http_host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
    }

    # Server-sent events: never buffer, and allow long-lived connections.
    # The regex matches /api/v1/events and AI chat streams at the root and
    # under a sub-path.
    location ~ ^(/.*)?/api/v1/(events|ai/threads/[^/]+/stream)$ {
        proxy_pass http://127.0.0.1:7979;
        proxy_http_version 1.1;
        proxy_set_header Host $http_host;
        proxy_set_header Connection "";
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_buffering off;
        proxy_read_timeout 86400s;
    }
}
```

The regex location matches `/api/v1/events` and
`/api/v1/ai/threads/{id}/stream` at the root and under a sub-path such as
`/unseenarr/api/v1/events` or `/unseenarr/api/v1/ai/threads/1/stream`.
`$http_host` keeps a port that is not the default in the `Host` header.

### Proxy as a container

If the proxy runs as a container on the same compose network, it reaches
Unseenarr directly at `http://unseenarr:7979` and the published host port
is not needed at all. Keep the other published WebUI ports
(qBittorrent `8080`, SABnzbd `8081`) off the LAN and the WAN; proxying them
publicly needs your own authentication in front, which these examples do
not provide.

## Images

No Unseenarr image is published yet, so there are no pullable tags. The
example compose file builds from source with `build: .`; see
[user-guide.md](user-guide.md), "Install with Docker Compose".

The release workflow (`.github/workflows/release.yml`) pushes to two
registries when a version tag is published:

- GitHub Container Registry: `ghcr.io/codexisphantom/unseenarr`
- Docker Hub: `codexisphantom/unseenarr`

A published tag is a multi-arch image index with `linux/amd64` and
`linux/arm64` variants under the same tag. A host pulls the variant for its
platform from that tag: amd64 on an x86 host, arm64 on an ARM host such as
a Raspberry Pi or an ARM NAS. Tags come from the version tag pushed; a
prerelease gets only its own version tag. Nothing can be pulled until the
first release succeeds.

The image must contain the OpenSSL 3 and ICU 78 shared libraries: the
binary links both (ADR 0006).

A version tag must match the `version` in `[workspace.package]` of
`Cargo.toml`. The workflow compares them before the build and stops on a
mismatch. It then builds both platforms in one multi-platform build and
pushes the image index by digest to GHCR with no tags. The build attaches
an SBOM and a provenance attestation to the image index and passes the
current date as `APT_REFRESH`, so the runtime package layer rebuilds
instead of reusing cached packages.

The workflow scans each platform image by its own digest with Trivy
(scanning the index alone would cover only the scanner's platform) and
fails the release on a fixable HIGH or CRITICAL advisory. Only after both
scans pass does it add the release tags to GHCR and Docker Hub with one
`docker buildx imagetools create` call per registry, copying the same
index, attestations and digest to both registries. Each call is retried up
to three times. It checks that both registries hold that digest and that
the index lists both platforms, then signs the index digest and both
platform digests with cosign in both registries. Signing is keyless, so no
signing key sits in repository secrets.

A failed scan adds no tag in either registry. The untagged image index and
its platform images stay in GHCR and can be pulled by digest
(`ghcr.io/codexisphantom/unseenarr@sha256:...`). To remove them, delete the
untagged package versions for that digest in the package settings on
GitHub or through the package versions API.

If the tag step fails, tags already created stay live. The step prints the
tags created in earlier calls and the tags requested in the failed
registry; some of the requested tags may also be present. Delete those
tags by hand before rerunning the release: remove the package version that
carries them in the GitHub package settings for GHCR, and delete each tag
from the Tags tab of the Docker Hub repository or with
`DELETE /v2/repositories/<namespace>/<repository>/tags/<tag>/` in the
Docker Hub API. The workflow never deletes published tags.

The `Dockerfile` has three stages: frontend build (Bun), binary build and
runtime (both Ubuntu 26.04, which ships these libraries). The image is about
180 MB. The entrypoint gives `/config` to `PUID:PGID`, applies `UMASK` and
starts `unseenarr` as that user. `docker-compose.example.yml` in the repository
root is the example above. It uses `build: .`, so it builds from source
until a release image is published; run it from the checkout root.

Docker is the only supported install for now. No plain binary download and
no systemd unit yet.

## Volumes

| Mount | Contents |
|---|---|
| `/config` | `unseenarr.db` (SQLite in WAL mode with foreign keys on), backups, logs, generated secret |
| `/data` | Downloads and library under one mount, so hardlinks work ([09-filesystem.md](09-filesystem.md)) |

## Upgrades and migrations

- Update the checkout and rebuild with `docker compose up -d --build`, or
  pull a published image and restart once one exists. Migrations run at
  startup.
- Before pending migrations run on an existing database, Unseenarr copies it
  with `VACUUM INTO` to
  `/config/backups/pre-migration-<schema-version>-<timestamp>.db`, where
  `<schema-version>` is the number of migrations the database has applied
  (the version it is leaving). A fresh database gets no copy. If the copy
  cannot be written, the migration does not run.
- The schema version of a database or backup is the set of migrations
  recorded in its `seaql_migrations` table, inside the file itself, so it
  survives being copied by hand. A newer schema version than the running
  build supports is newer than its migration list.
- Downgrades are not supported: a build refuses to start on a database
  whose recorded schema version is newer than it supports. Restore the
  pre-migration backup instead (see Backup and restore).
- If a migration fails, the process exits with a clear error and does not serve.

## Logging

Structured logs on stdout (`UNSEENARR_LOG_FORMAT`). Secrets are never logged.
Every request except the SSE stream logs one completion line: `info` below a
5xx, `error` for a 5xx, and `debug` for the health probe, which runs often.
A 4xx stays at `info` so a client error never reads as a server fault. The
line carries the correlation id `request_id`,
the method, the path, the status and `duration_ms`. The id is returned in
the `x-request-id` response header, and an inbound `x-request-id` is reused
when it is 1 to 128 characters from `A-Z`, `a-z`, `0-9`, `-`, `_`, `.` or
`:`, so a reverse proxy or a client can choose the id and find the matching
lines. The completion line logs the path, never the query string: it may
carry an API key in `?apikey=` ([11-security.md](11-security.md)).

That is the whole tracing surface. There is no distributed tracing collector
and no exported span: a bug report needs the correlation id plus the logs.
Set `UNSEENARR_LOG_FORMAT=json` (the files in `/config/logs` are JSONL in
either case) to filter by `request_id`, `task` or `level` in a log viewer.
Unimplemented compat endpoints log at `warn` with method and path.
Logs are also written to daily files in `/config/logs`, kept for
`logs.retention_days` (default 14). Expired files are pruned at startup
and once a day after that in the `logs.prune` task, so a long-running
instance does not need a restart to prune. `system:logs` gives access to
them in the UI: `GET /api/v1/logs` returns the most recent lines with a
level filter and a text filter, and the page can download a file for a
bug report. Files are used instead of a memory buffer so that the lines
before a crash or restart are still there.

`logs.retention_days` is editable at `GET` and `PUT
/api/v1/settings/logs` (`settings:read` and `settings:manage`). Saving
it prunes with the new window at once. Audit log and history retention
work the same way at `/api/v1/settings/retention`: both default to `0`,
which keeps every row, and a value above zero prunes rows older than
that many days daily and on change.

## Health

`GET /api/v1/health` returns 200 when the database answers and 503 when the
ping fails. It is public. With a sub-path `UNSEENARR_BASE_URL` it also
answers at that root path, while every other route serves only under the
prefix. The endpoint is meant for an orchestrator, not for alerting on the
application itself; use [Metrics](#metrics) for that.

The body carries:

| Field | Meaning |
|---|---|
| `version` | Version of the running binary |
| `status` | `ok` for 200, `error` for 503; mirrors `database` |
| `database` | `ok` when the ping answered, `error` otherwise |
| `databaseLatencyMs` | Ping duration in milliseconds; `null` when it failed |
| `startedAt` | UTC ISO 8601 timestamp of process start; it changes on restart |
| `uptimeSeconds` | Seconds since `startedAt` |
| `tasks` | Rows of the task table by last status: `registered`, `running`, `ok`, `failed`; `null` when the table cannot be read |
| `scheduler` | `running` when the background scheduler is attached, `unavailable` otherwise (tests, a library build) |

The task counts and the scheduler field are informational: a state built
without a scheduler is still a healthy HTTP server, so the status code does
not depend on them. A failed read of the task table logs a warning and
leaves `tasks` null.

The Docker image declares the endpoint as `HEALTHCHECK` via `/healthcheck.sh`,
which derives the host and port from `UNSEENARR_BIND` (default `0.0.0.0:7979`; a
wildcard bind host is probed as `localhost`). A custom bind port or a sub-path
base URL therefore does not mark a correctly running container unhealthy.
Map the published port to the bind port when `UNSEENARR_BIND` changes.

## Metrics

`GET /api/v1/metrics` serves the Prometheus text exposition format
(`text/plain; version=0.0.4`) to a caller holding `system:metrics`. A session
cookie works, and so does an API key, including the `?apikey=` query
parameter a scraper can send ([15-permissions.md](15-permissions.md)).

| Metric | Type | Labels | Meaning |
|---|---|---|---|
| `unseenarr_build_info` | gauge | `version` | Constant `1`, carrying the running version |
| `unseenarr_database_up` | gauge | — | `1` when the ping of this scrape answered, `0` otherwise |
| `unseenarr_uptime_seconds` | gauge | — | Seconds since the process started |
| `unseenarr_http_requests_in_flight` | gauge | — | Requests whose handler is running right now; a scrape sees itself |
| `unseenarr_http_requests_total` | counter | `method`, `status` | Requests served. `method` is one of `GET`, `POST`, `PUT`, `PATCH`, `DELETE`, `HEAD`, `OPTIONS` or `OTHER` |
| `unseenarr_http_request_duration_seconds` | histogram | — | Request latency, buckets from 5 ms to 10 s plus `+Inf` |
| `unseenarr_task_runs_total` | counter | `task`, `outcome` | Scheduled task runs, manual "run now" included; `outcome` is `ok` or `failed`, and a panic counts as failed |
| `unseenarr_task_run_duration_seconds` | histogram | — | Task run duration, same buckets |
| `unseenarr_queue_depth` | gauge | — | Downloads still in progress; `imported`, `failed` and `removed` are excluded |
| `unseenarr_downloads_by_state` | gauge | `state` | Download rows per state, terminal states included |
| `unseenarr_indexer_requests_total` | gauge | `kind`, `outcome` | Indexer history rows. `kind` is one of `search`, `rss`, `grab`, `login` or `caps`, and `outcome` is `ok` or `failed` |
| `unseenarr_indexer_grabs_imported_total` | gauge | — | Grabs that ended in an import, across indexers |

An actual SSE response (`text/event-stream`) is left out of the request
counter and histogram: its connection lifetime is not request latency.
Failed requests to `/api/v1/events` (a 401, for example) are counted and
logged like any other request. Labels are deliberately bounded (no ids,
paths or titles), so a scrape cannot blow up the series count; the latency
histograms are global, not per route.

The registry is in the process and resets on restart. A counter is therefore
only comparable with itself since the last start; alert on `rate()` or
`increase()`, never on an absolute counter value. The two indexer metrics
are gauges, not counters: they read retained database rows on each scrape, so
pruning indexer history or downloads lowers them. Do not use `increase()` on
them. Each scrape pings the database and reads queue and indexer counts. If the ping or count query fails after authentication, the
scrape still returns the in-memory metrics and `unseenarr_database_up`; queue
and indexer metric samples are omitted until counts can be read again. Authentication itself reads the database, so during a full
outage the scrape fails and Prometheus records `up == 0` rather than receiving
`unseenarr_database_up 0`; alert on both.

Scrape it with Prometheus (or any compatible agent):

```yaml
scrape_configs:
  - job_name: unseenarr
    metrics_path: /api/v1/metrics
    params:
      apikey: ["<an API key holding system:metrics>"]
    static_configs:
      - targets: ["unseenarr:7979"]
```

With a sub-path `UNSEENARR_BASE_URL`, prefix `metrics_path` with it.
`?apikey=` is convenient for scrapers that cannot send a header, but reverse
proxy access logs may record full URLs; use `X-Api-Key` when the scraper
supports headers and keep scrape traffic on a trusted network
([11-security.md](11-security.md)). Example rules that cover what logs alone
could not alert on:

```yaml
groups:
  - name: unseenarr
    rules:
      - alert: UnseenarrDatabaseDown
        expr: up == 0 or unseenarr_database_up == 0
        for: 2m
      - alert: UnseenarrTaskFailing
        expr: increase(unseenarr_task_runs_total{outcome="failed"}[1h]) > 0
      - alert: UnseenarrImportStuck
        expr: unseenarr_downloads_by_state{state="importing"} > 0
        for: 1h
      - alert: UnseenarrLatency
        expr: histogram_quantile(0.95, sum(rate(unseenarr_http_request_duration_seconds_bucket[5m])) by (le)) > 2
        for: 10m
```

## Backup and restore

- Online: `system:backup` creates a consistent SQLite backup with `VACUUM INTO`
  in `/config/backups/unseenarr-<timestamp>.db`. The System > Backups page
  creates one now, lists and downloads backups, and stages a restore. Backups
  run on a schedule (`tasks.backup_interval_hours`, default 24) and older ones
  are deleted beyond `backups.retention` (default 7). These two are editable on
  the page by `settings:manage`.
- Restore: choose a backup on the page. Unseenarr validates it and records the
  choice in `/config/backups/restore-pending.json`. On the next start it copies
  the backup to a temporary file, checks it, and records the safety-copy stamp
  in `/config/backups/restore-pending.applying`. It moves the live database and
  its `-wal`, `-shm` and `-journal` files into `/config/backups` as
  `unseenarr.db.before-restore-<timestamp>` (a safety copy), puts the checked
  copy in place of `unseenarr.db` before opening it, and removes the marker. A
  restore that fails with the live database intact keeps the current database
  and renames the marker aside. An interrupted restore is completed or undone
  on the next start, so the live database is the old or the restored copy with
  its sidecars, and a partial staged copy is discarded. When a failed step
  cannot put the live database back, the marker stays in place, startup stops,
  and the next start resumes the recovery.
- A backup whose recorded schema version is newer than the running build
  supports is not supported: downgrades are not supported. Staging a restore
  of one is refused, applying a staged one at the next start is refused and
  keeps the current database, and an older-schema backup restores normally
  (its pending migrations, and their pre-migration copy, run at that start).
- The `pre-migration-*` and `unseenarr.db.before-restore-*` copies are not
  listed on the Backups page and are not pruned by retention; they are for
  hand recovery. To restore one by hand: stop the container, replace
  `/config/unseenarr.db` with the copy, and delete any
  `unseenarr.db-wal`, `unseenarr.db-shm` and `unseenarr.db-journal` beside it
  (they belong to the replaced database). Delete the copies by hand once the
  restore is verified.
- A backup holds the encrypted integration secrets. Restore it on an instance
  with the same generated secret file, otherwise those secrets must be entered
  again.
- Manual: stop the container and copy `/config`.

## Running next to an existing Radarr, then switching

1. Start Unseenarr with the same `/data` mount as Radarr.
2. Run "Import from Radarr". Unseenarr reads Radarr's API and adopts the files
   in place. Radarr is not modified.
3. Turn on Pause automatic searches and RSS under Settings, Automation in
   Unseenarr while both run, so that only one app grabs releases.
4. Give Unseenarr its own qBittorrent category, or reuse Radarr's when Radarr is
   stopped.
5. Compare libraries. Then stop Radarr, turn the pause off in Unseenarr, and
   point Seerr to Unseenarr with URL base `/radarr` (see "Seerr (Radarr server)"
   above).
6. Roll back: stop Unseenarr, start Radarr. Files were never moved.

## Decisions (2026-11-15)

- Port 7979 ([10-configuration.md](10-configuration.md)).
- Release signing: cosign keyless signatures on the image index digest
  and both platform image digests in both registries, with SBOM and
  provenance attestations from the build. The scan of both platform
  images runs before tagging and signing and can stop a release.
- Registries: Docker Hub and GitHub Container Registry.
- Non-Docker installs: not for now.
- Log access through `system:logs`: yes, in V1.
