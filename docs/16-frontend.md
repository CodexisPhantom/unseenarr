# 16 Frontend conventions

Status: reviewed (2026-11-16). Decision: ADR 0003, ADR 0009.

## Stack

SvelteKit 3, Svelte 5 with runes, TypeScript, `adapter-static` with an SPA
fallback (`fallback: 'index.html'`, `ssr = false`, `prerender = false` in the
root layout). Tailwind CSS v4 through `@tailwindcss/vite`, configured in CSS
(`@import "tailwindcss"`, `@theme`). No `tailwind.config.js`.

Created with (2026-11-16: `sv` scaffolds SvelteKit 3, shadcn-svelte 1.8.1):

```
bun x sv create web --template minimal --types ts --add tailwindcss="plugins:none" --install bun
cd web
bun x shadcn-svelte@latest init --preset vega --base-color neutral --css src/routes/layout.css
```

What SvelteKit 3 changes against older guides:

- The SvelteKit options are in `vite.config.ts`. There is no
  `svelte.config.js`.
- The library alias is `#lib` (package.json `imports`), not `$lib`. Import a
  component folder by its index file:
  `import { Button } from '#lib/components/ui/button/index.js'`.
- The global CSS file is `src/routes/layout.css`.
- Internal links go through `resolve` from `$app/paths`, with a path that
  has no leading slash: `resolve('library')`, `resolve('')` for the root. A
  string that starts with `/` is read as a route id. Review rejects a plain
  `href`: Oxlint reads only the script blocks of `.svelte` files, so
  `svelte/no-navigation-without-resolve` cannot check the markup. This also
  supports sub-path hosting (M11).

## Forbidden because of adapter-static

- `+page.server.ts`, `+layout.server.ts`, server `load` functions
- Form actions
- `+server.ts` routes
- `hooks.server.ts`
- Any import from `$env/*/private`

All data goes through the generated API client. `web/scripts/check-static.mjs`
runs in `bun run check` (and so in `just check`) and fails on the file names
above.

## Routes

```
src/routes/
  +layout.svelte            ModeWatcher, QueryClientProvider, global CSS
  setup/                    first-run Owner creation
  login/
  (app)/                    authenticated shell: sidebar, header
    +layout.ts              loads /me, redirects to /login or /setup
    library/                list with bulk selection, edit and delete, movie
                            detail, collections
    shows/                  list with bulk selection, edit and delete
                            (including season flags), show detail with season
                            accordions
    wanted/                 missing movies and episodes and below-cutoff
                            items, paged on the server, with single and
                            selection search
    search/                 free-text search across indexers with streaming
                            results, filters, library matches and grabs
    add/                    search TMDB and add; the add dialog remembers the
                            last root folder and profile in localStorage
    assistant/              AI chat threads with streaming replies, owned by
                            the signed-in user (ADR 0015); `?thread=<id>`
                            opens one thread
    automations/            AI rules: event and cron triggers, run now,
                            runs and approval thread links (ai:manage)
    approvals/              pending AI tool approvals from chats and rules
                            (ai:manage); the thread owner decides with ai:chat
    activity/               queue, history and blocklist; related cross-seed
                            torrents nest under their download
    seeding/                seeding torrents with indexer, ratio, seed time,
                            what is left, open/met/at-risk/unknown filter, and
                            source torrents grouped with cross-seed targets
    cross-seed/             cross-seed settings (settings:manage), results
                            (queue:read), scan one source or all (system:tasks)
    settings/               general, root folders, profiles, quality sizes,
                            custom formats, TRaSH guides, indexers (with
                            definitions), indexer sync (app entries, sync
                            profile, takeover preview), clients,
                            notifications, language profiles, subtitles, tags,
                            AI limits, AI providers, import lists (design,
                            ADR 0014)
    users/  roles/  api-keys/
    import/                 adopt folder, import from Radarr or Sonarr
    system/                 status, tasks, logs, audit log
    requests/               approver inbox with approve, deny and retry
    my-requests/            requester page with a new request form
    [...rest]/              placeholder for pages that are not built yet;
                            becomes the "not found" page
```

## API client

- `openapi-typescript` generates `src/lib/api/schema.d.ts` from the committed
  `openapi.json`. `openapi-fetch` is the runtime.
  `just gen` regenerates both files; they are committed.
- In development Vite proxies `/api` to the API on `localhost:7979`.
- One client instance in `src/lib/api/client.ts`. Components never call
  `fetch` directly.
- Errors are problem details ([05-api.md](05-api.md)); a helper turns `code`
  into a message or a form error.
- A 401 response sends the user to `/login`. The API client middleware does
  this for every request, including mid-session, with the current page as
  `redirectTo`; the login and setup pages are exempt so the `/me` probe on
  the login page cannot loop. The `(app)` layout's `/me` probe opts out and
  redirects with the URL being navigated to, which differs from
  `window.location.href` during client-side navigation.

- Server data is read and cached with TanStack Query
  (`@tanstack/svelte-query` 6, which uses runes: `createQuery(() => ({ ... }))`
  returns a reactive object). Query functions call the API client. Mutations
  invalidate by query key.
- Forms are dialogs that copy the existing `FormDialog` patterns and map
  problem details `errors[]` to fields. The Automations page uses the same
  table, switch, confirmation dialog and TanStack Query patterns as the AI
  providers section and the notifications page. Model output in run views is
  rendered as plain text, never `{@html}`.

## Auth

The official `better-auth` Svelte client, pinned to `1.7.29` in
`web/package.json`, with the `twoFactorClient` and `@better-auth/passkey`
plugins. It uses `/api/auth` with the base path applied and handles sign-in,
sign-out, the two-factor challenge and enrolment, and passkey registration and
sign-in. Signing out and changing the password clear the query cache.

The login page reads `redirectTo` as a base-less app path and adds the base
once before navigating. An old bookmark that still carries the base is
stripped once when the target continues after the base. A target equal to
the base stays as is, because the base can also be an app route name.
`redirectTo` with a control character, or one that resolves to another
origin, falls back to the app root. Trailing slashes do not hide `/login`
or `/setup`.

## State with runes

- Shared state lives in `*.svelte.ts` modules that export a class or object
  using `$state` and `$derived`.
- `session.svelte.ts`: user, roles, permissions from `/me`.
- `events.svelte.ts`: one `EventSource` on the base-prefixed `/api/v1/events`, opened in the
  `(app)` layout, closed on logout. Handlers invalidate or patch the
  matching queries. A reconnect invalidates everything.
- Runes modules hold client state only (session, UI state). Server data
  lives in the query cache, not in hand-written stores.
- No Svelte 4 stores in new code.

## Permission-based hiding

```ts
session.can('library:add')
```

- The `Permission` type is generated from the OpenAPI document.
- Navigation entries and buttons are hidden when `can()` is false.
- Side-effect options follow the same rule: the movie and show add dialogs
  check `session.canInLibrary('search:run', selectedRootFolder.libraryId)`,
  show "Search when added" only when that holds, and send `searchOnAdd` as
  `true` only then (`effectiveSearchOnAdd` in `src/lib/add.ts`). The server
  enforces `search:run` per library regardless.
- A route the user may not see shows a "no access" page.
- On `permissions.changed` (SSE) the session reloads `/me`, and after a successful reload the client resets all cached queries.
- This is presentation only. The server enforces.

## Components

shadcn-svelte only, copied into `src/lib/components/ui/` and committed.
Anything missing is built on Bits UI in the same style.

Planned set: sidebar, button, input, label, select, checkbox, switch, dialog,
sheet, dropdown-menu, table, tabs, badge, card, alert, sonner, skeleton,
progress, tooltip, form, field, separator, avatar, breadcrumb.

- Tables: the shadcn-svelte data table with `@tanstack/svelte-table`
  (TanStack Table v9).
- Forms: flat forms (login, setup) use the shadcn-svelte form components
  (formsnap, sveltekit-superforms, zod) in client-only mode:
  `superForm(defaults(zod4(schema)), { SPA: true })`, submit through the API
  client in `onUpdate`. Dialogs and settings forms with nested or
  conditional drafts (TanStack Query mutations whose bodies a helper module
  builds) validate on the server and map the problem-details `errors[]`
  onto fields with `applyError` from `src/lib/problem-errors.ts`, shown by
  `src/lib/components/field-error.svelte`; an error for a field the form
  does not render stays visible as one form line. Simple drafts (role and
  library names, root-folder paths) also run a small zod schema before the
  request. See the amendment in ADR 0009.
- `Field` is used for the layout of controls that are not part of a
  validated form (filters, single switches that save at once).

## Checks

| Command | Does |
|---|---|
| `bun run check` | `scripts/check-static.mjs`, then `svelte-check` |
| `bun run lint` | `vp lint` (Oxlint, configured in `vite.config.ts`). It checks TypeScript and the script blocks of `.svelte` files, not their markup |
| `bun run test` | `vp test` (Vitest) with coverage; the minimum is in [12-testing.md](12-testing.md) |
| `bun run test:e2e` | Playwright against the Vite dev server, API stubbed at the network layer |

Unit tests are `*.test.ts` files next to the module they test; component
tests mount `.svelte` components in jsdom the same way. Vendored
shadcn-svelte code is linted but not counted for coverage; the coverage
minimum is measured on the `.ts` helpers under `src/lib` (see
[12-testing.md](12-testing.md)).

## Theming

- shadcn-svelte CSS variables in the global CSS file (`--background`,
  `--foreground`, `--primary`, `--muted`, `--destructive`, `--border`,
  `--ring`, `--sidebar-*`), mapped in `@theme inline`.
- Light and dark through `mode-watcher`; the toggle offers light, dark and
  system.
- Use tokens (`bg-background`, `text-muted-foreground`), never raw colours.

## Decisions (2026-11-15)

Confirmed in the review of 2026-11-16. `openapi-fetch` and TanStack Query 6
are in use since the health page.

- `openapi-fetch`. It is a few kilobytes, fully typed from the generated
  schema, and a hand-written wrapper would repeat it.
- Forms: the Form components (formsnap and superforms in SPA mode) for flat
  validated forms, because they give validation, server error mapping and
  dirty state without own code. Complex dialogs keep TanStack drafts and
  map problem-details `errors[]` through `problem-errors.ts` (#394, ADR
  0009 amendment). `Field` for layout outside validated forms.
- Data fetching: TanStack Query. Caching, request deduplication and
  invalidation from SSE events would otherwise be written by hand.
- Sub-path hosting: supported. The runtime base path is read from the injected `<meta name="unseenarr-base">`; the server rewrites index.html asset URLs and the SvelteKit base literal at serve time; the API client, the auth client and the events client prefix their requests; OpenAPI paths stay unprefixed.
