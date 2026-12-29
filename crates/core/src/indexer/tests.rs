use async_trait::async_trait;
use chrono::{DateTime, Utc};
use wiremock::matchers::{method, path};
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
    ) -> Result<Vec<IndexerRelease>, IndexerError> {
        Ok(vec![self.release("Latest")])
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

#[tokio::test]
async fn a_download_redirect_to_a_magnet_link_returns_the_magnet() {
    let server = MockServer::start().await;
    let magnet = "magnet:?xt=urn:btih:aaaabbbbccccddddeeeeffff0000111122223333&dn=Matrix";
    Mock::given(method("GET"))
        .and(path("/dl.torrent"))
        .respond_with(ResponseTemplate::new(302).insert_header("location", magnet))
        .mount(&server)
        .await;
    let http = IndexerHttp::new(
        OutboundClient::new().unwrap(),
        &server.uri(),
        "download-secret",
    );
    assert_eq!(
        http.download_file(&format!("{}/dl.torrent", server.uri()))
            .await
            .unwrap(),
        DownloadedRelease::Magnet(magnet.to_owned())
    );
}

#[tokio::test]
async fn a_download_follows_a_same_host_redirect_and_caps_the_body() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/dl.torrent"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", format!("{}/files/1.torrent", server.uri())),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/files/1.torrent"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(vec![1, 2, 3], "application/x-bittorrent"),
        )
        .mount(&server)
        .await;
    let http = IndexerHttp::new(OutboundClient::new().unwrap(), &server.uri(), "key");
    assert_eq!(
        http.download_file(&format!("{}/dl.torrent", server.uri()))
            .await
            .unwrap(),
        DownloadedRelease::File(vec![1, 2, 3])
    );

    let big = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/big.torrent"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            vec![0u8; MAX_RESPONSE_BYTES + 1],
            "application/x-bittorrent",
        ))
        .mount(&big)
        .await;
    let http = IndexerHttp::new(OutboundClient::new().unwrap(), &big.uri(), "key");
    match http
        .download_file(&format!("{}/big.torrent", big.uri()))
        .await
    {
        Err(HttpFailure::Unavailable(reason)) => {
            assert!(reason.contains("larger than"), "{reason}");
        }
        other => panic!("expected a size error, got {other:?}"),
    }
}

#[tokio::test]
async fn a_download_refuses_a_blocked_address_and_an_unsafe_redirect() {
    let http = IndexerHttp::new(OutboundClient::new().unwrap(), "http://indexer.test", "key");
    assert!(matches!(
        http.download_file("http://169.254.169.254/1.torrent")
            .await
            .unwrap_err(),
        HttpFailure::Url(UrlError::Address)
    ));
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/dl.torrent"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", "http://169.254.169.254/1.torrent"),
        )
        .expect(1)
        .mount(&server)
        .await;
    let http = IndexerHttp::new(OutboundClient::new().unwrap(), &server.uri(), "key");
    match http
        .download_file(&format!("{}/dl.torrent", server.uri()))
        .await
    {
        Err(HttpFailure::HttpStatus { status, .. }) => assert_eq!(status, 302),
        other => panic!("expected the redirect to be refused, got {other:?}"),
    }
}
