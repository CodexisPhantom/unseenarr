//! The request expiry task (issue #395, ADR 0013): the `requests.expire`
//! scheduled task expires due `pending` requests and audits each move.

use std::time::{Duration, Instant};

use api::AppState;
use api::router;
use api::scheduler::Scheduler;
use axum::Router;
use axum::body::{Body, BodyDataStream, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, Set};
use db::audit::Filter;
use db::entities::{media_requests, role_permissions, roles, user_roles};
use futures_util::StreamExt;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::time::timeout;
use tower::ServiceExt;
use unseenarr_core::request::State;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const PAST: &str = "2026-01-01T00:00:00.000Z";
const FAR_FUTURE: &str = "2999-01-01T00:00:00.000Z";

async fn insert_request(
    state: &AppState,
    tmdb_id: i32,
    state_name: State,
    expires_at: Option<&str>,
) -> i32 {
    let library_id = db::libraries::default_id(&state.db).await.unwrap().unwrap();
    media_requests::ActiveModel {
        target_kind: Set("movie".into()),
        tmdb_id: Set(Some(tmdb_id)),
        title: Set(format!("Movie {tmdb_id}")),
        library_id: Set(library_id),
        requester_name: Set("Requester".into()),
        state: Set(state_name.as_str().into()),
        expires_at: Set(expires_at.map(str::to_owned)),
        created_at: Set(PAST.into()),
        updated_at: Set(PAST.into()),
        ..Default::default()
    }
    .insert(&state.db)
    .await
    .unwrap()
    .id
}

async fn wait_for_task_ok(state: &AppState, name: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(row) = db::tasks::find(&state.db, name).await.unwrap()
            && row.last_status.as_deref() == Some("ok")
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {name} to report ok"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_expiry_task_expires_due_pending_requests_and_audits_them() {
    let (db, _dir) = db::testing::temp_db().await;
    let state = AppState::new(db, "test secret", None).await.unwrap();

    let due = insert_request(&state, 1, State::Pending, Some(PAST)).await;
    let not_yet = insert_request(&state, 2, State::Pending, Some(FAR_FUTURE)).await;
    let approved = insert_request(&state, 3, State::Approved, Some(PAST)).await;

    // The interval setting drives the registered task interval.
    db::settings::set_i64(&state.db, "tasks.requests_expire_interval_hours", 2)
        .await
        .unwrap();
    let scheduler = Scheduler::new(state.clone()).await.unwrap();
    let row = db::tasks::find(&state.db, "requests.expire")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.interval_seconds, 7200);

    let mut rx = state.events.subscribe();

    // No spawn: the loop would run every task. Trigger this one by hand.
    scheduler.trigger("requests.expire").await.unwrap();
    wait_for_task_ok(&state, "requests.expire").await;

    assert_eq!(
        db::requests::find(&state.db, due)
            .await
            .unwrap()
            .unwrap()
            .state,
        "expired"
    );
    assert_eq!(
        db::requests::find(&state.db, not_yet)
            .await
            .unwrap()
            .unwrap()
            .state,
        "pending"
    );
    assert_eq!(
        db::requests::find(&state.db, approved)
            .await
            .unwrap()
            .unwrap()
            .state,
        "approved"
    );

    let (rows, total) = db::audit::list(
        &state.db,
        &Filter {
            action: Some("request.expired".into()),
            ..Default::default()
        },
        1,
        50,
    )
    .await
    .unwrap();
    assert_eq!(total, 1);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].actor_user_id, None);
    assert_eq!(rows[0].actor_name, "system");
    assert_eq!(rows[0].api_key_id, None);
    assert_eq!(rows[0].target_kind.as_deref(), Some("request"));
    assert_eq!(rows[0].target_id.as_deref(), Some(due.to_string().as_str()));
    let library_id = db::libraries::default_id(&state.db).await.unwrap().unwrap();
    assert_eq!(
        rows[0].data,
        Some(serde_json::json!({ "libraryId": library_id, "state": "expired" }))
    );

    // The expiry publishes `request.updated`, like every other transition.
    let mut updated = Vec::new();
    while let Ok(event) = rx.try_recv() {
        if event.kind == "request.updated" {
            updated.push(event.data);
        }
    }
    assert_eq!(updated, [json!({ "id": due, "state": "expired" })]);
}

// --- The request endpoints (issue #396) ---

const HOST: &str = "unseenarr.test";
const ORIGIN: &str = "http://unseenarr.test";
const PASSWORD: &str = "correct horse";
const REQUESTS: &str = "/api/v1/requests";
const MOVIE: &str = include_str!("../../../fixtures/tmdb/movie_603.json");
const SEARCH: &str = include_str!("../../../fixtures/tmdb/search_movie.json");
const TV_SEARCH: &str = include_str!("../../../fixtures/tmdb/tv_search.json");
const TV: &str = include_str!("../../../fixtures/tmdb/tv_1001.json");
const TV_S1: &str = include_str!("../../../fixtures/tmdb/tv_1001_season_1.json");
const TV_S2: &str = include_str!("../../../fixtures/tmdb/tv_1001_season_2.json");
const FIND_TV: &str = include_str!("../../../fixtures/tmdb/find_tv.json");
const KEY: &str = "fixture-key-0123456789abcdef";

struct App {
    router: Router,
    state: AppState,
    owner: String,
    _dir: TempDir,
}

impl App {
    async fn new(tmdb: &MockServer) -> Self {
        let (db, dir) = db::testing::temp_db().await;
        let mut state = AppState::new(db, "test secret", None).await.unwrap();
        state.tmdb_base_url = tmdb.uri();
        let mut app = Self {
            router: router(state.clone()),
            state,
            owner: String::new(),
            _dir: dir,
        };
        let body = json!({ "name": "Owner", "email": "owner@example.com", "password": PASSWORD });
        let (status, cookie, reply) = app
            .send(Method::POST, "/api/v1/setup", None, Some(body))
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
        app.owner = cookie.unwrap();
        app
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        cookie: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Option<String>, Value) {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, HOST)
            .header(header::ORIGIN, ORIGIN);
        if let Some(cookie) = cookie {
            request = request.header(header::COOKIE, cookie);
        }
        let body = match body {
            Some(body) => {
                request = request.header(header::CONTENT_TYPE, "application/json");
                Body::from(body.to_string())
            }
            None => Body::empty(),
        };
        let response = self
            .router
            .clone()
            .oneshot(request.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let cookie = response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|value| value.to_str().unwrap())
            .find(|cookie| cookie.contains("session_token="))
            .map(|cookie| cookie.split(';').next().unwrap().to_owned());
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (
            status,
            cookie,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn owner(&self, method: Method, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        let (status, _, body) = self.send(method, path, Some(&self.owner), body).await;
        (status, body)
    }

    async fn as_user(
        &self,
        cookie: &str,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let (status, _, body) = self.send(method, path, Some(cookie), body).await;
        (status, body)
    }

    /// A user holding a fresh all-libraries role with `permissions`.
    async fn member(&self, email: &str, permissions: &[&str]) -> (String, String) {
        self.state.policy.admit_next_signup(email);
        let body = json!({ "name": "Member", "email": email, "password": PASSWORD });
        let (status, cookie, reply) = self
            .send(Method::POST, "/api/auth/sign-up/email", None, Some(body))
            .await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        let user_id = reply["user"]["id"].as_str().unwrap().to_owned();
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
            all_libraries: Set(true),
        }
        .insert(&self.state.db)
        .await
        .unwrap();
        (user_id, cookie.unwrap())
    }

    /// A user whose role is assigned to `library_ids` only (`null` for
    /// every library), created through the owner API.
    async fn scoped_member(
        &self,
        email: &str,
        permissions: &[&str],
        library_ids: Value,
    ) -> (String, String) {
        let (status, role) = self
            .owner(
                Method::POST,
                "/api/v1/roles",
                Some(json!({ "name": format!("Scoped {email}"), "permissions": permissions })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{role}");
        let role_id = role["id"].as_i64().unwrap();
        let (status, created) = self
            .owner(
                Method::POST,
                "/api/v1/users",
                Some(json!({
                    "name": "Scoped",
                    "email": email,
                    "password": PASSWORD,
                    "roleAssignments": [{ "roleId": role_id, "libraryIds": library_ids }],
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        let user_id = created["id"].as_str().unwrap().to_owned();
        let (status, cookie, reply) = self
            .send(
                Method::POST,
                "/api/auth/sign-in/email",
                None,
                Some(json!({ "email": email, "password": PASSWORD })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        (user_id, cookie.unwrap())
    }

    async fn audit(&self, action: &str) -> Vec<Value> {
        let (status, reply) = self
            .owner(
                Method::GET,
                &format!("/api/v1/audit-log?action={action}"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        reply["items"].as_array().unwrap().clone()
    }
}

fn json_body(body: &str, status: u16) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_raw(body.as_bytes().to_vec(), "application/json")
}

async fn tmdb_movie(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/3/movie/603"))
        .respond_with(json_body(MOVIE, 200))
        .mount(server)
        .await;
}

async fn tmdb_show(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/3/tv/1001"))
        .respond_with(json_body(TV, 200))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/3/tv/1001/season/1"))
        .respond_with(json_body(TV_S1, 200))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/3/tv/1001/season/2"))
        .respond_with(json_body(TV_S2, 200))
        .mount(server)
        .await;
}

async fn tmdb_anime_show(server: &MockServer) {
    let mut details: Value = serde_json::from_str(TV).unwrap();
    details["id"] = json!(1003);
    details["name"] = json!("Anime Show");
    details["original_name"] = json!("Anime Show");
    details["original_language"] = json!("ja");
    details["genres"] = json!([{ "id": 16, "name": "Animation" }]);
    details["keywords"] = json!({ "results": [] });
    details["external_ids"]["tvdb_id"] = json!(2003);
    Mock::given(method("GET"))
        .and(path("/3/tv/1003"))
        .respond_with(json_body(&details.to_string(), 200))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/3/tv/1003/season/1"))
        .respond_with(json_body(TV_S1, 200))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/3/tv/1003/season/2"))
        .respond_with(json_body(TV_S2, 200))
        .mount(server)
        .await;
}

struct Lib {
    app: App,
    root: i64,
    root_path: String,
    show_root: i64,
    kids_root: i64,
    default_lib: i64,
    kids_lib: i64,
    hd: i64,
    uhd: i64,
    show_any: i64,
    _dirs: Vec<TempDir>,
}

async fn library(server: &MockServer) -> Lib {
    let app = App::new(server).await;
    db::settings::set_secret(
        &app.state.db,
        &app.state.secrets,
        "tmdb.api_key",
        &db::secret::Secret::new(KEY),
    )
    .await
    .unwrap();
    let default_lib = db::libraries::default_id(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    let (status, kids) = app
        .owner(
            Method::POST,
            "/api/v1/libraries",
            Some(json!({ "name": "Kids" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{kids}");
    let kids_lib = kids["id"].as_i64().unwrap();
    let mut dirs = Vec::new();
    let mut root_in = |library_id: Option<i64>, media_kind: &str| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_str().unwrap().to_owned();
        let mut body = json!({ "path": path, "mediaKind": media_kind });
        if let Some(library_id) = library_id {
            body["libraryId"] = library_id.into();
        }
        dirs.push(dir);
        body
    };
    let (status, root) = app
        .owner(
            Method::POST,
            "/api/v1/root-folders",
            Some(root_in(None, "movie")),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{root}");
    let (status, show_root) = app
        .owner(
            Method::POST,
            "/api/v1/root-folders",
            Some(root_in(None, "show")),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{show_root}");
    let (status, kids_root) = app
        .owner(
            Method::POST,
            "/api/v1/root-folders",
            Some(root_in(Some(kids_lib), "movie")),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{kids_root}");
    let (_, profiles) = app
        .owner(Method::GET, "/api/v1/quality-profiles", None)
        .await;
    let find = |name: &str, kind: &str| {
        profiles
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == name && p["mediaKind"] == kind)
            .unwrap()["id"]
            .as_i64()
            .unwrap()
    };
    Lib {
        root: root["id"].as_i64().unwrap(),
        root_path: root["path"].as_str().unwrap().to_owned(),
        show_root: show_root["id"].as_i64().unwrap(),
        kids_root: kids_root["id"].as_i64().unwrap(),
        default_lib: i64::from(default_lib),
        kids_lib,
        hd: find("HD-1080p", "movie"),
        uhd: find("Ultra-HD", "movie"),
        show_any: find("Any", "show"),
        app,
        _dirs: dirs,
    }
}

fn movie_request(lib: &Lib, root: i64) -> Value {
    json!({
        "targetKind": "movie",
        "tmdbId": 603,
        "rootFolderId": root,
        "qualityProfileId": lib.uhd,
        "message": "please",
    })
}

async fn create_movie_request(lib: &Lib, cookie: &str) -> Value {
    let (status, reply) = lib
        .app
        .as_user(
            cookie,
            Method::POST,
            REQUESTS,
            Some(movie_request(lib, lib.root)),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    assert_eq!(reply["state"], "pending");
    reply
}

#[tokio::test]
async fn a_request_is_created_pending_and_approval_fulfils_it_with_the_chosen_profile() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let (requester_id, requester) = lib
        .app
        .member("fan@example.com", &["requests:create"])
        .await;
    let (_, approver) = lib
        .app
        .member("boss@example.com", &["requests:approve", "library:add"])
        .await;
    let (_, outsider) = lib.app.member("peek@example.com", &["library:read"]).await;

    let mut rx = lib.app.state.events.subscribe();
    let created = create_movie_request(&lib, &requester).await;
    assert_eq!(created["title"], "The Matrix");
    assert_eq!(created["year"], 1999);
    assert_eq!(created["tmdbId"], 603);
    assert_eq!(created["tvdbId"], Value::Null);
    assert_eq!(created["libraryId"], lib.default_lib);
    assert_eq!(created["rootFolderId"], lib.root);
    assert_eq!(created["qualityProfileId"], lib.uhd);
    assert_eq!(created["qualityProfileName"], "Ultra-HD");
    assert_eq!(created["requesterId"], requester_id);
    assert_eq!(created["message"], "please");
    assert!(created["expiresAt"].is_string(), "{created}");
    let request_id = created["id"].as_i64().unwrap();

    // The requester sees it in their own list and by id; an outsider gets 404.
    let (status, mine) = lib
        .app
        .as_user(&requester, Method::GET, "/api/v1/me/requests", None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(mine.as_array().unwrap().len(), 1);
    let (status, _) = lib
        .app
        .as_user(
            &outsider,
            Method::GET,
            &format!("{REQUESTS}/{request_id}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // The approver's inbox holds it, pending first.
    let (status, inbox) = lib
        .app
        .as_user(&approver, Method::GET, REQUESTS, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{inbox}");
    assert_eq!(inbox.as_array().unwrap()[0]["id"], request_id);

    let (status, approved) = lib
        .app
        .as_user(
            &approver,
            Method::POST,
            &format!("{REQUESTS}/{request_id}/approve"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{approved}");
    assert_eq!(approved["state"], "fulfilled");
    let movie_id = approved["movieId"].as_i64().unwrap();
    assert_eq!(approved["showId"], Value::Null);

    // The title was added with the requested root folder and profile.
    let (status, movie) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/movies/{movie_id}"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(movie["rootFolderId"], lib.root);
    assert_eq!(movie["profiles"][0]["qualityProfileId"], lib.uhd);

    let stored = db::events::list(&lib.app.state.db).await.unwrap();
    assert_eq!(
        stored
            .iter()
            .map(|event| event.kind.as_str())
            .collect::<Vec<_>>(),
        ["movie.requested", "request.approved", "movie.added"]
    );
    assert_eq!(stored[0].payload["requestId"], json!(request_id));
    assert_eq!(stored[0].actor, requester_id);
    assert_eq!(stored[0].dedupe_key, Some(format!("request:{request_id}")));
    assert_eq!(stored[1].payload["requestId"], json!(request_id));
    assert_eq!(stored[1].payload["state"], "approved");
    assert_eq!(stored[1].dedupe_key, Some(format!("request:{request_id}")));
    assert_eq!(stored[2].payload["movieId"], json!(movie_id));
    assert_eq!(stored[2].dedupe_key, Some(format!("movie:{movie_id}")));

    // Each transition audited once, and the fulfilled row names the movie.
    assert_eq!(lib.app.audit("request.created").await.len(), 1);
    assert_eq!(lib.app.audit("request.approved").await.len(), 1);
    let fulfilled = lib.app.audit("request.fulfilled").await;
    assert_eq!(fulfilled.len(), 1);
    assert_eq!(fulfilled[0]["data"]["movieId"], movie_id);
    assert_eq!(fulfilled[0]["data"]["alreadyInLibrary"], false);

    // SSE: request.updated for the creation and the fulfilment, addressed
    // to the requester or to approvers of the library.
    let mut updated: Vec<Value> = Vec::new();
    while let Ok(event) = rx.try_recv() {
        if event.kind == "request.updated" {
            assert_eq!(
                event.permission,
                Some(unseenarr_core::permission::Permission::RequestsApprove)
            );
            assert_eq!(event.library_id, Some(lib.default_lib as i32));
            assert_eq!(event.target_user.as_deref(), Some(requester_id.as_str()));
            assert!(event.target_user_or_permission);
            updated.push(event.data);
        }
    }
    assert_eq!(
        updated,
        [
            json!({ "id": request_id, "state": "pending" }),
            json!({ "id": request_id, "state": "approved" }),
            json!({ "id": request_id, "state": "fulfilled" })
        ]
    );
}

#[tokio::test]
async fn a_show_request_notifies_without_a_movie_requested_event() {
    let server = MockServer::start().await;
    tmdb_show(&server).await;
    let hook = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/hook"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&hook)
        .await;
    let lib = library(&server).await;
    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/settings/notifications",
            Some(json!({
                "name": "Hooks",
                "kind": "webhook",
                "url": format!("{}/hook", hook.uri()),
                "events": ["request_created"],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    let (requester_id, requester) = lib
        .app
        .member("show-fan@example.com", &["requests:create"])
        .await;
    let (status, created) = lib
        .app
        .as_user(
            &requester,
            Method::POST,
            REQUESTS,
            Some(json!({
                "targetKind": "show",
                "tmdbId": 1001,
                "rootFolderId": lib.show_root,
                "qualityProfileId": lib.show_any,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let stored = db::events::list(&lib.app.state.db).await.unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].kind, "show.requested");
    let request_id = created["id"].as_i64().unwrap();
    assert_eq!(stored[0].payload["requestId"], json!(request_id));
    assert_eq!(stored[0].actor, requester_id);
    assert_eq!(stored[0].dedupe_key, Some(format!("request:{request_id}")));
    assert_eq!(api::notifications::deliver_pending(&lib.app.state).await, 1);
    let requests = hook.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    let body: Value = requests[0].body_json().unwrap();
    assert_eq!(body["event"], "request_created");
    assert_eq!(body["targetKind"], "show");
    assert_eq!(body["requestId"], created["id"]);
}

#[tokio::test]
async fn an_agent_caller_records_an_agent_actor_on_the_event() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let (user_id, _) = lib
        .app
        .member("agent-caller@example.com", &["requests:create"])
        .await;
    let caller = api::access::Caller::new(
        user_id,
        unseenarr_core::permission::EffectivePermissions::new(false, ["requests:create"]),
        None,
        None,
    )
    .with_agent("assistant");
    let mut request = Request::builder()
        .method(Method::POST)
        .uri(REQUESTS)
        .header(header::HOST, HOST)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(movie_request(&lib, lib.root).to_string()))
        .unwrap();
    request.extensions_mut().insert(caller);
    let response = lib.app.router.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let stored = db::events::list(&lib.app.state.db).await.unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].kind, "movie.requested");
    assert_eq!(stored[0].actor, "agent:assistant");
}

#[tokio::test]
async fn self_approval_is_refused_but_an_owner_may_approve_their_own_request() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let (_, both) = lib
        .app
        .member(
            "self@example.com",
            &["requests:create", "requests:approve", "library:add"],
        )
        .await;
    let own = create_movie_request(&lib, &both).await;
    let (status, reply) = lib
        .app
        .as_user(
            &both,
            Method::POST,
            &format!("{REQUESTS}/{}/approve", own["id"]),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{reply}");
    assert_eq!(reply["code"], "self_approval_refused");
    let (status, detail) = lib
        .app
        .as_user(
            &both,
            Method::GET,
            &format!("{REQUESTS}/{}", own["id"]),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail["state"], "pending");

    // The Owner approving their own request goes through and is audited.
    // Cancel the member's pending request first: it holds the title open.
    let (status, _) = lib
        .app
        .as_user(
            &both,
            Method::POST,
            &format!("{REQUESTS}/{}/cancel", own["id"]),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let owners = create_movie_request(&lib, &lib.app.owner.clone()).await;
    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            &format!("{REQUESTS}/{}/approve", owners["id"]),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["state"], "fulfilled");
    let approved = lib.app.audit("request.approved").await;
    assert_eq!(approved.len(), 1);
    assert_eq!(approved[0]["data"]["selfApproval"], true);
}

#[tokio::test]
async fn approval_without_library_add_fails_and_retry_after_the_grant_fulfils() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let (_, requester) = lib
        .app
        .member("fan@example.com", &["requests:create"])
        .await;
    let (_, no_add) = lib
        .app
        .member("noadd@example.com", &["requests:approve"])
        .await;
    let (_, with_add) = lib
        .app
        .member("adder@example.com", &["requests:approve", "library:add"])
        .await;
    let created = create_movie_request(&lib, &requester).await;
    let id = created["id"].as_i64().unwrap();

    let (status, failed) = lib
        .app
        .as_user(
            &no_add,
            Method::POST,
            &format!("{REQUESTS}/{id}/approve"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{failed}");
    assert_eq!(failed["state"], "failed");
    assert!(
        failed["failureReason"]
            .as_str()
            .unwrap()
            .contains("library:add"),
        "{failed}"
    );
    assert_eq!(lib.app.audit("request.failed").await.len(), 1);
    assert_eq!(lib.app.audit("request.fulfilled").await.len(), 0);

    // Retrying as the same approver fails the same way.
    let (status, failed) = lib
        .app
        .as_user(
            &no_add,
            Method::POST,
            &format!("{REQUESTS}/{id}/retry-fulfilment"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{failed}");
    assert_eq!(failed["state"], "failed");

    // An approver with `library:add` retries it through.
    let (status, fulfilled) = lib
        .app
        .as_user(
            &with_add,
            Method::POST,
            &format!("{REQUESTS}/{id}/retry-fulfilment"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{fulfilled}");
    assert_eq!(fulfilled["state"], "fulfilled");
    assert_eq!(fulfilled["failureReason"], Value::Null);

    // A fulfilled request takes no further action.
    for action in ["approve", "retry-fulfilment", "deny", "cancel"] {
        let cookie = if action == "cancel" {
            &requester
        } else {
            &with_add
        };
        let (status, reply) = lib
            .app
            .as_user(
                cookie,
                Method::POST,
                &format!("{REQUESTS}/{id}/{action}"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::CONFLICT, "{action}: {reply}");
        assert_eq!(reply["code"], "invalid_request_state", "{action}");
    }
}

#[tokio::test]
async fn deny_stores_a_readable_reason_and_cancel_is_the_requesters_alone() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let (_, requester) = lib
        .app
        .member("fan@example.com", &["requests:create"])
        .await;
    let (_, other) = lib
        .app
        .member("other@example.com", &["requests:create"])
        .await;
    let (_, approver) = lib
        .app
        .member("boss@example.com", &["requests:approve"])
        .await;

    let first = create_movie_request(&lib, &requester).await;
    let first_id = first["id"].as_i64().unwrap();
    // Another requester cannot cancel it: 404, and it stays pending.
    let (status, _) = lib
        .app
        .as_user(
            &other,
            Method::POST,
            &format!("{REQUESTS}/{first_id}/cancel"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, cancelled) = lib
        .app
        .as_user(
            &requester,
            Method::POST,
            &format!("{REQUESTS}/{first_id}/cancel"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{cancelled}");
    assert_eq!(cancelled["state"], "cancelled");
    assert_eq!(lib.app.audit("request.cancelled").await.len(), 1);

    let second = create_movie_request(&lib, &requester).await;
    let second_id = second["id"].as_i64().unwrap();
    let (status, denied) = lib
        .app
        .as_user(
            &approver,
            Method::POST,
            &format!("{REQUESTS}/{second_id}/deny"),
            Some(json!({ "reason": "not for the kids" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{denied}");
    assert_eq!(denied["state"], "denied");
    assert_eq!(denied["denyReason"], "not for the kids");
    let (status, detail) = lib
        .app
        .as_user(
            &requester,
            Method::GET,
            &format!("{REQUESTS}/{second_id}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail["denyReason"], "not for the kids");
    assert_eq!(lib.app.audit("request.denied").await.len(), 1);

    // Deny without a body works too, on the next request for the title.
    let third = create_movie_request(&lib, &requester).await;
    let (status, denied) = lib
        .app
        .as_user(
            &approver,
            Method::POST,
            &format!("{REQUESTS}/{}/deny", third["id"]),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{denied}");
    assert_eq!(denied["denyReason"], Value::Null);
}

#[tokio::test]
async fn creation_conflicts_cover_the_open_duplicate_the_library_and_the_limit() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    tmdb_show(&server).await;
    let lib = library(&server).await;
    let (requester_id, requester) = lib
        .app
        .member("fan@example.com", &["requests:create"])
        .await;
    let (_, other) = lib
        .app
        .member("other@example.com", &["requests:create"])
        .await;
    let first = create_movie_request(&lib, &requester).await;

    // A second open request for the same title and library conflicts,
    // whoever asks, without naming the first requester.
    let (status, reply) = lib
        .app
        .as_user(
            &other,
            Method::POST,
            REQUESTS,
            Some(movie_request(&lib, lib.root)),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "request_already_open");
    assert!(!reply.to_string().contains(&requester_id), "{reply}");

    // The per-user limit for the library is one open request.
    db::settings::set_i64(&lib.app.state.db, "requests.max_open_per_user", 1)
        .await
        .unwrap();
    let (status, reply) = lib
        .app
        .as_user(
            &requester,
            Method::POST,
            REQUESTS,
            Some(json!({ "targetKind": "show", "tmdbId": 1001, "rootFolderId": lib.show_root })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "request_limit_reached");
    db::settings::set_i64(&lib.app.state.db, "requests.max_open_per_user", 20)
        .await
        .unwrap();

    // Once the title is in the library, a request for it conflicts.
    let (status, _) = lib
        .app
        .as_user(
            &requester,
            Method::POST,
            &format!("{REQUESTS}/{}/cancel", first["id"]),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, movie) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/movies",
            Some(json!({ "tmdbId": 603, "rootFolderId": lib.root, "qualityProfileIds": [lib.hd] })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{movie}");
    let (status, reply) = lib
        .app
        .as_user(
            &other,
            Method::POST,
            REQUESTS,
            Some(movie_request(&lib, lib.root)),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "already_in_library");
}

#[tokio::test]
async fn creation_validates_the_target_the_root_folder_and_the_profile() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let (_, requester) = lib
        .app
        .member("fan@example.com", &["requests:create"])
        .await;
    let cases: Vec<(Value, &str)> = vec![
        (
            json!({ "targetKind": "episode", "tmdbId": 603, "rootFolderId": lib.root }),
            "targetKind",
        ),
        (
            json!({ "targetKind": "movie", "rootFolderId": lib.root }),
            "tmdbId",
        ),
        (
            json!({ "targetKind": "movie", "tmdbId": 603, "tvdbId": 12, "rootFolderId": lib.root }),
            "tvdbId",
        ),
        (
            json!({ "targetKind": "show", "rootFolderId": lib.root }),
            "tmdbId",
        ),
        (movie_request(&lib, 9999), "rootFolderId"),
        (
            json!({ "targetKind": "movie", "tmdbId": 603, "rootFolderId": lib.root, "qualityProfileId": 9999 }),
            "qualityProfileId",
        ),
        (
            json!({ "targetKind": "movie", "tmdbId": 603, "rootFolderId": lib.root, "qualityProfileId": lib.show_any }),
            "qualityProfileId",
        ),
    ];
    for (body, field) in cases {
        let (status, reply) = lib
            .app
            .as_user(&requester, Method::POST, REQUESTS, Some(body))
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{field}: {reply}");
        assert_eq!(reply["errors"][0]["field"], field, "{reply}");
    }
    // Nothing was created.
    let (_, mine) = lib
        .app
        .as_user(&requester, Method::GET, "/api/v1/me/requests", None)
        .await;
    assert_eq!(mine.as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn creation_refuses_a_root_folder_of_the_other_kind() {
    let server = MockServer::start().await;
    let lib = library(&server).await;
    let (_, requester) = lib
        .app
        .member("fan@example.com", &["requests:create"])
        .await;
    for (field, body) in [
        (
            "rootFolderId",
            json!({
                "targetKind": "movie",
                "tmdbId": 603,
                "rootFolderId": lib.show_root,
                "qualityProfileId": lib.hd,
            }),
        ),
        (
            "rootFolderId",
            json!({
                "targetKind": "show",
                "tmdbId": 1001,
                "rootFolderId": lib.root,
                "qualityProfileId": lib.show_any,
            }),
        ),
    ] {
        let (status, reply) = lib
            .app
            .as_user(&requester, Method::POST, REQUESTS, Some(body))
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
        assert_eq!(reply["errors"][0]["field"], field);
    }
    let (_, mine) = lib
        .app
        .as_user(&requester, Method::GET, "/api/v1/me/requests", None)
        .await;
    assert!(mine.as_array().unwrap().is_empty());
}

#[tokio::test]
async fn approval_fails_when_the_requested_root_folder_changed_kind() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let (_, requester) = lib
        .app
        .member("fan@example.com", &["requests:create"])
        .await;
    let (_, approver) = lib
        .app
        .member("boss@example.com", &["requests:approve", "library:add"])
        .await;
    let created = create_movie_request(&lib, &requester).await;
    let id = created["id"].as_i64().unwrap();
    let root = db::root_folders::find(&lib.app.state.db, lib.root as i32)
        .await
        .unwrap()
        .unwrap();
    let mut row: db::entities::root_folders::ActiveModel = root.into();
    row.media_kind = Set("show".into());
    row.update(&lib.app.state.db).await.unwrap();

    let (status, failed) = lib
        .app
        .as_user(
            &approver,
            Method::POST,
            &format!("{REQUESTS}/{id}/approve"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{failed}");
    assert_eq!(failed["state"], "failed");
    let reason = failed["failureReason"].as_str().unwrap();
    assert!(
        reason.contains("rootFolderId must be the id of a movie root folder"),
        "{failed}"
    );
    assert!(
        db::movies::list(&lib.app.state.db)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(lib.app.audit("request.failed").await.len(), 1);
    assert_eq!(lib.app.audit("request.fulfilled").await.len(), 0);
}

#[tokio::test]
async fn a_scoped_requester_cannot_create_see_or_act_in_another_library() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let (_, scoped) = lib
        .app
        .scoped_member(
            "kidfan@example.com",
            &["requests:create"],
            json!([lib.default_lib]),
        )
        .await;
    let (_, scoped_approver) = lib
        .app
        .scoped_member(
            "kidboss@example.com",
            &["requests:approve", "library:add"],
            json!([lib.kids_lib]),
        )
        .await;
    let (_, requester) = lib
        .app
        .member("fan@example.com", &["requests:create"])
        .await;

    // Creating into the Kids library is a 404 for the Default-scoped user.
    let (status, _) = lib
        .app
        .as_user(
            &scoped,
            Method::POST,
            REQUESTS,
            Some(movie_request(&lib, lib.kids_root)),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let created = create_movie_request(&lib, &requester).await;
    // The Kids-scoped approver's inbox is empty and the detail is a 404.
    let (status, inbox) = lib
        .app
        .as_user(&scoped_approver, Method::GET, REQUESTS, None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(inbox.as_array().unwrap().len(), 0);
    let (status, _) = lib
        .app
        .as_user(
            &scoped_approver,
            Method::GET,
            &format!("{REQUESTS}/{}", created["id"]),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = lib
        .app
        .as_user(
            &scoped_approver,
            Method::POST,
            &format!("{REQUESTS}/{}/approve", created["id"]),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_requester_lookup_needs_no_library_add() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/search/movie"))
        .respond_with(json_body(SEARCH, 200))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/3/search/tv"))
        .respond_with(json_body(TV_SEARCH, 200))
        .mount(&server)
        .await;
    let lib = library(&server).await;
    let (_, requester) = lib
        .app
        .member("fan@example.com", &["requests:create"])
        .await;
    let (_, reader) = lib.app.member("read@example.com", &["library:read"]).await;

    let (status, reply) = lib
        .app
        .as_user(
            &requester,
            Method::GET,
            &format!("{REQUESTS}/lookup?targetKind=movie&term=the%20matrix"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let movies = reply.as_array().unwrap();
    assert_eq!(movies[0]["targetKind"], "movie");
    assert_eq!(movies[0]["tmdbId"], 603);
    assert_eq!(movies[0]["title"], "The Matrix");
    assert_eq!(movies[0]["year"], 1999);

    let (status, reply) = lib
        .app
        .as_user(
            &requester,
            Method::GET,
            &format!("{REQUESTS}/lookup?targetKind=show&term=test"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let shows = reply.as_array().unwrap();
    assert_eq!(shows[0]["targetKind"], "show");
    assert_eq!(shows[0]["tmdbId"], 1001);
    assert_eq!(shows[0]["firstAirDate"], "2020-01-01");

    let (status, _) = lib
        .app
        .as_user(
            &reader,
            Method::GET,
            &format!("{REQUESTS}/lookup?targetKind=movie&term=x"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, reply) = lib
        .app
        .as_user(
            &requester,
            Method::GET,
            &format!("{REQUESTS}/lookup?targetKind=episode&term=x"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["errors"][0]["field"], "targetKind");
}

#[tokio::test]
async fn request_options_need_only_requests_create_and_stay_in_the_callers_libraries() {
    let server = MockServer::start().await;
    let lib = library(&server).await;
    let (_, scoped) = lib
        .app
        .scoped_member(
            "kidfan@example.com",
            &["requests:create"],
            json!([lib.default_lib]),
        )
        .await;
    let (_, reader) = lib.app.member("read@example.com", &["library:read"]).await;

    let (status, reply) = lib
        .app
        .as_user(&scoped, Method::GET, &format!("{REQUESTS}/options"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let folders = reply["rootFolders"].as_array().unwrap();
    assert_eq!(folders.len(), 2, "{reply}");
    let movie = folders
        .iter()
        .find(|folder| folder["id"].as_i64() == Some(lib.root))
        .unwrap();
    assert_eq!(movie["libraryId"].as_i64(), Some(lib.default_lib));
    assert_eq!(movie["mediaKind"], "movie");
    assert_eq!(movie["accessible"], true);
    assert_eq!(movie["path"], lib.root_path.as_str());
    let show = folders
        .iter()
        .find(|folder| folder["id"].as_i64() == Some(lib.show_root))
        .unwrap();
    assert_eq!(show["mediaKind"], "show");
    assert!(!folders.iter().any(|folder| folder["id"] == lib.kids_root));

    let profiles = reply["qualityProfiles"].as_array().unwrap();
    assert!(
        profiles
            .iter()
            .any(|profile| profile["id"].as_i64() == Some(lib.uhd)
                && profile["mediaKind"] == "movie"),
        "{reply}"
    );
    assert!(
        profiles
            .iter()
            .any(|profile| profile["id"].as_i64() == Some(lib.show_any)
                && profile["mediaKind"] == "show"),
        "{reply}"
    );

    let (status, _) = lib
        .app
        .as_user(&reader, Method::GET, &format!("{REQUESTS}/options"), None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn approval_links_a_title_that_entered_the_library_meanwhile() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let (_, requester) = lib
        .app
        .member("fan@example.com", &["requests:create"])
        .await;
    let (_, approver) = lib
        .app
        .member("boss@example.com", &["requests:approve", "library:add"])
        .await;
    let created = create_movie_request(&lib, &requester).await;
    // The title arrives through the direct add in the meantime.
    let (status, movie) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/movies",
            Some(json!({ "tmdbId": 603, "rootFolderId": lib.root, "qualityProfileIds": [lib.hd] })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{movie}");

    let (status, fulfilled) = lib
        .app
        .as_user(
            &approver,
            Method::POST,
            &format!("{REQUESTS}/{}/approve", created["id"]),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{fulfilled}");
    assert_eq!(fulfilled["state"], "fulfilled");
    assert_eq!(fulfilled["movieId"], movie["id"]);
    let (_, movies) = lib.app.owner(Method::GET, "/api/v1/movies", None).await;
    assert_eq!(movies.as_array().unwrap().len(), 1);
    let rows = lib.app.audit("request.fulfilled").await;
    assert_eq!(rows[0]["data"]["alreadyInLibrary"], true);
}

#[tokio::test]
async fn approval_fulfils_a_show_request_with_both_provider_ids() {
    let server = MockServer::start().await;
    tmdb_show(&server).await;
    let lib = library(&server).await;
    let (_, requester) = lib
        .app
        .member("fan@example.com", &["requests:create"])
        .await;
    let (_, approver) = lib
        .app
        .member("boss@example.com", &["requests:approve", "library:add"])
        .await;
    let (status, created) = lib
        .app
        .as_user(
            &requester,
            Method::POST,
            REQUESTS,
            Some(json!({
                "targetKind": "show",
                "tmdbId": 1001,
                "rootFolderId": lib.show_root,
                "qualityProfileId": lib.show_any,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["title"], "Test Show");
    assert_eq!(created["year"], 2020);
    assert_eq!(created["tvdbId"], 2001);

    let (status, fulfilled) = lib
        .app
        .as_user(
            &approver,
            Method::POST,
            &format!("{REQUESTS}/{}/approve", created["id"]),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{fulfilled}");
    assert_eq!(fulfilled["state"], "fulfilled");
    let show_id = fulfilled["showId"].as_i64().unwrap();
    let (status, show) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/shows/{show_id}"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(show["tvdbId"], 2001);
    assert_eq!(show["profiles"][0]["qualityProfileId"], lib.show_any);
    // Fulfilment adds the show exactly as `POST /shows` does by default:
    // the folder from the naming settings (the Sonarr default template is
    // just the title) and episode files in season folders.
    assert_eq!(show["folderName"], "Test Show");
    assert_eq!(show["seasonFolder"], true);
    let library_id = db::libraries::default_id(&lib.app.state.db)
        .await
        .unwrap()
        .unwrap();
    let events = db::events::list(&lib.app.state.db).await.unwrap();
    let added = events
        .iter()
        .find(|event| event.kind == "show.added")
        .expect("show.added event from request fulfilment");
    assert_eq!(added.payload["showId"], json!(show_id));
    assert_eq!(added.payload["tmdbId"], json!(1001));
    assert_eq!(added.payload["tvdbId"], json!(2001));
    assert_eq!(added.payload["rootFolderId"], json!(lib.show_root));
    assert_eq!(added.payload["libraryId"], json!(library_id));
    assert_eq!(added.dedupe_key, Some(format!("show:{show_id}")));
}

#[tokio::test]
async fn approval_fulfils_a_show_request_with_the_proposed_anime_type() {
    let server = MockServer::start().await;
    tmdb_anime_show(&server).await;
    let lib = library(&server).await;
    let (_, requester) = lib
        .app
        .member("anime-fan@example.com", &["requests:create"])
        .await;
    let (_, approver) = lib
        .app
        .member(
            "anime-boss@example.com",
            &["requests:approve", "library:add"],
        )
        .await;
    let (status, created) = lib
        .app
        .as_user(
            &requester,
            Method::POST,
            REQUESTS,
            Some(json!({
                "targetKind": "show",
                "tmdbId": 1003,
                "rootFolderId": lib.show_root,
                "qualityProfileId": lib.show_any,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");

    let (status, fulfilled) = lib
        .app
        .as_user(
            &approver,
            Method::POST,
            &format!("{REQUESTS}/{}/approve", created["id"]),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{fulfilled}");
    assert_eq!(fulfilled["state"], "fulfilled");
    let show_id = fulfilled["showId"].as_i64().unwrap();
    let (status, show) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/shows/{show_id}"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(show["seriesType"], "anime");
}

#[tokio::test]
async fn approval_fails_when_another_show_uses_the_folder() {
    let server = MockServer::start().await;
    tmdb_show(&server).await;
    let mut tv_1002: Value = serde_json::from_str(TV).unwrap();
    tv_1002["id"] = json!(1002);
    tv_1002["name"] = json!("Test Show");
    tv_1002["original_name"] = json!("Test Show");
    tv_1002["external_ids"]["tvdb_id"] = json!(2002);
    Mock::given(method("GET"))
        .and(path("/3/tv/1002"))
        .respond_with(json_body(&tv_1002.to_string(), 200))
        .mount(&server)
        .await;
    for (season, body) in [
        ("/3/tv/1002/season/1", TV_S1),
        ("/3/tv/1002/season/2", TV_S2),
    ] {
        Mock::given(method("GET"))
            .and(path(season))
            .respond_with(json_body(body, 200))
            .mount(&server)
            .await;
    }
    let lib = library(&server).await;
    let (status, first) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/shows",
            Some(json!({ "tmdbId": 1001, "rootFolderId": lib.show_root })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{first}");
    assert_eq!(first["folderName"], "Test Show");
    let (_, requester) = lib
        .app
        .member("fan@example.com", &["requests:create"])
        .await;
    let (_, approver) = lib
        .app
        .member("boss@example.com", &["requests:approve", "library:add"])
        .await;
    let (status, created) = lib
        .app
        .as_user(
            &requester,
            Method::POST,
            REQUESTS,
            Some(json!({
                "targetKind": "show",
                "tmdbId": 1002,
                "rootFolderId": lib.show_root,
                "qualityProfileId": lib.show_any,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["title"], "Test Show");
    let (status, failed) = lib
        .app
        .as_user(
            &approver,
            Method::POST,
            &format!("{REQUESTS}/{}/approve", created["id"]),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{failed}");
    assert_eq!(failed["state"], "failed");
    let reason = failed["failureReason"].as_str().unwrap_or_default();
    assert!(
        reason.contains(
            "another show or movie in this root folder has the same or a nested folder name"
        ),
        "{reason}"
    );
    assert_eq!(db::shows::list(&lib.app.state.db).await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_show_request_by_tvdb_id_snapshots_both_ids_and_a_mismatched_pair_is_refused() {
    let server = MockServer::start().await;
    tmdb_show(&server).await;
    Mock::given(method("GET"))
        .and(path("/3/find/2001"))
        .respond_with(json_body(FIND_TV, 200))
        .mount(&server)
        .await;
    let lib = library(&server).await;
    let (_, requester) = lib
        .app
        .member("fan@example.com", &["requests:create"])
        .await;

    // Both ids supplied, but they name different shows: refused, and
    // nothing is created under a mismatched pair.
    let (status, reply) = lib
        .app
        .as_user(
            &requester,
            Method::POST,
            REQUESTS,
            Some(json!({
                "targetKind": "show",
                "tmdbId": 1001,
                "tvdbId": 9999,
                "rootFolderId": lib.show_root,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["errors"][0]["field"], "tvdbId", "{reply}");

    // By TVDB id alone, the snapshot still carries both provider ids.
    let (status, created) = lib
        .app
        .as_user(
            &requester,
            Method::POST,
            REQUESTS,
            Some(json!({
                "targetKind": "show",
                "tvdbId": 2001,
                "rootFolderId": lib.show_root,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["title"], "Test Show");
    assert_eq!(created["tmdbId"], 1001);
    assert_eq!(created["tvdbId"], 2001);
}

#[tokio::test]
async fn a_deleted_chosen_profile_falls_back_to_the_add_defaults_at_fulfilment() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let (_, requester) = lib
        .app
        .member("fan@example.com", &["requests:create"])
        .await;
    let (_, approver) = lib
        .app
        .member("boss@example.com", &["requests:approve", "library:add"])
        .await;
    let created = create_movie_request(&lib, &requester).await;
    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("/api/v1/quality-profiles/{}", lib.uhd),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");

    let (status, fulfilled) = lib
        .app
        .as_user(
            &approver,
            Method::POST,
            &format!("{REQUESTS}/{}/approve", created["id"]),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{fulfilled}");
    assert_eq!(fulfilled["state"], "fulfilled");
    // The request keeps the chosen name; the movie got a default profile.
    assert_eq!(fulfilled["qualityProfileName"], "Ultra-HD");
    assert_eq!(fulfilled["qualityProfileId"], Value::Null);
    let (status, movie) = lib
        .app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{}", fulfilled["movieId"]),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_ne!(movie["profiles"][0]["qualityProfileId"], lib.uhd);
    let rows = lib.app.audit("request.fulfilled").await;
    assert_eq!(rows[0]["data"]["profileFallback"], true);
    assert_eq!(rows[0]["data"]["chosenQualityProfileName"], "Ultra-HD");
}

#[tokio::test]
async fn each_request_transition_notifies_subscribed_targets_but_never_arr_kinds() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    tmdb_show(&server).await;
    let lib = library(&server).await;
    let hook = MockServer::start().await;
    let arr_hook = MockServer::start().await;
    for mock_server in [&hook, &arr_hook] {
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200))
            .mount(mock_server)
            .await;
    }
    let events = [
        "request_created",
        "request_approved",
        "request_denied",
        "request_fulfilled",
    ];
    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/settings/notifications",
            Some(json!({
                "name": "Generic",
                "kind": "webhook",
                "url": format!("{}/hook", hook.uri()),
                "events": events,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    // An arr-kind target cannot select the request events at all: they
    // have no arr payload shape, so storing them would silently drop
    // every delivery.
    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/settings/notifications",
            Some(json!({
                "name": "ArrShaped",
                "kind": "radarr_webhook",
                "url": format!("{}/hook", arr_hook.uri()),
                "events": events,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["errors"][0]["field"], "events", "{reply}");
    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/settings/notifications",
            Some(json!({
                "name": "ArrShaped",
                "kind": "radarr_webhook",
                "url": format!("{}/hook", arr_hook.uri()),
                "events": ["grabbed", "imported"],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    let (_, requester) = lib
        .app
        .member("fan@example.com", &["requests:create"])
        .await;
    let (_, approver) = lib
        .app
        .member("boss@example.com", &["requests:approve", "library:add"])
        .await;

    // create -> approve -> fulfil: one notification per transition.
    let created = create_movie_request(&lib, &requester).await;
    assert_eq!(api::notifications::deliver_pending(&lib.app.state).await, 1);
    let (status, fulfilled) = lib
        .app
        .as_user(
            &approver,
            Method::POST,
            &format!("{REQUESTS}/{}/approve", created["id"]),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{fulfilled}");
    assert_eq!(api::notifications::deliver_pending(&lib.app.state).await, 2);

    // A denied request notifies its creation and its denial.
    let (status, show_request) = lib
        .app
        .as_user(
            &requester,
            Method::POST,
            REQUESTS,
            Some(json!({ "targetKind": "show", "tmdbId": 1001, "rootFolderId": lib.show_root })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{show_request}");
    let (status, _) = lib
        .app
        .as_user(
            &approver,
            Method::POST,
            &format!("{REQUESTS}/{}/deny", show_request["id"]),
            Some(json!({})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(api::notifications::deliver_pending(&lib.app.state).await, 2);

    let mut seen: Vec<String> = hook
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|request| {
            request.body_json::<Value>().unwrap()["event"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    seen.sort();
    assert_eq!(
        seen,
        [
            "request_approved",
            "request_created",
            "request_created",
            "request_denied",
            "request_fulfilled",
        ]
    );
    assert_eq!(arr_hook.received_requests().await.unwrap().len(), 0);
}

/// One open SSE response, parsed into (event, data) pairs.
struct SseStream {
    body: BodyDataStream,
    buffer: String,
}

impl SseStream {
    fn new(body: Body) -> Self {
        Self {
            body: body.into_data_stream(),
            buffer: String::new(),
        }
    }

    async fn next_event(&mut self) -> Option<(String, Value)> {
        loop {
            while let Some(split) = self.buffer.find("\n\n") {
                let raw = self.buffer[..split].to_owned();
                self.buffer.drain(..split + 2);
                let mut name = None;
                let mut data = Vec::new();
                for line in raw.lines() {
                    if let Some(rest) = line.strip_prefix("event:") {
                        name = Some(rest.trim().to_owned());
                    } else if let Some(rest) = line.strip_prefix("data:") {
                        data.push(rest.trim_start().to_owned());
                    }
                }
                if let Some(name) = name {
                    let parsed = serde_json::from_str(&data.join("\n")).unwrap_or(Value::Null);
                    return Some((name, parsed));
                }
            }
            let chunk = self.body.next().await?.expect("valid SSE chunk");
            self.buffer
                .push_str(&std::str::from_utf8(&chunk).unwrap().replace("\r\n", "\n"));
        }
    }

    async fn expect_event(&mut self) -> (String, Value) {
        timeout(Duration::from_secs(5), self.next_event())
            .await
            .expect("timed out waiting for SSE event")
            .expect("SSE stream ended early")
    }

    async fn assert_no_event(&mut self) {
        if let Ok(Some((name, data))) = timeout(Duration::from_millis(200), self.next_event()).await
        {
            panic!("expected no SSE event, but got `{name}`: {data}");
        }
    }
}

#[tokio::test]
async fn request_updated_reaches_the_requester_and_the_library_approvers_only() {
    let server = MockServer::start().await;
    tmdb_movie(&server).await;
    let lib = library(&server).await;
    let (_, requester) = lib
        .app
        .member("fan@example.com", &["requests:create"])
        .await;
    let (_, approver) = lib
        .app
        .member("boss@example.com", &["requests:approve"])
        .await;
    let (_, outsider) = lib.app.member("peek@example.com", &["library:read"]).await;

    let open = |cookie: &str| {
        let router = lib.app.router.clone();
        let cookie = cookie.to_owned();
        async move {
            let request = Request::builder()
                .method(Method::GET)
                .uri("/api/v1/events")
                .header(header::HOST, HOST)
                .header(header::ORIGIN, ORIGIN)
                .header(header::COOKIE, cookie)
                .body(Body::empty())
                .unwrap();
            let response = router.oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            SseStream::new(response.into_body())
        }
    };
    let mut requester_stream = open(&requester).await;
    let mut approver_stream = open(&approver).await;
    let mut outsider_stream = open(&outsider).await;

    let created = create_movie_request(&lib, &requester).await;
    let (name, data) = requester_stream.expect_event().await;
    assert_eq!(name, "request.updated");
    assert_eq!(data, json!({ "id": created["id"], "state": "pending" }));
    let (name, data) = approver_stream.expect_event().await;
    assert_eq!(name, "request.updated");
    assert_eq!(data, json!({ "id": created["id"], "state": "pending" }));
    outsider_stream.assert_no_event().await;
}
