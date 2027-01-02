//! RSS sync (issue #68, docs/08-integrations.md).

use better_auth::seaorm::sea_orm::{ActiveModelTrait, EntityTrait, Set};
use db::entities::{downloads, quality_profiles, root_folders};
use serde_json::json;
use tempfile::TempDir;
use wiremock::matchers::{body_string_contains, method, path, query_param, query_param_is_missing};
use wiremock::{Mock, MockServer, ResponseTemplate};

use api::AppState;

const CATEGORY: &str = "unseenarr";
const HASH: &str = "aaaabbbbccccddddeeeeffff0000111122223333";
const HASH2: &str = "1111222233334444555566667777888899990000";
const V1_TORRENT: &[u8] = include_bytes!("../../../fixtures/torrent/v1.torrent");

struct Fixture {
    state: AppState,
    _dir: TempDir,
}

impl Fixture {
    async fn new() -> Self {
        let (db, dir) = db::testing::temp_db().await;
        let state = AppState::new(db, "test secret", None).await.unwrap();
        Self { state, _dir: dir }
    }

    async fn seed_movie(
        &self,
        title: &str,
        year: i32,
        monitored: bool,
        digital_release: Option<&str>,
    ) -> i32 {
        let folder = root_folders::ActiveModel {
            path: Set(format!("/movies/{title}")),
            created_at: Set(db::now()),
            ..Default::default()
        }
        .insert(&self.state.db)
        .await
        .unwrap();
        let profile = quality_profiles::Entity::find()
            .one(&self.state.db)
            .await
            .unwrap()
            .unwrap();
        let movie = db::movies::create(
            &self.state.db,
            db::movies::NewMovie {
                metadata: db::movies::Metadata {
                    tmdb_id: year * 100 + title.len() as i32,
                    imdb_id: None,
                    title: title.to_owned(),
                    original_title: None,
                    original_language: None,
                    sort_title: title.to_ascii_lowercase(),
                    year,
                    overview: None,
                    runtime: Some(120),
                    status: "released".into(),
                    in_cinemas: None,
                    digital_release: digital_release.map(str::to_owned),
                    physical_release: None,
                    poster_path: None,
                    genres: Vec::new(),
                },
                collection_id: None,
                root_folder_id: folder.id,
                folder_name: format!("{title} ({year})"),
                monitored,
                minimum_availability: "released".into(),
            },
            &[profile.id],
            &[],
        )
        .await
        .unwrap();
        movie.model.id
    }

    /// A monitored, released movie with two profiles (two quality profiles).
    async fn seed_movie_two_profiles(&self, title: &str, year: i32) -> i32 {
        let folder = root_folders::ActiveModel {
            path: Set(format!("/movies/{title}")),
            created_at: Set(db::now()),
            ..Default::default()
        }
        .insert(&self.state.db)
        .await
        .unwrap();
        let profile = quality_profiles::Entity::find()
            .one(&self.state.db)
            .await
            .unwrap()
            .unwrap();
        // The profiles allow disjoint qualities — the primary only
        // Bluray-1080p (7), the second only WEBDL-1080p (3) — so each one
        // grabs a different release of the same feed.
        let profile_id = profile.id;
        let mut primary: quality_profiles::ActiveModel = profile.clone().into();
        primary.items = Set(json!([
            { "type": "quality", "qualityId": 7, "allowed": true }
        ]));
        primary.update(&self.state.db).await.unwrap();
        let mut second: quality_profiles::ActiveModel = profile.into();
        second.id = Default::default();
        second.name = Set("Second profile".into());
        second.items = Set(json!([
            { "type": "quality", "qualityId": 3, "allowed": true }
        ]));
        let second = second.insert(&self.state.db).await.unwrap();
        let movie = db::movies::create(
            &self.state.db,
            db::movies::NewMovie {
                metadata: db::movies::Metadata {
                    tmdb_id: year * 100 + title.len() as i32,
                    imdb_id: None,
                    title: title.to_owned(),
                    original_title: None,
                    original_language: None,
                    sort_title: title.to_ascii_lowercase(),
                    year,
                    overview: None,
                    runtime: Some(120),
                    status: "released".into(),
                    in_cinemas: None,
                    digital_release: Some("1999-03-31".into()),
                    physical_release: None,
                    poster_path: None,
                    genres: Vec::new(),
                },
                collection_id: None,
                root_folder_id: folder.id,
                folder_name: format!("{title} ({year})"),
                monitored: true,
                minimum_availability: "released".into(),
            },
            &[profile_id, second.id],
            &[],
        )
        .await
        .unwrap();
        assert_eq!(movie.profiles.len(), 2);
        movie.model.id
    }

    async fn add_indexer(&self, server: &MockServer) {
        self.add_named_indexer("Alpha", server).await;
    }

    async fn add_named_indexer(&self, name: &str, server: &MockServer) {
        self.add_named_indexer_with_rss(name, server, true).await;
    }

    async fn add_named_indexer_with_rss(&self, name: &str, server: &MockServer, enable_rss: bool) {
        db::indexers::create(
            &self.state.db,
            db::indexers::Values {
                tv_categories: serde_json::json!([]),
                name: name.into(),
                kind: "torznab".into(),
                url: format!("{}/api", server.uri()),
                api_key: db::secret::encrypt(&self.state.secrets, &db::secret::Secret::new("key")),
                categories: json!([]),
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
                enable_rss,
                enable_automatic_search: true,
                enable_interactive_search: true,
                enable_cross_seed: false,
                tags: Vec::new(),
            },
        )
        .await
        .unwrap();
    }

    async fn add_client(&self, server: &MockServer) -> i32 {
        self.add_client_with(server, Default::default(), true).await
    }

    async fn add_client_with(&self, server: &MockServer, password: &str, enabled: bool) -> i32 {
        db::download_clients::create(
            &self.state.db,
            db::download_clients::Values {
                name: "Local".into(),
                kind: "qbittorrent".into(),
                url: server.uri(),
                username: Some("admin".into()),
                password: Some(db::secret::encrypt(
                    &self.state.secrets,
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

    async fn update_client(&self, id: i32, password: &str, enabled: bool) {
        let current = db::download_clients::find(&self.state.db, id)
            .await
            .unwrap()
            .unwrap();
        db::download_clients::update(
            &self.state.db,
            id,
            db::download_clients::Values {
                name: current.model.name,
                kind: current.model.kind,
                url: current.model.url,
                username: current.model.username,
                password: Some(db::secret::encrypt(
                    &self.state.secrets,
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

    async fn download_count(&self) -> usize {
        downloads::Entity::find()
            .all(&self.state.db)
            .await
            .unwrap()
            .len()
    }

    async fn set_rss_last_seen(&self, guid: &str, at: Option<&str>) {
        let indexer = db::indexers::list(&self.state.db).await.unwrap().remove(0);
        db::indexers::set_rss_last_seen(&self.state.db, indexer.model.id, guid, at)
            .await
            .unwrap();
    }
}

const CAPS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<caps>
  <searching>
    <search available="yes" supportedParams="q"/>
    <movie-search available="yes" supportedParams="q"/>
  </searching>
  <categories>
    <category id="2000" name="Movies"/>
  </categories>
</caps>"#;

const PAGED_CAPS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<caps>
  <limits max="2" default="2" />
  <searching>
    <search available="yes" supportedParams="q"/>
    <movie-search available="yes" supportedParams="q"/>
  </searching>
  <categories>
    <category id="2000" name="Movies"/>
  </categories>
</caps>"#;

fn feed(items: &[(&str, &str, &str)]) -> String {
    let mut body = String::from(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
<channel>
<title>Test</title>
"#,
    );
    for (title, guid, pub_date) in items {
        body.push_str(&format!(
            r#"<item>
  <title>{title}</title>
  <guid>{guid}</guid>
  <pubDate>{pub_date}</pubDate>
  <torznab:attr name="seeders" value="10"/>
  <torznab:attr name="peers" value="20"/>
  <torznab:attr name="infohash" value="{HASH}"/>
  <torznab:attr name="magneturl" value="magnet:?xt=urn:btih:{HASH}&amp;dn={title}"/>
</item>
"#,
            title = xml_escape(title),
            guid = xml_escape(guid),
        ));
    }
    body.push_str("</channel></rss>");
    body
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

async fn mount_torznab(server: &MockServer, feed_body: String) {
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "caps"))
        .respond_with(ResponseTemplate::new(200).set_body_string(CAPS))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "movie"))
        .respond_with(ResponseTemplate::new(200).set_body_string(feed_body))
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

async fn mount_qbittorrent_refused_add(server: &MockServer) {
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

#[tokio::test]
async fn paused_automation_skips_rss_until_it_is_turned_back_on() {
    let torznab = MockServer::start().await;
    mount_torznab(
        &torznab,
        feed(&[(
            "The.Matrix.1999.1080p.BluRay.x264-GROUP",
            "guid-matrix",
            "Mon, 30 Nov 2026 10:00:00 +0000",
        )]),
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 1).await;

    let fixture = Fixture::new().await;
    fixture
        .seed_movie("The Matrix", 1999, true, Some("1999-03-31"))
        .await;
    fixture.add_indexer(&torznab).await;
    fixture.add_client(&qbittorrent).await;
    db::settings::set_bool(&fixture.state.db, "automation.paused", true)
        .await
        .unwrap();

    api::rss::run(&fixture.state).await.unwrap();
    assert_eq!(
        fixture.download_count().await,
        0,
        "paused automation must not grab"
    );

    db::settings::set_bool(&fixture.state.db, "automation.paused", false)
        .await
        .unwrap();
    api::rss::run(&fixture.state).await.unwrap();
    assert_eq!(fixture.download_count().await, 1);
    qbittorrent.verify().await;
}

#[tokio::test]
async fn a_wanted_movie_is_grabbed_once_and_the_same_feed_grabs_nothing_next_time() {
    let torznab = MockServer::start().await;
    mount_torznab(
        &torznab,
        feed(&[(
            "The.Matrix.1999.1080p.BluRay.x264-GROUP",
            "guid-matrix",
            "Mon, 30 Nov 2026 10:00:00 +0000",
        )]),
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 1).await;

    let fixture = Fixture::new().await;
    fixture
        .seed_movie("The Matrix", 1999, true, Some("1999-03-31"))
        .await;
    fixture.add_indexer(&torznab).await;
    fixture.add_client(&qbittorrent).await;

    api::rss::run(&fixture.state).await.unwrap();
    assert_eq!(fixture.download_count().await, 1, "the first run grabs");

    api::rss::run(&fixture.state).await.unwrap();
    assert_eq!(
        fixture.download_count().await,
        1,
        "the same feed must not grab twice"
    );
    qbittorrent.verify().await;
}

#[tokio::test]
async fn a_wanted_movie_is_grabbed_once_per_wanted_profile() {
    let torznab = MockServer::start().await;
    // Two releases with distinct hashes: one per profile quality.
    let feed_body = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
<channel>
<title>Test</title>
<item>
  <title>The.Matrix.1999.1080p.BluRay.x264-GROUP</title>
  <guid>guid-bluray</guid>
  <pubDate>Mon, 30 Nov 2026 10:00:00 +0000</pubDate>
  <torznab:attr name="seeders" value="10"/>
  <torznab:attr name="peers" value="20"/>
  <torznab:attr name="infohash" value="{HASH}"/>
  <torznab:attr name="magneturl" value="magnet:?xt=urn:btih:{HASH}"/>
</item>
<item>
  <title>The.Matrix.1999.1080p.WEB-DL.x264-GROUP</title>
  <guid>guid-webdl</guid>
  <pubDate>Mon, 30 Nov 2026 09:00:00 +0000</pubDate>
  <torznab:attr name="seeders" value="10"/>
  <torznab:attr name="peers" value="20"/>
  <torznab:attr name="infohash" value="{HASH2}"/>
  <torznab:attr name="magneturl" value="magnet:?xt=urn:btih:{HASH2}"/>
</item>
</channel></rss>"#
    );
    mount_torznab(&torznab, feed_body).await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 2).await;

    let fixture = Fixture::new().await;
    fixture.seed_movie_two_profiles("The Matrix", 1999).await;
    fixture.add_indexer(&torznab).await;
    fixture.add_client(&qbittorrent).await;

    api::rss::run(&fixture.state).await.unwrap();
    assert_eq!(fixture.download_count().await, 2, "one grab per profile");
    let rows = downloads::Entity::find()
        .all(&fixture.state.db)
        .await
        .unwrap();
    let mut profile_ids: Vec<Option<i32>> = rows.iter().map(|row| row.movie_profile_id).collect();
    profile_ids.sort_unstable();
    profile_ids.dedup();
    assert_eq!(profile_ids.len(), 2, "the grabs serve different profiles");
    assert!(profile_ids.iter().all(Option::is_some));
    let mut titles: Vec<&str> = rows.iter().map(|row| row.release_title.as_str()).collect();
    titles.sort_unstable();
    assert_eq!(
        titles,
        [
            "The.Matrix.1999.1080p.BluRay.x264-GROUP",
            "The.Matrix.1999.1080p.WEB-DL.x264-GROUP"
        ],
        "each profile grabs the release its quality allows"
    );

    api::rss::run(&fixture.state).await.unwrap();
    assert_eq!(
        fixture.download_count().await,
        2,
        "no second grab per profile"
    );
    qbittorrent.verify().await;
}

#[tokio::test]
async fn a_failed_client_grab_keeps_the_feed_marker_for_the_next_run() {
    let torznab = MockServer::start().await;
    mount_torznab(
        &torznab,
        feed(&[(
            "The.Matrix.1999.1080p.BluRay.x264-GROUP",
            "guid-matrix",
            "Mon, 30 Nov 2026 10:00:00 +0000",
        )]),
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

    let fixture = Fixture::new().await;
    fixture
        .seed_movie("The Matrix", 1999, true, Some("1999-03-31"))
        .await;
    fixture.add_indexer(&torznab).await;
    fixture.add_client(&qbittorrent).await;

    api::rss::run(&fixture.state).await.unwrap();
    assert_eq!(fixture.download_count().await, 0);
    let indexer = db::indexers::list(&fixture.state.db)
        .await
        .unwrap()
        .remove(0);
    assert_eq!(indexer.model.rss_last_seen_guid, None);

    qbittorrent.reset().await;
    mount_qbittorrent(&qbittorrent, 1).await;
    api::rss::run(&fixture.state).await.unwrap();
    assert_eq!(fixture.download_count().await, 1);
    qbittorrent.verify().await;
}

#[tokio::test]
async fn a_credential_error_keeps_the_marker_and_attempts_one_login_per_run() {
    let torznab = MockServer::start().await;
    let feed_body = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
<channel>
<title>Test</title>
<item>
  <title>The.Matrix.1999.1080p.BluRay.x264-GROUP</title>
  <guid>guid-bluray</guid>
  <pubDate>Mon, 30 Nov 2026 10:00:00 +0000</pubDate>
  <torznab:attr name="seeders" value="10"/>
  <torznab:attr name="peers" value="20"/>
  <torznab:attr name="infohash" value="{HASH}"/>
  <torznab:attr name="magneturl" value="magnet:?xt=urn:btih:{HASH}"/>
</item>
<item>
  <title>The.Matrix.1999.1080p.WEB-DL.x264-GROUP</title>
  <guid>guid-webdl</guid>
  <pubDate>Mon, 30 Nov 2026 09:00:00 +0000</pubDate>
  <torznab:attr name="seeders" value="10"/>
  <torznab:attr name="peers" value="20"/>
  <torznab:attr name="infohash" value="{HASH2}"/>
  <torznab:attr name="magneturl" value="magnet:?xt=urn:btih:{HASH2}"/>
</item>
</channel></rss>"#
    );
    mount_torznab(&torznab, feed_body).await;
    let qbittorrent = MockServer::start().await;
    mount_rejected_login(&qbittorrent).await;

    let fixture = Fixture::new().await;
    fixture.seed_movie_two_profiles("The Matrix", 1999).await;
    fixture.add_indexer(&torznab).await;
    let client_id = fixture
        .add_client_with(&qbittorrent, Default::default(), true)
        .await;

    api::rss::run(&fixture.state).await.unwrap();
    assert_eq!(fixture.download_count().await, 0);
    let indexer = db::indexers::list(&fixture.state.db)
        .await
        .unwrap()
        .remove(0);
    assert_eq!(indexer.model.rss_last_seen_guid, None);
    qbittorrent.verify().await;

    qbittorrent.reset().await;
    mount_qbittorrent(&qbittorrent, 2).await;
    fixture
        .update_client(client_id, Default::default(), true)
        .await;
    api::rss::run(&fixture.state).await.unwrap();
    assert_eq!(
        fixture.download_count().await,
        2,
        "the next run grabs both wanted profiles"
    );
    let indexer = db::indexers::list(&fixture.state.db)
        .await
        .unwrap()
        .remove(0);
    assert!(indexer.model.rss_last_seen_guid.is_some());
    qbittorrent.verify().await;
}

#[tokio::test]
async fn a_release_the_client_refuses_does_not_hold_the_marker() {
    let torznab = MockServer::start().await;
    mount_torznab(
        &torznab,
        feed(&[(
            "The.Matrix.1999.1080p.BluRay.x264-GROUP",
            "guid-matrix",
            "Mon, 30 Nov 2026 10:00:00 +0000",
        )]),
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent_refused_add(&qbittorrent).await;

    let fixture = Fixture::new().await;
    fixture
        .seed_movie("The Matrix", 1999, true, Some("1999-03-31"))
        .await;
    fixture.add_indexer(&torznab).await;
    fixture.add_client(&qbittorrent).await;

    api::rss::run(&fixture.state).await.unwrap();
    assert_eq!(fixture.download_count().await, 0);
    let indexer = db::indexers::list(&fixture.state.db)
        .await
        .unwrap()
        .remove(0);
    assert_eq!(
        indexer.model.rss_last_seen_guid.as_deref(),
        Some("guid-matrix"),
        "a release the client refused is not offered again"
    );
    qbittorrent.verify().await;
}

#[tokio::test]
async fn every_profile_keeps_the_marker_of_its_own_failing_indexer() {
    let bluray = MockServer::start().await;
    mount_torznab(
        &bluray,
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
<channel><title>Bluray</title><item>
  <title>The.Matrix.1999.1080p.BluRay.x264-GROUP</title>
  <guid>guid-bluray</guid>
  <pubDate>Mon, 30 Nov 2026 10:00:00 +0000</pubDate>
  <torznab:attr name="seeders" value="10"/>
  <torznab:attr name="peers" value="20"/>
  <torznab:attr name="infohash" value="{HASH}"/>
  <torznab:attr name="magneturl" value="magnet:?xt=urn:btih:{HASH}"/>
</item></channel></rss>"#
        ),
    )
    .await;
    let webdl = MockServer::start().await;
    mount_torznab(
        &webdl,
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
<channel><title>Webdl</title><item>
  <title>The.Matrix.1999.1080p.WEB-DL.x264-GROUP</title>
  <guid>guid-webdl</guid>
  <pubDate>Mon, 30 Nov 2026 09:00:00 +0000</pubDate>
  <torznab:attr name="seeders" value="10"/>
  <torznab:attr name="peers" value="20"/>
  <torznab:attr name="infohash" value="{HASH2}"/>
  <torznab:attr name="magneturl" value="magnet:?xt=urn:btih:{HASH2}"/>
</item></channel></rss>"#
        ),
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_rejected_login(&qbittorrent).await;

    let fixture = Fixture::new().await;
    fixture.seed_movie_two_profiles("The Matrix", 1999).await;
    fixture.add_named_indexer("Bluray", &bluray).await;
    fixture.add_named_indexer("Webdl", &webdl).await;
    let client_id = fixture
        .add_client_with(&qbittorrent, Default::default(), true)
        .await;

    api::rss::run(&fixture.state).await.unwrap();
    assert_eq!(fixture.download_count().await, 0);
    for indexer in db::indexers::list(&fixture.state.db).await.unwrap() {
        assert_eq!(
            indexer.model.rss_last_seen_guid, None,
            "{}",
            indexer.model.name
        );
    }
    qbittorrent.verify().await;

    qbittorrent.reset().await;
    mount_qbittorrent(&qbittorrent, 2).await;
    fixture
        .update_client(client_id, Default::default(), true)
        .await;
    api::rss::run(&fixture.state).await.unwrap();
    assert_eq!(
        fixture.download_count().await,
        2,
        "the next run grabs both wanted profiles from their own indexers"
    );
    for indexer in db::indexers::list(&fixture.state.db).await.unwrap() {
        assert!(
            indexer.model.rss_last_seen_guid.is_some(),
            "{}",
            indexer.model.name
        );
    }
    qbittorrent.verify().await;
}

#[tokio::test]
async fn a_disabled_client_keeps_the_marker_until_it_is_enabled() {
    let torznab = MockServer::start().await;
    mount_torznab(
        &torznab,
        feed(&[(
            "The.Matrix.1999.1080p.BluRay.x264-GROUP",
            "guid-matrix",
            "Mon, 30 Nov 2026 10:00:00 +0000",
        )]),
    )
    .await;
    let qbittorrent = MockServer::start().await;

    let fixture = Fixture::new().await;
    fixture
        .seed_movie("The Matrix", 1999, true, Some("1999-03-31"))
        .await;
    fixture.add_indexer(&torznab).await;
    let client_id = fixture
        .add_client_with(&qbittorrent, Default::default(), false)
        .await;

    api::rss::run(&fixture.state).await.unwrap();
    assert_eq!(fixture.download_count().await, 0);
    let indexer = db::indexers::list(&fixture.state.db)
        .await
        .unwrap()
        .remove(0);
    assert_eq!(indexer.model.rss_last_seen_guid, None);

    mount_qbittorrent(&qbittorrent, 1).await;
    fixture
        .update_client(client_id, Default::default(), true)
        .await;
    api::rss::run(&fixture.state).await.unwrap();
    assert_eq!(fixture.download_count().await, 1);
    let indexer = db::indexers::list(&fixture.state.db)
        .await
        .unwrap()
        .remove(0);
    assert_eq!(
        indexer.model.rss_last_seen_guid.as_deref(),
        Some("guid-matrix")
    );
    qbittorrent.verify().await;
}

#[tokio::test]
async fn a_grab_refused_for_the_release_does_not_hold_the_marker() {
    let torznab = MockServer::start().await;
    mount_torznab(
        &torznab,
        feed(&[(
            "The.Matrix.1999.1080p.BluRay.x264-GROUP",
            "guid-matrix",
            "Mon, 30 Nov 2026 10:00:00 +0000",
        )]),
    )
    .await;
    let sabnzbd = MockServer::start().await;

    let fixture = Fixture::new().await;
    let movie_id = fixture
        .seed_movie("The Matrix", 1999, true, Some("1999-03-31"))
        .await;
    let profile_id = db::movies::find(&fixture.state.db, movie_id)
        .await
        .unwrap()
        .unwrap()
        .profiles[0]
        .id;
    db::downloads::create(
        &fixture.state.db,
        db::downloads::NewDownload {
            movie_id,
            movie_profile_id: Some(profile_id),
            indexer_id: None,
            download_client_id: None,
            client_download_id: "already-active".into(),
            release_title: "Already.Active.Release".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 100,
            state: "queued".into(),
        },
    )
    .await
    .unwrap();
    fixture.add_indexer(&torznab).await;
    fixture.add_sab_client(&sabnzbd).await;

    api::rss::run(&fixture.state).await.unwrap();
    assert_eq!(
        fixture.download_count().await,
        1,
        "the active download refuses the new grab"
    );
    let indexer = db::indexers::list(&fixture.state.db)
        .await
        .unwrap()
        .remove(0);
    assert_eq!(
        indexer.model.rss_last_seen_guid.as_deref(),
        Some("guid-matrix")
    );
    assert!(sabnzbd.received_requests().await.unwrap().is_empty());
}

fn enclosure_feed(download_url: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
<channel><title>Test</title><item>
  <title>The.Matrix.1999.1080p.BluRay.x264-GROUP</title>
  <guid>guid-matrix</guid>
  <pubDate>Mon, 30 Nov 2026 10:00:00 +0000</pubDate>
  <enclosure url="{}" length="1000" type="application/x-bittorrent"/>
  <torznab:attr name="seeders" value="10"/>
  <torznab:attr name="peers" value="20"/>
  <torznab:attr name="infohash" value="{HASH}"/>
</item></channel></rss>"#,
        xml_escape(download_url)
    )
}

async fn rss_indexer_with_file_response(body: Vec<u8>, calls: u64) -> (MockServer, Fixture) {
    let torznab = MockServer::start().await;
    mount_torznab(
        &torznab,
        enclosure_feed(&format!("{}/dl/1.torrent", torznab.uri())),
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/dl/1.torrent"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(body, "application/octet-stream"))
        .expect(calls)
        .mount(&torznab)
        .await;
    let qbittorrent = MockServer::start().await;
    let fixture = Fixture::new().await;
    fixture
        .seed_movie("The Matrix", 1999, true, Some("1999-03-31"))
        .await;
    fixture.add_indexer(&torznab).await;
    fixture.add_client(&qbittorrent).await;
    (torznab, fixture)
}

async fn marker(fixture: &Fixture) -> Option<String> {
    db::indexers::list(&fixture.state.db)
        .await
        .unwrap()
        .remove(0)
        .model
        .rss_last_seen_guid
}

#[tokio::test]
async fn a_malformed_release_file_does_not_hold_the_rss_marker() {
    let (torznab, fixture) =
        rss_indexer_with_file_response(b"this is not a torrent file".to_vec(), 1).await;
    api::rss::run(&fixture.state).await.unwrap();
    assert_eq!(fixture.download_count().await, 0);
    assert_eq!(marker(&fixture).await.as_deref(), Some("guid-matrix"));
    api::rss::run(&fixture.state).await.unwrap();
    assert_eq!(fixture.download_count().await, 0);
    torznab.verify().await;
}

#[tokio::test]
async fn an_html_login_answer_keeps_the_rss_marker_and_is_retried() {
    let (torznab, fixture) = rss_indexer_with_file_response(
        b"<!DOCTYPE html><html><body><form>Sign in</form></body></html>".to_vec(),
        2,
    )
    .await;
    api::rss::run(&fixture.state).await.unwrap();
    assert_eq!(fixture.download_count().await, 0);
    assert_eq!(marker(&fixture).await, None);
    api::rss::run(&fixture.state).await.unwrap();
    assert_eq!(fixture.download_count().await, 0);
    assert_eq!(marker(&fixture).await, None);
    torznab.verify().await;
}

#[tokio::test]
async fn a_release_download_failure_keeps_the_rss_marker() {
    let torznab = MockServer::start().await;
    mount_torznab(
        &torznab,
        enclosure_feed(&format!("{}/dl/1.torrent", torznab.uri())),
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/dl/1.torrent"))
        .respond_with(ResponseTemplate::new(500).set_body_string("temporary failure"))
        .expect(2)
        .mount(&torznab)
        .await;
    let qbittorrent = MockServer::start().await;
    let fixture = Fixture::new().await;
    fixture
        .seed_movie("The Matrix", 1999, true, Some("1999-03-31"))
        .await;
    fixture.add_indexer(&torznab).await;
    fixture.add_client(&qbittorrent).await;
    api::rss::run(&fixture.state).await.unwrap();
    assert_eq!(fixture.download_count().await, 0);
    assert_eq!(marker(&fixture).await, None);
    api::rss::run(&fixture.state).await.unwrap();
    assert_eq!(fixture.download_count().await, 0);
    assert_eq!(marker(&fixture).await, None);
    torznab.verify().await;
}

#[tokio::test]
async fn a_rate_limited_client_add_stops_rss_without_trying_another_release() {
    let torznab = MockServer::start().await;
    let feed_body = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
<channel><title>Test</title>
<item>
  <title>The.Matrix.1999.1080p.BluRay.x264-BEST</title>
  <guid>guid-best</guid>
  <pubDate>Mon, 30 Nov 2026 10:00:00 +0000</pubDate>
  <torznab:attr name="seeders" value="50"/>
  <torznab:attr name="peers" value="60"/>
  <torznab:attr name="infohash" value="{HASH}"/>
  <torznab:attr name="magneturl" value="magnet:?xt=urn:btih:{HASH}"/>
</item>
<item>
  <title>The.Matrix.1999.1080p.BluRay.x264-SECOND</title>
  <guid>guid-second</guid>
  <pubDate>Mon, 30 Nov 2026 09:00:00 +0000</pubDate>
  <torznab:attr name="seeders" value="10"/>
  <torznab:attr name="peers" value="20"/>
  <torznab:attr name="infohash" value="{HASH2}"/>
  <torznab:attr name="magneturl" value="magnet:?xt=urn:btih:{HASH2}"/>
</item>
</channel></rss>"#
    );
    mount_torznab(&torznab, feed_body).await;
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
        .respond_with(ResponseTemplate::new(429).set_body_string("slow down"))
        .expect(1)
        .mount(&qbittorrent)
        .await;

    let fixture = Fixture::new().await;
    fixture
        .seed_movie("The Matrix", 1999, true, Some("1999-03-31"))
        .await;
    fixture.add_indexer(&torznab).await;
    fixture.add_client(&qbittorrent).await;

    api::rss::run(&fixture.state).await.unwrap();
    assert_eq!(fixture.download_count().await, 0);
    assert_eq!(
        marker(&fixture).await,
        None,
        "a rate-limited client add keeps the feed marker"
    );
    let indexer = db::indexers::list(&fixture.state.db)
        .await
        .unwrap()
        .remove(0);
    assert_eq!(indexer.model.rss_last_seen_guid, None);
    qbittorrent.verify().await;
}

#[tokio::test]
async fn rss_sync_falls_back_to_the_next_accepted_release_after_a_404() {
    let torznab = MockServer::start().await;
    let feed_body = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
<channel><title>Test</title>
<item>
  <title>The.Matrix.1999.1080p.BluRay.x264-BEST</title>
  <guid>guid-best</guid>
  <pubDate>Mon, 30 Nov 2026 10:00:00 +0000</pubDate>
  <enclosure url="{}/dl/best.torrent" length="8589934592" type="application/x-bittorrent"/>
  <torznab:attr name="seeders" value="50"/>
  <torznab:attr name="peers" value="60"/>
  <torznab:attr name="infohash" value="{HASH}"/>
</item>
<item>
  <title>The.Matrix.1999.1080p.BluRay.x264-SECOND</title>
  <guid>guid-second</guid>
  <pubDate>Mon, 30 Nov 2026 09:00:00 +0000</pubDate>
  <enclosure url="{}/dl/second.torrent" length="8589934592" type="application/x-bittorrent"/>
  <torznab:attr name="seeders" value="10"/>
  <torznab:attr name="peers" value="20"/>
  <torznab:attr name="infohash" value="{HASH2}"/>
</item>
</channel></rss>"#,
        torznab.uri(),
        torznab.uri()
    );
    mount_torznab(&torznab, feed_body).await;
    Mock::given(method("GET"))
        .and(path("/dl/best.torrent"))
        .respond_with(ResponseTemplate::new(404))
        .expect(1)
        .mount(&torznab)
        .await;
    Mock::given(method("GET"))
        .and(path("/dl/second.torrent"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(V1_TORRENT.to_vec(), "application/x-bittorrent"),
        )
        .expect(1)
        .mount(&torznab)
        .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 1).await;
    let fixture = Fixture::new().await;
    fixture
        .seed_movie("The Matrix", 1999, true, Some("1999-03-31"))
        .await;
    fixture.add_indexer(&torznab).await;
    fixture.add_client(&qbittorrent).await;

    api::rss::run(&fixture.state).await.unwrap();
    assert_eq!(fixture.download_count().await, 1);
    let rows = downloads::Entity::find()
        .all(&fixture.state.db)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(
        rows[0].release_title.ends_with("-SECOND"),
        "{}",
        rows[0].release_title
    );
    torznab.verify().await;
    qbittorrent.verify().await;
}

#[tokio::test]
async fn unmonitored_movies_and_movies_before_minimum_availability_are_ignored() {
    let torznab = MockServer::start().await;
    mount_torznab(
        &torznab,
        feed(&[
            (
                "Unmonitored.Movie.2020.1080p.BluRay.x264-GROUP",
                "guid-unmonitored",
                "Mon, 30 Nov 2026 10:00:00 +0000",
            ),
            (
                "Not.Yet.2020.1080p.BluRay.x264-GROUP",
                "guid-future",
                "Mon, 30 Nov 2026 09:00:00 +0000",
            ),
        ]),
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 0).await;

    let fixture = Fixture::new().await;
    fixture
        .seed_movie("Unmonitored Movie", 2020, false, Some("2020-01-01"))
        .await;
    fixture
        .seed_movie("Not Yet", 2020, true, Some("2099-01-01"))
        .await;
    fixture.add_indexer(&torznab).await;
    fixture.add_client(&qbittorrent).await;

    api::rss::run(&fixture.state).await.unwrap();
    assert_eq!(fixture.download_count().await, 0);
    qbittorrent.verify().await;
}

use chrono::{Duration, Utc};

impl Fixture {
    async fn add_newznab_indexer(&self, server: &MockServer) {
        db::indexers::create(
            &self.state.db,
            db::indexers::Values {
                tv_categories: serde_json::json!([]),
                name: "Usenet".into(),
                kind: "newznab".into(),
                url: format!("{}/api", server.uri()),
                api_key: db::secret::encrypt(&self.state.secrets, &db::secret::Secret::new("key")),
                categories: json!([]),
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

    async fn add_sab_client(&self, server: &MockServer) {
        db::download_clients::create(
            &self.state.db,
            db::download_clients::Values {
                name: "Sab".into(),
                kind: "sabnzbd".into(),
                url: server.uri(),
                username: None,
                password: None,
                api_key: Some(db::secret::encrypt(
                    &self.state.secrets,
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
}

fn newznab_caps(retention_days: u32) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<caps>
  <searching>
    <search available="yes" supportedParams="q"/>
    <movie-search available="yes" supportedParams="imdbid,title"/>
  </searching>
  <retention days="{retention_days}" />
  <categories>
    <category id="2000" name="Movies"/>
  </categories>
</caps>"#
    )
}

fn nzb_rss_feed(usenet_date: &str, nzb_url: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:newznab="http://www.newznab.com/DTD/2010/feeds/attributes/">
<channel>
<title>Test</title>
<item>
  <title>The.Matrix.1999.1080p.BluRay.x264-GROUP</title>
  <guid>guid-nzb-matrix</guid>
  <pubDate>Mon, 30 Nov 2026 10:00:00 +0000</pubDate>
  <enclosure url="{nzb_url}" length="10000000000" type="application/x-nzb" />
  <newznab:attr name="size" value="10000000000" />
  <newznab:attr name="category" value="2040" />
  <newznab:attr name="usenetdate" value="{usenet_date}" />
</item>
</channel></rss>"#
    )
}

async fn mount_newznab(server: &MockServer, retention_days: u32, feed_body: String) {
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "caps"))
        .and(query_param("apikey", "key"))
        .respond_with(ResponseTemplate::new(200).set_body_string(newznab_caps(retention_days)))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "movie"))
        .and(query_param("apikey", "key"))
        .respond_with(ResponseTemplate::new(200).set_body_string(feed_body))
        .mount(server)
        .await;
}

async fn mount_sabnzbd(server: &MockServer, adds: u64) {
    Mock::given(method("POST"))
        .and(path("/api"))
        .and(query_param("mode", "addfile"))
        .and(query_param("apikey", "sabkey"))
        .and(body_string_contains("<nzb"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": true,
            "nzo_ids": ["SABnzbd_nzo_rss1"],
        })))
        .expect(adds)
        .mount(server)
        .await;
}

#[tokio::test]
async fn rss_does_not_grab_usenet_when_the_global_preference_is_only_torrent() {
    let usenet = MockServer::start().await;
    mount_newznab(
        &usenet,
        3500,
        nzb_rss_feed(
            "Sat, 21 Nov 2026 12:30:00 +0000",
            "https://nzb.test/getnzb/matrix.nzb",
        ),
    )
    .await;
    let sabnzbd = MockServer::start().await;
    mount_sabnzbd(&sabnzbd, 0).await;

    let fixture = Fixture::new().await;
    fixture
        .seed_movie("The Matrix", 1999, true, Some("1999-03-31"))
        .await;
    db::settings::set_string(
        &fixture.state.db,
        "scoring.protocol_preference",
        "only_torrent",
    )
    .await
    .unwrap();
    fixture.add_newznab_indexer(&usenet).await;
    fixture.add_sab_client(&sabnzbd).await;

    api::rss::run(&fixture.state).await.unwrap();
    assert_eq!(
        fixture.download_count().await,
        0,
        "only_torrent rejects the NZB in RSS sync"
    );
    sabnzbd.verify().await;
}

#[tokio::test]
async fn rss_does_not_grab_usenet_past_the_indexer_retention() {
    let usenet = MockServer::start().await;
    mount_newznab(
        &usenet,
        10,
        nzb_rss_feed(
            "Wed, 01 Jan 2020 12:30:00 +0000",
            "https://nzb.test/getnzb/matrix.nzb",
        ),
    )
    .await;
    let sabnzbd = MockServer::start().await;
    mount_sabnzbd(&sabnzbd, 0).await;

    let fixture = Fixture::new().await;
    fixture
        .seed_movie("The Matrix", 1999, true, Some("1999-03-31"))
        .await;
    fixture.add_newznab_indexer(&usenet).await;
    fixture.add_sab_client(&sabnzbd).await;

    api::rss::run(&fixture.state).await.unwrap();
    assert_eq!(
        fixture.download_count().await,
        0,
        "an NZB older than the caps retention is not grabbed"
    );
    sabnzbd.verify().await;
}

#[tokio::test]
async fn rss_grabs_usenet_within_the_indexer_retention() {
    let recent = (Utc::now() - Duration::days(1))
        .format("%a, %d %b %Y %H:%M:%S +0000")
        .to_string();
    let usenet = MockServer::start().await;
    let nzb_url = format!("{}/getnzb/matrix.nzb", usenet.uri());
    mount_newznab(&usenet, 10, nzb_rss_feed(&recent, &nzb_url)).await;
    Mock::given(method("GET"))
        .and(path("/getnzb/matrix.nzb"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(
                b"<?xml version=\"1.0\"?><nzb><file><segments><segment>abc</segment></segments></file></nzb>".to_vec(),
                "application/x-nzb",
            ),
        )
        .expect(1)
        .mount(&usenet)
        .await;
    let sabnzbd = MockServer::start().await;
    mount_sabnzbd(&sabnzbd, 1).await;

    let fixture = Fixture::new().await;
    fixture
        .seed_movie("The Matrix", 1999, true, Some("1999-03-31"))
        .await;
    fixture.add_newznab_indexer(&usenet).await;
    fixture.add_sab_client(&sabnzbd).await;

    api::rss::run(&fixture.state).await.unwrap();
    assert_eq!(
        fixture.download_count().await,
        1,
        "a fresh NZB within the caps retention is grabbed"
    );
    sabnzbd.verify().await;
}

#[tokio::test]
async fn a_rate_limited_rss_indexer_is_skipped_until_the_backoff_passes() {
    let torznab = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "120"))
        .expect(1)
        .mount(&torznab)
        .await;

    let fixture = Fixture::new().await;
    fixture
        .seed_movie("The Matrix", 1999, true, Some("1999-03-31"))
        .await;
    fixture.add_indexer(&torznab).await;

    // The first run hits the indexer once and backs it off; with no other
    // indexer every run fails, and the error names the rate limit.
    let first = api::rss::run(&fixture.state).await.unwrap_err();
    assert!(first.contains("rate limiting"), "{first}");
    let indexed = db::indexers::list(&fixture.state.db).await.unwrap();
    assert_eq!(indexed[0].model.consecutive_failures, 1);
    assert!(indexed[0].model.backoff_until.is_some());

    // The next run does not hit it at all and does not extend the back-off.
    let until = indexed[0].model.backoff_until.clone();
    let second = api::rss::run(&fixture.state).await.unwrap_err();
    assert!(second.contains("backed off"), "{second}");
    torznab.verify().await;
    let indexed = db::indexers::list(&fixture.state.db).await.unwrap();
    assert_eq!(indexed[0].model.consecutive_failures, 1);
    assert_eq!(indexed[0].model.backoff_until, until);
}

#[tokio::test]
async fn an_indexer_with_rss_off_gets_no_rss_request() {
    let torznab = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&torznab)
        .await;
    let fixture = Fixture::new().await;
    fixture
        .seed_movie("The Matrix", 1999, true, Some("1999-03-31"))
        .await;
    fixture
        .add_named_indexer_with_rss("RSS off", &torznab, false)
        .await;

    api::rss::run(&fixture.state).await.unwrap();

    assert!(
        torznab
            .received_requests()
            .await
            .unwrap_or_default()
            .is_empty(),
        "an indexer with RSS off must receive no request"
    );
    assert_eq!(fixture.download_count().await, 0);
    torznab.verify().await;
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
async fn rss_uses_each_profiles_own_sizes() {
    let torznab = MockServer::start().await;
    let feed_body = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
<channel>
<title>Test</title>
<item>
  <title>The.Matrix.1999.1080p.BluRay.x264-GROUP</title>
  <guid>guid-bluray</guid>
  <size>4000000000</size>
  <pubDate>Mon, 30 Nov 2026 10:00:00 +0000</pubDate>
  <torznab:attr name="seeders" value="10"/>
  <torznab:attr name="peers" value="20"/>
  <torznab:attr name="infohash" value="{HASH}"/>
  <torznab:attr name="magneturl" value="magnet:?xt=urn:btih:{HASH}"/>
</item>
<item>
  <title>The.Matrix.1999.1080p.WEB-DL.x264-GROUP</title>
  <guid>guid-webdl</guid>
  <size>4000000000</size>
  <pubDate>Mon, 30 Nov 2026 09:00:00 +0000</pubDate>
  <torznab:attr name="seeders" value="10"/>
  <torznab:attr name="peers" value="20"/>
  <torznab:attr name="infohash" value="{HASH2}"/>
  <torznab:attr name="magneturl" value="magnet:?xt=urn:btih:{HASH2}"/>
</item>
</channel></rss>"#
    );
    mount_torznab(&torznab, feed_body).await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 1).await;

    let fixture = Fixture::new().await;
    let movie_id = fixture.seed_movie_two_profiles("The Matrix", 1999).await;
    let movie = db::movies::find(&fixture.state.db, movie_id)
        .await
        .unwrap()
        .unwrap();
    let primary_quality_profile_id = movie
        .profiles
        .iter()
        .find(|profile| profile.is_primary)
        .expect("the primary movie profile")
        .quality_profile_id;
    let primary = db::profiles::find(&fixture.state.db, primary_quality_profile_id)
        .await
        .unwrap()
        .expect("the primary quality profile");
    let mut active: quality_profiles::ActiveModel = primary.into();
    active.quality_sizes = Set(Some(json!([{
        "qualityId": 7,
        "minSize": 50.0,
        "preferredSize": null,
        "maxSize": null
    }])));
    active.update(&fixture.state.db).await.unwrap();
    fixture.add_indexer(&torznab).await;
    fixture.add_client(&qbittorrent).await;

    // 4 GB over 120 minutes is 31.7 MiB/min. The primary profile's own 50
    // minimum rejects Bluray-1080p, while the second profile, which keeps the
    // shared sizes, accepts WEBDL-1080p.
    api::rss::run(&fixture.state).await.unwrap();
    let rows = downloads::Entity::find()
        .all(&fixture.state.db)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].release_title,
        "The.Matrix.1999.1080p.WEB-DL.x264-GROUP"
    );
    qbittorrent.verify().await;
}

#[tokio::test]
async fn two_rss_runs_share_one_caps_request() {
    let torznab = MockServer::start().await;
    mount_torznab(&torznab, feed(&[])).await;

    let fixture = Fixture::new().await;
    fixture
        .seed_movie("The Matrix", 1999, true, Some("1999-03-31"))
        .await;
    fixture.add_indexer(&torznab).await;

    api::rss::run(&fixture.state).await.unwrap();
    api::rss::run(&fixture.state).await.unwrap();
    assert_eq!(caps_requests(&torznab).await, 1);
}

async fn movie_requests(server: &MockServer) -> usize {
    server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .filter(|request| {
            request
                .url
                .query_pairs()
                .any(|(key, value)| key == "t" && value == "movie")
        })
        .count()
}

async fn mount_paged_caps(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "caps"))
        .respond_with(ResponseTemplate::new(200).set_body_string(PAGED_CAPS))
        .mount(server)
        .await;
}

#[tokio::test]
async fn rss_sync_finds_a_new_release_on_page_two() {
    let torznab = MockServer::start().await;
    mount_paged_caps(&torznab).await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "movie"))
        .and(query_param("limit", "2"))
        .and(query_param_is_missing("offset"))
        .respond_with(ResponseTemplate::new(200).set_body_string(feed(&[
            (
                "Other.Movie.2020.1080p.BluRay.x264-GROUP",
                "guid-page1-a",
                "Mon, 30 Nov 2026 12:00:00 +0000",
            ),
            (
                "Another.Movie.2020.1080p.BluRay.x264-GROUP",
                "guid-page1-b",
                "Mon, 30 Nov 2026 11:00:00 +0000",
            ),
        ])))
        .expect(1)
        .mount(&torznab)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "movie"))
        .and(query_param("limit", "2"))
        .and(query_param("offset", "2"))
        .respond_with(ResponseTemplate::new(200).set_body_string(feed(&[
            (
                "The.Matrix.1999.1080p.BluRay.x264-GROUP",
                "guid-matrix",
                "Mon, 30 Nov 2026 10:00:00 +0000",
            ),
            (
                "Old.Movie.2020.1080p.BluRay.x264-GROUP",
                "guid-old",
                "Mon, 30 Nov 2026 09:00:00 +0000",
            ),
        ])))
        .expect(1)
        .mount(&torznab)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "movie"))
        .and(query_param("offset", "4"))
        .respond_with(ResponseTemplate::new(200).set_body_string(feed(&[])))
        .expect(0)
        .mount(&torznab)
        .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 1).await;

    let fixture = Fixture::new().await;
    fixture
        .seed_movie("The Matrix", 1999, true, Some("1999-03-31"))
        .await;
    fixture.add_indexer(&torznab).await;
    fixture.add_client(&qbittorrent).await;
    fixture
        .set_rss_last_seen("guid-old", Some("2026-11-30T09:00:00.000Z"))
        .await;

    api::rss::run(&fixture.state).await.unwrap();
    assert_eq!(
        fixture.download_count().await,
        1,
        "the release on page two was grabbed"
    );
    qbittorrent.verify().await;
    torznab.verify().await;
}

#[tokio::test]
async fn rss_sync_stops_paging_when_a_page_repeats() {
    let torznab = MockServer::start().await;
    mount_paged_caps(&torznab).await;
    let page = feed(&[
        (
            "Other.Movie.2020.1080p.BluRay.x264-GROUP",
            "guid-a",
            "Mon, 30 Nov 2026 12:00:00 +0000",
        ),
        (
            "Another.Movie.2020.1080p.BluRay.x264-GROUP",
            "guid-b",
            "Mon, 30 Nov 2026 11:00:00 +0000",
        ),
    ]);
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "movie"))
        .and(query_param("limit", "2"))
        .and(query_param_is_missing("offset"))
        .respond_with(ResponseTemplate::new(200).set_body_string(page.clone()))
        .expect(1)
        .mount(&torznab)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "movie"))
        .and(query_param("limit", "2"))
        .and(query_param("offset", "2"))
        .respond_with(ResponseTemplate::new(200).set_body_string(page))
        .expect(1)
        .mount(&torznab)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "movie"))
        .and(query_param("offset", "4"))
        .respond_with(ResponseTemplate::new(200).set_body_string(feed(&[])))
        .expect(0)
        .mount(&torznab)
        .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 0).await;

    let fixture = Fixture::new().await;
    fixture
        .seed_movie("The Matrix", 1999, true, Some("1999-03-31"))
        .await;
    fixture.add_indexer(&torznab).await;
    fixture.add_client(&qbittorrent).await;
    fixture.set_rss_last_seen("guid-missing", None).await;

    api::rss::run(&fixture.state).await.unwrap();
    assert_eq!(movie_requests(&torznab).await, 2);
    qbittorrent.verify().await;
    torznab.verify().await;
}

#[tokio::test]
async fn rss_sync_stops_paging_at_an_empty_page() {
    let torznab = MockServer::start().await;
    mount_paged_caps(&torznab).await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "movie"))
        .and(query_param("limit", "2"))
        .and(query_param_is_missing("offset"))
        .respond_with(ResponseTemplate::new(200).set_body_string(feed(&[
            (
                "Other.Movie.2020.1080p.BluRay.x264-GROUP",
                "guid-a",
                "Mon, 30 Nov 2026 12:00:00 +0000",
            ),
            (
                "Another.Movie.2020.1080p.BluRay.x264-GROUP",
                "guid-b",
                "Mon, 30 Nov 2026 11:00:00 +0000",
            ),
        ])))
        .expect(1)
        .mount(&torznab)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "movie"))
        .and(query_param("limit", "2"))
        .and(query_param("offset", "2"))
        .respond_with(ResponseTemplate::new(200).set_body_string(feed(&[])))
        .expect(1)
        .mount(&torznab)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "movie"))
        .and(query_param("offset", "4"))
        .respond_with(ResponseTemplate::new(200).set_body_string(feed(&[])))
        .expect(0)
        .mount(&torznab)
        .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 0).await;

    let fixture = Fixture::new().await;
    fixture
        .seed_movie("The Matrix", 1999, true, Some("1999-03-31"))
        .await;
    fixture.add_indexer(&torznab).await;
    fixture.add_client(&qbittorrent).await;
    fixture.set_rss_last_seen("guid-missing", None).await;

    api::rss::run(&fixture.state).await.unwrap();
    assert_eq!(movie_requests(&torznab).await, 2);
    qbittorrent.verify().await;
    torznab.verify().await;
}

#[tokio::test]
async fn rss_sync_page_two_failure_keeps_the_last_seen_marker_and_grabs_nothing() {
    let torznab = MockServer::start().await;
    mount_paged_caps(&torznab).await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "movie"))
        .and(query_param("limit", "2"))
        .and(query_param_is_missing("offset"))
        .respond_with(ResponseTemplate::new(200).set_body_string(feed(&[
            (
                "The.Matrix.1999.1080p.BluRay.x264-GROUP",
                "guid-matrix",
                "Mon, 30 Nov 2026 10:00:00 +0000",
            ),
            (
                "Other.Movie.2020.1080p.BluRay.x264-GROUP",
                "guid-other",
                "Mon, 30 Nov 2026 09:00:00 +0000",
            ),
        ])))
        .expect(1)
        .mount(&torznab)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "movie"))
        .and(query_param("limit", "2"))
        .and(query_param("offset", "2"))
        .respond_with(ResponseTemplate::new(500).set_body_string("page two failed"))
        .expect(1)
        .mount(&torznab)
        .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 0).await;

    let fixture = Fixture::new().await;
    fixture
        .seed_movie("The Matrix", 1999, true, Some("1999-03-31"))
        .await;
    fixture.add_indexer(&torznab).await;
    fixture.add_client(&qbittorrent).await;
    fixture
        .set_rss_last_seen("guid-old", Some("2026-11-30T09:00:00.000Z"))
        .await;

    let error = api::rss::run(&fixture.state).await.unwrap_err();
    assert!(error.contains("page two failed"), "{error}");
    assert_eq!(
        fixture.download_count().await,
        0,
        "no release from the partial feed is grabbed"
    );
    let indexer = db::indexers::list(&fixture.state.db)
        .await
        .unwrap()
        .remove(0);
    assert_eq!(
        indexer.model.rss_last_seen_guid.as_deref(),
        Some("guid-old")
    );
    assert_eq!(
        indexer.model.rss_last_seen_at.as_deref(),
        Some("2026-11-30T09:00:00.000Z")
    );
    qbittorrent.verify().await;
    torznab.verify().await;
}

#[tokio::test]
async fn rss_sync_respects_the_page_limit() {
    let torznab = MockServer::start().await;
    mount_paged_caps(&torznab).await;
    for page in 0..api::rss::RSS_MAX_PAGES {
        let first_title = format!("Other.Page{page}A.2020.1080p.BluRay.x264-GROUP");
        let first_guid = format!("guid-{page}-a");
        let second_title = format!("Other.Page{page}B.2020.1080p.BluRay.x264-GROUP");
        let second_guid = format!("guid-{page}-b");
        let body = feed(&[
            (&first_title, &first_guid, "Mon, 30 Nov 2026 12:00:00 +0000"),
            (
                &second_title,
                &second_guid,
                "Mon, 30 Nov 2026 11:00:00 +0000",
            ),
        ]);
        let mock = Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("t", "movie"))
            .and(query_param("limit", "2"));
        let mock = if page == 0 {
            mock.and(query_param_is_missing("offset"))
        } else {
            mock.and(query_param("offset", (page * 2).to_string()))
        };
        mock.respond_with(ResponseTemplate::new(200).set_body_string(body))
            .expect(1)
            .mount(&torznab)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "movie"))
        .and(query_param(
            "offset",
            (api::rss::RSS_MAX_PAGES * 2).to_string(),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_string(feed(&[])))
        .expect(0)
        .mount(&torznab)
        .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 0).await;

    let fixture = Fixture::new().await;
    fixture
        .seed_movie("The Matrix", 1999, true, Some("1999-03-31"))
        .await;
    fixture.add_indexer(&torznab).await;
    fixture.add_client(&qbittorrent).await;
    fixture.set_rss_last_seen("guid-missing", None).await;

    api::rss::run(&fixture.state).await.unwrap();
    assert_eq!(
        movie_requests(&torznab).await,
        api::rss::RSS_MAX_PAGES,
        "paging stops after the page limit"
    );
    qbittorrent.verify().await;
    torznab.verify().await;
}

#[tokio::test]
async fn a_query_limit_skips_rss_without_backing_the_indexer_off() {
    let torznab = MockServer::start().await;
    mount_torznab(&torznab, feed(&[])).await;
    let fixture = Fixture::new().await;
    fixture
        .seed_movie("The Matrix", 1999, true, Some("1999-03-31"))
        .await;
    fixture.add_indexer(&torznab).await;
    let indexer = db::indexers::list(&fixture.state.db)
        .await
        .unwrap()
        .remove(0);
    let indexer_id = indexer.model.id;
    let mut active: db::entities::indexers::ActiveModel = indexer.model.into();
    active.query_limit = Set(1);
    active.query_limit_period = Set("hour".into());
    active.update(&fixture.state.db).await.unwrap();

    api::rss::run(&fixture.state).await.unwrap();
    let requests = torznab.received_requests().await.unwrap().len();
    let failure = api::rss::run(&fixture.state).await.unwrap_err();
    assert!(
        failure.contains("Query limit reached (1 per hour)"),
        "{failure}"
    );
    assert_eq!(torznab.received_requests().await.unwrap().len(), requests);
    let indexer = db::indexers::list(&fixture.state.db)
        .await
        .unwrap()
        .remove(0);
    assert_eq!(indexer.model.id, indexer_id);
    assert_eq!(indexer.model.consecutive_failures, 0);
    assert!(indexer.model.backoff_until.is_none());
}

#[tokio::test]
async fn an_rss_query_limit_keeps_part_free_for_manual_use() {
    let torznab = MockServer::start().await;
    mount_torznab(&torznab, feed(&[])).await;
    let fixture = Fixture::new().await;
    fixture
        .seed_movie("The Matrix", 1999, true, Some("1999-03-31"))
        .await;
    fixture.add_indexer(&torznab).await;
    let indexer = db::indexers::list(&fixture.state.db)
        .await
        .unwrap()
        .remove(0);
    let mut active: db::entities::indexers::ActiveModel = indexer.model.into();
    active.query_limit = Set(2);
    active.query_limit_period = Set("hour".into());
    active.update(&fixture.state.db).await.unwrap();

    api::rss::run(&fixture.state).await.unwrap();
    let requests = torznab.received_requests().await.unwrap().len();
    let failure = api::rss::run(&fixture.state).await.unwrap_err();
    assert!(
        failure.contains(
            "Query limit for automatic searches reached (1 of 2 per hour usable; 1 kept for manual searches and grabs)"
        ),
        "{failure}"
    );
    assert_eq!(torznab.received_requests().await.unwrap().len(), requests);
}

#[tokio::test]
async fn rss_sync_grabs_a_release_from_a_saved_definition() {
    let tracker = MockServer::start().await;
    crate::definition_support::mount_tracker(
        &tracker,
        crate::definition_support::html_feed(
            "The.Matrix.1999.1080p.BluRay.x264-GROUP",
            "1",
            "10 GB",
            "50",
            "2026-11-22T18:30:00Z",
        ),
    )
    .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 1).await;
    let fixture = Fixture::new().await;
    fixture
        .seed_movie("The Matrix", 1999, true, Some("1999-03-31"))
        .await;
    crate::definition_support::store_definition(
        &fixture.state,
        "tracker",
        crate::definition_support::DEFINITION,
    )
    .await;
    crate::definition_support::add_indexer(
        &fixture.state,
        "Public Tracker",
        "tracker",
        &tracker,
        json!([2000]),
        json!([]),
    )
    .await;
    fixture.add_client(&qbittorrent).await;

    api::rss::run(&fixture.state).await.unwrap();
    assert_eq!(fixture.download_count().await, 1);
    let rows = downloads::Entity::find()
        .all(&fixture.state.db)
        .await
        .unwrap();
    assert_eq!(
        rows[0].release_title,
        "The.Matrix.1999.1080p.BluRay.x264-GROUP"
    );
}

#[tokio::test]
async fn rss_sync_resolves_a_definition_download_page_when_it_grabs() {
    let tracker = MockServer::start().await;
    let feed = crate::definition_support::html_feed(
        "The.Matrix.1999.1080p.BluRay.x264-GROUP",
        "1",
        "10 GB",
        "50",
        "2026-11-22T18:30:00Z",
    )
    .replace("/torrent/1.torrent", "/details/1");
    crate::definition_support::mount_tracker(&tracker, feed).await;
    Mock::given(method("GET"))
        .and(path("/details/1"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"<a class="download" href="/torrent/1.torrent">Download</a>"#),
        )
        .expect(1)
        .mount(&tracker)
        .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 1).await;
    let fixture = Fixture::new().await;
    fixture
        .seed_movie("The Matrix", 1999, true, Some("1999-03-31"))
        .await;
    let definition = format!(
        "{}download:\n  selectors:\n    - selector: a.download\n      attribute: href\n",
        crate::definition_support::DEFINITION
    );
    crate::definition_support::store_definition(&fixture.state, "tracker", &definition).await;
    crate::definition_support::add_indexer(
        &fixture.state,
        "Public Tracker",
        "tracker",
        &tracker,
        json!([2000]),
        json!([]),
    )
    .await;
    fixture.add_client(&qbittorrent).await;

    api::rss::run(&fixture.state).await.unwrap();
    assert_eq!(fixture.download_count().await, 1);
    let paths: Vec<String> = tracker
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .map(|request| request.url.path().to_owned())
        .collect();
    assert_eq!(paths, ["/search", "/details/1", "/torrent/1.torrent"]);
}

#[tokio::test]
async fn rss_sync_sends_stored_definition_settings_to_download_requests() {
    let tracker = MockServer::start().await;
    let feed = crate::definition_support::html_feed(
        "The.Matrix.1999.1080p.BluRay.x264-GROUP",
        "1",
        "10 GB",
        "50",
        "2026-11-22T18:30:00Z",
    )
    .replace("/torrent/1.torrent", "/details/1");
    crate::definition_support::mount_tracker(&tracker, feed).await;
    Mock::given(method("GET"))
        .and(path("/details/1"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"<a class="download" href="/torrent/1.torrent">Download</a>"#),
        )
        .expect(1)
        .mount(&tracker)
        .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 1).await;
    let fixture = Fixture::new().await;
    fixture
        .seed_movie("The Matrix", 1999, true, Some("1999-03-31"))
        .await;
    let definition = crate::definition_support::DEFINITION.replace(
        "settings: []",
        "settings:\n  - name: password\n    type: password\n    label: Password",
    ) + "download:\n  headers:\n    X-Token:\n      - \"{{ .Config.password }}\"\n  selectors:\n    - selector: a.download\n      attribute: href\n";
    crate::definition_support::store_definition(&fixture.state, "tracker", &definition).await;
    let id = crate::definition_support::add_indexer(
        &fixture.state,
        "Private Tracker",
        "tracker",
        &tracker,
        json!([2000]),
        json!([]),
    )
    .await;
    let stored = db::indexers::find(&fixture.state.db, id)
        .await
        .unwrap()
        .unwrap()
        .model;
    let mut active: db::entities::indexers::ActiveModel = stored.into();
    active.settings = Set(json!({
        "password": db::secret::encrypt(
            &fixture.state.secrets,
            &db::secret::Secret::new("s3cr3t-download"),
        ),
    }));
    active.update(&fixture.state.db).await.unwrap();
    fixture.add_client(&qbittorrent).await;

    api::rss::run(&fixture.state).await.unwrap();
    assert_eq!(fixture.download_count().await, 1);
    let requests = tracker.received_requests().await.unwrap();
    for path in ["/details/1", "/torrent/1.torrent"] {
        let request = requests
            .iter()
            .find(|request| request.url.path() == path)
            .unwrap_or_else(|| panic!("the {path} request ran"));
        assert_eq!(
            request
                .headers
                .get("x-token")
                .and_then(|value| value.to_str().ok()),
            Some("s3cr3t-download")
        );
    }
}
