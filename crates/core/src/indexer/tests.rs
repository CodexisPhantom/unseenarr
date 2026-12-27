use async_trait::async_trait;
use chrono::{DateTime, Utc};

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
