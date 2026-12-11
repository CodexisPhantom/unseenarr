use std::fmt;

use sea_orm::entity::prelude::*;

use crate::secret::REDACTED;

#[derive(Clone, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "notification_targets")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    pub name: String,
    pub kind: String,
    /// Encrypted (`v1:...`), never plain text. The URL can carry a token.
    pub url: String,
    pub events: Json,
    pub enabled: bool,
    pub created_at: String,
}

// Manual `Debug`: the derived one would print the stored URL, which can
// carry a secret token (ADR 0011).
impl fmt::Debug for Model {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Model")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("url", &REDACTED)
            .field("events", &self.events)
            .field("enabled", &self.enabled)
            .field("created_at", &self.created_at)
            .finish()
    }
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
