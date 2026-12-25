use sea_orm::entity::prelude::*;

/// One approval request for a mutating AI tool call (ADR 0015,
/// docs/04-database.md, "AI approvals"). `arguments` holds the exact JSON
/// the model sent. Deleting the thread deletes its approvals.
#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "ai_approvals")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    pub thread_id: i32,
    pub tool: String,
    pub arguments: Json,
    /// `pending`, `approved`, `denied` or `expired`.
    pub status: String,
    pub created_at: String,
    pub expires_at: String,
    pub decided_at: Option<String>,
    pub decided_by: Option<String>,
    pub error: Option<String>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
