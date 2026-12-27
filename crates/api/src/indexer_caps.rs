//! In-memory cache of parsed indexer capabilities (issue #702,
//! docs/08-integrations.md).
//!
//! Movie search, TV search, missing search and RSS sync need the indexer's
//! `t=caps` answer. The parsed answer is cached per indexer for an hour so
//! repeated searches do not double the requests. Entries expire after
//! [`DEFAULT_TTL`], and a changed URL, kind or API key is a miss. The indexer
//! test always reads fresh capabilities and drops the entry, and a failed caps
//! request is never stored. The cache lives in `AppState`, so a restart starts
//! empty.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use unseenarr_core::newznab::{self, NewznabClient};
use unseenarr_core::torznab::{self, TorznabClient};

/// How long a parsed caps answer is reused between searches.
pub(crate) const DEFAULT_TTL: Duration = Duration::from_secs(60 * 60);

#[derive(Debug, Clone, PartialEq, Eq)]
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

#[derive(Debug, Clone)]
enum CachedCaps {
    Torznab(torznab::Caps),
    Newznab(newznab::Caps),
}

#[derive(Debug, Clone)]
struct Entry {
    identity: Identity,
    expires_at: Instant,
    caps: CachedCaps,
}

/// Parsed capabilities per indexer, with a time to live.
#[derive(Debug, Clone)]
pub(crate) struct IndexerCapsCache {
    ttl: Duration,
    entries: Arc<Mutex<HashMap<i32, Entry>>>,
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
            entries: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn get(&self, indexer_id: i32, identity: &Identity) -> Option<CachedCaps> {
        self.get_at(indexer_id, identity, Instant::now())
    }

    fn get_at(&self, indexer_id: i32, identity: &Identity, now: Instant) -> Option<CachedCaps> {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        match entries.get(&indexer_id) {
            Some(entry) if entry.expires_at > now && entry.identity == *identity => {
                Some(entry.caps.clone())
            }
            Some(_) => {
                entries.remove(&indexer_id);
                None
            }
            None => None,
        }
    }

    fn insert(&self, indexer_id: i32, identity: Identity, caps: CachedCaps) {
        self.insert_at(indexer_id, identity, caps, Instant::now());
    }

    fn insert_at(&self, indexer_id: i32, identity: Identity, caps: CachedCaps, now: Instant) {
        let expires_at = now + self.ttl;
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        entries.retain(|_, entry| entry.expires_at > now);
        entries.insert(
            indexer_id,
            Entry {
                identity,
                expires_at,
                caps,
            },
        );
    }

    /// Drops the cached capabilities of one indexer.
    pub(crate) fn invalidate(&self, indexer_id: i32) {
        self.entries
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&indexer_id);
    }

    /// The Torznab capabilities of `indexer_id`, read fresh when the cache
    /// misses or expired. A failed caps request is not stored.
    pub(crate) async fn torznab_caps(
        &self,
        indexer_id: i32,
        url: &str,
        kind: &str,
        stored_key: &str,
        client: &TorznabClient,
    ) -> Result<torznab::Caps, torznab::TorznabError> {
        let identity = Identity::new(url, kind, stored_key);
        if let Some(CachedCaps::Torznab(caps)) = self.get(indexer_id, &identity) {
            return Ok(caps);
        }
        let caps = client.caps().await?;
        self.insert(indexer_id, identity, CachedCaps::Torznab(caps.clone()));
        Ok(caps)
    }

    /// The Newznab capabilities of `indexer_id`, read fresh when the cache
    /// misses or expired. A failed caps request is not stored.
    pub(crate) async fn newznab_caps(
        &self,
        indexer_id: i32,
        url: &str,
        kind: &str,
        stored_key: &str,
        client: &NewznabClient,
    ) -> Result<newznab::Caps, newznab::NewznabError> {
        let identity = Identity::new(url, kind, stored_key);
        if let Some(CachedCaps::Newznab(caps)) = self.get(indexer_id, &identity) {
            return Ok(caps);
        }
        let caps = client.caps().await?;
        self.insert(indexer_id, identity, CachedCaps::Newznab(caps.clone()));
        Ok(caps)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity(url: &str, kind: &str, stored_key: &str) -> Identity {
        Identity::new(url, kind, stored_key)
    }

    fn torznab_caps() -> CachedCaps {
        CachedCaps::Torznab(torznab::Caps::default())
    }

    #[test]
    fn entries_expire_after_the_ttl() {
        let cache = IndexerCapsCache::with_ttl(Duration::from_secs(60));
        let id = identity("http://indexer.test/api", "torznab", "key");
        let t0 = Instant::now();
        cache.insert_at(1, id.clone(), torznab_caps(), t0);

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
            torznab_caps(),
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
        cache.insert_at(1, first.clone(), torznab_caps(), t0);
        cache.insert_at(2, second.clone(), torznab_caps(), t0);

        cache.invalidate(1);
        assert!(cache.get_at(1, &first, t0).is_none());
        assert!(cache.get_at(2, &second, t0).is_some());
    }
}
