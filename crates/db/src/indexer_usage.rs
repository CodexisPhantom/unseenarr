//! Persisted indexer query and grab counters for the limits of issue #724
//! (docs/04-database.md, "Indexer limits"; docs/08-integrations.md).
//!
//! The counts live in `indexer_usage`, one row per indexer and kind, with the
//! start of the fixed UTC hour or day window they cover. A restart keeps the
//! count because the API loads these rows at startup. The API keeps the live
//! counts in memory and saves each change here, so a held database write
//! lock never slows a search.

use chrono::{DateTime, TimeDelta, Timelike, Utc};
use sea_orm::sea_query::Value;
use sea_orm::{ConnectionTrait, DatabaseConnection, DbErr, EntityTrait, Statement};

use crate::entities::indexer_usage;

/// What a limit counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Query,
    Grab,
}

impl Kind {
    pub const ALL: [Self; 2] = [Self::Query, Self::Grab];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Query => "query",
            Self::Grab => "grab",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "query" => Some(Self::Query),
            "grab" => Some(Self::Grab),
            _ => None,
        }
    }
}

/// The window a limit counts over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Period {
    Hour,
    Day,
}

impl Period {
    pub const ALL: [Self; 2] = [Self::Hour, Self::Day];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hour => "hour",
            Self::Day => "day",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "hour" => Some(Self::Hour),
            "day" => Some(Self::Day),
            _ => None,
        }
    }

    /// The start of the fixed UTC window holding `now`.
    pub fn window_start(self, now: DateTime<Utc>) -> DateTime<Utc> {
        let truncated = match self {
            Self::Hour => now.with_minute(0),
            Self::Day => now.with_hour(0),
        };
        truncated
            .and_then(|time| time.with_minute(0))
            .and_then(|time| time.with_second(0))
            .and_then(|time| time.with_nanosecond(0))
            .unwrap_or(now)
    }

    /// When the window holding `now` ends and the limit opens again.
    pub fn resets_at(self, now: DateTime<Utc>) -> DateTime<Utc> {
        let length = match self {
            Self::Hour => TimeDelta::hours(1),
            Self::Day => TimeDelta::days(1),
        };
        self.window_start(now) + length
    }
}

/// What one reservation did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reservation {
    /// The request may go out; `used` counts it and the requests before it
    /// in the window.
    Allowed { used: i32 },
    /// The window is full. The request must not go out, and the limit opens
    /// again at `resets_at`.
    Limited { used: i32, resets_at: DateTime<Utc> },
}

/// The stored timestamp format (`crate::now`): UTC ISO 8601 with millis.
pub fn format_timestamp(value: DateTime<Utc>) -> String {
    value.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// Deletes one indexer's counter row for `kind`, so a changed period starts
/// its window over.
pub async fn remove(db: &DatabaseConnection, indexer_id: i32, kind: Kind) -> Result<(), DbErr> {
    db.execute_raw(Statement::from_sql_and_values(
        db.get_database_backend(),
        "DELETE FROM indexer_usage WHERE indexer_id = ? AND kind = ?",
        [indexer_id.into(), kind.as_str().to_owned().into()],
    ))
    .await?;
    Ok(())
}

/// Every stored counter row, loaded when the server starts.
pub async fn list_all(db: &DatabaseConnection) -> Result<Vec<indexer_usage::Model>, DbErr> {
    indexer_usage::Entity::find().all(db).await
}

/// Writes one counter snapshot, replacing the row for that indexer and kind.
pub async fn save(
    db: &DatabaseConnection,
    indexer_id: i32,
    kind: Kind,
    window_start: &str,
    used: i32,
) -> Result<(), DbErr> {
    db.execute_raw(Statement::from_sql_and_values(
        db.get_database_backend(),
        "INSERT INTO indexer_usage (indexer_id, kind, window_start, used) \
         VALUES (?, ?, ?, ?) \
         ON CONFLICT (indexer_id, kind) DO UPDATE SET \
             window_start = excluded.window_start, used = excluded.used",
        [
            Value::from(indexer_id),
            Value::from(kind.as_str()),
            Value::from(window_start),
            Value::from(used),
        ],
    ))
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;
    use sea_orm::{ActiveModelTrait, Set};
    use serde_json::json;

    use super::*;
    use crate::entities::indexers;
    use crate::testing::temp_db;

    fn at(second: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(second, 0).unwrap()
    }

    async fn seed_indexer(db: &DatabaseConnection, name: &str) -> i32 {
        indexers::ActiveModel {
            name: Set(name.into()),
            kind: Set("torznab".into()),
            url: Set(format!("http://{name}.test/api")),
            api_key: Set(String::new()),
            categories: Set(json!([])),
            tv_categories: Set(json!([])),
            priority: Set(25),
            proxy_id: Set(None),
            enabled: Set(true),
            enable_rss: Set(true),
            enable_automatic_search: Set(true),
            enable_interactive_search: Set(true),
            created_at: Set(crate::now()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap()
        .id
    }

    #[test]
    fn windows_align_to_utc_hours_and_days() {
        // 2023-11-14T22:13:20Z
        let now = at(1_700_000_000);
        assert_eq!(
            format_timestamp(Period::Hour.window_start(now)),
            "2023-11-14T22:00:00.000Z"
        );
        assert_eq!(
            format_timestamp(Period::Hour.resets_at(now)),
            "2023-11-14T23:00:00.000Z"
        );
        assert_eq!(
            format_timestamp(Period::Day.window_start(now)),
            "2023-11-14T00:00:00.000Z"
        );
        assert_eq!(
            format_timestamp(Period::Day.resets_at(now)),
            "2023-11-15T00:00:00.000Z"
        );
        for period in Period::ALL {
            assert_eq!(Period::parse(period.as_str()), Some(period));
        }
        for kind in Kind::ALL {
            assert_eq!(Kind::parse(kind.as_str()), Some(kind));
        }
        assert_eq!(Period::parse("week"), None);
        assert_eq!(Kind::parse("caps"), None);
    }

    #[tokio::test]
    async fn a_saved_count_overwrites_the_same_window_and_survives_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let now = at(1_700_000_000);
        let indexer_id = {
            let db = crate::connect(dir.path()).await.unwrap();
            let indexer_id = seed_indexer(&db, "Alpha").await;
            let window = format_timestamp(Period::Hour.window_start(now));
            save(&db, indexer_id, Kind::Query, &window, 1)
                .await
                .unwrap();
            save(&db, indexer_id, Kind::Query, &window, 2)
                .await
                .unwrap();
            save(&db, indexer_id, Kind::Grab, &window, 1).await.unwrap();
            db.close().await.unwrap();
            indexer_id
        };

        let db = crate::connect(dir.path()).await.unwrap();
        let rows = list_all(&db).await.unwrap();
        assert_eq!(rows.len(), 2);
        let query = rows
            .iter()
            .find(|row| row.kind == "query")
            .expect("the query row");
        assert_eq!(query.indexer_id, indexer_id);
        assert_eq!(query.used, 2);
        assert_eq!(query.window_start, "2023-11-14T22:00:00.000Z");
        db.close().await.unwrap();
    }

    #[tokio::test]
    async fn deleting_the_indexer_deletes_its_counters() {
        let (db, _dir) = temp_db().await;
        let indexer_id = seed_indexer(&db, "Alpha").await;
        save(
            &db,
            indexer_id,
            Kind::Grab,
            &format_timestamp(Period::Day.window_start(at(1_700_000_000))),
            1,
        )
        .await
        .unwrap();
        indexers::Entity::delete_by_id(indexer_id)
            .exec(&db)
            .await
            .unwrap();
        assert!(list_all(&db).await.unwrap().is_empty());
    }
}
