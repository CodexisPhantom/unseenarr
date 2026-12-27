use sea_orm::entity::prelude::*;

/// One event- or schedule-triggered AI rule (ADR 0015, docs/04-database.md, "AI rules").
#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "ai_rules")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    pub name: String,
    pub enabled: bool,
    pub event_kind: String,
    /// Cron expression for a scheduled rule; null for an event rule.
    pub schedule: Option<String>,
    /// Next scheduled slot, UTC; null for event rules and disabled rules.
    pub next_run_at: Option<String>,
    pub filters: Json,
    pub prompt_template: String,
    pub provider_id: Option<i32>,
    pub tools: Json,
    pub auto_approve: Json,
    pub debounce_seconds: i32,
    pub cooldown_seconds: i32,
    pub max_runs_per_hour: i32,
    pub max_tokens_per_day: i64,
    pub created_by: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
