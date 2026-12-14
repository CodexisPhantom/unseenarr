use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "blocklist")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    /// Exactly one of `movie_id` and `show_id` is set (migration m0035).
    pub movie_id: Option<i32>,
    pub show_id: Option<i32>,
    pub release_title: String,
    /// [`unseenarr_core::scoring::normalize_release_title`] of `release_title`:
    /// the blocklist key together with the target id
    /// (docs/06-state-machines.md).
    pub release_title_normalized: String,
    pub indexer_id: Option<i32>,
    pub reason: String,
    pub created_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
