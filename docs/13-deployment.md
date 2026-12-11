# 13 Deployment and operations

Status: reviewed (2026-12-06).

## docker-compose example

```yaml
services:
  unseenarr:
    image: ghcr.io/codexisphantom/unseenarr:latest
    environment:
      - PUID=1000
      - PGID=1000
      - TZ=Europe/Paris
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

The published ports bind `127.0.0.1` on purpose. Finish first setup at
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
the host to find the IDs for that user. Set the same values on Unseenarr
and SABnzbd. Keep the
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

Current behaviour: the binary does not read `UNSEENARR_TRUSTED_PROXIES`
yet, so `X-Forwarded-For` does not change the client address the app sees —
the audit log and the per-IP login rate limit record the proxy's address.
Forward `Host` unchanged either way.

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
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
    }

    # Server-sent events: never buffer, and allow long-lived connections.
    location /api/v1/events {
        proxy_pass http://127.0.0.1:7979;
        proxy_http_version 1.1;
        proxy_set_header Host $host;
        proxy_set_header Connection "";
        proxy_buffering off;
        proxy_read_timeout 86400s;
    }
}
```

### Proxy as a container

If the proxy runs as a container on the same compose network, it reaches
Unseenarr directly at `http://unseenarr:7979` and the published host port
is not needed at all. Keep the other published WebUI ports
(qBittorrent `8080`, SABnzbd `8081`) off the LAN and the WAN; proxying them
publicly needs your own authentication in front, which these examples do
not provide.

## Images

Published to two registries with the same tags (`latest`, `x.y.z`, `x.y`):

- GitHub Container Registry: `ghcr.io/codexisphantom/unseenarr`
- Docker Hub: `codexisphantom/unseenarr`

The image must contain the OpenSSL 3 and ICU 78 shared libraries: the
binary links both (ADR 0006).

The `Dockerfile` has three stages: frontend build (Node), binary build and
runtime (both Ubuntu 26.04, which ships these libraries). The image is about
180 MB. The entrypoint gives `/config` to `PUID:PGID`, applies `UMASK` and
starts `unseenarr` as that user. `docker-compose.example.yml` in the repository
root is the example above; use `build: .` in place of `image` to build from
source.

Docker is the only supported install for now. No plain binary download and
no systemd unit yet.

## Volumes

| Mount | Contents |
|---|---|
| `/config` | `unseenarr.db`, backups, logs, generated secret |
| `/data` | Downloads and library under one mount, so hardlinks work ([09-filesystem.md](09-filesystem.md)) |

## Upgrades and migrations

- Pull the new image and restart. Migrations run at startup.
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
Unimplemented compat endpoints log at `warn` with method and path.
Logs are also written to daily files in `/config/logs`, kept for
`logs.retention_days` (default 14). `system:logs` gives access to them in the
UI: `GET /api/v1/logs` returns the most recent lines with a level filter and
a text filter, and the page can download a file for a bug report. Files are
used instead of a memory buffer so that the lines before a crash or restart
are still there.

## Health

`GET /api/v1/health` returns 200 with version and database status. Public.
With a sub-path `UNSEENARR_BASE_URL` it also answers at that root path, while
every other route serves only under the prefix.

The Docker image declares it as `HEALTHCHECK` via `/healthcheck.sh`, which
derives the host and port from `UNSEENARR_BIND` (default `0.0.0.0:7979`; a
wildcard bind host is probed as `localhost`). A custom bind port or a sub-path
base URL therefore does not mark a correctly running container unhealthy.
Map the published port to the bind port when `UNSEENARR_BIND` changes.

## Backup and restore

- Online: `system:backup` creates a consistent SQLite backup with `VACUUM INTO`
  in `/config/backups/unseenarr-<timestamp>.db`. The System > Backups page
  creates one now, lists and downloads backups, and stages a restore. Backups
  run on a schedule (`tasks.backup_interval_hours`, default 24) and older ones
  are deleted beyond `backups.retention` (default 7). These two are editable on
  the page by `settings:manage`.
- Restore: choose a backup on the page. Unseenarr validates it and records the
  choice in `/config/backups/restore-pending.json`. On the next start it moves
  the live database and its WAL files into `/config/backups` as
  `unseenarr.db.before-restore-<timestamp>` (a safety copy), puts the backup in
  place of `unseenarr.db` before opening it, and removes the marker. A failed
  restore keeps the current database and renames the marker aside.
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
3. Keep automation off in Unseenarr (tasks disabled) while both run, so that
   only one app grabs releases.
4. Give Unseenarr its own qBittorrent category, or reuse Radarr's when Radarr is
   stopped.
5. Compare libraries. Then stop Radarr, enable tasks in Unseenarr, and point
   Seerr to Unseenarr with URL base `/radarr`.
6. Roll back: stop Unseenarr, start Radarr. Files were never moved.

## Decisions (2026-11-15)

- Port 7979 ([10-configuration.md](10-configuration.md)).
- Registries: Docker Hub and GitHub Container Registry.
- Non-Docker installs: not for now.
- Log access through `system:logs`: yes, in V1.

## Open questions

- Multi-arch images (amd64 and arm64) from the first release, or later.
