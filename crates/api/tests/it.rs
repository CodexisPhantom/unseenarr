//! Every integration test of this crate, built as one binary.
//!
//! Cargo links each file in `tests/` as its own binary, and the 56 links were
//! most of an edit-rebuild. `autotests = false` in `Cargo.toml` turns that
//! off, so a new test file must be declared here: the last test fails when it
//! is not. nextest still runs each test in its own process.

mod ai_chat;
mod ai_providers;
mod ai_rules;
mod api_keys;
mod audit;
mod auth;
mod backups;
mod base_path;
mod blocklist;
mod bulk_edit;
mod calendar;
mod collections;
mod compat_addresses;
mod compose_example;
mod cross_seed;
mod custom_formats;
mod dashboard_compat;
mod definition_support;
mod definitions;
mod download_clients;
mod downloads;
mod events;
mod grab;
mod health;
mod history;
mod import_settings;
mod import_sources;
mod indexer_history;
mod indexer_sync;
mod indexers;
mod library;
mod library_access_scope;
mod logs;
mod lookup;
mod manual_import;
mod mcp;
mod me;
mod metrics;
mod missing_search;
mod movies;
mod naming_settings;
mod notifications;
mod openapi_document;
mod permissions;
mod profiles;
mod prowlarr_api;
mod prowlarr_feed;
mod proxy;
mod quality_definitions;
mod queue;
mod radarr;
mod radarr_command_queue;
mod radarr_movies;
mod radarr_recyclarr;
mod radarr_status_profile_rootfolder;
mod recycle_bin;
mod release_search;
mod releases;
mod requests;
mod retention;
mod roles;
mod root_folders;
mod rss;
mod seeding;
mod settings_automation;
mod setup;
mod shows;
mod sonarr;
mod subtitles;
mod tasks;
mod tools;
mod trash_guides;
mod tv_releases;
mod tvdb;
mod users;

/// A test file that is not declared above would be silently skipped.
#[test]
fn every_test_file_is_declared() {
    let source = include_str!("it.rs");
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    for entry in std::fs::read_dir(dir).expect("tests directory is readable") {
        let path = entry.expect("directory entry is readable").path();
        if path.extension().is_none_or(|ext| ext != "rs") {
            continue;
        }
        let name = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .expect("UTF-8 file name");
        if name != "it" {
            assert!(
                source.contains(&format!("\nmod {name};")),
                "tests/{name}.rs is not declared in tests/it.rs, so it never runs"
            );
        }
    }
}
