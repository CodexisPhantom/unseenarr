//! Sonarr v3 compatibility API (`/sonarr/api/v3`): mount, API-key-only auth,
//! case-insensitive routing, per-route permissions, logged 501 fallback, and
//! the shared endpoints used by Seerr's Sonarr connection test
//! (docs/14-compatibility.md, section D "Sonarr endpoints (M8)").

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use api::compat::CompatRouteEntry;
use api::{AppState, router, sonarr_feed_routes, sonarr_routes};
use arr_compat::sonarr::SONARR_VERSION;
use arr_compat::sonarr::dto::{
    EpisodeResource, LanguageProfileResource, QualityProfileResource, ReleaseType,
    RootFolderResource, SeriesResource, SystemResource, TagResource,
};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, EntityTrait, PaginatorTrait, Set};
use db::entities::{
    downloads, episode_file_episodes, episode_files, episodes, media_requests, role_permissions,
    roles, seasons, show_aliases, show_profiles, shows, user_role_libraries, user_roles,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;
use tracing::instrument::WithSubscriber;
use tracing_subscriber::prelude::*;
use unseenarr_core::permission::Permission;
use unseenarr_core::quality::Quality as CoreQuality;
use wiremock::matchers::{body_string_contains, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const HOST: &str = "unseenarr.test";
const ORIGIN: &str = "http://unseenarr.test";
const PASSWORD: &str = "correct horse";
const TMDB_KEY: &str = "fixture-key-0123456789abcdef";
const TMDB_TV_1001: &str = include_str!("../../../fixtures/tmdb/tv_1001.json");
const TMDB_TV_1001_SEASON_1: &str = include_str!("../../../fixtures/tmdb/tv_1001_season_1.json");
const TMDB_TV_1001_SEASON_2: &str = include_str!("../../../fixtures/tmdb/tv_1001_season_2.json");
const TMDB_TV_SEARCH: &str = include_str!("../../../fixtures/tmdb/tv_search.json");
const TMDB_FIND_TV: &str = include_str!("../../../fixtures/tmdb/find_tv.json");
const TMDB_FIND_EMPTY: &str = include_str!("../../../fixtures/tmdb/find_empty.json");
const JACKETT_CAPS: &str = include_str!("../../../fixtures/torznab/jackett_caps.xml");
const GRAB_HASH: &str = "aaaabbbbccccddddeeeeffff0000111122223333";
const CATEGORY: &str = "unseenarr";

fn json_body(body: &str, status: u16) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_raw(body.as_bytes().to_vec(), "application/json")
}

#[derive(Debug, Clone)]
struct CapturedEvent {
    level: tracing::Level,
    fields: BTreeMap<String, String>,
}

#[derive(Clone, Default)]
struct CaptureLayer {
    events: Arc<Mutex<Vec<CapturedEvent>>>,
}

impl CaptureLayer {
    fn warns(&self) -> Vec<CapturedEvent> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter(|event| event.level == tracing::Level::WARN)
            .cloned()
            .collect()
    }
}

struct FieldVisitor(BTreeMap<String, String>);

impl tracing::field::Visit for FieldVisitor {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0.insert(field.name().to_owned(), format!("{value:?}"));
    }

    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        self.0.insert(field.name().to_owned(), value.to_owned());
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for CaptureLayer {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        let mut visitor = FieldVisitor(BTreeMap::new());
        event.record(&mut visitor);
        self.events.lock().unwrap().push(CapturedEvent {
            level: *event.metadata().level(),
            fields: visitor.0,
        });
    }
}

struct Reply {
    status: StatusCode,
    content_type: String,
    cookies: Vec<String>,
    body: Value,
}

impl Reply {
    fn session_pair(&self) -> String {
        self.cookies
            .iter()
            .find(|cookie| cookie.contains("session_token="))
            .expect("a session cookie")
            .split(';')
            .next()
            .unwrap()
            .to_owned()
    }
}

struct App {
    router: Router,
    state: AppState,
    owner: String,
    _dir: TempDir,
}

impl App {
    async fn uninitialized(base_url: Option<&str>, tmdb_base_url: Option<String>) -> Self {
        let (db, dir) = db::testing::temp_db().await;
        let mut state = AppState::new(db, "test secret", base_url).await.unwrap();
        if let Some(url) = tmdb_base_url {
            state.tmdb_base_url = url;
        }
        let router = router(state.clone());
        Self {
            router,
            state,
            owner: String::new(),
            _dir: dir,
        }
    }

    async fn new() -> Self {
        Self::initialized(None, None).await
    }

    async fn with_base_url(base_url: Option<&str>) -> Self {
        Self::initialized(base_url, None).await
    }

    async fn with_tmdb_url(url: String) -> Self {
        Self::initialized(None, Some(url)).await
    }

    async fn initialized(base_url: Option<&str>, tmdb_base_url: Option<String>) -> Self {
        let mut app = Self::uninitialized(base_url, tmdb_base_url).await;
        let prefix = app.state.base_path.clone();
        let setup = json!({
            "name": "Owner",
            "email": "owner@example.com",
            "password": PASSWORD,
        });
        let reply = app
            .send(
                Request::post(format!("{prefix}/api/v1/setup"))
                    .header(header::HOST, HOST)
                    .header(header::ORIGIN, ORIGIN)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(setup.to_string()))
                    .unwrap(),
            )
            .await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
        app.owner = reply.session_pair();
        app
    }

    async fn send(&self, request: Request<Body>) -> Reply {
        let response = self.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let content_type = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let cookies = response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|value| value.to_str().unwrap().to_owned())
            .collect();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        Reply {
            status,
            content_type,
            cookies,
            body,
        }
    }

    async fn member(&self, email: &str, permissions: &[&str]) -> String {
        self.state.policy.admit_next_signup(email);
        let body = json!({ "name": "Member", "email": email, "password": PASSWORD });
        let reply = self
            .send(
                Request::post("/api/auth/sign-up/email")
                    .header(header::HOST, HOST)
                    .header(header::ORIGIN, ORIGIN)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let user_id = reply.body["user"]["id"].as_str().unwrap().to_owned();
        let cookie = reply.session_pair();

        let role = roles::ActiveModel {
            name: Set(format!("Role of {email}")),
            is_owner: Set(false),
            created_at: Set(db::now()),
            updated_at: Set(db::now()),
            ..Default::default()
        }
        .insert(&self.state.db)
        .await
        .unwrap();
        for permission in permissions {
            role_permissions::ActiveModel {
                role_id: Set(role.id),
                permission: Set((*permission).into()),
            }
            .insert(&self.state.db)
            .await
            .unwrap();
        }
        user_roles::ActiveModel {
            user_id: Set(user_id),
            role_id: Set(role.id),
            all_libraries: Set(true),
        }
        .insert(&self.state.db)
        .await
        .unwrap();

        cookie
    }

    /// A member whose role is scoped to the given libraries; `None` means all
    /// libraries.
    async fn member_scoped(
        &self,
        email: &str,
        permissions: &[&str],
        library_ids: Option<&[i32]>,
    ) -> String {
        let prefix = &self.state.base_path;
        self.state.policy.admit_next_signup(email);
        let sign_up = json!({ "email": email, "password": PASSWORD, "name": "Seerr" });
        let reply = self
            .send(
                Request::post(format!("{prefix}/api/auth/sign-up/email"))
                    .header(header::HOST, HOST)
                    .header(header::ORIGIN, ORIGIN)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(sign_up.to_string()))
                    .unwrap(),
            )
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let user_id = reply.body["user"]["id"].as_str().unwrap().to_owned();
        let cookie = reply.session_pair();

        let role = roles::ActiveModel {
            name: Set(format!("Role of {email}")),
            is_owner: Set(false),
            created_at: Set(db::now()),
            updated_at: Set(db::now()),
            ..Default::default()
        }
        .insert(&self.state.db)
        .await
        .unwrap();
        for permission in permissions {
            role_permissions::ActiveModel {
                role_id: Set(role.id),
                permission: Set((*permission).into()),
            }
            .insert(&self.state.db)
            .await
            .unwrap();
        }
        user_roles::ActiveModel {
            user_id: Set(user_id.clone()),
            role_id: Set(role.id),
            all_libraries: Set(library_ids.is_none()),
        }
        .insert(&self.state.db)
        .await
        .unwrap();
        if let Some(library_ids) = library_ids {
            for library_id in library_ids {
                user_role_libraries::ActiveModel {
                    user_id: Set(user_id.clone()),
                    role_id: Set(role.id),
                    library_id: Set(*library_id),
                }
                .insert(&self.state.db)
                .await
                .unwrap();
            }
        }

        cookie
    }

    async fn create_key(&self, cookie: &str, permissions: &[&str]) -> String {
        let prefix = &self.state.base_path;
        let body = json!({ "name": "Seerr", "permissions": permissions });
        let reply = self
            .send(
                Request::post(format!("{prefix}/api/v1/me/api-keys"))
                    .header(header::HOST, HOST)
                    .header(header::COOKIE, cookie)
                    .header(header::ORIGIN, ORIGIN)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
        reply.body["key"].as_str().unwrap().to_owned()
    }

    async fn configure_tmdb_key(&self) {
        db::settings::set_secret(
            &self.state.db,
            &self.state.secrets,
            "tmdb.api_key",
            &db::secret::Secret::new(TMDB_KEY),
        )
        .await
        .unwrap();
    }
}

fn req(method: Method, uri: &str) -> axum::http::request::Builder {
    Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, HOST)
}

#[test]
fn sonarr_routes_declare_expected_permissions() {
    let routes = sonarr_routes();
    assert_eq!(routes.verify(), Ok(()));
    assert_eq!(
        routes.entries(),
        &[
            CompatRouteEntry {
                method: Method::GET,
                path: "/sonarr/api/v3/system/status".to_owned(),
                permission: Some(Permission::SettingsRead),
            },
            CompatRouteEntry {
                method: Method::GET,
                path: "/sonarr/api/v3/qualityprofile".to_owned(),
                permission: Some(Permission::ProfilesRead),
            },
            CompatRouteEntry {
                method: Method::GET,
                path: "/sonarr/api/v3/rootfolder".to_owned(),
                permission: Some(Permission::SettingsRead),
            },
            CompatRouteEntry {
                method: Method::GET,
                path: "/sonarr/api/v3/languageprofile".to_owned(),
                permission: Some(Permission::ProfilesRead),
            },
            CompatRouteEntry {
                method: Method::GET,
                path: "/sonarr/api/v3/series".to_owned(),
                permission: Some(Permission::LibraryRead),
            },
            CompatRouteEntry {
                method: Method::GET,
                path: "/sonarr/api/v3/series/lookup".to_owned(),
                permission: Some(Permission::LibraryRead),
            },
            CompatRouteEntry {
                method: Method::GET,
                path: "/sonarr/api/v3/series/{id}".to_owned(),
                permission: Some(Permission::LibraryRead),
            },
            CompatRouteEntry {
                method: Method::POST,
                path: "/sonarr/api/v3/series".to_owned(),
                permission: Some(Permission::LibraryAdd),
            },
            CompatRouteEntry {
                method: Method::PUT,
                path: "/sonarr/api/v3/series".to_owned(),
                permission: Some(Permission::LibraryEdit),
            },
            CompatRouteEntry {
                method: Method::PUT,
                path: "/sonarr/api/v3/series/editor".to_owned(),
                permission: Some(Permission::LibraryEdit),
            },
            CompatRouteEntry {
                method: Method::POST,
                path: "/sonarr/api/v3/seasonpass".to_owned(),
                permission: Some(Permission::LibraryEdit),
            },
            CompatRouteEntry {
                method: Method::DELETE,
                path: "/sonarr/api/v3/series/{id}".to_owned(),
                permission: Some(Permission::LibraryDelete),
            },
            CompatRouteEntry {
                method: Method::GET,
                path: "/sonarr/api/v3/episode".to_owned(),
                permission: Some(Permission::LibraryRead),
            },
            CompatRouteEntry {
                method: Method::GET,
                path: "/sonarr/api/v3/episode/{id}".to_owned(),
                permission: Some(Permission::LibraryRead),
            },
            CompatRouteEntry {
                method: Method::PUT,
                path: "/sonarr/api/v3/episode/monitor".to_owned(),
                permission: Some(Permission::LibraryEdit),
            },
            CompatRouteEntry {
                method: Method::POST,
                path: "/sonarr/api/v3/command".to_owned(),
                permission: Some(Permission::SearchRun),
            },
            CompatRouteEntry {
                method: Method::GET,
                path: "/sonarr/api/v3/tag".to_owned(),
                permission: Some(Permission::LibraryRead),
            },
            CompatRouteEntry {
                method: Method::POST,
                path: "/sonarr/api/v3/tag".to_owned(),
                permission: Some(Permission::LibraryEdit),
            },
            CompatRouteEntry {
                method: Method::PUT,
                path: "/sonarr/api/v3/tag/{id}".to_owned(),
                permission: Some(Permission::LibraryEdit),
            },
            CompatRouteEntry {
                method: Method::GET,
                path: "/sonarr/api/v3/health".to_owned(),
                permission: Some(Permission::SettingsRead),
            },
            CompatRouteEntry {
                method: Method::GET,
                path: "/sonarr/api/v3/diskspace".to_owned(),
                permission: Some(Permission::SettingsRead),
            },
            CompatRouteEntry {
                method: Method::GET,
                path: "/sonarr/api/v3/calendar".to_owned(),
                permission: Some(Permission::LibraryRead),
            },
            CompatRouteEntry {
                method: Method::GET,
                path: "/sonarr/api/v3/wanted/missing".to_owned(),
                permission: Some(Permission::LibraryRead),
            },
            CompatRouteEntry {
                method: Method::GET,
                path: "/sonarr/api/v3/history".to_owned(),
                permission: Some(Permission::QueueRead),
            },
            CompatRouteEntry {
                method: Method::GET,
                path: "/sonarr/api/v3/queue".to_owned(),
                permission: Some(Permission::QueueRead),
            },
            CompatRouteEntry {
                method: Method::GET,
                path: "/sonarr/api/v3/queue/status".to_owned(),
                permission: Some(Permission::QueueRead),
            },
            CompatRouteEntry {
                method: Method::GET,
                path: "/sonarr/api/v3/queue/details".to_owned(),
                permission: Some(Permission::QueueRead),
            },
        ]
    );
}

/// Every registered Sonarr compat route has an inventory row (and so a
/// fixture, checked in `arr-compat`'s schema tests) and vice versa (#96):
/// a new route without a row, or a row for a route that no longer exists,
/// fails here. The docs/14 rows that are not implemented are inventoried
/// separately and must stay unregistered.
#[test]
fn every_registered_sonarr_route_has_a_fixture_in_the_inventory() {
    let registered: Vec<String> = sonarr_routes()
        .entries()
        .iter()
        .chain(sonarr_feed_routes().entries().iter())
        .map(|entry| format!("{} {}", entry.method, entry.path))
        .collect();
    let inventoried: Vec<String> = arr_compat::sonarr::COMPAT_ENDPOINTS
        .iter()
        .chain(arr_compat::sonarr::FEED_ENDPOINTS)
        .map(|endpoint| format!("{} {}", endpoint.method, endpoint.path))
        .collect();
    assert_eq!(registered.len(), inventoried.len(), "route count differs");
    for route in &registered {
        assert!(
            inventoried.contains(route),
            "{route} is registered but has no fixture in COMPAT_ENDPOINTS"
        );
    }
    for route in &inventoried {
        assert!(
            registered.contains(route),
            "{route} is in COMPAT_ENDPOINTS but no such route is registered"
        );
    }
    for endpoint in arr_compat::sonarr::UNIMPLEMENTED_ENDPOINTS {
        let route = format!("{} {}", endpoint.method, endpoint.path);
        assert!(
            !registered.contains(&route),
            "{route} is registered but inventoried as unimplemented"
        );
    }
    // Each inventoried fixture file exists under fixtures/sonarr.
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/sonarr");
    for endpoint in arr_compat::sonarr::COMPAT_ENDPOINTS {
        if endpoint.fixture.is_empty() {
            continue;
        }
        let path = dir.join(endpoint.fixture);
        assert!(
            path.is_file(),
            "{} {}: fixture {} is missing",
            endpoint.method,
            endpoint.path,
            path.display()
        );
    }
}

#[tokio::test]
async fn sonarr_requires_setup_before_owner_exists() {
    let app = App::uninitialized(None, None).await;
    for path in [
        "/sonarr/api/v3/system/status",
        "/Sonarr/API/v3/System/Status",
    ] {
        let reply = app
            .send(req(Method::GET, path).body(Body::empty()).unwrap())
            .await;
        assert_eq!(reply.status, StatusCode::SERVICE_UNAVAILABLE, "{path}");
        assert_eq!(reply.body["code"], "setup_required", "{path}");
    }
}

#[tokio::test]
async fn unauthenticated_and_cookie_requests_return_401_without_warn() {
    let app = App::new().await;

    for uri in [
        "/sonarr/api/v3/system/status",
        "/sonarr/api/v3/anything",
        "/Sonarr/API/v3/QualityProfile",
    ] {
        let capture = CaptureLayer::default();
        let subscriber = tracing_subscriber::registry().with(capture.clone());
        let reply = app
            .send(req(Method::GET, uri).body(Body::empty()).unwrap())
            .with_subscriber(subscriber)
            .await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{uri}");
        assert_eq!(reply.content_type, "application/json", "{uri}");
        assert_eq!(reply.body, json!({ "error": "Unauthorized" }), "{uri}");
        assert!(capture.warns().is_empty(), "{uri}: {:?}", capture.warns());
    }

    // Session cookie alone is never accepted on the compat API.
    let cookie_reply = app
        .send(
            req(Method::GET, "/sonarr/api/v3/system/status")
                .header(header::COOKIE, &app.owner)
                .header(header::ORIGIN, ORIGIN)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(cookie_reply.status, StatusCode::UNAUTHORIZED);
    assert_eq!(cookie_reply.body, json!({ "error": "Unauthorized" }));
}

#[tokio::test]
async fn unimplemented_sonarr_routes_return_501_and_log_one_warn() {
    let app = App::new().await;
    let key = app.create_key(&app.owner, &[]).await;

    let capture = CaptureLayer::default();
    let subscriber = tracing_subscriber::registry().with(capture.clone());
    let reply = app
        .send(
            req(
                Method::GET,
                &format!("/Sonarr/API/v3/Wanted/Cutoff?apikey={key}"),
            )
            .body(Body::empty())
            .unwrap(),
        )
        .with_subscriber(subscriber)
        .await;
    assert_eq!(reply.status, StatusCode::NOT_IMPLEMENTED);
    assert_eq!(reply.content_type, "application/json");
    assert_eq!(
        reply.body,
        json!({
            "message": "Not implemented",
            "method": "GET",
            "path": "/Sonarr/API/v3/Wanted/Cutoff",
        })
    );
    let warns = capture.warns();
    assert_eq!(warns.len(), 1, "{warns:?}");
    assert_eq!(
        warns[0].fields.get("method").map(String::as_str),
        Some("GET")
    );
    assert_eq!(
        warns[0].fields.get("path").map(String::as_str),
        Some("/Sonarr/API/v3/Wanted/Cutoff")
    );
    assert!(
        !warns[0].fields.values().any(|value| value.contains(&key)),
        "API key leaked into warn log: {:?}",
        warns[0].fields
    );
}

#[tokio::test]
async fn sonarr_commands_require_the_permission_matching_the_command_name() {
    let app = App::new().await;
    let search_cookie = app.member("searcher@example.com", &["search:run"]).await;
    let search_key = app.create_key(&search_cookie, &["search:run"]).await;
    let queue_cookie = app.member("queuer@example.com", &["queue:read"]).await;
    let queue_key = app.create_key(&queue_cookie, &["queue:read"]).await;

    let missing = app
        .send(json_req(
            Method::POST,
            "/sonarr/api/v3/command",
            &search_key,
            json!({ "name": "MissingEpisodeSearch", "seriesId": 999999 }),
        ))
        .await;
    assert_eq!(missing.status, StatusCode::CREATED, "{}", missing.body);
    assert_eq!(missing.body["id"], 0);
    assert_eq!(missing.body["name"], "MissingEpisodeSearch");
    assert_eq!(missing.body["commandName"], "Missing Episode Search");
    assert_eq!(missing.body["status"], "queued");

    let refresh = app
        .send(json_req(
            Method::POST,
            "/sonarr/api/v3/command",
            &queue_key,
            json!({ "name": "RefreshMonitoredDownloads" }),
        ))
        .await;
    assert_eq!(refresh.status, StatusCode::CREATED, "{}", refresh.body);
    assert_eq!(refresh.body["name"], "RefreshMonitoredDownloads");
    assert_eq!(refresh.body["commandName"], "Refresh Monitored Downloads");

    let forbidden_search = app
        .send(json_req(
            Method::POST,
            "/sonarr/api/v3/command",
            &queue_key,
            json!({ "name": "MissingEpisodeSearch", "seriesId": 1 }),
        ))
        .await;
    assert_eq!(
        forbidden_search.status,
        StatusCode::FORBIDDEN,
        "{}",
        forbidden_search.body
    );
    assert_eq!(forbidden_search.body["requiredPermission"], "search:run");

    let forbidden_refresh = app
        .send(json_req(
            Method::POST,
            "/sonarr/api/v3/command",
            &search_key,
            json!({ "name": "RefreshMonitoredDownloads" }),
        ))
        .await;
    assert_eq!(
        forbidden_refresh.status,
        StatusCode::FORBIDDEN,
        "{}",
        forbidden_refresh.body
    );
    assert_eq!(forbidden_refresh.body["requiredPermission"], "queue:read");
}

#[tokio::test]
async fn unknown_sonarr_command_returns_501_and_logs_one_warn() {
    let app = App::new().await;
    let key = app
        .create_key(&app.owner, &["search:run", "queue:read"])
        .await;

    let capture = CaptureLayer::default();
    let subscriber = tracing_subscriber::registry().with(capture.clone());
    let reply = app
        .send(json_req(
            Method::POST,
            "/sonarr/api/v3/command",
            &key,
            json!({ "name": "Backup" }),
        ))
        .with_subscriber(subscriber)
        .await;
    assert_eq!(reply.status, StatusCode::NOT_IMPLEMENTED, "{}", reply.body);
    assert_eq!(reply.content_type, "application/json");
    assert_eq!(
        reply.body,
        json!({
            "message": "Not implemented",
            "method": "POST",
            "path": "/sonarr/api/v3/command",
        })
    );
    let warns = capture.warns();
    assert_eq!(warns.len(), 1, "{warns:?}");
    assert_eq!(
        warns[0].fields.get("method").map(String::as_str),
        Some("POST")
    );
    assert_eq!(
        warns[0].fields.get("path").map(String::as_str),
        Some("/sonarr/api/v3/command")
    );
    assert!(
        !warns[0].fields.values().any(|value| value.contains(&key)),
        "API key leaked into warn log: {:?}",
        warns[0].fields
    );
}

#[tokio::test]
async fn sonarr_compat_queue_reuses_live_status_within_the_refresh_interval() {
    let client = MockServer::start().await;
    mount_qb_login_and_categories(&client).await;
    mount_qb_torrents(&client, torrent_json(0.5, "downloading", 120)).await;

    let app = App::new().await;
    let client_id = add_qb_client(&app, &client).await;
    seed_show_download(&app, Some(client_id), GRAB_HASH, "downloading").await;
    let key = app
        .create_key(&app.owner, &["queue:read", "library:read"])
        .await;

    for _ in 0..2 {
        let reply = app
            .send(
                req(Method::GET, "/sonarr/api/v3/queue")
                    .header("X-Api-Key", &key)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        assert_eq!(
            reply.body["records"].as_array().unwrap().len(),
            1,
            "{}",
            reply.body
        );
    }
    assert_eq!(
        torrent_list_requests(&client).await,
        1,
        "a second queue read inside the interval must reuse the cached live status"
    );

    db::settings::set_i64(
        &app.state.db,
        api::downloads::COMPAT_REFRESH_INTERVAL_KEY,
        0,
    )
    .await
    .unwrap();
    let reply = app
        .send(
            req(Method::GET, "/sonarr/api/v3/queue")
                .header("X-Api-Key", &key)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(
        torrent_list_requests(&client).await,
        2,
        "zero turns the queue live-status cache off"
    );
}

#[tokio::test]
async fn sonarr_refresh_monitored_downloads_is_rate_limited_by_the_refresh_interval() {
    let client = MockServer::start().await;
    mount_qb_login_and_categories(&client).await;
    mount_qb_torrents(&client, torrent_json(0.5, "downloading", 120)).await;

    let app = App::new().await;
    let client_id = add_qb_client(&app, &client).await;
    let download_id = seed_show_download(&app, Some(client_id), GRAB_HASH, "queued").await;
    let key = app.create_key(&app.owner, &["queue:read"]).await;

    for _ in 0..2 {
        let reply = app
            .send(json_req(
                Method::POST,
                "/sonarr/api/v3/command",
                &key,
                json!({ "name": "RefreshMonitoredDownloads" }),
            ))
            .await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
    }
    for _ in 0..100 {
        let row = db::downloads::find(&app.state.db, download_id)
            .await
            .unwrap()
            .unwrap();
        if row.state == "downloading" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let row = db::downloads::find(&app.state.db, download_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.state, "downloading");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        torrent_list_requests(&client).await,
        1,
        "a second refresh command inside the interval must not poll the client again"
    );

    db::settings::set_i64(
        &app.state.db,
        api::downloads::COMPAT_REFRESH_INTERVAL_KEY,
        0,
    )
    .await
    .unwrap();
    let reply = app
        .send(json_req(
            Method::POST,
            "/sonarr/api/v3/command",
            &key,
            json!({ "name": "RefreshMonitoredDownloads" }),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
    for _ in 0..100 {
        if torrent_list_requests(&client).await >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        torrent_list_requests(&client).await,
        2,
        "zero turns the refresh floor off"
    );
}

#[tokio::test]
async fn every_implemented_route_enforces_its_permission() {
    let app = App::new().await;
    let cookie = app.member("limited@example.com", &[]).await;
    let empty_key = app.create_key(&cookie, &[]).await;

    let cases = [
        (Method::GET, "/sonarr/api/v3/system/status", "settings:read"),
        (
            Method::GET,
            "/sonarr/api/v3/qualityProfile",
            "profiles:read",
        ),
        (Method::GET, "/sonarr/api/v3/rootfolder", "settings:read"),
        (
            Method::GET,
            "/sonarr/api/v3/languageprofile",
            "profiles:read",
        ),
        (Method::GET, "/sonarr/api/v3/tag", "library:read"),
        (Method::GET, "/sonarr/api/v3/series", "library:read"),
        (Method::GET, "/sonarr/api/v3/series/1", "library:read"),
        (Method::GET, "/sonarr/api/v3/series/lookup", "library:read"),
        (Method::POST, "/sonarr/api/v3/series", "library:add"),
        (Method::PUT, "/sonarr/api/v3/series", "library:edit"),
        (Method::PUT, "/sonarr/api/v3/series/editor", "library:edit"),
        (Method::POST, "/sonarr/api/v3/seasonpass", "library:edit"),
        (Method::DELETE, "/sonarr/api/v3/series/1", "library:delete"),
        (
            Method::GET,
            "/sonarr/api/v3/episode?seriesId=1",
            "library:read",
        ),
        (Method::GET, "/sonarr/api/v3/episode/1", "library:read"),
        (
            Method::PUT,
            "/sonarr/api/v3/episode/monitor",
            "library:edit",
        ),
        (Method::POST, "/sonarr/api/v3/command", "search:run"),
        (Method::POST, "/sonarr/api/v3/tag", "library:edit"),
        (Method::PUT, "/sonarr/api/v3/tag/1", "library:edit"),
        (Method::GET, "/sonarr/api/v3/health", "settings:read"),
        (Method::GET, "/sonarr/api/v3/diskspace", "settings:read"),
        (Method::GET, "/sonarr/api/v3/calendar", "library:read"),
        (Method::GET, "/sonarr/api/v3/wanted/missing", "library:read"),
        (Method::GET, "/sonarr/api/v3/history", "queue:read"),
        (Method::GET, "/sonarr/api/v3/queue", "queue:read"),
        (Method::GET, "/sonarr/api/v3/queue/status", "queue:read"),
        (Method::GET, "/sonarr/api/v3/queue/details", "queue:read"),
    ];

    for (method, path, expected_perm) in cases {
        let reply = app
            .send(
                req(method.clone(), path)
                    .header("X-Api-Key", &empty_key)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{method} {path}");
        assert_eq!(reply.content_type, "application/json", "{method} {path}");
        assert_eq!(reply.body["message"], "Forbidden", "{method} {path}");
        assert_eq!(
            reply.body["requiredPermission"], expected_perm,
            "{method} {path}"
        );
    }
}

#[tokio::test]
async fn system_status_reports_sonarr_version_and_respects_base_path() {
    let app = App::new().await;
    let key = app.create_key(&app.owner, &["settings:read"]).await;

    for path in [
        "/sonarr/api/v3/system/status",
        "/Sonarr/api/v3/System/Status",
    ] {
        let reply = app
            .send(
                req(Method::GET, path)
                    .header("X-Api-Key", &key)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{path}: {}", reply.body);
        let status: SystemResource = serde_json::from_value(reply.body).unwrap();
        assert_eq!(status.app_name, "Sonarr");
        assert_eq!(status.instance_name, "Sonarr");
        assert_eq!(status.version, SONARR_VERSION);
        assert_eq!(status.url_base, "/sonarr");
        assert!(!status.sqlite_version.is_empty());
        assert_eq!(status.sqlite_version, status.database_version);
        assert!(chrono::DateTime::parse_from_rfc3339(&status.start_time.0).is_ok());
    }

    // Sub-path hosting prefixes `urlBase` cleanly.
    let sub = App::with_base_url(Some("http://unseenarr.test/unseenarr")).await;
    let sub_key = sub.create_key(&sub.owner, &["settings:read"]).await;
    let reply = sub
        .send(
            req(Method::GET, "/unseenarr/sonarr/api/v3/system/status")
                .header("X-Api-Key", &sub_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let status: SystemResource = serde_json::from_value(reply.body).unwrap();
    assert_eq!(status.url_base, "/unseenarr/sonarr");
}

#[tokio::test]
async fn quality_profiles_translate_tv_quality_ids_and_match_case_insensitively() {
    let app = App::new().await;
    let key = app.create_key(&app.owner, &["profiles:read"]).await;

    let format = db::custom_formats::create(
        &app.state.db,
        db::custom_formats::Values {
            name: "x265".to_owned(),
            media_kind: "show".to_owned(),
            include_when_renaming: false,
            specifications: json!([{
                "name": "x265",
                "implementation": "ReleaseTitleSpecification",
                "negate": false,
                "required": true,
                "fields": [{ "name": "value", "value": "x265" }]
            }]),
            trash_id: None,
            trash_synced: false,
        },
    )
    .await
    .unwrap();
    // Create a profile using qualities whose Sonarr ids differ from Unseenarr's.
    let custom = db::profiles::create(
        &app.state.db,
        db::profiles::Values {
            media_kind: "show".to_owned(),
            name: "Remux TV".to_owned(),
            upgrade_allowed: true,
            cutoff_quality_id: CoreQuality::Remux1080p.id(), // Unseenarr 30 -> Sonarr 20
            items: json!([
                { "type": "quality", "qualityId": CoreQuality::Bluray480p.id(), "allowed": false },
                { "type": "quality", "qualityId": CoreQuality::Remux1080p.id(), "allowed": true }
            ]),
            language: "en".to_owned(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_format_score: 1,
            protocol_preference: None,
            quality_sizes: None,
            format_scores: vec![db::profiles::FormatScore {
                custom_format_id: format.id,
                score: 50,
            }],
        },
    )
    .await
    .unwrap();

    // Seerr specifically requests `/qualityProfile` with a capital P.
    let reply = app
        .send(
            req(Method::GET, "/sonarr/api/v3/qualityProfile")
                .header("X-Api-Key", &key)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let profiles: Vec<QualityProfileResource> = serde_json::from_value(reply.body).unwrap();
    let found = profiles
        .iter()
        .find(|p| p.id == custom.id)
        .expect("custom profile present");
    assert_eq!(found.name, "Remux TV");
    assert_eq!(found.cutoff, 20);
    assert_eq!(found.format_items.len(), 1);
    assert_eq!(found.format_items[0].format, format.id);
    assert_eq!(found.format_items[0].name, "x265");
    assert_eq!(found.format_items[0].score, 50);
    assert_eq!(found.items.len(), 2);
    assert_eq!(found.items[0].quality.as_ref().unwrap().id, 13);
    assert_eq!(found.items[1].quality.as_ref().unwrap().id, 20);
    assert_eq!(
        found.items[1].quality.as_ref().unwrap().name,
        "Bluray-1080p Remux"
    );
}

#[tokio::test]
async fn root_folders_report_accessibility_space_and_unmapped_subfolders() {
    let app = App::new().await;
    let key = app.create_key(&app.owner, &["settings:read"]).await;

    let tv_dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(tv_dir.path().join("The Expanse")).unwrap();
    std::fs::create_dir(tv_dir.path().join("Stray Show")).unwrap();
    let missing_path = tv_dir.path().join("does-not-exist");

    let live_folder = create_show_root(&app.state.db, tv_dir.path().to_string_lossy().into_owned())
        .await
        .unwrap();
    let missing_folder =
        create_show_root(&app.state.db, missing_path.to_string_lossy().into_owned())
            .await
            .unwrap();
    // A movie root folder is not offered by the Sonarr mount.
    db::root_folders::create(&app.state.db, "/movies".into())
        .await
        .unwrap();
    shows::ActiveModel {
        tvdb_id: Set(Some(9001)),
        metadata_provider: Set("tvdb".into()),
        title: Set("The Expanse".into()),
        sort_title: Set("expanse".into()),
        year: Set(2015),
        status: Set("ended".into()),
        series_type: Set("standard".into()),
        folder_name: Set("The Expanse".into()),
        root_folder_id: Set(live_folder.id),
        monitored: Set(true),
        added_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();

    let reply = app
        .send(
            req(Method::GET, "/sonarr/api/v3/rootfolder")
                .header("X-Api-Key", &key)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let folders: Vec<RootFolderResource> = serde_json::from_value(reply.body).unwrap();
    assert_eq!(folders.len(), 2);

    let live = folders.iter().find(|f| f.id == live_folder.id).unwrap();
    assert!(live.accessible);
    assert!(live.free_space.is_some());
    assert!(live.total_space.is_some());
    assert_eq!(live.unmapped_folders.len(), 1);
    assert_eq!(live.unmapped_folders[0].name, "Stray Show");

    let missing = folders.iter().find(|f| f.id == missing_folder.id).unwrap();
    assert!(!missing.accessible);
    assert_eq!(missing.free_space, None);
    assert_eq!(missing.total_space, None);
    assert!(missing.unmapped_folders.is_empty());
}

#[tokio::test]
async fn language_profiles_returns_empty_list() {
    let app = App::new().await;
    let key = app.create_key(&app.owner, &["profiles:read"]).await;

    let reply = app
        .send(
            req(Method::GET, "/sonarr/api/v3/languageprofile")
                .header("X-Api-Key", &key)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let profiles: Vec<LanguageProfileResource> = serde_json::from_value(reply.body).unwrap();
    assert!(profiles.is_empty());
}

#[tokio::test]
async fn tags_support_list_create_update_and_sonarr_errors() {
    let app = App::new().await;
    let key = app
        .create_key(&app.owner, &["library:read", "library:edit"])
        .await;

    // Initially empty.
    let initial = app
        .send(
            req(Method::GET, "/sonarr/api/v3/tag")
                .header("X-Api-Key", &key)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(initial.status, StatusCode::OK);
    assert_eq!(initial.body, json!([]));

    // Create a tag (uppercase normalized to lowercase).
    let created = app
        .send(
            req(Method::POST, "/sonarr/api/v3/tag")
                .header("X-Api-Key", &key)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "label": "1-Alice" }).to_string()))
                .unwrap(),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let tag: TagResource = serde_json::from_value(created.body).unwrap();
    assert!(tag.id > 0);
    assert_eq!(tag.label, "1-alice");

    // Duplicate label returns 400 validation array.
    let dup = app
        .send(
            req(Method::POST, "/sonarr/api/v3/tag")
                .header("X-Api-Key", &key)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "label": "1-alice" }).to_string()))
                .unwrap(),
        )
        .await;
    assert_eq!(dup.status, StatusCode::BAD_REQUEST, "{}", dup.body);
    assert_eq!(dup.body[0]["propertyName"], "label");

    // Empty or invalid label returns 400 validation array.
    for bad_label in ["", "   ", "has space!"] {
        let invalid = app
            .send(
                req(Method::POST, "/sonarr/api/v3/tag")
                    .header("X-Api-Key", &key)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(json!({ "label": bad_label }).to_string()))
                    .unwrap(),
            )
            .await;
        assert_eq!(invalid.status, StatusCode::BAD_REQUEST, "{bad_label}");
        assert_eq!(invalid.body[0]["propertyName"], "label");
    }

    // Rename tag via PUT /tag/{id}.
    let renamed = app
        .send(
            req(Method::PUT, &format!("/sonarr/api/v3/tag/{}", tag.id))
                .header("X-Api-Key", &key)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "id": tag.id, "label": "1-alice-updated" }).to_string(),
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(renamed.status, StatusCode::OK, "{}", renamed.body);
    let updated: TagResource = serde_json::from_value(renamed.body).unwrap();
    assert_eq!(updated.id, tag.id);
    assert_eq!(updated.label, "1-alice-updated");

    // Unknown tag id returns 404 Sonarr JSON.
    let missing = app
        .send(
            req(Method::PUT, "/sonarr/api/v3/tag/99999")
                .header("X-Api-Key", &key)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "label": "other" }).to_string()))
                .unwrap(),
        )
        .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    assert_eq!(missing.body, json!({ "message": "NotFound" }));

    // Malformed JSON or invalid path id returns 400 JSON.
    let bad_json = app
        .send(
            req(Method::POST, "/sonarr/api/v3/tag")
                .header("X-Api-Key", &key)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("{not-json"))
                .unwrap(),
        )
        .await;
    assert_eq!(bad_json.status, StatusCode::BAD_REQUEST);
    assert_eq!(bad_json.content_type, "application/json");

    let bad_id = app
        .send(
            req(Method::PUT, "/sonarr/api/v3/tag/not-a-number")
                .header("X-Api-Key", &key)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "label": "ok" }).to_string()))
                .unwrap(),
        )
        .await;
    assert_eq!(bad_id.status, StatusCode::BAD_REQUEST);
    assert_eq!(bad_id.content_type, "application/json");

    // List reflects the renamed tag.
    let listed = app
        .send(
            req(Method::GET, "/sonarr/api/v3/tag")
                .header("X-Api-Key", &key)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(listed.status, StatusCode::OK);
    let tags: Vec<TagResource> = serde_json::from_value(listed.body).unwrap();
    assert_eq!(tags, vec![updated]);
}

#[tokio::test]
async fn seerr_sonarr_connection_test_sequence_passes() {
    let app = App::new().await;
    let tv_dir = tempfile::tempdir().unwrap();
    create_show_root(&app.state.db, tv_dir.path().to_string_lossy().into_owned())
        .await
        .unwrap();
    db::tags::create(&app.state.db, "seerr".to_owned())
        .await
        .unwrap();

    // Key scoped to the permissions Seerr needs for its Sonarr connection test.
    let key = app
        .create_key(
            &app.owner,
            &["settings:read", "profiles:read", "library:read"],
        )
        .await;

    // 1. GET /system/status
    let status = app
        .send(
            req(Method::GET, "/sonarr/api/v3/system/status")
                .header("X-Api-Key", &key)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status.status, StatusCode::OK, "{}", status.body);
    let status_dto: SystemResource = serde_json::from_value(status.body).unwrap();
    assert_eq!(status_dto.app_name, "Sonarr");
    assert_eq!(status_dto.version, SONARR_VERSION);

    // 2. GET /qualityProfile (Seerr's exact casing)
    let profiles = app
        .send(
            req(Method::GET, "/sonarr/api/v3/qualityProfile")
                .header("X-Api-Key", &key)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(profiles.status, StatusCode::OK, "{}", profiles.body);
    let profile_dtos: Vec<QualityProfileResource> = serde_json::from_value(profiles.body).unwrap();
    assert!(!profile_dtos.is_empty());

    // 3. GET /rootfolder
    let folders = app
        .send(
            req(Method::GET, "/sonarr/api/v3/rootfolder")
                .header("X-Api-Key", &key)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(folders.status, StatusCode::OK, "{}", folders.body);
    let folder_dtos: Vec<RootFolderResource> = serde_json::from_value(folders.body).unwrap();
    assert_eq!(folder_dtos.len(), 1);
    assert!(folder_dtos[0].accessible);

    // 4. GET /languageprofile
    let lang_profiles = app
        .send(
            req(Method::GET, "/sonarr/api/v3/languageprofile")
                .header("X-Api-Key", &key)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(
        lang_profiles.status,
        StatusCode::OK,
        "{}",
        lang_profiles.body
    );
    let lang_dtos: Vec<LanguageProfileResource> =
        serde_json::from_value(lang_profiles.body).unwrap();
    assert!(lang_dtos.is_empty());

    // 5. GET /tag
    let tags = app
        .send(
            req(Method::GET, "/sonarr/api/v3/tag")
                .header("X-Api-Key", &key)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(tags.status, StatusCode::OK, "{}", tags.body);
    let tag_dtos: Vec<TagResource> = serde_json::from_value(tags.body).unwrap();
    assert_eq!(tag_dtos.len(), 1);
    assert_eq!(tag_dtos[0].label, "seerr");
}

/// The exact request sequence Seerr drives against one Sonarr server
/// entry (docs/14, "Sonarr endpoints (M8)"), in one test (#96):
/// connection test, tag per requester, library scan, lookup, add,
/// availability sync, re-monitor with its episode reads and monitor
/// write, removal. The remaining tracker call (`POST /command`) is the
/// documented 501 row and is pinned by
/// `unimplemented_docs14_sonarr_rows_return_501`; `GET /queue` is a
/// dashboard read since #114.
#[tokio::test]
async fn seerr_sonarr_request_sequence_lookup_add_sync_update_delete() {
    let server = MockServer::start().await;
    mount_tmdb_show(&server).await;
    let app = App::with_tmdb_url(server.uri()).await;
    app.configure_tmdb_key().await;
    let tv_dir = tempfile::tempdir().unwrap();
    let root_path = tv_dir.path().to_string_lossy().into_owned();
    create_show_root(&app.state.db, root_path.clone())
        .await
        .unwrap();
    let profile = db::profiles::list_for_kind(&app.state.db, "show")
        .await
        .unwrap()
        .first()
        .expect("seeded profile")
        .id;
    let key = app
        .create_key(
            &app.owner,
            &[
                "settings:read",
                "profiles:read",
                "library:read",
                "library:add",
                "library:edit",
                "library:delete",
            ],
        )
        .await;
    let get = |uri: &str| {
        req(Method::GET, uri)
            .header("X-Api-Key", &key)
            .body(Body::empty())
            .unwrap()
    };

    // 1. Seerr's connection test: status, quality profiles, root folders,
    //    the language-profile stub it tolerates, and the requester tag.
    let status = app.send(get("/sonarr/api/v3/system/status")).await;
    assert_eq!(status.status, StatusCode::OK, "{}", status.body);
    assert_eq!(status.body["appName"], "Sonarr");
    assert_eq!(status.body["version"], SONARR_VERSION);
    let profiles = app.send(get("/sonarr/api/v3/qualityProfile")).await;
    assert_eq!(profiles.status, StatusCode::OK, "{}", profiles.body);
    assert!(
        profiles
            .body
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == profile),
        "{}",
        profiles.body
    );
    let folders = app.send(get("/sonarr/api/v3/rootfolder")).await;
    assert_eq!(folders.status, StatusCode::OK, "{}", folders.body);
    assert!(
        folders
            .body
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["path"] == root_path),
        "{}",
        folders.body
    );
    let languages = app.send(get("/sonarr/api/v3/languageprofile")).await;
    assert_eq!(languages.status, StatusCode::OK, "{}", languages.body);
    assert_eq!(languages.body, json!([]));
    let tag = app
        .send(json_req(
            Method::POST,
            "/sonarr/api/v3/tag",
            &key,
            json!({ "label": "seerr" }),
        ))
        .await;
    assert_eq!(tag.status, StatusCode::CREATED, "{}", tag.body);

    // 2. Library scan before the request: the series is not there yet.
    let scan = app.send(get("/sonarr/api/v3/series")).await;
    assert_eq!(scan.status, StatusCode::OK, "{}", scan.body);
    assert_eq!(scan.body, json!([]));

    // 3. Lookup before every add: TVDB data without a library id.
    let lookup = app
        .send(get("/sonarr/api/v3/series/lookup?term=tvdb:2001"))
        .await;
    assert_eq!(lookup.status, StatusCode::OK, "{}", lookup.body);
    let looked_up = &lookup.body.as_array().unwrap()[0];
    assert_eq!(looked_up["id"], 0, "{looked_up}");
    assert_eq!(looked_up["tvdbId"], 2001);
    assert_eq!(looked_up["tmdbId"], 1001);

    // 4. Seerr posts the lookup resource back as the add body, with its
    //    server's profile and root folder filled in, the requested
    //    seasons monitored, and the requester tag attached.
    let mut add_body = looked_up.clone();
    add_body["qualityProfileId"] = json!(profile);
    add_body["rootFolderPath"] = json!(root_path);
    add_body["monitored"] = json!(true);
    add_body["monitorNewItems"] = json!("all");
    add_body["tags"] = json!([tag.body["id"]]);
    for season in add_body["seasons"].as_array_mut().unwrap() {
        season["monitored"] = json!(season["seasonNumber"] == 1);
    }
    add_body["addOptions"] = json!({ "searchForMissingEpisodes": false });
    let created = app
        .send(json_req(
            Method::POST,
            "/sonarr/api/v3/series",
            &key,
            add_body,
        ))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let show_id = created.body["id"].as_i64().unwrap();
    assert!(show_id > 0);
    assert_eq!(created.body["tvdbId"], 2001);

    // 5. Availability sync reads the series by its compat id, and the
    //    library scan by TVDB id finds the same series.
    let fetched = app
        .send(get(&format!("/sonarr/api/v3/series/{show_id}")))
        .await;
    assert_eq!(fetched.status, StatusCode::OK, "{}", fetched.body);
    assert_eq!(fetched.body["id"], show_id);
    assert_eq!(fetched.body["tmdbId"], 1001);
    assert!(fetched.body["monitored"].as_bool().unwrap());
    let scanned = app.send(get("/sonarr/api/v3/series?tvdbId=2001")).await;
    assert_eq!(scanned.status, StatusCode::OK, "{}", scanned.body);
    assert_eq!(scanned.body.as_array().unwrap().len(), 1);
    assert_eq!(scanned.body[0]["id"], show_id);

    // 6. Seerr re-monitors with `PUT /series` carrying the whole resource
    //    (only `monitored` and the season list changed), then reads the
    //    episodes and re-monitors one directly.
    let mut put_body = fetched.body.clone();
    put_body["monitored"] = json!(false);
    put_body["seasons"] = json!([
        { "seasonNumber": 1, "monitored": false },
        { "seasonNumber": 2, "monitored": true },
    ]);
    let updated = app
        .send(json_req(
            Method::PUT,
            "/sonarr/api/v3/series",
            &key,
            put_body,
        ))
        .await;
    assert_eq!(updated.status, StatusCode::OK, "{}", updated.body);
    assert_eq!(updated.body["monitored"], false);
    let episodes = app
        .send(get(&format!("/sonarr/api/v3/episode?seriesId={show_id}")))
        .await;
    assert_eq!(episodes.status, StatusCode::OK, "{}", episodes.body);
    let episode_rows = episodes.body.as_array().unwrap();
    assert!(!episode_rows.is_empty(), "{}", episodes.body);
    assert!(episode_rows.iter().all(|e| e["seriesId"] == show_id));
    let season_one: Vec<i64> = episode_rows
        .iter()
        .filter(|e| e["seasonNumber"] == 1)
        .map(|e| e["id"].as_i64().unwrap())
        .collect();
    assert!(!season_one.is_empty(), "{}", episodes.body);
    assert!(
        episode_rows
            .iter()
            .filter(|e| e["seasonNumber"] == 1)
            .all(|e| e["monitored"] == false),
        "{}",
        episodes.body
    );
    let monitored = app
        .send(json_req(
            Method::PUT,
            "/sonarr/api/v3/episode/monitor",
            &key,
            json!({ "episodeIds": season_one, "monitored": true }),
        ))
        .await;
    assert_eq!(monitored.status, StatusCode::OK, "{}", monitored.body);

    // 7. Seerr removes the series; a later sync read is a 404.
    let removed = app
        .send(
            req(
                Method::DELETE,
                &format!(
                    "/sonarr/api/v3/series/{show_id}?deleteFiles=false&addImportExclusion=false"
                ),
            )
            .header("X-Api-Key", &key)
            .body(Body::empty())
            .unwrap(),
        )
        .await;
    assert_eq!(removed.status, StatusCode::NO_CONTENT, "{}", removed.body);
    let gone = app
        .send(get(&format!("/sonarr/api/v3/series/{show_id}")))
        .await;
    assert_eq!(gone.status, StatusCode::NOT_FOUND, "{}", gone.body);
    assert_eq!(gone.body["message"], "NotFound");
}

async fn mount_tv_indexer_and_client(
    app: &App,
    torznab: &MockServer,
    qbittorrent: &MockServer,
    release_title: &str,
    grabs: u64,
) {
    db::indexers::create(
        &app.state.db,
        db::indexers::Values {
            name: "Alpha".into(),
            kind: "torznab".into(),
            url: format!("{}/api", torznab.uri()),
            api_key: db::secret::encrypt(&app.state.secrets, &db::secret::Secret::new("key")),
            categories: json!([]),
            tv_categories: json!([]),
            priority: 25,
            proxy_id: None,
            minimum_delay_seconds: 0,
            query_limit: 0,
            query_limit_period: "day".into(),
            grab_limit: 0,
            grab_limit_period: "day".into(),
            request_timeout_seconds: db::indexers::DEFAULT_REQUEST_TIMEOUT_SECONDS,
            minimum_seeders: None,
            seed_ratio: None,
            seed_time_minutes: None,
            season_pack_seed_time_minutes: None,
            seed_rule: "both".into(),
            prefer_magnet: true,
            definition_id: None,
            settings: serde_json::json!({}),
            enabled: true,
            enable_rss: true,
            enable_automatic_search: true,
            enable_interactive_search: true,
            enable_cross_seed: false,
            tags: Vec::new(),
        },
    )
    .await
    .unwrap();
    db::download_clients::create(
        &app.state.db,
        db::download_clients::Values {
            name: "Local".into(),
            kind: "qbittorrent".into(),
            url: qbittorrent.uri(),
            username: Some("admin".into()),
            password: Some(db::secret::encrypt(
                &app.state.secrets,
                &db::secret::Secret::new("good"),
            )),
            api_key: None,
            category: CATEGORY.into(),
            remote_path: None,
            local_path: None,
            enabled: true,
            remove_completed: false,
            priority: 25,
            tags: Vec::new(),
        },
    )
    .await
    .unwrap();

    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "caps"))
        .respond_with(ResponseTemplate::new(200).set_body_string(JACKETT_CAPS))
        .mount(torznab)
        .await;
    let feed = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
<channel>
<item>
<title>{release_title}</title>
<guid>guid-grab</guid>
<description>test release</description>
<size>5000000000</size>
<torznab:attr name="seeders" value="10"/>
<torznab:attr name="peers" value="12"/>
<torznab:attr name="infohash" value="{GRAB_HASH}"/>
<torznab:attr name="magneturl" value="magnet:?xt=urn:btih:{GRAB_HASH}&amp;dn=x"/>
</item>
</channel>
</rss>"#
    );
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "tvsearch"))
        .respond_with(ResponseTemplate::new(200).set_body_string(feed))
        .expect(grabs)
        .mount(torznab)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("set-cookie", "SID=abc; path=/")
                .set_body_string("Ok."),
        )
        .mount(qbittorrent)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/categories"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            CATEGORY: { "name": CATEGORY, "savePath": "/downloads" },
        })))
        .mount(qbittorrent)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .and(body_string_contains(CATEGORY))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .expect(grabs)
        .mount(qbittorrent)
        .await;
}

async fn tvsearch_reached(server: &MockServer) -> bool {
    server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .any(|request| {
            request
                .url
                .query()
                .is_some_and(|query| query.contains("t=tvsearch"))
        })
}

async fn wait_for_download(app: &App) -> downloads::Model {
    for _ in 0..200 {
        let rows = downloads::Entity::find().all(&app.state.db).await.unwrap();
        if let Some(row) = rows.into_iter().next() {
            return row;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("no download was grabbed");
}

#[tokio::test]
async fn series_add_with_search_for_missing_episodes_searches_and_grabs() {
    let server = MockServer::start().await;
    mount_tmdb_show(&server).await;
    let app = App::with_tmdb_url(server.uri()).await;
    app.configure_tmdb_key().await;
    let tv_dir = tempfile::tempdir().unwrap();
    let root_path = tv_dir.path().to_string_lossy().into_owned();
    create_show_root(&app.state.db, root_path.clone())
        .await
        .unwrap();
    let profile = db::profiles::list_for_kind(&app.state.db, "show")
        .await
        .unwrap()
        .first()
        .expect("seeded profile")
        .id;
    let torznab = MockServer::start().await;
    let qbittorrent = MockServer::start().await;
    mount_tv_indexer_and_client(
        &app,
        &torznab,
        &qbittorrent,
        "Test.Show.S01.1080p.WEBDL.x264-GRP",
        1,
    )
    .await;
    let key = app
        .create_key(&app.owner, &["library:read", "library:add", "search:run"])
        .await;

    let created = app
        .send(json_req(
            Method::POST,
            "/sonarr/api/v3/series",
            &key,
            json!({
                "tvdbId": 2001,
                "title": "Test Show",
                "qualityProfileId": profile,
                "seasons": [{ "seasonNumber": 1, "monitored": true }],
                "monitored": true,
                "monitorNewItems": "all",
                "rootFolderPath": root_path,
                "seriesType": "standard",
                "addOptions": { "searchForMissingEpisodes": true },
            }),
        ))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let show_id = created.body["id"].as_i64().unwrap() as i32;

    let download = wait_for_download(&app).await;
    assert_eq!(download.show_id, Some(show_id));
    let linked = db::shows::episodes_of_download(&app.state.db, download.id)
        .await
        .unwrap();
    assert!(!linked.is_empty(), "search-on-add did not link an episode");
}

#[tokio::test]
async fn missing_episode_search_command_searches_the_series() {
    let server = MockServer::start().await;
    mount_tmdb_show(&server).await;
    let app = App::with_tmdb_url(server.uri()).await;
    app.configure_tmdb_key().await;
    let tv_dir = tempfile::tempdir().unwrap();
    let root_path = tv_dir.path().to_string_lossy().into_owned();
    create_show_root(&app.state.db, root_path.clone())
        .await
        .unwrap();
    let profile = db::profiles::list_for_kind(&app.state.db, "show")
        .await
        .unwrap()
        .first()
        .expect("seeded profile")
        .id;
    let torznab = MockServer::start().await;
    let qbittorrent = MockServer::start().await;
    mount_tv_indexer_and_client(
        &app,
        &torznab,
        &qbittorrent,
        "Test.Show.S01.1080p.WEBDL.x264-GRP",
        1,
    )
    .await;
    let key = app
        .create_key(
            &app.owner,
            &["library:read", "library:add", "search:run", "queue:read"],
        )
        .await;

    let created = app
        .send(json_req(
            Method::POST,
            "/sonarr/api/v3/series",
            &key,
            json!({
                "tvdbId": 2001,
                "title": "Test Show",
                "qualityProfileId": profile,
                "seasons": [{ "seasonNumber": 1, "monitored": true }],
                "monitored": true,
                "monitorNewItems": "all",
                "rootFolderPath": root_path,
                "seriesType": "standard",
                "addOptions": { "searchForMissingEpisodes": false },
            }),
        ))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let show_id = created.body["id"].as_i64().unwrap();

    let command = app
        .send(json_req(
            Method::POST,
            "/sonarr/api/v3/command",
            &key,
            json!({ "name": "MissingEpisodeSearch", "seriesId": show_id }),
        ))
        .await;
    assert_eq!(command.status, StatusCode::CREATED, "{}", command.body);

    let download = wait_for_download(&app).await;
    assert_eq!(download.show_id, Some(show_id as i32));
    let linked = db::shows::episodes_of_download(&app.state.db, download.id)
        .await
        .unwrap();
    assert!(
        !linked.is_empty(),
        "MissingEpisodeSearch did not link an episode"
    );
}

#[tokio::test]
async fn compat_search_on_add_is_skipped_while_automation_is_paused() {
    let server = MockServer::start().await;
    mount_tmdb_show(&server).await;
    let app = App::with_tmdb_url(server.uri()).await;
    app.configure_tmdb_key().await;
    let tv_dir = tempfile::tempdir().unwrap();
    let root_path = tv_dir.path().to_string_lossy().into_owned();
    create_show_root(&app.state.db, root_path.clone())
        .await
        .unwrap();
    let profile = db::profiles::list_for_kind(&app.state.db, "show")
        .await
        .unwrap()
        .first()
        .expect("seeded profile")
        .id;
    let torznab = MockServer::start().await;
    let qbittorrent = MockServer::start().await;
    mount_tv_indexer_and_client(
        &app,
        &torznab,
        &qbittorrent,
        "Test.Show.S01.1080p.WEBDL.x264-GRP",
        0,
    )
    .await;
    db::settings::set_bool(&app.state.db, "automation.paused", true)
        .await
        .unwrap();
    let key = app
        .create_key(&app.owner, &["library:read", "library:add", "search:run"])
        .await;

    let created = app
        .send(json_req(
            Method::POST,
            "/sonarr/api/v3/series",
            &key,
            json!({
                "tvdbId": 2001,
                "title": "Test Show",
                "qualityProfileId": profile,
                "seasons": [{ "seasonNumber": 1, "monitored": true }],
                "monitored": true,
                "monitorNewItems": "all",
                "rootFolderPath": root_path,
                "seriesType": "standard",
                "addOptions": { "searchForMissingEpisodes": true },
            }),
        ))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);

    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(
        !tvsearch_reached(&torznab).await,
        "sonarr compat search on add ran while automation is paused"
    );
    let rows = downloads::Entity::find().all(&app.state.db).await.unwrap();
    assert!(rows.is_empty());
    assert_eq!(
        db::settings::get_bool(&app.state.db, "automation.paused")
            .await
            .unwrap(),
        Some(true)
    );
}

#[tokio::test]
async fn compat_missing_episode_search_is_skipped_while_automation_is_paused() {
    let server = MockServer::start().await;
    mount_tmdb_show(&server).await;
    let app = App::with_tmdb_url(server.uri()).await;
    app.configure_tmdb_key().await;
    let tv_dir = tempfile::tempdir().unwrap();
    let root_path = tv_dir.path().to_string_lossy().into_owned();
    create_show_root(&app.state.db, root_path.clone())
        .await
        .unwrap();
    let profile = db::profiles::list_for_kind(&app.state.db, "show")
        .await
        .unwrap()
        .first()
        .expect("seeded profile")
        .id;
    let torznab = MockServer::start().await;
    let qbittorrent = MockServer::start().await;
    mount_tv_indexer_and_client(
        &app,
        &torznab,
        &qbittorrent,
        "Test.Show.S01.1080p.WEBDL.x264-GRP",
        0,
    )
    .await;
    let key = app
        .create_key(&app.owner, &["library:read", "library:add", "search:run"])
        .await;

    let created = app
        .send(json_req(
            Method::POST,
            "/sonarr/api/v3/series",
            &key,
            json!({
                "tvdbId": 2001,
                "title": "Test Show",
                "qualityProfileId": profile,
                "seasons": [{ "seasonNumber": 1, "monitored": true }],
                "monitored": true,
                "monitorNewItems": "all",
                "rootFolderPath": root_path,
                "seriesType": "standard",
                "addOptions": { "searchForMissingEpisodes": false },
            }),
        ))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let show_id = created.body["id"].as_i64().unwrap();
    db::settings::set_bool(&app.state.db, "automation.paused", true)
        .await
        .unwrap();

    let command = app
        .send(json_req(
            Method::POST,
            "/sonarr/api/v3/command",
            &key,
            json!({ "name": "MissingEpisodeSearch", "seriesId": show_id }),
        ))
        .await;
    assert_eq!(command.status, StatusCode::CREATED, "{}", command.body);
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(
        !tvsearch_reached(&torznab).await,
        "sonarr compat MissingEpisodeSearch ran while automation is paused"
    );
    let rows = downloads::Entity::find().all(&app.state.db).await.unwrap();
    assert!(rows.is_empty());
    assert_eq!(
        db::settings::get_bool(&app.state.db, "automation.paused")
            .await
            .unwrap(),
        Some(true)
    );
}

#[tokio::test]
async fn missing_episode_search_without_series_id_respects_the_run_limit() {
    let app = App::new().await;
    let tv_dir = tempfile::tempdir().unwrap();
    let root_path = tv_dir.path().to_string_lossy().into_owned();
    let folder = create_show_root(&app.state.db, root_path).await.unwrap();
    let profile = db::profiles::list_for_kind(&app.state.db, "show")
        .await
        .unwrap()
        .first()
        .expect("seeded show profile")
        .id;
    for (tvdb_id, title) in [(2001, "Test Show"), (2002, "Other Show")] {
        db::shows::create(
            &app.state.db,
            db::shows::NewShow {
                metadata: db::shows::Metadata {
                    tmdb_id: 0,
                    tvdb_id: Some(tvdb_id),
                    imdb_id: None,
                    title: title.into(),
                    original_title: None,
                    original_language: None,
                    sort_title: title.to_ascii_lowercase(),
                    year: 2020,
                    overview: None,
                    runtime: Some(45),
                    status: "continuing".into(),
                    network: None,
                    poster_path: None,
                    proposed_series_type: "standard".into(),
                    alternative_titles: Vec::new(),
                    seasons: vec![db::shows::SeasonMetadata {
                        season_number: 1,
                        episodes: vec![db::shows::EpisodeMetadata {
                            tmdb_id: 0,
                            tvdb_id: Some(tvdb_id * 10),
                            episode_number: 1,
                            absolute_number: Some(1),
                            title: "Episode 1".into(),
                            overview: None,
                            air_date: Some("2015-12-15".into()),
                            air_date_utc: Some("2015-12-15T03:00:00Z".into()),
                            runtime: Some(45),
                        }],
                    }],
                },
                metadata_provider: "tvdb".into(),
                root_folder_id: folder.id,
                folder_name: title.into(),
                season_folder: true,
                series_type: "standard".into(),
                monitored: true,
                monitor_new_items: "all".into(),
                monitor_option: "all".into(),
                quality_profile_ids: vec![profile],
                tag_ids: vec![],
            },
        )
        .await
        .unwrap();
    }
    let torznab = MockServer::start().await;
    db::indexers::create(
        &app.state.db,
        db::indexers::Values {
            name: "Alpha".into(),
            kind: "torznab".into(),
            url: format!("{}/api", torznab.uri()),
            api_key: db::secret::encrypt(&app.state.secrets, &db::secret::Secret::new("key")),
            categories: json!([]),
            tv_categories: json!([]),
            priority: 25,
            proxy_id: None,
            minimum_delay_seconds: 0,
            query_limit: 0,
            query_limit_period: "day".into(),
            grab_limit: 0,
            grab_limit_period: "day".into(),
            request_timeout_seconds: db::indexers::DEFAULT_REQUEST_TIMEOUT_SECONDS,
            minimum_seeders: None,
            seed_ratio: None,
            seed_time_minutes: None,
            season_pack_seed_time_minutes: None,
            seed_rule: "both".into(),
            prefer_magnet: true,
            definition_id: None,
            settings: serde_json::json!({}),
            enabled: true,
            enable_rss: true,
            enable_automatic_search: true,
            enable_interactive_search: true,
            enable_cross_seed: false,
            tags: Vec::new(),
        },
    )
    .await
    .unwrap();
    let feed = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
<channel><item>
<title>Test.Show.S01.1080p.WEBDL.x264-GRP</title>
<guid>guid-grab</guid>
<description>test release</description>
<size>5000000000</size>
<torznab:attr name="seeders" value="10"/>
<torznab:attr name="peers" value="12"/>
</item></channel></rss>"#;
    for (endpoint, body) in [
        ("caps", JACKETT_CAPS.to_owned()),
        ("tvsearch", feed.to_owned()),
    ] {
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("t", endpoint))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .expect(1)
            .mount(&torznab)
            .await;
    }
    db::settings::set_i64(
        &app.state.db,
        api::missing_search::MISSING_SEARCH_LIMIT_KEY,
        1,
    )
    .await
    .unwrap();
    db::settings::set_i64(&app.state.db, api::missing_search::INDEXER_DELAY_KEY, 0)
        .await
        .unwrap();
    let key = app
        .create_key(&app.owner, &["search:run", "queue:read"])
        .await;

    let command = app
        .send(json_req(
            Method::POST,
            "/sonarr/api/v3/command",
            &key,
            json!({ "name": "MissingEpisodeSearch" }),
        ))
        .await;
    assert_eq!(command.status, StatusCode::CREATED, "{}", command.body);

    let searches = || async {
        torznab
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|request| {
                request
                    .url
                    .query()
                    .unwrap_or_default()
                    .contains("t=tvsearch")
            })
            .count()
    };
    for _ in 0..100 {
        if searches().await >= 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(
        searches().await,
        1,
        "the run limit must cap MissingEpisodeSearch across shows"
    );
}

async fn add_qb_client(app: &App, server: &MockServer) -> i32 {
    db::download_clients::create(
        &app.state.db,
        db::download_clients::Values {
            name: "Local".into(),
            kind: "qbittorrent".into(),
            url: server.uri(),
            username: Some("admin".into()),
            password: Some(db::secret::encrypt(
                &app.state.secrets,
                &db::secret::Secret::new("good"),
            )),
            api_key: None,
            category: CATEGORY.into(),
            remote_path: None,
            local_path: None,
            enabled: true,
            remove_completed: false,
            priority: 25,
            tags: Vec::new(),
        },
    )
    .await
    .unwrap()
    .model
    .id
}

async fn seed_show_download(
    app: &App,
    download_client_id: Option<i32>,
    client_download_id: &str,
    state: &str,
) -> i32 {
    let folder = create_show_root(&app.state.db, "/tv".into()).await.unwrap();
    let show = add_show(app, folder.id, 9700, "Queue Show").await;
    add_season(app, show, 1).await;
    let episode = add_episode(app, show, 1, 1, "2025-01-01T00:00:00Z").await;
    db::downloads::create_for_show(
        &app.state.db,
        db::downloads::NewShowDownload {
            show_profile_id: None,
            show_id: show,
            episode_ids: vec![episode],
            indexer_id: None,
            download_client_id,
            client_download_id: client_download_id.into(),
            release_title: "Queue.Show.S01E01-GRP".into(),
            quality_id: 3,
            custom_format_score: 0,
            size: 10_000_000_000,
            state: state.into(),
        },
    )
    .await
    .unwrap()
    .id
}

async fn torrent_list_requests(server: &MockServer) -> usize {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|request| request.url.path() == "/api/v2/torrents/info")
        .count()
}

async fn mount_qb_login_and_categories(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("set-cookie", "SID=abc; path=/")
                .set_body_string("Ok."),
        )
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/categories"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            CATEGORY: { "name": CATEGORY, "savePath": "/downloads" },
        })))
        .mount(server)
        .await;
}

async fn mount_qb_torrents(server: &MockServer, body: Value) {
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .and(query_param("category", CATEGORY))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(server)
        .await;
}

fn torrent_json(progress: f64, state: &str, eta: i64) -> Value {
    json!([{
        "hash": GRAB_HASH,
        "name": "Queue.Show.S01E01-GRP",
        "category": CATEGORY,
        "state": state,
        "progress": progress,
        "size": 10_000_000_000_i64,
        "amount_left": 5_000_000_000_i64,
        "dlspeed": 1_000_000,
        "eta": eta,
    }])
}

async fn create_show_root(
    db: &db::DatabaseConnection,
    path: String,
) -> Result<db::entities::root_folders::Model, db::root_folders::RootFolderError> {
    db::root_folders::create_for_kind(db, path, db::profiles::SHOW).await
}

async fn create_show_root_in_library(
    db: &db::DatabaseConnection,
    path: String,
    library_id: i32,
) -> Result<db::entities::root_folders::Model, db::root_folders::RootFolderError> {
    db::root_folders::create_with_kind(db, path, library_id, db::profiles::SHOW).await
}

async fn add_show(app: &App, root_folder_id: i32, tvdb_id: i32, title: &str) -> i32 {
    shows::ActiveModel {
        tvdb_id: Set(Some(tvdb_id)),
        metadata_provider: Set("tvdb".into()),
        title: Set(title.into()),
        sort_title: Set(title.into()),
        year: Set(2020),
        status: Set("continuing".into()),
        series_type: Set("standard".into()),
        folder_name: Set(title.into()),
        monitored: Set(true),
        root_folder_id: Set(root_folder_id),
        added_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap()
    .id
}

async fn add_season(app: &App, show_id: i32, number: i32) {
    seasons::ActiveModel {
        show_id: Set(show_id),
        season_number: Set(number),
        monitored: Set(true),
    }
    .insert(&app.state.db)
    .await
    .unwrap();
}

async fn add_episode(app: &App, show_id: i32, season: i32, number: i32, air_utc: &str) -> i32 {
    episodes::ActiveModel {
        show_id: Set(show_id),
        season_number: Set(season),
        episode_number: Set(number),
        title: Set(format!("Episode {number}")),
        air_date_utc: Set(Some(air_utc.into())),
        monitored: Set(true),
        added_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap()
    .id
}

async fn add_episode_file(app: &App, show_id: i32, size: i64, group: &str, episode_id: i32) -> i32 {
    let file = episode_files::ActiveModel {
        show_id: Set(show_id),
        relative_path: Set("Season 01/Episode 01.mkv".into()),
        size: Set(size),
        quality_id: Set(1),
        release_group: Set(Some(group.into())),
        added_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    episode_file_episodes::ActiveModel {
        episode_file_id: Set(file.id),
        episode_id: Set(episode_id),
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    file.id
}

#[tokio::test]
async fn series_list_maps_shows_with_season_statistics() {
    let app = App::new().await;
    let key = app.create_key(&app.owner, &["library:read"]).await;

    let tv_dir = tempfile::tempdir().unwrap();
    let root = create_show_root(&app.state.db, tv_dir.path().to_string_lossy().into_owned())
        .await
        .unwrap();

    let show_id = add_show(&app, root.id, 81189, "Breaking Bad").await;
    show_aliases::ActiveModel {
        show_id: Set(show_id),
        title: Set("Breaking Bad Alias".into()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    add_season(&app, show_id, 0).await;
    add_season(&app, show_id, 1).await;
    let first = add_episode(&app, show_id, 1, 1, "2008-01-20T02:00:00Z").await;
    add_episode(&app, show_id, 1, 2, "2099-01-01T00:00:00Z").await;
    add_episode_file(&app, show_id, 1_000, "GROUP", first).await;

    let reply = app
        .send(
            req(Method::GET, "/sonarr/api/v3/series")
                .header("X-Api-Key", &key)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let series: Vec<SeriesResource> = serde_json::from_value(reply.body).unwrap();
    assert_eq!(series.len(), 1);
    let show = &series[0];
    assert_eq!(show.id, show_id);
    assert_eq!(show.tvdb_id, 81189);
    assert_eq!(show.title, "Breaking Bad");
    assert_eq!(
        show.root_folder_path,
        tv_dir.path().to_string_lossy().as_ref()
    );
    assert_eq!(show.folder, "Breaking Bad");
    assert_eq!(show.quality_profile_id, 0);
    assert!(show.tags.is_empty());
    assert_eq!(show.alternate_titles.len(), 1);
    assert_eq!(show.alternate_titles[0].title, "Breaking Bad Alias");

    assert_eq!(show.seasons.len(), 2);
    assert_eq!(show.seasons[0].season_number, 0);
    let season = &show.seasons[1];
    assert_eq!(season.season_number, 1);
    assert_eq!(season.statistics.episode_file_count, 1);
    assert_eq!(season.statistics.episode_count, 2);
    assert_eq!(season.statistics.total_episode_count, 2);
    assert_eq!(season.statistics.size_on_disk, 1_000);
    assert_eq!(season.statistics.release_groups, ["GROUP"]);
    assert_eq!(season.statistics.percent_of_episodes, 50.0);
    assert_eq!(
        season
            .statistics
            .previous_airing
            .as_ref()
            .map(|t| t.0.as_str()),
        Some("2008-01-20T02:00:00Z")
    );
    assert_eq!(
        season.statistics.next_airing.as_ref().map(|t| t.0.as_str()),
        Some("2099-01-01T00:00:00Z")
    );

    assert_eq!(show.statistics.season_count, 1);
    assert_eq!(show.statistics.episode_file_count, 1);
    assert_eq!(show.statistics.total_episode_count, 2);
    assert_eq!(show.statistics.size_on_disk, 1_000);
    assert_eq!(show.statistics.percent_of_episodes, 50.0);
}

#[tokio::test]
async fn series_filter_by_tvdb_id_and_lookup_returns_library_series() {
    let app = App::new().await;
    let key = app.create_key(&app.owner, &["library:read"]).await;

    let tv_dir = tempfile::tempdir().unwrap();
    let root = create_show_root(&app.state.db, tv_dir.path().to_string_lossy().into_owned())
        .await
        .unwrap();
    let wanted = add_show(&app, root.id, 81189, "Breaking Bad").await;
    add_show(&app, root.id, 121361, "Game of Thrones").await;

    let reply = app
        .send(
            req(Method::GET, "/sonarr/api/v3/series?tvdbId=81189")
                .header("X-Api-Key", &key)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let series: Vec<SeriesResource> = serde_json::from_value(reply.body).unwrap();
    assert_eq!(series.len(), 1);
    assert_eq!(series[0].id, wanted);

    let miss = app
        .send(
            req(Method::GET, "/sonarr/api/v3/series?tvdbId=1")
                .header("X-Api-Key", &key)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(miss.status, StatusCode::OK, "{}", miss.body);
    assert_eq!(miss.body, json!([]));

    // The library hit is returned without any metadata provider configured.
    let lookup = app
        .send(
            req(Method::GET, "/sonarr/api/v3/series/lookup?term=tvdb:81189")
                .header("X-Api-Key", &key)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(lookup.status, StatusCode::OK, "{}", lookup.body);
    let found: Vec<SeriesResource> = serde_json::from_value(lookup.body).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].id, wanted);
    assert_eq!(found[0].tvdb_id, 81189);
}

#[tokio::test]
async fn series_get_returns_one_show_and_404s_for_unknown_ids() {
    let app = App::new().await;
    let key = app.create_key(&app.owner, &["library:read"]).await;

    let tv_dir = tempfile::tempdir().unwrap();
    let root = create_show_root(&app.state.db, tv_dir.path().to_string_lossy().into_owned())
        .await
        .unwrap();
    let show_id = add_show(&app, root.id, 81189, "Breaking Bad").await;

    let reply = app
        .send(
            req(Method::GET, &format!("/sonarr/api/v3/series/{show_id}"))
                .header("X-Api-Key", &key)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let show: SeriesResource = serde_json::from_value(reply.body).unwrap();
    assert_eq!(show.id, show_id);
    assert_eq!(show.tvdb_id, 81189);

    let missing = app
        .send(
            req(Method::GET, "/sonarr/api/v3/series/999999")
                .header("X-Api-Key", &key)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND, "{}", missing.body);

    let invalid = app
        .send(
            req(Method::GET, "/sonarr/api/v3/series/abc")
                .header("X-Api-Key", &key)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(invalid.status, StatusCode::BAD_REQUEST, "{}", invalid.body);
}

#[tokio::test]
async fn series_list_is_empty_without_shows() {
    let app = App::new().await;
    let key = app.create_key(&app.owner, &["library:read"]).await;

    let reply = app
        .send(
            req(Method::GET, "/sonarr/api/v3/series")
                .header("X-Api-Key", &key)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.body, json!([]));
}

#[tokio::test]
async fn episode_list_maps_episodes_with_sonarr_defaults() {
    let app = App::new().await;
    let key = app.create_key(&app.owner, &["library:read"]).await;

    let tv_dir = tempfile::tempdir().unwrap();
    let root = create_show_root(&app.state.db, tv_dir.path().to_string_lossy().into_owned())
        .await
        .unwrap();
    let show_id = add_show(&app, root.id, 81189, "Breaking Bad").await;
    add_season(&app, show_id, 1).await;
    let first = add_episode(&app, show_id, 1, 1, "2008-01-20T02:00:00Z").await;
    add_episode(&app, show_id, 1, 2, "2099-01-01T00:00:00Z").await;
    add_episode_file(&app, show_id, 1_000, "GROUP", first).await;

    let reply = app
        .send(
            req(
                Method::GET,
                &format!("/sonarr/api/v3/episode?seriesId={show_id}"),
            )
            .header("X-Api-Key", &key)
            .body(Body::empty())
            .unwrap(),
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let episodes: Vec<EpisodeResource> = serde_json::from_value(reply.body).unwrap();
    assert_eq!(episodes.len(), 2);
    let watched = &episodes[0];
    assert_eq!(watched.series_id, show_id);
    assert_eq!(watched.season_number, 1);
    assert_eq!(watched.episode_number, 1);
    assert_eq!(watched.title, "Episode 1");
    assert!(watched.monitored);
    assert!(watched.has_file);
    assert!(watched.episode_file_id > 0);
    assert!(watched.episode_file.is_none());
    assert!(watched.series.is_none());
    assert!(!episodes[1].has_file);

    let expanded = app
        .send(
            req(
                Method::GET,
                &format!(
                    "/sonarr/api/v3/episode?seriesId={show_id}&includeEpisodeFile=true&includeSeries=true"
                ),
            )
            .header("X-Api-Key", &key)
            .body(Body::empty())
            .unwrap(),
        )
        .await;
    assert_eq!(expanded.status, StatusCode::OK, "{}", expanded.body);
    let episodes: Vec<EpisodeResource> = serde_json::from_value(expanded.body).unwrap();
    let file = episodes[0].episode_file.as_ref().expect("episode file");
    assert_eq!(file.series_id, show_id);
    assert_eq!(file.season_number, 1);
    assert_eq!(file.relative_path, "Season 01/Episode 01.mkv");
    assert_eq!(file.release_type, ReleaseType::SingleEpisode);
    assert_eq!(file.release_group, "GROUP");
    assert!(
        file.path
            .replace('\\', "/")
            .ends_with("Breaking Bad/Season 01/Episode 01.mkv")
    );
    let series = episodes[0].series.as_ref().expect("series");
    assert_eq!(series.id, show_id);
    assert_eq!(series.title, "Breaking Bad");
}

#[tokio::test]
async fn episode_list_filters_by_season_and_validates_series_id() {
    let app = App::new().await;
    let key = app.create_key(&app.owner, &["library:read"]).await;

    let tv_dir = tempfile::tempdir().unwrap();
    let root = create_show_root(&app.state.db, tv_dir.path().to_string_lossy().into_owned())
        .await
        .unwrap();
    let show_id = add_show(&app, root.id, 81189, "Breaking Bad").await;
    for season in 0..=2 {
        add_season(&app, show_id, season).await;
    }
    let special = add_episode(&app, show_id, 0, 1, "2008-01-20T02:00:00Z").await;
    let first = add_episode(&app, show_id, 1, 1, "2008-01-27T02:00:00Z").await;
    let second = add_episode(&app, show_id, 2, 1, "2009-03-08T02:00:00Z").await;
    let file_id = add_episode_file(&app, show_id, 1_000, "GROUP", first).await;

    let reply = app
        .send(
            req(
                Method::GET,
                &format!("/sonarr/api/v3/episode?seriesId={show_id}&seasonNumber=1"),
            )
            .header("X-Api-Key", &key)
            .body(Body::empty())
            .unwrap(),
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let episodes: Vec<EpisodeResource> = serde_json::from_value(reply.body).unwrap();
    assert_eq!(episodes.len(), 1);
    assert_eq!(episodes[0].season_number, 1);

    let by_ids = app
        .send(
            req(
                Method::GET,
                &format!("/sonarr/api/v3/episode?seriesId={show_id}&episodeIds={special},{second}"),
            )
            .header("X-Api-Key", &key)
            .body(Body::empty())
            .unwrap(),
        )
        .await;
    assert_eq!(by_ids.status, StatusCode::OK, "{}", by_ids.body);
    let episodes: Vec<EpisodeResource> = serde_json::from_value(by_ids.body).unwrap();
    assert_eq!(
        episodes
            .iter()
            .map(|episode| episode.id)
            .collect::<Vec<_>>(),
        [special, second]
    );

    let by_file = app
        .send(
            req(
                Method::GET,
                &format!("/sonarr/api/v3/episode?seriesId={show_id}&episodeFileId={file_id}"),
            )
            .header("X-Api-Key", &key)
            .body(Body::empty())
            .unwrap(),
        )
        .await;
    assert_eq!(by_file.status, StatusCode::OK, "{}", by_file.body);
    let episodes: Vec<EpisodeResource> = serde_json::from_value(by_file.body).unwrap();
    assert_eq!(episodes.len(), 1);
    assert_eq!(episodes[0].id, first);

    let no_file = app
        .send(
            req(
                Method::GET,
                &format!("/sonarr/api/v3/episode?seriesId={show_id}&episodeFileId=999999"),
            )
            .header("X-Api-Key", &key)
            .body(Body::empty())
            .unwrap(),
        )
        .await;
    assert_eq!(no_file.status, StatusCode::OK, "{}", no_file.body);
    assert_eq!(no_file.body, json!([]));

    for (param, name) in [
        ("episodeIds=abc", "episodeIds"),
        ("episodeFileId=abc", "episodeFileId"),
    ] {
        let bad = app
            .send(
                req(
                    Method::GET,
                    &format!("/sonarr/api/v3/episode?seriesId={show_id}&{param}"),
                )
                .header("X-Api-Key", &key)
                .body(Body::empty())
                .unwrap(),
            )
            .await;
        assert_eq!(bad.status, StatusCode::BAD_REQUEST, "{param}");
        assert_eq!(bad.body[0]["propertyName"], name, "{param}");
    }

    for uri in [
        "/sonarr/api/v3/episode",
        "/sonarr/api/v3/episode?seriesId=",
        "/sonarr/api/v3/episode?seriesId=0",
        "/sonarr/api/v3/episode?seriesId=abc",
    ] {
        let reply = app
            .send(
                req(Method::GET, uri)
                    .header("X-Api-Key", &key)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{uri}");
    }

    let bad_season = app
        .send(
            req(
                Method::GET,
                &format!("/sonarr/api/v3/episode?seriesId={show_id}&seasonNumber=abc"),
            )
            .header("X-Api-Key", &key)
            .body(Body::empty())
            .unwrap(),
        )
        .await;
    assert_eq!(bad_season.status, StatusCode::BAD_REQUEST);

    let unknown = app
        .send(
            req(Method::GET, "/sonarr/api/v3/episode?seriesId=999999")
                .header("X-Api-Key", &key)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn episode_get_returns_one_episode_with_its_file() {
    let app = App::new().await;
    let key = app.create_key(&app.owner, &["library:read"]).await;

    let tv_dir = tempfile::tempdir().unwrap();
    let root = create_show_root(&app.state.db, tv_dir.path().to_string_lossy().into_owned())
        .await
        .unwrap();
    let show_id = add_show(&app, root.id, 81189, "Breaking Bad").await;
    add_season(&app, show_id, 1).await;
    let episode_id = add_episode(&app, show_id, 1, 1, "2008-01-20T02:00:00Z").await;
    let file_id = add_episode_file(&app, show_id, 1_000, "GROUP", episode_id).await;

    let reply = app
        .send(
            req(Method::GET, &format!("/sonarr/api/v3/episode/{episode_id}"))
                .header("X-Api-Key", &key)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let episode: EpisodeResource = serde_json::from_value(reply.body).unwrap();
    assert_eq!(episode.id, episode_id);
    assert_eq!(episode.series_id, show_id);
    assert_eq!(episode.episode_file_id, file_id);
    assert!(episode.has_file);
    let file = episode.episode_file.expect("episode file embedded");
    assert_eq!(file.id, file_id);
    assert_eq!(file.release_type, ReleaseType::SingleEpisode);
    assert!(episode.series.is_none());

    for (path, expected) in [
        ("/sonarr/api/v3/episode/999999", StatusCode::NOT_FOUND),
        ("/sonarr/api/v3/episode/0", StatusCode::NOT_FOUND),
    ] {
        let reply = app
            .send(
                req(Method::GET, path)
                    .header("X-Api-Key", &key)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(reply.status, expected, "{path}");
    }

    let invalid = app
        .send(
            req(Method::GET, "/sonarr/api/v3/episode/abc")
                .header("X-Api-Key", &key)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(invalid.status, StatusCode::BAD_REQUEST, "{}", invalid.body);
    assert_eq!(invalid.body[0]["propertyName"], "id");
}

#[tokio::test]
async fn episode_files_report_custom_formats_cutoff_and_release_type() {
    let app = App::new().await;
    let key = app.create_key(&app.owner, &["library:read"]).await;

    let tv_dir = tempfile::tempdir().unwrap();
    let root = create_show_root(&app.state.db, tv_dir.path().to_string_lossy().into_owned())
        .await
        .unwrap();
    let show_id = add_show(&app, root.id, 81189, "Breaking Bad").await;
    let format = db::custom_formats::create(
        &app.state.db,
        db::custom_formats::Values {
            name: "x265".to_owned(),
            media_kind: "show".to_owned(),
            include_when_renaming: false,
            specifications: json!([{
                "name": "x265",
                "implementation": "ReleaseTitleSpecification",
                "negate": false,
                "required": true,
                "fields": [{ "name": "value", "value": "x265" }]
            }]),
            trash_id: None,
            trash_synced: false,
        },
    )
    .await
    .unwrap();
    let profile = db::profiles::create(
        &app.state.db,
        db::profiles::Values {
            name: "TV Custom".to_owned(),
            media_kind: "show".to_owned(),
            upgrade_allowed: true,
            cutoff_quality_id: CoreQuality::WebDl1080p.id(),
            items: json!([
                { "type": "quality", "qualityId": CoreQuality::Sdtv.id(), "allowed": true },
                { "type": "quality", "qualityId": CoreQuality::WebDl1080p.id(), "allowed": true },
                { "type": "quality", "qualityId": CoreQuality::Bluray1080p.id(), "allowed": true }
            ]),
            language: "any".to_owned(),
            min_format_score: 0,
            cutoff_format_score: 10,
            min_upgrade_format_score: 1,
            protocol_preference: None,
            quality_sizes: None,
            format_scores: vec![db::profiles::FormatScore {
                custom_format_id: format.id,
                score: 50,
            }],
        },
    )
    .await
    .unwrap();
    show_profiles::ActiveModel {
        show_id: Set(show_id),
        quality_profile_id: Set(profile.id),
        is_primary: Set(true),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    add_season(&app, show_id, 1).await;
    let matched = add_episode(&app, show_id, 1, 1, "2008-01-20T02:00:00Z").await;
    let unmatched = add_episode(&app, show_id, 1, 2, "2008-01-27T02:00:00Z").await;
    let multi = add_episode(&app, show_id, 1, 3, "2008-02-03T02:00:00Z").await;
    let matched_file = episode_files::ActiveModel {
        show_id: Set(show_id),
        relative_path: Set("Season 01/Episode 01.mkv".into()),
        size: Set(2_000),
        quality_id: Set(CoreQuality::WebDl1080p.id()),
        scene_name: Set(Some("Show.S01E01E03.1080p.WEB-DL.x265-GROUP".into())),
        release_group: Set(Some("GROUP".into())),
        added_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    for episode in [matched, multi] {
        episode_file_episodes::ActiveModel {
            episode_file_id: Set(matched_file.id),
            episode_id: Set(episode),
        }
        .insert(&app.state.db)
        .await
        .unwrap();
    }
    let unmatched_file = episode_files::ActiveModel {
        show_id: Set(show_id),
        relative_path: Set("Season 01/Episode 02.mkv".into()),
        size: Set(2_000),
        quality_id: Set(CoreQuality::WebDl1080p.id()),
        scene_name: Set(Some("Show.S01E02.1080p.WEB-DL-GROUP".into())),
        release_group: Set(Some("GROUP".into())),
        added_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    episode_file_episodes::ActiveModel {
        episode_file_id: Set(unmatched_file.id),
        episode_id: Set(unmatched),
    }
    .insert(&app.state.db)
    .await
    .unwrap();

    let reply = app
        .send(
            req(
                Method::GET,
                &format!("/sonarr/api/v3/episode?seriesId={show_id}&includeEpisodeFile=true"),
            )
            .header("X-Api-Key", &key)
            .body(Body::empty())
            .unwrap(),
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let episodes: Vec<EpisodeResource> = serde_json::from_value(reply.body).unwrap();
    let first = episodes
        .iter()
        .find(|episode| episode.id == matched)
        .unwrap();
    let first_file = first.episode_file.as_ref().expect("matched file");
    assert_eq!(first_file.release_type, ReleaseType::MultiEpisode);
    assert_eq!(first_file.custom_format_score, 50);
    assert_eq!(first_file.custom_formats.len(), 1);
    assert_eq!(first_file.custom_formats[0].name, "x265");
    assert!(!first_file.quality_cutoff_not_met);

    let second = episodes
        .iter()
        .find(|episode| episode.id == unmatched)
        .unwrap();
    let second_file = second.episode_file.as_ref().expect("unmatched file");
    assert_eq!(second_file.release_type, ReleaseType::SingleEpisode);
    assert_eq!(second_file.custom_format_score, 0);
    assert!(second_file.custom_formats.is_empty());
    assert!(second_file.quality_cutoff_not_met);

    // The single-episode endpoint carries the same file data.
    let single = app
        .send(
            req(Method::GET, &format!("/sonarr/api/v3/episode/{matched}"))
                .header("X-Api-Key", &key)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(single.status, StatusCode::OK, "{}", single.body);
    let episode: EpisodeResource = serde_json::from_value(single.body).unwrap();
    let file = episode.episode_file.expect("file embedded");
    assert_eq!(file.release_type, ReleaseType::MultiEpisode);
    assert_eq!(file.custom_format_score, 50);
}

#[tokio::test]
async fn episode_file_details_use_the_shows_original_language() {
    let app = App::new().await;
    let key = app.create_key(&app.owner, &["library:read"]).await;

    let tv_dir = tempfile::tempdir().unwrap();
    let root = create_show_root(&app.state.db, tv_dir.path().to_string_lossy().into_owned())
        .await
        .unwrap();
    let show_id = add_show(&app, root.id, 81189, "Breaking Bad").await;
    let stored = db::shows::find(&app.state.db, show_id)
        .await
        .unwrap()
        .unwrap();
    let mut show: shows::ActiveModel = stored.into();
    show.original_language = Set(Some("ja".into()));
    show.update(&app.state.db).await.unwrap();
    let format = db::custom_formats::create(
        &app.state.db,
        db::custom_formats::Values {
            name: "Original Language".to_owned(),
            media_kind: "show".to_owned(),
            include_when_renaming: false,
            specifications: json!([{
                "name": "Japanese",
                "implementation": "LanguageSpecification",
                "negate": false,
                "required": true,
                "fields": [{ "name": "value", "value": 8 }]
            }]),
            trash_id: None,
            trash_synced: false,
        },
    )
    .await
    .unwrap();
    let profile = db::profiles::create(
        &app.state.db,
        db::profiles::Values {
            name: "Original Language TV".to_owned(),
            media_kind: "show".to_owned(),
            upgrade_allowed: true,
            cutoff_quality_id: CoreQuality::WebDl1080p.id(),
            items: json!([
                { "type": "quality", "qualityId": CoreQuality::WebDl1080p.id(), "allowed": true }
            ]),
            language: "any".to_owned(),
            min_format_score: 0,
            cutoff_format_score: 10,
            min_upgrade_format_score: 1,
            protocol_preference: None,
            quality_sizes: None,
            format_scores: vec![db::profiles::FormatScore {
                custom_format_id: format.id,
                score: 50,
            }],
        },
    )
    .await
    .unwrap();
    show_profiles::ActiveModel {
        show_id: Set(show_id),
        quality_profile_id: Set(profile.id),
        is_primary: Set(true),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    add_season(&app, show_id, 1).await;
    let episode_id = add_episode(&app, show_id, 1, 1, "2008-01-20T02:00:00Z").await;
    let file = episode_files::ActiveModel {
        show_id: Set(show_id),
        relative_path: Set("Season 01/Episode 01.mkv".into()),
        size: Set(2_000),
        quality_id: Set(CoreQuality::WebDl1080p.id()),
        scene_name: Set(Some("Breaking.Bad.S01E01.1080p.WEB-DL-GROUP".into())),
        release_group: Set(Some("GROUP".into())),
        added_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    episode_file_episodes::ActiveModel {
        episode_file_id: Set(file.id),
        episode_id: Set(episode_id),
    }
    .insert(&app.state.db)
    .await
    .unwrap();

    let reply = app
        .send(
            req(
                Method::GET,
                &format!("/sonarr/api/v3/episode?seriesId={show_id}&includeEpisodeFile=true"),
            )
            .header("X-Api-Key", &key)
            .body(Body::empty())
            .unwrap(),
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let episodes: Vec<EpisodeResource> = serde_json::from_value(reply.body).unwrap();
    let episode = episodes
        .iter()
        .find(|episode| episode.id == episode_id)
        .unwrap();
    let file = episode
        .episode_file
        .as_ref()
        .expect("episode file embedded");
    assert_eq!(file.custom_format_score, 50);
    assert_eq!(file.custom_formats.len(), 1);
    assert_eq!(file.custom_formats[0].name, "Original Language");
}

#[tokio::test]
async fn episode_files_score_stored_indexer_flags_and_ignore_unknown_flags() {
    let app = App::new().await;
    let key = app.create_key(&app.owner, &["library:read"]).await;

    let tv_dir = tempfile::tempdir().unwrap();
    let root =
        db::root_folders::create(&app.state.db, tv_dir.path().to_string_lossy().into_owned())
            .await
            .unwrap();
    let show_id = add_show(&app, root.id, 81189, "Breaking Bad").await;
    let format = db::custom_formats::create(
        &app.state.db,
        db::custom_formats::Values {
            name: "FreeLeech".to_owned(),
            media_kind: "show".to_owned(),
            include_when_renaming: false,
            specifications: json!([{
                "name": "FreeLeech",
                "implementation": "IndexerFlagSpecification",
                "negate": false,
                "required": true,
                "fields": [{ "name": "value", "value": 1 }]
            }]),
            trash_id: None,
            trash_synced: false,
        },
    )
    .await
    .unwrap();
    let profile = db::profiles::create(
        &app.state.db,
        db::profiles::Values {
            name: "Flagged TV".to_owned(),
            media_kind: "show".to_owned(),
            upgrade_allowed: true,
            cutoff_quality_id: CoreQuality::WebDl1080p.id(),
            items: json!([
                { "type": "quality", "qualityId": CoreQuality::WebDl1080p.id(), "allowed": true }
            ]),
            language: "any".to_owned(),
            min_format_score: 0,
            cutoff_format_score: 200,
            min_upgrade_format_score: 1,
            protocol_preference: None,
            quality_sizes: None,
            format_scores: vec![db::profiles::FormatScore {
                custom_format_id: format.id,
                score: 100,
            }],
        },
    )
    .await
    .unwrap();
    show_profiles::ActiveModel {
        show_id: Set(show_id),
        quality_profile_id: Set(profile.id),
        is_primary: Set(true),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    add_season(&app, show_id, 1).await;
    let flags = [Some(json!([1])), None, Some(json!([]))];
    let mut episode_ids = Vec::new();
    for (index, flags) in flags.into_iter().enumerate() {
        let number = i32::try_from(index).unwrap() + 1;
        let episode_id = add_episode(&app, show_id, 1, number, "2008-01-20T02:00:00Z").await;
        episode_ids.push(episode_id);
        let file = episode_files::ActiveModel {
            show_id: Set(show_id),
            relative_path: Set(format!("Season 01/Episode {number:02}.mkv")),
            size: Set(2_000),
            quality_id: Set(CoreQuality::WebDl1080p.id()),
            scene_name: Set(Some(format!(
                "Breaking.Bad.S01E{number:02}.1080p.WEB-DL-GROUP"
            ))),
            release_group: Set(Some("GROUP".into())),
            indexer_flags: Set(flags),
            added_at: Set(db::now()),
            ..Default::default()
        }
        .insert(&app.state.db)
        .await
        .unwrap();
        episode_file_episodes::ActiveModel {
            episode_file_id: Set(file.id),
            episode_id: Set(episode_id),
        }
        .insert(&app.state.db)
        .await
        .unwrap();
    }

    let reply = app
        .send(
            req(
                Method::GET,
                &format!("/sonarr/api/v3/episode?seriesId={show_id}&includeEpisodeFile=true"),
            )
            .header("X-Api-Key", &key)
            .body(Body::empty())
            .unwrap(),
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let episodes: Vec<EpisodeResource> = serde_json::from_value(reply.body).unwrap();
    let file_for = |episode_id: i32| {
        episodes
            .iter()
            .find(|episode| episode.id == episode_id)
            .and_then(|episode| episode.episode_file.as_ref())
            .expect("episode file embedded")
    };
    let known = file_for(episode_ids[0]);
    assert_eq!(known.custom_format_score, 100);
    assert_eq!(known.custom_formats.len(), 1);
    assert_eq!(known.custom_formats[0].name, "FreeLeech");
    let unknown = file_for(episode_ids[1]);
    assert_eq!(unknown.custom_format_score, 0);
    assert!(unknown.custom_formats.is_empty());
    let empty = file_for(episode_ids[2]);
    assert_eq!(empty.custom_format_score, 0);
    assert!(empty.custom_formats.is_empty());
}

#[tokio::test]
async fn episode_monitor_updates_dedupes_and_rejects_unknown_ids() {
    let app = App::new().await;
    let key = app.create_key(&app.owner, &["library:edit"]).await;

    let tv_dir = tempfile::tempdir().unwrap();
    let root = create_show_root(&app.state.db, tv_dir.path().to_string_lossy().into_owned())
        .await
        .unwrap();
    let show_id = add_show(&app, root.id, 81189, "Breaking Bad").await;
    add_season(&app, show_id, 1).await;
    let first = add_episode(&app, show_id, 1, 1, "2008-01-20T02:00:00Z").await;
    let second = add_episode(&app, show_id, 1, 2, "2008-01-27T02:00:00Z").await;

    let reply = app
        .send(
            req(Method::PUT, "/sonarr/api/v3/episode/monitor")
                .header("X-Api-Key", &key)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "episodeIds": [first, first, second], "monitored": false }).to_string(),
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let episodes = db::shows::episodes_of(&app.state.db, show_id)
        .await
        .unwrap();
    assert_eq!(episodes.len(), 2);
    assert!(episodes.iter().all(|episode| !episode.monitored));

    let repeated = app
        .send(
            req(Method::PUT, "/sonarr/api/v3/episode/monitor")
                .header("X-Api-Key", &key)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "episodeIds": [first, second], "monitored": false }).to_string(),
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(repeated.status, StatusCode::OK, "{}", repeated.body);

    let missing = app
        .send(
            req(Method::PUT, "/sonarr/api/v3/episode/monitor")
                .header("X-Api-Key", &key)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "episodeIds": [999999], "monitored": true }).to_string(),
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND, "{}", missing.body);

    for body in [
        json!({ "episodeIds": [], "monitored": false }),
        json!({ "episodeIds": [first] }),
        json!({ "episodeIds": [0], "monitored": true }),
    ] {
        let reply = app
            .send(
                req(Method::PUT, "/sonarr/api/v3/episode/monitor")
                    .header("X-Api-Key", &key)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{body}");
    }

    let malformed = app
        .send(
            req(Method::PUT, "/sonarr/api/v3/episode/monitor")
                .header("X-Api-Key", &key)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("{not-json"))
                .unwrap(),
        )
        .await;
    assert_eq!(malformed.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn episode_endpoints_honour_library_scope() {
    let app = App::new().await;

    let allowed_dir = tempfile::tempdir().unwrap();
    let allowed_root = create_show_root(
        &app.state.db,
        allowed_dir.path().to_string_lossy().into_owned(),
    )
    .await
    .unwrap();
    let allowed_show = add_show(&app, allowed_root.id, 81189, "Breaking Bad").await;
    add_season(&app, allowed_show, 1).await;
    let allowed_episode = add_episode(&app, allowed_show, 1, 1, "2008-01-20T02:00:00Z").await;

    let other_library = db::libraries::create(&app.state.db, "Other".to_owned())
        .await
        .unwrap()
        .library
        .id;
    let other_dir = tempfile::tempdir().unwrap();
    let other_root = create_show_root_in_library(
        &app.state.db,
        other_dir.path().to_string_lossy().into_owned(),
        other_library,
    )
    .await
    .unwrap();
    let other_show = add_show(&app, other_root.id, 121361, "Game of Thrones").await;
    add_season(&app, other_show, 1).await;
    let other_episode = add_episode(&app, other_show, 1, 1, "2011-04-17T01:00:00Z").await;

    let cookie = app
        .member_scoped(
            "scoped@example.com",
            &["library:read", "library:edit"],
            Some(&[allowed_root.library_id]),
        )
        .await;
    let key = app
        .create_key(&cookie, &["library:read", "library:edit"])
        .await;

    let visible = app
        .send(
            req(
                Method::GET,
                &format!("/sonarr/api/v3/episode?seriesId={allowed_show}"),
            )
            .header("X-Api-Key", &key)
            .body(Body::empty())
            .unwrap(),
        )
        .await;
    assert_eq!(visible.status, StatusCode::OK, "{}", visible.body);

    let visible_one = app
        .send(
            req(
                Method::GET,
                &format!("/sonarr/api/v3/episode/{allowed_episode}"),
            )
            .header("X-Api-Key", &key)
            .body(Body::empty())
            .unwrap(),
        )
        .await;
    assert_eq!(visible_one.status, StatusCode::OK, "{}", visible_one.body);

    let hidden_one = app
        .send(
            req(
                Method::GET,
                &format!("/sonarr/api/v3/episode/{other_episode}"),
            )
            .header("X-Api-Key", &key)
            .body(Body::empty())
            .unwrap(),
        )
        .await;
    assert_eq!(
        hidden_one.status,
        StatusCode::NOT_FOUND,
        "{}",
        hidden_one.body
    );

    let hidden = app
        .send(
            req(
                Method::GET,
                &format!("/sonarr/api/v3/episode?seriesId={other_show}"),
            )
            .header("X-Api-Key", &key)
            .body(Body::empty())
            .unwrap(),
        )
        .await;
    assert_eq!(hidden.status, StatusCode::NOT_FOUND, "{}", hidden.body);

    let hidden_monitor = app
        .send(
            req(Method::PUT, "/sonarr/api/v3/episode/monitor")
                .header("X-Api-Key", &key)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "episodeIds": [other_episode], "monitored": false }).to_string(),
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(
        hidden_monitor.status,
        StatusCode::NOT_FOUND,
        "{}",
        hidden_monitor.body
    );
    let untouched = db::shows::episodes_of(&app.state.db, other_show)
        .await
        .unwrap();
    assert!(untouched.iter().all(|episode| episode.monitored));

    let allowed_monitor = app
        .send(
            req(Method::PUT, "/sonarr/api/v3/episode/monitor")
                .header("X-Api-Key", &key)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "episodeIds": [allowed_episode], "monitored": false }).to_string(),
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(
        allowed_monitor.status,
        StatusCode::OK,
        "{}",
        allowed_monitor.body
    );
}

fn json_req(method: Method, uri: &str, api_key: &str, body: Value) -> Request<Body> {
    req(method, uri)
        .header("X-Api-Key", api_key)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

/// The TMDB answers for the fixture show behind TVDB id 2001, reached the
/// way the ordered provider reaches them: find by TVDB id, then TV details
/// and its seasons.
async fn mount_tmdb_show(server: &MockServer) {
    for (route, body) in [
        ("/3/find/2001", TMDB_FIND_TV),
        ("/3/tv/1001", TMDB_TV_1001),
        ("/3/tv/1001/season/1", TMDB_TV_1001_SEASON_1),
        ("/3/tv/1001/season/2", TMDB_TV_1001_SEASON_2),
        ("/3/find/9999", TMDB_FIND_EMPTY),
        ("/3/find/tt1000001", TMDB_FIND_TV),
    ] {
        Mock::given(method("GET"))
            .and(path(route))
            .respond_with(json_body(body, 200))
            .mount(server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/3/search/tv"))
        .and(query_param("query", "test"))
        .respond_with(json_body(TMDB_TV_SEARCH, 200))
        .mount(server)
        .await;
}

#[tokio::test]
async fn series_lookup_by_tvdb_and_title_uses_provider_and_library() {
    let server = MockServer::start().await;
    mount_tmdb_show(&server).await;
    let app = App::with_tmdb_url(server.uri()).await;
    app.configure_tmdb_key().await;
    let key = app.create_key(&app.owner, &["library:read"]).await;

    // Not in the library: the provider answer has id 0 (Seerr: not added).
    let external = app
        .send(
            req(Method::GET, "/sonarr/api/v3/series/lookup?term=tvdb:2001")
                .header("X-Api-Key", &key)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(external.status, StatusCode::OK, "{}", external.body);
    let found: Vec<SeriesResource> = serde_json::from_value(external.body).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].id, 0);
    assert_eq!(found[0].tvdb_id, 2001);
    assert_eq!(found[0].tmdb_id, 1001);
    assert_eq!(found[0].title, "Test Show");
    assert_eq!(found[0].original_language.id, 8);
    assert_eq!(found[0].year, 2020);
    assert!(!found[0].monitored);
    assert_eq!(found[0].path, "");
    assert_eq!(found[0].seasons.len(), 2);
    assert_eq!(found[0].seasons[0].season_number, 1);
    assert_eq!(found[0].seasons[0].statistics.total_episode_count, 2);
    assert_eq!(found[0].seasons[0].statistics.episode_count, 2);

    // An unknown TVDB id is an empty list, not an error.
    let missing = app
        .send(
            req(Method::GET, "/sonarr/api/v3/series/lookup?term=tvdb:9999")
                .header("X-Api-Key", &key)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(missing.status, StatusCode::OK, "{}", missing.body);
    assert_eq!(missing.body, json!([]));

    // `tmdb:` resolves through provider details, like the native shows
    // lookup, and carries the external ids and seasons.
    let by_tmdb = app
        .send(
            req(Method::GET, "/sonarr/api/v3/series/lookup?term=tmdb:1001")
                .header("X-Api-Key", &key)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(by_tmdb.status, StatusCode::OK, "{}", by_tmdb.body);
    let found: Vec<SeriesResource> = serde_json::from_value(by_tmdb.body).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].id, 0);
    assert_eq!(found[0].tvdb_id, 2001);
    assert_eq!(found[0].tmdb_id, 1001);
    assert_eq!(found[0].imdb_id, "tt1000001");
    assert_eq!(found[0].seasons.len(), 2);

    // `imdb:` resolves through the provider find endpoint and records the
    // IMDb id the summary itself does not carry.
    let by_imdb = app
        .send(
            req(
                Method::GET,
                "/sonarr/api/v3/series/lookup?term=imdb:tt1000001",
            )
            .header("X-Api-Key", &key)
            .body(Body::empty())
            .unwrap(),
        )
        .await;
    assert_eq!(by_imdb.status, StatusCode::OK, "{}", by_imdb.body);
    let found: Vec<SeriesResource> = serde_json::from_value(by_imdb.body).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].id, 0);
    assert_eq!(found[0].tmdb_id, 1001);
    assert_eq!(found[0].imdb_id, "tt1000001");

    // Title search maps provider summaries; a library show with the same
    // TMDB id is returned as the library resource in its place.
    let tv_dir = tempfile::tempdir().unwrap();
    let root = create_show_root(&app.state.db, tv_dir.path().to_string_lossy().into_owned())
        .await
        .unwrap();
    let library_id = shows::ActiveModel {
        tvdb_id: Set(Some(2001)),
        tmdb_id: Set(Some(1001)),
        metadata_provider: Set("tmdb".into()),
        title: Set("Library Test Show".into()),
        sort_title: Set("Library Test Show".into()),
        year: Set(2020),
        status: Set("continuing".into()),
        series_type: Set("standard".into()),
        folder_name: Set("Library Test Show".into()),
        monitored: Set(true),
        root_folder_id: Set(root.id),
        added_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap()
    .id;
    let by_title = app
        .send(
            req(Method::GET, "/sonarr/api/v3/series/lookup?term=test")
                .header("X-Api-Key", &key)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(by_title.status, StatusCode::OK, "{}", by_title.body);
    let found: Vec<SeriesResource> = serde_json::from_value(by_title.body).unwrap();
    assert_eq!(found.len(), 2);
    assert_eq!(found[0].id, library_id);
    assert_eq!(found[0].title, "Library Test Show");
    assert_eq!(found[1].id, 0);
    assert_eq!(found[1].tmdb_id, 1002);

    // Malformed or missing terms are validation errors on `term`.
    for uri in [
        "/sonarr/api/v3/series/lookup",
        "/sonarr/api/v3/series/lookup?term=",
        "/sonarr/api/v3/series/lookup?term=tvdb:abc",
        "/sonarr/api/v3/series/lookup?term=tmdb:abc",
        "/sonarr/api/v3/series/lookup?term=imdb:abc",
    ] {
        let bad = app
            .send(
                req(Method::GET, uri)
                    .header("X-Api-Key", &key)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(bad.status, StatusCode::BAD_REQUEST, "{uri}");
        assert_eq!(bad.body[0]["propertyName"], "term", "{uri}");
    }

    // Once the show is in the library, `tmdb:` returns the library resource
    // without asking the provider.
    let library_tmdb = app
        .send(
            req(Method::GET, "/sonarr/api/v3/series/lookup?term=tmdb:1001")
                .header("X-Api-Key", &key)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(library_tmdb.status, StatusCode::OK, "{}", library_tmdb.body);
    let found: Vec<SeriesResource> = serde_json::from_value(library_tmdb.body).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].id, library_id);
    assert_eq!(found[0].title, "Library Test Show");
}

#[tokio::test]
async fn post_series_adds_show_from_tvdb_and_rejects_duplicate_and_bad_input() {
    let server = MockServer::start().await;
    mount_tmdb_show(&server).await;
    let app = App::with_tmdb_url(server.uri()).await;
    app.configure_tmdb_key().await;
    let tv_dir = tempfile::tempdir().unwrap();
    let root_path = tv_dir.path().to_string_lossy().into_owned();
    let root = create_show_root(&app.state.db, root_path.clone())
        .await
        .unwrap();
    let profile = db::profiles::list_for_kind(&app.state.db, "show")
        .await
        .unwrap()
        .first()
        .expect("seeded profile")
        .id;
    // No `search:run`: the add still succeeds, the search is skipped.
    let key = app
        .create_key(&app.owner, &["library:add", "library:read"])
        .await;

    let seerr_body = |seasons: Value, search: bool| {
        json!({
            "tvdbId": 2001,
            "title": "Test Show",
            "qualityProfileId": profile,
            "languageProfileId": 1,
            "seasons": seasons,
            "tags": [],
            "seasonFolder": false,
            "monitored": true,
            "monitorNewItems": "all",
            "rootFolderPath": root_path,
            "seriesType": "anime",
            "addOptions": { "ignoreEpisodesWithFiles": true, "searchForMissingEpisodes": search },
        })
    };

    // A season the provider does not list is rejected before anything is stored.
    let bad_season = app
        .send(json_req(
            Method::POST,
            "/sonarr/api/v3/series",
            &key,
            seerr_body(json!([{ "seasonNumber": 99, "monitored": true }]), false),
        ))
        .await;
    assert_eq!(
        bad_season.status,
        StatusCode::BAD_REQUEST,
        "{}",
        bad_season.body
    );
    assert_eq!(bad_season.body[0]["propertyName"], "seasons");
    assert!(db::shows::list(&app.state.db).await.unwrap().is_empty());

    let created = app
        .send(json_req(
            Method::POST,
            "/sonarr/api/v3/series",
            &key,
            seerr_body(
                json!([
                    { "seasonNumber": 1, "monitored": true },
                    { "seasonNumber": 2, "monitored": false },
                ]),
                true,
            ),
        ))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let show: SeriesResource = serde_json::from_value(created.body).unwrap();
    assert!(show.id > 0);
    assert_eq!(show.tvdb_id, 2001);
    assert_eq!(show.tmdb_id, 1001);
    assert_eq!(show.title, "Test Show");
    assert_eq!(show.original_language.id, 8);
    assert!(show.monitored);
    assert_eq!(show.root_folder_path, root_path);
    assert_eq!(show.folder, "Test Show");
    // The request profile id names a show quality profile, so it is the
    // show's primary profile.
    assert_eq!(show.quality_profile_id, profile);
    assert!(show.tags.is_empty());
    assert_eq!(show.language_profile_id, 0);
    let events = db::events::list(&app.state.db).await.unwrap();
    let added = events
        .iter()
        .find(|event| event.kind == "show.added")
        .expect("show.added event from compat create");
    assert_eq!(added.payload["showId"], json!(show.id));
    assert_eq!(added.payload["tmdbId"], json!(1001));
    assert_eq!(added.payload["tvdbId"], json!(2001));
    assert_eq!(added.payload["title"], "Test Show");
    assert_eq!(added.payload["rootFolderId"], json!(root.id));
    assert_eq!(added.payload["libraryId"], json!(root.library_id));
    assert_eq!(added.dedupe_key, Some(format!("show:{}", show.id)));
    // The series type and season folder from the request are stored.
    assert_eq!(
        show.series_type,
        arr_compat::sonarr::dto::SeriesTypes::Anime
    );
    assert!(!show.season_folder);
    // The explicit season list decided the starting monitored flags.
    assert_eq!(show.seasons.len(), 2);
    assert!(show.seasons[0].monitored);
    assert!(!show.seasons[1].monitored);
    let episodes = db::shows::episodes_of(&app.state.db, show.id)
        .await
        .unwrap();
    assert_eq!(episodes.len(), 3);
    assert!(
        episodes
            .iter()
            .filter(|episode| episode.season_number == 1)
            .all(|episode| episode.monitored)
    );
    assert!(
        episodes
            .iter()
            .filter(|episode| episode.season_number == 2)
            .all(|episode| !episode.monitored)
    );

    // A second add of the same TVDB id is a validation array, not a 409.
    let duplicate = app
        .send(json_req(
            Method::POST,
            "/sonarr/api/v3/series",
            &key,
            seerr_body(json!([{ "seasonNumber": 1, "monitored": true }]), false),
        ))
        .await;
    assert_eq!(
        duplicate.status,
        StatusCode::BAD_REQUEST,
        "{}",
        duplicate.body
    );
    let errors = duplicate.body.as_array().unwrap();
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0]["propertyName"], "tvdbId");
    assert_eq!(errors[0]["errorCode"], "SeriesExistsValidator");
    assert_eq!(errors[0]["attemptedValue"], 2001);

    // Unknown root folder, missing required fields and an unknown show.
    let mut bad_root = seerr_body(json!([]), false);
    bad_root["rootFolderPath"] = json!("/nope/missing");
    let bad = app
        .send(json_req(
            Method::POST,
            "/sonarr/api/v3/series",
            &key,
            bad_root,
        ))
        .await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST, "{}", bad.body);
    assert_eq!(bad.body[0]["propertyName"], "rootFolderPath");
    assert_eq!(bad.body[0]["errorCode"], "RootFolderValidator");

    // A movie root folder is refused on the Sonarr add route.
    let movie_dir = tempfile::tempdir().unwrap();
    let movie_path = movie_dir.path().to_string_lossy().into_owned();
    db::root_folders::create(&app.state.db, movie_path.clone())
        .await
        .unwrap();
    let mut wrong_kind = seerr_body(json!([]), false);
    wrong_kind["rootFolderPath"] = json!(movie_path);
    let wrong = app
        .send(json_req(
            Method::POST,
            "/sonarr/api/v3/series",
            &key,
            wrong_kind,
        ))
        .await;
    assert_eq!(wrong.status, StatusCode::BAD_REQUEST, "{}", wrong.body);
    assert_eq!(wrong.body[0]["propertyName"], "rootFolderPath");
    assert_eq!(wrong.body[0]["errorCode"], "RootFolderValidator");
    assert!(
        wrong.body[0]["errorMessage"]
            .as_str()
            .unwrap()
            .contains("show root folder"),
        "{}",
        wrong.body
    );
    assert_eq!(db::shows::list(&app.state.db).await.unwrap().len(), 1);

    for (body, field) in [
        (json!({}), "tvdbId"),
        (json!({ "tvdbId": 2001 }), "qualityProfileId"),
        (
            json!({ "tvdbId": 2001, "qualityProfileId": profile }),
            "rootFolderPath",
        ),
    ] {
        let reply = app
            .send(json_req(Method::POST, "/sonarr/api/v3/series", &key, body))
            .await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.body);
        assert_eq!(reply.body[0]["propertyName"], field);
    }

    let mut unknown = seerr_body(json!([]), false);
    unknown["tvdbId"] = json!(9999);
    let reply = app
        .send(json_req(
            Method::POST,
            "/sonarr/api/v3/series",
            &key,
            unknown,
        ))
        .await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.body);
    assert_eq!(reply.body[0]["propertyName"], "tvdbId");
}

#[tokio::test]
async fn post_series_refuses_a_folder_name_used_in_the_root_folder() {
    let (lib, _server) = series_write_lib(&["library:add", "library:read"]).await;
    let root = db::root_folders::list(&lib.app.state.db)
        .await
        .unwrap()
        .remove(0)
        .id;
    add_show(&lib.app, root, 81189, "test show").await;

    let reply = lib
        .app
        .send(json_req(
            Method::POST,
            "/sonarr/api/v3/series",
            &lib.key,
            seerr_series_add_body(&lib),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.body);
    let errors = reply.body.as_array().unwrap();
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0]["propertyName"], "folderName");
    assert_eq!(
        errors[0]["errorMessage"],
        "Another show or movie in this root folder has the same folder name or a nested folder"
    );
    assert_eq!(db::shows::list(&lib.app.state.db).await.unwrap().len(), 1);
}

/// A seeded library for the compat series add tests: TMDB mock, root
/// folder on a temp dir, one show profile, and a key with the given
/// permissions.
struct SeriesWriteLib {
    app: App,
    key: String,
    root_path: String,
    profile: i32,
    _dir: TempDir,
}

async fn series_write_lib(permissions: &[&str]) -> (SeriesWriteLib, MockServer) {
    let server = MockServer::start().await;
    mount_tmdb_show(&server).await;
    let app = App::with_tmdb_url(server.uri()).await;
    app.configure_tmdb_key().await;
    let tv_dir = tempfile::tempdir().unwrap();
    let root_path = tv_dir.path().to_string_lossy().into_owned();
    create_show_root(&app.state.db, root_path.clone())
        .await
        .unwrap();
    let profile = db::profiles::list_for_kind(&app.state.db, "show")
        .await
        .unwrap()
        .first()
        .expect("seeded profile")
        .id;
    let key = app.create_key(&app.owner, permissions).await;
    (
        SeriesWriteLib {
            app,
            key,
            root_path,
            profile,
            _dir: tv_dir,
        },
        server,
    )
}

fn seerr_series_add_body(lib: &SeriesWriteLib) -> Value {
    json!({
        "tvdbId": 2001,
        "title": "Test Show",
        "qualityProfileId": lib.profile,
        "languageProfileId": 1,
        "seasons": [{ "seasonNumber": 1, "monitored": true }],
        "tags": [],
        "seasonFolder": true,
        "monitored": true,
        "monitorNewItems": "all",
        "rootFolderPath": lib.root_path,
        "seriesType": "standard",
        "addOptions": { "ignoreEpisodesWithFiles": true, "searchForMissingEpisodes": false },
    })
}

#[tokio::test]
async fn series_profile_and_tags_round_trip_through_get_series() {
    let (lib, _server) = series_write_lib(&["library:add", "library:read"]).await;
    let tag = db::tags::create(&lib.app.state.db, "anime".to_owned())
        .await
        .unwrap();
    let mut body = seerr_series_add_body(&lib);
    body["tags"] = json!([tag.id]);

    let created = lib
        .app
        .send(json_req(
            Method::POST,
            "/sonarr/api/v3/series",
            &lib.key,
            body,
        ))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let id = created.body["id"].as_i64().unwrap();

    let fetched = lib
        .app
        .send(
            req(Method::GET, &format!("/sonarr/api/v3/series/{id}"))
                .header("X-Api-Key", &lib.key)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(fetched.status, StatusCode::OK, "{}", fetched.body);
    let show: SeriesResource = serde_json::from_value(fetched.body).unwrap();
    assert_eq!(show.quality_profile_id, lib.profile);
    assert_eq!(show.tags, vec![tag.id]);
    assert_eq!(show.language_profile_id, 0);
}

#[tokio::test]
async fn sonarr_lists_and_accepts_only_show_profiles() {
    let (lib, _server) = series_write_lib(&[
        "library:add",
        "library:edit",
        "library:read",
        "profiles:read",
    ])
    .await;
    let movie_profile = db::profiles::list_for_kind(&lib.app.state.db, db::profiles::MOVIE)
        .await
        .unwrap()
        .first()
        .expect("seeded movie profile")
        .id;

    // The Sonarr list holds only show profiles.
    let listed = lib
        .app
        .send(
            req(Method::GET, "/sonarr/api/v3/qualityprofile")
                .header("X-Api-Key", &lib.key)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    let profiles = listed.body.as_array().unwrap();
    assert!(
        profiles.iter().any(|profile| profile["id"] == lib.profile),
        "{}",
        listed.body
    );
    assert!(
        profiles
            .iter()
            .all(|profile| profile["id"] != movie_profile),
        "{}",
        listed.body
    );

    // A movie or unknown profile on add is a Sonarr validation error and
    // stores nothing.
    for profile_id in [movie_profile, 999_999] {
        let mut add = seerr_series_add_body(&lib);
        add["qualityProfileId"] = json!(profile_id);
        let rejected = lib
            .app
            .send(json_req(
                Method::POST,
                "/sonarr/api/v3/series",
                &lib.key,
                add,
            ))
            .await;
        assert_eq!(
            rejected.status,
            StatusCode::BAD_REQUEST,
            "{profile_id}: {}",
            rejected.body
        );
        let errors = rejected.body.as_array().expect("validation array");
        assert_eq!(errors.len(), 1, "{}", rejected.body);
        assert_eq!(errors[0]["propertyName"], "qualityProfileId");
        assert_eq!(
            errors[0]["errorMessage"],
            "must be the id of an existing show quality profile"
        );
    }
    assert!(
        db::shows::list(&lib.app.state.db).await.unwrap().is_empty(),
        "a rejected add must store nothing"
    );

    // A show profile on add becomes the show's primary profile.
    let created = lib
        .app
        .send(json_req(
            Method::POST,
            "/sonarr/api/v3/series",
            &lib.key,
            seerr_series_add_body(&lib),
        ))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    assert_eq!(created.body["qualityProfileId"], lib.profile);
    let id = created.body["id"].as_i64().unwrap();
    let links = db::shows::profiles_of(&lib.app.state.db, i32::try_from(id).unwrap())
        .await
        .unwrap();
    assert_eq!(links.len(), 1, "{links:?}");
    assert_eq!(links[0].quality_profile_id, lib.profile);

    // A single update keeps ignoring qualityProfileId, as documented.
    let updated = lib
        .app
        .send(json_req(
            Method::PUT,
            "/sonarr/api/v3/series",
            &lib.key,
            json!({ "id": id, "qualityProfileId": movie_profile, "monitored": false }),
        ))
        .await;
    assert_eq!(updated.status, StatusCode::OK, "{}", updated.body);
    assert_eq!(updated.body["qualityProfileId"], lib.profile);
    let links = db::shows::profiles_of(&lib.app.state.db, i32::try_from(id).unwrap())
        .await
        .unwrap();
    assert_eq!(links.len(), 1, "{links:?}");
    assert_eq!(links[0].quality_profile_id, lib.profile);

    // The bulk editor refuses a movie profile with a Sonarr validation error
    // and changes nothing.
    let bulk = lib
        .app
        .send(json_req(
            Method::PUT,
            "/sonarr/api/v3/series/editor",
            &lib.key,
            json!({ "seriesIds": [id], "qualityProfileId": movie_profile }),
        ))
        .await;
    assert_eq!(bulk.status, StatusCode::BAD_REQUEST, "{}", bulk.body);
    assert_eq!(bulk.body[0]["propertyName"], "qualityProfileId");
    let links = db::shows::profiles_of(&lib.app.state.db, i32::try_from(id).unwrap())
        .await
        .unwrap();
    assert_eq!(links.len(), 1, "{links:?}");
    assert_eq!(links[0].quality_profile_id, lib.profile);
}

async fn media_request_count(app: &App) -> u64 {
    media_requests::Entity::find()
        .count(&app.state.db)
        .await
        .unwrap()
}

// Pin for issue #398 (ADR 0013), the Sonarr half. Seerr approves in Seerr
// and then posts the series. The compat add must stay a direct add under
// `library:add` and must never create a native request row, or Seerr gets a
// request where it expects a series resource.
#[tokio::test]
async fn post_series_with_library_add_adds_the_show_and_creates_no_native_request() {
    let (lib, _server) = series_write_lib(&["library:add"]).await;
    assert_eq!(media_request_count(&lib.app).await, 0);

    let created = lib
        .app
        .send(json_req(
            Method::POST,
            "/sonarr/api/v3/series",
            &lib.key,
            seerr_series_add_body(&lib),
        ))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    assert_eq!(created.body["tvdbId"], 2001);
    assert!(created.body["id"].as_i64().is_some_and(|id| id > 0));

    let stored = db::shows::find_by_tvdb_id(&lib.app.state.db, 2001)
        .await
        .unwrap();
    assert!(stored.is_some(), "the compat add must store the show");
    assert_eq!(
        media_request_count(&lib.app).await,
        0,
        "a compat add must not create a native request"
    );
}

// The other half of the pin. A key that may create native requests but may
// not add to the library gets 403 from the compat add. The compat API never
// turns such a call into a native request either.
#[tokio::test]
async fn post_series_with_requests_create_only_is_forbidden_and_creates_nothing() {
    let (lib, _server) = series_write_lib(&["requests:create"]).await;

    let forbidden = lib
        .app
        .send(json_req(
            Method::POST,
            "/sonarr/api/v3/series",
            &lib.key,
            seerr_series_add_body(&lib),
        ))
        .await;
    assert_eq!(
        forbidden.status,
        StatusCode::FORBIDDEN,
        "{}",
        forbidden.body
    );
    assert_eq!(forbidden.body["requiredPermission"], "library:add");

    let stored = db::shows::find_by_tvdb_id(&lib.app.state.db, 2001)
        .await
        .unwrap();
    assert!(
        stored.is_none(),
        "a forbidden compat add must not store a show"
    );
    assert_eq!(
        media_request_count(&lib.app).await,
        0,
        "a forbidden compat add must not create a native request"
    );
}

#[tokio::test]
async fn put_series_applies_monitored_seasons_series_type_and_season_folder() {
    let app = App::new().await;
    let key = app
        .create_key(&app.owner, &["library:edit", "library:read"])
        .await;
    let tv_dir = tempfile::tempdir().unwrap();
    let root = create_show_root(&app.state.db, tv_dir.path().to_string_lossy().into_owned())
        .await
        .unwrap();
    let show_id = add_show(&app, root.id, 81189, "Breaking Bad").await;
    add_season(&app, show_id, 1).await;
    add_season(&app, show_id, 2).await;
    add_episode(&app, show_id, 1, 1, "2008-01-20T02:00:00Z").await;
    add_episode(&app, show_id, 2, 1, "2009-03-08T02:00:00Z").await;

    // Seerr-shaped whole-resource body: monitored, the season list, the
    // series type and the season folder change; the profile and tags
    // ride along and stay ignored on a single update.
    let updated = app
        .send(json_req(
            Method::PUT,
            "/sonarr/api/v3/series",
            &key,
            json!({
                "id": show_id,
                "tvdbId": 81189,
                "qualityProfileId": 999,
                "seriesType": "anime",
                "seasonFolder": false,
                "monitored": false,
                "monitorNewItems": "none",
                "tags": [999],
                "seasons": [
                    { "seasonNumber": 1, "monitored": false, "statistics": { "episodeCount": 1 } },
                    { "seasonNumber": 2, "monitored": true },
                ],
            }),
        ))
        .await;
    assert_eq!(updated.status, StatusCode::OK, "{}", updated.body);
    let show: SeriesResource = serde_json::from_value(updated.body).unwrap();
    assert_eq!(show.id, show_id);
    assert!(!show.monitored);
    assert_eq!(
        show.monitor_new_items,
        arr_compat::sonarr::dto::NewItemMonitorTypes::None
    );
    assert_eq!(show.quality_profile_id, 0);
    assert!(show.tags.is_empty());
    assert_eq!(
        show.series_type,
        arr_compat::sonarr::dto::SeriesTypes::Anime
    );
    assert!(!show.season_folder);
    let stored = db::shows::find(&app.state.db, show_id)
        .await
        .unwrap()
        .unwrap();
    assert!(!stored.monitored);
    assert_eq!(stored.series_type, "anime");
    assert!(!stored.season_folder);
    assert_eq!(stored.monitor_new_items, "none");
    let episodes = db::shows::episodes_of(&app.state.db, show_id)
        .await
        .unwrap();
    assert!(!episodes[0].monitored);
    assert!(episodes[1].monitored);

    // An unknown season is a 400 on `seasons` before any write: neither the
    // show patch nor the valid season ahead of it in the list is applied.
    let bad_season = app
        .send(json_req(
            Method::PUT,
            "/sonarr/api/v3/series",
            &key,
            json!({ "id": show_id, "monitored": true, "seasons": [{ "seasonNumber": 1, "monitored": true }, { "seasonNumber": 99, "monitored": true }] }),
        ))
        .await;
    assert_eq!(
        bad_season.status,
        StatusCode::BAD_REQUEST,
        "{}",
        bad_season.body
    );
    assert_eq!(bad_season.body[0]["propertyName"], "seasons");
    assert_eq!(
        bad_season.body[0]["errorMessage"],
        "must be season numbers of the series"
    );
    assert!(
        !db::shows::find(&app.state.db, show_id)
            .await
            .unwrap()
            .unwrap()
            .monitored
    );
    let episodes = db::shows::episodes_of(&app.state.db, show_id)
        .await
        .unwrap();
    assert!(!episodes[0].monitored);
    assert!(episodes[1].monitored);

    let missing_id = app
        .send(json_req(
            Method::PUT,
            "/sonarr/api/v3/series",
            &key,
            json!({ "monitored": true }),
        ))
        .await;
    assert_eq!(
        missing_id.status,
        StatusCode::BAD_REQUEST,
        "{}",
        missing_id.body
    );
    assert_eq!(missing_id.body[0]["propertyName"], "id");

    let unknown = app
        .send(json_req(
            Method::PUT,
            "/sonarr/api/v3/series",
            &key,
            json!({ "id": 999999, "monitored": true }),
        ))
        .await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND, "{}", unknown.body);
}

#[tokio::test]
async fn delete_series_with_active_download_is_a_409_and_lists_it() {
    let app = App::new().await;
    let key = app
        .create_key(&app.owner, &["library:delete", "library:read"])
        .await;
    let tv_dir = tempfile::tempdir().unwrap();
    let root_path = tv_dir.path().to_string_lossy().into_owned();
    let root = create_show_root(&app.state.db, root_path).await.unwrap();
    let show_id = add_show(&app, root.id, 81189, "Breaking Bad").await;
    add_season(&app, show_id, 1).await;
    let episode_id = add_episode(&app, show_id, 1, 1, "2008-01-20T02:00:00Z").await;
    let show_dir = tv_dir.path().join("Breaking Bad");
    std::fs::create_dir_all(&show_dir).unwrap();
    std::fs::write(show_dir.join("ep.mkv"), b"video").unwrap();
    let download = db::downloads::create_for_show(
        &app.state.db,
        db::downloads::NewShowDownload {
            show_id,
            show_profile_id: None,
            episode_ids: vec![episode_id],
            indexer_id: None,
            download_client_id: None,
            client_download_id: "sonarr-active".into(),
            release_title: "Breaking.Bad.S01E01.1080p.WEB-DL-GRP".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 5,
            state: "downloading".into(),
        },
    )
    .await
    .unwrap();

    let refused = app
        .send(
            req(
                Method::DELETE,
                &format!(
                    "/sonarr/api/v3/series/{show_id}?deleteFiles=true&addImportExclusion=true"
                ),
            )
            .header("X-Api-Key", &key)
            .body(Body::empty())
            .unwrap(),
        )
        .await;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
    let message = refused.body["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("Breaking.Bad.S01E01.1080p.WEB-DL-GRP"),
        "{message}"
    );
    assert!(message.contains("downloading"), "{message}");
    // Nothing changed: the show, its download row and its folder survive,
    // and the exclusion is not recorded on a refused delete.
    assert!(
        db::shows::find(&app.state.db, show_id)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        db::downloads::find(&app.state.db, download.id)
            .await
            .unwrap()
            .is_some()
    );
    assert!(show_dir.join("ep.mkv").exists());
    assert!(
        !db::import_exclusions::is_show_excluded(&app.state.db, None, Some(81189))
            .await
            .unwrap()
    );

    db::downloads::mark_removed(&app.state.db, download.id, false, "Removed from queue")
        .await
        .unwrap();
    let deleted = app
        .send(
            req(
                Method::DELETE,
                &format!("/sonarr/api/v3/series/{show_id}?deleteFiles=true"),
            )
            .header("X-Api-Key", &key)
            .body(Body::empty())
            .unwrap(),
        )
        .await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.body);
    assert!(!show_dir.exists());
    assert!(
        db::shows::find(&app.state.db, show_id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        db::downloads::find(&app.state.db, download.id)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn delete_series_refuses_an_empty_root_and_accepts_a_missing_title_folder_with_files() {
    let app = App::new().await;
    let key = app
        .create_key(&app.owner, &["library:delete", "library:read"])
        .await;
    let tv_dir = tempfile::tempdir().unwrap();
    let root_path = tv_dir.path().to_string_lossy().into_owned();
    let root = create_show_root(&app.state.db, root_path.clone())
        .await
        .unwrap();
    let show_id = add_show(&app, root.id, 81189, "Breaking Bad").await;
    let show_dir = tv_dir.path().join("Breaking Bad");
    let bin = tempfile::tempdir().unwrap();

    for with_bin in [false, true] {
        if with_bin {
            db::settings::set_string(
                &app.state.db,
                "recycle_bin.path",
                &bin.path().to_string_lossy(),
            )
            .await
            .unwrap();
        }
        let refused = app
            .send(
                req(
                    Method::DELETE,
                    &format!("/sonarr/api/v3/series/{show_id}?deleteFiles=true"),
                )
                .header("X-Api-Key", &key)
                .body(Body::empty())
                .unwrap(),
            )
            .await;
        assert_eq!(
            refused.status,
            StatusCode::INTERNAL_SERVER_ERROR,
            "{}",
            refused.body
        );
        let message = refused.body["message"].as_str().unwrap_or_default();
        assert!(message.contains("is empty"), "{message}");
        assert!(message.contains(&root_path), "{message}");
        assert_eq!(
            refused.body.as_object().unwrap().len(),
            1,
            "{}",
            refused.body
        );
        let still = app
            .send(
                req(Method::GET, &format!("/sonarr/api/v3/series/{show_id}"))
                    .header("X-Api-Key", &key)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(still.status, StatusCode::OK, "{}", still.body);
        if with_bin {
            assert!(std::fs::read_dir(bin.path()).unwrap().next().is_none());
        }
    }

    // A mounted root with other content counts the missing title folder as gone.
    std::fs::write(tv_dir.path().join("neighbour.mkv"), b"keep").unwrap();
    let deleted = app
        .send(
            req(
                Method::DELETE,
                &format!("/sonarr/api/v3/series/{show_id}?deleteFiles=true"),
            )
            .header("X-Api-Key", &key)
            .body(Body::empty())
            .unwrap(),
        )
        .await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.body);
    assert!(!show_dir.exists());
    assert!(std::fs::read_dir(bin.path()).unwrap().next().is_none());
    let gone = app
        .send(
            req(Method::GET, &format!("/sonarr/api/v3/series/{show_id}"))
                .header("X-Api-Key", &key)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(gone.status, StatusCode::NOT_FOUND, "{}", gone.body);
}

#[tokio::test]
async fn delete_series_names_the_root_folder_when_it_is_unavailable() {
    let app = App::new().await;
    let key = app
        .create_key(&app.owner, &["library:delete", "library:read"])
        .await;
    let tv_dir = tempfile::tempdir().unwrap();
    let root_path = tv_dir.path().to_string_lossy().into_owned();
    let root = create_show_root(&app.state.db, root_path.clone())
        .await
        .unwrap();
    let show_id = add_show(&app, root.id, 81189, "Breaking Bad").await;
    let bin = tempfile::tempdir().unwrap();
    std::fs::remove_dir_all(&root_path).unwrap();

    for with_bin in [false, true] {
        if with_bin {
            db::settings::set_string(
                &app.state.db,
                "recycle_bin.path",
                &bin.path().to_string_lossy(),
            )
            .await
            .unwrap();
        }
        let failed = app
            .send(
                req(
                    Method::DELETE,
                    &format!("/sonarr/api/v3/series/{show_id}?deleteFiles=true"),
                )
                .header("X-Api-Key", &key)
                .body(Body::empty())
                .unwrap(),
            )
            .await;
        assert_eq!(
            failed.status,
            StatusCode::INTERNAL_SERVER_ERROR,
            "{}",
            failed.body
        );
        let message = failed.body["message"].as_str().unwrap_or_default();
        assert!(message.contains("root folder"), "{message}");
        assert!(message.contains(&root_path), "{message}");
        assert_eq!(failed.body.as_object().unwrap().len(), 1, "{}", failed.body);
        let still = app
            .send(
                req(Method::GET, &format!("/sonarr/api/v3/series/{show_id}"))
                    .header("X-Api-Key", &key)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(still.status, StatusCode::OK, "{}", still.body);
        if with_bin {
            assert!(std::fs::read_dir(bin.path()).unwrap().next().is_none());
        }
    }
}

#[tokio::test]
async fn delete_series_keeps_a_folder_another_show_still_uses() {
    let app = App::new().await;
    let key = app
        .create_key(&app.owner, &["library:delete", "library:read"])
        .await;
    let tv_dir = tempfile::tempdir().unwrap();
    let root_path = tv_dir.path().to_string_lossy().into_owned();
    let root = db::root_folders::create(&app.state.db, root_path)
        .await
        .unwrap();
    let first = add_show(&app, root.id, 81189, "Battlestar Galactica").await;
    let second = add_show(&app, root.id, 121361, "battlestar galactica").await;
    let folder = tv_dir.path().join("Battlestar Galactica");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("ep.mkv"), b"video").unwrap();

    let deleted = app
        .send(
            req(
                Method::DELETE,
                &format!("/sonarr/api/v3/series/{first}?deleteFiles=true"),
            )
            .header("X-Api-Key", &key)
            .body(Body::empty())
            .unwrap(),
        )
        .await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.body);
    assert!(folder.join("ep.mkv").exists(), "the shared folder stays");
    assert!(
        db::shows::find(&app.state.db, first)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        db::shows::find(&app.state.db, second)
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn delete_series_keeps_or_removes_a_nested_folder() {
    let app = App::new().await;
    let key = app
        .create_key(&app.owner, &["library:delete", "library:read"])
        .await;
    let tv_dir = tempfile::tempdir().unwrap();
    let root_path = tv_dir.path().to_string_lossy().into_owned();
    let root = create_show_root(&app.state.db, root_path).await.unwrap();
    let outer = add_show(&app, root.id, 91189, "Outer").await;
    let inner = add_show(&app, root.id, 91190, "Outer/Inner").await;
    let outer_dir = tv_dir.path().join("Outer");
    let inner_dir = outer_dir.join("Inner");
    std::fs::create_dir_all(&inner_dir).unwrap();
    std::fs::write(outer_dir.join("outer.mkv"), b"video").unwrap();
    std::fs::write(inner_dir.join("ep.mkv"), b"video").unwrap();

    let deleted = app
        .send(
            req(
                Method::DELETE,
                &format!("/sonarr/api/v3/series/{outer}?deleteFiles=true"),
            )
            .header("X-Api-Key", &key)
            .body(Body::empty())
            .unwrap(),
        )
        .await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.body);
    assert!(outer_dir.exists());
    assert!(inner_dir.join("ep.mkv").exists());
    assert!(
        db::shows::find(&app.state.db, inner)
            .await
            .unwrap()
            .is_some()
    );

    let deleted = app
        .send(
            req(
                Method::DELETE,
                &format!("/sonarr/api/v3/series/{inner}?deleteFiles=true"),
            )
            .header("X-Api-Key", &key)
            .body(Body::empty())
            .unwrap(),
        )
        .await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.body);
    assert!(!inner_dir.exists());
    assert!(outer_dir.join("outer.mkv").exists());
    assert!(
        db::shows::find(&app.state.db, inner)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn delete_series_removes_record_and_folder_only_when_asked() {
    let app = App::new().await;
    let key = app
        .create_key(&app.owner, &["library:delete", "library:read"])
        .await;
    let tv_dir = tempfile::tempdir().unwrap();
    let root_path = tv_dir.path().to_string_lossy().into_owned();
    let root = create_show_root(&app.state.db, root_path.clone())
        .await
        .unwrap();
    let first = add_show(&app, root.id, 81189, "Breaking Bad").await;
    let first_dir = tv_dir.path().join("Breaking Bad");
    std::fs::create_dir_all(&first_dir).unwrap();
    std::fs::write(first_dir.join("ep.mkv"), b"video").unwrap();

    let deleted = app
        .send(
            req(
                Method::DELETE,
                &format!("/sonarr/api/v3/series/{first}?deleteFiles=true&addImportExclusion=false"),
            )
            .header("X-Api-Key", &key)
            .body(Body::empty())
            .unwrap(),
        )
        .await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.body);
    assert!(!first_dir.exists());
    assert!(
        db::shows::find(&app.state.db, first)
            .await
            .unwrap()
            .is_none()
    );

    let second = add_show(&app, root.id, 121361, "Game of Thrones").await;
    let second_dir = tv_dir.path().join("Game of Thrones");
    std::fs::create_dir_all(&second_dir).unwrap();
    let kept = app
        .send(
            req(Method::DELETE, &format!("/sonarr/api/v3/series/{second}"))
                .header("X-Api-Key", &key)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(kept.status, StatusCode::NO_CONTENT, "{}", kept.body);
    assert!(second_dir.exists());
    assert!(
        db::shows::find(&app.state.db, second)
            .await
            .unwrap()
            .is_none()
    );

    for (uri, expected) in [
        ("/sonarr/api/v3/series/999999", StatusCode::NOT_FOUND),
        ("/sonarr/api/v3/series/abc", StatusCode::BAD_REQUEST),
        ("/sonarr/api/v3/series/0", StatusCode::NOT_FOUND),
    ] {
        let reply = app
            .send(
                req(Method::DELETE, uri)
                    .header("X-Api-Key", &key)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(reply.status, expected, "{uri}");
    }
}

#[tokio::test]
async fn delete_with_import_exclusion_blocks_readding_until_removed() {
    let server = MockServer::start().await;
    mount_tmdb_show(&server).await;
    let app = App::with_tmdb_url(server.uri()).await;
    app.configure_tmdb_key().await;
    let tv_dir = tempfile::tempdir().unwrap();
    let root_path = tv_dir.path().to_string_lossy().into_owned();
    let root = create_show_root(&app.state.db, root_path.clone())
        .await
        .unwrap();
    let profile = db::profiles::list_for_kind(&app.state.db, "show")
        .await
        .unwrap()
        .first()
        .expect("seeded profile")
        .id;
    let key = app
        .create_key(
            &app.owner,
            &["library:add", "library:delete", "library:read"],
        )
        .await;
    let seerr_body = json!({
        "tvdbId": 2001,
        "title": "Test Show",
        "qualityProfileId": profile,
        "seasons": [{ "seasonNumber": 1, "monitored": true }],
        "monitored": true,
        "monitorNewItems": "all",
        "rootFolderPath": root_path,
        "seriesType": "standard",
        "addOptions": { "searchForMissingEpisodes": false },
    });

    let created = app
        .send(json_req(
            Method::POST,
            "/sonarr/api/v3/series",
            &key,
            seerr_body.clone(),
        ))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let id = created.body["id"].as_i64().unwrap();

    let deleted = app
        .send(
            req(
                Method::DELETE,
                &format!("/sonarr/api/v3/series/{id}?addImportExclusion=true"),
            )
            .header("X-Api-Key", &key)
            .body(Body::empty())
            .unwrap(),
        )
        .await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.body);
    assert!(
        db::import_exclusions::is_show_excluded(&app.state.db, Some(1001), Some(2001))
            .await
            .unwrap()
    );

    // Compat re-add is a validation array on tvdbId.
    let blocked = app
        .send(json_req(
            Method::POST,
            "/sonarr/api/v3/series",
            &key,
            seerr_body.clone(),
        ))
        .await;
    assert_eq!(blocked.status, StatusCode::BAD_REQUEST, "{}", blocked.body);
    let errors = blocked.body.as_array().unwrap();
    assert_eq!(errors[0]["propertyName"], "tvdbId");
    assert_eq!(errors[0]["errorCode"], "ImportExclusionValidator");
    assert_eq!(errors[0]["attemptedValue"], 2001);

    // The native add path refuses it by TMDB id too.
    let native_body = json!({ "tmdbId": 1001, "rootFolderId": root.id });
    let native_blocked = app
        .send(
            req(Method::POST, "/api/v1/shows")
                .header(header::COOKIE, &app.owner)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(native_body.to_string()))
                .unwrap(),
        )
        .await;
    assert_eq!(
        native_blocked.status,
        StatusCode::CONFLICT,
        "{}",
        native_blocked.body
    );
    assert_eq!(native_blocked.body["code"], "show_excluded");

    // Removing the entry natively unblocks the add.
    let listed = app
        .send(
            req(Method::GET, "/api/v1/import-exclusions")
                .header(header::COOKIE, &app.owner)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    let rows = listed.body.as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["kind"], "show");
    assert_eq!(rows[0]["tmdbId"], 1001);
    assert_eq!(rows[0]["tvdbId"], 2001);
    let exclusion_id = rows[0]["id"].as_i64().unwrap();

    let removed = app
        .send(
            req(
                Method::DELETE,
                &format!("/api/v1/import-exclusions/{exclusion_id}"),
            )
            .header(header::COOKIE, &app.owner)
            .body(Body::empty())
            .unwrap(),
        )
        .await;
    assert_eq!(removed.status, StatusCode::NO_CONTENT, "{}", removed.body);

    let recreated = app
        .send(
            req(Method::POST, "/api/v1/shows")
                .header(header::COOKIE, &app.owner)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(native_body.to_string()))
                .unwrap(),
        )
        .await;
    assert_eq!(recreated.status, StatusCode::CREATED, "{}", recreated.body);
}

#[tokio::test]
async fn series_writes_honour_library_scope() {
    let app = App::new().await;
    let allowed_dir = tempfile::tempdir().unwrap();
    let allowed_root = create_show_root(
        &app.state.db,
        allowed_dir.path().to_string_lossy().into_owned(),
    )
    .await
    .unwrap();
    let allowed_show = add_show(&app, allowed_root.id, 81189, "Breaking Bad").await;

    let other_library = db::libraries::create(&app.state.db, "Other".to_owned())
        .await
        .unwrap()
        .library
        .id;
    let other_dir = tempfile::tempdir().unwrap();
    let other_root_path = other_dir.path().to_string_lossy().into_owned();
    let other_root =
        create_show_root_in_library(&app.state.db, other_root_path.clone(), other_library)
            .await
            .unwrap();
    let other_show = add_show(&app, other_root.id, 121361, "Game of Thrones").await;

    let cookie = app
        .member_scoped(
            "scoped-write@example.com",
            &[
                "library:add",
                "library:edit",
                "library:delete",
                "library:read",
            ],
            Some(&[allowed_root.library_id]),
        )
        .await;
    let key = app
        .create_key(
            &cookie,
            &[
                "library:add",
                "library:edit",
                "library:delete",
                "library:read",
            ],
        )
        .await;

    // Adding into the other library's root folder is a scoped 404, decided
    // before any provider call (no TMDB key is configured in this test).
    let add = app
        .send(json_req(
            Method::POST,
            "/sonarr/api/v3/series",
            &key,
            json!({
                "tvdbId": 9999,
                "qualityProfileId": 1,
                "rootFolderPath": other_root_path,
                "monitored": true,
            }),
        ))
        .await;
    assert_eq!(add.status, StatusCode::NOT_FOUND, "{}", add.body);

    let put = app
        .send(json_req(
            Method::PUT,
            "/sonarr/api/v3/series",
            &key,
            json!({ "id": other_show, "monitored": false }),
        ))
        .await;
    assert_eq!(put.status, StatusCode::NOT_FOUND, "{}", put.body);
    assert!(
        db::shows::find(&app.state.db, other_show)
            .await
            .unwrap()
            .unwrap()
            .monitored
    );

    let delete = app
        .send(
            req(
                Method::DELETE,
                &format!("/sonarr/api/v3/series/{other_show}"),
            )
            .header("X-Api-Key", &key)
            .body(Body::empty())
            .unwrap(),
        )
        .await;
    assert_eq!(delete.status, StatusCode::NOT_FOUND, "{}", delete.body);
    assert!(
        db::shows::find(&app.state.db, other_show)
            .await
            .unwrap()
            .is_some()
    );

    let allowed_put = app
        .send(json_req(
            Method::PUT,
            "/sonarr/api/v3/series",
            &key,
            json!({ "id": allowed_show, "monitored": false }),
        ))
        .await;
    assert_eq!(allowed_put.status, StatusCode::OK, "{}", allowed_put.body);
}

#[tokio::test]
async fn delete_series_with_files_succeeds_when_folder_discard_fails() {
    let app = App::new().await;
    let key = app.create_key(&app.owner, &["library:delete"]).await;
    let tv_dir = tempfile::tempdir().unwrap();
    let root_path = tv_dir.path().to_string_lossy().into_owned();
    let root = create_show_root(&app.state.db, root_path.clone())
        .await
        .unwrap();
    let show_id = add_show(&app, root.id, 81189, "Breaking Bad").await;
    let show_dir = tv_dir.path().join("Breaking Bad");
    std::fs::create_dir_all(&show_dir).unwrap();
    std::fs::write(show_dir.join("ep.mkv"), b"video").unwrap();

    // Force the discard to fail: a recycle bin path overlapping the root
    // folder is refused by `recycle_bin::discard`.
    db::settings::set_string(&app.state.db, "recycle_bin.path", &root_path)
        .await
        .unwrap();

    let capture = CaptureLayer::default();
    let subscriber = tracing_subscriber::registry().with(capture.clone());
    let reply = app
        .send(
            req(
                Method::DELETE,
                &format!("/sonarr/api/v3/series/{show_id}?deleteFiles=true"),
            )
            .header("X-Api-Key", &key)
            .body(Body::empty())
            .unwrap(),
        )
        .with_subscriber(subscriber)
        .await;
    // The record is removed first, so the removal still succeeds; the
    // folder is left behind as an orphan and the failure is logged.
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.body);
    assert!(
        db::shows::find(&app.state.db, show_id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(show_dir.exists());
    let errors = capture.events.lock().unwrap();
    assert!(
        errors.iter().any(|event| {
            event.level == tracing::Level::ERROR
                && event
                    .fields
                    .get("path")
                    .is_some_and(|path| path.contains("Breaking Bad"))
        }),
        "expected an error log naming the orphan folder: {errors:?}"
    );
}
