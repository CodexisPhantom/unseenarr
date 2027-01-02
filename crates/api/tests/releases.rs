use std::time::{Duration, Instant};

use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, EntityTrait, Set};
use db::entities::{custom_formats, indexers, movie_files, role_permissions, roles, user_roles};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;
use unseenarr_core::search::SearchCache;
use wiremock::matchers::{body_string_contains, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const HOST: &str = "unseenarr.test";
const ORIGIN: &str = "http://unseenarr.test";
const PASSWORD: &str = "correct horse";
const TMDB_KEY: &str = "fixture-tmdb-key-0123456789";

const MOVIE_603: &str = include_str!("../../../fixtures/tmdb/movie_603.json");
const JACKETT_CAPS: &str = include_str!("../../../fixtures/torznab/jackett_caps.xml");
const ERROR_CREDENTIALS: &str = include_str!("../../../fixtures/torznab/error_credentials.xml");
const V1_TORRENT: &[u8] = include_bytes!("../../../fixtures/torrent/v1.torrent");

struct App {
    router: Router,
    state: AppState,
    owner: String,
    _dir: TempDir,
}

impl App {
    async fn with_cache(tmdb: &MockServer, cache: SearchCache) -> Self {
        let (db, dir) = db::testing::temp_db().await;
        let mut state = AppState::new(db, "test secret", None).await.unwrap();
        state.tmdb_base_url = tmdb.uri();
        state.search_cache = cache;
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

struct Fixture {
    app: App,
    root_id: i64,
    hd_profile_id: i64,
    uhd_profile_id: i64,
    _root_dir: TempDir,
}

impl Fixture {
    async fn new(tmdb: &MockServer) -> Self {
        Self::with_cache(tmdb, SearchCache::new()).await
    }

    async fn with_cache(tmdb: &MockServer, cache: SearchCache) -> Self {
        Mock::given(method("GET"))
            .and(path("/3/movie/603"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_raw(MOVIE_603.as_bytes().to_vec(), "application/json"),
            )
            .mount(tmdb)
            .await;

        let app = App::with_cache(tmdb, cache).await;
        db::settings::set_secret(
            &app.state.db,
            &app.state.secrets,
            "tmdb.api_key",
            &db::secret::Secret::new(TMDB_KEY),
        )
        .await
        .unwrap();
        let root_dir = tempfile::tempdir().unwrap();
        let (status, root) = app
            .owner(
                Method::POST,
                "/api/v1/root-folders",
                Some(json!({ "path": root_dir.path().to_str().unwrap() })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{root}");

        let (_, profiles) = app
            .owner(Method::GET, "/api/v1/quality-profiles", None)
            .await;
        let find_profile = |name: &str| {
            profiles
                .as_array()
                .unwrap()
                .iter()
                .find(|p| p["name"] == name)
                .unwrap()["id"]
                .as_i64()
                .unwrap()
        };

        Self {
            root_id: root["id"].as_i64().unwrap(),
            hd_profile_id: find_profile("HD-1080p"),
            uhd_profile_id: find_profile("Ultra-HD"),
            app,
            _root_dir: root_dir,
        }
    }

    async fn add_matrix(&self, profile_ids: &[i64]) -> Value {
        let (status, movie) = self
            .app
            .owner(
                Method::POST,
                "/api/v1/movies",
                Some(json!({
                    "tmdbId": 603,
                    "rootFolderId": self.root_id,
                    "qualityProfileIds": profile_ids,
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{movie}");
        movie
    }

    async fn add_indexer(&self, payload: Value) -> i64 {
        let (status, reply) = self
            .app
            .owner(Method::POST, "/api/v1/indexers", Some(payload))
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
        reply["id"].as_i64().unwrap()
    }
}

fn xml(body: &str) -> ResponseTemplate {
    ResponseTemplate::new(200)
        .insert_header("content-type", "application/xml")
        .set_body_string(body)
}

struct MockItem<'a> {
    title: &'a str,
    guid: &'a str,
    size: u64,
    seeders: u32,
    peers: u32,
    download_url: Option<&'a str>,
    magnet_url: Option<&'a str>,
    info_hash: Option<&'a str>,
    pub_date: Option<&'a str>,
}

fn torznab_feed(items: &[MockItem<'_>]) -> String {
    let mut xml = String::from(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
  <channel>
"#,
    );
    for item in items {
        xml.push_str("    <item>\n");
        xml.push_str(&format!("      <title>{}</title>\n", item.title));
        xml.push_str(&format!("      <guid>{}</guid>\n", item.guid));
        xml.push_str(&format!("      <size>{}</size>\n", item.size));
        if let Some(pub_date) = item.pub_date {
            xml.push_str(&format!("      <pubDate>{pub_date}</pubDate>\n"));
        }
        if let Some(url) = item.download_url {
            xml.push_str(&format!(
                "      <enclosure url=\"{url}\" length=\"{}\" type=\"application/x-bittorrent\" />\n",
                item.size
            ));
        }
        if let Some(magnet) = item.magnet_url {
            xml.push_str(&format!(
                "      <torznab:attr name=\"magneturl\" value=\"{magnet}\" />\n"
            ));
        }
        if let Some(hash) = item.info_hash {
            xml.push_str(&format!(
                "      <torznab:attr name=\"infohash\" value=\"{hash}\" />\n"
            ));
        }
        xml.push_str(&format!(
            "      <torznab:attr name=\"seeders\" value=\"{}\" />\n",
            item.seeders
        ));
        xml.push_str(&format!(
            "      <torznab:attr name=\"peers\" value=\"{}\" />\n",
            item.peers
        ));
        xml.push_str("      <torznab:attr name=\"category\" value=\"2000\" />\n");
        xml.push_str("    </item>\n");
    }
    xml.push_str("  </channel>\n</rss>\n");
    xml
}

async fn mount_torznab(server: &MockServer, api_key: &str, feed: String) {
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .and(query_param("apikey", api_key))
        .respond_with(xml(JACKETT_CAPS))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("t", "movie"))
        .and(query_param("imdbid", "0133093"))
        .and(query_param("apikey", api_key))
        .respond_with(xml(&feed))
        .mount(server)
        .await;
}

async fn mount_qbittorrent(server: &MockServer, adds: u64) {
    const CATEGORY: &str = "unseenarr";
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

const MIB: u64 = 1024 * 1024;

#[tokio::test]
async fn merges_and_ranks_results_from_two_indexers_and_skips_disabled() {
    let tmdb = MockServer::start().await;
    let fx = Fixture::new(&tmdb).await;
    let movie = fx.add_matrix(&[fx.hd_profile_id]).await;
    let movie_id = movie["id"].as_i64().unwrap();
    let movie_profile_id = movie["profiles"][0]["id"].as_i64().unwrap();

    let alpha_server = MockServer::start().await;
    let beta_server = MockServer::start().await;
    let disabled_server = MockServer::start().await;

    Mock::given(method("GET"))
        .respond_with(xml(JACKETT_CAPS))
        .expect(0)
        .mount(&disabled_server)
        .await;

    let alpha_feed = torznab_feed(&[
        MockItem {
            title: "The.Matrix.1999.1080p.WEB-DL.x264-ALPHA",
            guid: "alpha-webdl",
            size: 6000 * MIB,
            seeders: 100,
            peers: 120,
            download_url: Some("http://alpha.test/dl/webdl?apikey=secret-alpha-key"),
            magnet_url: None,
            info_hash: Some("1111111111111111111111111111111111111111"),
            pub_date: None,
        },
        MockItem {
            title: "The.Matrix.1999.1080p.BluRay.x264-ALPHA",
            guid: "alpha-bluray",
            size: 10_000 * MIB,
            seeders: 50,
            peers: 60,
            download_url: Some("http://alpha.test/dl/bluray?apikey=secret-alpha-key"),
            magnet_url: Some("magnet:?xt=urn:btih:2222222222222222222222222222222222222222"),
            info_hash: Some("2222222222222222222222222222222222222222"),
            pub_date: Some("Sun, 22 Nov 2026 18:30:00 +0000"),
        },
        MockItem {
            title: "The.Matrix.1999.2160p.UHD.BluRay.x265-REJECT",
            guid: "alpha-uhd",
            size: 25_000 * MIB,
            seeders: 80,
            peers: 90,
            download_url: Some("http://alpha.test/dl/uhd"),
            magnet_url: None,
            info_hash: None,
            pub_date: None,
        },
    ]);
    let beta_feed = torznab_feed(&[
        MockItem {
            title: "The.Matrix.1999.IMAX.PROPER.1080p.BluRay.x264-BETA",
            guid: "beta-proper",
            size: 10_000 * MIB,
            seeders: 5,
            peers: 7,
            download_url: None,
            magnet_url: Some("magnet:?xt=urn:btih:3333333333333333333333333333333333333333"),
            info_hash: Some("3333333333333333333333333333333333333333"),
            pub_date: None,
        },
        MockItem {
            title: "The.Matrix.1999.1080p.BluRay.x264-BETA",
            guid: "beta-bluray",
            size: 10_000 * MIB,
            seeders: 500,
            peers: 520,
            download_url: Some("http://beta.test/dl/bluray"),
            magnet_url: None,
            info_hash: None,
            pub_date: None,
        },
        MockItem {
            title: "The.Matrix.1999.REPACK.1080p.HDTV.x264-BETA",
            guid: "beta-hdtv",
            size: 4000 * MIB,
            seeders: 20,
            peers: 25,
            download_url: Some("http://beta.test/dl/hdtv"),
            magnet_url: None,
            info_hash: None,
            pub_date: None,
        },
    ]);

    mount_torznab(&alpha_server, "secret-alpha-key", alpha_feed).await;
    mount_torznab(&beta_server, "secret-beta-key", beta_feed).await;

    let alpha_id = fx
        .add_indexer(json!({
            "name": "Alpha",
            "url": alpha_server.uri(),
            "apiKey": "secret-alpha-key",
            "categories": [2000],
            "priority": 10,
            "enabled": true,
        }))
        .await;
    let beta_id = fx
        .add_indexer(json!({
            "name": "Beta",
            "url": beta_server.uri(),
            "apiKey": "secret-beta-key",
            "categories": [2000],
            "priority": 25,
            "enabled": true,
        }))
        .await;
    fx.add_indexer(json!({
        "name": "Disabled",
        "url": disabled_server.uri(),
        "apiKey": "secret-disabled-key",
        "enabled": false,
    }))
    .await;

    let (status, reply) = fx
        .app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{movie_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["movieId"], movie_id);
    assert_eq!(reply["movieProfileId"], movie_profile_id);
    assert_eq!(reply["qualityProfileId"], fx.hd_profile_id);
    assert_eq!(reply["indexerErrors"], json!([]));

    // Neither API keys nor download URLs may leak in the HTTP response.
    let raw_json = reply.to_string();
    assert!(!raw_json.contains("secret-alpha-key"));
    assert!(!raw_json.contains("secret-beta-key"));
    assert!(!raw_json.contains("http://alpha.test/dl/"));

    let releases = reply["releases"].as_array().unwrap();
    let guids: Vec<&str> = releases
        .iter()
        .map(|r| r["guid"].as_str().unwrap())
        .collect();
    assert_eq!(
        guids,
        [
            "beta-proper",
            "alpha-bluray",
            "beta-bluray",
            "alpha-webdl",
            "beta-hdtv",
            "alpha-uhd",
        ]
    );

    // Check detailed fields on #1 (Beta PROPER BluRay).
    let first = &releases[0];
    assert_eq!(first["indexerId"], beta_id);
    assert_eq!(first["indexerName"], "Beta");
    assert_eq!(first["qualityId"], 7);
    assert_eq!(first["qualityName"], "Bluray-1080p");
    assert_eq!(first["protocol"], "torrent");
    assert_eq!(first["proper"], true);
    assert_eq!(first["repack"], false);
    assert_eq!(first["edition"], "IMAX");
    assert_eq!(first["releaseGroup"], "BETA");
    assert_eq!(first["seeders"], 5);
    assert_eq!(first["leechers"], 2);
    assert_eq!(first["accepted"], true);
    assert_eq!(first["rejections"], json!([]));
    assert_eq!(first["score"]["rank"], 1);
    assert_eq!(first["score"]["revision"], 2);
    assert_eq!(first["score"]["indexerPriority"], 25);
    assert_eq!(first["score"]["customFormatScore"], 0);

    // Check #2 (Alpha BluRay beats Beta BluRay via priority 10 < 25).
    let second = &releases[1];
    assert_eq!(second["indexerId"], alpha_id);
    assert_eq!(second["indexerName"], "Alpha");
    assert_eq!(second["leechers"], 10);
    assert_eq!(second["publishedAt"], "2026-11-22T18:30:00.000Z");
    assert!(second["ageHours"].as_f64().unwrap() >= 0.0);
    assert_eq!(second["score"]["rank"], 2);
    assert_eq!(second["score"]["indexerPriority"], 10);

    // Check #5 (Beta REPACK HDTV).
    assert_eq!(releases[4]["repack"], true);
    assert_eq!(releases[4]["qualityName"], "HDTV-1080p");
    assert_eq!(releases[4]["score"]["rank"], 5);

    // Check #6 (rejected UHD release placed after all accepted releases).
    let rejected = &releases[5];
    assert_eq!(rejected["accepted"], false);
    assert_eq!(rejected["score"]["rank"], 6);
    assert_eq!(rejected["rejections"][0]["code"], "quality_not_allowed");

    // Verify all returned release ids are cached with grab metadata.
    let mut ids = std::collections::BTreeSet::new();
    for item in releases {
        let id = item["id"].as_str().unwrap();
        assert!(ids.insert(id.to_owned()), "duplicate release id");
        let cached = fx.app.state.search_cache.get(id).expect("cached release");
        assert_eq!(
            cached.target,
            unseenarr_core::search::CachedTarget::Movie {
                movie_id: movie_id as i32,
                movie_profile_id: movie_profile_id as i32,
            }
        );
        assert_eq!(cached.guid, item["guid"].as_str().unwrap());
        assert_eq!(cached.protocol, "torrent");
    }
    let cached_second = fx
        .app
        .state
        .search_cache
        .get(second["id"].as_str().unwrap())
        .unwrap();
    assert_eq!(
        cached_second.download_url.as_deref(),
        Some("http://alpha.test/dl/bluray?apikey=secret-alpha-key")
    );
    assert_eq!(
        cached_second.magnet_url.as_deref(),
        Some("magnet:?xt=urn:btih:2222222222222222222222222222222222222222")
    );
    assert_eq!(
        cached_second.info_hash.as_deref(),
        Some("2222222222222222222222222222222222222222")
    );
}

#[tokio::test]
async fn groups_the_same_release_from_two_indexers_by_info_hash() {
    let tmdb = MockServer::start().await;
    let fx = Fixture::new(&tmdb).await;
    let movie = fx.add_matrix(&[fx.hd_profile_id]).await;
    let movie_id = movie["id"].as_i64().unwrap();
    let hash = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let magnet = format!("magnet:?xt=urn:btih:{hash}");

    let alpha_server = MockServer::start().await;
    let alpha_feed = torznab_feed(&[MockItem {
        title: "The.Matrix.1999.1080p.BluRay.x264-SAME",
        guid: "alpha-same",
        size: 10_000 * MIB,
        seeders: 30,
        peers: 35,
        download_url: Some("http://alpha.test/same"),
        magnet_url: Some(&magnet),
        info_hash: Some(hash),
        pub_date: None,
    }])
    .replace(
        "<torznab:attr name=\"category\" value=\"2000\" />",
        "<torznab:attr name=\"downloadvolumefactor\" value=\"0\" />\n      <torznab:attr name=\"category\" value=\"2000\" />",
    );
    mount_torznab(&alpha_server, "alpha-key", alpha_feed).await;
    let beta_server = MockServer::start().await;
    mount_torznab(
        &beta_server,
        "beta-key",
        torznab_feed(&[MockItem {
            title: "The.Matrix.1999.1080p.BluRay.x264-SAME",
            guid: "beta-same",
            size: 10_000 * MIB,
            seeders: 30,
            peers: 35,
            download_url: Some("http://beta.test/same"),
            magnet_url: Some(&magnet),
            info_hash: Some(hash),
            pub_date: None,
        }]),
    )
    .await;

    let alpha_id = fx
        .add_indexer(json!({
            "name": "Alpha",
            "url": alpha_server.uri(),
            "apiKey": "alpha-key",
            "priority": 10,
        }))
        .await;
    let beta_id = fx
        .add_indexer(json!({
            "name": "Beta",
            "url": beta_server.uri(),
            "apiKey": "beta-key",
            "priority": 10,
        }))
        .await;

    let (status, reply) = fx
        .app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{movie_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let releases = reply["releases"].as_array().unwrap();
    assert_eq!(releases.len(), 1, "{reply}");
    let release = &releases[0];
    assert_eq!(release["guid"], "alpha-same");
    assert_eq!(release["indexerId"], alpha_id);
    assert_eq!(release["indexerName"], "Alpha");
    let sources = release["sources"].as_array().expect("sources");
    assert_eq!(sources.len(), 2, "{release}");
    assert_eq!(sources[0]["id"], release["id"]);
    assert_eq!(sources[0]["guid"], "alpha-same");
    assert_eq!(sources[0]["indexerId"], alpha_id);
    assert_eq!(sources[0]["freeleech"], true);
    assert_eq!(sources[0]["accepted"], true);
    assert_eq!(sources[0]["rejections"], json!([]));
    assert_eq!(sources[1]["guid"], "beta-same");
    assert_eq!(sources[1]["indexerId"], beta_id);
    assert_eq!(sources[1]["indexerName"], "Beta");
    assert_eq!(sources[1]["seeders"], 30);
    assert_eq!(sources[1]["leechers"], 5);
    assert_eq!(sources[1]["freeleech"], false);
    assert_eq!(sources[1]["accepted"], true);
    assert_eq!(sources[1]["rejections"], json!([]));
    assert_ne!(sources[0]["id"], sources[1]["id"]);

    let selected = fx
        .app
        .state
        .search_cache
        .get(release["id"].as_str().unwrap())
        .expect("selected source cached");
    assert_eq!(selected.indexer_id, alpha_id as i32);
    assert_eq!(selected.guid, "alpha-same");
    assert_eq!(
        selected.download_url.as_deref(),
        Some("http://alpha.test/same")
    );
    let other = fx
        .app
        .state
        .search_cache
        .get(sources[1]["id"].as_str().unwrap())
        .expect("other source cached");
    assert_eq!(other.indexer_id, beta_id as i32);
    assert_eq!(other.guid, "beta-same");
    assert_eq!(other.download_url.as_deref(), Some("http://beta.test/same"));

    // The alternate source has its own cache id and can be grabbed.
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 1).await;
    let (status, reply) = fx
        .app
        .owner(
            Method::POST,
            "/api/v1/download-clients",
            Some(json!({
                "name": "Local",
                "url": qbittorrent.uri(),
                "password": "good",
                "category": "unseenarr",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    let alternate_id = sources[1]["id"].as_str().unwrap().to_owned();
    let (status, grabbed) = fx
        .app
        .owner(
            Method::POST,
            "/api/v1/releases/grab",
            Some(json!({ "id": alternate_id })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{grabbed}");
    let download_id = grabbed["downloadId"].as_i64().unwrap() as i32;
    let download = db::downloads::find(&fx.app.state.db, download_id)
        .await
        .unwrap()
        .expect("download row");
    assert_eq!(download.indexer_id, Some(beta_id as i32));
    assert!(
        fx.app.state.search_cache.get(&alternate_id).is_none(),
        "the grabbed source id is spent"
    );
    qbittorrent.verify().await;
}

#[tokio::test]
async fn grouped_source_choice_prefers_quality_and_reranks_the_group() {
    let tmdb = MockServer::start().await;
    let fx = Fixture::new(&tmdb).await;
    let movie = fx.add_matrix(&[fx.hd_profile_id]).await;
    let movie_id = movie["id"].as_i64().unwrap();
    let hash = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let other_hash = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let magnet = format!("magnet:?xt=urn:btih:{hash}");
    let other_magnet = format!("magnet:?xt=urn:btih:{other_hash}");

    let alpha_server = MockServer::start().await;
    mount_torznab(
        &alpha_server,
        "alpha-key",
        torznab_feed(&[MockItem {
            title: "The.Matrix.1999.1080p.WEB-DL.x264-SAME",
            guid: "alpha-webdl",
            size: 6_000 * MIB,
            seeders: 10,
            peers: 12,
            download_url: Some("http://alpha.test/webdl"),
            magnet_url: Some(&magnet),
            info_hash: Some(hash),
            pub_date: None,
        }]),
    )
    .await;
    let beta_server = MockServer::start().await;
    mount_torznab(
        &beta_server,
        "beta-key",
        torznab_feed(&[MockItem {
            title: "The.Matrix.1999.1080p.BluRay.x264-SAME",
            guid: "beta-bluray",
            size: 6_000 * MIB,
            seeders: 10,
            peers: 12,
            download_url: Some("http://beta.test/bluray"),
            magnet_url: Some(&magnet),
            info_hash: Some(hash),
            pub_date: None,
        }]),
    )
    .await;
    let gamma_server = MockServer::start().await;
    mount_torznab(
        &gamma_server,
        "gamma-key",
        torznab_feed(&[MockItem {
            title: "The.Matrix.1999.1080p.WEB-DL.x264-OTHER",
            guid: "gamma-webdl",
            size: 6_000 * MIB,
            seeders: 100,
            peers: 120,
            download_url: Some("http://gamma.test/webdl"),
            magnet_url: Some(&other_magnet),
            info_hash: Some(other_hash),
            pub_date: None,
        }]),
    )
    .await;

    fx.add_indexer(json!({
        "name": "Alpha",
        "url": alpha_server.uri(),
        "apiKey": "alpha-key",
        "priority": 1,
    }))
    .await;
    let beta_id = fx
        .add_indexer(json!({
            "name": "Beta",
            "url": beta_server.uri(),
            "apiKey": "beta-key",
            "priority": 50,
        }))
        .await;
    fx.add_indexer(json!({
        "name": "Gamma",
        "url": gamma_server.uri(),
        "apiKey": "gamma-key",
        "priority": 1,
    }))
    .await;

    let (status, reply) = fx
        .app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{movie_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let releases = reply["releases"].as_array().unwrap();
    assert_eq!(releases.len(), 2, "{reply}");
    let first = &releases[0];
    assert_eq!(first["guid"], "beta-bluray", "{reply}");
    assert_eq!(first["indexerId"], beta_id);
    assert_eq!(first["qualityName"], "Bluray-1080p");
    assert_eq!(first["score"]["indexerPriority"], 50);
    assert_eq!(first["score"]["rank"], 1);
    let sources = first["sources"].as_array().expect("sources");
    assert_eq!(sources.len(), 2, "{first}");
    assert_eq!(sources[0]["guid"], "beta-bluray");
    assert_eq!(sources[1]["guid"], "alpha-webdl");
    assert!(
        sources.iter().all(|source| source["accepted"] == true),
        "{first}"
    );
    assert_eq!(releases[1]["guid"], "gamma-webdl", "{reply}");
    assert_eq!(releases[1]["qualityName"], "WEBDL-1080p");
}

#[tokio::test]
async fn grouped_alternate_source_fetches_and_uploads_its_torrent() {
    let tmdb = MockServer::start().await;
    let fx = Fixture::new(&tmdb).await;
    let movie = fx.add_matrix(&[fx.hd_profile_id]).await;
    let movie_id = movie["id"].as_i64().unwrap();
    let hash = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    let alpha_server = MockServer::start().await;
    let beta_server = MockServer::start().await;
    let alpha_url = format!("{}/dl/alpha.torrent", alpha_server.uri());
    let beta_url = format!("{}/dl/beta.torrent", beta_server.uri());
    mount_torznab(
        &alpha_server,
        "alpha-key",
        torznab_feed(&[MockItem {
            title: "The.Matrix.1999.1080p.BluRay.x264-SAME",
            guid: "alpha-same",
            size: 10_000 * MIB,
            seeders: 30,
            peers: 35,
            download_url: Some(&alpha_url),
            magnet_url: None,
            info_hash: Some(hash),
            pub_date: None,
        }]),
    )
    .await;
    mount_torznab(
        &beta_server,
        "beta-key",
        torznab_feed(&[MockItem {
            title: "The.Matrix.1999.1080p.BluRay.x264-SAME",
            guid: "beta-same",
            size: 10_000 * MIB,
            seeders: 30,
            peers: 35,
            download_url: Some(&beta_url),
            magnet_url: None,
            info_hash: Some(hash),
            pub_date: None,
        }]),
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/dl/beta.torrent"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(V1_TORRENT.to_vec(), "application/x-bittorrent"),
        )
        .expect(1)
        .mount(&beta_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/dl/alpha.torrent"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&alpha_server)
        .await;

    fx.add_indexer(json!({
        "name": "Alpha",
        "url": alpha_server.uri(),
        "apiKey": "alpha-key",
        "priority": 10,
    }))
    .await;
    let beta_id = fx
        .add_indexer(json!({
            "name": "Beta",
            "url": beta_server.uri(),
            "apiKey": "beta-key",
            "priority": 25,
        }))
        .await;
    let qbittorrent = MockServer::start().await;
    mount_qbittorrent(&qbittorrent, 1).await;
    let (status, reply) = fx
        .app
        .owner(
            Method::POST,
            "/api/v1/download-clients",
            Some(json!({
                "name": "Local",
                "url": qbittorrent.uri(),
                "password": "good",
                "category": "unseenarr",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");

    let (status, reply) = fx
        .app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{movie_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let releases = reply["releases"].as_array().unwrap();
    assert_eq!(releases.len(), 1, "{reply}");
    let sources = releases[0]["sources"].as_array().expect("sources");
    assert_eq!(sources.len(), 2, "{reply}");
    assert_eq!(sources[0]["indexerName"], "Alpha");
    assert_eq!(sources[1]["indexerName"], "Beta");
    let alternate_id = sources[1]["id"].as_str().unwrap().to_owned();

    let (status, grabbed) = fx
        .app
        .owner(
            Method::POST,
            "/api/v1/releases/grab",
            Some(json!({ "id": alternate_id })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{grabbed}");
    let download_id = grabbed["downloadId"].as_i64().unwrap() as i32;
    let download = db::downloads::find(&fx.app.state.db, download_id)
        .await
        .unwrap()
        .expect("download row");
    assert_eq!(download.indexer_id, Some(beta_id as i32));
    qbittorrent.verify().await;
    beta_server.verify().await;
    alpha_server.verify().await;
}

#[tokio::test]
async fn grouping_groups_sources_when_indexer_caps_limit_search_results() {
    let tmdb = MockServer::start().await;
    let fx = Fixture::new(&tmdb).await;
    let movie = fx.add_matrix(&[fx.hd_profile_id]).await;
    let movie_id = movie["id"].as_i64().unwrap();
    let hash = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let paged_caps = JACKETT_CAPS.replace(
        r#"<limits max="100" default="100" />"#,
        r#"<limits max="1" default="1" />"#,
    );
    assert!(paged_caps.contains(r#"max="1""#));

    let mut servers = Vec::new();
    for (key, guid, url) in [
        ("alpha-key", "alpha-paged", "http://alpha.test/paged"),
        ("beta-key", "beta-paged", "http://beta.test/paged"),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(query_param("t", "caps"))
            .and(query_param("apikey", key))
            .respond_with(xml(&paged_caps))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(query_param("t", "movie"))
            .and(query_param("limit", "1"))
            .and(query_param("apikey", key))
            .respond_with(xml(&torznab_feed(&[MockItem {
                title: "The.Matrix.1999.1080p.BluRay.x264-PAGED",
                guid,
                size: 10_000 * MIB,
                seeders: 20,
                peers: 25,
                download_url: Some(url),
                magnet_url: None,
                info_hash: Some(hash),
                pub_date: None,
            }])))
            .expect(1)
            .mount(&server)
            .await;
        servers.push(server);
    }
    fx.add_indexer(json!({
        "name": "Alpha",
        "url": servers[0].uri(),
        "apiKey": "alpha-key",
    }))
    .await;
    fx.add_indexer(json!({
        "name": "Beta",
        "url": servers[1].uri(),
        "apiKey": "beta-key",
    }))
    .await;

    let (status, reply) = fx
        .app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{movie_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let releases = reply["releases"].as_array().unwrap();
    assert_eq!(releases.len(), 1, "{reply}");
    let sources = releases[0]["sources"].as_array().expect("sources");
    assert_eq!(sources.len(), 2, "{reply}");
    assert_eq!(sources[0]["id"], releases[0]["id"]);
    assert_ne!(sources[0]["indexerId"], sources[1]["indexerId"]);
}

#[tokio::test]
async fn grouping_respects_size_margin_revision_and_protocol() {
    let tmdb = MockServer::start().await;
    let fx = Fixture::new(&tmdb).await;
    let movie = fx.add_matrix(&[fx.hd_profile_id]).await;
    let movie_id = movie["id"].as_i64().unwrap();

    let alpha_server = MockServer::start().await;
    mount_torznab(
        &alpha_server,
        "alpha-key",
        torznab_feed(&[
            MockItem {
                title: "The.Matrix.1999.1080p.WEB-DL.x264-SAME",
                guid: "alpha-same",
                size: 6000 * MIB,
                seeders: 10,
                peers: 12,
                download_url: Some("http://alpha.test/same"),
                magnet_url: None,
                info_hash: None,
                pub_date: None,
            },
            MockItem {
                title: "The.Matrix.1999.720p.BluRay.x264-SIZE",
                guid: "alpha-size",
                size: 5000 * MIB,
                seeders: 10,
                peers: 12,
                download_url: Some("http://alpha.test/size"),
                magnet_url: None,
                info_hash: None,
                pub_date: None,
            },
            MockItem {
                title: "The.Matrix.1999.PROPER.720p.BluRay.x264-REV",
                guid: "alpha-proper",
                size: 4000 * MIB,
                seeders: 10,
                peers: 12,
                download_url: Some("http://alpha.test/proper"),
                magnet_url: None,
                info_hash: None,
                pub_date: None,
            },
            MockItem {
                title: "The.Matrix.1999.1080p.BluRay.x264-NZB",
                guid: "alpha-nzb",
                size: 10_000 * MIB,
                seeders: 10,
                peers: 12,
                download_url: Some("http://alpha.test/nzb"),
                magnet_url: None,
                info_hash: None,
                pub_date: None,
            },
        ]),
    )
    .await;
    let beta_server = MockServer::start().await;
    mount_torznab(
        &beta_server,
        "beta-key",
        torznab_feed(&[
            MockItem {
                title: "The.Matrix.1999.1080p.WEB-DL.x264-SAME",
                guid: "beta-same",
                size: 6100 * MIB,
                seeders: 100,
                peers: 120,
                download_url: Some("http://beta.test/same"),
                magnet_url: None,
                info_hash: None,
                pub_date: None,
            },
            MockItem {
                title: "The.Matrix.1999.720p.BluRay.x264-SIZE",
                guid: "beta-size",
                size: 5600 * MIB,
                seeders: 100,
                peers: 120,
                download_url: Some("http://beta.test/size"),
                magnet_url: None,
                info_hash: None,
                pub_date: None,
            },
            MockItem {
                title: "The.Matrix.1999.720p.BluRay.x264-REV",
                guid: "beta-original",
                size: 4000 * MIB,
                seeders: 100,
                peers: 120,
                download_url: Some("http://beta.test/original"),
                magnet_url: None,
                info_hash: None,
                pub_date: None,
            },
        ]),
    )
    .await;
    let usenet_server = MockServer::start().await;
    mount_newznab(
        &usenet_server,
        NZBGEEK_CAPS,
        &nzb_feed("Sun, 22 Nov 2026 18:30:00 +0000"),
    )
    .await;

    fx.add_indexer(json!({
        "name": "Alpha",
        "url": alpha_server.uri(),
        "apiKey": "alpha-key",
        "priority": 25,
    }))
    .await;
    fx.add_indexer(json!({
        "name": "Beta",
        "url": beta_server.uri(),
        "apiKey": "beta-key",
        "priority": 25,
    }))
    .await;
    fx.add_indexer(json!({
        "name": "Usenet",
        "kind": "newznab",
        "url": usenet_server.uri(),
        "apiKey": "nzb-key",
        "priority": 25,
    }))
    .await;

    let (status, reply) = fx
        .app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{movie_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let releases = reply["releases"].as_array().unwrap();
    assert_eq!(releases.len(), 7, "{reply}");
    let find = |guid: &str| -> &Value {
        releases
            .iter()
            .find(|release| release["guid"] == guid)
            .unwrap_or_else(|| panic!("missing release {guid}: {reply}"))
    };

    let same = find("beta-same");
    assert_eq!(same["sources"].as_array().unwrap().len(), 2, "{same}");
    assert_eq!(same["sources"][0]["guid"], "beta-same");
    assert_eq!(same["sources"][1]["guid"], "alpha-same");

    assert_eq!(find("alpha-size")["sources"].as_array().unwrap().len(), 1);
    assert_eq!(find("beta-size")["sources"].as_array().unwrap().len(), 1);
    assert_eq!(find("alpha-proper")["sources"].as_array().unwrap().len(), 1);
    assert_eq!(
        find("beta-original")["sources"].as_array().unwrap().len(),
        1
    );
    assert_eq!(find("alpha-nzb")["protocol"], "torrent");
    assert_eq!(find("alpha-nzb")["sources"].as_array().unwrap().len(), 1);
    assert_eq!(find("nzb-bluray")["protocol"], "usenet");
    assert_eq!(find("nzb-bluray")["sources"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn one_failing_indexer_does_not_fail_the_request() {
    let tmdb = MockServer::start().await;
    let fx = Fixture::new(&tmdb).await;
    let movie = fx.add_matrix(&[fx.hd_profile_id]).await;
    let movie_id = movie["id"].as_i64().unwrap();

    let healthy = MockServer::start().await;
    let bad_key = MockServer::start().await;
    let unreachable = MockServer::start().await;
    let unreachable_uri = unreachable.uri();
    drop(unreachable);

    mount_torznab(
        &healthy,
        "good-key",
        torznab_feed(&[MockItem {
            title: "The.Matrix.1999.1080p.BluRay.x264-OK",
            guid: "ok-1",
            size: 8000 * MIB,
            seeders: 30,
            peers: 35,
            download_url: Some("http://healthy.test/dl/1"),
            magnet_url: None,
            info_hash: None,
            pub_date: None,
        }]),
    )
    .await;
    Mock::given(method("GET"))
        .respond_with(xml(ERROR_CREDENTIALS))
        .mount(&bad_key)
        .await;

    fx.add_indexer(json!({
        "name": "A-Healthy",
        "url": healthy.uri(),
        "apiKey": "good-key",
    }))
    .await;
    let bad_key_id = fx
        .add_indexer(json!({
            "name": "B-BadKey",
            "url": bad_key.uri(),
            "apiKey": "wrong-secret-token",
        }))
        .await;
    let unreachable_id = fx
        .add_indexer(json!({
            "name": "C-Down",
            "url": unreachable_uri,
            "apiKey": "down-secret-token",
        }))
        .await;
    let unreadable_id = fx
        .add_indexer(json!({
            "name": "D-Unreadable",
            "url": healthy.uri(),
            "apiKey": "temp-key",
        }))
        .await;

    // Corrupt the stored API key with a different root secret.
    let other_secret = db::secret::SecretKey::derive("other root secret");
    let foreign = db::secret::encrypt(&other_secret, &db::secret::Secret::new("secret"));
    let mut row: indexers::ActiveModel = indexers::Entity::find_by_id(unreadable_id as i32)
        .one(&fx.app.state.db)
        .await
        .unwrap()
        .unwrap()
        .into();
    row.api_key = Set(foreign);
    row.update(&fx.app.state.db).await.unwrap();

    let (status, reply) = fx
        .app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{movie_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["releases"].as_array().unwrap().len(), 1);
    assert_eq!(reply["releases"][0]["guid"], "ok-1");

    let errors = reply["indexerErrors"].as_array().unwrap();
    assert_eq!(errors.len(), 3, "{errors:?}");
    assert_eq!(errors[0]["indexerId"], bad_key_id);
    assert_eq!(errors[0]["indexerName"], "B-BadKey");
    assert!(errors[0]["message"].as_str().unwrap().contains("API key"));
    assert_eq!(errors[1]["indexerId"], unreachable_id);
    assert_eq!(errors[1]["indexerName"], "C-Down");
    assert!(!errors[1]["message"].as_str().unwrap().is_empty());
    assert_eq!(errors[2]["indexerId"], unreadable_id);
    assert_eq!(errors[2]["indexerName"], "D-Unreadable");
    assert!(
        errors[2]["message"]
            .as_str()
            .unwrap()
            .contains("cannot be read")
    );

    let text = reply.to_string();
    assert!(!text.contains("wrong-secret-token"));
    assert!(!text.contains("down-secret-token"));
}

#[tokio::test]
async fn misconfigured_proxy_fails_only_proxied_indexers() {
    let tmdb = MockServer::start().await;
    let fx = Fixture::new(&tmdb).await;
    let movie = fx.add_matrix(&[fx.hd_profile_id]).await;
    let movie_id = movie["id"].as_i64().unwrap();

    // Store a proxy whose URL is encrypted with a different key.
    let other_secret = db::secret::SecretKey::derive("wrong secret");
    let proxy = db::proxies::create(
        &fx.app.state.db,
        db::proxies::Values {
            name: "Unreadable".into(),
            url: db::secret::encrypt(
                &other_secret,
                &db::secret::Secret::new("http://user:pass@proxy.example:8080"),
            ),
            bypass_local: false,
        },
    )
    .await
    .unwrap();

    let direct_server = MockServer::start().await;
    mount_torznab(
        &direct_server,
        "direct-key",
        torznab_feed(&[MockItem {
            title: "The.Matrix.1999.1080p.BluRay.x264-DIRECT",
            guid: "direct-1",
            size: 8000 * MIB,
            seeders: 15,
            peers: 20,
            download_url: Some("http://direct.test/dl/1"),
            magnet_url: None,
            info_hash: None,
            pub_date: None,
        }]),
    )
    .await;

    fx.add_indexer(json!({
        "name": "Direct",
        "url": direct_server.uri(),
        "apiKey": "direct-key",
    }))
    .await;
    let proxied_id = fx
        .add_indexer(json!({
            "name": "Proxied",
            "url": direct_server.uri(),
            "apiKey": "proxied-key",
            "proxyId": proxy.id,
        }))
        .await;

    let (status, reply) = fx
        .app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{movie_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["releases"].as_array().unwrap().len(), 1);
    assert_eq!(reply["releases"][0]["guid"], "direct-1");
    assert_eq!(reply["indexerErrors"].as_array().unwrap().len(), 1);
    assert_eq!(reply["indexerErrors"][0]["indexerId"], proxied_id);
    assert_eq!(reply["indexerErrors"][0]["indexerName"], "Proxied");
    assert!(
        reply["indexerErrors"][0]["message"]
            .as_str()
            .unwrap()
            .contains("proxy")
    );
}

#[tokio::test]
async fn rejected_releases_report_exact_reasons() {
    let tmdb = MockServer::start().await;
    let fx = Fixture::new(&tmdb).await;

    // Set size limits on Bluray-1080p (id 7): 20..=100 MiB/min.
    // The Matrix has runtime 136 min => 2720 MiB min, 13600 MiB max.
    let (status, reply) = fx
        .app
        .owner(
            Method::PATCH,
            "/api/v1/quality-definitions/7",
            Some(json!({ "minSize": 20.0, "preferredSize": 60.0, "maxSize": 100.0 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");

    // Create a quality profile requiring English and allowing Bluray-1080p & WEBDL-1080p.
    let (status, custom_profile) = fx
        .app
        .owner(
            Method::POST,
            "/api/v1/quality-profiles",
            Some(json!({
                "name": "English HD",
                "upgradeAllowed": true,
                "cutoff": 7,
                "language": "en",
                "items": [
                    { "type": "quality", "qualityId": 3, "allowed": true },
                    { "type": "quality", "qualityId": 7, "allowed": true },
                    { "type": "quality", "qualityId": 19, "allowed": false }
                ]
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{custom_profile}");
    let english_profile_id = custom_profile["id"].as_i64().unwrap();

    let movie = fx.add_matrix(&[english_profile_id]).await;
    let movie_id = movie["id"].as_i64().unwrap();

    let (_, private_tag) = fx
        .app
        .owner(
            Method::POST,
            "/api/v1/tags",
            Some(json!({ "label": "private" })),
        )
        .await;
    let private_tag_id = private_tag["id"].as_i64().unwrap();

    let open_server = MockServer::start().await;
    let tagged_server = MockServer::start().await;

    mount_torznab(
        &open_server,
        "open-key",
        torznab_feed(&[
            MockItem {
                title: "The.Matrix.1999.1080p.BluRay.x264-GOOD",
                guid: "good",
                size: 8000 * MIB,
                seeders: 50,
                peers: 55,
                download_url: Some("http://open.test/good"),
                magnet_url: None,
                info_hash: None,
                pub_date: None,
            },
            MockItem {
                title: "The.Matrix.Reloaded.2003.1080p.BluRay.x264-WRONG",
                guid: "wrong-title",
                size: 8000 * MIB,
                seeders: 50,
                peers: 55,
                download_url: Some("http://open.test/wrong-title"),
                magnet_url: None,
                info_hash: None,
                pub_date: None,
            },
            MockItem {
                title: "The.Matrix.2005.1080p.BluRay.x264-YEAR",
                guid: "wrong-year",
                size: 8000 * MIB,
                seeders: 50,
                peers: 55,
                download_url: Some("http://open.test/wrong-year"),
                magnet_url: None,
                info_hash: None,
                pub_date: None,
            },
            MockItem {
                title: "The.Matrix.1999.2160p.UHD.BluRay.x265-UHD",
                guid: "disallowed-quality",
                size: 8000 * MIB,
                seeders: 50,
                peers: 55,
                download_url: Some("http://open.test/uhd"),
                magnet_url: None,
                info_hash: None,
                pub_date: None,
            },
            MockItem {
                title: "The.Matrix.1999.1080p.BluRay.x264-TINY",
                guid: "too-small",
                size: 500 * MIB,
                seeders: 50,
                peers: 55,
                download_url: Some("http://open.test/tiny"),
                magnet_url: None,
                info_hash: None,
                pub_date: None,
            },
            MockItem {
                title: "The.Matrix.1999.1080p.BluRay.x264-HUGE",
                guid: "too-large",
                size: 20_000 * MIB,
                seeders: 50,
                peers: 55,
                download_url: Some("http://open.test/huge"),
                magnet_url: None,
                info_hash: None,
                pub_date: None,
            },
            MockItem {
                title: "The.Matrix.1999.FRENCH.1080p.BluRay.x264-FR",
                guid: "wrong-lang",
                size: 8000 * MIB,
                seeders: 50,
                peers: 55,
                download_url: Some("http://open.test/fr"),
                magnet_url: None,
                info_hash: None,
                pub_date: None,
            },
        ]),
    )
    .await;

    mount_torznab(
        &tagged_server,
        "tagged-key",
        torznab_feed(&[
            MockItem {
                title: "The.Matrix.1999.1080p.BluRay.x264-TAGGED",
                guid: "tag-mismatch",
                size: 8000 * MIB,
                seeders: 50,
                peers: 55,
                download_url: Some("http://tagged.test/1"),
                magnet_url: None,
                info_hash: None,
                pub_date: None,
            },
            MockItem {
                title: "Other.Movie.2001.DVDRip.XviD-MULTI",
                guid: "multi-reject",
                size: 700 * MIB,
                seeders: 5,
                peers: 5,
                download_url: Some("http://tagged.test/2"),
                magnet_url: None,
                info_hash: None,
                pub_date: None,
            },
        ]),
    )
    .await;

    fx.add_indexer(json!({
        "name": "Open",
        "url": open_server.uri(),
        "apiKey": "open-key",
    }))
    .await;
    fx.add_indexer(json!({
        "name": "Private",
        "url": tagged_server.uri(),
        "apiKey": "tagged-key",
        "tags": [private_tag_id],
    }))
    .await;

    let (status, reply) = fx
        .app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{movie_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");

    let releases = reply["releases"].as_array().unwrap();
    // Accepted release comes first.
    assert_eq!(releases[0]["guid"], "good");
    assert_eq!(releases[0]["accepted"], true);

    let codes_of = |guid: &str| -> Vec<&str> {
        let entry = releases
            .iter()
            .find(|r| r["guid"] == guid)
            .unwrap_or_else(|| panic!("missing {guid}"));
        assert_eq!(entry["accepted"], false, "{guid} should be rejected");
        let list = entry["rejections"].as_array().unwrap();
        for item in list {
            assert!(!item["reason"].as_str().unwrap().is_empty());
        }
        list.iter()
            .map(|item| item["code"].as_str().unwrap())
            .collect()
    };

    assert_eq!(codes_of("wrong-title"), ["wrong_movie"]);
    assert_eq!(codes_of("wrong-year"), ["wrong_movie"]);
    assert_eq!(codes_of("disallowed-quality"), ["quality_not_allowed"]);
    assert_eq!(codes_of("too-small"), ["size_too_small"]);
    assert_eq!(codes_of("too-large"), ["size_too_large"]);
    assert_eq!(codes_of("wrong-lang"), ["language_not_allowed"]);
    assert_eq!(codes_of("tag-mismatch"), ["indexer_tags_mismatch"]);
    assert_eq!(
        codes_of("multi-reject"),
        [
            "wrong_movie",
            "quality_not_allowed",
            "indexer_tags_mismatch"
        ]
    );

    let french = releases.iter().find(|r| r["guid"] == "wrong-lang").unwrap();
    assert_eq!(french["languages"], json!(["fr"]));
}

#[tokio::test]
async fn an_original_language_profile_uses_the_movie_original_language() {
    let tmdb = MockServer::start().await;
    let fx = Fixture::new(&tmdb).await;

    let (status, profile) = fx
        .app
        .owner(
            Method::POST,
            "/api/v1/quality-profiles",
            Some(json!({
                "name": "Original HD",
                "upgradeAllowed": true,
                "cutoff": 7,
                "language": "original",
                "items": [
                    { "type": "quality", "qualityId": 7, "allowed": true }
                ]
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{profile}");
    let profile_id = profile["id"].as_i64().unwrap() as i32;

    // A French movie, stored with its original language (#334).
    let movie = db::movies::create(
        &fx.app.state.db,
        db::movies::NewMovie {
            metadata: db::movies::Metadata {
                tmdb_id: 194,
                imdb_id: Some("tt0211915".into()),
                title: "Amelie".into(),
                original_title: Some("Le Fabuleux Destin d'Amelie Poulain".into()),
                original_language: Some("fr".into()),
                sort_title: "amelie".into(),
                year: 2001,
                overview: None,
                runtime: Some(122),
                status: "released".into(),
                in_cinemas: None,
                digital_release: None,
                physical_release: None,
                poster_path: None,
                genres: Vec::new(),
            },
            root_folder_id: fx.root_id as i32,
            folder_name: "Amelie (2001)".into(),
            monitored: true,
            minimum_availability: "released".into(),
            collection_id: None,
        },
        &[profile_id],
        &[],
    )
    .await
    .unwrap();
    let movie_id = movie.model.id;

    let server = MockServer::start().await;
    let feed = torznab_feed(&[
        MockItem {
            title: "Amelie.2001.FRENCH.1080p.BluRay.x264-G1",
            guid: "fr-tagged",
            size: 8000 * MIB,
            seeders: 50,
            peers: 55,
            download_url: Some("http://idx.test/fr"),
            magnet_url: None,
            info_hash: None,
            pub_date: None,
        },
        MockItem {
            title: "Amelie.2001.1080p.BluRay.x264-G2",
            guid: "untagged",
            size: 8000 * MIB,
            seeders: 40,
            peers: 45,
            download_url: Some("http://idx.test/untagged"),
            magnet_url: None,
            info_hash: None,
            pub_date: None,
        },
        MockItem {
            title: "Amelie.2001.ENGLISH.1080p.BluRay.x264-G3",
            guid: "en-tagged",
            size: 8000 * MIB,
            seeders: 60,
            peers: 65,
            download_url: Some("http://idx.test/en"),
            magnet_url: None,
            info_hash: None,
            pub_date: None,
        },
    ]);
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .and(query_param("apikey", "key"))
        .respond_with(xml(JACKETT_CAPS))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("t", "movie"))
        .and(query_param("apikey", "key"))
        .respond_with(xml(&feed))
        .mount(&server)
        .await;
    fx.add_indexer(json!({
        "name": "Idx",
        "url": server.uri(),
        "apiKey": "key",
    }))
    .await;

    let (status, reply) = fx
        .app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{movie_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let releases = reply["releases"].as_array().unwrap();
    let by_guid = |guid: &str| {
        releases
            .iter()
            .find(|r| r["guid"] == guid)
            .unwrap_or_else(|| panic!("missing {guid}"))
    };
    // The French tag names the original language, and an untagged release
    // counts as the original language. English does not.
    assert_eq!(by_guid("fr-tagged")["accepted"], true);
    assert_eq!(by_guid("untagged")["accepted"], true);
    let english = by_guid("en-tagged");
    assert_eq!(english["accepted"], false);
    let codes: Vec<&str> = english["rejections"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["code"].as_str().unwrap())
        .collect();
    assert_eq!(codes, ["language_not_allowed"]);
}

#[tokio::test]
async fn existing_file_rules_for_cutoff_not_an_upgrade_and_upgrades_disabled() {
    let tmdb = MockServer::start().await;
    let fx = Fixture::new(&tmdb).await;
    let movie = fx.add_matrix(&[fx.hd_profile_id]).await;
    let movie_id = movie["id"].as_i64().unwrap() as i32;
    let movie_profile_id = movie["profiles"][0]["id"].as_i64().unwrap() as i32;

    let server = MockServer::start().await;
    mount_torznab(
        &server,
        "key",
        torznab_feed(&[
            MockItem {
                title: "The.Matrix.1999.1080p.BluRay.REMUX.AVC-GRP",
                guid: "remux",
                size: 25_000 * MIB,
                seeders: 10,
                peers: 12,
                download_url: Some("http://idx.test/remux"),
                magnet_url: None,
                info_hash: None,
                pub_date: None,
            },
            MockItem {
                title: "The.Matrix.1999.PROPER.1080p.BluRay.x264-GRP",
                guid: "bluray-proper",
                size: 10_000 * MIB,
                seeders: 10,
                peers: 12,
                download_url: Some("http://idx.test/bluray-proper"),
                magnet_url: None,
                info_hash: None,
                pub_date: None,
            },
            MockItem {
                title: "The.Matrix.1999.1080p.BluRay.x264-GRP",
                guid: "bluray",
                size: 10_000 * MIB,
                seeders: 10,
                peers: 12,
                download_url: Some("http://idx.test/bluray"),
                magnet_url: None,
                info_hash: None,
                pub_date: None,
            },
            MockItem {
                title: "The.Matrix.1999.1080p.WEB-DL.x264-GRP",
                guid: "webdl",
                size: 6000 * MIB,
                seeders: 10,
                peers: 12,
                download_url: Some("http://idx.test/webdl"),
                magnet_url: None,
                info_hash: None,
                pub_date: None,
            },
            MockItem {
                title: "The.Matrix.1999.1080p.HDTV.x264-GRP",
                guid: "hdtv",
                size: 4000 * MIB,
                seeders: 10,
                peers: 12,
                download_url: Some("http://idx.test/hdtv"),
                magnet_url: None,
                info_hash: None,
                pub_date: None,
            },
        ]),
    )
    .await;
    fx.add_indexer(json!({
        "name": "Idx",
        "url": server.uri(),
        "apiKey": "key",
    }))
    .await;

    // 1. Existing managed file at WEBDL-1080p (id 3), below Bluray-1080p cutoff.
    let file = movie_files::ActiveModel {
        movie_id: Set(movie_id),
        relative_path: Set("The Matrix (1999) WEBDL-1080p.mkv".into()),
        size: Set(6_000_000_000),
        quality_id: Set(3),
        movie_profile_id: Set(Some(movie_profile_id)),
        added_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&fx.app.state.db)
    .await
    .unwrap();

    async fn search(app: &App, movie_id: i32) -> Value {
        let (status, reply) = app
            .owner(
                Method::GET,
                &format!("/api/v1/movies/{movie_id}/releases"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        reply
    }

    let by_guid = |reply: &Value, guid: &str| -> Value {
        reply["releases"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["guid"] == guid)
            .unwrap()
            .clone()
    };

    let reply = search(&fx.app, movie_id).await;
    assert_eq!(by_guid(&reply, "bluray")["accepted"], true);
    assert_eq!(
        by_guid(&reply, "webdl")["rejections"][0]["code"],
        "not_an_upgrade"
    );
    assert_eq!(
        by_guid(&reply, "hdtv")["rejections"][0]["code"],
        "not_an_upgrade"
    );

    // 2. Existing file upgraded to Bluray-1080p (id 7), meeting the cutoff.
    let mut active: movie_files::ActiveModel = file.into();
    active.quality_id = Set(7);
    active.relative_path = Set("The Matrix (1999) Bluray-1080p.mkv".into());
    let file = active.update(&fx.app.state.db).await.unwrap();

    let reply = search(&fx.app, movie_id).await;
    assert_eq!(by_guid(&reply, "bluray-proper")["accepted"], true);
    assert_eq!(
        by_guid(&reply, "bluray")["rejections"][0]["code"],
        "cutoff_met"
    );
    assert_eq!(
        by_guid(&reply, "remux")["rejections"][0]["code"],
        "cutoff_met"
    );

    // 3. Disable upgrades on the quality profile, with existing file below cutoff.
    let mut active: movie_files::ActiveModel = file.into();
    active.quality_id = Set(3);
    active.update(&fx.app.state.db).await.unwrap();
    let (status, patched) = fx
        .app
        .owner(
            Method::PATCH,
            &format!("/api/v1/quality-profiles/{}", fx.hd_profile_id),
            Some(json!({ "upgradeAllowed": false })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{patched}");

    let reply = search(&fx.app, movie_id).await;
    assert_eq!(
        by_guid(&reply, "bluray")["rejections"][0]["code"],
        "upgrades_disabled"
    );
}

#[tokio::test]
async fn profile_id_selects_non_primary_profile_and_rejects_invalid() {
    let tmdb = MockServer::start().await;
    let fx = Fixture::new(&tmdb).await;
    let movie = fx.add_matrix(&[fx.hd_profile_id, fx.uhd_profile_id]).await;
    let movie_id = movie["id"].as_i64().unwrap();
    let primary_mp = movie["profiles"][0]["id"].as_i64().unwrap();
    let secondary_mp = movie["profiles"][1]["id"].as_i64().unwrap();

    let server = MockServer::start().await;
    mount_torznab(
        &server,
        "key",
        torznab_feed(&[
            MockItem {
                title: "The.Matrix.1999.1080p.BluRay.x264-HD",
                guid: "hd",
                size: 8000 * MIB,
                seeders: 40,
                peers: 45,
                download_url: Some("http://idx.test/hd"),
                magnet_url: None,
                info_hash: None,
                pub_date: None,
            },
            MockItem {
                title: "The.Matrix.1999.2160p.UHD.BluRay.x265-UHD",
                guid: "uhd",
                size: 25_000 * MIB,
                seeders: 40,
                peers: 45,
                download_url: Some("http://idx.test/uhd"),
                magnet_url: None,
                info_hash: None,
                pub_date: None,
            },
        ]),
    )
    .await;
    fx.add_indexer(json!({
        "name": "Idx",
        "url": server.uri(),
        "apiKey": "key",
    }))
    .await;

    // Default uses primary profile (HD-1080p).
    let (status, default_reply) = fx
        .app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{movie_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{default_reply}");
    assert_eq!(default_reply["movieProfileId"], primary_mp);
    assert_eq!(default_reply["qualityProfileId"], fx.hd_profile_id);
    assert_eq!(default_reply["releases"][0]["guid"], "hd");
    assert_eq!(default_reply["releases"][0]["accepted"], true);
    assert_eq!(default_reply["releases"][1]["guid"], "uhd");
    assert_eq!(default_reply["releases"][1]["accepted"], false);

    // Selecting the non-primary profile (Ultra-HD) flips acceptance.
    let (status, uhd_reply) = fx
        .app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{movie_id}/releases?profileId={secondary_mp}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{uhd_reply}");
    assert_eq!(uhd_reply["movieProfileId"], secondary_mp);
    assert_eq!(uhd_reply["qualityProfileId"], fx.uhd_profile_id);
    assert_eq!(uhd_reply["releases"][0]["guid"], "uhd");
    assert_eq!(uhd_reply["releases"][0]["accepted"], true);
    assert_eq!(uhd_reply["releases"][1]["guid"], "hd");
    assert_eq!(uhd_reply["releases"][1]["accepted"], false);

    // Unknown profileId is rejected with 422.
    let (status, bad) = fx
        .app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{movie_id}/releases?profileId=99999"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{bad}");
    assert_eq!(bad["errors"][0]["field"], "profileId");

    // A movie_profile belonging to a different movie is also rejected.
    let other_movie = db::movies::create(
        &fx.app.state.db,
        db::movies::NewMovie {
            metadata: db::movies::Metadata {
                tmdb_id: 999,
                imdb_id: None,
                title: "Other".into(),
                original_title: None,
                original_language: None,
                sort_title: "other".into(),
                year: 2020,
                overview: None,
                runtime: Some(100),
                status: "released".into(),
                in_cinemas: None,
                digital_release: None,
                physical_release: None,
                poster_path: None,
                genres: Vec::new(),
            },
            root_folder_id: fx.root_id as i32,
            folder_name: "Other (2020)".into(),
            monitored: true,
            minimum_availability: "released".into(),
            collection_id: None,
        },
        &[fx.hd_profile_id as i32],
        &[],
    )
    .await
    .unwrap();
    let foreign_mp = other_movie.profiles[0].id;
    let (status, bad) = fx
        .app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{movie_id}/releases?profileId={foreign_mp}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{bad}");
    assert_eq!(bad["errors"][0]["field"], "profileId");
}

#[tokio::test]
async fn search_cache_stores_releases_and_expires_entries_past_ttl() {
    let tmdb = MockServer::start().await;
    let fx = Fixture::with_cache(
        &tmdb,
        SearchCache::with_config(Duration::from_millis(60), 16),
    )
    .await;
    let movie = fx.add_matrix(&[fx.hd_profile_id]).await;
    let movie_id = movie["id"].as_i64().unwrap();

    let server = MockServer::start().await;
    mount_torznab(
        &server,
        "key",
        torznab_feed(&[MockItem {
            title: "The.Matrix.1999.1080p.BluRay.x264-CACHE",
            guid: "cache-1",
            size: 8000 * MIB,
            seeders: 12,
            peers: 14,
            download_url: Some("http://idx.test/dl/cache-1"),
            magnet_url: Some("magnet:?xt=urn:btih:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
            info_hash: Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
            pub_date: None,
        }]),
    )
    .await;
    fx.add_indexer(json!({
        "name": "Idx",
        "url": server.uri(),
        "apiKey": "key",
    }))
    .await;

    let (status, reply) = fx
        .app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{movie_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let release_id = reply["releases"][0]["id"].as_str().unwrap();

    let cached = fx
        .app
        .state
        .search_cache
        .get(release_id)
        .expect("entry present before TTL");
    assert_eq!(cached.title, "The.Matrix.1999.1080p.BluRay.x264-CACHE");
    assert_eq!(
        cached.download_url.as_deref(),
        Some("http://idx.test/dl/cache-1")
    );
    assert_eq!(
        cached.info_hash.as_deref(),
        Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
    );

    tokio::time::sleep(Duration::from_millis(90)).await;
    assert!(
        fx.app.state.search_cache.get(release_id).is_none(),
        "entry expired past TTL"
    );
}

#[tokio::test]
async fn requires_auth_and_search_run_permission_and_handles_missing_movie() {
    let tmdb = MockServer::start().await;
    let fx = Fixture::new(&tmdb).await;
    let movie = fx.add_matrix(&[fx.hd_profile_id]).await;
    let movie_id = movie["id"].as_i64().unwrap();
    let url = format!("/api/v1/movies/{movie_id}/releases");

    // 401 without authentication.
    let (status, _, reply) = fx.app.send(Method::GET, &url, None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{reply}");
    assert_eq!(reply["code"], "unauthorized");

    // 403 without search:run.
    let reader = fx.app.member("reader@example.com", &["library:read"]).await;
    let (status, _, reply) = fx.app.send(Method::GET, &url, Some(&reader), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{reply}");
    assert_eq!(reply["requiredPermission"], "search:run");

    // 200 with search:run (and empty results when no indexers exist).
    let searcher = fx.app.member("searcher@example.com", &["search:run"]).await;
    let (status, _, reply) = fx.app.send(Method::GET, &url, Some(&searcher), None).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["releases"], json!([]));
    assert_eq!(reply["indexerErrors"], json!([]));
    let stored = db::events::list(&fx.app.state.db).await.unwrap();
    let empty: Vec<_> = stored
        .iter()
        .filter(|event| event.kind == "search.empty")
        .collect();
    assert_eq!(empty.len(), 1);
    assert_eq!(empty[0].payload["movieId"], json!(movie_id));
    assert_eq!(empty[0].dedupe_key, None);

    // 404 for unknown movie.
    let (status, _, reply) = fx
        .app
        .send(
            Method::GET,
            "/api/v1/movies/99999/releases",
            Some(&searcher),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{reply}");
}

const NZBGEEK_CAPS: &str = include_str!("../../../fixtures/newznab/nzbgeek_caps.xml");

#[tokio::test]
async fn searches_and_ranks_newznab_and_torznab_indexers_together() {
    let tmdb = MockServer::start().await;
    let fx = Fixture::new(&tmdb).await;
    let movie = fx.add_matrix(&[fx.hd_profile_id]).await;
    let movie_id = movie["id"].as_i64().unwrap();

    let torrent_server = MockServer::start().await;
    let usenet_server = MockServer::start().await;

    mount_torznab(
        &torrent_server,
        "tor-key",
        torznab_feed(&[MockItem {
            title: "The.Matrix.1999.1080p.WEB-DL.x264-TOR",
            guid: "tor-webdl",
            size: 6000 * MIB,
            seeders: 100,
            peers: 120,
            download_url: Some("http://tor.test/dl/webdl"),
            magnet_url: None,
            info_hash: None,
            pub_date: None,
        }]),
    )
    .await;

    let nzb_feed = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:newznab="http://www.newznab.com/DTD/2010/feeds/attributes/">
  <channel>
    <item>
      <title>The.Matrix.1999.1080p.BluRay.x264-NZB</title>
      <guid>nzb-bluray</guid>
      <pubDate>Sun, 22 Nov 2026 18:30:00 +0000</pubDate>
      <enclosure url="https://nzb.test/getnzb/bluray.nzb" length="{size}" type="application/x-nzb" />
      <newznab:attr name="size" value="{size}" />
      <newznab:attr name="category" value="2040" />
      <newznab:attr name="usenetdate" value="Sat, 21 Nov 2026 12:30:00 +0000" />
    </item>
  </channel>
</rss>"#,
        size = 10_000 * MIB
    );
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .and(query_param("apikey", "nzb-key"))
        .respond_with(xml(NZBGEEK_CAPS))
        .mount(&usenet_server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("t", "movie"))
        .and(query_param("imdbid", "0133093"))
        .and(query_param("apikey", "nzb-key"))
        .respond_with(xml(&nzb_feed))
        .mount(&usenet_server)
        .await;

    fx.add_indexer(json!({
        "name": "TorrentIdx",
        "kind": "torznab",
        "url": torrent_server.uri(),
        "apiKey": "tor-key",
        "priority": 10,
        "enabled": true,
    }))
    .await;
    fx.add_indexer(json!({
        "name": "UsenetIdx",
        "kind": "newznab",
        "url": usenet_server.uri(),
        "apiKey": "nzb-key",
        "priority": 25,
        "enabled": true,
    }))
    .await;

    let (status, reply) = fx
        .app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{movie_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["indexerErrors"], json!([]));

    let releases = reply["releases"].as_array().unwrap();
    assert_eq!(releases.len(), 2);
    assert_eq!(releases[0]["guid"], "nzb-bluray");
    assert_eq!(releases[0]["protocol"], "usenet");
    assert_eq!(releases[0]["publishedAt"], "2026-11-21T12:30:00.000Z");
    assert!(releases[0]["seeders"].is_null());
    assert!(releases[0]["leechers"].is_null());
    assert_eq!(releases[1]["guid"], "tor-webdl");
    assert_eq!(releases[1]["protocol"], "torrent");

    let cached = fx
        .app
        .state
        .search_cache
        .get(releases[0]["id"].as_str().unwrap())
        .expect("cached nzb release");
    assert_eq!(cached.protocol, "usenet");
    assert_eq!(
        cached.download_url.as_deref(),
        Some("https://nzb.test/getnzb/bluray.nzb")
    );
    assert!(cached.magnet_url.is_none());
    assert!(cached.info_hash.is_none());
}

#[tokio::test]
async fn custom_format_scores_rank_reject_and_enforce_cutoff_in_release_search() {
    let tmdb = MockServer::start().await;
    let fx = Fixture::new(&tmdb).await;

    let now = db::now();
    let hdr = custom_formats::ActiveModel {
        name: Set("HDR".into()),
        include_when_renaming: Set(false),
        specifications: Set(json!([{
            "name": "HDR",
            "implementation": "ReleaseTitleSpecification",
            "negate": false,
            "required": true,
            "fields": [{ "name": "value", "value": "\\bHDR\\b" }]
        }])),
        trash_id: Set(None),
        trash_synced: Set(false),
        created_at: Set(now.clone()),
        updated_at: Set(now.clone()),
        ..Default::default()
    }
    .insert(&fx.app.state.db)
    .await
    .unwrap();
    let atmos = custom_formats::ActiveModel {
        name: Set("Atmos".into()),
        include_when_renaming: Set(false),
        specifications: Set(json!([{
            "name": "Atmos",
            "implementation": "ReleaseTitleSpecification",
            "negate": false,
            "required": true,
            "fields": [{ "name": "value", "value": "\\bAtmos\\b" }]
        }])),
        trash_id: Set(None),
        trash_synced: Set(false),
        created_at: Set(now.clone()),
        updated_at: Set(now.clone()),
        ..Default::default()
    }
    .insert(&fx.app.state.db)
    .await
    .unwrap();

    // Configure profile: minFormatScore=100, cutoffFormatScore=500, minUpgradeFormatScore=100.
    // HDR = 500, Atmos = 200.
    let (status, profile) = fx
        .app
        .owner(
            Method::POST,
            "/api/v1/quality-profiles",
            Some(json!({
                "name": "CF Scored HD",
                "upgradeAllowed": true,
                "cutoff": 7,
                "minFormatScore": 100,
                "cutoffFormatScore": 500,
                "minUpgradeFormatScore": 100,
                "formatScores": [
                    { "customFormatId": hdr.id, "score": 500 },
                    { "customFormatId": atmos.id, "score": 200 }
                ],
                "items": [
                    { "type": "quality", "qualityId": 3, "allowed": true },
                    { "type": "quality", "qualityId": 7, "allowed": true }
                ]
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{profile}");
    let profile_id = profile["id"].as_i64().unwrap();

    let movie = fx.add_matrix(&[profile_id]).await;
    let movie_id = movie["id"].as_i64().unwrap();
    let movie_profile_id = movie["profiles"][0]["id"].as_i64().unwrap();

    let idx_server = MockServer::start().await;
    mount_torznab(
        &idx_server,
        "cf-key",
        torznab_feed(&[
            MockItem {
                title: "The.Matrix.1999.1080p.BluRay.x264-LOW",
                guid: "cf-low",
                size: 8000 * MIB,
                seeders: 500,
                peers: 550,
                download_url: Some("http://cf.test/low"),
                magnet_url: None,
                info_hash: None,
                pub_date: None,
            },
            MockItem {
                title: "The.Matrix.1999.1080p.BluRay.Atmos.x264-MID",
                guid: "cf-mid",
                size: 8000 * MIB,
                seeders: 200,
                peers: 220,
                download_url: Some("http://cf.test/mid"),
                magnet_url: None,
                info_hash: None,
                pub_date: None,
            },
            MockItem {
                title: "The.Matrix.1999.1080p.BluRay.HDR.Atmos.x264-HIGH",
                guid: "cf-high",
                size: 8000 * MIB,
                seeders: 10,
                peers: 15,
                download_url: Some("http://cf.test/high"),
                magnet_url: None,
                info_hash: None,
                pub_date: None,
            },
        ]),
    )
    .await;
    fx.add_indexer(json!({
        "name": "CFIdx",
        "url": idx_server.uri(),
        "apiKey": "cf-key",
    }))
    .await;

    // 1. Without an existing file: HIGH (700) beats MID (200); LOW (0) is rejected for minFormatScore.
    let (status, reply) = fx
        .app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{movie_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let releases = reply["releases"].as_array().unwrap();
    assert_eq!(releases.len(), 3);
    assert_eq!(releases[0]["guid"], "cf-high");
    assert_eq!(releases[0]["accepted"], true);
    assert_eq!(releases[0]["score"]["customFormatScore"], 700);
    assert_eq!(
        releases[0]["customFormats"],
        json!([{ "name": "HDR", "score": 500 }, { "name": "Atmos", "score": 200 }])
    );
    assert_eq!(releases[1]["guid"], "cf-mid");
    assert_eq!(releases[1]["accepted"], true);
    assert_eq!(releases[1]["score"]["customFormatScore"], 200);
    assert_eq!(releases[2]["guid"], "cf-low");
    assert_eq!(releases[2]["accepted"], false);
    assert_eq!(releases[2]["score"]["customFormatScore"], 0);
    assert_eq!(releases[2]["customFormats"], json!([]));
    assert_eq!(releases[2]["rejections"][0]["code"], "min_format_score");

    // Verify CachedRelease carries the computed custom format score for downloads.
    let cached_high = fx
        .app
        .state
        .search_cache
        .get(releases[0]["id"].as_str().unwrap())
        .expect("cached high");
    assert_eq!(cached_high.custom_format_score, 700);

    // 2. Attach an existing Bluray-1080p file with HDR (score 500 == cutoffFormatScore).
    // Even HIGH (score 700) must NOT upgrade it because cutoffFormatScore is met.
    movie_files::ActiveModel {
        movie_id: Set(movie_id as i32),
        relative_path: Set("The.Matrix.1999.1080p.BluRay.HDR.x264-EXIST.mkv".into()),
        size: Set((8000 * MIB) as i64),
        quality_id: Set(7),
        scene_name: Set(Some("The.Matrix.1999.1080p.BluRay.HDR.x264-EXIST".into())),
        movie_profile_id: Set(Some(movie_profile_id as i32)),
        added_at: Set(now),
        ..Default::default()
    }
    .insert(&fx.app.state.db)
    .await
    .unwrap();

    let (status, reply) = fx
        .app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{movie_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let releases = reply["releases"].as_array().unwrap();
    let high = releases.iter().find(|r| r["guid"] == "cf-high").unwrap();
    assert_eq!(high["accepted"], false);
    assert_eq!(high["rejections"][0]["code"], "cutoff_met");
}

#[tokio::test]
async fn a_freeleech_flag_from_the_feed_scores_in_release_search() {
    let tmdb = MockServer::start().await;
    let fx = Fixture::new(&tmdb).await;

    let now = db::now();
    let freeleech = custom_formats::ActiveModel {
        name: Set("FreeLeech".into()),
        include_when_renaming: Set(false),
        specifications: Set(json!([{
            "name": "FreeLeech",
            "implementation": "IndexerFlagSpecification",
            "negate": false,
            "required": false,
            "fields": [{ "name": "value", "value": 1 }]
        }])),
        trash_id: Set(None),
        trash_synced: Set(false),
        created_at: Set(now.clone()),
        updated_at: Set(now.clone()),
        ..Default::default()
    }
    .insert(&fx.app.state.db)
    .await
    .unwrap();

    let (status, profile) = fx
        .app
        .owner(
            Method::POST,
            "/api/v1/quality-profiles",
            Some(json!({
                "name": "Freeleech HD",
                "upgradeAllowed": true,
                "cutoff": 7,
                "minFormatScore": 100,
                "cutoffFormatScore": 0,
                "minUpgradeFormatScore": 100,
                "formatScores": [
                    { "customFormatId": freeleech.id, "score": 100 }
                ],
                "items": [
                    { "type": "quality", "qualityId": 3, "allowed": true },
                    { "type": "quality", "qualityId": 7, "allowed": true }
                ]
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{profile}");
    let profile_id = profile["id"].as_i64().unwrap();
    let movie = fx.add_matrix(&[profile_id]).await;
    let movie_id = movie["id"].as_i64().unwrap();

    let feed = r##"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
  <channel>
    <item>
      <title>The.Matrix.1999.1080p.BluRay.x264-FREE</title>
      <guid>flag-free</guid>
      <size>8388608000</size>
      <enclosure url="http://cf.test/free" length="8388608000" type="application/x-bittorrent" />
      <torznab:attr name="seeders" value="100" />
      <torznab:attr name="downloadvolumefactor" value="0" />
      <torznab:attr name="uploadvolumefactor" value="1" />
    </item>
    <item>
      <title>The.Matrix.1999.1080p.BluRay.x264-PLAIN</title>
      <guid>flag-plain</guid>
      <size>8388608000</size>
      <enclosure url="http://cf.test/plain" length="8388608000" type="application/x-bittorrent" />
      <torznab:attr name="seeders" value="100" />
      <torznab:attr name="downloadvolumefactor" value="1" />
      <torznab:attr name="uploadvolumefactor" value="1" />
    </item>
  </channel>
</rss>
"##;
    let server = MockServer::start().await;
    mount_torznab(&server, "flag-key", feed.to_owned()).await;
    fx.add_indexer(json!({
        "name": "FlagIdx",
        "url": server.uri(),
        "apiKey": "flag-key",
    }))
    .await;

    let (status, reply) = fx
        .app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{movie_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let releases = reply["releases"].as_array().unwrap();
    assert_eq!(releases.len(), 2);
    let free = releases.iter().find(|r| r["guid"] == "flag-free").unwrap();
    assert_eq!(free["accepted"], true, "{free}");
    assert_eq!(free["score"]["customFormatScore"], 100);
    assert_eq!(
        free["customFormats"],
        json!([{ "name": "FreeLeech", "score": 100 }])
    );
    let plain = releases.iter().find(|r| r["guid"] == "flag-plain").unwrap();
    assert_eq!(plain["accepted"], false, "{plain}");
    assert_eq!(plain["score"]["customFormatScore"], 0);
    assert_eq!(plain["customFormats"], json!([]));
    assert_eq!(plain["rejections"][0]["code"], "min_format_score");
}

#[tokio::test]
async fn manual_search_rejects_torrents_below_the_minimum_seeders() {
    let tmdb = MockServer::start().await;
    let fx = Fixture::new(&tmdb).await;
    let movie = fx.add_matrix(&[fx.hd_profile_id]).await;
    let movie_id = movie["id"].as_i64().unwrap();

    let server = MockServer::start().await;
    // One title per count is enough: the guid carries the count.
    let items: Vec<MockItem<'_>> = [0u32, 1, 2, 3]
        .into_iter()
        .map(|seeders| MockItem {
            title: "The.Matrix.1999.1080p.BluRay.x264-SEED",
            guid: Box::leak(format!("seeders-{seeders}").into_boxed_str()),
            size: 8000 * MIB,
            seeders,
            peers: seeders + 2,
            download_url: Some("http://idx.test/dl"),
            magnet_url: None,
            info_hash: None,
            pub_date: None,
        })
        .collect();
    mount_torznab(&server, "key", torznab_feed(&items)).await;
    fx.add_indexer(json!({ "name": "Idx", "url": server.uri(), "apiKey": "key" }))
        .await;

    async fn search(app: &App, movie_id: i64) -> Value {
        let (status, reply) = app
            .owner(
                Method::GET,
                &format!("/api/v1/movies/{movie_id}/releases"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        reply
    }
    let by_guid = |reply: &Value| -> Vec<(String, bool, Vec<String>)> {
        reply["releases"]
            .as_array()
            .unwrap()
            .iter()
            .map(|release| {
                (
                    release["guid"].as_str().unwrap().to_owned(),
                    release["accepted"].as_bool().unwrap(),
                    release["rejections"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|r| r["code"].as_str().unwrap().to_owned())
                        .collect(),
                )
            })
            .collect()
    };

    // The documented default is 1, with no setting row stored.
    let reply = search(&fx.app, movie_id).await;
    let results = by_guid(&reply);
    let rejected: Vec<&String> = results
        .iter()
        .filter(|(_, accepted, _)| !accepted)
        .map(|(guid, _, _)| guid)
        .collect();
    assert_eq!(rejected, ["seeders-0"]);
    let dead = results
        .iter()
        .find(|(guid, _, _)| guid == "seeders-0")
        .unwrap();
    assert_eq!(dead.2, ["too_few_seeders"]);
    assert!(results.iter().filter(|(_, a, _)| *a).count() == 3);
    // Accepted releases sort before the rejected one.
    assert_eq!(results.last().unwrap().0, "seeders-0");

    // Raising the setting to 3 moves the boundary.
    db::settings::set_i64(&fx.app.state.db, "search.minimum_seeders", 3)
        .await
        .unwrap();
    let reply = search(&fx.app, movie_id).await;
    let results = by_guid(&reply);
    for guid in ["seeders-0", "seeders-1", "seeders-2"] {
        let entry = results.iter().find(|(g, _, _)| g == guid).unwrap();
        assert!(!entry.1, "{guid} should be rejected");
        assert_eq!(entry.2, ["too_few_seeders"], "{guid}");
    }
    let at_minimum = results.iter().find(|(g, _, _)| g == "seeders-3").unwrap();
    assert!(at_minimum.1, "seeders-3 is at the minimum and accepted");
    assert_eq!(results[0].0, "seeders-3");
}

#[tokio::test]
async fn manual_search_uses_the_indexer_minimum_seeders() {
    let tmdb = MockServer::start().await;
    let fx = Fixture::new(&tmdb).await;
    let movie = fx.add_matrix(&[fx.hd_profile_id]).await;
    let movie_id = movie["id"].as_i64().unwrap();

    let server = MockServer::start().await;
    let items: Vec<MockItem<'_>> = [0u32, 1, 2, 3]
        .into_iter()
        .map(|seeders| MockItem {
            title: "The.Matrix.1999.1080p.BluRay.x264-SEED",
            guid: Box::leak(format!("seeders-{seeders}").into_boxed_str()),
            size: 8000 * MIB,
            seeders,
            peers: seeders + 2,
            download_url: Some("http://idx.test/dl"),
            magnet_url: None,
            info_hash: None,
            pub_date: None,
        })
        .collect();
    mount_torznab(&server, "key", torznab_feed(&items)).await;
    fx.add_indexer(json!({
        "name": "Idx",
        "url": server.uri(),
        "apiKey": "key",
        "minimumSeeders": 3
    }))
    .await;

    let (status, reply) = fx
        .app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{movie_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let results: Vec<(String, bool, Vec<String>)> = reply["releases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|release| {
            (
                release["guid"].as_str().unwrap().to_owned(),
                release["accepted"].as_bool().unwrap(),
                release["rejections"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|r| r["code"].as_str().unwrap().to_owned())
                    .collect(),
            )
        })
        .collect();
    for guid in ["seeders-0", "seeders-1", "seeders-2"] {
        let entry = results.iter().find(|(g, _, _)| g == guid).unwrap();
        assert!(!entry.1, "{guid} should be rejected");
        assert_eq!(entry.2, ["too_few_seeders"], "{guid}");
    }
    let accepted = results.iter().find(|(g, _, _)| g == "seeders-3").unwrap();
    assert!(accepted.1, "seeders-3 is at the indexer minimum");
    let reason_text = reply["releases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|release| release["guid"] == "seeders-2")
        .unwrap()["rejections"][0]["reason"]
        .as_str()
        .unwrap();
    assert!(
        reason_text.contains("indexer minimum of 3"),
        "{reason_text}"
    );
}

fn nzb_feed(usenet_date: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:newznab="http://www.newznab.com/DTD/2010/feeds/attributes/">
  <channel>
    <item>
      <title>The.Matrix.1999.1080p.BluRay.x264-NZB</title>
      <guid>nzb-bluray</guid>
      <pubDate>Sun, 22 Nov 2026 18:30:00 +0000</pubDate>
      <enclosure url="https://nzb.test/getnzb/bluray.nzb" type="application/x-nzb" />
      <newznab:attr name="size" value="10000000000" />
      <newznab:attr name="category" value="2040" />
      <newznab:attr name="usenetdate" value="{usenet_date}" />
    </item>
  </channel>
</rss>"#
    )
}

async fn mount_newznab(server: &MockServer, caps: &str, feed: &str) {
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .and(query_param("apikey", "nzb-key"))
        .respond_with(xml(caps))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("t", "movie"))
        .and(query_param("imdbid", "0133093"))
        .and(query_param("apikey", "nzb-key"))
        .respond_with(xml(feed))
        .mount(server)
        .await;
}

/// A torrent and a Usenet indexer, each returning one Bluray-1080p release
/// of The Matrix. The servers stay owned by the caller so the mocks live
/// until the search runs.
async fn mixed_indexers(fx: &Fixture, caps: &str, usenet_date: &str) -> (MockServer, MockServer) {
    let torrent_server = MockServer::start().await;
    mount_torznab(
        &torrent_server,
        "tor-key",
        torznab_feed(&[MockItem {
            title: "The.Matrix.1999.1080p.BluRay.x264-TOR",
            guid: "tor-bluray",
            size: 10_000 * MIB,
            seeders: 100,
            peers: 120,
            download_url: Some("http://tor.test/dl/bluray"),
            magnet_url: None,
            info_hash: None,
            pub_date: None,
        }]),
    )
    .await;
    let usenet_server = MockServer::start().await;
    mount_newznab(&usenet_server, caps, &nzb_feed(usenet_date)).await;

    fx.add_indexer(json!({
        "name": "TorrentIdx",
        "kind": "torznab",
        "url": torrent_server.uri(),
        "apiKey": "tor-key",
        "priority": 25,
        "enabled": true,
    }))
    .await;
    fx.add_indexer(json!({
        "name": "UsenetIdx",
        "kind": "newznab",
        "url": usenet_server.uri(),
        "apiKey": "nzb-key",
        "priority": 25,
        "enabled": true,
    }))
    .await;
    (torrent_server, usenet_server)
}

async fn search_releases(fx: &Fixture, movie_id: i64) -> Vec<Value> {
    let (status, reply) = fx
        .app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{movie_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["indexerErrors"], json!([]));
    reply["releases"].as_array().unwrap().clone()
}

fn rejection_codes(release: &Value) -> Vec<&str> {
    release["rejections"]
        .as_array()
        .unwrap()
        .iter()
        .map(|rejection| rejection["code"].as_str().unwrap())
        .collect()
}

fn by_guid<'a>(releases: &'a [Value], guid: &str) -> &'a Value {
    releases
        .iter()
        .find(|release| release["guid"] == guid)
        .unwrap()
}

async fn create_profile_with_preference(fx: &Fixture, name: &str, preference: &str) -> i64 {
    let (status, profile) = fx
        .app
        .owner(
            Method::POST,
            "/api/v1/quality-profiles",
            Some(json!({
                "name": name,
                "upgradeAllowed": true,
                "cutoff": 7,
                "protocolPreference": preference,
                "items": [{ "type": "quality", "qualityId": 7, "allowed": true }],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{profile}");
    profile["id"].as_i64().unwrap()
}

const RECENT_USENET_DATE: &str = "Sat, 21 Nov 2026 12:30:00 +0000";
const OLD_USENET_DATE: &str = "Wed, 01 Jan 2020 12:30:00 +0000";

#[tokio::test]
async fn profile_only_torrent_rejects_usenet_in_manual_search() {
    let tmdb = MockServer::start().await;
    let fx = Fixture::new(&tmdb).await;
    let profile_id = create_profile_with_preference(&fx, "Torrent only", "only_torrent").await;
    let movie = fx.add_matrix(&[profile_id]).await;
    let movie_id = movie["id"].as_i64().unwrap();
    let _servers = mixed_indexers(&fx, NZBGEEK_CAPS, RECENT_USENET_DATE).await;

    let releases = search_releases(&fx, movie_id).await;
    assert_eq!(releases.len(), 2);
    let torrent = by_guid(&releases, "tor-bluray");
    assert_eq!(torrent["accepted"], true);
    let usenet = by_guid(&releases, "nzb-bluray");
    assert_eq!(usenet["accepted"], false);
    assert_eq!(rejection_codes(usenet), ["protocol_not_allowed"]);
    assert_eq!(releases[0]["guid"], "tor-bluray");
}

#[tokio::test]
async fn global_only_usenet_rejects_torrent_when_the_profile_inherits() {
    let tmdb = MockServer::start().await;
    let fx = Fixture::new(&tmdb).await;
    let movie = fx.add_matrix(&[fx.hd_profile_id]).await;
    let movie_id = movie["id"].as_i64().unwrap();
    let _servers = mixed_indexers(&fx, NZBGEEK_CAPS, RECENT_USENET_DATE).await;

    let (status, reply) = fx
        .app
        .owner(
            Method::PUT,
            "/api/v1/settings/scoring",
            Some(json!({ "protocolPreference": "only_usenet" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["protocolPreference"], "only_usenet");

    let releases = search_releases(&fx, movie_id).await;
    let torrent = by_guid(&releases, "tor-bluray");
    assert_eq!(torrent["accepted"], false);
    assert_eq!(rejection_codes(torrent), ["protocol_not_allowed"]);
    let usenet = by_guid(&releases, "nzb-bluray");
    assert_eq!(usenet["accepted"], true);
    assert_eq!(releases[0]["guid"], "nzb-bluray");
}

#[tokio::test]
async fn profile_explicit_none_overrides_the_global_preference() {
    let tmdb = MockServer::start().await;
    let fx = Fixture::new(&tmdb).await;
    let profile_id = create_profile_with_preference(&fx, "No preference", "none").await;
    let movie = fx.add_matrix(&[profile_id]).await;
    let movie_id = movie["id"].as_i64().unwrap();
    let _servers = mixed_indexers(&fx, NZBGEEK_CAPS, RECENT_USENET_DATE).await;

    let (status, reply) = fx
        .app
        .owner(
            Method::PUT,
            "/api/v1/settings/scoring",
            Some(json!({ "protocolPreference": "only_torrent" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");

    let releases = search_releases(&fx, movie_id).await;
    assert_eq!(releases.len(), 2);
    for release in &releases {
        assert_eq!(release["accepted"], true, "{release}");
    }
}

#[tokio::test]
async fn global_retention_rejects_old_usenet_in_manual_search() {
    let tmdb = MockServer::start().await;
    let fx = Fixture::new(&tmdb).await;
    let movie = fx.add_matrix(&[fx.hd_profile_id]).await;
    let movie_id = movie["id"].as_i64().unwrap();
    let _servers = mixed_indexers(&fx, NZBGEEK_CAPS, OLD_USENET_DATE).await;

    let (status, reply) = fx
        .app
        .owner(
            Method::PUT,
            "/api/v1/settings/scoring",
            Some(json!({ "retentionDays": 30 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["retentionDays"], 30);

    let releases = search_releases(&fx, movie_id).await;
    let usenet = by_guid(&releases, "nzb-bluray");
    assert_eq!(usenet["accepted"], false);
    assert_eq!(rejection_codes(usenet), ["retention_exceeded"]);
    let torrent = by_guid(&releases, "tor-bluray");
    assert_eq!(torrent["accepted"], true);
    assert_eq!(releases[0]["guid"], "tor-bluray");
}

#[tokio::test]
async fn indexer_caps_retention_rejects_old_usenet_in_manual_search() {
    let caps = NZBGEEK_CAPS.replace(r#"days="3500""#, r#"days="10""#);
    assert!(
        caps.contains(r#"days="10""#),
        "fixture caps carry retention"
    );
    let tmdb = MockServer::start().await;
    let fx = Fixture::new(&tmdb).await;
    let movie = fx.add_matrix(&[fx.hd_profile_id]).await;
    let movie_id = movie["id"].as_i64().unwrap();
    let _servers = mixed_indexers(&fx, &caps, OLD_USENET_DATE).await;

    // No configured retention: only the advertised caps limit applies.
    let releases = search_releases(&fx, movie_id).await;
    let usenet = by_guid(&releases, "nzb-bluray");
    assert_eq!(usenet["accepted"], false);
    assert_eq!(rejection_codes(usenet), ["retention_exceeded"]);
    let torrent = by_guid(&releases, "tor-bluray");
    assert_eq!(torrent["accepted"], true);
}

async fn search_movies(fx: &Fixture, movie_id: i64) -> Value {
    let (status, reply) = fx
        .app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{movie_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    reply
}

#[tokio::test]
async fn a_rate_limited_indexer_is_skipped_until_the_wait_passes_then_resets_on_success() {
    use chrono::{DateTime, Utc};

    let tmdb = MockServer::start().await;
    let fx = Fixture::new(&tmdb).await;
    let movie = fx.add_matrix(&[fx.hd_profile_id]).await;
    let movie_id = movie["id"].as_i64().unwrap();

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "120"))
        .expect(1)
        .mount(&server)
        .await;
    let indexer_id = fx
        .add_indexer(json!({
            "name": "Limited",
            "url": server.uri(),
            "apiKey": "limited-key",
        }))
        .await;

    // First search hits the indexer once (its caps call) and backs it off
    // for the stated 120 s.
    let reply = search_movies(&fx, movie_id).await;
    assert_eq!(reply["releases"], json!([]));
    let errors = reply["indexerErrors"].as_array().unwrap();
    assert_eq!(errors.len(), 1, "{reply}");
    assert_eq!(errors[0]["indexerId"], indexer_id);
    assert!(
        errors[0]["message"]
            .as_str()
            .unwrap()
            .contains("rate limiting")
    );
    assert_eq!(errors[0]["consecutiveFailures"], 1);
    let until = errors[0]["backoffUntil"].as_str().unwrap();
    let until_at = DateTime::parse_from_rfc3339(until)
        .unwrap()
        .with_timezone(&Utc);
    assert!(until_at > Utc::now(), "{until}");
    assert!(
        until_at <= Utc::now() + chrono::Duration::seconds(121),
        "{until}"
    );

    // The stored indexer carries the same back-off state.
    let (status, indexer) = fx
        .app
        .owner(Method::GET, &format!("/api/v1/indexers/{indexer_id}"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{indexer}");
    assert_eq!(indexer["minimumDelaySeconds"], 0);
    assert_eq!(indexer["consecutiveFailures"], 1);
    assert_eq!(indexer["backoffUntil"], until);

    // An immediate second search does not hit the indexer at all: it is
    // skipped with the reason surfaced, and the skip is not counted as a
    // new failure.
    let reply = search_movies(&fx, movie_id).await;
    assert_eq!(reply["releases"], json!([]));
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
    assert_eq!(errors[0]["backoffUntil"], until);
    server.verify().await;

    // Once the wait has passed the indexer is tried again, and its
    // success resets the back-off.
    let mut row: indexers::ActiveModel = indexers::Entity::find_by_id(indexer_id as i32)
        .one(&fx.app.state.db)
        .await
        .unwrap()
        .unwrap()
        .into();
    row.backoff_until = Set(Some("2000-01-01T00:00:00.000Z".into()));
    row.update(&fx.app.state.db).await.unwrap();
    server.reset().await;
    mount_torznab(
        &server,
        "limited-key",
        torznab_feed(&[MockItem {
            title: "The.Matrix.1999.1080p.BluRay.x264-OK",
            guid: "ok-1",
            size: 8000 * MIB,
            seeders: 30,
            peers: 35,
            download_url: Some("http://healthy.test/dl/1"),
            magnet_url: None,
            info_hash: None,
            pub_date: None,
        }]),
    )
    .await;

    let reply = search_movies(&fx, movie_id).await;
    assert_eq!(reply["indexerErrors"], json!([]), "{reply}");
    assert_eq!(reply["releases"].as_array().unwrap().len(), 1);

    let (status, indexer) = fx
        .app
        .owner(Method::GET, &format!("/api/v1/indexers/{indexer_id}"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{indexer}");
    assert_eq!(indexer["consecutiveFailures"], 0);
    assert!(indexer["backoffUntil"].is_null(), "{indexer}");
}

#[tokio::test]
async fn a_query_limit_skips_the_indexer_and_says_when_it_opens_again() {
    use chrono::{DateTime, Utc};

    let tmdb = MockServer::start().await;
    let fx = Fixture::new(&tmdb).await;
    let movie = fx.add_matrix(&[fx.hd_profile_id]).await;
    let movie_id = movie["id"].as_i64().unwrap();

    let server = MockServer::start().await;
    mount_torznab(
        &server,
        "capped-key",
        torznab_feed(&[MockItem {
            title: "The.Matrix.1999.1080p.BluRay.x264-OK",
            guid: "ok-1",
            size: 8000 * MIB,
            seeders: 30,
            peers: 35,
            download_url: Some("http://healthy.test/dl/1"),
            magnet_url: None,
            info_hash: None,
            pub_date: None,
        }]),
    )
    .await;
    let indexer_id = fx
        .add_indexer(json!({
            "name": "Capped",
            "url": server.uri(),
            "apiKey": "capped-key",
            "queryLimit": 1,
            "queryLimitPeriod": "hour",
        }))
        .await;

    // The first search uses the one query of the hour.
    let reply = search_movies(&fx, movie_id).await;
    assert_eq!(reply["indexerErrors"], json!([]), "{reply}");
    assert_eq!(reply["releases"].as_array().unwrap().len(), 1);

    let (status, indexer) = fx
        .app
        .owner(Method::GET, &format!("/api/v1/indexers/{indexer_id}"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{indexer}");
    assert_eq!(indexer["queryLimit"], 1);
    assert_eq!(indexer["queryLimitPeriod"], "hour");
    assert_eq!(indexer["consecutiveFailures"], 0);

    // The second search is skipped without a request and is not a failure.
    let requests = server.received_requests().await.unwrap().len();
    let reply = search_movies(&fx, movie_id).await;
    assert_eq!(reply["releases"], json!([]));
    let errors = reply["indexerErrors"].as_array().unwrap();
    assert_eq!(errors.len(), 1, "{reply}");
    assert_eq!(errors[0]["indexerId"], indexer_id);
    assert!(
        errors[0]["message"]
            .as_str()
            .unwrap()
            .contains("Query limit reached (1 per hour)"),
        "{reply}"
    );
    assert!(errors[0]["backoffUntil"].is_null(), "{reply}");
    assert!(errors[0]["consecutiveFailures"].is_null(), "{reply}");
    let available_again = errors[0]["availableAgain"].as_str().unwrap();
    let resets = DateTime::parse_from_rfc3339(available_again)
        .unwrap()
        .with_timezone(&Utc);
    assert!(resets > Utc::now(), "{available_again}");
    assert!(resets <= Utc::now() + chrono::Duration::hours(1));
    assert_eq!(server.received_requests().await.unwrap().len(), requests);

    let (status, indexer) = fx
        .app
        .owner(Method::GET, &format!("/api/v1/indexers/{indexer_id}"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{indexer}");
    assert_eq!(indexer["consecutiveFailures"], 0);
    assert!(indexer["backoffUntil"].is_null(), "{indexer}");
}

#[tokio::test]
async fn simultaneous_searches_cannot_both_pass_a_query_limit() {
    let tmdb = MockServer::start().await;
    let fx = Fixture::new(&tmdb).await;
    let movie = fx.add_matrix(&[fx.hd_profile_id]).await;
    let movie_id = movie["id"].as_i64().unwrap();

    let server = MockServer::start().await;
    mount_torznab(&server, "once-key", torznab_feed(&[])).await;
    fx.add_indexer(json!({
        "name": "Once",
        "url": server.uri(),
        "apiKey": "once-key",
        "queryLimit": 1,
        "queryLimitPeriod": "day",
    }))
    .await;

    let path = format!("/api/v1/movies/{movie_id}/releases");
    let (first, second) = tokio::join!(
        fx.app.owner(Method::GET, &path, None),
        fx.app.owner(Method::GET, &path, None),
    );
    assert_eq!(first.0, StatusCode::OK, "{}", first.1);
    assert_eq!(second.0, StatusCode::OK, "{}", second.1);
    let errors = |reply: &Value| reply["indexerErrors"].as_array().unwrap().len();
    assert_eq!(errors(&first.1) + errors(&second.1), 1, "one is skipped");
    let skipped = if errors(&first.1) == 1 {
        &first.1
    } else {
        &second.1
    };
    assert!(
        skipped["indexerErrors"][0]["availableAgain"].is_string(),
        "{skipped}"
    );
    let searches = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|request| {
            request
                .url
                .query_pairs()
                .any(|(key, value)| key == "t" && value == "movie")
        })
        .count();
    assert_eq!(searches, 1, "only one search reached the indexer");
}

#[tokio::test]
async fn the_minimum_delay_floors_a_short_retry_after() {
    use chrono::{DateTime, Utc};

    let tmdb = MockServer::start().await;
    let fx = Fixture::new(&tmdb).await;
    let movie = fx.add_matrix(&[fx.hd_profile_id]).await;
    let movie_id = movie["id"].as_i64().unwrap();

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "0"))
        .expect(1)
        .mount(&server)
        .await;
    let indexer_id = fx
        .add_indexer(json!({
            "name": "Gentle",
            "url": server.uri(),
            "apiKey": "gentle-key",
            "minimumDelaySeconds": 3600,
        }))
        .await;

    let (status, reply) = fx
        .app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{movie_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let error = &reply["indexerErrors"][0];
    assert_eq!(error["indexerId"], indexer_id);
    assert_eq!(error["consecutiveFailures"], 1);
    // Retry-After said 0 s, but the configured floor holds it for an hour.
    let until = DateTime::parse_from_rfc3339(error["backoffUntil"].as_str().unwrap())
        .unwrap()
        .with_timezone(&Utc);
    assert!(
        until >= Utc::now() + chrono::Duration::seconds(3500),
        "{until}"
    );
    assert!(
        until <= Utc::now() + chrono::Duration::seconds(3601),
        "{until}"
    );
}

#[tokio::test]
async fn a_configured_minimum_delay_spaces_the_caps_and_search_calls() {
    let tmdb = MockServer::start().await;
    let fx = Fixture::new(&tmdb).await;
    let movie = fx.add_matrix(&[fx.hd_profile_id]).await;
    let movie_id = movie["id"].as_i64().unwrap();

    let server = MockServer::start().await;
    mount_torznab(&server, "spaced-key", torznab_feed(&[])).await;
    fx.add_indexer(json!({
        "name": "Spaced",
        "url": server.uri(),
        "apiKey": "spaced-key",
        "minimumDelaySeconds": 1,
    }))
    .await;

    let started = Instant::now();
    let reply = search_movies(&fx, movie_id).await;
    assert_eq!(reply["indexerErrors"], json!([]), "{reply}");
    // The caps call is followed by the movie search on the same indexer, so
    // the configured one-second minimum delay holds the second call back.
    assert!(
        started.elapsed() >= Duration::from_millis(900),
        "{:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn a_5xx_indexer_is_backed_off() {
    let tmdb = MockServer::start().await;
    let fx = Fixture::new(&tmdb).await;
    let movie = fx.add_matrix(&[fx.hd_profile_id]).await;
    let movie_id = movie["id"].as_i64().unwrap();

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(503))
        .expect(1)
        .mount(&server)
        .await;
    let indexer_id = fx
        .add_indexer(json!({
            "name": "Broken",
            "url": server.uri(),
            "apiKey": "broken-key",
        }))
        .await;

    let reply = search_movies(&fx, movie_id).await;
    assert_eq!(reply["releases"], json!([]));
    let errors = reply["indexerErrors"].as_array().unwrap();
    assert_eq!(errors.len(), 1, "{reply}");
    assert_eq!(errors[0]["indexerId"], indexer_id);
    assert_eq!(errors[0]["consecutiveFailures"], 1);
    assert!(
        !errors[0]["backoffUntil"].as_str().unwrap().is_empty(),
        "{reply}"
    );
    server.verify().await;
}

#[tokio::test]
async fn an_imported_file_scores_the_same_as_the_release_it_came_from() {
    let tmdb = MockServer::start().await;
    let fx = Fixture::new(&tmdb).await;
    let now = db::now();
    let group = custom_formats::ActiveModel {
        name: Set("SPARKS".into()),
        include_when_renaming: Set(false),
        specifications: Set(json!([{
            "name": "SPARKS",
            "implementation": "ReleaseGroupSpecification",
            "negate": false,
            "required": true,
            "fields": [{ "name": "value", "value": "^SPARKS$" }]
        }])),
        trash_id: Set(None),
        trash_synced: Set(false),
        created_at: Set(now.clone()),
        updated_at: Set(now.clone()),
        ..Default::default()
    }
    .insert(&fx.app.state.db)
    .await
    .unwrap();
    let (status, profile) = fx
        .app
        .owner(
            Method::POST,
            "/api/v1/quality-profiles",
            Some(json!({
                "name": "Group Cutoff",
                "upgradeAllowed": true,
                "cutoff": 7,
                "minFormatScore": 0,
                "cutoffFormatScore": 200,
                "minUpgradeFormatScore": 100,
                "formatScores": [{ "customFormatId": group.id, "score": 100 }],
                "items": [{ "type": "quality", "qualityId": 7, "allowed": true }]
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{profile}");
    let profile_id = profile["id"].as_i64().unwrap();
    let movie = fx.add_matrix(&[profile_id]).await;
    let movie_id = movie["id"].as_i64().unwrap();
    let movie_profile_id = movie["profiles"][0]["id"].as_i64().unwrap();

    db::settings::set_bool(&fx.app.state.db, "naming.rename_movies", true)
        .await
        .unwrap();
    let release_title = "The.Matrix.1999.1080p.BluRay.x264-SPARKS";
    let source_dir = tempfile::tempdir().unwrap();
    let source = source_dir.path().join(format!("{release_title}.mkv"));
    std::fs::write(&source, b"movie").unwrap();
    let download = db::downloads::create(
        &fx.app.state.db,
        db::downloads::NewDownload {
            movie_id: movie_id as i32,
            movie_profile_id: Some(movie_profile_id as i32),
            indexer_id: None,
            download_client_id: None,
            client_download_id: "group-score".into(),
            release_title: release_title.into(),
            quality_id: 7,
            custom_format_score: 100,
            size: 8000 * MIB as i64,
            state: "completed".into(),
        },
    )
    .await
    .unwrap();
    db::downloads::set_content_path(&fx.app.state.db, download.id, &source.to_string_lossy())
        .await
        .unwrap();
    api::importer::import_one(&fx.app.state, download.id)
        .await
        .unwrap();

    let files = db::movies::files_of(&fx.app.state.db, movie_id as i32)
        .await
        .unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].release_group.as_deref(), Some("SPARKS"));

    let server = MockServer::start().await;
    mount_torznab(
        &server,
        "key",
        torznab_feed(&[MockItem {
            title: release_title,
            guid: "same-release",
            size: 8000 * MIB,
            seeders: 10,
            peers: 12,
            download_url: Some("http://idx.test/same"),
            magnet_url: None,
            info_hash: None,
            pub_date: None,
        }]),
    )
    .await;
    fx.add_indexer(json!({
        "name": "Idx",
        "url": server.uri(),
        "apiKey": "key",
    }))
    .await;

    let (status, reply) = fx
        .app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{movie_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let release = &reply["releases"][0];
    assert_eq!(release["score"]["customFormatScore"], 100, "{reply}");
    assert_eq!(release["accepted"], false, "{reply}");
    assert_eq!(release["rejections"][0]["code"], "not_an_upgrade");
}

async fn add_freeleech_format_and_profile(fx: &Fixture, name: &str) -> i64 {
    let now = db::now();
    let format = custom_formats::ActiveModel {
        name: Set("FreeLeech".into()),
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
        created_at: Set(now.clone()),
        updated_at: Set(now.clone()),
        ..Default::default()
    }
    .insert(&fx.app.state.db)
    .await
    .unwrap();
    let (status, profile) = fx
        .app
        .owner(
            Method::POST,
            "/api/v1/quality-profiles",
            Some(json!({
                "name": name,
                "upgradeAllowed": true,
                "cutoff": 7,
                "minFormatScore": 0,
                "cutoffFormatScore": 200,
                "minUpgradeFormatScore": 100,
                "formatScores": [
                    { "customFormatId": format.id, "score": 100 }
                ],
                "items": [
                    { "type": "quality", "qualityId": 3, "allowed": true },
                    { "type": "quality", "qualityId": 7, "allowed": true }
                ]
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{profile}");
    profile["id"].as_i64().unwrap()
}

fn flagged_movie_feed(title: &str, guid: &str) -> String {
    let size = 8000 * MIB;
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
  <channel>
    <item>
      <title>{title}</title>
      <guid>{guid}</guid>
      <size>{size}</size>
      <enclosure url="http://idx.test/{guid}" length="{size}" type="application/x-bittorrent" />
      <torznab:attr name="seeders" value="100" />
      <torznab:attr name="downloadvolumefactor" value="0" />
      <torznab:attr name="uploadvolumefactor" value="1" />
    </item>
  </channel>
</rss>
"#
    )
}

#[tokio::test]
async fn an_imported_movie_file_keeps_its_flags_and_the_same_flagged_release_is_not_an_upgrade() {
    let tmdb = MockServer::start().await;
    let fx = Fixture::new(&tmdb).await;
    let profile_id = add_freeleech_format_and_profile(&fx, "Flagged Movie").await;
    let movie = fx.add_matrix(&[profile_id]).await;
    let movie_id = movie["id"].as_i64().unwrap() as i32;
    let movie_profile_id = movie["profiles"][0]["id"].as_i64().unwrap() as i32;
    let release_title = "The.Matrix.1999.1080p.BluRay.x264-FREE";

    let source_dir = tempfile::tempdir().unwrap();
    let source = source_dir.path().join(format!("{release_title}.mkv"));
    std::fs::write(&source, b"movie").unwrap();
    let download = db::downloads::create_with_indexer_flags(
        &fx.app.state.db,
        db::downloads::NewDownload {
            movie_id,
            movie_profile_id: Some(movie_profile_id),
            indexer_id: None,
            download_client_id: None,
            client_download_id: "flagged-movie-file".into(),
            release_title: release_title.into(),
            quality_id: 7,
            custom_format_score: 100,
            size: 8000 * MIB as i64,
            state: "completed".into(),
        },
        &[1],
    )
    .await
    .unwrap();
    assert_eq!(download.indexer_flags, Some(json!([1])));
    db::downloads::set_content_path(&fx.app.state.db, download.id, &source.to_string_lossy())
        .await
        .unwrap();
    api::importer::import_one(&fx.app.state, download.id)
        .await
        .unwrap();

    let files = db::movies::files_of(&fx.app.state.db, movie_id)
        .await
        .unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].indexer_flags, Some(json!([1])));

    let server = MockServer::start().await;
    mount_torznab(
        &server,
        "flag-key",
        flagged_movie_feed(release_title, "same-flagged-release"),
    )
    .await;
    fx.add_indexer(json!({
        "name": "FlagIdx",
        "url": server.uri(),
        "apiKey": "flag-key",
    }))
    .await;

    let (status, reply) = fx
        .app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{movie_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let release = &reply["releases"][0];
    assert_eq!(release["score"]["customFormatScore"], 100, "{reply}");
    assert_eq!(release["accepted"], false, "{reply}");
    assert_eq!(release["rejections"][0]["code"], "not_an_upgrade");
}

#[tokio::test]
async fn a_movie_file_without_stored_flags_ignores_indexer_flag_conditions() {
    let tmdb = MockServer::start().await;
    let fx = Fixture::new(&tmdb).await;
    let profile_id = add_freeleech_format_and_profile(&fx, "Unknown Flags Movie").await;
    let movie = fx.add_matrix(&[profile_id]).await;
    let movie_id = movie["id"].as_i64().unwrap() as i32;
    let movie_profile_id = movie["profiles"][0]["id"].as_i64().unwrap() as i32;
    let release_title = "The.Matrix.1999.1080p.BluRay.x264-FREE";
    movie_files::ActiveModel {
        movie_id: Set(movie_id),
        relative_path: Set(format!("{release_title}.mkv")),
        size: Set(8000 * MIB as i64),
        quality_id: Set(7),
        release_group: Set(Some("FREE".into())),
        scene_name: Set(Some(release_title.into())),
        movie_profile_id: Set(Some(movie_profile_id)),
        added_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&fx.app.state.db)
    .await
    .unwrap();

    let server = MockServer::start().await;
    mount_torznab(
        &server,
        "flag-key",
        flagged_movie_feed(release_title, "unknown-file-flag-release"),
    )
    .await;
    fx.add_indexer(json!({
        "name": "FlagIdx",
        "url": server.uri(),
        "apiKey": "flag-key",
    }))
    .await;

    let (status, reply) = fx
        .app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{movie_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let release = &reply["releases"][0];
    assert_eq!(release["score"]["customFormatScore"], 0, "{reply}");
    assert_eq!(release["customFormats"], json!([]), "{reply}");
    assert_eq!(release["accepted"], false, "{reply}");
    assert_eq!(release["rejections"][0]["code"], "not_an_upgrade");
}

#[tokio::test]
async fn interactive_search_respects_the_interactive_switch_only() {
    let tmdb = MockServer::start().await;
    let fx = Fixture::new(&tmdb).await;
    let movie = fx.add_matrix(&[fx.hd_profile_id]).await;
    let movie_id = movie["id"].as_i64().unwrap();

    let off = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&off)
        .await;
    let on = MockServer::start().await;
    let feed = torznab_feed(&[MockItem {
        title: "The.Matrix.1999.1080p.BluRay.x264-MANUAL",
        guid: "manual-bluray",
        size: 10_000 * MIB,
        seeders: 50,
        peers: 60,
        download_url: Some("http://manual.test/dl/bluray"),
        magnet_url: None,
        info_hash: None,
        pub_date: None,
    }]);
    mount_torznab(&on, "manual-key", feed).await;

    fx.add_indexer(json!({
        "name": "Interactive off",
        "url": off.uri(),
        "apiKey": "off-key",
        "categories": [2000],
        "enableAutomaticSearch": true,
        "enableInteractiveSearch": false,
    }))
    .await;
    let on_id = fx
        .add_indexer(json!({
            "name": "Interactive on",
            "url": on.uri(),
            "apiKey": "manual-key",
            "categories": [2000],
            "enableAutomaticSearch": false,
            "enableInteractiveSearch": true,
        }))
        .await;

    let (status, reply) = fx
        .app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{movie_id}/releases"),
            None,
        )
        .await;

    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["indexerErrors"], json!([]));
    let releases = reply["releases"].as_array().unwrap();
    assert_eq!(releases.len(), 1, "{reply}");
    assert_eq!(releases[0]["indexerId"], on_id);
    assert!(
        off.received_requests().await.unwrap_or_default().is_empty(),
        "an indexer with interactive search off must receive no manual search request"
    );
    off.verify().await;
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
async fn two_movie_searches_share_one_caps_request_per_indexer() {
    let tmdb = MockServer::start().await;
    let fx = Fixture::new(&tmdb).await;
    let movie = fx.add_matrix(&[fx.hd_profile_id]).await;
    let movie_id = movie["id"].as_i64().unwrap();
    let (torrent_server, usenet_server) =
        mixed_indexers(&fx, NZBGEEK_CAPS, RECENT_USENET_DATE).await;

    for _ in 0..2 {
        let releases = search_releases(&fx, movie_id).await;
        assert_eq!(releases.len(), 2);
    }
    assert_eq!(caps_requests(&torrent_server).await, 1);
    assert_eq!(caps_requests(&usenet_server).await, 1);
}

#[tokio::test]
async fn indexer_test_reads_fresh_caps_and_drops_the_cached_entry() {
    let tmdb = MockServer::start().await;
    let fx = Fixture::new(&tmdb).await;
    let movie = fx.add_matrix(&[fx.hd_profile_id]).await;
    let movie_id = movie["id"].as_i64().unwrap();

    let server = MockServer::start().await;
    let refreshed = JACKETT_CAPS.replace(
        r#"<tv-search available="yes""#,
        r#"<tv-search available="no""#,
    );
    assert_ne!(refreshed, JACKETT_CAPS);
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .respond_with(xml(JACKETT_CAPS))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .respond_with(xml(&refreshed))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("t", "movie"))
        .and(query_param("imdbid", "0133093"))
        .respond_with(xml(&torznab_feed(&[])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("t", "movie"))
        .and(query_param("limit", "1"))
        .respond_with(xml(&torznab_feed(&[])))
        .mount(&server)
        .await;
    let indexer_id = fx
        .add_indexer(json!({
            "name": "FreshCaps",
            "url": server.uri(),
            "apiKey": "fresh-key",
        }))
        .await;

    let reply = search_movies(&fx, movie_id).await;
    assert_eq!(reply["indexerErrors"], json!([]), "{reply}");
    assert_eq!(caps_requests(&server).await, 1);

    let (status, tested) = fx
        .app
        .owner(
            Method::POST,
            &format!("/api/v1/indexers/{indexer_id}/test"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{tested}");
    assert_eq!(
        tested["tvSearch"], false,
        "the test read the fresh caps instead of the cached answer: {tested}"
    );
    assert_eq!(caps_requests(&server).await, 2);

    let reply = search_movies(&fx, movie_id).await;
    assert_eq!(reply["indexerErrors"], json!([]), "{reply}");
    assert_eq!(
        caps_requests(&server).await,
        3,
        "the indexer test drops the cached caps"
    );
}

#[tokio::test]
async fn editing_the_indexer_url_or_key_reads_caps_again() {
    let tmdb = MockServer::start().await;
    let fx = Fixture::new(&tmdb).await;
    let movie = fx.add_matrix(&[fx.hd_profile_id]).await;
    let movie_id = movie["id"].as_i64().unwrap();
    let first_server = MockServer::start().await;
    let second_server = MockServer::start().await;
    for server in [&first_server, &second_server] {
        Mock::given(method("GET"))
            .and(query_param("t", "caps"))
            .respond_with(xml(JACKETT_CAPS))
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(query_param("t", "movie"))
            .respond_with(xml(&torznab_feed(&[])))
            .mount(server)
            .await;
    }
    let indexer_id = fx
        .add_indexer(json!({
            "name": "Moving",
            "url": first_server.uri(),
            "apiKey": "first-key",
        }))
        .await;

    let reply = search_movies(&fx, movie_id).await;
    assert_eq!(reply["indexerErrors"], json!([]), "{reply}");
    assert_eq!(caps_requests(&first_server).await, 1);
    assert_eq!(caps_requests(&second_server).await, 0);

    let (status, patched) = fx
        .app
        .owner(
            Method::PATCH,
            &format!("/api/v1/indexers/{indexer_id}"),
            Some(json!({ "url": second_server.uri() })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{patched}");
    let reply = search_movies(&fx, movie_id).await;
    assert_eq!(reply["indexerErrors"], json!([]), "{reply}");
    assert_eq!(caps_requests(&first_server).await, 1);
    assert_eq!(caps_requests(&second_server).await, 1);

    let (status, patched) = fx
        .app
        .owner(
            Method::PATCH,
            &format!("/api/v1/indexers/{indexer_id}"),
            Some(json!({ "apiKey": "rotated-key" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{patched}");
    let reply = search_movies(&fx, movie_id).await;
    assert_eq!(reply["indexerErrors"], json!([]), "{reply}");
    assert_eq!(caps_requests(&second_server).await, 2);
}

#[tokio::test]
async fn changing_the_indexer_kind_reads_caps_again() {
    let tmdb = MockServer::start().await;
    let fx = Fixture::new(&tmdb).await;
    let movie = fx.add_matrix(&[fx.hd_profile_id]).await;
    let movie_id = movie["id"].as_i64().unwrap();

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .respond_with(xml(JACKETT_CAPS))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .respond_with(xml(NZBGEEK_CAPS))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("t", "movie"))
        .and(query_param("imdbid", "0133093"))
        .respond_with(xml(&torznab_feed(&[])))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("t", "movie"))
        .and(query_param("imdbid", "0133093"))
        .respond_with(xml(&nzb_feed(RECENT_USENET_DATE)))
        .mount(&server)
        .await;
    let indexer_id = fx
        .add_indexer(json!({
            "name": "Switching",
            "url": server.uri(),
            "apiKey": "switch-key",
        }))
        .await;

    let reply = search_movies(&fx, movie_id).await;
    assert_eq!(reply["indexerErrors"], json!([]), "{reply}");
    assert_eq!(caps_requests(&server).await, 1);

    let mut row: indexers::ActiveModel = indexers::Entity::find_by_id(indexer_id as i32)
        .one(&fx.app.state.db)
        .await
        .unwrap()
        .unwrap()
        .into();
    row.kind = Set("newznab".into());
    row.update(&fx.app.state.db).await.unwrap();

    let reply = search_movies(&fx, movie_id).await;
    assert_eq!(reply["indexerErrors"], json!([]), "{reply}");
    assert_eq!(
        reply["releases"][0]["protocol"], "usenet",
        "the search used the new kind's caps and feed: {reply}"
    );
    assert_eq!(caps_requests(&server).await, 2);
}

#[tokio::test]
async fn a_failed_caps_request_is_not_cached() {
    let tmdb = MockServer::start().await;
    let fx = Fixture::new(&tmdb).await;
    let movie = fx.add_matrix(&[fx.hd_profile_id]).await;
    let movie_id = movie["id"].as_i64().unwrap();

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .respond_with(ResponseTemplate::new(401))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .respond_with(xml(JACKETT_CAPS))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("t", "movie"))
        .respond_with(xml(&torznab_feed(&[MockItem {
            title: "The.Matrix.1999.1080p.BluRay.x264-OK",
            guid: "ok-after-caps-failure",
            size: 8000 * MIB,
            seeders: 30,
            peers: 40,
            download_url: Some("http://indexer.test/dl/ok"),
            magnet_url: None,
            info_hash: None,
            pub_date: None,
        }])))
        .mount(&server)
        .await;
    fx.add_indexer(json!({
        "name": "Flaky",
        "url": server.uri(),
        "apiKey": "flaky-key",
    }))
    .await;

    let reply = search_movies(&fx, movie_id).await;
    assert_eq!(reply["releases"], json!([]));
    let errors = reply["indexerErrors"].as_array().unwrap();
    assert_eq!(errors.len(), 1, "{reply}");
    assert!(
        errors[0]["message"]
            .as_str()
            .unwrap()
            .contains("refused the API key"),
        "{reply}"
    );
    assert_eq!(caps_requests(&server).await, 1);

    let reply = search_movies(&fx, movie_id).await;
    assert_eq!(reply["indexerErrors"], json!([]), "{reply}");
    assert_eq!(reply["releases"].as_array().unwrap().len(), 1, "{reply}");
    assert_eq!(
        caps_requests(&server).await,
        2,
        "the failed caps answer is not cached"
    );
}

#[tokio::test]
async fn deleting_an_indexer_drops_its_cached_caps() {
    let tmdb = MockServer::start().await;
    let fx = Fixture::new(&tmdb).await;
    let movie = fx.add_matrix(&[fx.hd_profile_id]).await;
    let movie_id = movie["id"].as_i64().unwrap();

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .respond_with(xml(JACKETT_CAPS))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("t", "movie"))
        .respond_with(xml(&torznab_feed(&[])))
        .mount(&server)
        .await;
    let indexer_id = fx
        .add_indexer(json!({
            "name": "Deletable",
            "url": server.uri(),
            "apiKey": "delete-key",
        }))
        .await;

    let reply = search_movies(&fx, movie_id).await;
    assert_eq!(reply["indexerErrors"], json!([]), "{reply}");
    assert_eq!(caps_requests(&server).await, 1);

    let stored = db::indexers::find(&fx.app.state.db, indexer_id as i32)
        .await
        .unwrap()
        .unwrap()
        .model;
    let (status, reply) = fx
        .app
        .owner(
            Method::DELETE,
            &format!("/api/v1/indexers/{indexer_id}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");

    // Restore the same row id and identity. A cached entry that survived the
    // delete would answer the next search without a caps request.
    let mut restored: indexers::ActiveModel = stored.into();
    restored.id = Set(indexer_id as i32);
    restored.insert(&fx.app.state.db).await.unwrap();

    let reply = search_movies(&fx, movie_id).await;
    assert_eq!(reply["indexerErrors"], json!([]), "{reply}");
    assert_eq!(
        caps_requests(&server).await,
        2,
        "deleting an indexer must drop its cached caps"
    );
}

#[tokio::test]
async fn a_failed_indexer_test_still_drops_the_cached_caps() {
    let tmdb = MockServer::start().await;
    let fx = Fixture::new(&tmdb).await;
    let movie = fx.add_matrix(&[fx.hd_profile_id]).await;
    let movie_id = movie["id"].as_i64().unwrap();

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .respond_with(xml(JACKETT_CAPS))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .respond_with(ResponseTemplate::new(401))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .respond_with(xml(JACKETT_CAPS))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("t", "movie"))
        .respond_with(xml(&torznab_feed(&[])))
        .mount(&server)
        .await;
    let indexer_id = fx
        .add_indexer(json!({
            "name": "FailingTest",
            "url": server.uri(),
            "apiKey": "fail-key",
        }))
        .await;

    let reply = search_movies(&fx, movie_id).await;
    assert_eq!(reply["indexerErrors"], json!([]), "{reply}");
    assert_eq!(caps_requests(&server).await, 1);

    let (status, reply) = fx
        .app
        .owner(
            Method::POST,
            &format!("/api/v1/indexers/{indexer_id}/test"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{reply}");
    assert_eq!(reply["code"], "indexer_api_key_rejected", "{reply}");
    assert_eq!(caps_requests(&server).await, 2);

    let reply = search_movies(&fx, movie_id).await;
    assert_eq!(reply["indexerErrors"], json!([]), "{reply}");
    assert_eq!(
        caps_requests(&server).await,
        3,
        "a failed indexer test must still drop the cached caps"
    );
}

#[tokio::test]
async fn a_failed_newznab_caps_request_is_not_cached() {
    let tmdb = MockServer::start().await;
    let fx = Fixture::new(&tmdb).await;
    let movie = fx.add_matrix(&[fx.hd_profile_id]).await;
    let movie_id = movie["id"].as_i64().unwrap();

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .respond_with(ResponseTemplate::new(401))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .respond_with(xml(NZBGEEK_CAPS))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("t", "movie"))
        .and(query_param("imdbid", "0133093"))
        .and(query_param("apikey", "nzb-key"))
        .respond_with(xml(&nzb_feed(RECENT_USENET_DATE)))
        .mount(&server)
        .await;
    fx.add_indexer(json!({
        "name": "FlakyGeek",
        "kind": "newznab",
        "url": server.uri(),
        "apiKey": "nzb-key",
    }))
    .await;

    let reply = search_movies(&fx, movie_id).await;
    assert_eq!(reply["releases"], json!([]));
    let errors = reply["indexerErrors"].as_array().unwrap();
    assert_eq!(errors.len(), 1, "{reply}");
    assert!(
        errors[0]["message"]
            .as_str()
            .unwrap()
            .contains("refused the API key"),
        "{reply}"
    );
    assert_eq!(caps_requests(&server).await, 1);

    let reply = search_movies(&fx, movie_id).await;
    assert_eq!(reply["indexerErrors"], json!([]), "{reply}");
    assert_eq!(reply["releases"].as_array().unwrap().len(), 1, "{reply}");
    assert_eq!(
        caps_requests(&server).await,
        2,
        "the failed newznab caps answer is not cached"
    );
}

#[tokio::test]
async fn editing_a_newznab_indexer_url_or_key_reads_caps_again() {
    let tmdb = MockServer::start().await;
    let fx = Fixture::new(&tmdb).await;
    let movie = fx.add_matrix(&[fx.hd_profile_id]).await;
    let movie_id = movie["id"].as_i64().unwrap();

    let first_server = MockServer::start().await;
    let second_server = MockServer::start().await;
    for server in [&first_server, &second_server] {
        Mock::given(method("GET"))
            .and(query_param("t", "caps"))
            .and(query_param("apikey", "nzb-key"))
            .respond_with(xml(NZBGEEK_CAPS))
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(query_param("t", "movie"))
            .and(query_param("imdbid", "0133093"))
            .and(query_param("apikey", "nzb-key"))
            .respond_with(xml(&nzb_feed(RECENT_USENET_DATE)))
            .mount(server)
            .await;
    }
    let indexer_id = fx
        .add_indexer(json!({
            "name": "MovingGeek",
            "kind": "newznab",
            "url": first_server.uri(),
            "apiKey": "nzb-key",
        }))
        .await;

    let reply = search_movies(&fx, movie_id).await;
    assert_eq!(reply["indexerErrors"], json!([]), "{reply}");
    assert_eq!(caps_requests(&first_server).await, 1);
    assert_eq!(caps_requests(&second_server).await, 0);

    let (status, patched) = fx
        .app
        .owner(
            Method::PATCH,
            &format!("/api/v1/indexers/{indexer_id}"),
            Some(json!({ "url": second_server.uri() })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{patched}");
    let reply = search_movies(&fx, movie_id).await;
    assert_eq!(reply["indexerErrors"], json!([]), "{reply}");
    assert_eq!(caps_requests(&first_server).await, 1);
    assert_eq!(
        caps_requests(&second_server).await,
        1,
        "editing a newznab URL must read caps again"
    );
}

#[tokio::test]
async fn search_uses_profile_sizes_and_falls_back_to_the_shared_ones() {
    let tmdb = MockServer::start().await;
    let fx = Fixture::new(&tmdb).await;
    let movie = fx.add_matrix(&[fx.hd_profile_id]).await;
    let movie_id = movie["id"].as_i64().unwrap();
    let server = MockServer::start().await;
    mount_torznab(
        &server,
        "key",
        torznab_feed(&[MockItem {
            title: "The.Matrix.1999.1080p.BluRay.x264-SIZED",
            guid: "sized",
            size: 6000 * MIB,
            seeders: 20,
            peers: 25,
            download_url: Some("http://idx.test/sized"),
            magnet_url: None,
            info_hash: None,
            pub_date: None,
        }]),
    )
    .await;
    fx.add_indexer(json!({
        "name": "Sized",
        "url": server.uri(),
        "apiKey": "key",
    }))
    .await;

    // 6000 MiB over 136 minutes is 44.1 MiB/min, below this profile's 50.
    let (status, patched) = fx
        .app
        .owner(
            Method::PATCH,
            &format!("/api/v1/quality-profiles/{}", fx.hd_profile_id),
            Some(json!({
                "qualitySizes": [{
                    "qualityId": 7,
                    "minSize": 50.0,
                    "preferredSize": null,
                    "maxSize": null
                }]
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{patched}");
    let (status, reply) = fx
        .app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{movie_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["releases"][0]["accepted"], false, "{reply}");
    assert_eq!(
        reply["releases"][0]["rejections"][0]["code"], "size_too_small",
        "{reply}"
    );

    // Clearing the profile sizes returns to the shared definition, whose
    // minimum is 0 for Bluray-1080p.
    let (status, cleared) = fx
        .app
        .owner(
            Method::PATCH,
            &format!("/api/v1/quality-profiles/{}", fx.hd_profile_id),
            Some(json!({ "qualitySizes": null })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{cleared}");
    let (status, reply) = fx
        .app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{movie_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["releases"][0]["accepted"], true, "{reply}");
}

#[tokio::test]
async fn a_saved_public_definition_answers_a_movie_search() {
    let tmdb = MockServer::start().await;
    let fx = Fixture::new(&tmdb).await;
    let movie = fx.add_matrix(&[fx.hd_profile_id]).await;
    let movie_id = movie["id"].as_i64().unwrap();
    let tracker = MockServer::start().await;
    crate::definition_support::mount_tracker(
        &tracker,
        crate::definition_support::html_feed(
            "The.Matrix.1999.1080p.BluRay.x264-ALPHA",
            "1",
            "10 GB",
            "50",
            "2026-11-22T18:30:00Z",
        ),
    )
    .await;
    crate::definition_support::store_definition(
        &fx.app.state,
        "tracker",
        crate::definition_support::DEFINITION,
    )
    .await;
    crate::definition_support::add_indexer(
        &fx.app.state,
        "Public Tracker",
        "tracker",
        &tracker,
        json!([2000]),
        json!([5000]),
    )
    .await;

    let (status, reply) = fx
        .app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{movie_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["indexerErrors"], json!([]), "{reply}");
    let releases = reply["releases"].as_array().unwrap();
    assert!(
        releases.iter().any(|release| {
            release["indexerName"] == "Public Tracker"
                && release["title"] == "The.Matrix.1999.1080p.BluRay.x264-ALPHA"
                && release["accepted"].as_bool() == Some(true)
        }),
        "{reply}"
    );
}

#[tokio::test]
async fn a_cardigann_indexer_backs_off_after_a_5xx_answer() {
    let tmdb = MockServer::start().await;
    let fx = Fixture::new(&tmdb).await;
    let movie = fx.add_matrix(&[fx.hd_profile_id]).await;
    let movie_id = movie["id"].as_i64().unwrap();
    let tracker = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/search"))
        .respond_with(ResponseTemplate::new(503).set_body_string("down"))
        .expect(1)
        .mount(&tracker)
        .await;
    crate::definition_support::store_definition(
        &fx.app.state,
        "tracker",
        crate::definition_support::DEFINITION,
    )
    .await;
    let indexer_id = crate::definition_support::add_indexer(
        &fx.app.state,
        "Public Tracker",
        "tracker",
        &tracker,
        json!([2000]),
        json!([5000]),
    )
    .await;

    let (status, reply) = fx
        .app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{movie_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let errors = reply["indexerErrors"].as_array().unwrap();
    assert_eq!(errors.len(), 1, "{reply}");
    assert_eq!(errors[0]["indexerId"], indexer_id);
    assert!(errors[0]["backoffUntil"].is_string(), "{reply}");
    let stored = db::indexers::find(&fx.app.state.db, indexer_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.model.consecutive_failures, 1);

    // A second search while backed off makes no request.
    let (status, second) = fx
        .app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{movie_id}/releases"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(tracker.received_requests().await.unwrap().len(), 1);
}
