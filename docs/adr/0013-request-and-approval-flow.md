# 0013 Request and approval flow

Status: accepted (2026-12-10). Design issue #139. Implementation: #395 (tables,
permissions, limits), #396 (endpoints), #397 (pages), #398 (compat pin tests).

## Context

In V1 requests stay in Seerr (see [01-product.md](../01-product.md)): Seerr holds
its own users and its own approval, then adds the title to Unseenarr through the
Radarr/Sonarr compat API with an API key holding `library:add`. Unseenarr
accounts could not ask for a title unless the Owner gave them `library:add`,
which is the whole add permission, not a request.

A flow inside Unseenarr is wanted for native accounts (docs/15-permissions.md,
decision of 2026-11-15). It builds on notifications (#109, closed) and on
per-library scoping (#138, closed, ADR 0012): both request and approval rights
are scoped per library like every other permission.

## Decision

- A **request** asks for one movie or one show that is not in the library yet,
  with a root folder (which fixes the library), an optional quality profile and
  an optional message. It is a snapshot: title, year and ids are copied from the
  lookup at creation, and the add at fulfilment re-reads the provider item.
  Requesting a profile for a title already in the library is out of scope; the
  add routes serve that, under `library:add`.
- Two new permissions, `requests:create` and `requests:approve`, join the
  catalog with the implementation (#395). Until then they appear in
  [15-permissions.md](../15-permissions.md) under "Request flow (design)" only,
  so the catalog test keeps matching the enum. Both follow the existing rules:
  per-library scope, Owner gets them automatically, custom roles only through
  an explicit grant, and the Member template pre-fills `requests:create`
  instead of `library:add` for new roles. Existing roles do not change.
- **Who may request:** any enabled user with `requests:create` in the target
  library, by session or by an API key that carries the permission. Requesters
  get their own lookup route (`GET /requests/lookup`), so they need no
  `library:add` to find a title.
- **Who may approve:** any user with `requests:approve` in the request's
  library, except the requester. Self-approval is refused, including through
  the requester's own API key; the Owner is the one exception, because the
  threat model excludes a hostile Owner (docs/11-security.md). Approval is not
  a free-standing grant of `library:add`: fulfilment runs the normal add logic
  and checks the approver's `library:add` in that library at that moment. An
  approver without it leaves the request `failed` with the reason named, ready
  for `retry-fulfilment` once the permission exists.
- **States:** `pending`, `approved`, `denied`, `cancelled`, `expired`,
  `fulfilled`, `failed` ([06-state-machines.md](../06-state-machines.md)).
  `approved` is the moment between the decision and the fulfilment attempt,
  which runs in the same operation; it is never a resting state a requester
  waits in. Terminal states are `denied`, `cancelled`, `expired` and
  `fulfilled`. `failed` is terminal for the requester but an approver may retry
  fulfilment from it.
- **Fulfilment outcomes:** the add uses the stored root folder and profile (or
  the add defaults when no profile was chosen). If the title entered the library
  meanwhile, through Seerr or by hand, the request ends `fulfilled` linked to
  the existing movie or show instead of failing or duplicating. If the root
  folder was deleted, or sits in another library by then, the request ends
  `failed` with that reason. A chosen profile that was deleted meanwhile
  falls back to the add defaults — the request row keeps the chosen profile's
  name, and the audit row names the fallback, so the approver can see it.
- **Limits:** per user and library, the count of open requests (`pending`,
  `approved`, `failed`) is capped by `requests.max_open_per_user` (default 20,
  0 = unlimited), with an optional per-library override row. One open request
  per title per library across all requesters: a second creation for the same
  title and library returns the conflict without naming the other requester.
  A title already in the library returns the already-in-library conflict at
  creation.
- **Expiry:** a `pending` request carries `expires_at`, computed at creation
  from `requests.expiry_days` (default 7, 0 = never, per-library override as
  above). The `requests.expire` task moves due requests to `expired`. An
  approved or failed request never expires; the decision already happened.
- **Cancel and deny:** the requester cancels their own `pending` request. An
  approver denies any `pending` request, with an optional reason the requester
  can read. Nobody else transitions a request.
- **Notifications and audit:** creation, approval, denial and fulfilment add
  the events `request_created`, `request_approved`, `request_denied` and
  `request_fulfilled` to the notification targets of #109, with the internal
  JSON payload (request id, target kind and ids, title, library, new state);
  arr webhook kinds drop them, as they drop `failed`. Every transition writes an audit row
  `request.*` with actor, target ids and library ([11-security.md](../11-security.md)).
  There is no per-user inbox in this design; the requests pages are the inbox.

## Relation to Seerr and the compat API

The compat API does not change. `POST /radarr/api/v3/movie` (and the Sonarr
equivalent) stays a direct add under `library:add`: Seerr approves in Seerr,
then posts, and expects a movie resource back. Routing a compat add into a
pending Unseenarr request would return a request where Seerr expects a movie
id, break its availability sync, and double-approve. It would also amend
ADR 0008 for no gain, because the compat caller authenticates with an API key,
not with the requesting person's account: the key is the Owner-minted,
permission-scoped, revocable credential that already stands in for that
approval.

So the bypass is explicit and bounded:

- A holder of `library:add` never needs the flow, on any route. That includes
  the Seerr key. Owners who want every add approved inside Unseenarr must not
  hand `library:add` to a long-lived key; Seerr then cannot add, which is the
  trade-off, stated in [14-compatibility.md](../14-compatibility.md).
- No compat endpoint creates, approves or lists a native request. A key with
  `requests:create` but without `library:add` gets 403 from `POST /movie` and
  creates nothing (#398 pins both halves).
- The two systems coexist over one library: a Seerr add can fulfil a pending
  native request (see above), and a native fulfilment makes Seerr's next
  existence check find the title. Seerr users and Seerr requests are not
  synced into Unseenarr accounts or requests.

## Consequences

- Households get an approval step for native accounts without giving them
  `library:add`, scoped per library, with limits, expiry and an audit trail.
- The permission catalog grows from 25 to 27 entries with #395; the Owner role
  gains both automatically, and no existing role changes.
- Seerr households keep today's behaviour exactly. The cost is the standing
  one: whoever holds a `library:add` key can add without any Unseenarr-side
  approval, now documented as a decision instead of an accident.
- Implementation is four issues: #395 tables/permissions/limits, #396
  endpoints and fulfilment, #397 pages, #398 compat bypass tests.
