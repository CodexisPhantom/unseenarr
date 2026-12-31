//! Per-indexer query and grab limits (issue #724, docs/08-integrations.md).
//!
//! Each indexer may cap its queries and its grabs per fixed UTC hour or day.
//! The windows start at the beginning of the hour or day. The live counts
//! live in memory behind one mutex, so requests that arrive together cannot
//! pass a limit together and a held database write lock never slows a search.
//! Every change is queued to one background writer that stores it in
//! `indexer_usage`, and startup loads those rows back, so a restart keeps the
//! count. A reached limit skips the indexer or refuses the grab with the
//! instant the window opens again; it never counts as an indexer failure and
//! never touches the back-off state.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use db::indexer_usage::{Kind, Period, Reservation};
use sea_orm::{DatabaseConnection, EntityTrait};
use tokio::sync::mpsc;

use crate::AppState;

/// How many counter updates may wait for the background writer.
const UPDATE_QUEUE: usize = 4096;

/// The reason an indexer was skipped or a grab refused by its limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LimitReached {
    pub message: String,
    /// UTC ISO 8601 instant the count window ends.
    pub available_again: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Window {
    window_start: DateTime<Utc>,
    used: i32,
}

#[derive(Debug, Clone, Copy)]
struct Update {
    indexer_id: i32,
    kind: Kind,
    window_start: DateTime<Utc>,
    used: i32,
}

/// The live query and grab counters of every indexer.
type WindowKey = (i32, Kind, Period);
type Windows = HashMap<WindowKey, Window>;

#[derive(Clone)]
pub(crate) struct Limiter {
    windows: Arc<Mutex<Windows>>,
    updates: mpsc::Sender<Update>,
}

impl Limiter {
    /// Loads the stored counters and starts the background writer. A database
    /// error is left to the caller, which decides whether to keep serving.
    pub(crate) async fn load(db: &DatabaseConnection) -> Result<Self, sea_orm::DbErr> {
        let indexers = db::entities::indexers::Entity::find().all(db).await?;
        let periods: HashMap<(i32, Kind), Period> = indexers
            .into_iter()
            .flat_map(|model| {
                let query = Period::parse(&model.query_limit_period).unwrap_or(Period::Day);
                let grab = Period::parse(&model.grab_limit_period).unwrap_or(Period::Day);
                [
                    ((model.id, Kind::Query), query),
                    ((model.id, Kind::Grab), grab),
                ]
            })
            .collect();
        let mut windows = HashMap::new();
        for row in db::indexer_usage::list_all(db).await? {
            let Some(kind) = Kind::parse(&row.kind) else {
                continue;
            };
            let Some(window_start) = parse_timestamp(&row.window_start) else {
                continue;
            };
            let Some(&period) = periods.get(&(row.indexer_id, kind)) else {
                continue;
            };
            windows.insert(
                (row.indexer_id, kind, period),
                Window {
                    window_start,
                    used: row.used,
                },
            );
        }
        let (updates, mut receiver) = mpsc::channel::<Update>(UPDATE_QUEUE);
        let writer_db = db.clone();
        tokio::spawn(async move {
            while let Some(update) = receiver.recv().await {
                let window_start = db::indexer_usage::format_timestamp(update.window_start);
                if let Err(error) = db::indexer_usage::save(
                    &writer_db,
                    update.indexer_id,
                    update.kind,
                    &window_start,
                    update.used,
                )
                .await
                {
                    tracing::warn!(
                        indexer_id = update.indexer_id,
                        kind = update.kind.as_str(),
                        %error,
                        "could not store the indexer usage count"
                    );
                }
            }
        });
        Ok(Self {
            windows: Arc::new(Mutex::new(windows)),
            updates,
        })
    }

    /// Counts one request of `kind` for `indexer_id` against `limit` per
    /// `period`, or reports the window full without counting it. A limit of 0
    /// or less allows the request and still counts it, so the current use is
    /// known when a limit is set. An elapsed or changed window starts over.
    fn reserve(
        &self,
        indexer_id: i32,
        kind: Kind,
        limit: i32,
        period: Period,
        now: DateTime<Utc>,
    ) -> Reservation {
        let mut windows = self
            .windows
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let current = |period: Period| -> i32 {
            let window_start = period.window_start(now);
            match windows.get(&(indexer_id, kind, period)) {
                Some(window) if window.window_start == window_start => window.used,
                _ => 0,
            }
        };
        let used = current(period);
        if limit > 0 && used >= limit {
            return Reservation::Limited {
                used,
                resets_at: period.resets_at(now),
            };
        }
        let mut used = 0;
        for window_period in Period::ALL {
            let window_start = window_period.window_start(now);
            let previous = match windows.get(&(indexer_id, kind, window_period)) {
                Some(window) if window.window_start == window_start => window.used,
                _ => 0,
            };
            let next = previous.saturating_add(1);
            windows.insert(
                (indexer_id, kind, window_period),
                Window {
                    window_start,
                    used: next,
                },
            );
            if window_period == period {
                used = next;
            }
        }
        drop(windows);
        // Only an indexer with a limit keeps a stored count; unlimited
        // requests stay in memory and never write to the database.
        if limit > 0 {
            let update = Update {
                indexer_id,
                kind,
                window_start: period.window_start(now),
                used,
            };
            match self.updates.try_send(update) {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full(_)) => {
                    tracing::warn!("indexer usage queue is full; dropping a count update");
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    tracing::warn!("indexer usage writer is closed; dropping a count update");
                }
            }
        }
        Reservation::Allowed { used }
    }

    /// The count of `kind` in the current window of `period` for `indexer_id`.
    pub(crate) fn current(
        &self,
        indexer_id: i32,
        kind: Kind,
        period: Period,
        now: DateTime<Utc>,
    ) -> i32 {
        let window_start = period.window_start(now);
        let windows = self
            .windows
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        match windows.get(&(indexer_id, kind, period)) {
            Some(window) if window.window_start == window_start => window.used,
            _ => 0,
        }
    }
}

fn parse_timestamp(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|value| value.with_timezone(&Utc))
}

fn config(model: &db::entities::indexers::Model, kind: Kind) -> (i32, Period) {
    let (limit, period) = match kind {
        Kind::Query => (model.query_limit, model.query_limit_period.as_str()),
        Kind::Grab => (model.grab_limit, model.grab_limit_period.as_str()),
    };
    (limit, Period::parse(period).unwrap_or(Period::Day))
}

fn message(kind: Kind, limit: i32, period: Period, available_again: &str) -> String {
    let what = match kind {
        Kind::Query => "Query",
        Kind::Grab => "Grab",
    };
    format!(
        "{what} limit reached ({limit} per {}); the indexer is available again at {available_again}",
        period.as_str()
    )
}

fn reserve(
    state: &AppState,
    model: &db::entities::indexers::Model,
    kind: Kind,
) -> Option<LimitReached> {
    let (limit, period) = config(model, kind);
    match state
        .indexer_limits
        .reserve(model.id, kind, limit, period, Utc::now())
    {
        Reservation::Allowed { .. } => None,
        Reservation::Limited { resets_at, .. } => {
            let available_again = db::indexer_usage::format_timestamp(resets_at);
            Some(LimitReached {
                message: message(kind, limit, period, &available_again),
                available_again,
            })
        }
    }
}

/// Counts one query for `model`, or returns the skip when its query limit is
/// reached.
pub(crate) fn reserve_query(
    state: &AppState,
    model: &db::entities::indexers::Model,
) -> Option<LimitReached> {
    reserve(state, model, Kind::Query)
}

/// Counts one grab for `model`, or returns the refusal when its grab limit is
/// reached.
pub(crate) fn reserve_grab(
    state: &AppState,
    model: &db::entities::indexers::Model,
) -> Option<LimitReached> {
    reserve(state, model, Kind::Grab)
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;
    use sea_orm::{ActiveModelTrait, Set};
    use serde_json::json;

    use super::*;

    fn at(second: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(second, 0).unwrap()
    }

    async fn seed_indexer(db: &DatabaseConnection) -> i32 {
        db::entities::indexers::ActiveModel {
            name: Set("Alpha".into()),
            kind: Set("torznab".into()),
            url: Set("http://alpha.test/api".into()),
            api_key: Set(String::new()),
            categories: Set(json!([])),
            tv_categories: Set(json!([])),
            priority: Set(25),
            enabled: Set(true),
            created_at: Set(db::now()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap()
        .id
    }

    #[test]
    fn the_skip_message_names_the_limit_the_period_and_the_reset() {
        let text = message(Kind::Query, 10, Period::Day, "2026-11-15T00:00:00.000Z");
        assert_eq!(
            text,
            "Query limit reached (10 per day); the indexer is available again at \
             2026-11-15T00:00:00.000Z"
        );
        let text = message(Kind::Grab, 3, Period::Hour, "2026-11-14T23:00:00.000Z");
        assert!(
            text.starts_with("Grab limit reached (3 per hour)"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn a_full_window_limits_and_the_next_window_starts_over() {
        let (db, _dir) = db::testing::temp_db().await;
        let limiter = Limiter::load(&db).await.unwrap();
        let now = at(1_700_000_000);

        assert_eq!(
            limiter.reserve(1, Kind::Query, 2, Period::Hour, now),
            Reservation::Allowed { used: 1 }
        );
        assert_eq!(
            limiter.reserve(1, Kind::Query, 2, Period::Hour, now),
            Reservation::Allowed { used: 2 }
        );
        assert_eq!(
            limiter.reserve(1, Kind::Query, 2, Period::Hour, now),
            Reservation::Limited {
                used: 2,
                resets_at: at(1_700_000_000 - 13 * 60 - 20 + 3600),
            }
        );
        // A grab has its own counter.
        assert_eq!(
            limiter.reserve(1, Kind::Grab, 1, Period::Day, now),
            Reservation::Allowed { used: 1 }
        );
        assert!(matches!(
            limiter.reserve(1, Kind::Grab, 1, Period::Day, now),
            Reservation::Limited { .. }
        ));
        // The next hour starts a fresh window for queries.
        assert_eq!(
            limiter.reserve(
                1,
                Kind::Query,
                2,
                Period::Hour,
                now + chrono::TimeDelta::hours(1)
            ),
            Reservation::Allowed { used: 1 }
        );
    }

    #[tokio::test]
    async fn a_zero_limit_counts_without_limiting() {
        let (db, _dir) = db::testing::temp_db().await;
        let limiter = Limiter::load(&db).await.unwrap();
        let now = at(1_700_000_000);
        for expected in 1..=3 {
            assert_eq!(
                limiter.reserve(1, Kind::Query, 0, Period::Day, now),
                Reservation::Allowed { used: expected }
            );
        }
    }

    #[tokio::test]
    async fn concurrent_reservations_never_pass_the_limit() {
        let (db, _dir) = db::testing::temp_db().await;
        let limiter = Limiter::load(&db).await.unwrap();
        let now = at(1_700_000_000);
        let mut tasks = tokio::task::JoinSet::new();
        for _ in 0..12 {
            let limiter = limiter.clone();
            tasks.spawn(async move { limiter.reserve(1, Kind::Query, 3, Period::Day, now) });
        }
        let mut allowed = 0;
        let mut limited = 0;
        while let Some(result) = tasks.join_next().await {
            match result.expect("reservation task") {
                Reservation::Allowed { .. } => allowed += 1,
                Reservation::Limited { .. } => limited += 1,
            }
        }
        assert_eq!(allowed, 3);
        assert_eq!(limited, 9);
    }

    #[tokio::test]
    async fn the_count_survives_a_reload_from_the_database() {
        let (db, _dir) = db::testing::temp_db().await;
        let indexer_id = seed_indexer(&db).await;
        let now = at(1_700_000_000);
        let limiter = Limiter::load(&db).await.unwrap();
        assert_eq!(
            limiter.reserve(indexer_id, Kind::Query, 5, Period::Day, now),
            Reservation::Allowed { used: 1 }
        );

        // Wait for the background writer to store the count.
        let mut stored = 0;
        for _ in 0..200 {
            let rows = db::indexer_usage::list_all(&db).await.unwrap();
            stored = rows.first().map_or(0, |row| row.used);
            if stored == 1 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(stored, 1, "the writer stored the count");

        // A fresh limiter, as after a restart, loads the stored count.
        let restarted = Limiter::load(&db).await.unwrap();
        assert_eq!(
            restarted.reserve(indexer_id, Kind::Query, 5, Period::Day, now),
            Reservation::Allowed { used: 2 }
        );
    }
}
