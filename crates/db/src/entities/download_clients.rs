use std::fmt;

use sea_orm::entity::prelude::*;

use crate::secret::REDACTED;

#[derive(Clone, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "download_clients")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    pub name: String,
    pub kind: String,
    pub url: String,
    pub username: Option<String>,
    /// Encrypted (`v1:...`), never plain text.
    pub password: Option<String>,
    /// Encrypted (`v1:...`), never plain text.
    pub api_key: Option<String>,
    pub category: String,
    pub remote_path: Option<String>,
    pub local_path: Option<String>,
    pub remove_completed: bool,
    /// 1 to 50. The lower number wins when several clients serve a movie.
    pub priority: i32,
    pub enabled: bool,
    /// Consecutive polls that could not reach the client.
    pub unreachable_polls: i32,
    pub created_at: String,
}

// Manual `Debug`: the derived one would print the stored password and API
// key (ADR 0011).
impl fmt::Debug for Model {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Model")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("url", &self.url)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| REDACTED))
            .field("api_key", &self.api_key.as_ref().map(|_| REDACTED))
            .field("category", &self.category)
            .field("remote_path", &self.remote_path)
            .field("local_path", &self.local_path)
            .field("remove_completed", &self.remove_completed)
            .field("priority", &self.priority)
            .field("enabled", &self.enabled)
            .field("unreachable_polls", &self.unreachable_polls)
            .field("created_at", &self.created_at)
            .finish()
    }
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
