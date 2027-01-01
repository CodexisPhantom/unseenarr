//! Automatic search results per indexer for ranking (issue #740,
//! docs/04-database.md, "Indexer ranking").
//!
//! One row holds the running counts of one indexer, media kind and best
//! accepted quality, so ranking reads a bounded table instead of scanning the
//! request history. A search that accepted no release is stored under quality
//! 0.

use sea_orm::{ConnectionTrait, DatabaseConnection, DbErr, Statement};

/// The media kind an automatic search asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Movie,
    Show,
}

impl MediaKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Movie => "movie",
            Self::Show => "show",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "movie" => Some(Self::Movie),
            "show" => Some(Self::Show),
            _ => None,
        }
    }
}

/// One automatic search outcome to add to the counters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub indexer_id: i32,
    pub media_kind: MediaKind,
    /// Best accepted release quality, or 0 when none was accepted.
    pub quality_id: i32,
    /// Whether the indexer returned at least one release.
    pub result_searches: bool,
    /// Whether at least one returned release was accepted.
    pub accepted_searches: bool,
    /// Whether an accepted release met the profile cutoff.
    pub cutoff_searches: bool,
    /// Stored timestamp of the search.
    pub searched_at: String,
    /// Stored timestamp of this result, when there was one.
    pub result_at: Option<String>,
}

/// One stored counter row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stats {
    pub indexer_id: i32,
    pub quality_id: i32,
    pub searches: i64,
    pub result_searches: i64,
    pub accepted_searches: i64,
    pub cutoff_searches: i64,
    pub last_searched_at: String,
    pub last_result_at: Option<String>,
}

fn count(value: bool) -> i64 {
    i64::from(value)
}

/// Adds one search outcome to the indexer's counters. The update is one
/// upsert so concurrent searches cannot lose a count.
pub async fn record(db: &DatabaseConnection, outcome: &Outcome) -> Result<(), DbErr> {
    db.execute_raw(Statement::from_sql_and_values(
        db.get_database_backend(),
        "INSERT INTO indexer_ranking (\
            indexer_id, media_kind, quality_id, searches, result_searches, \
            accepted_searches, cutoff_searches, last_searched_at, last_result_at\
         ) VALUES (?, ?, ?, 1, ?, ?, ?, ?, ?) \
         ON CONFLICT (indexer_id, media_kind, quality_id) DO UPDATE SET \
            searches = searches + 1, \
            result_searches = result_searches + excluded.result_searches, \
            accepted_searches = accepted_searches + excluded.accepted_searches, \
            cutoff_searches = cutoff_searches + excluded.cutoff_searches, \
            last_searched_at = MAX(indexer_ranking.last_searched_at, excluded.last_searched_at), \
            last_result_at = CASE \
                WHEN excluded.last_result_at IS NULL THEN indexer_ranking.last_result_at \
                WHEN indexer_ranking.last_result_at IS NULL THEN excluded.last_result_at \
                ELSE MAX(indexer_ranking.last_result_at, excluded.last_result_at) \
            END",
        [
            outcome.indexer_id.into(),
            outcome.media_kind.as_str().to_owned().into(),
            outcome.quality_id.into(),
            count(outcome.result_searches).into(),
            count(outcome.accepted_searches).into(),
            count(outcome.cutoff_searches).into(),
            outcome.searched_at.clone().into(),
            outcome.result_at.clone().into(),
        ],
    ))
    .await?;
    Ok(())
}

/// Every ranking row of one media kind.
pub async fn list_for_media(
    db: &DatabaseConnection,
    media_kind: MediaKind,
) -> Result<Vec<Stats>, DbErr> {
    let rows = db
        .query_all_raw(Statement::from_sql_and_values(
            db.get_database_backend(),
            "SELECT indexer_id, quality_id, searches, result_searches, \
                accepted_searches, cutoff_searches, last_searched_at, last_result_at \
             FROM indexer_ranking WHERE media_kind = ? \
             ORDER BY indexer_id, quality_id",
            [media_kind.as_str().to_owned().into()],
        ))
        .await?;
    let mut stats = Vec::with_capacity(rows.len());
    for row in rows {
        stats.push(Stats {
            indexer_id: row.try_get("", "indexer_id")?,
            quality_id: row.try_get("", "quality_id")?,
            searches: row.try_get("", "searches")?,
            result_searches: row.try_get("", "result_searches")?,
            accepted_searches: row.try_get("", "accepted_searches")?,
            cutoff_searches: row.try_get("", "cutoff_searches")?,
            last_searched_at: row.try_get("", "last_searched_at")?,
            last_result_at: row.try_get("", "last_result_at")?,
        });
    }
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::temp_db;

    async fn seed_indexer(db: &DatabaseConnection, name: &str) -> i32 {
        use sea_orm::ActiveModelTrait;
        use sea_orm::Set;
        use serde_json::json;

        crate::entities::indexers::ActiveModel {
            name: Set(name.into()),
            kind: Set("torznab".into()),
            url: Set("http://indexer.test/api".into()),
            api_key: Set(String::new()),
            categories: Set(json!([])),
            tv_categories: Set(json!([])),
            priority: Set(25),
            enabled: Set(true),
            created_at: Set(crate::now()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap()
        .id
    }

    #[tokio::test]
    async fn record_accumulates_per_indexer_media_and_quality() {
        let (db, _dir) = temp_db().await;
        let id = seed_indexer(&db, "Alpha").await;
        let first = Outcome {
            indexer_id: id,
            media_kind: MediaKind::Movie,
            quality_id: 7,
            result_searches: true,
            accepted_searches: true,
            cutoff_searches: true,
            searched_at: "2026-01-01T00:00:00.000Z".into(),
            result_at: Some("2026-01-01T00:00:00.000Z".into()),
        };
        record(&db, &first).await.unwrap();
        record(
            &db,
            &Outcome {
                searched_at: "2026-01-02T00:00:00.000Z".into(),
                result_at: None,
                ..first
            },
        )
        .await
        .unwrap();
        record(
            &db,
            &Outcome {
                indexer_id: id,
                media_kind: MediaKind::Show,
                quality_id: 0,
                result_searches: false,
                accepted_searches: false,
                cutoff_searches: false,
                searched_at: "2026-01-03T00:00:00.000Z".into(),
                result_at: None,
            },
        )
        .await
        .unwrap();

        let movies = list_for_media(&db, MediaKind::Movie).await.unwrap();
        assert_eq!(movies.len(), 1);
        assert_eq!(movies[0].quality_id, 7);
        assert_eq!(movies[0].searches, 2);
        assert_eq!(movies[0].result_searches, 2);
        assert_eq!(movies[0].accepted_searches, 2);
        assert_eq!(movies[0].cutoff_searches, 2);
        assert_eq!(movies[0].last_searched_at, "2026-01-02T00:00:00.000Z");
        assert_eq!(
            movies[0].last_result_at.as_deref(),
            Some("2026-01-01T00:00:00.000Z")
        );

        let shows = list_for_media(&db, MediaKind::Show).await.unwrap();
        assert_eq!(shows.len(), 1);
        assert_eq!(shows[0].quality_id, 0);
        assert_eq!(shows[0].searches, 1);
        assert_eq!(shows[0].last_result_at, None);
    }

    #[tokio::test]
    async fn record_keeps_newer_timestamps_when_an_earlier_search_finishes_last() {
        let (db, _dir) = temp_db().await;
        let id = seed_indexer(&db, "Alpha").await;
        let outcome = |searched_at: &str, result_at: Option<&str>| Outcome {
            indexer_id: id,
            media_kind: MediaKind::Movie,
            quality_id: 7,
            result_searches: result_at.is_some(),
            accepted_searches: result_at.is_some(),
            cutoff_searches: result_at.is_some(),
            searched_at: searched_at.into(),
            result_at: result_at.map(str::to_owned),
        };
        record(&db, &outcome("2026-01-01T00:00:00.000Z", None))
            .await
            .unwrap();
        record(
            &db,
            &outcome("2026-01-03T00:00:00.000Z", Some("2026-01-03T00:00:00.000Z")),
        )
        .await
        .unwrap();
        record(&db, &outcome("2026-01-02T00:00:00.000Z", None))
            .await
            .unwrap();
        record(
            &db,
            &outcome("2026-01-01T12:00:00.000Z", Some("2026-01-01T12:00:00.000Z")),
        )
        .await
        .unwrap();

        let movies = list_for_media(&db, MediaKind::Movie).await.unwrap();
        assert_eq!(movies.len(), 1);
        assert_eq!(movies[0].searches, 4);
        assert_eq!(movies[0].last_searched_at, "2026-01-03T00:00:00.000Z");
        assert_eq!(
            movies[0].last_result_at.as_deref(),
            Some("2026-01-03T00:00:00.000Z")
        );
    }
}
