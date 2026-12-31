use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "definitions")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub definition_id: String,
    pub name: String,
    pub description: String,
    pub schema_version: i32,
    pub source: String,
    pub content: String,
    pub content_hash: String,
    pub source_commit: Option<String>,
    /// Definition ids the active content replaces, as a JSON array.
    pub replaces: Json,
    pub updated_at: String,
    /// `active`, `removed` or `replaced`.
    pub status: String,
    /// The definition that replaces this one, when `status` is `replaced`.
    pub replaced_by: Option<String>,
    pub previous_name: Option<String>,
    pub previous_description: Option<String>,
    pub previous_schema_version: Option<i32>,
    pub previous_source: Option<String>,
    pub previous_content: Option<String>,
    pub previous_content_hash: Option<String>,
    pub previous_source_commit: Option<String>,
    /// Definition ids the previous version replaces, as a JSON array.
    pub previous_replaces: Option<Json>,
    pub previous_updated_at: Option<String>,
    /// Content hash of the version a rollback left behind, ignored by a custom sync until the file changes.
    pub rolled_back_hash: Option<String>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
