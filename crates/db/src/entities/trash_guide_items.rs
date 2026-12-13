use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "trash_guide_items")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    pub kind: String,
    /// `movie` or `show`: which guide the item came from.
    pub media_kind: String,
    pub trash_id: String,
    pub name: String,
    pub description: Option<String>,
    pub trash_url: Option<String>,
    pub data: Json,
    pub guide_commit: String,
    pub keep_in_sync: bool,
    pub applied_at: Option<String>,
    pub applied_data_hash: Option<String>,
    pub applied_local: Option<Json>,
    pub updated_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
