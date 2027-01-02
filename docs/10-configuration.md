# 10 Configuration reference

Status: reviewed (2026-11-16).

Rule: what the process needs before the database is open lives in
environment variables. Everything else lives in the database and is edited
in the UI. There is no config file.

## Environment variables

| Variable | Default | Meaning |
|---|---|---|
| `UNSEENARR_DATA_DIR` | `/config` | Holds `unseenarr.db` (SQLite in WAL mode with foreign keys on), `backups/`, `logs/` and the generated secret |
| `UNSEENARR_BIND` | `0.0.0.0:7979` | Listen address |
| `UNSEENARR_BASE_URL` | none | Public URL, for example `https://unseenarr.example.com`. It may include a sub-path, for example `https://unseenarr.example.com/unseenarr`; the app then serves every route, the API, auth and the UI under that prefix. Needed for secure cookies behind a proxy. When set, the value must be an absolute `http` or `https` URL with a host. The server refuses to start with an invalid value, such as the relative path `/unseenarr`. Arr-format notification webhook payloads carry this URL (origin plus sub-path) as `applicationUrl`; with no base URL configured that field is empty. |
| `UNSEENARR_SECRET` | generated and stored in the data dir on first run | Root secret. The auth signing key and the key that encrypts integration secrets are derived from it. Without it the stored integration secrets cannot be read. Must be at least 32 characters long and contain at least 10 different characters. The server refuses to start with a shorter value, or a value with fewer different characters, from this variable or from the secret file. A value made from one repeated character fails the second rule, however long it is. The generated file value is 64 hex characters. |
| `UNSEENARR_TRUSTED_PROXIES` | none | Comma-separated CIDRs (a bare IP is one host) of reverse proxies whose `X-Forwarded-For` header is trusted. When the peer is in this list, the client address is the rightmost untrusted entry of that header; it is what the audit log records and what the sign-in rate limiter keys on. When the peer is not in the list, the header is ignored. An entry that is neither an IP nor a CIDR stops the server at startup |
| `UNSEENARR_LOG_LEVEL` | `info` | `error`, `warn`, `info`, `debug`, `trace` |
| `UNSEENARR_LOG_FORMAT` | `text` | `text` or `json` |
| `UNSEENARR_SETTING_<KEY>` | none | Overrides one `settings` key from the environment, for example `UNSEENARR_SETTING_TMDB_API_KEY`. See [Environment overrides](#environment-overrides) |
| `PUID`, `PGID` | `1000` | User and group of the process in Docker |
| `UMASK` | `022` | File creation mask |
| `TZ` | `UTC` | Time zone for libc localtime in the container. Unseenarr timestamps, log file dates and schedules use UTC, so `TZ` does not change the app |

`PUID`, `PGID` and `UMASK` are read by the entrypoint of the Docker image,
not by the binary. `TZ` is passed to libc localtime in the container and is
not read by the binary. The image's `HEALTHCHECK` (`/healthcheck.sh`) derives
the host and port from `UNSEENARR_BIND` (default `0.0.0.0:7979`; a wildcard
bind host is probed as `localhost`), so a custom bind port inside the container
stays healthy; the published port in the compose or `docker run` mapping must
match it. Health answers at `/api/v1/health` at the root and, with a sub-path
`UNSEENARR_BASE_URL`, also under that prefix; every other route serves only
under the prefix.

The binary reads `UNSEENARR_DATA_DIR`, `UNSEENARR_BIND`, `UNSEENARR_SECRET`,
`UNSEENARR_BASE_URL`, `UNSEENARR_TRUSTED_PROXIES`, `UNSEENARR_LOG_LEVEL`,
`UNSEENARR_LOG_FORMAT` and the `UNSEENARR_SETTING_<KEY>` overrides described
below. The generated secret is the file `secret` in the data directory.
`UNSEENARR_LOG_LEVEL` sets the tracing level for stdout and the daily log
files; an unknown value falls back to `info`. `UNSEENARR_LOG_FORMAT` selects
`text` or `json` for stdout; the daily log files are always JSONL.

## Database settings (table `settings`)

Location: one row per key in the table `settings`, edited in the UI under
Settings. A missing row means the default below.

| Key | Default | Permission to change |
|---|---|---|
| `tmdb.api_key` | none (secret) | `settings:manage` |
| `tmdb.language` | `en-US` | `settings:manage` |
| `tvdb.api_key` | none (secret) | `settings:manage` |
| `metadata.provider_order` | `tmdb,tvdb` | `settings:manage` |
| `naming.movie_folder` | `{Movie Title} ({Release Year})` | `settings:manage` |
| `naming.movie_file` | `{Movie Title} ({Release Year}) {Quality Full}` | `settings:manage` |
| `naming.rename_movies` | `false` | `settings:manage` |
| `naming.replace_illegal_characters` | `true` | `settings:manage` |
| `naming.show_folder` | `{Series Title}` | `settings:manage` |
| `naming.season_folder` | `Season {season}` | `settings:manage` |
| `naming.specials_folder` | `Specials` | `settings:manage` |
| `naming.episode_standard` | `{Series Title} - S{season:00}E{episode:00} - {Episode Title} {Quality Full}` | `settings:manage` |
| `naming.episode_daily` | `{Series Title} - {Air-Date} - {Episode Title} {Quality Full}` | `settings:manage` |
| `naming.episode_anime` | `{Series Title} - S{season:00}E{episode:00} - {Episode Title} {Quality Full}` | `settings:manage` |
| `naming.multi_episode_style` | `prefixed_range` (`extend`, `duplicate`, `repeat`, `scene`, `range`) | `settings:manage` |
| `naming.rename_episodes` | `false` | `settings:manage` |
| `naming.colon_replacement` | `smart`; also `delete`, `dash`, `spaceDash`, `spaceDashSpace` | `settings:manage` |
| `import.use_hardlinks` | `true` | `settings:manage` |
| `import.skip_free_space_check` | `false` | `settings:manage` |
| `import.extra_file_extensions` | `srt,ass,ssa,sub,idx` | `settings:manage` |
| `import.request_timeout_seconds` | `300`; total timeout for each request to an import source, from 1 to 86400. A value outside that range uses the default. The 10 s connect timeout is unchanged | `settings:manage` |
| `recycle_bin.path` | none (off); an absolute folder; empty turns the bin off | `settings:manage` |
| `recycle_bin.retention_days` | `7`; expired files are permanently deleted | `settings:manage` |
| `tasks.recycle_bin_cleanup_interval_hours` | `24` | `settings:manage` |
| `trash.sync_interval_hours` | `24` | `settings:manage` |
| `logs.retention_days` | `14`; daily files older than this are pruned at startup, once a day after that, and when the setting changes | `settings:manage` |
| `audit_log.retention_days` | `0`; `0` keeps every row. Above zero, rows older than this many days are deleted once a day and when the setting changes | `settings:manage` |
| `history.retention_days` | `0`; `0` keeps every row. Above zero, rows older than this many days are deleted once a day and when the setting changes | `settings:manage` |
| `indexer_history.retention_days` | `0`; `0` keeps every row. Above zero, indexer history rows older than this many days are deleted once a day in `indexer_history.prune` and when the setting changes | `settings:manage` |
| `events.retention_days` | `0`; `0` keeps every event. Above zero, events older than this many days are deleted once a day in `events.prune` and when the setting changes, from 0 to 3650, in bounded batches. Events a pending or running AI rule run points to stay. Deleting an event sets a finished run's `ai_rule_runs.event_id` null and leaves its dedupe key, and resets notification dedupe so the same event can notify again | `settings:manage` |
| `backups.retention` | `7` | `settings:manage` |
| `search.minimum_seeders` | `1`; `0` turns the check off. A torrent that reports fewer seeders is rejected with `too_few_seeders`. An indexer's `minimumSeeders` wins when set. Usenet releases and torrents with no seeder count skip the check | `settings:manage` |
| `search.missing_run_limit` | `10`; wanted items per missing-search run, TV searches of a show's search on add, listed movie ids per compat `MoviesSearch`, and TV searches per compat `MissingEpisodeSearch` | `settings:manage` |
| `search.missing_search_delay_ms` | `1000`; pause between two searches of a missing-search run, between a show's search-on-add searches, between searches of a compat command, and between searches of a Wanted selection | `settings:manage` |
| `search.rank_automatic_indexers` | `true`; automatic searches rank indexers by past results for the media kind and quality, search in groups, and stop once a release meets the profile cutoff. Automatic searches, RSS polls and automatic grabs keep part of a query or grab limit free for manual searches and grabs. `false` restores searching every eligible indexer as before. Manual searches are never ranked | `settings:manage` |
| `scoring.protocol_preference` | `none`; a quality profile with no preference of its own inherits it (`prefer_usenet`, `prefer_torrent`, `only_usenet`, `only_torrent` reject or prefer by protocol) | `settings:manage` |
| `scoring.retention_days` | `0`; `0` sets no limit. Above zero, Usenet releases older than this many days are rejected in scoring. The smaller positive limit of this setting and the retention an indexer advertises in its Newznab caps applies | `settings:manage` |
| `downloads.stalled_timeout_minutes` | `360`; `0` is off | `settings:manage` |
| `compat.refresh_interval_seconds` | `5`; minimum seconds between compat-triggered download client polls (`RefreshMonitoredDownloads`) and how long compat `/queue`, `/queue/status` and `/queue/details` reads reuse live client status, from 0 to 86400. `0` turns both bounds off. A value outside that range uses the default | `settings:manage` |
| `automation.paused` | `false`; while `true`, automatic searches (the missing-search task, RSS sync, search on add, failed-download retry, cross-seed searches and compat search commands) are skipped. Manual search still runs. Stored in the database, so the pause survives a restart | `settings:manage` |
| `cross_seed.enabled` | `true`; master switch for cross-seeding. While `false` no search, RSS match or scan starts, and existing torrents and rows stay unchanged | `settings:manage` |
| `cross_seed.categories` | none; comma-separated Torznab or Newznab category ids used by cross-seed searches. Empty uses each target indexer's categories | `settings:manage` |
| `cross_seed.tag` | `cross-seed`; qBittorrent tag put on torrents added as cross-seeds | `settings:manage` |
| `tasks.cross_seed_scan_interval_hours` | `6`; hours between scheduled cross-seed scans (1 to 8760) | `settings:manage` |
| `tasks.rss_sync_interval_minutes` | `30` | `settings:manage` |
| `tasks.missing_search_interval_hours` | `24` | `settings:manage` |
| `tasks.metadata_refresh_interval_hours` | `24` | `settings:manage` |
| `tasks.backup_interval_hours` | `24` | `settings:manage` |
| `auth.session_days` | `30`; sliding session lifetime in days (1 to 3650). Read at startup, so a change applies after a restart | `settings:manage` |
| `auth.require_two_factor` | `off` (`off`, `owners`, `all`) | `settings:manage` |
| `mcp.enabled` | `true`; when `false`, `/mcp` answers 404. Read from `UNSEENARR_SETTING_MCP_ENABLED` or the `settings` table; there is no settings route or form | not editable in the UI or API |
| `ai.daily_token_cap` | `1000000`; daily tokens across all AI chat and rule turns, from 0 to 100000000. Zero is unlimited. Checked before the next provider call | `settings:manage` |
| `ai.provider_timeout_seconds` | `60`; timeout of one AI provider call, from 1 to 300 | `settings:manage` |
| `ai.max_tool_iterations` | `8`; tool iterations in one AI turn, from 1 to 32 | `settings:manage` |
| `ai.max_tool_calls_per_turn` | `16`; tool calls in one AI turn, from 1 to 64 | `settings:manage` |
| `ai.max_tokens_per_turn` | `250000`; tokens in one AI turn, from 1 to 10000000. The turn stops before its next provider call after this many tokens | `settings:manage` |
| `ai.chat_retention_days` | `90`; AI chat threads whose `updated_at` is older are deleted at startup, daily in `ai.chats.prune`, and when the setting changes, from 0 to 3650. Zero keeps every chat. The 90-day default deletes existing threads older than 90 days on the first startup after an upgrade. Set `UNSEENARR_SETTING_AI_CHAT_RETENTION_DAYS=0` before starting the new version, or store 0, to keep them | `settings:manage` |
| `ai.rule_run_retention_days` | `0`; `0` keeps every rule run. Above zero, finished (`ok`, `failed`, `skipped`) AI rule runs whose `finished_at`, or `created_at` when `finished_at` is null, is older are deleted once a day in `ai.rule_runs.prune` and when the setting changes, from 0 to 3650, in bounded batches. Rule runs are pruned before events. Pending and running runs are never deleted. Deleting a finished run resets its rule dedupe key, so the same event can trigger the rule again | `settings:manage` |
| `subtitles.default_profile_id` | none | `subtitles:manage` |
| `subtitles.minimum_score` | `60` | `subtitles:manage` |
| `subtitles.exclude_machine_translated` | `true` | `subtitles:manage` |
| `subtitles.opensubtitles.api_key`, `.username`, `.password` | none (secrets) | `subtitles:manage` |
| `subtitles.opensubtitles.quota` | none; written by Unseenarr from the provider's last answer. Internal state, not an operator setting | not editable |
| `definitions.commit`, `definitions.etag`, `definitions.last_sync_at` | none; written by the definition updater. Internal state, not an operator setting | not editable |
| `tasks.subtitle_search_interval_hours` | `24` | `settings:manage` |
| `tasks.disk_scan_interval_hours` | `24` | `settings:manage` |
| `requests.max_open_per_user` | `20`; `0` is unlimited; counted per library (M11, ADR 0013) | `settings:manage` |
| `requests.expiry_days` | `7`; `0` is never; applied at creation (M11, ADR 0013) | `settings:manage` |
| `tasks.requests_expire_interval_hours` | `24` (M11, ADR 0013) | `settings:manage` |
| `tasks.notifications_delivery_interval_seconds` | `15` seconds; how often due notification deliveries are sent (1-86400, at most 50 per run) | `settings:manage` |
| `notifications.max_attempts` | `3`; sends before a notification delivery is dropped (1-100) | `settings:manage` |
| `notifications.retry_seconds` | `60` seconds; a failed notification delivery waits this long multiplied by the number of attempts made before it is tried again (1-86400) | `settings:manage` |
| `definitions.remote_enabled` | `false`; off until the licence answer in ADR 0016. On: download definition updates from the source | `settings:manage` |
| `definitions.commits_url` | `https://api.github.com/repos/Prowlarr/Indexers/commits/master`; the source's commits endpoint. An https URL, or empty for the default | `settings:manage` |
| `definitions.archive_url` | `https://codeload.github.com/Prowlarr/Indexers/zip`; the archive base, fetched at `{archiveUrl}/{commit}`. An https URL, or empty for the default | `settings:manage` |
| `definitions.custom_folder` | none; absolute path to a user-supplied folder of definition files. Its definitions take priority over downloaded ones | `settings:manage` |
| `definitions.sync_interval_hours` | `24`; hours between scheduled definition updates (1 to 8760) | `settings:manage` |
| `indexer_sync.enable_rss` | `true`; `enableRss` of every feed the sync writes | `indexers:manage` |
| `indexer_sync.enable_automatic_search` | `true`; `enableAutomaticSearch` of every synced feed | `indexers:manage` |
| `indexer_sync.enable_interactive_search` | `true`; `enableInteractiveSearch` of every synced feed | `indexers:manage` |
| `indexer_sync.minimum_seeders` | none; `minimumSeeders` of a synced feed from 0 to 1000000. Empty leaves the field of an existing feed alone and gives a new feed 0 | `indexers:manage` |
| `indexer_sync.public_url` | none; written by a manual sync or takeover when `UNSEENARR_BASE_URL` is not set, so the hourly `indexer_sync.sync` task uses the same base. Internal state, not an operator setting | not editable |

ADR 0014 plans `trakt.client_id` and `tasks.lists_sync_interval_hours`; neither
setting exists yet.

A change to a task interval applies to the running scheduler without a
restart. The current wait keeps its start time and takes the new length.
`automation.paused` is stored in the table, so the pause survives a restart.
`UNSEENARR_SETTING_AUTOMATION_PAUSED` overrides it like every other setting.

`{MediaInfo ...}` naming tokens read the release name. Files are not probed,
and there is no setting for media probing. Changing a naming setting never
renames existing files; `POST /movies/{id}/rename` and
`POST /shows/{id}/rename` apply the templates to a title on request.

`search.missing_run_limit` also bounds a show's search on add and the compat
search commands. `MoviesSearch` processes at most that many listed movie ids
per command, and `MissingEpisodeSearch` runs at most that many TV searches per
command, whether it names a series or asks for every monitored series. The
rest of the request is skipped. `search.missing_search_delay_ms` spaces those
searches. A second compat `RefreshMonitoredDownloads` inside
`compat.refresh_interval_seconds` returns the queued command without polling
the download clients again.

Import sources run sequentially against one source, and a source has at most
one run at a time. A second `POST /api/v1/import-sources/{id}/run` while one is
in flight answers `409 import_running`; separate sources can run together. The
Radarr `GET /movie` and Sonarr `GET /series` answers are streamed one item at a
time, so memory does not grow with the source library size.

Stored in their own tables, not in `settings`: root folders, quality
profiles, quality definitions, custom formats, definitions, indexers, proxies, download clients
(including "remove completed downloads"), import sources, import lists
(design, ADR 0014), users, roles, API keys. Indexers also carry the switch
`enable_cross_seed` (issue #746), off by default, which makes the indexer a
target for cross-seeding. The cross-seed settings page changes the same flag
through `PUT /api/v1/settings/cross-seed` with `settings:manage`. One indexer
field belongs here
in spirit: `minimumDelaySeconds` on the indexer (0 to 86400, default 0)
is the minimum spacing between requests to that indexer and floors how
long the indexer is backed off after a failure before it is used again
(issue #336, see [08-integrations.md](08-integrations.md)); it is set on
the indexer itself, not as a global setting. Per-library request limits
(`request_limits`, M11, ADR 0013) override
`requests.max_open_per_user` and `requests.expiry_days` for one library when
their column is set; they are managed with the library, under
`settings:manage`.

### Environment overrides

`UNSEENARR_SETTING_<KEY>` sets a key of the `settings` table from the
environment. `<KEY>` is the key in upper case with `.` written as `_`:
`tmdb.api_key` is `UNSEENARR_SETTING_TMDB_API_KEY`, `tmdb.language` is
`UNSEENARR_SETTING_TMDB_LANGUAGE`, `tvdb.api_key` is
`UNSEENARR_SETTING_TVDB_API_KEY` and `metadata.provider_order` is
`UNSEENARR_SETTING_METADATA_PROVIDER_ORDER`. Notification delivery settings
use `UNSEENARR_SETTING_TASKS_NOTIFICATIONS_DELIVERY_INTERVAL_SECONDS`,
`UNSEENARR_SETTING_NOTIFICATIONS_MAX_ATTEMPTS` and
`UNSEENARR_SETTING_NOTIFICATIONS_RETRY_SECONDS`. Variables are read once at
startup; an empty value does not override.

- The environment value wins over the table. The table is never written for
  an overridden key, and a secret in the environment is not stored for a
  settings key.
- A request that changes an overridden setting is refused with 409
  `setting_overridden`, naming the variable.
- The settings response lists the overridden fields in `overridden`, so a UI
  can show them as read-only.
- Only settings, not tables: indexers, clients, profiles and the rest cannot
  be declared in the environment. The legacy
  `UNSEENARR_SETTING_PROXY_URL` and `UNSEENARR_SETTING_PROXY_BYPASS_LOCAL`
  pair is the exception and is applied to the `Default` proxy at startup.
- An invalid or out-of-range `UNSEENARR_SETTING_AI_*` override falls back to
  the default and logs a warning.

The old `proxy.url` and `proxy.bypass_local` settings keys are gone; proxies
live in the `proxies` table (docs/04-database.md, issue #719). The matching
environment variables are read at startup and applied to the proxy named
`Default`. `UNSEENARR_SETTING_PROXY_URL` wins over the stored URL and creates
`Default` when the row is missing. `UNSEENARR_SETTING_PROXY_BYPASS_LOCAL`,
when set, wins over the stored bypass; without the URL it updates a stored
`Default` row. The URL is stored encrypted in the row, so the API shows the
address without credentials and never returns them. While a variable is set,
the `Default` proxy response lists the field it controls in `overridden`.
Changing that field, renaming `Default` and deleting `Default` are refused
with 409 `setting_overridden` naming the variable. On upgrade from the old
schema, `m0064_proxies` keeps the indexers whose use switch was on assigned
to `Default` and startup fills the placeholder from the environment; an old
stored proxy URL is replaced by the environment URL. With no environment URL
and no stored proxy, startup removes the placeholder and those indexers
connect directly, as before. Removing an environment variable leaves the
stored `Default` row as it is; edit or delete it in the UI to change it.

`auth.require_two_factor` decides who must have a second factor (an
authenticator app or a passkey) before the API answers: nobody (`off`, the
default), every Owner (`owners`), or every user (`all`). It is read on every
request, so a change applies at once, and the environment variable
`UNSEENARR_SETTING_AUTH_REQUIRE_TWO_FACTOR` overrides the table like every
other setting. The refusal, the routes that stay open while it applies, and
the recovery paths are in [11-security.md](11-security.md), "Two-factor
authentication and passkeys".

`auth.session_days` sets the sliding session lifetime in days (1 to 3650,
default 30). The server reads it when it builds the auth instance at
startup, so a change applies after a restart and sessions created after the
restart use the new lifetime. `UNSEENARR_SETTING_AUTH_SESSION_DAYS`
overrides the table like every other setting. An invalid stored or
environment value falls back to 30 with a logged warning.

## Decisions (2026-11-15)

- Port 7979. It continues the family pattern (Radarr 7878, Sonarr 8989,
  Prowlarr 9696, Bazarr 6767) and none of those apps uses it, so Unseenarr can
  run next to them during a migration.
- No config file. Root folders, profiles, indexers and clients live in
  tables with relations and secrets; a file would be a second source of
  truth for them and would need its own merge rules. No real advantage.
- Environment overrides for database settings: a setting given as
  `UNSEENARR_SETTING_<KEY>` wins and is read-only (see above).
