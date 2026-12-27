use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "quality_profiles")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    pub name: String,
    /// `movie` or `show`. A name is unique within one kind.
    pub media_kind: String,
    pub upgrade_allowed: bool,
    pub cutoff_quality_id: i32,
    pub items: Json,
    pub language: String,
    pub min_format_score: i32,
    pub cutoff_format_score: i32,
    pub min_upgrade_format_score: i32,
    /// Protocol preference of this profile (`none`, `prefer_usenet`,
    /// `prefer_torrent`, `only_usenet`, `only_torrent`), or `None` to
    /// inherit the global `scoring.protocol_preference` setting.
    pub protocol_preference: Option<String>,
    /// Size limits this profile sets per quality. `None` uses the shared
    /// `quality_definitions` rows for every quality.
    pub quality_sizes: Option<Json>,
    pub trash_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
