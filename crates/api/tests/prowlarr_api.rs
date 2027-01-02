//! Read-only Prowlarr v1 API subset used by companion tools (issue #732).

use std::time::{Duration, Instant};

use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, Set};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;
use wiremock::matchers::{method, path, query_param, query_param_is_missing};
use wiremock::{Mock, MockServer, ResponseTemplate};

const HOST: &str = "unseenarr.test";
const ORIGIN: &str = "http://unseenarr.test";
const PASSWORD: &str = "correct horse";
const UPSTREAM_KEY: &str = "upstream-indexer-key";
const TRACKER_KEY: &str = "tracker-passkey-secret";
const HASH: &str = "aaaabbbbccccddddeeeeffff0000111122223333";
const JACKETT_CAPS: &str = include_str!("../../../fixtures/torznab/jackett_caps.xml");
const NZBGEEK_CAPS: &str = include_str!("../../../fixtures/newznab/nzbgeek_caps.xml");
const PINNED_OPENAPI: &str = include_str!("../../../fixtures/prowlarr/openapi-3.2.1.5871.json");

const NULL_OBJECTS: [&str; 2] = ["IndexerResource.message", "IndexerResource.status"];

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

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
}

impl App {
    async fn new() -> Self {
        let (db, dir) = db::testing::temp_db().await;
        let state = AppState::new(db, "test secret", None).await.unwrap();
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
                Some(json!({ "name": "Prowlarr tool", "permissions": permissions })),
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
        self.request(Method::GET, path, header_key, ua).await
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        header_key: Option<&str>,
        ua: Option<&str>,
    ) -> Reply {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, HOST)
            .header(header::ORIGIN, ORIGIN);
        if let Some(key) = header_key {
            request = request.header("x-api-key", key);
        }
        if let Some(ua) = ua {
            request = request.header(header::USER_AGENT, ua);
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
                db::indexer_history::list_page(&self.state.db, &Default::default(), 1, 100)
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

struct Checker {
    document: Value,
}

impl Checker {
    fn new() -> Self {
        Self {
            document: serde_json::from_str(PINNED_OPENAPI).unwrap(),
        }
    }

    fn schema(&self, name: &str) -> &Value {
        &self.document["components"]["schemas"][name]
    }

    fn problems(&self, name: &str, value: &Value) -> Vec<String> {
        let mut found = Vec::new();
        self.check(self.schema(name), value, name, name, &mut found);
        found
    }

    fn check(
        &self,
        schema: &Value,
        value: &Value,
        owner: &str,
        path: &str,
        found: &mut Vec<String>,
    ) {
        if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
            let name = reference.rsplit('/').next().expect("a name");
            return self.check(self.schema(name), value, name, path, found);
        }
        if value.is_null() {
            if schema["nullable"] != true && !NULL_OBJECTS.contains(&path) {
                let property = path.rsplit_once('.').map(|(_, key)| key).unwrap_or(path);
                if !NULL_OBJECTS.contains(&format!("{owner}.{property}").as_str()) {
                    found.push(format!("{path}: null where the schema is not nullable"));
                }
            }
            return;
        }
        if let Some(allowed) = schema.get("enum").and_then(Value::as_array) {
            if !allowed.contains(value) {
                found.push(format!("{path}: {value} is not one of {allowed:?}"));
            }
            return;
        }
        let kind = schema.get("type").and_then(Value::as_str);
        let format = schema.get("format").and_then(Value::as_str);
        let fits = match kind {
            None => true,
            Some("string") => value.is_string(),
            Some("boolean") => value.is_boolean(),
            Some("number") => value.is_number(),
            Some("integer") => match format {
                Some("int32") => value
                    .as_i64()
                    .is_some_and(|number| i32::try_from(number).is_ok()),
                _ => value.is_i64() || value.is_u64(),
            },
            Some("array") => value.is_array(),
            Some("object") => value.is_object(),
            Some(other) => panic!("{path}: unexpected schema type {other}"),
        };
        if !fits {
            found.push(format!(
                "{path}: {value} is not of type {kind:?} {format:?}"
            ));
            return;
        }
        match (kind, format, value) {
            (Some("string"), Some("date-time"), Value::String(text))
                if chrono::DateTime::parse_from_rfc3339(text).is_err() =>
            {
                found.push(format!("{path}: {text:?} is not an RFC 3339 date-time"));
            }
            (Some("array"), _, Value::Array(items)) => {
                for (index, item) in items.iter().enumerate() {
                    self.check(
                        &schema["items"],
                        item,
                        owner,
                        &format!("{path}[{index}]"),
                        found,
                    );
                }
            }
            (Some("object"), _, Value::Object(map)) => {
                let properties = schema["properties"]
                    .as_object()
                    .cloned()
                    .unwrap_or_default();
                for (key, sub) in &properties {
                    match map.get(key) {
                        None => found.push(format!("{path}.{key}: missing")),
                        Some(inner) => {
                            self.check(sub, inner, owner, &format!("{path}.{key}"), found)
                        }
                    }
                }
                if schema["additionalProperties"] == false {
                    for key in map.keys().filter(|key| !properties.contains_key(*key)) {
                        found.push(format!("{path}.{key}: not in the schema"));
                    }
                }
            }
            _ => {}
        }
    }
}

fn assert_schema(name: &str, value: &Value) {
    let problems = Checker::new().problems(name, value);
    assert!(problems.is_empty(), "{name}: {problems:#?}");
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

fn torrent_feed(download_url: &str, magnet: &str, guid: &str, title: &str) -> String {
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
      <torznab:attr name="category" value="2040" />
      <torznab:attr name="size" value="8589934592" />
      <torznab:attr name="seeders" value="42" />
      <torznab:attr name="peers" value="45" />
      <torznab:attr name="infohash" value="{HASH}" />
      <torznab:attr name="magneturl" value="{magnet}" />
      <torznab:attr name="downloadvolumefactor" value="0" />
      <torznab:attr name="tag" value="internal" />
    </item>
  </channel>
</rss>"#,
        download_url = escape_attr(download_url),
        guid = escape_attr(guid),
        title = escape_attr(title),
        magnet = escape_attr(magnet),
    )
}

fn newznab_feed(download_url: &str, title: &str) -> String {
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
      <newznab:attr name="category" value="2040" />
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

async fn mount_caps(server: &MockServer, caps: &str) {
    Mock::given(method("GET"))
        .and(query_param("apikey", UPSTREAM_KEY))
        .and(query_param("t", "caps"))
        .respond_with(xml(caps))
        .mount(server)
        .await;
}

fn query_value(uri: &str, name: &str) -> Option<String> {
    let query = uri.split_once('?')?.1;
    url::form_urlencoded::parse(query.as_bytes())
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
}

#[tokio::test]
async fn status_and_permissions_match_prowlarr_and_the_pinned_schema() {
    let app = App::new().await;
    let read = app.create_key(&["indexers:read"]).await;
    let search = app.create_key(&["search:run"]).await;

    let missing = app.get("/prowlarr/api/v1/system/status", None, None).await;
    assert_eq!(missing.status, StatusCode::UNAUTHORIZED);
    assert_eq!(missing.json()["message"], json!("Unauthorized"));

    let invalid = app
        .get("/prowlarr/api/v1/system/status?apikey=wrong", None, None)
        .await;
    assert_eq!(invalid.status, StatusCode::UNAUTHORIZED);

    let forbidden = app
        .get("/prowlarr/api/v1/system/status", Some(&search), None)
        .await;
    assert_eq!(forbidden.status, StatusCode::FORBIDDEN);
    assert_eq!(forbidden.json()["message"], json!("Forbidden"));

    let ok = app
        .get("/prowlarr/api/v1/system/status", Some(&read), None)
        .await;
    assert_eq!(ok.status, StatusCode::OK, "{}", ok.text());
    let body = ok.json();
    assert_schema("SystemResource", &body);
    assert_eq!(body["appName"], json!("Prowlarr"));
    assert_eq!(body["version"], json!("3.2.1.5871"));
    assert_eq!(body["urlBase"], json!("/prowlarr"));

    let query_key = app
        .get(
            &format!("/prowlarr/api/v1/system/status?apikey={read}"),
            None,
            None,
        )
        .await;
    assert_eq!(query_key.status, StatusCode::OK);
    let mixed_case = app
        .get("/Prowlarr/API/v1/System/Status", Some(&read), None)
        .await;
    assert_eq!(mixed_case.status, StatusCode::OK, "{}", mixed_case.text());

    // Session cookies never authenticate the Prowlarr API.
    let (status, _, _) = app
        .send_session(
            Method::GET,
            "/prowlarr/api/v1/system/status",
            Some(&app.owner),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn indexer_list_and_one_indexer_mask_secrets_and_match_the_schema() {
    let upstream = MockServer::start().await;
    let app = App::new().await;
    let tracker = app
        .add_indexer("Tracker", "torznab", &upstream.uri(), json!([2000, 5000]))
        .await;
    let usenet = app
        .add_indexer("Usenet", "newznab", &upstream.uri(), json!([5000]))
        .await;
    let read = app.create_key(&["indexers:read"]).await;
    let search = app.create_key(&["search:run"]).await;

    let forbidden = app
        .get("/prowlarr/api/v1/indexer", Some(&search), None)
        .await;
    assert_eq!(forbidden.status, StatusCode::FORBIDDEN);

    let list = app.get("/prowlarr/api/v1/indexer", Some(&read), None).await;
    assert_eq!(list.status, StatusCode::OK, "{}", list.text());
    let body = list.json();
    let items = body.as_array().expect("an array");
    assert_eq!(items.len(), 2);
    for item in items {
        assert_schema("IndexerResource", item);
    }
    let tracker_json = &items[0];
    assert_eq!(tracker_json["id"], json!(tracker));
    assert_eq!(tracker_json["name"], json!("Tracker"));
    assert_eq!(tracker_json["enable"], json!(true));
    assert_eq!(tracker_json["protocol"], json!("torrent"));
    assert_eq!(tracker_json["supportsSearch"], json!(true));
    assert_eq!(tracker_json["supportsRss"], json!(true));
    assert_eq!(tracker_json["implementationName"], json!("Torznab"));
    let fields = tracker_json["fields"].as_array().unwrap();
    let api_key = fields
        .iter()
        .find(|field| field["name"] == json!("apiKey"))
        .expect("apiKey field");
    assert_eq!(api_key["privacy"], json!("apiKey"));
    assert_eq!(api_key["value"], json!("********"));
    let base = fields
        .iter()
        .find(|field| field["name"] == json!("baseUrl"))
        .expect("baseUrl field");
    assert_eq!(base["value"], json!(upstream.uri()));
    let categories = fields
        .iter()
        .find(|field| field["name"] == json!("categories"))
        .expect("categories field");
    assert_eq!(categories["value"], json!([2000, 5000]));
    let capability_ids: Vec<i64> = tracker_json["capabilities"]["categories"]
        .as_array()
        .unwrap()
        .iter()
        .map(|node| node["id"].as_i64().unwrap())
        .collect();
    assert_eq!(capability_ids, vec![2000, 5000]);
    assert_eq!(items[1]["id"], json!(usenet));
    assert_eq!(items[1]["protocol"], json!("usenet"));

    let text = list.text();
    assert!(!text.contains(UPSTREAM_KEY), "{text}");
    assert!(!text.contains("v1:"), "{text}");

    let one = app
        .get(
            &format!("/prowlarr/api/v1/indexer/{tracker}"),
            Some(&read),
            None,
        )
        .await;
    assert_eq!(one.status, StatusCode::OK);
    assert_schema("IndexerResource", &one.json());
    assert_eq!(one.json()["id"], json!(tracker));

    let missing = app
        .get("/prowlarr/api/v1/indexer/99999", Some(&read), None)
        .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    assert_eq!(missing.json()["message"], json!("Not Found"));
    let invalid = app
        .get("/prowlarr/api/v1/indexer/not-a-number", Some(&read), None)
        .await;
    assert_eq!(invalid.status, StatusCode::NOT_FOUND);

    let statuses = app
        .get("/prowlarr/api/v1/indexerstatus", Some(&read), None)
        .await;
    assert_eq!(statuses.status, StatusCode::OK);
    assert_eq!(statuses.json(), json!([]));
}

#[tokio::test]
async fn cardigann_indexers_match_the_prowlarr_resource_shape() {
    let upstream = MockServer::start().await;
    let app = App::new().await;
    crate::definition_support::store_definition(
        &app.state,
        "tracker",
        crate::definition_support::DEFINITION,
    )
    .await;
    let cardigann = crate::definition_support::add_indexer(
        &app.state,
        "Cardigann Tracker",
        "tracker",
        &upstream,
        json!([2000]),
        json!([]),
    )
    .await;
    let read = app.create_key(&["indexers:read"]).await;

    let list = app.get("/prowlarr/api/v1/indexer", Some(&read), None).await;
    assert_eq!(list.status, StatusCode::OK, "{}", list.text());
    let body = list.json();
    let items = body.as_array().expect("an array");
    let item = items
        .iter()
        .find(|item| item["id"] == json!(cardigann))
        .expect("the cardigann indexer");
    assert_schema("IndexerResource", item);
    assert_eq!(item["implementation"], json!("Cardigann"));
    assert_eq!(item["implementationName"], json!("Cardigann"));
    assert_eq!(item["configContract"], json!("CardigannSettings"));
    assert_eq!(item["protocol"], json!("torrent"));
    assert_eq!(item["definitionName"], json!("tracker"));
    assert_eq!(item["privacy"], json!("public"));
    assert_eq!(item["language"], json!("en-US"));
    assert_eq!(item["encoding"], json!("UTF-8"));
    assert_eq!(item["description"], json!("A public tracker"));
    assert_eq!(
        item["infoLink"],
        json!("https://wiki.servarr.com/prowlarr/supported-indexers")
    );
    let fields = item["fields"].as_array().unwrap();
    let field = |name: &str| {
        fields
            .iter()
            .find(|field| field["name"] == json!(name))
            .unwrap_or_else(|| panic!("missing field {name}: {fields:?}"))
    };
    assert_eq!(field("definitionFile")["value"], json!("tracker"));
    assert_eq!(field("definitionFile")["type"], json!("select"));
    assert_eq!(field("baseUrl")["value"], json!(upstream.uri()));
    assert_eq!(field("categories")["value"], json!([2000]));
    assert_eq!(field("minimumSeeders")["type"], json!("number"));
    assert_eq!(field("minimumSeeders")["advanced"], json!(true));

    let capabilities = &item["capabilities"];
    assert_eq!(capabilities["supportsRawSearch"], json!(true));
    assert_eq!(capabilities["searchParams"], json!(["q"]));
    assert_eq!(
        capabilities["movieSearchParams"],
        json!(["q", "imdbId", "tmdbId"])
    );
    assert_eq!(
        capabilities["tvSearchParams"],
        json!(["q", "season", "ep", "imdbId", "tvdbId", "tmdbId"])
    );
    let one = app
        .get(
            &format!("/prowlarr/api/v1/indexer/{cardigann}"),
            Some(&read),
            None,
        )
        .await;
    assert_eq!(one.status, StatusCode::OK);
    assert_schema("IndexerResource", &one.json());
    assert_eq!(one.json()["implementation"], json!("Cardigann"));
}

#[tokio::test]
async fn search_returns_prowlarr_releases_with_signed_proxy_links_and_no_tracker_secrets() {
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
    );
    mount_caps(&upstream, JACKETT_CAPS).await;
    Mock::given(method("GET"))
        .and(query_param("apikey", UPSTREAM_KEY))
        .and(query_param("t", "search"))
        .respond_with(xml(&feed))
        .mount(&upstream)
        .await;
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
    let indexer_read_only = app.create_key(&["indexers:read"]).await;

    let forbidden = app
        .get(
            "/prowlarr/api/v1/search?query=Matrix&type=search",
            Some(&indexer_read_only),
            None,
        )
        .await;
    assert_eq!(forbidden.status, StatusCode::FORBIDDEN);

    let reply = app
        .get(
            "/prowlarr/api/v1/search?query=Matrix&type=search",
            Some(&key),
            Some("Lidarr/2.0"),
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let body = reply.json();
    let releases = body.as_array().expect("an array");
    assert_eq!(releases.len(), 1);
    assert_schema("ReleaseResource", &releases[0]);
    let release = &releases[0];
    assert_eq!(
        release["title"],
        json!("The.Matrix.1999.1080p.BluRay.x264-GRP")
    );
    assert_eq!(release["indexerId"], json!(indexer_id));
    assert_eq!(release["indexer"], json!("Tracker"));
    assert_eq!(release["protocol"], json!("torrent"));
    assert_eq!(release["size"], json!(8_589_934_592_i64));
    assert_eq!(release["seeders"], json!(42));
    assert_eq!(release["leechers"], json!(3));
    assert_eq!(release["infoHash"], json!(HASH));
    assert_eq!(release["categories"][0]["id"], json!(2040));
    assert_eq!(release["categories"][0]["name"], json!("Movies/HD"));
    assert_eq!(
        release["indexerFlags"],
        json!(["G_Freeleech", "G_Internal"])
    );
    assert_eq!(
        release["fileName"],
        json!("The.Matrix.1999.1080p.BluRay.x264-GRP.torrent")
    );
    assert!(
        release["publishDate"]
            .as_str()
            .unwrap()
            .starts_with("2026-11-22")
    );
    let download = release["downloadUrl"].as_str().expect("downloadUrl");
    let magnet_link = release["magnetUrl"].as_str().expect("magnetUrl");
    assert!(
        download.starts_with(&format!("http://{HOST}/prowlarr/{indexer_id}/download?")),
        "{download}"
    );
    assert_eq!(
        query_value(download, "apikey").as_deref(),
        Some(key.as_str())
    );
    assert_eq!(
        release["infoUrl"].as_str(),
        Some(download),
        "Comet needs a non-empty, secret-free infoUrl"
    );
    assert_eq!(release["id"], json!(0));

    let text = reply.text();
    assert!(!text.contains(UPSTREAM_KEY), "{text}");
    assert!(!text.contains(TRACKER_KEY), "{text}");
    assert!(!text.contains(&upstream.uri()), "{text}");
    assert!(!text.contains(&magnet), "{text}");
    assert!(magnet_link.starts_with(&format!("http://{HOST}/prowlarr/{indexer_id}/download?")));

    let fetched = app.get(download, None, Some("Lidarr/2.0")).await;
    assert_eq!(fetched.status, StatusCode::OK, "{}", fetched.text());
    assert_eq!(fetched.body, b"torrent-bytes");
    assert_eq!(
        fetched
            .headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
        Some("application/x-bittorrent")
    );
    let redirected = app.get(magnet_link, None, Some("Lidarr/2.0")).await;
    assert_eq!(redirected.status, StatusCode::FOUND);
    assert_eq!(
        redirected
            .headers
            .get(header::LOCATION)
            .and_then(|value| value.to_str().ok()),
        Some(magnet.as_str())
    );

    let rows = app.wait_for_rows(3).await;
    assert!(
        rows.iter()
            .any(|row| row.indexer_id == Some(indexer_id) && row.source == "lidarr"),
        "{rows:?}"
    );
    assert!(
        rows.iter().any(|row| row.indexer_id == Some(indexer_id)
            && row.kind == "search"
            && row.outcome == "ok"),
        "{rows:?}"
    );
}

#[tokio::test]
async fn search_filters_types_paging_and_indexer_ids() {
    let upstream = MockServer::start().await;
    let download_url = format!("{}/dl/file.torrent", upstream.uri());
    let magnet = format!("magnet:?xt=urn:btih:{HASH}");
    let feed = torrent_feed(&download_url, &magnet, "guid-1", "The.Matrix.1999.1080p");
    let two_items = feed.replace(
        "</channel>",
        &format!(
            r#"<item>
      <title>The.Matrix.1999.2160p</title>
      <guid>guid-2</guid>
      <pubDate>Sun, 22 Nov 2026 18:30:00 +0000</pubDate>
      <link>{}</link>
      <enclosure url="{}" length="100" type="application/x-bittorrent" />
      <torznab:attr name="category" value="2040" />
      <torznab:attr name="seeders" value="10" />
    </item></channel>"#,
            escape_attr(&download_url),
            escape_attr(&download_url)
        ),
    );
    mount_caps(&upstream, JACKETT_CAPS).await;
    Mock::given(method("GET"))
        .and(query_param("apikey", UPSTREAM_KEY))
        .and(query_param("t", "search"))
        .and(query_param("q", "Matrix"))
        .and(query_param("cat", "2000"))
        .and(query_param("limit", "1"))
        .and(query_param("offset", "2"))
        .respond_with(xml(&two_items))
        .expect(1)
        .mount(&upstream)
        .await;
    Mock::given(method("GET"))
        .and(query_param("apikey", UPSTREAM_KEY))
        .and(query_param("t", "movie"))
        .and(query_param("q", "Matrix"))
        .respond_with(xml(&feed))
        .expect(1)
        .mount(&upstream)
        .await;
    Mock::given(method("GET"))
        .and(query_param("apikey", UPSTREAM_KEY))
        .and(query_param("t", "search"))
        .and(query_param("q", "Missing"))
        .respond_with(xml(&feed))
        .mount(&upstream)
        .await;
    Mock::given(method("GET"))
        .and(query_param("apikey", UPSTREAM_KEY))
        .and(query_param("t", "search"))
        .and(query_param_is_missing("q"))
        .respond_with(xml(&two_items))
        .mount(&upstream)
        .await;

    let usenet = MockServer::start().await;
    let nzb_url = format!("{}/nzbs/file?apikey={UPSTREAM_KEY}", usenet.uri());
    let nzb_feed = newznab_feed(&nzb_url, "Release.One");
    mount_caps(&usenet, NZBGEEK_CAPS).await;
    Mock::given(method("GET"))
        .and(query_param("apikey", UPSTREAM_KEY))
        .and(query_param("t", "search"))
        .respond_with(xml(&nzb_feed))
        .mount(&usenet)
        .await;

    let app = App::new().await;
    let torrent_id = app
        .add_indexer("Torrent", "torznab", &upstream.uri(), json!([2000]))
        .await;
    let usenet_id = app
        .add_indexer("Usenet", "newznab", &usenet.uri(), json!([5000]))
        .await;
    let key = app.create_key(&["search:run", "release:grab"]).await;

    let paged = app
        .get(
            &format!(
                "/prowlarr/api/v1/search?query=Matrix&type=search&indexerIds={torrent_id}&categories=2000&limit=1&offset=2"
            ),
            Some(&key),
            None,
        )
        .await;
    assert_eq!(paged.status, StatusCode::OK, "{}", paged.text());
    assert_eq!(paged.json().as_array().unwrap().len(), 1);

    let movie = app
        .get(
            &format!("/prowlarr/api/v1/search?query=Matrix&type=movie&indexerIds={torrent_id}"),
            Some(&key),
            None,
        )
        .await;
    assert_eq!(movie.status, StatusCode::OK, "{}", movie.text());
    assert_eq!(movie.json().as_array().unwrap().len(), 1);

    let only_usenet = app
        .get(
            "/prowlarr/api/v1/search?query=Matrix&type=search&indexerIds=-1",
            Some(&key),
            None,
        )
        .await;
    assert_eq!(only_usenet.status, StatusCode::OK, "{}", only_usenet.text());
    let usenet_releases = only_usenet.json();
    assert_eq!(usenet_releases.as_array().unwrap().len(), 1);
    assert_eq!(usenet_releases[0]["indexerId"], json!(usenet_id));
    assert_eq!(usenet_releases[0]["protocol"], json!("usenet"));

    let only_torrent = app
        .get(
            "/prowlarr/api/v1/search?query=Missing&type=search&indexerIds=-2",
            Some(&key),
            None,
        )
        .await;
    assert_eq!(
        only_torrent.status,
        StatusCode::OK,
        "{}",
        only_torrent.text()
    );
    let torrent_releases = only_torrent.json();
    assert_eq!(torrent_releases[0]["indexerId"], json!(torrent_id));

    let both = app
        .get(
            &format!(
                "/prowlarr/api/v1/search?query=Missing&type=search&indexerIds={torrent_id},{usenet_id}"
            ),
            Some(&key),
            None,
        )
        .await;
    assert_eq!(both.status, StatusCode::OK, "{}", both.text());
    assert_eq!(both.json().as_array().unwrap().len(), 2);

    let unavailable = app
        .get(
            "/prowlarr/api/v1/search?query=Missing&indexerIds=99999",
            Some(&key),
            None,
        )
        .await;
    assert_eq!(unavailable.status, StatusCode::BAD_REQUEST);
    assert!(
        unavailable.text().contains("selected indexers"),
        "{}",
        unavailable.text()
    );

    let bad_limit = app
        .get(
            "/prowlarr/api/v1/search?query=Missing&limit=-1",
            Some(&key),
            None,
        )
        .await;
    assert_eq!(bad_limit.status, StatusCode::BAD_REQUEST);

    let limited = app
        .get(
            &format!("/prowlarr/api/v1/search?limit=0&indexerIds={torrent_id}"),
            Some(&key),
            None,
        )
        .await;
    assert_eq!(limited.status, StatusCode::OK);
    assert_eq!(limited.json(), json!([]));

    let latest = app
        .get(
            &format!("/prowlarr/api/v1/search?type=search&indexerIds={torrent_id}"),
            Some(&key),
            None,
        )
        .await;
    assert_eq!(latest.status, StatusCode::OK, "{}", latest.text());
    assert_eq!(latest.json().as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn search_limits_backoff_and_indexer_status_apply() {
    let upstream = MockServer::start().await;
    let download_url = format!("{}/dl/file.torrent", upstream.uri());
    let magnet = format!("magnet:?xt=urn:btih:{HASH}");
    let feed = torrent_feed(&download_url, &magnet, "guid-1", "Release");
    mount_caps(&upstream, JACKETT_CAPS).await;
    Mock::given(method("GET"))
        .and(query_param("apikey", UPSTREAM_KEY))
        .and(query_param("t", "search"))
        .respond_with(xml(&feed))
        .expect(1)
        .mount(&upstream)
        .await;

    let app = App::new().await;
    let indexer_id = app
        .add_indexer("Tracker", "torznab", &upstream.uri(), json!([2000]))
        .await;
    let key = app.create_key(&["search:run"]).await;
    app.patch_indexer(
        indexer_id,
        json!({ "queryLimit": 1, "queryLimitPeriod": "hour" }),
    )
    .await;

    let first = app
        .get(
            &format!("/prowlarr/api/v1/search?query=Release&type=search&indexerIds={indexer_id}"),
            Some(&key),
            None,
        )
        .await;
    assert_eq!(first.status, StatusCode::OK, "{}", first.text());
    assert_eq!(first.json().as_array().unwrap().len(), 1);

    let limited = app
        .get(
            &format!("/prowlarr/api/v1/search?query=Release&type=search&indexerIds={indexer_id}"),
            Some(&key),
            None,
        )
        .await;
    assert_eq!(limited.status, StatusCode::OK, "{}", limited.text());
    assert_eq!(limited.json(), json!([]));

    // A failing indexer is backed off, reported by indexerstatus, and skipped.
    let failing = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(500))
        .expect(1)
        .mount(&failing)
        .await;
    let failing_id = app
        .add_indexer("Failing", "torznab", &failing.uri(), json!([2000]))
        .await;
    let failed = app
        .get(
            &format!("/prowlarr/api/v1/search?query=Release&type=search&indexerIds={failing_id}"),
            Some(&key),
            None,
        )
        .await;
    assert_eq!(failed.status, StatusCode::OK, "{}", failed.text());
    assert_eq!(failed.json(), json!([]));
    let statuses = app
        .get("/prowlarr/api/v1/indexerstatus", Some(&key), None)
        .await;
    // The key has only search:run, so indexerstatus is forbidden.
    assert_eq!(statuses.status, StatusCode::FORBIDDEN);
    let read = app.create_key(&["indexers:read"]).await;
    let statuses = app
        .get("/prowlarr/api/v1/indexerstatus", Some(&read), None)
        .await;
    assert_eq!(statuses.status, StatusCode::OK, "{}", statuses.text());
    let body = statuses.json();
    let items = body.as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_schema("IndexerStatusResource", &items[0]);
    assert_eq!(items[0]["indexerId"], json!(failing_id));
    assert!(items[0]["disabledTill"].is_string());
    let skipped = app
        .get(
            &format!("/prowlarr/api/v1/search?query=Release&type=search&indexerIds={failing_id}"),
            Some(&key),
            None,
        )
        .await;
    assert_eq!(skipped.status, StatusCode::OK);
    assert_eq!(skipped.json(), json!([]));
}

#[tokio::test]
async fn unsupported_endpoints_and_methods_return_404() {
    let app = App::new().await;
    let key = app.create_key(&["indexers:read", "search:run"]).await;
    for (method, path) in [
        (Method::GET, "/prowlarr/api/v1/command"),
        (Method::GET, "/prowlarr/api/v1/downloadclient"),
        (Method::GET, "/prowlarr/api/v1/health"),
        (Method::GET, "/prowlarr/api/v1/nope"),
        (Method::POST, "/prowlarr/api/v1/indexer"),
        (Method::PUT, "/prowlarr/api/v1/indexer/1"),
        (Method::DELETE, "/prowlarr/api/v1/search"),
        (Method::GET, "/prowlarr/api/v1/indexer/1/newznab"),
        (Method::GET, "/prowlarr/nope"),
    ] {
        let reply = app.request(method.clone(), path, Some(&key), None).await;
        assert_eq!(
            reply.status,
            StatusCode::NOT_FOUND,
            "{method} {path}: {}",
            reply.text()
        );
    }
    let unauthenticated = app
        .request(Method::GET, "/prowlarr/api/v1/nope", None, None)
        .await;
    assert_eq!(unauthenticated.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn search_refunds_unavailable_modes_and_keeps_the_failure_count() {
    let upstream = MockServer::start().await;
    let download_url = format!("{}/dl/file.torrent", upstream.uri());
    let magnet = format!("magnet:?xt=urn:btih:{HASH}");
    let feed = torrent_feed(&download_url, &magnet, "guid-1", "Release");
    mount_caps(&upstream, JACKETT_CAPS).await;
    Mock::given(method("GET"))
        .and(query_param("apikey", UPSTREAM_KEY))
        .and(query_param("t", "search"))
        .and(query_param("q", "Release"))
        .respond_with(xml(&feed))
        .expect(2)
        .mount(&upstream)
        .await;
    for mode in ["music", "book"] {
        Mock::given(method("GET"))
            .and(query_param("t", mode))
            .respond_with(xml(&feed))
            .expect(0)
            .mount(&upstream)
            .await;
    }

    let app = App::new().await;
    let indexer_id = app
        .add_indexer("Tracker", "torznab", &upstream.uri(), json!([2000]))
        .await;
    app.patch_indexer(
        indexer_id,
        json!({ "queryLimit": 2, "queryLimitPeriod": "hour" }),
    )
    .await;
    let key = app.create_key(&["search:run"]).await;

    let first = app
        .get(
            &format!("/prowlarr/api/v1/search?query=Release&type=search&indexerIds={indexer_id}"),
            Some(&key),
            None,
        )
        .await;
    assert_eq!(first.status, StatusCode::OK, "{}", first.text());
    assert_eq!(first.json().as_array().unwrap().len(), 1);

    let stored = db::indexers::find(&app.state.db, indexer_id)
        .await
        .unwrap()
        .unwrap();
    let mut active: db::entities::indexers::ActiveModel = stored.model.into();
    active.consecutive_failures = Set(3);
    active.update(&app.state.db).await.unwrap();

    let music = app
        .get(
            &format!("/prowlarr/api/v1/search?query=Release&type=music&indexerIds={indexer_id}"),
            Some(&key),
            None,
        )
        .await;
    assert_eq!(music.status, StatusCode::OK, "{}", music.text());
    assert_eq!(music.json(), json!([]));
    let stored = db::indexers::find(&app.state.db, indexer_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        stored.model.consecutive_failures, 3,
        "an unavailable mode must not record a success"
    );

    let second = app
        .get(
            &format!("/prowlarr/api/v1/search?query=Release&type=search&indexerIds={indexer_id}"),
            Some(&key),
            None,
        )
        .await;
    assert_eq!(second.status, StatusCode::OK, "{}", second.text());
    assert_eq!(
        second.json().as_array().unwrap().len(),
        1,
        "the unavailable mode must not consume a query"
    );
    upstream.verify().await;
}

#[tokio::test]
async fn search_drops_releases_without_a_link_before_choosing_a_duplicate_guid() {
    let blank = MockServer::start().await;
    let blank_feed = torrent_feed("", "", "same-guid", "Blank Link");
    mount_caps(&blank, JACKETT_CAPS).await;
    Mock::given(method("GET"))
        .and(query_param("apikey", UPSTREAM_KEY))
        .and(query_param("t", "search"))
        .respond_with(xml(&blank_feed))
        .mount(&blank)
        .await;

    let good = MockServer::start().await;
    let download_url = format!("{}/dl/file.torrent", good.uri());
    let magnet = format!("magnet:?xt=urn:btih:{HASH}");
    let good_feed = torrent_feed(&download_url, &magnet, "same-guid", "Good Link");
    mount_caps(&good, JACKETT_CAPS).await;
    Mock::given(method("GET"))
        .and(query_param("apikey", UPSTREAM_KEY))
        .and(query_param("t", "search"))
        .respond_with(xml(&good_feed))
        .mount(&good)
        .await;

    let app = App::new().await;
    let low_priority = app
        .add_indexer("Blank", "torznab", &blank.uri(), json!([2000]))
        .await;
    let high_priority = app
        .add_indexer("Good", "torznab", &good.uri(), json!([2000]))
        .await;
    app.patch_indexer(low_priority, json!({ "priority": 10 }))
        .await;
    app.patch_indexer(high_priority, json!({ "priority": 20 }))
        .await;
    let key = app.create_key(&["search:run", "release:grab"]).await;

    let reply = app
        .get(
            &format!(
                "/prowlarr/api/v1/search?query=Matrix&type=search&indexerIds={low_priority},{high_priority}"
            ),
            Some(&key),
            None,
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let releases = reply.json();
    let releases = releases.as_array().unwrap();
    assert_eq!(releases.len(), 1, "{releases:?}");
    assert_eq!(releases[0]["indexerId"], json!(high_priority));
    assert_eq!(releases[0]["title"], json!("Good Link"));
}

#[tokio::test]
async fn search_handles_tv_music_and_book_modes() {
    let torznab = MockServer::start().await;
    let download_url = format!("{}/dl/file.torrent", torznab.uri());
    let magnet = format!("magnet:?xt=urn:btih:{HASH}");
    let feed = torrent_feed(&download_url, &magnet, "guid-tv", "Show.S01E01");
    mount_caps(&torznab, JACKETT_CAPS).await;
    Mock::given(method("GET"))
        .and(query_param("apikey", UPSTREAM_KEY))
        .and(query_param("t", "tvsearch"))
        .and(query_param("q", "Show"))
        .respond_with(xml(&feed))
        .expect(1)
        .mount(&torznab)
        .await;
    for mode in ["music", "book", "audio"] {
        Mock::given(method("GET"))
            .and(query_param("t", mode))
            .respond_with(xml(&feed))
            .expect(0)
            .mount(&torznab)
            .await;
    }

    let newznab = MockServer::start().await;
    let nzb_url = format!("{}/nzbs/file?apikey={UPSTREAM_KEY}", newznab.uri());
    let nzb_feed = newznab_feed(&nzb_url, "Music Release");
    mount_caps(&newznab, NZBGEEK_CAPS).await;
    for query in ["Song", "Book"] {
        Mock::given(method("GET"))
            .and(query_param("apikey", UPSTREAM_KEY))
            .and(query_param("t", "search"))
            .and(query_param("q", query))
            .respond_with(xml(&nzb_feed))
            .expect(1)
            .mount(&newznab)
            .await;
    }

    let app = App::new().await;
    let torrent_id = app
        .add_indexer("Torrent", "torznab", &torznab.uri(), json!([5000]))
        .await;
    let usenet_id = app
        .add_indexer("Usenet", "newznab", &newznab.uri(), json!([5000]))
        .await;
    let key = app.create_key(&["search:run", "release:grab"]).await;

    let tv = app
        .get(
            &format!("/prowlarr/api/v1/search?query=Show&type=tvsearch&indexerIds={torrent_id}"),
            Some(&key),
            None,
        )
        .await;
    assert_eq!(tv.status, StatusCode::OK, "{}", tv.text());
    assert_eq!(tv.json().as_array().unwrap().len(), 1);

    for mode in ["music", "book"] {
        let unavailable = app
            .get(
                &format!("/prowlarr/api/v1/search?query=Song&type={mode}&indexerIds={torrent_id}"),
                Some(&key),
                None,
            )
            .await;
        assert_eq!(
            unavailable.status,
            StatusCode::OK,
            "{}: {}",
            mode,
            unavailable.text()
        );
        assert_eq!(unavailable.json(), json!([]), "{mode}");
    }

    let music = app
        .get(
            &format!("/prowlarr/api/v1/search?query=Song&type=music&indexerIds={usenet_id}"),
            Some(&key),
            None,
        )
        .await;
    assert_eq!(music.status, StatusCode::OK, "{}", music.text());
    assert_eq!(music.json().as_array().unwrap().len(), 1);

    let book = app
        .get(
            &format!("/prowlarr/api/v1/search?query=Book&type=book&indexerIds={usenet_id}"),
            Some(&key),
            None,
        )
        .await;
    assert_eq!(book.status, StatusCode::OK, "{}", book.text());
    assert_eq!(book.json().as_array().unwrap().len(), 1);
    torznab.verify().await;
    newznab.verify().await;
}

#[tokio::test]
async fn a_search_download_link_needs_release_grab_and_indexer_routes_check_auth() {
    let upstream = MockServer::start().await;
    let download_url = format!("{}/dl/file.torrent", upstream.uri());
    let magnet = format!("magnet:?xt=urn:btih:{HASH}");
    let feed = torrent_feed(&download_url, &magnet, "guid-1", "Release");
    mount_caps(&upstream, JACKETT_CAPS).await;
    Mock::given(method("GET"))
        .and(query_param("apikey", UPSTREAM_KEY))
        .and(query_param("t", "search"))
        .respond_with(xml(&feed))
        .mount(&upstream)
        .await;

    let app = App::new().await;
    let indexer_id = app
        .add_indexer("Tracker", "torznab", &upstream.uri(), json!([2000]))
        .await;
    let search_only = app.create_key(&["search:run"]).await;
    let reader = app.create_key(&["indexers:read"]).await;

    let reply = app
        .get(
            &format!("/prowlarr/api/v1/search?query=Release&type=search&indexerIds={indexer_id}"),
            Some(&search_only),
            None,
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let download = reply.json()[0]["downloadUrl"]
        .as_str()
        .expect("downloadUrl")
        .to_owned();
    let fetched = app.get(&download, None, None).await;
    assert_eq!(fetched.status, StatusCode::FORBIDDEN);

    let no_key = app
        .get(
            &format!("/prowlarr/api/v1/indexer/{indexer_id}"),
            None,
            None,
        )
        .await;
    assert_eq!(no_key.status, StatusCode::UNAUTHORIZED);
    let forbidden = app
        .get(
            &format!("/prowlarr/api/v1/indexer/{indexer_id}"),
            Some(&search_only),
            None,
        )
        .await;
    assert_eq!(forbidden.status, StatusCode::FORBIDDEN);
    let allowed = app
        .get(
            &format!("/prowlarr/api/v1/indexer/{indexer_id}"),
            Some(&reader),
            None,
        )
        .await;
    assert_eq!(allowed.status, StatusCode::OK);
    let status_no_key = app.get("/prowlarr/api/v1/indexerstatus", None, None).await;
    assert_eq!(status_no_key.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn search_validates_parameters_and_accepts_repeated_values() {
    let first = MockServer::start().await;
    let first_url = format!("{}/dl/first.torrent", first.uri());
    let first_feed = torrent_feed(
        &first_url,
        &format!("magnet:?xt=urn:btih:{HASH}"),
        "guid-first",
        "First",
    );
    mount_caps(&first, JACKETT_CAPS).await;
    Mock::given(method("GET"))
        .and(query_param("apikey", UPSTREAM_KEY))
        .and(query_param("t", "search"))
        .and(query_param("q", "Matrix"))
        .and(query_param("cat", "2000,5000"))
        .respond_with(xml(&first_feed))
        .expect(1)
        .mount(&first)
        .await;

    let second = MockServer::start().await;
    let second_url = format!("{}/dl/second.torrent", second.uri());
    let second_feed = torrent_feed(
        &second_url,
        &format!("magnet:?xt=urn:btih:{HASH}"),
        "guid-second",
        "Second",
    );
    mount_caps(&second, JACKETT_CAPS).await;
    Mock::given(method("GET"))
        .and(query_param("apikey", UPSTREAM_KEY))
        .and(query_param("t", "search"))
        .and(query_param("q", "Matrix"))
        .and(query_param("cat", "2000,5000"))
        .respond_with(xml(&second_feed))
        .expect(1)
        .mount(&second)
        .await;

    let app = App::new().await;
    let first_id = app
        .add_indexer("First", "torznab", &first.uri(), json!([2000, 5000]))
        .await;
    let second_id = app
        .add_indexer("Second", "torznab", &second.uri(), json!([2000, 5000]))
        .await;
    let key = app.create_key(&["search:run"]).await;

    let repeated = app
        .get(
            &format!(
                "/prowlarr/api/v1/search?query=Matrix&type=search&categories=2000&categories=5000&indexerIds={first_id}&indexerIds={second_id}"
            ),
            Some(&key),
            None,
        )
        .await;
    assert_eq!(repeated.status, StatusCode::OK, "{}", repeated.text());
    assert_eq!(repeated.json().as_array().unwrap().len(), 2);
    first.verify().await;
    second.verify().await;

    for query in [
        "categories=0",
        "categories=not-a-number",
        "offset=-1",
        "offset=not-a-number",
        "indexerIds=not-a-number",
        "indexerIds=0",
    ] {
        let reply = app
            .get(
                &format!("/prowlarr/api/v1/search?query=Matrix&{query}"),
                Some(&key),
                None,
            )
            .await;
        assert_eq!(
            reply.status,
            StatusCode::BAD_REQUEST,
            "{query}: {}",
            reply.text()
        );
    }
}

#[tokio::test]
async fn indexer_capabilities_use_cached_caps_without_extra_requests() {
    let upstream = MockServer::start().await;
    let download_url = format!("{}/dl/file.torrent", upstream.uri());
    let feed = torrent_feed(
        &download_url,
        &format!("magnet:?xt=urn:btih:{HASH}"),
        "guid-1",
        "Release",
    );
    Mock::given(method("GET"))
        .and(query_param("apikey", UPSTREAM_KEY))
        .and(query_param("t", "caps"))
        .respond_with(xml(JACKETT_CAPS))
        .expect(1)
        .mount(&upstream)
        .await;
    Mock::given(method("GET"))
        .and(query_param("apikey", UPSTREAM_KEY))
        .and(query_param("t", "search"))
        .respond_with(xml(&feed))
        .mount(&upstream)
        .await;

    let app = App::new().await;
    let indexer_id = app
        .add_indexer("Tracker", "torznab", &upstream.uri(), json!([2000, 5000]))
        .await;
    let read = app.create_key(&["indexers:read"]).await;
    let search = app.create_key(&["search:run"]).await;

    let before = app
        .get(
            &format!("/prowlarr/api/v1/indexer/{indexer_id}"),
            Some(&read),
            None,
        )
        .await;
    assert_eq!(before.status, StatusCode::OK, "{}", before.text());
    let capabilities = &before.json()["capabilities"];
    assert_eq!(capabilities["supportsRawSearch"], json!(false));
    assert_eq!(capabilities["searchParams"], json!([]));
    assert_eq!(capabilities["tvSearchParams"], json!([]));
    assert_eq!(capabilities["movieSearchParams"], json!([]));
    assert_eq!(capabilities["musicSearchParams"], json!([]));
    assert_eq!(capabilities["bookSearchParams"], json!([]));
    assert_eq!(capabilities["limitsMax"], Value::Null);
    assert_eq!(capabilities["limitsDefault"], Value::Null);

    let searched = app
        .get(
            &format!("/prowlarr/api/v1/search?query=Release&indexerIds={indexer_id}"),
            Some(&search),
            None,
        )
        .await;
    assert_eq!(searched.status, StatusCode::OK, "{}", searched.text());

    let after = app
        .get(
            &format!("/prowlarr/api/v1/indexer/{indexer_id}"),
            Some(&read),
            None,
        )
        .await;
    assert_eq!(after.status, StatusCode::OK, "{}", after.text());
    let body = after.json();
    assert_schema("IndexerResource", &body);
    let capabilities = &body["capabilities"];
    assert_eq!(capabilities["supportsRawSearch"], json!(true));
    assert_eq!(capabilities["searchParams"], json!(["q"]));
    assert_eq!(
        capabilities["tvSearchParams"],
        json!(["q", "season", "ep", "imdbId", "tvdbId", "rId"])
    );
    assert_eq!(
        capabilities["movieSearchParams"],
        json!(["q", "imdbId", "tmdbId"])
    );
    assert_eq!(capabilities["musicSearchParams"], json!([]));
    assert_eq!(capabilities["bookSearchParams"], json!([]));
    upstream.verify().await;
}

#[tokio::test]
async fn search_refunds_a_local_unsupported_error() {
    const CAPS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<caps>
  <searching>
    <search available="no" supportedParams="" />
  </searching>
  <categories>
    <category id="2000" name="Movies" />
  </categories>
</caps>"#;
    let upstream = MockServer::start().await;
    mount_caps(&upstream, CAPS).await;
    let app = App::new().await;
    let indexer_id = app
        .add_indexer("Tracker", "torznab", &upstream.uri(), json!([2000]))
        .await;
    app.patch_indexer(
        indexer_id,
        json!({ "queryLimit": 1, "queryLimitPeriod": "hour" }),
    )
    .await;
    let key = app.create_key(&["search:run"]).await;

    let reply = app
        .get(
            &format!("/prowlarr/api/v1/search?query=Anything&type=search&indexerIds={indexer_id}"),
            Some(&key),
            None,
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(reply.json(), json!([]));

    let mut used = None;
    for _ in 0..200 {
        let rows = db::indexer_usage::list_all(&app.state.db).await.unwrap();
        if let Some(row) = rows
            .iter()
            .find(|row| row.indexer_id == indexer_id && row.kind == "query")
        {
            used = Some(row.used);
            if row.used == 0 {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(used, Some(0), "a local failure must refund the query");
}

#[tokio::test]
async fn definition_search_refunds_an_unavailable_mode_query() {
    let tracker = MockServer::start().await;
    crate::definition_support::mount_tracker(
        &tracker,
        crate::definition_support::html_feed(
            "The.Matrix.1999.1080p",
            "1",
            "10 GB",
            "50",
            "2026-11-22T18:30:00Z",
        ),
    )
    .await;
    let app = App::new().await;
    crate::definition_support::store_definition(
        &app.state,
        "tracker",
        crate::definition_support::DEFINITION,
    )
    .await;
    let indexer_id = crate::definition_support::add_indexer(
        &app.state,
        "Definition Tracker",
        "tracker",
        &tracker,
        json!([2000]),
        json!([]),
    )
    .await;
    let stored = db::indexers::find(&app.state.db, indexer_id)
        .await
        .unwrap()
        .unwrap();
    let mut active: db::entities::indexers::ActiveModel = stored.model.into();
    active.query_limit = Set(1);
    active.query_limit_period = Set("hour".to_owned());
    active.update(&app.state.db).await.unwrap();
    let key = app.create_key(&["search:run", "release:grab"]).await;

    let music = app
        .get(
            &format!("/prowlarr/api/v1/search?query=Song&type=music&indexerIds={indexer_id}"),
            Some(&key),
            None,
        )
        .await;
    assert_eq!(music.status, StatusCode::OK, "{}", music.text());
    assert_eq!(music.json(), json!([]));

    let search = app
        .get(
            &format!("/prowlarr/api/v1/search?query=Matrix&type=search&indexerIds={indexer_id}"),
            Some(&key),
            None,
        )
        .await;
    assert_eq!(search.status, StatusCode::OK, "{}", search.text());
    assert_eq!(
        search.json().as_array().unwrap().len(),
        1,
        "the unavailable mode must not consume the definition indexer limit"
    );
}
