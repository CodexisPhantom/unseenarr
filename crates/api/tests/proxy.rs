use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};

use db::entities::{quality_profiles, role_permissions, roles, root_folders, user_roles};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tower::ServiceExt;
use tracing::instrument::WithSubscriber;
use tracing_subscriber::prelude::*;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use wiremock::matchers::{method, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const HOST: &str = "unseenarr.test";
const ORIGIN: &str = "http://unseenarr.test";
const PASSWORD: &str = "correct horse";

struct App {
    router: Router,
    state: AppState,
    owner: String,
    _dir: TempDir,
}

impl App {
    async fn new() -> Self {
        let (db, dir) = db::testing::temp_db().await;
        let state = AppState::new(db, "test secret", None).await.unwrap();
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

    fn build_request(
        method: Method,
        path: &str,
        cookie: Option<&str>,
        body: Option<Value>,
    ) -> Request<Body> {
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
        request.body(body).unwrap()
    }

    async fn reply(response: axum::response::Response) -> (StatusCode, Option<String>, Value) {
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

    async fn send(
        &self,
        method: Method,
        path: &str,
        cookie: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Option<String>, Value) {
        let request = Self::build_request(method, path, cookie, body);
        let response = self.router.clone().oneshot(request).await.unwrap();
        Self::reply(response).await
    }

    async fn send_traced<S>(
        &self,
        subscriber: S,
        method: Method,
        path: &str,
        cookie: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Option<String>, Value)
    where
        S: tracing::Subscriber + Send + Sync + 'static,
    {
        let request = Self::build_request(method, path, cookie, body);
        let response = self
            .router
            .clone()
            .oneshot(request)
            .with_subscriber(subscriber)
            .await
            .unwrap();
        Self::reply(response).await
    }

    async fn owner(&self, method: Method, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        let (status, _, body) = self.send(method, path, Some(&self.owner), body).await;
        (status, body)
    }

    /// A user who holds a new role with `permissions`. Returns the user's
    /// cookie and the role id.
    async fn member(&self, email: &str, permissions: &[&str]) -> (String, String, i32) {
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
        (user_id, cookie.unwrap(), role.id)
    }
}

const PROXIES: &str = "/api/v1/proxies";
const INDEXERS: &str = "/api/v1/indexers";
const CAPS: &str = include_str!("../../../fixtures/torznab/jackett_caps.xml");
const FEED: &str = include_str!("../../../fixtures/torznab/jackett_movie.xml");
const SECRET: &str = "hunter2-proxy-pass";

/// A proxy that answers a Torznab caps or movie request and records the
/// first line of every request it gets.
async fn indexer_proxy() -> (SocketAddr, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let log = log.clone();
            tokio::spawn(async move {
                let mut buffer = [0; 4096];
                let read = socket.read(&mut buffer).await.unwrap_or(0);
                let text = String::from_utf8_lossy(&buffer[..read]);
                let line = text.lines().next().unwrap_or_default().to_owned();
                let body = if line.contains("t=caps") { CAPS } else { FEED };
                log.lock().unwrap().push(line);
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/xml\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(reply.as_bytes()).await;
            });
        }
    });
    (addr, seen)
}

/// A SOCKS4 proxy that answers the Torznab caps and movie feed requests made
/// through it and records the tunnel target and request line.
async fn socks4_indexer_proxy() -> (SocketAddr, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let log = log.clone();
            tokio::spawn(async move {
                let mut header = [0u8; 8];
                if socket.read_exact(&mut header).await.is_err() {
                    return;
                }
                let port = u16::from_be_bytes([header[2], header[3]]);
                let ip = std::net::Ipv4Addr::new(header[4], header[5], header[6], header[7]);
                loop {
                    let mut byte = [0u8; 1];
                    if socket.read_exact(&mut byte).await.is_err() || byte[0] == 0 {
                        break;
                    }
                }
                log.lock().unwrap().push(format!("tunnel {ip}:{port}"));
                if socket
                    .write_all(&[0x00, 0x5a, 0x00, 0x00, 0, 0, 0, 0])
                    .await
                    .is_err()
                {
                    return;
                }
                let mut buffer = [0; 4096];
                let read = socket.read(&mut buffer).await.unwrap_or(0);
                let text = String::from_utf8_lossy(&buffer[..read]);
                let line = text.lines().next().unwrap_or_default().to_owned();
                let body = if line.contains("t=caps") { CAPS } else { FEED };
                log.lock().unwrap().push(line);
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/xml\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(reply.as_bytes()).await;
            });
        }
    });
    (addr, seen)
}

#[derive(Clone, Default)]
struct CaptureLayer {
    fields: Arc<Mutex<Vec<BTreeMap<String, String>>>>,
}

impl CaptureLayer {
    fn warnings(&self) -> Vec<String> {
        self.fields
            .lock()
            .unwrap()
            .iter()
            .map(|fields| {
                fields
                    .iter()
                    .map(|(key, value)| format!("{key}={value}"))
                    .collect::<Vec<_>>()
                    .join(" ")
            })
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
        if *event.metadata().level() != tracing::Level::WARN {
            return;
        }
        let mut visitor = FieldVisitor(BTreeMap::new());
        event.record(&mut visitor);
        self.fields.lock().unwrap().push(visitor.0);
    }
}

async fn create_proxy(app: &App, name: &str, url: &str, bypass_local: bool) -> Value {
    let (status, reply) = app
        .owner(
            Method::POST,
            PROXIES,
            Some(json!({ "name": name, "url": url, "bypassLocal": bypass_local })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    reply
}

async fn indexer(app: &App, url: &str, proxy_id: Option<i64>) -> i64 {
    let name = format!("Indexer at {url} with {proxy_id:?}");
    let body = json!({
        "name": name,
        "url": url,
        "apiKey": "key",
        "proxyId": proxy_id,
    });
    let (status, reply) = app.owner(Method::POST, INDEXERS, Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    reply["id"].as_i64().unwrap()
}

async fn test_indexer(app: &App, id: i64) -> (StatusCode, Value) {
    app.owner(Method::POST, &format!("{INDEXERS}/{id}/test"), None)
        .await
}

async fn seed_movie(app: &App) {
    let folder = root_folders::ActiveModel {
        path: Set("/movies-proxy-paged".into()),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    let profile = quality_profiles::Entity::find()
        .filter(quality_profiles::Column::MediaKind.eq("movie"))
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    db::movies::create(
        &app.state.db,
        db::movies::NewMovie {
            metadata: db::movies::Metadata {
                tmdb_id: 603,
                imdb_id: Some("tt0133093".into()),
                title: "The Matrix".into(),
                original_title: None,
                original_language: None,
                sort_title: "matrix".into(),
                year: 1999,
                overview: None,
                runtime: Some(136),
                status: "released".into(),
                in_cinemas: None,
                digital_release: Some("1999-03-31".into()),
                physical_release: None,
                poster_path: None,
                genres: Vec::new(),
            },
            collection_id: None,
            root_folder_id: folder.id,
            folder_name: "The Matrix (1999)".into(),
            monitored: true,
            minimum_availability: "released".into(),
        },
        &[profile.id],
        &[],
    )
    .await
    .unwrap();
}

async fn wait_for_history(app: &App, expected: u64) -> Vec<db::entities::indexer_history::Model> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let (rows, total) =
            db::indexer_history::list_page(&app.state.db, &Default::default(), 1, 100)
                .await
                .unwrap();
        if total >= expected {
            return rows;
        }
        if Instant::now() >= deadline {
            panic!("expected {expected} indexer history rows, got {total}: {rows:?}");
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn proxies_are_listed_created_updated_and_deleted_without_returning_credentials() {
    let app = App::new().await;
    let (status, reply) = app.owner(Method::GET, PROXIES, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(reply, json!([]));

    let url = format!("socks5://user:{SECRET}@proxy.example:1080");
    let created = create_proxy(&app, "Work", &url, false).await;
    let id = created["id"].as_i64().unwrap();
    assert_eq!(created["name"], "Work");
    assert_eq!(created["address"], "socks5h://proxy.example:1080");
    assert_eq!(created["hasCredentials"], true);
    assert_eq!(created["urlMustBeReentered"], false);
    assert_eq!(created["urlInvalid"], false);
    assert_eq!(created["bypassLocal"], false);
    assert_eq!(created["indexerCount"], 0);
    assert_eq!(created["overridden"], json!([]));
    assert!(!created.to_string().contains(SECRET));

    let stored = db::proxies::find(&app.state.db, id as i32)
        .await
        .unwrap()
        .unwrap();
    assert!(db::secret::is_ciphertext(&stored.url));
    assert!(!stored.url.contains(SECRET));
    assert_eq!(
        db::secret::decrypt(&app.state.secrets, &stored.url)
            .unwrap()
            .expose(),
        url
    );

    // A second proxy, with SOCKS4 and the default local bypass.
    let (status, reply) = app
        .owner(
            Method::POST,
            PROXIES,
            Some(json!({ "name": "Home", "url": "socks4://proxy.example:1080" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    assert_eq!(reply["address"], "socks4://proxy.example:1080");
    assert_eq!(reply["hasCredentials"], false);
    assert_eq!(reply["bypassLocal"], true);

    let (status, reply) = app
        .owner(
            Method::POST,
            PROXIES,
            Some(json!({ "name": "Work", "url": "http://proxy.example:3128" })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "name_taken");

    for (body, field) in [
        (json!({ "name": "Bad", "url": "ftp://proxy:21" }), "url"),
        (json!({ "name": "Bad", "url": "proxy" }), "url"),
        (
            json!({ "name": "Bad", "url": "http://169.254.169.254:3128" }),
            "url",
        ),
        (json!({ "name": " ", "url": "http://proxy:3128" }), "name"),
    ] {
        let (status, reply) = app.owner(Method::POST, PROXIES, Some(body)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
        assert_eq!(reply["errors"][0]["field"], field, "{reply}");
    }

    let (status, list) = app.owner(Method::GET, PROXIES, None).await;
    assert_eq!(status, StatusCode::OK);
    let names: Vec<_> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|proxy| proxy["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Home", "Work"]);

    // An update without a URL keeps the stored one.
    let path = format!("{PROXIES}/{id}");
    let (status, reply) = app
        .owner(
            Method::PATCH,
            &path,
            Some(json!({ "name": "Work 2", "bypassLocal": true })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["name"], "Work 2");
    assert_eq!(reply["bypassLocal"], true);
    assert_eq!(reply["address"], "socks5h://proxy.example:1080");
    assert_eq!(reply["hasCredentials"], true);
    assert!(!reply.to_string().contains(SECRET));
    assert_eq!(
        db::proxies::find(&app.state.db, id as i32)
            .await
            .unwrap()
            .unwrap()
            .url,
        stored.url
    );

    let new_url = format!("http://new:{SECRET}@proxy.example:3128");
    let (status, reply) = app
        .owner(Method::PATCH, &path, Some(json!({ "url": new_url })))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["address"], "http://proxy.example:3128");
    assert!(!reply.to_string().contains(SECRET));
    assert_eq!(
        db::secret::decrypt(
            &app.state.secrets,
            &db::proxies::find(&app.state.db, id as i32)
                .await
                .unwrap()
                .unwrap()
                .url
        )
        .unwrap()
        .expose(),
        new_url
    );

    let (status, reply) = app
        .owner(Method::PATCH, &path, Some(json!({ "url": "" })))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    let (status, reply) = app
        .owner(Method::PATCH, &path, Some(json!({ "name": "Home" })))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "name_taken");
    let (status, _) = app
        .owner(Method::PATCH, &format!("{PROXIES}/999"), Some(json!({})))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (_, log) = app
        .owner(
            Method::GET,
            "/api/v1/audit-log?action=setting.updated",
            None,
        )
        .await;
    let (_, proxy_log) = app.owner(Method::GET, "/api/v1/audit-log", None).await;
    assert!(!log.to_string().contains(SECRET));
    let text = proxy_log.to_string();
    assert!(text.contains("proxy.created"), "{text}");
    assert!(text.contains("proxy.updated"), "{text}");
    assert!(!text.contains(SECRET), "{text}");

    // Removing an unused proxy needs no body.
    let (status, _) = app.owner(Method::DELETE, &path, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = app.owner(Method::DELETE, &path, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_proxy_in_use_cannot_be_deleted_without_choosing_a_replacement() {
    let app = App::new().await;
    let first = create_proxy(&app, "First", "http://first.example:3128", true).await;
    let first_id = first["id"].as_i64().unwrap();
    let second = create_proxy(&app, "Second", "http://second.example:3128", true).await;
    let second_id = second["id"].as_i64().unwrap();
    let indexer_id = indexer(&app, "http://indexer.example/api", Some(first_id)).await;

    let path = format!("{PROXIES}/{first_id}");
    let (status, reply) = app.owner(Method::DELETE, &path, None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "proxy_in_use");
    assert!(
        reply["detail"].as_str().unwrap().contains("1 indexer"),
        "{reply}"
    );
    let (status, reply) = app.owner(Method::DELETE, &path, Some(json!({}))).await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "proxy_in_use");
    assert!(
        db::proxies::find(&app.state.db, first_id as i32)
            .await
            .unwrap()
            .is_some()
    );

    for replacement in [json!(999), json!(first_id)] {
        let (status, reply) = app
            .owner(
                Method::DELETE,
                &path,
                Some(json!({ "replacementProxyId": replacement })),
            )
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
        assert_eq!(reply["errors"][0]["field"], "replacementProxyId");
    }
    assert!(
        db::indexers::find(&app.state.db, indexer_id as i32)
            .await
            .unwrap()
            .unwrap()
            .model
            .proxy_id
            == Some(first_id as i32)
    );

    let (status, _) = app
        .owner(
            Method::DELETE,
            &path,
            Some(json!({ "replacementProxyId": second_id })),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(
        db::proxies::find(&app.state.db, first_id as i32)
            .await
            .unwrap()
            .is_none()
    );
    let (_, moved) = app
        .owner(Method::GET, &format!("{INDEXERS}/{indexer_id}"), None)
        .await;
    assert_eq!(moved["proxyId"], second_id);

    // Choosing no proxy clears the assignment explicitly.
    let (status, _) = app
        .owner(
            Method::DELETE,
            &format!("{PROXIES}/{second_id}"),
            Some(json!({ "replacementProxyId": null })),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, cleared) = app
        .owner(Method::GET, &format!("{INDEXERS}/{indexer_id}"), None)
        .await;
    assert!(cleared["proxyId"].is_null(), "{cleared}");
}

#[tokio::test]
async fn an_indexer_uses_only_its_assigned_proxy_and_never_falls_back() {
    let app = App::new().await;
    let (proxy_a, seen_a) = indexer_proxy().await;
    let (proxy_b, seen_b) = indexer_proxy().await;
    let first = create_proxy(&app, "A", &format!("http://user:{SECRET}@{proxy_a}"), true).await;
    let first_id = first["id"].as_i64().unwrap();
    let second = create_proxy(&app, "B", &format!("http://{proxy_b}"), true).await;
    let second_id = second["id"].as_i64().unwrap();

    // Each remote name only its proxy can resolve.
    let a = indexer(&app, "http://indexer-a.example/api", Some(first_id)).await;
    assert_eq!(test_indexer(&app, a).await.0, StatusCode::OK);
    {
        let seen = seen_a.lock().unwrap();
        assert!(!seen.is_empty());
        assert!(
            seen.iter()
                .all(|line| line.starts_with("GET http://indexer-a.example/api?")),
            "{seen:?}"
        );
    }
    assert!(seen_b.lock().unwrap().is_empty());

    let b = indexer(&app, "http://indexer-b.example/api", Some(second_id)).await;
    assert_eq!(test_indexer(&app, b).await.0, StatusCode::OK);
    {
        let seen = seen_b.lock().unwrap();
        assert!(!seen.is_empty());
        assert!(
            seen.iter()
                .all(|line| line.starts_with("GET http://indexer-b.example/api?")),
            "{seen:?}"
        );
    }
    let seen_a_count = seen_a.lock().unwrap().len();
    assert!(
        seen_a
            .lock()
            .unwrap()
            .iter()
            .all(|line| line.contains("indexer-a.example"))
    );

    // No proxy chosen: a direct request that cannot use either proxy.
    let direct = indexer(&app, "http://indexer-c.example/api", None).await;
    assert_eq!(test_indexer(&app, direct).await.0, StatusCode::BAD_GATEWAY);
    assert_eq!(seen_a.lock().unwrap().len(), seen_a_count);
    assert!(!seen_b.lock().unwrap().is_empty());
    assert!(
        seen_b
            .lock()
            .unwrap()
            .iter()
            .all(|line| line.contains("indexer-b.example"))
    );

    // A local address bypasses the proxy when the switch is on.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .respond_with(ResponseTemplate::new(200).set_body_string(CAPS))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("t", "movie"))
        .respond_with(ResponseTemplate::new(200).set_body_string(FEED))
        .mount(&server)
        .await;
    let local = indexer(&app, &server.uri(), Some(first_id)).await;
    assert_eq!(test_indexer(&app, local).await.0, StatusCode::OK);
    assert_eq!(seen_a.lock().unwrap().len(), seen_a_count);
    let server_requests = server.received_requests().await.unwrap().len();
    assert_eq!(server_requests, 2);

    // With the bypass off the same address goes through the proxy.
    let (status, reply) = app
        .owner(
            Method::PATCH,
            &format!("{PROXIES}/{first_id}"),
            Some(json!({ "bypassLocal": false })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(test_indexer(&app, local).await.0, StatusCode::OK);
    assert!(seen_a.lock().unwrap().len() > seen_a_count);
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}

#[tokio::test]
async fn a_proxy_that_cannot_be_used_stops_its_indexers_instead_of_going_direct() {
    let app = App::new().await;
    let server = MockServer::start().await;

    // A row encrypted with another key cannot be read.
    let other_secret = db::secret::SecretKey::derive("another secret");
    let unreadable = db::proxies::create(
        &app.state.db,
        db::proxies::Values {
            name: "Unreadable".into(),
            url: db::secret::encrypt(
                &other_secret,
                &db::secret::Secret::new("http://proxy.example:3128"),
            ),
            bypass_local: false,
        },
    )
    .await
    .unwrap();
    let first = indexer(&app, &server.uri(), Some(unreadable.id.into())).await;
    let (status, reply) = test_indexer(&app, first).await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "proxy_unreadable");
    assert!(server.received_requests().await.unwrap().is_empty());
    let (_, list) = app.owner(Method::GET, PROXIES, None).await;
    assert_eq!(list[0]["urlMustBeReentered"], true);
    assert_eq!(list[0]["urlInvalid"], false);
    assert!(list[0]["address"].is_null());

    // A readable row whose stored URL is not a valid proxy.
    let invalid = db::proxies::create(
        &app.state.db,
        db::proxies::Values {
            name: "Invalid".into(),
            url: db::secret::encrypt(
                &app.state.secrets,
                &db::secret::Secret::new("ftp://proxy:21"),
            ),
            bypass_local: false,
        },
    )
    .await
    .unwrap();
    let second = indexer(&app, &server.uri(), Some(invalid.id.into())).await;
    let (status, reply) = test_indexer(&app, second).await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "proxy_invalid");
    assert!(server.received_requests().await.unwrap().is_empty());
    let (_, list) = app.owner(Method::GET, PROXIES, None).await;
    let invalid_row = list
        .as_array()
        .unwrap()
        .iter()
        .find(|proxy| proxy["name"] == "Invalid")
        .expect("the invalid proxy");
    assert_eq!(invalid_row["urlMustBeReentered"], false);
    assert_eq!(invalid_row["urlInvalid"], true);
    assert!(invalid_row["address"].is_null());

    // A dead proxy fails the request; the local indexer is not contacted.
    let dead = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_addr = dead.local_addr().unwrap();
    drop(dead);
    let dead_proxy = create_proxy(&app, "Dead", &format!("http://{dead_addr}"), false).await;
    let dead_id = dead_proxy["id"].as_i64().unwrap();
    let third = indexer(&app, &server.uri(), Some(dead_id)).await;
    let (status, reply) = test_indexer(&app, third).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{reply}");
    assert_eq!(reply["code"], "indexer_unavailable");
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn the_proxy_test_sends_one_request_through_the_selected_proxy() {
    let app = App::new().await;
    let target = json!({ "url": "http://indexer.example/api?t=caps" });
    let (proxy, seen) = indexer_proxy().await;
    let created = create_proxy(&app, "Test", &format!("http://user:{SECRET}@{proxy}"), true).await;
    let id = created["id"].as_i64().unwrap();
    let path = format!("{PROXIES}/{id}/test");

    let (status, reply) = app.owner(Method::POST, &path, Some(target.clone())).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["status"], 200);
    assert_eq!(
        seen.lock().unwrap().as_slice(),
        ["GET http://indexer.example/api?t=caps HTTP/1.1"]
    );

    let (status, _) = app
        .owner(Method::POST, &path, Some(json!({ "url": "ftp://x" })))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, _) = app
        .owner(
            Method::POST,
            &format!("{PROXIES}/999/test"),
            Some(json!({})),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // A proxy that is not listening is a 502 that names the failure and
    // never leaks its credentials.
    let dead = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_addr = dead.local_addr().unwrap();
    drop(dead);
    let dead_proxy = create_proxy(
        &app,
        "Dead",
        &format!("http://user:{SECRET}@{dead_addr}"),
        true,
    )
    .await;
    let dead_id = dead_proxy["id"].as_i64().unwrap();
    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("{PROXIES}/{dead_id}/test"),
            Some(json!({ "url": "http://indexer.example/" })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{reply}");
    assert_eq!(reply["code"], "proxy_unavailable");
    assert!(!reply.to_string().contains(SECRET));
}

#[tokio::test]
async fn reading_needs_settings_read_and_changing_needs_settings_manage() {
    let app = App::new().await;
    let created = create_proxy(&app, "Work", "http://proxy.example:3128", true).await;
    let id = created["id"].as_i64().unwrap();
    let (_, reader, _) = app.member("reader@example.com", &["settings:read"]).await;
    let (status, _, _) = app.send(Method::GET, PROXIES, Some(&reader), None).await;
    assert_eq!(status, StatusCode::OK);
    for (method, path, payload) in [
        (
            Method::POST,
            PROXIES.to_owned(),
            json!({ "name": "New", "url": "http://new.example:3128" }),
        ),
        (
            Method::PATCH,
            format!("{PROXIES}/{id}"),
            json!({ "name": "Renamed" }),
        ),
        (Method::DELETE, format!("{PROXIES}/{id}"), json!({})),
        (Method::POST, format!("{PROXIES}/{id}/test"), json!({})),
    ] {
        let (status, _, reply) = app.send(method, &path, Some(&reader), Some(payload)).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(reply["requiredPermission"], "settings:manage");
    }

    // Assigning a proxy needs indexers:manage, not settings:manage.
    let indexer_id = indexer(&app, "http://indexer.example/api", None).await;
    let (_, indexer_manager, _) = app
        .member("manager@example.com", &["indexers:manage"])
        .await;
    let (status, _, reply) = app
        .send(
            Method::PATCH,
            &format!("{INDEXERS}/{indexer_id}"),
            Some(&indexer_manager),
            Some(json!({ "proxyId": id })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["proxyId"], id);
}

#[tokio::test]
async fn an_environment_proxy_updates_default_and_routes_indexers() {
    let app = App::new().await;
    let (first, seen_first) = indexer_proxy().await;
    let environment = db::settings::Overrides::from_vars([
        (
            "UNSEENARR_SETTING_PROXY_URL".to_owned(),
            format!("http://user:{SECRET}@{first}"),
        ),
        (
            "UNSEENARR_SETTING_PROXY_BYPASS_LOCAL".to_owned(),
            "false".to_owned(),
        ),
    ]);
    db::proxies::apply_environment(&app.state.db, &app.state.secrets, &environment)
        .await
        .unwrap();
    let (status, list) = app.owner(Method::GET, PROXIES, None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list.as_array().unwrap().len(), 1);
    let id = list[0]["id"].as_i64().unwrap();
    assert_eq!(list[0]["name"], "Default");
    assert_eq!(list[0]["address"], format!("http://{first}"));
    assert_eq!(list[0]["hasCredentials"], true);
    assert_eq!(list[0]["bypassLocal"], false);
    assert!(!list.to_string().contains(SECRET));

    let indexer_id = indexer(&app, "http://indexer.example/api", Some(id)).await;
    assert_eq!(test_indexer(&app, indexer_id).await.0, StatusCode::OK);
    assert!(!seen_first.lock().unwrap().is_empty());
    let first_count = seen_first.lock().unwrap().len();

    // A new environment URL replaces the Default URL; the stale one is not
    // used and the existing indexer keeps its assignment.
    let (second, seen_second) = indexer_proxy().await;
    let replacement = db::settings::Overrides::from_vars([(
        "UNSEENARR_SETTING_PROXY_URL".to_owned(),
        format!("http://{second}"),
    )]);
    db::proxies::apply_environment(&app.state.db, &app.state.secrets, &replacement)
        .await
        .unwrap();
    let (status, updated) = app.owner(Method::GET, PROXIES, None).await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated.as_array().unwrap().len(), 1);
    assert_eq!(updated[0]["id"], id);
    assert_eq!(updated[0]["address"], format!("http://{second}"));
    assert_eq!(test_indexer(&app, indexer_id).await.0, StatusCode::OK);
    assert!(!seen_second.lock().unwrap().is_empty());
    assert_eq!(seen_first.lock().unwrap().len(), first_count);

    // An invalid environment URL fails the indexer instead of going direct.
    let invalid = db::settings::Overrides::from_vars([(
        "UNSEENARR_SETTING_PROXY_URL".to_owned(),
        "ftp://bad-proxy:21".to_owned(),
    )]);
    db::proxies::apply_environment(&app.state.db, &app.state.secrets, &invalid)
        .await
        .unwrap();
    let (status, reply) = test_indexer(&app, indexer_id).await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "proxy_invalid");
}

#[tokio::test]
async fn paged_rss_requests_use_the_proxy_and_history_stores_no_proxy_credentials() {
    let app = App::new().await;
    seed_movie(&app).await;
    let (proxy_addr, seen) = indexer_proxy().await;
    let proxy = create_proxy(
        &app,
        "Paged",
        &format!("http://user:{SECRET}@{proxy_addr}"),
        false,
    )
    .await;
    let proxy_id = proxy["id"].as_i64().unwrap();
    let indexer_id = indexer(&app, "http://indexer.example/api", Some(proxy_id)).await;
    db::indexers::set_rss_last_seen(&app.state.db, indexer_id as i32, "missing", None)
        .await
        .unwrap();

    api::rss::run(&app.state).await.unwrap();

    let lines = seen.lock().unwrap().clone();
    let movie_lines: Vec<_> = lines
        .iter()
        .filter(|line| line.contains("t=movie"))
        .collect();
    assert_eq!(movie_lines.len(), 2, "{lines:?}");
    assert!(
        movie_lines.iter().all(|line| line.contains("limit=100")),
        "{lines:?}"
    );
    assert!(
        movie_lines.iter().any(|line| line.contains("offset=3")),
        "{lines:?}"
    );

    let rows = wait_for_history(&app, 3).await;
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert_eq!(rows.iter().filter(|row| row.kind == "rss").count(), 2);
    assert_eq!(rows.iter().filter(|row| row.kind == "caps").count(), 1);
    for row in rows.iter().filter(|row| row.kind == "rss") {
        assert_eq!(row.indexer_id, Some(indexer_id as i32));
        assert_eq!(row.source, "rss");
        assert_eq!(row.outcome, "ok");
    }
    let (status, history) = app
        .owner(Method::GET, "/api/v1/indexers/history", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{history}");
    let text = history.to_string();
    assert!(!text.contains(SECRET), "{text}");
    assert!(!text.contains(&proxy_addr.to_string()), "{text}");
    for row in &rows {
        let stored = format!("{row:?}");
        assert!(!stored.contains(SECRET), "{stored}");
    }
}

#[tokio::test]
async fn environment_managed_default_proxy_fields_are_read_only() {
    let mut app = App::new().await;
    let environment = db::settings::Overrides::from_vars([
        (
            "UNSEENARR_SETTING_PROXY_URL".to_owned(),
            "http://env.example:3128".to_owned(),
        ),
        (
            "UNSEENARR_SETTING_PROXY_BYPASS_LOCAL".to_owned(),
            "false".to_owned(),
        ),
    ]);
    db::proxies::apply_environment(&app.state.db, &app.state.secrets, &environment)
        .await
        .unwrap();
    app.state.settings_overrides = environment;
    app.router = router(app.state.clone());

    let (status, list) = app.owner(Method::GET, PROXIES, None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let default = &list[0];
    assert_eq!(default["name"], "Default");
    assert_eq!(default["overridden"], json!(["url", "bypassLocal"]));
    assert_eq!(default["urlInvalid"], false);
    let id = default["id"].as_i64().unwrap();
    let path = format!("{PROXIES}/{id}");

    for (patch, variable) in [
        (
            json!({ "url": "http://other.example:3128" }),
            "UNSEENARR_SETTING_PROXY_URL",
        ),
        (
            json!({ "bypassLocal": true }),
            "UNSEENARR_SETTING_PROXY_BYPASS_LOCAL",
        ),
        (json!({ "name": "Renamed" }), "UNSEENARR_SETTING_PROXY_URL"),
    ] {
        let (status, reply) = app.owner(Method::PATCH, &path, Some(patch.clone())).await;
        assert_eq!(status, StatusCode::CONFLICT, "{patch}: {reply}");
        assert_eq!(reply["code"], "setting_overridden");
        assert!(
            reply["detail"]
                .as_str()
                .unwrap_or_default()
                .contains(variable),
            "{reply}"
        );
    }

    // The same name after trimming is not a rename.
    let (status, reply) = app
        .owner(Method::PATCH, &path, Some(json!({ "name": " Default " })))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["name"], "Default");
    assert_eq!(reply["overridden"], json!(["url", "bypassLocal"]));

    let (status, reply) = app
        .owner(
            Method::DELETE,
            &path,
            Some(json!({ "replacementProxyId": null })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "setting_overridden");
    assert!(
        db::proxies::find(&app.state.db, id as i32)
            .await
            .unwrap()
            .is_some()
    );

    // Other proxies stay editable and deletable while the environment sets
    // the Default proxy.
    let other = create_proxy(&app, "Work", "http://work.example:3128", true).await;
    let other_id = other["id"].as_i64().unwrap();
    assert_eq!(other["overridden"], json!([]));
    let other_path = format!("{PROXIES}/{other_id}");
    let (status, reply) = app
        .owner(
            Method::PATCH,
            &other_path,
            Some(json!({ "name": "Work 2", "bypassLocal": false })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["name"], "Work 2");
    assert!(!reply["bypassLocal"].as_bool().unwrap());
    let (status, _) = app.owner(Method::DELETE, &other_path, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // With only the URL variable set, the local bypass stays editable.
    let url_only = db::settings::Overrides::from_vars([(
        "UNSEENARR_SETTING_PROXY_URL".to_owned(),
        "http://env.example:3128".to_owned(),
    )]);
    app.state.settings_overrides = url_only;
    app.router = router(app.state.clone());
    let (_, list) = app.owner(Method::GET, PROXIES, None).await;
    assert_eq!(list[0]["overridden"], json!(["url"]));
    let (status, reply) = app
        .owner(
            Method::PATCH,
            &path,
            Some(json!({ "url": "http://still.example:3128" })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "setting_overridden");
    let (status, reply) = app
        .owner(Method::PATCH, &path, Some(json!({ "bypassLocal": true })))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert!(reply["bypassLocal"].as_bool().unwrap());
    let (status, reply) = app.owner(Method::DELETE, &path, None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "setting_overridden");
}

#[tokio::test]
async fn a_failed_proxy_test_redacts_the_target_url_from_the_error_and_log() {
    let app = App::new().await;
    let dead = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_addr = dead.local_addr().unwrap();
    drop(dead);
    let created = create_proxy(
        &app,
        "Dead",
        &format!("http://user:{SECRET}@{dead_addr}"),
        true,
    )
    .await;
    let id = created["id"].as_i64().unwrap();
    let target = format!("http://indexer.example/api?apikey={SECRET}");
    let capture = CaptureLayer::default();
    let subscriber = tracing_subscriber::registry().with(capture.clone());
    let (status, _, reply) = app
        .send_traced(
            subscriber,
            Method::POST,
            &format!("{PROXIES}/{id}/test"),
            Some(&app.owner),
            Some(json!({ "url": target })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{reply}");
    assert_eq!(reply["code"], "proxy_unavailable");
    assert!(!reply.to_string().contains(SECRET), "{reply}");
    assert!(!reply.to_string().contains("indexer.example"), "{reply}");
    let warnings = capture.warnings();
    assert!(!warnings.is_empty(), "the failure is logged");
    for warning in &warnings {
        assert!(!warning.contains(SECRET), "{warning}");
        assert!(!warning.contains("indexer.example"), "{warning}");
    }
}

#[tokio::test]
async fn a_socks4_proxy_routes_indexer_requests() {
    let app = App::new().await;
    let (proxy_addr, seen) = socks4_indexer_proxy().await;
    let created = create_proxy(&app, "Socks4", &format!("socks4://{proxy_addr}"), false).await;
    assert_eq!(created["address"], format!("socks4://{proxy_addr}"));
    let proxy_id = created["id"].as_i64().unwrap();
    let indexer_id = indexer(&app, "http://127.0.0.1:8080/api", Some(proxy_id)).await;

    let (status, reply) = test_indexer(&app, indexer_id).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let seen = seen.lock().unwrap().clone();
    assert!(
        seen.contains(&"tunnel 127.0.0.1:8080".to_owned()),
        "{seen:?}"
    );
    assert!(seen.iter().any(|line| line.contains("t=caps")), "{seen:?}");
    assert!(seen.iter().any(|line| line.contains("t=movie")), "{seen:?}");
}

#[tokio::test]
async fn cardigann_indexer_uses_its_assigned_proxy() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let body = crate::definition_support::html_feed(
        "The.Matrix.1999.1080p.BluRay.x264-ALPHA",
        "1",
        "10 GB",
        "50",
        "2026-11-22T18:30:00Z",
    );
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let log = log.clone();
            let body = body.clone();
            tokio::spawn(async move {
                let mut buffer = [0; 4096];
                let read = socket.read(&mut buffer).await.unwrap_or(0);
                let text = String::from_utf8_lossy(&buffer[..read]);
                let line = text.lines().next().unwrap_or_default().to_owned();
                log.lock().unwrap().push(line);
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(reply.as_bytes()).await;
            });
        }
    });

    let app = App::new().await;
    let created = create_proxy(&app, "Definition proxy", &format!("http://{addr}"), true).await;
    let proxy_id = created["id"].as_i64().unwrap();
    let yaml = crate::definition_support::DEFINITION
        .replace("  - https://tracker.test/", "  - http://tracker.test/");
    crate::definition_support::store_definition(&app.state, "tracker", &yaml).await;
    let indexer_id = crate::definition_support::add_indexer(
        &app.state,
        "Public Tracker",
        "tracker",
        &MockServer::start().await,
        json!([2000]),
        json!([5000]),
    )
    .await;
    let stored = db::indexers::find(&app.state.db, indexer_id)
        .await
        .unwrap()
        .unwrap();
    let mut active: db::entities::indexers::ActiveModel = stored.model.into();
    active.url = Set("http://tracker.test/".into());
    active.proxy_id = Set(Some(proxy_id as i32));
    active.update(&app.state.db).await.unwrap();

    let (status, reply) = test_indexer(&app, i64::from(indexer_id)).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let seen = seen.lock().unwrap();
    assert_eq!(seen.as_slice(), ["GET http://tracker.test/search HTTP/1.1"]);
}
