use sea_orm::entity::prelude::*;

/// One indexer request or grab attempt (issue #723, docs/04-database.md,
/// "Indexer history").
#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "indexer_history")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    /// The indexer the request went to. Null after the indexer is deleted.
    pub indexer_id: Option<i32>,
    /// The indexer's name when the row was written.
    pub indexer_name: String,
    /// `search`, `rss`, `grab`, `login` or `caps`.
    pub kind: String,
    /// `interactive`, `automatic`, `rss` or `test`.
    pub source: String,
    /// Releases a search or RSS request returned; null for the other kinds.
    pub result_count: Option<i32>,
    /// Request time in milliseconds.
    pub duration_ms: i64,
    /// `ok` or `failed`.
    pub outcome: String,
    /// UTC ISO 8601 when the request finished.
    pub created_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
