use std::time::{Duration, Instant};

use wiremock::matchers::{method, path, query_param, query_param_is_missing};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;

const JACKETT_CAPS: &str = include_str!("../../../../fixtures/torznab/jackett_caps.xml");
const JACKETT_MOVIE: &str = include_str!("../../../../fixtures/torznab/jackett_movie.xml");
const PROWLARR_CAPS: &str = include_str!("../../../../fixtures/torznab/prowlarr_caps_no_imdb.xml");
const PROWLARR_MOVIE: &str = include_str!("../../../../fixtures/torznab/prowlarr_movie.xml");
const ERROR_CREDENTIALS: &str = include_str!("../../../../fixtures/torznab/error_credentials.xml");
const ERROR_FUNCTION: &str = include_str!("../../../../fixtures/torznab/error_function.xml");

fn query() -> MovieQuery {
    MovieQuery {
        tmdb_id: Some(603),
        imdb_id: Some("tt0133093".to_owned()),
        title: "The Matrix".to_owned(),
        year: Some(1999),
        categories: vec![2000, 2040],
    }
}

fn pairs(params: Params) -> Vec<(String, String)> {
    params.into_iter().map(|(k, v)| (k.to_owned(), v)).collect()
}

fn expect(params: Params, expected: &[(&str, &str)]) {
    let expected: Vec<(String, String)> = expected
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    assert_eq!(pairs(params), expected);
}

#[test]
fn a_jackett_caps_answer_lists_modes_and_categories() {
    let caps = parse_caps(JACKETT_CAPS).unwrap();
    let movie = caps.movie_search.unwrap();
    assert!(movie.supports("imdbid") && movie.supports("tmdbid") && movie.supports("q"));
    assert_eq!(caps.search.unwrap().params, ["q"]);
    assert_eq!(caps.limits_max, Some(100));
    assert_eq!(caps.limits_default, Some(100));
    assert!(
        caps.categories
            .iter()
            .any(|c| c.id == 2000 && c.name == "Movies")
    );
    assert!(caps.categories.iter().any(|c| c.id == 2045));
}

#[test]
fn a_mode_marked_unavailable_is_absent() {
    let xml = r#"<caps><searching>
        <search available="yes" supportedParams="q"/>
        <movie-search available="no" supportedParams="q,imdbid"/>
    </searching></caps>"#;
    let caps = parse_caps(xml).unwrap();
    assert!(caps.movie_search.is_none());
    assert!(caps.search.is_some());
}

#[test]
fn an_imdb_id_wins_and_loses_its_prefix() {
    let caps = parse_caps(JACKETT_CAPS).unwrap();
    let params = movie_params(&caps, &query()).unwrap();
    expect(
        params,
        &[("t", "movie"), ("imdbid", "0133093"), ("cat", "2000,2040")],
    );
}

#[test]
fn a_tmdb_id_is_used_when_there_is_no_imdb_id() {
    let caps = parse_caps(JACKETT_CAPS).unwrap();
    let query = MovieQuery {
        imdb_id: None,
        ..query()
    };
    expect(
        movie_params(&caps, &query).unwrap(),
        &[("t", "movie"), ("tmdbid", "603"), ("cat", "2000,2040")],
    );
}

#[test]
fn caps_without_imdbid_fall_back_to_a_text_search() {
    let caps = parse_caps(PROWLARR_CAPS).unwrap();
    expect(
        movie_params(&caps, &query()).unwrap(),
        &[("t", "movie"), ("q", "The Matrix"), ("cat", "2000,2040")],
    );
}

#[test]
fn a_text_search_sends_the_year_only_when_it_is_supported() {
    let xml = r#"<caps><searching>
        <movie-search available="yes" supportedParams="q,year"/>
    </searching></caps>"#;
    let caps = parse_caps(xml).unwrap();
    expect(
        movie_params(
            &caps,
            &MovieQuery {
                categories: vec![],
                ..query()
            },
        )
        .unwrap(),
        &[("t", "movie"), ("q", "The Matrix"), ("year", "1999")],
    );
}

#[test]
fn an_indexer_without_a_movie_mode_gets_a_plain_search_with_the_year_in_the_text() {
    let xml =
        r#"<caps><searching><search available="yes" supportedParams="q"/></searching></caps>"#;
    let caps = parse_caps(xml).unwrap();
    expect(
        movie_params(
            &caps,
            &MovieQuery {
                categories: vec![],
                ..query()
            },
        )
        .unwrap(),
        &[("t", "search"), ("q", "The Matrix 1999")],
    );
}

#[test]
fn an_indexer_that_cannot_search_for_the_movie_is_an_error() {
    let caps = parse_caps("<caps><searching/></caps>").unwrap();
    assert!(matches!(
        movie_params(&caps, &query()),
        Err(TorznabError::Unsupported(_))
    ));
    // Id-only movie search and no id known.
    let xml = r#"<caps><searching>
        <movie-search available="yes" supportedParams="imdbid"/>
    </searching></caps>"#;
    let caps = parse_caps(xml).unwrap();
    let query = MovieQuery {
        imdb_id: None,
        ..query()
    };
    assert!(movie_params(&caps, &query).is_err());
}

#[test]
fn the_feed_uses_the_movie_mode_else_the_plain_search() {
    let caps = parse_caps(JACKETT_CAPS).unwrap();
    expect(
        feed_params(&caps, &[2000]).unwrap(),
        &[("t", "movie"), ("cat", "2000")],
    );
    let xml =
        r#"<caps><searching><search available="yes" supportedParams="q"/></searching></caps>"#;
    expect(
        feed_params(&parse_caps(xml).unwrap(), &[]).unwrap(),
        &[("t", "search")],
    );
    assert!(feed_params(&Caps::default(), &[]).is_err());
}

#[test]
fn feed_params_follow_the_requested_mode_else_search() {
    let caps = parse_caps(
        r#"<caps><searching>
        <search available="yes" supportedParams="q"/>
        <movie-search available="yes" supportedParams="q"/>
        <tv-search available="yes" supportedParams="q"/>
        <music-search available="yes" supportedParams="q"/>
        <book-search available="yes" supportedParams="q"/>
        </searching></caps>"#,
    )
    .unwrap();
    for (mode, function) in [
        (FeedMode::Movie, "movie"),
        (FeedMode::Tv, "tvsearch"),
        (FeedMode::Music, "music"),
        (FeedMode::Book, "book"),
        (FeedMode::Search, "search"),
    ] {
        expect(
            feed_params_for(&caps, &[2000], mode).unwrap(),
            &[("t", function), ("cat", "2000")],
        );
    }
    let search_only = parse_caps(
        r#"<caps><searching><search available="yes" supportedParams="q"/></searching></caps>"#,
    )
    .unwrap();
    expect(
        feed_params_for(&search_only, &[3000], FeedMode::Music).unwrap(),
        &[("t", "search"), ("cat", "3000")],
    );
    assert!(feed_params_for(&Caps::default(), &[], FeedMode::Search).is_err());
    assert!(feed_params_for(&search_only, &[], FeedMode::Search).is_ok());
    let movie_only = parse_caps(
        r#"<caps><searching><movie-search available="yes" supportedParams="q"/></searching></caps>"#,
    )
    .unwrap();
    assert!(feed_params_for(&movie_only, &[], FeedMode::Movie).is_ok());
    assert!(feed_params_for(&movie_only, &[], FeedMode::Music).is_err());
}

#[tokio::test]
async fn paged_search_clamps_limit_and_sends_offset() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("t", "movie"))
        .and(query_param("imdbid", "0133093"))
        .and(query_param("limit", "30"))
        .and(query_param("offset", "40"))
        .respond_with(xml(JACKETT_MOVIE))
        .expect(1)
        .mount(&server)
        .await;
    let caps = parse_caps(
        r#"<caps><limits max="30" default="100"/>
        <searching><movie-search available="yes" supportedParams="q,imdbid"/></searching>
        </caps>"#,
    )
    .unwrap();
    let releases = client(&server, "k")
        .search_movie_page(
            &caps,
            &query(),
            PageRequest {
                limit: Some(100),
                offset: 40,
            },
        )
        .await
        .unwrap();
    assert_eq!(releases.len(), 2);
}

#[test]
fn text_params_follow_caps() {
    let caps = parse_caps(JACKETT_CAPS).unwrap();
    expect(
        text_params(&caps, " The Matrix 1999 ", &[2000, 2040]).unwrap(),
        &[
            ("t", "search"),
            ("q", "The Matrix 1999"),
            ("cat", "2000,2040"),
        ],
    );
    assert!(matches!(
        text_params(&caps, "   ", &[]),
        Err(TorznabError::Unsupported(_))
    ));
    assert!(matches!(
        text_params(&Caps::default(), "Matrix", &[]),
        Err(TorznabError::Unsupported(_))
    ));
}

#[test]
fn a_jackett_feed_parses_every_field() {
    let releases = parse_feed(JACKETT_MOVIE).unwrap();
    // The third item has no link and is skipped.
    assert_eq!(releases.len(), 2);
    let first = &releases[0];
    assert_eq!(first.title, "The.Matrix.1999.1080p.BluRay.x264-GRP");
    assert_eq!(first.guid, "https://tracker.example/details/1001");
    assert_eq!(first.size, Some(8_589_934_592));
    assert_eq!(first.seeders, Some(42));
    assert_eq!(first.peers, Some(45));
    assert_eq!(
        first.info_hash.as_deref(),
        Some("c9e15763f722f23e98a29decdfae341b98d53056")
    );
    assert!(
        first
            .download_url
            .as_deref()
            .unwrap()
            .contains("/dl/exampletracker/")
    );
    assert!(
        first
            .magnet_url
            .as_deref()
            .unwrap()
            .starts_with("magnet:?xt=urn:btih:")
    );
    assert_eq!(first.categories, [2000, 2040]);
    // A download volume factor of 0 is freeleech (flag 1).
    assert_eq!(first.indexer_flags, [1]);
    assert_eq!(
        first.published.unwrap().to_rfc3339(),
        "2026-11-22T18:30:00+00:00"
    );
}

#[test]
fn a_magnet_in_the_link_element_becomes_the_magnet_url() {
    let second = &parse_feed(JACKETT_MOVIE).unwrap()[1];
    assert_eq!(second.download_url, None);
    assert!(
        second
            .magnet_url
            .as_deref()
            .unwrap()
            .starts_with("magnet:?xt=urn:btih:0123")
    );
    assert_eq!(second.seeders, Some(0));
    assert!(second.indexer_flags.is_empty());
    assert_eq!(second.size, Some(21_474_836_480));
    assert_eq!(second.categories, [2045]);
    assert_eq!(second.info_hash, None);
}

#[test]
fn a_prowlarr_feed_parses_with_gmt_dates_and_size_attributes() {
    let releases = parse_feed(PROWLARR_MOVIE).unwrap();
    assert_eq!(releases.len(), 1);
    let release = &releases[0];
    assert_eq!(release.title, "Inception 2010 1080p BluRay DTS x264-GRP");
    assert_eq!(release.size, Some(12_884_901_888));
    assert_eq!(release.seeders, Some(120));
    assert_eq!(release.peers, Some(150));
    assert_eq!(
        release.info_hash.as_deref(),
        Some("aabbccddeeff00112233445566778899aabbccdd")
    );
    assert_eq!(release.magnet_url, None);
    assert_eq!(
        release.published.unwrap().to_rfc3339(),
        "2026-11-17T12:00:00+00:00"
    );
}

#[test]
fn duplicate_guids_keep_the_first_item() {
    let xml = r#"<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
      <channel>
        <item>
          <title>First.Release</title>
          <guid>same-guid</guid>
          <link>magnet:?xt=urn:btih:aaa</link>
        </item>
        <item>
          <title>Repeated.Release</title>
          <guid>same-guid</guid>
          <link>magnet:?xt=urn:btih:bbb</link>
        </item>
        <item>
          <title>Other.Release</title>
          <guid>other-guid</guid>
          <link>magnet:?xt=urn:btih:ccc</link>
        </item>
      </channel>
    </rss>"#;
    let page = parse_feed_page(xml).unwrap();
    assert_eq!(page.item_count, 3);
    let releases = page.releases;
    assert_eq!(
        releases
            .iter()
            .map(|r| r.title.as_str())
            .collect::<Vec<_>>(),
        ["First.Release", "Other.Release"]
    );
}

#[test]
fn volume_factors_and_tags_become_indexer_flags() {
    let item = |attrs: &str| {
        parse_feed(&format!(
            r#"<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
              <channel><item><title>Release</title><link>magnet:?xt=urn:btih:abc</link>
              {attrs}</item></channel></rss>"#
        ))
        .unwrap()[0]
            .indexer_flags
            .clone()
    };
    let attr =
        |name: &str, value: &str| format!(r#"<torznab:attr name="{name}" value="{value}" />"#);
    // Freeleech with double upload and both tags.
    assert_eq!(
        item(
            &[
                attr("downloadvolumefactor", "0"),
                attr("uploadvolumefactor", "2"),
                attr("tag", "INTERNAL"),
                attr("tag", "Scene"),
            ]
            .concat()
        ),
        [1, 4, 32, 128]
    );
    assert_eq!(item(&attr("downloadvolumefactor", "0.5")), [2]);
    assert_eq!(item(&attr("downloadvolumefactor", "0.25")), [256]);
    assert_eq!(item(&attr("downloadvolumefactor", "0.75")), [512]);
    // Ordinary factors, an unreadable factor and missing attributes name
    // no flag.
    assert!(
        item(
            &[
                attr("downloadvolumefactor", "1"),
                attr("uploadvolumefactor", "1"),
                attr("tag", "other"),
            ]
            .concat()
        )
        .is_empty()
    );
    assert!(item(&attr("downloadvolumefactor", "soon")).is_empty());
    assert!(item("").is_empty());
}

#[test]
fn minimum_ratio_and_seed_time_are_read_from_feed_attributes() {
    let parse = |attrs: &str| {
        parse_feed(&format!(
            r#"<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
              <channel><item><title>Release</title><link>magnet:?xt=urn:btih:abc</link>
              {attrs}</item></channel></rss>"#
        ))
        .unwrap()
        .remove(0)
    };
    let attr =
        |name: &str, value: &str| format!(r#"<torznab:attr name="{name}" value="{value}" />"#);
    let release = parse(
        &[
            attr("minimumratio", "1.5"),
            attr("minimumseedtime", "172800"),
        ]
        .concat(),
    );
    assert_eq!(release.minimum_ratio, Some(1.5));
    assert_eq!(release.minimum_seed_time_seconds, Some(172_800));
    // Zero is a stated minimum; negative and unreadable values are ignored.
    let release = parse(&[attr("minimumratio", "0"), attr("minimumseedtime", "0")].concat());
    assert_eq!(release.minimum_ratio, Some(0.0));
    assert_eq!(release.minimum_seed_time_seconds, Some(0));
    let release = parse(
        &[
            attr("minimumratio", "-1"),
            attr("minimumseedtime", "-5"),
            attr("minimumseedtime", "soon"),
        ]
        .concat(),
    );
    assert_eq!(release.minimum_ratio, None);
    assert_eq!(release.minimum_seed_time_seconds, None);
    let release = parse("");
    assert_eq!(release.minimum_ratio, None);
    assert_eq!(release.minimum_seed_time_seconds, None);
}

#[test]
fn a_negative_minimum_before_a_valid_one_keeps_the_valid_value() {
    let parse = |attrs: &str| {
        parse_feed(&format!(
            r#"<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
              <channel><item><title>Release</title><link>magnet:?xt=urn:btih:abc</link>
              {attrs}</item></channel></rss>"#
        ))
        .unwrap()
        .remove(0)
    };
    let attr =
        |name: &str, value: &str| format!(r#"<torznab:attr name="{name}" value="{value}" />"#);
    let release = parse(
        &[
            attr("minimumratio", "-1"),
            attr("minimumratio", "1.5"),
            attr("minimumseedtime", "-5"),
            attr("minimumseedtime", "172800"),
        ]
        .concat(),
    );
    assert_eq!(release.minimum_ratio, Some(1.5));
    assert_eq!(release.minimum_seed_time_seconds, Some(172_800));
}

#[test]
fn a_fractional_seed_time_rounds_up_and_a_huge_one_is_ignored() {
    let parse = |attrs: &str| {
        parse_feed(&format!(
            r#"<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
              <channel><item><title>Release</title><link>magnet:?xt=urn:btih:abc</link>
              {attrs}</item></channel></rss>"#
        ))
        .unwrap()
        .remove(0)
    };
    let attr =
        |name: &str, value: &str| format!(r#"<torznab:attr name="{name}" value="{value}" />"#);
    let release = parse(&attr("minimumseedtime", "3600.9"));
    assert_eq!(release.minimum_seed_time_seconds, Some(3_601));
    let release = parse(
        &[
            attr("minimumseedtime", "1e20"),
            attr("minimumseedtime", "7200"),
        ]
        .concat(),
    );
    assert_eq!(release.minimum_seed_time_seconds, Some(7_200));
}

#[test]
fn error_elements_are_named() {
    assert_eq!(parse_feed(ERROR_CREDENTIALS), Err(TorznabError::ApiKey));
    assert_eq!(parse_caps(ERROR_CREDENTIALS), Err(TorznabError::ApiKey));
    assert_eq!(
        parse_feed(ERROR_FUNCTION),
        Err(TorznabError::Indexer {
            code: 203,
            description: "Function Not Available: movie search not supported".to_owned(),
            retry_after: None,
        })
    );
    // A 429 error element is rate limiting with no stated wait when parsed
    // on its own; over HTTP the Retry-After header fills the wait in (the
    // `a_429_reports_the_wait_to_back_off` test below).
    assert_eq!(
        parse_feed(r#"<error code="429" description="Too many requests" />"#),
        Err(TorznabError::RateLimited { retry_after: None })
    );
    assert_eq!(
        parse_caps(r#"<error code="429" description="Too many requests" />"#),
        Err(TorznabError::RateLimited { retry_after: None })
    );
}

#[test]
fn an_html_page_or_the_wrong_document_is_not_torznab() {
    for body in [
        "<html><body>Login</body></html>",
        "not xml at all",
        "<rss/>x",
    ] {
        assert!(matches!(
            parse_feed(body),
            Err(TorznabError::Unavailable(_))
        ));
    }
    assert!(matches!(
        parse_caps(JACKETT_MOVIE),
        Err(TorznabError::Unavailable(_))
    ));
}

#[test]
fn a_doctype_is_refused() {
    let xml = r#"<?xml version="1.0"?><!DOCTYPE x [<!ENTITY a "aaaa">]><rss/>"#;
    assert!(matches!(parse_feed(xml), Err(TorznabError::Unavailable(_))));
}

fn client(server: &MockServer, key: &str) -> TorznabClient {
    TorznabClient::new(OutboundClient::new().unwrap(), &server.uri(), key)
}

fn xml(body: &str) -> ResponseTemplate {
    ResponseTemplate::new(200)
        .insert_header("content-type", "application/xml")
        .set_body_string(body)
}

#[tokio::test]
async fn caps_then_an_id_search_send_the_key_and_the_parameters() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .and(query_param("apikey", "secret"))
        .respond_with(xml(JACKETT_CAPS))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("t", "movie"))
        .and(query_param("imdbid", "0133093"))
        .and(query_param("cat", "2000,2040"))
        .and(query_param("limit", "100"))
        .and(query_param("apikey", "secret"))
        .respond_with(xml(JACKETT_MOVIE))
        .mount(&server)
        .await;
    let client = client(&server, "secret");
    let caps = client.caps().await.unwrap();
    let releases = client.search_movie(&caps, &query()).await.unwrap();
    assert_eq!(releases.len(), 2);
}

#[tokio::test]
async fn an_indexer_without_imdbid_is_searched_by_text() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("t", "movie"))
        .and(query_param("q", "The Matrix"))
        .and(query_param_is_missing("imdbid"))
        .and(query_param_is_missing("tmdbid"))
        .respond_with(xml(PROWLARR_MOVIE))
        .expect(1)
        .mount(&server)
        .await;
    let caps = parse_caps(PROWLARR_CAPS).unwrap();
    let releases = client(&server, "k")
        .search_movie(&caps, &query())
        .await
        .unwrap();
    assert_eq!(releases.len(), 1);
}

#[tokio::test]
async fn the_latest_feed_has_no_query_text() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("t", "movie"))
        .and(query_param_is_missing("q"))
        .and(query_param("limit", "100"))
        .and(query_param_is_missing("offset"))
        .respond_with(xml(JACKETT_MOVIE))
        .mount(&server)
        .await;
    let caps = parse_caps(JACKETT_CAPS).unwrap();
    let page = client(&server, "k").latest(&caps, &[], 0).await.unwrap();
    assert_eq!(page.releases.len(), 2);
    assert_eq!(page.item_count, 3, "the skipped item is still counted");
}

#[tokio::test]
async fn paged_latest_clamps_limit_and_sends_offset() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("t", "movie"))
        .and(query_param("limit", "30"))
        .and(query_param("offset", "30"))
        .respond_with(xml(JACKETT_MOVIE))
        .expect(1)
        .mount(&server)
        .await;
    let caps = parse_caps(
        r#"<caps>
        <limits max="30" default="100"/>
        <searching><movie-search available="yes" supportedParams="q"/></searching>
        </caps>"#,
    )
    .unwrap();
    assert_eq!(caps.limits_max, Some(30));
    assert_eq!(caps.limits_default, Some(100));
    assert_eq!(
        client(&server, "k")
            .latest(&caps, &[], 30)
            .await
            .unwrap()
            .releases
            .len(),
        2
    );
}

#[tokio::test]
async fn latest_without_caps_limits_sends_no_limit_or_offset() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("t", "movie"))
        .and(query_param_is_missing("limit"))
        .and(query_param_is_missing("offset"))
        .respond_with(xml(JACKETT_MOVIE))
        .expect(1)
        .mount(&server)
        .await;
    let caps =
        parse_caps(r#"<caps><searching><movie-search available="yes" supportedParams="q"/></searching></caps>"#)
            .unwrap();
    assert_eq!(
        client(&server, "k")
            .latest(&caps, &[], 100)
            .await
            .unwrap()
            .releases
            .len(),
        2
    );
}

#[tokio::test]
async fn a_wrong_key_is_named_on_200_and_on_401() {
    for status in [200, 401, 403] {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(status)
                    .insert_header("content-type", "application/xml")
                    .set_body_string(ERROR_CREDENTIALS),
            )
            .mount(&server)
            .await;
        assert_eq!(
            client(&server, "wrong").caps().await.unwrap_err(),
            TorznabError::ApiKey,
            "{status}"
        );
    }
    // A bare 401 without a body.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    assert_eq!(
        client(&server, "wrong").caps().await.unwrap_err(),
        TorznabError::ApiKey
    );
}

#[tokio::test]
async fn a_429_reports_the_wait_to_back_off() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "120"))
        .mount(&server)
        .await;
    assert_eq!(
        client(&server, "k").caps().await.unwrap_err(),
        TorznabError::RateLimited {
            retry_after: Some(Duration::from_secs(120))
        }
    );
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(429))
        .mount(&server)
        .await;
    assert_eq!(
        client(&server, "k").caps().await.unwrap_err(),
        TorznabError::RateLimited { retry_after: None }
    );

    // The same wait arrives on an `<error code="429">` body.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("retry-after", "45")
                .set_body_string(r#"<error code="429" description="Too many requests" />"#),
        )
        .mount(&server)
        .await;
    assert_eq!(
        client(&server, "k").caps().await.unwrap_err(),
        TorznabError::RateLimited {
            retry_after: Some(Duration::from_secs(45))
        }
    );

    // HTTP-date is the other standard Retry-After form.
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let now = chrono::DateTime::from_timestamp(i64::try_from(now_secs).unwrap_or(0), 0).unwrap();
    let retry_at = (now + chrono::Duration::seconds(60)).to_rfc2822();
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", retry_at))
        .mount(&server)
        .await;
    let error = client(&server, "k").caps().await.unwrap_err();
    let TorznabError::RateLimited {
        retry_after: Some(wait),
    } = error
    else {
        panic!("expected rate limit with an HTTP-date wait, got {error:?}");
    };
    assert!((50..=60).contains(&wait.as_secs()), "{wait:?}");
}

#[tokio::test]
async fn generic_http_4xx_keeps_its_status_and_retry_after() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(404).insert_header("retry-after", "30"))
        .mount(&server)
        .await;
    let error = client(&server, "k").caps().await.unwrap_err();
    match error {
        TorznabError::HttpStatus {
            status,
            retry_after,
            ..
        } => {
            assert_eq!(status, 404);
            assert_eq!(retry_after, Some(Duration::from_secs(30)));
        }
        other => panic!("expected an HTTP status error, got {other:?}"),
    }
}

#[tokio::test]
async fn a_server_error_names_the_status_and_not_the_key() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(502).set_body_string("<html>Bad gateway</html>"))
        .mount(&server)
        .await;
    let error = client(&server, "topsecret").caps().await.unwrap_err();
    let text = error.to_string();
    assert!(text.contains("502"), "{text}");
    assert!(!text.contains("topsecret"));
}

#[tokio::test]
async fn a_refused_connection_does_not_leak_the_key() {
    // Port 1 refuses the connection on every test machine.
    let client = TorznabClient::new(
        OutboundClient::new().unwrap(),
        "http://127.0.0.1:1/",
        "topsecret",
    );
    let error = client.caps().await.unwrap_err();
    assert!(
        matches!(error, TorznabError::Unavailable(_)),
        "expected an unavailable error, got {error:?}"
    );
    assert!(!error.to_string().contains("topsecret"));
    assert!(!format!("{client:?}").contains("topsecret"));
}

#[tokio::test]
async fn a_refused_address_is_not_called() {
    let client = TorznabClient::new(
        OutboundClient::new().unwrap(),
        "http://169.254.169.254/",
        "k",
    );
    assert_eq!(
        client.caps().await.unwrap_err(),
        TorznabError::Url(UrlError::Address)
    );
}

fn tv_query() -> TvQuery {
    TvQuery {
        tvdb_id: Some(78804),
        tmdb_id: Some(1399),
        imdb_id: Some("tt0944947".to_owned()),
        title: "Game of Thrones".to_owned(),
        season: Some(1),
        episode: Some(2),
        categories: vec![5000, 5030],
    }
}

#[test]
fn a_jackett_caps_answer_lists_the_tv_search_mode() {
    let caps = parse_caps(JACKETT_CAPS).unwrap();
    let tv = caps.tv_search.expect("jackett advertises tv-search");
    assert!(tv.supports("season") && tv.supports("ep") && tv.supports("tvdbid"));
    assert!(!tv.supports("tmdbid"));
}

#[test]
fn a_mode_marked_unavailable_tv_search_is_absent() {
    let xml = r#"<caps><searching>
        <tv-search available="no" supportedParams="season,ep"/>
    </searching></caps>"#;
    assert!(parse_caps(xml).unwrap().tv_search.is_none());
}

#[test]
fn an_episode_search_sends_the_tvdb_id_season_and_episode() {
    let caps = parse_caps(JACKETT_CAPS).unwrap();
    expect(
        tv_params(&caps, &tv_query()).unwrap(),
        &[
            ("t", "tvsearch"),
            ("tvdbid", "78804"),
            ("season", "1"),
            ("ep", "2"),
            ("cat", "5000,5030"),
        ],
    );
}

#[test]
fn a_season_search_sends_no_episode() {
    let caps = parse_caps(JACKETT_CAPS).unwrap();
    let query = TvQuery {
        episode: None,
        ..tv_query()
    };
    expect(
        tv_params(&caps, &query).unwrap(),
        &[
            ("t", "tvsearch"),
            ("tvdbid", "78804"),
            ("season", "1"),
            ("cat", "5000,5030"),
        ],
    );
}

#[test]
fn a_tv_search_falls_back_to_the_imdb_id_then_text() {
    let caps = parse_caps(JACKETT_CAPS).unwrap();
    let by_imdb = TvQuery {
        tvdb_id: None,
        categories: vec![],
        ..tv_query()
    };
    expect(
        tv_params(&caps, &by_imdb).unwrap(),
        &[
            ("t", "tvsearch"),
            ("imdbid", "0944947"),
            ("season", "1"),
            ("ep", "2"),
        ],
    );
    let by_text = TvQuery {
        tvdb_id: None,
        imdb_id: None,
        ..by_imdb.clone()
    };
    expect(
        tv_params(&caps, &by_text).unwrap(),
        &[
            ("t", "tvsearch"),
            ("q", "Game of Thrones"),
            ("season", "1"),
            ("ep", "2"),
        ],
    );
    // A TMDB id is not used when the mode does not advertise `tmdbid`.
    let by_tmdb = TvQuery {
        imdb_id: None,
        ..by_imdb
    };
    assert!(
        pairs(tv_params(&caps, &by_tmdb).unwrap())
            .contains(&("q".to_owned(), "Game of Thrones".to_owned()))
    );
}

#[test]
fn a_tv_text_search_carries_the_numbering_when_no_params_are_supported() {
    let xml = r#"<caps><searching>
        <tv-search available="yes" supportedParams="q"/>
    </searching></caps>"#;
    let caps = parse_caps(xml).unwrap();
    let query = TvQuery {
        tvdb_id: None,
        imdb_id: None,
        categories: vec![],
        ..tv_query()
    };
    expect(
        tv_params(&caps, &query).unwrap(),
        &[("t", "tvsearch"), ("q", "Game of Thrones S01E02")],
    );
}

#[test]
fn an_indexer_without_a_tv_mode_gets_a_plain_search_with_the_numbering() {
    let xml =
        r#"<caps><searching><search available="yes" supportedParams="q"/></searching></caps>"#;
    let caps = parse_caps(xml).unwrap();
    let season = TvQuery {
        episode: None,
        categories: vec![],
        ..tv_query()
    };
    expect(
        tv_params(&caps, &season).unwrap(),
        &[("t", "search"), ("q", "Game of Thrones S01")],
    );
    assert!(tv_params(&Caps::default(), &tv_query()).is_err());
}

#[tokio::test]
async fn a_tv_search_sends_tvsearch_with_the_show_ids() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("t", "tvsearch"))
        .and(query_param("tvdbid", "78804"))
        .and(query_param("season", "1"))
        .and(query_param("ep", "2"))
        .and(query_param("limit", "100"))
        .and(query_param("apikey", "secret"))
        .respond_with(xml(JACKETT_MOVIE))
        .expect(1)
        .mount(&server)
        .await;
    let caps = parse_caps(JACKETT_CAPS).unwrap();
    let releases = client(&server, "secret")
        .search_tv(&caps, &tv_query())
        .await
        .unwrap();
    assert_eq!(releases.len(), 2);
}

#[tokio::test]
async fn a_text_search_sends_the_query_categories_and_limit() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("t", "search"))
        .and(query_param("q", "The Matrix"))
        .and(query_param("cat", "2000"))
        .and(query_param("limit", "100"))
        .and(query_param("apikey", "secret"))
        .respond_with(xml(JACKETT_MOVIE))
        .expect(1)
        .mount(&server)
        .await;
    let caps = parse_caps(JACKETT_CAPS).unwrap();
    let releases = client(&server, "secret")
        .search_text(&caps, "The Matrix", &[2000])
        .await
        .unwrap();
    assert_eq!(releases.len(), 2);
}

#[tokio::test]
async fn download_fetches_the_release_address_without_the_key() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/release.torrent"))
        .and(query_param_is_missing("apikey"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(b"torrent-bytes".to_vec(), "application/x-bittorrent"),
        )
        .expect(1)
        .mount(&server)
        .await;
    let bytes = client(&server, "secret")
        .download(&format!("{}/release.torrent", server.uri()))
        .await
        .unwrap();
    assert_eq!(bytes, b"torrent-bytes");
}

#[tokio::test]
async fn the_test_reads_caps_and_asks_for_one_item() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .respond_with(xml(JACKETT_CAPS))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("t", "movie"))
        .and(query_param("limit", "1"))
        .respond_with(xml(JACKETT_MOVIE))
        .expect(1)
        .mount(&server)
        .await;
    let caps = client(&server, "k").test().await.unwrap();
    assert!(caps.movie_search.is_some());
}

#[tokio::test]
async fn the_test_finds_a_wrong_key_that_caps_does_not_check() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .respond_with(xml(JACKETT_CAPS))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("t", "movie"))
        .respond_with(xml(ERROR_CREDENTIALS))
        .mount(&server)
        .await;
    assert_eq!(
        client(&server, "wrong").test().await.unwrap_err(),
        TorznabError::ApiKey
    );
}

#[tokio::test]
async fn caps_error_text_redacts_the_configured_key() {
    let fixture_key = "distinct-key-3f9c1d7e2b6a4c8d";
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("apikey", fixture_key))
        .respond_with(xml(&format!(
            r#"<error code="202" description="bad apikey={fixture_key}"/>"#
        )))
        .mount(&server)
        .await;

    let error = client(&server, fixture_key).caps().await.unwrap_err();
    match &error {
        TorznabError::Indexer {
            code, description, ..
        } => {
            assert_eq!(*code, 202);
            assert!(description.contains("[redacted]"), "{description}");
            assert!(!description.contains(fixture_key));
        }
        other => panic!("expected an indexer error, got {other:?}"),
    }
    assert!(!format!("{error:?}").contains(fixture_key));
    assert!(!error.to_string().contains(fixture_key));
}

#[tokio::test]
async fn http_error_body_redacts_the_configured_key() {
    let fixture_key = "distinct-key-3f9c1d7e2b6a4c8d";
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(500)
                .insert_header("content-type", "text/plain")
                .set_body_string(format!("upstream rejected apikey {fixture_key}")),
        )
        .mount(&server)
        .await;

    let error = client(&server, fixture_key).caps().await.unwrap_err();
    match &error {
        TorznabError::HttpStatus {
            status,
            description,
            retry_after,
        } => {
            assert_eq!(*status, 500);
            assert!(retry_after.is_none());
            assert!(description.contains("[redacted]"), "{description}");
            assert!(!description.contains(fixture_key));
        }
        other => panic!("expected an HTTP status error, got {other:?}"),
    }
    assert!(!format!("{error:?}").contains(fixture_key));
    assert!(!error.to_string().contains(fixture_key));
}

#[tokio::test]
async fn the_minimum_delay_is_shared_across_clients_for_one_indexer() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .respond_with(xml(JACKETT_CAPS))
        .expect(2)
        .mount(&server)
        .await;

    let pacer = RequestPacer::default();
    let first = client(&server, "k").with_min_delay(Duration::from_millis(100), pacer.clone());
    let second = client(&server, "k").with_min_delay(Duration::from_millis(100), pacer);
    let started = Instant::now();
    first.caps().await.unwrap();
    second.caps().await.unwrap();
    assert!(started.elapsed() >= Duration::from_millis(90));
}
