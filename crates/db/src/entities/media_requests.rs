use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "media_requests")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    pub target_kind: String,
    pub tmdb_id: Option<i32>,
    pub tvdb_id: Option<i32>,
    pub title: String,
    pub year: Option<i32>,
    pub library_id: i32,
    pub root_folder_id: Option<i32>,
    pub quality_profile_id: Option<i32>,
    pub quality_profile_name: Option<String>,
    pub message: Option<String>,
    pub requester_id: Option<String>,
    pub requester_name: String,
    pub state: String,
    pub deny_reason: Option<String>,
    pub failure_reason: Option<String>,
    pub movie_id: Option<i32>,
    pub show_id: Option<i32>,
    pub decided_by: Option<String>,
    pub decided_by_name: Option<String>,
    pub decided_at: Option<String>,
    pub expires_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
