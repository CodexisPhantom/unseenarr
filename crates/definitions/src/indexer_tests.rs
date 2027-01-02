use std::collections::HashMap;
use std::time::{Duration, Instant};

use unseenarr_core::http::{OutboundClient, RequestPacer};
use unseenarr_core::indexer::{
    DownloadedRelease, Indexer, IndexerError, IndexerRelease, MovieQuery, TvQuery,
};
use unseenarr_core::scoring::Protocol;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::indexer::DefinitionIndexer;
use crate::model::Definition;
use crate::parse::parse_definition;
use crate::schema::SchemaVersion;

fn parse(yaml: &str) -> Definition {
    parse_definition("test.yml", SchemaVersion::V11, yaml).expect("definition parses")
}

fn engine_with(
    server: &MockServer,
    yaml: &str,
    settings: &HashMap<String, String>,
    min_delay: Duration,
) -> Result<DefinitionIndexer, IndexerError> {
    let http = OutboundClient::new().expect("http client");
    DefinitionIndexer::new(
        parse(yaml),
        &server.uri(),
        settings,
        http,
        min_delay,
        RequestPacer::default(),
    )
}

fn make_engine(server: &MockServer, yaml: &str) -> DefinitionIndexer {
    engine_with(server, yaml, &HashMap::new(), Duration::ZERO).expect("engine builds")
}

fn html_row(title: &str) -> String {
    format!(
        r#"<table>
<tr>
  <td><a class="title">{title}</a></td>
  <td class="cat">1</td>
  <td class="size">1.5 GB</td>
  <td class="seeders">12</td>
  <td class="leechers">3</td>
  <td class="date">2024-01-10T12:00:00Z</td>
  <td class="desc">Internal Group</td>
  <td class="hash">aaaabbbbccccddddeeeeffff0000111122223333</td>
  <td class="ratio">1.5</td>
  <td class="seedtime">86400</td>
  <td class="dlvol">0</td>
  <td class="upvol">2</td>
  <td><a class="download" href="/torrent/1.torrent">Download</a></td>
</tr>
</table>"#
    )
}

const SHAPE_DEFINITION: &str = r#"id: shape
name: Shape
description: Shape fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categorymappings:
    - {id: "1", cat: Movies, desc: Movies}
  modes:
    search: [q]
    movie-search: [q, imdbid, tmdbid, year]
    tv-search: [q, season, ep, tvdbid, imdbid, tmdbid]
settings: []
search:
  paths:
    - path: "search/{{ .Keywords }}"
      queryseparator: "|"
  inputs:
    q: "{{ .Keywords }}"
    $raw: "cat={{ range .Categories }}{{ . }}&{{ end }}x={{ .Query.IMDBID }}"
    flag: "{{ if .Config.missing }}{{ else }}yes{{ end }}"
  headers:
    X-Test:
      - "{{ .Query.Type }}"
    User-Agent:
      - "MyAgent/1"
  keywordsfilters:
    - name: re_replace
      args: [" ", "_"]
  rows:
    selector: "table tr"
  fields:
    title:
      selector: a.title
    category:
      selector: td.cat
    size:
      selector: td.size
    seeders:
      selector: td.seeders
    leechers:
      selector: td.leechers
    date:
      selector: td.date
    description:
      selector: td.desc
    infohash:
      selector: td.hash
    minimumratio:
      selector: td.ratio
    minimumseedtime:
      selector: td.seedtime
    downloadvolumefactor:
      selector: td.dlvol
    uploadvolumefactor:
      selector: td.upvol
    download:
      selector: a.download
      attribute: href
"#;

#[tokio::test]
async fn movie_search_builds_prowlarr_request_and_maps_release() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/search/The_Matrix_1999"))
        .respond_with(ResponseTemplate::new(200).set_body_string(html_row("The.Matrix.1999.1080p")))
        .expect(1)
        .mount(&server)
        .await;
    let engine = make_engine(&server, SHAPE_DEFINITION);
    let query = MovieQuery {
        tmdb_id: Some(603),
        imdb_id: Some("tt0133093".to_owned()),
        title: "The Matrix".to_owned(),
        year: Some(1999),
        categories: vec![2000],
    };
    let caps = engine.caps().await.expect("caps");
    let releases = engine
        .search_movie(&caps, &query)
        .await
        .expect("movie search");
    assert_eq!(releases.len(), 1);
    let release = &releases[0];
    assert_eq!(release.title, "The.Matrix.1999.1080p");
    assert_eq!(release.guid, format!("{}/torrent/1.torrent", server.uri()));
    assert!(release.categories.contains(&2000));
    assert!(
        release
            .categories
            .contains(&crate::categories::custom_category_id("1"))
    );
    assert_eq!(release.size, Some(1_610_612_736));
    assert_eq!(release.seeders, Some(12));
    assert_eq!(release.peers, Some(15));
    assert!(release.imdb_id.is_none());
    assert_eq!(release.minimum_ratio, Some(1.5));
    assert_eq!(release.minimum_seed_time_seconds, Some(86400));
    assert!(release.indexer_flags.contains(&1));
    assert!(release.indexer_flags.contains(&4));
    assert!(release.indexer_flags.contains(&32));
    assert!(release.published.is_some());
    assert!(
        release.magnet_url.is_some(),
        "public infohash builds a magnet"
    );
    assert_eq!(
        release.info_hash.as_deref(),
        Some("aaaabbbbccccddddeeeeffff0000111122223333")
    );

    let requests = server.received_requests().await.expect("requests");
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.url.path(), "/search/The_Matrix_1999");
    assert_eq!(
        request.url.query(),
        Some("q=The_Matrix_1999|cat=1|x=tt0133093|flag=yes")
    );
    assert_eq!(
        request.headers.get("x-test").and_then(|v| v.to_str().ok()),
        Some("movie")
    );
    assert_eq!(
        request
            .headers
            .get("user-agent")
            .and_then(|v| v.to_str().ok()),
        Some("MyAgent/1")
    );
}

#[tokio::test]
async fn tv_text_and_latest_queries_send_expected_variables_and_post_body() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/movies"))
        .respond_with(ResponseTemplate::new(200).set_body_string(html_row("Movie Release")))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/tv/tvsearch"))
        .respond_with(ResponseTemplate::new(200).set_body_string(html_row("Show S01E02")))
        .mount(&server)
        .await;
    let yaml = r#"id: paths
name: Paths
description: Path selection
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categorymappings:
    - {id: "1", cat: Movies, desc: Movies}
    - {id: "2", cat: TV, desc: TV}
  modes:
    search: [q]
    tv-search: [q, season, ep, tvdbid, imdbid]
settings: []
search:
  paths:
    - path: movies
      method: post
      categories: ["1"]
      inputs:
        q: "{{ .Query.Q }}"
        mode: "{{ .Query.Type }}"
    - path: "tv/{{ .Query.Type }}"
      categories: ["2"]
      inputs:
        q: "{{ .Query.Q }}"
        season: "{{ .Query.Season }}"
        ep: "{{ .Query.Ep }}"
        episode: "{{ .Query.Episode }}"
        imdb: "{{ .Query.IMDBID }}"
  rows:
    selector: "table tr"
  fields:
    title:
      selector: a.title
    category:
      selector: td.cat
    size:
      selector: td.size
    seeders:
      selector: td.seeders
    download:
      selector: a.download
      attribute: href
"#;
    let engine = make_engine(&server, yaml);
    let caps = engine.caps().await.expect("caps");
    let tv = TvQuery {
        tvdb_id: Some(12345),
        tmdb_id: Some(45678),
        imdb_id: Some("9999999".to_owned()),
        title: "The Show".to_owned(),
        season: Some(1),
        episode: Some(2),
        categories: vec![5000],
    };
    let releases = engine.search_tv(&caps, &tv).await.expect("tv search");
    assert_eq!(releases.len(), 1);
    assert_eq!(releases[0].title, "Show S01E02");

    let text = engine
        .search_text(&caps, "hello world", &[2000])
        .await
        .expect("text search");
    assert_eq!(text.len(), 1);
    let page = engine
        .latest(&caps, &[2000], 0)
        .await
        .expect("latest releases");
    assert_eq!(page.releases.len(), 1);
    assert!(page.item_count >= 1);

    let requests = server.received_requests().await.expect("requests");
    assert_eq!(requests.len(), 3);
    let tv_request = &requests[0];
    assert_eq!(tv_request.url.path(), "/tv/tvsearch");
    let tv_pairs: Vec<(String, String)> = tv_request
        .url
        .query_pairs()
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    assert_eq!(
        tv_pairs,
        vec![
            ("q".to_owned(), "The Show".to_owned()),
            ("season".to_owned(), "1".to_owned()),
            ("ep".to_owned(), "2".to_owned()),
            ("episode".to_owned(), "S01E02".to_owned()),
            ("imdb".to_owned(), "tt9999999".to_owned()),
        ]
    );
    let text_request = &requests[1];
    assert_eq!(text_request.url.path(), "/movies");
    assert_eq!(
        text_request
            .headers
            .get("content-type")
            .and_then(|value| value.to_str().ok()),
        Some("application/x-www-form-urlencoded")
    );
    assert_eq!(
        std::str::from_utf8(text_request.body.as_ref()).unwrap(),
        "q=hello+world&mode=search"
    );
    let latest_request = &requests[2];
    assert_eq!(latest_request.url.path(), "/movies");
    assert_eq!(
        std::str::from_utf8(latest_request.body.as_ref()).unwrap(),
        "mode=search"
    );
}

#[tokio::test]
async fn follow_redirect_and_error_blocks_do_not_count_as_empty_results() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/redirect"))
        .respond_with(
            ResponseTemplate::new(302).insert_header("location", format!("{}/final", server.uri())),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/final"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<table><tr><td><a class="title">Final Row</a></td><td class="cat">1</td><td class="size">1 GB</td><td class="seeders">5</td><td><a class="download" href="/one.torrent">d</a></td></tr></table>"#,
        ))
        .mount(&server)
        .await;
    let redirect_yaml = r#"id: redirect
name: Redirect
description: Redirect fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categorymappings:
    - {id: "1", cat: Movies, desc: Movies}
  modes:
    search: [q]
settings: []
search:
  paths:
    - path: redirect
      followredirect: true
  headers:
    X-Test:
      - "same-origin"
  rows:
    selector: "table tr"
  fields:
    title:
      selector: a.title
    category:
      selector: td.cat
    size:
      selector: td.size
    seeders:
      selector: td.seeders
    download:
      selector: a.download
      attribute: href
"#;
    let engine = make_engine(&server, redirect_yaml);
    let caps = engine.caps().await.expect("caps");
    let releases = engine
        .search_text(&caps, "anything", &[2000])
        .await
        .expect("redirect followed");
    assert_eq!(releases.len(), 1);
    assert_eq!(releases[0].title, "Final Row");
    let requests = server.received_requests().await.expect("requests");
    let final_request = requests
        .iter()
        .find(|request| request.url.path() == "/final")
        .expect("final request");
    assert_eq!(
        final_request
            .headers
            .get("x-test")
            .and_then(|value| value.to_str().ok()),
        Some("same-origin"),
        "same-origin redirect keeps custom headers"
    );

    let no_follow = redirect_yaml.replace("\n      followredirect: true", "");
    let no_follow = make_engine(&server, &no_follow);
    let error = no_follow
        .search_text(&caps, "anything", &[2000])
        .await
        .expect_err("redirect refused without followredirect");
    assert!(matches!(
        error,
        IndexerError::HttpStatus { status: 302, .. }
    ));

    let error_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/search"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<div class="error"><span class="message">Tracker rejects this query</span></div>"#,
        ))
        .mount(&error_server)
        .await;
    let error_yaml = r#"id: errors
name: Errors
description: Error block fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categorymappings:
    - {id: "1", cat: Movies, desc: Movies}
  modes:
    search: [q]
settings: []
search:
  path: search
  error:
    - selector: div.error
      message:
        selector: span.message
  rows:
    selector: "table tr"
  fields:
    title:
      selector: a.title
    category:
      selector: td.cat
    size:
      selector: td.size
    seeders:
      selector: td.seeders
    download:
      selector: a.download
      attribute: href
"#;
    let engine = make_engine(&error_server, error_yaml);
    let caps = engine.caps().await.expect("caps");
    let error = engine
        .search_text(&caps, "anything", &[2000])
        .await
        .expect_err("error block fails the search");
    let message = error.to_string();
    assert!(message.contains("Tracker rejects this query"), "{message}");
    assert!(!matches!(error, IndexerError::Unavailable(_)));

    let server_500 = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/search"))
        .respond_with(ResponseTemplate::new(500).set_body_string(
            r#"<div class="error"><span class="message">Tracker is down</span></div>"#,
        ))
        .mount(&server_500)
        .await;
    let engine = make_engine(&server_500, error_yaml);
    let error = engine
        .search_text(&caps, "anything", &[2000])
        .await
        .expect_err("500 fails");
    assert!(
        matches!(error, IndexerError::HttpStatus { status: 500, ref description, .. } if description.contains("Tracker is down")),
        "{error:?}"
    );
}

#[tokio::test]
async fn allowlist_blocks_host_escapes_redirects_and_private_definition_hosts() {
    let server = MockServer::start().await;
    let escape_yaml = r#"id: escape
name: Escape
description: Host escape fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    "1": Movies
  modes:
    search: [q]
settings: []
search:
  path: "{{ if .Query.Q }}http://{{ .Query.Q }}/search{{ else }}search{{ end }}"
  rows:
    selector: "table tr"
  fields:
    title:
      selector: a.title
    category:
      selector: td.cat
    size:
      selector: td.size
    seeders:
      selector: td.seeders
    download:
      selector: a.download
      attribute: href
"#;
    let engine = make_engine(&server, escape_yaml);
    let caps = engine.caps().await.expect("caps");
    let error = engine
        .search_text(&caps, "evil.test", &[2000])
        .await
        .expect_err("escaped host is refused");
    let message = error.to_string();
    assert!(message.contains("Escape"), "{message}");
    assert!(message.contains("not allowed"), "{message}");
    assert!(server.received_requests().await.unwrap().is_empty());

    let redirect_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/search"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", "http://169.254.169.254/latest/meta-data/"),
        )
        .mount(&redirect_server)
        .await;
    let redirect_yaml = r#"id: jump
name: Jump
description: Redirect escape fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    "1": Movies
  modes:
    search: [q]
settings: []
search:
  paths:
    - path: search
      followredirect: true
  rows:
    selector: "table tr"
  fields:
    title:
      selector: a.title
    category:
      selector: td.cat
    size:
      selector: td.size
    seeders:
      selector: td.seeders
    download:
      selector: a.download
      attribute: href
"#;
    let engine = make_engine(&redirect_server, redirect_yaml);
    let caps = engine.caps().await.expect("caps");
    let error = engine
        .search_text(&caps, "anything", &[2000])
        .await
        .expect_err("redirect escape is refused");
    let message = error.to_string();
    assert!(message.contains("Jump"), "{message}");
    assert!(message.contains("not allowed"), "{message}");

    let private_yaml = r#"id: private
name: Private
description: Private literal fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    "1": Movies
  modes:
    search: [q]
settings: []
search:
  path: "http://10.0.0.1:1234/search"
  rows:
    selector: "table tr"
  fields:
    title:
      selector: a.title
    category:
      selector: td.cat
    size:
      selector: td.size
    seeders:
      selector: td.seeders
    download:
      selector: a.download
      attribute: href
"#;
    let engine = make_engine(&server, private_yaml);
    let caps = engine.caps().await.expect("caps");
    let error = engine
        .search_text(&caps, "anything", &[2000])
        .await
        .expect_err("private literal definition host is refused");
    assert!(error.to_string().contains("not allowed"), "{error}");
    assert!(server.received_requests().await.unwrap().is_empty());

    let allowed_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/search"))
        .respond_with(ResponseTemplate::new(200).set_body_string(html_row("Allowed Row")))
        .expect(1)
        .mount(&allowed_server)
        .await;
    let port = allowed_server
        .uri()
        .rsplit(':')
        .next()
        .expect("port")
        .to_owned();
    let setting_yaml = format!(
        r#"id: setting
name: Setting
description: User setting URL fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    "1": Movies
  modes:
    search: [q]
settings:
  - name: apiurl
    type: text
    default: default.example
search:
  path: "http://{{{{ .Config.apiurl }}}}:{port}/search"
  rows:
    selector: "table tr"
  fields:
    title:
      selector: a.title
    category:
      selector: td.cat
    size:
      selector: td.size
    seeders:
      selector: td.seeders
    download:
      selector: a.download
      attribute: href
"#
    );
    let mut settings = HashMap::new();
    settings.insert("apiurl".to_owned(), "localhost".to_owned());
    let engine = engine_with(&server, &setting_yaml, &settings, Duration::ZERO).expect("engine");
    let caps = engine.caps().await.expect("caps");
    let releases = engine
        .search_text(&caps, "anything", &[2000])
        .await
        .expect("user setting hostname is allowed");
    assert_eq!(releases.len(), 1);
    assert_eq!(allowed_server.received_requests().await.unwrap().len(), 1);

    // A user-entered setting that names an absolute URL adds that origin.
    let mut full_url_settings = HashMap::new();
    full_url_settings.insert("apiurl".to_owned(), allowed_server.uri());
    let engine =
        engine_with(&server, &setting_yaml, &full_url_settings, Duration::ZERO).expect("engine");
    let allowed_url = url::Url::parse(&allowed_server.uri()).expect("URL");
    assert!(
        engine.allowlist().allows(&allowed_url),
        "allowlist {:?} misses user setting URL",
        engine.allowlist().allowed_origins()
    );
}

#[tokio::test]
async fn forbidden_headers_fail_and_prowlarr_user_agent_is_replaced() {
    let server = MockServer::start().await;
    let forbidden_yaml = r#"id: headers
name: Headers
description: Forbidden header fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    "1": Movies
  modes:
    search: [q]
settings: []
search:
  path: search
  headers:
    Host:
      - evil.test
  rows:
    selector: "table tr"
  fields:
    title:
      selector: a.title
    category:
      selector: td.cat
    size:
      selector: td.size
    seeders:
      selector: td.seeders
    download:
      selector: a.download
      attribute: href
"#;
    let engine = make_engine(&server, forbidden_yaml);
    let caps = engine.caps().await.expect("caps");
    let error = engine
        .search_text(&caps, "anything", &[2000])
        .await
        .expect_err("forbidden header");
    assert!(error.to_string().contains("Host"), "{error}");
    assert!(server.received_requests().await.unwrap().is_empty());

    Mock::given(method("GET"))
        .and(path("/search"))
        .respond_with(ResponseTemplate::new(200).set_body_string(html_row("Agent Row")))
        .mount(&server)
        .await;
    let agent_yaml = forbidden_yaml.replace(
        "    Host:\n      - evil.test",
        "    User-Agent:\n      - Prowlarr/2.0",
    );
    let engine = make_engine(&server, &agent_yaml);
    let caps = engine.caps().await.expect("caps");
    engine
        .search_text(&caps, "anything", &[2000])
        .await
        .expect("search succeeds");
    let requests = server.received_requests().await.unwrap();
    let agent = requests[0]
        .headers
        .get("user-agent")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    assert!(agent.starts_with("Unseenarr/"), "{agent}");
    assert!(!agent.to_ascii_lowercase().contains("prowlarr"));
}

#[tokio::test]
async fn tracker_error_messages_scrub_secret_settings() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/search"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<div class="error"><span class="message">bad key supersecret</span></div>"#,
        ))
        .mount(&server)
        .await;
    let yaml = r#"id: secrets
name: Secrets
description: Secret fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    "1": Movies
  modes:
    search: [q]
settings:
  - name: apikey
    type: password
search:
  path: search
  inputs:
    key: "{{ .Config.apikey }}"
  error:
    - selector: div.error
      message:
        selector: span.message
  rows:
    selector: "table tr"
  fields:
    title:
      selector: a.title
    category:
      selector: td.cat
    size:
      selector: td.size
    seeders:
      selector: td.seeders
    download:
      selector: a.download
      attribute: href
"#;
    let mut settings = HashMap::new();
    settings.insert("apikey".to_owned(), "supersecret".to_owned());
    let engine = engine_with(&server, yaml, &settings, Duration::ZERO).expect("engine");
    let caps = engine.caps().await.expect("caps");
    let error = engine
        .search_text(&caps, "anything", &[2000])
        .await
        .expect_err("error block");
    let message = error.to_string();
    assert!(message.contains("[redacted]"), "{message}");
    assert!(!message.contains("supersecret"), "{message}");
}

#[tokio::test]
async fn request_delay_is_the_lower_bound_of_request_spacing() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/search"))
        .respond_with(ResponseTemplate::new(200).set_body_string(html_row("Spaced Row")))
        .mount(&server)
        .await;
    let yaml = r#"id: spaced
name: Spaced
description: Spacing fixture
language: en-US
type: public
encoding: UTF-8
requestDelay: 0.2
links:
  - https://tracker.test/
caps:
  categories:
    "1": Movies
  modes:
    search: [q]
settings: []
search:
  paths:
    - path: "search?page=1"
    - path: "search?page=2"
  rows:
    selector: "table tr"
  fields:
    title:
      selector: a.title
    category:
      selector: td.cat
    size:
      selector: td.size
    seeders:
      selector: td.seeders
    download:
      selector: a.download
      attribute: href
"#;
    let engine = make_engine(&server, yaml);
    let caps = engine.caps().await.expect("caps");
    let started = Instant::now();
    let page = engine
        .latest(&caps, &[2000], 0)
        .await
        .expect("two requests");
    assert_eq!(page.releases.len(), 1, "duplicate GUIDs are merged");
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(150),
        "requestDelay did not space requests: {elapsed:?}"
    );

    let started = Instant::now();
    let engine_fast = engine_with(
        &server,
        &yaml.replace("0.2", "0.05"),
        &HashMap::new(),
        Duration::from_millis(300),
    )
    .expect("engine");
    engine_fast
        .latest(&caps, &[2000], 0)
        .await
        .expect("delayed requests");
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(250),
        "minimum delay must win over requestDelay: {elapsed:?}"
    );
}

#[tokio::test]
async fn json_rows_map_categories_download_and_public_magnet() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/list"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": {
                "movies": [
                    {
                        "title": "Json Movie",
                        "quality": "1080p",
                        "size_bytes": 2_000_000,
                        "seeds": 7,
                        "peers": 2,
                        "hash": "1111222233334444555566667777888899990000",
                        "url": "/download/1"
                    }
                ]
            }
        })))
        .mount(&server)
        .await;
    let yaml = r#"id: json
name: Json
description: Json fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categorymappings:
    - {id: "45", cat: Movies/HD, desc: "Movies/HD"}
  modes:
    search: [q]
settings: []
search:
  paths:
    - path: api/list
      response:
        type: json
  rows:
    selector: data.movies
  fields:
    title:
      selector: title
    category:
      selector: quality
      case:
        "1080p": 45
        "*": 45
    size:
      selector: size_bytes
    seeders:
      selector: seeds
    leechers:
      selector: peers
    infohash:
      selector: hash
    download:
      selector: url
"#;
    let engine = make_engine(&server, yaml);
    let caps = engine.caps().await.expect("caps");
    let releases = engine
        .search_text(&caps, "json", &[2000])
        .await
        .expect("json search");
    assert_eq!(releases.len(), 1);
    let release = &releases[0];
    assert_eq!(release.title, "Json Movie");
    assert!(release.categories.contains(&2040));
    assert!(
        release
            .categories
            .contains(&crate::categories::custom_category_id("45"))
    );
    assert_eq!(release.size, Some(2_000_000));
    assert_eq!(release.seeders, Some(7));
    assert_eq!(release.peers, Some(9));
    assert!(release.indexer_flags.is_empty());
    let expected_download = format!("{}/download/1", server.uri());
    assert_eq!(
        release.download_url.as_deref(),
        Some(expected_download.as_str())
    );
    let magnet = release.magnet_url.as_deref().expect("magnet generated");
    assert!(magnet.starts_with("magnet:?xt=urn:btih:1111222233334444555566667777888899990000"));
    assert_eq!(
        release.info_hash.as_deref(),
        Some("1111222233334444555566667777888899990000")
    );

    let request = &server.received_requests().await.unwrap()[0];
    assert_eq!(request.url.path(), "/api/list");
    let page = engine.latest(&caps, &[2000], 0).await.expect("latest json");
    assert_eq!(page.releases.len(), 1);
}

#[tokio::test]
async fn download_checks_the_allowlist() {
    let server = MockServer::start().await;
    let yaml = r#"id: dl
name: Download
description: Download fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    "1": Movies
  modes:
    search: [q]
settings: []
search:
  path: search
  rows:
    selector: "table tr"
  fields:
    title:
      selector: a.title
    category:
      selector: td.cat
    size:
      selector: td.size
    seeders:
      selector: td.seeders
    download:
      selector: a.download
      attribute: href
"#;
    let engine = make_engine(&server, yaml);
    let release = unseenarr_core::indexer::IndexerRelease {
        protocol: unseenarr_core::scoring::Protocol::Torrent,
        title: "Release".to_owned(),
        guid: "guid".to_owned(),
        size: None,
        download_url: Some("http://localhost:9/other.torrent".to_owned()),
        magnet_url: None,
        info_hash: None,
        seeders: None,
        peers: None,
        published: None,
        usenet_date: None,
        categories: Vec::new(),
        grabs: None,
        imdb_id: None,
        tmdb_id: None,
        files: None,
        poster: None,
        group: None,
        password_protected: None,
        indexer_flags: Vec::new(),
        minimum_ratio: None,
        minimum_seed_time_seconds: None,
    };
    let error = engine
        .download(&release)
        .await
        .expect_err("other host is not on the allowlist");
    assert!(error.to_string().contains("not allowed"), "{error}");
}

#[tokio::test]
async fn json_and_xml_error_blocks_fail_the_search() {
    let json_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/search"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "application/json")
                .set_body_json(serde_json::json!({ "error": { "message": "Json says no" } })),
        )
        .mount(&json_server)
        .await;
    let json_yaml = r#"id: jsonerror
name: Json Error
description: Json error fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    "1": Movies
  modes:
    search: [q]
settings: []
search:
  paths:
    - path: search
      response:
        type: json
  error:
    - selector: error
      message:
        selector: message
  rows:
    selector: data
  fields:
    title:
      selector: title
    category:
      selector: category
    size:
      selector: size
    seeders:
      selector: seeders
    download:
      selector: download
"#;
    let engine = make_engine(&json_server, json_yaml);
    let caps = engine.caps().await.expect("caps");
    let error = engine
        .search_text(&caps, "anything", &[2000])
        .await
        .expect_err("JSON error block");
    assert!(error.to_string().contains("Json says no"), "{error}");

    let xml_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/search"))
        .respond_with(
            ResponseTemplate::new(200).set_body_string(
                "<response><error><message>Xml says no</message></error></response>",
            ),
        )
        .mount(&xml_server)
        .await;
    let xml_yaml = r#"id: xmlerror
name: Xml Error
description: Xml error fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    "1": Movies
  modes:
    search: [q]
settings: []
search:
  paths:
    - path: search
      response:
        type: xml
  error:
    - selector: error
      message:
        selector: message
  rows:
    selector: item
  fields:
    title:
      selector: title
    category:
      selector: category
    size:
      selector: size
    seeders:
      selector: seeders
    download:
      selector: download
"#;
    let engine = make_engine(&xml_server, xml_yaml);
    let caps = engine.caps().await.expect("caps");
    let error = engine
        .search_text(&caps, "anything", &[2000])
        .await
        .expect_err("XML error block");
    assert!(error.to_string().contains("Xml says no"), "{error}");
}

#[tokio::test]
async fn duplicate_get_urls_are_sent_once_per_search() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/search"))
        .respond_with(ResponseTemplate::new(200).set_body_string(html_row("Once")))
        .expect(1)
        .mount(&server)
        .await;
    let yaml = r#"id: duplicate
name: Duplicate
description: Duplicate GET fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    "1": Movies
  modes:
    search: [q]
settings: []
search:
  paths:
    - path: search
    - path: search
  rows:
    selector: "table tr"
  fields:
    title:
      selector: a.title
    category:
      selector: td.cat
    size:
      selector: td.size
    seeders:
      selector: td.seeders
    download:
      selector: a.download
      attribute: href
"#;
    let engine = make_engine(&server, yaml);
    let caps = engine.caps().await.expect("caps");
    let releases = engine
        .search_text(&caps, "anything", &[2000])
        .await
        .expect("search");
    assert_eq!(releases.len(), 1);
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    server.verify().await;
}

#[tokio::test]
async fn windows_1251_definition_encodes_get_and_post_queries_in_its_encoding() {
    let get_server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string(html_row("Get Row")))
        .expect(1)
        .mount(&get_server)
        .await;
    let get_yaml = r#"id: cp1251
name: Cp1251
description: Windows-1251 fixture
language: en-US
type: public
encoding: windows-1251
links:
  - https://tracker.test/
caps:
  categories:
    "1": Movies
  modes:
    search: [q]
settings: []
search:
  path: "search/{{ .Keywords }}"
  inputs:
    q: "{{ .Keywords }}"
  rows:
    selector: "table tr"
  fields:
    title:
      selector: a.title
    category:
      selector: td.cat
    size:
      selector: td.size
    seeders:
      selector: td.seeders
    download:
      selector: a.download
      attribute: href
"#;
    let engine = make_engine(&get_server, get_yaml);
    let caps = engine.caps().await.expect("caps");
    engine
        .search_text(&caps, "тест", &[2000])
        .await
        .expect("GET search");
    let requests = get_server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].url.path(),
        "/search/%D1%82%D0%B5%D1%81%D1%82",
        "path templates use UTF-8 URL encoding"
    );
    assert_eq!(
        requests[0].url.query(),
        Some("q=%F2%E5%F1%F2"),
        "query values use the definition encoding"
    );

    let post_server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_string(html_row("Post Row")))
        .expect(1)
        .mount(&post_server)
        .await;
    let post_yaml = r#"id: cp1251
name: Cp1251
description: Windows-1251 fixture
language: en-US
type: public
encoding: windows-1251
links:
  - https://tracker.test/
caps:
  categories:
    "1": Movies
  modes:
    search: [q]
settings: []
search:
  paths:
    - path: "post/{{ .Keywords }}"
      method: post
      inputs:
        q: "{{ .Keywords }}"
  rows:
    selector: "table tr"
  fields:
    title:
      selector: a.title
    category:
      selector: td.cat
    size:
      selector: td.size
    seeders:
      selector: td.seeders
    download:
      selector: a.download
      attribute: href
"#;
    let engine = make_engine(&post_server, post_yaml);
    let caps = engine.caps().await.expect("caps");
    engine
        .search_text(&caps, "тест", &[2000])
        .await
        .expect("POST search");
    let requests = post_server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].url.path(), "/post/%D1%82%D0%B5%D1%81%D1%82");
    assert_eq!(
        std::str::from_utf8(requests[0].body.as_slice()).unwrap(),
        "q=%F2%E5%F1%F2"
    );

    let invalid = get_yaml.replace("windows-1251", "not-an-encoding");
    let error = match engine_with(&get_server, &invalid, &HashMap::new(), Duration::ZERO) {
        Ok(_) => panic!("unknown encoding is refused"),
        Err(error) => error,
    };
    assert!(error.to_string().contains("unknown encoding"), "{error}");
}

#[tokio::test]
async fn raw_input_is_encoded_like_prowlarr() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/search"))
        .respond_with(ResponseTemplate::new(200).set_body_string(html_row("Raw Row")))
        .expect(2)
        .mount(&server)
        .await;
    let yaml = r#"id: raw
name: Raw
description: Raw input fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    "1": Movies
  modes:
    search: [q]
settings: []
search:
  path: search
  inputs:
    $raw: "q={{ .Keywords }}&cat%5B%5D=1"
  rows:
    selector: "table tr"
  fields:
    title:
      selector: a.title
    category:
      selector: td.cat
    size:
      selector: td.size
    seeders:
      selector: td.seeders
    download:
      selector: a.download
      attribute: href
"#;
    let engine = make_engine(&server, yaml);
    let caps = engine.caps().await.expect("caps");
    engine
        .search_text(&caps, "a b", &[2000])
        .await
        .expect("space query");
    engine
        .search_text(&caps, "тест", &[2000])
        .await
        .expect("unicode query");
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].url.query(), Some("q=a%2Bb&cat%5B%5D=1"));
    assert_eq!(
        requests[1].url.query(),
        Some("q=%25D1%2582%25D0%25B5%25D1%2581%25D1%2582&cat%5B%5D=1")
    );
    server.verify().await;
}

#[tokio::test]
async fn legacy_base_url_does_not_allow_a_private_definition_link() {
    let yaml = r#"id: legacy
name: Legacy
description: Legacy link fixture
language: en-US
type: public
encoding: UTF-8
links:
  - http://127.0.0.1:9000/
legacylinks:
  - http://old.example/
caps:
  categories:
    "1": Movies
  modes:
    search: [q]
settings: []
search:
  path: search
  rows:
    selector: "table tr"
  fields:
    title:
      selector: a.title
    category:
      selector: td.cat
    size:
      selector: td.size
    seeders:
      selector: td.seeders
    download:
      selector: a.download
      attribute: href
"#;
    let http = OutboundClient::new().expect("http client");
    let engine = DefinitionIndexer::new(
        parse(yaml),
        "http://old.example/",
        &HashMap::new(),
        http,
        Duration::ZERO,
        RequestPacer::default(),
    )
    .expect("engine builds");
    let origin = url::Url::parse("http://127.0.0.1:9000/").expect("url");
    assert!(!engine.allowlist().allows(&origin));
    let caps = engine.caps().await.expect("caps");
    let error = engine
        .search_text(&caps, "anything", &[2000])
        .await
        .expect_err("private definition link is refused");
    assert!(error.to_string().contains("not allowed"), "{error}");
}

#[tokio::test]
async fn redirect_drops_custom_headers_across_origins_on_the_same_host() {
    let first = MockServer::start().await;
    let second = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/search"))
        .respond_with(
            ResponseTemplate::new(302).insert_header("location", format!("{}/final", second.uri())),
        )
        .mount(&first)
        .await;
    Mock::given(method("GET"))
        .and(path("/final"))
        .respond_with(ResponseTemplate::new(200).set_body_string(html_row("Second Row")))
        .mount(&second)
        .await;
    let yaml = r#"id: crossport
name: Cross Port
description: Cross origin redirect fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    "1": Movies
  modes:
    search: [q]
settings:
  - name: apiurl
    type: text
search:
  paths:
    - path: search
      followredirect: true
  headers:
    X-Test:
      - "custom-value"
  rows:
    selector: "table tr"
  fields:
    title:
      selector: a.title
    category:
      selector: td.cat
    size:
      selector: td.size
    seeders:
      selector: td.seeders
    download:
      selector: a.download
      attribute: href
"#;
    let mut settings = HashMap::new();
    settings.insert("apiurl".to_owned(), second.uri());
    let engine = engine_with(&first, yaml, &settings, Duration::ZERO).expect("engine");
    let caps = engine.caps().await.expect("caps");
    let releases = engine
        .search_text(&caps, "anything", &[2000])
        .await
        .expect("redirect follows");
    assert_eq!(releases[0].title, "Second Row");
    let requests = second.received_requests().await.expect("requests");
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0].headers.get("x-test").is_none(),
        "custom header crossed to another origin"
    );
}

#[tokio::test]
async fn unauthorized_answers_check_error_blocks_before_api_key() {
    let yaml = r#"id: auth
name: Auth
description: Auth error fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    "1": Movies
  modes:
    search: [q]
settings: []
search:
  path: search
  error:
    - selector: div.error
      message:
        selector: span.message
  rows:
    selector: "table tr"
  fields:
    title:
      selector: a.title
    category:
      selector: td.cat
    size:
      selector: td.size
    seeders:
      selector: td.seeders
    download:
      selector: a.download
      attribute: href
"#;
    for status in [401_u16, 403] {
        let with_message = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/search"))
            .respond_with(ResponseTemplate::new(status).set_body_string(
                r#"<div class="error"><span class="message">Key rejected by tracker</span></div>"#,
            ))
            .mount(&with_message)
            .await;
        let engine = make_engine(&with_message, yaml);
        let caps = engine.caps().await.expect("caps");
        let error = engine
            .search_text(&caps, "anything", &[2000])
            .await
            .expect_err("auth failure");
        assert!(
            matches!(error, IndexerError::Definition(ref message) if message.contains("Key rejected by tracker")),
            "{status}: {error:?}"
        );

        let without_message = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/search"))
            .respond_with(ResponseTemplate::new(status).set_body_string("<html>denied</html>"))
            .mount(&without_message)
            .await;
        let engine = make_engine(&without_message, yaml);
        let caps = engine.caps().await.expect("caps");
        let error = engine
            .search_text(&caps, "anything", &[2000])
            .await
            .expect_err("auth failure");
        assert!(matches!(error, IndexerError::ApiKey), "{status}: {error:?}");
    }
}

#[tokio::test]
async fn redirected_error_scrubs_secret_query_values_from_the_request_url() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/search"))
        .respond_with(
            ResponseTemplate::new(302).insert_header("location", format!("{}/error", server.uri())),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/error"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<div class="error"><span class="message">bad key urltok123</span></div>"#,
        ))
        .mount(&server)
        .await;
    let yaml = r#"id: redirectsecret
name: Redirect Secret
description: Redirect secret fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    "1": Movies
  modes:
    search: [q]
settings: []
search:
  paths:
    - path: search
      followredirect: true
  inputs:
    apikey: "urltok123"
  error:
    - selector: div.error
      message:
        selector: span.message
  rows:
    selector: "table tr"
  fields:
    title:
      selector: a.title
    category:
      selector: td.cat
    size:
      selector: td.size
    seeders:
      selector: td.seeders
    download:
      selector: a.download
      attribute: href
"#;
    let engine = make_engine(&server, yaml);
    let caps = engine.caps().await.expect("caps");
    let error = engine
        .search_text(&caps, "anything", &[2000])
        .await
        .expect_err("error block");
    let message = error.to_string();
    assert!(message.contains("[redacted]"), "{message}");
    assert!(!message.contains("urltok123"), "{message}");
}

const DOWNLOAD_SELECTOR_PAGE: &str =
    include_str!("../../../fixtures/definition_pages/download_selector.html");
const DOWNLOAD_BEFORE_PAGE: &str =
    include_str!("../../../fixtures/definition_pages/download_before.html");
const DOWNLOAD_INFOHASH_PAGE: &str =
    include_str!("../../../fixtures/definition_pages/download_infohash.html");
const V1_TORRENT: &[u8] = include_bytes!("../../../fixtures/torrent/v1.torrent");

fn release_with_download_url(url: &str) -> IndexerRelease {
    IndexerRelease {
        protocol: Protocol::Torrent,
        title: "Release".to_owned(),
        guid: "guid".to_owned(),
        size: None,
        download_url: Some(url.to_owned()),
        magnet_url: None,
        info_hash: None,
        seeders: None,
        peers: None,
        published: None,
        usenet_date: None,
        categories: Vec::new(),
        grabs: None,
        imdb_id: None,
        tmdb_id: None,
        files: None,
        poster: None,
        group: None,
        password_protected: None,
        indexer_flags: Vec::new(),
        minimum_ratio: None,
        minimum_seed_time_seconds: None,
    }
}

#[tokio::test]
async fn download_resolves_before_and_selectors_at_grab_time() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/search"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<table><tr>
<td class="title">Release</td>
<td class="category">1</td>
<td class="size">1 GB</td>
<td class="seeders">5</td>
<td><a class="download" href="/details/1?id=42">Details</a></td>
</tr></table>"#,
        ))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/thanks.php"))
        .respond_with(ResponseTemplate::new(200).set_body_string(DOWNLOAD_BEFORE_PAGE))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/details/1"))
        .respond_with(ResponseTemplate::new(200).set_body_string(DOWNLOAD_SELECTOR_PAGE))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/files/release.torrent"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(V1_TORRENT.to_vec()))
        .expect(1)
        .mount(&server)
        .await;
    let yaml = r#"id: selector
name: Selector Tracker
description: Selector fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    "1": Movies
  modes:
    search: [q]
settings:
  - name: token
    type: text
    default: abc
search:
  path: search
  rows:
    selector: "table tr"
  fields:
    title:
      selector: td.title
    category:
      selector: td.category
    size:
      selector: td.size
    seeders:
      selector: td.seeders
    download:
      selector: a.download
      attribute: href
download:
  method: post
  headers:
    X-Download:
      - "{{ .DownloadUri.Query.id }}"
  before:
    path: thanks.php
    method: post
    inputs:
      id: "{{ .DownloadUri.Query.id }}"
      token: "{{ .Config.token }}"
  selectors:
    - selector: a.missing
      attribute: href
    - selector: a.download
      attribute: href
"#;
    let engine = make_engine(&server, yaml);
    let caps = engine.caps().await.expect("caps");
    let releases = engine
        .search_text(&caps, "matrix", &[2000])
        .await
        .expect("search");
    assert_eq!(releases.len(), 1);
    assert_eq!(
        releases[0].download_url.as_deref(),
        Some(format!("{}/details/1?id=42", server.uri()).as_str())
    );
    let mut requests = server.received_requests().await.expect("requests");
    assert_eq!(
        requests.len(),
        1,
        "search must not resolve the download page"
    );

    let result = engine
        .download_release(&releases[0])
        .await
        .expect("download resolves");
    assert_eq!(result, DownloadedRelease::File(V1_TORRENT.to_vec()));

    requests = server.received_requests().await.expect("requests");
    assert_eq!(requests.len(), 4);
    let before = &requests[1];
    assert_eq!(before.method, "POST");
    assert_eq!(before.url.path(), "/thanks.php");
    assert_eq!(before.url.query(), None);
    assert_eq!(before.body.as_slice(), b"id=42&token=abc");
    assert_eq!(
        before
            .headers
            .get("x-download")
            .and_then(|value| value.to_str().ok()),
        Some("42")
    );
    let referer = before
        .headers
        .get("referer")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    assert!(referer.starts_with(&server.uri()), "{referer}");
    let page = &requests[2];
    assert_eq!(page.method, "GET");
    assert_eq!(page.url.path(), "/details/1");
    let final_request = &requests[3];
    assert_eq!(final_request.method, "POST");
    assert_eq!(final_request.url.path(), "/files/release.torrent");
    assert_eq!(final_request.url.query(), Some("key=ONE"));
    assert_eq!(
        final_request
            .headers
            .get("x-download")
            .and_then(|value| value.to_str().ok()),
        Some("42")
    );
    server.verify().await;
}

#[tokio::test]
async fn download_infohash_builds_a_magnet_from_the_before_response() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/info"))
        .respond_with(ResponseTemplate::new(200).set_body_string(DOWNLOAD_INFOHASH_PAGE))
        .expect(1)
        .mount(&server)
        .await;
    let yaml = r#"id: hash
name: Hash Tracker
description: Infohash fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    "1": Movies
  modes:
    search: [q]
settings: []
search:
  path: search
  rows:
    selector: "table tr"
  fields:
    title:
      selector: td.title
    category:
      text: "1"
    size:
      text: "1 GB"
    seeders:
      text: "5"
    download:
      selector: a.download
      attribute: href
download:
  before:
    path: api/info
    inputs:
      id: "{{ .DownloadUri.Query.id }}"
  infohash:
    usebeforeresponse: true
    hash:
      selector: li.hash
      filters:
        - name: regexp
          args: "([a-f0-9]{40})"
    title:
      selector: div.title
      filters:
        - name: trim
"#;
    let engine = make_engine(&server, yaml);
    let release = release_with_download_url(&format!("{}/info/1?id=7", server.uri()));
    let result = engine
        .download_release(&release)
        .await
        .expect("infohash resolves");
    assert_eq!(
        result,
        DownloadedRelease::Magnet(
            "magnet:?xt=urn:btih:aaaabbbbccccddddeeeeffff0000111122223333&dn=Example.Release.1080p"
                .to_owned()
        )
    );
    let requests = server.received_requests().await.expect("requests");
    assert_eq!(requests.len(), 1, "the before response is reused");
    assert_eq!(requests[0].url.path(), "/api/info");
    assert_eq!(requests[0].url.query(), Some("id=7"));
    server.verify().await;
}

#[tokio::test]
async fn download_before_pathselector_selects_the_request_path() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/details/1"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<a class="thanks" href="/thanks/42">Thanks</a><a class="download" href="/files/release.torrent">Download</a>"#,
        ))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/thanks/42"))
        .respond_with(ResponseTemplate::new(200).set_body_string(DOWNLOAD_BEFORE_PAGE))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/files/release.torrent"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(V1_TORRENT.to_vec()))
        .expect(1)
        .mount(&server)
        .await;
    let yaml = r#"id: pathselector
name: Path Selector
description: Before path selector fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    "1": Movies
  modes:
    search: [q]
settings: []
search:
  path: search
  rows:
    selector: "table tr"
  fields:
    title:
      selector: td.title
    category:
      text: "1"
    size:
      text: "1 GB"
    seeders:
      text: "5"
    download:
      selector: a.download
      attribute: href
download:
  before:
    pathselector:
      selector: a.thanks
      attribute: href
  selectors:
    - selector: a.download
      attribute: href
"#;
    let engine = make_engine(&server, yaml);
    let release = release_with_download_url(&format!("{}/details/1", server.uri()));
    let result = engine
        .download_release(&release)
        .await
        .expect("pathselector resolves");
    assert!(matches!(result, DownloadedRelease::File(_)));
    let requests = server.received_requests().await.expect("requests");
    assert_eq!(requests.len(), 4);
    assert_eq!(requests[0].url.path(), "/details/1");
    assert_eq!(requests[1].url.path(), "/thanks/42");
    assert_eq!(requests[2].url.path(), "/details/1");
    assert_eq!(requests[3].url.path(), "/files/release.torrent");
    server.verify().await;
}

#[tokio::test]
async fn a_missing_download_selector_fails_with_the_indexer_name() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/details/1"))
        .respond_with(ResponseTemplate::new(200).set_body_string(DOWNLOAD_SELECTOR_PAGE))
        .expect(1)
        .mount(&server)
        .await;
    let yaml = r#"id: missing
name: Missing Selector Indexer
description: Missing selector fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    "1": Movies
  modes:
    search: [q]
settings: []
search:
  path: search
  rows:
    selector: "table tr"
  fields:
    title:
      selector: td.title
    category:
      text: "1"
    size:
      text: "1 GB"
    seeders:
      text: "5"
    download:
      selector: a.download
      attribute: href
download:
  selectors:
    - selector: a.none
      attribute: href
"#;
    let engine = make_engine(&server, yaml);
    let release = release_with_download_url(&format!("{}/details/1", server.uri()));
    let error = engine
        .download_release(&release)
        .await
        .expect_err("no selector matches");
    assert!(matches!(error, IndexerError::Definition(_)), "{error:?}");
    let message = error.to_string();
    assert!(message.contains("Missing Selector Indexer"), "{message}");
    assert!(message.contains("download selector"), "{message}");
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    server.verify().await;
}

#[tokio::test]
async fn a_resolved_download_link_must_pass_the_allowlist() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/details/1"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<a class="download" href="http://localhost:9/escape.torrent">Download</a>"#,
        ))
        .expect(1)
        .mount(&server)
        .await;
    let yaml = r#"id: escape
name: Escape Tracker
description: Escape fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    "1": Movies
  modes:
    search: [q]
settings: []
search:
  path: search
  rows:
    selector: "table tr"
  fields:
    title:
      selector: td.title
    category:
      text: "1"
    size:
      text: "1 GB"
    seeders:
      text: "5"
    download:
      selector: a.download
      attribute: href
download:
  selectors:
    - selector: a.download
      attribute: href
"#;
    let engine = make_engine(&server, yaml);
    let release = release_with_download_url(&format!("{}/details/1", server.uri()));
    let error = engine
        .download_release(&release)
        .await
        .expect_err("escaped link is refused");
    let message = error.to_string();
    assert!(message.contains("Escape Tracker"), "{message}");
    assert!(message.contains("not allowed"), "{message}");
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    server.verify().await;
}

#[tokio::test]
async fn download_before_path_keeps_path_and_query_and_semicolon_separator() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/details/1"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(V1_TORRENT.to_vec()))
        .expect(2)
        .mount(&server)
        .await;
    let yaml = r#"id: before-path
name: Before Path
description: Before path fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    "1": Movies
  modes:
    search: [q]
settings: []
search:
  path: search
  rows:
    selector: "table tr"
  fields:
    title:
      selector: td.title
    category:
      text: "1"
    size:
      text: "1 GB"
    seeders:
      text: "5"
    download:
      selector: a.download
      attribute: href
download:
  before:
    path: "{{ .DownloadUri.PathAndQuery }}"
    inputs:
      token: abc
    queryseparator: ";"
"#;
    let engine = make_engine(&server, yaml);
    let release = release_with_download_url(&format!("{}/details/1?id=42", server.uri()));
    let result = engine
        .download_release(&release)
        .await
        .expect("download falls back to the release URL");
    assert!(matches!(result, DownloadedRelease::File(_)));
    let requests = server.received_requests().await.expect("requests");
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].url.path(), "/details/1");
    assert_eq!(requests[0].url.query(), Some("id=42;token=abc"));
    assert_eq!(requests[1].url.path(), "/details/1");
    assert_eq!(requests[1].url.query(), Some("id=42"));
    server.verify().await;
}

#[tokio::test]
async fn download_before_pathselector_resolves_against_the_download_url() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/sub/"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<a class="thanks" href="thanks/42">Thanks</a><a class="download" href="/files/release.torrent">Download</a>"#,
        ))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/sub/thanks/42"))
        .respond_with(ResponseTemplate::new(200).set_body_string(DOWNLOAD_BEFORE_PAGE))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/files/release.torrent"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(V1_TORRENT.to_vec()))
        .expect(1)
        .mount(&server)
        .await;
    let yaml = r#"id: relative-pathselector
name: Relative Pathselector
description: Page relative pathselector fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    "1": Movies
  modes:
    search: [q]
settings: []
search:
  path: search
  rows:
    selector: "table tr"
  fields:
    title:
      selector: td.title
    category:
      text: "1"
    size:
      text: "1 GB"
    seeders:
      text: "5"
    download:
      selector: a.download
      attribute: href
download:
  before:
    pathselector:
      selector: a.thanks
      attribute: href
  selectors:
    - selector: a.download
      attribute: href
"#;
    let engine = make_engine(&server, yaml);
    let release = release_with_download_url(&format!("{}/sub/", server.uri()));
    let result = engine
        .download_release(&release)
        .await
        .expect("relative pathselector resolves");
    assert!(matches!(result, DownloadedRelease::File(_)));
    let paths: Vec<String> = server
        .received_requests()
        .await
        .expect("requests")
        .into_iter()
        .map(|request| request.url.path().to_owned())
        .collect();
    assert_eq!(
        paths,
        ["/sub/", "/sub/thanks/42", "/sub/", "/files/release.torrent"]
    );
    server.verify().await;
}

#[tokio::test]
async fn download_infohash_uses_each_field_source_and_fetches_the_page_once() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/hash"))
        .respond_with(
            ResponseTemplate::new(200).set_body_string(
                r#"<li class="hash">aaaabbbbccccddddeeeeffff0000111122223333</li>"#,
            ),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/details/1"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"<div class="title">Fresh Release Title</div>"#),
        )
        .expect(1)
        .mount(&server)
        .await;
    let yaml = r#"id: mixed-infohash
name: Mixed Infohash
description: Mixed infohash fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    "1": Movies
  modes:
    search: [q]
settings: []
search:
  path: search
  rows:
    selector: "table tr"
  fields:
    title:
      selector: td.title
    category:
      text: "1"
    size:
      text: "1 GB"
    seeders:
      text: "5"
    download:
      selector: a.download
      attribute: href
download:
  before:
    path: api/hash
  infohash:
    hash:
      selector: li.hash
      usebeforeresponse: true
    title:
      selector: div.title
"#;
    let engine = make_engine(&server, yaml);
    let release = release_with_download_url(&format!("{}/details/1", server.uri()));
    let result = engine
        .download_release(&release)
        .await
        .expect("mixed infohash resolves");
    assert_eq!(
        result,
        DownloadedRelease::Magnet(
            "magnet:?xt=urn:btih:aaaabbbbccccddddeeeeffff0000111122223333&dn=Fresh+Release+Title"
                .to_owned()
        )
    );
    let requests = server.received_requests().await.expect("requests");
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].url.path(), "/api/hash");
    assert_eq!(requests[1].url.path(), "/details/1");
    server.verify().await;
}

#[tokio::test]
async fn download_infohash_requires_a_before_response_and_a_valid_hash() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/details/1"))
        .respond_with(
            ResponseTemplate::new(200).set_body_string(
                r#"<li class="hash">not-a-hash</li><div class="title">Example</div>"#,
            ),
        )
        .expect(1)
        .mount(&server)
        .await;
    let missing_before = r#"id: missing-before
name: Missing Before
description: Missing before fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    "1": Movies
  modes:
    search: [q]
settings: []
search:
  path: search
  rows:
    selector: "table tr"
  fields:
    title:
      selector: td.title
    category:
      text: "1"
    size:
      text: "1 GB"
    seeders:
      text: "5"
    download:
      selector: a.download
      attribute: href
download:
  infohash:
    hash:
      selector: li.hash
      usebeforeresponse: true
    title:
      selector: div.title
"#;
    let engine = make_engine(&server, missing_before);
    let release = release_with_download_url(&format!("{}/details/1", server.uri()));
    let error = engine
        .download_release(&release)
        .await
        .expect_err("before is needed");
    let message = error.to_string();
    assert!(message.contains("Missing Before"), "{message}");
    assert!(message.contains("before"), "{message}");
    assert!(server.received_requests().await.unwrap().is_empty());

    let bad_hash = r#"id: bad-hash
name: Bad Hash
description: Bad hash fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    "1": Movies
  modes:
    search: [q]
settings: []
search:
  path: search
  rows:
    selector: "table tr"
  fields:
    title:
      selector: td.title
    category:
      text: "1"
    size:
      text: "1 GB"
    seeders:
      text: "5"
    download:
      selector: a.download
      attribute: href
download:
  infohash:
    hash:
      selector: li.hash
    title:
      selector: div.title
"#;
    let engine = make_engine(&server, bad_hash);
    let error = engine
        .download_release(&release)
        .await
        .expect_err("bad hash is refused");
    let message = error.to_string();
    assert!(message.contains("Bad Hash"), "{message}");
    assert!(message.contains("infohash"), "{message}");
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    server.verify().await;
}

#[tokio::test]
async fn download_selector_can_return_a_magnet_link_directly() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/details/1"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<a class="download" href="magnet:?xt=urn:btih:aaaabbbbccccddddeeeeffff0000111122223333&dn=Direct">Magnet</a>"#,
        ))
        .expect(1)
        .mount(&server)
        .await;
    let yaml = r#"id: magnet-selector
name: Magnet Selector
description: Direct magnet selector fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    "1": Movies
  modes:
    search: [q]
settings: []
search:
  path: search
  rows:
    selector: "table tr"
  fields:
    title:
      selector: td.title
    category:
      text: "1"
    size:
      text: "1 GB"
    seeders:
      text: "5"
    download:
      selector: a.download
      attribute: href
download:
  selectors:
    - selector: a.download
      attribute: href
"#;
    let engine = make_engine(&server, yaml);
    let release = release_with_download_url(&format!("{}/details/1", server.uri()));
    let result = engine
        .download_release(&release)
        .await
        .expect("magnet selector resolves");
    assert_eq!(
        result,
        DownloadedRelease::Magnet(
            "magnet:?xt=urn:btih:aaaabbbbccccddddeeeeffff0000111122223333&dn=Direct".to_owned()
        )
    );
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    server.verify().await;
}

#[tokio::test]
async fn download_before_strips_headers_and_referer_cross_origin() {
    let server = MockServer::start().await;
    let mirror = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/thanks"))
        .respond_with(ResponseTemplate::new(200).set_body_string(DOWNLOAD_BEFORE_PAGE))
        .expect(1)
        .mount(&mirror)
        .await;
    Mock::given(method("GET"))
        .and(path("/details/1"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(V1_TORRENT.to_vec()))
        .expect(1)
        .mount(&server)
        .await;
    let yaml = r#"id: cross-before
name: Cross Before
description: Cross origin before fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    "1": Movies
  modes:
    search: [q]
settings:
  - name: mirror
    type: text
  - name: password
    type: password
search:
  path: search
  rows:
    selector: "table tr"
  fields:
    title:
      selector: td.title
    category:
      text: "1"
    size:
      text: "1 GB"
    seeders:
      text: "5"
    download:
      selector: a.download
      attribute: href
download:
  headers:
    X-Passkey:
      - "{{ .Config.password }}"
  before:
    path: "{{ .Config.mirror }}/thanks"
"#;
    let mut settings = HashMap::new();
    settings.insert("mirror".to_owned(), mirror.uri());
    settings.insert("password".to_owned(), "s3cr3t-passkey".to_owned());
    let engine = engine_with(&server, yaml, &settings, Duration::ZERO).expect("engine builds");
    let release = release_with_download_url(&format!(
        "{}/details/1?passkey=release-passkey",
        server.uri()
    ));
    let result = engine
        .download_release(&release)
        .await
        .expect("download resolves");
    assert!(matches!(result, DownloadedRelease::File(_)));
    let mirror_requests = mirror.received_requests().await.expect("mirror requests");
    assert_eq!(mirror_requests.len(), 1);
    assert!(mirror_requests[0].headers.get("x-passkey").is_none());
    assert!(mirror_requests[0].headers.get("referer").is_none());
    assert!(mirror_requests[0].headers.get("user-agent").is_some());
    let server_requests = server.received_requests().await.expect("server requests");
    assert_eq!(server_requests.len(), 1);
    assert_eq!(
        server_requests[0]
            .headers
            .get("x-passkey")
            .and_then(|value| value.to_str().ok()),
        Some("s3cr3t-passkey")
    );
    mirror.verify().await;
    server.verify().await;
}

#[tokio::test]
async fn download_selector_strips_headers_cross_origin() {
    let server = MockServer::start().await;
    let mirror = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/file.torrent"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(V1_TORRENT.to_vec()))
        .expect(1)
        .mount(&mirror)
        .await;
    let yaml = r#"id: cross-selector
name: Cross Selector
description: Cross origin selector fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    "1": Movies
  modes:
    search: [q]
settings:
  - name: mirror
    type: text
  - name: password
    type: password
search:
  path: search
  rows:
    selector: "table tr"
  fields:
    title:
      selector: td.title
    category:
      text: "1"
    size:
      text: "1 GB"
    seeders:
      text: "5"
    download:
      selector: a.download
      attribute: href
download:
  headers:
    X-Passkey:
      - "{{ .Config.password }}"
  selectors:
    - selector: a.download
      attribute: href
"#;
    let mut settings = HashMap::new();
    settings.insert("mirror".to_owned(), mirror.uri());
    settings.insert("password".to_owned(), "s3cr3t-passkey".to_owned());
    let engine = engine_with(&server, yaml, &settings, Duration::ZERO).expect("engine builds");
    let page = format!(
        r#"<a class="download" href="{}/file.torrent">Download</a>"#,
        mirror.uri()
    );
    Mock::given(method("GET"))
        .and(path("/details/1"))
        .respond_with(ResponseTemplate::new(200).set_body_string(page))
        .expect(1)
        .mount(&server)
        .await;
    let release = release_with_download_url(&format!(
        "{}/details/1?passkey=release-passkey",
        server.uri()
    ));
    let result = engine
        .download_release(&release)
        .await
        .expect("download resolves");
    assert!(matches!(result, DownloadedRelease::File(_)));
    let mirror_requests = mirror.received_requests().await.expect("mirror requests");
    assert_eq!(mirror_requests.len(), 1);
    assert!(mirror_requests[0].headers.get("x-passkey").is_none());
    assert!(mirror_requests[0].headers.get("referer").is_none());
    server.verify().await;
    mirror.verify().await;
}

#[tokio::test]
async fn unsupported_download_methods_name_the_indexer() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/details/1"))
        .respond_with(ResponseTemplate::new(200).set_body_string(DOWNLOAD_SELECTOR_PAGE))
        .expect(1)
        .mount(&server)
        .await;
    let yaml = r#"id: bad-method
name: Bad Method
description: Bad method fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    "1": Movies
  modes:
    search: [q]
settings: []
search:
  path: search
  rows:
    selector: "table tr"
  fields:
    title:
      selector: td.title
    category:
      text: "1"
    size:
      text: "1 GB"
    seeders:
      text: "5"
    download:
      selector: a.download
      attribute: href
download:
  method: put
  selectors:
    - selector: a.download
      attribute: href
"#;
    let engine = make_engine(&server, yaml);
    let release = release_with_download_url(&format!("{}/details/1", server.uri()));
    let error = engine
        .download_release(&release)
        .await
        .expect_err("unsupported download method is refused");
    let message = error.to_string();
    assert!(message.contains("Bad Method"), "{message}");
    assert!(message.contains("unsupported request method"), "{message}");
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    server.verify().await;

    server.reset().await;
    let before_yaml = yaml
        .replace("id: bad-method", "id: bad-before-method")
        .replace("name: Bad Method", "name: Bad Before Method")
        .replace(
            "download:\n  method: put\n  selectors:\n    - selector: a.download\n      attribute: href\n",
            "download:\n  before:\n    path: api/hash\n    method: delete\n",
        );
    let engine = make_engine(&server, &before_yaml);
    let error = engine
        .download_release(&release)
        .await
        .expect_err("unsupported before method is refused");
    let message = error.to_string();
    assert!(message.contains("Bad Before Method"), "{message}");
    assert!(message.contains("unsupported request method"), "{message}");
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn download_before_invalid_path_error_scrubs_secret_settings() {
    let server = MockServer::start().await;
    let yaml = r#"id: bad-before-url
name: Bad Before URL
description: Bad before URL fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    "1": Movies
  modes:
    search: [q]
settings:
  - name: password
    type: password
search:
  path: search
  rows:
    selector: "table tr"
  fields:
    title:
      selector: td.title
    category:
      text: "1"
    size:
      text: "1 GB"
    seeders:
      text: "5"
    download:
      selector: a.download
      attribute: href
download:
  before:
    path: "http://[{{ .Config.password }}]"
"#;
    let mut settings = HashMap::new();
    settings.insert("password".to_owned(), "s3cr3t-path".to_owned());
    let engine = engine_with(&server, yaml, &settings, Duration::ZERO).expect("engine builds");
    let release = release_with_download_url(&format!("{}/details/1", server.uri()));
    let error = engine
        .download_release(&release)
        .await
        .expect_err("invalid before URL is refused");
    let message = error.to_string();
    assert!(message.contains("Bad Before URL"), "{message}");
    assert!(message.contains("[redacted]"), "{message}");
    assert!(!message.contains("s3cr3t-path"), "{message}");
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn error_messages_scrub_secret_query_values_after_a_semicolon() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/search"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<div class="error"><span class="message">bad key urltok123</span></div>"#,
        ))
        .mount(&server)
        .await;
    let yaml = r#"id: semicolonsecret
name: Semicolon Secret
description: Semicolon secret fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    "1": Movies
  modes:
    search: [q]
settings: []
search:
  path: "search?foo=1;apikey=urltok123"
  error:
    - selector: div.error
      message:
        selector: span.message
  rows:
    selector: "table tr"
  fields:
    title:
      selector: a.title
    category:
      selector: td.cat
    size:
      selector: td.size
    seeders:
      selector: td.seeders
    download:
      selector: a.download
      attribute: href
"#;
    let engine = make_engine(&server, yaml);
    let caps = engine.caps().await.expect("caps");
    let error = engine
        .search_text(&caps, "anything", &[2000])
        .await
        .expect_err("error block");
    let message = error.to_string();
    assert!(message.contains("[redacted]"), "{message}");
    assert!(!message.contains("urltok123"), "{message}");
}
