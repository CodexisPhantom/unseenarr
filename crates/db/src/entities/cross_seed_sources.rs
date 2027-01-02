use sea_orm::entity::prelude::*;

/// Search and scan markers of one completed source download (issue #746).
#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "cross_seed_sources")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub download_id: i32,
    /// When the completion-triggered search ran for this source.
    pub searched_at: Option<String>,
    /// When the slow scheduled scan last visited this source.
    pub scanned_at: Option<String>,
    pub created_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
