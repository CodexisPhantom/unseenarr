# 12 Testing strategy

Status: reviewed (2026-11-16).

## Layers

| Layer | What | Where |
|---|---|---|
| Unit | Parsing, scoring, naming templates, permission checks, state machines. Table-driven. | `crates/core` |
| Database | Queries and migrations against a temp SQLite file per test. Migrations run from zero on every run. | `crates/db` |
| Integration | The Axum app in-process, real SQLite, external services mocked with `wiremock`. | `crates/api/tests` |
| Route permission coverage | Walks the API router (`api::routes()`): every operation declares a permission, authenticated, or public, and matches `x-permission` in OpenAPI. The `/api/auth` mount is the auth library's router and is not covered; integration tests check the compat routers with `verify()`. | `crates/api/tests` |
| OpenAPI document | The committed `openapi.json` matches the generated document by value, with object keys sorted. Run `just gen` after changing a route. | `crates/api/tests/openapi_document.rs` |
| Permission behaviour | 401 without credentials, 403 without the permission, and success with it, checked in the extractor tests in `permissions.rs` and the per-feature integration tests. | `crates/api/tests` |
| Compat contract | Our responses validate against the upstream Radarr and Sonarr OpenAPI schemas; recorded request/response pairs from a real Radarr or Sonarr are the fixtures. | `crates/arr-compat/tests` |
| Frontend unit | Stores and helpers with Vitest. | `web` |
| Frontend component | Svelte components mounted in jsdom with Testing Library; the API client is mocked. | `web/src/lib/components` |
| End to end | Playwright tests against the Vite dev server with the API stubbed at the network layer (`page.route`): the setup and login flows and their field errors. A run against the real binary stays a manual smoke test. | `web/e2e` |

The files in `crates/api/tests` are modules of one test binary, `tests/it.rs`. Cargo links each file of `tests/` as its own binary, and with 56 files that was most of an edit-rebuild: 1m42 before, 22s after, on a warm cache. A new test file needs a `mod` line in `tests/it.rs`; the `every_test_file_is_declared` test fails when it is missing. nextest still runs each test in its own process.

## Fixtures

- `fixtures/tmdb`, `fixtures/torznab`: recorded responses, secrets removed.
- `fixtures/qbittorrent`: answers shaped from the qBittorrent 4.6 and 5.0
  serializers, secrets removed. The version files (`version_v4.txt`,
  `version_v5.txt`) and the recheck, precheck and checking listings
  (`torrents_info_recheck_v4.json`, `torrents_info_recheck_v5.json`,
  `torrents_info_precheck_v4.json`, `torrents_info_precheck_v5.json`,
  `torrents_info_checking.json`) are hand-shaped until a recording from a
  real qBittorrent replaces them.
- `fixtures/radarr`: recorded responses per implemented endpoint. The pinned
  OpenAPI document carries the Radarr version in its file name; response
  fixtures are named after the resource (`movie.json`, `queue.json`, ...).
  `queue.json`, `command.json`, `language.json` and
  `qualityprofile-schema.json` are shaped from the pinned schema (the same
  fallback `fixtures/prowlarr` uses) until `scripts/record_radarr.py`
  replaces them with a recording from a real Radarr of the pinned version.
- `fixtures/sonarr`: recorded responses per implemented endpoint (#96), in
  the same shape as `fixtures/radarr`: the pinned OpenAPI document carries
  the Sonarr version in its file name (`openapi-5.0.0.3041.json`) and the
  response fixtures are named after the resource (`series.json`,
  `episode.json`, ...). No real Sonarr was available for the first set, so
  each fixture is shaped from the pinned schema (the same fallback
  `fixtures/prowlarr` uses) until `scripts/record_sonarr.py` replaces it
  with a recording from a real Sonarr of the pinned version; values are
  plausible without carrying any operator's secrets or paths. The
  `languageprofile.json` fixture is shaped the same way, although the
  handler itself returns the empty list docs/14 specifies. `command.json`
  covers `POST /command`; its two command names are pinned by the API tests.
  `GET /queue` had no fixture on the same terms until #114 implemented it
  (with the other dashboard reads and the ICS feed, inventoried like
  Radarr's).
- `fixtures/indexer_sync`: recorded indexer list answers for Radarr, Sonarr,
  Lidarr, Readarr and Whisparr, shaped from the Radarr and Sonarr recorded
  fixtures until real recordings replace them. `crates/api/tests/indexer_sync.rs`
  serves them from a fake app that masks keys and drops unknown fields like the
  real apps, so no test contacts a real app.
- `fixtures/prowlarr`: v1 GET /api/v1/indexer and GET /api/v1/system/status
  answers, shaped from the API schema, and the pinned Prowlarr OpenAPI
  document `openapi-3.2.1.5871.json`. The contract test in
  `crates/arr-compat/tests/prowlarr_schema.rs` validates the v1 DTOs against
  it, and `crates/api/tests/prowlarr_api.rs` checks the live responses.
- `fixtures/definition_fixtures`: one directory per tracker fixture with
  `definition.yml`, `fixture.json` (recorded request, context, response
  metadata and expected releases) and the saved response body. Tests replay
  the response through the row and field engine (#708). The request is data
  only, and no test contacts a live tracker.
- `fixtures/definition_support.json`: the support baseline for the pinned
  Prowlarr/Indexers commit, with the commit hash and archive SHA-256. The
  definitions themselves are not committed because that repository has no
  licence file (ADR 0016); CI downloads the pinned archive and checks the
  hash (see [Tracker definition fixtures](#tracker-definition-fixtures)).
- `fixtures/ai/hostile_media.json`: hostile release names and file names that
  ask a model to widen its tools or skip approval. The injection tests feed
  them through the real tool allow-list and approval code with a fake
  provider, and assert that no forbidden tool runs and no approval is skipped.
  Budget tests count calls to the fake provider and assert that an
  over-budget turn makes no next provider call for a rule cap and for the
  global cap.
- The release-name table in [07-release-scoring.md](07-release-scoring.md) is
  a data file read by the tests and by the doc check.

## Compat contract tests

1. Record: `scripts/record_radarr.py` calls a real Radarr and stores the
   response bodies. Configuration is environment-only: `RADARR_BASE_URL`
   (default `http://localhost:8989`) and `RADARR_API_KEY` (required). The key
   is sent as a header, never printed or written; responses are scrubbed of
   values under secret-looking keys (password, api key, token, secret) and a
   file that contains the key anywhere is refused. `--dry-run` prints the
   plan without calling Radarr. Each request is fixed, so the stored fixture
   is the response body; write endpoints return the same resources the reads
   record. The endpoint inventory (`COMPAT_ENDPOINTS` in `arr-compat`) is
   the gate: registering a compat route without an inventory row and a
   fixture, or letting a handler status drift from the pinned document,
   fails the tests in `crates/arr-compat/tests/schema.rs` and
   `crates/api/tests/radarr.rs`, which the Rust coverage CI job runs.

   Sonarr is the same method (#96): `scripts/record_sonarr.py` calls a real
   Sonarr (`SONARR_BASE_URL`, default `http://localhost:8989`, and required
   `SONARR_API_KEY`) and stores the response bodies under `fixtures/sonarr`.
   In addition to the secret-looking keys above, values under path-like keys
   (`*Path`, `appData`) are replaced so no operator filesystem layout reaches
   the repository, and a file containing the key anywhere is refused. The
   Sonarr inventory (`COMPAT_ENDPOINTS` in `arr_compat::sonarr`) gates
   `crates/api`'s registered routes the same way, and every docs/14 Sonarr
   row is accounted for: either an inventory row with a fixture, or a row in
   `UNIMPLEMENTED_ENDPOINTS` (currently empty; `GET /queue` left it when #114
   implemented it, and `POST /command` when #98 implemented it) that the API
   tests pin as `501`. One deliberate
   difference from Radarr: the pinned
   Sonarr document answers `200` to every write, so our `201` creates and
   `204` series delete are listed as status deviations in
   `crates/arr-compat/tests/sonarr_schema.rs` rather than matching it.
2. Schema check: each of our responses validates against the pinned Radarr,
   Sonarr or Prowlarr OpenAPI document. No field in the upstream schema is
   omitted.
3. Shape check: for the same request, our response has the same set of keys
   and types as the recorded (or schema-shaped) one.
4. Client check: one test per app replays the exact request sequence that
   Seerr sends (`seerr_request_sequence_...` for Radarr,
   `seerr_sonarr_request_sequence_...` for Sonarr).

This method is final (review of 2026-11-16). Steps 2 to 4 run in CI from M6;
step 1 is run by hand when a pinned version changes. The pinned versions and
the Seerr commits the endpoint tables were taken from are recorded in
[14-compatibility.md](14-compatibility.md): Radarr `7.0.3.10918` with Seerr
`fc53b3d`, Sonarr `5.0.0.3041` with Seerr `3f3fee5`.

## Tracker definition fixtures

A fixture is a saved tracker response and the releases it should produce. No
test or CI job calls a live tracker. Add one when a definition or the row and
field engine gains a tracker shape that needs a recording:

1. Record the request and response with
   `python scripts/record_definition_fixture.py`. The script is configured
   with environment-only secrets: `DEFINITION_API_KEY`, `DEFINITION_COOKIE`,
   `DEFINITION_USERNAME` and `DEFINITION_PASSKEY`. It sends one request,
   stores the response body under `fixtures/definition_fixtures/<name>` and
   writes `definition.yml` and `fixture.json`. Before writing, it removes API
   keys, cookies, user names, passkeys and URL credentials from the request
   URL, request headers, request body and response body, in UTF-8 and in the
   response charset, and it refuses to write a file that still contains a
   given secret. `--dry-run` prints the plan without sending the request and
   scrubs environment secrets.
2. Fill or update the `expected` section. Run
   `cargo run --locked -p definitions --bin definition-support -- fixtures fixtures/definition_fixtures/<name> --write-expected`
   and review the diff. The section lists each release's field map, skipped
   rows, dropped rows, the reported total count, or an expected error with its
   field, filter and reason. Field maps are compared without regard to key
   order.
3. Run `cargo nextest run -p definitions` or
   `definition-support fixtures fixtures/definition_fixtures`. The fixture
   test compares the releases from `ResponseReader` with the expected value
   and reports any mismatch.

Hostile fixtures use the same format with an expected error. They cover a
regex that hits the backtrack limit and a template that hits the range
iteration limit; the response reader tests cover the response size, document
node and depth limits. The definition source tests cover archive symlinks,
duplicate entries and path escapes. The support report covers definitions
that use a forbidden header.

The support report checks every definition in a folder or update archive:

```
cargo run --locked -p definitions --bin definition-support -- report <definition-folder-or-zip>
cargo run --locked -p definitions --bin definition-support -- report <definition-folder-or-zip> --json
```

The text output lists the summary, the unsupported feature counts and each
definition with its unsupported features and reasons. A definition is
supported when it parses and uses no feature the engine reports as unsupported.
The report currently covers encoding, selector and template compilation,
missing search paths, a missing or empty rows selector, JSON `rows.remove`,
login, CAPTCHA, download resolution and forbidden request headers.
`fixtures/definition_support.json` stores the allowed unsupported features for
the pinned Prowlarr/Indexers commit. The `Definition support` CI
job downloads that archive, verifies its SHA-256 and runs:

```
python3 scripts/check_definition_support.py --binary target/debug/definition-support
```

The check fails when a definition that was supported gains an unsupported
feature, when a definition disappears from the set, or when an unsupported
definition gains a new unsupported feature. Improving support passes without a
baseline change; after a deliberate support change, run
`python3 scripts/check_definition_support.py --binary target/debug/definition-support --update`
and commit the updated baseline.

## CI

`.github/workflows/ci.yml` runs eight jobs on every pull request and on every
push to `main`:

| Job | Steps |
|---|---|
| Rust lint | `cargo fmt --all --check`; `cargo clippy --workspace --all-targets --locked -- -D warnings`; `cargo audit` (fails on any advisory outside the allowlist in `.cargo/audit.toml`) |
| Rust coverage | `just coverage`: all Rust tests under `cargo llvm-cov nextest`, with the minimums below. The tests also compare the generated OpenAPI document with the committed `openapi.json` by value (`crates/api/tests/openapi_document.rs`), with object keys sorted, because utoipa extension key order changes between runs and a byte comparison would flake |
| Definition support | Downloads the pinned Prowlarr/Indexers archive with its SHA-256 checked, then runs `definition-support check` against `fixtures/definition_support.json` (see [Tracker definition fixtures](#tracker-definition-fixtures)) |
| OpenAPI drift | `bun install --frozen-lockfile` in `web`, then `just gen` and `git diff --exit-code` on `web/src/lib/api/schema.d.ts`. A content change in the TypeScript client fails the PR |
| Web | `bun run check` (static-SPA check and `svelte-check`), `bun run lint` (Oxlint through `vp lint`), `bun run test` (Vitest with coverage), `bunx playwright install --with-deps chromium` then `bun run test:e2e` (Playwright, API stubbed), `bun run build` |
| Core tests on Windows | `cargo nextest run -p core --locked` |
| Workflows | `actionlint` over both workflow files, `python3 scripts/test_record_definition_fixture.py` against a local HTTP server, then `python3 scripts/test_release_workflow.py`: structural checks on `release.yml` (checkout before the version check, version check before the build, both platforms requested, QEMU set up before buildx, the `$BUILDPLATFORM` frontend pin, build pushed by digest with `APT_REFRESH`, build before resolve, no other step tags or pushes before the scans, scans before tags, the Tags step lists both registries, scans and signing addressed by platform digest) and its version-check, resolve, tag and digest-check shell blocks run against a stubbed `docker`. The release workflow itself only runs on a version tag, so this job is what exercises it on a pull request |
| Docker image | Builds the image with no push on every PR and push to `main`, then scans it with Trivy. A fixable HIGH or CRITICAL advisory fails the job. No path filter: the `Dockerfile` reads `crates/`, `Cargo.lock` and `web/`, so most changes can break the build. |

Cache. The Rust jobs and the Windows job use `Swatinem/rust-cache`, and the Docker job
uses the GitHub Actions layer cache. GitHub allows 10 GB of caches per
repository and evicts the oldest entries beyond that. Only runs on `main` save
a cache; a pull request restores the one from `main`. Each Rust job has its own
entry, and a change to `Cargo.lock` adds a new entry beside the old one. A save per pull request
(about 1.7 GB for the Rust cache alone) once pushed the total to 10.9 GB. The
cargo commands in CI pass `--locked`, so a stale `Cargo.lock` fails the job
instead of being rewritten. On Windows, `.cargo/config.toml` links with
`rust-lld`.

The Rust jobs run in an `ubuntu:26.04` container, because the auth library
links OpenSSL 3 and ICU 78 (ADR 0006).

Supply chain gates. The Rust lint job runs `cargo audit` with no
`continue-on-error`. Four transitive advisories sit in the allowlist in
`.cargo/audit.toml` because the fix needs a breaking upstream release that
better-auth or sea-orm has not taken. Each entry names the upstream that
unblocks it. Remove the entry when that upstream moves. Any other advisory,
including a new one in a pinned crate, fails the job. The release workflow
scans both pushed platform images with Trivy, attaches SBOM and provenance
attestations at build time, and signs the index digest and both platform
digests with cosign in both registries.
[13-deployment.md](13-deployment.md) has the release side.

Not in the workflow yet:

- The importer tests on Windows ([09-filesystem.md](09-filesystem.md)).

The release workflow in `.github/workflows/release.yml` checks that the
version tag matches the workspace version in `Cargo.toml`, builds the
multi-arch image and pushes it by digest, scans both platform images with
Trivy, then adds the tags in two registries and signs the digests with
cosign. No image is published yet (see [13-deployment.md](13-deployment.md)).

The compat contract tests (#80 for Radarr, #96 for Sonarr) run in the Rust
coverage job: they need no Radarr or Sonarr instance, only the pinned documents and
recorded fixtures in the repository.

## Coverage

Aim: as high as the code allows. Measured with `cargo llvm-cov` and Vitest
coverage on every pull request.

| Scope | Minimum line coverage |
|---|---|
| `crates/core` (parsing, scoring, custom formats, naming, permissions, state machines) | 90% |
| Rust workspace overall | 80% |
| `web/src/lib` (stores, helpers, API wrappers; `.ts` files) | 80% |

Not counted, because no test of ours can or should cover it:

- Rust: `crates/db/src/auth_schema.rs` (generated) and `crates/api/src/main.rs`
  (process start; the end-to-end tests run it).
- Web: the vendored shadcn-svelte code (`components/ui`, `hooks`, `utils.ts`),
  the `.svelte` components (the component tests exercise them, but the
  minimum is measured on the `.ts` count above),
  the generated `api/schema.d.ts`, and modules that only create an instance
  (`api/client.ts`). The list is in `web/vite.config.ts`.

`just coverage` runs the Rust part locally; `bun run test` runs the web part.

A pull request fails below a minimum. The minimums go up when the real
numbers allow it; they never go down.

## Not tested automatically

- Real indexers, real TMDB.
- A real qBittorrent, except one optional local test.
- Seerr end to end: manual checklists in M6 and M8 ([seerr-manual-test.md](seerr-manual-test.md),
  with the run record). Not automated with containers in CI.

## Decisions (2026-11-15)

- Coverage: measured and enforced with the minimums above.
- The Seerr test stays manual. The replayed Seerr request sequence in the
  contract tests covers regressions in CI. The manual run record (Seerr
  version, logged 501s and their decisions) lives in
  [seerr-manual-test.md](seerr-manual-test.md).
