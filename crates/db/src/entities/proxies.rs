use std::fmt;

use sea_orm::entity::prelude::*;

use crate::secret::REDACTED;

#[derive(Clone, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "proxies")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    pub name: String,
    /// Encrypted (`v1:...`), never plain text.
    pub url: String,
    /// Requests to local addresses skip this proxy.
    pub bypass_local: bool,
    pub created_at: String,
}

// Manual `Debug`: the stored URL is a secret.
impl fmt::Debug for Model {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Model")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("url", &REDACTED)
            .field("bypass_local", &self.bypass_local)
            .field("created_at", &self.created_at)
            .finish()
    }
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
