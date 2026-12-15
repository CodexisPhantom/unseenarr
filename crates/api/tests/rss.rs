//! RSS sync (issue #68, docs/08-integrations.md).

use better_auth::seaorm::sea_orm::{ActiveModelTrait, EntityTrait, Set};
use db::entities::{downloads, quality_profiles, root_folders};
use serde_json::json;
use tempfile::TempDir;
use wiremock::matchers::{body_string_contains, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use api::AppState;

const CATEGORY: &str = "unseenarr";
const HASH: &str = "aaaabbbbccccddddeeeeffff0000111122223333";
const HASH2: &str = "1111222233334444555566667777888899990000";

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
        db::indexers::create(
            &self.state.db,
            db::indexers::Values {
                tv_categories: serde_json::json!([]),
                name: "Alpha".into(),
                kind: "torznab".into(),
                url: format!("{}/api", server.uri()),
                api_key: db::secret::encrypt(&self.state.secrets, &db::secret::Secret::new("key")),
                categories: json!([]),
                priority: 25,
                use_proxy: false,
                minimum_delay_seconds: 0,
                enabled: true,
                tags: Vec::new(),
            },
        )
        .await
        .unwrap();
    }

    async fn add_client(&self, server: &MockServer) {
        db::download_clients::create(
            &self.state.db,
            db::download_clients::Values {
                name: "Local".into(),
                kind: "qbittorrent".into(),
                url: server.uri(),
                username: Some("admin".into()),
                password: Some(db::secret::encrypt(
                    &self.state.secrets,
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
    }

    async fn download_count(&self) -> usize {
        downloads::Entity::find()
            .all(&self.state.db)
            .await
            .unwrap()
            .len()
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
                use_proxy: false,
                minimum_delay_seconds: 0,
                enabled: true,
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

fn nzb_rss_feed(usenet_date: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:newznab="http://www.newznab.com/DTD/2010/feeds/attributes/">
<channel>
<title>Test</title>
<item>
  <title>The.Matrix.1999.1080p.BluRay.x264-GROUP</title>
  <guid>guid-nzb-matrix</guid>
  <pubDate>Mon, 30 Nov 2026 10:00:00 +0000</pubDate>
  <enclosure url="https://nzb.test/getnzb/matrix.nzb" length="10000000000" type="application/x-nzb" />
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
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("mode", "addurl"))
        .and(query_param("apikey", "sabkey"))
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
        nzb_rss_feed("Sat, 21 Nov 2026 12:30:00 +0000"),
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
    mount_newznab(&usenet, 10, nzb_rss_feed("Wed, 01 Jan 2020 12:30:00 +0000")).await;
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
    mount_newznab(&usenet, 10, nzb_rss_feed(&recent)).await;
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
