use sea_orm::entity::prelude::*;

/// One persisted query or grab counter of an indexer with a limit (issue #724,
/// docs/04-database.md, "Indexer limits", docs/08-integrations.md). One row per
/// indexer and kind, holding the window of the configured period.
#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "indexer_usage")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub indexer_id: i32,
    /// `query` or `grab`.
    #[sea_orm(primary_key, auto_increment = false)]
    pub kind: String,
    /// UTC ISO 8601 start of the fixed hour or day window the count covers.
    pub window_start: String,
    /// Requests counted in that window.
    pub used: i32,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
