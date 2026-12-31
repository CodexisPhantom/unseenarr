use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "definition_errors")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    /// `custom` or `downloaded`.
    pub source: String,
    pub file: String,
    pub definition_id: Option<String>,
    pub message: String,
    pub created_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
