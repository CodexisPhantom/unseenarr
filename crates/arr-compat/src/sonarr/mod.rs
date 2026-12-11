//! The Sonarr v3 API as companion tools see it (docs/14-compatibility.md,
//! section D "Sonarr endpoints (M8)"): the resources in [`dto`] and the
//! mapping in [`map`].

pub mod dto;
pub mod map;
pub mod webhook;

/// The Sonarr release whose OpenAPI document is pinned in
/// `fixtures/sonarr/openapi-<version>.json`. `GET /system/status` reports it.
/// Raise it together with the pinned document.
pub const SONARR_VERSION: &str = "5.0.0.3041";

/// Where the Sonarr API lives, as `system/status` reports in `urlBase`.
pub const URL_BASE: &str = "/sonarr";

/// One implemented Sonarr compat endpoint and the recorded fixture that
/// pins its response shape (issue #96, docs/12-testing.md). The contract
/// tests fail when a registered route is missing here, when a listed
/// fixture is missing, or when `status` stops matching the success status
/// in the pinned OpenAPI document. `fixture` is empty for endpoints whose
/// success response has no body. The pinned Sonarr document answers `200`
/// to every write, so the `201` creates and the `204` series delete our
/// handlers return are listed here as the deliberate deviations they are
/// (see the contract test's `STATUS_DEVIATIONS`).
pub struct CompatEndpoint {
    pub method: &'static str,
    /// Full path as registered by the compat router, e.g. `/sonarr/api/v3/series/{id}`.
    pub path: &'static str,
    /// File name under `fixtures/sonarr/`, or empty for a body-less response.
    pub fixture: &'static str,
    /// Success status our handler returns.
    pub status: u16,
}

/// Every Sonarr compat route `crates/api` registers. Keep in step with
/// `sonarr::routes()`; the API-side inventory test compares this list
/// against the live router entries.
pub const COMPAT_ENDPOINTS: &[CompatEndpoint] = &[
    CompatEndpoint {
        method: "GET",
        path: "/sonarr/api/v3/system/status",
        fixture: "system_status.json",
        status: 200,
    },
    CompatEndpoint {
        method: "GET",
        path: "/sonarr/api/v3/qualityprofile",
        fixture: "qualityprofile.json",
        status: 200,
    },
    CompatEndpoint {
        method: "GET",
        path: "/sonarr/api/v3/rootfolder",
        fixture: "rootfolder.json",
        status: 200,
    },
    CompatEndpoint {
        method: "GET",
        path: "/sonarr/api/v3/languageprofile",
        fixture: "languageprofile.json",
        status: 200,
    },
    CompatEndpoint {
        method: "GET",
        path: "/sonarr/api/v3/series",
        fixture: "series.json",
        status: 200,
    },
    CompatEndpoint {
        method: "GET",
        path: "/sonarr/api/v3/series/lookup",
        fixture: "series.json",
        status: 200,
    },
    CompatEndpoint {
        method: "GET",
        path: "/sonarr/api/v3/series/{id}",
        fixture: "series.json",
        status: 200,
    },
    CompatEndpoint {
        method: "POST",
        path: "/sonarr/api/v3/series",
        fixture: "series.json",
        status: 201,
    },
    // Seerr sends the id in the body (`PUT /series`); upstream registers
    // `PUT /series/{id}`. The contract test maps the status there.
    CompatEndpoint {
        method: "PUT",
        path: "/sonarr/api/v3/series",
        fixture: "series.json",
        status: 200,
    },
    CompatEndpoint {
        method: "DELETE",
        path: "/sonarr/api/v3/series/{id}",
        fixture: "",
        status: 204,
    },
    CompatEndpoint {
        method: "GET",
        path: "/sonarr/api/v3/episode",
        fixture: "episode.json",
        status: 200,
    },
    CompatEndpoint {
        method: "PUT",
        path: "/sonarr/api/v3/episode/monitor",
        fixture: "",
        status: 200,
    },
    CompatEndpoint {
        method: "GET",
        path: "/sonarr/api/v3/tag",
        fixture: "tag.json",
        status: 200,
    },
    CompatEndpoint {
        method: "POST",
        path: "/sonarr/api/v3/tag",
        fixture: "tag.json",
        status: 201,
    },
    CompatEndpoint {
        method: "PUT",
        path: "/sonarr/api/v3/tag/{id}",
        fixture: "tag.json",
        status: 200,
    },
];

/// One Sonarr endpoint in the docs/14 table that is deliberately not
/// implemented: after API-key authentication it returns the logged `501`
/// fallback, and a test pins that (issue #96).
pub struct UnimplementedEndpoint {
    pub method: &'static str,
    /// Full path as a client sends it, e.g. `/sonarr/api/v3/queue`.
    pub path: &'static str,
    /// Why the row is unimplemented (the docs/14 status cell).
    pub reason: &'static str,
}

/// Every docs/14 Sonarr row that is not implemented (#79). `POST /command`
/// is one route for both Seerr commands; the API test sends each command
/// name and pins `501` for both.
pub const UNIMPLEMENTED_ENDPOINTS: &[UnimplementedEndpoint] = &[
    UnimplementedEndpoint {
        method: "GET",
        path: "/sonarr/api/v3/queue",
        reason: "Not implemented (501, #79)",
    },
    UnimplementedEndpoint {
        method: "POST",
        path: "/sonarr/api/v3/command",
        reason: "Not implemented (501, #79)",
    },
];
