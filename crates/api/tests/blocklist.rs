//! Release blocklist (issue #71): a failed release is rejected until its
//! blocklist entry is deleted.

use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, EntityTrait, Set};
use db::entities::{episodes, quality_profiles, seasons, shows};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;
use wiremock::matchers::{method, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const HOST: &str = "unseenarr.test";
const ORIGIN: &str = "http://unseenarr.test";
const PASSWORD: &str = "correct horse";
const KEY: &str = "indexer-key";
const RELEASE: &str = "The.Matrix.1999.1080p.BluRay.x264-ALPHA";

const JACKETT_CAPS: &str = include_str!("../../../fixtures/torznab/jackett_caps.xml");

const MIB: u64 = 1024 * 1024;

struct App {
    router: Router,
    state: AppState,
    owner: String,
    root_id: i32,
    /// Held so the root folder exists for the whole test.
    _root_dir: TempDir,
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
            root_id: 0,
            _root_dir: tempfile::tempdir().unwrap(),
            _dir: dir,
        };
        let body = json!({ "name": "Owner", "email": "owner@example.com", "password": PASSWORD });
        let (status, cookie, reply) = app
            .send(Method::POST, "/api/v1/setup", None, Some(body))
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
        app.owner = cookie.unwrap();

        let path = app._root_dir.path().to_str().unwrap().to_owned();
        let (status, reply) = app
            .owner(
                Method::POST,
                "/api/v1/root-folders",
                Some(json!({ "path": path })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
        app.root_id = reply["id"].as_i64().unwrap() as i32;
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

    /// A signed-in user with no role, so no permissions.
    async fn member(&self, email: &str) -> String {
        self.state.policy.admit_next_signup(email);
        let body = json!({ "name": "Member", "email": email, "password": PASSWORD });
        let (status, cookie, reply) = self
            .send(Method::POST, "/api/auth/sign-up/email", None, Some(body))
            .await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        cookie.unwrap()
    }

    async fn add_indexer(&self, server: &MockServer) -> i32 {
        let (status, reply) = self
            .owner(
                Method::POST,
                "/api/v1/indexers",
                Some(json!({ "name": "Alpha", "url": server.uri(), "apiKey": KEY })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
        reply["id"].as_i64().unwrap() as i32
    }

    /// A monitored movie with one profile and no file, plus its profile id.
    async fn seed_movie(&self) -> (i32, i32) {
        let profile = quality_profiles::Entity::find()
            .one(&self.state.db)
            .await
            .unwrap()
            .unwrap();
        let movie = db::movies::create(
            &self.state.db,
            db::movies::NewMovie {
                metadata: db::movies::Metadata {
                    tmdb_id: 603,
                    imdb_id: Some("0133093".into()),
                    title: "The Matrix".into(),
                    original_title: None,
                    original_language: None,
                    sort_title: "matrix".into(),
                    year: 1999,
                    overview: None,
                    runtime: Some(136),
                    status: "released".into(),
                    in_cinemas: None,
                    digital_release: None,
                    physical_release: Some("2020-01-01".into()),
                    poster_path: None,
                    genres: Vec::new(),
                },
                collection_id: None,
                root_folder_id: self.root_id,
                folder_name: "The Matrix (1999)".into(),
                monitored: true,
                minimum_availability: "released".into(),
            },
            &[profile.id],
            &[],
        )
        .await
        .unwrap();
        (movie.model.id, movie.profiles[0].id)
    }
}

fn xml(body: &str) -> ResponseTemplate {
    ResponseTemplate::new(200)
        .insert_header("content-type", "application/xml")
        .set_body_string(body)
}

fn torznab_feed() -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
  <channel>
    <item>
      <title>{RELEASE}</title>
      <guid>alpha-bluray</guid>
      <size>{size}</size>
      <enclosure url="http://alpha.test/dl/bluray" length="{size}" type="application/x-bittorrent" />
      <torznab:attr name="infohash" value="aaaabbbbccccddddeeeeffff0000111122223333" />
      <torznab:attr name="seeders" value="50" />
      <torznab:attr name="peers" value="60" />
      <torznab:attr name="category" value="2000" />
    </item>
    <item>
      <title>THE_MATRIX_1999_1080p_BluRay_x264-ALPHA</title>
      <guid>alpha-bluray-variant</guid>
      <size>{size}</size>
      <enclosure url="http://alpha.test/dl/bluray-variant" length="{size}" type="application/x-bittorrent" />
      <torznab:attr name="infohash" value="1111222233334444555566667777888899990000" />
      <torznab:attr name="seeders" value="40" />
      <torznab:attr name="peers" value="50" />
      <torznab:attr name="category" value="2000" />
    </item>
  </channel>
</rss>
"#,
        size = 10_000 * MIB
    )
}

async fn mount_torznab(server: &MockServer) {
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .and(query_param("apikey", KEY))
        .respond_with(xml(JACKETT_CAPS))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("t", "movie"))
        .and(query_param("imdbid", "0133093"))
        .and(query_param("apikey", KEY))
        .respond_with(xml(&torznab_feed()))
        .mount(server)
        .await;
}

fn release<'a>(reply: &'a Value, guid: &str) -> &'a Value {
    reply["releases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["guid"] == guid)
        .unwrap_or_else(|| panic!("missing {guid}"))
}

fn rejection_codes(entry: &Value) -> Vec<&str> {
    entry["rejections"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["code"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn failed_release_is_rejected_until_its_blocklist_entry_is_deleted() {
    let app = App::new().await;
    let (movie_id, movie_profile_id) = app.seed_movie().await;
    let server = MockServer::start().await;
    mount_torznab(&server).await;
    let indexer_id = app.add_indexer(&server).await;

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{movie_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let allowed = release(&reply, "alpha-bluray");
    assert_eq!(allowed["accepted"], true, "{allowed}");

    let download = db::downloads::create(
        &app.state.db,
        db::downloads::NewDownload {
            movie_id,
            movie_profile_id: Some(movie_profile_id),
            indexer_id: Some(indexer_id),
            download_client_id: None,
            client_download_id: "aaaabbbbccccddddeeeeffff0000111122223333".into(),
            release_title: RELEASE.into(),
            quality_id: 7,
            custom_format_score: 0,
            size: (10_000 * MIB) as i64,
            state: "downloading".into(),
        },
    )
    .await
    .unwrap();
    let failed = db::downloads::fail_and_blocklist(
        &app.state.db,
        download.id,
        Some("no space".into()),
        "Download failed",
    )
    .await
    .unwrap();
    assert!(failed.is_some(), "download should move to failed");

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{movie_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let blocked = release(&reply, "alpha-bluray");
    assert_eq!(blocked["accepted"], false, "{blocked}");
    assert_eq!(rejection_codes(blocked), ["blocklisted"]);
    // The same release under a case and separator variant shares the
    // normalized blocklist key.
    let variant = release(&reply, "alpha-bluray-variant");
    assert_eq!(variant["accepted"], false, "{variant}");
    assert_eq!(rejection_codes(variant), ["blocklisted"]);

    let (status, list) = app.owner(Method::GET, "/api/v1/blocklist", None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let entries = list.as_array().unwrap();
    assert_eq!(entries.len(), 1, "{list}");
    assert_eq!(entries[0]["movieId"], movie_id);
    assert_eq!(entries[0]["movieTitle"], "The Matrix");
    assert_eq!(entries[0]["movieYear"], 1999);
    assert_eq!(entries[0]["releaseTitle"], RELEASE);
    assert_eq!(entries[0]["indexerId"], indexer_id);
    assert_eq!(entries[0]["reason"], "Download failed");
    assert!(
        entries[0]["createdAt"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
    let blocklist_id = entries[0]["id"].as_i64().unwrap();

    let (status, _) = app
        .owner(
            Method::DELETE,
            &format!("/api/v1/blocklist/{blocklist_id}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{movie_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let allowed = release(&reply, "alpha-bluray");
    assert_eq!(allowed["accepted"], true, "{allowed}");
    assert_eq!(rejection_codes(allowed), Vec::<&str>::new());
    let allowed_variant = release(&reply, "alpha-bluray-variant");
    assert_eq!(allowed_variant["accepted"], true, "{allowed_variant}");
    assert_eq!(rejection_codes(allowed_variant), Vec::<&str>::new());

    let (status, _) = app
        .owner(
            Method::DELETE,
            &format!("/api/v1/blocklist/{blocklist_id}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_failed_show_release_is_listed_and_deleted_as_a_show_row() {
    let app = App::new().await;
    let show = shows::ActiveModel {
        tvdb_id: Set(Some(78804)),
        metadata_provider: Set("tvdb".into()),
        title: Set("Example Show".into()),
        sort_title: Set("example show".into()),
        year: Set(2026),
        status: Set("continuing".into()),
        series_type: Set("standard".into()),
        root_folder_id: Set(app.root_id),
        folder_name: Set("Example Show".into()),
        monitored: Set(true),
        monitor_new_items: Set("all".into()),
        added_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    seasons::ActiveModel {
        show_id: Set(show.id),
        season_number: Set(1),
        monitored: Set(true),
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    let episode = episodes::ActiveModel {
        show_id: Set(show.id),
        season_number: Set(1),
        episode_number: Set(1),
        title: Set("Episode 1".into()),
        monitored: Set(true),
        added_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();

    let download = db::downloads::create_for_show(
        &app.state.db,
        db::downloads::NewShowDownload {
            show_id: show.id,
            show_profile_id: None,
            episode_ids: vec![episode.id],
            indexer_id: None,
            download_client_id: None,
            client_download_id: "show-hash".into(),
            release_title: "Example.Show.S01E01.1080p.WEBDL".into(),
            quality_id: 3,
            custom_format_score: 0,
            size: 1_000_000_000,
            state: "downloading".into(),
        },
    )
    .await
    .unwrap();
    db::downloads::fail_and_blocklist(
        &app.state.db,
        download.id,
        Some("stalled".into()),
        "stalled",
    )
    .await
    .unwrap()
    .expect("downloading -> failed moves");

    let (status, list) = app.owner(Method::GET, "/api/v1/blocklist", None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let entries = list.as_array().unwrap();
    assert_eq!(entries.len(), 1, "{list}");
    assert_eq!(entries[0]["showId"], show.id);
    assert_eq!(entries[0]["showTitle"], "Example Show");
    assert_eq!(entries[0]["showYear"], 2026);
    assert!(entries[0]["movieId"].is_null(), "{list}");
    assert!(entries[0]["movieTitle"].is_null(), "{list}");
    assert_eq!(
        entries[0]["releaseTitle"],
        "Example.Show.S01E01.1080p.WEBDL"
    );
    let blocklist_id = entries[0]["id"].as_i64().unwrap();

    let (status, _) = app
        .owner(
            Method::DELETE,
            &format!("/api/v1/blocklist/{blocklist_id}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    // The row is gone from the db query the grab recheck reads.
    assert!(
        db::downloads::blocklisted_titles_for_show(&app.state.db, show.id)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn blocklist_requires_queue_manage_and_delete_returns_404_for_unknown_ids() {
    let app = App::new().await;
    let member = app.member("member@example.com").await;

    let (status, _, _) = app
        .send(Method::GET, "/api/v1/blocklist", Some(&member), None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, list) = app.owner(Method::GET, "/api/v1/blocklist", None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list, json!([]));

    let (status, _) = app
        .owner(Method::DELETE, "/api/v1/blocklist/999999", None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
