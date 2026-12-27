# Contributing

Run the commands below from the repository root unless a step says otherwise.

## Requirements

- Rust 1.100.1 (edition 2024). The version is pinned in `rust-toolchain.toml`
  at the repository root, so rustup installs it on the first `cargo` command.
  `rust-version` in `Cargo.toml` states the same version as the minimum.
  Optional: `rustup toolchain install nightly`, then `cargo +nightly check`,
  `build` or `nextest run` compiles with 8 frontend threads
  (`.cargo/config.toml`). CI and Docker use the pinned version.
  `just`, [`cargo-nextest`](https://nexte.st)
- Bun. `bun install` in `web/` also installs [Vite+](https://viteplus.dev)
  (`vp`), which runs the dev server, build, lint and unit tests.
- OpenSSL 3 and ICU 78 development files. `rustls` does not remove the
  OpenSSL requirement (ADR 0006). Set `RUST_ICU_MAJOR_VERSION_NUMBER=78`. On
  Windows also set `OPENSSL_DIR` and `RUST_ICU_LINK_SEARCH_DIR`, and put both
  `bin` folders on `PATH`.
- On Windows, `.cargo/config.toml` sets the linker to `rust-lld`, which ships
  with the toolchain and needs no install. Do not set `RUSTFLAGS`; it replaces
  target rustflags instead of adding to them.

## Commands

| Command | Does |
|---|---|
| `just dev` | Runs the API (`cargo run -p api`) |
| `just web-dev` | Runs the Vite dev server for the UI |
| `just check` | `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo audit`, `bun run check`, `bun run lint` |
| `just audit` | `cargo audit` against `.cargo/audit.toml` |
| `just coverage` | Rust tests with `cargo llvm-cov nextest`; fails below the minimums in docs/12 |
| `just test` | Rust tests (`cargo nextest`) and frontend tests |
| `just gen` | Regenerates `openapi.json` and the TypeScript client |
| `just gen-auth` | Regenerates `crates/db/src/auth_schema.rs` with the Better Auth CLI |
| `just web-build` | Builds the frontend into `web/build` |
| `just build` | Builds the frontend, then the release binary with the UI embedded |

CI fails when the committed `openapi.json` differs by value from the
generated document, and when `just gen` changes the committed TypeScript
client. CI also runs `cargo audit`
and fails on any advisory outside the allowlist in `.cargo/audit.toml`. Each
allowlist entry names the upstream release that unblocks the fix. Remove the
entry when that upstream moves.

## Add a shadcn-svelte component

```
cd web
bun x shadcn-svelte@latest add <name>
```

The component is copied into `web/src/lib/components/ui/`. Commit it. Do not
add a second component library. Build missing components on Bits UI in the
same style. See [docs/16-frontend.md](docs/16-frontend.md).

## Add a route

1. Write the handler in `crates/api` with its utoipa annotation.
2. Declare exactly one required permission, or mark the route public.
3. Run `just gen` and commit the generated files.
4. The route coverage test fails if step 2 is missing.

## Add a permission

1. Add the variant to the `Permission` enum in `crates/core`.
2. Add its line to the catalog in [docs/15-permissions.md](docs/15-permissions.md).
3. Use it on at least one route.
4. Run `just gen`. The frontend permission type updates from the OpenAPI spec.

The Owner role gets new permissions automatically. Custom roles do not.

## Change the database

Add a new versioned migration in `crates/db`. Never edit a released migration.
Auth tables change only through our own migrations. See
[docs/04-database.md](docs/04-database.md).

## Release

Set `version` in `[workspace.package]` of `Cargo.toml` and push a version
tag such as `v0.1.0`. The tag must equal the Cargo version with a `v`
prefix. `.github/workflows/release.yml` compares the tag with `Cargo.toml`
before the build and stops on a mismatch. It then builds the multi-arch
image (`linux/amd64` and `linux/arm64`) in one build with SBOM and
provenance attestations, pushes it by digest with no tags, scans each
platform image with Trivy, and fails the release on a fixable HIGH or
CRITICAL advisory. Only after both scans pass does it add `x.y.z`, `x.y`
and `latest` to `ghcr.io/codexisphantom/unseenarr` and
`codexisphantom/unseenarr` with one `docker buildx imagetools create` call
per registry, retrying each call up to three times. A pre-release tag
(`v0.2.0-rc.1`) gets only its own version tag. The workflow checks that
both registries hold the same index digest and that it lists both
platforms, then signs the index digest and both platform digests with
cosign in both registries. Signing needs no repository secret, since cosign
uses the workflow OIDC token.

A failed scan adds no tag in either registry, but the untagged image index
and platform images stay in GHCR and can be pulled by digest. Delete the
untagged package versions for that digest in the GitHub package settings if
they should not stay. If the tag step still fails after its retries, it
prints the tags created in earlier calls and the tags requested in the
failed registry. Delete any tag that run created in GHCR or Docker Hub by
hand before retrying, because the workflow never deletes published tags.
See [docs/13-deployment.md](docs/13-deployment.md).

Repository secrets (Settings > Secrets and variables > Actions):

| Secret | Holds |
|---|---|
| `DOCKERHUB_USERNAME` | The Docker Hub user that owns `codexisphantom/unseenarr` |
| `DOCKERHUB_TOKEN` | A Docker Hub access token with write access to that repository |

GHCR uses the workflow's own `GITHUB_TOKEN`. The workflow fails on its first
step, naming the secret, when one of the two is missing.

## Issues and pull requests

- One type label, one or more area labels, one size label, one milestone.
- Compatibility behaviour changes need an update to
  [docs/14-compatibility.md](docs/14-compatibility.md).
