use std::fmt;

use sea_orm::entity::prelude::*;

use crate::secret::REDACTED;

#[derive(Clone, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "import_sources")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    pub kind: String,
    pub name: String,
    pub url: String,
    /// Encrypted (`v1:...`), never plain text.
    pub api_key: String,
    pub target_quality_profile_id: Option<i32>,
    pub remote_path: Option<String>,
    pub local_path: Option<String>,
    pub position: i32,
    pub resources: Option<String>,
    pub import_quality_definitions: bool,
    pub last_import_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

// Manual `Debug`: the derived one would print the stored API key (ADR 0011).
impl fmt::Debug for Model {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Model")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .field("name", &self.name)
            .field("url", &self.url)
            .field("api_key", &REDACTED)
            .field("target_quality_profile_id", &self.target_quality_profile_id)
            .field("remote_path", &self.remote_path)
            .field("local_path", &self.local_path)
            .field("position", &self.position)
            .field("resources", &self.resources)
            .field(
                "import_quality_definitions",
                &self.import_quality_definitions,
            )
            .field("last_import_at", &self.last_import_at)
            .field("created_at", &self.created_at)
            .field("updated_at", &self.updated_at)
            .finish()
    }
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
