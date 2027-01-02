use sea_orm::entity::prelude::*;

/// One checked cross-seed target release (issue #746, docs/04-database.md).
/// A row is written before anything is sent to the client, so a restart
/// between the stopped add and the recheck leaves a recoverable record.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "cross_seeds")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    pub download_client_id: Option<i32>,
    pub source_download_id: Option<i32>,
    pub source_indexer_id: Option<i32>,
    pub target_indexer_id: Option<i32>,
    pub source_hash: String,
    pub source_release_title: String,
    pub target_indexer_name: String,
    pub target_guid: String,
    pub target_release_title: String,
    pub target_info_hash: Option<String>,
    pub target_save_path: Option<String>,
    /// `exact`, `renamed`, `partial` or `no match`, when the files were compared.
    pub match_kind: Option<String>,
    /// `adding`, `seeding`, `incomplete`, `rejected` or `failed`.
    pub state: String,
    pub reason: Option<String>,
    /// Seeding obligation of the target torrent, stored at add time.
    pub seed_obligation: Option<Json>,
    /// Seeding alert state of the target torrent (issue #739), as for a
    /// download row.
    pub seeding_alert: Option<String>,
    pub seeding_seen: bool,
    pub seeding_met: bool,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
