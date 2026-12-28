use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;
use unseenarr_core::http::OutboundClient;
use unseenarr_core::metadata::{
    EpisodeDetails, MetadataError, SeasonDetails, SeasonSummary, ShowDetails, ShowSummary,
    TvMetadataProvider,
};
use wiremock::matchers::{header as wm_header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const HOST: &str = "unseenarr.test";
const ORIGIN: &str = "http://unseenarr.test";
const PASSWORD: &str = "correct horse";
const KEY: &str = "fixture-key-0123456789abcdef";
const TVDB_KEY: &str = "tvdb-test-key";

const TVDB_LOGIN: &str = include_str!("../../../fixtures/tvdb/login.json");
const TVDB_SEARCH: &str = include_str!("../../../fixtures/tvdb/search_series.json");
const TVDB_EXTENDED: &str = include_str!("../../../fixtures/tvdb/series_extended.json");
const TVDB_EPISODES: &str = include_str!("../../../fixtures/tvdb/episodes_default.json");
const TVDB_REMOTEID: &str = include_str!("../../../fixtures/tvdb/remoteid_imdb.json");

struct App {
    router: Router,
    state: AppState,
    owner: String,
    _dir: TempDir,
}

impl App {
    async fn new(tmdb: &MockServer, tvdb: &MockServer) -> Self {
        let (db, dir) = db::testing::temp_db().await;
        let mut state = AppState::new(db, "test secret", None).await.unwrap();
        state.tmdb_base_url = tmdb.uri();
        state.tvdb_base_url = tvdb.uri();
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

fn json_body(body: &str, status: u16) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_raw(body.as_bytes().to_vec(), "application/json")
}

fn tvdb(server: &MockServer) -> unseenarr_core::tvdb::TvdbClient {
    unseenarr_core::tvdb::TvdbClient::new(OutboundClient::new().unwrap(), &server.uri(), "test-key")
}

async fn mount_login(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path("/login"))
        .respond_with(json_body(TVDB_LOGIN, 200))
        .mount(server)
        .await;
}

#[tokio::test]
async fn tvdb_search_maps_both_ids() {
    let server = MockServer::start().await;
    mount_login(&server).await;
    Mock::given(method("GET"))
        .and(path("/search"))
        .and(query_param("type", "series"))
        .and(wm_header("authorization", "Bearer test-token"))
        .respond_with(json_body(TVDB_SEARCH, 200))
        .mount(&server)
        .await;

    let found = tvdb(&server).search_shows("Harbour").await.unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].tvdb_id, Some(9001));
    assert_eq!(found[0].tmdb_id, 8001);
    assert_eq!(found[0].title, "Harbour Lights");
    assert_eq!(found[0].original_language.as_deref(), Some("ja"));
    assert_eq!(found[0].poster_path.as_deref(), Some("/harbour.jpg"));
}

#[tokio::test]
async fn tvdb_search_shows_reads_primary_language() {
    let server = MockServer::start().await;
    mount_login(&server).await;
    Mock::given(method("GET"))
        .and(path("/search"))
        .and(query_param("type", "series"))
        .respond_with(json_body(TVDB_SEARCH, 200))
        .mount(&server)
        .await;

    let found = tvdb(&server).search_shows("Harbour").await.unwrap();

    assert_eq!(found.len(), 1);
    assert_eq!(found[0].original_language.as_deref(), Some("ja"));
    assert_eq!(found[0].first_air_date.as_deref(), Some("2020-03-15"));
}

#[tokio::test]
async fn tvdb_details_by_tvdb_id_maps_external_ids() {
    let server = MockServer::start().await;
    mount_login(&server).await;
    Mock::given(method("GET"))
        .and(path("/series/9001/extended"))
        .respond_with(json_body(TVDB_EXTENDED, 200))
        .mount(&server)
        .await;

    let details = tvdb(&server).show_details_by_tvdb_id(9001).await.unwrap();
    assert_eq!(details.tvdb_id, Some(9001));
    assert_eq!(details.imdb_id.as_deref(), Some("tt9000001"));
    assert_eq!(details.summary.tmdb_id, 8001);
    assert_eq!(details.summary.original_language.as_deref(), Some("ja"));
    assert_eq!(details.status, "continuing");
    assert_eq!(details.runtime_minutes, Some(45));
    assert_eq!(details.network.as_deref(), Some("ExampleNet"));
    assert_eq!(details.genres, ["Drama"]);
    let seasons: Vec<i32> = details.seasons.iter().map(|s| s.season_number).collect();
    assert_eq!(seasons, [1, 2]);
}

#[tokio::test]
async fn tvdb_find_by_imdb_uses_remoteid() {
    let server = MockServer::start().await;
    mount_login(&server).await;
    Mock::given(method("GET"))
        .and(path("/search/remoteid/tt9000001"))
        .respond_with(json_body(TVDB_REMOTEID, 200))
        .mount(&server)
        .await;

    let found = tvdb(&server)
        .find_shows_by_imdb_id("tt9000001")
        .await
        .unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].tvdb_id, Some(9001));
}

#[tokio::test]
async fn tvdb_season_by_tvdb_id_maps_episode_ids() {
    let server = MockServer::start().await;
    mount_login(&server).await;
    Mock::given(method("GET"))
        .and(path("/series/9001/episodes/default"))
        .and(query_param("season", "1"))
        .respond_with(json_body(TVDB_EPISODES, 200))
        .mount(&server)
        .await;

    let season = tvdb(&server).season_by_tvdb_id(9001, 1).await.unwrap();
    assert_eq!(season.episodes.len(), 2);
    assert_eq!(season.episodes[0].tvdb_id, Some(9101));
    assert_eq!(season.episodes[0].tmdb_id, 0);
    assert_eq!(season.episodes[0].episode_number, 1);
    assert_eq!(season.episodes[0].absolute_number, Some(1));
    assert_eq!(season.episodes[1].absolute_number, Some(3));
    assert_eq!(season.episodes[0].air_date.as_deref(), Some("2020-03-15"));
}

#[tokio::test]
async fn tvdb_login_failure_is_unauthorized() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/login"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;

    assert_eq!(
        tvdb(&server).search_shows("Harbour").await.unwrap_err(),
        MetadataError::Unauthorized
    );
}

#[tokio::test]
async fn tvdb_429_then_200_succeeds_after_retry() {
    let server = MockServer::start().await;
    // Login is rate limited once, then succeeds.
    Mock::given(method("POST"))
        .and(path("/login"))
        .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "0"))
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    mount_login(&server).await;
    // The search itself is rate limited once, then succeeds.
    Mock::given(method("GET"))
        .and(path("/search"))
        .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "0"))
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/search"))
        .respond_with(json_body(TVDB_SEARCH, 200))
        .expect(1)
        .mount(&server)
        .await;

    let found = tvdb(&server).search_shows("Harbour").await.unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].tvdb_id, Some(9001));
}

#[tokio::test]
async fn tvdb_clones_share_the_login_token() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/login"))
        .respond_with(json_body(TVDB_LOGIN, 200))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/search"))
        .respond_with(json_body(TVDB_SEARCH, 200))
        .expect(2)
        .mount(&server)
        .await;

    let client = tvdb(&server);
    let clone = client.clone();
    assert_eq!(client.search_shows("Harbour").await.unwrap().len(), 1);
    assert_eq!(clone.search_shows("Harbour").await.unwrap().len(), 1);
}

#[tokio::test]
async fn tvdb_persistent_429_ends_in_rate_limited() {
    let server = MockServer::start().await;
    mount_login(&server).await;
    // MAX_RETRIES (3) + 1 attempts, mirroring the TMDB client.
    Mock::given(method("GET"))
        .and(path("/search"))
        .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "0"))
        .expect(4)
        .mount(&server)
        .await;

    assert_eq!(
        tvdb(&server).search_shows("Harbour").await.unwrap_err(),
        MetadataError::RateLimited
    );
}

struct Failing;
struct EmptySearch;
struct Good;

fn good_summary() -> ShowSummary {
    ShowSummary {
        tmdb_id: 8001,
        tvdb_id: Some(9001),
        title: "Harbour Lights".into(),
        original_title: "Harbour Lights".into(),
        original_language: Some("ja".into()),
        overview: String::new(),
        first_air_date: Some("2020-03-15".into()),
        poster_path: None,
        genres: Vec::new(),
    }
}

fn good_details() -> ShowDetails {
    ShowDetails {
        summary: good_summary(),
        tvdb_id: Some(9001),
        imdb_id: Some("tt9000001".into()),
        status: "continuing".into(),
        runtime_minutes: Some(45),
        network: None,
        genres: Vec::new(),
        keywords: Vec::new(),
        alternative_titles: Vec::new(),
        seasons: vec![SeasonSummary {
            season_number: 1,
            title: "Season 1".into(),
            overview: String::new(),
            air_date: None,
            poster_path: None,
            episode_count: 0,
        }],
    }
}

#[async_trait::async_trait]
impl TvMetadataProvider for Failing {
    async fn search_shows(&self, _: &str) -> Result<Vec<ShowSummary>, MetadataError> {
        Err(MetadataError::Unavailable("down".into()))
    }
    async fn find_shows_by_imdb_id(&self, _: &str) -> Result<Vec<ShowSummary>, MetadataError> {
        Err(MetadataError::Unavailable("down".into()))
    }
    async fn find_shows_by_tvdb_id(&self, _: i32) -> Result<Vec<ShowSummary>, MetadataError> {
        Err(MetadataError::Unavailable("down".into()))
    }
    async fn show_details(&self, _: i32) -> Result<ShowDetails, MetadataError> {
        Err(MetadataError::Unavailable("down".into()))
    }
    async fn season(&self, _: i32, _: i32) -> Result<SeasonDetails, MetadataError> {
        Err(MetadataError::Unavailable("down".into()))
    }
}

#[async_trait::async_trait]
impl TvMetadataProvider for EmptySearch {
    async fn search_shows(&self, _: &str) -> Result<Vec<ShowSummary>, MetadataError> {
        Ok(Vec::new())
    }
    async fn find_shows_by_imdb_id(&self, _: &str) -> Result<Vec<ShowSummary>, MetadataError> {
        Err(MetadataError::NotFound)
    }
    async fn find_shows_by_tvdb_id(&self, _: i32) -> Result<Vec<ShowSummary>, MetadataError> {
        Err(MetadataError::NotFound)
    }
    async fn show_details(&self, _: i32) -> Result<ShowDetails, MetadataError> {
        Err(MetadataError::NotFound)
    }
    async fn season(&self, _: i32, _: i32) -> Result<SeasonDetails, MetadataError> {
        Err(MetadataError::NotFound)
    }
}

#[async_trait::async_trait]
impl TvMetadataProvider for Good {
    async fn search_shows(&self, _: &str) -> Result<Vec<ShowSummary>, MetadataError> {
        Ok(vec![good_summary()])
    }
    async fn find_shows_by_imdb_id(&self, _: &str) -> Result<Vec<ShowSummary>, MetadataError> {
        Ok(vec![good_summary()])
    }
    async fn find_shows_by_tvdb_id(&self, _: i32) -> Result<Vec<ShowSummary>, MetadataError> {
        Ok(vec![good_summary()])
    }
    async fn show_details(&self, _: i32) -> Result<ShowDetails, MetadataError> {
        Ok(good_details())
    }
    async fn season(&self, _: i32, _: i32) -> Result<SeasonDetails, MetadataError> {
        Ok(SeasonDetails {
            season_number: 1,
            episodes: vec![EpisodeDetails {
                tmdb_id: 0,
                tvdb_id: Some(9101),
                episode_number: 1,
                absolute_number: Some(1),
                title: "Pilot".into(),
                overview: String::new(),
                air_date: None,
                runtime_minutes: None,
            }],
        })
    }
}

#[tokio::test]
async fn ordered_fallback_skips_failing_and_empty() {
    let ordered = unseenarr_core::metadata::OrderedTvProviders {
        providers: vec![Box::new(Failing), Box::new(EmptySearch), Box::new(Good)],
    };
    let found = ordered.search_shows("Harbour").await.unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].tvdb_id, Some(9001));
    let details = ordered.show_details_by_tvdb_id(9001).await.unwrap();
    assert_eq!(details.tvdb_id, Some(9001));
}

async fn lookup_shows(app: &App, term: &str) -> (StatusCode, Value) {
    let uri = format!(
        "/api/v1/shows/lookup?term={}",
        term.replace(':', "%3A").replace(' ', "%20")
    );
    app.owner(Method::GET, &uri, None).await
}

async fn set_tmdb_key(app: &App) {
    db::settings::set_secret(
        &app.state.db,
        &app.state.secrets,
        "tmdb.api_key",
        &db::secret::Secret::new(KEY),
    )
    .await
    .unwrap();
}

async fn set_tvdb_key(app: &App) {
    db::settings::set_secret(
        &app.state.db,
        &app.state.secrets,
        "tvdb.api_key",
        &db::secret::Secret::new(TVDB_KEY),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn lookup_falls_back_to_tvdb_when_tmdb_fails() {
    let tmdb = MockServer::start().await;
    let tvdb = MockServer::start().await;
    let app = App::new(&tmdb, &tvdb).await;
    set_tmdb_key(&app).await;
    set_tvdb_key(&app).await;
    Mock::given(method("GET"))
        .and(path("/3/find/9001"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&tmdb)
        .await;
    Mock::given(method("POST"))
        .and(path("/login"))
        .respond_with(json_body(TVDB_LOGIN, 200))
        .mount(&tvdb)
        .await;
    Mock::given(method("GET"))
        .and(path("/series/9001/extended"))
        .respond_with(json_body(TVDB_EXTENDED, 200))
        .mount(&tvdb)
        .await;

    let (status, reply) = lookup_shows(&app, "tvdb:9001").await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply[0]["tvdbId"], 9001);
    assert_eq!(reply[0]["tmdbId"], 8001);
    assert_eq!(reply[0]["title"], "Harbour Lights");
}

#[tokio::test]
async fn tvdb_settings_put_get_masks_key_and_validates_order() {
    let tmdb = MockServer::start().await;
    let tvdb = MockServer::start().await;
    let app = App::new(&tmdb, &tvdb).await;

    let (status, reply) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/tvdb",
            Some(json!({ "apiKey": TVDB_KEY, "providerOrder": ["tvdb", "tmdb"] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let (status, reply) = app.owner(Method::GET, "/api/v1/settings/tvdb", None).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["hasApiKey"], true);
    assert_eq!(reply["providerOrder"], json!(["tvdb", "tmdb"]));
    assert!(!reply.to_string().contains(TVDB_KEY));

    let (status, reply) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/tvdb",
            Some(json!({ "providerOrder": ["tvdb"] })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
}

#[tokio::test]
async fn lookup_prefers_tvdb_when_order_is_tvdb_first() {
    let tmdb = MockServer::start().await;
    let tvdb = MockServer::start().await;
    let app = App::new(&tmdb, &tvdb).await;
    set_tmdb_key(&app).await;
    let (status, reply) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/tvdb",
            Some(json!({ "apiKey": TVDB_KEY, "providerOrder": ["tvdb", "tmdb"] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");

    Mock::given(method("GET"))
        .and(path("/3/search/tv"))
        .respond_with(json_body(
            r#"{"page":1,"results":[{"id":7001,"name":"Wrong Provider Show","original_name":"Wrong Provider Show","overview":"","first_air_date":"2021-01-01","poster_path":null}],"total_pages":1,"total_results":1}"#,
            200,
        ))
        .mount(&tmdb)
        .await;
    Mock::given(method("POST"))
        .and(path("/login"))
        .respond_with(json_body(TVDB_LOGIN, 200))
        .mount(&tvdb)
        .await;
    Mock::given(method("GET"))
        .and(path("/search"))
        .respond_with(json_body(TVDB_SEARCH, 200))
        .mount(&tvdb)
        .await;

    let (status, reply) = lookup_shows(&app, "Harbour").await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply[0]["title"], "Harbour Lights");
}

#[tokio::test]
async fn shows_lookup_failure_is_provider_neutral() {
    let tmdb = MockServer::start().await;
    let tvdb_server = MockServer::start().await;
    let app = App::new(&tmdb, &tvdb_server).await;
    set_tmdb_key(&app).await;
    set_tvdb_key(&app).await;
    Mock::given(method("GET"))
        .and(path("/3/find/9001"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&tmdb)
        .await;
    Mock::given(method("POST"))
        .and(path("/login"))
        .respond_with(json_body(TVDB_LOGIN, 200))
        .mount(&tvdb_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/series/9001/extended"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&tvdb_server)
        .await;

    let (status, reply) = lookup_shows(&app, "tvdb:9001").await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{reply}");
    assert_eq!(reply["code"], "provider_unavailable");
    assert!(!reply["title"].as_str().unwrap().contains("TMDB"));
    // The detail is the last provider's error text, and names TVDB.
    assert!(
        reply["detail"].as_str().unwrap().contains("TVDB"),
        "{reply}"
    );
    assert!(!reply.to_string().contains(KEY));
    assert!(!reply.to_string().contains(TVDB_KEY));
}

#[tokio::test]
async fn repeated_lookups_reuse_the_cached_tvdb_login() {
    let tmdb = MockServer::start().await;
    let tvdb_server = MockServer::start().await;
    let app = App::new(&tmdb, &tvdb_server).await;
    set_tvdb_key(&app).await;
    Mock::given(method("POST"))
        .and(path("/login"))
        .respond_with(json_body(TVDB_LOGIN, 200))
        .expect(1)
        .mount(&tvdb_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/search"))
        .respond_with(json_body(TVDB_SEARCH, 200))
        .expect(2)
        .mount(&tvdb_server)
        .await;

    for _ in 0..2 {
        let (status, reply) = lookup_shows(&app, "Harbour").await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        assert_eq!(reply[0]["title"], "Harbour Lights");
    }
}

#[tokio::test]
async fn changing_the_tvdb_key_logs_in_again() {
    let tmdb = MockServer::start().await;
    let tvdb_server = MockServer::start().await;
    let app = App::new(&tmdb, &tvdb_server).await;
    set_tvdb_key(&app).await;
    mount_login(&tvdb_server).await;
    Mock::given(method("GET"))
        .and(path("/search"))
        .respond_with(json_body(TVDB_SEARCH, 200))
        .mount(&tvdb_server)
        .await;

    let (status, reply) = lookup_shows(&app, "Harbour").await;
    assert_eq!(status, StatusCode::OK, "{reply}");

    let (status, reply) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/tvdb",
            Some(json!({ "apiKey": "tvdb-second-key" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");

    let (status, reply) = lookup_shows(&app, "Harbour").await;
    assert_eq!(status, StatusCode::OK, "{reply}");

    let requests = tvdb_server.received_requests().await.unwrap();
    let logins: Vec<String> = requests
        .iter()
        .filter(|request| request.url.path() == "/login")
        .map(|request| String::from_utf8_lossy(&request.body).into_owned())
        .collect();
    assert_eq!(logins.len(), 2, "{logins:?}");
    assert!(logins[0].contains(TVDB_KEY), "{logins:?}");
    assert!(logins[1].contains("tvdb-second-key"), "{logins:?}");
}

#[tokio::test]
async fn shows_lookup_without_any_key_is_provider_not_configured() {
    let tmdb = MockServer::start().await;
    let tvdb_server = MockServer::start().await;
    let app = App::new(&tmdb, &tvdb_server).await;

    let (status, reply) = lookup_shows(&app, "Harbour").await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "provider_not_configured");
    assert_eq!(reply["detail"], "Set the TMDB or TVDB API key in Settings.");
}
