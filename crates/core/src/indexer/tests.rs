use async_trait::async_trait;
use chrono::{DateTime, Utc};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;

/// Answers every request with `head` and `body`, without Content-Length, so
/// the client must read a streaming body.
async fn serve_without_content_length(head: &'static str, body: Vec<u8>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let body = body.clone();
            tokio::spawn(async move {
                let mut request = [0; 1024];
                let _ = socket.read(&mut request).await;
                let head = format!("HTTP/1.1 {head}\r\nConnection: close\r\n\r\n");
                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.write_all(&body).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    format!("http://{addr}")
}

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
async fn a_download_follows_a_cross_host_redirect_and_a_multi_hop_chain() {
    let cdn = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/files/1.torrent"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(vec![4, 5, 6], "application/x-bittorrent"),
        )
        .expect(1)
        .mount(&cdn)
        .await;
    let tracker = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/dl.torrent"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", format!("{}/files/1.torrent", cdn.uri())),
        )
        .expect(1)
        .mount(&tracker)
        .await;
    let http = IndexerHttp::new(OutboundClient::new().unwrap(), &tracker.uri(), "key");
    assert_eq!(
        http.download_file(&format!("{}/dl.torrent", tracker.uri()))
            .await
            .unwrap(),
        DownloadedRelease::File(vec![4, 5, 6])
    );
    tracker.verify().await;
    cdn.verify().await;

    let chain = MockServer::start().await;
    for (from, to) in [("/one", "/two"), ("/two", "/three")] {
        Mock::given(method("GET"))
            .and(path(from))
            .respond_with(ResponseTemplate::new(302).insert_header("location", to))
            .expect(1)
            .mount(&chain)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/three"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(vec![7, 8], "application/x-bittorrent"),
        )
        .expect(1)
        .mount(&chain)
        .await;
    let http = IndexerHttp::new(OutboundClient::new().unwrap(), &chain.uri(), "key");
    assert_eq!(
        http.download_file(&format!("{}/one", chain.uri()))
            .await
            .unwrap(),
        DownloadedRelease::File(vec![7, 8])
    );
    chain.verify().await;
}

#[tokio::test]
async fn a_streaming_download_caps_at_the_exact_limit() {
    let exact = serve_without_content_length(
        "200 OK\r\nContent-Type: application/x-bittorrent",
        vec![b'a'; MAX_RESPONSE_BYTES],
    )
    .await;
    let http = IndexerHttp::new(OutboundClient::new().unwrap(), &exact, "key");
    match http
        .download_file(&format!("{exact}/exact.torrent"))
        .await
        .unwrap()
    {
        DownloadedRelease::File(body) => assert_eq!(body.len(), MAX_RESPONSE_BYTES),
        other => panic!("expected the exact-limit body, got {other:?}"),
    }
    drop(http);

    let over = serve_without_content_length(
        "200 OK\r\nContent-Type: application/x-bittorrent",
        vec![b'a'; MAX_RESPONSE_BYTES + 1],
    )
    .await;
    let http = IndexerHttp::new(OutboundClient::new().unwrap(), &over, "key");
    match http.download_file(&format!("{over}/over.torrent")).await {
        Err(HttpFailure::Unavailable(reason)) => {
            assert!(reason.contains("larger than"), "{reason}");
        }
        other => panic!("expected a size error, got {other:?}"),
    }
}

#[tokio::test]
async fn a_download_error_element_is_classified_and_a_large_500_stays_http_500() {
    let error_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/limited.torrent"))
        .respond_with(
            ResponseTemplate::new(500)
                .set_body_string(r#"<error code="429" description="slow down download-secret" />"#),
        )
        .mount(&error_server)
        .await;
    let http = IndexerHttp::new(
        OutboundClient::new().unwrap(),
        &error_server.uri(),
        "download-secret",
    );
    match http
        .download_file(&format!("{}/limited.torrent", error_server.uri()))
        .await
    {
        Err(HttpFailure::ErrorElement {
            code,
            description,
            status,
            ..
        }) => {
            assert_eq!(code, 429);
            assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
            assert!(description.contains("[redacted]"), "{description}");
            assert!(!description.contains("download-secret"));
        }
        other => panic!("expected an error element, got {other:?}"),
    }

    let big = serve_without_content_length(
        "500 Internal Server Error\r\nContent-Type: text/plain",
        vec![b'x'; MAX_RESPONSE_BYTES + 1],
    )
    .await;
    let http = IndexerHttp::new(OutboundClient::new().unwrap(), &big, "key");
    match http.download_file(&format!("{big}/big.torrent")).await {
        Err(HttpFailure::HttpStatus { status, .. }) => assert_eq!(status, 500),
        other => panic!("expected HTTP 500, got {other:?}"),
    }
}

#[tokio::test]
async fn a_download_error_scrubs_the_url_query_and_encoded_api_key() {
    let server = MockServer::start().await;
    let api_key = "key/with+symbols";
    let encoded = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("k", api_key)
        .finish();
    let encoded = encoded.strip_prefix("k=").unwrap();
    let percent = "key%2Fwith%2Bsymbols";
    let body = format!(
        r#"<error code="202" description="bad passkey tracker-passkey key {api_key} {encoded} {percent}" />"#
    );
    Mock::given(method("GET"))
        .and(path("/release.torrent"))
        .respond_with(ResponseTemplate::new(200).set_body_string(body))
        .mount(&server)
        .await;
    let http = IndexerHttp::new(OutboundClient::new().unwrap(), &server.uri(), api_key);
    match http
        .download_file(&format!(
            "{}/release.torrent?passkey=tracker-passkey",
            server.uri()
        ))
        .await
    {
        Err(HttpFailure::ErrorElement { description, .. }) => {
            assert!(description.contains("[redacted]"), "{description}");
            assert!(!description.contains("tracker-passkey"), "{description}");
            assert!(!description.contains(api_key), "{description}");
            assert!(!description.contains(encoded), "{description}");
            assert!(!description.contains(percent), "{description}");
        }
        other => panic!("expected an error element, got {other:?}"),
    }

    let failed = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/release.torrent"))
        .respond_with(
            ResponseTemplate::new(502)
                .set_body_string("bad passkey tracker-passkey and key key/with+symbols"),
        )
        .mount(&failed)
        .await;
    let http = IndexerHttp::new(OutboundClient::new().unwrap(), &failed.uri(), api_key);
    match http
        .download_file(&format!(
            "{}/release.torrent?passkey=tracker-passkey",
            failed.uri()
        ))
        .await
    {
        Err(HttpFailure::HttpStatus { description, .. }) => {
            assert!(!description.contains("tracker-passkey"), "{description}");
            assert!(!description.contains(api_key), "{description}");
        }
        other => panic!("expected an HTTP status error, got {other:?}"),
    }
}

#[test]
fn an_error_element_keeps_api_key_and_rate_limit_classes_on_server_errors() {
    for (code, expected) in [
        (100, IndexerError::ApiKey),
        (429, IndexerError::RateLimited { retry_after: None }),
    ] {
        let failure = HttpFailure::ErrorElement {
            code,
            description: "classified".to_owned(),
            status: StatusCode::INTERNAL_SERVER_ERROR,
            retry_after: None,
        };
        assert_eq!(IndexerError::from_http(failure, false), expected);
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
