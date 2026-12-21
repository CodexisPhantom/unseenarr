use sea_orm::entity::prelude::*;

/// One stored part of a thread's stream (ADR 0015,
/// docs/04-database.md, "AI chat tables"). `seq` increases within a thread:
/// user messages are `message` rows, assistant text arrives as `delta` rows,
/// and `done` or `error` closes the turn.
#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "ai_messages")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    pub thread_id: i32,
    pub seq: i64,
    /// `user` or `assistant`.
    pub role: String,
    /// `message`, `delta`, `done` or `error`.
    pub kind: String,
    pub content: String,
    pub created_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
