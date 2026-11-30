use std::io::Write;
use std::path::{Path, PathBuf};

use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, Set};
use db::entities::{role_permissions, roles, user_roles};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;
use unseenarr_core::trash::Source;
use wiremock::matchers::{header as header_is, method, path, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

const HOST: &str = "unseenarr.test";
const ORIGIN: &str = "http://unseenarr.test";
const PASSWORD: &str = "correct horse";
const HDR: &str = "493b6d1dbec3c3364c59d7607f7e3405";
const PROFILE: &str = "d1d67249d3890e49bc12e275d989a7e9";
const SIZE: &str = "aed34b9f60ee115dfa7918b742336277";
const GROUP: &str = "ef20e67b95a381fb3bc6d1f06ea24f46";

struct App {
    router: Router,
    state: AppState,
    owner: String,
    _dir: TempDir,
}

impl App {
    async fn new(source: Source) -> Self {
        let (db, dir) = db::testing::temp_db().await;
        let state = AppState::new(db, "test secret", None)
            .await
            .unwrap()
            .with_trash_source(source);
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

    async fn member(&self, email: &str, permissions: &[&str]) -> String {
        self.state.policy.admit_next_signup();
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
            user_id: Set(user_id),
            role_id: Set(role.id),
            all_libraries: Set(true),
        }
        .insert(&self.state.db)
        .await
        .unwrap();
        cookie.unwrap()
    }
}

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/trash_guides")
}

fn collect(dir: &Path, root: &Path, out: &mut Vec<(String, Vec<u8>)>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect(&path, root, out);
        } else {
            let relative = path
                .strip_prefix(root)
                .unwrap()
                .components()
                .map(|part| part.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            out.push((relative, std::fs::read(&path).unwrap()));
        }
    }
}

fn zip_fixture(overrides: &[(&str, &[u8])]) -> Vec<u8> {
    let root = fixtures_dir();
    let mut files = Vec::new();
    collect(&root, &root, &mut files);
    for (name, bytes) in overrides {
        match files.iter_mut().find(|(file, _)| file == name) {
            Some(entry) => entry.1 = bytes.to_vec(),
            None => files.push(((*name).to_owned(), bytes.to_vec())),
        }
    }
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (name, bytes) in files {
        writer
            .start_file(format!("Guides-master/{name}"), options)
            .unwrap();
        writer.write_all(&bytes).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

async fn mount_guide(server: &MockServer, commit: &str, etag: &str, archive: Vec<u8>) {
    Mock::given(method("GET"))
        .and(path("/commits/master"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("etag", etag)
                .set_body_json(json!({ "sha": commit })),
        )
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex(format!("^/zip/{commit}$")))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(archive))
        .mount(server)
        .await;
}

async fn mount_not_modified(server: &MockServer, etag: &str) {
    Mock::given(method("GET"))
        .and(path("/commits/master"))
        .and(header_is("if-none-match", etag))
        .respond_with(ResponseTemplate::new(304))
        .mount(server)
        .await;
}

fn source(server: &MockServer) -> Source {
    Source {
        commits: format!("{}/commits/master", server.uri()),
        archive: format!("{}/zip", server.uri()),
    }
}

async fn sync(app: &App) -> Value {
    let (status, body) = app
        .owner(Method::POST, "/api/v1/trash-guides/sync", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

async fn apply(app: &App, body: Value) -> (StatusCode, Value) {
    app.owner(Method::POST, "/api/v1/trash-guides/apply", Some(body))
        .await
}

async fn get(app: &App, path: &str) -> Value {
    let (status, body) = app.owner(Method::GET, path, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

async fn synced_app() -> (App, MockServer) {
    let server = MockServer::start().await;
    mount_guide(
        &server,
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "\"v1\"",
        zip_fixture(&[]),
    )
    .await;
    let app = App::new(source(&server)).await;
    sync(&app).await;
    (app, server)
}

fn state_of(items: &Value, trash_id: &str) -> String {
    items
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["trashId"] == trash_id)
        .unwrap()["state"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn sync_stores_every_item_and_a_second_sync_changes_nothing() {
    let server = MockServer::start().await;
    mount_guide(
        &server,
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "\"v1\"",
        zip_fixture(&[]),
    )
    .await;
    let app = App::new(source(&server)).await;

    let first = sync(&app).await;
    assert_eq!(first["changed"], true);
    assert_eq!(first["added"], 6);

    let items = get(&app, "/api/v1/trash-guides").await;
    let items = items.as_array().unwrap();
    assert_eq!(items.len(), 6);
    let count = |kind: &str| items.iter().filter(|item| item["kind"] == kind).count();
    assert_eq!(count("custom_format"), 3);
    assert_eq!(count("cf_group"), 1);
    assert_eq!(count("quality_profile"), 1);
    assert_eq!(count("quality_size"), 1);
    assert!(items.iter().all(|item| item["state"] == "not_applied"));
    for kind in ["cf_group", "quality_profile"] {
        let item = items.iter().find(|item| item["kind"] == kind).unwrap();
        assert!(!item["description"].is_null(), "{kind}");
    }

    server.reset().await;
    mount_not_modified(&server, "\"v1\"").await;
    let second = sync(&app).await;
    assert_eq!(second["changed"], false);
    assert_eq!(second["added"], 0);
    assert_eq!(second["updated"], 0);
    assert_eq!(second["removed"], 0);
    let requests = server.received_requests().await.unwrap();
    assert!(!requests.is_empty());
    assert!(requests.iter().all(|r| r.url.path() == "/commits/master"));
}

#[tokio::test]
async fn dry_run_returns_the_same_changes_as_the_real_apply() {
    let (app, _server) = synced_app().await;
    assert_eq!(
        get(&app, "/api/v1/custom-formats").await,
        json!([]),
        "no formats before apply"
    );
    let filter = db::audit::Filter {
        action: Some("trash_guide.applied".into()),
        ..Default::default()
    };

    let item = json!({ "kind": "custom_format", "trashId": HDR });
    let (status, dry) = apply(&app, json!({ "items": [item], "dryRun": true })).await;
    assert_eq!(status, StatusCode::OK, "{dry}");
    assert_eq!(dry["changes"][0]["kind"], "custom_format");
    assert_eq!(dry["changes"][0]["trashId"], HDR);
    assert_eq!(dry["changes"][0]["action"], "create");
    assert_eq!(get(&app, "/api/v1/custom-formats").await, json!([]));
    let (_, total) = db::audit::list(&app.state.db, &filter, 1, 10)
        .await
        .unwrap();
    assert_eq!(total, 0);

    let (status, real) = apply(&app, json!({ "items": [item], "dryRun": false })).await;
    assert_eq!(status, StatusCode::OK, "{real}");
    assert_eq!(real["changes"], dry["changes"]);

    let formats = get(&app, "/api/v1/custom-formats").await;
    let formats = formats.as_array().unwrap();
    assert_eq!(formats.len(), 1);
    assert_eq!(formats[0]["name"], "HDR");
    assert_eq!(formats[0]["trashId"], HDR);
    assert_eq!(formats[0]["trashSynced"], true);
    let (_, total) = db::audit::list(&app.state.db, &filter, 1, 10)
        .await
        .unwrap();
    assert_eq!(total, 1);
}

#[tokio::test]
async fn a_locally_edited_synced_format_is_reported_and_not_overwritten() {
    let (app, _server) = synced_app().await;
    let body = json!({
        "items": [{ "kind": "custom_format", "trashId": HDR, "keepInSync": true }]
    });
    let (status, reply) = apply(&app, body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{reply}");

    let formats = get(&app, "/api/v1/custom-formats").await;
    let id = formats[0]["id"].as_i64().unwrap();
    let edit = json!({
        "specifications": [{
            "name": "HDR",
            "implementation": "ReleaseTitleSpecification",
            "negate": false,
            "required": false,
            "fields": [{ "name": "value", "value": "\\b(HDR10)\\b" }]
        }]
    });
    let (status, reply) = app
        .owner(
            Method::PATCH,
            &format!("/api/v1/custom-formats/{id}"),
            Some(edit),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");

    let items = get(&app, "/api/v1/trash-guides").await;
    assert_eq!(state_of(&items, HDR), "changed_locally");

    let (status, reply) = apply(&app, body).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["changes"][0]["action"], "skip");
    assert_eq!(reply["changes"][0]["reason"], "changed_locally");

    let format = get(&app, &format!("/api/v1/custom-formats/{id}")).await;
    let specs = format["specifications"].as_array().unwrap();
    assert_eq!(specs.len(), 1);
    assert_eq!(specs[0]["fields"][0]["value"], "\\b(HDR10)\\b");
}

#[tokio::test]
async fn a_guide_update_changes_a_synced_format_and_the_sync_lists_it() {
    let (app, server) = synced_app().await;
    let (status, reply) = apply(
        &app,
        json!({ "items": [{ "kind": "custom_format", "trashId": HDR, "keepInSync": true }] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reply}");

    server.reset().await;
    let updated = json!({
        "trash_id": HDR,
        "trash_scores": { "default": 500 },
        "name": "HDR",
        "includeCustomFormatWhenRenaming": false,
        "specifications": [{
            "name": "HDR10",
            "implementation": "ReleaseTitleSpecification",
            "negate": false,
            "required": false,
            "fields": { "value": "\\b(HDR10)\\b" }
        }]
    })
    .to_string();
    let archive = zip_fixture(&[("docs/json/radarr/cf/hdr.json", updated.as_bytes())]);
    mount_guide(
        &server,
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        "\"v2\"",
        archive,
    )
    .await;

    let result = sync(&app).await;
    assert_eq!(result["changed"], true);
    assert_eq!(result["updated"], 1);
    assert!(
        result["applied"]
            .as_array()
            .unwrap()
            .iter()
            .any(|change| change["trashId"] == HDR && change["action"] == "update"),
        "{result}"
    );

    let formats = get(&app, "/api/v1/custom-formats").await;
    let hdr = formats
        .as_array()
        .unwrap()
        .iter()
        .find(|format| format["trashId"] == HDR)
        .unwrap();
    let specs = hdr["specifications"].as_array().unwrap();
    assert_eq!(specs.len(), 1);
    assert_eq!(specs[0]["fields"][0]["value"], "\\b(HDR10)\\b");

    let items = get(&app, "/api/v1/trash-guides").await;
    assert_eq!(state_of(&items, HDR), "synced");
}

#[tokio::test]
async fn applying_a_profile_creates_its_formats_and_sets_scores() {
    let (app, _server) = synced_app().await;
    let (status, reply) = apply(
        &app,
        json!({ "items": [{ "kind": "quality_profile", "trashId": PROFILE }] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let changes = reply["changes"].as_array().unwrap();
    let creates = |kind: &str| {
        changes
            .iter()
            .filter(|c| c["kind"] == kind && c["action"] == "create")
            .count()
    };
    assert_eq!(creates("custom_format"), 3, "{reply}");
    assert_eq!(creates("quality_profile"), 1, "{reply}");

    let profiles = get(&app, "/api/v1/quality-profiles").await;
    // Built-in profiles exist; exactly one comes from the guide.
    let guide: Vec<_> = profiles
        .as_array()
        .unwrap()
        .iter()
        .filter(|profile| profile["name"] == "HD Bluray + WEB")
        .collect();
    assert_eq!(guide.len(), 1);
    let id = guide[0]["id"].as_i64().unwrap();

    let profile = get(&app, &format!("/api/v1/quality-profiles/{id}")).await;
    assert_eq!(
        profile["cutoff"],
        unseenarr_core::quality::Quality::Bluray1080p.id()
    );
    assert_eq!(profile["language"], "original");
    assert_eq!(profile["items"].as_array().unwrap().len(), 4);
    let score = |name: &str| {
        profile["formatScores"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["name"] == name)
            .unwrap_or_else(|| panic!("no score for {name}: {profile}"))["score"]
            .as_i64()
            .unwrap()
    };
    assert_eq!(score("HDR"), 500);
    assert_eq!(score("WEB Tier 01"), 1700);
    assert_eq!(score("1080p"), 50);
}

#[tokio::test]
async fn applying_a_quality_size_updates_the_definitions() {
    let (app, _server) = synced_app().await;
    let (status, reply) = apply(
        &app,
        json!({ "items": [{ "kind": "quality_size", "trashId": SIZE }] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reply}");

    let definitions = get(&app, "/api/v1/quality-definitions").await;
    let find = |name: &str| {
        definitions
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == name)
            .unwrap_or_else(|| panic!("no definition {name}"))
            .clone()
    };
    let web = find("WEBDL-1080p");
    assert_eq!(web["minSize"], 12.5);
    assert_eq!(web["preferredSize"], 1999.0);
    assert_eq!(web["maxSize"], 2000.0);
    assert_eq!(find("Bluray-1080p")["minSize"], 50.8);
}

#[tokio::test]
async fn trash_guides_use_the_documented_permissions() {
    let (app, _server) = synced_app().await;
    let reader = app.member("reader@example.com", &["profiles:read"]).await;

    let (status, _, _) = app
        .send(Method::GET, "/api/v1/trash-guides", Some(&reader), None)
        .await;
    assert_eq!(status, StatusCode::OK);

    let body = json!({ "items": [{ "kind": "custom_format", "trashId": HDR }] });
    let (status, _, reply) = app
        .send(
            Method::POST,
            "/api/v1/trash-guides/apply",
            Some(&reader),
            Some(body),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(reply["code"], "forbidden");

    let (status, _, _) = app
        .send(
            Method::POST,
            "/api/v1/trash-guides/sync",
            Some(&reader),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_group_is_browse_only() {
    let (app, _server) = synced_app().await;
    let (status, reply) = apply(
        &app,
        json!({ "items": [{ "kind": "cf_group", "trashId": GROUP }] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let changes = reply["changes"].as_array().unwrap();
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0]["action"], "skip");
    assert_eq!(changes[0]["reason"], "browse_only");
}
