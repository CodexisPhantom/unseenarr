use std::fmt;

use sea_orm::entity::prelude::*;

use crate::secret::REDACTED;

#[derive(Clone, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "indexer_apps")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    pub kind: String,
    pub name: String,
    pub url: String,
    /// Encrypted (`v1:...`), never plain text.
    pub api_key: String,
    pub categories: Json,
    /// `off`, `add_remove` or `full`.
    pub sync_level: String,
    /// Encrypted (`v1:...`) API key the app uses to call this server's feeds.
    pub feed_api_key: String,
    /// The API key row that `feed_api_key` stands for.
    pub feed_api_key_id: Option<i32>,
    pub last_sync_at: Option<String>,
    pub last_sync_status: Option<String>,
    pub last_sync_error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

impl fmt::Debug for Model {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Model")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .field("name", &self.name)
            .field("url", &self.url)
            .field("api_key", &REDACTED)
            .field("categories", &self.categories)
            .field("sync_level", &self.sync_level)
            .field("feed_api_key", &REDACTED)
            .field("feed_api_key_id", &self.feed_api_key_id)
            .field("last_sync_at", &self.last_sync_at)
            .field("last_sync_status", &self.last_sync_status)
            .field("last_sync_error", &self.last_sync_error)
            .field("created_at", &self.created_at)
            .field("updated_at", &self.updated_at)
            .finish()
    }
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
