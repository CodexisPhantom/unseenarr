use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "downloads")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    pub movie_id: Option<i32>,
    pub show_id: Option<i32>,
    pub movie_profile_id: Option<i32>,
    pub show_profile_id: Option<i32>,
    pub indexer_id: Option<i32>,
    pub download_client_id: Option<i32>,
    pub client_download_id: String,
    pub release_title: String,
    /// Radarr indexer flags of the grabbed release. Null on rows created
    /// before flags were stored, which means the flags are unknown.
    pub indexer_flags: Option<Json>,
    /// Seeding obligation stored by the grab (issue #738). Null for Usenet
    /// downloads and releases with no tracker or indexer minimums.
    pub seed_obligation: Option<Json>,
    /// The seeding alert last sent for this row (issue #739): null, or the
    /// notification event name (`seeding_stopped`, `seeding_disappeared`).
    /// Cleared when the torrent seeds again or meets its obligation.
    pub seeding_alert: Option<String>,
    /// True after a sweep saw the torrent in the download client, so a
    /// disappeared alert is only raised for a torrent that was seen before.
    pub seeding_seen: bool,
    /// True once the client reported every obligation of the row met, or
    /// Unseenarr removed the torrent itself.
    pub seeding_met: bool,
    pub quality_id: i32,
    pub custom_format_score: i32,
    pub size: i64,
    pub state: String,
    pub error: Option<String>,
    pub attempts: i32,
    pub grabbed_at: String,
    pub completed_at: Option<String>,
    pub imported_at: Option<String>,
    /// True when this row's grab added the client item after the category
    /// listing proved it absent, so older imported rows cannot own the
    /// current client item (docs/06-state-machines.md, "Blocklist").
    pub client_item_added: bool,
    /// The file or folder of the completed release, as the download client
    /// reported it. Imports read from here (docs/09-filesystem.md, "Import").
    pub content_path: Option<String>,
    /// Progress at the last poll, stored for restart recovery
    /// (docs/06-state-machines.md, "Restart").
    pub tracked_progress: f64,
    /// Unix epoch second of the last progress reset, or null before the
    /// first poll of a new row.
    pub last_progress_at: Option<i64>,
    /// Consecutive polls missing from the client.
    pub missing_polls: i32,
    /// Planned placements of an import, written before any file moves so a
    /// retry can finish the record after a stop or a failed write (issue
    /// #556).
    pub import_plan: Option<Json>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
