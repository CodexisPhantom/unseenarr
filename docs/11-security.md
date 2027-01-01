# 11 Security notes

Status: reviewed (2026-11-16). The permission model is in [15-permissions.md](15-permissions.md).

## Threat model

A household server on a home network, sometimes published through a reverse
proxy.

| Threat | Handling |
|---|---|
| A household member does more than their role allows | Server-side permission on every route; no privilege escalation |
| A leaked API key in a companion tool | Keys are scoped to chosen permissions and can be revoked |
| Internet exposure through a reverse proxy | Closed sign-up, strong password hashing, rate-limited login, secure cookies |
| Malicious indexer response or release name | Strict XML parsing; paths built only from sanitised templates; never execute downloaded content. AI tool results are quoted untrusted data, tools are allow-listed by the caller's permissions and risk class, mutating calls wait for approval, and token budgets bound a run |
| Prompt injection through release or file names | The model cannot widen the offered tools, change risk classes, auto-approve a destructive tool or supply a `confirm` flag; every tool call is re-checked by the server |
| Path traversal through folder names, templates or the paths an import source reports | Every target path is checked to stay inside a root folder; a replaced file recorded outside its movie or show folder is never removed |
| Server-side request forgery through user-entered URLs | Only users with `*:manage` may enter URLs; every outbound URL passes the check below |
| Stolen database file | Password hashes only; API keys hashed; integration secrets encrypted with a key that is not in the database |
| A user denies an action, or an account is misused | Audit log |

Out of scope: a hostile Owner, a compromised host, attacks on the download
clients themselves.

## Sessions and cookies

Handled by Better Auth RS (ADR 0006). Required settings:

- Cookie: `HttpOnly`, `SameSite=Lax`, `Secure` when `UNSEENARR_BASE_URL` is https. The session cookie uses `Path=/` so it is sent under any sub-path.
- Session lifetime 30 days, sliding. Configurable.
- Sessions of a disabled user are deleted at once.
- Every `/api/v1` request also reads the disabled flag from the database.
  A session that still exists after the flag is set gets 401, the same
  answer as a missing session. An open SSE stream ends at its next
  revocation check after the flag is set.
- Permissions are loaded per request, never stored in the session.

Measured on the spike server (library defaults, http base URL, 2026-11-16):

- Cookie `better-auth.session_token`, with `HttpOnly; SameSite=Lax; Path=/;
  Max-Age=604800`. No `Secure` flag, as expected on http.
- The default lifetime is 7 days, not 30.

Measured on the mounted router (#30, tests in `crates/api/tests/auth.rs`):

- http or no base URL: `better-auth.session_token`, with
  `Max-Age=<days * 86400>; Path=/; HttpOnly; SameSite=Lax`. The default 30
  days is `Max-Age=2592000`.
- https base URL: `__Secure-better-auth.session_token`, with the same
  attributes and `Secure`.
- The lifetime is the `auth.session_days` setting (default 30 days), read
  at startup. A change applies after a restart. The library moves the
  expiry forward at most once a day.

## Passwords

Hashed by the auth library. Minimum length 10. No composition rules. Login
is rate limited per client IP and path: 3 sign-in requests per 10 seconds
from one client, then 429 (sign-up allows 20 per minute; it stays closed by
policy and only admitted sign-ups succeed). An admission names one email
address. A sign-up for another address is refused and does not spend the
admission. Internal creation holds the sign-up lock, and a public sign-up
request takes the same lock, so a direct request cannot run while an
admission is open. The limiter is enabled
explicitly in `auth::build`, not via `NODE_ENV`, and its
counters live in the database (`rate_limit` table), so they survive a
restart. Limiting is per IP, not per account: an attacker who rotates
addresses is slowed only by the per-IP rule and Argon2id hashing.

Measured on the spike server (2026-11-16):

- The default hasher is scrypt (N = 2^14, r = 16, p = 1), stored as
  `salt:key` in hex. This is the format of Better Auth for TypeScript.
- The library also ships `Argon2PasswordHasher` (Argon2id with the `argon2`
  crate defaults, PHC string). It does not read scrypt hashes.
- The default minimum length is 8; the maximum is 128.

Decision (2026-11-16): Unseenarr uses `Argon2PasswordHasher` and a minimum
length of 10. `crates/api/src/auth.rs` sets both when building the auth
instance. The choice was made before the first user existed, because the
hasher cannot be changed later without resetting every password.

### Changing a password

Any signed-in user changes their own password at Settings, Security
(`PUT /api/v1/me/password`). The request carries the current password and
the new password. The new password follows the same rule as creation: 10 to
128 characters, no composition rules. A wrong current password answers 403
`wrong_password` with a field error on `currentPassword`. Password change
attempts reuse the database-backed limiter from sign-in: 3 requests per 10
seconds per signed-in user and client IP, then 429 `rate_limited`. The change
ends every session of the user, including the
session that made the request, so the next sign-in uses the new password.
API-key callers get 403 `session_required`. The audit row is
`user.password_changed` and records only that the password changed.

An Owner can still set a password for another user on the Users page without
knowing the old one. That path also ends the user's sessions. There is no
email password reset.

## Two-factor authentication and passkeys

Handled by the auth library's two-factor and passkey plugins (ADR 0006),
with the account security page in the settings area of the UI.

- TOTP: a user enrols an authenticator app with their password, verifies a
  code, and is then challenged after the password at every sign-in.
- Recovery codes: enrolment generates 10 backup codes. The UI shows them
  once, after the first verification; each code works once at the sign-in
  challenge ("Use a recovery code instead"). They are the way back when the
  authenticator is lost.
- Passkeys: a user registers a passkey and can sign in with it instead of
  the password on the sign-in page. The relying party is derived from
  `UNSEENARR_BASE_URL`: the RP ID is its host and the allowed origin is its
  scheme, host and port. A sub-path in the base URL never reaches either, so
  passkeys registered at the root keep working under a prefix and the other
  way round. Without a base URL the library takes the RP ID from the request
  host.
- Enforcement: `auth.require_two_factor` (`off` by default, `owners`, or
  `all`; docs/10) makes the setting part of the gate for `/api/v1`. A covered
  user with no second factor — neither an enrolled authenticator nor a
  passkey — gets 403 `two_factor_required` on every route except
  `GET /api/v1/me`, which reports `twoFactorRequired`. The UI sends such a
  user to the account security page. The library's enrolment routes under
  `/api/auth` are a separate mount and stay open, so enrolment and a recovery
  code remain reachable. API-key callers are exempt: a key is a machine
  credential with scoped permissions, and companion tools cannot enrol.
  Turning enforcement on locks nobody out of sign-in; it only refuses the
  API until the second factor exists.

Measured in the integration tests (`crates/api/tests/auth.rs`, #325): TOTP
enrolment challenges the next password sign-in, a recovery code finishes it
once and is then refused, passkey registration options carry the base URL
host as RP ID under a sub-path, enforcement blocks `/api/v1` until enrolment
(or a passkey) satisfies it, and the Owner reset below clears the
enrolment. A passkey sign-in ceremony itself needs a browser authenticator
and is not covered there; the server side it talks to (option generation
with the right RP ID and origin) is.

### Locked out: the way back in

In order:

1. A recovery code at the sign-in challenge (above).
2. Owner-assisted reset: an Owner calls
   `POST /api/v1/users/{id}/two-factor-reset` (Users page, "Reset 2FA"; the
   Owner role only, recorded as `user.two_factor_reset`). It deletes the
   enrolment and its recovery codes and ends the user's sessions. Passkeys
   stay. The user then signs in with the password alone and enrols again.
   This needs an Owner who can sign in — for a locked-out Owner, another
   Owner.
3. The sole Owner with neither factor nor recovery code has no web path.
   The operator path, with the server stopped and a backup of the database
   at hand, is to clear the enrolment in SQLite and re-enrol after sign-in:

   ```
   sqlite3 unseenarr.db "DELETE FROM twoFactor WHERE userId =
   (SELECT id FROM \"user\" WHERE email = 'owner@example.com');
   UPDATE \"user\" SET twoFactorEnabled = 0
   WHERE email = 'owner@example.com';"
   ```

   Sessions issued before stay issued; revoke them from the users API (a
   password change ends them) if needed.

## CSRF

- Auth endpoints: the library's origin check. Measured on the spike server
  (2026-11-16): a sign-in with a foreign `Origin` returns 403
  `INVALID_ORIGIN`; a request without `Origin` is accepted (curl, companion
  tools); the body must be `application/json` or
  `application/x-www-form-urlencoded`, anything else returns 415.
- `/api/v1`: the permission middleware (`enforce` in
  `crates/api/src/access.rs`, #315) checks cookie-authenticated requests that
  change state (all methods except GET, HEAD and OPTIONS). When an `Origin`
  header is present it must match the origin of `UNSEENARR_BASE_URL`; when no
  base URL is configured it must match the request `Host`. A present but
  mismatching or malformed `Origin` (including `null`) returns 403
  `invalid_origin`. A request without `Origin` is accepted, as on the auth
  endpoints: browsers always send `Origin` on state-changing requests, so an
  absent header means a non-browser client. Routes with a body also require
  `Content-Type: application/json` through the JSON extractor. The public
  setup route is not cookie-authenticated and is not covered; it only answers
  while no user exists.
- API-key requests have no cookie and need no CSRF check.

## MCP

- `/mcp` is Streamable HTTP. It accepts only `Authorization: Bearer <key>`;
  session cookies, `X-Api-Key` and `?apikey=` do not authenticate it.
- The `Host` header must match the host and port of `UNSEENARR_BASE_URL` when
  that is set. Without a base URL it must be a valid authority.
- A present `Origin` header must be an `http` or `https` origin matching
  `UNSEENARR_BASE_URL`, or the request `Host` when no base URL is set. A
  missing `Origin` is accepted for non-browser clients.
- `mcp.enabled` (default `true`) turns the endpoint off; a disabled `/mcp`
  answers 404. When enabled, every request still needs a key.
- MCP write tools run with the key's permissions. Destructive or security
  relevant tools, including settings, task runs, indexer, download client and
  notification writes and every delete, are only listed and callable for
  clients that declare form elicitation. A destructive
  call asks the client to confirm, and the confirmation is sealed to the API
  key and the exact arguments with an HMAC-SHA256 tag, a random single-use
  nonce and a two minute expiry. The response must have action `accept` and
  `confirm: true` in its content. A confirmation flag in the tool arguments is
  never accepted. Clients on the 2026-07-28 protocol receive the request as
  multi round-trip input. A 2025-11-25 client that declares elicitation gets a
  session bound to its API key in the session manager, and the binding is
  removed when the session closes. Routes only use the stateful service when
  the binding equals the caller key. Other legacy clients stay stateless.
  Legacy sessions are capped at 8 per API key and 64 in total; a new session
  over the cap answers 429 or 503. Expired confirmation nonces are evicted and
  the outstanding set is bounded.
- `/mcp` checks the POST Content-Type and Accept headers before buffering the
  body. Stateless POST bodies are limited to 4 MiB (413 for length over the
  limit, 400 for other body errors).

## AI agent

- Chat and rule turns run tools through the same in-process API router with
  the caller's `Caller`, so a tool gets the same validation, library scope and
  audit row as a direct API call. The tool catalog carries the risk class and
  required permission of each route; the caller only sees tools it may use.
- Tool results return to the model as quoted, truncated data with a source
  label, the provider API key removed and the 8,000 character cap.
  Release names, file names, metadata and provider text stay untrusted.
  Model output never reaches SQL, paths or a shell.
- Configuration tools never accept or return a secret, connection URL,
  username or host path. Their inputs refuse those fields with
  `deny_unknown_fields`. Custom format specifications keep unknown extra
  fields, because Radarr-style specifications include them. Results remove
  `url`, `username`, `localPath`,
  `remotePath`, the recycle bin `path`, the import `filesystemWarning` and
  task `lastError`; root folders return only the id, media kind, library id
  and last path component. People enter connection details in the web
  interface.
- Settings writes, task runs, indexer, download client and notification
  writes, blocklist removals, and every delete are destructive or security
  relevant. They wait for a person, never auto-approve and MCP clients must
  confirm them. Quality profile, custom format, quality size, language
  profile, tag and TRaSH apply and sync writes, title adds and monitoring,
  automatic searches, request decisions, subtitle scans and downloads, and
  collection changes are mutate.
- Mutating calls are stored in `ai_approvals` with the exact arguments and
  wait for a person to approve them. The approval flow reloads the approver's
  live permissions and library scope. Destructive tools are never
  auto-approved and a `confirm` argument is refused.
- Each turn has limits (`ai.max_tool_iterations`, `ai.max_tool_calls_per_turn`,
  `ai.max_tokens_per_turn`, provider timeout) and every provider call records
  its tokens in `ai_token_usage`, using reported usage or an estimate for a
  failed, truncated or timed-out call. A rule or global daily cap stops the run
  before the next provider call and is audited as `ai.budget_exceeded`.
- Provider API keys are encrypted at rest like other integration secrets and
  are never written to logs, audit rows, tool results or chat transcripts.
- Tests use hostile release and file name fixtures (`fixtures/ai`) through the
  real tool allow-list and approval code, not only prompt assertions.

## Secrets at rest

| Secret | Storage |
|---|---|
| User passwords | Argon2id hash (auth library, see Passwords) |
| Unseenarr API keys | SHA-256 hash; shown once at creation; a short prefix is stored for display |
| Indexer keys (including keys of indexers imported from Prowlarr), download client passwords, TMDB key, proxy URLs and credentials, import source keys, notification target URLs, Trakt client id (design, ADR 0014) | In SQLite, encrypted (ADR 0011) |

Encryption of integration secrets:

- `UNSEENARR_SECRET` must be at least 32 characters long and contain at
  least 10 different characters. The server refuses to start with a shorter
  value, or a value with fewer different characters, from the environment
  or from the secret file. Length alone is not enough, since a repeated
  value such as 32 copies of one character holds almost no entropy. The
  generated secret file holds 64 hex characters. A random value from the
  operating system, such as `openssl rand -hex 32`, meets both rules.
- An encryption key is derived from `UNSEENARR_SECRET` with HKDF, separate from
  the auth signing key.
- Each value is encrypted with an AEAD cipher (XChaCha20-Poly1305) and a
  random nonce, and stored as `v1:<nonce>:<ciphertext>`. The version prefix
  allows a later key or cipher change.
- One helper in `crates/db` encrypts on write and decrypts on read. No other
  code sees ciphertext.
- The `crates/db` repositories refuse to write a secret that is not in
  `v1:...` ciphertext form, and the secret-bearing entities redact those
  fields in `Debug` output, so a plain-text secret cannot be stored or
  logged by accident. An indexer imported from Radarr or Sonarr without a
  key stores an empty value and, like an imported qBittorrent client with no
  password, arrives disabled. The user enters the key or password and enables
  the entry before use. Import never tests the masked source credential.
- A value that cannot be decrypted (wrong or lost `UNSEENARR_SECRET`) is
  reported as "secret must be re-entered"; the app still starts.
- A backup needs both the database and the secret. A stolen database file
  alone does not reveal the secrets.

Secrets are write-only in the API for users without `*:manage` on that
resource, and never appear in logs or in the audit log.

## Outbound URL check

Indexers, download clients, import sources and AI providers are often on the
local network, so private addresses cannot be blocked. The check is:

- Scheme `http` or `https` only (proxy: also `socks4`, `socks5` and `socks5h`).
- No link-local addresses (`169.254.0.0/16`, `fe80::/10`), which include the
  cloud metadata address, and no unspecified, broadcast or multicast
  addresses.
- The check runs on the resolved IP address at connect time, not only on
  the text of the URL, so a DNS name cannot point at a blocked address.
  Through a proxy the target name is resolved by the proxy, so this
  resolved-address check does not apply to a proxied target; the check on
  the URL text itself still does. A target that bypasses the proxy gets
  the resolved-address check.
- Proxy environment variables (`HTTP_PROXY` and others) are ignored. Named
  proxies in the `proxies` table apply to indexer traffic only; an indexer
  assigned to a proxy fails rather than connecting directly when that proxy
  cannot be used. HTTP, HTTPS and SOCKS5 proxies resolve the target name, so
  the resolved-address check does not apply to their targets; SOCKS4 resolves
  the target name locally and keeps the check.
- Release files (`.torrent` and NZB) are fetched by Unseenarr itself through
  the indexer client, not by a download client. The request URL and every
  redirect pass the checks above, and the body is capped at 4 MiB before
  buffering. A redirect to a `magnet:` link is not fetched; the magnet link
  is passed to qBittorrent as the release's magnet. A body that is not a
  torrent or NZB is refused. The indexer URL and its key never reach the
  download client for a release file.
- A URL that another service fetches itself passes the scheme and literal
  address checks above: the `addurl` helper for SABnzbd and the `add` helper
  for an http torrent URL in qBittorrent. Release grabs upload files instead
  and do not use these helpers. Unseenarr also resolves the name itself and
  refuses the URL when any resolved address is blocked. When the name does
  not resolve here, the other service resolves it its own way, as with a
  proxied target. A name that rebinds between this check and that fetch can
  still reach a blocked address through the other service. Unseenarr cannot
  pin the other service's resolution, so that case cannot be prevented from
  here. Only the first URL is checked. The fetching service follows
  redirects itself, so a public host can redirect it to a blocked address
  after this check has passed, and Unseenarr never sees the redirect target.
  Running the download client on a network that cannot reach internal
  addresses removes that risk.
- The blocked classes are link-local
  (`169.254.0.0/16`, `fe80::/10`), unspecified, broadcast and multicast,
  literal and resolved, for our own requests and for forwarded URLs.
- Redirects on ordinary outbound requests are followed only to the same
  scheme, host and port, or from HTTP to HTTPS on the same host with default
  ports, at most 5.
- Release-file downloads use a separate redirect policy. A redirect may cross
  hosts, as Prowlarr or Jackett redirects to a tracker or a CDN, at most 5
  hops. Every hop passes the checks above, including the resolved-address
  guard at connect time, and an HTTPS download never redirects to HTTP. The
  download request sets no credential or cookie headers, reqwest drops
  Authorization and Cookie when the host or port changes, and Referer is
  disabled so the query string of the download URL, which can hold an indexer
  key or tracker passkey, never reaches another host. A redirect hop cannot
  reach any address that a direct download URL from the indexer could not
  reach: the same scheme, literal-address and resolved-address rules apply on
  every hop. Through the indexer proxy the same limit as for a direct proxied
  URL applies, because the proxy resolves the target name. The body cap stays
  4 MiB, and a non-2xx download answer is read only as an 8 KiB prefix for an
  indexer error element.
- "Test" endpoints return a status and a short message, never the raw
  response body.

## Audit log

Append-only table `audit_log`. Read with `system:audit` at
`GET /api/v1/audit-log` and on a page in the system section.

Recorded: sign-in and failed sign-in, sign-out, setup, ownership transfer;
create, change, disable and delete of users, and every two-factor reset of a
user; role and direct-grant changes;
API key creation and revocation; settings changes; create, change and delete
of indexers, download clients, AI providers, root folders, quality profiles
and custom formats; create, change, reorder, delete, run and failed run of
import sources; create, change, delete and sync of import lists and the adds a
sync makes (design, ADR 0014: the adds are the normal `movie.created` /
`show.created` rows with the list id in `data`, and the Trakt client id is
never in a row); movie deletion with files; every release grab, including free-text grabs and the matched movie or show id; backup and restore;
and every request transition (M11, ADR 0013): created, approved, denied,
cancelled, fulfilled, failed and expired, with the target ids, library and
deny or failure reason where there is one. An Owner approving their own
request is recorded like any approval.

Each row has the time, the actor (user and, if used, API key), the action,
the target, changed field names with old and new values, and the IP address.
Secret values are never written, only the fact that a secret changed. An MCP
tool row targets the tool by name, or the resource URI for an unknown resource
read, and carries the key id in `apiKeyId`.

Action names are `area.verb`: `auth.sign_in`, `auth.sign_in_failed`,
`auth.sign_out`, `setup.completed`, `user.created`, `user.updated`,
`user.password_changed`, `user.deleted`, `user.two_factor_reset`,
`user.permissions_changed`, `owner.transferred`, `role.created`, `role.updated`,
`role.deleted`, `quality_profile.created`, `quality_profile.updated`,
`quality_profile.deleted`, `root_folder.created`, `root_folder.deleted`,
`ai.provider_created`, `ai.provider_updated`, `ai.provider_deleted`,
`ai.tool_called`, `ai.tool_denied`, `setting.updated`, `api_key.created`,
`api_key.revoked`, `mcp.tool_called`, `mcp.tool_denied`,
`notification.created`, `notification.updated`, `notification.deleted`,
`request.created`, `request.approved`, `request.denied`, `request.cancelled`,
`request.fulfilled`, `request.failed`, `request.expired` (M11, ADR 0013;
the expiry task's actor is the system), `release.grabbed` (library and
free-text grabs; `data` carries `standalone` and any matched `movieId` or
`showId`), `import_source.created`,
`import_source.updated`, `import_source.deleted`, `import_source.reordered`,
`import_source.run`, `import_source.run_failed` (created, deleted and run rows
carry the source name and kind; an updated row carries changed fields with old
and new values, a supplied `apiKey` and a changed `url` are recorded as
`"changed"`; a reordered row carries `sources` with each source `id`, `name`
and `kind` in the new order; a failed run carries the source name, kind and
problem `code` and never its detail; no import source row carries its API key
or URL credentials), `import_list.created`, `import_list.updated`,
`import_list.deleted`, `import_list.synced` (design, ADR 0014; a scheduled
sync's actor is the system and its data carries counts only). A sign-in row
carries the method
in `data`: `password`, `passkey`, `totp`, `backup_code` or `otp`. A
password sign-in that stops at the two-factor challenge records nothing.
The verify request that finishes it records the sign-in, and a wrong code
records a failed sign-in. Confirming TOTP enrolment while already signed
in records nothing. A failed passkey or two-factor attempt names no user
and no email. A failed password sign-in names the email that was tried
and no user. AI tool audit rows carry `tool` and `outcome` (`ok`, `failed`,
`denied` or `unknown`) in `data`; a refused call writes `ai.tool_denied` and
a repeated identical call is not audited again. The address is the peer of the
connection, or, when that peer is in `UNSEENARR_TRUSTED_PROXIES`, the
rightmost untrusted entry of its `X-Forwarded-For` header (the same
resolution the sign-in rate limiter above uses). AI rule runs also record
`ai.rule_run`. A rule or global daily token cap writes `ai.budget_exceeded`
with target `ai_rule`, the rule and run ids and `limit` (`rule` or `global`).
A manual run request writes `ai.rule_run` with status `pending` and trigger
`manual`.
A chat turn that reaches the global daily cap writes `ai.budget_exceeded` with
target `ai_thread` and `{"limit":"global"}`. Nothing in the app updates a row.
Rows are deleted only by retention pruning.
`audit_log.retention_days` defaults to `0`, which keeps every row. A
value above zero deletes rows older than that many days, once a day in
the `audit_log.prune` task and at once when the setting changes. The
audit row for a setting change is written after that prune, so a change
never deletes its own record. AI chats use `ai.chat_retention_days` (default
90, zero keeps all) and are deleted by `ai.chats.prune`, at startup and when
the setting changes. The prune closes streams of deleted threads and deletes
`ai_token_usage` rows older than the current UTC day. Because the default is
90 days, the first startup after an upgrade deletes existing threads older
than 90 days unless `UNSEENARR_SETTING_AI_CHAT_RETENTION_DAYS=0` is set before
starting. Events use `events.retention_days` (default 0) in `events.prune`.
AI rule runs use `ai.rule_run_retention_days` (default 0) in
`ai.rule_runs.prune`, which deletes only finished runs. Both default to 0 and
keep every row.

Note: the compat API accepts `?apikey=` because Seerr sends it that way. Keys
in URLs can end up in proxy logs. Document this for users.

## Network exposure

- One port. No other listener.
- `/api/v1/health` is the only unauthenticated endpoint after setup, besides
  login and static UI files. Its body is limited to the version, database
  status and ping latency, process start time and uptime, whether the
  scheduler is attached and aggregate scheduled-task counts. It carries no
  task names, errors, library data or secrets; expose it only where that
  metadata is acceptable.
- `/api/v1/metrics` needs `system:metrics` and exposes counters, histograms and
  queue counts, never ids, paths, titles or credentials.
- While no user exists, only the setup page and its endpoint work. Run first
  setup before exposing the server.

## VPN boundary

Only qBittorrent runs inside the Gluetun network. Unseenarr is not behind the
VPN and reaches qBittorrent on the Gluetun container's published port.

## Reverse proxy

Run first setup before exposing the server (see "Network exposure" above;
the compose example binds `127.0.0.1` for this reason). Worked Caddy and
nginx examples are in [13-deployment.md](13-deployment.md), "Reverse
proxy".

- Set `UNSEENARR_BASE_URL` to the public https URL. It drives secure
  cookies and the CSRF origin check. The server refuses to start when the
  value is set and is not an absolute `http` or `https` URL with a host.
- `UNSEENARR_TRUSTED_PROXIES` lists trusted proxies as comma-separated
  CIDRs. When the peer is in the list, the audit log and the per-IP login
  rate limit use the rightmost untrusted entry of `X-Forwarded-For`, and
  feed links accept `X-Forwarded-Proto`. When the peer is not in the list,
  they record the peer address and feed links use `http`. See
  [10-configuration.md](10-configuration.md).
- The proxy must not buffer `/api/v1/events` (SSE).
- Use a subdomain. Sub-path hosting (`/unseenarr`) works through the base
  URL path; the proxy must then forward the full prefix without stripping
  it.

## Backups

The SQLite file contains password hashes and encrypted integration secrets.
The secret file decrypts them. Treat a backup that holds both as sensitive. See [13-deployment.md](13-deployment.md).

## Decisions (2026-11-15)

- Integration secrets are encrypted at rest.
- An audit log exists in V1.
- Outbound URLs are restricted as described above.

## Open questions

Answered (2026-11-16):

- Audit log retention (issue #372): `audit_log.retention_days` defaults
  to `0` and keeps every row. A value above zero prunes older rows daily
  and on change. See [10-configuration.md](10-configuration.md).

- Rotation of `UNSEENARR_SECRET`: no rotation command in V1. A changed or lost
  secret means the integration secrets are entered again, and the UI shows
  which ones cannot be read. The `v1:` prefix of the stored values leaves
  room for a re-encryption command later.
