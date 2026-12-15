set windows-shell := ["pwsh.exe", "-NoLogo", "-NoProfile", "-Command"]

# List the recipes
default:
    @just --list

# Run the API
dev:
    cargo run -p api

# Run the Vite dev server
web-dev:
    bun run --cwd web dev

# Check formatting and lints; warnings are errors
check:
    cargo fmt --all --check
    cargo clippy --workspace --all-targets -- -D warnings
    cargo audit
    bun run --cwd web check
    bun run --cwd web lint

# Audit Cargo.lock against the RustSec database; the allowlist is in .cargo/audit.toml
audit:
    cargo audit

# Run all tests
test:
    cargo nextest run --workspace
    bun run --cwd web test

# Run the Rust tests with cargo-llvm-cov and nextest; fail below the minimums in docs/12-testing.md
coverage:
    cargo llvm-cov nextest --locked --profile ci --workspace --ignore-filename-regex "(auth_schema|main)\.rs$" --fail-under-lines 80
    cargo llvm-cov nextest --locked --profile ci --package core --fail-under-lines 90

# Build the frontend into web/build
web-build:
    bun run --cwd web build

# Build the frontend, then the release binary
build: web-build
    cargo build --workspace --release

# Regenerate crates/db/src/auth_schema.rs with the Better Auth CLI
gen-auth:
    better-auth-rs generate --plugins two-factor,passkey --output crates/db/src/auth_schema.rs --force

# Regenerate openapi.json and the TypeScript types in web/src/lib/api
gen:
    cargo run -q --locked -p api -- openapi openapi.json
    bun run --cwd web gen
