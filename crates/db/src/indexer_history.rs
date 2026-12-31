//! Indexer request history (issue #723, docs/04-database.md, "Indexer
//! history"). One row records one search, RSS, grab, login or caps request.
//! No API key, cookie, passkey or download URL is stored.

use std::collections::BTreeMap;

use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DbErr, EntityTrait,
    PaginatorTrait, QueryFilter, QueryOrder, QuerySelect, Set, Statement, Value,
};

use crate::entities::indexer_history;

/// What an indexer request did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Search,
    Rss,
    Grab,
    Login,
    Caps,
}

impl Kind {
    /// The stored spelling of every kind.
    pub const ALL: [Kind; 5] = [Self::Search, Self::Rss, Self::Grab, Self::Login, Self::Caps];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Search => "search",
            Self::Rss => "rss",
            Self::Grab => "grab",
            Self::Login => "login",
            Self::Caps => "caps",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == value)
    }
}

/// How a request ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Ok,
    Failed,
}

impl Outcome {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Failed => "failed",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "ok" => Some(Self::Ok),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
}

/// What asked the indexer for the request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Interactive,
    Automatic,
    Rss,
    Test,
}

impl Source {
    /// The stored spelling of every source.
    pub const ALL: [Source; 4] = [Self::Interactive, Self::Automatic, Self::Rss, Self::Test];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Interactive => "interactive",
            Self::Automatic => "automatic",
            Self::Rss => "rss",
            Self::Test => "test",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|source| source.as_str() == value)
    }
}

impl From<crate::indexers::SearchKind> for Source {
    fn from(kind: crate::indexers::SearchKind) -> Self {
        match kind {
            crate::indexers::SearchKind::Interactive => Self::Interactive,
            crate::indexers::SearchKind::Automatic => Self::Automatic,
            crate::indexers::SearchKind::Rss => Self::Rss,
        }
    }
}

/// One row to write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub indexer_id: Option<i32>,
    pub indexer_name: String,
    pub kind: Kind,
    pub source: Source,
    pub result_count: Option<i32>,
    pub duration_ms: i64,
    pub outcome: Outcome,
    pub created_at: String,
}

/// Writes one history row.
pub async fn insert(
    db: &impl sea_orm::ConnectionTrait,
    entry: Entry,
) -> Result<indexer_history::Model, DbErr> {
    indexer_history::ActiveModel {
        indexer_id: Set(entry.indexer_id),
        indexer_name: Set(entry.indexer_name),
        kind: Set(entry.kind.as_str().to_owned()),
        source: Set(entry.source.as_str().to_owned()),
        result_count: Set(entry.result_count),
        duration_ms: Set(entry.duration_ms),
        outcome: Set(entry.outcome.as_str().to_owned()),
        created_at: Set(entry.created_at),
        ..Default::default()
    }
    .insert(db)
    .await
}

/// Narrows a history listing. Every set field must match; `None` does not
/// narrow.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Filter {
    pub indexer_id: Option<i32>,
    pub kind: Option<Kind>,
    pub source: Option<Source>,
    pub outcome: Option<Outcome>,
}

impl Filter {
    fn apply(
        &self,
        mut query: sea_orm::Select<indexer_history::Entity>,
    ) -> sea_orm::Select<indexer_history::Entity> {
        if let Some(indexer_id) = self.indexer_id {
            query = query.filter(indexer_history::Column::IndexerId.eq(indexer_id));
        }
        if let Some(kind) = self.kind {
            query = query.filter(indexer_history::Column::Kind.eq(kind.as_str()));
        }
        if let Some(source) = self.source {
            query = query.filter(indexer_history::Column::Source.eq(source.as_str()));
        }
        if let Some(outcome) = self.outcome {
            query = query.filter(indexer_history::Column::Outcome.eq(outcome.as_str()));
        }
        query
    }
}

/// One page of matching rows and the number of matches, newest first. `page`
/// starts at 1 and `page_size` must be at least 1.
pub async fn list_page(
    db: &DatabaseConnection,
    filter: &Filter,
    page: u64,
    page_size: u64,
) -> Result<(Vec<indexer_history::Model>, u64), DbErr> {
    let query = || filter.apply(indexer_history::Entity::find());
    let total = query().count(db).await?;
    let offset = page.saturating_sub(1).saturating_mul(page_size);
    if offset >= total {
        return Ok((Vec::new(), total));
    }
    let rows = query()
        .order_by_desc(indexer_history::Column::CreatedAt)
        .order_by_desc(indexer_history::Column::Id)
        .limit(page_size)
        .offset(offset)
        .all(db)
        .await?;
    Ok((rows, total))
}

/// Per-indexer totals over a window, with current UTC hour and day counts
/// for the limit use report (issue #727).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Totals {
    /// History rows other than grabs.
    pub queries: u64,
    /// History rows of kind `grab`.
    pub grabs: u64,
    /// History rows with outcome `failed`, of any kind.
    pub failures: u64,
    /// Mean `duration_ms` of query rows, zero when there are none.
    pub average_answer_ms: f64,
    pub hour_queries: u64,
    pub hour_grabs: u64,
    pub day_queries: u64,
    pub day_grabs: u64,
}

/// Aggregates `indexer_history` per indexer. `since` is the start of the
/// report window in the stored timestamp format, or `None` for all retained
/// rows. `hour_start` and `day_start` bound the current UTC clock hour and
/// day. Rows with a null `indexer_id` (a deleted indexer) are left out.
pub async fn totals(
    db: &DatabaseConnection,
    since: Option<&str>,
    hour_start: &str,
    day_start: &str,
) -> Result<BTreeMap<i32, Totals>, DbErr> {
    let mut values: Vec<Value> = vec![
        hour_start.to_owned().into(),
        hour_start.to_owned().into(),
        day_start.to_owned().into(),
        day_start.to_owned().into(),
    ];
    let filter = match since {
        Some(since) => {
            values.push(since.to_owned().into());
            "AND created_at >= ?"
        }
        None => "",
    };
    let sql = format!(
        "SELECT indexer_id, \
            SUM(CASE WHEN kind <> 'grab' THEN 1 ELSE 0 END) AS queries, \
            SUM(CASE WHEN kind = 'grab' THEN 1 ELSE 0 END) AS grabs, \
            SUM(CASE WHEN outcome = 'failed' THEN 1 ELSE 0 END) AS failures, \
            CAST(COALESCE(AVG(CASE WHEN kind <> 'grab' THEN duration_ms END), 0) AS REAL) AS average_answer_ms, \
            SUM(CASE WHEN kind <> 'grab' AND created_at >= ? THEN 1 ELSE 0 END) AS hour_queries, \
            SUM(CASE WHEN kind = 'grab' AND created_at >= ? THEN 1 ELSE 0 END) AS hour_grabs, \
            SUM(CASE WHEN kind <> 'grab' AND created_at >= ? THEN 1 ELSE 0 END) AS day_queries, \
            SUM(CASE WHEN kind = 'grab' AND created_at >= ? THEN 1 ELSE 0 END) AS day_grabs \
         FROM indexer_history WHERE indexer_id IS NOT NULL {filter} GROUP BY indexer_id"
    );
    let rows = db
        .query_all_raw(Statement::from_sql_and_values(
            db.get_database_backend(),
            sql,
            values,
        ))
        .await?;
    let mut totals = BTreeMap::new();
    for row in rows {
        let indexer_id: i32 = row.try_get("", "indexer_id")?;
        let count = |column: &str| -> Result<u64, DbErr> {
            let value: i64 = row.try_get("", column)?;
            Ok(u64::try_from(value).unwrap_or(0))
        };
        let average_answer_ms: f64 = row.try_get("", "average_answer_ms")?;
        totals.insert(
            indexer_id,
            Totals {
                queries: count("queries")?,
                grabs: count("grabs")?,
                failures: count("failures")?,
                average_answer_ms,
                hour_queries: count("hour_queries")?,
                hour_grabs: count("hour_grabs")?,
                day_queries: count("day_queries")?,
                day_grabs: count("day_grabs")?,
            },
        );
    }
    Ok(totals)
}

/// Imported grabs per indexer whose grab is in the window (`since`), or all
/// imported grabs when `since` is `None`.
pub async fn imports(
    db: &DatabaseConnection,
    since: Option<&str>,
) -> Result<BTreeMap<i32, u64>, DbErr> {
    let (sql, values) = match since {
        Some(since) => (
            "SELECT indexer_id, COUNT(*) AS count FROM downloads \
             WHERE state = 'imported' AND indexer_id IS NOT NULL AND grabbed_at >= ? \
             GROUP BY indexer_id",
            vec![Value::from(since.to_owned())],
        ),
        None => (
            "SELECT indexer_id, COUNT(*) AS count FROM downloads \
             WHERE state = 'imported' AND indexer_id IS NOT NULL \
             GROUP BY indexer_id",
            Vec::new(),
        ),
    };
    let rows = db
        .query_all_raw(Statement::from_sql_and_values(
            db.get_database_backend(),
            sql,
            values,
        ))
        .await?;
    let mut imports = BTreeMap::new();
    for row in rows {
        let indexer_id: i32 = row.try_get("", "indexer_id")?;
        let count: i64 = row.try_get("", "count")?;
        imports.insert(indexer_id, u64::try_from(count).unwrap_or(0));
    }
    Ok(imports)
}

/// History rows per kind and outcome for the Prometheus metrics surface.
/// Both labels come from fixed sets checked by the table constraints.
pub async fn request_counts(
    db: &DatabaseConnection,
) -> Result<BTreeMap<(String, String), u64>, DbErr> {
    let rows = db
        .query_all_raw(Statement::from_string(
            db.get_database_backend(),
            "SELECT kind, outcome, COUNT(*) AS count FROM indexer_history \
             GROUP BY kind, outcome"
                .to_owned(),
        ))
        .await?;
    let mut counts = BTreeMap::new();
    for row in rows {
        let kind: String = row.try_get("", "kind")?;
        let outcome: String = row.try_get("", "outcome")?;
        let count: i64 = row.try_get("", "count")?;
        counts.insert((kind, outcome), u64::try_from(count).unwrap_or_default());
    }
    Ok(counts)
}

/// Imported downloads that carry an indexer, for the metrics surface.
pub async fn imported_grabs(db: &DatabaseConnection) -> Result<u64, DbErr> {
    let row = db
        .query_one_raw(Statement::from_string(
            db.get_database_backend(),
            "SELECT COUNT(*) AS count FROM downloads \
             WHERE state = 'imported' AND indexer_id IS NOT NULL"
                .to_owned(),
        ))
        .await?;
    let Some(row) = row else {
        return Ok(0);
    };
    let count: i64 = row.try_get("", "count")?;
    Ok(u64::try_from(count).unwrap_or(0))
}

/// Deletes rows created before `cutoff`, in the stored timestamp format
/// (`crate::now`), in bounded batches. Returns the number of rows deleted.
pub async fn prune_older_than(db: &DatabaseConnection, cutoff: &str) -> Result<u64, DbErr> {
    const PRUNE_BATCH: i64 = 500;
    let mut removed = 0u64;
    loop {
        let result = db
            .execute_raw(Statement::from_sql_and_values(
                db.get_database_backend(),
                "DELETE FROM indexer_history WHERE id IN (\
                    SELECT id FROM indexer_history \
                    WHERE created_at < ? \
                    ORDER BY id LIMIT ?\
                )",
                [cutoff.to_owned().into(), PRUNE_BATCH.into()],
            ))
            .await?;
        let batch = result.rows_affected();
        removed += batch;
        if batch < PRUNE_BATCH.unsigned_abs() {
            break;
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::entities::indexers;
    use crate::testing::temp_db;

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

    fn entry(
        indexer_id: Option<i32>,
        indexer_name: &str,
        kind: Kind,
        source: Source,
        outcome: Outcome,
        created_at: &str,
    ) -> Entry {
        Entry {
            indexer_id,
            indexer_name: indexer_name.into(),
            kind,
            source,
            result_count: matches!(kind, Kind::Search | Kind::Rss).then_some(3),
            duration_ms: 12,
            outcome,
            created_at: created_at.into(),
        }
    }

    #[tokio::test]
    async fn rows_are_listed_newest_first_filtered_and_paged() {
        let (db, _dir) = temp_db().await;
        let alpha = seed_indexer(&db, "Alpha").await;
        let beta = seed_indexer(&db, "Beta").await;
        insert(
            &db,
            entry(
                Some(alpha),
                "Alpha",
                Kind::Caps,
                Source::Interactive,
                Outcome::Ok,
                "2026-12-01T10:00:00.000Z",
            ),
        )
        .await
        .unwrap();
        insert(
            &db,
            entry(
                Some(alpha),
                "Alpha",
                Kind::Search,
                Source::Interactive,
                Outcome::Ok,
                "2026-12-01T10:00:01.000Z",
            ),
        )
        .await
        .unwrap();
        insert(
            &db,
            entry(
                Some(beta),
                "Beta",
                Kind::Grab,
                Source::Automatic,
                Outcome::Failed,
                "2026-12-01T10:00:02.000Z",
            ),
        )
        .await
        .unwrap();
        insert(
            &db,
            entry(
                Some(beta),
                "Beta",
                Kind::Login,
                Source::Test,
                Outcome::Failed,
                "2026-12-01T10:00:03.000Z",
            ),
        )
        .await
        .unwrap();

        let (page, total) = list_page(&db, &Filter::default(), 1, 2).await.unwrap();
        assert_eq!(total, 4);
        assert_eq!(
            page.iter().map(|row| row.kind.as_str()).collect::<Vec<_>>(),
            vec!["login", "grab"]
        );
        let (second, total) = list_page(&db, &Filter::default(), 2, 2).await.unwrap();
        assert_eq!(total, 4);
        assert_eq!(
            second
                .iter()
                .map(|row| row.kind.as_str())
                .collect::<Vec<_>>(),
            vec!["search", "caps"]
        );
        assert_eq!(second[0].result_count, Some(3));
        assert_eq!(second[1].result_count, None);
        assert_eq!(second[0].outcome, "ok");
        assert_eq!(page[1].outcome, "failed");

        let by_indexer = Filter {
            indexer_id: Some(alpha),
            ..Default::default()
        };
        let (rows, total) = list_page(&db, &by_indexer, 1, 50).await.unwrap();
        assert_eq!(total, 2);
        assert!(rows.iter().all(|row| row.indexer_id == Some(alpha)));

        let by_kind = Filter {
            kind: Kind::parse("grab"),
            ..Default::default()
        };
        let (rows, total) = list_page(&db, &by_kind, 1, 50).await.unwrap();
        assert_eq!(total, 1);
        assert_eq!(rows[0].kind, "grab");
        assert_eq!(rows[0].source, "automatic");

        let by_source = Filter {
            source: Source::parse("test"),
            ..Default::default()
        };
        let (rows, total) = list_page(&db, &by_source, 1, 50).await.unwrap();
        assert_eq!(total, 1);
        assert_eq!(rows[0].kind, "login");

        let failed = Filter {
            outcome: Outcome::parse("failed"),
            ..Default::default()
        };
        assert_eq!(list_page(&db, &failed, 1, 50).await.unwrap().1, 2);

        for kind in Kind::ALL {
            assert_eq!(Kind::parse(kind.as_str()), Some(kind));
        }
        for source in Source::ALL {
            assert_eq!(Source::parse(source.as_str()), Some(source));
        }
        assert_eq!(Outcome::parse("ok"), Some(Outcome::Ok));
        assert_eq!(Outcome::parse("unknown"), None);
        assert_eq!(Kind::parse("unknown"), None);
        assert_eq!(Source::parse("unknown"), None);
    }

    #[tokio::test]
    async fn deleting_the_indexer_keeps_the_row_and_its_name() {
        let (db, _dir) = temp_db().await;
        let indexer_id = seed_indexer(&db, "Alpha").await;
        let row = insert(
            &db,
            entry(
                Some(indexer_id),
                "Alpha",
                Kind::Rss,
                Source::Rss,
                Outcome::Ok,
                "2026-12-01T10:00:00.000Z",
            ),
        )
        .await
        .unwrap();
        indexers::Entity::delete_by_id(indexer_id)
            .exec(&db)
            .await
            .unwrap();
        let (rows, total) = list_page(&db, &Filter::default(), 1, 50).await.unwrap();
        assert_eq!(total, 1);
        assert_eq!(rows[0].id, row.id);
        assert_eq!(rows[0].indexer_id, None);
        assert_eq!(rows[0].indexer_name, "Alpha");
    }

    #[tokio::test]
    async fn prune_deletes_only_rows_before_the_cutoff() {
        let (db, _dir) = temp_db().await;
        let indexer_id = seed_indexer(&db, "Alpha").await;
        for stamp in [
            "2026-01-01T00:00:00.000Z",
            "2026-06-01T00:00:00.000Z",
            "2026-12-01T00:00:00.000Z",
        ] {
            insert(
                &db,
                entry(
                    Some(indexer_id),
                    "Alpha",
                    Kind::Search,
                    Source::Automatic,
                    Outcome::Ok,
                    stamp,
                ),
            )
            .await
            .unwrap();
        }

        let removed = prune_older_than(&db, "2026-06-01T00:00:00.000Z")
            .await
            .unwrap();
        assert_eq!(removed, 1);
        let (_, total) = list_page(&db, &Filter::default(), 1, 50).await.unwrap();
        assert_eq!(total, 2);
    }
}
