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
                    sort_title: title.to_ascii_lowercase(),
                    year,
                    overview: None,
                    runtime: Some(120),
                    status: "released".into(),
                    in_cinemas: None,
                    digital_release: digital_release.map(str::to_owned),
                    physical_release: None,
                    poster_path: None,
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

    async fn add_indexer(&self, server: &MockServer) {
        db::indexers::create(
            &self.state.db,
            db::indexers::Values {
                name: "Alpha".into(),
                kind: "torznab".into(),
                url: format!("{}/api", server.uri()),
                api_key: db::secret::encrypt(&self.state.secrets, &db::secret::Secret::new("key")),
                categories: json!([]),
                priority: 25,
                use_proxy: false,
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
