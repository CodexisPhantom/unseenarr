# projectmem - t3-f0ede0ff-2ed6d2d39d11e08a

_Last updated: 2026-11-30_

## Project purpose
One self-hosted app that replaces Sonarr, Radarr, Prowlarr and Bazarr, including multiple Sonarr/Radarr instances. Status: M0 (foundation) is built; no feature for users yet.

## Recent issues
- [DONE] #legacy_ea79 Legacy issue: fix: mark run-now tasks running before returning (#67) -> fix: mark run-now tasks running before returning (#67) (fixed)
- [DONE] #legacy_2153 Legacy issue: fix: import without blocking and reconcile orphaned targets -> fix: import without blocking and reconcile orphaned targets (fixed)

## Decisions
- No decisions logged yet.

## Notes
- feat: import completed downloads with hardlink and copy fallback
- chore: regenerate API types for scheduled tasks (#67)
- feat: expose import settings and filesystem warning
- feat: add import settings section to the web UI
- style: format the import settings and importer
- test: cover the import settings routes
- test: cover scheduled task routes in permission coverage (#67)
- Merge pull request #262 from CodexisPhantom/feat/65-importer
- Merge branch 'main' into feat/67-scheduler
- Merge pull request #263 from CodexisPhantom/feat/67-scheduler

## Key files
- `crates/api/src/lib.rs`
- `crates/api/src/downloads.rs`
- `crates/db/src/downloads.rs`
- `crates/db/src/entities/downloads.rs`
- `crates/db/src/history.rs`
- `crates/db/src/migration.rs`
- `crates/db/src/entities/mod.rs`
- `crates/db/src/entities/scheduled_tasks.rs`
- `crates/db/src/lib.rs`
- `crates/db/src/tasks.rs`
- `crates/api/src/main.rs`
- `crates/api/src/scheduler.rs`
- `crates/api/src/tasks.rs`
- `crates/api/tests/tasks.rs`
- `crates/api/src/import_sources.rs`
- `crates/api/src/importer.rs`
- `openapi.json`
- `web/src/lib/api/schema.d.ts`
- `crates/api/src/import_settings.rs`
- `web/src/lib/components/import-section.svelte`

## Open questions
- None logged yet.
