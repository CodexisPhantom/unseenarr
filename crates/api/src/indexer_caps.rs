//! In-memory cache of parsed indexer capabilities (issue #702,
//! docs/08-integrations.md).
//!
//! Movie search, TV search, missing search and RSS sync need the indexer's
//! `t=caps` answer. The parsed answer is cached per indexer for an hour so
//! repeated searches do not double the requests. Entries expire after
//! [`DEFAULT_TTL`], and a changed URL, kind or API key is a miss. Concurrent
//! cold misses for the same indexer share one caps request. The indexer test
//! reads fresh capabilities and drops the entry, and a failed caps request is
//! never stored. The cache lives in `AppState`, so a restart starts empty.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::watch;
use unseenarr_core::http::UrlError;
use unseenarr_core::indexer::{Caps, Indexer, IndexerError};

/// How long a parsed caps answer is reused between searches.
pub(crate) const DEFAULT_TTL: Duration = Duration::from_secs(60 * 60);

#[derive(Clone, PartialEq, Eq)]
struct Identity {
    url: String,
    kind: String,
    /// The stored encrypted key, so a changed key cannot match the old entry.
    stored_key: String,
}

impl Identity {
    fn new(url: &str, kind: &str, stored_key: &str) -> Self {
        Self {
            url: url.to_owned(),
            kind: kind.to_owned(),
            stored_key: stored_key.to_owned(),
        }
    }
}

impl fmt::Debug for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Identity")
            .field("url", &self.url)
            .field("kind", &self.kind)
            .field("stored_key", &db::secret::REDACTED)
            .finish()
    }
}

#[derive(Debug, Clone)]
struct Entry {
    identity: Identity,
    expires_at: Instant,
    caps: Caps,
}

#[derive(Debug)]
struct SharedError(IndexerError);

impl Clone for SharedError {
    fn clone(&self) -> Self {
        Self(clone_error(&self.0))
    }
}

fn clone_error(error: &IndexerError) -> IndexerError {
    match error {
        IndexerError::Url(error) => IndexerError::Url(match error {
            UrlError::Invalid => UrlError::Invalid,
            UrlError::Scheme => UrlError::Scheme,
            UrlError::Address => UrlError::Address,
        }),
        IndexerError::ApiKey => IndexerError::ApiKey,
        IndexerError::Indexer {
            code,
            description,
            retry_after,
        } => IndexerError::Indexer {
            code: *code,
            description: description.clone(),
            retry_after: *retry_after,
        },
        IndexerError::RateLimited { retry_after } => IndexerError::RateLimited {
            retry_after: *retry_after,
        },
        IndexerError::HttpStatus {
            status,
            description,
            retry_after,
        } => IndexerError::HttpStatus {
            status: *status,
            description: description.clone(),
            retry_after: *retry_after,
        },
        IndexerError::Unsupported(reason) => IndexerError::Unsupported(reason.clone()),
        IndexerError::Definition(reason) => IndexerError::Definition(reason.clone()),
        IndexerError::Unavailable(reason) => IndexerError::Unavailable(reason.clone()),
    }
}

type SharedResult = Result<Caps, SharedError>;

struct InFlight {
    identity: Identity,
    generation: u64,
    result: watch::Sender<Option<SharedResult>>,
}

struct State {
    entries: HashMap<i32, Entry>,
    in_flight: HashMap<i32, Arc<InFlight>>,
    generation: u64,
}

impl State {
    fn lookup_at(&mut self, indexer_id: i32, identity: &Identity, now: Instant) -> Option<Caps> {
        match self.entries.get(&indexer_id) {
            Some(entry) if entry.expires_at > now && entry.identity == *identity => {
                Some(entry.caps.clone())
            }
            Some(_) => {
                self.entries.remove(&indexer_id);
                None
            }
            None => None,
        }
    }
}

/// Parsed capabilities per indexer, with a time to live.
#[derive(Clone)]
pub(crate) struct IndexerCapsCache {
    ttl: Duration,
    state: Arc<Mutex<State>>,
}

impl fmt::Debug for IndexerCapsCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        f.debug_struct("IndexerCapsCache")
            .field("ttl", &self.ttl)
            .field("entries", &state.entries)
            .field("generation", &state.generation)
            .finish()
    }
}

impl Default for IndexerCapsCache {
    fn default() -> Self {
        Self::new()
    }
}

impl IndexerCapsCache {
    pub(crate) fn new() -> Self {
        Self::with_ttl(DEFAULT_TTL)
    }

    pub(crate) fn with_ttl(ttl: Duration) -> Self {
        Self {
            ttl,
            state: Arc::new(Mutex::new(State {
                entries: HashMap::new(),
                in_flight: HashMap::new(),
                generation: 0,
            })),
        }
    }

    #[cfg(test)]
    fn get_at(&self, indexer_id: i32, identity: &Identity, now: Instant) -> Option<Caps> {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.lookup_at(indexer_id, identity, now)
    }

    #[cfg(test)]
    fn insert_at(&self, indexer_id: i32, identity: Identity, caps: Caps, now: Instant) {
        let expires_at = now + self.ttl;
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.entries.retain(|_, entry| entry.expires_at > now);
        state.entries.insert(
            indexer_id,
            Entry {
                identity,
                expires_at,
                caps,
            },
        );
    }

    /// Drops the cached capabilities of one indexer and stops any fetch
    /// already in flight from storing its result.
    pub(crate) fn invalidate(&self, indexer_id: i32) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.generation = state.generation.wrapping_add(1);
        state.entries.remove(&indexer_id);
        state.in_flight.remove(&indexer_id);
    }

    /// The cached capabilities of `indexer_id` when the entry is fresh,
    /// without contacting the indexer.
    pub(crate) fn cached(
        &self,
        indexer_id: i32,
        url: &str,
        kind: &str,
        stored_key: &str,
    ) -> Option<Caps> {
        let identity = Identity::new(url, kind, stored_key);
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.lookup_at(indexer_id, &identity, Instant::now())
    }

    /// The capabilities of `indexer_id`, read through `client` when the cache
    /// misses or expired. Concurrent misses for the same indexer share one
    /// request. A failed caps request is not stored.
    pub(crate) async fn caps(
        &self,
        indexer_id: i32,
        url: &str,
        kind: &str,
        stored_key: &str,
        client: &dyn Indexer,
    ) -> Result<Caps, IndexerError> {
        self.caps_with_cache(indexer_id, url, kind, stored_key, client)
            .await
            .map(|(caps, _)| caps)
    }

    /// Like [`IndexerCapsCache::caps`], also reporting whether this request
    /// sent the upstream caps query rather than reading the cache or waiting
    /// on another request's fetch.
    pub(crate) async fn caps_with_cache(
        &self,
        indexer_id: i32,
        url: &str,
        kind: &str,
        stored_key: &str,
        client: &dyn Indexer,
    ) -> Result<(Caps, bool), IndexerError> {
        let identity = Identity::new(url, kind, stored_key);
        enum Plan {
            Cached(Caps),
            Wait {
                _in_flight: Arc<InFlight>,
                receiver: watch::Receiver<Option<SharedResult>>,
            },
            Fetch {
                generation: u64,
                in_flight: Arc<InFlight>,
            },
        }
        let plan = {
            let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            if let Some(caps) = state.lookup_at(indexer_id, &identity, Instant::now()) {
                Plan::Cached(caps)
            } else {
                let generation = state.generation;
                if let Some(existing) = state.in_flight.get(&indexer_id)
                    && existing.generation == generation
                    && existing.identity == identity
                {
                    Plan::Wait {
                        receiver: existing.result.subscribe(),
                        _in_flight: existing.clone(),
                    }
                } else {
                    let (sender, _) = watch::channel(None);
                    let in_flight = Arc::new(InFlight {
                        identity,
                        generation,
                        result: sender,
                    });
                    state.in_flight.insert(indexer_id, in_flight.clone());
                    Plan::Fetch {
                        generation,
                        in_flight,
                    }
                }
            }
        };
        match plan {
            Plan::Cached(caps) => Ok((caps, false)),
            Plan::Wait {
                _in_flight: _,
                mut receiver,
            } => {
                let result = receiver
                    .wait_for(|value| value.is_some())
                    .await
                    .map_err(|_| {
                        IndexerError::Unavailable("the caps request was cancelled".to_owned())
                    })?
                    .clone()
                    .expect("wait_for returns a set value");
                match result {
                    Ok(caps) => Ok((caps, false)),
                    Err(SharedError(error)) => Err(error),
                }
            }
            Plan::Fetch {
                generation,
                in_flight,
            } => {
                let mut guard = FetchGuard {
                    state: self.state.clone(),
                    indexer_id,
                    in_flight: in_flight.clone(),
                    armed: true,
                };
                let fetched = client.caps().await;
                let shared = match &fetched {
                    Ok(caps) => Ok(caps.clone()),
                    Err(error) => Err(SharedError(clone_error(error))),
                };
                let now = Instant::now();
                {
                    let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
                    let current = state
                        .in_flight
                        .get(&indexer_id)
                        .is_some_and(|active| Arc::ptr_eq(active, &in_flight));
                    if current {
                        state.in_flight.remove(&indexer_id);
                    }
                    if current
                        && state.generation == generation
                        && let Ok(caps) = &fetched
                    {
                        let expires_at = now + self.ttl;
                        state.entries.retain(|_, entry| entry.expires_at > now);
                        state.entries.insert(
                            indexer_id,
                            Entry {
                                identity: in_flight.identity.clone(),
                                expires_at,
                                caps: caps.clone(),
                            },
                        );
                    }
                }
                guard.armed = false;
                in_flight.result.send_replace(Some(shared));
                fetched.map(|caps| (caps, true))
            }
        }
    }
}

/// Cleans up an in-flight caps entry if its task is cancelled before it
/// finishes, so waiters do not wait forever.
struct FetchGuard {
    state: Arc<Mutex<State>>,
    indexer_id: i32,
    in_flight: Arc<InFlight>,
    armed: bool,
}

impl Drop for FetchGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        {
            let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            if state
                .in_flight
                .get(&self.indexer_id)
                .is_some_and(|active| Arc::ptr_eq(active, &self.in_flight))
            {
                state.in_flight.remove(&self.indexer_id);
            }
        }
        self.in_flight
            .result
            .send_replace(Some(Err(SharedError(IndexerError::Unavailable(
                "the caps request was cancelled".to_owned(),
            )))));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tokio::sync::Barrier;
    use unseenarr_core::indexer::{IndexerRelease, MovieQuery, TvQuery};

    fn identity(url: &str, kind: &str, stored_key: &str) -> Identity {
        Identity::new(url, kind, stored_key)
    }

    fn caps() -> Caps {
        Caps::default()
    }

    #[derive(Clone)]
    enum FakeOutcome {
        Caps(Caps),
        ApiKey,
    }

    struct FakeIndexer {
        calls: AtomicUsize,
        entered: Option<Arc<Barrier>>,
        release: Option<Arc<Barrier>>,
        outcome: FakeOutcome,
    }

    impl FakeIndexer {
        fn new(outcome: FakeOutcome) -> Self {
            Self {
                calls: AtomicUsize::new(0),
                entered: None,
                release: None,
                outcome,
            }
        }

        fn gated(outcome: FakeOutcome, entered: Arc<Barrier>, release: Arc<Barrier>) -> Self {
            Self {
                calls: AtomicUsize::new(0),
                entered: Some(entered),
                release: Some(release),
                outcome,
            }
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    #[async_trait::async_trait]
    impl Indexer for FakeIndexer {
        async fn caps(&self) -> Result<Caps, IndexerError> {
            let call = self.calls.fetch_add(1, Ordering::SeqCst);
            if call == 0 {
                if let Some(entered) = &self.entered {
                    entered.wait().await;
                }
                if let Some(release) = &self.release {
                    release.wait().await;
                }
            }
            match &self.outcome {
                FakeOutcome::Caps(caps) => Ok(caps.clone()),
                FakeOutcome::ApiKey => Err(IndexerError::ApiKey),
            }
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
            _offset: u32,
        ) -> Result<unseenarr_core::indexer::FeedPage<IndexerRelease>, IndexerError> {
            Err(IndexerError::Unsupported(
                "not used in this test".to_owned(),
            ))
        }

        async fn download(&self, _release: &IndexerRelease) -> Result<Vec<u8>, IndexerError> {
            Err(IndexerError::Unsupported(
                "not used in this test".to_owned(),
            ))
        }

        async fn test(&self) -> Result<Caps, IndexerError> {
            Err(IndexerError::Unsupported(
                "not used in this test".to_owned(),
            ))
        }
    }

    #[test]
    fn entries_expire_after_the_ttl() {
        let cache = IndexerCapsCache::with_ttl(Duration::from_secs(60));
        let id = identity("http://indexer.test/api", "torznab", "key");
        let t0 = Instant::now();
        cache.insert_at(1, id.clone(), caps(), t0);

        assert!(cache.get_at(1, &id, t0 + Duration::from_secs(59)).is_some());
        assert!(cache.get_at(1, &id, t0 + Duration::from_secs(60)).is_none());
        assert!(cache.get_at(1, &id, t0 + Duration::from_secs(61)).is_none());
    }

    #[test]
    fn a_changed_url_kind_or_key_drops_the_entry() {
        let cache = IndexerCapsCache::new();
        let t0 = Instant::now();
        cache.insert_at(
            1,
            identity("http://a.test/api", "torznab", "key"),
            caps(),
            t0,
        );

        for changed in [
            identity("http://b.test/api", "torznab", "key"),
            identity("http://a.test/api", "newznab", "key"),
            identity("http://a.test/api", "torznab", "other"),
        ] {
            assert!(cache.get_at(1, &changed, t0).is_none());
        }
        assert!(
            cache
                .get_at(1, &identity("http://a.test/api", "torznab", "key"), t0)
                .is_none(),
            "the mismatched lookup drops the old entry"
        );
    }

    #[test]
    fn invalidate_drops_only_the_named_indexer() {
        let cache = IndexerCapsCache::new();
        let t0 = Instant::now();
        let first = identity("http://a.test/api", "torznab", "key");
        let second = identity("http://b.test/api", "torznab", "key");
        cache.insert_at(1, first.clone(), caps(), t0);
        cache.insert_at(2, second.clone(), caps(), t0);

        cache.invalidate(1);
        assert!(cache.get_at(1, &first, t0).is_none());
        assert!(cache.get_at(2, &second, t0).is_some());
    }

    #[test]
    fn debug_redacts_the_stored_key() {
        let cache = IndexerCapsCache::new();
        cache.insert_at(
            1,
            identity("http://a.test/api", "torznab", "stored-secret-key"),
            caps(),
            Instant::now(),
        );

        let debug = format!("{cache:?}");
        assert!(debug.contains(db::secret::REDACTED), "{debug}");
        assert!(!debug.contains("stored-secret-key"), "{debug}");
    }

    #[tokio::test]
    async fn invalidate_during_a_fetch_does_not_store_the_stale_caps() {
        let cache = IndexerCapsCache::new();
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let stale = Caps {
            retention_days: Some(1),
            ..Caps::default()
        };
        let fake = Arc::new(FakeIndexer::gated(
            FakeOutcome::Caps(stale.clone()),
            entered.clone(),
            release.clone(),
        ));
        let task = {
            let cache = cache.clone();
            let fake = fake.clone();
            tokio::spawn(async move {
                cache
                    .caps(1, "http://a.test/api", "torznab", "key", fake.as_ref())
                    .await
            })
        };

        entered.wait().await;
        cache.invalidate(1);
        release.wait().await;

        let result = task.await.unwrap().unwrap();
        assert_eq!(result, stale);
        let id = identity("http://a.test/api", "torznab", "key");
        assert!(
            cache.get_at(1, &id, Instant::now()).is_none(),
            "stale caps must not be stored after invalidate"
        );

        let fresh = Caps {
            retention_days: Some(2),
            ..Caps::default()
        };
        let second = FakeIndexer::new(FakeOutcome::Caps(fresh.clone()));
        let got = cache
            .caps(1, "http://a.test/api", "torznab", "key", &second)
            .await
            .unwrap();
        assert_eq!(got, fresh);
        assert_eq!(second.calls(), 1);
    }

    #[tokio::test]
    async fn concurrent_cold_misses_share_one_caps_request() {
        let cache = IndexerCapsCache::new();
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let answer = Caps {
            retention_days: Some(3),
            ..Caps::default()
        };
        let fake = Arc::new(FakeIndexer::gated(
            FakeOutcome::Caps(answer.clone()),
            entered.clone(),
            release.clone(),
        ));
        let first = {
            let cache = cache.clone();
            let fake = fake.clone();
            tokio::spawn(async move {
                cache
                    .caps(1, "http://a.test/api", "torznab", "key", fake.as_ref())
                    .await
            })
        };

        entered.wait().await;
        let second = {
            let cache = cache.clone();
            let fake = fake.clone();
            tokio::spawn(async move {
                cache
                    .caps(1, "http://a.test/api", "torznab", "key", fake.as_ref())
                    .await
            })
        };
        tokio::task::yield_now().await;
        release.wait().await;

        assert_eq!(first.await.unwrap().unwrap(), answer);
        assert_eq!(second.await.unwrap().unwrap(), answer);
        assert_eq!(fake.calls(), 1);
    }

    #[tokio::test]
    async fn concurrent_failed_caps_requests_share_the_error_and_are_not_cached() {
        let cache = IndexerCapsCache::new();
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let fake = Arc::new(FakeIndexer::gated(
            FakeOutcome::ApiKey,
            entered.clone(),
            release.clone(),
        ));
        let first = {
            let cache = cache.clone();
            let fake = fake.clone();
            tokio::spawn(async move {
                cache
                    .caps(1, "http://a.test/api", "torznab", "key", fake.as_ref())
                    .await
            })
        };

        entered.wait().await;
        let second = {
            let cache = cache.clone();
            let fake = fake.clone();
            tokio::spawn(async move {
                cache
                    .caps(1, "http://a.test/api", "torznab", "key", fake.as_ref())
                    .await
            })
        };
        tokio::task::yield_now().await;
        release.wait().await;

        assert_eq!(first.await.unwrap(), Err(IndexerError::ApiKey));
        assert_eq!(second.await.unwrap(), Err(IndexerError::ApiKey));
        assert_eq!(fake.calls(), 1);
        let id = identity("http://a.test/api", "torznab", "key");
        assert!(cache.get_at(1, &id, Instant::now()).is_none());

        let answer = Caps {
            retention_days: Some(4),
            ..Caps::default()
        };
        let next = FakeIndexer::new(FakeOutcome::Caps(answer.clone()));
        assert_eq!(
            cache
                .caps(1, "http://a.test/api", "torznab", "key", &next,)
                .await
                .unwrap(),
            answer
        );
        assert_eq!(next.calls(), 1);
    }
}
