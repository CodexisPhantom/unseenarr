//! The Radarr v3 API as companion tools see it (docs/14-compatibility.md,
//! section D) and the read-only client for importing from a running Radarr
//! instance (docs/08-integrations.md, "Radarr as import source (M6)").

pub mod client;
pub mod dto;
pub mod map;
pub mod webhook;

pub use client::{RadarrClient, RadarrError};

/// The Radarr release whose OpenAPI document is pinned in
/// `fixtures/radarr/openapi-<version>.json`. `GET /system/status` reports it.
/// Raise it together with the pinned document.
pub const RADARR_VERSION: &str = "7.0.3.10918";

/// Where the Radarr API lives, as `system/status` reports in `urlBase`.
pub const URL_BASE: &str = "/radarr";

/// One implemented Radarr compat endpoint and the recorded fixture that
/// pins its response shape (issue #80, docs/12-testing.md). The contract
/// tests fail when a registered route is missing here, when a listed
/// fixture is missing, or when `status` stops matching the success status
/// in the pinned OpenAPI document. `fixture` is empty for endpoints whose
/// success response has no body.
pub struct CompatEndpoint {
    pub method: &'static str,
    /// Full path as registered by the compat router, e.g. `/radarr/api/v3/movie/{id}`.
    pub path: &'static str,
    /// File name under `fixtures/radarr/`, or empty for a body-less response.
    pub fixture: &'static str,
    /// Success status in the pinned upstream OpenAPI document.
    pub status: u16,
}

/// Every Radarr compat route `crates/api` registers. Keep in step with
/// `radarr::routes()` and `radarr_recyclarr::routes()`; the API-side
/// inventory test compares this list against the live router entries.
pub const COMPAT_ENDPOINTS: &[CompatEndpoint] = &[
    CompatEndpoint {
        method: "GET",
        path: "/radarr/api/v3/system/status",
        fixture: "system_status.json",
        status: 200,
    },
    CompatEndpoint {
        method: "GET",
        path: "/radarr/api/v3/qualityprofile",
        fixture: "qualityprofile.json",
        status: 200,
    },
    CompatEndpoint {
        method: "GET",
        path: "/radarr/api/v3/qualityprofile/schema",
        fixture: "qualityprofile-schema.json",
        status: 200,
    },
    CompatEndpoint {
        method: "GET",
        path: "/radarr/api/v3/qualityprofile/{id}",
        fixture: "qualityprofile.json",
        status: 200,
    },
    CompatEndpoint {
        method: "POST",
        path: "/radarr/api/v3/qualityprofile",
        fixture: "qualityprofile.json",
        status: 201,
    },
    CompatEndpoint {
        method: "PUT",
        path: "/radarr/api/v3/qualityprofile/{id}",
        fixture: "qualityprofile.json",
        status: 202,
    },
    CompatEndpoint {
        method: "GET",
        path: "/radarr/api/v3/language",
        fixture: "language.json",
        status: 200,
    },
    CompatEndpoint {
        method: "GET",
        path: "/radarr/api/v3/rootfolder",
        fixture: "rootfolder.json",
        status: 200,
    },
    CompatEndpoint {
        method: "GET",
        path: "/radarr/api/v3/movie",
        fixture: "movie.json",
        status: 200,
    },
    CompatEndpoint {
        method: "GET",
        path: "/radarr/api/v3/movie/lookup",
        fixture: "movie.json",
        status: 200,
    },
    CompatEndpoint {
        method: "GET",
        path: "/radarr/api/v3/movie/{id}",
        fixture: "movie.json",
        status: 200,
    },
    CompatEndpoint {
        method: "POST",
        path: "/radarr/api/v3/movie",
        fixture: "movie.json",
        status: 201,
    },
    // Seerr sends the id in the body (`PUT /movie`); upstream registers
    // `PUT /movie/{id}` with 202. The contract test maps the status there.
    CompatEndpoint {
        method: "PUT",
        path: "/radarr/api/v3/movie",
        fixture: "movie.json",
        status: 202,
    },
    // The bulk editor answers with the changed movies, like upstream.
    CompatEndpoint {
        method: "PUT",
        path: "/radarr/api/v3/movie/editor",
        fixture: "movie.json",
        status: 200,
    },
    CompatEndpoint {
        method: "PUT",
        path: "/radarr/api/v3/movie/{id}",
        fixture: "movie.json",
        status: 202,
    },
    CompatEndpoint {
        method: "DELETE",
        path: "/radarr/api/v3/movie/{id}",
        fixture: "",
        status: 200,
    },
    CompatEndpoint {
        method: "GET",
        path: "/radarr/api/v3/queue",
        fixture: "queue.json",
        status: 200,
    },
    CompatEndpoint {
        method: "POST",
        path: "/radarr/api/v3/command",
        fixture: "command.json",
        status: 201,
    },
    CompatEndpoint {
        method: "GET",
        path: "/radarr/api/v3/tag",
        fixture: "tag.json",
        status: 200,
    },
    CompatEndpoint {
        method: "POST",
        path: "/radarr/api/v3/tag",
        fixture: "tag.json",
        status: 201,
    },
    CompatEndpoint {
        method: "PUT",
        path: "/radarr/api/v3/tag/{id}",
        fixture: "tag.json",
        status: 202,
    },
    CompatEndpoint {
        method: "GET",
        path: "/radarr/api/v3/customformat",
        fixture: "customformat.json",
        status: 200,
    },
    CompatEndpoint {
        method: "GET",
        path: "/radarr/api/v3/customformat/schema",
        fixture: "customformat-schema.json",
        status: 200,
    },
    CompatEndpoint {
        method: "GET",
        path: "/radarr/api/v3/customformat/{id}",
        fixture: "customformat.json",
        status: 200,
    },
    CompatEndpoint {
        method: "POST",
        path: "/radarr/api/v3/customformat",
        fixture: "customformat.json",
        status: 201,
    },
    CompatEndpoint {
        method: "PUT",
        path: "/radarr/api/v3/customformat/{id}",
        fixture: "customformat.json",
        status: 202,
    },
    CompatEndpoint {
        method: "DELETE",
        path: "/radarr/api/v3/customformat/{id}",
        fixture: "",
        status: 200,
    },
    CompatEndpoint {
        method: "GET",
        path: "/radarr/api/v3/qualitydefinition",
        fixture: "qualitydefinition.json",
        status: 200,
    },
    CompatEndpoint {
        method: "PUT",
        path: "/radarr/api/v3/qualitydefinition/update",
        fixture: "qualitydefinition.json",
        status: 200,
    },
    CompatEndpoint {
        method: "GET",
        path: "/radarr/api/v3/health",
        fixture: "health.json",
        status: 200,
    },
    CompatEndpoint {
        method: "GET",
        path: "/radarr/api/v3/diskspace",
        fixture: "diskspace.json",
        status: 200,
    },
    CompatEndpoint {
        method: "GET",
        path: "/radarr/api/v3/calendar",
        fixture: "calendar.json",
        status: 200,
    },
    CompatEndpoint {
        method: "GET",
        path: "/radarr/api/v3/wanted/missing",
        fixture: "wanted-missing.json",
        status: 200,
    },
    CompatEndpoint {
        method: "GET",
        path: "/radarr/api/v3/history",
        fixture: "history.json",
        status: 200,
    },
    CompatEndpoint {
        method: "GET",
        path: "/radarr/api/v3/queue/status",
        fixture: "queue-status.json",
        status: 200,
    },
    CompatEndpoint {
        method: "GET",
        path: "/radarr/api/v3/queue/details",
        fixture: "queue-details.json",
        status: 200,
    },
];

/// The Radarr calendar feed (`/feed/v3/calendar/radarr.ics` upstream),
/// served outside `/api/v3` like upstream. It has no JSON body to fixture;
/// the API tests pin its text shape. The pinned document lists only a
/// `204` response for it, but upstream answers `200 text/calendar`
/// (its `CalendarFeedController`), so `status` is 200 here.
pub const FEED_ENDPOINTS: &[CompatEndpoint] = &[CompatEndpoint {
    method: "GET",
    path: "/radarr/feed/v3/calendar/radarr.ics",
    fixture: "",
    status: 200,
}];
