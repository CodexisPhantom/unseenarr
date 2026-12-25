use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "episode_files")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    pub show_id: i32,
    pub relative_path: String,
    pub size: i64,
    pub quality_id: i32,
    pub release_group: Option<String>,
    pub scene_name: Option<String>,
    pub media_info: Option<Json>,
    pub languages: Option<Json>,
    /// Radarr indexer flags of the release the file came from. Null means
    /// the flags are unknown.
    pub indexer_flags: Option<Json>,
    /// The show profile this file is the managed file of. Null is unmanaged.
    pub show_profile_id: Option<i32>,
    pub added_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
