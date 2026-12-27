use sea_orm::entity::prelude::*;

/// A named Radarr or Sonarr compatibility address, mounted at
/// `/radarr/<slug>/api/v3` or `/sonarr/<slug>/api/v3`.
#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "compat_addresses")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    /// `movie` for a Radarr address, `show` for a Sonarr address.
    pub media_kind: String,
    /// The URL path segment, lower case letters, digits and `-`.
    pub slug: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
