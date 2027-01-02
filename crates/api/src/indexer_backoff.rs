//! Per-indexer back-off and minimum delay (issue #336,
//! docs/08-integrations.md).
//!
//! A retryable failure (rate limiting, a 5xx answer, or no answer) records
//! consecutive failures and a `backoff_until` in the database. While that
//! instant is in the future, manual search, TV search, the missing search
//! and RSS sync skip the indexer with the reason surfaced per indexer, and
//! a success resets the state. Configuration failures (a refused API key,
//! an unwritable stored key, a bad URL) never count: they are fixed by
//! editing the indexer, and editing its URL, kind or key clears any
//! back-off (see `db::indexers::update`). A configured minimum delay spaces
//! every request to the indexer, and floors the wait after a failure.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use unseenarr_core::http::RequestPacer;
use unseenarr_core::indexer::IndexerError;
#[cfg(test)]
use unseenarr_core::newznab::NewznabError;
#[cfg(test)]
use unseenarr_core::torznab::TorznabError;

use crate::AppState;

/// The minimum delay between requests to one indexer (issue #336,
/// docs/08-integrations.md), one pacer per indexer id for the lifetime of
/// the server. Search, missing search, RSS sync and the test endpoint all
/// share it, so spacing holds across concurrent tasks.
#[derive(Clone, Default)]
pub(crate) struct IndexerPacers {
    pacers: Arc<Mutex<HashMap<i32, RequestPacer>>>,
}

impl IndexerPacers {
    fn pacer(&self, indexer_id: i32) -> RequestPacer {
        let mut pacers = self
            .pacers
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        pacers.entry(indexer_id).or_default().clone()
    }
}

/// The spacing to apply before the next request to `indexer_id`.
pub(crate) fn pace(
    state: &AppState,
    indexer_id: i32,
    minimum_delay_seconds: i32,
) -> (Duration, RequestPacer) {
    let delay = Duration::from_secs(u64::try_from(minimum_delay_seconds.max(0)).unwrap_or(0));
    (delay, state.indexer_pacers.pacer(indexer_id))
}

/// One indexer failure, classified for back-off.
///
/// `retryable` failures (rate limiting, server errors, transport errors)
/// record a back-off; the rest are surfaced as-is. `retry_after` is the
/// wait the indexer asked for, when it gave one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct IndexerFailure {
    pub message: String,
    pub retry_after: Option<Duration>,
    /// Whether this failure should back the indexer off.
    pub retryable: bool,
}

impl IndexerFailure {
    /// A failure that must not back the indexer off (configuration errors
    /// such as an unreadable stored key, and being skipped while backed
    /// off, which is not a new attempt).
    pub(crate) fn not_retryable(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            retry_after: None,
            retryable: false,
        }
    }

    pub(crate) fn from_indexer(error: &IndexerError) -> Self {
        let (retry_after, retryable) = match error {
            IndexerError::RateLimited { retry_after } => (*retry_after, true),
            IndexerError::Unavailable(_) => (None, true),
            IndexerError::Indexer {
                code, retry_after, ..
            } => (*retry_after, *code >= 500),
            IndexerError::HttpStatus {
                status,
                retry_after,
                ..
            } => (*retry_after, *status >= 500),
            IndexerError::Url(_)
            | IndexerError::ApiKey
            | IndexerError::Unsupported(_)
            | IndexerError::Definition(_) => (None, false),
        };
        Self {
            message: error.to_string(),
            retry_after,
            retryable,
        }
    }

    #[cfg(test)]
    pub(crate) fn from_torznab(error: &TorznabError) -> Self {
        Self::from_indexer(error)
    }

    #[cfg(test)]
    pub(crate) fn from_newznab(error: &NewznabError) -> Self {
        Self::from_indexer(error)
    }
}

impl From<IndexerError> for IndexerFailure {
    fn from(error: IndexerError) -> Self {
        Self::from_indexer(&error)
    }
}

/// The stored timestamp format (`db::now`): UTC ISO 8601 with millis.
pub(crate) fn format_timestamp(value: DateTime<Utc>) -> String {
    value.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// Why `model` is being skipped at `now`, when it is backed off: the
/// failure count and the instant it may be used again.
pub(crate) fn skipped_message(
    model: &db::entities::indexers::Model,
    now: DateTime<Utc>,
) -> Option<String> {
    let until = db::indexers::backed_off_until(model, now)?;
    let until = format_timestamp(until);
    let failures = model.consecutive_failures;
    Some(if failures > 0 {
        format!(
            "Temporarily backed off after {failures} consecutive \
             failure{} until {until}",
            if failures == 1 { "" } else { "s" }
        )
    } else {
        format!("Temporarily backed off until {until}")
    })
}

/// Records a retryable failure for `indexer_id` and returns the new
/// `(consecutive_failures, backoff_until)` when it did. A database error
/// is logged, never allowed to fail the search that hit the indexer.
pub(crate) async fn record_failure(
    state: &AppState,
    indexer_id: i32,
    failure: &IndexerFailure,
) -> Option<(i32, Option<String>)> {
    if !failure.retryable {
        return None;
    }
    match db::indexers::record_failure(&state.db, indexer_id, failure.retry_after, Utc::now()).await
    {
        Ok(Some(indexer)) => Some((
            indexer.model.consecutive_failures,
            indexer.model.backoff_until,
        )),
        Ok(None) => None,
        Err(error) => {
            tracing::warn!(
                indexer_id,
                %error,
                "could not record the indexer back-off"
            );
            None
        }
    }
}

/// Clears the back-off after a success. Logged, never fatal, like
/// [`record_failure`].
pub(crate) async fn record_success(state: &AppState, indexer_id: i32) {
    if let Err(error) = db::indexers::record_success(&state.db, indexer_id).await {
        tracing::warn!(
            indexer_id,
            %error,
            "could not clear the indexer back-off"
        );
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use chrono::{TimeZone, Utc};
    use unseenarr_core::torznab::TorznabError;

    use super::*;

    fn now() -> DateTime<Utc> {
        Utc.timestamp_opt(1_700_000_000, 0).unwrap()
    }

    #[test]
    fn only_rate_limits_server_errors_and_no_answer_are_retryable() {
        let limited = IndexerFailure::from_torznab(&TorznabError::RateLimited {
            retry_after: Some(Duration::from_secs(30)),
        });
        assert!(limited.retryable);
        assert_eq!(limited.retry_after, Some(Duration::from_secs(30)));
        assert!(
            limited.message.contains("retry in 30 s"),
            "{}",
            limited.message
        );

        assert!(IndexerFailure::from_torznab(&TorznabError::Unavailable("down".into())).retryable);
        assert!(
            IndexerFailure::from_torznab(&TorznabError::Indexer {
                code: 503,
                description: "busy".into(),
                retry_after: None,
            })
            .retryable
        );
        assert!(
            !IndexerFailure::from_torznab(&TorznabError::ApiKey).retryable,
            "a refused key is fixed by editing, not by waiting"
        );
        assert!(
            !IndexerFailure::from_torznab(&TorznabError::Unsupported(
                "the indexer cannot search for this show".into()
            ))
            .retryable,
            "a caps gap is not fixed by waiting"
        );
        assert!(
            !IndexerFailure::from_newznab(&NewznabError::Unsupported(
                "the indexer advertises no search".into()
            ))
            .retryable
        );
        assert!(
            !IndexerFailure::from_torznab(&TorznabError::Indexer {
                code: 203,
                description: "no such function".into(),
                retry_after: None,
            })
            .retryable
        );
        let not_found = TorznabError::HttpStatus {
            status: 404,
            description: "not found".into(),
            retry_after: Some(Duration::from_secs(30)),
        };
        assert!(!IndexerFailure::from_torznab(&not_found).retryable);
        let down = TorznabError::HttpStatus {
            status: 503,
            description: "busy".into(),
            retry_after: Some(Duration::from_secs(30)),
        };
        let failure = IndexerFailure::from_torznab(&down);
        assert!(failure.retryable);
        assert_eq!(failure.retry_after, Some(Duration::from_secs(30)));
        let server_error = NewznabError::HttpStatus {
            status: 503,
            description: "busy".into(),
            retry_after: Some(Duration::from_secs(30)),
        };
        let failure = IndexerFailure::from_newznab(&server_error);
        assert!(failure.retryable);
        assert_eq!(failure.retry_after, Some(Duration::from_secs(30)));
    }

    #[test]
    fn a_skipped_indexer_names_the_count_and_the_until_instant() {
        let mut model = db::entities::indexers::Model {
            id: 1,
            name: "Alpha".into(),
            kind: "torznab".into(),
            url: "http://alpha.test".into(),
            api_key: String::new(),
            categories: serde_json::json!([]),
            tv_categories: serde_json::json!([]),
            priority: 25,
            proxy_id: None,
            enabled: true,
            enable_rss: true,
            enable_automatic_search: true,
            enable_interactive_search: true,
            enable_cross_seed: false,
            cross_seed_enabled_at: None,
            created_at: String::new(),
            rss_last_seen_guid: None,
            rss_last_seen_at: None,
            consecutive_failures: 3,
            backoff_until: Some("2023-11-14T22:13:40.000Z".into()),
            minimum_delay_seconds: 0,
            definition_id: None,
            settings: serde_json::json!({}),
            query_limit: 0,
            query_limit_period: "day".into(),
            grab_limit: 0,
            grab_limit_period: "day".into(),
            request_timeout_seconds: db::indexers::DEFAULT_REQUEST_TIMEOUT_SECONDS,
            minimum_seeders: None,
            seed_ratio: None,
            seed_time_minutes: None,
            season_pack_seed_time_minutes: None,
            seed_rule: "both".into(),
            prefer_magnet: false,
        };
        let message = skipped_message(&model, now()).expect("backed off");
        assert!(message.contains("3 consecutive failures"), "{message}");
        assert!(message.contains("2023-11-14T22:13:40.000Z"), "{message}");

        // The wait has passed (and a corrupt timestamp never skips).
        assert!(skipped_message(&model, now() + chrono::Duration::seconds(21)).is_none());
        model.backoff_until = Some("not a timestamp".into());
        assert!(skipped_message(&model, now()).is_none());
        model.backoff_until = None;
        assert!(skipped_message(&model, now()).is_none());
    }
}
