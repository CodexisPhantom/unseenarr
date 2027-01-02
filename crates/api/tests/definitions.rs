//! Integration tests for stored indexer definitions, updates and rollback
//! (issue #712).

use std::io::Write;

use api::definitions::UpdateSource;
use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, Set};
use db::entities::{indexers, role_permissions, roles, user_roles};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;
use wiremock::matchers::{header as match_header, method, path, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

const HOST: &str = "unseenarr.test";
const ORIGIN: &str = "http://unseenarr.test";
const PASSWORD: &str = "correct horse";
const COMMIT_1: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const COMMIT_2: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const DEFINITIONS: &str = "/api/v1/definitions";
const SETTINGS: &str = "/api/v1/settings/definitions";

struct App {
    router: Router,
    state: AppState,
    owner: String,
    _dir: TempDir,
}

impl App {
    async fn new(source: Option<UpdateSource>) -> Self {
        let (db, dir) = db::testing::temp_db().await;
        let mut state = AppState::new(db, "test secret", None).await.unwrap();
        if let Some(source) = source {
            state = state.with_definitions_source(source);
        }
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

fn yaml(id: &str, name: &str) -> String {
    format!(
        r#"id: {id}
name: {name}
description: A test definition
language: en-US
type: public
encoding: UTF-8
links:
  - https://example.test/
caps:
  categories:
    '1': Movies
  modes:
    search: [q]
settings: []
search:
  paths:
    - path: search
  rows:
    selector: "table tr"
  fields:
    category:
      selector: a.category
    title:
      selector: a.title
    size:
      selector: td.size
    seeders:
      selector: td.seeders
    download:
      selector: a.download
      attribute: href
"#
    )
}

fn yaml_replacing(id: &str, name: &str, replaces: &str) -> String {
    let mut text = yaml(id, name);
    text = text.replace(
        &format!("name: {name}\n"),
        &format!("name: {name}\nreplaces:\n  - {replaces}\n"),
    );
    text
}

fn source(server: &MockServer) -> UpdateSource {
    UpdateSource {
        commits: format!("{}/commits/master", server.uri()),
        archive: format!("{}/zip", server.uri()),
    }
}

fn zip_files(files: &[(&str, String)]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (name, text) in files {
        writer
            .start_file(format!("Indexers-master/definitions/{name}"), options)
            .unwrap();
        writer.write_all(text.as_bytes()).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

async fn mount_commit(server: &MockServer, commit: &str) {
    Mock::given(method("GET"))
        .and(path("/commits/master"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "sha": commit })))
        .mount(server)
        .await;
}

async fn mount_archive(server: &MockServer, commit: &str, bytes: Vec<u8>) {
    Mock::given(method("GET"))
        .and(path_regex(format!("^/zip/{commit}$")))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(bytes))
        .mount(server)
        .await;
}

async fn set_settings(app: &App, body: Value) {
    let (status, reply) = app.owner(Method::PUT, SETTINGS, Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
}

async fn sync(app: &App) -> (StatusCode, Value) {
    app.owner(Method::POST, &format!("{DEFINITIONS}/sync"), None)
        .await
}

fn definition<'a>(list: &'a Value, id: &str) -> &'a Value {
    list["definitions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == id)
        .unwrap_or_else(|| panic!("no definition {id}: {list}"))
}

#[tokio::test]
async fn a_custom_folder_updates_without_network_and_the_store_works_offline() {
    let server = MockServer::start().await;
    let app = App::new(Some(source(&server))).await;
    let folder = tempfile::tempdir().unwrap();
    std::fs::write(folder.path().join("local.yml"), yaml("local", "Local")).unwrap();
    set_settings(
        &app,
        json!({ "customFolder": folder.path().display().to_string() }),
    )
    .await;

    let (status, result) = sync(&app).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["changed"], true);
    assert_eq!(result["added"], 1);
    assert!(!result["lastSyncAt"].is_null());
    assert!(
        server.received_requests().await.unwrap().is_empty(),
        "the remote source is off by default"
    );

    let (_, list) = app.owner(Method::GET, DEFINITIONS, None).await;
    let local = definition(&list, "local");
    assert_eq!(local["source"], "custom");
    assert_eq!(local["status"], "active");
    assert_eq!(local["schemaVersion"], 11);
    assert_eq!(local["canRollback"], false);
    assert_eq!(local["indexers"], json!([]));

    // Without the folder and with no network, the stored definition stays.
    set_settings(&app, json!({ "customFolder": "" })).await;
    let (_, list) = app.owner(Method::GET, DEFINITIONS, None).await;
    assert_eq!(definition(&list, "local")["status"], "active");
    let (status, result) = sync(&app).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["changed"], false);
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn v12_is_preferred_and_v11_covers_ids_without_a_v12_file() {
    let server = MockServer::start().await;
    mount_commit(&server, COMMIT_1).await;
    mount_archive(
        &server,
        COMMIT_1,
        zip_files(&[
            ("v11/both.yml", yaml("both", "Old")),
            ("v12/both.yml", yaml("both", "New")),
            ("v11/legacy.yml", yaml("legacy", "Legacy")),
        ]),
    )
    .await;
    let app = App::new(Some(source(&server))).await;
    set_settings(&app, json!({ "remoteEnabled": true })).await;

    let (status, result) = sync(&app).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["added"], 2);
    assert_eq!(result["commit"], COMMIT_1);

    let (_, list) = app.owner(Method::GET, DEFINITIONS, None).await;
    assert_eq!(definition(&list, "both")["name"], "New");
    assert_eq!(definition(&list, "both")["schemaVersion"], 12);
    assert_eq!(definition(&list, "legacy")["schemaVersion"], 11);
    assert_eq!(definition(&list, "legacy")["source"], "downloaded");
    assert_eq!(definition(&list, "legacy")["sourceCommit"], COMMIT_1);

    let requests = server.received_requests().await.unwrap();
    let agents: Vec<String> = requests
        .iter()
        .filter_map(|request| request.headers.get("user-agent"))
        .map(|value| value.to_str().unwrap().to_owned())
        .collect();
    assert!(!agents.is_empty());
    assert!(agents.iter().all(|agent| agent.starts_with("Unseenarr/")));

    // Same commit: the archive is not downloaded again.
    server.reset().await;
    mount_commit(&server, COMMIT_1).await;
    let (status, result) = sync(&app).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["changed"], false);
    let requests = server.received_requests().await.unwrap();
    assert!(
        requests
            .iter()
            .all(|request| request.url.path() == "/commits/master")
    );
}

#[tokio::test]
async fn a_file_that_fails_to_parse_is_reported_and_the_old_definition_stays() {
    let server = MockServer::start().await;
    mount_commit(&server, COMMIT_1).await;
    mount_archive(
        &server,
        COMMIT_1,
        zip_files(&[("v11/keeper.yml", yaml("keeper", "Keep v1"))]),
    )
    .await;
    let app = App::new(Some(source(&server))).await;
    set_settings(&app, json!({ "remoteEnabled": true })).await;
    let (status, result) = sync(&app).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let (_, list) = app.owner(Method::GET, DEFINITIONS, None).await;
    let hash = definition(&list, "keeper")["contentHash"]
        .as_str()
        .unwrap()
        .to_owned();

    server.reset().await;
    mount_commit(&server, COMMIT_2).await;
    mount_archive(
        &server,
        COMMIT_2,
        zip_files(&[
            ("v11/keeper.yml", "id: [unclosed".to_owned()),
            ("v11/fresh.yml", yaml("fresh", "Fresh")),
        ]),
    )
    .await;
    let (status, result) = sync(&app).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["errors"], 1);
    assert_eq!(result["added"], 1);

    let (_, list) = app.owner(Method::GET, DEFINITIONS, None).await;
    let keeper = definition(&list, "keeper");
    assert_eq!(keeper["status"], "active");
    assert_eq!(keeper["contentHash"], hash);
    assert_eq!(definition(&list, "fresh")["status"], "active");
    let errors = list["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0]["source"], "downloaded");
    assert_eq!(errors[0]["definitionId"], "keeper");
    assert!(errors[0]["message"].as_str().unwrap().contains("keeper"));
}

#[tokio::test]
async fn a_partial_download_changes_nothing() {
    let server = MockServer::start().await;
    mount_commit(&server, COMMIT_1).await;
    mount_archive(
        &server,
        COMMIT_1,
        zip_files(&[("v11/keeper.yml", yaml("keeper", "Keep v1"))]),
    )
    .await;
    let app = App::new(Some(source(&server))).await;
    set_settings(&app, json!({ "remoteEnabled": true })).await;
    let (status, _) = sync(&app).await;
    assert_eq!(status, StatusCode::OK);
    let (_, before) = app.owner(Method::GET, DEFINITIONS, None).await;
    let hash = definition(&before, "keeper")["contentHash"]
        .as_str()
        .unwrap()
        .to_owned();
    let synced_at = before["lastSyncAt"].clone();

    server.reset().await;
    mount_commit(&server, COMMIT_2).await;
    let full = zip_files(&[
        ("v11/keeper.yml", yaml("keeper", "Keep v2")),
        ("v11/other.yml", yaml("other", "Other")),
    ]);
    mount_archive(&server, COMMIT_2, full[..full.len() / 2].to_vec()).await;
    let (status, reply) = sync(&app).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{reply}");
    assert_eq!(reply["code"], "definitions_unavailable");

    let (_, after) = app.owner(Method::GET, DEFINITIONS, None).await;
    assert_eq!(after["definitions"].as_array().unwrap().len(), 1);
    assert_eq!(definition(&after, "keeper")["contentHash"], hash);
    assert_eq!(after["lastSyncAt"], synced_at);
    assert_eq!(after["errors"], json!([]));

    // The commit was not recorded, so the next run downloads again.
    server.reset().await;
    mount_commit(&server, COMMIT_2).await;
    mount_archive(
        &server,
        COMMIT_2,
        zip_files(&[
            ("v11/keeper.yml", yaml("keeper", "Keep v2")),
            ("v11/other.yml", yaml("other", "Other")),
        ]),
    )
    .await;
    let (status, result) = sync(&app).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["added"], 1);
    assert_eq!(result["updated"], 1);
    let (_, list) = app.owner(Method::GET, DEFINITIONS, None).await;
    assert_eq!(definition(&list, "keeper")["name"], "Keep v2");
    assert_eq!(definition(&list, "other")["status"], "active");
}

#[tokio::test]
async fn a_custom_definition_with_the_same_id_wins_and_reports_custom() {
    let server = MockServer::start().await;
    mount_commit(&server, COMMIT_1).await;
    mount_archive(
        &server,
        COMMIT_1,
        zip_files(&[("v11/shared.yml", yaml("shared", "Downloaded"))]),
    )
    .await;
    let app = App::new(Some(source(&server))).await;
    set_settings(&app, json!({ "remoteEnabled": true })).await;
    let (status, _) = sync(&app).await;
    assert_eq!(status, StatusCode::OK);

    let folder = tempfile::tempdir().unwrap();
    std::fs::write(folder.path().join("shared.yml"), yaml("shared", "Custom")).unwrap();
    set_settings(
        &app,
        json!({ "customFolder": folder.path().display().to_string() }),
    )
    .await;
    let (status, result) = sync(&app).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["updated"], 1);

    let (_, list) = app.owner(Method::GET, DEFINITIONS, None).await;
    let shared = definition(&list, "shared");
    assert_eq!(shared["source"], "custom");
    assert_eq!(shared["name"], "Custom");
    assert_eq!(shared["status"], "active");
    assert_eq!(shared["canRollback"], true);
    assert_eq!(shared["shadowsDownloaded"], true);

    // Removing the custom file puts the downloaded copy back in use.
    std::fs::remove_file(folder.path().join("shared.yml")).unwrap();
    let (status, result) = sync(&app).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let (_, list) = app.owner(Method::GET, DEFINITIONS, None).await;
    let shared = definition(&list, "shared");
    assert_eq!(shared["source"], "downloaded");
    assert_eq!(shared["name"], "Downloaded");
    assert_eq!(shared["status"], "active");
}

async fn link_indexer(app: &App, name: &str, definition_id: &str) -> i64 {
    let indexer = db::indexers::create(
        &app.state.db,
        db::indexers::Values {
            name: name.to_owned(),
            kind: "cardigann".to_owned(),
            url: "https://tracker.test/".to_owned(),
            api_key: String::new(),
            categories: json!([2000]),
            tv_categories: json!([]),
            priority: 25,
            proxy_id: None,
            enabled: true,
            enable_rss: true,
            enable_automatic_search: true,
            enable_interactive_search: true,
            enable_cross_seed: false,
            minimum_delay_seconds: 0,
            query_limit: 0,
            query_limit_period: "day".to_owned(),
            grab_limit: 0,
            grab_limit_period: "day".to_owned(),
            request_timeout_seconds: db::indexers::DEFAULT_REQUEST_TIMEOUT_SECONDS,
            minimum_seeders: None,
            seed_ratio: None,
            seed_time_minutes: None,
            season_pack_seed_time_minutes: None,
            seed_rule: "both".into(),
            prefer_magnet: true,
            definition_id: None,
            settings: serde_json::json!({}),
            tags: Vec::new(),
        },
    )
    .await
    .unwrap();
    let id = indexer.model.id;
    let mut active: indexers::ActiveModel = indexer.model.into();
    active.definition_id = Set(Some(definition_id.to_owned()));
    active.update(&app.state.db).await.unwrap();
    i64::from(id)
}

#[tokio::test]
async fn a_removed_or_replaced_definition_reports_the_indexers_that_use_it() {
    let server = MockServer::start().await;
    mount_commit(&server, COMMIT_1).await;
    mount_archive(
        &server,
        COMMIT_1,
        zip_files(&[
            ("v11/gone.yml", yaml("gone", "Gone")),
            ("v11/old.yml", yaml("old", "Old")),
            ("v11/kept.yml", yaml("kept", "Kept")),
        ]),
    )
    .await;
    let app = App::new(Some(source(&server))).await;
    set_settings(&app, json!({ "remoteEnabled": true })).await;
    let (status, _) = sync(&app).await;
    assert_eq!(status, StatusCode::OK);
    let gone_indexer = link_indexer(&app, "Gone Indexer", "gone").await;
    let old_indexer = link_indexer(&app, "Old Indexer", "old").await;

    server.reset().await;
    mount_commit(&server, COMMIT_2).await;
    mount_archive(
        &server,
        COMMIT_2,
        zip_files(&[
            ("v11/kept.yml", yaml("kept", "Kept")),
            ("v11/new.yml", yaml_replacing("new", "New", "old")),
        ]),
    )
    .await;
    let (status, result) = sync(&app).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["removed"], 1);
    assert_eq!(result["replaced"], 1);

    let (_, list) = app.owner(Method::GET, DEFINITIONS, None).await;
    let gone = definition(&list, "gone");
    assert_eq!(gone["status"], "removed");
    assert_eq!(gone["indexers"][0]["id"].as_i64().unwrap(), gone_indexer);
    assert_eq!(gone["indexers"][0]["name"], "Gone Indexer");

    let old = definition(&list, "old");
    assert_eq!(old["status"], "replaced");
    assert_eq!(old["replacedBy"], "new");
    assert_eq!(old["indexers"][0]["id"].as_i64().unwrap(), old_indexer);
    assert_eq!(old["indexers"][0]["name"], "Old Indexer");

    assert_eq!(definition(&list, "kept")["status"], "active");
    assert_eq!(definition(&list, "new")["status"], "active");
}

#[tokio::test]
async fn rollback_returns_the_previous_version_and_needs_one() {
    let server = MockServer::start().await;
    mount_commit(&server, COMMIT_1).await;
    mount_archive(
        &server,
        COMMIT_1,
        zip_files(&[("v11/alpha.yml", yaml("alpha", "Alpha v1"))]),
    )
    .await;
    let app = App::new(Some(source(&server))).await;
    set_settings(&app, json!({ "remoteEnabled": true })).await;
    let (status, _) = sync(&app).await;
    assert_eq!(status, StatusCode::OK);
    let (_, list) = app.owner(Method::GET, DEFINITIONS, None).await;
    let hash_v1 = definition(&list, "alpha")["contentHash"]
        .as_str()
        .unwrap()
        .to_owned();

    server.reset().await;
    mount_commit(&server, COMMIT_2).await;
    mount_archive(
        &server,
        COMMIT_2,
        zip_files(&[
            ("v11/alpha.yml", yaml("alpha", "Alpha v2")),
            ("v11/beta.yml", yaml("beta", "Beta")),
        ]),
    )
    .await;
    let (status, _) = sync(&app).await;
    assert_eq!(status, StatusCode::OK);
    let (_, list) = app.owner(Method::GET, DEFINITIONS, None).await;
    let hash_v2 = definition(&list, "alpha")["contentHash"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(hash_v1, hash_v2);
    assert_eq!(definition(&list, "alpha")["canRollback"], true);

    let (status, rolled) = app
        .owner(Method::POST, &format!("{DEFINITIONS}/alpha/rollback"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{rolled}");
    assert_eq!(rolled["contentHash"], hash_v1.as_str());
    assert_eq!(rolled["name"], "Alpha v1");
    assert_eq!(rolled["canRollback"], true);

    // Rolling back again returns to the version just left.
    let (status, rolled) = app
        .owner(Method::POST, &format!("{DEFINITIONS}/alpha/rollback"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{rolled}");
    assert_eq!(rolled["contentHash"], hash_v2.as_str());

    let (status, reply) = app
        .owner(Method::POST, &format!("{DEFINITIONS}/beta/rollback"), None)
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "no_previous_version");

    let (status, _) = app
        .owner(
            Method::POST,
            &format!("{DEFINITIONS}/missing/rollback"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn definitions_need_indexers_permissions() {
    let server = MockServer::start().await;
    let app = App::new(Some(source(&server))).await;
    let reader = app.member("reader@example.com", &["indexers:read"]).await;
    let (status, _, _) = app
        .send(Method::GET, DEFINITIONS, Some(&reader), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    for (method, path, body) in [
        (Method::POST, format!("{DEFINITIONS}/sync"), None),
        (Method::POST, format!("{DEFINITIONS}/x/rollback"), None),
        (Method::GET, SETTINGS.to_owned(), None),
    ] {
        let (status, _, reply) = app.send(method, &path, Some(&reader), body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{reply}");
        assert!(reply["requiredPermission"].as_str().is_some(), "{reply}");
    }

    let manager = app
        .member("manager@example.com", &["indexers:manage"])
        .await;
    let (status, _, _) = app
        .send(
            Method::POST,
            &format!("{DEFINITIONS}/sync"),
            Some(&manager),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = app
        .send(Method::GET, DEFINITIONS, Some(&manager), None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn definition_settings_default_off_and_validate_input() {
    let server = MockServer::start().await;
    let app = App::new(Some(source(&server))).await;
    let (status, settings) = app.owner(Method::GET, SETTINGS, None).await;
    assert_eq!(status, StatusCode::OK, "{settings}");
    assert_eq!(settings["remoteEnabled"], false);
    assert_eq!(settings["customFolder"], "");
    assert_eq!(settings["syncIntervalHours"], 24);
    assert_eq!(
        settings["commitsUrl"],
        api::definitions::DEFAULT_COMMITS_URL
    );
    assert_eq!(
        settings["archiveUrl"],
        api::definitions::DEFAULT_ARCHIVE_URL
    );

    for (field, body) in [
        (
            "commitsUrl",
            json!({ "commitsUrl": "http://example.test/commits" }),
        ),
        ("archiveUrl", json!({ "archiveUrl": "not a url" })),
        (
            "commitsUrl",
            json!({ "commitsUrl": "https://169.254.169.254/commits" }),
        ),
        ("customFolder", json!({ "customFolder": "relative/folder" })),
        ("syncIntervalHours", json!({ "syncIntervalHours": 0 })),
    ] {
        let (status, reply) = app.owner(Method::PUT, SETTINGS, Some(body)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
        assert_eq!(reply["errors"][0]["field"], field);
    }

    let folder = tempfile::tempdir().unwrap();
    let (status, updated) = app
        .owner(
            Method::PUT,
            SETTINGS,
            Some(json!({
                "remoteEnabled": true,
                "commitsUrl": "https://mirror.test/commits/master",
                "archiveUrl": "https://mirror.test/zip",
                "customFolder": folder.path().display().to_string(),
                "syncIntervalHours": 6,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["remoteEnabled"], true);
    assert_eq!(updated["commitsUrl"], "https://mirror.test/commits/master");
    assert_eq!(updated["syncIntervalHours"], 6);
}

#[tokio::test]
async fn a_commit_sha_must_be_40_hex_characters() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/commits/master"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "sha": "not-hex" })))
        .mount(&server)
        .await;
    let app = App::new(Some(source(&server))).await;
    set_settings(&app, json!({ "remoteEnabled": true })).await;
    let (status, reply) = sync(&app).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{reply}");
    assert_eq!(reply["code"], "definitions_unavailable");
    assert!(
        reply["detail"].as_str().unwrap().contains("invalid"),
        "{reply}"
    );
}

#[tokio::test]
async fn a_304_with_an_etag_skips_the_archive() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/commits/master"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("etag", "\"v1\"")
                .set_body_json(json!({ "sha": COMMIT_1 })),
        )
        .mount(&server)
        .await;
    mount_archive(
        &server,
        COMMIT_1,
        zip_files(&[("v11/a.yml", yaml("a", "A"))]),
    )
    .await;
    let app = App::new(Some(source(&server))).await;
    set_settings(&app, json!({ "remoteEnabled": true })).await;
    let (status, result) = sync(&app).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["commit"], COMMIT_1);

    server.reset().await;
    Mock::given(method("GET"))
        .and(path("/commits/master"))
        .and(match_header("if-none-match", "\"v1\""))
        .respond_with(ResponseTemplate::new(304))
        .mount(&server)
        .await;
    let (status, result) = sync(&app).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["changed"], false);
    assert_eq!(result["commit"], COMMIT_1);
    let requests = server.received_requests().await.unwrap();
    assert!(
        requests
            .iter()
            .all(|request| request.url.path() == "/commits/master")
    );
}

#[tokio::test]
async fn a_large_commits_answer_is_refused() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/commits/master"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![b' '; 1024 * 1024 + 1]))
        .mount(&server)
        .await;
    let app = App::new(Some(source(&server))).await;
    set_settings(&app, json!({ "remoteEnabled": true })).await;
    let (status, reply) = sync(&app).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{reply}");
    assert_eq!(reply["code"], "definitions_unavailable");
    assert!(
        reply["detail"].as_str().unwrap().contains("too large"),
        "{reply}"
    );
}

#[tokio::test]
async fn a_stored_etag_is_ignored_when_no_downloaded_definition_is_stored() {
    let server = MockServer::start().await;
    mount_commit(&server, COMMIT_1).await;
    mount_archive(
        &server,
        COMMIT_1,
        zip_files(&[("v11/a.yml", yaml("a", "A"))]),
    )
    .await;
    let app = App::new(Some(source(&server))).await;
    db::settings::set_string(&app.state.db, "definitions.etag", "\"old\"")
        .await
        .unwrap();
    set_settings(&app, json!({ "remoteEnabled": true })).await;
    let (status, result) = sync(&app).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["added"], 1);
    let requests = server.received_requests().await.unwrap();
    assert!(
        requests
            .iter()
            .filter(|request| request.url.path() == "/commits/master")
            .all(|request| !request.headers.contains_key("if-none-match"))
    );
}

#[tokio::test]
async fn changing_a_source_url_deletes_the_stored_commit_and_etag() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/commits/master"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("etag", "\"v1\"")
                .set_body_json(json!({ "sha": COMMIT_1 })),
        )
        .mount(&server)
        .await;
    mount_archive(
        &server,
        COMMIT_1,
        zip_files(&[("v11/a.yml", yaml("a", "A"))]),
    )
    .await;
    let app = App::new(Some(source(&server))).await;
    set_settings(&app, json!({ "remoteEnabled": true })).await;
    let (status, _) = sync(&app).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        db::settings::get_string(&app.state.db, "definitions.commit")
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        db::settings::get_string(&app.state.db, "definitions.etag")
            .await
            .unwrap()
            .is_some()
    );

    set_settings(&app, json!({ "archiveUrl": "https://mirror.test/zip" })).await;
    assert_eq!(
        db::settings::get_string(&app.state.db, "definitions.commit")
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        db::settings::get_string(&app.state.db, "definitions.etag")
            .await
            .unwrap(),
        None
    );
}

#[tokio::test]
async fn an_environment_override_refuses_a_definition_setting_change() {
    let server = MockServer::start().await;
    let mut app = App::new(Some(source(&server))).await;
    app.state.settings_overrides = db::settings::Overrides::from_vars([(
        "UNSEENARR_SETTING_DEFINITIONS_SYNC_INTERVAL_HOURS".to_owned(),
        "9".to_owned(),
    )]);
    app.router = router(app.state.clone());

    let (status, settings) = app.owner(Method::GET, SETTINGS, None).await;
    assert_eq!(status, StatusCode::OK, "{settings}");
    assert_eq!(settings["syncIntervalHours"], 9);
    assert_eq!(settings["overridden"], json!(["syncIntervalHours"]));

    let (status, reply) = app
        .owner(
            Method::PUT,
            SETTINGS,
            Some(json!({ "syncIntervalHours": 6 })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "setting_overridden");
    assert!(
        reply["detail"]
            .as_str()
            .unwrap()
            .contains("UNSEENARR_SETTING_DEFINITIONS_SYNC_INTERVAL_HOURS"),
        "{reply}"
    );
}

#[tokio::test]
async fn an_invalid_sync_interval_override_uses_the_default() {
    let server = MockServer::start().await;
    let mut app = App::new(Some(source(&server))).await;
    app.state.settings_overrides = db::settings::Overrides::from_vars([(
        "UNSEENARR_SETTING_DEFINITIONS_SYNC_INTERVAL_HOURS".to_owned(),
        "not a number".to_owned(),
    )]);
    app.router = router(app.state.clone());
    let (status, settings) = app.owner(Method::GET, SETTINGS, None).await;
    assert_eq!(status, StatusCode::OK, "{settings}");
    assert_eq!(settings["syncIntervalHours"], 24);
    assert_eq!(settings["overridden"], json!(["syncIntervalHours"]));
}

#[tokio::test]
async fn an_unreadable_custom_folder_fails_and_keeps_the_stored_definitions() {
    let server = MockServer::start().await;
    let app = App::new(Some(source(&server))).await;
    let folder = tempfile::tempdir().unwrap();
    std::fs::write(folder.path().join("local.yml"), yaml("local", "Local")).unwrap();
    let folder_path = folder.path().display().to_string();
    set_settings(&app, json!({ "customFolder": folder_path })).await;
    let (status, result) = sync(&app).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let (_, before) = app.owner(Method::GET, DEFINITIONS, None).await;
    let synced_at = before["lastSyncAt"].clone();
    let hash = definition(&before, "local")["contentHash"]
        .as_str()
        .unwrap()
        .to_owned();

    let missing = folder.path().join("missing").display().to_string();
    set_settings(&app, json!({ "customFolder": missing })).await;
    let (status, reply) = sync(&app).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{reply}");
    assert_eq!(reply["code"], "definitions_unavailable");

    let (_, after) = app.owner(Method::GET, DEFINITIONS, None).await;
    let local = definition(&after, "local");
    assert_eq!(local["source"], "custom");
    assert_eq!(local["status"], "active");
    assert_eq!(local["contentHash"], hash);
    assert_eq!(after["lastSyncAt"], synced_at);
    let errors = after["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0]["source"], "custom");
}

#[tokio::test]
async fn definition_list_includes_setting_fields() {
    let server = MockServer::start().await;
    let app = App::new(Some(source(&server))).await;
    let folder = tempfile::tempdir().unwrap();
    let text = yaml("tracker", "Tracker").replace(
        "settings: []",
        r#"settings:
  - name: username
    label: Username
    type: text
  - name: password
    type: password
  - name: sort
    type: select
    default: created
    options:
      created: Created
      seeded: Seeders
  - name: freeleech
    type: checkbox
    default: "false"
  - name: hint
    type: info_cookie"#,
    );
    std::fs::write(folder.path().join("tracker.yml"), text).unwrap();
    set_settings(
        &app,
        json!({ "customFolder": folder.path().display().to_string() }),
    )
    .await;
    let (status, result) = sync(&app).await;
    assert_eq!(status, StatusCode::OK, "{result}");

    let (status, list) = app.owner(Method::GET, DEFINITIONS, None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let settings = definition(&list, "tracker")["settings"].as_array().unwrap();
    assert_eq!(settings.len(), 5);
    assert_eq!(settings[0]["name"], "username");
    assert_eq!(settings[0]["label"], "Username");
    assert_eq!(settings[0]["type"], "text");
    assert_eq!(settings[0]["secret"], false);
    assert_eq!(settings[0]["required"], true);
    assert_eq!(settings[1]["name"], "password");
    assert_eq!(settings[1]["type"], "password");
    assert_eq!(settings[1]["secret"], true);
    assert_eq!(settings[1]["required"], true);
    assert_eq!(settings[2]["name"], "sort");
    assert_eq!(settings[2]["type"], "select");
    assert_eq!(settings[2]["default"], "created");
    assert_eq!(settings[2]["required"], false);
    assert_eq!(
        settings[2]["options"],
        json!([
            { "value": "created", "label": "Created" },
            { "value": "seeded", "label": "Seeders" }
        ])
    );
    assert_eq!(settings[3]["name"], "freeleech");
    assert_eq!(settings[3]["type"], "checkbox");
    assert_eq!(settings[3]["required"], false);
    assert_eq!(settings[4]["name"], "hint");
    assert_eq!(settings[4]["type"], "info_cookie");
    assert_eq!(settings[4]["secret"], false);
    assert_eq!(settings[4]["required"], false);
    assert!(!list.to_string().contains("s3cr3t"));
}
