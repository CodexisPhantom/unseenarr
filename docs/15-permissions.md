# 15 Accounts and access control

Status: reviewed (2026-11-16). Decisions: ADR 0006 (authentication), ADR 0007 (authorization).

## First run

1. While the `user` table is empty, the app serves only the setup page,
   `POST /api/v1/setup`, the health check and static files. Everything else
   returns 503 with code `setup_required`.
2. The setup endpoint creates the first user and assigns the Owner role in
   one transaction.
3. After that the setup endpoint returns 409 for good. Public sign-up never
   exists. Only users with `users:manage` create accounts. An internal
   creation admits one named email address, and the public sign-up route
   waits behind the same lock the internal creation holds.

## Permission catalog

Fixed in code as a Rust enum in `crates/core`. Format `resource:action`. A test
in `crates/core` compares this table with the enum.

| Permission | Meaning |
|---|---|
| `library:read` | See movies, collections, files and tags |
| `library:add` | Add a movie; add a profile to a movie |
| `library:edit` | Edit a movie or show, its tags and monitored state; rename its files; move it to another root folder in a library the user may edit; monitor a collection; create, rename and delete tags |
| `library:delete` | Remove a movie, with or without files |
| `search:run` | Start a manual or automatic search, including the free-text search across indexers |
| `release:grab` | Send a chosen release to a download client; a free-text match to a library movie or show also needs this permission in the target's library |
| `queue:read` | See downloads, seeding torrents, cross-seed matches and their progress |
| `queue:manage` | Remove, retry or blocklist downloads; confirm a removal with an open seeding obligation; match a failed import to a movie or show, and map a failed TV import's files to episodes; send a free-text release with no library match to a download client |
| `import:run` | Adopt a library folder; import files from a folder on the server (a download client's local path only with `import:run` in every library); run an import from Radarr/Sonarr/Prowlarr. An import adds new root folders only with `settings:manage` |
| `subtitles:manage` | Create, edit and delete language profiles; set the language profile of a movie and the default profile; scan for, search, download and delete subtitles (M10) |
| `indexers:read` | See indexers without secrets |
| `indexers:manage` | Create, edit, delete and test indexers, including seeding rules; manage indexer sync to companion apps |
| `clients:read` | See download clients without secrets |
| `clients:manage` | Create, edit, delete and test download clients |
| `profiles:read` | See quality profiles, qualities, quality definitions, custom formats and the TRaSH guide browser |
| `profiles:manage` | Create, edit and delete quality profiles and custom formats; edit quality definitions; apply TRaSH guide items |
| `settings:read` | See settings and root folders |
| `settings:manage` | Change settings, cross-seed settings and root folders |
| `users:manage` | Create, edit, disable and delete users; assign roles and direct grants |
| `roles:manage` | Create, edit and delete roles |
| `apikeys:manage` | Manage API keys of other users |
| `system:logs` | Read logs |
| `system:backup` | Create and download backups; restore |
| `system:tasks` | See scheduled tasks and run them now |
| `system:audit` | Read the audit log |
| `system:metrics` | Read the Prometheus metrics surface (`GET /metrics`) |
| `requests:create` | Create a request for a movie or show, list and cancel own requests, use the requester lookup; scoped per library |
| `requests:approve` | See the approver inbox for a library, approve (which fulfils through the normal add), deny and retry fulfilment; scoped per library |
| `ai:chat` | Use the assistant: own chat threads, and approve or deny the pending tool calls of those threads |
| `ai:manage` | Create and change AI providers and rules, and see pending approvals of other users |

Monitoring a collection uses `library:edit` in the library of its root folder.
Adding the collection's missing movies does not also check `library:add`
([05-api.md](05-api.md#collections)).

Every user manages their own API keys without a permission. Managing own keys
needs a session, so an API key caller cannot list, create or revoke keys at
`/me/api-keys`.

## Request flow (ADR 0013)

Decided in the request design (#139, ADR 0013). The two permissions above
joined the catalog with #395. The endpoints landed with #396 and the pages with
#397.

Rules that come with them:

- Approval needs `requests:approve` in the request's library, is refused for
  the requester (the Owner may approve their own request), and fulfilment
  additionally needs the approver's `library:add` in that library at that
  moment. Nobody gains `library:add` from approving.
- The Member template keeps `library:add` and gains `requests:create`
  for new roles. Existing roles and grants do not change.
- Escalation and library scoping follow the existing rules with no additions:
  an editor can only grant `requests:*` they hold for the target libraries.

## AI agent and MCP (ADR 0015)

Decided in the AI and MCP design (#518, ADR 0015). Both permissions joined
the catalog above with #521.

Rules that come with them:

- A tool call, from chat, from a rule or from MCP, needs the permission of the
  underlying action in the caller's libraries. `ai:chat` never widens it. A
  caller does not see tools it cannot use.
- A rule runs as the user who created it. It stops when that user is disabled,
  loses `ai:manage` or a permission the rule's tools need, or must enrol a
  second factor under `auth.require_two_factor`. Only the creator
  may change what the rule does or re-enable it. Another `ai:manage` user may
  only disable or delete it. Creating a rule and changing its behavior need a
  session, not an API key, because a key holds only a subset of its owner's
  permissions; an `ai:manage` key may still disable or delete a rule.
- Approving a pending call re-checks the approver's permissions at that moment.
  A live grant that lacks the tool permission refuses the approval and marks
  it denied. A narrower API key answers 403 and leaves the row pending.
- A pending approval stores the exact model arguments and expires after 24
  hours. Denied and expired calls never run. Destructive tools never
  auto-approve, including `remove_queue_item` because `removeFromClient`
  defaults to true.
- Daily token caps and per-turn limits apply before the next provider call.
  `ai_rules.max_tokens_per_day` and `ai.daily_token_cap` stop an over-budget
  run, and `ai.provider_timeout_seconds`, `ai.max_tool_iterations`,
  `ai.max_tool_calls_per_turn` and `ai.max_tokens_per_turn` bound a turn.
  Chat retention (`ai.chat_retention_days`, default 90 days) deletes old
  threads and their messages and approvals, closes their streams and prunes
  token usage rows older than the current UTC day. The 90-day default applies
  on the first startup after an upgrade, so set
  `UNSEENARR_SETTING_AI_CHAT_RETENTION_DAYS=0` before starting to keep older
  threads.
- MCP has no permission of its own: the API key's permission subset decides
  what the key may do over MCP. An allowed call or resource read is recorded as
  `mcp.tool_called` and a refused one as `mcp.tool_denied`, both with the key
  id. Destructive MCP tools are listed and callable only for clients that
  declare form elicitation. Each destructive call needs a fresh confirmation
  sealed to the API key and exact arguments, valid for two minutes, with a
  single-use nonce and an explicit `confirm: true` in the accepted response
  content. A confirm flag in tool arguments is never accepted. Invalid
  destructive arguments audit `mcp.tool_denied`. Legacy elicitation sessions
  are bound to the API key and capped at 8 per key and 64 in total.

## Import lists (design, ADR 0014)

Decided in the import list design (#462, ADR 0014); the permissions join
the catalog above with their implementation, so this section is not part
of the catalog yet:

| Planned permission | Meaning |
|---|---|
| `lists:read` | See import lists and their last sync snapshot; scoped per library, held in every library a list targets |
| `lists:manage` | Create, change, delete, test and manually sync import lists; scoped per library, held in every library a list targets |

Rules that come with them:

- A sync adds movies and shows, so creating or changing a list and running
  one by hand additionally need `library:add` in every library the saved
  root-folder pairs target; create and change check it at save time and a
  manual sync checks it when run. Delete and test need only `lists:manage`.
  When a pair moves, `lists:manage` is needed in the old and the new target
  libraries. The scheduled sync runs as the system (like the
  monitored-collection refresh) and re-checks only that the stored pairs
  still exist and match their kind; it never widens a saved list.
- Visibility follows the same all-targets rule: a caller without
  `lists:read` in one of a list's target libraries does not see the list
  at all, and gets 404 for it, as for a movie outside their scope.
  `lists:manage` follows the same all-targets rule; a caller without the
  route's permission in one target library gets 404.
- The Member and Read-only templates do not gain either permission. The
  Admin template pre-fills every permission in the catalog, so it includes
  these permissions for roles created after they join the catalog; existing
  roles and grants do not change. The Owner holds both automatically once
  they exist.
- Escalation follows the existing rules with no additions: an editor can
  only grant `lists:*` they hold for the target libraries.

## Owner role

- Built in. Has every permission, including ones added in later versions.
- Cannot be edited or deleted.
- At least one enabled user must hold it. The last Owner cannot be disabled,
  deleted or lose the role.
- Only an Owner can modify an Owner or grant the Owner role.

- Ownership transfer: an Owner opens "Transfer ownership", picks an enabled
  user and confirms with their own password. In one transaction the target
  gets the Owner role and the current Owner loses it (and keeps or receives
  another role chosen in the dialog). Only the Owner role moves. The old
  Owner's other roles and direct grants stay. The action is written to
  the audit log and both users' sessions reload their permissions.
  Granting the Owner role to a second user without giving it up stays
  possible.

## Custom roles

- A named set of permissions, stored in the database, managed in the UI.
- A user can have several roles. `crates/db` loads their roles, direct grants
  and library scopes; `crates/core` computes the effective permissions as the
  union of all roles and the user's direct grants.
- A user without a role or grant can log in and sees nothing.
- Templates on the roles page only pre-fill the form:

| Template | Permissions |
|---|---|
| Admin | Every permission in the catalog at the time the role is created, listed explicitly. Does not gain future permissions; the Owner-only rules still apply |
| Member | `library:read`, `library:add`, `search:run`, `queue:read`, `requests:create` |
| Read-only | `library:read`, `queue:read` |

## Direct grants

A permission can be given to one user without creating a role, for example
`queue:manage` for one family member. Stored in `user_permissions`.

- Grants only add. There is no "deny" entry; a deny rule would make the
  effective set hard to predict.
- The users page shows roles and direct grants separately, and the effective
  set with the source of each permission.

## Escalation rules

- With `roles:manage`: a role may only contain permissions the editor holds
  across all libraries, or be held by the Owner. Role content is server-wide
  (a role carries no library scope of its own), so creating, editing or
  deleting a role whose current or new content contains a permission the
  editor holds only for some libraries is refused.
- With `users:manage`: only roles whose permissions the editor fully holds
  (including the target library scope) can be assigned or removed, and only
  permissions the editor holds for the target library scope can be granted
  directly or taken away.
- Nobody but an Owner can change an Owner's account, roles or password.
- The Owner role always applies to all libraries and cannot be scoped.
- The API enforces the self-lockout guard: a change that would leave the
  caller without a usable path to `roles:manage` is refused with 409
  `last_roles_manage`. This covers changing the caller's own roles or direct
  grants, and editing or deleting a role the caller holds. The guard checks
  library scopes: a caller who holds `roles:manage` over all libraries must
  keep an all-library path, and a caller with a scoped path must keep a
  non-empty one. Self-disable and self-delete are not covered and stay under
  `users:manage`; an Owner can always recover. The last-Owner rule still
  applies to the Owner role.

## API keys

- Belong to a user. Limited to a chosen subset of that user's permissions.
- Effective permissions of a key = chosen subset ∩ the user's current
  permissions. Removing a role from the user narrows the key at once.
- Keys of a disabled user stop working.
- Shown once at creation. Stored hashed.
- Listing, creating and revoking own keys needs a session. A request with an
  API key gets 403 with code `session_required` on those routes. Changing a
  password also needs a session and the current password.
- Accepted as `X-Api-Key` header or `?apikey=` query on `/api/v1` and the
  compat APIs. `/mcp` accepts only `Authorization: Bearer <key>`; cookies,
  `X-Api-Key` and `?apikey=` are refused there.

## Enforcement

- Server-side only. Each `/api/v1` route declares one permission, authenticated,
  or public. Compat routes declare their access rule in their own router.
  `POST /command` accepts either `search:run` or `queue:read` at the gate and
  checks the command name in the handler.
- An Axum extractor resolves the caller (session or API key), loads roles and
  permissions for this request, and checks. Nothing is cached in the session.
- 401 without valid credentials, 403 when the permission is missing.
- A disabled account gets 401 on every `/api/v1` request. The extractor
  reads the disabled flag with the grants, so a surviving session row does
  not keep access.
- `x-permission` in OpenAPI is generated from the same declaration.
- `GET /api/v1/me` returns user, roles and effective permissions. The UI
  hides what the user cannot do; security never depends on that.
- A search started as a side effect needs its own permission: `searchOnAdd`
  on `POST /movies` and `POST /shows` (and `searchForMovie`, Sonarr
  `searchForMissingEpisodes` and `searchForCutoffUnmetEpisodes` in the compat
  APIs) searches only when the caller holds `search:run` in the added title's
  library. The add route
  itself needs `library:add`; without `search:run` there the title is added
  and no search runs. The add dialogs likewise hide "Search when added" in a
  library where the user lacks `search:run` and never send
  `searchOnAdd: true` without it.
- SSE events are filtered by permission when sent.
- Secrets are write-only for callers without `*:manage` on that resource.

## Route-to-permission table

The generated OpenAPI document is authoritative. This table mirrors it. The
`/api/auth` mount is the Better Auth RS router and is not in OpenAPI or this
table. Sign-in and sign-out are public; the library enforces its own origin
and session rules, and the two-factor and passkey challenge routes stay
reachable during sign-in and enrolment ([11-security.md](11-security.md)).

| Route | Permission |
|---|---|
| `GET /health`, `GET /setup` (status), `POST /setup` | public |
| `GET /me` | authenticated, no permission |
| `PUT /me/password` | authenticated; session only, current password required |
| `GET /me/api-keys`, `POST /me/api-keys`, `DELETE /me/api-keys/{id}` | session only, no permission |
| `GET /permissions` | authenticated, no permission (the catalog is not secret; the users page needs it) |
| `GET /roles`, `POST /roles`, `PATCH /roles/{id}`, `DELETE /roles/{id}` | `roles:manage` |
| `GET /assignable-roles`, `GET /assignable-libraries` | `users:manage` |
| `GET /users`, `POST /users`, `PATCH /users/{id}`, `DELETE /users/{id}`, `PUT /users/{id}/permissions` | `users:manage` |
| `POST /users/{id}/two-factor-reset` | `users:manage`; the handler requires the Owner role (docs/11-security.md) |
| `POST /owner/transfer` | authenticated; the handler requires the Owner role and the password |
| `GET /audit-log` | `system:audit` |
| `GET /api-keys`, `DELETE /api-keys/{id}` | `apikeys:manage` |
| `GET /movies`, `GET /movies/{id}`, `GET /movies/{id}/files`, `GET /collections`, `GET /collections/{id}`, `GET /tags` | `library:read` |
| `GET /import-exclusions`, `GET /shows`, `GET /shows/{id}`, `GET /wanted` | `library:read` |
| `GET /language-profiles`, `GET /movies/{id}/subtitles`, `GET /shows/{id}/subtitles`, `GET /settings/subtitles` | `library:read` |
| `POST /language-profiles`, `PUT /language-profiles/{id}`, `DELETE /language-profiles/{id}`, `PUT /movies/{id}/language-profile`, `POST /movies/{id}/subtitles/scan`, `GET /movies/{id}/files/{fid}/subtitles/search`, `POST /movies/{id}/files/{fid}/subtitles/download`, `DELETE /movies/{id}/subtitles/{sid}`, `PUT /shows/{id}/language-profile`, `POST /shows/{id}/subtitles/scan`, `GET /shows/{id}/files/{fid}/subtitles/search`, `POST /shows/{id}/files/{fid}/subtitles/download`, `DELETE /shows/{id}/subtitles/{sid}`, `PUT /settings/subtitles` | `subtitles:manage` |
| `GET /movies/lookup`, `POST /movies`, `POST /movies/{id}/profiles`, `GET /shows/lookup`, `POST /shows`, `POST /shows/{id}/profiles` | `library:add` |
| `POST /shows/{id}/aliases`, `DELETE /shows/{id}/aliases`, `DELETE /shows/{id}/aliases/{title}` | `library:edit` |
| `PATCH /movies/{id}`, `POST /movies/bulk-edit`, `POST /movies/{id}/profiles/{pid}/primary`, `POST /movies/{id}/rename`, `POST /shows/{id}/rename`, `PATCH /collections/{id}`, `POST /tags`, `PATCH /tags/{id}`, `DELETE /tags/{id}`, `PATCH /shows/{id}`, `POST /shows/bulk-edit`, `PATCH /shows/{id}/seasons/{season_number}`, `PATCH /shows/{id}/episodes/{episode_id}` | `library:edit`; bulk edit also needs `library:add` in the item's library to attach a quality profile the item does not have yet. Renaming needs `library:edit` in the title's library |
| `POST /movies/{id}/move`, `POST /shows/{id}/move`, `GET /root-folders/move-targets` | `library:edit`; moving needs `library:edit` in both the source and the target library; move targets lists only libraries where the caller holds `library:edit` |
| `DELETE /movies/{id}`, `POST /movies/bulk-delete`, `DELETE /movies/{id}/profiles/{pid}`, `DELETE /movies/{id}/files/{fid}`, `DELETE /shows/{id}`, `POST /shows/bulk-delete`, `DELETE /shows/{id}/profiles/{pid}`, `DELETE /import-exclusions/{id}` | `library:delete`; bulk delete needs `library:delete` in the library of every named title |
| `GET /quality-profiles`, `GET /quality-profiles/{id}`, `GET /quality-definitions`, `GET /custom-formats`, `GET /custom-formats/{id}`, `GET /custom-formats/export`, `GET /custom-formats/{id}/export`, `GET /trash-guides`, `POST /custom-formats/test` | `profiles:read` |
| `POST /quality-profiles`, `PATCH /quality-profiles/{id}`, `DELETE /quality-profiles/{id}`, `POST /custom-formats`, `PATCH /custom-formats/{id}`, `DELETE /custom-formats/{id}`, `POST /custom-formats/import`, `PATCH /quality-definitions/{qualityId}`, `PATCH /quality-definitions/{mediaKind}/{qualityId}`, `POST /trash-guides/apply` | `profiles:manage` |
| `POST /trash-guides/sync` | `system:tasks` |
| `GET /root-folders`, `GET /libraries` | `settings:read` |
| `GET /settings/auth`, `GET /settings/import`, `GET /settings/naming`, `POST /settings/naming/preview`, `GET /settings/recycle-bin`, `GET /settings/scoring`, `GET /settings/search`, `GET /settings/downloads`, `GET /settings/tasks`, `GET /settings/ai`, `GET /settings/requests`, `GET /settings/tmdb`, `GET /settings/tvdb`, `GET /settings/backup`, `GET /settings/logs`, `GET /settings/retention`, `GET /settings/definitions`, `GET /proxies` | `settings:read` |
| `POST /root-folders`, `PATCH /root-folders/{id}`, `DELETE /root-folders/{id}`, `POST /libraries`, `PATCH /libraries/{id}`, `DELETE /libraries/{id}`, `GET /filesystem` | `settings:manage` |
| `GET /libraries/{id}/request-limits`, `PUT /libraries/{id}/request-limits` | `settings:manage` in that library; 404 outside it |
| `PUT /settings/auth`, `PUT /settings/import`, `PUT /settings/naming`, `POST /proxies`, `PATCH /proxies/{id}`, `DELETE /proxies/{id}`, `POST /proxies/{id}/test`, `PUT /settings/recycle-bin`, `PUT /settings/scoring`, `PUT /settings/search`, `PUT /settings/downloads`, `PUT /settings/tasks`, `PUT /settings/ai`, `PUT /settings/requests`, `PUT /settings/tmdb`, `PUT /settings/tvdb`, `PUT /settings/backup`, `PUT /settings/logs`, `PUT /settings/retention`, `PUT /settings/definitions`, `GET /settings/cross-seed`, `PUT /settings/cross-seed` | `settings:manage` |
| `POST /library/scan`, `POST /library/adopt`, `POST /library/rescan`, `POST /library/shows/scan`, `POST /library/shows/adopt`, `POST /import/manual/scan`, `POST /import/manual`, `GET /import-sources`, `POST /import-sources`, `PATCH /import-sources/{id}`, `POST /import-sources/test`, `PATCH /import-sources/order`, `DELETE /import-sources/{id}`, `POST /import-sources/{id}/preview`, `POST /import-sources/{id}/run` | `import:run` |
| `GET /indexers`, `GET /indexers/{id}`, `GET /indexers/history`, `GET /indexers/statistics`, `GET /definitions` | `indexers:read` |
| `POST /indexers`, `PATCH /indexers/{id}`, `DELETE /indexers/{id}`, `POST /indexers/{id}/test`, `POST /indexers/bulk-edit`, `POST /indexers/bulk-delete`, `POST /indexers/test` (including assigning a proxy with `proxyId`), `POST /definitions/sync`, `POST /definitions/{id}/rollback`, `GET/POST /indexer-apps`, `PATCH/DELETE /indexer-apps/{id}`, `POST /indexer-apps/{id}/sync`, `POST /indexer-apps/sync`, `GET /indexer-apps/{id}/takeover-preview`, `POST /indexer-apps/{id}/takeover`, `GET/PUT /settings/indexer-sync` | `indexers:manage` |
| `GET /movies/{id}/releases`, `POST /movies/{id}/search`, `GET /episodes/{episode_id}/releases`, `GET /shows/{id}/seasons/{season_number}/releases`, `POST /shows/{id}/search`, `POST /wanted/search`, `GET /releases/search`, `GET /releases/search/options` | `search:run` |
| `POST /releases/grab` | `release:grab`; a grab without a library match also needs `queue:manage` |
| `GET /download-clients` | `clients:read` |
| `POST /download-clients`, `PATCH /download-clients/{id}`, `DELETE /download-clients/{id}`, `POST /download-clients/{id}/test` | `clients:manage` |
| `GET /queue`, `GET /seeding`, `GET /cross-seeds`, `GET /cross-seeds/sources`, `GET /history` | `queue:read` |
| `POST /cross-seeds/scan` | `system:tasks` |
| `DELETE /queue/{id}` (including `confirm=true` for an open seeding obligation), `POST /queue/{id}/retry`, `GET /queue/{id}/files`, `GET /blocklist`, `DELETE /blocklist/{id}` | `queue:manage` |
| `POST /queue/{id}/match` | `queue:manage`; the Activity UI also requires `library:read` to load the movie and show pickers |
| `GET /events` | authenticated; events filtered per permission |
| `GET /tasks`, `POST /tasks/{name}/run` | `system:tasks` |
| `GET /metrics` | `system:metrics` |
| `GET /ai/providers`, `GET /ai/providers/{id}`, `POST /ai/providers`, `PATCH /ai/providers/{id}`, `DELETE /ai/providers/{id}`, `POST /ai/providers/{id}/test` | `ai:manage` |
| `GET /ai/threads`, `GET /ai/threads/{id}`, `POST /ai/threads`, `PATCH /ai/threads/{id}`, `DELETE /ai/threads/{id}`, `POST /ai/threads/{id}/messages`, `GET /ai/threads/{id}/stream`, `GET /ai/threads/{id}/approvals`, `POST /ai/approvals/{id}/approve`, `POST /ai/approvals/{id}/deny` | `ai:chat`; only the user who owns the thread sees or changes it (404 for another user); approving also needs the underlying tool permission in the caller's libraries at that moment |
| `GET /ai/approvals` | `ai:manage`; every pending approval across users |
| `GET /ai/tools` | `ai:manage`; the catalog tools the caller may use |
| `GET /ai/rules`, `GET /ai/rules/{id}`, `POST /ai/rules`, `PATCH /ai/rules/{id}`, `DELETE /ai/rules/{id}`, `GET /ai/rules/{id}/runs`, `POST /ai/rules/{id}/run` | `ai:manage`; only the creator may edit behavior, re-enable or run now, another manager may only disable or delete; creating, changing behavior or running now needs a session, not an API key; rules run as their creator and stop when that user is disabled or loses `ai:manage` or a tool permission |
| `GET /logs`, `GET /logs/files/{name}` | `system:logs` |
| `GET/POST /backups`, `GET/DELETE /backups/{id}`, `POST /backups/{id}/restore` | `system:backup` |
| `GET /settings/notifications`, `GET /settings/notifications/delivery` | `settings:read` |
| `POST /settings/notifications`, `PATCH /settings/notifications/{id}`, `DELETE /settings/notifications/{id}`, `POST /settings/notifications/{id}/test`, `PUT /settings/notifications/delivery` | `settings:manage` |
| `/radarr/api/v3/*` | see [14-compatibility.md](14-compatibility.md) |
| `/sonarr/api/v3/*` | see [14-compatibility.md](14-compatibility.md) |
| `POST /requests`, `GET /requests/options`, `GET /requests/lookup`, `POST /requests/{id}/cancel`, `GET /me/requests` | `requests:create` (ADR 0013) |
| `GET /requests`, `POST /requests/{id}/approve`, `POST /requests/{id}/deny`, `POST /requests/{id}/retry-fulfilment` | `requests:approve` (ADR 0013) |
| `GET /requests/{id}` | `requests:approve`, or the requester; the handler checks visibility and returns 404 outside it (ADR 0013) |
| `GET /import-lists`, `GET /import-lists/{id}` | `lists:read` (planned, ADR 0014) |
| `POST /import-lists`, `PATCH /import-lists/{id}`, `POST /import-lists/{id}/sync` | `lists:manage`, plus `library:add` in every target library (planned, ADR 0014) |
| `DELETE /import-lists/{id}`, `POST /import-lists/{id}/test` | `lists:manage` (planned, ADR 0014) |

`GET /roles` for the user form: a user with `users:manage` but not
`roles:manage` must still list roles. Decided (2026-11-24): a second read
route, `GET /assignable-roles`, with the same body as `GET /roles`.

## Scoping per library (M11, ADR 0012)

Access is scoped per library, not per root folder or per movie.

- A **library** is a named group of root folders (for example `"Default"`,
  `"Movies"`, `"Kids"`). Every root folder belongs to exactly one library.
  Migration `m0015_libraries` creates a `"Default"` library and assigns every
  existing root folder to it, so existing installs behave as before.
- Each role assignment (`user_roles`) and direct grant (`user_permissions`)
  either applies to **all libraries** (`all_libraries = true`, the default) or
  to a chosen set of libraries (`user_role_libraries`,
  `user_permission_libraries`). The Owner role always applies to all libraries.
- Deleting a library does not widen any assignment or grant: an assignment or
  grant that listed only the deleted library keeps `all_libraries = false`
  with an empty set, i.e. zero libraries, never all libraries.
- A user's effective permission set maps each held permission to the union of
  the library scopes from all roles and direct grants that provide it. API keys
  inherit the owning user's library scope for each permission the key holds.
- Lists (`GET /movies`, `GET /collections`, `GET /queue`, `GET /root-folders`,
  `GET /libraries`, and the Radarr/Sonarr compatibility lists) are filtered to
  the caller's allowed libraries for the required permission.
- A collection detail's `missing` list is computed against every movie
  in the library across all libraries, so a movie in a library the caller
  cannot see is neither listed as in the library nor reported missing;
  collection defaults pointing outside the caller's libraries, or without
  a root folder, are hidden.
- Detail, mutation, search, subtitle, import and queue-removal routes return
  `404 Not Found` (never `403 Forbidden`) when the target movie, collection,
  download or root folder lies outside the caller's allowed libraries, so a
  scoped account cannot probe for items in other libraries.
- SSE events carrying a movie or download are tagged with the item's
  `library_id` and delivered only to recipients whose live grants allow the
  event's permission in that library.

## Decisions (2026-11-15)

- Scoping: per library, shipped in M11 (ADR 0012).
- Direct per-user grants: yes, in V1.
- Ownership transfer: yes, in V1.
- Audit log: yes, in V1, with the permission `system:audit` (30 permissions
  in total: `system:metrics` joined with #382, `requests:create` and
  `requests:approve` with #395, and `ai:chat` and `ai:manage` with #521).
- Request and approval flow: shipped in M11 (#395 to #398, ADR 0013) with
  permissions `requests:create` and `requests:approve`, per-library limits and
  expiry, and the compat API still a direct add.
- Import lists: wanted after V1, designed in ADR 0014 (#462, 2026-12-14):
  planned `lists:read` and `lists:manage`, scoped per library like the
  request permissions, plus `library:add` in the target libraries to save
  or manually run a list. No template gains them.
- Admin template: every permission in the catalog when the role is created.
  It is only a form pre-fill; the Owner can untick anything.
- Self-lockout guard: enforced by the API. A user cannot remove their own last
  path to `roles:manage` (issue #326).

## Open questions

None. Answered 2026-12-10 (#139, ADR 0013): a request flow needs
`requests:create` and `requests:approve`, scoped per library like every other
permission.
