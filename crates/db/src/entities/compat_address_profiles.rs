use sea_orm::entity::prelude::*;

/// One quality profile of a compatibility address, ordered by `position`.
/// A quality profile belongs to at most one address.
#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "compat_address_profiles")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    pub address_id: i32,
    pub quality_profile_id: i32,
    pub position: i32,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
