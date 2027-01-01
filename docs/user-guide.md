# User guide

This guide takes a new install from the compose file to a first movie in the
library. It covers first setup, migration from Radarr and Sonarr, Seerr,
users and roles, API keys, notifications, two-factor authentication,
backups, reverse proxies, and troubleshooting.

Unseenarr is pre-release software. It runs in Docker only for now. There is
no plain binary download and no systemd unit.

Unseenarr does not download files itself and does not play media. A download
client such as qBittorrent or SABnzbd stays a separate service. Unseenarr
searches indexers, sends releases to the download client, and imports
completed downloads into the library.

The design documents under `docs/` are written for contributors. This guide
is the operator path. Where a section needs the full detail, it links to
the design document that owns the topic.

## Before you start

You need:

- Docker with the Compose plugin.
- Git, to clone the repository.
- Network access, a few GB of disk space, and a few GB of RAM for the
  first source build.
- Disk space for downloads and the library. Keep both under one folder,
  `/data` in the example compose file, so imports can hardlink instead of
  copying. See [09-filesystem.md](09-filesystem.md).
- A TMDB API key under your own account. Unseenarr ships no shared key.
  Lookups fail with `409 tmdb_not_configured` until you enter one.
- An indexer account, for example a Torznab or Newznab feed, or Prowlarr
  in front of your indexers.
- A download client. The example stack runs qBittorrent behind a Gluetun
  VPN container, and SABnzbd for Usenet.
- Optional: Seerr, a TVDB API key if you add shows, and a reverse proxy
  domain if you publish Unseenarr outside your LAN.

## Install with Docker Compose

Unseenarr has no published image yet, so the example builds from source.
Clone the repository, then copy the example to `docker-compose.yml` in the
checkout root and adjust it:

```bash
git clone https://github.com/CodexisPhantom/unseenarr.git
cd unseenarr
cp docker-compose.example.yml docker-compose.yml
```

1. Set `PUID` and `PGID` on the Unseenarr, qBittorrent, and SABnzbd
   services to a host user and group that can write to your `/data`
   folders. All three write under `/data`. Run `id` on the host to find
   your IDs. The example uses `1000`.
2. Set `TZ` on the SABnzbd service to your time zone. Unseenarr records
   timestamps and log file dates in UTC and does not use `TZ`.
3. Set `VPN_SERVICE_PROVIDER` on the Gluetun service. The Gluetun wiki for
   your provider has the values it needs.
4. Create the folders Unseenarr will write to, owned by that user and
   group. For the layout below:

   ```bash
   sudo mkdir -p /data/movies /data/torrents /data/usenet
   sudo chown -R 1000:1000 /data
   ```

   Replace `1000:1000` with your `PUID` and `PGID`. A root-owned `/data`
   volume stops the app user from writing to root folders and downloads.

5. Start the stack:

   ```bash
   docker compose up -d --build
   ```

Run the commands from the checkout root. The `build: .` line on the
Unseenarr service uses that directory as the build context. The first build
compiles the frontend and the Rust binary, so it takes several minutes and
needs network access, a few GB of disk space, and a few GB of RAM. Later
starts reuse the image. Run `docker compose up -d --build` again after you
pull changes to the checkout.

No prebuilt image is published yet. When a release image is published,
[13-deployment.md](13-deployment.md) records its registry path and tags.
Until then, the example and this guide build from source.

Publish ports bind `127.0.0.1` on purpose. Unseenarr answers at
`http://localhost:7979`, qBittorrent at `http://localhost:8080`, and
SABnzbd at `http://localhost:8081` on the Docker host only. Finish first
setup before you widen any bind or put a proxy in front. While no user
exists, only the setup page, the health check, and static files answer.
Everything else returns 503 with the code `setup_required`.

The qBittorrent and SABnzbd web interfaces stay on localhost. Unseenarr
reaches both over the compose network and needs no published port for
them. Do not publish either web interface on the LAN or the WAN as the
compose file leaves them. SABnzbd's web interface is protected by its API
key alone by default.

If you run your download clients somewhere else, you can delete the
Gluetun, qBittorrent, and SABnzbd services and point Unseenarr at the
clients you have. Keep qBittorrent in Gluetun's network if you keep both
services.

### SABnzbd folders and category

Open the SABnzbd web interface at `http://localhost:8081` on the Docker
host. Under Config, Folders, set the temporary and completed download
folders inside the shared mount, for example `/data/usenet/incomplete`
and `/data/usenet/complete`. Keep incomplete, complete, and library
folders on the same host filesystem, so the import move stays a rename.

Under Config, Categories, create the category Unseenarr will use, for
example `radarr`. Use the identical name in Unseenarr. Under Config,
General, copy the API key. SABnzbd needs no username or password.

## First run

Open `http://localhost:7979` on the Docker host. The setup page asks for a
name, an email address, and a password of at least 10 characters. It
creates the first account with the Owner role and signs you in. The Owner
can do everything, including creating other users.

After setup the setup endpoint returns 409 for good. Public sign-up never
exists. Only a user with `users:manage` creates accounts. See
[15-permissions.md](15-permissions.md).

## Set up the basics

Do these steps in order. The first movie flow below needs all of them.

### TMDB key

1. In Settings, in the TMDB section, paste your TMDB API key and save.
   A value that starts with `eyJ` is a v4 read access token and goes out
   as a Bearer token. Any other value is a v3 key.
2. Optionally set the TMDB language. The default is `en-US`.

You can also supply the key as the environment variable
`UNSEENARR_SETTING_TMDB_API_KEY`. Environment overrides are covered in
[Environment overrides for settings](#environment-overrides-for-settings).

If you add TV shows, enter a TVDB API key in the TVDB section of Settings
as well. The lookup order is TMDB first, then TVDB. See
[08-integrations.md](08-integrations.md).

### Root folders

A root folder is a folder on disk that holds finished media. Add one per
library location under Settings, Root folders. The folder must exist on
disk first, be a directory, and be writable by the app user. A failed
check gives a 422 on the path field. A folder inside another root folder,
or one that contains another root folder, gives a 422 on the path field.
The same folder twice gives a 409.

For the compose layout, add `/data/movies`. Every root folder belongs to
one library. A fresh install has one library, `Default`. You create more
libraries under Settings, Libraries, when you want per-library access
scopes. The Request limits button on each library sets the open-request
limit and expiry for that library and overrides the global values under
Settings, Requests. See [Users, roles and API keys](#users-roles-and-api-keys).

### Quality profiles

A fresh install seeds Radarr's default movie profiles and one default TV
profile named `Any`. You can add a movie without creating a profile.
Edit profiles later under Settings, Profiles, and apply TRaSH guide items
under Settings, TRaSH guides.

### Download client

Under Settings, Download clients, add qBittorrent:

1. Finish the qBittorrent web interface setup first, at
   `http://localhost:8080` on the Docker host.
2. In Unseenarr, set Address to `http://gluetun:8080`. qBittorrent shares
   the Gluetun container's network in the example stack, so no `qbittorrent`
   host name exists on the compose network. With your own stack, use the
   host name your client answers on.
3. Enter the qBittorrent username and password, or an API key on
   qBittorrent 5.2 or later. An API key wins when both are set.
4. Set Category. Unseenarr finds its own torrents by this category and
   creates the category in qBittorrent when it is missing. Radarr uses
   `radarr`. Use a name Radarr is not using while both apps run.
5. Leave both remote path mapping fields empty when Unseenarr and the
   client see the download folder at the same path. Fill in both paths
   when the paths differ.
6. Turn Enabled on, save, then Test.

For SABnzbd, set Address to `http://sabnzbd:8080`, enter the API key from
the SABnzbd web interface, set the same category you created in SABnzbd,
and leave both path mapping fields empty for the compose layout. Save,
then Test.

### Indexer

Under Settings, Indexers, add an indexer:

- Torznab: the feed URL and API key. A Prowlarr feed looks like
  `http://prowlarr:9696/1/api`, with Prowlarr's API key.
- Newznab: the feed URL and API key, for Usenet indexers.

Set the movie categories, such as 2000, and the TV categories, such as
5000. Empty TV categories use the movie categories for shows. Tags limit
the indexer to movies and shows that share a tag. Each indexer has separate
RSS sync, automatic search and interactive search switches; turn one off to
keep that indexer out of that flow. The overall Enabled switch stops all
use. Save, then Test. The test reads the indexer's capabilities and one
result feed. A failed test means the URL, the key, or the feed kind is
wrong.

Indexer traffic can go through a named proxy. Add proxies under Settings,
Proxies, or with `/api/v1/proxies`. A proxy takes an HTTP, HTTPS, SOCKS4,
SOCKS5 or SOCKS5h URL with optional credentials and a switch to skip local
addresses. Each indexer picks one proxy, or No proxy, in the indexer form;
the API field is `proxyId`. The proxy applies to indexer traffic only, never
to TMDB, download clients or import sources. A proxy that cannot be used
fails its indexers and never falls back to a direct connection. Removing a
proxy that indexers use asks where their requests should go; the API delete
takes `replacementProxyId`. See [08-integrations.md](08-integrations.md).

## Add your first movie

1. Open Add in the sidebar. Search by title. Results come from TMDB, so
   this needs the TMDB key.
2. Pick the title. In the add dialog, choose a root folder and a quality
   profile. Leave monitored on. Turn on Search when added if you want
   an immediate search. Press Add movie.
3. Open the movie from Library. Press Search. The search dialog lists
   releases from your indexers with a score for each one. Press Grab on a
   release to send it to the download client. Searching needs
   `search:run`. Grabbing needs `release:grab`.

Open Search in the sidebar to search every indexer by text, category and
indexer without picking a movie or show first. Results stream in as each
indexer answers, with its error when one fails. Sort or filter by size, age,
seeders and indexer. Press Grab for a matched library movie or show to import
the result normally. Press Grab on an unmatched result to send it to a
download client under the `unseenarr-search` category, which the importer
never reads; that needs `queue:manage`.
4. Watch progress under Activity. Unseenarr polls the download client and
   tracks only torrents and jobs in the client's category.
5. When the download completes, Unseenarr imports it into the root
   folder. The file shows on the movie page. Sidecar subtitle files that
   came with the download are imported with it.

A monitored movie with no file is also searched by the scheduled missing
search, once a day by default. Settings under
`tasks.missing_search_interval_hours` control that interval. See
[10-configuration.md](10-configuration.md).

Naming templates live under Settings, Naming. The defaults match
Radarr's. Rename a movie to the file template on import is off by default,
so existing files keep their names until you turn it on. A template change
never renames existing files. Open a movie or show and press Rename to
preview every old and new path and then apply the templates. Subtitles and
side files move with their video. The Move button moves the folder to
another root folder of the same kind, needs `library:edit` in both
libraries, and refuses an existing destination. See
[09-filesystem.md](09-filesystem.md).

If the search finds nothing, or the grab fails, work through
[Troubleshooting](#troubleshooting).

## TV shows in brief

Shows follow the same shape as movies. Add a show from the Add page with
the TV shows button, or adopt a folder from disk under Import, TV shows.
Turn on Search when added in the add dialog to search the monitored, aired
episodes at once. The search runs in the background and respects the
missing-search run limit and delay. It needs `search:run` in the show's
library. The seeded `Any` profile allows every TV quality. Enter a TVDB key
under Settings if TMDB lookups miss titles you add. Seerr talks to shows
through the `/sonarr` compatibility base. See
[Migrate from Sonarr](#migrate-from-sonarr) and [Seerr setup](#seerr-setup).

## Migrate from Radarr

There are two paths. Adopt folders from disk needs no running Radarr.
Import from a running Radarr also brings over profiles, tags, indexers,
and download clients.

### Adopt a Radarr folder from disk

1. Start Unseenarr with the same `/data` mount Radarr uses.
2. Add the movie root folder under Settings, Root folders.
3. Open Import, pick the root folder, and press Scan. Unseenarr reads each
   movie folder, matches it on TMDB, and lists the proposed match and
   main file. Only confident matches start selected. Fix a match with
   Find match or Change match. Clear a checkbox to skip a folder.
4. Choose one quality profile and a monitored state for all adopted
   movies, then confirm. Adoption never moves, renames, or deletes a
   file. The result shows counts of adopted, failed, and left-out folders.

### Import from a running Radarr

The page is `/import/radarr`. It needs `import:run`, and `settings:manage` to
add root folders that Unseenarr does not have yet.

1. Keep Radarr running. In Radarr, copy the API key from Settings,
   General.
2. On the import page, enter a name, the Radarr URL such as
   `http://radarr:7878`, and the API key. Press Test connection. The page
   shows the app name, instance name, and version Radarr reports.
3. Pick the resource groups to import: root folders, quality profiles,
   custom formats, tags, collections, movies, indexers, and download
   clients. All groups start selected.
4. Optional: set a target quality profile. Every movie from this source
   then gets that profile, and the source's own profiles are not
   imported. Optional: map a remote path prefix to a local path prefix
   when the two apps see the library at different paths. Optional: apply
   the source's quality definitions to the global size limits.
5. Press Save source, then press Preview on the source row. A preview
   counts everything a run would do without writing. Read the report, fix
   problems, then press Run import.

A source keeps a map of what it already imported. Running it again
creates nothing twice, so a failed run is safe to repeat after you fix
the cause. Import is read-only against Radarr. Radarr is not modified.
Use Edit on a saved source to change its name, URL, API key, resource
groups, target quality profile, path mapping or quality size setting
without adding it again.

Radarr masks secret fields in its indexer and download client lists.
Imported indexers arrive disabled. Enter their keys again under Settings,
Indexers, then enable them. Imported download clients are qBittorrent
only, and the password must be entered again. A movie that exists in two
Radarr instances merges by TMDB id into one movie with one profile per
instance. The first source in the order on the page provides the primary
profile. See [14-compatibility.md](14-compatibility.md), section C.

### Run both apps, then switch

1. Start Unseenarr with the same `/data` mount as Radarr.
2. Import from Radarr, or adopt the folders from disk.
3. Under Settings, Automation, turn on Pause automatic searches and RSS while
   both apps run. Unseenarr then skips the missing-search task, RSS sync, search
   on add, failed-download retries and compat search commands, so only Radarr
   grabs releases. Manual searches in Unseenarr still work.
4. Give Unseenarr its own qBittorrent category, or reuse Radarr's category
   only after you stop Radarr.
5. Compare the libraries. Then stop Radarr, turn the pause off under
   Settings, Automation, and point Seerr at Unseenarr. See
   [Seerr setup](#seerr-setup).
6. Roll back any time before the switch by stopping Unseenarr and
   starting Radarr. Adoption never moved a file.

## Migrate from Sonarr

There are two paths, like Radarr. Adopt folders from disk needs no running
Sonarr. Import from a running Sonarr also brings over show quality profiles,
tags, series with episodes and episode files, indexers, and download clients.

### Adopt a show folder from disk

1. Start Unseenarr with the same `/data` mount Sonarr uses.
2. Add the show root folder under Settings, Root folders.
3. Open Import, switch to TV shows, pick the root folder, and press Scan.
   Unseenarr reads each show folder, matches it on TMDB or TVDB, and lists
   the proposed match and the episodes each file covers. Only confident
   matches start selected. Fix a match with Find match or Change match.
   Clear a checkbox to skip a folder.
4. Choose a show Quality profile, set Monitored, Episodes and New items for
   all adopted shows, then press Adopt (the button shows how many shows are
   selected). Choosing a profile needs `profiles:read`; without it the page
   hides the picker and the adopted shows get the default show profile. The
   chosen profile becomes the primary profile of each adopted show. Adoption
   never moves, renames, or deletes a file. Files that match no episode are
   listed and are not stored.

### Import from a running Sonarr

The page is `/import/sonarr`. It needs `import:run`, and `settings:manage` to
add root folders that Unseenarr does not have yet.

1. Keep Sonarr running. In Sonarr, copy the API key from Settings, General.
2. On the import page, enter a name, the Sonarr URL such as
   `http://sonarr:8989`, and the API key. Press Test connection. The page
   shows the app name, instance name, and version Sonarr reports.
3. Pick the resource groups to import: root folders, quality profiles, tags,
   series with their episodes and files, indexers, and download clients. All
   groups start selected. Custom formats and quality definitions are not
   imported from Sonarr.
4. Optional: set a target quality profile, and map a remote path prefix to a
   local path prefix when the two apps see the library at different paths.
5. Press Save source, then press Preview on the source row. A preview
   counts everything a run would do without writing. Read the report, fix
   problems, then press Run import.

Import is read-only against Sonarr. A source keeps a map of what it already
imported, so a failed run is safe to repeat. Imported indexers arrive
disabled, and imported download clients are qBittorrent only with their
password entered again. A show in two Sonarr instances merges into one show
with one profile per instance; the first source in the page order provides
the primary profile. See [14-compatibility.md](14-compatibility.md), section C.
A show imported from Sonarr keeps TVDB numbering when Sonarr reports a TVDB
id and uses TMDB when it has no TVDB id. When an import creates at least one
TVDB-numbered show and no usable TVDB key is configured (tvdb.api_key in
Settings or the UNSEENARR_SETTING_TVDB_API_KEY override), the report includes
a note. Without that key, a metadata refresh reports a failure and leaves the
show unchanged. It does not renumber the show from TMDB.

Keep Sonarr running until the imported or adopted library checks out. While
both apps run, turn on Pause automatic searches and RSS under Settings,
Automation. Unseenarr then skips the missing-search task, RSS sync, search on
add, failed-download retries and compat search commands. Stop Sonarr, then turn
the pause off before you let Unseenarr automation grab episodes into the same
folders.

## Import indexers from Prowlarr

The page is `/import/prowlarr`. It needs `import:run`.

1. Keep Prowlarr running. In Prowlarr, copy the API key from Settings,
   General.
2. On the import page, enter a name, the Prowlarr URL such as
   `http://prowlarr:9696`, and the API key. Press Test connection. The page
   shows the app name, instance name, and version Prowlarr reports.
3. Press Save source, then press Preview on the source row. A preview counts
   everything a run would do without writing. Read the report, fix problems,
   then press Run import.

Every Prowlarr indexer becomes one enabled indexer here, at the
per-indexer feed, carrying the Prowlarr API key. The original Cardigann
definition is not rebuilt, because Prowlarr masks each indexer's own key
and a Cardigann definition signs in with a username and password that
Unseenarr does not model. Prowlarr tags are not imported. A Prowlarr
source imports the indexers group only. Use Edit on the source row to
change its name, URL or API key. To add one indexer by hand instead, use
Settings, Indexers: a torrent indexer becomes Torznab and a usenet indexer
becomes Newznab, both at `<prowlarr>/<indexerId>/api`. See
[08-integrations.md](08-integrations.md).

## Seerr setup

Seerr manages movies in Unseenarr through the Radarr compatibility API at
`/radarr/api/v3`. Shows go through `/sonarr/api/v3`. A named address such as
`/radarr/4k/api/v3` or `/sonarr/hd/api/v3` serves one chosen set of quality
profiles. The endpoint list, the known differences, and a manual verification
checklist are in [14-compatibility.md](14-compatibility.md) and
[seerr-manual-test.md](seerr-manual-test.md).

1. Create a dedicated API key for Seerr. Sign in, open API keys from the
   user menu, and create a key named `Seerr` with exactly these
   permissions:

   | Permission | For |
   |---|---|
   | `settings:read` | The connection test and the root folder list |
   | `profiles:read` | The quality profile list in the connection test |
   | `library:read` | Library scan, the lookup before every add, availability sync, the tag list |
   | `library:edit` | The tag Seerr creates per requester and renames, and re-monitoring a title already in the library |
   | `library:add` | Adding an approved request |
   | `library:delete` | Removing a title from Seerr |
   | `search:run` | Search on add and `MoviesSearch` or `MissingEpisodeSearch`. Without it the add still succeeds and the search is skipped with a `warn` log line |
   | `queue:read` | The download tracker |

   The key shows once. Store it in Seerr, not in notes that get shared.
   A key with `library:add` is a standing credential. Seerr has already
   approved the request on its side, so Unseenarr adds the title
   directly. Revoke the key when Seerr no longer needs it. A key never
   holds more than its owner holds.

2. Add a root folder in Unseenarr before you add the server in Seerr.
   Seerr offers the root folders and quality profiles Unseenarr reports.
   An add needs one of each. On a fresh data volume the folder must exist
   on disk first. See [Root folders](#root-folders).

3. For one server entry per app, use the unnamed mounts: `/radarr` and
   `/sonarr`. They offer every quality profile of their kind. For separate
   HD, 4K and anime server entries with their own quality profiles and
   status, create named addresses first: open Unseenarr, Settings, Server
   addresses, and choose New address. Pick Movies (Radarr) or TV shows
   (Sonarr), enter a slug such as `hd`, `4k` or `anime`, and select and order
   the quality profiles for that address. A quality profile belongs to only
   one address of its app. Save, then use Copy for Seerr to copy the URL base
   (`/radarr/<slug>` or `/sonarr/<slug>`) and the profile names. Removing a
   profile from an address or deleting the address changes no title and no
   file. The page needs `settings:manage`.

   In Seerr, under Settings, Services, Radarr, add a server:

   | Field | Value |
   |---|---|
   | Hostname | Where Seerr can reach Unseenarr. Use the `unseenarr` service name when both run in one compose network. Otherwise use the host name or LAN address of the Docker host |
   | Port | `7979` inside the compose network. Use the published host port from another host |
   | URL base | `/radarr` for the unnamed server, or `/radarr/<slug>` for a named address from Settings, Server addresses |
   | API key | The key from step 1 |
   | Default server (movies) | On for one Radarr entry. Mark only one entry per kind as default |

   Leave SSL off for a plain compose network address. Turn it on only
   when the address is an https endpoint, for example behind the reverse
   proxy below. Press Test. Seerr reads the status, quality profiles,
   root folders, and tags, and lists what it found. A named address offers
   only its own profiles, in their order. Choose one of them for the entry.
   Then save. To use separate HD and 4K entries, add one server per named
   address with the same host, port and API key and that address's URL base.
   Each entry reports and updates its own profile's status.

   For shows, under Settings, Services, Sonarr, add a server with the same
   host, port, API key and permission list, and URL base `/sonarr` or
   `/sonarr/<slug>` for a named address. Mark one entry as the default TV
   server. Click Test: Seerr reads the status, quality profiles, language
   profiles, root folders, and tags. The language profile list is empty
   because Sonarr v4 has no language profiles, and the call answers `200`
   with `[]`, not `501`. Save after the test passes. The TV lookup uses the
   TMDB key by TVDB id; a TVDB key is an optional fallback. A named address
   can hold a normal profile and an anime profile, such as HD and Anime HD.

4. Give both apps a TMDB key. Seerr needs its own to search and resolve
   titles. Unseenarr needs its own for the lookup Seerr performs before
   every add, unless the title is already in the library. There is no
   shared key.

   With named addresses, adding a title that already exists in Unseenarr
   but not yet under that address attaches the requested profile to the
   existing title. Removing the title through that address detaches only
   that address's profiles and removes only their files.

The `?apikey=` warning. Seerr sends the API key as an `apikey` query
parameter on every Radarr and Sonarr request. Unseenarr accepts it for that
reason. Unseenarr's own logs never record it. But anything between Seerr and
Unseenarr that logs full URLs, above all a reverse proxy access log, will
capture the key. Keep this traffic on localhost or a trusted LAN. Set the
proxy to log the path without the query string where it allows that.
Treat existing logs that contain `/radarr` or `/sonarr` URLs as
secret-bearing. Revoke and re-create the key if such a log leaves the
machine.

## Users, roles and API keys

### Roles and users

The first account is the Owner. The Owner role has every permission,
including permissions added in later versions. It cannot be edited or
deleted. At least one enabled user must hold it. The last Owner cannot
be disabled, deleted, or lose the role. Only an Owner can change an
Owner account or grant the Owner role. Transfer ownership from the Users
page. You confirm with your own password, the target gains Owner, and you
lose it in the same step. The transfer is written to the audit log.

Create users under Users. A user needs a name, an email address, and a
password of at least 10 characters. Assign roles and direct grants there.
A user can hold several roles. Effective permissions are the union of
all roles and direct grants. Grants only add. There is no deny entry.

Roles live under Roles. A role is a named set of permissions. The
templates only pre-fill the form:

| Template | Permissions |
|---|---|
| Admin | Every permission in the catalog when the role is created. It does not gain future permissions |
| Member | `library:read`, `library:add`, `search:run`, `queue:read`, `requests:create` |
| Read-only | `library:read`, `queue:read` |

The full catalog is in [15-permissions.md](15-permissions.md).

Access can be scoped per library. A role assignment or a direct grant
either applies to all libraries or to a named set of libraries. The
Owner role always applies to all libraries. Items outside your scope
answer 404, so a scoped account cannot probe other libraries. See
[15-permissions.md](15-permissions.md), "Scoping per library".

### API keys

Every user manages their own API keys from the user menu. No permission
is needed for your own keys. Create a key with a name and a subset of
your own permissions. The dialog offers Read-only and Seerr presets that
tick the matching permissions you hold. The key shows once. Store it in
the tool that uses it. Revoke it when the tool no longer needs it.

A key's effective permissions are the chosen subset intersected with
your current permissions. Removing a role from you narrows your keys at
once. The keys of a disabled user stop working. Managing other users'
keys needs `apikeys:manage`.

Send a key as the `X-Api-Key` header or as `?apikey=` on `/api/v1` and
on the compatibility APIs. Session cookies do not work on the
compatibility APIs. Prefer the header where the tool allows it. The
`?apikey=` form can land in proxy logs. See the warning in
[Seerr setup](#seerr-setup).

## Notifications

Under Settings, Notifications, add a target for each place you want
messages. Viewing needs `settings:read`. Changing targets and sending a
test need `settings:manage`.

A target has a name, a kind, a URL, and a list of events:

| Kind | Payload |
|---|---|
| Webhook | Generic JSON |
| Discord | A Discord webhook message |
| Webhook (Radarr format) | JSON in the Radarr webhook shape |
| Webhook (Sonarr format) | JSON in the Sonarr webhook shape |

Events are `grabbed` (a release was sent to a download client),
`imported` (a completed download was added to the library), `failed`
(a download or an import failed), and `request_created`, `request_approved`,
`request_denied` and `request_fulfilled` for native requests. `seeding_stopped`
and `seeding_disappeared` tell you when a torrent with an open seeding
obligation stopped or left the download client. The Radarr and Sonarr format
kinds send `grabbed` and `imported` only.

Save the target, then press Send test. The test queues a delivery.
Confirm the message arrived at the target before you rely on it. A failed
delivery is retried, up to three attempts.

## Two-factor authentication and passkeys

Every signed-in user has a Security section at the bottom of Settings.
No extra permission is needed for your own account security.

### Changing your password

Open Settings, Security and enter your current password and a new password
of 10 to 128 characters. Changing your password ends every session on every
device, including the one you are using, and sends you to the sign-in page.
Sign in again with the new password. There is no email password reset. A
forgotten password is set again by an Owner on the Users page.

### Authenticator app

1. In the Security section, confirm with your password to start setup.
2. Enter the setup key in your authenticator app, then enter the code it
   shows to verify.
3. Save the recovery codes somewhere safe. Setup generates 10 codes and
   shows them once. Each code works once at the sign-in challenge, under
   "Use a recovery code instead". They are the way back in when the
   authenticator is lost.

After enrolment, sign-in asks for the password first, then a code from
the app or a recovery code.

### Passkeys

Register a passkey in the same Security section. Name it, then follow the
device prompt. You can sign in with a passkey instead of the password on
the sign-in page. The relying party comes from `UNSEENARR_BASE_URL`. Its
host is the RP ID and its scheme, host, and port are the allowed origin.
A sub-path in the base URL does not change either value. Without a base
URL, the host of the request is used.

### Required two-factor authentication

An Owner sets `auth.require_two_factor` in the Security section. It takes
values `off` (the default), `owners`, and `all`. It applies at once. A
covered user with neither an enrolled authenticator nor a passkey gets
403 `two_factor_required` on the API and is sent to the Security section.
`GET /api/v1/me` still answers and reports `twoFactorRequired`. The
auth enrolment routes stay open, so enrolment and a recovery code remain
reachable. API key callers are exempt. Turning enforcement on locks
nobody out of sign-in. It refuses the API until a second factor exists.

### Session lifetime

An Owner sets `auth.session_days` in the Security section, from 1 to 3650
days (default 30). The server reads it at startup, so a change applies
after a restart. `UNSEENARR_SETTING_AUTH_SESSION_DAYS` overrides the
setting.

### Locked out

Try these in order:

1. A recovery code at the sign-in challenge. This covers a lost
   authenticator.
2. An Owner-assisted reset. An Owner opens the Users page and presses
   Reset 2FA for the locked-out user. The reset deletes the enrolment
   and its recovery codes, ends the user's sessions, and keeps passkeys.
   The user signs in with the password alone and enrols again. This
   needs an Owner who can sign in. For a locked-out Owner, use another
   Owner.
3. The sole Owner with no factor and no recovery code has no web path.
   Stop the server, take a backup of the database, and clear the
   enrolment in SQLite. The full command is in
   [11-security.md](11-security.md), "Locked out: the way back in".
   Sessions issued before stay issued. Revoke them afterwards if needed.

A forgotten password is set again by an Owner on the Users page. The new
password ends that user's sessions at once.

## Backup and restore

Open System, Backups. Creating and downloading backups needs
`system:backup`. The schedule and retention settings on the page need
`settings:manage`.

- Press Back up now to make a consistent copy with `VACUUM INTO`, even
  while Unseenarr is working. Backups land in
  `/config/backups/unseenarr-<timestamp>.db`.
- Backups run on a schedule. The default interval is 24 hours
  (`tasks.backup_interval_hours`). Older backups are deleted beyond the
  retention count. The default keeps 7 (`backups.retention`).
- Download a backup from the list to keep a copy off the server.

To restore, pick a backup on the Backups page and confirm. Unseenarr
validates the file and stages the choice. Restart the container. On the
next start, Unseenarr moves the live database aside as
`unseenarr.db.before-restore-<timestamp>`, puts the backup in place, and
opens it. A failed restore keeps the current database.

A backup holds encrypted integration secrets. The secret is the file
`secret` in the data directory, or the `UNSEENARR_SECRET` environment
variable. Restore the backup on an instance with the same secret file, or
the integration secrets must be entered again. The app still starts, and
the UI shows which secrets cannot be read. On Import, a source with an unreadable
key shows `API key must be re-entered`; press Edit and enter the key again. The
source keeps its order and its import map.

Schema versions travel inside the database file. A backup from a newer
schema than the running build supports is refused. Downgrades are not
supported. Start a newer build, or restore an older backup. An
older-schema backup restores normally, and its pending migrations run at
that start.

Before pending migrations run, Unseenarr copies the database to
`/config/backups/pre-migration-<schema-version>-<timestamp>.db`. The
`pre-migration-*` and `before-restore-*` copies are not listed on the
Backups page and are not pruned. For hand recovery, stop the container,
replace `/config/unseenarr.db` with the copy, and delete any
`unseenarr.db-wal`, `unseenarr.db-shm`, and `unseenarr.db-journal` beside
it. The manual alternative to all of this is simpler: stop the container
and copy `/config`.

See [13-deployment.md](13-deployment.md), "Backup and restore".

## AI assistant and rules

The Assistant page needs `ai:chat`. A chat thread belongs to the signed-in
user and streams its reply from the configured provider. Add a provider under
Settings, AI providers (`ai:manage`): an OpenAI-compatible endpoint or Ollama,
its URL, model and optional API key. The key is stored encrypted and is never
shown again. Cloud providers receive the prompt, the selected model and the
library data the assistant reads; enter only an endpoint and key you trust.
The provider URL passes the outbound URL check.

The assistant can use the same actions as the REST API, limited by the
caller's permissions and library scope. It reloads the caller's permissions
before each provider request and tool call, so disabling the account, revoking
the session or API key, removing a permission or requiring two-factor
authentication stops the turn. A read tool runs through the API router in
process. A mutating or destructive tool call does not run: it is saved as a
pending approval with its exact arguments. Approve or deny it from the thread
or the pending approvals list. Approving re-checks the approver's live
permissions and library scope. Pending calls expire after 24 hours, a denied or
expired call never runs, and destructive tools never auto-approve. A tool
result is quoted data for the model; release names, file names and metadata
are treated as untrusted and cannot widen the offered tools or approve a call.
The assistant can read and change selected settings sections, quality
profiles, custom formats, quality sizes, language profiles, tags, TRaSH
guides, indexers, download clients, notification targets, tasks and subtitle
settings. It can also look up movies and shows, add a show, search releases,
start the automatic search for a movie or show, set season and episode
monitoring, decide requests, manage the blocklist, scan and download
subtitles, change collections and list libraries. Users, roles, API keys,
ownership, backups, proxies, AI providers, AI rules and root folder
writes stay out. No tool asks for or returns a secret, connection URL, username
or host path; enter those in the web interface. Root folders show only the id,
media kind, library id and last path component. Settings writes, task runs,
indexer, download client and notification writes, blocklist removals and every
delete are destructive or security relevant: a person approves each call and
rules cannot auto-approve it. Quality profiles, custom formats, quality sizes,
language profiles, tags, TRaSH apply and sync, title monitoring, show adds,
automatic searches, request decisions, subtitle scans and downloads and
collection changes are mutate, so they can be listed in `autoApprove`.

Open Automations (`ai:manage`) to create, edit, enable, delete and run AI
rules, and to read their runs. A rule fires on a persisted domain event
(`movie.added`, `movie.requested`, `release.grabbed`, `download.completed`,
`download.failed`, `import.completed`, `import.failed`, `search.empty`,
`show.added`, `show.requested`, `request.approved`, `request.denied`,
`subtitle.downloaded` and `task.failed`) when its filters match, or on a
5-field UTC cron schedule. Scheduled rules
run once per slot, do not catch up on missed slots, and can be queued with
Run now. The form edits the name, trigger, prompt template, provider, tools,
auto-approval, debounce (events only), cooldown, runs per hour and tokens per
day. Filters are a JSON object of event field paths to values or operators.
Prompt templates use `{{path}}` placeholders such as `{{kind}}`, `{{actor}}`,
`{{id}}`, `{{dedupeKey}}`, `{{createdAt}}`, `{{payload}}`, payload fields and
`{{scheduledAt}}` for scheduled rules.

Rules are managed with `ai:manage` through `/api/v1/ai/rules`; creating or
changing a rule needs a signed-in session, not an API key, because a rule runs
with its creator's live grants. Another manager may only disable or delete a
rule, and sees it read-only in Automations. A rule stops when its creator is
disabled, loses `ai:manage` or a tool permission, or must enrol a second
factor. Only `mutate` tools named in `autoApprove` skip approval; destructive
tools never auto-approve. A listed tool that needs approval is stored as a
pending approval in an Assistant thread owned by the rule's creator, titled
with the rule name. The model is told the action has not run, and when the run
ends its output is added to that thread so the reason sits next to the
approval. Tools outside the rule's list stay forbidden, and a creator without
`ai:chat` cannot receive rule approvals. Events caused by an agent action
never trigger rules, which prevents loops.

Budgets and limits are under `GET` and `PUT /api/v1/settings/ai` with
`settings:read` and `settings:manage`. Change them in the AI limits section on
Settings. The defaults are a global daily cap of
1,000,000 tokens (`ai.daily_token_cap`, zero is unlimited), a 60 second
provider timeout, 8 tool iterations, 16 tool calls and 250,000 tokens per
turn. Each rule also has a daily token cap (`maxTokensPerDay`, default
100,000, zero is unlimited) and a `maxRunsPerHour` cap. Provider calls record
their tokens in `ai_token_usage`; a failed, truncated or timed-out call records
the usage it reported or an estimate. Daily token caps, each rule's
`maxTokensPerDay` and the global `dailyTokenCap`, stop a turn or rule before
its next provider call and write an `ai.budget_exceeded` audit row. Per-turn
token, tool call and iteration limits stop the turn without a budget audit row.

Chats are kept for 90 days by default. Change it under Settings, Retention
(`chatRetentionDays`, or `ai.chat_retention_days`; zero keeps every chat). Old
threads and their messages and approvals are deleted at startup, daily by the
`ai.chats.prune` task and when the setting changes. Their open streams close,
and token usage rows older than the current UTC day are pruned. Because the
default is 90 days, the first startup after an upgrade deletes existing chat
threads older than 90 days. Set `UNSEENARR_SETTING_AI_CHAT_RETENTION_DAYS=0`
before starting the new version, or store `ai.chat_retention_days` as 0, to
keep them.

## MCP server

Unseenarr serves a Model Context Protocol server at `/mcp` using Streamable
HTTP. It exposes the same tool catalog as the assistant, filtered by the API
key's permissions. Create an API key under API keys with the permissions the
client needs, then configure the client to send it as
`Authorization: Bearer <key>`:

```json
{
  "mcpServers": {
    "unseenarr": {
      "type": "http",
      "url": "http://localhost:7979/mcp",
      "headers": {
        "Authorization": "Bearer <your-unseenarr-api-key>"
      }
    }
  }
}
```

Cookies, `X-Api-Key` and `?apikey=` do not authenticate `/mcp`. Set
`UNSEENARR_BASE_URL` when the app runs behind a proxy so Host and Origin are
checked against it. The server URL is `/mcp` under that base URL when a
sub-path is configured. `mcp.enabled` is on by default; set
`UNSEENARR_SETTING_MCP_ENABLED=false` to answer 404 at `/mcp`.

MCP lists the read and write tools the key's permissions allow, resources
(`unseenarr://movies`, `unseenarr://movie/{id}`, `unseenarr://queue` and
similar) and prompts (`request_movie`, `triage_queue`, `why_not_downloaded`).
Read and write tools run with the key's permissions. Destructive or security
relevant tools, including settings, task runs, indexer, download client and
notification writes and every delete, are listed only for clients that support
elicitation, and each destructive call asks the client to confirm the exact
tool and arguments; a `confirm` argument in tool input is refused. No tool
takes or returns a secret, connection URL, username or host path. Each tool
call and resource read is audited with the key id.

## Reverse proxy, sub-paths and trusted proxies

Finish first setup on `http://localhost:7979` before you put a proxy in
front. Then set the public URL and restart the container:

```yaml
      - UNSEENARR_BASE_URL=https://unseenarr.example.com
```

`UNSEENARR_BASE_URL` must be an absolute `http` or `https` URL with a
host. An invalid value, such as the relative path `/unseenarr`, stops the
server at startup. The base URL drives secure cookies over https and the
origin the CSRF check compares against.

A sub-path works as well. With `https://unseenarr.example.com/unseenarr`
the app serves the UI, the API, and auth under that prefix. The proxy
must forward the full prefix without stripping it. Passkeys keep working,
because the RP ID comes from the host only. The health check also answers
at the root path. Every other route serves only under the prefix.

Forward `Host` unchanged either way. The proxy must not buffer
`/api/v1/events`, or live updates stall. Caddy needs no extra setting for
server-sent events:

```text
unseenarr.example.com {
	reverse_proxy 127.0.0.1:7979
}
```

The full nginx example is in [13-deployment.md](13-deployment.md),
"Reverse proxy".

### Trusted proxies

By default the audit log and the per-IP login rate limit record the
address of the connecting peer. Behind a proxy that is the proxy's
address, not the client's. Set `UNSEENARR_TRUSTED_PROXIES` to trust the
header from your proxy:

```yaml
      - UNSEENARR_TRUSTED_PROXIES=172.20.0.0/16
```

The value is a comma-separated list of CIDRs. A bare IP trusts one host.
When the peer is in the list, the client address is the rightmost
untrusted entry of `X-Forwarded-For`. When the peer is not in the list,
the header is ignored. An entry that is neither an IP nor a CIDR stops
the server at startup. Trust only proxies you control. An untrusted
client can put any value in that header.

Keep the qBittorrent and SABnzbd web interfaces off the LAN and the WAN.
Proxying them publicly needs your own authentication in front, which the
examples in this repository do not provide.

## Environment overrides for settings

Most settings live in the database and are edited in the UI. A setting
can also come from the environment. `UNSEENARR_SETTING_<KEY>` sets the
setting `<KEY>`, in upper case, with `.` written as `_`:

- `tmdb.api_key` is `UNSEENARR_SETTING_TMDB_API_KEY`.
- `auth.require_two_factor` is
  `UNSEENARR_SETTING_AUTH_REQUIRE_TWO_FACTOR`.

Variables are read once at startup. An empty value does not override. The
environment value wins over the database. The database row is never
written for an overridden key, and a secret in the environment is not
stored. A request that changes an overridden setting is refused with 409
`setting_overridden`, naming the variable. The UI shows overridden fields
as read-only.

Overrides cover settings only. Indexers, download clients, profiles,
root folders, and the rest cannot be declared in the environment. The
full settings table is in [10-configuration.md](10-configuration.md).

## Audit log, logs and tasks

### Audit log

Open System, Audit log. It needs `system:audit`. The log records sign-ins
and failed sign-ins, account, password and role changes, API key creation and
revocation, settings changes, changes to indexers, download clients,
import sources, root folders, quality profiles, and custom formats,
movie deletion with files, backups and restores, every two-factor reset,
and every request transition. Each row holds the time, the actor, the
action, the target, changed field names with old and new values, and the
client address. Secret values are never written. Only the fact that a
secret changed is recorded.

Nothing in the app updates an audit row. Rows are deleted only by
retention pruning. `audit_log.retention_days` defaults to `0`, which
keeps every row. See [11-security.md](11-security.md).

### Logs

Open System, Logs. It needs `system:logs`. The page shows recent lines
with level and text filters, and downloads a daily log file for a bug
report. Logs also stream to stdout and to daily files in `/config/logs`,
kept for `logs.retention_days` days (default 14). Secrets never appear in
logs. Unimplemented compatibility endpoints log at `warn` with the method
and path only.

### Tasks

Open System, Tasks. It needs `system:tasks`. The page lists the scheduled
tasks and runs one now. Intervals live in settings. See the tasks rows in
[10-configuration.md](10-configuration.md).

## Troubleshooting

| Symptom | Cause and fix |
|---|---|
| Every path returns 503 `setup_required` | No user exists yet. Only setup, health, and static files answer. Open `http://localhost:7979` on the Docker host and finish setup there. Do setup before you widen the port bind |
| Container exits or stays unhealthy at startup | Read `docker compose logs unseenarr`. Startup stops on an invalid `UNSEENARR_BASE_URL`, a weak `UNSEENARR_SECRET`, an invalid `UNSEENARR_TRUSTED_PROXIES` entry, or a failed migration. The health check probes the address in `UNSEENARR_BIND`, so map the published port to it when you change the bind |
| Movie search fails, or Seerr lookups fail with 500 | No TMDB key is set, or the key is wrong. Set your own key under Settings, TMDB, or pass `UNSEENARR_SETTING_TMDB_API_KEY`. Lookups answer 409 `tmdb_not_configured` until a key exists |
| Root folder rejected with 422, or the same folder gives 409 | The path must exist, be a directory, and be writable by the `PUID` and `PGID` user. Create it on the host first and fix ownership. A root folder cannot sit inside another root folder, or contain one |
| Adding a show or movie answers 409 `folder_taken` | Another title in the same root folder already uses that folder name, a containing folder or a nested folder, ignoring case and path separator. Change the folder template to include the year, for example `{Series TitleYear}`, then add the title again |
| Search finds no releases | Test the indexer under Settings, Indexers. Check the quality profile allows a quality the indexer carries, and the minimum seeders setting in Settings. Torrents below the minimum are rejected |
| Nothing downloads after a grab | Test the download client under Settings. Check the category in Unseenarr matches the client. Unseenarr tracks downloads by category only, so a release in another category is invisible to it |
| Download completes but never imports | Check the category, then the remote path mapping. Leave both mapping fields empty only when Unseenarr and the client see the download folder at the same path. Look at the error under Activity and in System, Logs |
| Imports copy files slowly instead of hardlinking | Downloads and library are on different filesystems. Keep both under one mount, `/data` in the example, so the import stays on one filesystem |
| Seerr connection test fails | Check the Seerr API key permissions in [Seerr setup](#seerr-setup), the URL base (`/radarr` or `/sonarr`, not the `/api/v3` path), and that a root folder for movies or shows exists. Leave SSL off for a plain http address inside the compose network |
| Seerr adds a title but nothing searches or downloads | The Seerr key lacks `search:run`. The add succeeds and the search is skipped. Add the permission to the key and request again |
| "Secret must be re-entered" after a restore or a move | The database arrived without the matching secret file. Restore the `secret` file from the old data directory with the database, or re-enter the integration secrets in Settings. See [Backup and restore](#backup-and-restore) |
| Signed in, but the API refuses everything with `two_factor_required` | Enforcement is on and your account has no second factor. Enrol an authenticator app or a passkey under Settings, Security. Recovery paths are in [Two-factor authentication and passkeys](#two-factor-authentication-and-passkeys) |
| Password forgotten | There is no email reset. An Owner sets a new password for the user under Users. The new password ends that user's sessions |
| An API key from Seerr shows up in a proxy access log | Treat the log as secret-bearing. Revoke the key, create a new one in Unseenarr, and put the new key in Seerr. Change the proxy to log the path without the query string |
| Radarr import report shows skipped or failed rows | Read the notes in the report. Fix the source, the key, or the path mapping, then run the import again. Re-running creates nothing twice |
| Sonarr import report shows skipped or failed rows | Read the notes in the report. Fix the source, the key, or the path mapping, then run the import again. Re-running creates nothing twice |
| Startup refuses a database or says downgrades are not supported | The database or backup is from a newer schema than this build supports. Update the checkout and rebuild, or once a published image exists, pull the new image and restart. Otherwise restore the pre-migration backup. See [Backup and restore](#backup-and-restore) |

Still stuck? Download a log file from System, Logs and open an issue with
it. No secret should appear in the file. Take the `?apikey=` warning in
[Seerr setup](#seerr-setup) seriously for any log a proxy wrote.

## Check your install

Run this list in a clean environment to verify a new install. You need
your own TMDB key, an indexer, and a download client for the steps that
say so.

- [ ] `docker compose up -d --build` starts the stack. `http://localhost:7979`
  shows the setup page. Create the Owner account. The setup page never
  shows again.
- [ ] Under Settings, set the TMDB key. Add the `/data/movies` root
  folder. The folder exists on disk and the add succeeds.
- [ ] Add the download client and an indexer. Both Test buttons pass.
- [ ] Add a monitored movie. Press Search on the movie page, grab a
  release, and watch Activity. The download completes, the import
  finishes, and the file sits in a folder under the root folder.
- [ ] Adopt path: scan a root folder with an existing movie folder under
  Import, review the match, and adopt. No file moves.
- [ ] Radarr path: preview a Radarr import and read the counts. Run it
  twice. The second run creates nothing twice.
- [ ] Seerr: create the dedicated key, add the server, and press Test.
  Test passes and lists profiles and root folders. Request a new title
  from Seerr. It arrives monitored in Unseenarr.
- [ ] Users and keys: create a user with a role. Create an API key for
  yourself and call `GET /api/v1/me` with the `X-Api-Key` header. The
  call answers. Revoke the key and repeat the call. It answers 401.
- [ ] Notifications: add a target, press Send test, and confirm the
  message arrived.
- [ ] Two-factor enrolment: enrol an authenticator, save the recovery
  codes, sign out, sign in with a recovery code. The same code fails on
  reuse.
- [ ] Backup: create a backup on System, Backups, download it, stage a
  restore, and restart the container. The library is still there.
- [ ] Proxy: set `UNSEENARR_BASE_URL` behind your proxy, including a
  sub-path if you use one. Sign in works, and the audit log shows the
  client address when `UNSEENARR_TRUSTED_PROXIES` trusts your proxy.
- [ ] AI assistant: add a provider, ask the assistant to list the library,
  and approve one mutating tool call. `ai.tool_called` appears in the audit
  log, and the second call runs only after approval.
- [ ] MCP: call `/mcp` with an API key that has `library:read`, list the
  tools and read `unseenarr://movies`. The call answers and is audited.

## Reference

- [10-configuration.md](10-configuration.md): every environment variable
  and database setting, with defaults.
- [11-security.md](11-security.md): sessions, secrets at rest, the
  two-factor lockout recovery command, and the audit log.
- [13-deployment.md](13-deployment.md): the compose example in full,
  reverse proxy examples for Caddy and nginx, upgrades, logging, health,
  and backup internals.
- [15-permissions.md](15-permissions.md): the permission catalog, roles,
  the Owner rules, and per-library scoping.
- [14-compatibility.md](14-compatibility.md): what the Radarr and Sonarr
  compatibility APIs cover, and known differences Seerr users will meet.
- [08-integrations.md](08-integrations.md): TMDB, TVDB, Torznab, Newznab,
  qBittorrent, SABnzbd, and Prowlarr import contracts.
- [09-filesystem.md](09-filesystem.md): folder layout, naming templates,
  adoption, and rescans.
- [seerr-manual-test.md](seerr-manual-test.md): the manual Seerr
  verification checklist and run records.
