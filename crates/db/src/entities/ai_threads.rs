use sea_orm::entity::prelude::*;

/// One AI chat thread, owned by the user who created it (ADR 0015,
/// docs/04-database.md, "AI chat tables"). Deleting the user deletes it.
#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "ai_threads")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    pub user_id: String,
    pub title: String,
    /// The chosen provider, or null to use the first enabled one.
    pub provider_id: Option<i32>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
