//! Cross-seed checked releases and source markers (issue #746,
//! docs/04-database.md).

use std::collections::HashMap;

use sea_orm::sea_query::{Expr, OnConflict};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, DbErr, EntityTrait, QueryFilter, QueryOrder,
    Set, SqlErr,
};
use unseenarr_core::seed_obligation::SeedObligation;

use crate::downloads::SeedingDownload;
use crate::entities::{
    cross_seed_sources, cross_seeds, download_clients, downloads, movies, shows,
};

/// What a source download has been searched or scanned for.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SourceTracking {
    pub searched_at: Option<String>,
    pub scanned_at: Option<String>,
}

/// Values of one checked target release.
#[derive(Debug, Clone, PartialEq)]
pub struct NewCrossSeed {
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
    pub match_kind: Option<String>,
    pub state: String,
    pub reason: Option<String>,
    pub seed_obligation: Option<SeedObligation>,
}

/// Every completed or finished source download that may be cross-seeded.
pub async fn list_source_downloads(
    db: &DatabaseConnection,
) -> Result<Vec<downloads::Model>, DbErr> {
    downloads::Entity::find()
        .filter(downloads::Column::State.is_in([
            "completed",
            "importing",
            "importFailed",
            "imported",
        ]))
        .filter(downloads::Column::DownloadClientId.is_not_null())
        .order_by_asc(downloads::Column::Id)
        .all(db)
        .await
}

/// The stored search and scan markers of every source download.
pub async fn source_tracking(
    db: &DatabaseConnection,
) -> Result<HashMap<i32, SourceTracking>, DbErr> {
    Ok(cross_seed_sources::Entity::find()
        .all(db)
        .await?
        .into_iter()
        .map(|row| {
            (
                row.download_id,
                SourceTracking {
                    searched_at: row.searched_at,
                    scanned_at: row.scanned_at,
                },
            )
        })
        .collect())
}

/// Records when the completion-triggered search ran for `download_id`.
pub async fn mark_searched(
    db: &DatabaseConnection,
    download_id: i32,
    at: &str,
) -> Result<(), DbErr> {
    cross_seed_sources::Entity::insert(cross_seed_sources::ActiveModel {
        download_id: Set(download_id),
        searched_at: Set(Some(at.to_owned())),
        scanned_at: Set(None),
        created_at: Set(crate::now()),
    })
    .on_conflict(
        OnConflict::column(cross_seed_sources::Column::DownloadId)
            .update_column(cross_seed_sources::Column::SearchedAt)
            .to_owned(),
    )
    .exec_without_returning(db)
    .await?;
    Ok(())
}

/// Records when the slow scheduled scan last visited `download_id`.
pub async fn mark_scanned(
    db: &DatabaseConnection,
    download_id: i32,
    at: &str,
) -> Result<(), DbErr> {
    cross_seed_sources::Entity::insert(cross_seed_sources::ActiveModel {
        download_id: Set(download_id),
        searched_at: Set(None),
        scanned_at: Set(Some(at.to_owned())),
        created_at: Set(crate::now()),
    })
    .on_conflict(
        OnConflict::column(cross_seed_sources::Column::DownloadId)
            .update_column(cross_seed_sources::Column::ScannedAt)
            .to_owned(),
    )
    .exec_without_returning(db)
    .await?;
    Ok(())
}

/// Whether this source and target release were checked before. A release is
/// checked at most once per source and target indexer.
pub async fn is_checked(
    db: &DatabaseConnection,
    download_client_id: Option<i32>,
    source_hash: &str,
    target_indexer_id: Option<i32>,
    target_guid: &str,
) -> Result<bool, DbErr> {
    let client = match download_client_id {
        Some(id) => cross_seeds::Column::DownloadClientId.eq(id),
        None => cross_seeds::Column::DownloadClientId.is_null(),
    };
    let indexer = match target_indexer_id {
        Some(id) => cross_seeds::Column::TargetIndexerId.eq(id),
        None => cross_seeds::Column::TargetIndexerId.is_null(),
    };
    Ok(cross_seeds::Entity::find()
        .filter(client)
        .filter(cross_seeds::Column::SourceHash.eq(source_hash))
        .filter(indexer)
        .filter(cross_seeds::Column::TargetGuid.eq(target_guid))
        .one(db)
        .await?
        .is_some())
}

/// Inserts one checked release. Returns `None` when the same source, target
/// indexer and GUID were already recorded, including by a concurrent run.
pub async fn insert_checked(
    db: &DatabaseConnection,
    new: NewCrossSeed,
) -> Result<Option<cross_seeds::Model>, DbErr> {
    let now = crate::now();
    let result = cross_seeds::ActiveModel {
        download_client_id: Set(new.download_client_id),
        source_download_id: Set(new.source_download_id),
        source_indexer_id: Set(new.source_indexer_id),
        target_indexer_id: Set(new.target_indexer_id),
        source_hash: Set(new.source_hash),
        source_release_title: Set(new.source_release_title),
        target_indexer_name: Set(new.target_indexer_name),
        target_guid: Set(new.target_guid),
        target_release_title: Set(new.target_release_title),
        target_info_hash: Set(new.target_info_hash),
        target_save_path: Set(new.target_save_path),
        match_kind: Set(new.match_kind),
        state: Set(new.state),
        reason: Set(new.reason),
        seed_obligation: Set(new
            .seed_obligation
            .and_then(|obligation| serde_json::to_value(obligation).ok())),
        created_at: Set(now.clone()),
        updated_at: Set(now),
        ..Default::default()
    }
    .insert(db)
    .await;
    match result {
        Ok(row) => Ok(Some(row)),
        Err(error) if matches!(error.sql_err(), Some(SqlErr::UniqueConstraintViolation(_))) => {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// Updates the state and reason of one checked release.
pub async fn set_state(
    db: &DatabaseConnection,
    id: i32,
    state: &str,
    reason: Option<&str>,
) -> Result<Option<cross_seeds::Model>, DbErr> {
    let Some(existing) = cross_seeds::Entity::find_by_id(id).one(db).await? else {
        return Ok(None);
    };
    let mut active: cross_seeds::ActiveModel = existing.into();
    active.state = Set(state.to_owned());
    active.reason = Set(reason.map(str::to_owned));
    active.updated_at = Set(crate::now());
    let updated = active.update(db).await?;
    Ok(Some(updated))
}

/// Deletes one checked release row. True when a row was removed.
pub async fn delete(db: &DatabaseConnection, id: i32) -> Result<bool, DbErr> {
    Ok(cross_seeds::Entity::delete_by_id(id)
        .exec(db)
        .await?
        .rows_affected
        > 0)
}

/// Every checked release still waiting for its recheck to settle after a
/// restart.
pub async fn list_adding(db: &DatabaseConnection) -> Result<Vec<cross_seeds::Model>, DbErr> {
    cross_seeds::Entity::find()
        .filter(cross_seeds::Column::State.eq("adding"))
        .order_by_asc(cross_seeds::Column::Id)
        .all(db)
        .await
}

/// Every checked release of a source, newest first.
pub async fn list_for_source(
    db: &DatabaseConnection,
    download_client_id: Option<i32>,
    source_hash: &str,
) -> Result<Vec<cross_seeds::Model>, DbErr> {
    let client = match download_client_id {
        Some(id) => cross_seeds::Column::DownloadClientId.eq(id),
        None => cross_seeds::Column::DownloadClientId.is_null(),
    };
    cross_seeds::Entity::find()
        .filter(client)
        .filter(cross_seeds::Column::SourceHash.eq(source_hash))
        .order_by_desc(cross_seeds::Column::Id)
        .all(db)
        .await
}

/// Every cross-seed row, newest first. Used by tests and later listing UI.
pub async fn list_all(db: &DatabaseConnection) -> Result<Vec<cross_seeds::Model>, DbErr> {
    cross_seeds::Entity::find()
        .order_by_desc(cross_seeds::Column::Id)
        .all(db)
        .await
}

/// Every cross-seed row of the given source downloads, oldest first.
pub async fn list_for_source_downloads(
    db: &DatabaseConnection,
    source_download_ids: &[i32],
) -> Result<Vec<cross_seeds::Model>, DbErr> {
    if source_download_ids.is_empty() {
        return Ok(Vec::new());
    }
    cross_seeds::Entity::find()
        .filter(cross_seeds::Column::SourceDownloadId.is_in(source_download_ids.iter().copied()))
        .order_by_asc(cross_seeds::Column::Id)
        .all(db)
        .await
}

/// Cross-seeded torrents in the client with a stored seeding obligation, in
/// the form the seeding page and its alert sweep use.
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
    let rows = cross_seeds::Entity::find()
        .filter(cross_seeds::Column::State.eq("seeding"))
        .filter(cross_seeds::Column::SeedObligation.is_not_null())
        .filter(cross_seeds::Column::TargetInfoHash.is_not_null())
        .filter(cross_seeds::Column::DownloadClientId.is_in(client_ids.iter().copied()))
        .order_by_asc(cross_seeds::Column::Id)
        .all(db)
        .await?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let source_ids: Vec<i32> = rows
        .iter()
        .filter_map(|row| row.source_download_id)
        .collect();
    let source_map: HashMap<i32, downloads::Model> = if source_ids.is_empty() {
        HashMap::new()
    } else {
        downloads::Entity::find()
            .filter(downloads::Column::Id.is_in(source_ids))
            .all(db)
            .await?
            .into_iter()
            .map(|download| (download.id, download))
            .collect()
    };
    let movie_ids: Vec<i32> = source_map.values().filter_map(|row| row.movie_id).collect();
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
    let show_ids: Vec<i32> = source_map.values().filter_map(|row| row.show_id).collect();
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
        .filter_map(|row| {
            let source = row.source_download_id.and_then(|id| source_map.get(&id))?;
            let client = row
                .download_client_id
                .and_then(|id| client_map.get(&id).cloned())?;
            let target_hash = row.target_info_hash.clone()?;
            let (movie_id, show_id, title, year, root_folder_id) =
                if let Some(movie_id) = source.movie_id {
                    let movie = movie_map.get(&movie_id)?;
                    (
                        Some(movie.id),
                        None,
                        movie.title.clone(),
                        movie.year,
                        movie.root_folder_id,
                    )
                } else {
                    let show = show_map.get(&source.show_id?)?;
                    (
                        None,
                        Some(show.id),
                        show.title.clone(),
                        show.year,
                        show.root_folder_id,
                    )
                };
            let mut download = source.clone();
            download.id = row.id;
            download.download_client_id = row.download_client_id;
            download.client_download_id = target_hash;
            download.release_title = row.target_release_title.clone();
            download.indexer_id = row.target_indexer_id;
            download.seed_obligation = row.seed_obligation.clone();
            download.seeding_alert = row.seeding_alert.clone();
            download.seeding_seen = row.seeding_seen;
            download.seeding_met = row.seeding_met;
            download.state = "imported".to_owned();
            Some(SeedingDownload {
                download,
                client,
                movie_id,
                show_id,
                title,
                year,
                root_folder_id,
                indexer_name: Some(row.target_indexer_name),
                cross_seed: true,
                source_download_id: row.source_download_id,
                source_hash: row.source_hash.to_ascii_lowercase(),
            })
        })
        .collect())
}

/// Stores the seeding alert last sent for these cross-seed rows, or clears it.
pub async fn set_seeding_alert(
    db: &DatabaseConnection,
    ids: &[i32],
    alert: Option<&str>,
) -> Result<(), DbErr> {
    if ids.is_empty() {
        return Ok(());
    }
    cross_seeds::Entity::update_many()
        .col_expr(
            cross_seeds::Column::SeedingAlert,
            Expr::value(alert.map(str::to_owned)),
        )
        .filter(cross_seeds::Column::Id.is_in(ids.iter().copied()))
        .exec(db)
        .await?;
    Ok(())
}

/// Records that a sweep saw these cross-seed torrents in the client.
pub async fn mark_seeding_seen(db: &DatabaseConnection, ids: &[i32]) -> Result<(), DbErr> {
    if ids.is_empty() {
        return Ok(());
    }
    cross_seeds::Entity::update_many()
        .col_expr(cross_seeds::Column::SeedingSeen, Expr::value(true))
        .filter(cross_seeds::Column::Id.is_in(ids.iter().copied()))
        .exec(db)
        .await?;
    Ok(())
}

/// Records that the client reported every obligation of these cross-seeds met.
pub async fn mark_seeding_met(db: &DatabaseConnection, ids: &[i32]) -> Result<(), DbErr> {
    if ids.is_empty() {
        return Ok(());
    }
    cross_seeds::Entity::update_many()
        .col_expr(cross_seeds::Column::SeedingSeen, Expr::value(true))
        .col_expr(cross_seeds::Column::SeedingMet, Expr::value(true))
        .filter(cross_seeds::Column::Id.is_in(ids.iter().copied()))
        .exec(db)
        .await?;
    Ok(())
}
