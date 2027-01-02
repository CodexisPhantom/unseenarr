//! Active downloads and release blocklist (docs/04-database.md,
//! docs/06-state-machines.md).

use std::collections::{BTreeMap, HashMap, HashSet};

use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, ConnectionTrait, DatabaseConnection,
    DatabaseTransaction, DbErr, EntityTrait, QueryFilter, QueryOrder, Set, SqlErr, Statement,
    TransactionTrait,
    sea_query::{Expr, Query},
};

use crate::entities::{
    blocklist, download_clients, download_episodes, downloads, indexers, movies, shows,
};
use unseenarr_core::download::{DownloadState, Tracking, transition};
use unseenarr_core::seed_obligation::SeedObligation;

/// Terminal download states that no longer belong in the active queue.
pub const FINAL_STATES: &[&str] = &["imported", "failed", "removed"];

/// Whether `state` is terminal and excluded from the active queue.
#[must_use]
pub fn is_final_state(state: &str) -> bool {
    FINAL_STATES.contains(&state)
}

/// Whether the client item of `owner_id` is still owned by another row in
/// `rows`. A non-final row belongs to a later grab. An imported row shares
/// the item unless `owner_id` recorded that its grab added the item after the
/// category listing proved it absent and the imported row is older history.
#[must_use]
pub fn client_item_shared(rows: &[downloads::Model], owner_id: i32) -> bool {
    let added_by_owner = rows
        .iter()
        .find(|row| row.id == owner_id)
        .is_some_and(|row| row.client_item_added);
    rows.iter().any(|other| {
        if other.id == owner_id {
            return false;
        }
        if !is_final_state(&other.state) {
            return true;
        }
        other.state == "imported" && !(added_by_owner && other.id < owner_id)
    })
}

/// The stored form of a client download id: qBittorrent info hashes are
/// lower case, SABnzbd ids keep their exact case.
#[must_use]
pub fn client_item_key(kind: &str, client_download_id: &str) -> String {
    if kind == "qbittorrent" {
        client_download_id.to_ascii_lowercase()
    } else {
        client_download_id.to_owned()
    }
}

async fn normalize_new_client_item(
    db: &impl ConnectionTrait,
    download_client_id: Option<i32>,
    client_download_id: String,
) -> Result<String, DbErr> {
    let Some(client_id) = download_client_id else {
        return Ok(client_download_id);
    };
    let Some(client) = download_clients::Entity::find_by_id(client_id)
        .one(db)
        .await?
    else {
        return Ok(client_download_id);
    };
    Ok(client_item_key(&client.kind, &client_download_id))
}
/// Whether a movie profile already has a download outside the final states,
/// which a new grab would duplicate (docs/06-state-machines.md).
pub async fn has_active_for_profile(
    db: &DatabaseConnection,
    movie_profile_id: i32,
) -> Result<bool, DbErr> {
    Ok(downloads::Entity::find()
        .filter(downloads::Column::MovieProfileId.eq(movie_profile_id))
        .filter(downloads::Column::State.is_not_in(FINAL_STATES.iter().copied()))
        .one(db)
        .await?
        .is_some())
}

/// Whether any of `episode_ids` is already covered by an active download,
/// which a new TV grab would duplicate (docs/06-state-machines.md, "TV").
pub async fn has_active_for_episodes(
    db: &DatabaseConnection,
    episode_ids: &[i32],
) -> Result<bool, DbErr> {
    if episode_ids.is_empty() {
        return Ok(false);
    }
    let links = download_episodes::Entity::find()
        .filter(download_episodes::Column::EpisodeId.is_in(episode_ids.iter().copied()))
        .all(db)
        .await?;
    if links.is_empty() {
        return Ok(false);
    }
    let download_ids: Vec<i32> = links.iter().map(|link| link.download_id).collect();
    Ok(downloads::Entity::find()
        .filter(downloads::Column::Id.is_in(download_ids))
        .filter(downloads::Column::State.is_not_in(FINAL_STATES.iter().copied()))
        .one(db)
        .await?
        .is_some())
}

/// Downloads per state, every [`DownloadState`] present even at zero. The
/// metrics scrape derives the per-state breakdown and the in-progress
/// queue depth from this (docs/13-deployment.md, "Metrics").
pub async fn state_counts(db: &DatabaseConnection) -> Result<BTreeMap<String, u64>, DbErr> {
    use DownloadState as S;
    const STATES: [DownloadState; 9] = [
        S::Queued,
        S::Downloading,
        S::Paused,
        S::Completed,
        S::Importing,
        S::ImportFailed,
        S::Imported,
        S::Failed,
        S::Removed,
    ];
    let mut counts: BTreeMap<String, u64> = STATES
        .into_iter()
        .map(|state| (state.as_str().to_owned(), 0))
        .collect();
    // One grouped query instead of one COUNT per state keeps a scrape to a
    // single read and gives a consistent snapshot.
    let rows = db
        .query_all_raw(Statement::from_string(
            db.get_database_backend(),
            "SELECT state, COUNT(*) AS count FROM downloads GROUP BY state".to_owned(),
        ))
        .await?;
    for row in rows {
        let state: String = row.try_get("", "state")?;
        let count: i64 = row.try_get("", "count")?;
        if let Some(slot) = counts.get_mut(&state) {
            *slot = u64::try_from(count).unwrap_or(0);
        }
    }
    Ok(counts)
}

/// An active download row enriched with its title/year, root folder and
/// client name. Exactly one of `movie_id` and `show_id` is set; a show
/// download carries the episodes it covers in `episode_ids` (one for a
/// single episode, many for a pack).
#[derive(Debug, Clone, PartialEq)]
pub struct QueuedDownload {
    pub download: downloads::Model,
    pub movie_id: Option<i32>,
    pub show_id: Option<i32>,
    pub title: String,
    pub year: i32,
    pub root_folder_id: i32,
    pub episode_ids: Vec<i32>,
    pub client: Option<download_clients::Model>,
}

/// Values to insert a new download row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewDownload {
    pub movie_id: i32,
    pub movie_profile_id: Option<i32>,
    pub indexer_id: Option<i32>,
    pub download_client_id: Option<i32>,
    pub client_download_id: String,
    pub release_title: String,
    pub quality_id: i32,
    pub custom_format_score: i32,
    pub size: i64,
    pub state: String,
}

fn flags_json(indexer_flags: &[i32]) -> serde_json::Value {
    serde_json::json!(indexer_flags)
}

fn obligation_json(obligation: &SeedObligation) -> Option<serde_json::Value> {
    serde_json::to_value(obligation).ok()
}

/// The seeding obligation stored with a download row.
#[derive(Debug, Clone, PartialEq)]
pub enum StoredSeedObligation {
    /// The column is null: the download has no obligation.
    None,
    /// The column holds a valid obligation.
    Present(SeedObligation),
    /// The column is non-null but cannot be decoded into a usable obligation.
    Unreadable(String),
}

impl StoredSeedObligation {
    /// The obligation when the stored value is valid.
    #[must_use]
    pub fn obligation(&self) -> Option<SeedObligation> {
        match self {
            Self::Present(obligation) => Some(*obligation),
            Self::None | Self::Unreadable(_) => None,
        }
    }
}

/// Decodes the seeding obligation stored with a download row. A non-null
/// value that cannot be decoded is reported as
/// [`StoredSeedObligation::Unreadable`] so callers fail closed instead of
/// treating it as no obligation.
#[must_use]
pub fn stored_seed_obligation(row: &downloads::Model) -> StoredSeedObligation {
    let Some(value) = row.seed_obligation.as_ref() else {
        return StoredSeedObligation::None;
    };
    let obligation = match serde_json::from_value::<SeedObligation>(value.clone()) {
        Ok(obligation) => obligation,
        Err(error) => return StoredSeedObligation::Unreadable(error.to_string()),
    };
    if obligation
        .minimum_ratio
        .is_some_and(|ratio| !ratio.is_finite() || ratio < 0.0)
        || obligation
            .minimum_seed_time_seconds
            .is_some_and(|seconds| seconds < 0)
        || (obligation.minimum_ratio.is_none() && obligation.minimum_seed_time_seconds.is_none())
    {
        return StoredSeedObligation::Unreadable(
            "stored obligation has no valid minimum".to_owned(),
        );
    }
    StoredSeedObligation::Present(obligation)
}

/// Inserts a new download row and returns it. Its indexer flags are unknown.
pub async fn create(db: &DatabaseConnection, new: NewDownload) -> Result<downloads::Model, DbErr> {
    create_with_flags(db, new, false, None, None).await
}

/// Inserts a new download row with the indexer flags of its release.
pub async fn create_with_indexer_flags(
    db: &DatabaseConnection,
    new: NewDownload,
    indexer_flags: &[i32],
) -> Result<downloads::Model, DbErr> {
    create_with_flags(db, new, false, Some(indexer_flags), None).await
}

/// Inserts a new download row that records whether its grab added the client
/// item after the category listing proved it absent.
pub async fn create_with_client_item_added(
    db: &DatabaseConnection,
    new: NewDownload,
    client_item_added: bool,
) -> Result<downloads::Model, DbErr> {
    create_with_flags(db, new, client_item_added, None, None).await
}

/// [`create_with_client_item_added`] with the indexer flags of the release.
pub async fn create_with_client_item_added_and_flags(
    db: &DatabaseConnection,
    new: NewDownload,
    client_item_added: bool,
    indexer_flags: &[i32],
) -> Result<downloads::Model, DbErr> {
    create_with_flags(db, new, client_item_added, Some(indexer_flags), None).await
}

/// Inserts a download row with the seed obligation stored by its grab.
pub async fn create_with_client_item_added_flags_and_obligation(
    db: &DatabaseConnection,
    new: NewDownload,
    client_item_added: bool,
    indexer_flags: &[i32],
    seed_obligation: Option<&SeedObligation>,
) -> Result<downloads::Model, DbErr> {
    create_with_flags(
        db,
        new,
        client_item_added,
        Some(indexer_flags),
        seed_obligation,
    )
    .await
}

async fn create_with_flags(
    db: &DatabaseConnection,
    new: NewDownload,
    client_item_added: bool,
    indexer_flags: Option<&[i32]>,
    seed_obligation: Option<&SeedObligation>,
) -> Result<downloads::Model, DbErr> {
    let client_download_id =
        normalize_new_client_item(db, new.download_client_id, new.client_download_id).await?;
    downloads::ActiveModel {
        movie_id: Set(Some(new.movie_id)),
        show_id: Set(None),
        movie_profile_id: Set(new.movie_profile_id),
        show_profile_id: Set(None),
        indexer_id: Set(new.indexer_id),
        download_client_id: Set(new.download_client_id),
        client_download_id: Set(client_download_id),
        release_title: Set(new.release_title),
        indexer_flags: Set(indexer_flags.map(flags_json)),
        seed_obligation: Set(seed_obligation.and_then(obligation_json)),
        quality_id: Set(new.quality_id),
        custom_format_score: Set(new.custom_format_score),
        size: Set(new.size),
        state: Set(new.state),
        error: Set(None),
        attempts: Set(0),
        grabbed_at: Set(crate::now()),
        completed_at: Set(None),
        imported_at: Set(None),
        client_item_added: Set(client_item_added),
        ..Default::default()
    }
    .insert(db)
    .await
}

/// Whether a show profile already has a download outside the final states
/// that covers one of `episode_ids`, which a new grab for that profile
/// would duplicate (docs/06-state-machines.md, "TV"). A download with no
/// show profile also overlaps, because a new pack would cover its episodes.
pub async fn has_active_for_show_profile(
    db: &DatabaseConnection,
    show_profile_id: i32,
    episode_ids: &[i32],
) -> Result<bool, DbErr> {
    if episode_ids.is_empty() {
        return Ok(false);
    }
    Ok(downloads::Entity::find()
        .filter(
            Condition::any()
                .add(downloads::Column::ShowProfileId.eq(show_profile_id))
                .add(downloads::Column::ShowProfileId.is_null()),
        )
        .filter(downloads::Column::State.is_not_in(FINAL_STATES.iter().copied()))
        .filter(
            downloads::Column::Id.in_subquery(
                Query::select()
                    .column(download_episodes::Column::DownloadId)
                    .from(download_episodes::Entity)
                    .and_where(
                        download_episodes::Column::EpisodeId.is_in(episode_ids.iter().copied()),
                    )
                    .to_owned(),
            ),
        )
        .one(db)
        .await?
        .is_some())
}

/// Values to insert a new show download row with its episode links.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewShowDownload {
    pub show_id: i32,
    /// The show profile the download targets, or `None` when the grab named
    /// no profile of the show.
    pub show_profile_id: Option<i32>,
    pub episode_ids: Vec<i32>,
    pub indexer_id: Option<i32>,
    pub download_client_id: Option<i32>,
    pub client_download_id: String,
    pub release_title: String,
    pub quality_id: i32,
    pub custom_format_score: i32,
    pub size: i64,
    pub state: String,
}

/// Inserts a show download and its `download_episodes` links in one
/// transaction, so a pack never lands half-linked. Its indexer flags are
/// unknown.
pub async fn create_for_show(
    db: &DatabaseConnection,
    new: NewShowDownload,
) -> Result<downloads::Model, DbErr> {
    create_for_show_with_flags(db, new, false, None, None).await
}

/// Inserts a show download with the indexer flags of its release.
pub async fn create_for_show_with_indexer_flags(
    db: &DatabaseConnection,
    new: NewShowDownload,
    indexer_flags: &[i32],
) -> Result<downloads::Model, DbErr> {
    create_for_show_with_flags(db, new, false, Some(indexer_flags), None).await
}

/// Inserts a show download and its episode links, recording whether its grab
/// added the client item after the category listing proved it absent.
pub async fn create_for_show_with_client_item_added(
    db: &DatabaseConnection,
    new: NewShowDownload,
    client_item_added: bool,
) -> Result<downloads::Model, DbErr> {
    create_for_show_with_flags(db, new, client_item_added, None, None).await
}

/// [`create_for_show_with_client_item_added`] with the indexer flags of the
/// release.
pub async fn create_for_show_with_client_item_added_and_flags(
    db: &DatabaseConnection,
    new: NewShowDownload,
    client_item_added: bool,
    indexer_flags: &[i32],
) -> Result<downloads::Model, DbErr> {
    create_for_show_with_flags(db, new, client_item_added, Some(indexer_flags), None).await
}

/// Inserts a show download with the seed obligation stored by its grab.
pub async fn create_for_show_with_client_item_added_flags_and_obligation(
    db: &DatabaseConnection,
    new: NewShowDownload,
    client_item_added: bool,
    indexer_flags: &[i32],
    seed_obligation: Option<&SeedObligation>,
) -> Result<downloads::Model, DbErr> {
    create_for_show_with_flags(
        db,
        new,
        client_item_added,
        Some(indexer_flags),
        seed_obligation,
    )
    .await
}

async fn create_for_show_with_flags(
    db: &DatabaseConnection,
    new: NewShowDownload,
    client_item_added: bool,
    indexer_flags: Option<&[i32]>,
    seed_obligation: Option<&SeedObligation>,
) -> Result<downloads::Model, DbErr> {
    let client_download_id =
        normalize_new_client_item(db, new.download_client_id, new.client_download_id).await?;
    let txn = db.begin().await?;
    let inserted = downloads::ActiveModel {
        movie_id: Set(None),
        show_id: Set(Some(new.show_id)),
        movie_profile_id: Set(None),
        show_profile_id: Set(new.show_profile_id),
        indexer_id: Set(new.indexer_id),
        download_client_id: Set(new.download_client_id),
        client_download_id: Set(client_download_id),
        release_title: Set(new.release_title),
        indexer_flags: Set(indexer_flags.map(flags_json)),
        seed_obligation: Set(seed_obligation.and_then(obligation_json)),
        quality_id: Set(new.quality_id),
        custom_format_score: Set(new.custom_format_score),
        size: Set(new.size),
        state: Set(new.state),
        error: Set(None),
        attempts: Set(0),
        grabbed_at: Set(crate::now()),
        completed_at: Set(None),
        imported_at: Set(None),
        client_item_added: Set(client_item_added),
        ..Default::default()
    }
    .insert(&txn)
    .await?;
    let mut seen = std::collections::HashSet::new();
    for episode_id in new.episode_ids {
        if seen.insert(episode_id) {
            download_episodes::ActiveModel {
                download_id: Set(inserted.id),
                episode_id: Set(episode_id),
            }
            .insert(&txn)
            .await?;
        }
    }
    txn.commit().await?;
    Ok(inserted)
}

/// Loads one download by id.
pub async fn find(db: &DatabaseConnection, id: i32) -> Result<Option<downloads::Model>, DbErr> {
    downloads::Entity::find_by_id(id).one(db).await
}

/// Every download row of one client that references `client_download_id`,
/// final rows included, newest first. A client item can have history rows in
/// final states and at most one active row (docs/04-database.md). The id is
/// compared in the client's stored form: lower case for qBittorrent hashes,
/// exact for SABnzbd ids.
pub async fn list_for_client_item(
    db: &DatabaseConnection,
    download_client_id: i32,
    client_download_id: &str,
) -> Result<Vec<downloads::Model>, DbErr> {
    let key = match download_clients::Entity::find_by_id(download_client_id)
        .one(db)
        .await?
    {
        Some(client) => client_item_key(&client.kind, client_download_id),
        None => client_download_id.to_owned(),
    };
    downloads::Entity::find()
        .filter(downloads::Column::DownloadClientId.eq(download_client_id))
        .filter(downloads::Column::ClientDownloadId.eq(key))
        .order_by_desc(downloads::Column::Id)
        .all(db)
        .await
}

/// Every download row of one client that references any of
/// `client_download_ids`, final rows included. Used to re-check active rows
/// and seeding obligations under the per-client lock before deleting items.
pub async fn list_for_client_items(
    db: &DatabaseConnection,
    download_client_id: i32,
    client_download_ids: &[String],
) -> Result<Vec<downloads::Model>, DbErr> {
    if client_download_ids.is_empty() {
        return Ok(Vec::new());
    }
    downloads::Entity::find()
        .filter(downloads::Column::DownloadClientId.eq(download_client_id))
        .filter(downloads::Column::ClientDownloadId.is_in(client_download_ids.iter().cloned()))
        .all(db)
        .await
}

/// Non-final downloads of one client, oldest first. Used by the delete
/// check for its 409 detail and to re-check ownership of the client's items
/// under the per-client lock.
pub async fn list_active_for_client(
    db: &impl ConnectionTrait,
    download_client_id: i32,
) -> Result<Vec<downloads::Model>, DbErr> {
    list_active_for(db, downloads::Column::DownloadClientId, download_client_id).await
}

/// Loads the downloads with one of `ids`, in no particular order. Ids with
/// no row are skipped; an empty list loads nothing. One query however
/// many ids, so a page of history rows enriches its downloads in bulk
/// instead of one query per row.
pub async fn find_by_ids(
    db: &DatabaseConnection,
    ids: &[i32],
) -> Result<Vec<downloads::Model>, DbErr> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    downloads::Entity::find()
        .filter(downloads::Column::Id.is_in(ids.iter().copied()))
        .all(db)
        .await
}

async fn list_active_for(
    db: &impl ConnectionTrait,
    column: downloads::Column,
    id: i32,
) -> Result<Vec<downloads::Model>, DbErr> {
    downloads::Entity::find()
        .filter(column.eq(id))
        .filter(downloads::Column::State.is_not_in(FINAL_STATES.iter().copied()))
        .order_by_asc(downloads::Column::Id)
        .all(db)
        .await
}

/// Non-final downloads of a movie, oldest first.
pub async fn list_active_for_movie(
    db: &impl ConnectionTrait,
    movie_id: i32,
) -> Result<Vec<downloads::Model>, DbErr> {
    list_active_for(db, downloads::Column::MovieId, movie_id).await
}

/// Non-final downloads of a movie profile, oldest first.
pub async fn list_active_for_movie_profile(
    db: &impl ConnectionTrait,
    movie_profile_id: i32,
) -> Result<Vec<downloads::Model>, DbErr> {
    list_active_for(db, downloads::Column::MovieProfileId, movie_profile_id).await
}

/// Non-final downloads of a show profile, oldest first.
pub async fn list_active_for_show_profile(
    db: &impl ConnectionTrait,
    show_profile_id: i32,
) -> Result<Vec<downloads::Model>, DbErr> {
    list_active_for(db, downloads::Column::ShowProfileId, show_profile_id).await
}

/// Non-final downloads of a show, oldest first.
pub async fn list_active_for_show(
    db: &impl ConnectionTrait,
    show_id: i32,
) -> Result<Vec<downloads::Model>, DbErr> {
    list_active_for(db, downloads::Column::ShowId, show_id).await
}

/// Every non-final download, newest grabbed first, with its movie or show
/// and client.
pub async fn list_active(db: &DatabaseConnection) -> Result<Vec<QueuedDownload>, DbErr> {
    let rows = downloads::Entity::find()
        .filter(downloads::Column::State.is_not_in(FINAL_STATES.iter().copied()))
        .order_by_desc(downloads::Column::GrabbedAt)
        .order_by_desc(downloads::Column::Id)
        .all(db)
        .await?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }

    let movie_ids: Vec<i32> = rows.iter().filter_map(|row| row.movie_id).collect();
    let movie_map: HashMap<i32, movies::Model> = if movie_ids.is_empty() {
        HashMap::new()
    } else {
        movies::Entity::find()
            .filter(movies::Column::Id.is_in(movie_ids))
            .all(db)
            .await?
            .into_iter()
            .map(|movie| (movie.id, movie))
            .collect()
    };
    let show_ids: Vec<i32> = rows.iter().filter_map(|row| row.show_id).collect();
    let show_map: HashMap<i32, shows::Model> = if show_ids.is_empty() {
        HashMap::new()
    } else {
        shows::Entity::find()
            .filter(shows::Column::Id.is_in(show_ids))
            .all(db)
            .await?
            .into_iter()
            .map(|show| (show.id, show))
            .collect()
    };

    let download_ids: Vec<i32> = rows.iter().map(|row| row.id).collect();
    let mut episodes_by_download: HashMap<i32, Vec<i32>> = HashMap::new();
    for link in download_episodes::Entity::find()
        .filter(download_episodes::Column::DownloadId.is_in(download_ids))
        .order_by_asc(download_episodes::Column::EpisodeId)
        .all(db)
        .await?
    {
        episodes_by_download
            .entry(link.download_id)
            .or_default()
            .push(link.episode_id);
    }

    let client_ids: Vec<i32> = rows
        .iter()
        .filter_map(|row| row.download_client_id)
        .collect();
    let client_map: HashMap<i32, download_clients::Model> = if client_ids.is_empty() {
        HashMap::new()
    } else {
        download_clients::Entity::find()
            .filter(download_clients::Column::Id.is_in(client_ids))
            .all(db)
            .await?
            .into_iter()
            .map(|client| (client.id, client))
            .collect()
    };

    Ok(rows
        .into_iter()
        .filter_map(|download| {
            let client = download
                .download_client_id
                .and_then(|id| client_map.get(&id).cloned());
            let episode_ids = episodes_by_download
                .remove(&download.id)
                .unwrap_or_default();
            if let Some(movie_id) = download.movie_id {
                let movie = movie_map.get(&movie_id)?;
                return Some(QueuedDownload {
                    movie_id: Some(movie.id),
                    show_id: None,
                    title: movie.title.clone(),
                    year: movie.year,
                    root_folder_id: movie.root_folder_id,
                    episode_ids,
                    client,
                    download,
                });
            }
            let show = show_map.get(&download.show_id?)?;
            Some(QueuedDownload {
                movie_id: None,
                show_id: Some(show.id),
                title: show.title.clone(),
                year: show.year,
                root_folder_id: show.root_folder_id,
                episode_ids,
                client,
                download,
            })
        })
        .collect())
}

/// An imported download with its client, if the client row still exists.
#[derive(Debug, Clone, PartialEq)]
pub struct ImportedDownload {
    pub download: downloads::Model,
    pub client: Option<download_clients::Model>,
}

/// Every imported download of the given clients, oldest first. TV downloads
/// are included: there is no movie filter. The client is `None` when its row
/// is gone. An empty client list loads nothing, so a caller that only cares
/// about some clients (the completed-torrent sweep) never reads the whole
/// imported history of every client ever configured.
pub async fn list_imported_for_clients(
    db: &DatabaseConnection,
    client_ids: &[i32],
) -> Result<Vec<ImportedDownload>, DbErr> {
    if client_ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows = downloads::Entity::find()
        .filter(downloads::Column::State.eq("imported"))
        .filter(downloads::Column::DownloadClientId.is_in(client_ids.iter().copied()))
        .order_by_asc(downloads::Column::Id)
        .all(db)
        .await?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let client_map: HashMap<i32, download_clients::Model> = download_clients::Entity::find()
        .filter(download_clients::Column::Id.is_in(client_ids.iter().copied()))
        .all(db)
        .await?
        .into_iter()
        .map(|client| (client.id, client))
        .collect();
    let item_key = |row: &downloads::Model| {
        let key = match row
            .download_client_id
            .and_then(|id| client_map.get(&id))
            .map(|client| client.kind.as_str())
        {
            Some(kind) => client_item_key(kind, &row.client_download_id),
            None => row.client_download_id.clone(),
        };
        (row.download_client_id, key)
    };
    // A later grab of the same hash owns the client item until it reaches a
    // final state, so its history rows must not offer it for removal.
    let in_use: HashSet<(Option<i32>, String)> = downloads::Entity::find()
        .filter(downloads::Column::State.is_not_in(FINAL_STATES.iter().copied()))
        .filter(downloads::Column::DownloadClientId.is_in(client_ids.iter().copied()))
        .all(db)
        .await?
        .iter()
        .map(item_key)
        .collect();
    let rows: Vec<downloads::Model> = rows
        .into_iter()
        .filter(|row| !in_use.contains(&item_key(row)))
        .collect();
    Ok(rows
        .into_iter()
        .map(|download| {
            let client = download
                .download_client_id
                .and_then(|id| client_map.get(&id).cloned());
            ImportedDownload { download, client }
        })
        .collect())
}

/// An imported download that still has a seeding obligation, with its target
/// and indexer name, for the seeding page and the seeding-alert sweep.
#[derive(Debug, Clone, PartialEq)]
pub struct SeedingDownload {
    pub download: downloads::Model,
    pub client: download_clients::Model,
    pub movie_id: Option<i32>,
    pub show_id: Option<i32>,
    pub title: String,
    pub year: i32,
    pub root_folder_id: i32,
    pub indexer_name: Option<String>,
    /// True for a cross-seeded target whose row lives in `cross_seeds`.
    pub cross_seed: bool,
    /// The source download row this torrent belongs to (itself for a source
    /// download, or the source of a cross-seeded target).
    pub source_download_id: Option<i32>,
    /// Hash grouping related torrents: the source torrent hash for both a
    /// source download and its cross-seeded targets.
    pub source_hash: String,
}

/// Every imported download with a stored seeding obligation for the given
/// clients, oldest first. A client item owned by an active row is left out,
/// as for [`list_imported_for_clients`], so a later grab is not shown twice.
pub async fn list_seeding_for_clients(
    db: &DatabaseConnection,
    client_ids: &[i32],
) -> Result<Vec<SeedingDownload>, DbErr> {
    if client_ids.is_empty() {
        return Ok(Vec::new());
    }
    let client_map: HashMap<i32, download_clients::Model> = download_clients::Entity::find()
        .filter(download_clients::Column::Id.is_in(client_ids.iter().copied()))
        .all(db)
        .await?
        .into_iter()
        .map(|client| (client.id, client))
        .collect();
    let rows = downloads::Entity::find()
        .filter(downloads::Column::State.eq("imported"))
        .filter(downloads::Column::DownloadClientId.is_in(client_ids.iter().copied()))
        .filter(downloads::Column::SeedObligation.is_not_null())
        .order_by_asc(downloads::Column::Id)
        .all(db)
        .await?;
    if rows.is_empty() {
        return crate::cross_seeds::list_seeding_for_clients(db, client_ids).await;
    }
    let item_key = |row: &downloads::Model| {
        let key = match row
            .download_client_id
            .and_then(|id| client_map.get(&id))
            .map(|client| client.kind.as_str())
        {
            Some(kind) => client_item_key(kind, &row.client_download_id),
            None => row.client_download_id.clone(),
        };
        (row.download_client_id, key)
    };
    let in_use: HashSet<(Option<i32>, String)> = downloads::Entity::find()
        .filter(downloads::Column::State.is_not_in(FINAL_STATES.iter().copied()))
        .filter(downloads::Column::DownloadClientId.is_in(client_ids.iter().copied()))
        .all(db)
        .await?
        .iter()
        .map(item_key)
        .collect();
    let rows: Vec<downloads::Model> = rows
        .into_iter()
        .filter(|row| !in_use.contains(&item_key(row)))
        .collect();
    if rows.is_empty() {
        return crate::cross_seeds::list_seeding_for_clients(db, client_ids).await;
    }

    let movie_ids: Vec<i32> = rows.iter().filter_map(|row| row.movie_id).collect();
    let movie_map: HashMap<i32, movies::Model> = if movie_ids.is_empty() {
        HashMap::new()
    } else {
        movies::Entity::find()
            .filter(movies::Column::Id.is_in(movie_ids))
            .all(db)
            .await?
            .into_iter()
            .map(|movie| (movie.id, movie))
            .collect()
    };
    let show_ids: Vec<i32> = rows.iter().filter_map(|row| row.show_id).collect();
    let show_map: HashMap<i32, shows::Model> = if show_ids.is_empty() {
        HashMap::new()
    } else {
        shows::Entity::find()
            .filter(shows::Column::Id.is_in(show_ids))
            .all(db)
            .await?
            .into_iter()
            .map(|show| (show.id, show))
            .collect()
    };
    let indexer_ids: Vec<i32> = rows.iter().filter_map(|row| row.indexer_id).collect();
    let indexer_map: HashMap<i32, String> = if indexer_ids.is_empty() {
        HashMap::new()
    } else {
        indexers::Entity::find()
            .filter(indexers::Column::Id.is_in(indexer_ids))
            .all(db)
            .await?
            .into_iter()
            .map(|indexer| (indexer.id, indexer.name))
            .collect()
    };

    Ok(rows
        .into_iter()
        .filter_map(|download| {
            let client = download
                .download_client_id
                .and_then(|id| client_map.get(&id).cloned())?;
            let indexer_name = download
                .indexer_id
                .and_then(|id| indexer_map.get(&id).cloned());
            let source_download_id = Some(download.id);
            let source_hash = download.client_download_id.to_ascii_lowercase();
            if let Some(movie_id) = download.movie_id {
                let movie = movie_map.get(&movie_id)?;
                return Some(SeedingDownload {
                    download,
                    client,
                    movie_id: Some(movie.id),
                    show_id: None,
                    title: movie.title.clone(),
                    year: movie.year,
                    root_folder_id: movie.root_folder_id,
                    indexer_name,
                    cross_seed: false,
                    source_download_id,
                    source_hash,
                });
            }
            let show = show_map.get(&download.show_id?)?;
            Some(SeedingDownload {
                download,
                client,
                movie_id: None,
                show_id: Some(show.id),
                title: show.title.clone(),
                year: show.year,
                root_folder_id: show.root_folder_id,
                indexer_name,
                cross_seed: false,
                source_download_id,
                source_hash,
            })
        })
        .chain(crate::cross_seeds::list_seeding_for_clients(db, client_ids).await?)
        .collect())
}

/// Stores the seeding alert last sent for these download rows, or clears it.
pub async fn set_seeding_alert(
    db: &DatabaseConnection,
    ids: &[i32],
    alert: Option<&str>,
) -> Result<(), DbErr> {
    if ids.is_empty() {
        return Ok(());
    }
    downloads::Entity::update_many()
        .col_expr(
            downloads::Column::SeedingAlert,
            Expr::value(alert.map(str::to_owned)),
        )
        .filter(downloads::Column::Id.is_in(ids.iter().copied()))
        .exec(db)
        .await?;
    Ok(())
}

/// Records that a sweep saw the torrent of these rows in the download client.
pub async fn mark_seeding_seen(db: &DatabaseConnection, ids: &[i32]) -> Result<(), DbErr> {
    if ids.is_empty() {
        return Ok(());
    }
    downloads::Entity::update_many()
        .col_expr(downloads::Column::SeedingSeen, Expr::value(true))
        .filter(downloads::Column::Id.is_in(ids.iter().copied()))
        .exec(db)
        .await?;
    Ok(())
}

/// Records that the client reported every obligation of these rows met.
pub async fn mark_seeding_met(db: &DatabaseConnection, ids: &[i32]) -> Result<(), DbErr> {
    if ids.is_empty() {
        return Ok(());
    }
    downloads::Entity::update_many()
        .col_expr(downloads::Column::SeedingSeen, Expr::value(true))
        .col_expr(downloads::Column::SeedingMet, Expr::value(true))
        .filter(downloads::Column::Id.is_in(ids.iter().copied()))
        .exec(db)
        .await?;
    Ok(())
}

/// The alert state of one seeding row, saved before a close so a failed
/// client delete can restore it.
#[derive(Debug, Clone, PartialEq)]
pub struct SeedingRowState {
    pub id: i32,
    pub seen: bool,
    pub met: bool,
    pub alert: Option<String>,
}

/// The seeding rows of one client item, with their current alert state.
pub async fn seeding_rows_for_client_item(
    db: &DatabaseConnection,
    client_id: i32,
    kind: &str,
    client_download_id: &str,
) -> Result<Vec<SeedingRowState>, DbErr> {
    let key = client_item_key(kind, client_download_id);
    Ok(downloads::Entity::find()
        .filter(downloads::Column::DownloadClientId.eq(client_id))
        .filter(downloads::Column::ClientDownloadId.eq(key))
        .filter(downloads::Column::SeedObligation.is_not_null())
        .all(db)
        .await?
        .into_iter()
        .map(|row| SeedingRowState {
            id: row.id,
            seen: row.seeding_seen,
            met: row.seeding_met,
            alert: row.seeding_alert,
        })
        .collect())
}

/// Restores seeding rows to their state from before a failed client delete.
pub async fn restore_seeding_rows(
    db: &DatabaseConnection,
    rows: &[SeedingRowState],
) -> Result<(), DbErr> {
    let txn = crate::begin_immediate(db).await?;
    for row in rows {
        downloads::Entity::update_many()
            .col_expr(downloads::Column::SeedingSeen, Expr::value(row.seen))
            .col_expr(downloads::Column::SeedingMet, Expr::value(row.met))
            .col_expr(
                downloads::Column::SeedingAlert,
                Expr::value(row.alert.clone()),
            )
            .filter(downloads::Column::Id.eq(row.id))
            .exec(&txn)
            .await?;
    }
    txn.commit().await?;
    Ok(())
}

/// Closes every seeding row for a client item before Unseenarr removes that
/// item from the client, so the removal can never raise a seeding alert.
pub async fn close_seeding_for_client_item(
    db: &DatabaseConnection,
    client_id: i32,
    kind: &str,
    client_download_id: &str,
) -> Result<(), DbErr> {
    let key = client_item_key(kind, client_download_id);
    downloads::Entity::update_many()
        .col_expr(downloads::Column::SeedingSeen, Expr::value(true))
        .col_expr(downloads::Column::SeedingMet, Expr::value(true))
        .col_expr(
            downloads::Column::SeedingAlert,
            Expr::value(Option::<String>::None),
        )
        .filter(downloads::Column::DownloadClientId.eq(client_id))
        .filter(downloads::Column::ClientDownloadId.eq(key))
        .filter(downloads::Column::SeedObligation.is_not_null())
        .exec(db)
        .await?;
    Ok(())
}

/// Points a download at another movie and one of its profiles. The caller
/// decides when a download may be reassigned. `show_id` is cleared so the
/// one-of movie/show constraint still holds.
pub async fn set_movie(
    db: &DatabaseConnection,
    id: i32,
    movie_id: i32,
    movie_profile_id: i32,
) -> Result<Option<downloads::Model>, DbErr> {
    let changed = downloads::Entity::update_many()
        .col_expr(downloads::Column::MovieId, Expr::value(Some(movie_id)))
        .col_expr(downloads::Column::ShowId, Expr::value(Option::<i32>::None))
        .col_expr(
            downloads::Column::MovieProfileId,
            Expr::value(Some(movie_profile_id)),
        )
        .filter(downloads::Column::Id.eq(id))
        .exec(db)
        .await?;
    if changed.rows_affected == 0 {
        return Ok(None);
    }
    find(db, id).await
}

/// Points a download at another show and one of its profiles, replacing the
/// episodes it targets. `movie_id` is cleared so the one-of movie/show
/// constraint still holds. The episode links change in the same transaction.
pub async fn set_show(
    db: &DatabaseConnection,
    id: i32,
    show_id: i32,
    show_profile_id: i32,
    episode_ids: &[i32],
) -> Result<Option<downloads::Model>, DbErr> {
    let txn = crate::begin_immediate(db).await?;
    if downloads::Entity::find_by_id(id).one(&txn).await?.is_none() {
        txn.rollback().await?;
        return Ok(None);
    }
    downloads::Entity::update_many()
        .col_expr(downloads::Column::MovieId, Expr::value(Option::<i32>::None))
        .col_expr(
            downloads::Column::MovieProfileId,
            Expr::value(Option::<i32>::None),
        )
        .col_expr(downloads::Column::ShowId, Expr::value(Some(show_id)))
        .col_expr(
            downloads::Column::ShowProfileId,
            Expr::value(Some(show_profile_id)),
        )
        .filter(downloads::Column::Id.eq(id))
        .exec(&txn)
        .await?;
    download_episodes::Entity::delete_many()
        .filter(download_episodes::Column::DownloadId.eq(id))
        .exec(&txn)
        .await?;
    let mut seen = HashSet::new();
    for episode_id in episode_ids {
        if seen.insert(*episode_id) {
            download_episodes::ActiveModel {
                download_id: Set(id),
                episode_id: Set(*episode_id),
            }
            .insert(&txn)
            .await?;
        }
    }
    let updated = downloads::Entity::find_by_id(id).one(&txn).await?;
    txn.commit().await?;
    Ok(updated)
}

/// Adds a release to the blocklist of one movie or show unless it is already
/// listed. The key is (target id, normalized `release_title`,
/// docs/06-state-machines.md, "Blocklist"), so a case or separator variant of
/// a listed release stays one entry; `release_title` keeps the first seen
/// original for display. A partial unique index on the key per target makes
/// the insert conflict-safe, so concurrent failures cannot create duplicate
/// rows. Exactly one target must be set, as the table check requires.
async fn blocklist_release(
    txn: &DatabaseTransaction,
    movie_id: Option<i32>,
    show_id: Option<i32>,
    release_title: &str,
    indexer_id: Option<i32>,
    reason: &str,
) -> Result<(), DbErr> {
    if movie_id.is_some() == show_id.is_some() {
        return Err(DbErr::Custom(
            "a blocklist row needs exactly one of a movie or a show".into(),
        ));
    }
    let insert = blocklist::ActiveModel {
        movie_id: Set(movie_id),
        show_id: Set(show_id),
        release_title: Set(release_title.to_owned()),
        release_title_normalized: Set(unseenarr_core::scoring::normalize_release_title(
            release_title,
        )),
        indexer_id: Set(indexer_id),
        reason: Set(reason.to_owned()),
        created_at: Set(crate::now()),
        ..Default::default()
    }
    .insert(txn)
    .await;
    match insert {
        Ok(_) => Ok(()),
        Err(DbErr::RecordNotInserted) => Ok(()),
        Err(error) if matches!(error.sql_err(), Some(SqlErr::UniqueConstraintViolation(_))) => {
            Ok(())
        }
        Err(error) => Err(error),
    }
}

/// The blocklist target of a download: its movie, or its show.
fn blocklist_target(download: &downloads::Model) -> (Option<i32>, Option<i32>) {
    (download.movie_id, download.show_id)
}

/// Marks a download as `removed` and, only when `add_to_blocklist` is set,
/// adds its release to `blocklist` in one transaction (docs/06-state-machines.md,
/// "Blocklist"). Returns the previous model, or `None` if not found or
/// already in a final state.
pub async fn mark_removed(
    db: &DatabaseConnection,
    id: i32,
    add_to_blocklist: bool,
    reason: &str,
) -> Result<Option<downloads::Model>, DbErr> {
    let txn = crate::begin_immediate(db).await?;
    let Some(existing) = downloads::Entity::find_by_id(id).one(&txn).await? else {
        return Ok(None);
    };
    let Some(current) = DownloadState::parse(&existing.state) else {
        return Err(DbErr::Custom(format!(
            "download {id} has an unreadable state"
        )));
    };
    let next = DownloadState::Removed;
    let Ok(path) = transition(current, next) else {
        return Ok(None);
    };
    // One write is one step.
    if path.len() != 1 {
        return Ok(None);
    }

    let mut active: downloads::ActiveModel = existing.clone().into();
    active.state = Set(next.as_str().to_owned());
    active.update(&txn).await?;

    if add_to_blocklist {
        let (movie_id, show_id) = blocklist_target(&existing);
        blocklist_release(
            &txn,
            movie_id,
            show_id,
            &existing.release_title,
            existing.indexer_id,
            reason,
        )
        .await?;
    }

    txn.commit().await?;
    Ok(Some(existing))
}

/// Moves a download to `failed`, records `error` with it, and adds its release
/// to `blocklist` in one transaction. This is the `Failed` path only:
/// stalled, client error and lost-from-client downloads land here and are
/// blocklisted, while an import failure goes to `importFailed` through
/// [`advance`] and is not blocklisted (docs/06-state-machines.md, "Blocklist").
/// `Ok(None)` when the row is gone, is already failed, or the move is not
/// allowed; otherwise the row before and after.
pub async fn fail_and_blocklist(
    db: &DatabaseConnection,
    id: i32,
    error: Option<String>,
    reason: &str,
) -> Result<Option<(downloads::Model, downloads::Model)>, DbErr> {
    let txn = crate::begin_immediate(db).await?;
    let Some(existing) = downloads::Entity::find_by_id(id).one(&txn).await? else {
        return Ok(None);
    };
    let Some(current) = DownloadState::parse(&existing.state) else {
        return Err(DbErr::Custom(format!(
            "download {id} has an unreadable state"
        )));
    };
    let next = DownloadState::Failed;
    if current == next {
        return Ok(None);
    }
    let Ok(path) = transition(current, next) else {
        return Ok(None);
    };
    // One write is one step.
    if path.len() != 1 {
        return Ok(None);
    }
    let mut active: downloads::ActiveModel = existing.clone().into();
    active.state = Set(next.as_str().to_owned());
    active.error = Set(error);
    let after = active.update(&txn).await?;

    let (movie_id, show_id) = blocklist_target(&existing);
    blocklist_release(
        &txn,
        movie_id,
        show_id,
        &existing.release_title,
        existing.indexer_id,
        reason,
    )
    .await?;

    txn.commit().await?;
    Ok(Some((existing, after)))
}

/// Moves a download to `next` along the steps the state machine allows and
/// records `error` with it. `Ok(None)` when the row is gone, is already in
/// `next`, or the move is not allowed; otherwise the row before and after.
pub async fn advance(
    db: &DatabaseConnection,
    id: i32,
    next: DownloadState,
    error: Option<String>,
) -> Result<Option<(downloads::Model, downloads::Model)>, DbErr> {
    let txn = crate::begin_immediate(db).await?;
    let Some(existing) = downloads::Entity::find_by_id(id).one(&txn).await? else {
        return Ok(None);
    };
    let Some(current) = DownloadState::parse(&existing.state) else {
        return Err(DbErr::Custom(format!(
            "download {id} has an unreadable state"
        )));
    };
    if current == next {
        return Ok(None);
    }
    let Ok(path) = transition(current, next) else {
        return Ok(None);
    };
    // One write is one step: a longer route has an intermediate state that
    // has to be stored first.
    if path.len() != 1 {
        return Ok(None);
    }
    let mut active: downloads::ActiveModel = existing.clone().into();
    active.state = Set(next.as_str().to_owned());
    active.error = Set(error);
    if path.contains(&DownloadState::Completed) && existing.completed_at.is_none() {
        active.completed_at = Set(Some(crate::now()));
    }
    if next == DownloadState::Imported {
        active.imported_at = Set(Some(crate::now()));
    }
    let after = active.update(&txn).await?;
    txn.commit().await?;
    Ok(Some((existing, after)))
}

/// Atomically claims an import retry. Only one caller can move a failed row
/// back to `importing`; a concurrent retry or poll receives `None`.
pub async fn claim_import_retry(
    db: &DatabaseConnection,
    id: i32,
) -> Result<Option<(downloads::Model, downloads::Model)>, DbErr> {
    let Some(before) = find(db, id).await? else {
        return Ok(None);
    };
    let result = downloads::Entity::update_many()
        .col_expr(downloads::Column::State, Expr::value("importing"))
        .col_expr(downloads::Column::Error, Expr::value(None::<String>))
        .filter(downloads::Column::Id.eq(id))
        .filter(downloads::Column::State.eq("importFailed"))
        .exec(db)
        .await?;
    if result.rows_affected == 0 {
        return Ok(None);
    }
    let after = find(db, id)
        .await?
        .ok_or(DbErr::RecordNotFound("download".into()))?;
    Ok(Some((before, after)))
}

/// Atomically claims a failed movie import and points the row at the chosen
/// movie and profile in one transaction. Returns `None` when the row is no
/// longer `importFailed`, leaving it unchanged.
pub async fn claim_import_retry_for_movie(
    db: &DatabaseConnection,
    id: i32,
    movie_id: i32,
    movie_profile_id: i32,
) -> Result<Option<(downloads::Model, downloads::Model)>, DbErr> {
    let txn = crate::begin_immediate(db).await?;
    let Some(before) = downloads::Entity::find_by_id(id).one(&txn).await? else {
        txn.rollback().await?;
        return Ok(None);
    };
    if before.state != "importFailed" {
        txn.rollback().await?;
        return Ok(None);
    }
    let mut active: downloads::ActiveModel = before.clone().into();
    active.state = Set("importing".to_owned());
    active.error = Set(None);
    active.movie_id = Set(Some(movie_id));
    active.movie_profile_id = Set(Some(movie_profile_id));
    active.show_id = Set(None);
    active.show_profile_id = Set(None);
    let after = active.update(&txn).await?;
    txn.commit().await?;
    Ok(Some((before, after)))
}

/// Atomically claims a failed show import and stores the chosen show,
/// profile, episode list and manual file mapping in the same transaction.
/// Returns `None` when the row is no longer `importFailed`, leaving it
/// unchanged.
pub async fn claim_import_retry_for_show(
    db: &DatabaseConnection,
    id: i32,
    show_id: i32,
    show_profile_id: i32,
    episode_ids: &[i32],
    import_plan: Option<serde_json::Value>,
) -> Result<Option<(downloads::Model, downloads::Model)>, DbErr> {
    let txn = crate::begin_immediate(db).await?;
    let Some(before) = downloads::Entity::find_by_id(id).one(&txn).await? else {
        txn.rollback().await?;
        return Ok(None);
    };
    if before.state != "importFailed" {
        txn.rollback().await?;
        return Ok(None);
    }
    let mut active: downloads::ActiveModel = before.clone().into();
    active.state = Set("importing".to_owned());
    active.error = Set(None);
    active.movie_id = Set(None);
    active.movie_profile_id = Set(None);
    active.show_id = Set(Some(show_id));
    active.show_profile_id = Set(Some(show_profile_id));
    active.import_plan = Set(import_plan);
    active.update(&txn).await?;
    download_episodes::Entity::delete_many()
        .filter(download_episodes::Column::DownloadId.eq(id))
        .exec(&txn)
        .await?;
    let mut seen = HashSet::new();
    for episode_id in episode_ids {
        if seen.insert(*episode_id) {
            download_episodes::ActiveModel {
                download_id: Set(id),
                episode_id: Set(*episode_id),
            }
            .insert(&txn)
            .await?;
        }
    }
    let after = downloads::Entity::find_by_id(id)
        .one(&txn)
        .await?
        .ok_or(DbErr::RecordNotFound("download".into()))?;
    txn.commit().await?;
    Ok(Some((before, after)))
}

/// Stores the path of the completed release as the download client reports
/// it. Idempotent: a blank path is ignored.
pub async fn set_content_path(
    db: &DatabaseConnection,
    id: i32,
    content_path: &str,
) -> Result<(), DbErr> {
    let content_path = content_path.trim();
    if content_path.is_empty() {
        return Ok(());
    }
    downloads::Entity::update_many()
        .col_expr(
            downloads::Column::ContentPath,
            Expr::value(Some(content_path.to_owned())),
        )
        .filter(downloads::Column::Id.eq(id))
        .exec(db)
        .await?;
    Ok(())
}

/// Stores the planned placements of an import before files move, or clears
/// them (`None`) once the import is recorded.
pub async fn set_import_plan(
    db: &DatabaseConnection,
    id: i32,
    plan: Option<serde_json::Value>,
) -> Result<(), DbErr> {
    downloads::Entity::update_many()
        .col_expr(downloads::Column::ImportPlan, Expr::value(plan))
        .filter(downloads::Column::Id.eq(id))
        .exec(db)
        .await?;
    Ok(())
}

/// Stores one poll's tracking on the download row so the stall clock and
/// the missing-poll count survive a restart (docs/06-state-machines.md,
/// "Restart"). Rows that are gone are ignored.
pub async fn set_tracking(
    db: &DatabaseConnection,
    id: i32,
    tracking: &Tracking,
) -> Result<(), DbErr> {
    let missing_polls = i32::try_from(tracking.missing_polls).unwrap_or(i32::MAX);
    downloads::Entity::update_many()
        .col_expr(
            downloads::Column::TrackedProgress,
            Expr::value(tracking.progress),
        )
        .col_expr(
            downloads::Column::LastProgressAt,
            Expr::value(Some(tracking.last_progress_at)),
        )
        .col_expr(downloads::Column::MissingPolls, Expr::value(missing_polls))
        .filter(downloads::Column::Id.eq(id))
        .exec(db)
        .await?;
    Ok(())
}

/// Lists blocklist rows for a movie, newest first.
pub async fn list_blocklist_for_movie(
    db: &DatabaseConnection,
    movie_id: i32,
) -> Result<Vec<blocklist::Model>, DbErr> {
    blocklist::Entity::find()
        .filter(blocklist::Column::MovieId.eq(movie_id))
        .order_by_desc(blocklist::Column::Id)
        .all(db)
        .await
}

/// Lists blocklist rows for a show, newest first. The blocklist is per show:
/// a blocked release title is skipped for that show, whatever episodes the
/// release covers (docs/04-database.md).
pub async fn list_blocklist_for_show(
    db: &DatabaseConnection,
    show_id: i32,
) -> Result<Vec<blocklist::Model>, DbErr> {
    blocklist::Entity::find()
        .filter(blocklist::Column::ShowId.eq(show_id))
        .order_by_desc(blocklist::Column::Id)
        .all(db)
        .await
}

/// The release titles on a show's blocklist, for scoring. Scoring
/// normalizes them, as for a movie's blocklist.
pub async fn blocklisted_titles_for_show(
    db: &DatabaseConnection,
    show_id: i32,
) -> Result<Vec<String>, DbErr> {
    Ok(list_blocklist_for_show(db, show_id)
        .await?
        .into_iter()
        .map(|row| row.release_title)
        .collect())
}

/// A blocklist row with the movie or show it belongs to. Exactly one of the
/// two is set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlocklistedRelease {
    pub entry: blocklist::Model,
    pub movie: Option<movies::Model>,
    pub show: Option<shows::Model>,
}

/// Lists every blocklist row, newest first.
pub async fn list_blocklist(db: &DatabaseConnection) -> Result<Vec<blocklist::Model>, DbErr> {
    blocklist::Entity::find()
        .order_by_desc(blocklist::Column::Id)
        .all(db)
        .await
}

/// Lists every blocklist row with its movie or show, newest first.
pub async fn list_blocklist_with_target(
    db: &DatabaseConnection,
) -> Result<Vec<BlocklistedRelease>, DbErr> {
    let rows = list_blocklist(db).await?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let movie_ids: Vec<i32> = rows.iter().filter_map(|row| row.movie_id).collect();
    let movie_map: HashMap<i32, movies::Model> = if movie_ids.is_empty() {
        HashMap::new()
    } else {
        movies::Entity::find()
            .filter(movies::Column::Id.is_in(movie_ids))
            .all(db)
            .await?
            .into_iter()
            .map(|movie| (movie.id, movie))
            .collect()
    };
    let show_ids: Vec<i32> = rows.iter().filter_map(|row| row.show_id).collect();
    let show_map: HashMap<i32, shows::Model> = if show_ids.is_empty() {
        HashMap::new()
    } else {
        shows::Entity::find()
            .filter(shows::Column::Id.is_in(show_ids))
            .all(db)
            .await?
            .into_iter()
            .map(|show| (show.id, show))
            .collect()
    };
    Ok(rows
        .into_iter()
        .filter_map(|entry| {
            let movie = entry.movie_id.and_then(|id| movie_map.get(&id).cloned());
            let show = entry.show_id.and_then(|id| show_map.get(&id).cloned());
            if movie.is_none() && show.is_none() {
                return None;
            }
            Some(BlocklistedRelease { entry, movie, show })
        })
        .collect())
}

/// Loads one blocklist row by id.
pub async fn find_blocklist(
    db: &DatabaseConnection,
    id: i32,
) -> Result<Option<blocklist::Model>, DbErr> {
    blocklist::Entity::find_by_id(id).one(db).await
}

/// Deletes one blocklist row. `Ok(true)` when a row was deleted, `Ok(false)`
/// when no such row exists.
pub async fn delete_blocklist(db: &DatabaseConnection, id: i32) -> Result<bool, DbErr> {
    Ok(blocklist::Entity::delete_by_id(id)
        .exec(db)
        .await?
        .rows_affected
        > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entities::{quality_profiles, root_folders};
    use crate::movies::{Metadata, NewMovie};
    use crate::testing::temp_db;

    async fn seed_movie(db: &DatabaseConnection) -> i32 {
        let folder = root_folders::ActiveModel {
            path: Set("/movies".into()),
            created_at: Set(crate::now()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap();
        let profile = quality_profiles::Entity::find()
            .one(db)
            .await
            .unwrap()
            .unwrap();
        crate::movies::create(
            db,
            NewMovie {
                metadata: Metadata {
                    tmdb_id: 603,
                    imdb_id: Some("tt0133093".into()),
                    title: "The Matrix".into(),
                    original_title: None,
                    original_language: Some("en".into()),
                    sort_title: "matrix".into(),
                    year: 1999,
                    overview: None,
                    runtime: Some(136),
                    status: "released".into(),
                    in_cinemas: None,
                    digital_release: None,
                    physical_release: None,
                    poster_path: None,
                    genres: Vec::new(),
                },
                collection_id: None,
                root_folder_id: folder.id,
                folder_name: "The Matrix (1999)".into(),
                monitored: true,
                minimum_availability: "released".into(),
            },
            &[profile.id],
            &[],
        )
        .await
        .unwrap()
        .model
        .id
    }

    #[tokio::test]
    async fn lists_active_downloads_and_removes_with_optional_blocklist() {
        let (db, _dir) = temp_db().await;
        let movie_id = seed_movie(&db).await;

        let active = create(
            &db,
            NewDownload {
                movie_id,
                movie_profile_id: None,
                indexer_id: None,
                download_client_id: None,
                client_download_id: "hash-active".into(),
                release_title: "The.Matrix.1999.1080p.BluRay".into(),
                quality_id: 7,
                custom_format_score: 0,
                size: 10_000_000_000,
                state: "downloading".into(),
            },
        )
        .await
        .unwrap();
        create(
            &db,
            NewDownload {
                movie_id,
                movie_profile_id: None,
                indexer_id: None,
                download_client_id: None,
                client_download_id: "hash-done".into(),
                release_title: "The.Matrix.1999.720p.BluRay".into(),
                quality_id: 6,
                custom_format_score: 0,
                size: 5_000_000_000,
                state: "imported".into(),
            },
        )
        .await
        .unwrap();

        let queued = list_active(&db).await.unwrap();
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].download.id, active.id);
        assert_eq!(queued[0].title, "The Matrix");
        assert_eq!(queued[0].movie_id, Some(movie_id));
        assert_eq!(queued[0].show_id, None);

        let removed = mark_removed(&db, active.id, true, "Removed from queue")
            .await
            .unwrap()
            .expect("should remove active download");
        assert_eq!(removed.state, "downloading");
        assert!(list_active(&db).await.unwrap().is_empty());

        let blocked = list_blocklist_for_movie(&db, movie_id).await.unwrap();
        assert_eq!(blocked.len(), 1);
        assert_eq!(blocked[0].release_title, "The.Matrix.1999.1080p.BluRay");
        assert_eq!(blocked[0].reason, "Removed from queue");

        // Removing again is a no-op returning None.
        assert!(
            mark_removed(&db, active.id, false, "Removed from queue")
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn blocklist_lists_deletes_and_skips_duplicates() {
        let (db, _dir) = temp_db().await;
        let movie_id = seed_movie(&db).await;

        let first = create(
            &db,
            NewDownload {
                movie_id,
                movie_profile_id: None,
                indexer_id: None,
                download_client_id: None,
                client_download_id: "hash-block-1".into(),
                release_title: "The.Matrix.1999.1080p.BluRay".into(),
                quality_id: 7,
                custom_format_score: 0,
                size: 10_000_000_000,
                state: "downloading".into(),
            },
        )
        .await
        .unwrap();
        create(
            &db,
            NewDownload {
                movie_id,
                movie_profile_id: None,
                indexer_id: None,
                download_client_id: None,
                client_download_id: "hash-block-2".into(),
                release_title: "The.Matrix.1999.1080p.BluRay".into(),
                quality_id: 7,
                custom_format_score: 0,
                size: 10_000_000_000,
                state: "downloading".into(),
            },
        )
        .await
        .unwrap();

        mark_removed(&db, first.id, true, "Removed from queue")
            .await
            .unwrap()
            .unwrap();
        // The same movie and release title is only listed once.
        let remaining = list_active(&db).await.unwrap();
        assert_eq!(remaining.len(), 1);
        mark_removed(&db, remaining[0].download.id, true, "Removed from queue")
            .await
            .unwrap()
            .unwrap();

        let listed = list_blocklist(&db).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].movie_id, Some(movie_id));
        assert_eq!(listed[0].show_id, None);
        assert_eq!(listed[0].release_title, "The.Matrix.1999.1080p.BluRay");

        assert!(delete_blocklist(&db, listed[0].id).await.unwrap());
        assert!(list_blocklist(&db).await.unwrap().is_empty());
        assert!(!delete_blocklist(&db, listed[0].id).await.unwrap());
    }

    #[tokio::test]
    async fn blocklist_release_inserts_once_for_the_same_movie_and_title() {
        let (db, _dir) = temp_db().await;
        let movie_id = seed_movie(&db).await;

        // Separate transactions stand in for two concurrent failures. The
        // second failure names the same release under a case and separator
        // variant: one key, one row, and the first title is kept.
        for title in [
            "The.Matrix.1999.1080p.BluRay",
            "the matrix 1999 1080p bluray",
        ] {
            let txn = db.begin().await.unwrap();
            blocklist_release(
                &txn,
                Some(movie_id),
                None,
                title,
                None,
                "Removed from queue",
            )
            .await
            .unwrap();
            txn.commit().await.unwrap();
        }

        let listed = list_blocklist_for_movie(&db, movie_id).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].release_title, "The.Matrix.1999.1080p.BluRay");
        assert_eq!(
            listed[0].release_title_normalized,
            "the matrix 1999 1080p bluray"
        );
    }

    #[tokio::test]
    async fn blocklist_unique_index_rejects_a_duplicate_row() {
        let (db, _dir) = temp_db().await;
        let movie_id = seed_movie(&db).await;
        let new_row = |release_title: &str| blocklist::ActiveModel {
            movie_id: Set(Some(movie_id)),
            show_id: Set(None),
            release_title: Set(release_title.to_owned()),
            release_title_normalized: Set(unseenarr_core::scoring::normalize_release_title(
                release_title,
            )),
            indexer_id: Set(None),
            reason: Set("Removed from queue".into()),
            created_at: Set(crate::now()),
            ..Default::default()
        };

        new_row("The.Matrix.1999.1080p.BluRay")
            .insert(&db)
            .await
            .unwrap();
        // A separator and case variant shares the normalized key and is refused.
        assert!(
            new_row("THE_MATRIX_1999_1080p_BluRay")
                .insert(&db)
                .await
                .is_err()
        );

        let listed = list_blocklist_for_movie(&db, movie_id).await.unwrap();
        assert_eq!(listed.len(), 1);
    }

    async fn seed_show(db: &DatabaseConnection) -> (i32, Vec<i32>) {
        use crate::entities::{episodes, seasons, shows};
        let folder = root_folders::ActiveModel {
            path: Set("/shows".into()),
            created_at: Set(crate::now()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap();
        let show = shows::ActiveModel {
            tvdb_id: Set(Some(78804)),
            tmdb_id: Set(None),
            metadata_provider: Set("tvdb".into()),
            title: Set("Example Show".into()),
            sort_title: Set("example show".into()),
            year: Set(2026),
            status: Set("continuing".into()),
            series_type: Set("standard".into()),
            root_folder_id: Set(folder.id),
            folder_name: Set("Example Show".into()),
            monitored: Set(true),
            monitor_new_items: Set("all".into()),
            added_at: Set(crate::now()),
            updated_at: Set(crate::now()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap();
        seasons::ActiveModel {
            show_id: Set(show.id),
            season_number: Set(1),
            monitored: Set(true),
        }
        .insert(db)
        .await
        .unwrap();
        let mut episode_ids = Vec::new();
        for number in 1..=2 {
            let episode = episodes::ActiveModel {
                show_id: Set(show.id),
                season_number: Set(1),
                episode_number: Set(number),
                title: Set(format!("Episode {number}")),
                monitored: Set(true),
                added_at: Set(crate::now()),
                updated_at: Set(crate::now()),
                ..Default::default()
            }
            .insert(db)
            .await
            .unwrap();
            episode_ids.push(episode.id);
        }
        (show.id, episode_ids)
    }

    #[tokio::test]
    async fn a_failed_or_removed_show_download_blocklists_for_the_show() {
        let (db, _dir) = temp_db().await;
        let (show_id, episode_ids) = seed_show(&db).await;
        let pack = create_for_show(
            &db,
            NewShowDownload {
                show_id,
                show_profile_id: None,
                episode_ids: episode_ids.clone(),
                indexer_id: None,
                download_client_id: None,
                client_download_id: "hash-show-failed".into(),
                release_title: "Example.Show.S01.1080p.WEBDL".into(),
                quality_id: 3,
                custom_format_score: 0,
                size: 9_000_000_000,
                state: "downloading".into(),
            },
        )
        .await
        .unwrap();

        fail_and_blocklist(&db, pack.id, Some("stalled".into()), "stalled")
            .await
            .unwrap()
            .expect("downloading -> failed moves");
        let blocked = list_blocklist_for_show(&db, show_id).await.unwrap();
        assert_eq!(blocked.len(), 1);
        assert_eq!(blocked[0].show_id, Some(show_id));
        assert_eq!(blocked[0].movie_id, None);
        assert_eq!(blocked[0].reason, "stalled");
        assert_eq!(
            blocklisted_titles_for_show(&db, show_id).await.unwrap(),
            vec!["Example.Show.S01.1080p.WEBDL".to_owned()]
        );

        // A removed show download blocklists too, and a separator variant of
        // the same release stays one entry for the show.
        let single = create_for_show(
            &db,
            NewShowDownload {
                show_id,
                show_profile_id: None,
                episode_ids: episode_ids[..1].to_vec(),
                indexer_id: None,
                download_client_id: None,
                client_download_id: "hash-show-removed".into(),
                release_title: "example show s01 1080p webdl".into(),
                quality_id: 3,
                custom_format_score: 0,
                size: 1_000_000_000,
                state: "queued".into(),
            },
        )
        .await
        .unwrap();
        mark_removed(&db, single.id, true, "Removed from queue")
            .await
            .unwrap()
            .unwrap();
        let blocked = list_blocklist_for_show(&db, show_id).await.unwrap();
        assert_eq!(blocked.len(), 1);
        assert_eq!(blocked[0].release_title, "Example.Show.S01.1080p.WEBDL");
    }

    #[tokio::test]
    async fn blocklist_unique_index_rejects_a_duplicate_show_row() {
        let (db, _dir) = temp_db().await;
        let (show_id, _) = seed_show(&db).await;
        let new_row = |release_title: &str| blocklist::ActiveModel {
            movie_id: Set(None),
            show_id: Set(Some(show_id)),
            release_title: Set(release_title.to_owned()),
            release_title_normalized: Set(unseenarr_core::scoring::normalize_release_title(
                release_title,
            )),
            indexer_id: Set(None),
            reason: Set("stalled".into()),
            created_at: Set(crate::now()),
            ..Default::default()
        };
        new_row("Example.Show.S01.1080p.WEBDL")
            .insert(&db)
            .await
            .unwrap();
        assert!(
            new_row("EXAMPLE SHOW S01 1080p WEBDL")
                .insert(&db)
                .await
                .is_err()
        );
        // No target at all, and both targets, fail the table check.
        let mut both = new_row("Other.Release");
        both.movie_id = Set(Some(1));
        assert!(both.insert(&db).await.is_err());
        let mut neither = new_row("Other.Release");
        neither.show_id = Set(None);
        assert!(neither.insert(&db).await.is_err());
    }

    #[tokio::test]
    async fn a_show_download_links_its_episodes_and_blocks_duplicates() {
        use crate::entities::{episodes, seasons, shows};
        let (db, _dir) = temp_db().await;
        let folder = root_folders::ActiveModel {
            path: Set("/shows".into()),
            created_at: Set(crate::now()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();
        let show = shows::ActiveModel {
            tvdb_id: Set(Some(78804)),
            tmdb_id: Set(None),
            metadata_provider: Set("tvdb".into()),
            title: Set("Example Show".into()),
            sort_title: Set("example show".into()),
            year: Set(2026),
            status: Set("continuing".into()),
            series_type: Set("standard".into()),
            root_folder_id: Set(folder.id),
            folder_name: Set("Example Show".into()),
            monitored: Set(true),
            monitor_new_items: Set("all".into()),
            added_at: Set(crate::now()),
            updated_at: Set(crate::now()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();
        seasons::ActiveModel {
            show_id: Set(show.id),
            season_number: Set(1),
            monitored: Set(true),
        }
        .insert(&db)
        .await
        .unwrap();
        let mut episode_ids = Vec::new();
        for number in 1..=3 {
            let episode = episodes::ActiveModel {
                show_id: Set(show.id),
                season_number: Set(1),
                episode_number: Set(number),
                title: Set(format!("Episode {number}")),
                monitored: Set(true),
                added_at: Set(crate::now()),
                updated_at: Set(crate::now()),
                ..Default::default()
            }
            .insert(&db)
            .await
            .unwrap();
            episode_ids.push(episode.id);
        }

        let download = create_for_show(
            &db,
            NewShowDownload {
                show_id: show.id,
                show_profile_id: None,
                episode_ids: episode_ids.clone(),
                indexer_id: None,
                download_client_id: None,
                client_download_id: "hash-pack".into(),
                release_title: "Example.Show.S01.1080p.WEBDL".into(),
                quality_id: 3,
                custom_format_score: 0,
                size: 9_000_000_000,
                state: "queued".into(),
            },
        )
        .await
        .unwrap();
        assert_eq!(download.movie_id, None);
        assert_eq!(download.show_id, Some(show.id));

        let listed = crate::shows::episodes_of_download(&db, download.id)
            .await
            .unwrap();
        assert_eq!(listed.iter().map(|e| e.id).collect::<Vec<_>>(), episode_ids);
        assert!(
            has_active_for_episodes(&db, &episode_ids[..1])
                .await
                .unwrap()
        );
        assert!(!has_active_for_episodes(&db, &[9999]).await.unwrap());

        let queued = list_active(&db).await.unwrap();
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].show_id, Some(show.id));
        assert_eq!(queued[0].movie_id, None);
        assert_eq!(queued[0].title, "Example Show");
        assert_eq!(queued[0].episode_ids, episode_ids);
    }

    #[tokio::test]
    async fn has_active_for_show_profile_matches_profile_and_covered_episodes() {
        use crate::entities::show_profiles;
        let (db, _dir) = temp_db().await;
        let (show_id, episode_ids) = seed_show(&db).await;
        let any = quality_profiles::Entity::find()
            .filter(quality_profiles::Column::MediaKind.eq("show"))
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        let mut second: quality_profiles::ActiveModel = any.clone().into();
        second.id = Default::default();
        second.name = Set("Second".into());
        let second = second.insert(&db).await.unwrap();
        let first_link = show_profiles::ActiveModel {
            show_id: Set(show_id),
            quality_profile_id: Set(any.id),
            is_primary: Set(true),
            created_at: Set(crate::now()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();
        let second_link = show_profiles::ActiveModel {
            show_id: Set(show_id),
            quality_profile_id: Set(second.id),
            is_primary: Set(false),
            created_at: Set(crate::now()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();
        let third_episode = crate::entities::episodes::ActiveModel {
            show_id: Set(show_id),
            season_number: Set(1),
            episode_number: Set(3),
            title: Set("Episode 3".into()),
            monitored: Set(true),
            added_at: Set(crate::now()),
            updated_at: Set(crate::now()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap()
        .id;

        create_for_show(
            &db,
            NewShowDownload {
                show_id,
                show_profile_id: Some(first_link.id),
                episode_ids: vec![episode_ids[0]],
                indexer_id: None,
                download_client_id: None,
                client_download_id: "hash-single".into(),
                release_title: "Example.Show.S01E01.1080p.WEBDL".into(),
                quality_id: 3,
                custom_format_score: 0,
                size: 1_000_000_000,
                state: "downloading".into(),
            },
        )
        .await
        .unwrap();
        create_for_show(
            &db,
            NewShowDownload {
                show_id,
                show_profile_id: Some(second_link.id),
                episode_ids: episode_ids.clone(),
                indexer_id: None,
                download_client_id: None,
                client_download_id: "hash-pack".into(),
                release_title: "Example.Show.S01.1080p.WEBDL".into(),
                quality_id: 3,
                custom_format_score: 0,
                size: 9_000_000_000,
                state: "queued".into(),
            },
        )
        .await
        .unwrap();
        for state in FINAL_STATES {
            create_for_show(
                &db,
                NewShowDownload {
                    show_id,
                    show_profile_id: Some(first_link.id),
                    episode_ids: vec![episode_ids[1]],
                    indexer_id: None,
                    download_client_id: None,
                    client_download_id: format!("hash-{state}"),
                    release_title: format!("Example.Show.S01E02.{state}"),
                    quality_id: 3,
                    custom_format_score: 0,
                    size: 1_000_000_000,
                    state: (*state).to_owned(),
                },
            )
            .await
            .unwrap();
        }

        assert!(
            has_active_for_show_profile(&db, first_link.id, &episode_ids[..1])
                .await
                .unwrap()
        );
        assert!(
            !has_active_for_show_profile(&db, first_link.id, &[episode_ids[1]])
                .await
                .unwrap(),
            "final states do not count as active"
        );
        assert!(
            has_active_for_show_profile(&db, second_link.id, &episode_ids)
                .await
                .unwrap()
        );
        assert!(
            !has_active_for_show_profile(&db, second_link.id, &[9999])
                .await
                .unwrap()
        );
        assert!(
            !has_active_for_show_profile(&db, second_link.id, &[])
                .await
                .unwrap()
        );

        create_for_show(
            &db,
            NewShowDownload {
                show_id,
                show_profile_id: None,
                episode_ids: vec![third_episode],
                indexer_id: None,
                download_client_id: None,
                client_download_id: "hash-unlinked-active".into(),
                release_title: "Example.Show.S01E03.1080p.WEBDL".into(),
                quality_id: 3,
                custom_format_score: 0,
                size: 1_000_000_000,
                state: "downloading".into(),
            },
        )
        .await
        .unwrap();
        assert!(
            has_active_for_episodes(&db, &[third_episode])
                .await
                .unwrap(),
            "the unlinked download is active for its episode"
        );
        assert!(
            has_active_for_show_profile(&db, first_link.id, &[third_episode])
                .await
                .unwrap(),
            "a download with no show profile overlaps the profile search"
        );
    }

    #[tokio::test]
    async fn failed_blocklists_but_import_failed_does_not() {
        use unseenarr_core::download::DownloadState as S;
        let (db, _dir) = temp_db().await;
        let movie_id = seed_movie(&db).await;
        let new_download = |id: &str, state: &str, release_title: &str| NewDownload {
            movie_id,
            movie_profile_id: None,
            indexer_id: None,
            download_client_id: None,
            client_download_id: id.into(),
            release_title: release_title.into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 10_000_000_000,
            state: state.into(),
        };

        // `Failed` (stalled, client error, lost) blocklists its release.
        let failed = create(
            &db,
            new_download(
                "hash-failed-kind",
                "downloading",
                "The.Matrix.1999.1080p.BluRay",
            ),
        )
        .await
        .unwrap();
        let (_, after) = fail_and_blocklist(&db, failed.id, Some("no progress".into()), "stalled")
            .await
            .unwrap()
            .expect("downloading -> failed moves");
        assert_eq!(after.state, "failed");
        let blocked = list_blocklist_for_movie(&db, movie_id).await.unwrap();
        assert_eq!(blocked.len(), 1);
        assert_eq!(blocked[0].reason, "stalled");

        // `ImportFailed` keeps its release grabbable for a manual retry, so
        // it adds no entry of its own.
        let importing = create(
            &db,
            new_download(
                "hash-import-kind",
                "importing",
                "The.Matrix.1999.720p.BluRay",
            ),
        )
        .await
        .unwrap();
        let (_, after) = advance(&db, importing.id, S::ImportFailed, Some("disk full".into()))
            .await
            .unwrap()
            .expect("importing -> importFailed moves");
        assert_eq!(after.state, "importFailed");
        assert_eq!(
            list_blocklist_for_movie(&db, movie_id).await.unwrap().len(),
            1,
            "the import failure adds no second entry"
        );
    }

    #[tokio::test]
    async fn find_by_ids_loads_only_the_asked_downloads() {
        let (db, _dir) = temp_db().await;
        let movie_id = seed_movie(&db).await;
        let new_download = |client_id: &str| NewDownload {
            movie_id,
            movie_profile_id: None,
            indexer_id: None,
            download_client_id: None,
            client_download_id: client_id.into(),
            release_title: client_id.into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 1_000,
            state: "downloading".into(),
        };
        let first = create(&db, new_download("hash-first")).await.unwrap();
        let second = create(&db, new_download("hash-second")).await.unwrap();
        create(&db, new_download("hash-other")).await.unwrap();

        let mut ids: Vec<i32> = find_by_ids(&db, &[second.id, 9999, first.id])
            .await
            .unwrap()
            .iter()
            .map(|row| row.id)
            .collect();
        ids.sort_unstable();

        assert_eq!(ids, vec![first.id, second.id]);
        assert!(find_by_ids(&db, &[]).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn imported_downloads_load_only_for_the_asked_clients() {
        let (db, _dir) = temp_db().await;
        let movie_id = seed_movie(&db).await;
        let mut client_ids = Vec::new();
        for name in ["one", "two"] {
            client_ids.push(
                download_clients::ActiveModel {
                    name: Set(name.into()),
                    kind: Set("qbittorrent".into()),
                    url: Set("http://localhost:8080".into()),
                    category: Set("movies".into()),
                    enabled: Set(true),
                    remove_completed: Set(true),
                    priority: Set(1),
                    created_at: Set(crate::now()),
                    ..Default::default()
                }
                .insert(&db)
                .await
                .unwrap()
                .id,
            );
        }
        let new_download =
            |client_download_id: &str, download_client_id: Option<i32>, state: &str| NewDownload {
                movie_id,
                movie_profile_id: None,
                indexer_id: None,
                download_client_id,
                client_download_id: client_download_id.into(),
                release_title: client_download_id.into(),
                quality_id: 7,
                custom_format_score: 0,
                size: 1_000,
                state: state.into(),
            };
        create(
            &db,
            new_download("hash-one-imported", Some(client_ids[0]), "imported"),
        )
        .await
        .unwrap();
        create(
            &db,
            new_download("hash-two-imported", Some(client_ids[1]), "imported"),
        )
        .await
        .unwrap();
        create(
            &db,
            new_download("hash-one-active", Some(client_ids[0]), "downloading"),
        )
        .await
        .unwrap();
        create(&db, new_download("hash-no-client", None, "imported"))
            .await
            .unwrap();

        let rows = list_imported_for_clients(&db, &[client_ids[0]])
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].download.client_download_id, "hash-one-imported");
        assert_eq!(
            rows[0].client.as_ref().map(|client| client.id),
            Some(client_ids[0])
        );
        assert!(
            list_imported_for_clients(&db, &[])
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            list_imported_for_clients(&db, &client_ids)
                .await
                .unwrap()
                .len(),
            2
        );
    }

    #[tokio::test]
    async fn advance_follows_the_state_machine() {
        use unseenarr_core::download::DownloadState as S;
        let (db, _dir) = temp_db().await;
        let movie_id = seed_movie(&db).await;
        let download = create(
            &db,
            NewDownload {
                movie_id,
                movie_profile_id: None,
                indexer_id: None,
                download_client_id: None,
                client_download_id: "hash-advance".into(),
                release_title: "The.Matrix.1999.1080p.BluRay".into(),
                quality_id: 7,
                custom_format_score: 0,
                size: 10_000_000_000,
                state: "queued".into(),
            },
        )
        .await
        .unwrap();

        let (before, after) = advance(&db, download.id, S::Downloading, None)
            .await
            .unwrap()
            .expect("queued -> downloading moves");
        assert_eq!(before.state, "queued");
        assert_eq!(after.state, "downloading");

        // Downloading cannot jump straight to Imported.
        assert!(
            advance(&db, download.id, S::Imported, None)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            find(&db, download.id).await.unwrap().unwrap().state,
            "downloading"
        );

        let (_, after) = advance(&db, download.id, S::Completed, None)
            .await
            .unwrap()
            .expect("downloading -> completed moves");
        assert!(after.completed_at.is_some());

        let (_, after) = advance(&db, download.id, S::Importing, None)
            .await
            .unwrap()
            .expect("completed -> importing moves");
        assert_eq!(after.state, "importing");
        assert!(after.completed_at.is_some());
    }

    #[tokio::test]
    async fn set_tracking_stores_poll_state_on_the_download() {
        let (db, _dir) = temp_db().await;
        let movie_id = seed_movie(&db).await;
        let download = create(
            &db,
            NewDownload {
                movie_id,
                movie_profile_id: None,
                indexer_id: None,
                download_client_id: None,
                client_download_id: "hash-tracking".into(),
                release_title: "The.Matrix.1999.1080p.BluRay".into(),
                quality_id: 7,
                custom_format_score: 0,
                size: 10_000_000_000,
                state: "queued".into(),
            },
        )
        .await
        .unwrap();
        assert_eq!(download.last_progress_at, None);
        assert_eq!(download.tracked_progress, 0.0);
        assert_eq!(download.missing_polls, 0);

        let tracking = Tracking {
            progress: 0.42,
            last_progress_at: 1234,
            missing_polls: 2,
        };
        set_tracking(&db, download.id, &tracking).await.unwrap();
        let stored = find(&db, download.id).await.unwrap().unwrap();
        assert_eq!(stored.tracked_progress, 0.42);
        assert_eq!(stored.last_progress_at, Some(1234));
        assert_eq!(stored.missing_polls, 2);
    }

    #[tokio::test]
    async fn mark_removed_follows_the_state_machine() {
        let (db, _dir) = temp_db().await;
        let movie_id = seed_movie(&db).await;
        let paused = create(
            &db,
            NewDownload {
                movie_id,
                movie_profile_id: None,
                indexer_id: None,
                download_client_id: None,
                client_download_id: "hash-paused-remove".into(),
                release_title: "The.Matrix.1999.1080p.BluRay".into(),
                quality_id: 7,
                custom_format_score: 0,
                size: 10_000_000_000,
                state: "paused".into(),
            },
        )
        .await
        .unwrap();
        let removed = mark_removed(&db, paused.id, false, "Removed from queue")
            .await
            .unwrap()
            .expect("paused -> removed moves");
        assert_eq!(removed.state, "paused");
        assert_eq!(
            find(&db, paused.id).await.unwrap().unwrap().state,
            "removed"
        );
        assert!(
            mark_removed(&db, paused.id, false, "Removed from queue")
                .await
                .unwrap()
                .is_none()
        );
    }

    /// Review repro: a state change must wait for another writer, not fail.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn repro_advance_waits_for_a_concurrent_writer() {
        let (db, _dir) = crate::testing::temp_db().await;
        let movie_id = seed_movie(&db).await;
        let mut ids = Vec::new();
        for n in 0..200 {
            ids.push(
                create(
                    &db,
                    NewDownload {
                        movie_id,
                        movie_profile_id: None,
                        indexer_id: None,
                        download_client_id: None,
                        client_download_id: format!("c{n}"),
                        release_title: "The.Matrix.1999.1080p".into(),
                        quality_id: 7,
                        custom_format_score: 0,
                        size: 1,
                        state: "queued".into(),
                    },
                )
                .await
                .unwrap()
                .id,
            );
        }
        let other = db.clone();
        let first = ids[0];
        let writer = tokio::spawn(async move {
            for n in 0..400 {
                let _ = set_content_path(&other, first, &format!("/x/{n}")).await;
            }
        });
        let mut errors = Vec::new();
        for id in ids {
            if let Err(error) = advance(&db, id, DownloadState::Downloading, None).await {
                errors.push(error.to_string());
            }
        }
        writer.await.unwrap();
        assert!(
            errors.is_empty(),
            "{} of 200 failed: {}",
            errors.len(),
            errors[0]
        );
    }

    #[tokio::test]
    async fn state_counts_reports_every_state_including_zeroes() {
        let (db, _dir) = temp_db().await;
        let movie_id = seed_movie(&db).await;
        for (client_id, state) in [
            ("counts-1", "queued"),
            ("counts-2", "queued"),
            ("counts-3", "imported"),
            ("counts-4", "bogus"),
        ] {
            create(
                &db,
                NewDownload {
                    movie_id,
                    movie_profile_id: None,
                    indexer_id: None,
                    download_client_id: None,
                    client_download_id: client_id.into(),
                    release_title: "The.Matrix.1999.1080p".into(),
                    quality_id: 7,
                    custom_format_score: 0,
                    size: 1,
                    state: state.into(),
                },
            )
            .await
            .unwrap();
        }
        let counts = state_counts(&db).await.unwrap();
        assert_eq!(counts.len(), 9, "{counts:?}");
        assert_eq!(counts["queued"], 2);
        assert_eq!(counts["imported"], 1);
        assert_eq!(counts["downloading"], 0);
        assert_eq!(counts["failed"], 0);
        // An unknown stored string cannot add an unbounded metric label.
        assert!(!counts.contains_key("bogus"), "{counts:?}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn field_writes_are_noops_when_the_row_is_deleted_concurrently() {
        let (db, _dir) = temp_db().await;
        let movie_id = seed_movie(&db).await;
        let download = create(
            &db,
            NewDownload {
                movie_id,
                movie_profile_id: None,
                indexer_id: None,
                download_client_id: None,
                client_download_id: "hash-fields".into(),
                release_title: "The.Matrix.1999.1080p".into(),
                quality_id: 7,
                custom_format_score: 0,
                size: 1,
                state: "queued".into(),
            },
        )
        .await
        .unwrap();
        let id = download.id;
        let hold = crate::begin_immediate(&db).await.unwrap();
        let content_db = db.clone();
        let content =
            tokio::spawn(async move { set_content_path(&content_db, id, "/held/path").await });
        let tracking_db = db.clone();
        let tracking = Tracking {
            progress: 0.5,
            last_progress_at: 99,
            missing_polls: 1,
        };
        let track = tokio::spawn(async move { set_tracking(&tracking_db, id, &tracking).await });
        let movie_db = db.clone();
        let movie = tokio::spawn(async move { set_movie(&movie_db, id, movie_id, 1).await });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        downloads::Entity::delete_by_id(id)
            .exec(&hold)
            .await
            .unwrap();
        hold.commit().await.unwrap();
        content.await.unwrap().unwrap();
        track.await.unwrap().unwrap();
        assert!(movie.await.unwrap().unwrap().is_none());
        assert!(find(&db, id).await.unwrap().is_none());
        assert!(set_movie(&db, 999, movie_id, 1).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn final_rows_allow_the_same_client_hash_but_active_rows_do_not() {
        let (db, _dir) = temp_db().await;
        let movie_id = seed_movie(&db).await;
        let client_id = download_clients::ActiveModel {
            name: Set("Local".into()),
            kind: Set("qbittorrent".into()),
            url: Set("http://localhost:8080".into()),
            category: Set("movies".into()),
            enabled: Set(true),
            priority: Set(1),
            created_at: Set(crate::now()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap()
        .id;
        let new_download = |state: &str| NewDownload {
            movie_id,
            movie_profile_id: None,
            indexer_id: None,
            download_client_id: Some(client_id),
            client_download_id: "hash-regrab".into(),
            release_title: "The.Matrix.1999.1080p.BluRay".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 1_000,
            state: state.into(),
        };
        let failed = create(&db, new_download("failed")).await.unwrap();
        let removed = create(&db, new_download("removed")).await.unwrap();
        let imported = create(&db, new_download("imported")).await.unwrap();
        assert_eq!(
            list_imported_for_clients(&db, &[client_id])
                .await
                .unwrap()
                .len(),
            1
        );
        let active = create(&db, new_download("queued")).await.unwrap();
        assert!(
            list_imported_for_clients(&db, &[client_id])
                .await
                .unwrap()
                .is_empty(),
            "an active grab keeps its torrent out of remove completed"
        );
        let duplicate = create(&db, new_download("downloading")).await;
        assert!(
            duplicate.is_err(),
            "a second active row shares the client item"
        );
        let rows = list_for_client_item(&db, client_id, "hash-regrab")
            .await
            .unwrap();
        assert_eq!(rows.len(), 4);
        assert_eq!(
            rows.iter().map(|row| row.id).collect::<Vec<_>>(),
            vec![active.id, imported.id, removed.id, failed.id]
        );
    }

    #[tokio::test]
    async fn a_show_match_claim_leaves_a_row_that_is_not_import_failed_unchanged() {
        let (db, _dir) = temp_db().await;
        let (show_id, episode_ids) = seed_show(&db).await;
        let download = create_for_show(
            &db,
            NewShowDownload {
                show_id,
                show_profile_id: None,
                episode_ids: vec![episode_ids[0]],
                indexer_id: None,
                download_client_id: None,
                client_download_id: "claimed-too-late".into(),
                release_title: "Example.Show.S01E01.1080p.WEBDL".into(),
                quality_id: 3,
                custom_format_score: 0,
                size: 9_000_000_000,
                state: "imported".into(),
            },
        )
        .await
        .unwrap();

        let claimed = claim_import_retry_for_show(
            &db,
            download.id,
            show_id,
            42,
            &[episode_ids[1]],
            Some(serde_json::json!({ "files": [], "manual": [] })),
        )
        .await
        .unwrap();
        assert!(claimed.is_none(), "a final row cannot be claimed again");
        let stored = find(&db, download.id).await.unwrap().unwrap();
        assert_eq!(stored.state, "imported");
        assert_eq!(stored.show_id, Some(show_id));
        assert_eq!(stored.show_profile_id, None);
        assert!(stored.import_plan.is_none());
        let linked = crate::shows::episodes_of_download(&db, download.id)
            .await
            .unwrap();
        assert_eq!(
            linked.iter().map(|episode| episode.id).collect::<Vec<_>>(),
            vec![episode_ids[0]]
        );
    }

    #[tokio::test]
    async fn a_show_match_claim_writes_the_show_mapping_and_state_together() {
        let (db, _dir) = temp_db().await;
        let (show_id, episode_ids) = seed_show(&db).await;
        let download = create_for_show(
            &db,
            NewShowDownload {
                show_id,
                show_profile_id: None,
                episode_ids: vec![episode_ids[0]],
                indexer_id: None,
                download_client_id: None,
                client_download_id: "claimed-once".into(),
                release_title: "Example.Show.S01E01.1080p.WEBDL".into(),
                quality_id: 3,
                custom_format_score: 0,
                size: 9_000_000_000,
                state: "importFailed".into(),
            },
        )
        .await
        .unwrap();
        let quality_profile = crate::profiles::list_for_kind(&db, crate::profiles::SHOW)
            .await
            .unwrap()
            .into_iter()
            .next()
            .unwrap();
        let profile_id = crate::shows::add_profile_link(&db, show_id, quality_profile.id)
            .await
            .unwrap()
            .id;
        let plan = serde_json::json!({ "files": [], "manual": [] });
        let (before, after) = claim_import_retry_for_show(
            &db,
            download.id,
            show_id,
            profile_id,
            &[episode_ids[1]],
            Some(plan.clone()),
        )
        .await
        .unwrap()
        .expect("the failed row is claimed");
        assert_eq!(before.state, "importFailed");
        assert_eq!(after.state, "importing");
        assert_eq!(after.show_profile_id, Some(profile_id));
        assert_eq!(after.import_plan, Some(plan));
        let linked = crate::shows::episodes_of_download(&db, download.id)
            .await
            .unwrap();
        assert_eq!(
            linked.iter().map(|episode| episode.id).collect::<Vec<_>>(),
            vec![episode_ids[1]]
        );
        assert!(
            claim_import_retry_for_show(
                &db,
                download.id,
                show_id,
                profile_id,
                &[episode_ids[0]],
                None,
            )
            .await
            .unwrap()
            .is_none(),
            "a second claim sees the row is no longer failed"
        );
    }

    #[tokio::test]
    async fn qbittorrent_client_items_lowercase_and_sabnzbd_ids_keep_their_case() {
        let (db, _dir) = temp_db().await;
        let movie_id = seed_movie(&db).await;
        let qb_client = download_clients::ActiveModel {
            name: Set("qBit".into()),
            kind: Set("qbittorrent".into()),
            url: Set("http://localhost:8080".into()),
            category: Set("movies".into()),
            enabled: Set(true),
            priority: Set(1),
            created_at: Set(crate::now()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap()
        .id;
        let sab_client = download_clients::ActiveModel {
            name: Set("Sab".into()),
            kind: Set("sabnzbd".into()),
            url: Set("http://localhost:8081".into()),
            category: Set("movies".into()),
            enabled: Set(true),
            priority: Set(1),
            created_at: Set(crate::now()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap()
        .id;
        let new_download = |client_id: i32, item: &str, state: &str| NewDownload {
            movie_id,
            movie_profile_id: None,
            indexer_id: None,
            download_client_id: Some(client_id),
            client_download_id: item.into(),
            release_title: "The.Matrix.1999.1080p.BluRay".into(),
            quality_id: 7,
            custom_format_score: 0,
            size: 1_000,
            state: state.into(),
        };

        let imported = create(&db, new_download(qb_client, "Hash-Mixed", "imported"))
            .await
            .unwrap();
        assert_eq!(imported.client_download_id, "hash-mixed");
        let active = create(&db, new_download(qb_client, "HASH-MIXED", "queued"))
            .await
            .unwrap();
        assert_eq!(active.client_download_id, "hash-mixed");
        assert_eq!(
            list_for_client_item(&db, qb_client, "HaSh-MiXeD")
                .await
                .unwrap()
                .len(),
            2
        );
        assert!(
            list_imported_for_clients(&db, &[qb_client])
                .await
                .unwrap()
                .is_empty(),
            "the active row excludes the imported row after case normalization"
        );

        let sab_imported = create(
            &db,
            new_download(sab_client, "SABnzbd_Nzo_Mixed", "imported"),
        )
        .await
        .unwrap();
        assert_eq!(sab_imported.client_download_id, "SABnzbd_Nzo_Mixed");
        let sab_active = create(
            &db,
            new_download(sab_client, "sabnzbd_nzo_mixed", "downloading"),
        )
        .await
        .unwrap();
        assert_eq!(sab_active.client_download_id, "sabnzbd_nzo_mixed");
        assert_eq!(
            list_imported_for_clients(&db, &[sab_client])
                .await
                .unwrap()
                .iter()
                .map(|row| row.download.id)
                .collect::<Vec<_>>(),
            vec![sab_imported.id],
            "SABnzbd active ids match only their exact case"
        );
        assert_eq!(
            list_for_client_item(&db, sab_client, "SABnzbd_Nzo_Mixed")
                .await
                .unwrap()
                .len(),
            1
        );
        assert!(
            list_for_client_item(&db, sab_client, "SABnzbd_NZO_MIXED")
                .await
                .unwrap()
                .is_empty()
        );
    }
}
