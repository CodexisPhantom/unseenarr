//! Sending a searched release to a download client (docs/05-api.md,
//! docs/06-state-machines.md).
//!
//! The release comes from the short-lived search cache (15 minutes by
//! default), so a grab never asks an indexer again and the indexer's
//! download URL stays on the server. The cached acceptance is a snapshot:
//! a grab rechecks the blocklist and whether the movie profile is still
//! wanted (no file, or below its cutoff) against the current database
//! before anything is sent to a client.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};
use unseenarr_core::permission::Permission;
use unseenarr_core::search::{CachedRelease, CachedTarget};
use utoipa::ToSchema;

use crate::AppState;
use crate::access::{ReleaseGrab, Require, ensure_root_folder_access};
use crate::download_clients::{ConnectedClient, connect, qb_error, sab_error};
use crate::error::Problem;

/// SABnzbd's client kind; every other kind speaks qBittorrent.
const SABNZBD: &str = "sabnzbd";
/// The protocol of Usenet releases.
const USENET: &str = "usenet";

/// One lock per movie profile or show, so that the one-active-download
/// guard and the add cannot interleave with another grab of the same
/// profile or show.
#[derive(Debug, Clone, Default)]
pub(crate) struct ProfileLocks {
    locks: Arc<Mutex<HashMap<String, Arc<AsyncMutex<()>>>>>,
}

impl ProfileLocks {
    /// Waits for the turn of `key` (a movie profile or a show); dropping the
    /// guard frees the next caller.
    pub(crate) async fn acquire(&self, key: &str) -> OwnedMutexGuard<()> {
        let lock = {
            let mut locks = self.locks.lock().expect("profile locks");
            Arc::clone(locks.entry(key.to_owned()).or_default())
        };
        lock.lock_owned().await
    }
}

/// Body of `POST /api/v1/releases/grab`.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct GrabRequest {
    /// Release id from a manual search.
    pub id: String,
}

/// The download row a grab created.
#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Grabbed {
    pub download_id: i32,
    pub download_client_id: i32,
    /// The torrent hash, or the nzo id SABnzbd assigned.
    pub client_download_id: String,
}

/// Sends a release of the search cache to the download client that serves the
/// movie, and records the download as `queued`.
#[utoipa::path(
    post,
    path = "/api/v1/releases/grab",
    tag = "releases",
    request_body = GrabRequest,
    responses(
        (status = 200, description = "The release was sent to the download client", body = Grabbed),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "The release id is unknown or the movie is gone", body = Problem),
        (status = 409, description = "The movie profile already has an active download, or no enabled download client serves the movie", body = Problem),
        (status = 422, description = "The profile rejected the release", body = Problem),
        (status = 502, description = "The download client did not accept the release", body = Problem),
    )
)]
pub async fn grab_release(
    caller: Require<ReleaseGrab>,
    State(state): State<AppState>,
    Json(body): Json<GrabRequest>,
) -> Result<Json<Grabbed>, Problem> {
    let release = state
        .search_cache
        .get(&body.id)
        .ok_or_else(Problem::not_found)?;
    let root_folder_id = match &release.target {
        CachedTarget::Movie { movie_id, .. } => {
            let movie = db::movies::find(&state.db, *movie_id)
                .await
                .map_err(failed)?
                .ok_or_else(Problem::not_found)?;
            movie.model.root_folder_id
        }
        CachedTarget::Tv { show_id, .. } => {
            let show = db::shows::find(&state.db, *show_id)
                .await
                .map_err(failed)?
                .ok_or_else(Problem::not_found)?;
            show.root_folder_id
        }
    };
    ensure_root_folder_access(&state, &caller, Permission::ReleaseGrab, root_folder_id).await?;
    grab_cached(&state, &body.id).await.map(Json)
}

/// Grabs a cached release without an HTTP caller: the scheduler and the
/// per-movie search use it. The id is consumed on success.
pub(crate) async fn grab_cached(state: &AppState, id: &str) -> Result<Grabbed, Problem> {
    let release = state.search_cache.get(id).ok_or_else(Problem::not_found)?;
    let grabbed = send_to_client(state, &release).await?;
    // The grab is recorded, so the id is spent: only now is it dropped.
    let _ = state.search_cache.remove(id);
    Ok(grabbed)
}

/// Sends an accepted cached release of a movie to the download client that
/// serves it, and records the download as `queued`. The manual grab and the
/// RSS sync share it.
pub(crate) async fn send_to_client(
    state: &AppState,
    release: &CachedRelease,
) -> Result<Grabbed, Problem> {
    enum Resolved {
        Movie(db::movies::Movie),
        Tv(db::entities::shows::Model),
    }
    let resolved = match &release.target {
        CachedTarget::Movie { movie_id, .. } => Resolved::Movie(
            db::movies::find(&state.db, *movie_id)
                .await
                .map_err(failed)?
                .ok_or_else(Problem::not_found)?,
        ),
        CachedTarget::Tv { show_id, .. } => Resolved::Tv(
            db::shows::find(&state.db, *show_id)
                .await
                .map_err(failed)?
                .ok_or_else(Problem::not_found)?,
        ),
    };
    if !release.accepted {
        return Err(Problem::validation(
            "id",
            "the quality profile rejected this release",
        ));
    }
    // The check, the add and the insert happen under the profile's (or
    // show's) lock, so a second grab cannot pass the guard in between.
    let lock_key = match &release.target {
        CachedTarget::Movie {
            movie_profile_id, ..
        } => format!("movie-profile:{movie_profile_id}"),
        CachedTarget::Tv {
            show_id,
            show_profile_id,
            ..
        } => match show_profile_id {
            Some(link) => format!("show-profile:{link}"),
            None => format!("show:{show_id}"),
        },
    };
    let _guard = state.grabs.acquire(&lock_key).await;
    let already_active = match &release.target {
        CachedTarget::Movie {
            movie_profile_id, ..
        } => db::downloads::has_active_for_profile(&state.db, *movie_profile_id).await,
        CachedTarget::Tv {
            show_profile_id: Some(link),
            ..
        } => db::downloads::has_active_for_show_profile(&state.db, *link).await,
        CachedTarget::Tv { episode_ids, .. } => {
            db::downloads::has_active_for_episodes(&state.db, episode_ids).await
        }
    }
    .map_err(failed)?;
    if already_active {
        let message = match &release.target {
            CachedTarget::Movie { .. } => "The movie profile already has an active download",
            CachedTarget::Tv { .. } => "An episode in this release already has an active download",
        };
        return Err(Problem::conflict("download_exists", message));
    }
    // The cached `accepted` flag is a snapshot from search time and can be
    // stale within the cache TTL: the release may have been blocklisted
    // since, or another download may have imported a file that meets the
    // profile cutoff. Recheck both against the current movie before the
    // client is asked. A cache entry naming a profile the movie no longer
    // has falls through: the insert below fails and the client add is
    // taken back.
    if let CachedTarget::Movie {
        movie_profile_id, ..
    } = &release.target
        && let Resolved::Movie(movie) = &resolved
        && movie
            .profiles
            .iter()
            .any(|profile| profile.id == *movie_profile_id)
    {
        let input = crate::releases::scoring_input(state, movie, Some(*movie_profile_id)).await?;
        let normalized = unseenarr_core::scoring::normalize_release_title(&release.title);
        if input
            .blocklisted
            .iter()
            .any(|title| unseenarr_core::scoring::normalize_release_title(title) == normalized)
        {
            return Err(Problem::validation("id", "the release is on the blocklist"));
        }
        if !unseenarr_core::scoring::wants_file(
            &input.profile,
            input.upgrade_allowed,
            input.existing,
        ) {
            return Err(Problem::validation(
                "id",
                "the movie profile already meets its cutoff",
            ));
        }
    }
    // Every database prerequisite is resolved before the client is asked, so a
    // failure here leaves the client untouched.
    let show_tag_ids = match &resolved {
        Resolved::Tv(show) => db::shows::tag_ids_of(&state.db, show.id)
            .await
            .map_err(failed)?,
        Resolved::Movie(_) => Vec::new(),
    };
    let indexer_id = db::indexers::find(&state.db, release.indexer_id)
        .await
        .map_err(failed)?
        .map(|indexer| indexer.model.id);
    let usenet = release.protocol == USENET;
    let client = db::download_clients::list(&state.db)
        .await
        .map_err(failed)?
        .into_iter()
        .filter(|client| match &resolved {
            Resolved::Movie(movie) => serves_movie(client, &movie.tags),
            Resolved::Tv(_) => serves_movie(client, &show_tag_ids),
        })
        .find(|client| (client.model.kind == SABNZBD) == usenet)
        .ok_or_else(|| {
            let message = match &resolved {
                Resolved::Movie(_) => "No enabled download client serves this movie",
                Resolved::Tv(_) => "No enabled download client serves this show",
            };
            Problem::conflict("no_download_client", message)
        })?;
    let url = release
        .magnet_url
        .clone()
        .or_else(|| release.download_url.clone())
        .ok_or_else(|| Problem::validation("id", "the release has no download link"))?;
    let category = client.model.category.clone();
    let connected = connect(state, &client.model)?;
    let client_download_id = match &connected {
        ConnectedClient::Qbittorrent(qbittorrent) => {
            match qbittorrent.add(&category, &url).await.map_err(qb_error)? {
                Some(hash) => hash,
                // qBittorrent fetches a torrent URL itself and reports no hash,
                // so the torrent is found again in the list of the category.
                None => {
                    let torrents = qbittorrent.torrents(&category).await.map_err(qb_error)?;
                    let wanted = release.info_hash.as_deref().map(str::to_ascii_lowercase);
                    let found = wanted
                        .as_deref()
                        .and_then(|hash| torrents.iter().find(|torrent| torrent.hash == hash))
                        .or_else(|| {
                            torrents
                                .iter()
                                .find(|torrent| torrent.name == release.title)
                        })
                        .ok_or_else(|| {
                            Problem::new(
                                StatusCode::BAD_GATEWAY,
                                "client_torrent_missing",
                                "The client accepted the release but did not list it",
                            )
                        })?;
                    found.hash.clone()
                }
            }
        }
        ConnectedClient::Sabnzbd(sabnzbd) => sabnzbd
            .add(&category, &url, Some(&release.title))
            .await
            .map_err(sab_error)?
            .ok_or_else(|| {
                Problem::new(
                    StatusCode::BAD_GATEWAY,
                    "client_download_id_missing",
                    "SABnzbd accepted the NZB but returned no id",
                )
            })?,
    };
    let size = i64::try_from(release.size.unwrap_or(0)).unwrap_or(i64::MAX);
    let inserted = match &release.target {
        CachedTarget::Movie {
            movie_id,
            movie_profile_id,
        } => {
            db::downloads::create(
                &state.db,
                db::downloads::NewDownload {
                    movie_id: *movie_id,
                    movie_profile_id: Some(*movie_profile_id),
                    indexer_id,
                    download_client_id: Some(client.model.id),
                    client_download_id: client_download_id.clone(),
                    release_title: release.title.clone(),
                    quality_id: release.quality_id,
                    custom_format_score: release.custom_format_score,
                    size,
                    state: "queued".into(),
                },
            )
            .await
        }
        CachedTarget::Tv {
            show_id,
            show_profile_id,
            episode_ids,
            ..
        } => {
            db::downloads::create_for_show(
                &state.db,
                db::downloads::NewShowDownload {
                    show_id: *show_id,
                    show_profile_id: *show_profile_id,
                    episode_ids: episode_ids.clone(),
                    indexer_id,
                    download_client_id: Some(client.model.id),
                    client_download_id: client_download_id.clone(),
                    release_title: release.title.clone(),
                    quality_id: release.quality_id,
                    custom_format_score: release.custom_format_score,
                    size,
                    state: "queued".into(),
                },
            )
            .await
        }
    };
    let download = match inserted {
        Ok(download) => download,
        Err(error) => {
            // The client already holds the release: take it back, so the queue
            // has no orphan and a retry is not refused as a duplicate. But
            // when the insert failed because another download already
            // references this client item (the same release grabbed for a
            // second profile of the movie), the item belongs to that
            // download: leave it in the client.
            let referenced_elsewhere = db::downloads::list_active(&state.db)
                .await
                .map(|rows| {
                    rows.iter().any(|row| {
                        row.download.client_download_id == client_download_id
                            && row.download.download_client_id == Some(client.model.id)
                    })
                })
                .unwrap_or(false);
            if referenced_elsewhere {
                tracing::warn!(
                    client_download_id = %client_download_id,
                    "the client item is referenced by another download; leaving it in the client"
                );
                return Err(failed(error));
            }
            let taken_back = match &connected {
                ConnectedClient::Qbittorrent(qbittorrent) => qbittorrent
                    .delete(
                        &category,
                        std::slice::from_ref(&client_download_id),
                        true,
                        |_| true,
                    )
                    .await
                    .map(|_| ())
                    .map_err(|error| error.to_string()),
                ConnectedClient::Sabnzbd(sabnzbd) => sabnzbd
                    .delete(&category, std::slice::from_ref(&client_download_id), true)
                    .await
                    .map(|_| ())
                    .map_err(|error| error.to_string()),
            };
            if let Err(error) = taken_back {
                tracing::error!(%error, "could not take the release back from the download client");
            }
            return Err(failed(error));
        }
    };
    let data = serde_json::json!({
        "downloadId": download.id,
        "downloadClientId": client.model.id,
        "clientDownloadId": client_download_id,
        "releaseTitle": release.title,
        "indexerId": release.indexer_id,
        "qualityId": release.quality_id,
        "size": release.size,
    });
    let recorded = match &resolved {
        Resolved::Movie(movie) => {
            db::history::record_grabbed(&state.db, movie.model.id, data.to_string()).await
        }
        Resolved::Tv(_) => db::history::record_grabbed_show(&state.db, data.to_string()).await,
    };
    if let Err(error) = recorded {
        // The client already holds the release: a missing activity row must not
        // turn a successful grab into an error.
        tracing::error!(%error, download_id = download.id, "could not record the grab");
    }
    let payload = match &resolved {
        Resolved::Movie(movie) => serde_json::json!({
            "movieId": movie.model.id,
            "movieTitle": movie.model.title,
            "downloadId": download.id,
            "releaseTitle": release.title,
            "indexerId": release.indexer_id,
            "qualityId": release.quality_id,
            "size": release.size,
        }),
        Resolved::Tv(show) => serde_json::json!({
            "showId": show.id,
            "showTitle": show.title,
            "episodeIds": match &release.target {
                CachedTarget::Tv { episode_ids, .. } => episode_ids.clone(),
                CachedTarget::Movie { .. } => Vec::new(),
            },
            "downloadId": download.id,
            "releaseTitle": release.title,
            "indexerId": release.indexer_id,
            "qualityId": release.quality_id,
            "size": release.size,
        }),
    };
    crate::notifications::notify(state, "grabbed", payload).await;
    Ok(Grabbed {
        download_id: download.id,
        download_client_id: client.model.id,
        client_download_id,
    })
}

/// The tag rule (docs/04-database.md): a client without tags serves every
/// movie, one with tags only the movies that share a tag with it.
fn serves_movie(client: &db::download_clients::Client, movie_tags: &[i32]) -> bool {
    client.model.enabled
        && (client.tags.is_empty() || client.tags.iter().any(|tag| movie_tags.contains(tag)))
}

fn failed(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "grab failed");
    Problem::internal()
}
