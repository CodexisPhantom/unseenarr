use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "indexer_app_links")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub app_id: i32,
    #[sea_orm(primary_key, auto_increment = false)]
    pub app_indexer_id: i32,
    /// The local indexer, or null after it was deleted.
    pub indexer_id: Option<i32>,
    /// The local indexer id this link was made for, kept after deletion.
    pub local_indexer_id: i32,
    /// The local indexer name when the link was last written.
    pub local_name: String,
    /// `created` or `taken_over`.
    pub source: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
