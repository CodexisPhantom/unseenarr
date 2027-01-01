//! The Prowlarr v1 API as companion tools see it
//! (`docs/14-compatibility.md`, section F) and the read-only client for
//! importing indexers from a running Prowlarr instance
//! (`docs/08-integrations.md`, "Prowlarr as import source", and
//! `docs/14-compatibility.md`, section C).

pub mod client;
pub mod dto;

pub use client::{ProwlarrClient, ProwlarrError, feed_url};

/// The Prowlarr release whose OpenAPI document is pinned in
/// `fixtures/prowlarr/openapi-<version>.json`. `GET /prowlarr/api/v1/system/status`
/// reports it. Raise it together with the pinned document.
pub const PROWLARR_VERSION: &str = "3.2.1.5871";

/// Where the Prowlarr-compatible v1 API lives, as `urlBase` reports it.
pub const URL_BASE: &str = "/prowlarr";

/// The value Prowlarr puts in place of a password or API key field in the
/// indexer resource (`SchemaBuilder.cs`, `PRIVATE_VALUE`).
pub const MASKED_VALUE: &str = "********";
