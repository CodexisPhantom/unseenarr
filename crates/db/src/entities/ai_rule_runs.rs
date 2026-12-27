use sea_orm::entity::prelude::*;

/// One persisted execution attempt of an AI rule (ADR 0015,
/// docs/04-database.md, "AI rules").
#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "ai_rule_runs")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    pub rule_id: i32,
    pub event_id: Option<i32>,
    /// The Assistant thread opened for approvals of this run, if any.
    pub thread_id: Option<i32>,
    pub dedupe_key: String,
    pub status: String,
    pub due_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub output: Option<String>,
    pub error: Option<String>,
    pub reason: Option<String>,
    pub created_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
