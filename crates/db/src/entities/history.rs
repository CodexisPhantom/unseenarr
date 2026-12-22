use sea_orm::entity::prelude::*;

/// One activity entry, such as a release being sent to a download client
/// (docs/04-database.md).
#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "history")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    pub movie_id: Option<i32>,
    /// The show an episode event belongs to, when it has one.
    pub show_id: Option<i32>,
    /// The episode an event belongs to. A pack event names its first
    /// episode here; the payload keeps every covered episode.
    pub episode_id: Option<i32>,
    /// `movie` or `show`. Set when the row is written and kept when
    /// deleting the movie or show nulls the target columns.
    pub media_kind: String,
    pub event: String,
    pub data: String,
    pub created_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
