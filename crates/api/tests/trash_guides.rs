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
const HDR_SHOW: &str = "505d871304820ba7106b693be6fe4a9e";
const PROFILE_SHOW: &str = "76a5053bdb2d1e4a8f16a69a37d46c12";
const SIZE_SHOW: &str = "bef99584217af744e404ed44a33af589";
const GROUP_SHOW: &str = "7e1724c5da59e7474803ad25be98f6a3";
const ANIME_PROFILE: &str = "20e0fc959f1f1704bed501f23bdae76f";
const FRENCH_PROFILE: &str = "58e8dc75731040612dd6f4ac0676bfd7";
const NOT_FRENCH: &str = "322fca6f8f3694acc1401ddb530fd33d";
const WEB_TIER_01: &str = "c20f169ef63c5f40c2def54abaf4438e";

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
    items["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["trashId"] == trash_id)
        .unwrap()["state"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn guide_item<'a>(items: &'a Value, trash_id: &str) -> &'a Value {
    items["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["trashId"] == trash_id)
        .unwrap()
}

fn score_of(profile: &Value, name: &str) -> i64 {
    profile["formatScores"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["name"] == name)
        .unwrap_or_else(|| panic!("no score for {name}: {profile}"))["score"]
        .as_i64()
        .unwrap()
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
    assert_eq!(first["added"], 16);

    let items = get(&app, "/api/v1/trash-guides").await;
    // The profile fixture carries a trash_url; the sync that just ran stamps
    // lastSyncAt (#131).
    let profile = guide_item(&items, PROFILE);
    assert_eq!(
        profile["trashUrl"],
        "https://trash-guides.info/Radarr/radarr-setup-quality-profiles/#hd-bluray-web"
    );
    assert!(guide_item(&items, HDR)["trashUrl"].is_null());
    assert!(!items["lastSyncAt"].is_null(), "{items}");
    let items = items["items"].clone();
    let items = items.as_array().unwrap();
    assert_eq!(items.len(), 16);
    let count = |kind: &str| items.iter().filter(|item| item["kind"] == kind).count();
    assert_eq!(count("custom_format"), 8);
    assert_eq!(count("cf_group"), 2);
    assert_eq!(count("quality_profile"), 4);
    assert_eq!(count("quality_size"), 2);
    // The Radarr tree loads as `movie`, the Sonarr tree as `show` (#364).
    let media_count = |media_kind: &str| {
        items
            .iter()
            .filter(|item| item["mediaKind"] == media_kind)
            .count()
    };
    assert_eq!(media_count("movie"), 6);
    assert_eq!(media_count("show"), 10);
    let show_profile = items
        .iter()
        .find(|item| item["trashId"] == PROFILE_SHOW)
        .unwrap();
    assert_eq!(show_profile["mediaKind"], "show");
    assert_eq!(
        show_profile["trashUrl"],
        "https://trash-guides.info/Sonarr/sonarr-setup-quality-profiles/#remux-web-2160p"
    );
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
async fn the_same_trash_id_applies_once_per_media_kind() {
    let (app, _server) = synced_app().await;
    // The synced guide is the movie guide. Add the same format as a show
    // guide item with the same trash id.
    let rows = db::trash_guides::list(&app.state.db).await.unwrap();
    let movie = rows
        .iter()
        .find(|row| row.trash_id == HDR && row.media_kind == "movie")
        .unwrap();
    db::trash_guides::sync(
        &app.state.db,
        vec![db::trash_guides::Values {
            kind: unseenarr_core::trash::Kind::CustomFormat,
            media_kind: "show".to_owned(),
            trash_id: HDR.to_owned(),
            name: movie.name.clone(),
            description: movie.description.clone(),
            trash_url: movie.trash_url.clone(),
            data: movie.data.clone(),
            guide_commit: movie.guide_commit.clone(),
        }],
    )
    .await
    .unwrap();

    let (status, reply) = apply(
        &app,
        json!({
            "items": [
                { "kind": "custom_format", "trashId": HDR, "mediaKind": "movie" },
                { "kind": "custom_format", "trashId": HDR, "mediaKind": "show" },
            ]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let changes = reply["changes"].as_array().unwrap();
    assert_eq!(changes.len(), 2, "{reply}");
    assert!(
        changes.iter().all(|change| change["action"] == "create"),
        "{reply}"
    );

    let movie_format = db::custom_formats::find_by_trash_id_for_kind(&app.state.db, "movie", HDR)
        .await
        .unwrap()
        .unwrap();
    let show_format = db::custom_formats::find_by_trash_id_for_kind(&app.state.db, "show", HDR)
        .await
        .unwrap()
        .unwrap();
    assert_ne!(movie_format.id, show_format.id);
    assert_eq!(movie_format.media_kind, "movie");
    assert_eq!(show_format.media_kind, "show");

    let formats = get(&app, "/api/v1/custom-formats").await;
    assert_eq!(formats.as_array().unwrap().len(), 2, "{formats}");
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
    // The diff view gets both snapshots for a locally edited item (#131).
    let hdr = guide_item(&items, HDR);
    assert!(hdr["guideData"].is_null(), "{hdr}");
    assert_eq!(
        hdr["appliedLocal"]["specifications"]
            .as_array()
            .unwrap()
            .len(),
        7
    );
    assert_eq!(
        hdr["currentLocal"]["specifications"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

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
async fn applying_the_anime_profile_uses_its_score_set() {
    let (app, _server) = synced_app().await;
    let (status, reply) = apply(
        &app,
        json!({
            "items": [{ "kind": "quality_profile", "trashId": ANIME_PROFILE, "mediaKind": "show" }]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let profile = db::profiles::find_by_trash_id_for_kind(&app.state.db, "show", ANIME_PROFILE)
        .await
        .unwrap()
        .unwrap();
    let profile = get(&app, &format!("/api/v1/quality-profiles/{}", profile.id)).await;
    assert_eq!(profile["name"], "[Anime] Remux-1080p");
    assert_eq!(score_of(&profile, "Remux Tier 01"), 975);
    assert_eq!(score_of(&profile, "NF"), 4);
    assert_eq!(score_of(&profile, "Anime BD Tier 01"), 1400);
}

#[tokio::test]
async fn applying_the_french_profile_scores_without_a_default() {
    let (app, _server) = synced_app().await;
    let (status, reply) = apply(
        &app,
        json!({
            "items": [{ "kind": "quality_profile", "trashId": FRENCH_PROFILE, "mediaKind": "show" }]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let profile = db::profiles::find_by_trash_id_for_kind(&app.state.db, "show", FRENCH_PROFILE)
        .await
        .unwrap()
        .unwrap();
    let profile = get(&app, &format!("/api/v1/quality-profiles/{}", profile.id)).await;
    assert_eq!(score_of(&profile, "Language: Not French"), -10000);
}

#[tokio::test]
async fn the_next_sync_corrects_an_applied_profile_and_reports_the_others() {
    let server = MockServer::start().await;
    let commit = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let without_score_set = |path: &str| -> Vec<u8> {
        let text = std::fs::read_to_string(fixtures_dir().join(path)).unwrap();
        let mut value: Value = serde_json::from_str(&text).unwrap();
        value.as_object_mut().unwrap().remove("trash_score_set");
        serde_json::to_vec(&value).unwrap()
    };
    let anime_profile =
        without_score_set("docs/json/sonarr/quality-profiles/anime-remux-1080p.json");
    let french_profile = without_score_set(
        "docs/json/sonarr/quality-profiles/french-multi-vf-bluray-web-1080p.json",
    );
    let archive = zip_fixture(&[
        (
            "docs/json/sonarr/quality-profiles/anime-remux-1080p.json",
            anime_profile.as_slice(),
        ),
        (
            "docs/json/sonarr/quality-profiles/french-multi-vf-bluray-web-1080p.json",
            french_profile.as_slice(),
        ),
    ]);
    mount_guide(&server, commit, "\"v1\"", archive).await;
    let app = App::new(source(&server)).await;
    sync(&app).await;

    let (status, reply) = apply(
        &app,
        json!({
            "items": [
                {
                    "kind": "quality_profile",
                    "trashId": ANIME_PROFILE,
                    "mediaKind": "show",
                    "keepInSync": true
                },
                {
                    "kind": "quality_profile",
                    "trashId": FRENCH_PROFILE,
                    "mediaKind": "show"
                }
            ]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let anime = db::profiles::find_by_trash_id_for_kind(&app.state.db, "show", ANIME_PROFILE)
        .await
        .unwrap()
        .unwrap();
    let french = db::profiles::find_by_trash_id_for_kind(&app.state.db, "show", FRENCH_PROFILE)
        .await
        .unwrap()
        .unwrap();
    let before = get(&app, &format!("/api/v1/quality-profiles/{}", anime.id)).await;
    assert_eq!(score_of(&before, "Remux Tier 01"), 1900);
    assert_eq!(score_of(&before, "NF"), 75);
    let before = get(&app, &format!("/api/v1/quality-profiles/{}", french.id)).await;
    assert_eq!(score_of(&before, "Language: Not French"), 0);

    // The stored guide rows now carry the score sets of the current guide
    // files, while the applied snapshots keep the scores of the earlier
    // lookup, as on a server that synced before this fix.
    let items = unseenarr_core::trash::parse_archive(&zip_fixture(&[])).unwrap();
    let values = items
        .into_iter()
        .map(|item| db::trash_guides::Values {
            kind: item.kind,
            media_kind: item.media_kind.as_str().to_owned(),
            trash_id: item.trash_id,
            name: item.name,
            description: item.description,
            trash_url: item.trash_url,
            data: item.data,
            guide_commit: commit.to_owned(),
        })
        .collect();
    db::trash_guides::sync(&app.state.db, values).await.unwrap();

    let result = sync(&app).await;
    assert_eq!(result["changed"], true, "{result}");
    let applied = result["applied"].as_array().unwrap();
    assert!(
        applied
            .iter()
            .all(|change| change["trashId"] != FRENCH_PROFILE),
        "{result}"
    );
    let profile_change = applied
        .iter()
        .find(|change| change["trashId"] == ANIME_PROFILE)
        .unwrap_or_else(|| panic!("no profile update in {result}"));
    assert_eq!(profile_change["action"], "update", "{result}");
    let score_changes = profile_change["scoreChanges"].as_array().unwrap();
    let score_change = |name: &str| {
        score_changes
            .iter()
            .find(|change| change["name"] == name)
            .unwrap_or_else(|| panic!("no score change for {name}: {result}"))
    };
    assert_eq!(score_change("Remux Tier 01")["oldScore"], 1900);
    assert_eq!(score_change("Remux Tier 01")["newScore"], 975);
    assert_eq!(score_change("NF")["oldScore"], 75);
    assert_eq!(score_change("NF")["newScore"], 4);

    let after = get(&app, &format!("/api/v1/quality-profiles/{}", anime.id)).await;
    assert_eq!(score_of(&after, "Remux Tier 01"), 975);
    assert_eq!(score_of(&after, "NF"), 4);
    assert_eq!(score_of(&after, "Anime BD Tier 01"), 1400);
    let after = get(&app, &format!("/api/v1/quality-profiles/{}", french.id)).await;
    assert_eq!(score_of(&after, "Language: Not French"), 0);

    let items = get(&app, "/api/v1/trash-guides").await;
    assert_eq!(state_of(&items, ANIME_PROFILE), "synced");
    assert_eq!(state_of(&items, FRENCH_PROFILE), "update_available");
    let french_item = guide_item(&items, FRENCH_PROFILE);
    assert_eq!(french_item["guideData"]["formatScores"][NOT_FRENCH], -10000);
}

#[tokio::test]
async fn a_targeted_kept_in_sync_profile_keeps_its_name_on_sync() {
    let server = MockServer::start().await;
    let commit = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let anime_profile = {
        let text = std::fs::read_to_string(
            fixtures_dir().join("docs/json/sonarr/quality-profiles/anime-remux-1080p.json"),
        )
        .unwrap();
        let mut value: Value = serde_json::from_str(&text).unwrap();
        value.as_object_mut().unwrap().remove("trash_score_set");
        serde_json::to_vec(&value).unwrap()
    };
    let archive = zip_fixture(&[(
        "docs/json/sonarr/quality-profiles/anime-remux-1080p.json",
        anime_profile.as_slice(),
    )]);
    mount_guide(&server, commit, "\"v1\"", archive).await;
    let app = App::new(source(&server)).await;
    sync(&app).await;

    let target_id = db::profiles::create(
        &app.state.db,
        db::profiles::Values {
            media_kind: "show".to_owned(),
            name: "Mine".to_owned(),
            upgrade_allowed: false,
            cutoff_quality_id: 7,
            items: json!([]),
            language: "any".to_owned(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_format_score: 1,
            protocol_preference: None,
            quality_sizes: None,
            format_scores: Vec::new(),
        },
    )
    .await
    .unwrap()
    .id;
    db::profiles::create(
        &app.state.db,
        db::profiles::Values {
            media_kind: "show".to_owned(),
            name: "[Anime] Remux-1080p".to_owned(),
            upgrade_allowed: false,
            cutoff_quality_id: 7,
            items: json!([]),
            language: "any".to_owned(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_format_score: 1,
            protocol_preference: None,
            quality_sizes: None,
            format_scores: Vec::new(),
        },
    )
    .await
    .unwrap();
    let (status, reply) = apply(
        &app,
        json!({
            "items": [{
                "kind": "quality_profile",
                "trashId": ANIME_PROFILE,
                "mediaKind": "show",
                "keepInSync": true,
                "targetProfileId": target_id
            }]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let before = get(&app, &format!("/api/v1/quality-profiles/{target_id}")).await;
    assert_eq!(score_of(&before, "Remux Tier 01"), 1900);

    // The stored guide rows now carry the score set while the applied snapshot
    // keeps the scores of the earlier lookup.
    let items = unseenarr_core::trash::parse_archive(&zip_fixture(&[])).unwrap();
    let values = items
        .into_iter()
        .map(|item| db::trash_guides::Values {
            kind: item.kind,
            media_kind: item.media_kind.as_str().to_owned(),
            trash_id: item.trash_id,
            name: item.name,
            description: item.description,
            trash_url: item.trash_url,
            data: item.data,
            guide_commit: commit.to_owned(),
        })
        .collect();
    db::trash_guides::sync(&app.state.db, values).await.unwrap();

    let result = sync(&app).await;
    assert_eq!(result["changed"], true, "{result}");
    assert!(
        result["applied"]
            .as_array()
            .unwrap()
            .iter()
            .any(|change| change["trashId"] == ANIME_PROFILE && change["action"] == "update"),
        "{result}"
    );
    let after = get(&app, &format!("/api/v1/quality-profiles/{target_id}")).await;
    assert_eq!(after["name"], "Mine");
    assert_eq!(score_of(&after, "Remux Tier 01"), 975);
    assert_eq!(score_of(&after, "NF"), 4);
    let profiles = get(&app, "/api/v1/quality-profiles").await;
    let names: Vec<&str> = profiles
        .as_array()
        .unwrap()
        .iter()
        .map(|profile| profile["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"Mine"), "{names:?}");
    assert!(names.contains(&"[Anime] Remux-1080p"), "{names:?}");
    let items = get(&app, "/api/v1/trash-guides").await;
    assert_eq!(state_of(&items, ANIME_PROFILE), "synced");
}

#[tokio::test]
async fn a_not_modified_sync_reapplies_kept_profiles_and_keeps_local_edits() {
    let server = MockServer::start().await;
    let commit = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let without_score_set = |path: &str| -> Vec<u8> {
        let text = std::fs::read_to_string(fixtures_dir().join(path)).unwrap();
        let mut value: Value = serde_json::from_str(&text).unwrap();
        value.as_object_mut().unwrap().remove("trash_score_set");
        serde_json::to_vec(&value).unwrap()
    };
    let anime_profile =
        without_score_set("docs/json/sonarr/quality-profiles/anime-remux-1080p.json");
    let french_profile = without_score_set(
        "docs/json/sonarr/quality-profiles/french-multi-vf-bluray-web-1080p.json",
    );
    let archive = zip_fixture(&[
        (
            "docs/json/sonarr/quality-profiles/anime-remux-1080p.json",
            anime_profile.as_slice(),
        ),
        (
            "docs/json/sonarr/quality-profiles/french-multi-vf-bluray-web-1080p.json",
            french_profile.as_slice(),
        ),
    ]);
    mount_guide(&server, commit, "\"v1\"", archive).await;
    let app = App::new(source(&server)).await;
    sync(&app).await;

    let (status, reply) = apply(
        &app,
        json!({
            "items": [
                {
                    "kind": "quality_profile",
                    "trashId": ANIME_PROFILE,
                    "mediaKind": "show",
                    "keepInSync": true
                },
                {
                    "kind": "quality_profile",
                    "trashId": FRENCH_PROFILE,
                    "mediaKind": "show",
                    "keepInSync": true
                }
            ]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let anime = db::profiles::find_by_trash_id_for_kind(&app.state.db, "show", ANIME_PROFILE)
        .await
        .unwrap()
        .unwrap();
    let french = db::profiles::find_by_trash_id_for_kind(&app.state.db, "show", FRENCH_PROFILE)
        .await
        .unwrap()
        .unwrap();
    let french_path = format!("/api/v1/quality-profiles/{}", french.id);
    let (status, edited) = app
        .owner(
            Method::PATCH,
            &french_path,
            Some(json!({
                "qualitySizes": [
                    { "qualityId": 1, "minSize": 9.0, "preferredSize": 95.0, "maxSize": 100.0 }
                ]
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{edited}");

    let items = unseenarr_core::trash::parse_archive(&zip_fixture(&[])).unwrap();
    let values = items
        .into_iter()
        .map(|item| db::trash_guides::Values {
            kind: item.kind,
            media_kind: item.media_kind.as_str().to_owned(),
            trash_id: item.trash_id,
            name: item.name,
            description: item.description,
            trash_url: item.trash_url,
            data: item.data,
            guide_commit: commit.to_owned(),
        })
        .collect();
    db::trash_guides::sync(&app.state.db, values).await.unwrap();

    server.reset().await;
    mount_not_modified(&server, "\"v1\"").await;
    let result = sync(&app).await;
    assert_eq!(result["commit"], commit, "{result}");
    assert_eq!(result["changed"], true, "{result}");
    assert_eq!(result["added"], 0, "{result}");
    assert_eq!(result["updated"], 0, "{result}");
    assert_eq!(result["removed"], 0, "{result}");
    let applied = result["applied"].as_array().unwrap();
    assert!(
        applied
            .iter()
            .any(|change| { change["trashId"] == ANIME_PROFILE && change["action"] == "update" }),
        "{result}"
    );
    assert!(
        applied
            .iter()
            .all(|change| change["trashId"] != FRENCH_PROFILE),
        "{result}"
    );
    let after = get(&app, &format!("/api/v1/quality-profiles/{}", anime.id)).await;
    assert_eq!(score_of(&after, "Remux Tier 01"), 975);
    assert_eq!(score_of(&after, "NF"), 4);
    let french_after = get(&app, &french_path).await;
    assert_eq!(french_after["qualitySizes"][0]["minSize"], 9.0);
    let items = get(&app, "/api/v1/trash-guides").await;
    assert_eq!(state_of(&items, ANIME_PROFILE), "synced");
    assert_eq!(state_of(&items, FRENCH_PROFILE), "changed_locally");
}

#[tokio::test]
async fn a_failed_kept_in_sync_item_does_not_stop_the_others() {
    let (app, server) = synced_app().await;
    let (status, reply) = apply(
        &app,
        json!({
            "items": [
                { "kind": "custom_format", "trashId": HDR, "keepInSync": true },
                { "kind": "custom_format", "trashId": WEB_TIER_01, "keepInSync": true }
            ]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    db::custom_formats::create(
        &app.state.db,
        db::custom_formats::Values {
            name: "AAA Conflict".to_owned(),
            media_kind: "movie".to_owned(),
            include_when_renaming: false,
            specifications: json!([]),
            trash_id: None,
            trash_synced: false,
        },
    )
    .await
    .unwrap();

    server.reset().await;
    let conflict = json!({
        "trash_id": HDR,
        "trash_scores": { "default": 500 },
        "name": "AAA Conflict",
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
    let renamed = json!({
        "trash_id": WEB_TIER_01,
        "trash_scores": { "default": 1700 },
        "name": "ZZZ Renamed",
        "includeCustomFormatWhenRenaming": false,
        "specifications": [{
            "name": "Renamed",
            "implementation": "ReleaseTitleSpecification",
            "negate": false,
            "required": false,
            "fields": { "value": "\\b(RENAMED)\\b" }
        }]
    })
    .to_string();
    let archive = zip_fixture(&[
        ("docs/json/radarr/cf/hdr.json", conflict.as_bytes()),
        ("docs/json/radarr/cf/web-tier-01.json", renamed.as_bytes()),
    ]);
    mount_guide(
        &server,
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        "\"v2\"",
        archive,
    )
    .await;
    let result = sync(&app).await;
    assert_eq!(result["changed"], true, "{result}");
    let applied = result["applied"].as_array().unwrap();
    assert!(
        applied.iter().all(|change| change["trashId"] != HDR),
        "{result}"
    );
    let web = applied
        .iter()
        .find(|change| change["trashId"] == WEB_TIER_01)
        .unwrap_or_else(|| panic!("the second kept-in-sync format did not apply: {result}"));
    assert_eq!(web["action"], "update", "{result}");

    let formats = get(&app, "/api/v1/custom-formats").await;
    let by_trash = |trash_id: &str| {
        formats
            .as_array()
            .unwrap()
            .iter()
            .find(|format| format["trashId"] == trash_id)
            .unwrap_or_else(|| panic!("no format {trash_id}: {formats}"))
            .clone()
    };
    let hdr = by_trash(HDR);
    assert_eq!(hdr["name"], "HDR", "{hdr}");
    assert_eq!(hdr["specifications"][0]["name"], "DV With HDR10 fallback");
    let web = by_trash(WEB_TIER_01);
    assert_eq!(web["name"], "ZZZ Renamed", "{web}");
    assert_eq!(web["specifications"].as_array().unwrap().len(), 1);
    assert_eq!(
        web["specifications"][0]["fields"][0]["value"],
        "\\b(RENAMED)\\b"
    );
    let items = get(&app, "/api/v1/trash-guides").await;
    assert_eq!(state_of(&items, HDR), "update_available");
    assert_eq!(state_of(&items, WEB_TIER_01), "synced");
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
async fn a_profile_preview_lists_every_score_change() {
    let (app, _server) = synced_app().await;
    let body = json!({
        "items": [{ "kind": "quality_profile", "trashId": PROFILE }],
        "dryRun": true
    });
    let (status, reply) = apply(&app, body).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let changes = reply["changes"].as_array().unwrap();
    // Every referenced format is created, and the profile change carries
    // each score it will set with no previous score (#131).
    let created: Vec<&str> = changes
        .iter()
        .filter(|c| c["kind"] == "custom_format" && c["action"] == "create")
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(created.len(), 3, "{reply}");
    let profile = changes
        .iter()
        .find(|c| c["kind"] == "quality_profile")
        .unwrap();
    let scores = profile["scoreChanges"].as_array().unwrap();
    let score = |name: &str, reply: &Value| {
        scores
            .iter()
            .find(|s| s["name"] == name)
            .unwrap_or_else(|| panic!("no score change for {name}: {reply}"))
            .clone()
    };
    assert_eq!(score("HDR", &reply)["oldScore"], Value::Null);
    assert_eq!(score("HDR", &reply)["newScore"], 500);
    assert_eq!(score("WEB Tier 01", &reply)["newScore"], 1700);
    assert_eq!(score("1080p", &reply)["newScore"], 50);
    assert_eq!(scores.len(), 3, "{reply}");
    // The real apply returns the same preview.
    let (status, real) = apply(
        &app,
        json!({ "items": [{ "kind": "quality_profile", "trashId": PROFILE }] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{real}");
    assert_eq!(real["changes"], reply["changes"]);
}

#[tokio::test]
async fn applying_to_a_target_profile_keeps_its_name_and_links_the_guide() {
    let (app, _server) = synced_app().await;
    let target_id = db::profiles::create(
        &app.state.db,
        db::profiles::Values {
            media_kind: "movie".to_owned(),
            name: "Mine".to_owned(),
            upgrade_allowed: false,
            cutoff_quality_id: 7,
            items: json!([]),
            language: "any".to_owned(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_format_score: 1,
            protocol_preference: None,
            quality_sizes: None,
            format_scores: Vec::new(),
        },
    )
    .await
    .unwrap()
    .id;
    let item = json!({
        "kind": "quality_profile",
        "trashId": PROFILE,
        "targetProfileId": target_id
    });
    let (status, dry) = apply(&app, json!({ "items": [item.clone()], "dryRun": true })).await;
    assert_eq!(status, StatusCode::OK, "{dry}");
    assert_eq!(dry["changes"].as_array().unwrap().len(), 4, "{dry}");
    let profile_change = dry["changes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["kind"] == "quality_profile")
        .unwrap();
    assert_eq!(profile_change["action"], "update");

    let (status, reply) = apply(&app, json!({ "items": [item] })).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let profiles = get(&app, "/api/v1/quality-profiles").await;
    let names: Vec<&str> = profiles
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"Mine"), "{names:?}");
    assert!(!names.contains(&"HD Bluray + WEB"), "{names:?}");
    let profile = get(&app, &format!("/api/v1/quality-profiles/{target_id}")).await;
    assert_eq!(profile["name"], "Mine");
    assert_eq!(profile["items"].as_array().unwrap().len(), 4);
    assert_eq!(profile["formatScores"].as_array().unwrap().len(), 3);
    // Linked by trash id, so the guide item reads applied, not updatable.
    let items = get(&app, "/api/v1/trash-guides").await;
    assert_eq!(state_of(&items, PROFILE), "applied");
}

#[tokio::test]
async fn a_target_profile_id_is_validated() {
    let (app, _server) = synced_app().await;
    // Only quality profiles take a target.
    let (status, reply) = apply(
        &app,
        json!({ "items": [{ "kind": "custom_format", "trashId": HDR, "targetProfileId": 1 }] }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    // An unknown target profile is a 404.
    let (status, reply) = apply(
        &app,
        json!({ "items": [{ "kind": "quality_profile", "trashId": PROFILE, "targetProfileId": 99999 }] }),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{reply}");
    // A target of the other media kind is a validation error (#364): the
    // movie guide profile cannot be written onto a show profile.
    let show_target = db::profiles::create(
        &app.state.db,
        db::profiles::Values {
            media_kind: "show".to_owned(),
            name: "Show only".to_owned(),
            upgrade_allowed: false,
            cutoff_quality_id: 1,
            items: json!([]),
            language: "any".to_owned(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_format_score: 1,
            protocol_preference: None,
            quality_sizes: None,
            format_scores: Vec::new(),
        },
    )
    .await
    .unwrap()
    .id;
    let (status, reply) = apply(
        &app,
        json!({ "items": [{ "kind": "quality_profile", "trashId": PROFILE, "targetProfileId": show_target }] }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
}

#[tokio::test]
async fn applying_a_sonarr_profile_creates_a_show_profile_with_sonarr_quality_names() {
    let (app, _server) = synced_app().await;
    // The Sonarr fixture names its cutoff `Bluray-2160p Remux` (#364). It
    // must resolve to the stored Radarr id of Remux-2160p, create the show
    // HDR format, and leave the movie profiles untouched.
    let (status, reply) = apply(
        &app,
        json!({ "items": [{ "kind": "quality_profile", "trashId": PROFILE_SHOW, "mediaKind": "show" }] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let changes = reply["changes"].as_array().unwrap();
    assert!(
        changes.iter().all(|change| change["mediaKind"] == "show"),
        "{reply}"
    );
    let creates = |kind: &str| {
        changes
            .iter()
            .filter(|c| c["kind"] == kind && c["action"] == "create")
            .count()
    };
    assert_eq!(creates("custom_format"), 1, "{reply}");
    assert_eq!(creates("quality_profile"), 1, "{reply}");

    let profile = db::profiles::find_by_trash_id_for_kind(&app.state.db, "show", PROFILE_SHOW)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(profile.name, "Remux + WEB 2160p");
    assert_eq!(
        profile.cutoff_quality_id,
        unseenarr_core::quality::Quality::Remux2160p.id()
    );
    assert_eq!(profile.items.as_array().unwrap().len(), 6);
    assert!(
        db::profiles::find_by_trash_id_for_kind(&app.state.db, "movie", PROFILE_SHOW)
            .await
            .unwrap()
            .is_none()
    );
    let format = db::custom_formats::find_by_trash_id_for_kind(&app.state.db, "show", HDR_SHOW)
        .await
        .unwrap()
        .unwrap();
    let scores = db::profiles::format_scores(&app.state.db, profile.id)
        .await
        .unwrap();
    assert_eq!(scores.len(), 1);
    assert_eq!(scores[0].custom_format_id, format.id);
    assert_eq!(scores[0].score, 500);

    // The guide profile names the `series` size set, so the profile carries
    // those sizes while the shared show definitions keep their seed values.
    let sizes: Value = profile
        .quality_sizes
        .clone()
        .expect("profile quality sizes");
    assert_eq!(
        sizes,
        json!([
            { "qualityId": 1, "minSize": 2.0, "preferredSize": 95.0, "maxSize": 100.0 },
            { "qualityId": 3, "minSize": 15.0, "preferredSize": 995.0, "maxSize": 1000.0 },
            { "qualityId": 31, "minSize": 187.4, "preferredSize": 995.0, "maxSize": 1000.0 }
        ])
    );
    let shared = db::quality_definitions::list_for_kind(&app.state.db, "show")
        .await
        .unwrap()
        .into_iter()
        .find(|row| row.quality_id == 31)
        .unwrap();
    assert_eq!(shared.min_size, 35.0);
}

#[tokio::test]
async fn a_guide_profile_without_a_size_set_keeps_the_profiles_own_sizes() {
    let (app, _server) = synced_app().await;
    let target_id = db::profiles::create(
        &app.state.db,
        db::profiles::Values {
            media_kind: "movie".to_owned(),
            name: "Mine".to_owned(),
            upgrade_allowed: false,
            cutoff_quality_id: 7,
            items: json!([]),
            language: "any".to_owned(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_format_score: 1,
            protocol_preference: None,
            quality_sizes: Some(json!([
                { "qualityId": 7, "minSize": 5.0, "preferredSize": null, "maxSize": 20.0 }
            ])),
            format_scores: Vec::new(),
        },
    )
    .await
    .unwrap()
    .id;
    let (status, reply) = apply(
        &app,
        json!({
            "items": [{
                "kind": "quality_profile",
                "trashId": PROFILE,
                "targetProfileId": target_id
            }]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let profile = get(&app, &format!("/api/v1/quality-profiles/{target_id}")).await;
    assert_eq!(
        profile["qualitySizes"],
        json!([
            { "qualityId": 7, "minSize": 5.0, "preferredSize": null, "maxSize": 20.0 }
        ])
    );
}

#[tokio::test]
async fn applying_a_sonarr_quality_size_updates_only_the_show_definitions() {
    let (app, _server) = synced_app().await;
    let movie_before = db::quality_definitions::list_for_kind(&app.state.db, "movie")
        .await
        .unwrap()
        .into_iter()
        .find(|row| row.quality_id == unseenarr_core::quality::Quality::Remux2160p.id())
        .unwrap();
    let (status, reply) = apply(
        &app,
        json!({ "items": [{ "kind": "quality_size", "trashId": SIZE_SHOW, "mediaKind": "show" }] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let show = db::quality_definitions::list_for_kind(&app.state.db, "show")
        .await
        .unwrap();
    // `Bluray-2160p Remux` in the Sonarr file is Remux-2160p stored.
    let remux = show
        .iter()
        .find(|row| row.quality_id == unseenarr_core::quality::Quality::Remux2160p.id())
        .unwrap();
    assert_eq!(remux.min_size, 187.4);
    assert_eq!(remux.preferred_size, Some(995.0));
    assert_eq!(remux.max_size, Some(1000.0));
    let webdl = show
        .iter()
        .find(|row| row.quality_id == unseenarr_core::quality::Quality::WebDl1080p.id())
        .unwrap();
    assert_eq!(webdl.min_size, 15.0);
    let movie_after = db::quality_definitions::list_for_kind(&app.state.db, "movie")
        .await
        .unwrap()
        .into_iter()
        .find(|row| row.quality_id == movie_before.quality_id)
        .unwrap();
    assert_eq!(movie_after.min_size, movie_before.min_size);
    assert_eq!(movie_after.max_size, movie_before.max_size);
}

#[tokio::test]
async fn an_out_of_date_applied_item_exposes_the_new_guide_data() {
    let (app, server) = synced_app().await;
    let (status, _) = apply(
        &app,
        json!({ "items": [{ "kind": "custom_format", "trashId": HDR }] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    server.reset().await;
    let updated = json!({
        "trash_id": HDR,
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
    sync(&app).await;

    let items = get(&app, "/api/v1/trash-guides").await;
    assert_eq!(state_of(&items, HDR), "update_available");
    let hdr = guide_item(&items, HDR);
    // The browser diffs appliedLocal against guideData for this item (#131).
    assert_eq!(
        hdr["appliedLocal"]["specifications"]
            .as_array()
            .unwrap()
            .len(),
        7
    );
    assert_eq!(
        hdr["guideData"]["specifications"].as_array().unwrap().len(),
        1
    );
    assert_eq!(
        hdr["guideData"]["specifications"][0]["fields"],
        json!([{ "name": "value", "value": "\\b(HDR10)\\b" }])
    );
    assert_eq!(hdr["currentLocal"], hdr["appliedLocal"]);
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
    // The Sonarr group is browse-only too (#364).
    let (status, reply) = apply(
        &app,
        json!({ "items": [{ "kind": "cf_group", "trashId": GROUP_SHOW, "mediaKind": "show" }] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let changes = reply["changes"].as_array().unwrap();
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0]["mediaKind"], "show");
    assert_eq!(changes[0]["action"], "skip");
    assert_eq!(changes[0]["reason"], "browse_only");
}

#[tokio::test]
async fn force_overwrites_a_locally_edited_custom_format() {
    let (app, _server) = synced_app().await;
    let body = json!({
        "items": [{ "kind": "custom_format", "trashId": HDR, "keepInSync": true }]
    });
    let (status, _) = apply(&app, body).await;
    assert_eq!(status, StatusCode::OK);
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
    let (status, _) = app
        .owner(
            Method::PATCH,
            &format!("/api/v1/custom-formats/{id}"),
            Some(edit),
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    // Without force the edited format is skipped (#291 resolution needs the
    // explicit flag); with it the plan updates it and the apply restores
    // the guide specifications.
    let forced = json!({
        "items": [{ "kind": "custom_format", "trashId": HDR, "keepInSync": true, "force": true }],
        "dryRun": true
    });
    let (status, dry) = apply(&app, forced.clone()).await;
    assert_eq!(status, StatusCode::OK, "{dry}");
    assert_eq!(dry["changes"][0]["action"], "update");
    assert!(dry["changes"][0]["reason"].is_null(), "{dry}");

    let (status, reply) = apply(&app, json!({
        "items": [{ "kind": "custom_format", "trashId": HDR, "keepInSync": true, "force": true }]
    })).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let format = get(&app, &format!("/api/v1/custom-formats/{id}")).await;
    assert_eq!(format["specifications"].as_array().unwrap().len(), 7);
    let items = get(&app, "/api/v1/trash-guides").await;
    assert_eq!(state_of(&items, HDR), "synced");
}

#[tokio::test]
async fn force_overwrites_a_locally_edited_profile_score() {
    let (app, _server) = synced_app().await;
    let (status, _) = apply(
        &app,
        json!({ "items": [{ "kind": "quality_profile", "trashId": PROFILE }] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let profile = db::profiles::find_by_trash_id_for_kind(&app.state.db, "movie", PROFILE)
        .await
        .unwrap()
        .unwrap();
    let hdr = db::custom_formats::find_by_trash_id_for_kind(&app.state.db, "movie", HDR)
        .await
        .unwrap()
        .unwrap();
    let scores: Vec<_> = db::profiles::format_scores(&app.state.db, profile.id)
        .await
        .unwrap()
        .into_iter()
        .map(|score| db::profiles::FormatScore {
            custom_format_id: score.custom_format_id,
            score: if score.custom_format_id == hdr.id {
                123
            } else {
                score.score
            },
        })
        .collect();
    db::profiles::update(
        &app.state.db,
        profile.id,
        db::profiles::Values {
            media_kind: profile.media_kind.clone(),
            name: profile.name.clone(),
            upgrade_allowed: profile.upgrade_allowed,
            cutoff_quality_id: profile.cutoff_quality_id,
            items: profile.items.clone(),
            language: profile.language.clone(),
            min_format_score: profile.min_format_score,
            cutoff_format_score: profile.cutoff_format_score,
            min_upgrade_format_score: profile.min_upgrade_format_score,
            protocol_preference: profile.protocol_preference.clone(),
            quality_sizes: None,
            format_scores: scores,
        },
    )
    .await
    .unwrap();

    // The edited score makes the item `changed_locally`: a normal apply
    // skips it, a forced preview lists the score going back to the guide
    // value, and a forced apply writes it.
    let item = json!({ "kind": "quality_profile", "trashId": PROFILE });
    let (status, dry) = apply(&app, json!({ "items": [item.clone()], "dryRun": true })).await;
    assert_eq!(status, StatusCode::OK, "{dry}");
    assert_eq!(dry["changes"][0]["action"], "skip");
    assert_eq!(dry["changes"][0]["reason"], "changed_locally");

    let forced = json!({
        "items": [{ "kind": "quality_profile", "trashId": PROFILE, "force": true }],
        "dryRun": true
    });
    let (status, dry) = apply(&app, forced).await;
    assert_eq!(status, StatusCode::OK, "{dry}");
    let change = &dry["changes"][0];
    assert_eq!(change["action"], "update", "{dry}");
    let score = change["scoreChanges"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["name"] == "HDR")
        .expect("HDR score change");
    assert_eq!(score["oldScore"], 123);
    assert_eq!(score["newScore"], 500);

    let (status, _) = apply(
        &app,
        json!({ "items": [{ "kind": "quality_profile", "trashId": PROFILE, "force": true }] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let profile = get(&app, &format!("/api/v1/quality-profiles/{}", profile.id)).await;
    let hdr_score = profile["formatScores"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["name"] == "HDR")
        .unwrap();
    assert_eq!(hdr_score["score"], 500);
}

#[tokio::test]
async fn a_quality_size_preview_lists_every_size_change() {
    let (app, _server) = synced_app().await;
    let (status, reply) = apply(
        &app,
        json!({
            "items": [
                { "kind": "quality_size", "trashId": SIZE },
                { "kind": "custom_format", "trashId": HDR }
            ],
            "dryRun": true
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let changes = reply["changes"].as_array().unwrap();
    let size = changes
        .iter()
        .find(|change| change["kind"] == "quality_size")
        .unwrap();
    assert_eq!(size["action"], "update", "{reply}");
    let size_changes = size["sizeChanges"].as_array().unwrap();
    assert!(!size_changes.is_empty(), "{reply}");
    // Every listed change really differs from the seeded definitions.
    for entry in size_changes {
        assert!(
            entry["oldMin"] != entry["newMin"]
                || entry["oldPreferred"] != entry["newPreferred"]
                || entry["oldMax"] != entry["newMax"],
            "unchanged entry {entry}"
        );
    }
    let web = size_changes
        .iter()
        .find(|entry| entry["name"] == "WEBDL-1080p")
        .expect("WEBDL-1080p size change");
    assert_eq!(web["newMin"], 12.5);
    assert_eq!(web["newPreferred"], 1999.0);
    assert_eq!(web["newMax"], 2000.0);
    // Non-size changes carry no size details.
    let format = changes
        .iter()
        .find(|change| change["kind"] == "custom_format")
        .unwrap();
    assert_eq!(format["sizeChanges"], json!([]));
}

#[tokio::test]
async fn force_overwrites_a_locally_edited_quality_size() {
    let (app, _server) = synced_app().await;
    let (status, _) = apply(
        &app,
        json!({ "items": [{ "kind": "quality_size", "trashId": SIZE }] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let web_id = unseenarr_core::quality::Quality::WebDl1080p.id();
    let defs = db::quality_definitions::list_for_kind(&app.state.db, "movie")
        .await
        .unwrap();
    let web = defs.iter().find(|def| def.quality_id == web_id).unwrap();
    db::quality_definitions::update_for_kind(
        &app.state.db,
        "movie",
        web_id,
        db::quality_definitions::Values {
            title: web.title.clone(),
            min_size: 1.0,
            preferred_size: Some(2.0),
            max_size: Some(3.0),
        },
    )
    .await
    .unwrap();

    let items = get(&app, "/api/v1/trash-guides").await;
    assert_eq!(state_of(&items, SIZE), "changed_locally");
    let item = json!({ "kind": "quality_size", "trashId": SIZE });
    let (status, dry) = apply(&app, json!({ "items": [item], "dryRun": true })).await;
    assert_eq!(status, StatusCode::OK, "{dry}");
    assert_eq!(dry["changes"][0]["reason"], "changed_locally");
    assert_eq!(dry["changes"][0]["sizeChanges"], json!([]));

    let (status, reply) = apply(
        &app,
        json!({ "items": [{ "kind": "quality_size", "trashId": SIZE, "force": true }] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["changes"][0]["action"], "update");
    let web_change = reply["changes"][0]["sizeChanges"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["name"] == "WEBDL-1080p")
        .expect("edited WEBDL-1080p size change");
    assert_eq!(web_change["oldMin"], 1.0);
    assert_eq!(web_change["newMin"], 12.5);

    let definitions = get(&app, "/api/v1/quality-definitions").await;
    let web = definitions
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "WEBDL-1080p")
        .unwrap();
    assert_eq!(web["minSize"], 12.5);
    assert_eq!(web["preferredSize"], 1999.0);
    assert_eq!(web["maxSize"], 2000.0);
}

#[tokio::test]
async fn a_sync_never_overwrites_a_locally_edited_item() {
    let (app, server) = synced_app().await;
    let (status, _) = apply(
        &app,
        json!({ "items": [{ "kind": "custom_format", "trashId": HDR, "keepInSync": true }] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let formats = get(&app, "/api/v1/custom-formats").await;
    let id = formats[0]["id"].as_i64().unwrap();
    let edit = json!({
        "specifications": [{
            "name": "HDR",
            "implementation": "ReleaseTitleSpecification",
            "negate": false,
            "required": false,
            "fields": [{ "name": "value", "value": "\\b(MINE)\\b" }]
        }]
    });
    let (status, _) = app
        .owner(
            Method::PATCH,
            &format!("/api/v1/custom-formats/{id}"),
            Some(edit),
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    // A new guide commit syncs, but the locally edited item keeps its edit:
    // `force` is a manual-apply choice, never a sync behaviour.
    server.reset().await;
    let updated = json!({
        "trash_id": HDR,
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
    assert!(
        result["applied"]
            .as_array()
            .unwrap()
            .iter()
            .all(|change| change["trashId"] != HDR),
        "{result}"
    );
    let format = get(&app, &format!("/api/v1/custom-formats/{id}")).await;
    let specs = format["specifications"].as_array().unwrap();
    assert_eq!(specs.len(), 1);
    assert_eq!(specs[0]["fields"][0]["value"], "\\b(MINE)\\b");
    let items = get(&app, "/api/v1/trash-guides").await;
    assert_eq!(state_of(&items, HDR), "changed_locally");
}

#[tokio::test]
async fn a_duplicate_quality_size_in_a_guide_profile_is_invalid() {
    let server = MockServer::start().await;
    let duplicate = json!({
        "trash_id": SIZE_SHOW,
        "type": "series",
        "qualities": [
            { "quality": "SDTV", "min": 2, "preferred": 95, "max": 100 },
            { "quality": "SDTV", "min": 3, "preferred": 95, "max": 100 }
        ]
    })
    .to_string();
    let archive = zip_fixture(&[(
        "docs/json/sonarr/quality-size/series.json",
        duplicate.as_bytes(),
    )]);
    mount_guide(
        &server,
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "\"v1\"",
        archive,
    )
    .await;
    let app = App::new(source(&server)).await;
    sync(&app).await;

    let (status, reply) = apply(
        &app,
        json!({ "items": [{ "kind": "quality_profile", "trashId": PROFILE_SHOW, "mediaKind": "show" }] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let changes = reply["changes"].as_array().unwrap();
    assert_eq!(changes.len(), 1, "{reply}");
    assert_eq!(changes[0]["action"], "skip", "{reply}");
    assert_eq!(changes[0]["reason"], "invalid_guide_item", "{reply}");
}

#[tokio::test]
async fn a_guide_profile_without_a_size_set_keeps_sizes_in_the_guide_diff() {
    let (app, server) = synced_app().await;
    let target_id = db::profiles::create(
        &app.state.db,
        db::profiles::Values {
            media_kind: "movie".to_owned(),
            name: "Mine".to_owned(),
            upgrade_allowed: false,
            cutoff_quality_id: 7,
            items: json!([]),
            language: "any".to_owned(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_format_score: 1,
            protocol_preference: None,
            quality_sizes: Some(json!([
                { "qualityId": 7, "minSize": 5.0, "preferredSize": null, "maxSize": 20.0 }
            ])),
            format_scores: Vec::new(),
        },
    )
    .await
    .unwrap()
    .id;
    let (status, reply) = apply(
        &app,
        json!({
            "items": [{
                "kind": "quality_profile",
                "trashId": PROFILE,
                "targetProfileId": target_id
            }]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reply}");

    server.reset().await;
    let original = std::fs::read_to_string(
        fixtures_dir().join("docs/json/radarr/quality-profiles/hd-bluray-web.json"),
    )
    .unwrap();
    let updated = original.replace(
        "\"cutoffFormatScore\": 10000",
        "\"cutoffFormatScore\": 9000",
    );
    assert_ne!(updated, original);
    let archive = zip_fixture(&[(
        "docs/json/radarr/quality-profiles/hd-bluray-web.json",
        updated.as_bytes(),
    )]);
    mount_guide(
        &server,
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        "\"v2\"",
        archive,
    )
    .await;
    sync(&app).await;

    let items = get(&app, "/api/v1/trash-guides").await;
    assert_eq!(state_of(&items, PROFILE), "update_available");
    let item = guide_item(&items, PROFILE);
    assert_eq!(
        item["guideData"]["qualitySizes"],
        json!([{ "qualityId": 7, "minSize": 5.0, "preferredSize": null, "maxSize": 20.0 }])
    );
    assert_eq!(
        item["guideData"]["qualitySizes"],
        item["appliedLocal"]["qualitySizes"]
    );
}

#[tokio::test]
async fn a_locally_edited_profile_size_marks_the_guide_item_changed_locally() {
    let (app, _server) = synced_app().await;
    let (status, reply) = apply(
        &app,
        json!({ "items": [{ "kind": "quality_profile", "trashId": PROFILE_SHOW, "mediaKind": "show" }] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let profile = db::profiles::find_by_trash_id_for_kind(&app.state.db, "show", PROFILE_SHOW)
        .await
        .unwrap()
        .unwrap();
    let path = format!("/api/v1/quality-profiles/{}", profile.id);
    let (status, edited) = app
        .owner(
            Method::PATCH,
            &path,
            Some(json!({
                "qualitySizes": [
                    { "qualityId": 1, "minSize": 9.0, "preferredSize": 95.0, "maxSize": 100.0 }
                ]
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{edited}");

    let items = get(&app, "/api/v1/trash-guides").await;
    assert_eq!(state_of(&items, PROFILE_SHOW), "changed_locally");
    let (status, dry) = apply(
        &app,
        json!({
            "items": [{ "kind": "quality_profile", "trashId": PROFILE_SHOW, "mediaKind": "show" }],
            "dryRun": true
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{dry}");
    assert_eq!(dry["changes"][0]["action"], "skip", "{dry}");
    assert_eq!(dry["changes"][0]["reason"], "changed_locally", "{dry}");

    let (status, forced) = apply(
        &app,
        json!({
            "items": [{ "kind": "quality_profile", "trashId": PROFILE_SHOW, "mediaKind": "show", "force": true }]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{forced}");
    let restored = get(&app, &path).await;
    assert_eq!(
        restored["qualitySizes"],
        json!([
            { "qualityId": 1, "minSize": 2.0, "preferredSize": 95.0, "maxSize": 100.0 },
            { "qualityId": 3, "minSize": 15.0, "preferredSize": 995.0, "maxSize": 1000.0 },
            { "qualityId": 31, "minSize": 187.4, "preferredSize": 995.0, "maxSize": 1000.0 }
        ])
    );
}

#[tokio::test]
async fn a_quality_size_update_marks_the_profile_update_available_and_reapplies() {
    let (app, server) = synced_app().await;
    let (status, reply) = apply(
        &app,
        json!({ "items": [{ "kind": "quality_profile", "trashId": PROFILE_SHOW, "mediaKind": "show" }] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let profile_id = db::profiles::find_by_trash_id_for_kind(&app.state.db, "show", PROFILE_SHOW)
        .await
        .unwrap()
        .unwrap()
        .id;

    server.reset().await;
    let original =
        std::fs::read_to_string(fixtures_dir().join("docs/json/sonarr/quality-size/series.json"))
            .unwrap();
    let updated = original.replace("\"min\": 2,", "\"min\": 3.5,");
    assert_ne!(updated, original);
    let archive = zip_fixture(&[(
        "docs/json/sonarr/quality-size/series.json",
        updated.as_bytes(),
    )]);
    mount_guide(
        &server,
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        "\"v2\"",
        archive,
    )
    .await;
    sync(&app).await;

    let items = get(&app, "/api/v1/trash-guides").await;
    assert_eq!(state_of(&items, PROFILE_SHOW), "update_available");
    let item = guide_item(&items, PROFILE_SHOW);
    assert_eq!(
        item["guideData"]["qualitySizes"][0],
        json!({ "qualityId": 1, "minSize": 3.5, "preferredSize": 95.0, "maxSize": 100.0 })
    );

    let (status, reply) = apply(
        &app,
        json!({ "items": [{ "kind": "quality_profile", "trashId": PROFILE_SHOW, "mediaKind": "show" }] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let change = reply["changes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|change| change["kind"] == "quality_profile")
        .expect("the profile update");
    assert_eq!(change["action"], "update", "{reply}");
    let profile = get(&app, &format!("/api/v1/quality-profiles/{profile_id}")).await;
    assert_eq!(
        profile["qualitySizes"][0],
        json!({ "qualityId": 1, "minSize": 3.5, "preferredSize": 95.0, "maxSize": 100.0 })
    );
}
