use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use wiremock::matchers::{method, path, query_param, query_param_is_missing};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;

fn fixed_now() -> DateTime<Utc> {
    DateTime::from_timestamp(1_700_000_000, 0).unwrap()
}

/// A test indexer can be added in one file: implement the trait and use it
/// through the same calls the routes and RSS sync make.
struct TestIndexer;

#[async_trait]
impl Indexer for TestIndexer {
    async fn caps(&self) -> Result<Caps, IndexerError> {
        Ok(Caps {
            search: Some(SearchMode {
                params: vec!["q".to_owned()],
            }),
            movie_search: Some(SearchMode {
                params: vec!["q".to_owned()],
            }),
            tv_search: Some(SearchMode {
                params: vec!["q".to_owned()],
            }),
            ..Caps::default()
        })
    }

    async fn search_movie(
        &self,
        _caps: &Caps,
        query: &MovieQuery,
    ) -> Result<Vec<IndexerRelease>, IndexerError> {
        Ok(vec![self.release(&query.title)])
    }

    async fn search_tv(
        &self,
        _caps: &Caps,
        query: &TvQuery,
    ) -> Result<Vec<IndexerRelease>, IndexerError> {
        Ok(vec![self.release(&query.title)])
    }

    async fn search_text(
        &self,
        _caps: &Caps,
        query: &str,
        _category_ids: &[i32],
    ) -> Result<Vec<IndexerRelease>, IndexerError> {
        Ok(vec![self.release(query)])
    }

    async fn latest(
        &self,
        _caps: &Caps,
        _category_ids: &[i32],
        _offset: u32,
    ) -> Result<FeedPage<IndexerRelease>, IndexerError> {
        Ok(FeedPage {
            releases: vec![self.release("Latest")],
            item_count: 1,
        })
    }

    async fn download(&self, release: &IndexerRelease) -> Result<Vec<u8>, IndexerError> {
        Ok(release.title.as_bytes().to_vec())
    }

    async fn test(&self) -> Result<Caps, IndexerError> {
        self.caps().await
    }
}

impl TestIndexer {
    fn release(&self, title: &str) -> IndexerRelease {
        IndexerRelease {
            protocol: Protocol::Torrent,
            title: title.to_owned(),
            guid: title.to_owned(),
            size: Some(1024),
            download_url: Some("http://indexer.test/download".to_owned()),
            magnet_url: None,
            info_hash: None,
            seeders: Some(4),
            peers: Some(6),
            published: Some(fixed_now()),
            usenet_date: None,
            categories: vec![2000],
            grabs: None,
            imdb_id: None,
            tmdb_id: None,
            files: None,
            poster: None,
            group: None,
            password_protected: None,
            indexer_flags: vec![1],
        }
    }
}

struct PagedIndexer {
    pages: Mutex<VecDeque<FeedPage<IndexerRelease>>>,
    offsets: Mutex<Vec<u32>>,
}

impl PagedIndexer {
    fn new(pages: Vec<Vec<IndexerRelease>>) -> Self {
        let pages = pages
            .into_iter()
            .map(|releases| {
                let item_count = u32::try_from(releases.len()).unwrap_or(u32::MAX);
                FeedPage {
                    releases,
                    item_count,
                }
            })
            .collect();
        Self::with_pages(pages)
    }

    fn with_pages(pages: Vec<FeedPage<IndexerRelease>>) -> Self {
        Self {
            pages: Mutex::new(pages.into()),
            offsets: Mutex::new(Vec::new()),
        }
    }

    fn offsets(&self) -> Vec<u32> {
        self.offsets.lock().unwrap().clone()
    }
}

#[async_trait]
impl Indexer for PagedIndexer {
    async fn caps(&self) -> Result<Caps, IndexerError> {
        Err(IndexerError::Unsupported(
            "not used in this test".to_owned(),
        ))
    }

    async fn search_movie(
        &self,
        _caps: &Caps,
        _query: &MovieQuery,
    ) -> Result<Vec<IndexerRelease>, IndexerError> {
        Err(IndexerError::Unsupported(
            "not used in this test".to_owned(),
        ))
    }

    async fn search_tv(
        &self,
        _caps: &Caps,
        _query: &TvQuery,
    ) -> Result<Vec<IndexerRelease>, IndexerError> {
        Err(IndexerError::Unsupported(
            "not used in this test".to_owned(),
        ))
    }

    async fn search_text(
        &self,
        _caps: &Caps,
        _query: &str,
        _category_ids: &[i32],
    ) -> Result<Vec<IndexerRelease>, IndexerError> {
        Err(IndexerError::Unsupported(
            "not used in this test".to_owned(),
        ))
    }

    async fn latest(
        &self,
        _caps: &Caps,
        _category_ids: &[i32],
        offset: u32,
    ) -> Result<FeedPage<IndexerRelease>, IndexerError> {
        self.offsets.lock().unwrap().push(offset);
        Ok(self.pages.lock().unwrap().pop_front().unwrap_or(FeedPage {
            releases: Vec::new(),
            item_count: 0,
        }))
    }

    async fn download(&self, _release: &IndexerRelease) -> Result<Vec<u8>, IndexerError> {
        Err(IndexerError::Unsupported(
            "not used in this test".to_owned(),
        ))
    }

    async fn test(&self) -> Result<Caps, IndexerError> {
        self.caps().await
    }
}

fn paged_caps(page_size: u32) -> Caps {
    Caps {
        limits_max: Some(page_size),
        limits_default: Some(page_size),
        ..Caps::default()
    }
}

fn guids(releases: &[IndexerRelease]) -> Vec<&str> {
    releases
        .iter()
        .map(|release| release.guid.as_str())
        .collect()
}

fn single_item_feed(guid: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
<channel><item>
  <title>{guid}</title>
  <guid>{guid}</guid>
  <pubDate>Mon, 30 Nov 2026 10:00:00 +0000</pubDate>
  <torznab:attr name="magneturl" value="magnet:?xt=urn:btih:aabb"/>
</item></channel></rss>"#
    )
}

#[test]
fn caps_page_size_uses_limits_within_bounds() {
    let caps = |max, default| Caps {
        limits_max: max,
        limits_default: default,
        ..Caps::default()
    };
    assert_eq!(caps(Some(100), Some(50)).page_size(), Some(50));
    assert_eq!(caps(Some(30), Some(100)).page_size(), Some(30));
    assert_eq!(caps(Some(100), None).page_size(), Some(100));
    assert_eq!(caps(None, Some(50)).page_size(), Some(50));
    assert_eq!(caps(Some(0), Some(0)).page_size(), None);
    assert_eq!(caps(None, None).page_size(), None);
}

#[tokio::test]
async fn latest_pages_stops_at_a_repeated_page() {
    let indexer = PagedIndexer::new(vec![
        vec![TestIndexer.release("a"), TestIndexer.release("b")],
        vec![TestIndexer.release("a"), TestIndexer.release("b")],
        vec![TestIndexer.release("c")],
    ]);
    let releases = latest_pages(&indexer, &paged_caps(2), &[], Some("missing"), 5)
        .await
        .unwrap();
    assert_eq!(guids(&releases), ["a", "b"]);
    assert_eq!(indexer.offsets(), [0, 2]);
}

#[tokio::test]
async fn latest_pages_stops_at_an_empty_page() {
    let indexer = PagedIndexer::new(vec![
        vec![TestIndexer.release("a"), TestIndexer.release("b")],
        Vec::new(),
        vec![TestIndexer.release("c")],
    ]);
    let releases = latest_pages(&indexer, &paged_caps(2), &[], Some("missing"), 5)
        .await
        .unwrap();
    assert_eq!(guids(&releases), ["a", "b"]);
    assert_eq!(indexer.offsets(), [0, 2]);
}

#[tokio::test]
async fn latest_pages_advances_by_the_raw_item_count() {
    let indexer = PagedIndexer::with_pages(vec![
        FeedPage {
            releases: vec![TestIndexer.release("a"), TestIndexer.release("b")],
            item_count: 5,
        },
        FeedPage {
            releases: vec![TestIndexer.release("c")],
            item_count: 1,
        },
    ]);
    let releases = latest_pages(&indexer, &paged_caps(5), &[], Some("c"), 5)
        .await
        .unwrap();
    assert_eq!(guids(&releases), ["a", "b", "c"]);
    assert_eq!(indexer.offsets(), [0, 5]);
}

#[tokio::test]
async fn latest_pages_stops_when_every_raw_item_is_filtered_out() {
    let indexer = PagedIndexer::with_pages(vec![
        FeedPage {
            releases: Vec::new(),
            item_count: 2,
        },
        FeedPage {
            releases: vec![TestIndexer.release("later")],
            item_count: 1,
        },
    ]);
    let releases = latest_pages(&indexer, &paged_caps(2), &[], Some("missing"), 5)
        .await
        .unwrap();
    assert!(releases.is_empty());
    assert_eq!(indexer.offsets(), [0]);
}

#[tokio::test]
async fn latest_pages_stops_at_the_last_seen_item() {
    let indexer = PagedIndexer::new(vec![
        vec![TestIndexer.release("a"), TestIndexer.release("b")],
        vec![TestIndexer.release("c"), TestIndexer.release("marker")],
        vec![TestIndexer.release("older")],
    ]);
    let releases = latest_pages(&indexer, &paged_caps(2), &[], Some("marker"), 5)
        .await
        .unwrap();
    assert_eq!(guids(&releases), ["a", "b", "c", "marker"]);
    assert_eq!(indexer.offsets(), [0, 2]);
}

#[tokio::test]
async fn latest_pages_respects_the_page_limit() {
    let indexer = PagedIndexer::new(vec![
        vec![TestIndexer.release("a"), TestIndexer.release("b")],
        vec![TestIndexer.release("c"), TestIndexer.release("d")],
        vec![TestIndexer.release("e"), TestIndexer.release("f")],
        vec![TestIndexer.release("g"), TestIndexer.release("h")],
    ]);
    let releases = latest_pages(&indexer, &paged_caps(2), &[], Some("missing"), 3)
        .await
        .unwrap();
    assert_eq!(guids(&releases), ["a", "b", "c", "d", "e", "f"]);
    assert_eq!(indexer.offsets(), [0, 2, 4]);
}

#[tokio::test]
async fn latest_pages_reads_one_page_without_caps_limits() {
    let indexer = PagedIndexer::new(vec![
        vec![TestIndexer.release("a"), TestIndexer.release("b")],
        vec![TestIndexer.release("c")],
    ]);
    let releases = latest_pages(&indexer, &Caps::default(), &[], None, 5)
        .await
        .unwrap();
    assert_eq!(guids(&releases), ["a", "b"]);
    assert_eq!(indexer.offsets(), [0]);
}

#[tokio::test]
async fn latest_pages_reads_one_page_without_a_last_seen_item() {
    let indexer = PagedIndexer::new(vec![
        vec![TestIndexer.release("a"), TestIndexer.release("b")],
        vec![TestIndexer.release("c")],
    ]);
    let releases = latest_pages(&indexer, &paged_caps(2), &[], None, 5)
        .await
        .unwrap();
    assert_eq!(guids(&releases), ["a", "b"]);
    assert_eq!(indexer.offsets(), [0]);
}

#[tokio::test]
async fn latest_pages_spaces_requests_with_the_client_delay() {
    let server = MockServer::start().await;
    for (offset, guid) in [(None, "first"), (Some("1"), "second"), (Some("2"), "third")] {
        let mut mock = Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("t", "movie"))
            .and(query_param("limit", "1"));
        mock = match offset {
            Some(offset) => mock.and(query_param("offset", offset)),
            None => mock.and(query_param_is_missing("offset")),
        };
        mock.respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "application/xml")
                .set_body_string(single_item_feed(guid)),
        )
        .expect(1)
        .mount(&server)
        .await;
    }
    let caps = Caps {
        movie_search: Some(SearchMode {
            params: vec!["q".to_owned()],
        }),
        limits_max: Some(1),
        limits_default: Some(1),
        ..Caps::default()
    };
    let client = build(
        TORZNAB,
        OutboundClient::new().unwrap(),
        &format!("{}/api", server.uri()),
        "key",
        Duration::from_millis(80),
        RequestPacer::default(),
    )
    .unwrap();
    let started = Instant::now();
    let releases = latest_pages(client.as_ref(), &caps, &[], Some("third"), 5)
        .await
        .unwrap();
    assert_eq!(guids(&releases), ["first", "second", "third"]);
    assert!(
        started.elapsed() >= Duration::from_millis(140),
        "{:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn a_test_indexer_works_through_the_trait_only() {
    let indexer: Box<dyn Indexer> = Box::new(TestIndexer);
    let caps = indexer.test().await.unwrap();
    let movie = MovieQuery {
        title: "The Matrix".to_owned(),
        ..MovieQuery::default()
    };
    let releases = indexer.search_movie(&caps, &movie).await.unwrap();
    assert_eq!(releases.len(), 1);
    assert_eq!(releases[0].protocol, Protocol::Torrent);
    assert_eq!(releases[0].leechers(), Some(2));
    assert_eq!(releases[0].indexer_flags, [1]);
    let bytes = indexer.download(&releases[0]).await.unwrap();
    assert_eq!(bytes, b"The Matrix");
}

#[test]
fn the_factory_is_the_only_place_that_knows_the_kinds() {
    assert!(is_supported_kind(TORZNAB));
    assert!(is_supported_kind(NEWZNAB));
    assert!(!is_supported_kind("other"));
    let http = OutboundClient::new().unwrap();
    assert!(
        build(
            TORZNAB,
            http.clone(),
            "http://a.test/api",
            "key",
            Duration::ZERO,
            RequestPacer::default()
        )
        .is_some()
    );
    assert!(
        build(
            NEWZNAB,
            http.clone(),
            "http://b.test/api",
            "key",
            Duration::ZERO,
            RequestPacer::default()
        )
        .is_some()
    );
    assert!(
        build(
            "other",
            http,
            "http://c.test/api",
            "key",
            Duration::ZERO,
            RequestPacer::default()
        )
        .is_none()
    );
}

#[test]
fn a_newznab_release_converts_to_the_common_release() {
    let published = fixed_now();
    let usenet_date = published - chrono::Duration::hours(2);
    let release = IndexerRelease::from(crate::newznab::NzbRelease {
        title: "Release".to_owned(),
        guid: "guid".to_owned(),
        download_url: "http://nzb.test/file.nzb".to_owned(),
        size: Some(2048),
        published: Some(published),
        usenet_date: Some(usenet_date),
        categories: vec![2040],
        grabs: Some(3),
        imdb_id: Some("tt0133093".to_owned()),
        tmdb_id: Some(603),
        files: Some(2),
        poster: Some("poster".to_owned()),
        group: Some("group".to_owned()),
        password_protected: Some(true),
        indexer_flags: vec![128],
    });
    assert_eq!(release.protocol, Protocol::Usenet);
    assert_eq!(release.posted_at(), Some(usenet_date));
    assert_eq!(
        release.download_url.as_deref(),
        Some("http://nzb.test/file.nzb")
    );
    assert_eq!(release.leechers(), None);
    assert_eq!(release.password_protected, Some(true));
    assert_eq!(release.imdb_id.as_deref(), Some("tt0133093"));
}

#[test]
fn the_protocol_decides_which_date_counts() {
    let published = fixed_now();
    let usenet_date = published - chrono::Duration::hours(2);
    let mut release = TestIndexer.release("Release");
    release.usenet_date = Some(usenet_date);
    assert_eq!(release.posted_at(), Some(published));
    release.protocol = Protocol::Usenet;
    assert_eq!(release.posted_at(), Some(usenet_date));
    release.usenet_date = None;
    assert_eq!(release.posted_at(), Some(published));
}

#[tokio::test]
async fn get_file_returns_bytes_and_names_an_error_element() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/release.torrent"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(vec![0, 1, 2, 255], "application/x-bittorrent"),
        )
        .mount(&server)
        .await;
    let http = IndexerHttp::new(
        OutboundClient::new().unwrap(),
        &server.uri(),
        "download-secret",
    );
    let bytes = http
        .get_file(&format!("{}/release.torrent", server.uri()))
        .await
        .unwrap();
    assert_eq!(bytes, [0, 1, 2, 255]);

    let error_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/release.nzb"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"<error code="202" description="bad key download-secret" />"#),
        )
        .mount(&error_server)
        .await;
    let http = IndexerHttp::new(
        OutboundClient::new().unwrap(),
        &error_server.uri(),
        "download-secret",
    );
    match http
        .get_file(&format!("{}/release.nzb", error_server.uri()))
        .await
    {
        Err(HttpFailure::ErrorElement {
            code,
            description,
            status,
            ..
        }) => {
            assert_eq!(code, 202);
            assert_eq!(status, StatusCode::OK);
            assert!(description.contains("[redacted]"), "{description}");
            assert!(!description.contains("download-secret"));
        }
        other => panic!("expected an error element, got {other:?}"),
    }

    let failed_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/missing.nzb"))
        .respond_with(ResponseTemplate::new(404).set_body_string("not found"))
        .mount(&failed_server)
        .await;
    let http = IndexerHttp::new(
        OutboundClient::new().unwrap(),
        &failed_server.uri(),
        "download-secret",
    );
    match http
        .get_file(&format!("{}/missing.nzb", failed_server.uri()))
        .await
    {
        Err(HttpFailure::HttpStatus {
            status,
            description,
            ..
        }) => {
            assert_eq!(status, 404);
            assert!(description.contains("not found"), "{description}");
        }
        other => panic!("expected an HTTP status error, got {other:?}"),
    }
}
