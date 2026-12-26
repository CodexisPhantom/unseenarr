use sea_orm::entity::prelude::*;

/// One provider call's token count, attributed to a rule or a chat thread
/// (ADR 0015, docs/04-database.md, "AI token usage"). A deleted rule or
/// thread leaves the row with its id null, so the global daily total stays
/// accurate.
#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "ai_token_usage")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    /// UTC calendar day (`YYYY-MM-DD`).
    pub day: String,
    pub rule_id: Option<i32>,
    pub thread_id: Option<i32>,
    pub tokens: i64,
    pub created_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
