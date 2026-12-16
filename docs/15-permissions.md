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

Fixed in code as a Rust enum in `crates/core`. Format `resource:action`.

| Permission | Meaning |
|---|---|
| `library:read` | See movies, collections, files and tags |
| `library:add` | Add a movie; add a profile to a movie |
| `library:edit` | Edit a movie, its tags, monitored state; monitor a collection; create, rename and delete tags |
| `library:delete` | Remove a movie, with or without files |
| `search:run` | Start a manual or automatic search |
| `release:grab` | Send a chosen release to a download client |
| `queue:read` | See downloads and their progress |
| `queue:manage` | Remove, retry or blocklist downloads; match a failed import to another movie |
| `import:run` | Adopt a library folder; run an import from Radarr/Sonarr/Prowlarr |
| `subtitles:manage` | Create, edit and delete language profiles; set the language profile of a movie and the default profile; scan for, search, download and delete subtitles (M10) |
| `indexers:read` | See indexers without secrets |
| `indexers:manage` | Create, edit, delete and test indexers |
| `clients:read` | See download clients without secrets |
| `clients:manage` | Create, edit, delete and test download clients |
| `profiles:read` | See quality profiles, qualities, quality definitions, custom formats and the TRaSH guide browser |
| `profiles:manage` | Create, edit and delete quality profiles and custom formats; edit quality definitions; apply TRaSH guide items |
| `settings:read` | See settings and root folders |
| `settings:manage` | Change settings and root folders |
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

Monitoring a collection uses `library:edit` in the library of its root folder.
Adding the collection's missing movies does not also check `library:add`
([05-api.md](05-api.md#collections)).

Every user manages their own API keys without a permission. Managing own keys
needs a session, so an API key caller cannot list, create or revoke keys at
`/me/api-keys`.

## Request flow (ADR 0013)

Decided in the request design (#139, ADR 0013). The two permissions above
joined the catalog with #395. The endpoints come in #396 and the pages in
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
- A user can have several roles. Effective permissions are the union of all
  roles and the user's direct grants.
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
- A user cannot remove their own last path to `roles:manage` by accident:
  the UI asks for confirmation. Open question: enforce or only warn.

## API keys

- Belong to a user. Limited to a chosen subset of that user's permissions.
- Effective permissions of a key = chosen subset ∩ the user's current
  permissions. Removing a role from the user narrows the key at once.
- Keys of a disabled user stop working.
- Shown once at creation. Stored hashed.
- Listing, creating and revoking own keys needs a session. A request with an
  API key gets 403 with code `session_required` on those routes.
- Accepted as `X-Api-Key` header or `?apikey=` query on `/api/v1` and the
  compat APIs.

## Enforcement

- Server-side only. Each route declares exactly one permission or is public.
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
  on `POST /movies` (and `searchForMovie` in the compat API) searches only
  when the caller holds `search:run` in the added movie's library. The
  route itself needs `library:add`; without `search:run` there the movie is
  added and no search runs. The add dialog likewise hides "Search when
  added" in a library where the user lacks `search:run` and never sends
  `searchOnAdd: true` without it.
- SSE events are filtered by permission when sent.
- Secrets are write-only for callers without `*:manage` on that resource.

## Route-to-permission table

The generated OpenAPI document is authoritative. This table is the plan.

| Route | Permission |
|---|---|
| `GET /health`, `GET /setup` (status), `POST /setup`, `/api/auth/*` sign-in and sign-out | public |
| `GET /me` | authenticated, no permission |
| `GET/POST/DELETE /me/api-keys` | session only, no permission |
| `GET /permissions` | authenticated, no permission (the catalog is not secret; the users page needs it) |
| `/roles` (all methods) | `roles:manage` |
| `GET /assignable-roles`, `GET /assignable-libraries` | `users:manage` |
| `/users` (all methods), `PUT /users/{id}/permissions` | `users:manage` |
| `POST /users/{id}/two-factor-reset` | `users:manage`; the handler requires the Owner role (docs/11-security.md) |
| `POST /owner/transfer` | authenticated; the handler requires the Owner role and the password |
| `GET /audit-log` | `system:audit` |
| `/api-keys` (other users' keys) | `apikeys:manage` |
| `GET /movies`, `/movies/{id}`, `/movies/{id}/files`, `/collections`, `/tags` | `library:read` |
| `GET /language-profiles`, `/movies/{id}/subtitles`, `/settings/subtitles` | `library:read` |
| `POST /language-profiles`, `PUT/DELETE /language-profiles/{id}`, `PUT /movies/{id}/language-profile`, `POST /movies/{id}/subtitles/scan`, `GET /movies/{id}/files/{fid}/subtitles/search`, `POST /movies/{id}/files/{fid}/subtitles/download`, `DELETE /movies/{id}/subtitles/{sid}`, `PUT /settings/subtitles` | `subtitles:manage` |
| `GET /movies/lookup`, `POST /movies`, `POST /movies/{id}/profiles` | `library:add` |
| `PATCH /movies/{id}`, `POST /movies/{id}/profiles/{pid}/primary`, `PATCH /collections/{id}`, `POST/PATCH/DELETE /tags` | `library:edit` |
| `DELETE /movies/{id}`, `DELETE /movies/{id}/profiles/{pid}`, `DELETE /movies/{id}/files/{fid}` | `library:delete` |
| `GET /quality-profiles`, `/qualities`, `/quality-definitions`, `/custom-formats`, `/trash-guides`, `POST /custom-formats/test` | `profiles:read` |
| `POST/PATCH/DELETE /quality-profiles`, `/custom-formats`; `PATCH /quality-definitions`; `POST /custom-formats/import`, `/trash-guides/apply` | `profiles:manage` |
| `POST /trash-guides/sync` | `system:tasks` |
| `GET /root-folders`, `GET /libraries`, `/settings` | `settings:read` |
| `POST/PATCH/DELETE /root-folders`, `POST/PATCH/DELETE /libraries`, `PATCH /settings` | `settings:manage` |
| `POST /library/scan`, `/library/adopt`, `/library/rescan`, `/library/shows/scan`, `/library/shows/adopt`, `/import-sources/*` | `import:run` |
| `GET /indexers` | `indexers:read` |
| `POST/PATCH/DELETE /indexers`, `/indexers/{id}/test` | `indexers:manage` |
| `GET /movies/{id}/releases`, `POST /movies/{id}/search` | `search:run` |
| `POST /releases/grab` | `release:grab` |
| `GET /download-clients` | `clients:read` |
| `POST/PATCH/DELETE /download-clients` | `clients:manage` |
| `GET /queue`, `/history` | `queue:read` |
| `DELETE /queue/{id}`, `POST /queue/{id}/retry`, `/blocklist` | `queue:manage` |
| `POST /queue/{id}/match` | `queue:manage`; the Activity UI also requires `library:read` to load the movie picker |
| `GET /events` | authenticated; events filtered per permission |
| `GET /tasks`, `POST /tasks/{name}/run` | `system:tasks` |
| `GET /metrics` | `system:metrics` |
| `GET /logs` | `system:logs` |
| `GET/POST /backups`, `GET/DELETE /backups/{id}`, `POST /backups/{id}/restore` | `system:backup` |
| `GET/PUT /settings/backup` | `settings:read` / `settings:manage` |
| `GET/PUT /settings/logs` | `settings:read` / `settings:manage` |
| `GET/PUT /settings/retention` | `settings:read` / `settings:manage` |
| `GET /settings/notifications`, `GET /settings/notifications/delivery` | `settings:read` |
| `POST /settings/notifications`, `PATCH/DELETE /settings/notifications/{id}`, `POST /settings/notifications/{id}/test`, `PUT /settings/notifications/delivery` | `settings:manage` |
| `/radarr/api/v3/*` | see [14-compatibility.md](14-compatibility.md) |
| `POST /requests`, `GET /requests/options`, `GET /requests/lookup`, `POST /requests/{id}/cancel`, `GET /me/requests` | `requests:create` (ADR 0013) |
| `GET /requests`, `POST /requests/{id}/approve`, `/deny`, `/retry-fulfilment` | `requests:approve` (ADR 0013) |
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

- Scoping: per library, after V1.
- Direct per-user grants: yes, in V1.
- Ownership transfer: yes, in V1.
- Audit log: yes, in V1, with the permission `system:audit` (28 permissions
  in total: `system:metrics` joined with #382, `requests:create` and
  `requests:approve` with #395).
- Request and approval flow: wanted, after V1. Seerr covers it until then. The
  design is ADR 0013 (#139, 2026-12-10): new permissions `requests:create` and
  `requests:approve`, per-library limits and expiry, compat API stays a
  direct add. Implementation issues: #395, #396, #397, #398.
- Import lists: wanted after V1, designed in ADR 0014 (#462, 2026-12-14):
  planned `lists:read` and `lists:manage`, scoped per library like the
  request permissions, plus `library:add` in the target libraries to save
  or manually run a list. No template gains them.
- Admin template: every permission in the catalog when the role is created.
  It is only a form pre-fill; the Owner can untick anything.

## Open questions

None. Answered 2026-12-10 (#139, ADR 0013): a request flow needs
`requests:create` and `requests:approve`, scoped per library like every other
permission.
