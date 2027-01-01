//! Prowlarr-compatible Torznab and Newznab feeds (issue #731).

use std::time::{Duration, Instant};

use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, Set};
use db::indexer_history::Filter;
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;
use tracing_subscriber::layer::SubscriberExt;
use unseenarr_core::{newznab, torznab};
use url::form_urlencoded;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const HOST: &str = "unseenarr.test";
const ORIGIN: &str = "http://unseenarr.test";
const PASSWORD: &str = "correct horse";
const UPSTREAM_KEY: &str = "upstream-indexer-key";
const TRACKER_KEY: &str = "tracker-passkey-secret";
const HASH: &str = "aaaabbbbccccddddeeeeffff0000111122223333";
const JACKETT_CAPS: &str = include_str!("../../../fixtures/torznab/jackett_caps.xml");
const NZBGEEK_CAPS: &str = include_str!("../../../fixtures/newznab/nzbgeek_caps.xml");

struct App {
    router: Router,
    state: AppState,
    owner: String,
    _dir: TempDir,
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Reply {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

impl App {
    async fn new() -> Self {
        Self::new_with_secret("test secret").await
    }

    async fn new_with_secret(secret: &str) -> Self {
        let (db, dir) = db::testing::temp_db().await;
        let state = AppState::new(db, secret, None).await.unwrap();
        let mut app = Self {
            router: router(state.clone()),
            state,
            owner: String::new(),
            _dir: dir,
        };
        let body = json!({ "name": "Owner", "email": "owner@example.com", "password": PASSWORD });
        let (status, cookie, reply) = app
            .send_session(Method::POST, "/api/v1/setup", None, Some(body))
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
        app.owner = cookie.unwrap();
        app
    }

    async fn send_session(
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
        let (status, _, reply) = self
            .send_session(method, path, Some(&self.owner), body)
            .await;
        (status, reply)
    }

    async fn create_key(&self, permissions: &[&str]) -> String {
        let (status, reply) = self
            .owner(
                Method::POST,
                "/api/v1/me/api-keys",
                Some(json!({ "name": "Feed", "permissions": permissions })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
        reply["key"].as_str().unwrap().to_owned()
    }

    async fn add_indexer(&self, name: &str, kind: &str, url: &str, categories: Value) -> i32 {
        let (status, reply) = self
            .owner(
                Method::POST,
                "/api/v1/indexers",
                Some(json!({
                    "name": name,
                    "kind": kind,
                    "url": url,
                    "apiKey": UPSTREAM_KEY,
                    "categories": categories,
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
        i32::try_from(reply["id"].as_i64().unwrap()).unwrap()
    }

    async fn patch_indexer(&self, id: i32, body: Value) {
        let (status, reply) = self
            .owner(Method::PATCH, &format!("/api/v1/indexers/{id}"), Some(body))
            .await;
        assert_eq!(status, StatusCode::OK, "{reply}");
    }

    async fn get(&self, path: &str, header_key: Option<&str>, ua: Option<&str>) -> Reply {
        self.get_extra(path, header_key, ua, &[]).await
    }

    async fn get_extra(
        &self,
        path: &str,
        header_key: Option<&str>,
        ua: Option<&str>,
        extra: &[(&str, &str)],
    ) -> Reply {
        let mut request = Request::builder()
            .method(Method::GET)
            .uri(path)
            .header(header::HOST, HOST)
            .header(header::ORIGIN, ORIGIN);
        if let Some(key) = header_key {
            request = request.header("x-api-key", key);
        }
        if let Some(ua) = ua {
            request = request.header(header::USER_AGENT, ua);
        }
        for (name, value) in extra {
            request = request.header(*name, *value);
        }
        let response = self
            .router
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let body = to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec();
        Reply {
            status,
            headers,
            body,
        }
    }

    async fn wait_for_rows(&self, expected: u64) -> Vec<db::entities::indexer_history::Model> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let (rows, total) =
                db::indexer_history::list_page(&self.state.db, &Filter::default(), 1, 100)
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
}

fn xml(body: &str) -> ResponseTemplate {
    ResponseTemplate::new(200)
        .insert_header("content-type", "application/xml")
        .set_body_string(body)
}

fn escape_attr(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
}

#[allow(clippy::too_many_arguments)]
fn torrent_feed(
    download_url: &str,
    magnet: &str,
    guid: &str,
    title: &str,
    category: u32,
) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
  <channel>
    <item>
      <title>{title}</title>
      <guid>{guid}</guid>
      <comments>{guid}</comments>
      <pubDate>Sun, 22 Nov 2026 18:30:00 +0000</pubDate>
      <link>{download_url}</link>
      <enclosure url="{download_url}" length="8589934592" type="application/x-bittorrent" />
      <torznab:attr name="category" value="{category}" />
      <torznab:attr name="size" value="8589934592" />
      <torznab:attr name="seeders" value="42" />
      <torznab:attr name="peers" value="45" />
      <torznab:attr name="infohash" value="{HASH}" />
      <torznab:attr name="magneturl" value="{magnet}" />
    </item>
  </channel>
</rss>"#,
        download_url = escape_attr(download_url),
        guid = escape_attr(guid),
        title = escape_attr(title),
        magnet = escape_attr(magnet),
    )
}

fn newznab_feed(download_url: &str, title: &str, category: u32) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:newznab="http://www.newznab.com/DTD/2010/feeds/attributes/">
  <channel>
    <item>
      <title>{title}</title>
      <guid>https://tracker.example/nzb/1?passkey={TRACKER_KEY}</guid>
      <pubDate>Sun, 22 Nov 2026 18:30:00 +0000</pubDate>
      <link>{download_url}</link>
      <enclosure url="{download_url}" length="2147483648" type="application/x-nzb" />
      <newznab:attr name="category" value="{category}" />
      <newznab:attr name="size" value="2147483648" />
      <newznab:attr name="grabs" value="7" />
      <newznab:attr name="files" value="32" />
      <newznab:attr name="group" value="alt.binaries.test" />
      <newznab:attr name="imdb" value="0133093" />
      <newznab:attr name="tmdbid" value="603" />
      <newznab:attr name="password" value="0" />
    </item>
  </channel>
</rss>"#,
        download_url = escape_attr(download_url),
        title = escape_attr(title),
    )
}

async fn mount_upstream(server: &MockServer, caps: &str, feed: &str) {
    Mock::given(method("GET"))
        .and(query_param("apikey", UPSTREAM_KEY))
        .and(query_param("t", "caps"))
        .respond_with(xml(caps))
        .mount(server)
        .await;
    for t in ["movie", "tvsearch", "search"] {
        Mock::given(method("GET"))
            .and(query_param("apikey", UPSTREAM_KEY))
            .and(query_param("t", t))
            .respond_with(xml(feed))
            .mount(server)
            .await;
    }
}

fn download_link(feed_xml: &str) -> String {
    let releases = torznab::parse_feed(feed_xml).expect("our feed parses as Torznab");
    releases[0].download_url.clone().expect("download link")
}

fn query_value(uri: &str, name: &str) -> Option<String> {
    let query = uri.split_once('?')?.1;
    form_urlencoded::parse(query.as_bytes())
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
}

fn replace_query(uri: &str, name: &str, replacement: &str) -> String {
    let (path, query) = uri.split_once('?').unwrap();
    let mut serializer = form_urlencoded::Serializer::new(String::new());
    for (key, value) in form_urlencoded::parse(query.as_bytes()) {
        if key == name {
            serializer.append_pair(&key, replacement);
        } else {
            serializer.append_pair(&key, &value);
        }
    }
    format!("{path}?{}", serializer.finish())
}

#[tokio::test]
async fn caps_search_and_download_match_prowlarr_and_hide_tracker_secrets() {
    let upstream = MockServer::start().await;
    let download_url = format!("{}/dl/file.torrent?passkey={TRACKER_KEY}", upstream.uri());
    let magnet = format!(
        "magnet:?xt=urn:btih:{HASH}&tr={}/announce?passkey={TRACKER_KEY}",
        upstream.uri()
    );
    let guid = format!("{}/torrent/1?passkey={TRACKER_KEY}", upstream.uri());
    let feed = torrent_feed(
        &download_url,
        &magnet,
        &guid,
        "The.Matrix.1999.1080p.BluRay.x264-GRP",
        2040,
    );
    mount_upstream(&upstream, JACKETT_CAPS, &feed).await;
    Mock::given(method("GET"))
        .and(path("/dl/file.torrent"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "application/x-bittorrent")
                .set_body_bytes(b"torrent-bytes".to_vec()),
        )
        .expect(1)
        .mount(&upstream)
        .await;

    let app = App::new().await;
    let indexer_id = app
        .add_indexer("Tracker", "torznab", &upstream.uri(), json!([2000, 5000]))
        .await;
    let key = app.create_key(&["search:run", "release:grab"]).await;

    let caps_reply = app
        .get(
            &format!("/prowlarr/{indexer_id}/api?t=caps&apikey={key}"),
            None,
            Some("Radarr/5.0"),
        )
        .await;
    assert_eq!(caps_reply.status, StatusCode::OK, "{}", caps_reply.text());
    assert!(caps_reply.text().contains("<caps>"));
    let caps = torznab::parse_caps(&caps_reply.text()).expect("caps parses");
    assert_eq!(caps, torznab::parse_caps(JACKETT_CAPS).unwrap());
    assert!(caps.search.is_some());
    assert!(caps.movie_search.is_some());
    assert!(caps.tv_search.is_some());
    assert!(caps.music_search.is_none());
    assert!(caps.book_search.is_none());
    assert_eq!(caps.limits_max, Some(100));
    assert_eq!(caps.limits_default, Some(100));
    assert!(caps.categories.iter().any(|c| c.id == 2000));
    assert!(caps.categories.iter().any(|c| c.id == 2040));
    assert!(!caps_reply.text().contains(TRACKER_KEY));
    assert!(!caps_reply.text().contains(&upstream.uri()));
    assert!(!caps_reply.text().contains(UPSTREAM_KEY));
    assert!(!caps_reply.text().contains("tracker.example"));

    let search_reply = app
        .get(
            &format!("/prowlarr/{indexer_id}/api?t=movie&imdbid=tt0133093&apikey={key}"),
            None,
            Some("Radarr/5.0"),
        )
        .await;
    assert_eq!(
        search_reply.status,
        StatusCode::OK,
        "{}",
        search_reply.text()
    );
    let search_text = search_reply.text();
    assert!(!search_text.contains(TRACKER_KEY), "{search_text}");
    assert!(!search_text.contains(UPSTREAM_KEY), "{search_text}");
    assert!(!search_text.contains(&upstream.uri()), "{search_text}");
    assert!(!search_text.contains(&magnet), "{search_text}");
    let releases = torznab::parse_feed(&search_text).expect("feed parses");
    assert_eq!(releases.len(), 1);
    assert_eq!(releases[0].title, "The.Matrix.1999.1080p.BluRay.x264-GRP");
    assert_eq!(releases[0].size, Some(8_589_934_592));
    assert_eq!(releases[0].seeders, Some(42));
    assert_eq!(releases[0].peers, Some(45));
    assert_eq!(releases[0].info_hash.as_deref(), Some(HASH));
    assert!(releases[0].categories.contains(&2040));
    let link = releases[0].download_url.clone().expect("proxy link");
    assert!(
        link.starts_with(&format!("http://{HOST}/prowlarr/{indexer_id}/download?")),
        "{link}"
    );
    assert_eq!(query_value(&link, "apikey").as_deref(), Some(key.as_str()));
    assert_ne!(link, download_url);
    assert!(!releases[0].guid.contains("tracker"));
    assert!(!search_text.contains("<comments>"));

    // The link downloads the file through the upstream indexer.
    let download_reply = app.get(&link, None, Some("Radarr/5.0")).await;
    assert_eq!(
        download_reply.status,
        StatusCode::OK,
        "{}",
        download_reply.text()
    );
    assert_eq!(download_reply.body, b"torrent-bytes");
    assert_eq!(
        download_reply
            .headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/x-bittorrent")
    );
    assert!(
        download_reply
            .headers
            .get(header::CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok())
            .unwrap()
            .contains(".torrent")
    );

    // X-Api-Key header auth works too.
    let header_reply = app
        .get(
            &format!("/prowlarr/{indexer_id}/api?t=tvsearch&q=Show&season=1&ep=2"),
            Some(&key),
            Some("Sonarr/4.0"),
        )
        .await;
    assert_eq!(
        header_reply.status,
        StatusCode::OK,
        "{}",
        header_reply.text()
    );

    let rows = app.wait_for_rows(4).await;
    assert!(
        rows.iter()
            .any(|row| row.kind == "caps" && row.source == "radarr")
    );
    assert!(
        rows.iter()
            .any(|row| row.kind == "search" && row.source == "radarr")
    );
    assert!(
        rows.iter()
            .any(|row| row.kind == "search" && row.source == "sonarr")
    );
    assert!(
        rows.iter()
            .any(|row| row.kind == "grab" && row.source == "radarr" && row.outcome == "ok")
    );
    upstream.verify().await;
}

#[tokio::test]
async fn changed_and_expired_download_links_are_refused() {
    let upstream = MockServer::start().await;
    let download_url = format!("{}/dl/file.torrent?passkey={TRACKER_KEY}", upstream.uri());
    let magnet = format!("magnet:?xt=urn:btih:{HASH}");
    let feed = torrent_feed(&download_url, &magnet, "guid-1", "Release.One", 2000);
    mount_upstream(&upstream, JACKETT_CAPS, &feed).await;
    Mock::given(method("GET"))
        .and(path("/dl/file.torrent"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"torrent-bytes".to_vec()))
        .mount(&upstream)
        .await;

    let app = App::new().await;
    let indexer_id = app
        .add_indexer("Tracker", "torznab", &upstream.uri(), json!([2000]))
        .await;
    let key = app.create_key(&["search:run", "release:grab"]).await;
    let reply = app
        .get(
            &format!("/prowlarr/{indexer_id}/api?t=movie&q=Release&apikey={key}"),
            None,
            Some("Sonarr/4.0"),
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let link = download_link(&reply.text());

    let token = query_value(&link, "link").expect("signed token");
    let mut tampered = token.clone();
    let last = tampered.pop().unwrap();
    tampered.push(if last == 'A' { 'B' } else { 'A' });
    let bad_link = replace_query(&link, "link", &tampered);
    let bad = app.get(&bad_link, None, None).await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST, "{}", bad.text());
    assert!(bad.text().contains("<error code=\"201\""), "{}", bad.text());

    let bad_file = replace_query(&link, "file", "Other.Title");
    let bad = app.get(&bad_file, None, None).await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST, "{}", bad.text());

    let missing_file =
        format!("http://{HOST}/prowlarr/{indexer_id}/download?apikey={key}&link={token}");
    let bad = app.get(&missing_file, None, None).await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST, "{}", bad.text());

    let other_path = link.replace(
        &format!("/prowlarr/{indexer_id}/download"),
        "/prowlarr/99999/download",
    );
    let bad = app.get(&other_path, None, None).await;
    assert_eq!(bad.status, StatusCode::NOT_FOUND, "{}", bad.text());

    let ok = app.get(&link, None, None).await;
    assert_eq!(ok.status, StatusCode::OK, "{}", ok.text());
    assert_eq!(ok.body, b"torrent-bytes");

    // The token is bound to the server secret: another server refuses it.
    let other = App::new_with_secret("another secret").await;
    let other_id = other
        .add_indexer("Tracker", "torznab", &upstream.uri(), json!([2000]))
        .await;
    let other_key = other.create_key(&["search:run", "release:grab"]).await;
    let other_link = link
        .replace(
            &format!("/prowlarr/{indexer_id}/download"),
            &format!("/prowlarr/{other_id}/download"),
        )
        .replace(&format!("apikey={key}"), &format!("apikey={other_key}"));
    let bad = other.get(&other_link, None, None).await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST, "{}", bad.text());
}

#[tokio::test]
async fn newznab_music_book_and_the_arr_caps_checks_work() {
    let upstream = MockServer::start().await;
    let download_url = format!("{}/nzb/file?apikey={UPSTREAM_KEY}", upstream.uri());
    let feed = newznab_feed(&download_url, "Artist.Album.2024.FLAC-GRP", 3040);
    mount_upstream(&upstream, NZBGEEK_CAPS, &feed).await;

    let app = App::new().await;
    let indexer_id = app
        .add_indexer("Usenet", "newznab", &upstream.uri(), json!([3000]))
        .await;
    let key = app.create_key(&["search:run", "release:grab"]).await;

    let caps_reply = app
        .get(
            &format!("/prowlarr/{indexer_id}/api?t=caps&apikey={key}"),
            None,
            Some("Lidarr/2.0"),
        )
        .await;
    assert_eq!(caps_reply.status, StatusCode::OK, "{}", caps_reply.text());
    let caps_text = caps_reply.text();
    let caps = newznab::parse_caps(&caps_text).expect("newznab caps");
    assert_eq!(caps, newznab::parse_caps(NZBGEEK_CAPS).unwrap());
    assert_eq!(caps.retention_days, Some(3500));
    let music = caps.music_search.as_ref().expect("music mode");
    assert!(music.supports("artist") && music.supports("album"));
    let book = caps.book_search.as_ref().expect("book mode");
    assert!(book.supports("title") && book.supports("author"));
    assert!(
        caps_text.contains(r#"<audio-search available="yes""#),
        "{caps_text}"
    );

    // The three arr apps' capability checks accept the feed.
    assert!(caps.search.as_ref().is_some_and(|mode| mode.supports("q")));
    let movie = caps.movie_search.as_ref().expect("movie mode");
    assert!(movie.supports("q") || movie.supports("tmdbid") || movie.supports("imdbid"));
    let tv = caps.tv_search.as_ref().expect("tv mode");
    assert!(
        (tv.supports("q") || tv.supports("tvdbid") || tv.supports("rid"))
            && tv.supports("season")
            && tv.supports("ep")
    );

    let music_reply = app
        .get(
            &format!(
                "/prowlarr/{indexer_id}/api?t=music&artist=Artist&album=Album&cat=3000&apikey={key}"
            ),
            None,
            Some("Lidarr/2.0"),
        )
        .await;
    assert_eq!(music_reply.status, StatusCode::OK, "{}", music_reply.text());
    let parsed = newznab::parse_feed(&music_reply.text()).expect("newznab feed parses");
    assert_eq!(parsed.len(), 1);
    assert!(
        parsed[0]
            .download_url
            .starts_with(&format!("http://{HOST}/prowlarr/{indexer_id}/download?"))
    );
    assert!(!music_reply.text().contains(TRACKER_KEY));
    assert!(!music_reply.text().contains(UPSTREAM_KEY));

    let book_reply = app
        .get(
            &format!("/prowlarr/{indexer_id}/api?t=book&q=Dune&cat=7000&apikey={key}"),
            None,
            Some("Readarr/0.4"),
        )
        .await;
    assert_eq!(book_reply.status, StatusCode::OK, "{}", book_reply.text());

    // An RSS request without a query asks for the latest releases.
    let rss_reply = app
        .get(
            &format!("/prowlarr/{indexer_id}/api?t=search&apikey={key}"),
            None,
            Some("Sonarr/4.0"),
        )
        .await;
    assert_eq!(rss_reply.status, StatusCode::OK, "{}", rss_reply.text());
    assert!(rss_reply.text().contains("<rss"));

    let requests = upstream.received_requests().await.unwrap();
    let queries: Vec<String> = requests
        .iter()
        .filter(|request| {
            request
                .url
                .query_pairs()
                .any(|(key, value)| key == "t" && value == "search")
        })
        .filter_map(|request| {
            request
                .url
                .query_pairs()
                .find(|(key, _)| key == "q")
                .map(|(_, value)| value.into_owned())
        })
        .collect();
    assert!(queries.iter().any(|q| q == "Artist Album"), "{queries:?}");
    assert!(queries.iter().any(|q| q == "Dune"), "{queries:?}");

    let rows = app.wait_for_rows(4).await;
    assert!(
        rows.iter()
            .any(|row| row.kind == "search" && row.source == "lidarr")
    );
    assert!(
        rows.iter()
            .any(|row| row.kind == "search" && row.source == "readarr")
    );
    assert!(
        rows.iter()
            .any(|row| row.kind == "rss" && row.source == "sonarr")
    );
}

#[tokio::test]
async fn errors_auth_permissions_limits_and_backoff_are_standard() {
    let upstream = MockServer::start().await;
    let feed = torrent_feed(
        "https://tracker.example/dl",
        &format!("magnet:?xt=urn:btih:{HASH}"),
        "guid-1",
        "Release",
        2000,
    );
    mount_upstream(&upstream, JACKETT_CAPS, &feed).await;

    let app = App::new().await;
    let indexer_id = app
        .add_indexer("Tracker", "torznab", &upstream.uri(), json!([2000]))
        .await;
    let restricted = app.create_key(&["release:grab"]).await;
    let search_only = app.create_key(&["search:run"]).await;
    let both = app.create_key(&["search:run", "release:grab"]).await;

    let missing = app
        .get(&format!("/prowlarr/{indexer_id}/api?t=caps"), None, None)
        .await;
    assert_eq!(missing.status, StatusCode::UNAUTHORIZED);
    assert!(
        missing.text().contains("<error code=\"100\""),
        "{}",
        missing.text()
    );

    let invalid = app
        .get(
            &format!("/prowlarr/{indexer_id}/api?t=caps&apikey=wrong"),
            None,
            None,
        )
        .await;
    assert_eq!(invalid.status, StatusCode::UNAUTHORIZED);

    let forbidden = app
        .get(
            &format!("/prowlarr/{indexer_id}/api?t=caps&apikey={restricted}"),
            None,
            None,
        )
        .await;
    assert_eq!(forbidden.status, StatusCode::FORBIDDEN);
    assert!(
        forbidden.text().contains("<error code=\"102\""),
        "{}",
        forbidden.text()
    );

    let no_t = app
        .get(
            &format!("/prowlarr/{indexer_id}/api?apikey={both}"),
            None,
            None,
        )
        .await;
    assert_eq!(no_t.status, StatusCode::BAD_REQUEST);
    assert!(
        no_t.text().contains("<error code=\"200\""),
        "{}",
        no_t.text()
    );

    let bad_t = app
        .get(
            &format!("/prowlarr/{indexer_id}/api?t=nope&apikey={both}"),
            None,
            None,
        )
        .await;
    assert_eq!(bad_t.status, StatusCode::BAD_REQUEST);
    assert!(
        bad_t.text().contains("<error code=\"202\""),
        "{}",
        bad_t.text()
    );

    let bad_imdb = app
        .get(
            &format!("/prowlarr/{indexer_id}/api?t=movie&imdbid=abc&apikey={both}"),
            None,
            None,
        )
        .await;
    assert_eq!(bad_imdb.status, StatusCode::BAD_REQUEST);
    assert!(
        bad_imdb.text().contains("<error code=\"201\""),
        "{}",
        bad_imdb.text()
    );

    let unknown = app
        .get(
            &format!("/prowlarr/99999/api?t=caps&apikey={both}"),
            None,
            None,
        )
        .await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
    assert!(
        unknown.text().contains("<error code=\"202\""),
        "{}",
        unknown.text()
    );

    // Download needs release:grab.
    let feed_reply = app
        .get(
            &format!("/prowlarr/{indexer_id}/api?t=movie&q=Release&apikey={both}"),
            None,
            None,
        )
        .await;
    assert_eq!(feed_reply.status, StatusCode::OK, "{}", feed_reply.text());
    let link = download_link(&feed_reply.text());
    let link = link.replace(&format!("apikey={both}"), &format!("apikey={search_only}"));
    let forbidden_download = app.get(&link, None, None).await;
    assert_eq!(forbidden_download.status, StatusCode::FORBIDDEN);

    // Disabled indexer answers 410.
    app.patch_indexer(indexer_id, json!({ "enabled": false }))
        .await;
    let disabled = app
        .get(
            &format!("/prowlarr/{indexer_id}/api?t=caps&apikey={both}"),
            None,
            None,
        )
        .await;
    assert_eq!(disabled.status, StatusCode::GONE);
    assert!(
        disabled.text().contains("<error code=\"410\""),
        "{}",
        disabled.text()
    );
    app.patch_indexer(indexer_id, json!({ "enabled": true }))
        .await;

    // The query limit answers 429 with Retry-After and never counts as a failure.
    app.patch_indexer(
        indexer_id,
        json!({ "queryLimit": 1, "queryLimitPeriod": "hour" }),
    )
    .await;
    let first = app
        .get(
            &format!("/prowlarr/{indexer_id}/api?t=movie&q=Release&apikey={both}"),
            None,
            Some("Radarr/5.0"),
        )
        .await;
    assert_eq!(first.status, StatusCode::OK, "{}", first.text());
    let limited = app
        .get(
            &format!("/prowlarr/{indexer_id}/api?t=movie&q=Release&apikey={both}"),
            None,
            Some("Radarr/5.0"),
        )
        .await;
    assert_eq!(
        limited.status,
        StatusCode::TOO_MANY_REQUESTS,
        "{}",
        limited.text()
    );
    assert!(
        limited.text().contains("<error code=\"429\""),
        "{}",
        limited.text()
    );
    let retry = limited
        .headers
        .get(header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .expect("Retry-After seconds");
    assert!(retry >= 1, "{retry}");
    let stored = db::indexers::find(&app.state.db, indexer_id)
        .await
        .unwrap()
        .unwrap()
        .model;
    assert_eq!(stored.consecutive_failures, 0);
    assert!(stored.backoff_until.is_none());
    app.patch_indexer(
        indexer_id,
        json!({ "queryLimit": 0, "queryLimitPeriod": "day" }),
    )
    .await;

    // A backed-off indexer answers 429 with Retry-After without a request.
    let mut active: db::entities::indexers::ActiveModel = stored.into();
    active.backoff_until = Set(Some("2999-01-01T00:00:00.000Z".into()));
    active.consecutive_failures = Set(2);
    active.update(&app.state.db).await.unwrap();
    let before = upstream.received_requests().await.unwrap().len();
    let backed_off = app
        .get(
            &format!("/prowlarr/{indexer_id}/api?t=caps&apikey={both}"),
            None,
            None,
        )
        .await;
    assert_eq!(
        backed_off.status,
        StatusCode::TOO_MANY_REQUESTS,
        "{}",
        backed_off.text()
    );
    assert!(
        backed_off.text().contains("<error code=\"429\""),
        "{}",
        backed_off.text()
    );
    assert!(
        backed_off.headers.get(header::RETRY_AFTER).is_some(),
        "Retry-After is set"
    );
    assert_eq!(upstream.received_requests().await.unwrap().len(), before);

    // An upstream 429 backs the indexer off and answers 429 with Retry-After.
    let failing = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "30"))
        .expect(1)
        .mount(&failing)
        .await;
    let failing_id = app
        .add_indexer("Failing", "torznab", &failing.uri(), json!([]))
        .await;
    let failed = app
        .get(
            &format!("/prowlarr/{failing_id}/api?t=caps&apikey={both}"),
            None,
            None,
        )
        .await;
    assert_eq!(
        failed.status,
        StatusCode::TOO_MANY_REQUESTS,
        "{}",
        failed.text()
    );
    assert!(
        failed.text().contains("<error code=\"429\""),
        "{}",
        failed.text()
    );
    let retry = failed
        .headers
        .get(header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .expect("Retry-After seconds");
    assert!((29..=30).contains(&retry), "{retry}");
    let again = app
        .get(
            &format!("/prowlarr/{failing_id}/api?t=caps&apikey={both}"),
            None,
            None,
        )
        .await;
    assert_eq!(again.status, StatusCode::TOO_MANY_REQUESTS);
    failing.verify().await;
}

#[tokio::test]
async fn source_header_and_unknown_callers_set_history_source() {
    let upstream = MockServer::start().await;
    let feed = torrent_feed(
        "https://tracker.example/dl",
        &format!("magnet:?xt=urn:btih:{HASH}"),
        "guid-1",
        "Release",
        2000,
    );
    mount_upstream(&upstream, JACKETT_CAPS, &feed).await;
    let app = App::new().await;
    let indexer_id = app
        .add_indexer("Tracker", "torznab", &upstream.uri(), json!([2000]))
        .await;
    let key = app.create_key(&["search:run"]).await;

    for (ua, extra) in [
        (Some("Lidarr/2.0"), &[][..]),
        (Some("Whisparr/3.0"), &[][..]),
        (None, &[("x-prowlarr-client", "1")][..]),
        (None, &[][..]),
    ] {
        let reply = app
            .get_extra(
                &format!("/prowlarr/{indexer_id}/api?t=movie&q=Release&apikey={key}"),
                None,
                ua,
                extra,
            )
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    }
    let rows = app.wait_for_rows(5).await;
    let sources: Vec<&str> = rows.iter().map(|row| row.source.as_str()).collect();
    assert!(sources.contains(&"lidarr"), "{sources:?}");
    assert!(sources.contains(&"whisparr"), "{sources:?}");
    assert!(sources.contains(&"prowlarr"), "{sources:?}");
    assert!(sources.contains(&"other"), "{sources:?}");
    assert_eq!(rows.len(), 5);
    let (status, page) = app
        .owner(
            Method::GET,
            "/api/v1/indexers/history?source=whisparr",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["total"], 1, "{page}");
    assert_eq!(page["items"][0]["source"], "whisparr");
}

#[tokio::test]
async fn feed_download_uses_the_whole_manual_grab_limit() {
    let upstream = MockServer::start().await;
    let download_url = format!("{}/dl/file.torrent?passkey={TRACKER_KEY}", upstream.uri());
    let feed = torrent_feed(
        &download_url,
        &format!("magnet:?xt=urn:btih:{HASH}"),
        "guid-1",
        "Release",
        2000,
    );
    mount_upstream(&upstream, JACKETT_CAPS, &feed).await;
    Mock::given(method("GET"))
        .and(path("/dl/file.torrent"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"torrent-bytes".to_vec()))
        .mount(&upstream)
        .await;
    let app = App::new().await;
    let indexer_id = app
        .add_indexer("Tracker", "torznab", &upstream.uri(), json!([2000]))
        .await;
    app.patch_indexer(
        indexer_id,
        json!({ "grabLimit": 2, "grabLimitPeriod": "day" }),
    )
    .await;
    let key = app.create_key(&["search:run", "release:grab"]).await;
    let reply = app
        .get(
            &format!("/prowlarr/{indexer_id}/api?t=movie&q=Release&apikey={key}"),
            None,
            Some("Radarr/5.0"),
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let link = download_link(&reply.text());

    for _ in 0..2 {
        let reply = app.get(&link, None, Some("Radarr/5.0")).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    }
    let refused = app.get(&link, None, Some("Radarr/5.0")).await;
    assert_eq!(
        refused.status,
        StatusCode::TOO_MANY_REQUESTS,
        "{}",
        refused.text()
    );
    assert!(
        refused.text().contains("<error code=\"429\""),
        "{}",
        refused.text()
    );

    let stats = app
        .owner(Method::GET, "/api/v1/indexers/statistics", None)
        .await;
    assert_eq!(stats.0, StatusCode::OK, "{}", stats.1);
    let entry = &stats.1["indexers"][0];
    assert_eq!(entry["currentDay"]["grabs"], 2, "{}", stats.1);
    assert_eq!(entry["currentDay"]["queries"], 1, "{}", stats.1);
    let rows = app.wait_for_rows(3).await;
    assert!(
        rows.iter()
            .any(|row| row.kind == "grab" && row.source == "radarr" && row.outcome == "ok")
    );
}

#[tokio::test]
async fn access_logs_never_contain_the_api_key() {
    let logs_dir = tempfile::tempdir().unwrap();
    let app = App::new().await;
    let key = app.create_key(&["search:run", "release:grab"]).await;
    let today = api::logs::log_file_name(chrono::Utc::now().date_naive());
    let path = logs_dir.path().join(&today);
    let subscriber =
        tracing_subscriber::registry().with(api::logs::file_layer(logs_dir.path().to_owned()));
    let _guard = tracing::subscriber::set_default(subscriber);
    let reply = app
        .get(
            &format!("/prowlarr/1/api?t=caps&apikey={key}"),
            None,
            Some("Radarr/5.0"),
        )
        .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    let text = std::fs::read_to_string(path).unwrap_or_default();
    assert!(!text.contains(&key), "{text}");
}
