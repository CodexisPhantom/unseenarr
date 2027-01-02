//! Episode and season-pack search, grab, missing search, RSS sync and
//! season-pack import (issue #91, docs/07-release-scoring.md,
//! docs/09-filesystem.md).
use std::time::{Duration, Instant};

use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, ConnectionTrait, EntityTrait, Set};
use db::entities::{
    custom_formats, downloads, episode_files, episodes, history, indexers,
    quality_profile_custom_formats, quality_profiles, root_folders, seasons, show_aliases,
    show_tags, shows,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;
use wiremock::matchers::{body_string_contains, method, path, query_param, query_param_is_missing};
use wiremock::{Mock, MockServer, ResponseTemplate};

const HOST: &str = "unseenarr.test";
const ORIGIN: &str = "http://unseenarr.test";
const PASSWORD: &str = "correct horse";
const CATEGORY: &str = "unseenarr";
const HASH: &str = "aaaabbbbccccddddeeeeffff0000111122223333";
const HASH2: &str = "1111222233334444555566667777888899990000";
const JACKETT_CAPS: &str = include_str!("../../../fixtures/torznab/jackett_caps.xml");
const TEXT_CAPS: &str = include_str!("../../../fixtures/torznab/prowlarr_caps_no_imdb.xml");

struct App {
    router: Router,
    state: AppState,
    owner: String,
    _dir: TempDir,
}

impl App {
    async fn new() -> Self {
        let (db, dir) = db::testing::temp_db().await;
        let mut state = AppState::new(db, "test secret", None).await.unwrap();
        state.settings_overrides = db::settings::Overrides::default();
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
}

async fn direct_state() -> (AppState, TempDir) {
    let (db, dir) = db::testing::temp_db().await;
    let state = AppState::new(db, "test secret", None).await.unwrap();
    (state, dir)
}

/// These pack tests assert the Sonarr default file names, so they turn
/// episode renaming on: with it off (the default) an imported file keeps
/// its original name.
async fn enable_episode_renaming(state: &AppState) {
    db::settings::set_bool(&state.db, "naming.rename_episodes", true)
        .await
        .unwrap();
}

async fn attach_import_show_profile(state: &AppState, show_id: i32) -> i32 {
    let existing = db::shows::profiles_of(&state.db, show_id).await.unwrap();
    if let Some(link) = existing.first() {
        return link.id;
    }
    let profiles = db::profiles::list_for_kind(&state.db, db::profiles::SHOW)
        .await
        .unwrap();
    let profile = profiles
        .iter()
        .find(|profile| profile.name == "Any")
        .or_else(|| profiles.first())
        .expect("a show quality profile");
    db::shows::add_profile(&state.db, show_id, profile.id)
        .await
        .unwrap();
    db::shows::profiles_of(&state.db, show_id)
        .await
        .unwrap()
        .first()
        .unwrap()
        .id
}

async fn attach_second_import_show_profile(state: &AppState, show_id: i32) -> i32 {
    let any = db::profiles::list_for_kind(&state.db, db::profiles::SHOW)
        .await
        .unwrap()
        .into_iter()
        .find(|profile| profile.name == "Any")
        .expect("the seeded Any show profile");
    let mut second: quality_profiles::ActiveModel = any.into();
    second.id = Default::default();
    second.name = Set("Second".into());
    let quality_profile_id = second.insert(&state.db).await.unwrap().id;
    db::shows::add_profile(&state.db, show_id, quality_profile_id)
        .await
        .unwrap();
    db::shows::profiles_of(&state.db, show_id)
        .await
        .unwrap()
        .into_iter()
        .find(|profile| profile.quality_profile_id == quality_profile_id)
        .expect("the second show profile")
        .id
}

/// A monitored show with season 1 holding three aired episodes.
async fn seed_show(state: &AppState, root_path: &str) -> (i32, Vec<i32>) {
    seed_show_titled(state, root_path, "Example Show", &[1, 2, 3]).await
}

/// A monitored show with season 1 holding `numbers`, with `title` as its
/// title and folder name.
async fn seed_show_titled(
    state: &AppState,
    root_path: &str,
    title: &str,
    numbers: &[i32],
) -> (i32, Vec<i32>) {
    let folder = root_folders::ActiveModel {
        path: Set(root_path.to_owned()),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&state.db)
    .await
    .unwrap();
    let show = shows::ActiveModel {
        tvdb_id: Set(Some(78804)),
        tmdb_id: Set(Some(1399)),
        imdb_id: Set(Some("tt0944947".into())),
        metadata_provider: Set("tvdb".into()),
        title: Set(title.into()),
        original_title: Set(None),
        sort_title: Set(title.to_lowercase()),
        year: Set(2026),
        overview: Set(None),
        runtime: Set(Some(60)),
        status: Set("continuing".into()),
        series_type: Set("standard".into()),
        network: Set(None),
        poster_path: Set(None),
        season_folder: Set(true),
        root_folder_id: Set(folder.id),
        folder_name: Set(title.into()),
        monitored: Set(true),
        monitor_new_items: Set("all".into()),
        refreshed_at: Set(None),
        added_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&state.db)
    .await
    .unwrap();
    seasons::ActiveModel {
        show_id: Set(show.id),
        season_number: Set(1),
        monitored: Set(true),
    }
    .insert(&state.db)
    .await
    .unwrap();
    let mut episode_ids = Vec::new();
    for &number in numbers {
        let episode = episodes::ActiveModel {
            show_id: Set(show.id),
            season_number: Set(1),
            episode_number: Set(number),
            title: Set(format!("Episode {number}")),
            air_date: Set(Some(format!("2026-01-{number:02}"))),
            runtime: Set(Some(60)),
            monitored: Set(true),
            added_at: Set(db::now()),
            updated_at: Set(db::now()),
            ..Default::default()
        }
        .insert(&state.db)
        .await
        .unwrap();
        episode_ids.push(episode.id);
    }
    (show.id, episode_ids)
}

/// A monitored show with the given seasons, episodes and absolute numbers.
/// Returns the show id and the episode ids in the order given.
async fn seed_custom_show(
    state: &AppState,
    root_path: &str,
    title: &str,
    tvdb_id: i32,
    episodes_spec: &[(i32, i32, Option<i32>)],
) -> (i32, Vec<i32>) {
    let folder = root_folders::ActiveModel {
        path: Set(root_path.to_owned()),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&state.db)
    .await
    .unwrap();
    let show = shows::ActiveModel {
        tvdb_id: Set(Some(tvdb_id)),
        tmdb_id: Set(Some(tvdb_id)),
        metadata_provider: Set("tvdb".into()),
        title: Set(title.into()),
        sort_title: Set(unseenarr_core::naming::sort_title(title)),
        year: Set(2026),
        status: Set("continuing".into()),
        series_type: Set("standard".into()),
        root_folder_id: Set(folder.id),
        folder_name: Set(title.into()),
        monitored: Set(true),
        monitor_new_items: Set("all".into()),
        added_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&state.db)
    .await
    .unwrap();
    let mut seasons_seen: Vec<i32> = Vec::new();
    let mut episode_ids = Vec::new();
    for &(season, number, absolute) in episodes_spec {
        if !seasons_seen.contains(&season) {
            seasons_seen.push(season);
            seasons::ActiveModel {
                show_id: Set(show.id),
                season_number: Set(season),
                monitored: Set(true),
            }
            .insert(&state.db)
            .await
            .unwrap();
        }
        let episode = episodes::ActiveModel {
            show_id: Set(show.id),
            season_number: Set(season),
            episode_number: Set(number),
            absolute_number: Set(absolute),
            title: Set(format!("Episode {season}-{number}")),
            air_date: Set(Some("2026-01-01".into())),
            monitored: Set(true),
            added_at: Set(db::now()),
            updated_at: Set(db::now()),
            ..Default::default()
        }
        .insert(&state.db)
        .await
        .unwrap();
        episode_ids.push(episode.id);
    }
    (show.id, episode_ids)
}

async fn update_indexer(state: &AppState, change: impl FnOnce(&mut indexers::ActiveModel)) {
    let stored = db::indexers::list(&state.db)
        .await
        .unwrap()
        .into_iter()
        .next()
        .expect("an indexer");
    let mut model: indexers::ActiveModel = stored.model.into();
    change(&mut model);
    model.update(&state.db).await.unwrap();
}

async fn set_series_type(state: &AppState, show_id: i32, series_type: &str) {
    let show = shows::Entity::find_by_id(show_id)
        .one(&state.db)
        .await
        .unwrap()
        .expect("seeded show");
    let mut model: shows::ActiveModel = show.into();
    model.series_type = Set(series_type.into());
    model.update(&state.db).await.unwrap();
}

async fn add_indexer(state: &AppState, server: &MockServer) {
    add_indexer_kind(state, server, "torznab", json!([]), json!([])).await;
}

async fn add_tagged_indexer(state: &AppState, server: &MockServer, tags: Vec<i32>) {
    db::indexers::create(
        &state.db,
        db::indexers::Values {
            name: "Tagged Torznab".into(),
            kind: "torznab".into(),
            url: format!("{}/api", server.uri()),
            api_key: db::secret::encrypt(&state.secrets, &db::secret::Secret::new("key")),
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
            tags,
        },
    )
    .await
    .unwrap();
}

async fn add_indexer_kind(
    state: &AppState,
    server: &MockServer,
    kind: &str,
    categories: serde_json::Value,
    tv_categories: serde_json::Value,
) {
    db::indexers::create(
        &state.db,
        db::indexers::Values {
            name: format!("Alpha {kind}"),
            kind: kind.into(),
            url: format!("{}/api", server.uri()),
            api_key: db::secret::encrypt(&state.secrets, &db::secret::Secret::new("key")),
            categories,
            tv_categories,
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
}

async fn add_spaced_indexer(state: &AppState, server: &MockServer, seconds: i32) {
    db::indexers::create(
        &state.db,
        db::indexers::Values {
            name: "Spaced Torznab".into(),
            kind: "torznab".into(),
            url: format!("{}/api", server.uri()),
            api_key: db::secret::encrypt(&state.secrets, &db::secret::Secret::new("key")),
            categories: json!([]),
            tv_categories: json!([]),
            priority: 25,
            proxy_id: None,
            minimum_delay_seconds: seconds,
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
}

async fn add_sab_client(state: &AppState, server: &MockServer) {
    db::download_clients::create(
        &state.db,
        db::download_clients::Values {
            name: "Sab".into(),
            kind: "sabnzbd".into(),
            url: server.uri(),
            username: None,
            password: None,
            api_key: Some(db::secret::encrypt(
                &state.secrets,
                &db::secret::Secret::new("sabkey"),
            )),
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
}

async fn add_client(state: &AppState, server: &MockServer) -> i32 {
    add_client_with(state, server, Default::default(), true).await
}

async fn add_client_with(
    state: &AppState,
    server: &MockServer,
    password: &str,
    enabled: bool,
) -> i32 {
    db::download_clients::create(
        &state.db,
        db::download_clients::Values {
            name: "Local".into(),
            kind: "qbittorrent".into(),
            url: server.uri(),
            username: Some("admin".into()),
            password: Some(db::secret::encrypt(
                &state.secrets,
                &db::secret::Secret::new(password),
            )),
            api_key: None,
            category: CATEGORY.into(),
            remote_path: None,
            local_path: None,
            enabled,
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

async fn update_client(state: &AppState, id: i32, password: &str, enabled: bool) {
    let current = db::download_clients::find(&state.db, id)
        .await
        .unwrap()
        .unwrap();
    db::download_clients::update(
        &state.db,
        id,
        db::download_clients::Values {
            name: current.model.name,
            kind: current.model.kind,
            url: current.model.url,
            username: current.model.username,
            password: Some(db::secret::encrypt(
                &state.secrets,
                &db::secret::Secret::new(password),
            )),
            api_key: current.model.api_key,
            category: current.model.category,
            remote_path: current.model.remote_path,
            local_path: current.model.local_path,
            enabled,
            remove_completed: current.model.remove_completed,
            priority: current.model.priority,
            tags: current.tags,
        },
    )
    .await
    .unwrap();
}

async fn create_show_profile(
    state: &AppState,
    name: &str,
    upgrade_allowed: bool,
    cutoff_format_score: i32,
) -> i32 {
    db::profiles::create(
        &state.db,
        db::profiles::Values {
            name: name.into(),
            media_kind: db::profiles::SHOW.into(),
            upgrade_allowed,
            cutoff_quality_id: 7,
            items: json!([
                { "type": "quality", "qualityId": 3, "allowed": true },
                { "type": "quality", "qualityId": 7, "allowed": true }
            ]),
            language: "any".into(),
            min_format_score: 0,
            cutoff_format_score,
            min_upgrade_format_score: 1,
            protocol_preference: None,
            quality_sizes: None,
            format_scores: Vec::new(),
        },
    )
    .await
    .unwrap()
    .id
}

async fn add_show_file(
    state: &AppState,
    show_id: i32,
    show_profile_id: Option<i32>,
    episode_ids: Vec<i32>,
    quality_id: i32,
    scene_name: &str,
) {
    db::shows::create_episode_file(
        &state.db,
        &db::shows::NewEpisodeFile {
            show_id,
            show_profile_id,
            relative_path: format!("Season 1/{scene_name}.mkv"),
            size: 5_000_000_000,
            quality_id,
            release_group: None,
            scene_name: Some(scene_name.into()),
            episode_ids,
            indexer_flags: None,
        },
    )
    .await
    .unwrap();
}

async fn show_profile_id_by_name(state: &AppState, name: &str) -> i32 {
    db::profiles::list_for_kind(&state.db, db::profiles::SHOW)
        .await
        .unwrap()
        .into_iter()
        .find(|profile| profile.name == name)
        .expect("the show profile exists")
        .id
}

fn feed(title: &str, guid: &str, size: u64) -> String {
    feed_many(&[(title, guid, size, HASH)])
}

fn feed_many(items: &[(&str, &str, u64, &str)]) -> String {
    let mut body = String::from(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
<channel>
"#,
    );
    for (title, guid, size, hash) in items {
        body.push_str(&format!(
            r#"<item>
<title>{title}</title>
<guid>{guid}</guid>
<description>test release</description>
<size>{size}</size>
<torznab:attr name="seeders" value="10"/>
<torznab:attr name="peers" value="12"/>
<torznab:attr name="infohash" value="{hash}"/>
<torznab:attr name="magneturl" value="magnet:?xt=urn:btih:{hash}&amp;dn=x"/>
</item>
"#,
            title = title,
            guid = guid,
            size = size,
            hash = hash,
        ));
    }
    body.push_str("</channel></rss>");
    body
}

const NEWZNAB_CAPS: &str = include_str!("../../../fixtures/newznab/nzbgeek_caps.xml");

fn nzb_feed(title: &str, guid: &str, size: u64, base_url: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:newznab="http://www.newznab.com/DTD/2010/feeds/attributes/">
<channel>
<item>
<title>{title}</title>
<guid>{guid}</guid>
<pubDate>Sat, 21 Nov 2026 12:30:00 +0000</pubDate>
<enclosure url="{base_url}/getnzb/{guid}.nzb" length="{size}" type="application/x-nzb" />
<newznab:attr name="size" value="{size}" />
<newznab:attr name="category" value="5040" />
<newznab:attr name="usenetdate" value="Sat, 21 Nov 2026 12:30:00 +0000" />
</item>
</channel>
</rss>"#
    )
}

async fn mount_sabnzbd(server: &MockServer, adds: u64) {
    Mock::given(method("POST"))
        .and(path("/api"))
        .and(query_param("mode", "addfile"))
        .and(query_param("apikey", "sabkey"))
        .and(body_string_contains("<nzb"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": true,
            "nzo_ids": ["SABnzbd_nzo_tv1"],
        })))
        .expect(adds)
        .mount(server)
        .await;
}

async fn mount_torznab_tvsearch(server: &MockServer, body: String, adds: u64) {
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "caps"))
        .respond_with(ResponseTemplate::new(200).set_body_string(JACKETT_CAPS))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "tvsearch"))
        .respond_with(ResponseTemplate::new(200).set_body_string(body))
        .expect(adds)
        .mount(server)
        .await;
}

async fn mount_rejected_login(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Fails."))
        .expect(1)
        .mount(server)
        .await;
}

async fn mount_qbittorrent(server: &MockServer, adds: u64) {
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
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .and(body_string_contains(CATEGORY))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .expect(adds)
        .mount(server)
        .await;
}

async fn mount_qbittorrent_add_failure(server: &MockServer, adds: u64) {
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
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .and(body_string_contains(CATEGORY))
        .respond_with(ResponseTemplate::new(500))
        .expect(adds)
        .mount(server)
        .await;
}

async fn mount_rss_torznab(server: &MockServer, body: String) {
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "caps"))
        .respond_with(ResponseTemplate::new(200).set_body_string(JACKETT_CAPS))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "movie"))
        .respond_with(ResponseTemplate::new(200).set_body_string(body))
        .mount(server)
        .await;
}

#[tokio::test]
async fn an_episode_search_scores_the_release_and_the_grab_links_the_episode() {
    let torznab = MockServer::start().await;
    mount_torznab_tvsearch(
        &torznab,
        feed(
            "Example.Show.S01E02.1080p.WEBDL.x264-GRP",
            "guid-ep2",
            5_000_000_000,
        ),
        1,
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 1).await;

    let app = App::new().await;
    let (show_id, episode_ids) = seed_show(&app.state, "/shows").await;
    add_indexer(&app.state, &torznab).await;
    add_client(&app.state, &qbittorrent).await;

    let episode_id = episode_ids[1];
    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/episodes/{episode_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["showId"], show_id);
    assert_eq!(reply["episodeId"], episode_id);
    let releases = reply["releases"].as_array().expect("releases");
    assert_eq!(releases.len(), 1, "{reply}");
    assert_eq!(releases[0]["accepted"], true, "{reply}");
    assert_eq!(releases[0]["qualityName"], "WEBDL-1080p");
    assert_eq!(releases[0]["episodeIds"], json!([episode_id]));
    assert_eq!(releases[0]["releaseType"], "episode");
    let requests = torznab.received_requests().await.unwrap();
    assert!(
        !requests.iter().any(|request| request
            .url
            .query_pairs()
            .any(|(key, value)| key == "t" && value == "search")),
        "a standard show sends no extra title search"
    );

    let release_id = releases[0]["id"].as_str().unwrap().to_owned();
    let (status, grabbed) = app
        .owner(
            Method::POST,
            "/api/v1/releases/grab",
            Some(json!({ "id": release_id })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{grabbed}");
    let download_id = grabbed["downloadId"].as_i64().unwrap() as i32;
    let download = db::downloads::find(&app.state.db, download_id)
        .await
        .unwrap()
        .expect("download row");
    assert_eq!(download.show_id, Some(show_id));
    assert_eq!(download.movie_id, None);
    let linked = db::shows::episodes_of_download(&app.state.db, download_id)
        .await
        .unwrap();
    assert_eq!(
        linked.iter().map(|e| e.id).collect::<Vec<_>>(),
        [episode_id]
    );

    // The queue lists the show download with its episode.
    let (status, queue) = app.owner(Method::GET, "/api/v1/queue", None).await;
    assert_eq!(status, StatusCode::OK, "{queue}");
    let items = queue.as_array().expect("queue items");
    assert_eq!(items.len(), 1, "{queue}");
    assert_eq!(items[0]["showId"], show_id);
    assert_eq!(items[0]["showTitle"], "Example Show");
    assert_eq!(items[0]["episodeIds"], json!([episode_id]));
    assert!(items[0]["movieId"].is_null(), "{queue}");
}

#[tokio::test]
async fn tv_title_search_merges_alias_queries_and_dedupes_titles() {
    let torznab = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "caps"))
        .respond_with(ResponseTemplate::new(200).set_body_string(TEXT_CAPS))
        .mount(&torznab)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "tvsearch"))
        .and(query_param("q", "Example Show"))
        .respond_with(ResponseTemplate::new(200).set_body_string(feed(
            "Example.Show.S01E01.1080p.WEBDL.x264-GRP",
            "guid-title",
            5_000_000_000,
        )))
        .with_priority(1)
        .expect(1)
        .mount(&torznab)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "tvsearch"))
        .and(query_param("q", "Example Show Alias"))
        .respond_with(ResponseTemplate::new(200).set_body_string(feed(
            "Example.Show.Alias.S01E02.1080p.WEBDL.x264-GRP",
            "guid-alias",
            5_000_000_000,
        )))
        .with_priority(1)
        .expect(1)
        .mount(&torznab)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "tvsearch"))
        .respond_with(ResponseTemplate::new(200).set_body_string(feed_many(&[])))
        .with_priority(2)
        .mount(&torznab)
        .await;

    let app = App::new().await;
    let (show_id, episode_ids) = seed_show(&app.state, "/shows-alias-search").await;
    for title in [
        "Example Show Alias",
        "example show alias",
        "The Example Show",
        "Zeta One",
        "Zeta Two",
        "Zeta Three",
    ] {
        show_aliases::ActiveModel {
            show_id: Set(show_id),
            title: Set(title.into()),
            source: Set("metadata".into()),
            ..Default::default()
        }
        .insert(&app.state.db)
        .await
        .unwrap();
    }
    add_indexer(&app.state, &torznab).await;

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/episodes/{}/releases", episode_ids[0]),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let releases = reply["releases"].as_array().expect("releases");
    assert_eq!(releases.len(), 2, "{reply}");
    assert!(
        releases
            .iter()
            .any(|release| release["guid"] == "guid-title"),
        "{reply}"
    );
    assert!(
        releases
            .iter()
            .any(|release| release["guid"] == "guid-alias"),
        "{reply}"
    );

    let requests = torznab.received_requests().await.unwrap();
    let queries: Vec<String> = requests
        .iter()
        .filter_map(|request| {
            let pairs: Vec<(String, String)> = request
                .url
                .query_pairs()
                .map(|(key, value)| (key.into_owned(), value.into_owned()))
                .collect();
            if pairs
                .iter()
                .any(|(key, value)| key == "t" && value == "tvsearch")
            {
                pairs
                    .into_iter()
                    .find(|(key, _)| key == "q")
                    .map(|(_, value)| value)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(
        queries,
        [
            "Example Show",
            "Example Show Alias",
            "Zeta One",
            "Zeta Three"
        ],
        "the title plus three aliases"
    );
    assert!(
        !queries
            .iter()
            .any(|query| query.contains("The Example Show")),
        "a normalized duplicate of the show title is skipped: {queries:?}"
    );
    assert!(
        !queries.iter().any(|query| query.contains("Zeta Two")),
        "the query limit stops after three aliases: {queries:?}"
    );
    let lower: std::collections::HashSet<String> =
        queries.iter().map(|query| query.to_lowercase()).collect();
    assert_eq!(lower.len(), queries.len(), "queries are deduplicated");
    torznab.verify().await;

    let deadline = Instant::now() + Duration::from_secs(5);
    let rows = loop {
        let (rows, total) =
            db::indexer_history::list_page(&app.state.db, &Default::default(), 1, 100)
                .await
                .unwrap();
        if total >= 5 {
            break rows;
        }
        assert!(
            Instant::now() < deadline,
            "expected 5 indexer history rows, got {total}: {rows:?}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    assert_eq!(rows.len(), 5, "{rows:?}");
    assert_eq!(rows.iter().filter(|row| row.kind == "caps").count(), 1);
    let searches: Vec<_> = rows.iter().filter(|row| row.kind == "search").collect();
    assert_eq!(searches.len(), 4, "{rows:?}");
    for row in &searches {
        assert_eq!(row.source, "interactive");
        assert_eq!(row.outcome, "ok");
    }
    let mut counts: Vec<Option<i32>> = searches.iter().map(|row| row.result_count).collect();
    counts.sort();
    assert_eq!(
        counts,
        [Some(0), Some(0), Some(1), Some(1)],
        "one history row per title query"
    );
}

#[tokio::test]
async fn an_anime_episode_search_sends_a_title_and_absolute_number_query() {
    let torznab = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "caps"))
        .respond_with(ResponseTemplate::new(200).set_body_string(JACKETT_CAPS))
        .mount(&torznab)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "tvsearch"))
        .and(query_param("tvdbid", "78804"))
        .and(query_param("season", "1"))
        .and(query_param("ep", "5"))
        .and(query_param("cat", "5000"))
        .respond_with(ResponseTemplate::new(200).set_body_string(feed(
            "Example.Show.S01E05.1080p.WEBDL.x264-GRP",
            "guid-season",
            5_000_000_000,
        )))
        .expect(1)
        .mount(&torznab)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "search"))
        .and(query_param("q", "Example Show 05"))
        .and(query_param("cat", "5000"))
        .respond_with(ResponseTemplate::new(200).set_body_string(feed_many(&[
            (
                "Example.Show.S01E05.1080p.WEBDL.x264-GRP",
                "guid-season",
                5_000_000_000,
                HASH,
            ),
            (
                "[SubsPlease] Example Show - 05 (1080p)",
                "guid-absolute",
                5_000_000_000,
                HASH2,
            ),
        ])))
        .expect(1)
        .mount(&torznab)
        .await;

    let app = App::new().await;
    let (show_id, episode_ids) = seed_custom_show(
        &app.state,
        "/shows-anime-episode",
        "Example Show",
        78804,
        &[(1, 5, Some(5))],
    )
    .await;
    set_series_type(&app.state, show_id, "anime").await;
    add_indexer_kind(
        &app.state,
        &torznab,
        "torznab",
        json!([2000]),
        json!([5000]),
    )
    .await;

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/episodes/{}/releases", episode_ids[0]),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let releases = reply["releases"].as_array().expect("releases");
    assert_eq!(releases.len(), 2, "{reply}");
    let guids: Vec<&str> = releases
        .iter()
        .map(|release| release["guid"].as_str().unwrap())
        .collect();
    assert!(guids.contains(&"guid-season"), "{reply}");
    assert!(guids.contains(&"guid-absolute"), "{reply}");
    assert!(
        releases.iter().all(|release| release["accepted"] == true),
        "{reply}"
    );
    torznab.verify().await;
}

#[tokio::test]
async fn an_anime_title_search_uses_alternative_titles() {
    let torznab = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "caps"))
        .respond_with(ResponseTemplate::new(200).set_body_string(JACKETT_CAPS))
        .mount(&torznab)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "tvsearch"))
        .and(query_param("tvdbid", "78804"))
        .and(query_param("season", "1"))
        .and(query_param("ep", "12"))
        .respond_with(ResponseTemplate::new(200).set_body_string(feed_many(&[])))
        .expect(1)
        .mount(&torznab)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "search"))
        .and(query_param("q", "Example Show 12"))
        .respond_with(ResponseTemplate::new(200).set_body_string(feed_many(&[])))
        .expect(1)
        .mount(&torznab)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "search"))
        .and(query_param("q", "Example Alias 12"))
        .respond_with(ResponseTemplate::new(200).set_body_string(feed(
            "[SubsPlease] Example Alias - 12 (1080p)",
            "guid-alias",
            5_000_000_000,
        )))
        .expect(1)
        .mount(&torznab)
        .await;

    let app = App::new().await;
    let (show_id, episode_ids) = seed_custom_show(
        &app.state,
        "/shows-anime-alias-search",
        "Example Show",
        78804,
        &[(1, 12, Some(12))],
    )
    .await;
    set_series_type(&app.state, show_id, "anime").await;
    show_aliases::ActiveModel {
        show_id: Set(show_id),
        title: Set("Example Alias".into()),
        source: Set("metadata".into()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    add_indexer(&app.state, &torznab).await;

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/episodes/{}/releases", episode_ids[0]),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let releases = reply["releases"].as_array().expect("releases");
    assert_eq!(releases.len(), 1, "{reply}");
    assert_eq!(releases[0]["guid"], "guid-alias");
    assert_eq!(releases[0]["accepted"], true, "{reply}");
    torznab.verify().await;
}

#[tokio::test]
async fn an_anime_season_search_finds_a_batch_release_by_title() {
    let torznab = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "caps"))
        .respond_with(ResponseTemplate::new(200).set_body_string(JACKETT_CAPS))
        .mount(&torznab)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "tvsearch"))
        .and(query_param("tvdbid", "78804"))
        .and(query_param("season", "1"))
        .and(query_param_is_missing("ep"))
        .respond_with(ResponseTemplate::new(200).set_body_string(feed_many(&[])))
        .expect(1)
        .mount(&torznab)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "search"))
        .and(query_param("q", "Example Show"))
        .and(query_param_is_missing("season"))
        .respond_with(ResponseTemplate::new(200).set_body_string(feed(
            "[Group] Example Show (01-03) [BD 1080p] [Batch]",
            "guid-batch",
            5_000_000_000,
        )))
        .expect(1)
        .mount(&torznab)
        .await;

    let app = App::new().await;
    let (show_id, episode_ids) = seed_custom_show(
        &app.state,
        "/shows-anime-batch",
        "Example Show",
        78804,
        &[(1, 1, Some(1)), (1, 2, Some(2)), (1, 3, Some(3))],
    )
    .await;
    set_series_type(&app.state, show_id, "anime").await;
    add_indexer(&app.state, &torznab).await;

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/shows/{show_id}/seasons/1/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let releases = reply["releases"].as_array().expect("releases");
    assert_eq!(releases.len(), 1, "{reply}");
    assert_eq!(releases[0]["guid"], "guid-batch");
    assert_eq!(releases[0]["accepted"], true, "{reply}");
    assert_eq!(releases[0]["releaseType"], "season_pack");
    assert_eq!(releases[0]["episodeIds"], json!(episode_ids));
    torznab.verify().await;
}

#[tokio::test]
async fn anime_title_search_requests_are_limited_per_indexer() {
    let torznab = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "caps"))
        .respond_with(ResponseTemplate::new(200).set_body_string(TEXT_CAPS))
        .mount(&torznab)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "tvsearch"))
        .respond_with(ResponseTemplate::new(200).set_body_string(feed_many(&[])))
        .mount(&torznab)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "search"))
        .respond_with(ResponseTemplate::new(200).set_body_string(feed_many(&[])))
        .mount(&torznab)
        .await;

    let app = App::new().await;
    let (show_id, episode_ids) = seed_custom_show(
        &app.state,
        "/shows-anime-limited",
        "Example Show",
        78804,
        &[(1, 1, Some(1))],
    )
    .await;
    set_series_type(&app.state, show_id, "anime").await;
    for index in 1..=8 {
        show_aliases::ActiveModel {
            show_id: Set(show_id),
            title: Set(format!("Alias {index}")),
            source: Set("metadata".into()),
            ..Default::default()
        }
        .insert(&app.state.db)
        .await
        .unwrap();
    }
    add_indexer(&app.state, &torznab).await;

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/episodes/{}/releases", episode_ids[0]),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let requests = torznab.received_requests().await.unwrap();
    let mut tvsearch = 0;
    let mut text_queries = Vec::new();
    for request in &requests {
        let pairs: Vec<(String, String)> = request
            .url
            .query_pairs()
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect();
        let Some((_, kind)) = pairs.iter().find(|(key, _)| key == "t") else {
            continue;
        };
        match kind.as_str() {
            "tvsearch" => tvsearch += 1,
            "search" => {
                if let Some((_, query)) = pairs.iter().find(|(key, _)| key == "q") {
                    text_queries.push(query.clone());
                }
            }
            _ => {}
        }
    }
    assert_eq!(tvsearch, 4, "the title plus three aliases");
    assert_eq!(text_queries.len(), 4, "{text_queries:?}");
    assert_eq!(text_queries[0], "Example Show 01");
    assert!(
        text_queries.iter().all(|query| query != "Alias 4 01"),
        "{text_queries:?}"
    );
}

#[tokio::test]
async fn an_anime_title_search_waits_for_the_indexer_delay() {
    let torznab = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "caps"))
        .respond_with(ResponseTemplate::new(200).set_body_string(JACKETT_CAPS))
        .mount(&torznab)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "tvsearch"))
        .respond_with(ResponseTemplate::new(200).set_body_string(feed_many(&[])))
        .expect(1)
        .mount(&torznab)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "search"))
        .and(query_param("q", "Example Show 01"))
        .respond_with(ResponseTemplate::new(200).set_body_string(feed_many(&[])))
        .expect(1)
        .mount(&torznab)
        .await;

    let app = App::new().await;
    let (show_id, episode_ids) = seed_custom_show(
        &app.state,
        "/shows-anime-delay",
        "Example Show",
        78804,
        &[(1, 1, Some(1))],
    )
    .await;
    set_series_type(&app.state, show_id, "anime").await;
    add_spaced_indexer(&app.state, &torznab, 1).await;

    let started = Instant::now();
    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/episodes/{}/releases", episode_ids[0]),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert!(
        started.elapsed() >= Duration::from_millis(1700),
        "the extra title search waits for the indexer delay: {:?}",
        started.elapsed()
    );
    torznab.verify().await;
}

#[tokio::test]
async fn an_anime_episode_without_a_positive_absolute_number_sends_no_title_search() {
    for absolute in [None, Some(0)] {
        let torznab = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("t", "caps"))
            .respond_with(ResponseTemplate::new(200).set_body_string(JACKETT_CAPS))
            .mount(&torznab)
            .await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("t", "tvsearch"))
            .respond_with(ResponseTemplate::new(200).set_body_string(feed_many(&[])))
            .mount(&torznab)
            .await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("t", "search"))
            .respond_with(ResponseTemplate::new(200).set_body_string(feed_many(&[])))
            .expect(0)
            .mount(&torznab)
            .await;

        let app = App::new().await;
        let (show_id, episode_ids) = seed_custom_show(
            &app.state,
            "/shows-anime-no-absolute",
            "Example Show",
            78804,
            &[(1, 1, absolute)],
        )
        .await;
        set_series_type(&app.state, show_id, "anime").await;
        add_indexer(&app.state, &torznab).await;

        let (status, reply) = app
            .owner(
                Method::GET,
                &format!("/api/v1/episodes/{}/releases", episode_ids[0]),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        let requests = torznab.received_requests().await.unwrap();
        assert!(
            !requests.iter().any(|request| request
                .url
                .query_pairs()
                .any(|(key, value)| key == "t" && value == "search")),
            "absolute {absolute:?} sends no t=search"
        );
        torznab.verify().await;
    }
}

#[tokio::test]
async fn an_anime_text_search_needs_q_in_search_mode() {
    let torznab = MockServer::start().await;
    let caps = JACKETT_CAPS.replace(
        r#"<search available="yes" supportedParams="q" />"#,
        r#"<search available="no" supportedParams="" />"#,
    );
    assert_ne!(caps, JACKETT_CAPS);
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "caps"))
        .respond_with(ResponseTemplate::new(200).set_body_string(caps))
        .mount(&torznab)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "tvsearch"))
        .respond_with(ResponseTemplate::new(200).set_body_string(feed_many(&[])))
        .expect(1)
        .mount(&torznab)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "search"))
        .respond_with(ResponseTemplate::new(200).set_body_string(feed_many(&[])))
        .expect(0)
        .mount(&torznab)
        .await;

    let app = App::new().await;
    let (show_id, episode_ids) = seed_custom_show(
        &app.state,
        "/shows-anime-no-text-search",
        "Example Show",
        78804,
        &[(1, 5, Some(5))],
    )
    .await;
    set_series_type(&app.state, show_id, "anime").await;
    add_indexer(&app.state, &torznab).await;

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/episodes/{}/releases", episode_ids[0]),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let requests = torznab.received_requests().await.unwrap();
    assert!(
        !requests.iter().any(|request| request
            .url
            .query_pairs()
            .any(|(key, value)| key == "t" && value == "search")),
        "a caps answer without q in search mode sends no t=search"
    );
    torznab.verify().await;
}

#[tokio::test]
async fn a_failing_anime_title_search_keeps_the_tvsearch_results() {
    let torznab = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "caps"))
        .respond_with(ResponseTemplate::new(200).set_body_string(JACKETT_CAPS))
        .mount(&torznab)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "tvsearch"))
        .respond_with(ResponseTemplate::new(200).set_body_string(feed(
            "Example.Show.S01E05.1080p.WEBDL.x264-GRP",
            "guid-tv",
            5_000_000_000,
        )))
        .expect(1)
        .mount(&torznab)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "search"))
        .respond_with(ResponseTemplate::new(500))
        .expect(1)
        .mount(&torznab)
        .await;

    let app = App::new().await;
    let (show_id, episode_ids) = seed_custom_show(
        &app.state,
        "/shows-anime-extra-failure",
        "Example Show",
        78804,
        &[(1, 5, Some(5))],
    )
    .await;
    set_series_type(&app.state, show_id, "anime").await;
    show_aliases::ActiveModel {
        show_id: Set(show_id),
        title: Set("Example Alias".into()),
        source: Set("metadata".into()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    add_indexer(&app.state, &torznab).await;

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/episodes/{}/releases", episode_ids[0]),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let releases = reply["releases"].as_array().expect("releases");
    assert_eq!(releases.len(), 1, "{reply}");
    assert_eq!(releases[0]["guid"], "guid-tv");
    assert_eq!(releases[0]["accepted"], true, "{reply}");
    assert_eq!(reply["indexerErrors"], json!([]), "{reply}");
    let requests = torznab.received_requests().await.unwrap();
    assert_eq!(
        requests
            .iter()
            .filter(|request| request
                .url
                .query_pairs()
                .any(|(key, value)| key == "t" && value == "search"))
            .count(),
        1,
        "the remaining extra queries stop after the first failure"
    );
    torznab.verify().await;
    let indexers = db::indexers::list(&app.state.db).await.unwrap();
    assert_eq!(indexers[0].model.consecutive_failures, 0);
    assert_eq!(indexers[0].model.backoff_until, None);
}

#[tokio::test]
async fn an_anime_season_zero_search_sends_no_title_search() {
    let torznab = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "caps"))
        .respond_with(ResponseTemplate::new(200).set_body_string(JACKETT_CAPS))
        .mount(&torznab)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "tvsearch"))
        .respond_with(ResponseTemplate::new(200).set_body_string(feed_many(&[])))
        .expect(1)
        .mount(&torznab)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "search"))
        .respond_with(ResponseTemplate::new(200).set_body_string(feed_many(&[])))
        .expect(0)
        .mount(&torznab)
        .await;

    let app = App::new().await;
    let (show_id, _) = seed_custom_show(
        &app.state,
        "/shows-anime-season-zero",
        "Example Show",
        78804,
        &[(0, 1, None)],
    )
    .await;
    set_series_type(&app.state, show_id, "anime").await;
    add_indexer(&app.state, &torznab).await;

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/shows/{show_id}/seasons/0/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let requests = torznab.received_requests().await.unwrap();
    assert!(
        !requests.iter().any(|request| request
            .url
            .query_pairs()
            .any(|(key, value)| key == "t" && value == "search")),
        "season 0 sends no t=search"
    );
    torznab.verify().await;
}

#[tokio::test]
async fn manual_tv_search_rejects_a_tagged_indexer_without_a_shared_show_tag() {
    let tagged = MockServer::start().await;
    mount_torznab_tvsearch(
        &tagged,
        feed_many(&[(
            "Example.Show.S01E02.1080p.BluRay.x264-TAG",
            "guid-tagged",
            5_000_000_000,
            HASH,
        )]),
        2,
    )
    .await;
    let open = MockServer::start().await;
    mount_torznab_tvsearch(
        &open,
        feed_many(&[(
            "Example.Show.S01E02.1080p.WEBDL.x264-OPEN",
            "guid-open",
            5_000_000_000,
            HASH2,
        )]),
        2,
    )
    .await;

    let app = App::new().await;
    let (show_id, episode_ids) = seed_show(&app.state, "/shows").await;
    let tag = db::tags::create(&app.state.db, "anime".into())
        .await
        .unwrap();
    add_tagged_indexer(&app.state, &tagged, vec![tag.id]).await;
    add_indexer(&app.state, &open).await;

    let path = format!("/api/v1/episodes/{}/releases", episode_ids[1]);
    let (status, reply) = app.owner(Method::GET, &path, None).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let releases = reply["releases"].as_array().expect("releases");
    assert_eq!(releases.len(), 2, "{reply}");
    let tagged_release = releases
        .iter()
        .find(|release| release["guid"] == "guid-tagged")
        .expect("tagged release");
    assert_eq!(tagged_release["accepted"], false, "{tagged_release}");
    let codes: Vec<_> = tagged_release["rejections"]
        .as_array()
        .unwrap()
        .iter()
        .map(|rejection| rejection["code"].as_str().unwrap())
        .collect();
    assert_eq!(codes, ["indexer_tags_mismatch"], "{tagged_release}");
    assert_eq!(
        tagged_release["rejections"][0]["reason"],
        "Indexer tags do not match any tag on the movie or show",
        "{tagged_release}"
    );
    let open_release = releases
        .iter()
        .find(|release| release["guid"] == "guid-open")
        .expect("open release");
    assert_eq!(open_release["accepted"], true, "{open_release}");

    show_tags::ActiveModel {
        show_id: Set(show_id),
        tag_id: Set(tag.id),
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    let (status, reply) = app.owner(Method::GET, &path, None).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let releases = reply["releases"].as_array().expect("releases");
    let tagged_release = releases
        .iter()
        .find(|release| release["guid"] == "guid-tagged")
        .expect("tagged release");
    assert_eq!(tagged_release["accepted"], true, "{tagged_release}");
}

#[tokio::test]
async fn manual_tv_search_groups_same_info_hash_from_two_indexers() {
    let alpha = MockServer::start().await;
    mount_torznab_tvsearch(
        &alpha,
        feed_many(&[(
            "Example.Show.S01E02.1080p.WEBDL.x264-SAME",
            "guid-alpha",
            5_000_000_000,
            HASH,
        )]),
        1,
    )
    .await;
    let beta = MockServer::start().await;
    mount_torznab_tvsearch(
        &beta,
        feed_many(&[(
            "Example.Show.S01E02.1080p.WEBDL.x264-SAME",
            "guid-beta",
            5_000_000_000,
            HASH,
        )]),
        1,
    )
    .await;

    let app = App::new().await;
    let (_show_id, episode_ids) = seed_show(&app.state, "/shows").await;
    add_indexer(&app.state, &alpha).await;
    let beta_id = db::indexers::create(
        &app.state.db,
        db::indexers::Values {
            name: "Beta Torznab".into(),
            kind: "torznab".into(),
            url: format!("{}/api", beta.uri()),
            api_key: db::secret::encrypt(&app.state.secrets, &db::secret::Secret::new("key")),
            categories: json!([]),
            tv_categories: json!([]),
            priority: 10,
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
    .unwrap()
    .model
    .id;

    let path = format!("/api/v1/episodes/{}/releases", episode_ids[1]);
    let (status, reply) = app.owner(Method::GET, &path, None).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let releases = reply["releases"].as_array().expect("releases");
    assert_eq!(releases.len(), 1, "{reply}");
    let release = &releases[0];
    assert_eq!(release["guid"], "guid-beta");
    assert_eq!(release["indexerName"], "Beta Torznab");
    let sources = release["sources"].as_array().expect("sources");
    assert_eq!(sources.len(), 2, "{release}");
    assert_eq!(sources[0]["id"], release["id"]);
    assert_eq!(sources[0]["guid"], "guid-beta");
    assert_eq!(sources[0]["indexerId"], beta_id);
    assert_eq!(sources[0]["accepted"], true);
    assert_eq!(sources[0]["rejections"], json!([]));
    assert_eq!(sources[1]["guid"], "guid-alpha");
    assert_eq!(sources[1]["indexerName"], "Alpha torznab");
    assert_eq!(sources[1]["accepted"], true);
    assert_eq!(sources[1]["rejections"], json!([]));

    let selected = app
        .state
        .search_cache
        .get(release["id"].as_str().unwrap())
        .expect("selected source cached");
    assert_eq!(selected.guid, "guid-beta");
    assert_eq!(selected.indexer_id, beta_id);
    let other = app
        .state
        .search_cache
        .get(sources[1]["id"].as_str().unwrap())
        .expect("other source cached");
    assert_eq!(other.guid, "guid-alpha");
}

#[tokio::test]
async fn manual_season_search_groups_same_pack_and_grabs_the_alternate_source() {
    let alpha = MockServer::start().await;
    mount_torznab_tvsearch(
        &alpha,
        feed(
            "Example.Show.S01.1080p.WEBDL.x264-SAME",
            "guid-alpha-pack",
            5_000_000_000,
        ),
        1,
    )
    .await;
    let beta = MockServer::start().await;
    mount_torznab_tvsearch(
        &beta,
        feed(
            "Example.Show.S01.1080p.WEBDL.x264-SAME",
            "guid-beta-pack",
            5_000_000_000,
        ),
        1,
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 1).await;

    let app = App::new().await;
    let (show_id, episode_ids) = seed_show(&app.state, "/shows-season-grouped").await;
    add_indexer(&app.state, &alpha).await;
    db::indexers::create(
        &app.state.db,
        db::indexers::Values {
            name: "Beta Torznab".into(),
            kind: "torznab".into(),
            url: format!("{}/api", beta.uri()),
            api_key: db::secret::encrypt(&app.state.secrets, &db::secret::Secret::new("key")),
            categories: json!([]),
            tv_categories: json!([]),
            priority: 10,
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
    let alpha_id = db::indexers::list(&app.state.db)
        .await
        .unwrap()
        .into_iter()
        .find(|indexer| indexer.model.name == "Alpha torznab")
        .expect("Alpha indexer")
        .model
        .id;
    add_client(&app.state, &qbittorrent).await;

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/shows/{show_id}/seasons/1/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let releases = reply["releases"].as_array().expect("releases");
    assert_eq!(releases.len(), 1, "{reply}");
    let release = &releases[0];
    assert_eq!(release["releaseType"], "season_pack");
    assert_eq!(release["episodeIds"], json!(episode_ids));
    assert_eq!(release["indexerName"], "Beta Torznab");
    let sources = release["sources"].as_array().expect("sources");
    assert_eq!(sources.len(), 2, "{release}");
    assert_eq!(sources[0]["id"], release["id"]);
    assert_eq!(sources[0]["guid"], "guid-beta-pack");
    assert_eq!(sources[0]["accepted"], true);
    assert_eq!(sources[0]["rejections"], json!([]));
    assert_eq!(sources[1]["guid"], "guid-alpha-pack");
    assert_eq!(sources[1]["indexerName"], "Alpha torznab");
    assert_eq!(sources[1]["accepted"], true);
    assert_eq!(sources[1]["rejections"], json!([]));

    let alternate_id = sources[1]["id"].as_str().unwrap().to_owned();
    let (status, grabbed) = app
        .owner(
            Method::POST,
            "/api/v1/releases/grab",
            Some(json!({ "id": alternate_id })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{grabbed}");
    let download_id = grabbed["downloadId"].as_i64().unwrap() as i32;
    let download = db::downloads::find(&app.state.db, download_id)
        .await
        .unwrap()
        .expect("download row");
    assert_eq!(download.indexer_id, Some(alpha_id));
    let linked = db::shows::episodes_of_download(&app.state.db, download_id)
        .await
        .unwrap();
    assert_eq!(
        linked.iter().map(|episode| episode.id).collect::<Vec<_>>(),
        episode_ids
    );
    assert!(
        app.state.search_cache.get(&alternate_id).is_none(),
        "the grabbed source id is spent"
    );
    qbittorrent.verify().await;
}

#[tokio::test]
async fn tv_proper_and_v2_do_not_group_with_the_original() {
    let alpha = MockServer::start().await;
    mount_torznab_tvsearch(
        &alpha,
        feed_many(&[
            (
                "Example.Show.S01E02.1080p.WEBDL.x264-GRP",
                "alpha-original",
                5_000_000_000,
                HASH,
            ),
            (
                "Example.Show.S01E02.1080p.WEBDL.x264-GRP2",
                "alpha-original-other",
                5_000_000_000,
                HASH2,
            ),
        ]),
        1,
    )
    .await;
    let beta = MockServer::start().await;
    mount_torznab_tvsearch(
        &beta,
        feed_many(&[
            (
                "Example.Show.S01E02.PROPER.1080p.WEBDL.x264-GRP",
                "beta-proper",
                5_000_000_000,
                HASH,
            ),
            (
                "Example.Show.S01E02.v2.1080p.WEBDL.x264-GRP2",
                "beta-v2",
                5_000_000_000,
                HASH2,
            ),
        ]),
        1,
    )
    .await;

    let app = App::new().await;
    let (_show_id, episode_ids) = seed_show(&app.state, "/shows-revisions").await;
    add_indexer(&app.state, &alpha).await;
    db::indexers::create(
        &app.state.db,
        db::indexers::Values {
            name: "Beta Torznab".into(),
            kind: "torznab".into(),
            url: format!("{}/api", beta.uri()),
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

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/episodes/{}/releases", episode_ids[1]),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let releases = reply["releases"].as_array().expect("releases");
    assert_eq!(releases.len(), 4, "{reply}");
    for guid in [
        "alpha-original",
        "alpha-original-other",
        "beta-proper",
        "beta-v2",
    ] {
        let release = releases
            .iter()
            .find(|release| release["guid"] == guid)
            .unwrap_or_else(|| panic!("missing {guid}: {reply}"));
        assert_eq!(
            release["sources"].as_array().unwrap().len(),
            1,
            "{guid} must not group across the revision: {release}"
        );
    }
}

#[tokio::test]
async fn a_blocklisted_show_release_is_rejected_until_its_entry_is_deleted() {
    let torznab = MockServer::start().await;
    mount_torznab_tvsearch(
        &torznab,
        feed(
            "Example.Show.S01E02.1080p.WEBDL.x264-GRP",
            "guid-ep2",
            5_000_000_000,
        ),
        2,
    )
    .await;

    let app = App::new().await;
    let (show_id, episode_ids) = seed_show(&app.state, "/shows").await;
    add_indexer(&app.state, &torznab).await;
    let episode_id = episode_ids[1];

    // The same release fails once and lands on the show's blocklist.
    let download = db::downloads::create_for_show(
        &app.state.db,
        db::downloads::NewShowDownload {
            show_id,
            show_profile_id: None,
            episode_ids: vec![episode_id],
            indexer_id: None,
            download_client_id: None,
            client_download_id: HASH.into(),
            release_title: "Example.Show.S01E02.1080p.WEBDL.x264-GRP".into(),
            quality_id: 3,
            custom_format_score: 0,
            size: 5_000_000_000,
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
    let blocked = db::downloads::list_blocklist_for_show(&app.state.db, show_id)
        .await
        .unwrap();
    assert_eq!(blocked.len(), 1);
    assert_eq!(blocked[0].show_id, Some(show_id));
    assert_eq!(blocked[0].movie_id, None);

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/episodes/{episode_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let releases = reply["releases"].as_array().expect("releases");
    assert_eq!(releases.len(), 1, "{reply}");
    assert_eq!(releases[0]["accepted"], false, "{reply}");
    let codes: Vec<_> = releases[0]["rejections"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["code"].as_str().unwrap())
        .collect();
    assert_eq!(codes, ["blocklisted"], "{reply}");

    // Deleting the blocklist entry makes the release grabbable again.
    assert!(
        db::downloads::delete_blocklist(&app.state.db, blocked[0].id)
            .await
            .unwrap()
    );
    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/episodes/{episode_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let releases = reply["releases"].as_array().expect("releases");
    assert_eq!(releases[0]["accepted"], true, "{reply}");
}

#[tokio::test]
async fn a_season_search_grabs_a_pack_covering_every_episode() {
    let torznab = MockServer::start().await;
    mount_torznab_tvsearch(
        &torznab,
        feed(
            "Example.Show.S01.1080p.WEBDL.x264-GRP",
            "guid-pack",
            15_000_000_000,
        ),
        1,
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 1).await;

    let app = App::new().await;
    let (show_id, episode_ids) = seed_show(&app.state, "/shows").await;
    add_indexer(&app.state, &torznab).await;
    add_client(&app.state, &qbittorrent).await;

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/shows/{show_id}/seasons/1/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let releases = reply["releases"].as_array().expect("releases");
    assert_eq!(releases.len(), 1, "{reply}");
    assert_eq!(releases[0]["accepted"], true, "{reply}");
    assert_eq!(releases[0]["releaseType"], "season_pack");
    assert_eq!(releases[0]["episodeIds"], json!(episode_ids));

    let release_id = releases[0]["id"].as_str().unwrap().to_owned();
    let (status, grabbed) = app
        .owner(
            Method::POST,
            "/api/v1/releases/grab",
            Some(json!({ "id": release_id })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{grabbed}");
    let download_id = grabbed["downloadId"].as_i64().unwrap() as i32;
    let linked = db::shows::episodes_of_download(&app.state.db, download_id)
        .await
        .unwrap();
    assert_eq!(
        linked.iter().map(|e| e.id).collect::<Vec<_>>(),
        episode_ids,
        "a pack grab links every episode of the season"
    );
}

#[tokio::test]
async fn a_season_pack_grab_sends_the_season_pack_seed_time() {
    let torznab = MockServer::start().await;
    mount_torznab_tvsearch(
        &torznab,
        feed(
            "Example.Show.S01.1080p.WEBDL.x264-GRP",
            "guid-pack-seed",
            15_000_000_000,
        ),
        1,
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 1).await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&qbittorrent)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/setShareLimits"))
        .and(body_string_contains(format!("hashes={HASH}")))
        .and(body_string_contains("seedingTimeLimit=240"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&qbittorrent)
        .await;

    let app = App::new().await;
    let (show_id, _) = seed_show(&app.state, "/shows").await;
    add_indexer(&app.state, &torznab).await;
    add_client(&app.state, &qbittorrent).await;
    update_indexer(&app.state, |model| {
        model.seed_time_minutes = Set(Some(90));
        model.season_pack_seed_time_minutes = Set(Some(240));
    })
    .await;

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/shows/{show_id}/seasons/1/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let release_id = reply["releases"][0]["id"].as_str().unwrap().to_owned();
    let (status, grabbed) = app
        .owner(
            Method::POST,
            "/api/v1/releases/grab",
            Some(json!({ "id": release_id })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{grabbed}");
    let download = db::downloads::find(
        &app.state.db,
        grabbed["downloadId"].as_i64().unwrap() as i32,
    )
    .await
    .unwrap()
    .expect("the season pack download row");
    let obligation = db::downloads::stored_seed_obligation(&download)
        .obligation()
        .expect("stored obligation");
    assert_eq!(obligation.minimum_ratio, None);
    assert_eq!(obligation.minimum_seed_time_seconds, Some(240 * 60));
    qbittorrent.verify().await;
}

#[tokio::test]
async fn tv_search_uses_the_indexer_minimum_seeders() {
    let torznab = MockServer::start().await;
    mount_torznab_tvsearch(
        &torznab,
        feed(
            "Example.Show.S01E02.1080p.WEBDL.x264-GRP",
            "guid-seeders",
            5_000_000_000,
        ),
        1,
    )
    .await;

    let app = App::new().await;
    let (_, episode_ids) = seed_show(&app.state, "/shows-minimum-seeders").await;
    add_indexer(&app.state, &torznab).await;
    update_indexer(&app.state, |model| {
        model.minimum_seeders = Set(Some(100));
    })
    .await;

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/episodes/{}/releases", episode_ids[1]),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let release = &reply["releases"][0];
    assert_eq!(release["accepted"], false, "{reply}");
    assert_eq!(
        release["rejections"][0]["code"], "too_few_seeders",
        "{reply}"
    );
    let reason = release["rejections"][0]["reason"].as_str().unwrap();
    assert!(reason.contains("indexer minimum of 100"), "{reason}");
}

#[tokio::test]
async fn a_grab_for_an_episode_at_its_cutoff_is_refused() {
    let torznab = MockServer::start().await;
    mount_torznab_tvsearch(
        &torznab,
        feed(
            "Example.Show.S01E02.1080p.Bluray.x264-GRP",
            "guid-ep2-cutoff",
            5_000_000_000,
        ),
        1,
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 0).await;

    let app = App::new().await;
    let (show_id, episode_ids) = seed_show(&app.state, "/shows-cutoff").await;
    let profile_id = attach_import_show_profile(&app.state, show_id).await;
    add_indexer(&app.state, &torznab).await;
    add_client(&app.state, &qbittorrent).await;
    let episode_id = episode_ids[1];

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/episodes/{episode_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let release_id = reply["releases"][0]["id"].as_str().unwrap().to_owned();
    assert_eq!(reply["releases"][0]["accepted"], true, "{reply}");

    // Another download imports a file that meets the default TV cutoff of
    // Bluray-1080p (quality 7) before the cached release is grabbed.
    db::shows::adopt_episode_files(
        &app.state.db,
        show_id,
        profile_id,
        &[db::shows::AdoptedEpisodeFile {
            relative_path: "Season 1/Example.Show.S01E02.1080p.Bluray.x264-GRP.mkv".into(),
            size: 5_000_000_000,
            quality_id: 7,
            release_group: Some("GRP".into()),
            scene_name: Some("Example.Show.S01E02.1080p.Bluray.x264-GRP".into()),
            languages: Vec::new(),
            episodes: vec![(1, 2)],
            indexer_flags: None,
        }],
    )
    .await
    .unwrap();

    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/releases/grab",
            Some(json!({ "id": release_id })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["code"], "validation", "{reply}");
    assert!(
        reply["detail"].as_str().unwrap().contains("cutoff"),
        "{reply}"
    );
    assert!(
        downloads::Entity::find()
            .all(&app.state.db)
            .await
            .unwrap()
            .is_empty(),
        "no download was recorded"
    );
    assert!(
        app.state.search_cache.get(&release_id).is_some(),
        "a refused grab keeps the cache entry"
    );
    qbittorrent.verify().await;
}

#[tokio::test]
async fn a_pack_grab_is_accepted_while_one_covered_episode_is_wanted() {
    let torznab = MockServer::start().await;
    mount_torznab_tvsearch(
        &torznab,
        feed(
            "Example.Show.S01.1080p.Bluray.x264-GRP",
            "guid-pack-partial",
            15_000_000_000,
        ),
        1,
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 1).await;

    let app = App::new().await;
    let (show_id, episode_ids) = seed_show(&app.state, "/shows-pack-partial").await;
    let profile_id = attach_import_show_profile(&app.state, show_id).await;
    add_indexer(&app.state, &torznab).await;
    add_client(&app.state, &qbittorrent).await;

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/shows/{show_id}/seasons/1/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let release_id = reply["releases"][0]["id"].as_str().unwrap().to_owned();
    assert_eq!(reply["releases"][0]["accepted"], true, "{reply}");

    // Two covered episodes already have their cutoff file; the third is
    // still missing and wanted.
    db::shows::adopt_episode_files(
        &app.state.db,
        show_id,
        profile_id,
        &[
            db::shows::AdoptedEpisodeFile {
                relative_path: "Season 1/Example.Show.S01E01.1080p.Bluray.x264-GRP.mkv".into(),
                size: 5_000_000_000,
                quality_id: 7,
                release_group: Some("GRP".into()),
                scene_name: Some("Example.Show.S01E01.1080p.Bluray.x264-GRP".into()),
                languages: Vec::new(),
                episodes: vec![(1, 1)],
                indexer_flags: None,
            },
            db::shows::AdoptedEpisodeFile {
                relative_path: "Season 1/Example.Show.S01E02.1080p.Bluray.x264-GRP.mkv".into(),
                size: 5_000_000_000,
                quality_id: 7,
                release_group: Some("GRP".into()),
                scene_name: Some("Example.Show.S01E02.1080p.Bluray.x264-GRP".into()),
                languages: Vec::new(),
                episodes: vec![(1, 2)],
                indexer_flags: None,
            },
        ],
    )
    .await
    .unwrap();

    let (status, grabbed) = app
        .owner(
            Method::POST,
            "/api/v1/releases/grab",
            Some(json!({ "id": release_id })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{grabbed}");
    let download_id = grabbed["downloadId"].as_i64().unwrap() as i32;
    let linked = db::shows::episodes_of_download(&app.state.db, download_id)
        .await
        .unwrap();
    assert_eq!(
        linked.iter().map(|e| e.id).collect::<Vec<_>>(),
        episode_ids,
        "the accepted pack still covers every episode"
    );
    qbittorrent.verify().await;
}

#[tokio::test]
async fn a_pack_grab_is_refused_when_no_covered_episode_is_wanted() {
    let torznab = MockServer::start().await;
    mount_torznab_tvsearch(
        &torznab,
        feed(
            "Example.Show.S01.1080p.Bluray.x264-GRP",
            "guid-pack-cutoff",
            15_000_000_000,
        ),
        1,
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 0).await;

    let app = App::new().await;
    let (show_id, _episode_ids) = seed_show(&app.state, "/shows-pack-cutoff").await;
    let profile_id = attach_import_show_profile(&app.state, show_id).await;
    add_indexer(&app.state, &torznab).await;
    add_client(&app.state, &qbittorrent).await;

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/shows/{show_id}/seasons/1/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let release_id = reply["releases"][0]["id"].as_str().unwrap().to_owned();

    let files: Vec<_> = (1..=3)
        .map(|number| db::shows::AdoptedEpisodeFile {
            relative_path: format!(
                "Season 1/Example.Show.S01E{number:02}.1080p.Bluray.x264-GRP.mkv"
            ),
            size: 5_000_000_000,
            quality_id: 7,
            release_group: Some("GRP".into()),
            scene_name: Some(format!(
                "Example.Show.S01E{number:02}.1080p.Bluray.x264-GRP"
            )),
            languages: Vec::new(),
            episodes: vec![(1, number)],
            indexer_flags: None,
        })
        .collect();
    db::shows::adopt_episode_files(&app.state.db, show_id, profile_id, &files)
        .await
        .unwrap();

    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/releases/grab",
            Some(json!({ "id": release_id })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["code"], "validation", "{reply}");
    qbittorrent.verify().await;
}

#[tokio::test]
async fn a_grab_that_is_still_a_valid_upgrade_is_accepted() {
    let torznab = MockServer::start().await;
    mount_torznab_tvsearch(
        &torznab,
        feed(
            "Example.Show.S01E02.1080p.Bluray.x264-GRP",
            "guid-ep2-upgrade",
            5_000_000_000,
        ),
        1,
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 1).await;

    let app = App::new().await;
    let (show_id, episode_ids) = seed_show(&app.state, "/shows-upgrade").await;
    let profile_id = attach_import_show_profile(&app.state, show_id).await;
    add_indexer(&app.state, &torznab).await;
    add_client(&app.state, &qbittorrent).await;
    let episode_id = episode_ids[1];

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/episodes/{episode_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let release_id = reply["releases"][0]["id"].as_str().unwrap().to_owned();

    // The episode has a WEBDL-1080p file (quality 3), below the default
    // Bluray-1080p cutoff, while upgrades are allowed.
    db::shows::adopt_episode_files(
        &app.state.db,
        show_id,
        profile_id,
        &[db::shows::AdoptedEpisodeFile {
            relative_path: "Season 1/Example.Show.S01E02.1080p.WEBDL.x264-GRP.mkv".into(),
            size: 4_000_000_000,
            quality_id: 3,
            release_group: Some("GRP".into()),
            scene_name: Some("Example.Show.S01E02.1080p.WEBDL.x264-GRP".into()),
            languages: Vec::new(),
            episodes: vec![(1, 2)],
            indexer_flags: None,
        }],
    )
    .await
    .unwrap();

    let (status, grabbed) = app
        .owner(
            Method::POST,
            "/api/v1/releases/grab",
            Some(json!({ "id": release_id })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{grabbed}");
    let download_id = grabbed["downloadId"].as_i64().unwrap() as i32;
    let linked = db::shows::episodes_of_download(&app.state.db, download_id)
        .await
        .unwrap();
    assert_eq!(
        linked.iter().map(|e| e.id).collect::<Vec<_>>(),
        [episode_id]
    );
    qbittorrent.verify().await;
}

#[tokio::test]
async fn a_proper_episode_grab_upgrades_a_file_at_cutoff() {
    let torznab = MockServer::start().await;
    mount_torznab_tvsearch(
        &torznab,
        feed(
            "Example.Show.S01E02.PROPER.1080p.Bluray.x264-GRP",
            "guid-ep2-proper",
            5_000_000_000,
        ),
        1,
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 1).await;

    let app = App::new().await;
    let (show_id, episode_ids) = seed_show(&app.state, "/shows-proper").await;
    add_indexer(&app.state, &torznab).await;
    add_client(&app.state, &qbittorrent).await;
    let episode_id = episode_ids[1];

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/episodes/{episode_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let release_id = reply["releases"][0]["id"].as_str().unwrap().to_owned();
    assert_eq!(reply["releases"][0]["accepted"], true, "{reply}");

    add_show_file(
        &app.state,
        show_id,
        None,
        vec![episode_id],
        7,
        "Example.Show.S01E02.1080p.Bluray.x264-GRP",
    )
    .await;

    let (status, grabbed) = app
        .owner(
            Method::POST,
            "/api/v1/releases/grab",
            Some(json!({ "id": release_id })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{grabbed}");
    let download_id = grabbed["downloadId"].as_i64().unwrap() as i32;
    let linked = db::shows::episodes_of_download(&app.state.db, download_id)
        .await
        .unwrap();
    assert_eq!(
        linked.iter().map(|e| e.id).collect::<Vec<_>>(),
        [episode_id]
    );
    qbittorrent.verify().await;
}

#[tokio::test]
async fn a_grab_is_refused_when_the_release_covers_fewer_episodes_than_the_existing_file() {
    let torznab = MockServer::start().await;
    mount_torznab_tvsearch(
        &torznab,
        feed(
            "Example.Show.S01E02.1080p.Bluray.x264-GRP",
            "guid-ep2-covers",
            5_000_000_000,
        ),
        1,
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 0).await;

    let app = App::new().await;
    let (show_id, episode_ids) = seed_show(&app.state, "/shows-covers").await;
    add_indexer(&app.state, &torznab).await;
    add_client(&app.state, &qbittorrent).await;
    let episode_id = episode_ids[1];

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/episodes/{episode_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let release_id = reply["releases"][0]["id"].as_str().unwrap().to_owned();
    assert_eq!(reply["releases"][0]["accepted"], true, "{reply}");

    add_show_file(
        &app.state,
        show_id,
        None,
        vec![episode_ids[0], episode_id],
        3,
        "Example.Show.S01E01E02.1080p.WEBDL.x264-GRP",
    )
    .await;

    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/releases/grab",
            Some(json!({ "id": release_id })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["errors"][0]["field"], "id", "{reply}");
    assert!(
        reply["detail"].as_str().unwrap().contains("covers fewer"),
        "{reply}"
    );
    assert!(
        downloads::Entity::find()
            .all(&app.state.db)
            .await
            .unwrap()
            .is_empty()
    );
    qbittorrent.verify().await;
}

#[tokio::test]
async fn a_grab_is_refused_when_the_show_profile_disables_upgrades() {
    let torznab = MockServer::start().await;
    mount_torznab_tvsearch(
        &torznab,
        feed(
            "Example.Show.S01E02.1080p.Bluray.x264-GRP",
            "guid-ep2-no-upgrades",
            5_000_000_000,
        ),
        1,
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 0).await;

    let app = App::new().await;
    let (show_id, episode_ids) = seed_show(&app.state, "/shows-no-upgrades").await;
    add_indexer(&app.state, &torznab).await;
    add_client(&app.state, &qbittorrent).await;
    let profile_id = show_profile_id_by_name(&app.state, "Any").await;
    let profile = quality_profiles::Entity::find_by_id(profile_id)
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    let mut profile: quality_profiles::ActiveModel = profile.into();
    profile.upgrade_allowed = Set(false);
    profile.update(&app.state.db).await.unwrap();
    let episode_id = episode_ids[1];

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/episodes/{episode_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let release_id = reply["releases"][0]["id"].as_str().unwrap().to_owned();
    assert_eq!(reply["releases"][0]["accepted"], true, "{reply}");

    add_show_file(
        &app.state,
        show_id,
        None,
        vec![episode_id],
        3,
        "Example.Show.S01E02.1080p.WEBDL.x264-GRP",
    )
    .await;

    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/releases/grab",
            Some(json!({ "id": release_id })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["errors"][0]["field"], "id", "{reply}");
    let detail = reply["detail"].as_str().unwrap();
    assert!(detail.contains("does not allow upgrades"), "{reply}");
    assert!(!detail.contains("cutoff"), "{reply}");
    assert!(
        downloads::Entity::find()
            .all(&app.state.db)
            .await
            .unwrap()
            .is_empty()
    );
    qbittorrent.verify().await;
}

#[tokio::test]
async fn a_grab_after_a_default_profile_search_keeps_the_built_in_profile() {
    let torznab = MockServer::start().await;
    mount_torznab_tvsearch(
        &torznab,
        feed(
            "Example.Show.S01E02.1080p.Bluray.x264-GRP",
            "guid-ep2-profile-changed",
            5_000_000_000,
        ),
        1,
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 1).await;

    let app = App::new().await;
    let (show_id, episode_ids) = seed_show(&app.state, "/shows-profile-changed").await;
    add_indexer(&app.state, &torznab).await;
    add_client(&app.state, &qbittorrent).await;
    let any_id = show_profile_id_by_name(&app.state, "Any").await;
    db::profiles::delete(&app.state.db, any_id).await.unwrap();
    let episode_id = episode_ids[1];

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/episodes/{episode_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["qualityProfileId"], 0, "{reply}");
    let release_id = reply["releases"][0]["id"].as_str().unwrap().to_owned();
    assert_eq!(reply["releases"][0]["accepted"], true, "{reply}");

    // A stored profile added after the search would refuse upgrades, while
    // the built-in default profile the search used still accepts this one.
    let _ = create_show_profile(&app.state, "Added Later", false, 0).await;
    add_show_file(
        &app.state,
        show_id,
        None,
        vec![episode_id],
        3,
        "Example.Show.S01E02.1080p.WEBDL.x264-GRP",
    )
    .await;

    let (status, grabbed) = app
        .owner(
            Method::POST,
            "/api/v1/releases/grab",
            Some(json!({ "id": release_id })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{grabbed}");
    qbittorrent.verify().await;
}

#[tokio::test]
async fn a_grab_is_refused_when_the_show_quality_profile_is_deleted() {
    let torznab = MockServer::start().await;
    mount_torznab_tvsearch(
        &torznab,
        feed(
            "Example.Show.S01E02.1080p.Bluray.x264-GRP",
            "guid-ep2-profile-deleted",
            5_000_000_000,
        ),
        1,
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 0).await;

    let app = App::new().await;
    let (_show_id, episode_ids) = seed_show(&app.state, "/shows-profile-deleted").await;
    add_indexer(&app.state, &torznab).await;
    add_client(&app.state, &qbittorrent).await;
    let episode_id = episode_ids[1];

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/episodes/{episode_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let release_id = reply["releases"][0]["id"].as_str().unwrap().to_owned();
    let any_id = show_profile_id_by_name(&app.state, "Any").await;
    db::profiles::delete(&app.state.db, any_id).await.unwrap();

    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/releases/grab",
            Some(json!({ "id": release_id })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["errors"][0]["field"], "id", "{reply}");
    assert!(
        reply["detail"].as_str().unwrap().contains("deleted"),
        "{reply}"
    );
    assert!(app.state.search_cache.get(&release_id).is_some());
    qbittorrent.verify().await;
}

#[tokio::test]
async fn a_grab_is_refused_when_the_show_quality_profile_is_detached() {
    let torznab = MockServer::start().await;
    mount_torznab_tvsearch(
        &torznab,
        feed(
            "Example.Show.S01E02.1080p.Bluray.x264-GRP",
            "guid-ep2-profile-detached",
            5_000_000_000,
        ),
        1,
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 0).await;

    let app = App::new().await;
    let (show_id, episode_ids) = seed_show(&app.state, "/shows-profile-detached").await;
    add_indexer(&app.state, &torznab).await;
    add_client(&app.state, &qbittorrent).await;
    let any_id = show_profile_id_by_name(&app.state, "Any").await;
    let other_id = create_show_profile(&app.state, "Other", true, 0).await;
    db::shows::add_profile(&app.state.db, show_id, any_id)
        .await
        .unwrap();
    db::shows::add_profile(&app.state.db, show_id, other_id)
        .await
        .unwrap();
    let link = db::shows::profile_link(&app.state.db, show_id, other_id)
        .await
        .unwrap()
        .expect("the other profile is attached");
    let episode_id = episode_ids[1];

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/episodes/{episode_id}/releases?profileId={other_id}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["showProfileId"], link.id, "{reply}");
    let release_id = reply["releases"][0]["id"].as_str().unwrap().to_owned();
    db::shows::remove_profile(&app.state.db, show_id, link.id)
        .await
        .unwrap();

    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/releases/grab",
            Some(json!({ "id": release_id })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["errors"][0]["field"], "id", "{reply}");
    assert!(
        reply["detail"].as_str().unwrap().contains("attached"),
        "{reply}"
    );
    assert!(app.state.search_cache.get(&release_id).is_some());

    // Reattaching the same profile makes a new link, so the cached link is
    // a profile change.
    db::shows::add_profile(&app.state.db, show_id, other_id)
        .await
        .unwrap();
    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/releases/grab",
            Some(json!({ "id": release_id })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["errors"][0]["field"], "id", "{reply}");
    assert!(
        reply["detail"]
            .as_str()
            .unwrap()
            .contains("profile changed"),
        "{reply}"
    );
    assert!(app.state.search_cache.get(&release_id).is_some());
    qbittorrent.verify().await;
}

#[tokio::test]
async fn a_grab_ignores_another_show_profiles_cutoff_file() {
    let torznab = MockServer::start().await;
    mount_torznab_tvsearch(
        &torznab,
        feed(
            "Example.Show.S01E02.1080p.Bluray.x264-GRP",
            "guid-ep2-profile-isolation",
            5_000_000_000,
        ),
        1,
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 1).await;

    let app = App::new().await;
    let (show_id, episode_ids) = seed_show(&app.state, "/shows-profile-isolation").await;
    add_indexer(&app.state, &torznab).await;
    add_client(&app.state, &qbittorrent).await;
    let any_id = show_profile_id_by_name(&app.state, "Any").await;
    let other_id = create_show_profile(&app.state, "Other", true, 0).await;
    db::shows::add_profile(&app.state.db, show_id, any_id)
        .await
        .unwrap();
    db::shows::add_profile(&app.state.db, show_id, other_id)
        .await
        .unwrap();
    let any_link = db::shows::profile_link(&app.state.db, show_id, any_id)
        .await
        .unwrap()
        .unwrap();
    let other_link = db::shows::profile_link(&app.state.db, show_id, other_id)
        .await
        .unwrap()
        .unwrap();
    let episode_id = episode_ids[1];
    add_show_file(
        &app.state,
        show_id,
        Some(any_link.id),
        vec![episode_id],
        7,
        "Example.Show.S01E02.1080p.Bluray.x264-GRP",
    )
    .await;

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/episodes/{episode_id}/releases?profileId={other_id}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["releases"][0]["accepted"], true, "{reply}");
    let release_id = reply["releases"][0]["id"].as_str().unwrap().to_owned();

    let (status, grabbed) = app
        .owner(
            Method::POST,
            "/api/v1/releases/grab",
            Some(json!({ "id": release_id })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{grabbed}");
    let download_id = grabbed["downloadId"].as_i64().unwrap() as i32;
    let download = db::downloads::find(&app.state.db, download_id)
        .await
        .unwrap()
        .expect("the download row exists");
    assert_eq!(download.show_profile_id, Some(other_link.id));
    qbittorrent.verify().await;
}

async fn add_show_custom_format(state: &AppState, profile_id: i32, score: i32) {
    let format = custom_formats::ActiveModel {
        name: Set("Good Group".into()),
        media_kind: Set("show".into()),
        include_when_renaming: Set(false),
        specifications: Set(json!([{
            "name": "Good Group",
            "implementation": "ReleaseGroupSpecification",
            "negate": false,
            "required": true,
            "fields": [{ "name": "value", "value": "^GOOD$" }]
        }])),
        trash_id: Set(None),
        trash_synced: Set(false),
        created_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&state.db)
    .await
    .unwrap();
    quality_profile_custom_formats::ActiveModel {
        quality_profile_id: Set(profile_id),
        custom_format_id: Set(format.id),
        score: Set(score),
    }
    .insert(&state.db)
    .await
    .unwrap();
}

#[tokio::test]
async fn a_grab_accepts_a_custom_format_score_upgrade() {
    let torznab = MockServer::start().await;
    mount_torznab_tvsearch(
        &torznab,
        feed(
            "Example.Show.S01E02.1080p.Bluray.x264-GOOD",
            "guid-ep2-score-upgrade",
            5_000_000_000,
        ),
        1,
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 1).await;

    let app = App::new().await;
    let (show_id, episode_ids) = seed_show(&app.state, "/shows-score-upgrade").await;
    add_indexer(&app.state, &torznab).await;
    add_client(&app.state, &qbittorrent).await;
    let profile_id = show_profile_id_by_name(&app.state, "Any").await;
    let profile = quality_profiles::Entity::find_by_id(profile_id)
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    let mut profile: quality_profiles::ActiveModel = profile.into();
    profile.cutoff_format_score = Set(10);
    profile.update(&app.state.db).await.unwrap();
    add_show_custom_format(&app.state, profile_id, 10).await;
    let episode_id = episode_ids[1];

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/episodes/{episode_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["releases"][0]["accepted"], true, "{reply}");
    assert_eq!(
        reply["releases"][0]["score"]["customFormatScore"], 10,
        "{reply}"
    );
    let release_id = reply["releases"][0]["id"].as_str().unwrap().to_owned();

    add_show_file(
        &app.state,
        show_id,
        None,
        vec![episode_id],
        7,
        "Example.Show.S01E02.1080p.Bluray.x264-OLD",
    )
    .await;

    let (status, grabbed) = app
        .owner(
            Method::POST,
            "/api/v1/releases/grab",
            Some(json!({ "id": release_id })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{grabbed}");
    qbittorrent.verify().await;
}

#[tokio::test]
async fn a_grab_is_refused_when_the_custom_format_score_cutoff_is_met() {
    let torznab = MockServer::start().await;
    mount_torznab_tvsearch(
        &torznab,
        feed(
            "Example.Show.S01E02.1080p.Bluray.x264-GOOD",
            "guid-ep2-score-cutoff",
            5_000_000_000,
        ),
        1,
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 0).await;

    let app = App::new().await;
    let (show_id, episode_ids) = seed_show(&app.state, "/shows-score-cutoff").await;
    add_indexer(&app.state, &torznab).await;
    add_client(&app.state, &qbittorrent).await;
    let profile_id = show_profile_id_by_name(&app.state, "Any").await;
    let profile = quality_profiles::Entity::find_by_id(profile_id)
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    let mut profile: quality_profiles::ActiveModel = profile.into();
    profile.cutoff_format_score = Set(10);
    profile.update(&app.state.db).await.unwrap();
    add_show_custom_format(&app.state, profile_id, 10).await;
    let episode_id = episode_ids[1];

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/episodes/{episode_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let release_id = reply["releases"][0]["id"].as_str().unwrap().to_owned();
    assert_eq!(reply["releases"][0]["accepted"], true, "{reply}");

    add_show_file(
        &app.state,
        show_id,
        None,
        vec![episode_id],
        7,
        "Example.Show.S01E02.1080p.Bluray.x264-GOOD",
    )
    .await;

    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/releases/grab",
            Some(json!({ "id": release_id })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["errors"][0]["field"], "id", "{reply}");
    assert!(
        reply["detail"].as_str().unwrap().contains("cutoff"),
        "{reply}"
    );
    qbittorrent.verify().await;
}

#[tokio::test]
async fn a_season_search_scores_a_pack_with_a_show_custom_format() {
    let torznab = MockServer::start().await;
    mount_torznab_tvsearch(
        &torznab,
        feed(
            "Example.Show.Alias.S01.1080p.WEBDL.x264-GRP",
            "guid-pack-scored",
            15_000_000_000,
        ),
        1,
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 1).await;

    let app = App::new().await;
    let (show_id, _episode_ids) = seed_show(&app.state, "/shows").await;
    add_indexer(&app.state, &torznab).await;
    add_client(&app.state, &qbittorrent).await;
    show_aliases::ActiveModel {
        show_id: Set(show_id),
        title: Set("Example Show Alias".into()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    let format = custom_formats::ActiveModel {
        name: Set("Season Pack".into()),
        media_kind: Set("show".into()),
        include_when_renaming: Set(false),
        specifications: Set(json!([{
            "name": "Season Pack",
            "implementation": "ReleaseTypeSpecification",
            "negate": false,
            "required": true,
            "fields": [{ "name": "value", "value": 3 }]
        }])),
        trash_id: Set(None),
        trash_synced: Set(false),
        created_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    let profiles = db::profiles::list_for_kind(&app.state.db, db::profiles::SHOW)
        .await
        .unwrap();
    let profile = profiles
        .iter()
        .find(|profile| profile.name == "Any")
        .expect("the seeded Any show profile");
    quality_profile_custom_formats::ActiveModel {
        quality_profile_id: Set(profile.id),
        custom_format_id: Set(format.id),
        score: Set(25),
    }
    .insert(&app.state.db)
    .await
    .unwrap();

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/shows/{show_id}/seasons/1/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let releases = reply["releases"].as_array().expect("releases");
    assert_eq!(releases.len(), 1, "{reply}");
    assert_eq!(releases[0]["accepted"], true, "{reply}");
    assert_eq!(releases[0]["releaseType"], "season_pack");
    assert_eq!(releases[0]["score"]["customFormatScore"], 25, "{reply}");

    let release_id = releases[0]["id"].as_str().unwrap().to_owned();
    let (status, grabbed) = app
        .owner(
            Method::POST,
            "/api/v1/releases/grab",
            Some(json!({ "id": release_id })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{grabbed}");
    let download_id = grabbed["downloadId"].as_i64().unwrap() as i32;
    let download = db::downloads::find(&app.state.db, download_id)
        .await
        .unwrap()
        .expect("download row");
    assert_eq!(download.custom_format_score, 25);
}

#[tokio::test]
async fn a_missing_search_grabs_once_per_show_profile_and_counts_each_search() {
    let torznab = MockServer::start().await;
    mount_torznab_tvsearch(
        &torznab,
        feed_many(&[
            (
                "Example.Show.S01E01.1080p.BluRay.x264-GRP",
                "guid-profile-primary",
                5_000_000_000,
                HASH,
            ),
            (
                "Example.Show.S01E01.1080p.WEBDL.x264-GRP",
                "guid-profile-second",
                5_000_000_000,
                HASH2,
            ),
        ]),
        2,
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 2).await;

    let app = App::new().await;
    let (show_id, _episode_ids) = seed_show(&app.state, "/shows-missing-profiles").await;
    add_indexer(&app.state, &torznab).await;
    add_client(&app.state, &qbittorrent).await;
    let (primary, primary_quality) = attach_show_profile(&app, show_id, None).await;
    let (second, second_quality) = attach_show_profile(&app, show_id, Some("Second")).await;
    set_show_profile_quality(&app.state, primary_quality, 7).await;
    set_show_profile_quality(&app.state, second_quality, 3).await;
    db::settings::set_i64(&app.state.db, api::missing_search::INDEXER_DELAY_KEY, 0)
        .await
        .unwrap();
    db::settings::set_i64(
        &app.state.db,
        api::missing_search::MISSING_SEARCH_LIMIT_KEY,
        1,
    )
    .await
    .unwrap();

    let first = api::missing_search::run(&app.state).await.unwrap();
    assert_eq!(
        first.searched, 1,
        "one profile search counts against the limit"
    );
    assert_eq!(first.grabbed, 1);
    let rows = downloads::Entity::find().all(&app.state.db).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].show_profile_id, Some(primary));
    assert_eq!(
        rows[0].release_title,
        "Example.Show.S01E01.1080p.BluRay.x264-GRP"
    );

    let second_run = api::missing_search::run(&app.state).await.unwrap();
    assert_eq!(second_run.searched, 1);
    assert_eq!(second_run.grabbed, 1);
    let rows = downloads::Entity::find().all(&app.state.db).await.unwrap();
    assert_eq!(rows.len(), 2);
    let second_row = rows
        .iter()
        .find(|row| row.show_profile_id == Some(second))
        .expect("the second profile grab is recorded");
    assert_eq!(
        second_row.release_title,
        "Example.Show.S01E01.1080p.WEBDL.x264-GRP"
    );
    qbittorrent.verify().await;
}

#[tokio::test]
async fn a_show_profile_search_does_not_use_another_profiles_episode_time() {
    let torznab = MockServer::start().await;
    mount_torznab_tvsearch(&torznab, feed_many(&[]), 2).await;

    let app = App::new().await;
    let (show_id, episode_ids) = seed_show(&app.state, "/shows-missing-order").await;
    add_indexer(&app.state, &torznab).await;
    let (primary, primary_quality) = attach_show_profile(&app, show_id, None).await;
    let (second, second_quality) = attach_show_profile(&app, show_id, Some("Second")).await;
    set_show_profile_quality(&app.state, primary_quality, 7).await;
    set_show_profile_quality(&app.state, second_quality, 3).await;
    db::settings::set_i64(&app.state.db, api::missing_search::INDEXER_DELAY_KEY, 0)
        .await
        .unwrap();
    db::settings::set_i64(
        &app.state.db,
        api::missing_search::MISSING_SEARCH_LIMIT_KEY,
        1,
    )
    .await
    .unwrap();
    db::shows::mark_show_episodes_searched(
        &app.state.db,
        Some(second),
        &[episode_ids[0]],
        "2026-01-02T00:00:00.000Z",
    )
    .await
    .unwrap();

    let summary = api::missing_search::run(&app.state).await.unwrap();
    assert!(summary.searched >= 1, "{summary:?}");
    let primary_times = db::shows::profile_episode_search_times(&app.state.db, &[primary])
        .await
        .unwrap();
    assert!(
        primary_times.contains_key(&(primary, episode_ids[0])),
        "the primary profile starts at the first episode: {primary_times:?}"
    );
    assert!(
        !primary_times.contains_key(&(primary, episode_ids[1])),
        "the secondary profile's episode time does not move the primary profile"
    );
}

#[tokio::test]
async fn a_manual_show_search_grabs_for_each_show_profile() {
    let torznab = MockServer::start().await;
    mount_torznab_tvsearch(
        &torznab,
        feed_many(&[
            (
                "Example.Show.S01E01.1080p.BluRay.x264-GRP",
                "guid-manual-profile-primary",
                5_000_000_000,
                HASH,
            ),
            (
                "Example.Show.S01E01.1080p.WEBDL.x264-GRP",
                "guid-manual-profile-second",
                5_000_000_000,
                HASH2,
            ),
        ]),
        2,
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 2).await;

    let app = App::new().await;
    let (show_id, _episode_ids) =
        seed_show_titled(&app.state, "/shows-manual-profiles", "Example Show", &[1]).await;
    add_indexer(&app.state, &torznab).await;
    add_client(&app.state, &qbittorrent).await;
    let (primary, primary_quality) = attach_show_profile(&app, show_id, None).await;
    let (second, second_quality) = attach_show_profile(&app, show_id, Some("Second")).await;
    set_show_profile_quality(&app.state, primary_quality, 7).await;
    set_show_profile_quality(&app.state, second_quality, 3).await;

    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("/api/v1/shows/{show_id}/search"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["searched"], 2, "{reply}");
    assert_eq!(reply["grabbed"], 2, "{reply}");
    let rows = downloads::Entity::find().all(&app.state.db).await.unwrap();
    assert_eq!(rows.len(), 2);
    let primary_row = rows
        .iter()
        .find(|row| row.show_profile_id == Some(primary))
        .expect("the primary profile grab is recorded");
    assert_eq!(
        primary_row.release_title,
        "Example.Show.S01E01.1080p.BluRay.x264-GRP"
    );
    let second_row = rows
        .iter()
        .find(|row| row.show_profile_id == Some(second))
        .expect("the second profile grab is recorded");
    assert_eq!(
        second_row.release_title,
        "Example.Show.S01E01.1080p.WEBDL.x264-GRP"
    );
    qbittorrent.verify().await;
}

#[tokio::test]
async fn a_missing_aired_episode_is_searched_automatically() {
    let torznab = MockServer::start().await;
    mount_torznab_tvsearch(
        &torznab,
        feed(
            "Example.Show.S01E02.1080p.WEBDL.x264-GRP",
            "guid-missing",
            5_000_000_000,
        ),
        3,
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 1).await;

    let (state, _dir) = direct_state().await;
    let (show_id, episode_ids) = seed_show(&state, "/shows").await;
    add_indexer(&state, &torznab).await;
    add_client(&state, &qbittorrent).await;

    let summary = api::missing_search::run(&state).await.unwrap();
    assert!(summary.searched >= 1, "{summary:?}");
    assert_eq!(summary.grabbed, 1, "{summary:?}");
    let rows = downloads::Entity::find().all(&state.db).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].show_id, Some(show_id));
    let linked = db::shows::episodes_of_download(&state.db, rows[0].id)
        .await
        .unwrap();
    assert_eq!(
        linked.iter().map(|e| e.id).collect::<Vec<_>>(),
        [episode_ids[1]]
    );
}

#[tokio::test]
async fn a_missing_tv_search_falls_back_to_the_next_accepted_release() {
    let torznab = MockServer::start().await;
    mount_torznab_tvsearch(
        &torznab,
        feed_many(&[
            (
                "Example.Show.S01E02.1080p.BluRay.x264-GRP",
                "guid-missing-first",
                5_000_000_000,
                HASH,
            ),
            (
                "Example.Show.S01E02.1080p.WEBDL.x264-GRP",
                "guid-missing-second",
                5_000_000_000,
                HASH2,
            ),
        ]),
        1,
    )
    .await;
    let qbittorrent = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("set-cookie", "SID=abc; path=/")
                .set_body_string("Ok."),
        )
        .mount(&qbittorrent)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/categories"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            CATEGORY: { "name": CATEGORY, "savePath": "/downloads" },
        })))
        .mount(&qbittorrent)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&qbittorrent)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .and(body_string_contains(HASH))
        .respond_with(ResponseTemplate::new(415).set_body_string("no"))
        .expect(1)
        .mount(&qbittorrent)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .and(body_string_contains(HASH2))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .expect(1)
        .mount(&qbittorrent)
        .await;

    let (state, _dir) = direct_state().await;
    let (show_id, episode_ids) =
        seed_show_titled(&state, "/shows-missing-fallback", "Example Show", &[2]).await;
    add_indexer(&state, &torznab).await;
    add_client(&state, &qbittorrent).await;
    db::settings::set_i64(&state.db, api::missing_search::INDEXER_DELAY_KEY, 0)
        .await
        .unwrap();

    let summary = api::missing_search::run(&state).await.unwrap();
    assert_eq!(summary.grabbed, 1, "{summary:?}");
    let rows = downloads::Entity::find().all(&state.db).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].show_id, Some(show_id));
    assert_eq!(
        rows[0].release_title,
        "Example.Show.S01E02.1080p.WEBDL.x264-GRP"
    );
    let linked = db::shows::episodes_of_download(&state.db, rows[0].id)
        .await
        .unwrap();
    assert_eq!(
        linked.iter().map(|e| e.id).collect::<Vec<_>>(),
        [episode_ids[0]]
    );
    qbittorrent.verify().await;
}

#[tokio::test]
async fn missing_tv_search_rejects_a_tagged_indexer_without_a_shared_show_tag() {
    let tagged = MockServer::start().await;
    mount_torznab_tvsearch(
        &tagged,
        feed(
            "Example.Show.S01E02.1080p.BluRay.x264-TAG",
            "guid-missing-tagged",
            5_000_000_000,
        ),
        3,
    )
    .await;
    let open = MockServer::start().await;
    mount_torznab_tvsearch(
        &open,
        feed(
            "Example.Show.S01E02.1080p.WEBDL.x264-OPEN",
            "guid-missing-open",
            5_000_000_000,
        ),
        3,
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 1).await;

    let (state, _dir) = direct_state().await;
    let (show_id, _episode_ids) = seed_show(&state, "/shows").await;
    let tag = db::tags::create(&state.db, "anime".into()).await.unwrap();
    add_tagged_indexer(&state, &tagged, vec![tag.id]).await;
    add_indexer(&state, &open).await;
    add_client(&state, &qbittorrent).await;

    let summary = api::missing_search::run(&state).await.unwrap();
    assert_eq!(summary.grabbed, 1, "{summary:?}");
    let rows = downloads::Entity::find().all(&state.db).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].show_id, Some(show_id));
    assert_eq!(
        rows[0].release_title,
        "Example.Show.S01E02.1080p.WEBDL.x264-OPEN"
    );
}

#[tokio::test]
async fn rss_sync_grabs_a_release_for_each_show_profile() {
    let torznab = MockServer::start().await;
    mount_rss_torznab(
        &torznab,
        feed_many(&[
            (
                "Example.Show.S01E01.1080p.BluRay.x264-GRP",
                "guid-rss-profile-primary",
                5_000_000_000,
                HASH,
            ),
            (
                "Example.Show.S01E01.1080p.WEBDL.x264-GRP",
                "guid-rss-profile-second",
                5_000_000_000,
                HASH2,
            ),
        ]),
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 2).await;

    let app = App::new().await;
    let (show_id, _episode_ids) = seed_show(&app.state, "/shows-rss-profiles").await;
    add_indexer(&app.state, &torznab).await;
    add_client(&app.state, &qbittorrent).await;
    let (primary, primary_quality) = attach_show_profile(&app, show_id, None).await;
    let (second, second_quality) = attach_show_profile(&app, show_id, Some("Second")).await;
    set_show_profile_quality(&app.state, primary_quality, 7).await;
    set_show_profile_quality(&app.state, second_quality, 3).await;

    api::rss::run(&app.state).await.unwrap();

    let rows = downloads::Entity::find().all(&app.state.db).await.unwrap();
    assert_eq!(rows.len(), 2, "RSS sync grabs once for each show profile");
    let primary_row = rows
        .iter()
        .find(|row| row.show_profile_id == Some(primary))
        .expect("the primary profile grab is recorded");
    assert_eq!(
        primary_row.release_title,
        "Example.Show.S01E01.1080p.BluRay.x264-GRP"
    );
    let second_row = rows
        .iter()
        .find(|row| row.show_profile_id == Some(second))
        .expect("the second profile grab is recorded");
    assert_eq!(
        second_row.release_title,
        "Example.Show.S01E01.1080p.WEBDL.x264-GRP"
    );
    qbittorrent.verify().await;
}

#[tokio::test]
async fn rss_sync_tracks_covered_episodes_independently_for_each_show_profile() {
    let hash3 = "5555666677778888999900001111222233334444";
    let hash4 = "6666777788889999000011112222333344445555";
    let torznab = MockServer::start().await;
    mount_rss_torznab(
        &torznab,
        feed_many(&[
            (
                "Example.Show.S01E01.1080p.Bluray.x264-GRP",
                "guid-rss-profile-e01-bluray",
                5_000_000_000,
                HASH,
            ),
            (
                "Example.Show.S01E02.1080p.Bluray.x264-GRP",
                "guid-rss-profile-e02-bluray",
                5_000_000_000,
                HASH2,
            ),
            (
                "Example.Show.S01E01.1080p.WEBDL.x264-GRP",
                "guid-rss-profile-e01-webdl",
                5_000_000_000,
                hash3,
            ),
            (
                "Example.Show.S01E02.1080p.WEBDL.x264-GRP",
                "guid-rss-profile-e02-webdl",
                5_000_000_000,
                hash4,
            ),
        ]),
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 4).await;

    let app = App::new().await;
    let (show_id, _episode_ids) = seed_show(&app.state, "/shows-rss-profile-coverage").await;
    add_indexer(&app.state, &torznab).await;
    add_client(&app.state, &qbittorrent).await;
    let (primary, primary_quality) = attach_show_profile(&app, show_id, None).await;
    let (second, second_quality) = attach_show_profile(&app, show_id, Some("Second")).await;
    set_show_profile_quality(&app.state, primary_quality, 7).await;
    set_show_profile_quality(&app.state, second_quality, 3).await;

    api::rss::run(&app.state).await.unwrap();

    let rows = downloads::Entity::find().all(&app.state.db).await.unwrap();
    assert_eq!(rows.len(), 4, "each profile grabs both episodes");
    let mut primary_titles: Vec<&str> = rows
        .iter()
        .filter(|row| row.show_profile_id == Some(primary))
        .map(|row| row.release_title.as_str())
        .collect();
    primary_titles.sort_unstable();
    assert_eq!(
        primary_titles,
        [
            "Example.Show.S01E01.1080p.Bluray.x264-GRP",
            "Example.Show.S01E02.1080p.Bluray.x264-GRP",
        ]
    );
    let mut second_titles: Vec<&str> = rows
        .iter()
        .filter(|row| row.show_profile_id == Some(second))
        .map(|row| row.release_title.as_str())
        .collect();
    second_titles.sort_unstable();
    assert_eq!(
        second_titles,
        [
            "Example.Show.S01E01.1080p.WEBDL.x264-GRP",
            "Example.Show.S01E02.1080p.WEBDL.x264-GRP",
        ]
    );
    qbittorrent.verify().await;
}

#[tokio::test]
async fn rss_sync_scores_another_show_profile_when_one_profile_fails() {
    let torznab = MockServer::start().await;
    mount_rss_torznab(
        &torznab,
        feed(
            "Example.Show.S01E01.1080p.BluRay.x264-GRP",
            "guid-rss-profile-score-fail",
            5_000_000_000,
        ),
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 1).await;

    let app = App::new().await;
    let (show_id, _episode_ids) = seed_show(&app.state, "/shows-rss-profile-fail").await;
    add_indexer(&app.state, &torznab).await;
    add_client(&app.state, &qbittorrent).await;
    let (_primary, primary_quality) = attach_show_profile(&app, show_id, None).await;
    let (second, second_quality) = attach_show_profile(&app, show_id, Some("Second")).await;
    set_show_profile_quality(&app.state, second_quality, 7).await;
    let mut primary_profile: quality_profiles::ActiveModel =
        quality_profiles::Entity::find_by_id(primary_quality)
            .one(&app.state.db)
            .await
            .unwrap()
            .unwrap()
            .into();
    primary_profile.items = Set(json!({ "not": "a list" }));
    primary_profile.update(&app.state.db).await.unwrap();

    api::rss::run(&app.state).await.unwrap();

    let rows = downloads::Entity::find().all(&app.state.db).await.unwrap();
    assert_eq!(rows.len(), 1, "the valid profile still grabs");
    assert_eq!(rows[0].show_profile_id, Some(second));
    assert_eq!(
        rows[0].release_title,
        "Example.Show.S01E01.1080p.BluRay.x264-GRP"
    );
    qbittorrent.verify().await;
}

#[tokio::test]
async fn rss_sync_keeps_a_retry_indexer_when_another_profile_fails() {
    let torznab = MockServer::start().await;
    mount_rss_torznab(
        &torznab,
        feed(
            "Example.Show.S01E01.1080p.BluRay.x264-GRP",
            "guid-rss-profile-retry",
            5_000_000_000,
        ),
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent_add_failure(&qbittorrent, 1).await;

    let app = App::new().await;
    let (show_id, _episode_ids) = seed_show(&app.state, "/shows-rss-profile-retry").await;
    add_indexer(&app.state, &torznab).await;
    add_client(&app.state, &qbittorrent).await;
    let (_primary, _) = attach_show_profile(&app, show_id, None).await;
    let (_second, second_quality) = attach_show_profile(&app, show_id, Some("Second")).await;
    let mut second_profile: quality_profiles::ActiveModel =
        quality_profiles::Entity::find_by_id(second_quality)
            .one(&app.state.db)
            .await
            .unwrap()
            .unwrap()
            .into();
    second_profile.items = Set(json!({ "not": "a list" }));
    second_profile.update(&app.state.db).await.unwrap();

    api::rss::run(&app.state).await.unwrap();

    assert!(
        downloads::Entity::find()
            .all(&app.state.db)
            .await
            .unwrap()
            .is_empty(),
        "the client failure does not leave a download row"
    );
    let indexer = db::indexers::list(&app.state.db).await.unwrap().remove(0);
    assert_eq!(
        indexer.model.rss_last_seen_guid, None,
        "the failing profile's retry keeps the feed marker for the next run"
    );
    qbittorrent.verify().await;
}

#[tokio::test]
async fn rss_sync_does_not_hold_the_marker_when_two_profiles_accept_one_infohash() {
    let torznab = MockServer::start().await;
    mount_rss_torznab(
        &torznab,
        feed(
            "Example.Show.S01E01.1080p.BluRay.x264-GRP",
            "guid-rss-same-hash",
            5_000_000_000,
        ),
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 1).await;

    let app = App::new().await;
    let (show_id, _episode_ids) = seed_show(&app.state, "/shows-rss-same-hash").await;
    add_indexer(&app.state, &torznab).await;
    add_client(&app.state, &qbittorrent).await;
    let (primary, primary_quality) = attach_show_profile(&app, show_id, None).await;
    let (_second, second_quality) = attach_show_profile(&app, show_id, Some("Second")).await;
    set_show_profile_quality(&app.state, primary_quality, 7).await;
    set_show_profile_quality(&app.state, second_quality, 7).await;

    api::rss::run(&app.state).await.unwrap();

    let rows = downloads::Entity::find().all(&app.state.db).await.unwrap();
    assert_eq!(rows.len(), 1, "the duplicate infohash is grabbed once");
    assert_eq!(rows[0].show_profile_id, Some(primary));
    let indexer = db::indexers::list(&app.state.db).await.unwrap().remove(0);
    assert!(
        indexer.model.rss_last_seen_guid.is_some(),
        "download_exists does not hold the feed marker"
    );
    qbittorrent.verify().await;
}

#[tokio::test]
async fn rss_sync_grabs_an_episode_from_the_feed() {
    let torznab = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "caps"))
        .respond_with(ResponseTemplate::new(200).set_body_string(JACKETT_CAPS))
        .mount(&torznab)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "movie"))
        .respond_with(ResponseTemplate::new(200).set_body_string(feed(
            "Example.Show.S01E01.1080p.WEBDL.x264-GRP",
            "guid-rss",
            5_000_000_000,
        )))
        .mount(&torznab)
        .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 1).await;

    let (state, _dir) = direct_state().await;
    let (show_id, episode_ids) = seed_show(&state, "/shows").await;
    add_indexer(&state, &torznab).await;
    add_client(&state, &qbittorrent).await;

    api::rss::run(&state).await.unwrap();
    let rows = downloads::Entity::find().all(&state.db).await.unwrap();
    assert_eq!(rows.len(), 1, "RSS sync grabbed the episode");
    assert_eq!(rows[0].show_id, Some(show_id));
    let linked = db::shows::episodes_of_download(&state.db, rows[0].id)
        .await
        .unwrap();
    assert_eq!(
        linked.iter().map(|e| e.id).collect::<Vec<_>>(),
        [episode_ids[0]]
    );
}

#[tokio::test]
async fn rss_sync_uses_the_indexer_minimum_seeders() {
    let torznab = MockServer::start().await;
    mount_rss_torznab(
        &torznab,
        feed(
            "Example.Show.S01E01.1080p.WEBDL.x264-GRP",
            "guid-rss-seeders",
            5_000_000_000,
        ),
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 0).await;

    let (state, _dir) = direct_state().await;
    seed_show(&state, "/shows-rss-seeders").await;
    add_indexer(&state, &torznab).await;
    add_client(&state, &qbittorrent).await;
    update_indexer(&state, |model| {
        model.minimum_seeders = Set(Some(100));
    })
    .await;

    api::rss::run(&state).await.unwrap();
    let rows = downloads::Entity::find().all(&state.db).await.unwrap();
    assert!(
        rows.is_empty(),
        "the feed item is below the indexer minimum"
    );
    qbittorrent.verify().await;
}

#[tokio::test]
async fn rss_sync_ignores_an_alias_that_is_another_shows_title() {
    let torznab = MockServer::start().await;
    mount_rss_torznab(
        &torznab,
        feed(
            "Target.Show.S01E01.1080p.WEBDL.x264-GRP",
            "guid-rss-alias-shared",
            5_000_000_000,
        ),
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 1).await;

    let (state, _dir) = direct_state().await;
    let (alias_show, _) = seed_custom_show(
        &state,
        "/shows-rss-alias-shared-a",
        "Other Show",
        78811,
        &[(1, 1, Some(1))],
    )
    .await;
    let (target_show, target_episodes) = seed_custom_show(
        &state,
        "/shows-rss-alias-shared-b",
        "Target Show",
        78812,
        &[(1, 1, Some(1))],
    )
    .await;
    show_aliases::ActiveModel {
        show_id: Set(alias_show),
        title: Set("Target Show".into()),
        source: Set("metadata".into()),
        ..Default::default()
    }
    .insert(&state.db)
    .await
    .unwrap();
    add_indexer(&state, &torznab).await;
    add_client(&state, &qbittorrent).await;

    api::rss::run(&state).await.unwrap();

    let rows = downloads::Entity::find().all(&state.db).await.unwrap();
    assert_eq!(rows.len(), 1, "only the show whose title matches grabs");
    assert_eq!(rows[0].show_id, Some(target_show));
    let linked = db::shows::episodes_of_download(&state.db, rows[0].id)
        .await
        .unwrap();
    assert_eq!(
        linked.iter().map(|e| e.id).collect::<Vec<_>>(),
        target_episodes
    );
    qbittorrent.verify().await;
}

#[tokio::test]
async fn rss_sync_matches_a_season_suffixed_alias_to_that_season() {
    let torznab = MockServer::start().await;
    mount_rss_torznab(
        &torznab,
        feed(
            "Show.II.S01E07.1080p.WEBDL.x264-GRP",
            "guid-rss-alias-season",
            5_000_000_000,
        ),
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 1).await;

    let (state, _dir) = direct_state().await;
    let (show_id, episode_ids) = seed_custom_show(
        &state,
        "/shows-rss-alias-season",
        "Show",
        78813,
        &[(1, 7, Some(7)), (2, 7, Some(19))],
    )
    .await;
    show_aliases::ActiveModel {
        show_id: Set(show_id),
        title: Set("Show II".into()),
        source: Set("metadata".into()),
        ..Default::default()
    }
    .insert(&state.db)
    .await
    .unwrap();
    add_indexer(&state, &torznab).await;
    add_client(&state, &qbittorrent).await;

    api::rss::run(&state).await.unwrap();

    let rows = downloads::Entity::find().all(&state.db).await.unwrap();
    assert_eq!(rows.len(), 1, "the alias release is grabbed");
    let linked = db::shows::episodes_of_download(&state.db, rows[0].id)
        .await
        .unwrap();
    assert_eq!(
        linked.iter().map(|e| e.id).collect::<Vec<_>>(),
        [episode_ids[1]],
        "season one on the alias title maps to the alias season"
    );
    qbittorrent.verify().await;
}

#[tokio::test]
async fn rss_sync_matches_a_decomposed_non_latin_alias() {
    let torznab = MockServer::start().await;
    mount_rss_torznab(
        &torznab,
        feed(
            "がっこう.S01E01.1080p.WEBDL.x264-GRP",
            "guid-rss-alias-kana",
            5_000_000_000,
        ),
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 1).await;

    let (state, _dir) = direct_state().await;
    let (show_id, episode_ids) = seed_custom_show(
        &state,
        "/shows-rss-alias-kana",
        "English Show",
        78814,
        &[(1, 1, Some(1))],
    )
    .await;
    show_aliases::ActiveModel {
        show_id: Set(show_id),
        title: Set("か\u{3099}っこう".into()),
        source: Set("metadata".into()),
        ..Default::default()
    }
    .insert(&state.db)
    .await
    .unwrap();
    add_indexer(&state, &torznab).await;
    add_client(&state, &qbittorrent).await;

    api::rss::run(&state).await.unwrap();

    let rows = downloads::Entity::find().all(&state.db).await.unwrap();
    assert_eq!(rows.len(), 1, "the non-Latin alias release is grabbed");
    let linked = db::shows::episodes_of_download(&state.db, rows[0].id)
        .await
        .unwrap();
    assert_eq!(linked.iter().map(|e| e.id).collect::<Vec<_>>(), episode_ids);
    qbittorrent.verify().await;
}

#[tokio::test]
async fn rss_sync_grabs_both_single_episode_releases_of_one_season() {
    let torznab = MockServer::start().await;
    mount_rss_torznab(
        &torznab,
        feed_many(&[
            (
                "Example.Show.S01E01.1080p.WEBDL.x264-GRP",
                "guid-rss-two-e01",
                5_000_000_000,
                HASH,
            ),
            (
                "Example.Show.S01E02.1080p.WEBDL.x264-GRP",
                "guid-rss-two-e02",
                5_000_000_000,
                HASH2,
            ),
        ]),
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 2).await;

    let (state, _dir) = direct_state().await;
    let (show_id, episode_ids) = seed_show(&state, "/shows-rss-two-episodes").await;
    add_indexer(&state, &torznab).await;
    add_client(&state, &qbittorrent).await;

    api::rss::run(&state).await.unwrap();

    let rows = downloads::Entity::find().all(&state.db).await.unwrap();
    assert_eq!(rows.len(), 2, "RSS sync grabs each wanted episode");
    let mut grabbed = Vec::new();
    for row in &rows {
        assert_eq!(row.show_id, Some(show_id));
        let linked = db::shows::episodes_of_download(&state.db, row.id)
            .await
            .unwrap();
        assert_eq!(linked.len(), 1, "each release covers one episode");
        grabbed.push(linked[0].id);
    }
    grabbed.sort_unstable();
    let mut expected = vec![episode_ids[0], episode_ids[1]];
    expected.sort_unstable();
    assert_eq!(grabbed, expected);
    qbittorrent.verify().await;
}

#[tokio::test]
async fn rss_sync_grabs_more_than_five_episodes_of_one_season() {
    let torznab = MockServer::start().await;
    let hashes: Vec<String> = (1..=6).map(|number| format!("{number:040x}")).collect();
    let titles: Vec<String> = (1..=6)
        .map(|number| format!("Example.Show.S01E{number:02}.1080p.WEBDL.x264-GRP"))
        .collect();
    let guids: Vec<String> = (1..=6)
        .map(|number| format!("guid-rss-many-{number}"))
        .collect();
    let items: Vec<(&str, &str, u64, &str)> = (0..6)
        .map(|index| {
            (
                titles[index].as_str(),
                guids[index].as_str(),
                5_000_000_000,
                hashes[index].as_str(),
            )
        })
        .collect();
    mount_rss_torznab(&torznab, feed_many(&items)).await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 6).await;

    let (state, _dir) = direct_state().await;
    let (show_id, episode_ids) = seed_show_titled(
        &state,
        "/shows-rss-many-episodes",
        "Example Show",
        &[1, 2, 3, 4, 5, 6],
    )
    .await;
    add_indexer(&state, &torznab).await;
    add_client(&state, &qbittorrent).await;

    api::rss::run(&state).await.unwrap();

    let rows = downloads::Entity::find().all(&state.db).await.unwrap();
    assert_eq!(
        rows.len(),
        6,
        "an episode past the fifth source attempt is still grabbed"
    );
    let mut grabbed = Vec::new();
    for row in &rows {
        assert_eq!(row.show_id, Some(show_id));
        let linked = db::shows::episodes_of_download(&state.db, row.id)
            .await
            .unwrap();
        assert_eq!(linked.len(), 1, "each release covers one episode");
        grabbed.push(linked[0].id);
    }
    grabbed.sort_unstable();
    let mut expected = episode_ids.clone();
    expected.sort_unstable();
    assert_eq!(grabbed, expected);
    let indexer = db::indexers::list(&state.db).await.unwrap().remove(0);
    assert!(
        indexer.model.rss_last_seen_guid.is_some(),
        "the feed marker advances only after every episode was grabbed"
    );
    qbittorrent.verify().await;
}

#[tokio::test]
async fn rss_sync_prefers_a_season_pack_over_the_single_episodes_it_covers() {
    let hash3 = "5555666677778888999900001111222233334444";
    let torznab = MockServer::start().await;
    mount_rss_torznab(
        &torznab,
        feed_many(&[
            (
                "Example.Show.S01.1080p.WEBDL.x264-GRP",
                "guid-rss-pack",
                15_000_000_000,
                HASH,
            ),
            (
                "Example.Show.S01E01.1080p.WEBDL.x264-GRP",
                "guid-rss-pack-e01",
                5_000_000_000,
                HASH2,
            ),
            (
                "Example.Show.S01E02.1080p.WEBDL.x264-GRP",
                "guid-rss-pack-e02",
                5_000_000_000,
                hash3,
            ),
        ]),
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 1).await;

    let (state, _dir) = direct_state().await;
    let (show_id, episode_ids) = seed_show(&state, "/shows-rss-pack-wins").await;
    add_indexer(&state, &torznab).await;
    add_client(&state, &qbittorrent).await;

    api::rss::run(&state).await.unwrap();

    let rows = downloads::Entity::find().all(&state.db).await.unwrap();
    assert_eq!(rows.len(), 1, "the pack wins and covers every episode");
    assert_eq!(rows[0].show_id, Some(show_id));
    assert_eq!(
        rows[0].release_title,
        "Example.Show.S01.1080p.WEBDL.x264-GRP"
    );
    let linked = db::shows::episodes_of_download(&state.db, rows[0].id)
        .await
        .unwrap();
    assert_eq!(linked.iter().map(|e| e.id).collect::<Vec<_>>(), episode_ids);
    qbittorrent.verify().await;
}

#[tokio::test]
async fn rss_sync_skips_a_partially_overlapping_pack_and_grabs_uncovered_episodes() {
    let hash3 = "5555666677778888999900001111222233334444";
    let torznab = MockServer::start().await;
    mount_rss_torznab(
        &torznab,
        feed_many(&[
            (
                "Example.Show.S01E01E02.1080p.WEBDL.x264-GRP",
                "guid-rss-overlap-first",
                10_000_000_000,
                HASH,
            ),
            (
                "Example.Show.S01E02E03.1080p.WEBDL.x264-GRP",
                "guid-rss-overlap-second",
                10_000_000_000,
                HASH2,
            ),
            (
                "Example.Show.S01E03.1080p.WEBDL.x264-GRP",
                "guid-rss-overlap-single",
                5_000_000_000,
                hash3,
            ),
        ]),
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 2).await;

    let (state, _dir) = direct_state().await;
    let (show_id, episode_ids) = seed_show(&state, "/shows-rss-overlap").await;
    add_indexer(&state, &torznab).await;
    add_client(&state, &qbittorrent).await;

    api::rss::run(&state).await.unwrap();

    let rows = downloads::Entity::find().all(&state.db).await.unwrap();
    assert_eq!(
        rows.len(),
        2,
        "the overlapping pack is skipped while the uncovered episode is grabbed"
    );
    let mut titles: Vec<&str> = rows.iter().map(|row| row.release_title.as_str()).collect();
    titles.sort_unstable();
    assert_eq!(
        titles,
        [
            "Example.Show.S01E01E02.1080p.WEBDL.x264-GRP",
            "Example.Show.S01E03.1080p.WEBDL.x264-GRP",
        ]
    );
    for row in &rows {
        assert_eq!(row.show_id, Some(show_id));
    }
    let pack = rows
        .iter()
        .find(|row| row.release_title.contains("E01E02"))
        .expect("the first pack was grabbed");
    let pack_episodes = db::shows::episodes_of_download(&state.db, pack.id)
        .await
        .unwrap();
    assert_eq!(
        pack_episodes.iter().map(|e| e.id).collect::<Vec<_>>(),
        [episode_ids[0], episode_ids[1]]
    );
    let single = rows
        .iter()
        .find(|row| row.release_title.contains("E03"))
        .expect("the uncovered episode was grabbed");
    let single_episodes = db::shows::episodes_of_download(&state.db, single.id)
        .await
        .unwrap();
    assert_eq!(
        single_episodes.iter().map(|e| e.id).collect::<Vec<_>>(),
        [episode_ids[2]]
    );
    qbittorrent.verify().await;
}

#[tokio::test]
async fn rss_sync_falls_back_after_a_release_rejection_and_advances_the_marker() {
    let torznab = MockServer::start().await;
    mount_rss_torznab(
        &torznab,
        feed_many(&[
            (
                "Example.Show.S01E01.1080p.Bluray.x264-GRP",
                "guid-rss-failed",
                5_000_000_000,
                HASH,
            ),
            (
                "Example.Show.S01E01.1080p.WEBDL.x264-GRP",
                "guid-rss-fallback",
                5_000_000_000,
                HASH2,
            ),
        ]),
    )
    .await;
    let qbittorrent = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("set-cookie", "SID=abc; path=/")
                .set_body_string("Ok."),
        )
        .mount(&qbittorrent)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/categories"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            CATEGORY: { "name": CATEGORY, "savePath": "/downloads" },
        })))
        .mount(&qbittorrent)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&qbittorrent)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .and(body_string_contains(HASH))
        .respond_with(ResponseTemplate::new(200).set_body_string("Fails."))
        .expect(1)
        .mount(&qbittorrent)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .and(body_string_contains(HASH2))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .expect(1)
        .mount(&qbittorrent)
        .await;

    let (state, _dir) = direct_state().await;
    let (show_id, episode_ids) = seed_show(&state, "/shows-rss-failed-grab").await;
    add_indexer(&state, &torznab).await;
    add_client(&state, &qbittorrent).await;

    api::rss::run(&state).await.unwrap();

    let rows = downloads::Entity::find().all(&state.db).await.unwrap();
    assert_eq!(
        rows.len(),
        1,
        "the rejected release does not cover the episode"
    );
    assert_eq!(rows[0].show_id, Some(show_id));
    assert_eq!(
        rows[0].release_title,
        "Example.Show.S01E01.1080p.WEBDL.x264-GRP"
    );
    let linked = db::shows::episodes_of_download(&state.db, rows[0].id)
        .await
        .unwrap();
    assert_eq!(
        linked.iter().map(|e| e.id).collect::<Vec<_>>(),
        [episode_ids[0]]
    );
    let indexer = db::indexers::list(&state.db).await.unwrap().remove(0);
    assert_eq!(
        indexer.model.rss_last_seen_guid.as_deref(),
        Some("guid-rss-failed"),
        "a release refusal advances the feed marker"
    );
    qbittorrent.verify().await;
}

#[tokio::test]
async fn rss_sync_blocks_fallback_and_keeps_the_marker_on_a_client_failure() {
    let torznab = MockServer::start().await;
    mount_rss_torznab(
        &torznab,
        feed_many(&[
            (
                "Example.Show.S01E01.1080p.Bluray.x264-GRP",
                "guid-rss-preferred",
                5_000_000_000,
                HASH,
            ),
            (
                "Example.Show.S01E01.1080p.WEBDL.x264-GRP",
                "guid-rss-fallback",
                5_000_000_000,
                HASH2,
            ),
        ]),
    )
    .await;
    let qbittorrent = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("set-cookie", "SID=abc; path=/")
                .set_body_string("Ok."),
        )
        .mount(&qbittorrent)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/categories"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            CATEGORY: { "name": CATEGORY, "savePath": "/downloads" },
        })))
        .mount(&qbittorrent)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .and(body_string_contains(HASH))
        .respond_with(ResponseTemplate::new(500))
        .up_to_n_times(1)
        .expect(1)
        .mount(&qbittorrent)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .and(body_string_contains(HASH))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .expect(1)
        .mount(&qbittorrent)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .and(body_string_contains(HASH2))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .expect(0)
        .mount(&qbittorrent)
        .await;

    let (state, _dir) = direct_state().await;
    let (show_id, episode_ids) = seed_show(&state, "/shows-rss-client-failure").await;
    add_indexer(&state, &torznab).await;
    add_client(&state, &qbittorrent).await;

    api::rss::run(&state).await.unwrap();

    assert!(
        downloads::Entity::find()
            .all(&state.db)
            .await
            .unwrap()
            .is_empty(),
        "a client failure does not supersede the preferred release"
    );
    let indexer = db::indexers::list(&state.db).await.unwrap().remove(0);
    assert_eq!(
        indexer.model.rss_last_seen_guid, None,
        "the client failure keeps the feed marker"
    );

    api::rss::run(&state).await.unwrap();

    let rows = downloads::Entity::find().all(&state.db).await.unwrap();
    assert_eq!(rows.len(), 1, "the next run grabs the preferred release");
    assert_eq!(rows[0].show_id, Some(show_id));
    assert_eq!(
        rows[0].release_title,
        "Example.Show.S01E01.1080p.Bluray.x264-GRP"
    );
    let linked = db::shows::episodes_of_download(&state.db, rows[0].id)
        .await
        .unwrap();
    assert_eq!(
        linked.iter().map(|e| e.id).collect::<Vec<_>>(),
        [episode_ids[0]]
    );
    let indexer = db::indexers::list(&state.db).await.unwrap().remove(0);
    assert_eq!(
        indexer.model.rss_last_seen_guid.as_deref(),
        Some("guid-rss-preferred")
    );
    qbittorrent.verify().await;
}

#[tokio::test]
async fn rss_sync_stops_the_season_after_an_unclear_client_answer() {
    let torznab = MockServer::start().await;
    mount_rss_torznab(
        &torznab,
        feed_many(&[
            (
                "Example.Show.S01E01.1080p.Bluray.x264-GRP",
                "guid-rss-stop-e01",
                5_000_000_000,
                HASH,
            ),
            (
                "Example.Show.S01E02.1080p.WEBDL.x264-GRP",
                "guid-rss-stop-e02",
                5_000_000_000,
                HASH2,
            ),
        ]),
    )
    .await;
    let qbittorrent = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("set-cookie", "SID=abc; path=/")
                .set_body_string("Ok."),
        )
        .mount(&qbittorrent)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/categories"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            CATEGORY: { "name": CATEGORY, "savePath": "/downloads" },
        })))
        .mount(&qbittorrent)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(500))
        .expect(1)
        .mount(&qbittorrent)
        .await;

    let (state, _dir) = direct_state().await;
    let (show_id, episode_ids) = seed_show(&state, "/shows-rss-unclear").await;
    add_indexer(&state, &torznab).await;
    add_client(&state, &qbittorrent).await;

    api::rss::run(&state).await.unwrap();

    assert!(
        downloads::Entity::find()
            .all(&state.db)
            .await
            .unwrap()
            .is_empty(),
        "an unclear client answer stops the whole season"
    );
    let indexer = db::indexers::list(&state.db).await.unwrap().remove(0);
    assert_eq!(indexer.model.rss_last_seen_guid, None);
    let _ = (show_id, episode_ids);
    qbittorrent.verify().await;
}

#[tokio::test]
async fn rss_sync_skips_only_the_release_overlapping_an_active_download() {
    let torznab = MockServer::start().await;
    mount_rss_torznab(
        &torznab,
        feed_many(&[
            (
                "Example.Show.S01E01E02.1080p.WEBDL.x264-GRP",
                "guid-rss-active-pack",
                10_000_000_000,
                HASH,
            ),
            (
                "Example.Show.S01E02.1080p.WEBDL.x264-GRP",
                "guid-rss-active-single",
                5_000_000_000,
                HASH2,
            ),
        ]),
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 1).await;

    let app = App::new().await;
    let (show_id, episode_ids) = seed_show(&app.state, "/shows-rss-active-overlap").await;
    attach_show_profile(&app, show_id, None).await;
    add_indexer(&app.state, &torznab).await;
    add_client(&app.state, &qbittorrent).await;
    db::downloads::create_for_show(
        &app.state.db,
        db::downloads::NewShowDownload {
            show_id,
            show_profile_id: None,
            episode_ids: vec![episode_ids[0]],
            indexer_id: None,
            download_client_id: None,
            client_download_id: "active-e01".into(),
            release_title: "Example.Show.S01E01.720p.WEBDL.x264-OLD".into(),
            quality_id: 3,
            custom_format_score: 0,
            size: 2_000_000_000,
            state: "downloading".into(),
        },
    )
    .await
    .unwrap();

    api::rss::run(&app.state).await.unwrap();

    let rows = downloads::Entity::find().all(&app.state.db).await.unwrap();
    assert_eq!(rows.len(), 2, "only the non-overlapping release is grabbed");
    let single = rows
        .iter()
        .find(|row| row.release_title == "Example.Show.S01E02.1080p.WEBDL.x264-GRP")
        .expect("the single episode release was grabbed");
    assert_eq!(single.show_id, Some(show_id));
    let linked = db::shows::episodes_of_download(&app.state.db, single.id)
        .await
        .unwrap();
    assert_eq!(
        linked.iter().map(|e| e.id).collect::<Vec<_>>(),
        [episode_ids[1]]
    );
    assert!(
        !rows.iter().any(|row| row.release_title.contains("E01E02")),
        "the overlapping pack was skipped"
    );
    qbittorrent.verify().await;
}

#[tokio::test]
async fn rss_sync_rejects_a_tagged_indexer_without_a_shared_show_tag() {
    let tagged = MockServer::start().await;
    mount_rss_torznab(
        &tagged,
        feed(
            "Example.Show.S01E02.1080p.BluRay.x264-TAG",
            "guid-rss-tagged",
            5_000_000_000,
        ),
    )
    .await;
    let open = MockServer::start().await;
    mount_rss_torznab(
        &open,
        feed(
            "Example.Show.S01E02.1080p.WEBDL.x264-OPEN",
            "guid-rss-open",
            5_000_000_000,
        ),
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 1).await;

    let (state, _dir) = direct_state().await;
    let (show_id, _episode_ids) = seed_show(&state, "/shows").await;
    let tag = db::tags::create(&state.db, "anime".into()).await.unwrap();
    add_tagged_indexer(&state, &tagged, vec![tag.id]).await;
    add_indexer(&state, &open).await;
    add_client(&state, &qbittorrent).await;

    api::rss::run(&state).await.unwrap();
    let rows = downloads::Entity::find().all(&state.db).await.unwrap();
    assert_eq!(
        rows.len(),
        1,
        "RSS sync expected only the open indexer release: {rows:?}"
    );
    assert_eq!(rows[0].show_id, Some(show_id));
    assert_eq!(
        rows[0].release_title,
        "Example.Show.S01E02.1080p.WEBDL.x264-OPEN"
    );
}

#[tokio::test]
async fn a_newznab_tv_search_uses_tv_categories_and_grabs_the_nzb() {
    let newznab = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "caps"))
        .and(query_param("apikey", "key"))
        .respond_with(ResponseTemplate::new(200).set_body_string(NEWZNAB_CAPS))
        .mount(&newznab)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "tvsearch"))
        .and(query_param("tvdbid", "78804"))
        .and(query_param("season", "1"))
        .and(query_param("ep", "2"))
        .and(query_param("extended", "1"))
        .and(query_param("cat", "5000"))
        .and(query_param("apikey", "key"))
        .respond_with(ResponseTemplate::new(200).set_body_string(nzb_feed(
            "Example.Show.S01E02.1080p.WEBDL.x264-GRP",
            "guid-tv-nzb",
            5_000_000_000,
            &newznab.uri(),
        )))
        .expect(1)
        .mount(&newznab)
        .await;
    Mock::given(method("GET"))
        .and(path("/getnzb/guid-tv-nzb.nzb"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(
                b"<?xml version=\"1.0\"?><nzb><file><segments><segment>abc</segment></segments></file></nzb>".to_vec(),
                "application/x-nzb",
            ),
        )
        .expect(1)
        .mount(&newznab)
        .await;
    let sab = MockServer::start().await;
    mount_sabnzbd(&sab, 1).await;

    let app = App::new().await;
    let (show_id, episode_ids) = seed_show(&app.state, "/shows-nzb").await;
    add_indexer_kind(
        &app.state,
        &newznab,
        "newznab",
        json!([2000]),
        json!([5000]),
    )
    .await;
    add_sab_client(&app.state, &sab).await;

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/episodes/{}/releases", episode_ids[1]),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let releases = reply["releases"].as_array().expect("releases");
    assert_eq!(releases.len(), 1, "{reply}");
    assert_eq!(releases[0]["accepted"], true, "{reply}");
    assert_eq!(releases[0]["protocol"], "usenet", "{reply}");
    assert_eq!(releases[0]["qualityName"], "WEBDL-1080p", "{reply}");
    assert_eq!(releases[0]["episodeIds"], json!([episode_ids[1]]));

    let release_id = releases[0]["id"].as_str().unwrap().to_owned();
    let (status, grabbed) = app
        .owner(
            Method::POST,
            "/api/v1/releases/grab",
            Some(json!({ "id": release_id })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{grabbed}");
    let download_id = grabbed["downloadId"].as_i64().unwrap() as i32;
    let download = db::downloads::find(&app.state.db, download_id)
        .await
        .unwrap()
        .expect("download row");
    assert_eq!(download.show_id, Some(show_id));
    assert_eq!(download.movie_id, None);
    sab.verify().await;
}

#[tokio::test]
async fn an_anime_episode_search_sends_a_title_and_absolute_number_query_to_newznab() {
    let newznab = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "caps"))
        .and(query_param("apikey", "key"))
        .respond_with(ResponseTemplate::new(200).set_body_string(NEWZNAB_CAPS))
        .mount(&newznab)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "tvsearch"))
        .and(query_param("tvdbid", "78804"))
        .and(query_param("season", "1"))
        .and(query_param("ep", "5"))
        .and(query_param("extended", "1"))
        .and(query_param("cat", "5000"))
        .respond_with(ResponseTemplate::new(200).set_body_string(feed_many(&[])))
        .expect(1)
        .mount(&newznab)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "search"))
        .and(query_param("q", "Example Show 05"))
        .and(query_param("extended", "1"))
        .and(query_param("cat", "5000"))
        .and(query_param("apikey", "key"))
        .respond_with(ResponseTemplate::new(200).set_body_string(nzb_feed(
            "[SubsPlease] Example Show - 05 (1080p)",
            "guid-abs-nzb",
            5_000_000_000,
            &newznab.uri(),
        )))
        .expect(1)
        .mount(&newznab)
        .await;

    let app = App::new().await;
    let (show_id, episode_ids) = seed_custom_show(
        &app.state,
        "/shows-anime-nzb",
        "Example Show",
        78804,
        &[(1, 5, Some(5))],
    )
    .await;
    set_series_type(&app.state, show_id, "anime").await;
    add_indexer_kind(
        &app.state,
        &newznab,
        "newznab",
        json!([2000]),
        json!([5000]),
    )
    .await;

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/episodes/{}/releases", episode_ids[0]),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let releases = reply["releases"].as_array().expect("releases");
    assert_eq!(releases.len(), 1, "{reply}");
    assert_eq!(releases[0]["guid"], "guid-abs-nzb");
    assert_eq!(releases[0]["accepted"], true, "{reply}");
    assert_eq!(releases[0]["protocol"], "usenet");
    newznab.verify().await;
}

#[tokio::test]
async fn rss_sync_grabs_a_newznab_episode_with_both_category_sets() {
    let usenet = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "caps"))
        .and(query_param("apikey", "key"))
        .respond_with(ResponseTemplate::new(200).set_body_string(NEWZNAB_CAPS))
        .mount(&usenet)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "movie"))
        .and(query_param("cat", "2000,5000"))
        .and(query_param("apikey", "key"))
        .respond_with(ResponseTemplate::new(200).set_body_string(nzb_feed(
            "Example.Show.S01E01.1080p.WEBDL.x264-GRP",
            "guid-rss-nzb",
            5_000_000_000,
            &usenet.uri(),
        )))
        .expect(1)
        .mount(&usenet)
        .await;
    Mock::given(method("GET"))
        .and(path("/getnzb/guid-rss-nzb.nzb"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(
                b"<?xml version=\"1.0\"?><nzb><file><segments><segment>abc</segment></segments></file></nzb>".to_vec(),
                "application/x-nzb",
            ),
        )
        .expect(1)
        .mount(&usenet)
        .await;
    let sab = MockServer::start().await;
    mount_sabnzbd(&sab, 1).await;

    let (state, _dir) = direct_state().await;
    let (show_id, episode_ids) = seed_show(&state, "/shows-rss-nzb").await;
    add_indexer_kind(&state, &usenet, "newznab", json!([2000]), json!([5000])).await;
    add_sab_client(&state, &sab).await;

    api::rss::run(&state).await.unwrap();
    let rows = downloads::Entity::find().all(&state.db).await.unwrap();
    assert_eq!(rows.len(), 1, "RSS sync grabbed the NZB episode");
    assert_eq!(rows[0].show_id, Some(show_id));
    let linked = db::shows::episodes_of_download(&state.db, rows[0].id)
        .await
        .unwrap();
    assert_eq!(
        linked.iter().map(|e| e.id).collect::<Vec<_>>(),
        [episode_ids[0]]
    );
    sab.verify().await;
}

#[tokio::test]
async fn rss_sync_requests_both_category_sets_and_grabs_an_episode() {
    let torznab = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "caps"))
        .respond_with(ResponseTemplate::new(200).set_body_string(JACKETT_CAPS))
        .mount(&torznab)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "movie"))
        .and(query_param("cat", "2000,5000"))
        .respond_with(ResponseTemplate::new(200).set_body_string(feed(
            "Example.Show.S01E01.1080p.WEBDL.x264-GRP",
            "guid-rss-cats",
            5_000_000_000,
        )))
        .expect(1)
        .mount(&torznab)
        .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 1).await;

    let (state, _dir) = direct_state().await;
    let (show_id, episode_ids) = seed_show(&state, "/shows-rss-cats").await;
    add_indexer_kind(&state, &torznab, "torznab", json!([2000]), json!([5000])).await;
    add_client(&state, &qbittorrent).await;

    api::rss::run(&state).await.unwrap();
    let rows = downloads::Entity::find().all(&state.db).await.unwrap();
    assert_eq!(rows.len(), 1, "RSS sync grabbed the episode");
    assert_eq!(rows[0].show_id, Some(show_id));
    let linked = db::shows::episodes_of_download(&state.db, rows[0].id)
        .await
        .unwrap();
    assert_eq!(
        linked.iter().map(|e| e.id).collect::<Vec<_>>(),
        [episode_ids[0]]
    );
    qbittorrent.verify().await;
}

#[tokio::test]
async fn rss_credential_error_keeps_the_tv_marker_and_attempts_one_login_per_run() {
    let torznab = MockServer::start().await;
    mount_rss_torznab(
        &torznab,
        feed_many(&[
            (
                "Example.Show.S01E01.1080p.WEBDL.x264-GRP",
                "guid-rss-s1",
                5_000_000_000,
                HASH,
            ),
            (
                "Example.Show.S02E01.1080p.WEBDL.x264-GRP",
                "guid-rss-s2",
                5_000_000_000,
                HASH2,
            ),
        ]),
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_rejected_login(&qbittorrent).await;

    let (state, _dir) = direct_state().await;
    let (show_id, _episode_ids) = seed_show(&state, "/shows-rss-cred").await;
    seasons::ActiveModel {
        show_id: Set(show_id),
        season_number: Set(2),
        monitored: Set(true),
    }
    .insert(&state.db)
    .await
    .unwrap();
    episodes::ActiveModel {
        show_id: Set(show_id),
        season_number: Set(2),
        episode_number: Set(1),
        title: Set("Episode 1".into()),
        air_date: Set(Some("2026-02-01".into())),
        runtime: Set(Some(60)),
        monitored: Set(true),
        added_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&state.db)
    .await
    .unwrap();
    add_indexer_kind(&state, &torznab, "torznab", json!([]), json!([])).await;
    let client_id = add_client_with(&state, &qbittorrent, Default::default(), true).await;

    api::rss::run(&state).await.unwrap();
    assert_eq!(
        downloads::Entity::find()
            .all(&state.db)
            .await
            .unwrap()
            .len(),
        0
    );
    let indexer = db::indexers::list(&state.db).await.unwrap().remove(0);
    assert_eq!(indexer.model.rss_last_seen_guid, None);
    qbittorrent.verify().await;

    qbittorrent.reset().await;
    mount_qbittorrent(&qbittorrent, 2).await;
    update_client(&state, client_id, Default::default(), true).await;
    api::rss::run(&state).await.unwrap();
    let rows = downloads::Entity::find().all(&state.db).await.unwrap();
    assert_eq!(rows.len(), 2, "the next run grabs both seasons");
    let indexer = db::indexers::list(&state.db).await.unwrap().remove(0);
    assert!(indexer.model.rss_last_seen_guid.is_some());
    qbittorrent.verify().await;
}

#[tokio::test]
async fn rss_disabled_client_keeps_the_tv_marker_until_it_is_enabled() {
    let torznab = MockServer::start().await;
    mount_rss_torznab(
        &torznab,
        feed(
            "Example.Show.S01E01.1080p.WEBDL.x264-GRP",
            "guid-rss-tv-disabled",
            5_000_000_000,
        ),
    )
    .await;
    let qbittorrent = MockServer::start().await;

    let (state, _dir) = direct_state().await;
    let (show_id, _episode_ids) = seed_show(&state, "/shows-rss-disabled").await;
    add_indexer_kind(&state, &torznab, "torznab", json!([]), json!([])).await;
    let client_id = add_client_with(&state, &qbittorrent, Default::default(), false).await;

    api::rss::run(&state).await.unwrap();
    assert_eq!(
        downloads::Entity::find()
            .all(&state.db)
            .await
            .unwrap()
            .len(),
        0
    );
    let indexer = db::indexers::list(&state.db).await.unwrap().remove(0);
    assert_eq!(indexer.model.rss_last_seen_guid, None);

    mount_qbittorrent(&qbittorrent, 1).await;
    update_client(&state, client_id, Default::default(), true).await;
    api::rss::run(&state).await.unwrap();
    let rows = downloads::Entity::find().all(&state.db).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].show_id, Some(show_id));
    let indexer = db::indexers::list(&state.db).await.unwrap().remove(0);
    assert_eq!(
        indexer.model.rss_last_seen_guid.as_deref(),
        Some("guid-rss-tv-disabled")
    );
    qbittorrent.verify().await;
}

#[tokio::test]
async fn rss_release_refused_for_its_own_sake_does_not_hold_the_tv_marker() {
    let torznab = MockServer::start().await;
    mount_rss_torznab(
        &torznab,
        feed(
            "Example.Show.S01E01.1080p.WEBDL.x264-GRP",
            "guid-rss-tv-refused",
            5_000_000_000,
        ),
    )
    .await;
    let sabnzbd = MockServer::start().await;

    let (state, _dir) = direct_state().await;
    let (show_id, episode_ids) = seed_show(&state, "/shows-rss-refused").await;
    db::downloads::create_for_show(
        &state.db,
        db::downloads::NewShowDownload {
            show_id,
            show_profile_id: None,
            episode_ids: vec![episode_ids[0]],
            indexer_id: None,
            download_client_id: None,
            client_download_id: "already-active-episode".into(),
            release_title: "Already.Active.Episode".into(),
            quality_id: 3,
            custom_format_score: 0,
            size: 5_000_000_000,
            state: "queued".into(),
        },
    )
    .await
    .unwrap();
    add_indexer_kind(&state, &torznab, "torznab", json!([]), json!([])).await;
    add_sab_client(&state, &sabnzbd).await;

    api::rss::run(&state).await.unwrap();
    let rows = downloads::Entity::find().all(&state.db).await.unwrap();
    assert_eq!(rows.len(), 1, "the active episode refuses the new grab");
    let indexer = db::indexers::list(&state.db).await.unwrap().remove(0);
    assert_eq!(
        indexer.model.rss_last_seen_guid.as_deref(),
        Some("guid-rss-tv-refused")
    );
    assert!(sabnzbd.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn tv_search_uses_movie_categories_when_tv_categories_are_empty() {
    let torznab = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "caps"))
        .respond_with(ResponseTemplate::new(200).set_body_string(JACKETT_CAPS))
        .mount(&torznab)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "tvsearch"))
        .and(query_param("cat", "2000"))
        .respond_with(ResponseTemplate::new(200).set_body_string(feed(
            "Example.Show.S01E02.1080p.WEBDL.x264-GRP",
            "guid-fallback-cat",
            5_000_000_000,
        )))
        .expect(1)
        .mount(&torznab)
        .await;

    let app = App::new().await;
    let (_show_id, episode_ids) = seed_show(&app.state, "/shows-fallback").await;
    add_indexer_kind(&app.state, &torznab, "torznab", json!([2000]), json!([])).await;
    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/episodes/{}/releases", episode_ids[1]),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["releases"].as_array().unwrap().len(), 1, "{reply}");
}

#[tokio::test]
async fn a_season_pack_fixture_imports_every_episode_with_the_sonarr_names() {
    let (state, _dir) = direct_state().await;
    enable_episode_renaming(&state).await;
    let library = tempfile::tempdir().unwrap();
    let downloads_dir = tempfile::tempdir().unwrap();
    let (show_id, episode_ids) = seed_show(&state, &library.path().to_string_lossy()).await;
    let profile_id = attach_import_show_profile(&state, show_id).await;
    let pack = downloads_dir.path();
    for number in 1..=3 {
        std::fs::write(
            pack.join(format!(
                "Example.Show.S01E{number:02}.1080p.WEBDL.x264-GRP.mkv"
            )),
            format!("episode {number}"),
        )
        .unwrap();
    }
    // A sidecar subtitle for episode 2 travels with its video.
    std::fs::write(
        pack.join("Example.Show.S01E02.1080p.WEBDL.x264-GRP.en.srt"),
        "english",
    )
    .unwrap();
    // A file for an episode the download does not list, and a sample: both
    // are skipped, not imported.
    std::fs::write(
        pack.join("Example.Show.S01E04.1080p.WEBDL.x264-GRP.mkv"),
        "episode 4",
    )
    .unwrap();
    std::fs::write(pack.join("Example.Show.S01E02.sample.mkv"), "sample").unwrap();

    let download = db::downloads::create_for_show(
        &state.db,
        db::downloads::NewShowDownload {
            show_profile_id: Some(profile_id),
            show_id,
            episode_ids: episode_ids.clone(),
            indexer_id: None,
            download_client_id: None,
            client_download_id: "hash-pack".into(),
            release_title: "Example.Show.S01.1080p.WEBDL.x264-GRP".into(),
            quality_id: 3,
            custom_format_score: 0,
            size: 9_000_000_000,
            state: "completed".into(),
        },
    )
    .await
    .unwrap();
    db::downloads::set_content_path(&state.db, download.id, &pack.to_string_lossy())
        .await
        .unwrap();

    let summary = api::importer::run_pending(&state).await;
    assert_eq!(
        summary,
        api::importer::Summary {
            imported: 1,
            failed: 0
        }
    );

    let season_dir = library.path().join("Example Show").join("Season 1");
    for number in 1..=3 {
        let target = season_dir.join(format!(
            "Example Show - S01E{number:02} - Episode {number} WEBDL-1080p.mkv"
        ));
        assert_eq!(
            std::fs::read_to_string(&target)
                .unwrap_or_else(|_| { panic!("expected imported file {}", target.display()) }),
            format!("episode {number}")
        );
    }
    assert!(
        !season_dir
            .join("Example Show - S01E04 - Episode 4 WEBDL-1080p.mkv")
            .exists()
    );
    // The sidecar was placed next to episode 2 and recorded on its file.
    let sidecar = season_dir.join("Example Show - S01E02 - Episode 2 WEBDL-1080p.en.srt");
    assert_eq!(std::fs::read(&sidecar).unwrap(), b"english");
    let recorded = db::subtitles::of_show(&state.db, show_id).await.unwrap();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].language, "en");
    assert_eq!(
        recorded[0].relative_path,
        "Season 1/Example Show - S01E02 - Episode 2 WEBDL-1080p.en.srt"
    );
    assert_eq!(recorded[0].movie_file_id, None);

    let files = db::shows::files_of(&state.db, show_id).await.unwrap();
    assert_eq!(files.len(), 3, "every pack episode is recorded once");
    for (index, file) in files.iter().enumerate() {
        let linked = db::shows::episodes_of_file(&state.db, file.id)
            .await
            .unwrap();
        assert_eq!(linked.len(), 1, "{}", file.relative_path);
        assert_eq!(linked[0].id, episode_ids[index]);
    }
    let stored = db::downloads::find(&state.db, download.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.state, "imported");

    let events = db::events::list(&state.db).await.unwrap();
    let completed: Vec<_> = events
        .iter()
        .filter(|event| event.kind == "import.completed")
        .collect();
    assert_eq!(completed.len(), 3);
    let mut recorded_file_ids: Vec<i32> = completed
        .iter()
        .map(|event| event.payload["fileId"].as_i64().unwrap() as i32)
        .collect();
    recorded_file_ids.sort_unstable();
    let mut file_ids: Vec<i32> = files.iter().map(|file| file.id).collect();
    file_ids.sort_unstable();
    assert_eq!(recorded_file_ids, file_ids);
    for event in &completed {
        assert_eq!(event.payload["showId"], json!(show_id));
        assert_eq!(event.payload["downloadId"], json!(download.id));
        assert_eq!(event.actor, "system");
        let file_id = event.payload["fileId"].as_i64().unwrap();
        assert_eq!(event.payload["episodeFileIds"], json!([file_id]));
        assert_eq!(
            event.dedupe_key,
            Some(format!("download:{}:file:{file_id}", download.id))
        );
    }
    let _ = episode_files::Entity::find().all(&state.db).await.unwrap();
    let _ = quality_profiles::Entity::find()
        .one(&state.db)
        .await
        .unwrap();
}

#[tokio::test]
async fn an_import_resolves_a_season_suffixed_alias_to_its_season() {
    let (state, _dir) = direct_state().await;
    enable_episode_renaming(&state).await;
    let library = tempfile::tempdir().unwrap();
    let downloads_dir = tempfile::tempdir().unwrap();
    let folder = root_folders::ActiveModel {
        path: Set(library.path().to_string_lossy().into_owned()),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&state.db)
    .await
    .unwrap();
    let show = shows::ActiveModel {
        tvdb_id: Set(Some(78810)),
        tmdb_id: Set(Some(1390)),
        metadata_provider: Set("tvdb".into()),
        title: Set("Show".into()),
        sort_title: Set("show".into()),
        year: Set(2026),
        status: Set("continuing".into()),
        series_type: Set("standard".into()),
        root_folder_id: Set(folder.id),
        folder_name: Set("Show".into()),
        monitored: Set(true),
        monitor_new_items: Set("all".into()),
        added_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&state.db)
    .await
    .unwrap();
    for (season, absolute) in [(1, 7), (2, 19)] {
        seasons::ActiveModel {
            show_id: Set(show.id),
            season_number: Set(season),
            monitored: Set(true),
        }
        .insert(&state.db)
        .await
        .unwrap();
        episodes::ActiveModel {
            show_id: Set(show.id),
            season_number: Set(season),
            episode_number: Set(7),
            absolute_number: Set(Some(absolute)),
            title: Set(format!("Episode {season}-7")),
            air_date: Set(Some("2026-01-01".into())),
            monitored: Set(true),
            added_at: Set(db::now()),
            updated_at: Set(db::now()),
            ..Default::default()
        }
        .insert(&state.db)
        .await
        .unwrap();
    }
    show_aliases::ActiveModel {
        show_id: Set(show.id),
        title: Set("Show II".into()),
        source: Set("metadata".into()),
        ..Default::default()
    }
    .insert(&state.db)
    .await
    .unwrap();
    let season_two = db::shows::episodes_of(&state.db, show.id)
        .await
        .unwrap()
        .into_iter()
        .find(|episode| episode.season_number == 2 && episode.episode_number == 7)
        .unwrap();
    let profile_id = attach_import_show_profile(&state, show.id).await;
    let pack = downloads_dir.path();
    std::fs::write(pack.join("Show II - 07.mkv"), "season two episode seven").unwrap();
    let download = db::downloads::create_for_show(
        &state.db,
        db::downloads::NewShowDownload {
            show_profile_id: Some(profile_id),
            show_id: show.id,
            episode_ids: vec![season_two.id],
            indexer_id: None,
            download_client_id: None,
            client_download_id: "hash-season-alias".into(),
            release_title: "Show.II.-.07.1080p.WEBDL.x264-GRP".into(),
            quality_id: 3,
            custom_format_score: 0,
            size: 5_000_000_000,
            state: "completed".into(),
        },
    )
    .await
    .unwrap();
    db::downloads::set_content_path(&state.db, download.id, &pack.to_string_lossy())
        .await
        .unwrap();

    let summary = api::importer::run_pending(&state).await;
    assert_eq!(
        summary,
        api::importer::Summary {
            imported: 1,
            failed: 0
        }
    );
    let files = db::shows::files_of(&state.db, show.id).await.unwrap();
    assert_eq!(files.len(), 1);
    let linked = db::shows::episodes_of_file(&state.db, files[0].id)
        .await
        .unwrap();
    assert_eq!(linked.len(), 1);
    assert_eq!(linked[0].id, season_two.id);
}

#[tokio::test]
async fn a_file_naming_another_season_is_not_imported_for_the_folder() {
    let (state, _dir) = direct_state().await;
    enable_episode_renaming(&state).await;
    let library = tempfile::tempdir().unwrap();
    let downloads_dir = tempfile::tempdir().unwrap();
    let (show_id, episode_ids) = seed_show(&state, &library.path().to_string_lossy()).await;
    let profile_id = attach_import_show_profile(&state, show_id).await;
    let pack = downloads_dir.path();
    let season_dir = pack.join("Season 1");
    std::fs::create_dir_all(&season_dir).unwrap();
    std::fs::write(
        season_dir.join("Example.Show.S01E01.1080p.WEBDL.x264-GRP.mkv"),
        "episode 1",
    )
    .unwrap();
    std::fs::write(
        season_dir.join("Example.Show.S02E03.1080p.WEBDL.x264-GRP.mkv"),
        "season 2 episode 3",
    )
    .unwrap();
    std::fs::write(season_dir.join("03 - Title.mkv"), "title 3").unwrap();
    let download = db::downloads::create_for_show(
        &state.db,
        db::downloads::NewShowDownload {
            show_profile_id: Some(profile_id),
            show_id,
            episode_ids: episode_ids.clone(),
            indexer_id: None,
            download_client_id: None,
            client_download_id: "hash-season-folder".into(),
            release_title: "Example.Show.S01.1080p.WEBDL.x264-GRP".into(),
            quality_id: 3,
            custom_format_score: 0,
            size: 9_000_000_000,
            state: "completed".into(),
        },
    )
    .await
    .unwrap();
    db::downloads::set_content_path(&state.db, download.id, &pack.to_string_lossy())
        .await
        .unwrap();

    let summary = api::importer::run_pending(&state).await;
    assert_eq!(
        summary,
        api::importer::Summary {
            imported: 1,
            failed: 0
        }
    );

    let target_dir = library.path().join("Example Show").join("Season 1");
    assert_eq!(
        std::fs::read_to_string(
            target_dir.join("Example Show - S01E01 - Episode 1 WEBDL-1080p.mkv")
        )
        .unwrap(),
        "episode 1"
    );
    assert_eq!(
        std::fs::read_to_string(
            target_dir.join("Example Show - S01E03 - Episode 3 WEBDL-1080p.mkv")
        )
        .unwrap(),
        "title 3",
        "the file with no season in its name must take episode 3 from the folder"
    );
    assert!(
        !target_dir
            .join("Example Show - S01E02 - Episode 2 WEBDL-1080p.mkv")
            .exists()
    );
    assert!(
        !std::fs::read_dir(&target_dir)
            .unwrap()
            .filter_map(Result::ok)
            .any(|entry| entry.file_name().to_string_lossy().contains("S02E03")),
        "a file naming season 2 must not be imported under season 1"
    );

    let files = db::shows::files_of(&state.db, show_id).await.unwrap();
    let mut relative_paths: Vec<String> = files
        .iter()
        .map(|file| file.relative_path.clone())
        .collect();
    relative_paths.sort();
    assert_eq!(
        relative_paths,
        [
            "Season 1/Example Show - S01E01 - Episode 1 WEBDL-1080p.mkv",
            "Season 1/Example Show - S01E03 - Episode 3 WEBDL-1080p.mkv",
        ]
    );
    let episode_three = files
        .iter()
        .find(|file| file.relative_path.contains("S01E03"))
        .unwrap();
    let linked = db::shows::episodes_of_file(&state.db, episode_three.id)
        .await
        .unwrap();
    assert_eq!(linked.len(), 1);
    assert_eq!(linked[0].id, episode_ids[2]);

    let rows = history::Entity::find().all(&state.db).await.unwrap();
    let skipped: Vec<String> = rows
        .iter()
        .filter(|row| row.event == "imported")
        .filter_map(|row| serde_json::from_str::<Value>(&row.data).ok())
        .filter_map(|data| data.get("skipped").and_then(Value::as_array).cloned())
        .flatten()
        .filter_map(|entry| entry.as_str().map(str::to_owned))
        .collect();
    assert!(
        skipped.iter().any(|entry| {
            entry.contains("Example.Show.S02E03.1080p.WEBDL.x264-GRP.mkv")
                && entry.contains("no episode matched")
        }),
        "the skipped file must be listed in the history, got {skipped:?}"
    );
    assert!(
        !skipped.iter().any(|entry| entry.contains("03 - Title.mkv")),
        "the imported title episode is not a skipped file, got {skipped:?}"
    );
}

#[tokio::test]
async fn a_leading_episode_file_with_a_revision_word_imports_without_its_title_metadata() {
    let (state, _dir) = direct_state().await;
    enable_episode_renaming(&state).await;
    let library = tempfile::tempdir().unwrap();
    let downloads_dir = tempfile::tempdir().unwrap();
    let (show_id, episode_ids) = seed_show_titled(
        &state,
        &library.path().to_string_lossy(),
        "Example Show",
        &[3],
    )
    .await;
    let profile_id = attach_import_show_profile(&state, show_id).await;
    let season_dir = downloads_dir.path().join("Season 1");
    std::fs::create_dir_all(&season_dir).unwrap();
    std::fs::write(season_dir.join("03 - Proper Procedure.mkv"), "proper").unwrap();
    let download = db::downloads::create_for_show(
        &state.db,
        db::downloads::NewShowDownload {
            show_profile_id: Some(profile_id),
            show_id,
            episode_ids: episode_ids.clone(),
            indexer_id: None,
            download_client_id: None,
            client_download_id: "hash-leading-proper".into(),
            release_title: "Example.Show.S01.1080p.WEBDL.x264-GRP".into(),
            quality_id: 3,
            custom_format_score: 0,
            size: 9_000_000_000,
            state: "completed".into(),
        },
    )
    .await
    .unwrap();
    db::downloads::set_content_path(
        &state.db,
        download.id,
        &downloads_dir.path().to_string_lossy(),
    )
    .await
    .unwrap();

    let summary = api::importer::run_pending(&state).await;
    assert_eq!(
        summary,
        api::importer::Summary {
            imported: 1,
            failed: 0
        }
    );

    let files = db::shows::files_of(&state.db, show_id).await.unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].release_group, None);
    let linked = db::shows::episodes_of_file(&state.db, files[0].id)
        .await
        .unwrap();
    assert_eq!(linked.len(), 1);
    assert_eq!(linked[0].id, episode_ids[0]);
}

#[tokio::test]
async fn a_number_followed_by_the_show_title_is_not_imported_as_an_episode() {
    let (state, _dir) = direct_state().await;
    enable_episode_renaming(&state).await;
    let library = tempfile::tempdir().unwrap();
    let downloads_dir = tempfile::tempdir().unwrap();
    let (show_id, episode_ids) = seed_show_titled(
        &state,
        &library.path().to_string_lossy(),
        "Monkeys",
        &[1, 12],
    )
    .await;
    let profile_id = attach_import_show_profile(&state, show_id).await;
    let season_dir = downloads_dir.path().join("Season 1");
    std::fs::create_dir_all(&season_dir).unwrap();
    std::fs::write(
        season_dir.join("Monkeys.S01E01.1080p.WEBDL.x264-GRP.mkv"),
        "episode 1",
    )
    .unwrap();
    std::fs::write(season_dir.join("12 - Monkeys 1080p.mkv"), "wrong").unwrap();
    let download = db::downloads::create_for_show(
        &state.db,
        db::downloads::NewShowDownload {
            show_profile_id: Some(profile_id),
            show_id,
            episode_ids: episode_ids.clone(),
            indexer_id: None,
            download_client_id: None,
            client_download_id: "hash-monkeys-name".into(),
            release_title: "Monkeys.S01.1080p.WEBDL.x264-GRP".into(),
            quality_id: 3,
            custom_format_score: 0,
            size: 9_000_000_000,
            state: "completed".into(),
        },
    )
    .await
    .unwrap();
    db::downloads::set_content_path(
        &state.db,
        download.id,
        &downloads_dir.path().to_string_lossy(),
    )
    .await
    .unwrap();

    let summary = api::importer::run_pending(&state).await;
    assert_eq!(
        summary,
        api::importer::Summary {
            imported: 1,
            failed: 0
        }
    );

    let target_dir = library.path().join("Monkeys").join("Season 1");
    assert_eq!(
        std::fs::read_to_string(target_dir.join("Monkeys - S01E01 - Episode 1 WEBDL-1080p.mkv"))
            .unwrap(),
        "episode 1"
    );
    assert!(
        !std::fs::read_dir(&target_dir)
            .unwrap()
            .filter_map(Result::ok)
            .any(|entry| entry.file_name().to_string_lossy().contains("S01E12")),
        "a number followed by the show title is not episode 12"
    );
    let files = db::shows::files_of(&state.db, show_id).await.unwrap();
    assert_eq!(files.len(), 1);
    let linked = db::shows::episodes_of_file(&state.db, files[0].id)
        .await
        .unwrap();
    assert_eq!(linked.len(), 1);
    assert_eq!(linked[0].id, episode_ids[0]);

    let rows = history::Entity::find().all(&state.db).await.unwrap();
    let skipped: Vec<String> = rows
        .iter()
        .filter(|row| row.event == "imported")
        .filter_map(|row| serde_json::from_str::<Value>(&row.data).ok())
        .filter_map(|data| data.get("skipped").and_then(Value::as_array).cloned())
        .flatten()
        .filter_map(|entry| entry.as_str().map(str::to_owned))
        .collect();
    assert!(
        skipped.iter().any(|entry| {
            entry.contains("12 - Monkeys 1080p.mkv") && entry.contains("no episode matched")
        }),
        "the skipped file must be listed in the history, got {skipped:?}"
    );
}

async fn episode_download(
    state: &AppState,
    show_id: i32,
    profile_id: i32,
    episode_ids: Vec<i32>,
    title: &str,
    client_download_id: &str,
) -> i32 {
    let download = db::downloads::create_for_show(
        &state.db,
        db::downloads::NewShowDownload {
            show_profile_id: Some(profile_id),
            show_id,
            episode_ids,
            indexer_id: None,
            download_client_id: None,
            client_download_id: client_download_id.into(),
            release_title: title.into(),
            quality_id: 3,
            custom_format_score: 0,
            size: 11,
            state: "completed".into(),
        },
    )
    .await
    .unwrap();
    download.id
}

fn recycled_file(bin: &std::path::Path, relative: &str) -> Vec<u8> {
    let stamps: Vec<_> = std::fs::read_dir(bin)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(stamps.len(), 1, "one recycled file");
    std::fs::read(stamps[0].join(relative)).unwrap()
}

/// A SABnzbd season pack download over a fresh show: three episode files in
/// the pack folder, plus the skipped files when `with_skipped` is set.
/// Returns the show id, its episode ids and the download id.
async fn sab_pack_download(
    state: &AppState,
    library: &TempDir,
    downloads_dir: &TempDir,
    with_skipped: bool,
) -> (i32, Vec<i32>, i32) {
    let (show_id, episode_ids) = seed_show(state, &library.path().to_string_lossy()).await;
    let profile_id = attach_import_show_profile(state, show_id).await;
    let client_id = db::download_clients::create(
        &state.db,
        db::download_clients::Values {
            name: "SABnzbd".into(),
            kind: "sabnzbd".into(),
            url: "http://sabnzbd.test:8080".into(),
            username: None,
            password: None,
            api_key: Some(db::secret::encrypt(
                &state.secrets,
                &db::secret::Secret::new("key"),
            )),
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
    .id;
    let pack = downloads_dir.path();
    for number in 1..=3 {
        std::fs::write(
            pack.join(format!(
                "Example.Show.S01E{number:02}.1080p.WEBDL.x264-GRP.mkv"
            )),
            format!("episode {number}"),
        )
        .unwrap();
    }
    if with_skipped {
        std::fs::write(
            pack.join("Example.Show.S01E04.1080p.WEBDL.x264-GRP.mkv"),
            "episode 4",
        )
        .unwrap();
        std::fs::write(pack.join("Example.Show.S01E02.sample.mkv"), "sample").unwrap();
    }
    let download = db::downloads::create_for_show(
        &state.db,
        db::downloads::NewShowDownload {
            show_profile_id: Some(profile_id),
            show_id,
            episode_ids: episode_ids.clone(),
            indexer_id: None,
            download_client_id: Some(client_id),
            client_download_id: "SABnzbd_nzo_pack".into(),
            release_title: "Example.Show.S01.1080p.WEBDL.x264-GRP".into(),
            quality_id: 3,
            custom_format_score: 0,
            size: 9_000_000_000,
            state: "completed".into(),
        },
    )
    .await
    .unwrap();
    db::downloads::set_content_path(&state.db, download.id, &pack.to_string_lossy())
        .await
        .unwrap();
    (show_id, episode_ids, download.id)
}

#[tokio::test]
async fn a_sabnzbd_season_pack_moves_each_episode_out_of_the_pack_folder() {
    let (state, _dir) = direct_state().await;
    enable_episode_renaming(&state).await;
    let library = tempfile::tempdir().unwrap();
    let downloads_dir = tempfile::tempdir().unwrap();
    let pack = downloads_dir.path().to_path_buf();
    let (show_id, episode_ids, download_id) =
        sab_pack_download(&state, &library, &downloads_dir, true).await;

    let summary = api::importer::run_pending(&state).await;
    assert_eq!(
        summary,
        api::importer::Summary {
            imported: 1,
            failed: 0
        }
    );

    let season_dir = library.path().join("Example Show").join("Season 1");
    for number in 1..=3 {
        let target = season_dir.join(format!(
            "Example Show - S01E{number:02} - Episode {number} WEBDL-1080p.mkv"
        ));
        assert_eq!(
            std::fs::read_to_string(&target)
                .unwrap_or_else(|_| panic!("expected imported file {}", target.display())),
            format!("episode {number}")
        );
        // Usenet imports move: the pack keeps none of the imported files.
        assert!(
            !pack
                .join(format!(
                    "Example.Show.S01E{number:02}.1080p.WEBDL.x264-GRP.mkv"
                ))
                .exists(),
            "episode {number} source should be moved"
        );
    }
    // Files the download does not list stay where they are.
    assert!(
        pack.join("Example.Show.S01E04.1080p.WEBDL.x264-GRP.mkv")
            .exists()
    );
    assert!(pack.join("Example.Show.S01E02.sample.mkv").exists());

    let files = db::shows::files_of(&state.db, show_id).await.unwrap();
    assert_eq!(files.len(), 3, "every pack episode is recorded once");
    for (index, file) in files.iter().enumerate() {
        let linked = db::shows::episodes_of_file(&state.db, file.id)
            .await
            .unwrap();
        assert_eq!(linked.len(), 1, "{}", file.relative_path);
        assert_eq!(linked[0].id, episode_ids[index]);
    }
    let stored = db::downloads::find(&state.db, download_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.state, "imported");
}

#[tokio::test]
async fn a_tv_import_removes_a_stale_temporary_file() {
    let (state, _dir) = direct_state().await;
    enable_episode_renaming(&state).await;
    let library = tempfile::tempdir().unwrap();
    let downloads_dir = tempfile::tempdir().unwrap();
    let (show_id, _episode_ids, _download_id) =
        sab_pack_download(&state, &library, &downloads_dir, false).await;
    let season_dir = library.path().join("Example Show").join("Season 1");
    std::fs::create_dir_all(&season_dir).unwrap();
    let stale = season_dir.join(".Example Show - S01E01 - Episode 1 WEBDL-1080p.mkv.unseenarr.tmp");
    std::fs::write(&stale, b"partial").unwrap();
    let foreign = season_dir.join(".something.tmp");
    std::fs::write(&foreign, b"other").unwrap();

    let summary = api::importer::run_pending(&state).await;

    assert_eq!(
        summary,
        api::importer::Summary {
            imported: 1,
            failed: 0
        }
    );
    assert!(!stale.exists());
    assert!(foreign.exists());
    assert_eq!(
        std::fs::read(season_dir.join("Example Show - S01E01 - Episode 1 WEBDL-1080p.mkv"))
            .unwrap(),
        b"episode 1"
    );
    assert_eq!(
        db::shows::files_of(&state.db, show_id).await.unwrap().len(),
        3
    );
}

#[tokio::test]
async fn a_sabnzbd_pack_rerun_after_the_move_records_no_second_files() {
    let (state, _dir) = direct_state().await;
    let library = tempfile::tempdir().unwrap();
    let downloads_dir = tempfile::tempdir().unwrap();
    let (show_id, _episode_ids, download_id) =
        sab_pack_download(&state, &library, &downloads_dir, false).await;

    let summary = api::importer::run_pending(&state).await;
    assert_eq!(
        summary,
        api::importer::Summary {
            imported: 1,
            failed: 0
        }
    );
    let before: Vec<i32> = db::shows::files_of(&state.db, show_id)
        .await
        .unwrap()
        .iter()
        .map(|file| file.id)
        .collect();
    assert_eq!(before.len(), 3);

    // A crash after the moves and records, before the download was marked
    // imported, leaves it in `importing` with an empty pack folder. The
    // rerun finds no source left and must finish from the records alone.
    let stored = downloads::Entity::find_by_id(download_id)
        .one(&state.db)
        .await
        .unwrap()
        .unwrap();
    let mut active: downloads::ActiveModel = stored.into();
    active.state = Set("importing".into());
    active.update(&state.db).await.unwrap();

    let summary = api::importer::run_pending(&state).await;
    assert_eq!(
        summary,
        api::importer::Summary {
            imported: 1,
            failed: 0
        }
    );
    let after: Vec<i32> = db::shows::files_of(&state.db, show_id)
        .await
        .unwrap()
        .iter()
        .map(|file| file.id)
        .collect();
    assert_eq!(after, before, "the rerun records no second files");
    let stored = db::downloads::find(&state.db, download_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.state, "imported");
}

#[tokio::test]
async fn a_sabnzbd_pack_rerun_with_an_invalid_source_path_fails() {
    let (state, _dir) = direct_state().await;
    let library = tempfile::tempdir().unwrap();
    let downloads_dir = tempfile::tempdir().unwrap();
    let (show_id, _episode_ids, download_id) =
        sab_pack_download(&state, &library, &downloads_dir, false).await;

    let summary = api::importer::run_pending(&state).await;
    assert_eq!(
        summary,
        api::importer::Summary {
            imported: 1,
            failed: 0
        }
    );
    let before: Vec<i32> = db::shows::files_of(&state.db, show_id)
        .await
        .unwrap()
        .iter()
        .map(|file| file.id)
        .collect();
    assert_eq!(before.len(), 3);

    // The recorded files match this download, but the rerun source scan
    // fails for a reason a move does not explain. A present file that is
    // not an episode video is not a moved pack, so the rerun must fail
    // instead of finishing from the records.
    let not_video = downloads_dir.path().join("notes.txt");
    std::fs::write(&not_video, "notes").unwrap();
    let stored = downloads::Entity::find_by_id(download_id)
        .one(&state.db)
        .await
        .unwrap()
        .unwrap();
    let mut active: downloads::ActiveModel = stored.into();
    active.state = Set("importing".into());
    active.update(&state.db).await.unwrap();
    db::downloads::set_content_path(&state.db, download_id, &not_video.to_string_lossy())
        .await
        .unwrap();

    let summary = api::importer::run_pending(&state).await;
    assert_eq!(
        summary,
        api::importer::Summary {
            imported: 0,
            failed: 1
        }
    );
    let after: Vec<i32> = db::shows::files_of(&state.db, show_id)
        .await
        .unwrap()
        .iter()
        .map(|file| file.id)
        .collect();
    assert_eq!(after, before, "the failed rerun records no second files");
    let stored = db::downloads::find(&state.db, download_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.state, "importFailed");
    assert!(
        stored
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("not an episode video file"),
        "{:?}",
        stored.error
    );
}

#[tokio::test]
async fn a_sabnzbd_pack_records_a_moved_file_whose_write_failed() {
    let (state, _dir) = direct_state().await;
    enable_episode_renaming(&state).await;
    let library = tempfile::tempdir().unwrap();
    let downloads_dir = tempfile::tempdir().unwrap();
    let (show_id, episode_ids, download_id) =
        sab_pack_download(&state, &library, &downloads_dir, false).await;
    state
        .db
        .execute_unprepared(
            "CREATE TRIGGER fail_episode_file BEFORE INSERT ON episode_files \
             WHEN NEW.relative_path LIKE '%S01E02%' \
             BEGIN SELECT RAISE(ABORT, 'write failed'); END",
        )
        .await
        .unwrap();

    let summary = api::importer::run_pending(&state).await;

    assert_eq!(
        summary,
        api::importer::Summary {
            imported: 0,
            failed: 1
        }
    );
    let season_dir = library.path().join("Example Show").join("Season 1");
    let moved = season_dir.join("Example Show - S01E02 - Episode 2 WEBDL-1080p.mkv");
    assert_eq!(std::fs::read(&moved).unwrap(), b"episode 2");
    let files = db::shows::files_of(&state.db, show_id).await.unwrap();
    assert_eq!(files.len(), 2, "the second row failed after the move");
    let stored = db::downloads::find(&state.db, download_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.state, "importFailed");
    assert!(stored.import_plan.is_some(), "the planned targets are kept");

    state
        .db
        .execute_unprepared("DROP TRIGGER fail_episode_file")
        .await
        .unwrap();
    assert!(
        db::downloads::claim_import_retry(&state.db, download_id)
            .await
            .unwrap()
            .is_some()
    );
    let summary = api::importer::run_pending(&state).await;
    assert_eq!(
        summary,
        api::importer::Summary {
            imported: 1,
            failed: 0
        }
    );
    let files = db::shows::files_of(&state.db, show_id).await.unwrap();
    assert_eq!(files.len(), 3, "every pack episode is recorded once");
    for (index, file) in files.iter().enumerate() {
        let linked = db::shows::episodes_of_file(&state.db, file.id)
            .await
            .unwrap();
        assert_eq!(linked.len(), 1, "{}", file.relative_path);
        assert_eq!(linked[0].id, episode_ids[index]);
    }
    assert_eq!(std::fs::read(&moved).unwrap(), b"episode 2");
    let stored = db::downloads::find(&state.db, download_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.state, "imported");
    assert!(stored.import_plan.is_none());
}

#[tokio::test]
async fn a_sabnzbd_pack_repairs_a_moved_file_without_a_row() {
    let (state, _dir) = direct_state().await;
    enable_episode_renaming(&state).await;
    let library = tempfile::tempdir().unwrap();
    let downloads_dir = tempfile::tempdir().unwrap();
    let pack = downloads_dir.path().to_path_buf();
    let (show_id, episode_ids, download_id) =
        sab_pack_download(&state, &library, &downloads_dir, false).await;
    let season_dir = library.path().join("Example Show").join("Season 1");
    std::fs::create_dir_all(&season_dir).unwrap();
    let source = pack.join("Example.Show.S01E02.1080p.WEBDL.x264-GRP.mkv");
    let target = season_dir.join("Example Show - S01E02 - Episode 2 WEBDL-1080p.mkv");
    let plan = serde_json::json!({ "files": [{
        "source": source.to_string_lossy(),
        "relative_path": "Season 1/Example Show - S01E02 - Episode 2 WEBDL-1080p.mkv",
        "episode_ids": [episode_ids[1]],
    }] });
    db::downloads::set_import_plan(&state.db, download_id, Some(plan))
        .await
        .unwrap();
    std::fs::rename(&source, &target).unwrap();

    let summary = api::importer::run_pending(&state).await;

    assert_eq!(
        summary,
        api::importer::Summary {
            imported: 1,
            failed: 0
        }
    );
    let files = db::shows::files_of(&state.db, show_id).await.unwrap();
    assert_eq!(files.len(), 3, "the moved file is recorded on the retry");
    for (index, file) in files.iter().enumerate() {
        let linked = db::shows::episodes_of_file(&state.db, file.id)
            .await
            .unwrap();
        assert_eq!(linked.len(), 1, "{}", file.relative_path);
        assert_eq!(linked[0].id, episode_ids[index]);
    }
    assert_eq!(std::fs::read(&target).unwrap(), b"episode 2");
    let stored = db::downloads::find(&state.db, download_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.state, "imported");
}

#[tokio::test]
async fn a_sabnzbd_pack_with_a_missing_planned_file_is_not_reported_as_imported() {
    let (state, _dir) = direct_state().await;
    enable_episode_renaming(&state).await;
    let library = tempfile::tempdir().unwrap();
    let downloads_dir = tempfile::tempdir().unwrap();
    let (show_id, _episode_ids, download_id) =
        sab_pack_download(&state, &library, &downloads_dir, false).await;
    state
        .db
        .execute_unprepared(
            "CREATE TRIGGER fail_episode_file BEFORE INSERT ON episode_files \
             WHEN NEW.relative_path LIKE '%S01E02%' \
             BEGIN SELECT RAISE(ABORT, 'write failed'); END",
        )
        .await
        .unwrap();
    let summary = api::importer::run_pending(&state).await;
    assert_eq!(
        summary,
        api::importer::Summary {
            imported: 0,
            failed: 1
        }
    );
    let moved = library
        .path()
        .join("Example Show")
        .join("Season 1")
        .join("Example Show - S01E02 - Episode 2 WEBDL-1080p.mkv");
    std::fs::remove_file(&moved).unwrap();
    state
        .db
        .execute_unprepared("DROP TRIGGER fail_episode_file")
        .await
        .unwrap();
    assert!(
        db::downloads::claim_import_retry(&state.db, download_id)
            .await
            .unwrap()
            .is_some()
    );

    let summary = api::importer::run_pending(&state).await;

    assert_eq!(
        summary,
        api::importer::Summary {
            imported: 0,
            failed: 1
        }
    );
    let files = db::shows::files_of(&state.db, show_id).await.unwrap();
    assert_eq!(
        files.len(),
        2,
        "the unrecorded file is not reported imported"
    );
    let stored = db::downloads::find(&state.db, download_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.state, "importFailed");
    assert!(stored.import_plan.is_some());
}

#[tokio::test]
async fn a_colliding_episode_target_is_removed_from_the_plan_and_not_claimed() {
    let (state, _dir) = direct_state().await;
    enable_episode_renaming(&state).await;
    let library = tempfile::tempdir().unwrap();
    let downloads_dir = tempfile::tempdir().unwrap();
    let (show_id, episode_ids) = seed_show(&state, &library.path().to_string_lossy()).await;
    let profile_id = attach_import_show_profile(&state, show_id).await;
    let show_dir = library.path().join("Example Show");
    let old_relative = "Season 1/Example Show - S01E01 - Episode 1 WEBDL-720p.mkv";
    let old_path = show_dir.join(old_relative);
    std::fs::create_dir_all(old_path.parent().unwrap()).unwrap();
    std::fs::write(&old_path, b"old episode").unwrap();
    let old = db::shows::create_episode_file(
        &state.db,
        &db::shows::NewEpisodeFile {
            show_id,
            show_profile_id: Some(profile_id),
            relative_path: old_relative.into(),
            size: 11,
            quality_id: 3,
            release_group: None,
            scene_name: Some("Example.Show.S01E01.720p.WEBDL.x264-GRP".into()),
            episode_ids: vec![episode_ids[0]],
            indexer_flags: None,
        },
    )
    .await
    .unwrap();
    let foreign_relative = "Season 1/Example Show - S01E01 - Episode 1 WEBDL-1080p.mkv";
    let foreign_path = show_dir.join(foreign_relative);
    std::fs::write(&foreign_path, b"foreign episode").unwrap();
    let source = downloads_dir
        .path()
        .join("Example.Show.S01E01.1080p.WEBDL.x264-GRP.mkv");
    std::fs::write(&source, b"new episode").unwrap();
    let download = db::downloads::create_for_show(
        &state.db,
        db::downloads::NewShowDownload {
            show_profile_id: Some(profile_id),
            show_id,
            episode_ids: vec![episode_ids[0]],
            indexer_id: None,
            download_client_id: None,
            client_download_id: "hash-collision".into(),
            release_title: "Example.Show.S01E01.1080p.WEBDL.x264-GRP".into(),
            quality_id: 3,
            custom_format_score: 0,
            size: 11,
            state: "completed".into(),
        },
    )
    .await
    .unwrap();
    db::downloads::set_content_path(
        &state.db,
        download.id,
        &downloads_dir.path().to_string_lossy(),
    )
    .await
    .unwrap();

    let summary = api::importer::run_pending(&state).await;
    assert_eq!(
        summary,
        api::importer::Summary {
            imported: 0,
            failed: 1
        }
    );
    assert_eq!(std::fs::read(&foreign_path).unwrap(), b"foreign episode");
    let stored = db::downloads::find(&state.db, download.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.state, "importFailed");
    assert!(
        stored.import_plan.is_none(),
        "the failed placement is removed from the plan"
    );

    std::fs::remove_file(&source).unwrap();
    assert!(
        db::downloads::claim_import_retry(&state.db, download.id)
            .await
            .unwrap()
            .is_some()
    );
    let summary = api::importer::run_pending(&state).await;
    assert_eq!(
        summary,
        api::importer::Summary {
            imported: 0,
            failed: 1
        }
    );
    assert_eq!(std::fs::read(&foreign_path).unwrap(), b"foreign episode");
    let files = db::shows::files_of(&state.db, show_id).await.unwrap();
    assert_eq!(files.len(), 1, "the foreign file is not claimed");
    assert_eq!(files[0].id, old.id);
    assert_eq!(std::fs::read(&old_path).unwrap(), b"old episode");
}

#[tokio::test]
async fn a_recovered_episode_row_finishes_replacing_the_old_file() {
    let (state, _dir) = direct_state().await;
    enable_episode_renaming(&state).await;
    let library = tempfile::tempdir().unwrap();
    let downloads_dir = tempfile::tempdir().unwrap();
    let (show_id, episode_ids) = seed_show(&state, &library.path().to_string_lossy()).await;
    let profile_id = attach_import_show_profile(&state, show_id).await;
    let show_dir = library.path().join("Example Show");
    let old_relative = "Season 1/Example Show - S01E01 - Episode 1 WEBDL-720p.mkv";
    let old_path = show_dir.join(old_relative);
    std::fs::create_dir_all(old_path.parent().unwrap()).unwrap();
    std::fs::write(&old_path, b"old episode").unwrap();
    db::shows::create_episode_file(
        &state.db,
        &db::shows::NewEpisodeFile {
            show_id,
            show_profile_id: Some(profile_id),
            relative_path: old_relative.into(),
            size: 11,
            quality_id: 3,
            release_group: None,
            scene_name: Some("Example.Show.S01E01.720p.WEBDL.x264-GRP".into()),
            episode_ids: vec![episode_ids[0]],
            indexer_flags: None,
        },
    )
    .await
    .unwrap();
    let new_relative = "Season 1/Example Show - S01E01 - Episode 1 WEBDL-1080p.mkv";
    let new_path = show_dir.join(new_relative);
    std::fs::write(&new_path, b"new episode").unwrap();
    let new = db::shows::create_episode_file(
        &state.db,
        &db::shows::NewEpisodeFile {
            show_id,
            show_profile_id: Some(profile_id),
            relative_path: new_relative.into(),
            size: 11,
            quality_id: 3,
            release_group: None,
            scene_name: Some("Example.Show.S01E01.1080p.WEBDL.x264-GRP".into()),
            episode_ids: vec![episode_ids[0]],
            indexer_flags: None,
        },
    )
    .await
    .unwrap();
    let plan = json!({"files": [{
        "source": downloads_dir
            .path()
            .join("Example.Show.S01E01.1080p.WEBDL.x264-GRP.mkv")
            .to_string_lossy(),
        "relative_path": new_relative,
        "episode_ids": [episode_ids[0]],
    }]});
    let download = db::downloads::create_for_show(
        &state.db,
        db::downloads::NewShowDownload {
            show_profile_id: Some(profile_id),
            show_id,
            episode_ids: vec![episode_ids[0]],
            indexer_id: None,
            download_client_id: None,
            client_download_id: "hash-recover".into(),
            release_title: "Example.Show.S01E01.1080p.WEBDL.x264-GRP".into(),
            quality_id: 3,
            custom_format_score: 0,
            size: 11,
            state: "completed".into(),
        },
    )
    .await
    .unwrap();
    db::downloads::set_content_path(
        &state.db,
        download.id,
        &downloads_dir.path().to_string_lossy(),
    )
    .await
    .unwrap();
    db::downloads::set_import_plan(&state.db, download.id, Some(plan))
        .await
        .unwrap();

    let summary = api::importer::run_pending(&state).await;
    assert_eq!(
        summary,
        api::importer::Summary {
            imported: 1,
            failed: 0
        }
    );
    assert!(!old_path.exists(), "the replaced file is removed");
    assert_eq!(std::fs::read(&new_path).unwrap(), b"new episode");
    let files = db::shows::files_of(&state.db, show_id).await.unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].id, new.id);
    let linked = db::shows::episodes_of_file(&state.db, new.id)
        .await
        .unwrap();
    assert_eq!(linked.len(), 1);
    assert_eq!(linked[0].id, episode_ids[0]);
    let stored = db::downloads::find(&state.db, download.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.state, "imported");
    assert!(stored.import_plan.is_none());
}

#[tokio::test]
async fn a_tv_import_requires_the_download_profile() {
    let (state, _dir) = direct_state().await;
    enable_episode_renaming(&state).await;
    let library = tempfile::tempdir().unwrap();
    let downloads_dir = tempfile::tempdir().unwrap();
    let (show_id, episode_ids) = seed_show(&state, &library.path().to_string_lossy()).await;
    let source = downloads_dir
        .path()
        .join("Example.Show.S01E01.1080p.WEBDL.x264-GRP.mkv");
    std::fs::write(&source, b"episode 1").unwrap();
    let download = db::downloads::create_for_show(
        &state.db,
        db::downloads::NewShowDownload {
            show_profile_id: None,
            show_id,
            episode_ids: vec![episode_ids[0]],
            indexer_id: None,
            download_client_id: None,
            client_download_id: "hash-no-profile".into(),
            release_title: "Example.Show.S01E01.1080p.WEBDL.x264-GRP".into(),
            quality_id: 3,
            custom_format_score: 0,
            size: 11,
            state: "completed".into(),
        },
    )
    .await
    .unwrap();
    db::downloads::set_content_path(&state.db, download.id, &source.to_string_lossy())
        .await
        .unwrap();

    let summary = api::importer::run_pending(&state).await;
    assert_eq!(
        summary,
        api::importer::Summary {
            imported: 0,
            failed: 1
        }
    );
    let stored = db::downloads::find(&state.db, download.id)
        .await
        .unwrap()
        .unwrap();
    assert!(
        stored
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("no show profile"),
        "{:?}",
        stored.error
    );
    assert!(source.exists(), "the source is untouched");
    assert!(
        db::shows::files_of(&state.db, show_id)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_retry_after_scan_adoption_claims_the_unmanaged_episode_file() {
    let (state, _dir) = direct_state().await;
    enable_episode_renaming(&state).await;
    let library = tempfile::tempdir().unwrap();
    let downloads_dir = tempfile::tempdir().unwrap();
    let (show_id, episode_ids) = seed_show(&state, &library.path().to_string_lossy()).await;
    let profile_id = attach_import_show_profile(&state, show_id).await;
    let show_dir = library.path().join("Example Show");
    let relative = "Season 1/Example Show - S01E01 - Episode 1 WEBDL-1080p.mkv";
    let target = show_dir.join(relative);
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    std::fs::write(&target, b"episode 1").unwrap();
    let existing = db::shows::create_episode_file(
        &state.db,
        &db::shows::NewEpisodeFile {
            show_id,
            show_profile_id: None,
            relative_path: relative.into(),
            size: 9,
            quality_id: 3,
            release_group: None,
            scene_name: None,
            episode_ids: vec![episode_ids[0]],
            indexer_flags: None,
        },
    )
    .await
    .unwrap();
    let title = "Example.Show.S01E01.1080p.WEBDL.x264-GRP";
    let source = downloads_dir.path().join(format!("{title}.mkv"));
    std::fs::write(&source, b"episode 1").unwrap();
    let download = episode_download(
        &state,
        show_id,
        profile_id,
        vec![episode_ids[0]],
        title,
        "hash-adopted",
    )
    .await;
    db::downloads::set_content_path(&state.db, download, &source.to_string_lossy())
        .await
        .unwrap();

    assert_eq!(
        api::importer::run_pending(&state).await,
        api::importer::Summary {
            imported: 1,
            failed: 0
        }
    );

    let files = db::shows::files_of(&state.db, show_id).await.unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].id, existing.id);
    assert_eq!(files[0].show_profile_id, Some(profile_id));
    assert_eq!(files[0].scene_name.as_deref(), Some(title));
    assert_eq!(std::fs::read(&target).unwrap(), b"episode 1");

    state
        .db
        .execute_unprepared(&format!(
            "UPDATE downloads SET state = 'completed' WHERE id = {download}"
        ))
        .await
        .unwrap();
    assert_eq!(
        api::importer::run_pending(&state).await,
        api::importer::Summary {
            imported: 1,
            failed: 0
        }
    );
    let files = db::shows::files_of(&state.db, show_id).await.unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].id, existing.id);
}

#[tokio::test]
async fn a_moved_file_adopted_as_unmanaged_is_claimed_on_retry() {
    let (state, _dir) = direct_state().await;
    enable_episode_renaming(&state).await;
    let library = tempfile::tempdir().unwrap();
    let downloads_dir = tempfile::tempdir().unwrap();
    let (show_id, episode_ids) = seed_show(&state, &library.path().to_string_lossy()).await;
    let profile_id = attach_import_show_profile(&state, show_id).await;
    let show_dir = library.path().join("Example Show");
    let relative = "Season 1/Example Show - S01E01 - Episode 1 WEBDL-1080p.mkv";
    let target = show_dir.join(relative);
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    std::fs::write(&target, b"episode 1").unwrap();
    let existing = db::shows::create_episode_file(
        &state.db,
        &db::shows::NewEpisodeFile {
            show_id,
            show_profile_id: None,
            relative_path: relative.into(),
            size: 9,
            quality_id: 3,
            release_group: None,
            scene_name: None,
            episode_ids: vec![episode_ids[0]],
            indexer_flags: None,
        },
    )
    .await
    .unwrap();
    let title = "Example.Show.S01E01.1080p.WEBDL.x264-GRP";
    let source = downloads_dir.path().join(format!("{title}.mkv"));
    let download = episode_download(
        &state,
        show_id,
        profile_id,
        vec![episode_ids[0]],
        title,
        "hash-adopted-moved",
    )
    .await;
    db::downloads::set_content_path(&state.db, download, &source.to_string_lossy())
        .await
        .unwrap();
    let plan = json!({ "files": [{
        "source": source.to_string_lossy(),
        "relative_path": relative,
        "episode_ids": [episode_ids[0]],
    }] });
    db::downloads::set_import_plan(&state.db, download, Some(plan))
        .await
        .unwrap();

    assert_eq!(
        api::importer::run_pending(&state).await,
        api::importer::Summary {
            imported: 1,
            failed: 0
        }
    );

    let files = db::shows::files_of(&state.db, show_id).await.unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].id, existing.id);
    assert_eq!(files[0].show_profile_id, Some(profile_id));
    assert_eq!(files[0].scene_name.as_deref(), Some(title));
    assert_eq!(std::fs::read(&target).unwrap(), b"episode 1");
}

#[tokio::test]
async fn an_existing_unmanaged_episode_target_is_not_claimed() {
    let (state, _dir) = direct_state().await;
    enable_episode_renaming(&state).await;
    let library = tempfile::tempdir().unwrap();
    let downloads_dir = tempfile::tempdir().unwrap();
    let (show_id, episode_ids) = seed_show(&state, &library.path().to_string_lossy()).await;
    let profile_id = attach_import_show_profile(&state, show_id).await;
    let show_dir = library.path().join("Example Show");
    let relative = "Season 1/Example Show - S01E01 - Episode 1 WEBDL-1080p.mkv";
    let target = show_dir.join(relative);
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    std::fs::write(&target, b"unmanaged").unwrap();
    let existing = db::shows::create_episode_file(
        &state.db,
        &db::shows::NewEpisodeFile {
            show_id,
            show_profile_id: None,
            relative_path: relative.into(),
            size: 9,
            quality_id: 3,
            release_group: None,
            scene_name: Some("Example.Show.S01E01.1080p.WEBDL.x264-GRP".into()),
            episode_ids: vec![episode_ids[0]],
            indexer_flags: None,
        },
    )
    .await
    .unwrap();
    let source = downloads_dir
        .path()
        .join("Example.Show.S01E01.1080p.WEBDL.x264-GRP.mkv");
    std::fs::write(&source, b"new episode").unwrap();
    let download = db::downloads::create_for_show(
        &state.db,
        db::downloads::NewShowDownload {
            show_profile_id: Some(profile_id),
            show_id,
            episode_ids: vec![episode_ids[0]],
            indexer_id: None,
            download_client_id: None,
            client_download_id: "hash-unmanaged".into(),
            release_title: "Example.Show.S01E01.1080p.WEBDL.x264-GRP".into(),
            quality_id: 3,
            custom_format_score: 0,
            size: 11,
            state: "completed".into(),
        },
    )
    .await
    .unwrap();
    db::downloads::set_content_path(
        &state.db,
        download.id,
        &downloads_dir.path().to_string_lossy(),
    )
    .await
    .unwrap();

    let summary = api::importer::run_pending(&state).await;
    assert_eq!(
        summary,
        api::importer::Summary {
            imported: 0,
            failed: 1
        }
    );
    assert!(source.exists());
    assert_eq!(std::fs::read(&target).unwrap(), b"unmanaged");
    let files = db::shows::files_of(&state.db, show_id).await.unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].id, existing.id);
    assert_eq!(files[0].show_profile_id, None);
    let stored = db::downloads::find(&state.db, download.id)
        .await
        .unwrap()
        .unwrap();
    let error = stored.error.unwrap_or_default();
    assert!(error.contains("already exists"), "{error}");
    assert!(!error.contains("another profile"), "{error}");
}

#[tokio::test]
async fn a_failed_tv_plan_write_keeps_the_sources() {
    let (state, _dir) = direct_state().await;
    enable_episode_renaming(&state).await;
    let library = tempfile::tempdir().unwrap();
    let downloads_dir = tempfile::tempdir().unwrap();
    let (show_id, _episode_ids, download_id) =
        sab_pack_download(&state, &library, &downloads_dir, false).await;
    state
        .db
        .execute_unprepared(
            "CREATE TRIGGER fail_tv_plan BEFORE UPDATE OF import_plan ON downloads \
             BEGIN SELECT RAISE(ABORT, 'plan write failed'); END",
        )
        .await
        .unwrap();

    let summary = api::importer::run_pending(&state).await;
    assert_eq!(
        summary,
        api::importer::Summary {
            imported: 0,
            failed: 1
        }
    );
    for number in 1..=3 {
        let source = downloads_dir.path().join(format!(
            "Example.Show.S01E{number:02}.1080p.WEBDL.x264-GRP.mkv"
        ));
        assert_eq!(
            std::fs::read(&source).unwrap(),
            format!("episode {number}").as_bytes()
        );
    }
    let season_dir = library.path().join("Example Show").join("Season 1");
    assert!(!season_dir.exists());
    let stored = db::downloads::find(&state.db, download_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.state, "importFailed");
    assert!(stored.import_plan.is_none());

    state
        .db
        .execute_unprepared("DROP TRIGGER fail_tv_plan")
        .await
        .unwrap();
    assert!(
        db::downloads::claim_import_retry(&state.db, download_id)
            .await
            .unwrap()
            .is_some()
    );
    let summary = api::importer::run_pending(&state).await;
    assert_eq!(
        summary,
        api::importer::Summary {
            imported: 1,
            failed: 0
        }
    );
    assert_eq!(
        db::shows::files_of(&state.db, show_id).await.unwrap().len(),
        3
    );
}

#[tokio::test]
async fn with_rename_episodes_off_an_imported_episode_keeps_its_original_name() {
    let (state, _dir) = direct_state().await;
    let library = tempfile::tempdir().unwrap();
    let downloads_dir = tempfile::tempdir().unwrap();
    let (show_id, _episode_ids, _download_id) =
        sab_pack_download(&state, &library, &downloads_dir, false).await;

    // The default has renaming off: no setting is stored.
    let summary = api::importer::run_pending(&state).await;
    assert_eq!(
        summary,
        api::importer::Summary {
            imported: 1,
            failed: 0
        }
    );

    let season_dir = library.path().join("Example Show").join("Season 1");
    for number in 1..=3 {
        let target = season_dir.join(format!(
            "Example.Show.S01E{number:02}.1080p.WEBDL.x264-GRP.mkv"
        ));
        assert_eq!(
            std::fs::read_to_string(&target)
                .unwrap_or_else(|_| panic!("expected imported file {}", target.display())),
            format!("episode {number}")
        );
    }
    let files = db::shows::files_of(&state.db, show_id).await.unwrap();
    let paths: Vec<&str> = files
        .iter()
        .map(|file| file.relative_path.as_str())
        .collect();
    assert_eq!(
        paths,
        [
            "Season 1/Example.Show.S01E01.1080p.WEBDL.x264-GRP.mkv",
            "Season 1/Example.Show.S01E02.1080p.WEBDL.x264-GRP.mkv",
            "Season 1/Example.Show.S01E03.1080p.WEBDL.x264-GRP.mkv",
        ]
    );
}

#[tokio::test]
async fn a_same_name_episode_upgrade_replaces_the_file_and_recycles_the_old_one() {
    let (state, _dir) = direct_state().await;
    enable_episode_renaming(&state).await;
    let library = tempfile::tempdir().unwrap();
    let old_downloads = tempfile::tempdir().unwrap();
    let new_downloads = tempfile::tempdir().unwrap();
    let bin = tempfile::tempdir().unwrap();
    let (show_id, episode_ids) = seed_show(&state, &library.path().to_string_lossy()).await;
    let profile_id = attach_import_show_profile(&state, show_id).await;
    db::settings::set_string(&state.db, "recycle_bin.path", &bin.path().to_string_lossy())
        .await
        .unwrap();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let client_id = db::download_clients::create(
        &state.db,
        db::download_clients::Values {
            name: "qBit".into(),
            kind: "qbittorrent".into(),
            url: server.uri(),
            username: None,
            password: None,
            api_key: None,
            category: CATEGORY.into(),
            remote_path: None,
            local_path: None,
            enabled: true,
            remove_completed: true,
            priority: 25,
            tags: Vec::new(),
        },
    )
    .await
    .unwrap()
    .model
    .id;
    let file_name = "Example.Show.S01E01.1080p.WEBDL.x264-GRP.mkv";
    let title = "Example.Show.S01E01.1080p.WEBDL.x264-GRP";
    let old_source = old_downloads.path().join(file_name);
    std::fs::write(&old_source, b"old episode").unwrap();
    let old_download = episode_download(
        &state,
        show_id,
        profile_id,
        vec![episode_ids[0]],
        title,
        "hash-old",
    )
    .await;
    let old_row = db::downloads::find(&state.db, old_download)
        .await
        .unwrap()
        .unwrap();
    let mut old_row: db::entities::downloads::ActiveModel = old_row.into();
    old_row.download_client_id = Set(Some(client_id));
    old_row.seed_obligation = Set(Some(
        serde_json::to_value(
            unseenarr_core::seed_obligation::SeedObligation::new(
                Some(1.5),
                Some(172_800),
                unseenarr_core::seed_obligation::SeedRule::Both,
            )
            .expect("obligation"),
        )
        .unwrap(),
    ));
    old_row.update(&state.db).await.unwrap();
    db::downloads::set_content_path(&state.db, old_download, &old_source.to_string_lossy())
        .await
        .unwrap();
    assert_eq!(
        api::importer::run_pending(&state).await,
        api::importer::Summary {
            imported: 1,
            failed: 0
        }
    );
    let relative = "Season 1/Example Show - S01E01 - Episode 1 WEBDL-1080p.mkv";
    let target = library.path().join("Example Show").join(relative);
    assert_eq!(std::fs::read(&target).unwrap(), b"old episode");
    let old_file = db::shows::files_of(&state.db, show_id).await.unwrap()[0].id;

    let new_source = new_downloads.path().join(file_name);
    std::fs::write(&new_source, b"new episode").unwrap();
    let new_download = episode_download(
        &state,
        show_id,
        profile_id,
        vec![episode_ids[0]],
        title,
        "hash-new",
    )
    .await;
    db::downloads::set_content_path(&state.db, new_download, &new_source.to_string_lossy())
        .await
        .unwrap();

    assert_eq!(
        api::importer::run_pending(&state).await,
        api::importer::Summary {
            imported: 1,
            failed: 0
        }
    );

    assert_eq!(std::fs::read(&target).unwrap(), b"new episode");
    let files = db::shows::files_of(&state.db, show_id).await.unwrap();
    assert_eq!(files.len(), 1);
    assert_ne!(files[0].id, old_file);
    assert_eq!(files[0].show_profile_id, Some(profile_id));
    assert_eq!(recycled_file(bin.path(), relative), b"old episode");
    assert!(
        server
            .received_requests()
            .await
            .unwrap_or_default()
            .is_empty()
    );
    server.verify().await;
}

#[tokio::test]
async fn a_retry_of_a_same_name_episode_upgrade_is_already_imported() {
    let (state, _dir) = direct_state().await;
    enable_episode_renaming(&state).await;
    let library = tempfile::tempdir().unwrap();
    let old_downloads = tempfile::tempdir().unwrap();
    let new_downloads = tempfile::tempdir().unwrap();
    let bin = tempfile::tempdir().unwrap();
    let (show_id, episode_ids) = seed_show(&state, &library.path().to_string_lossy()).await;
    let profile_id = attach_import_show_profile(&state, show_id).await;
    db::settings::set_string(&state.db, "recycle_bin.path", &bin.path().to_string_lossy())
        .await
        .unwrap();
    let file_name = "Example.Show.S01E01.1080p.WEBDL.x264-GRP.mkv";
    let title = "Example.Show.S01E01.1080p.WEBDL.x264-GRP";
    let old_source = old_downloads.path().join(file_name);
    std::fs::write(&old_source, b"old episode").unwrap();
    let old_download = episode_download(
        &state,
        show_id,
        profile_id,
        vec![episode_ids[0]],
        title,
        "hash-old",
    )
    .await;
    db::downloads::set_content_path(&state.db, old_download, &old_source.to_string_lossy())
        .await
        .unwrap();
    api::importer::run_pending(&state).await;
    let new_source = new_downloads.path().join(file_name);
    std::fs::write(&new_source, b"new episode").unwrap();
    let new_download = episode_download(
        &state,
        show_id,
        profile_id,
        vec![episode_ids[0]],
        title,
        "hash-new",
    )
    .await;
    db::downloads::set_content_path(&state.db, new_download, &new_source.to_string_lossy())
        .await
        .unwrap();
    api::importer::run_pending(&state).await;
    let relative = "Season 1/Example Show - S01E01 - Episode 1 WEBDL-1080p.mkv";
    let target = library.path().join("Example Show").join(relative);
    let upgraded = db::shows::files_of(&state.db, show_id).await.unwrap()[0].id;
    state
        .db
        .execute_unprepared(&format!(
            "UPDATE downloads SET state = 'completed' WHERE id = {new_download}"
        ))
        .await
        .unwrap();

    assert_eq!(
        api::importer::run_pending(&state).await,
        api::importer::Summary {
            imported: 1,
            failed: 0
        }
    );

    assert_eq!(std::fs::read(&target).unwrap(), b"new episode");
    let files = db::shows::files_of(&state.db, show_id).await.unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].id, upgraded);
    assert_eq!(recycled_file(bin.path(), relative), b"old episode");
}

#[tokio::test]
async fn a_second_show_profile_never_takes_over_the_first_profiles_file() {
    let (state, _dir) = direct_state().await;
    enable_episode_renaming(&state).await;
    let library = tempfile::tempdir().unwrap();
    let first_downloads = tempfile::tempdir().unwrap();
    let second_downloads = tempfile::tempdir().unwrap();
    let (show_id, episode_ids) = seed_show(&state, &library.path().to_string_lossy()).await;
    let first_profile = attach_import_show_profile(&state, show_id).await;
    let second_profile = attach_second_import_show_profile(&state, show_id).await;
    let file_name = "Example.Show.S01E01.1080p.WEBDL.x264-GRP.mkv";
    let title = "Example.Show.S01E01.1080p.WEBDL.x264-GRP";
    let first_source = first_downloads.path().join(file_name);
    std::fs::write(&first_source, b"first profile episode").unwrap();
    let first_download = episode_download(
        &state,
        show_id,
        first_profile,
        vec![episode_ids[0]],
        title,
        "hash-first",
    )
    .await;
    db::downloads::set_content_path(&state.db, first_download, &first_source.to_string_lossy())
        .await
        .unwrap();
    api::importer::run_pending(&state).await;
    let first_file = db::shows::files_of(&state.db, show_id).await.unwrap()[0].id;
    let second_source = second_downloads.path().join(file_name);
    std::fs::write(&second_source, b"second profile episode").unwrap();
    let second_download = episode_download(
        &state,
        show_id,
        second_profile,
        vec![episode_ids[0]],
        title,
        "hash-second",
    )
    .await;
    db::downloads::set_content_path(&state.db, second_download, &second_source.to_string_lossy())
        .await
        .unwrap();

    assert_eq!(
        api::importer::run_pending(&state).await,
        api::importer::Summary {
            imported: 0,
            failed: 1
        }
    );

    let relative = "Season 1/Example Show - S01E01 - Episode 1 WEBDL-1080p.mkv";
    let target = library.path().join("Example Show").join(relative);
    assert_eq!(std::fs::read(&target).unwrap(), b"first profile episode");
    assert_eq!(
        std::fs::read(&second_source).unwrap(),
        b"second profile episode"
    );
    let files = db::shows::files_of(&state.db, show_id).await.unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].id, first_file);
    assert_eq!(files[0].show_profile_id, Some(first_profile));
}

#[tokio::test]
async fn a_proper_episode_uses_the_parsed_version_in_its_name() {
    let (state, _dir) = direct_state().await;
    enable_episode_renaming(&state).await;
    let library = tempfile::tempdir().unwrap();
    let downloads_dir = tempfile::tempdir().unwrap();
    let (show_id, episode_ids) = seed_show(&state, &library.path().to_string_lossy()).await;
    let profile_id = attach_import_show_profile(&state, show_id).await;
    let title = "Example.Show.S01E01.PROPER.1080p.WEBDL.x264-GRP";
    let source = downloads_dir.path().join(format!("{title}.mkv"));
    std::fs::write(&source, b"proper episode").unwrap();
    let download = episode_download(
        &state,
        show_id,
        profile_id,
        vec![episode_ids[0]],
        title,
        "hash-proper",
    )
    .await;
    db::downloads::set_content_path(&state.db, download, &source.to_string_lossy())
        .await
        .unwrap();

    let summary = api::importer::run_pending(&state).await;

    assert_eq!(
        summary,
        api::importer::Summary {
            imported: 1,
            failed: 0
        }
    );
    let target = library
        .path()
        .join("Example Show")
        .join("Season 1")
        .join("Example Show - S01E01 - Episode 1 WEBDL-1080p Proper.mkv");
    assert_eq!(std::fs::read(&target).unwrap(), b"proper episode");
}

#[tokio::test]
async fn a_v2_episode_uses_the_parsed_version_in_its_name() {
    let (state, _dir) = direct_state().await;
    enable_episode_renaming(&state).await;
    let library = tempfile::tempdir().unwrap();
    let downloads_dir = tempfile::tempdir().unwrap();
    let (show_id, episode_ids) = seed_show(&state, &library.path().to_string_lossy()).await;
    let profile_id = attach_import_show_profile(&state, show_id).await;
    let title = "Example.Show.S01E02.v2.1080p.WEBDL.x264-GRP";
    let source = downloads_dir.path().join(format!("{title}.mkv"));
    std::fs::write(&source, b"v2 episode").unwrap();
    let download = episode_download(
        &state,
        show_id,
        profile_id,
        vec![episode_ids[1]],
        title,
        "hash-v2",
    )
    .await;
    db::downloads::set_content_path(&state.db, download, &source.to_string_lossy())
        .await
        .unwrap();

    let summary = api::importer::run_pending(&state).await;

    assert_eq!(
        summary,
        api::importer::Summary {
            imported: 1,
            failed: 0
        }
    );
    let target = library
        .path()
        .join("Example Show")
        .join("Season 1")
        .join("Example Show - S01E02 - Episode 2 WEBDL-1080p Proper.mkv");
    assert_eq!(std::fs::read(&target).unwrap(), b"v2 episode");
}

#[tokio::test]
async fn a_rate_limited_indexer_is_skipped_on_the_next_tv_search() {
    let torznab = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "120"))
        .expect(1)
        .mount(&torznab)
        .await;

    let app = App::new().await;
    let (_show_id, episode_ids) = seed_show(&app.state, "/shows-limited").await;
    add_indexer(&app.state, &torznab).await;
    let episode_id = episode_ids[0];

    async fn search(app: &App, episode_id: i32) -> Value {
        let (status, reply) = app
            .owner(
                Method::GET,
                &format!("/api/v1/episodes/{episode_id}/releases"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        reply
    }

    let reply = search(&app, episode_id).await;
    assert_eq!(reply["releases"], json!([]));
    let errors = reply["indexerErrors"].as_array().unwrap();
    assert_eq!(errors.len(), 1, "{reply}");
    assert!(
        errors[0]["message"]
            .as_str()
            .unwrap()
            .contains("rate limiting")
    );
    assert_eq!(errors[0]["consecutiveFailures"], 1);
    assert!(!errors[0]["backoffUntil"].as_str().unwrap().is_empty());

    // The next search skips the indexer without hitting it again.
    let reply = search(&app, episode_id).await;
    let errors = reply["indexerErrors"].as_array().unwrap();
    assert_eq!(errors.len(), 1, "{reply}");
    assert!(
        errors[0]["message"]
            .as_str()
            .unwrap()
            .contains("backed off"),
        "{reply}"
    );
    assert_eq!(errors[0]["consecutiveFailures"], 1);
    torznab.verify().await;
}

#[tokio::test]
async fn a_tv_search_with_no_accepted_release_records_search_empty() {
    let torznab = MockServer::start().await;
    let empty_feed = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0"><channel></channel></rss>
"#
    .to_owned();
    mount_torznab_tvsearch(&torznab, empty_feed, 1).await;

    let app = App::new().await;
    let (show_id, episode_ids) = seed_show(&app.state, "/shows-empty").await;
    add_indexer(&app.state, &torznab).await;
    let episode_id = episode_ids[1];
    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/episodes/{episode_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["releases"], json!([]));
    let (_, me) = app.owner(Method::GET, "/api/v1/me", None).await;
    let events = db::events::list(&app.state.db).await.unwrap();
    let empty: Vec<_> = events
        .iter()
        .filter(|event| event.kind == "search.empty")
        .collect();
    assert_eq!(empty.len(), 1);
    assert_eq!(empty[0].payload["showId"], json!(show_id));
    assert_eq!(empty[0].payload["showTitle"], "Example Show");
    assert_eq!(empty[0].payload["tvdbId"], json!(78804));
    assert_eq!(empty[0].payload["episodeId"], json!(episode_id));
    assert_eq!(empty[0].payload["seasonNumber"], Value::Null);
    assert_eq!(empty[0].payload["releases"], json!(0));
    assert_eq!(empty[0].payload["indexerErrors"], json!(0));
    assert_eq!(empty[0].dedupe_key, None);
    assert_eq!(empty[0].actor, me["user"]["id"].as_str().unwrap());
}

#[tokio::test]
async fn an_episode_upgrade_never_removes_a_file_outside_the_show_folder() {
    let (state, _dir) = direct_state().await;
    let library = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let other = outside.path().join("other.mkv");
    std::fs::write(&other, "not ours").unwrap();
    let (show_id, episode_ids) = seed_show(&state, &library.path().to_string_lossy()).await;
    let profile_id = attach_import_show_profile(&state, show_id).await;
    db::shows::adopt_episode_files(
        &state.db,
        show_id,
        profile_id,
        &[db::shows::AdoptedEpisodeFile {
            relative_path: other.to_string_lossy().replace('\\', "/"),
            size: 8,
            quality_id: 4,
            release_group: None,
            scene_name: None,
            languages: Vec::new(),
            episodes: vec![(1, 1)],
            indexer_flags: None,
        }],
    )
    .await
    .unwrap();
    let title = "Example.Show.S01E01.1080p.WEBDL.x264-GRP";
    let source = outside.path().join(format!("{title}.mkv"));
    std::fs::write(&source, "new").unwrap();
    let download = db::downloads::create_for_show(
        &state.db,
        db::downloads::NewShowDownload {
            show_profile_id: Some(profile_id),
            show_id,
            episode_ids: vec![episode_ids[0]],
            indexer_id: None,
            download_client_id: None,
            client_download_id: "hash".into(),
            release_title: title.into(),
            quality_id: 3,
            custom_format_score: 0,
            size: 3,
            state: "completed".into(),
        },
    )
    .await
    .unwrap();
    db::downloads::set_content_path(&state.db, download.id, &source.to_string_lossy())
        .await
        .unwrap();
    let summary = api::importer::run_pending(&state).await;
    assert_eq!(summary.imported, 1);
    let files = db::shows::files_of(&state.db, show_id).await.unwrap();
    assert_eq!(
        files.len(),
        2,
        "the unmanaged file stays recorded and its file stays on disk"
    );
    assert!(other.exists());
}

/// Limits one show quality profile to a single allowed quality.
async fn set_show_profile_quality(state: &AppState, quality_profile_id: i32, quality_id: i32) {
    let mut profile: quality_profiles::ActiveModel =
        quality_profiles::Entity::find_by_id(quality_profile_id)
            .one(&state.db)
            .await
            .unwrap()
            .expect("the show quality profile")
            .into();
    profile.cutoff_quality_id = Set(quality_id);
    profile.upgrade_allowed = Set(true);
    profile.items = Set(json!([
        { "type": "quality", "qualityId": quality_id, "allowed": true }
    ]));
    profile.update(&state.db).await.unwrap();
}

/// Attaches a show profile to a show and returns its `show_profiles` id and
/// its quality profile id. With a name, clones the seeded `Any` show profile
/// as a second quality profile first; without one, uses `Any` and makes the
/// link primary.
async fn attach_show_profile(app: &App, show_id: i32, name: Option<&str>) -> (i32, i32) {
    let any = db::profiles::list_for_kind(&app.state.db, db::profiles::SHOW)
        .await
        .unwrap()
        .into_iter()
        .find(|profile| profile.name == "Any")
        .expect("the seeded Any show profile");
    let quality_profile_id = match name {
        None => any.id,
        Some(name) => {
            let mut second: quality_profiles::ActiveModel = any.into();
            second.id = Default::default();
            second.name = Set(name.to_owned());
            second.insert(&app.state.db).await.unwrap().id
        }
    };
    let link = db::entities::show_profiles::ActiveModel {
        show_id: Set(show_id),
        quality_profile_id: Set(quality_profile_id),
        is_primary: Set(name.is_none()),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap()
    .id;
    (link, quality_profile_id)
}

fn cached_tv_release(
    show_id: i32,
    episode_ids: Vec<i32>,
    quality_profile_id: i32,
    show_profile_id: Option<i32>,
    hash: &str,
    title: &str,
) -> unseenarr_core::search::CachedRelease {
    unseenarr_core::search::CachedRelease {
        target: unseenarr_core::search::CachedTarget::Tv {
            show_id,
            episode_ids,
            quality_profile_id,
            show_profile_id,
        },
        indexer_id: 1,
        indexer_name: "Alpha".to_owned(),
        guid: format!("guid-{hash}"),
        title: title.to_owned(),
        indexer_flags: Vec::new(),
        minimum_ratio: None,
        minimum_seed_time_seconds: None,
        download_url: None,
        magnet_url: Some(format!("magnet:?xt=urn:btih:{hash}&dn={title}")),
        info_hash: Some(hash.to_owned()),
        size: Some(5_000_000_000),
        quality_id: 7,
        custom_format_score: 0,
        protocol: "torrent".to_owned(),
        accepted: true,
        group: Vec::new(),
    }
}

async fn grab_cached(app: &App, id: &str) -> (StatusCode, Value) {
    app.owner(
        Method::POST,
        "/api/v1/releases/grab",
        Some(json!({ "id": id })),
    )
    .await
}

const HASH_ONE: &str = "1111111111111111111111111111111111111111";
const HASH_TWO: &str = "2222222222222222222222222222222222222222";

#[tokio::test]
async fn two_episodes_of_one_show_profile_download_together() {
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 2).await;
    let app = App::new().await;
    let (show_id, episode_ids) = seed_show(&app.state, "/shows").await;
    add_client(&app.state, &qbittorrent).await;
    let (link, quality_profile_id) = attach_show_profile(&app, show_id, None).await;
    for (n, hash) in [(0usize, HASH_ONE), (1, HASH_TWO)] {
        let title = format!("Example.Show.S01E0{}.1080p.WEBDL.x264-GRP", n + 1);
        app.state.search_cache.insert(
            format!("rel{n}"),
            cached_tv_release(
                show_id,
                vec![episode_ids[n]],
                quality_profile_id,
                Some(link),
                hash,
                &title,
            ),
        );
        let (status, reply) = grab_cached(&app, &format!("rel{n}")).await;
        assert_eq!(status, StatusCode::OK, "episode {} grab: {reply}", n + 1);
    }
    qbittorrent.verify().await;
}

#[tokio::test]
async fn overlapping_episodes_of_one_show_profile_are_refused() {
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 1).await;
    let app = App::new().await;
    let (show_id, episode_ids) = seed_show(&app.state, "/shows").await;
    add_client(&app.state, &qbittorrent).await;
    let (link, quality_profile_id) = attach_show_profile(&app, show_id, None).await;
    let title = "Example.Show.S01E01.1080p.WEBDL.x264-GRP";
    app.state.search_cache.insert(
        "first".into(),
        cached_tv_release(
            show_id,
            vec![episode_ids[0]],
            quality_profile_id,
            Some(link),
            HASH_ONE,
            title,
        ),
    );
    app.state.search_cache.insert(
        "second".into(),
        cached_tv_release(
            show_id,
            vec![episode_ids[0]],
            quality_profile_id,
            Some(link),
            HASH_TWO,
            title,
        ),
    );
    let (status, reply) = grab_cached(&app, "first").await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let (status, reply) = grab_cached(&app, "second").await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "download_exists");
    assert_eq!(
        db::downloads::list_active(&app.state.db)
            .await
            .unwrap()
            .len(),
        1
    );
    qbittorrent.verify().await;
}

#[tokio::test]
async fn a_pack_grab_is_refused_while_one_of_its_episodes_is_active() {
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 1).await;
    let app = App::new().await;
    let (show_id, episode_ids) = seed_show(&app.state, "/shows").await;
    add_client(&app.state, &qbittorrent).await;
    let (link, quality_profile_id) = attach_show_profile(&app, show_id, None).await;
    app.state.search_cache.insert(
        "single".into(),
        cached_tv_release(
            show_id,
            vec![episode_ids[0]],
            quality_profile_id,
            Some(link),
            HASH_ONE,
            "Example.Show.S01E01.1080p.WEBDL.x264-GRP",
        ),
    );
    app.state.search_cache.insert(
        "pack".into(),
        cached_tv_release(
            show_id,
            episode_ids.clone(),
            quality_profile_id,
            Some(link),
            HASH_TWO,
            "Example.Show.S01.1080p.WEBDL.x264-GRP",
        ),
    );
    let (status, reply) = grab_cached(&app, "single").await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let (status, reply) = grab_cached(&app, "pack").await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "download_exists");
    assert_eq!(
        db::downloads::list_active(&app.state.db)
            .await
            .unwrap()
            .len(),
        1
    );
    qbittorrent.verify().await;
}

#[tokio::test]
async fn an_episode_grab_is_refused_while_a_pack_covering_it_is_active() {
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 1).await;
    let app = App::new().await;
    let (show_id, episode_ids) = seed_show(&app.state, "/shows").await;
    add_client(&app.state, &qbittorrent).await;
    let (link, quality_profile_id) = attach_show_profile(&app, show_id, None).await;
    app.state.search_cache.insert(
        "pack".into(),
        cached_tv_release(
            show_id,
            episode_ids.clone(),
            quality_profile_id,
            Some(link),
            HASH_ONE,
            "Example.Show.S01.1080p.WEBDL.x264-GRP",
        ),
    );
    app.state.search_cache.insert(
        "single".into(),
        cached_tv_release(
            show_id,
            vec![episode_ids[1]],
            quality_profile_id,
            Some(link),
            HASH_TWO,
            "Example.Show.S01E02.1080p.WEBDL.x264-GRP",
        ),
    );
    let (status, reply) = grab_cached(&app, "pack").await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let (status, reply) = grab_cached(&app, "single").await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "download_exists");
    assert_eq!(
        db::downloads::list_active(&app.state.db)
            .await
            .unwrap()
            .len(),
        1
    );
    qbittorrent.verify().await;
}

#[tokio::test]
async fn two_show_profiles_of_one_show_do_not_block_each_other() {
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 2).await;
    let app = App::new().await;
    let (show_id, episode_ids) = seed_show(&app.state, "/shows").await;
    add_client(&app.state, &qbittorrent).await;
    let (first, first_quality) = attach_show_profile(&app, show_id, None).await;
    let (second, second_quality) = attach_show_profile(&app, show_id, Some("Second")).await;
    let title = "Example.Show.S01E01.1080p.WEBDL.x264-GRP";
    app.state.search_cache.insert(
        "first".into(),
        cached_tv_release(
            show_id,
            vec![episode_ids[0]],
            first_quality,
            Some(first),
            HASH_ONE,
            title,
        ),
    );
    app.state.search_cache.insert(
        "second".into(),
        cached_tv_release(
            show_id,
            vec![episode_ids[0]],
            second_quality,
            Some(second),
            HASH_TWO,
            title,
        ),
    );
    let (status, reply) = grab_cached(&app, "first").await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let (status, reply) = grab_cached(&app, "second").await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(
        db::downloads::list_active(&app.state.db)
            .await
            .unwrap()
            .len(),
        2
    );
    qbittorrent.verify().await;
}

async fn mount_error_torrent(server: &MockServer, hash: &str) {
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .and(query_param("category", CATEGORY))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
            "hash": hash,
            "name": "Example.Show.S01E02.1080p.WEBDL.x264-GRP",
            "category": CATEGORY,
            "state": "error",
            "progress": 0.25,
            "size": 5_000_000_000_i64,
            "amount_left": 3_750_000_000_i64,
            "dlspeed": 0,
            "eta": 0,
        }])))
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .respond_with(ResponseTemplate::new(200))
        .mount(server)
        .await;
}

#[tokio::test]
async fn another_profiles_active_download_does_not_block_a_show_search() {
    let torznab = MockServer::start().await;
    mount_torznab_tvsearch(
        &torznab,
        feed(
            "Example.Show.S01E02.1080p.WEBDL.x264-GRP",
            "guid-show-profile",
            5_000_000_000,
        ),
        1,
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 1).await;

    let app = App::new().await;
    let (show_id, episode_ids) = seed_show(&app.state, "/shows-profile-search").await;
    add_indexer(&app.state, &torznab).await;
    add_client(&app.state, &qbittorrent).await;
    let (primary, _) = attach_show_profile(&app, show_id, None).await;
    let (second, _) = attach_show_profile(&app, show_id, Some("Second")).await;
    for index in [0, 2] {
        let mut episode: episodes::ActiveModel = episodes::Entity::find_by_id(episode_ids[index])
            .one(&app.state.db)
            .await
            .unwrap()
            .unwrap()
            .into();
        episode.monitored = Set(false);
        episode.update(&app.state.db).await.unwrap();
    }
    let active = db::downloads::create_for_show(
        &app.state.db,
        db::downloads::NewShowDownload {
            show_id,
            show_profile_id: Some(second),
            episode_ids: vec![episode_ids[1]],
            indexer_id: None,
            download_client_id: None,
            client_download_id: "active-second".into(),
            release_title: "Example.Show.S01E02.1080p.WEBDL.x264-GRP".into(),
            quality_id: 3,
            custom_format_score: 0,
            size: 5_000_000_000,
            state: "downloading".into(),
        },
    )
    .await
    .unwrap();

    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("/api/v1/shows/{show_id}/search"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["searched"], 1, "{reply}");
    assert_eq!(reply["grabbed"], 1, "{reply}");
    let rows = downloads::Entity::find().all(&app.state.db).await.unwrap();
    assert_eq!(rows.len(), 2, "the primary profile grab is recorded");
    let grabbed = rows.iter().find(|row| row.id != active.id).unwrap();
    assert_eq!(grabbed.show_profile_id, Some(primary));
    assert_eq!(grabbed.state, "queued");
    qbittorrent.verify().await;
}

#[tokio::test]
async fn a_failed_download_searches_its_own_show_profile_past_another_profiles_active_download() {
    let torznab = MockServer::start().await;
    let releases_feed = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
<channel>
<item>
<title>Example.Show.S01E02.1080p.WEBDL.x264-GRP</title>
<guid>guid-webdl</guid>
<description>test release</description>
<size>5000000000</size>
<torznab:attr name="seeders" value="10"/>
<torznab:attr name="peers" value="12"/>
<torznab:attr name="infohash" value="{HASH_ONE}"/>
<torznab:attr name="magneturl" value="magnet:?xt=urn:btih:{HASH_ONE}&amp;dn=x"/>
</item>
<item>
<title>Example.Show.S01E02.SDTV.x264-GRP</title>
<guid>guid-sdtv</guid>
<description>test release</description>
<size>3000000000</size>
<torznab:attr name="seeders" value="10"/>
<torznab:attr name="peers" value="12"/>
<torznab:attr name="infohash" value="{HASH_TWO}"/>
<torznab:attr name="magneturl" value="magnet:?xt=urn:btih:{HASH_TWO}&amp;dn=x"/>
</item>
</channel>
</rss>"#
    );
    mount_torznab_tvsearch(&torznab, releases_feed, 1).await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 1).await;
    mount_error_torrent(&qbittorrent, HASH).await;

    let app = App::new().await;
    let (show_id, episode_ids) = seed_show(&app.state, "/shows-failed-profile").await;
    add_indexer(&app.state, &torznab).await;
    add_client(&app.state, &qbittorrent).await;
    let (primary, _) = attach_show_profile(&app, show_id, None).await;
    let (second, second_quality) = attach_show_profile(&app, show_id, Some("SD Only")).await;
    let mut profile: quality_profiles::ActiveModel =
        quality_profiles::Entity::find_by_id(second_quality)
            .one(&app.state.db)
            .await
            .unwrap()
            .unwrap()
            .into();
    profile.cutoff_quality_id = Set(1);
    profile.items = Set(json!([
        { "type": "quality", "qualityId": 1, "allowed": true }
    ]));
    profile.update(&app.state.db).await.unwrap();
    let client_id = db::download_clients::list(&app.state.db)
        .await
        .unwrap()
        .first()
        .unwrap()
        .model
        .id;
    let active = db::downloads::create_for_show(
        &app.state.db,
        db::downloads::NewShowDownload {
            show_id,
            show_profile_id: Some(primary),
            episode_ids: vec![episode_ids[1]],
            indexer_id: None,
            download_client_id: None,
            client_download_id: HASH_ONE.into(),
            release_title: "Example.Show.S01E02.1080p.WEBDL.x264-GRP".into(),
            quality_id: 3,
            custom_format_score: 0,
            size: 5_000_000_000,
            state: "downloading".into(),
        },
    )
    .await
    .unwrap();
    let failed = db::downloads::create_for_show(
        &app.state.db,
        db::downloads::NewShowDownload {
            show_id,
            show_profile_id: Some(second),
            episode_ids: vec![episode_ids[1]],
            indexer_id: None,
            download_client_id: Some(client_id),
            client_download_id: HASH.into(),
            release_title: "Example.Show.S01E02.1080p.WEBDL.x264-GRP".into(),
            quality_id: 3,
            custom_format_score: 0,
            size: 5_000_000_000,
            state: "queued".into(),
        },
    )
    .await
    .unwrap();

    let mut poller = api::downloads::Poller::new();
    poller.poll(&app.state, 1000, 2).await.unwrap();

    let failed = db::downloads::find(&app.state.db, failed.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(failed.state, "failed");
    let rows = downloads::Entity::find().all(&app.state.db).await.unwrap();
    assert_eq!(
        rows.len(),
        3,
        "the replacement under the failed profile is recorded"
    );
    let replacement = rows
        .iter()
        .find(|row| row.id != active.id && row.id != failed.id)
        .unwrap();
    assert_eq!(replacement.state, "queued");
    assert_eq!(replacement.show_profile_id, Some(second));
    assert_eq!(replacement.quality_id, 1);
    assert_eq!(
        replacement.release_title,
        "Example.Show.S01E02.SDTV.x264-GRP"
    );
    qbittorrent.verify().await;
}

#[tokio::test]
async fn a_failed_download_searches_its_own_profile_and_prefers_a_season_pack() {
    let torznab = MockServer::start().await;
    mount_torznab_tvsearch(
        &torznab,
        feed_many(&[
            (
                "Example.Show.S01E02.1080p.WEBDL.x264-GRP",
                "guid-retry-primary",
                5_000_000_000,
                HASH,
            ),
            (
                "Example.Show.S01E02.2160p.WEBDL.x265-GRP",
                "guid-retry-single",
                5_000_000_000,
                HASH_TWO,
            ),
            (
                "Example.Show.S01.2160p.WEBDL.x265-GRP",
                "guid-retry-pack",
                15_000_000_000,
                HASH2,
            ),
        ]),
        1,
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 1).await;
    mount_error_torrent(&qbittorrent, HASH_ONE).await;

    let app = App::new().await;
    let (show_id, episode_ids) = seed_show(&app.state, "/shows-retry-profiles").await;
    add_indexer(&app.state, &torznab).await;
    let client_id = add_client(&app.state, &qbittorrent).await;
    let (_primary, primary_quality) = attach_show_profile(&app, show_id, None).await;
    let (second, second_quality) = attach_show_profile(&app, show_id, Some("Second")).await;
    set_show_profile_quality(&app.state, primary_quality, 3).await;
    set_show_profile_quality(&app.state, second_quality, 18).await;
    let failed = db::downloads::create_for_show(
        &app.state.db,
        db::downloads::NewShowDownload {
            show_id,
            show_profile_id: Some(second),
            episode_ids: vec![episode_ids[1]],
            indexer_id: None,
            download_client_id: Some(client_id),
            client_download_id: HASH_ONE.into(),
            release_title: "Example.Show.S01E02.2160p.WEBRip.x265-OLD".into(),
            quality_id: 18,
            custom_format_score: 0,
            size: 5_000_000_000,
            state: "queued".into(),
        },
    )
    .await
    .unwrap();

    let mut poller = api::downloads::Poller::new();
    poller.poll(&app.state, 1000, 2).await.unwrap();

    let failed = db::downloads::find(&app.state.db, failed.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(failed.state, "failed");
    let rows = downloads::Entity::find().all(&app.state.db).await.unwrap();
    assert_eq!(rows.len(), 2, "the replacement pack is recorded");
    let replacement = rows.iter().find(|row| row.id != failed.id).unwrap();
    assert_eq!(replacement.state, "queued");
    assert_eq!(replacement.show_profile_id, Some(second));
    assert_eq!(replacement.quality_id, 18);
    assert_eq!(
        replacement.release_title,
        "Example.Show.S01.2160p.WEBDL.x265-GRP"
    );
    let covered = db::shows::episodes_of_download(&app.state.db, replacement.id)
        .await
        .unwrap();
    let mut covered_ids: Vec<i32> = covered.iter().map(|episode| episode.id).collect();
    covered_ids.sort_unstable();
    assert_eq!(covered_ids, episode_ids);
    qbittorrent.verify().await;
}

#[tokio::test]
async fn a_failed_download_searches_one_episode_when_the_season_is_partially_wanted() {
    let torznab = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "caps"))
        .respond_with(ResponseTemplate::new(200).set_body_string(JACKETT_CAPS))
        .mount(&torznab)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "tvsearch"))
        .and(query_param("ep", "2"))
        .respond_with(ResponseTemplate::new(200).set_body_string(feed_many(&[(
            "Example.Show.S01E02.2160p.WEBDL.x265-GRP",
            "guid-retry-partial-single",
            5_000_000_000,
            HASH_TWO,
        )])))
        .expect(1)
        .mount(&torznab)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "tvsearch"))
        .and(query_param_is_missing("ep"))
        .respond_with(ResponseTemplate::new(200).set_body_string(feed_many(&[(
            "Example.Show.S01.2160p.WEBDL.x265-GRP",
            "guid-retry-partial-pack",
            15_000_000_000,
            HASH2,
        )])))
        .expect(0)
        .mount(&torznab)
        .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 1).await;
    mount_error_torrent(&qbittorrent, HASH_ONE).await;

    let app = App::new().await;
    let (show_id, episode_ids) = seed_show(&app.state, "/shows-retry-partial").await;
    add_indexer(&app.state, &torznab).await;
    let client_id = add_client(&app.state, &qbittorrent).await;
    let (_primary, _) = attach_show_profile(&app, show_id, None).await;
    let (second, second_quality) = attach_show_profile(&app, show_id, Some("Second")).await;
    set_show_profile_quality(&app.state, second_quality, 18).await;
    add_show_file(
        &app.state,
        show_id,
        Some(second),
        vec![episode_ids[0]],
        18,
        "Example.Show.S01E01.2160p.WEBDL.x265-GRP",
    )
    .await;
    let failed = db::downloads::create_for_show(
        &app.state.db,
        db::downloads::NewShowDownload {
            show_id,
            show_profile_id: Some(second),
            episode_ids: vec![episode_ids[1]],
            indexer_id: None,
            download_client_id: Some(client_id),
            client_download_id: HASH_ONE.into(),
            release_title: "Example.Show.S01E02.2160p.WEBRip.x265-OLD".into(),
            quality_id: 18,
            custom_format_score: 0,
            size: 5_000_000_000,
            state: "queued".into(),
        },
    )
    .await
    .unwrap();

    let mut poller = api::downloads::Poller::new();
    poller.poll(&app.state, 1000, 2).await.unwrap();

    let failed = db::downloads::find(&app.state.db, failed.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(failed.state, "failed");
    let rows = downloads::Entity::find().all(&app.state.db).await.unwrap();
    assert_eq!(rows.len(), 2, "the replacement episode is recorded");
    let replacement = rows.iter().find(|row| row.id != failed.id).unwrap();
    assert_eq!(replacement.show_profile_id, Some(second));
    assert_eq!(
        replacement.release_title,
        "Example.Show.S01E02.2160p.WEBDL.x265-GRP"
    );
    let covered = db::shows::episodes_of_download(&app.state.db, replacement.id)
        .await
        .unwrap();
    assert_eq!(
        covered.iter().map(|episode| episode.id).collect::<Vec<_>>(),
        [episode_ids[1]]
    );
    qbittorrent.verify().await;
}

#[tokio::test]
async fn a_failed_download_is_not_replaced_while_its_own_profile_has_an_active_download() {
    let torznab = MockServer::start().await;
    mount_torznab_tvsearch(
        &torznab,
        feed(
            "Example.Show.S01E02.1080p.WEBDL.x264-GRP",
            "guid-failed-blocked",
            5_000_000_000,
        ),
        0,
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 0).await;
    mount_error_torrent(&qbittorrent, HASH).await;

    let app = App::new().await;
    let (show_id, episode_ids) = seed_show(&app.state, "/shows-failed-blocked").await;
    add_indexer(&app.state, &torznab).await;
    add_client(&app.state, &qbittorrent).await;
    let (_primary, _) = attach_show_profile(&app, show_id, None).await;
    let (second, _) = attach_show_profile(&app, show_id, Some("Second")).await;
    let client_id = db::download_clients::list(&app.state.db)
        .await
        .unwrap()
        .first()
        .unwrap()
        .model
        .id;
    let active = db::downloads::create_for_show(
        &app.state.db,
        db::downloads::NewShowDownload {
            show_id,
            show_profile_id: Some(second),
            episode_ids: vec![episode_ids[1]],
            indexer_id: None,
            download_client_id: None,
            client_download_id: "active-same-profile".into(),
            release_title: "Example.Show.S01E02.SDTV.x264-GRP".into(),
            quality_id: 1,
            custom_format_score: 0,
            size: 3_000_000_000,
            state: "downloading".into(),
        },
    )
    .await
    .unwrap();
    let failed = db::downloads::create_for_show(
        &app.state.db,
        db::downloads::NewShowDownload {
            show_id,
            show_profile_id: Some(second),
            episode_ids: vec![episode_ids[1]],
            indexer_id: None,
            download_client_id: Some(client_id),
            client_download_id: HASH.into(),
            release_title: "Example.Show.S01E02.1080p.WEBDL.x264-GRP".into(),
            quality_id: 3,
            custom_format_score: 0,
            size: 5_000_000_000,
            state: "queued".into(),
        },
    )
    .await
    .unwrap();

    let mut poller = api::downloads::Poller::new();
    poller.poll(&app.state, 1000, 2).await.unwrap();

    let failed = db::downloads::find(&app.state.db, failed.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(failed.state, "failed");
    let rows = downloads::Entity::find().all(&app.state.db).await.unwrap();
    assert_eq!(rows.len(), 2, "no replacement is searched or grabbed");
    assert!(
        rows.iter()
            .any(|row| row.id == active.id && row.state == "downloading")
    );
    qbittorrent.verify().await;
}

fn contains_file(dir: &std::path::Path, name: &str) -> bool {
    std::fs::read_dir(dir).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            let path = entry.path();
            if path.is_dir() {
                contains_file(&path, name)
            } else {
                path.file_name().and_then(|entry| entry.to_str()) == Some(name)
            }
        })
    })
}

#[tokio::test]
async fn an_episode_upgrade_discards_old_subtitles_and_leaves_other_episodes() {
    let (state, _dir) = direct_state().await;
    enable_episode_renaming(&state).await;
    let library = tempfile::tempdir().unwrap();
    let downloads_dir = tempfile::tempdir().unwrap();
    let bin = tempfile::tempdir().unwrap();
    db::settings::set_string(&state.db, "recycle_bin.path", &bin.path().to_string_lossy())
        .await
        .unwrap();
    let (show_id, episode_ids) = seed_show(&state, &library.path().to_string_lossy()).await;
    let profile_id = attach_import_show_profile(&state, show_id).await;
    let show_dir = library.path().join("Example Show");
    let season_dir = show_dir.join("Season 1");
    std::fs::create_dir_all(&season_dir).unwrap();

    let old_relative = "Season 1/Example Show - S01E01 - Episode 1 WEBDL-720p.mkv";
    std::fs::write(show_dir.join(old_relative), b"old episode").unwrap();
    let old = db::shows::create_episode_file(
        &state.db,
        &db::shows::NewEpisodeFile {
            show_id,
            show_profile_id: Some(profile_id),
            relative_path: old_relative.into(),
            size: 11,
            quality_id: 3,
            release_group: None,
            scene_name: None,
            episode_ids: vec![episode_ids[0]],
            indexer_flags: None,
        },
    )
    .await
    .unwrap();
    let old_external = "Season 1/Example Show - S01E01 - Episode 1 WEBDL-720p.en.srt";
    let old_provider = "Season 1/Example Show - S01E01 - Episode 1 WEBDL-720p.fr.srt";
    let old_alt = "Season 1/Example Show - S01E01 - Episode 1 WEBDL-720p.en.ass";
    std::fs::write(show_dir.join(old_external), b"old external").unwrap();
    std::fs::write(show_dir.join(old_provider), b"old provider").unwrap();
    std::fs::write(show_dir.join(old_alt), b"old alternate").unwrap();
    db::subtitles::record_external(
        &state.db,
        db::subtitles::Target::EpisodeFile(old.id),
        &[db::subtitles::Found {
            language: "en".into(),
            kind: unseenarr_core::subtitle::Kind::Normal,
            relative_path: old_external.into(),
        }],
    )
    .await
    .unwrap();
    db::subtitles::insert_provider(
        &state.db,
        db::subtitles::Downloaded {
            target: db::subtitles::Target::EpisodeFile(old.id),
            language: "fr".into(),
            kind: unseenarr_core::subtitle::Kind::Normal,
            relative_path: old_provider.into(),
            provider: "opensubtitles".into(),
            provider_id: "1".into(),
            score: 70,
        },
    )
    .await
    .unwrap();
    db::history::record_imported_show(
        &state.db,
        Some(show_id),
        Some(episode_ids[0]),
        json!({
            "relativePath": old_relative,
            "sidecars": [
                "Example Show - S01E01 - Episode 1 WEBDL-720p.en.srt",
                "Example Show - S01E01 - Episode 1 WEBDL-720p.en.ass"
            ]
        })
        .to_string(),
    )
    .await
    .unwrap();

    let other_relative = "Season 1/Example Show - S01E02 - Episode 2 WEBDL-1080p.mkv";
    std::fs::write(show_dir.join(other_relative), b"other episode").unwrap();
    let other = db::shows::create_episode_file(
        &state.db,
        &db::shows::NewEpisodeFile {
            show_id,
            show_profile_id: Some(profile_id),
            relative_path: other_relative.into(),
            size: 13,
            quality_id: 3,
            release_group: None,
            scene_name: None,
            episode_ids: vec![episode_ids[1]],
            indexer_flags: None,
        },
    )
    .await
    .unwrap();
    let other_sub = "Season 1/Example Show - S01E02 - Episode 2 WEBDL-1080p.en.srt";
    let other_alt = "Season 1/Example Show - S01E02 - Episode 2 WEBDL-1080p.en.ass";
    std::fs::write(show_dir.join(other_sub), b"other subtitle").unwrap();
    std::fs::write(show_dir.join(other_alt), b"other alternate").unwrap();
    db::subtitles::record_external(
        &state.db,
        db::subtitles::Target::EpisodeFile(other.id),
        &[db::subtitles::Found {
            language: "en".into(),
            kind: unseenarr_core::subtitle::Kind::Normal,
            relative_path: other_sub.into(),
        }],
    )
    .await
    .unwrap();
    db::history::record_imported_show(
        &state.db,
        Some(show_id),
        Some(episode_ids[1]),
        json!({
            "relativePath": other_relative,
            "sidecars": [
                "Example Show - S01E02 - Episode 2 WEBDL-1080p.en.srt",
                "Example Show - S01E02 - Episode 2 WEBDL-1080p.en.ass"
            ]
        })
        .to_string(),
    )
    .await
    .unwrap();

    let title = "Example.Show.S01E01.1080p.WEBDL.x264-GRP";
    let source = downloads_dir.path().join(format!("{title}.mkv"));
    std::fs::write(&source, b"new episode").unwrap();
    std::fs::write(
        downloads_dir.path().join(format!("{title}.en.srt")),
        b"new subtitle",
    )
    .unwrap();
    let download = db::downloads::create_for_show(
        &state.db,
        db::downloads::NewShowDownload {
            show_profile_id: Some(profile_id),
            show_id,
            episode_ids: vec![episode_ids[0]],
            indexer_id: None,
            download_client_id: None,
            client_download_id: "hash-episode-upgrade-subtitles".into(),
            release_title: title.into(),
            quality_id: 3,
            custom_format_score: 0,
            size: 11,
            state: "completed".into(),
        },
    )
    .await
    .unwrap();
    db::downloads::set_content_path(&state.db, download.id, &source.to_string_lossy())
        .await
        .unwrap();

    let summary = api::importer::run_pending(&state).await;
    assert_eq!(
        summary,
        api::importer::Summary {
            imported: 1,
            failed: 0
        }
    );
    let new_relative = "Season 1/Example Show - S01E01 - Episode 1 WEBDL-1080p.mkv";
    let new_sub = "Season 1/Example Show - S01E01 - Episode 1 WEBDL-1080p.en.srt";
    for name in [old_relative, old_external, old_provider, old_alt] {
        assert!(
            !show_dir.join(name).exists(),
            "{name} should leave the show folder"
        );
        let base = name.rsplit('/').next().unwrap();
        assert!(
            contains_file(bin.path(), base),
            "{base} should be in the recycle bin"
        );
    }
    assert!(show_dir.join(new_relative).exists());
    assert!(show_dir.join(new_sub).exists());
    assert!(show_dir.join(other_relative).exists());
    assert!(show_dir.join(other_sub).exists());
    assert!(show_dir.join(other_alt).exists());
    let rows = db::subtitles::of_show(&state.db, show_id).await.unwrap();
    let mut paths: Vec<&str> = rows.iter().map(|row| row.relative_path.as_str()).collect();
    paths.sort();
    assert_eq!(paths, [new_sub, other_sub]);
}

#[tokio::test]
async fn a_failed_episode_discard_keeps_the_old_file_and_reports_it_without_failing_the_import() {
    let (state, _dir) = direct_state().await;
    enable_episode_renaming(&state).await;
    let library = tempfile::tempdir().unwrap();
    let downloads_dir = tempfile::tempdir().unwrap();
    let (show_id, episode_ids) = seed_show(&state, &library.path().to_string_lossy()).await;
    let profile_id = attach_import_show_profile(&state, show_id).await;
    let show_dir = library.path().join("Example Show");
    let season_dir = show_dir.join("Season 1");
    std::fs::create_dir_all(&season_dir).unwrap();
    let old_relative = "Season 1/Example Show - S01E01 - Episode 1 WEBDL-720p.mkv";
    std::fs::write(show_dir.join(old_relative), b"old episode").unwrap();
    let old = db::shows::create_episode_file(
        &state.db,
        &db::shows::NewEpisodeFile {
            show_id,
            show_profile_id: Some(profile_id),
            relative_path: old_relative.into(),
            size: 11,
            quality_id: 3,
            release_group: None,
            scene_name: None,
            episode_ids: vec![episode_ids[0]],
            indexer_flags: None,
        },
    )
    .await
    .unwrap();
    let title = "Example.Show.S01E01.1080p.WEBDL.x264-GRP";
    let source = downloads_dir.path().join(format!("{title}.mkv"));
    std::fs::write(&source, b"new episode").unwrap();
    let download = episode_download(
        &state,
        show_id,
        profile_id,
        vec![episode_ids[0]],
        title,
        "hash-failed-discard",
    )
    .await;
    db::downloads::set_content_path(&state.db, download, &source.to_string_lossy())
        .await
        .unwrap();
    db::settings::set_string(
        &state.db,
        "recycle_bin.path",
        &library.path().to_string_lossy(),
    )
    .await
    .unwrap();

    let summary = api::importer::run_pending(&state).await;
    assert_eq!(
        summary,
        api::importer::Summary {
            imported: 1,
            failed: 0
        }
    );
    let new_relative = "Season 1/Example Show - S01E01 - Episode 1 WEBDL-1080p.mkv";
    assert!(show_dir.join(old_relative).exists());
    assert!(show_dir.join(new_relative).exists());
    let files = db::shows::files_of(&state.db, show_id).await.unwrap();
    assert_eq!(files.len(), 2);
    let kept = files.iter().find(|file| file.id == old.id).unwrap();
    assert_eq!(kept.show_profile_id, None);
    let links = db::shows::episodes_of_file(&state.db, old.id)
        .await
        .unwrap();
    assert_eq!(
        links.iter().map(|episode| episode.id).collect::<Vec<_>>(),
        [episode_ids[0]]
    );
    let new = files
        .iter()
        .find(|file| file.relative_path == new_relative)
        .expect("the new managed file");
    assert_eq!(new.show_profile_id, Some(profile_id));
    let stored = db::downloads::find(&state.db, download)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.state, "imported");

    let rows = history::Entity::find().all(&state.db).await.unwrap();
    let carrying: Vec<Value> = rows
        .iter()
        .filter(|row| row.event == "imported")
        .filter(|row| row.data.contains("WEBDL-720p.mkv"))
        .filter_map(|row| serde_json::from_str(&row.data).ok())
        .collect();
    assert_eq!(
        carrying.len(),
        1,
        "the kept file warning must appear in one history row, got {carrying:?}"
    );
    let events = db::events::list(&state.db).await.unwrap();
    let completed = events
        .iter()
        .find(|event| event.kind == "import.completed")
        .expect("an import.completed event");
    assert!(
        completed.payload["deletedFiles"]
            .as_array()
            .is_some_and(Vec::is_empty)
    );
    assert_eq!(completed.payload["isUpgrade"], true);
    let skipped = completed.payload["skipped"]
        .as_array()
        .expect("the warning list");
    assert!(
        skipped.iter().any(|entry| entry
            .as_str()
            .unwrap_or_default()
            .contains("WEBDL-720p.mkv")),
        "{skipped:?}"
    );
}

#[tokio::test]
async fn an_episode_upgrade_with_the_same_stem_keeps_the_placed_sidecars() {
    let (state, _dir) = direct_state().await;
    let library = tempfile::tempdir().unwrap();
    let downloads_dir = tempfile::tempdir().unwrap();
    let (show_id, episode_ids) = seed_show(&state, &library.path().to_string_lossy()).await;
    let profile_id = attach_import_show_profile(&state, show_id).await;
    let show_dir = library.path().join("Example Show");
    let season_dir = show_dir.join("Season 1");
    std::fs::create_dir_all(&season_dir).unwrap();

    let stem = "Example.Show.S01E01.1080p.WEBDL.x264-GRP";
    let old_relative = format!("Season 1/{stem}.avi");
    std::fs::write(show_dir.join(&old_relative), b"old episode").unwrap();
    db::shows::create_episode_file(
        &state.db,
        &db::shows::NewEpisodeFile {
            show_id,
            show_profile_id: Some(profile_id),
            relative_path: old_relative.clone(),
            size: 11,
            quality_id: 3,
            release_group: None,
            scene_name: None,
            episode_ids: vec![episode_ids[0]],
            indexer_flags: None,
        },
    )
    .await
    .unwrap();
    let srt = format!("{stem}.en.srt");
    let ass = format!("{stem}.en.ass");
    db::history::record_imported_show(
        &state.db,
        Some(show_id),
        Some(episode_ids[0]),
        json!({
            "relativePath": old_relative,
            "sidecars": [srt, ass]
        })
        .to_string(),
    )
    .await
    .unwrap();

    let source = downloads_dir.path().join(format!("{stem}.mkv"));
    std::fs::write(&source, b"new episode").unwrap();
    std::fs::write(downloads_dir.path().join(&srt), b"new subtitle").unwrap();
    std::fs::write(downloads_dir.path().join(&ass), b"new alternate").unwrap();
    let download = db::downloads::create_for_show(
        &state.db,
        db::downloads::NewShowDownload {
            show_profile_id: Some(profile_id),
            show_id,
            episode_ids: vec![episode_ids[0]],
            indexer_id: None,
            download_client_id: None,
            client_download_id: "hash-same-stem".into(),
            release_title: stem.into(),
            quality_id: 3,
            custom_format_score: 0,
            size: 11,
            state: "completed".into(),
        },
    )
    .await
    .unwrap();
    db::downloads::set_content_path(&state.db, download.id, &source.to_string_lossy())
        .await
        .unwrap();

    let summary = api::importer::run_pending(&state).await;
    assert_eq!(
        summary,
        api::importer::Summary {
            imported: 1,
            failed: 0
        }
    );
    assert!(!show_dir.join(&old_relative).exists());
    assert!(season_dir.join(format!("{stem}.mkv")).exists());
    assert!(season_dir.join(&srt).exists(), "the placed srt survives");
    assert!(season_dir.join(&ass).exists(), "the placed ass survives");
}

#[tokio::test]
async fn an_episode_upgrade_keeps_a_multi_episode_file_for_unreplaced_episodes() {
    let (state, _dir) = direct_state().await;
    let library = tempfile::tempdir().unwrap();
    let downloads_dir = tempfile::tempdir().unwrap();
    let (show_id, episode_ids) = seed_show(&state, &library.path().to_string_lossy()).await;
    let profile_id = attach_import_show_profile(&state, show_id).await;
    let show_dir = library.path().join("Example Show");
    let season_dir = show_dir.join("Season 1");
    std::fs::create_dir_all(&season_dir).unwrap();

    let old_stem = "Example.Show.S01E01E02.720p.WEBDL.x264-GRP";
    let old_relative = format!("Season 1/{old_stem}.mkv");
    std::fs::write(show_dir.join(&old_relative), b"old episodes").unwrap();
    let old = db::shows::create_episode_file(
        &state.db,
        &db::shows::NewEpisodeFile {
            show_id,
            show_profile_id: Some(profile_id),
            relative_path: old_relative.clone(),
            size: 12,
            quality_id: 3,
            release_group: None,
            scene_name: None,
            episode_ids: vec![episode_ids[0], episode_ids[1]],
            indexer_flags: None,
        },
    )
    .await
    .unwrap();
    let old_sub = format!("Season 1/{old_stem}.en.srt");
    std::fs::write(show_dir.join(&old_sub), b"old subtitle").unwrap();
    db::subtitles::record_external(
        &state.db,
        db::subtitles::Target::EpisodeFile(old.id),
        &[db::subtitles::Found {
            language: "en".into(),
            kind: unseenarr_core::subtitle::Kind::Normal,
            relative_path: old_sub.clone(),
        }],
    )
    .await
    .unwrap();

    let new_stem = "Example.Show.S01E01.1080p.WEBDL.x264-GRP";
    let source = downloads_dir.path().join(format!("{new_stem}.mkv"));
    std::fs::write(&source, b"new episode").unwrap();
    let download = db::downloads::create_for_show(
        &state.db,
        db::downloads::NewShowDownload {
            show_profile_id: Some(profile_id),
            show_id,
            episode_ids: vec![episode_ids[0]],
            indexer_id: None,
            download_client_id: None,
            client_download_id: "hash-partial".into(),
            release_title: new_stem.into(),
            quality_id: 3,
            custom_format_score: 0,
            size: 11,
            state: "completed".into(),
        },
    )
    .await
    .unwrap();
    db::downloads::set_content_path(&state.db, download.id, &source.to_string_lossy())
        .await
        .unwrap();

    let summary = api::importer::run_pending(&state).await;
    assert_eq!(
        summary,
        api::importer::Summary {
            imported: 1,
            failed: 0
        }
    );
    assert!(show_dir.join(&old_relative).exists());
    assert!(show_dir.join(&old_sub).exists());
    assert!(season_dir.join(format!("{new_stem}.mkv")).exists());
    let old_links = db::shows::episodes_of_file(&state.db, old.id)
        .await
        .unwrap();
    assert_eq!(
        old_links
            .iter()
            .map(|episode| episode.id)
            .collect::<Vec<_>>(),
        [episode_ids[1]]
    );
    let new_file = db::shows::files_of(&state.db, show_id)
        .await
        .unwrap()
        .into_iter()
        .find(|file| file.relative_path == format!("Season 1/{new_stem}.mkv"))
        .expect("the new episode file");
    let new_links = db::shows::episodes_of_file(&state.db, new_file.id)
        .await
        .unwrap();
    assert_eq!(
        new_links
            .iter()
            .map(|episode| episode.id)
            .collect::<Vec<_>>(),
        [episode_ids[0]]
    );
    let rows = db::subtitles::of_show(&state.db, show_id).await.unwrap();
    assert!(
        rows.iter().any(|row| row.relative_path == old_sub),
        "the old subtitle row stays with its file"
    );
}

fn flagged_tv_feed(title: &str, guid: &str, size: u64) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
<channel>
<item>
<title>{title}</title>
<guid>{guid}</guid>
<description>test release</description>
<size>{size}</size>
<torznab:attr name="seeders" value="10"/>
<torznab:attr name="peers" value="12"/>
<torznab:attr name="infohash" value="{HASH}"/>
<torznab:attr name="magneturl" value="magnet:?xt=urn:btih:{HASH}&amp;dn=x"/>
<torznab:attr name="downloadvolumefactor" value="0"/>
</item>
</channel>
</rss>"#
    )
}

async fn add_freeleech_show_format(state: &AppState, profile_id: i32) {
    let format = custom_formats::ActiveModel {
        name: Set("FreeLeech".into()),
        media_kind: Set("show".into()),
        include_when_renaming: Set(false),
        specifications: Set(json!([{
            "name": "FreeLeech",
            "implementation": "IndexerFlagSpecification",
            "negate": false,
            "required": true,
            "fields": [{ "name": "value", "value": 1 }]
        }])),
        trash_id: Set(None),
        trash_synced: Set(false),
        created_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&state.db)
    .await
    .unwrap();
    quality_profile_custom_formats::ActiveModel {
        quality_profile_id: Set(profile_id),
        custom_format_id: Set(format.id),
        score: Set(100),
    }
    .insert(&state.db)
    .await
    .unwrap();
}

#[tokio::test]
async fn an_imported_episode_file_keeps_its_flags_and_the_same_flagged_release_is_not_an_upgrade() {
    let torznab = MockServer::start().await;
    let release_title = "Example.Show.S01E02.1080p.WEBDL.x264-GRP";
    mount_torznab_tvsearch(
        &torznab,
        flagged_tv_feed(release_title, "guid-ep2-free", 5_000_000_000),
        2,
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 1).await;

    let app = App::new().await;
    let library = tempfile::tempdir().unwrap();
    let downloads_dir = tempfile::tempdir().unwrap();
    let (show_id, episode_ids) = seed_show(&app.state, library.path().to_str().unwrap()).await;
    add_indexer(&app.state, &torznab).await;
    add_client(&app.state, &qbittorrent).await;
    let profile_id = create_show_profile(&app.state, "Flagged TV", true, 200).await;
    add_freeleech_show_format(&app.state, profile_id).await;
    db::shows::add_profile(&app.state.db, show_id, profile_id)
        .await
        .unwrap();
    let episode_id = episode_ids[1];

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/episodes/{episode_id}/releases?profileId={profile_id}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let release = &reply["releases"][0];
    assert_eq!(release["accepted"], true, "{reply}");
    assert_eq!(release["score"]["customFormatScore"], 100, "{reply}");
    let release_id = release["id"].as_str().unwrap().to_owned();

    let (status, grabbed) = app
        .owner(
            Method::POST,
            "/api/v1/releases/grab",
            Some(json!({ "id": release_id })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{grabbed}");
    let download_id = grabbed["downloadId"].as_i64().unwrap() as i32;
    let stored = db::downloads::find(&app.state.db, download_id)
        .await
        .unwrap()
        .expect("the download row exists");
    assert_eq!(stored.indexer_flags, Some(json!([1])));

    let source = downloads_dir.path().join(format!("{release_title}.mkv"));
    std::fs::write(&source, b"episode").unwrap();
    let mut active: downloads::ActiveModel = stored.into();
    active.state = Set("completed".into());
    active.update(&app.state.db).await.unwrap();
    db::downloads::set_content_path(&app.state.db, download_id, &source.to_string_lossy())
        .await
        .unwrap();
    let summary = api::importer::run_pending(&app.state).await;
    assert_eq!(
        summary,
        api::importer::Summary {
            imported: 1,
            failed: 0
        }
    );
    let files = db::shows::files_of(&app.state.db, show_id).await.unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].indexer_flags, Some(json!([1])));

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/episodes/{episode_id}/releases?profileId={profile_id}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let release = &reply["releases"][0];
    assert_eq!(release["score"]["customFormatScore"], 100, "{reply}");
    assert_eq!(release["accepted"], false, "{reply}");
    assert_eq!(release["rejections"][0]["code"], "not_an_upgrade");
    qbittorrent.verify().await;
}

#[tokio::test]
async fn an_episode_file_without_stored_flags_ignores_indexer_flag_conditions() {
    let torznab = MockServer::start().await;
    let release_title = "Example.Show.S01E02.1080p.WEBDL.x264-GRP";
    mount_torznab_tvsearch(
        &torznab,
        flagged_tv_feed(release_title, "guid-ep2-unknown", 5_000_000_000),
        1,
    )
    .await;

    let app = App::new().await;
    let (show_id, episode_ids) = seed_show(&app.state, "/shows-unknown-flags").await;
    add_indexer(&app.state, &torznab).await;
    let profile_id = create_show_profile(&app.state, "Unknown Flags TV", true, 200).await;
    add_freeleech_show_format(&app.state, profile_id).await;
    db::shows::add_profile(&app.state.db, show_id, profile_id)
        .await
        .unwrap();
    let link_id = db::shows::profiles_of(&app.state.db, show_id)
        .await
        .unwrap()
        .into_iter()
        .find(|link| link.quality_profile_id == profile_id)
        .unwrap()
        .id;
    let episode_id = episode_ids[1];
    db::shows::create_episode_file(
        &app.state.db,
        &db::shows::NewEpisodeFile {
            show_id,
            show_profile_id: Some(link_id),
            relative_path: format!("Season 1/{release_title}.mkv"),
            size: 5_000_000_000,
            quality_id: 3,
            release_group: Some("GRP".into()),
            scene_name: Some(release_title.into()),
            indexer_flags: None,
            episode_ids: vec![episode_id],
        },
    )
    .await
    .unwrap();

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/episodes/{episode_id}/releases?profileId={profile_id}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let release = &reply["releases"][0];
    assert_eq!(release["score"]["customFormatScore"], 0, "{reply}");
    assert_eq!(release["accepted"], false, "{reply}");
    assert_eq!(release["rejections"][0]["code"], "not_an_upgrade");
}

#[tokio::test]
async fn a_grab_recheck_ignores_flags_when_the_episode_file_flags_are_unknown() {
    let torznab = MockServer::start().await;
    let release_title = "Example.Show.S01E02.1080p.WEBDL.x264-GRP";
    mount_torznab_tvsearch(
        &torznab,
        flagged_tv_feed(release_title, "guid-ep2-unknown-recheck", 5_000_000_000),
        1,
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 0).await;

    let app = App::new().await;
    let (show_id, episode_ids) = seed_show(&app.state, "/shows-unknown-recheck").await;
    add_indexer(&app.state, &torznab).await;
    add_client(&app.state, &qbittorrent).await;
    let profile_id = create_show_profile(&app.state, "Unknown Flags Recheck", true, 200).await;
    add_freeleech_show_format(&app.state, profile_id).await;
    db::shows::add_profile(&app.state.db, show_id, profile_id)
        .await
        .unwrap();
    let link_id = db::shows::profiles_of(&app.state.db, show_id)
        .await
        .unwrap()
        .into_iter()
        .find(|link| link.quality_profile_id == profile_id)
        .unwrap()
        .id;
    let episode_id = episode_ids[1];

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/episodes/{episode_id}/releases?profileId={profile_id}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let release = &reply["releases"][0];
    assert_eq!(release["accepted"], true, "{reply}");
    assert_eq!(release["score"]["customFormatScore"], 100, "{reply}");
    let release_id = release["id"].as_str().unwrap().to_owned();

    db::shows::create_episode_file(
        &app.state.db,
        &db::shows::NewEpisodeFile {
            show_id,
            show_profile_id: Some(link_id),
            relative_path: format!("Season 1/{release_title}.mkv"),
            size: 5_000_000_000,
            quality_id: 3,
            release_group: Some("GRP".into()),
            scene_name: Some(release_title.into()),
            indexer_flags: None,
            episode_ids: vec![episode_id],
        },
    )
    .await
    .unwrap();

    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/releases/grab",
            Some(json!({ "id": release_id })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert!(
        reply["detail"]
            .as_str()
            .unwrap()
            .contains("does not upgrade"),
        "{reply}"
    );
    qbittorrent.verify().await;
}

#[tokio::test]
async fn a_grab_recheck_ignores_flags_with_the_shows_original_language() {
    let torznab = MockServer::start().await;
    let release_title = "Example.Show.S01E02.1080p.WEBDL.x264-GRP";
    mount_torznab_tvsearch(
        &torznab,
        feed(release_title, "guid-ep2-original-language", 5_000_000_000),
        1,
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 1).await;

    let app = App::new().await;
    let (show_id, episode_ids) = seed_show(&app.state, "/shows-original-language").await;
    let stored = db::shows::find(&app.state.db, show_id)
        .await
        .unwrap()
        .unwrap();
    let mut show: shows::ActiveModel = stored.into();
    show.original_language = Set(Some("ja".into()));
    show.update(&app.state.db).await.unwrap();
    add_indexer(&app.state, &torznab).await;
    add_client(&app.state, &qbittorrent).await;
    let profile_id = create_show_profile(&app.state, "Original Language TV", true, 200).await;
    let format = custom_formats::ActiveModel {
        name: Set("Japanese Language".into()),
        media_kind: Set("show".into()),
        include_when_renaming: Set(false),
        specifications: Set(json!([{
            "name": "Japanese",
            "implementation": "LanguageSpecification",
            "negate": false,
            "required": true,
            "fields": [{ "name": "value", "value": 8 }]
        }])),
        trash_id: Set(None),
        trash_synced: Set(false),
        created_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    quality_profile_custom_formats::ActiveModel {
        quality_profile_id: Set(profile_id),
        custom_format_id: Set(format.id),
        score: Set(100),
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    db::shows::add_profile(&app.state.db, show_id, profile_id)
        .await
        .unwrap();
    let link_id = db::shows::profiles_of(&app.state.db, show_id)
        .await
        .unwrap()
        .into_iter()
        .find(|link| link.quality_profile_id == profile_id)
        .unwrap()
        .id;
    let episode_id = episode_ids[1];
    db::shows::create_episode_file(
        &app.state.db,
        &db::shows::NewEpisodeFile {
            show_id,
            show_profile_id: Some(link_id),
            relative_path: "Season 1/Example.Show.S01E02.1080p.WEBDL.x264-OLD.mkv".into(),
            size: 5_000_000_000,
            quality_id: 3,
            release_group: Some("OLD".into()),
            scene_name: Some("Example.Show.S01E02.1080p.WEBDL.x264-OLD".into()),
            indexer_flags: None,
            episode_ids: vec![episode_id],
        },
    )
    .await
    .unwrap();
    let file = db::shows::files_of(&app.state.db, show_id)
        .await
        .unwrap()
        .pop()
        .unwrap();
    let mut file: episode_files::ActiveModel = file.into();
    file.languages = Set(Some(json!(["en"])));
    file.update(&app.state.db).await.unwrap();

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/episodes/{episode_id}/releases?profileId={profile_id}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let release = &reply["releases"][0];
    assert_eq!(release["accepted"], true, "{reply}");
    assert_eq!(release["score"]["customFormatScore"], 100, "{reply}");
    let release_id = release["id"].as_str().unwrap().to_owned();

    let (status, grabbed) = app
        .owner(
            Method::POST,
            "/api/v1/releases/grab",
            Some(json!({ "id": release_id })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{grabbed}");
    qbittorrent.verify().await;
}

#[tokio::test]
async fn a_pack_grab_recheck_uses_the_score_that_matches_each_existing_file() {
    let torznab = MockServer::start().await;
    let release_title = "Example.Show.S01E01E02.1080p.WEBDL.x264-GRP";
    mount_torznab_tvsearch(
        &torznab,
        flagged_tv_feed(release_title, "guid-pack-mixed-recheck", 10_000_000_000),
        1,
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 1).await;

    let app = App::new().await;
    let (show_id, episode_ids) = seed_show(&app.state, "/shows-mixed-recheck").await;
    add_indexer(&app.state, &torznab).await;
    add_client(&app.state, &qbittorrent).await;
    let profile_id = create_show_profile(&app.state, "Mixed Flags Recheck", true, 200).await;
    add_freeleech_show_format(&app.state, profile_id).await;
    let title_format = custom_formats::ActiveModel {
        name: Set("GRP".into()),
        media_kind: Set("show".into()),
        include_when_renaming: Set(false),
        specifications: Set(json!([{
            "name": "GRP",
            "implementation": "ReleaseTitleSpecification",
            "negate": false,
            "required": true,
            "fields": [{ "name": "value", "value": "GRP" }]
        }])),
        trash_id: Set(None),
        trash_synced: Set(false),
        created_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    quality_profile_custom_formats::ActiveModel {
        quality_profile_id: Set(profile_id),
        custom_format_id: Set(title_format.id),
        score: Set(50),
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    db::shows::add_profile(&app.state.db, show_id, profile_id)
        .await
        .unwrap();
    let link_id = db::shows::profiles_of(&app.state.db, show_id)
        .await
        .unwrap()
        .into_iter()
        .find(|link| link.quality_profile_id == profile_id)
        .unwrap()
        .id;
    let episode_id = episode_ids[1];

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/episodes/{episode_id}/releases?profileId={profile_id}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let release = &reply["releases"][0];
    assert_eq!(release["accepted"], true, "{reply}");
    assert_eq!(release["score"]["customFormatScore"], 150, "{reply}");
    let release_id = release["id"].as_str().unwrap().to_owned();

    db::shows::create_episode_file(
        &app.state.db,
        &db::shows::NewEpisodeFile {
            show_id,
            show_profile_id: Some(link_id),
            relative_path: "Season 1/Example.Show.S01E01.1080p.WEBDL.x264-GRP.mkv".into(),
            size: 5_000_000_000,
            quality_id: 3,
            release_group: Some("GRP".into()),
            scene_name: Some("Example.Show.S01E01.1080p.WEBDL.x264-GRP".into()),
            indexer_flags: None,
            episode_ids: vec![episode_ids[0]],
        },
    )
    .await
    .unwrap();
    db::shows::create_episode_file(
        &app.state.db,
        &db::shows::NewEpisodeFile {
            show_id,
            show_profile_id: Some(link_id),
            relative_path: "Season 1/Example.Show.S01E02.1080p.WEBDL.x264-OLD.mkv".into(),
            size: 5_000_000_000,
            quality_id: 3,
            release_group: Some("OLD".into()),
            scene_name: Some("Example.Show.S01E02.1080p.WEBDL.x264-OLD".into()),
            indexer_flags: Some(vec![1]),
            episode_ids: vec![episode_ids[1]],
        },
    )
    .await
    .unwrap();

    let (status, grabbed) = app
        .owner(
            Method::POST,
            "/api/v1/releases/grab",
            Some(json!({ "id": release_id })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{grabbed}");
    qbittorrent.verify().await;
}

#[tokio::test]
async fn interactive_tv_search_respects_the_interactive_switch_only() {
    let off = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&off)
        .await;
    let on = MockServer::start().await;
    mount_torznab_tvsearch(
        &on,
        feed(
            "Example.Show.S01E02.1080p.WEBDL.x264-GRP",
            "guid-interactive-ep2",
            5_000_000_000,
        ),
        1,
    )
    .await;

    let app = App::new().await;
    let (_, episode_ids) = seed_show(&app.state, "/shows").await;
    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/indexers",
            Some(json!({
                "name": "Interactive off",
                "url": off.uri(),
                "apiKey": "off-key",
                "enableAutomaticSearch": true,
                "enableInteractiveSearch": false,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/indexers",
            Some(json!({
                "name": "Interactive on",
                "url": format!("{}/api", on.uri()),
                "apiKey": "on-key",
                "enableAutomaticSearch": false,
                "enableInteractiveSearch": true,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/episodes/{}/releases", episode_ids[1]),
            None,
        )
        .await;

    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["indexerErrors"], json!([]));
    let releases = reply["releases"].as_array().unwrap();
    assert_eq!(releases.len(), 1, "{reply}");
    assert_eq!(releases[0]["indexerName"], "Interactive on");
    assert!(
        off.received_requests().await.unwrap_or_default().is_empty(),
        "an indexer with interactive search off must receive no manual TV search request"
    );
    off.verify().await;
}

#[tokio::test]
async fn a_season_search_respects_the_interactive_switch_only() {
    let off = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&off)
        .await;
    let on = MockServer::start().await;
    mount_torznab_tvsearch(
        &on,
        feed(
            "Example.Show.S01.1080p.WEBDL.x264-GRP",
            "guid-season-interactive",
            15_000_000_000,
        ),
        1,
    )
    .await;

    let app = App::new().await;
    let (show_id, episode_ids) = seed_show(&app.state, "/shows-season-interactive").await;
    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/indexers",
            Some(json!({
                "name": "Interactive off",
                "url": format!("{}/api", off.uri()),
                "apiKey": "off-key",
                "enableAutomaticSearch": true,
                "enableInteractiveSearch": false,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/indexers",
            Some(json!({
                "name": "Interactive on",
                "url": format!("{}/api", on.uri()),
                "apiKey": "on-key",
                "enableAutomaticSearch": false,
                "enableInteractiveSearch": true,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/shows/{show_id}/seasons/1/releases"),
            None,
        )
        .await;

    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["indexerErrors"], json!([]));
    let releases = reply["releases"].as_array().unwrap();
    assert_eq!(releases.len(), 1, "{reply}");
    assert_eq!(releases[0]["indexerName"], "Interactive on");
    assert_eq!(releases[0]["episodeIds"], json!(episode_ids));
    assert!(
        off.received_requests().await.unwrap_or_default().is_empty(),
        "an indexer with interactive search off must receive no manual season search request"
    );
    off.verify().await;
}

#[tokio::test]
async fn a_failed_tv_download_retry_skips_an_indexer_with_automatic_search_off() {
    let torznab = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&torznab)
        .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 0).await;
    mount_error_torrent(&qbittorrent, HASH_ONE).await;

    let app = App::new().await;
    let (show_id, episode_ids) = seed_show(&app.state, "/shows-failed-auto-off").await;
    db::indexers::create(
        &app.state.db,
        db::indexers::Values {
            name: "Automatic off".into(),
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
            enable_automatic_search: false,
            enable_interactive_search: true,
            enable_cross_seed: false,
            tags: Vec::new(),
        },
    )
    .await
    .unwrap();
    let client_id = add_client(&app.state, &qbittorrent).await;
    let (profile, _) = attach_show_profile(&app, show_id, None).await;
    let failed = db::downloads::create_for_show(
        &app.state.db,
        db::downloads::NewShowDownload {
            show_id,
            show_profile_id: Some(profile),
            episode_ids: vec![episode_ids[1]],
            indexer_id: None,
            download_client_id: Some(client_id),
            client_download_id: HASH_ONE.into(),
            release_title: "Example.Show.S01E02.1080p.WEBDL.x264-GRP".into(),
            quality_id: 3,
            custom_format_score: 0,
            size: 5_000_000_000,
            state: "queued".into(),
        },
    )
    .await
    .unwrap();

    let mut poller = api::downloads::Poller::new();
    poller.poll(&app.state, 1000, 2).await.unwrap();

    let failed = db::downloads::find(&app.state.db, failed.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(failed.state, "failed");
    let rows = downloads::Entity::find().all(&app.state.db).await.unwrap();
    assert_eq!(rows.len(), 1, "no replacement search runs");
    assert!(
        torznab
            .received_requests()
            .await
            .unwrap_or_default()
            .is_empty(),
        "the TV failed-download retry counts as automatic search and must skip the indexer"
    );
    torznab.verify().await;
    qbittorrent.verify().await;
}

async fn caps_requests(server: &MockServer) -> usize {
    server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .filter(|request| {
            request
                .url
                .query_pairs()
                .any(|(key, value)| key == "t" && value == "caps")
        })
        .count()
}

#[tokio::test]
async fn tv_search_and_grab_use_the_profile_sizes() {
    let torznab = MockServer::start().await;
    mount_torznab_tvsearch(
        &torznab,
        feed(
            "Example.Show.S01E02.1080p.WEBDL.x264-GRP",
            "guid-tv-sized",
            5_000_000_000,
        ),
        2,
    )
    .await;

    let app = App::new().await;
    let (_, episode_ids) = seed_show(&app.state, "/shows-sized").await;
    add_indexer(&app.state, &torznab).await;
    let quality_profile_id = show_profile_id_by_name(&app.state, "Any").await;
    let path = format!("/api/v1/quality-profiles/{quality_profile_id}");
    let episode_id = episode_ids[1];
    let search = format!("/api/v1/episodes/{episode_id}/releases");

    // 5 GB over 60 minutes is 83.3 MiB/min, below this profile's 100 minimum.
    let (status, patched) = app
        .owner(
            Method::PATCH,
            &path,
            Some(json!({
                "qualitySizes": [{
                    "qualityId": 3,
                    "minSize": 100.0,
                    "preferredSize": null,
                    "maxSize": null
                }]
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{patched}");
    let (status, reply) = app.owner(Method::GET, &search, None).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["releases"][0]["accepted"], false, "{reply}");
    assert_eq!(
        reply["releases"][0]["rejections"][0]["code"], "size_too_small",
        "{reply}"
    );

    // Clearing the profile sizes uses the shared show definition, which
    // accepts the release.
    let (status, cleared) = app
        .owner(Method::PATCH, &path, Some(json!({ "qualitySizes": null })))
        .await;
    assert_eq!(status, StatusCode::OK, "{cleared}");
    let (status, reply) = app.owner(Method::GET, &search, None).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["releases"][0]["accepted"], true, "{reply}");
    let release_id = reply["releases"][0]["id"].as_str().unwrap().to_owned();

    // A grab rechecks the profile sizes, so a size change after the search
    // refuses the cached release.
    let (status, _) = app
        .owner(
            Method::PATCH,
            &path,
            Some(json!({
                "qualitySizes": [{
                    "qualityId": 3,
                    "minSize": 100.0,
                    "preferredSize": null,
                    "maxSize": null
                }]
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/releases/grab",
            Some(json!({ "id": release_id })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert!(
        reply["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("minimum size"),
        "{reply}"
    );
}

#[tokio::test]
async fn rss_sync_uses_each_show_profiles_own_sizes() {
    let torznab = MockServer::start().await;
    mount_rss_torznab(
        &torznab,
        feed(
            "Example.Show.S01E01.1080p.WEBDL.x264-GRP",
            "guid-rss-sized",
            5_000_000_000,
        ),
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 1).await;

    let app = App::new().await;
    let (show_id, _episode_ids) = seed_show(&app.state, "/shows-rss-sized").await;
    add_indexer(&app.state, &torznab).await;
    add_client(&app.state, &qbittorrent).await;
    let (_primary, primary_quality) = attach_show_profile(&app, show_id, None).await;
    let (second, second_quality) = attach_show_profile(&app, show_id, Some("Second")).await;
    set_show_profile_quality(&app.state, primary_quality, 3).await;
    set_show_profile_quality(&app.state, second_quality, 3).await;

    // 5 GB over 60 minutes is 79.5 MiB/min: the primary's own 100 minimum
    // rejects it while the second profile keeps the shared show sizes.
    let mut profile: quality_profiles::ActiveModel =
        quality_profiles::Entity::find_by_id(primary_quality)
            .one(&app.state.db)
            .await
            .unwrap()
            .unwrap()
            .into();
    profile.quality_sizes = Set(Some(json!([{
        "qualityId": 3,
        "minSize": 100.0,
        "preferredSize": null,
        "maxSize": null
    }])));
    profile.update(&app.state.db).await.unwrap();

    api::rss::run(&app.state).await.unwrap();

    let rows = downloads::Entity::find().all(&app.state.db).await.unwrap();
    assert_eq!(rows.len(), 1, "only the profile whose sizes accept grabs");
    assert_eq!(rows[0].show_id, Some(show_id));
    assert_eq!(rows[0].show_profile_id, Some(second));
    qbittorrent.verify().await;
}

#[tokio::test]
async fn a_season_pack_grab_checks_sizes_against_the_total_runtime() {
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 1).await;
    let app = App::new().await;
    let (show_id, episode_ids) = seed_show(&app.state, "/shows-pack-runtime").await;
    add_client(&app.state, &qbittorrent).await;
    let (link, quality_profile_id) = attach_show_profile(&app, show_id, None).await;
    let mut profile: quality_profiles::ActiveModel =
        quality_profiles::Entity::find_by_id(quality_profile_id)
            .one(&app.state.db)
            .await
            .unwrap()
            .unwrap()
            .into();
    profile.quality_sizes = Set(Some(json!([{
        "qualityId": 3,
        "minSize": 0.0,
        "preferredSize": null,
        "maxSize": 80.0
    }])));
    profile.update(&app.state.db).await.unwrap();

    // The pack covers three 60 minute episodes: 12 GB over 180 minutes is
    // 63.6 MiB/min, under the 80 maximum. One episode's runtime alone would
    // be 190.7 MiB/min and refuse the pack.
    let mut release = cached_tv_release(
        show_id,
        episode_ids.clone(),
        quality_profile_id,
        Some(link),
        HASH_ONE,
        "Example.Show.S01.1080p.WEBDL.x264-GRP",
    );
    release.quality_id = 3;
    release.size = Some(12_000_000_000);
    app.state.search_cache.insert("pack".into(), release);
    let (status, reply) = grab_cached(&app, "pack").await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let rows = downloads::Entity::find().all(&app.state.db).await.unwrap();
    assert_eq!(rows.len(), 1);
    let linked = db::shows::episodes_of_download(&app.state.db, rows[0].id)
        .await
        .unwrap();
    assert_eq!(
        linked.iter().map(|episode| episode.id).collect::<Vec<_>>(),
        episode_ids
    );
    qbittorrent.verify().await;
}

#[tokio::test]
async fn two_tv_searches_share_one_caps_request() {
    let torznab = MockServer::start().await;
    mount_torznab_tvsearch(
        &torznab,
        feed(
            "Example.Show.S01E02.1080p.WEBDL.x264-GRP",
            "guid-tv-cached-caps",
            5_000_000_000,
        ),
        2,
    )
    .await;

    let app = App::new().await;
    let (_, episode_ids) = seed_show(&app.state, "/shows-cached-caps").await;
    add_indexer(&app.state, &torznab).await;
    let episode_id = episode_ids[1];
    for _ in 0..2 {
        let (status, reply) = app
            .owner(
                Method::GET,
                &format!("/api/v1/episodes/{episode_id}/releases"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        assert_eq!(reply["releases"].as_array().unwrap().len(), 1, "{reply}");
    }
    assert_eq!(caps_requests(&torznab).await, 1);
}

#[tokio::test]
async fn a_query_limit_skips_a_tv_search_without_backing_the_indexer_off() {
    let torznab = MockServer::start().await;
    mount_torznab_tvsearch(
        &torznab,
        feed(
            "Example.Show.S01E01.1080p.WEBDL.x264-GRP",
            "guid-ep1",
            5_000_000_000,
        ),
        1,
    )
    .await;
    let app = App::new().await;
    let (_show_id, episode_ids) = seed_show(&app.state, "/shows-query-limit").await;
    add_indexer(&app.state, &torznab).await;
    let indexer = db::indexers::list(&app.state.db).await.unwrap().remove(0);
    let indexer_id = indexer.model.id;
    let mut active: db::entities::indexers::ActiveModel = indexer.model.into();
    active.query_limit = Set(1);
    active.query_limit_period = Set("hour".into());
    active.update(&app.state.db).await.unwrap();

    let path = format!("/api/v1/episodes/{}/releases", episode_ids[0]);
    let (status, first) = app.owner(Method::GET, &path, None).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["releases"].as_array().unwrap().len(), 1, "{first}");
    let requests = torznab.received_requests().await.unwrap().len();

    let (status, second) = app.owner(Method::GET, &path, None).await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(second["releases"], json!([]), "{second}");
    let errors = second["indexerErrors"].as_array().unwrap();
    assert_eq!(errors.len(), 1, "{second}");
    assert!(
        errors[0]["message"]
            .as_str()
            .unwrap()
            .contains("Query limit reached (1 per hour)"),
        "{second}"
    );
    assert!(errors[0]["availableAgain"].is_string(), "{second}");
    assert!(errors[0]["backoffUntil"].is_null(), "{second}");
    assert!(errors[0]["consecutiveFailures"].is_null(), "{second}");
    assert_eq!(torznab.received_requests().await.unwrap().len(), requests);
    let indexer = db::indexers::list(&app.state.db)
        .await
        .unwrap()
        .into_iter()
        .find(|row| row.model.id == indexer_id)
        .unwrap();
    assert_eq!(indexer.model.consecutive_failures, 0);
    assert!(indexer.model.backoff_until.is_none());
}

#[tokio::test]
async fn a_saved_public_definition_answers_a_tv_search() {
    let app = App::new().await;
    let (show_id, episode_ids) = seed_show(&app.state, "/shows-cardigann").await;
    let tracker = MockServer::start().await;
    crate::definition_support::mount_tracker(
        &tracker,
        crate::definition_support::html_feed(
            "Example.Show.S01E02.1080p.WEBDL.x264-GRP",
            "2",
            "5 GB",
            "40",
            "2026-11-22T18:30:00Z",
        ),
    )
    .await;
    crate::definition_support::store_definition(
        &app.state,
        "tracker",
        crate::definition_support::DEFINITION,
    )
    .await;
    crate::definition_support::add_indexer(
        &app.state,
        "Public Tracker",
        "tracker",
        &tracker,
        json!([2000]),
        json!([5000]),
    )
    .await;
    let episode_id = episode_ids[1];
    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/episodes/{episode_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["showId"], show_id);
    assert_eq!(reply["episodeId"], episode_id);
    assert_eq!(reply["indexerErrors"], json!([]), "{reply}");
    let releases = reply["releases"].as_array().unwrap();
    assert_eq!(releases.len(), 1, "{reply}");
    assert_eq!(releases[0]["indexerName"], "Public Tracker");
    assert_eq!(
        releases[0]["title"],
        "Example.Show.S01E02.1080p.WEBDL.x264-GRP"
    );
    assert_eq!(releases[0]["accepted"], true);
    assert_eq!(releases[0]["episodeIds"], json!([episode_id]));
}
