//! Sending a searched release to a download client (docs/05-api.md,
//! docs/06-state-machines.md).
//!
//! The release comes from the short-lived search cache (15 minutes by
//! default), so a grab never asks an indexer again and the indexer's
//! download URL stays on the server. The cached acceptance is a snapshot:
//! a grab rechecks the blocklist and whether the movie profile or the
//! show's covered episodes are still wanted (no file, or below its cutoff)
//! against the current database before anything is sent to a client.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use db::secret::decrypt;
use serde::{Deserialize, Serialize};
use tokio::sync::{
    Mutex as AsyncMutex, OwnedMutexGuard, OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock,
};
use unseenarr_core::custom_format::{
    release_info_from_parsed, release_info_from_parsed_tv, release_language_ids, score_release,
};
use unseenarr_core::indexer::{DownloadedRelease, IndexerRelease};
use unseenarr_core::nzb;
use unseenarr_core::permission::Permission;
use unseenarr_core::qbittorrent::{QbClient, QbError, ShareLimits};
use unseenarr_core::quality::{Quality, SizeCheck};
use unseenarr_core::release as movie_release;
use unseenarr_core::sabnzbd::SabError;
use unseenarr_core::scoring::{Protocol, matched_episode_ids, quality_of};
use unseenarr_core::search::{CachedRelease, CachedTarget};
use unseenarr_core::seed_obligation::{
    SeedObligation, SeedRule, parse_minimum_ratio, parse_seed_time_seconds,
};
use unseenarr_core::torrent;
use unseenarr_core::tv_release;
use utoipa::ToSchema;

use crate::AppState;
use crate::access::{ReleaseGrab, Require, ensure_root_folder_access};
use crate::audit::{Actor, ClientIp, Event, record};
use crate::download_clients::{ConnectedClient, connect, qb_error, sab_error};
use crate::error::Problem;
use crate::indexer_factory::IndexerFactory;

/// The link of a release: the magnet link when there is one, else the torrent
/// or NZB address that the grab fetches before it talks to a client.
pub(crate) fn download_link(release: &CachedRelease) -> Option<&str> {
    release
        .magnet_url
        .as_deref()
        .or(release.download_url.as_deref())
}

/// The message when the release's movie profile or show episodes already have
/// an active download; the grab is refused before the client is asked.
pub(crate) async fn active_download(
    state: &AppState,
    release: &CachedRelease,
) -> Result<Option<&'static str>, Problem> {
    let already_active = match &release.target {
        CachedTarget::Movie {
            movie_profile_id, ..
        } => db::downloads::has_active_for_profile(&state.db, *movie_profile_id).await,
        CachedTarget::Tv {
            show_profile_id: Some(link),
            episode_ids,
            ..
        } => db::downloads::has_active_for_show_profile(&state.db, *link, episode_ids).await,
        CachedTarget::Tv { episode_ids, .. } => {
            db::downloads::has_active_for_episodes(&state.db, episode_ids).await
        }
        CachedTarget::Standalone => Ok(false),
    }
    .map_err(failed)?;
    Ok(already_active.then_some(match &release.target {
        CachedTarget::Movie { .. } => "The movie profile already has an active download",
        CachedTarget::Tv { .. } => "An episode in this release already has an active download",
        CachedTarget::Standalone => "The release already has an active download",
    }))
}

/// SABnzbd's client kind; every other kind speaks qBittorrent.
const SABNZBD: &str = "sabnzbd";
/// qBittorrent's client kind, whose info hashes are stored lower case.
const QBITTORRENT: &str = "qbittorrent";
/// The protocol of Usenet releases.
const USENET: &str = "usenet";
/// The download client category for free-text grabs with no library match.
/// Importer and queue only look at the client's configured category, so a
/// release here is never picked up by the importer.
pub const STANDALONE_CATEGORY: &str = "unseenarr-search";
/// Listings to try while qBittorrent fetches a torrent URL itself.
const ADDED_TORRENT_ATTEMPTS: usize = 10;
/// Pause between two listings of the category.
const ADDED_TORRENT_DELAY: Duration = Duration::from_millis(500);
/// Most sources or releases one logical grab tries before it stops.
pub(crate) const MAX_GRAB_ATTEMPTS: usize = 5;

/// Remaining source attempts in one logical grab.
pub(crate) struct GrabAttempts {
    remaining: usize,
}

impl GrabAttempts {
    pub(crate) fn new() -> Self {
        Self {
            remaining: MAX_GRAB_ATTEMPTS,
        }
    }

    pub(crate) fn exhausted(&self) -> bool {
        self.remaining == 0
    }

    pub(crate) fn take(&mut self) -> bool {
        if self.remaining == 0 {
            false
        } else {
            self.remaining -= 1;
            true
        }
    }
}

/// A failed grab attempt. `retry` is true only when the source can be
/// replaced by another source or release without risking a second download.
#[derive(Debug)]
pub(crate) struct GrabFailure {
    pub(crate) problem: Problem,
    pub(crate) retry: bool,
}

impl GrabFailure {
    fn retry(problem: Problem) -> Self {
        Self {
            problem,
            retry: true,
        }
    }

    fn stop(problem: Problem) -> Self {
        Self {
            problem,
            retry: false,
        }
    }

    pub(crate) fn into_problem(self) -> Problem {
        self.problem
    }
}

fn qb_add_failure(error: QbError, listing_without_expected: bool) -> GrabFailure {
    match error {
        QbError::Release(_) => GrabFailure::retry(qb_error(error)),
        QbError::Rejected if listing_without_expected => GrabFailure::retry(qb_error(error)),
        error => GrabFailure::stop(qb_error(error)),
    }
}

fn sab_add_failure(error: SabError) -> GrabFailure {
    if matches!(error, SabError::Release(_)) {
        GrabFailure::retry(sab_error(error))
    } else {
        GrabFailure::stop(sab_error(error))
    }
}

/// Lock key for one movie title, shared by grabs and deletes of that movie.
/// The `title:` prefix keeps it apart from the profile and client keys.
pub(crate) fn movie_title_lock_key(id: i32) -> String {
    format!("title:movie:{id}")
}

/// Lock key for one show title, shared by grabs and deletes of that show.
/// The `title:` prefix keeps it apart from the profile and client keys.
pub(crate) fn show_title_lock_key(id: i32) -> String {
    format!("title:show:{id}")
}

/// Lock keys for one folder and its ancestors in a root folder, shared by
/// create checks and the compat deletes that discard folders. Every ancestor
/// is locked for reading and the folder itself for writing, so equal or
/// nested folders exclude each other while sibling folders do not.
pub(crate) fn folder_lock_keys(root_folder_id: i32, folder_name: &str) -> Vec<String> {
    let key = unseenarr_core::root_folder::folder_key(folder_name);
    let parts: Vec<&str> = key.split('/').filter(|part| !part.is_empty()).collect();
    if parts.is_empty() {
        return vec![format!("folder:{root_folder_id}:{key}")];
    }
    let mut keys = Vec::with_capacity(parts.len());
    let mut prefix = String::new();
    for part in parts {
        if !prefix.is_empty() {
            prefix.push('/');
        }
        prefix.push_str(part);
        keys.push(format!("folder:{root_folder_id}:{prefix}"));
    }
    keys
}

enum FolderLockGuardKind {
    Read { _guard: OwnedRwLockReadGuard<()> },
    Write { _guard: OwnedRwLockWriteGuard<()> },
}

/// Holds the shared ancestor locks and the exclusive folder lock of one
/// [`ProfileLocks::acquire_folder`] call until dropped.
pub(crate) struct FolderLockGuard {
    _guards: Vec<FolderLockGuardKind>,
}

/// One lock per title, movie profile, show, show folder or download client,
/// so that the one-active-download guard, the add and a rollback cannot
/// interleave with another grab of the same title, profile, show or client,
/// and a grab cannot interleave with a delete of the same title.
///
/// Callers take the locks in one order: title, then folder or profile or
/// show, then client.
#[derive(Debug, Clone, Default)]
pub(crate) struct ProfileLocks {
    locks: Arc<Mutex<HashMap<String, Arc<AsyncMutex<()>>>>>,
    folder_locks: Arc<Mutex<HashMap<String, Arc<RwLock<()>>>>>,
}

impl ProfileLocks {
    /// Waits for the turn of `key` (a title, movie profile, show or download
    /// client); dropping the guard frees the next caller.
    pub(crate) async fn acquire(&self, key: &str) -> OwnedMutexGuard<()> {
        let lock = {
            let mut locks = self.locks.lock().expect("profile locks");
            Arc::clone(locks.entry(key.to_owned()).or_default())
        };
        lock.lock_owned().await
    }

    /// Takes the turn of `key` only when it is free. A poll sweep uses this
    /// to skip work it retries on a later poll instead of waiting for a grab
    /// that holds the client lock across its client calls.
    pub(crate) fn try_acquire(&self, key: &str) -> Option<OwnedMutexGuard<()>> {
        let lock = {
            let mut locks = self.locks.lock().expect("profile locks");
            Arc::clone(locks.entry(key.to_owned()).or_default())
        };
        lock.try_lock_owned().ok()
    }

    /// Locks one folder against equal or nested folders in the same root
    /// folder. Ancestors are locked for reading, the folder itself for
    /// writing, from the top down.
    pub(crate) async fn acquire_folder(
        &self,
        root_folder_id: i32,
        folder_name: &str,
    ) -> FolderLockGuard {
        self.acquire_folders(&[(root_folder_id, folder_name.to_owned())])
            .await
    }

    /// Locks several folders in one call. Every folder's ancestors are
    /// locked for reading and the folder itself for writing; a key that is
    /// both an ancestor and a target is locked for writing. All keys are
    /// taken in one sorted order so two moves that touch the same folders
    /// cannot deadlock.
    pub(crate) async fn acquire_folders(&self, folders: &[(i32, String)]) -> FolderLockGuard {
        let mut modes: BTreeMap<String, bool> = BTreeMap::new();
        for (root_folder_id, folder_name) in folders {
            let keys = folder_lock_keys(*root_folder_id, folder_name);
            let last = keys.len().saturating_sub(1);
            for (index, key) in keys.into_iter().enumerate() {
                let write = index == last;
                let mode = modes.entry(key).or_insert(false);
                *mode = *mode || write;
            }
        }
        let mut guards = Vec::with_capacity(modes.len());
        for (key, write) in modes {
            let lock = {
                let mut locks = self.folder_locks.lock().expect("folder locks");
                Arc::clone(locks.entry(key).or_default())
            };
            if write {
                guards.push(FolderLockGuardKind::Write {
                    _guard: lock.write_owned().await,
                });
            } else {
                guards.push(FolderLockGuardKind::Read {
                    _guard: lock.read_owned().await,
                });
            }
        }
        FolderLockGuard { _guards: guards }
    }
}

/// The lock key for one download client's listing, add, insert and
/// rollback. A grab holds its title lock, then its profile or show lock, and
/// this lock last; callers that only take this lock cannot deadlock with a
/// grab.
pub(crate) fn client_lock_key(client_id: i32) -> String {
    format!("client:{client_id}")
}

/// The lock key for one cached release id. It is taken before the title lock
/// and held across the cache lookup, the client add and the cache removal,
/// so two grabs of the same id cannot both send.
pub(crate) fn release_lock_key(id: &str) -> String {
    format!("release:{id}")
}

/// Body of `POST /api/v1/releases/grab`.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct GrabRequest {
    /// Release id from a manual search or a free-text search result.
    pub id: String,
    /// Match a free-text result to this library movie. The grab then uses
    /// the movie's client category and profile and is imported normally.
    #[serde(default)]
    pub movie_id: Option<i32>,
    /// Match a free-text result to this library show. The grab then uses
    /// the show's client category and profile and is imported normally.
    #[serde(default)]
    pub show_id: Option<i32>,
}

/// The download row a grab created, or the client id for a free-text grab
/// with no library match.
#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Grabbed {
    /// The download row created; absent for a grab with no library match.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub download_id: Option<i32>,
    pub download_client_id: i32,
    /// The torrent hash, or the nzo id SABnzbd assigned.
    pub client_download_id: String,
}

/// Sends a cached release to a download client.
///
/// A manual search result uses the movie or show of its library target and
/// records a download row for the importer. A free-text result with no
/// library target needs `queue:manage` on all libraries, goes to the
/// standalone category and writes no download row. A free-text result with
/// `movieId` or `showId` is scored against that title and imported normally.
#[utoipa::path(
    post,
    path = "/api/v1/releases/grab",
    tag = "releases",
    request_body = GrabRequest,
    responses(
        (status = 200, description = "The release was sent to the download client", body = Grabbed),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "The release id is unknown or the movie or show is gone", body = Problem),
        (status = 409, description = "The title profile already has an active download, the download client already has an active download for the release, or no enabled download client serves the release", body = Problem),
        (status = 422, description = "The profile rejected the release or the request is invalid", body = Problem),
        (status = 429, description = "The indexer grab limit is reached", body = Problem),
        (status = 502, description = "The indexer did not return a usable release file, or the download client did not accept the release", body = Problem),
    )
)]
pub async fn grab_release(
    caller: Require<ReleaseGrab>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<GrabRequest>,
) -> Result<Json<Grabbed>, Problem> {
    if body.movie_id.is_some() && body.show_id.is_some() {
        return Err(Problem::validation(
            "movieId",
            "set only one of movieId and showId",
        ));
    }
    let release = state
        .search_cache
        .get(&body.id)
        .ok_or_else(Problem::not_found)?;
    let actor = crate::events::actor_of(&caller);
    let source = db::indexer_history::Source::Interactive;
    let standalone = matches!(release.target, CachedTarget::Standalone);
    if !standalone && (body.movie_id.is_some() || body.show_id.is_some()) {
        return Err(Problem::validation(
            "movieId",
            "the release already has a library target",
        ));
    }
    let grabbed = if standalone {
        if let Some(movie_id) = body.movie_id {
            let movie = db::movies::find(&state.db, movie_id)
                .await
                .map_err(failed)?
                .ok_or_else(Problem::not_found)?;
            ensure_root_folder_access(
                &state,
                &caller,
                Permission::ReleaseGrab,
                movie.model.root_folder_id,
            )
            .await?;
            let matched = matched_movie_release(&state, &release, &movie).await?;
            grab_matched_cached(&state, &body.id, matched, &actor, source).await?
        } else if let Some(show_id) = body.show_id {
            let show = db::shows::find(&state.db, show_id)
                .await
                .map_err(failed)?
                .ok_or_else(Problem::not_found)?;
            ensure_root_folder_access(
                &state,
                &caller,
                Permission::ReleaseGrab,
                show.root_folder_id,
            )
            .await?;
            let matched = matched_show_release(&state, &release, &show).await?;
            grab_matched_cached(&state, &body.id, matched, &actor, source).await?
        } else {
            if !caller.has_all_libraries(Permission::QueueManage) {
                return Err(Problem::forbidden(Permission::QueueManage));
            }
            grab_standalone_cached(&state, &body.id, &actor, source).await?
        }
    } else {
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
            CachedTarget::Standalone => return Err(Problem::not_found()),
        };
        ensure_root_folder_access(&state, &caller, Permission::ReleaseGrab, root_folder_id).await?;
        grab_cached(&state, &body.id, &actor, source).await?
    };

    let mut data = serde_json::json!({
        "releaseTitle": release.title,
        "indexerId": release.indexer_id,
        "downloadClientId": grabbed.download_client_id,
        "clientDownloadId": grabbed.client_download_id,
        "standalone": standalone && body.movie_id.is_none() && body.show_id.is_none(),
    });
    if let Some(download_id) = grabbed.download_id {
        data["downloadId"] = serde_json::json!(download_id);
    }
    if let Some(movie_id) = body.movie_id {
        data["movieId"] = serde_json::json!(movie_id);
    }
    if let Some(show_id) = body.show_id {
        data["showId"] = serde_json::json!(show_id);
    }
    let event = match grabbed.download_id {
        Some(download_id) => Event::new("release.grabbed").target("download", download_id),
        None => Event::new("release.grabbed").target("indexer", release.indexer_id),
    }
    .data(data);
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;

    Ok(Json(grabbed))
}

/// Turns a free-text release into one scored against the movie's primary
/// profile so the normal grab path records and imports it under that movie.
async fn matched_movie_release(
    state: &AppState,
    release: &CachedRelease,
    movie: &db::movies::Movie,
) -> Result<CachedRelease, Problem> {
    let profile = movie
        .profiles
        .iter()
        .find(|profile| profile.is_primary)
        .or_else(|| movie.profiles.first())
        .ok_or_else(|| Problem::validation("movieId", "the movie has no quality profile"))?;
    let input = crate::releases::scoring_input(state, movie, Some(profile.id)).await?;
    let parsed = movie_release::parse(&release.title);
    let quality = quality_of(&parsed);
    let language_ids =
        release_language_ids(&parsed.languages, movie.model.original_language.as_deref());
    let size_bytes = release
        .size
        .and_then(|size| i64::try_from(size).ok())
        .unwrap_or(0);
    let info = release_info_from_parsed(
        &release.title,
        &parsed,
        &language_ids,
        size_bytes,
        &release.indexer_flags,
        Some(movie.model.year),
    );
    let custom_format_score = score_release(&input.scored_formats, &info);
    let mut matched = release.clone();
    matched.target = CachedTarget::Movie {
        movie_id: movie.model.id,
        movie_profile_id: profile.id,
    };
    matched.quality_id = quality.id();
    matched.custom_format_score = custom_format_score;
    matched.accepted = true;
    matched.group = Vec::new();
    Ok(matched)
}

/// Turns a free-text release into one for the episodes it covers on the show,
/// using the show's primary profile like a TV search.
async fn matched_show_release(
    state: &AppState,
    release: &CachedRelease,
    show: &db::entities::shows::Model,
) -> Result<CachedRelease, Problem> {
    let parsed = tv_release::parse(&release.title);
    let episodes = db::shows::episodes_of(&state.db, show.id)
        .await
        .map_err(failed)?;
    let episode_refs = crate::tv_releases::tv_episode_refs(&episodes);
    let episode_ids = matched_episode_ids(&parsed, &episode_refs);
    if episode_ids.is_empty() {
        return Err(Problem::validation(
            "showId",
            "the release matches no episode of the show",
        ));
    }
    let input = crate::tv_releases::tv_scoring_input(state, show.id, None).await?;
    let language_ids = release_language_ids(&parsed.languages, show.original_language.as_deref());
    let size_bytes = release
        .size
        .and_then(|size| i64::try_from(size).ok())
        .unwrap_or(0);
    let info = release_info_from_parsed_tv(
        &release.title,
        &parsed,
        &language_ids,
        size_bytes,
        &release.indexer_flags,
    );
    let custom_format_score = score_release(&input.scored_formats, &info);
    let mut matched = release.clone();
    matched.target = CachedTarget::Tv {
        show_id: show.id,
        episode_ids,
        quality_profile_id: input.quality_profile_id,
        show_profile_id: input.show_profile_id,
    };
    matched.quality_id = parsed.quality.id();
    matched.custom_format_score = custom_format_score;
    matched.accepted = true;
    matched.group = Vec::new();
    Ok(matched)
}

/// Stores a matched copy of a free-text release under a fresh id and runs the
/// normal grab path. The original free-text cache id is spent on success.
async fn grab_matched_cached(
    state: &AppState,
    original_id: &str,
    matched: CachedRelease,
    actor: &str,
    source: db::indexer_history::Source,
) -> Result<Grabbed, Problem> {
    let _guard = state.grabs.acquire(&release_lock_key(original_id)).await;
    if state.search_cache.get(original_id).is_none() {
        return Err(Problem::not_found());
    }
    let id = crate::auth::hex(&rand::random::<[u8; 16]>());
    state.search_cache.insert(id.clone(), matched);
    match grab_cached(state, &id, actor, source).await {
        Ok(grabbed) => {
            let _ = state.search_cache.remove(original_id);
            Ok(grabbed)
        }
        Err(problem) => {
            let _ = state.search_cache.remove(&id);
            Err(problem)
        }
    }
}

/// Grabs a free-text release with no library match into the standalone client
/// category. The cache id is consumed on success and no download row is
/// written, so the importer never sees it.
async fn grab_standalone_cached(
    state: &AppState,
    id: &str,
    actor: &str,
    source: db::indexer_history::Source,
) -> Result<Grabbed, Problem> {
    let _guard = state.grabs.acquire(&release_lock_key(id)).await;
    let release = state.search_cache.get(id).ok_or_else(Problem::not_found)?;
    let mut attempts = GrabAttempts::new();
    let result = send_standalone_to_client(state, &release, actor, source, &mut attempts)
        .await
        .map_err(GrabFailure::into_problem);
    if result.is_ok() {
        let _ = state.search_cache.remove(id);
    }
    result
}

/// Sends a free-text release with no library target to the chosen client's
/// standalone category and records the indexer grab history row.
async fn send_standalone_to_client(
    state: &AppState,
    release: &CachedRelease,
    actor: &str,
    source: db::indexer_history::Source,
    attempts: &mut GrabAttempts,
) -> Result<Grabbed, GrabFailure> {
    let indexer = db::indexers::find(&state.db, release.indexer_id)
        .await
        .map_err(|error| GrabFailure::stop(failed(error)))?;
    let usenet = release.protocol == USENET;
    let clients = db::download_clients::list(&state.db)
        .await
        .map_err(|error| GrabFailure::stop(failed(error)))?;
    let client = choose_client(&clients, usenet, &[]).ok_or_else(|| {
        GrabFailure::stop(Problem::conflict(
            "no_download_client",
            "No enabled download client serves this release",
        ))
    })?;
    if download_link(release).is_none() {
        return Err(GrabFailure::retry(Problem::validation(
            "id",
            "the release has no download link",
        )));
    }
    let connected = connect(state, &client.model).map_err(GrabFailure::stop)?;
    let contacts_indexer = delivery_contacts_indexer(release, indexer.as_ref());
    let keep_for_manual = source == db::indexer_history::Source::Automatic
        && crate::indexer_ranking::enabled(state).await;
    if let Some(stored) = indexer.as_ref()
        && let Some(limit) =
            crate::indexer_limits::reserve_grab(state, &stored.model, keep_for_manual)
    {
        let mut problem = Problem::new(
            StatusCode::TOO_MANY_REQUESTS,
            "indexer_grab_limit",
            "The indexer grab limit is reached",
        );
        problem.detail = Some(limit.message);
        return Err(GrabFailure::retry(problem));
    }
    if !attempts.take() {
        if let Some(stored) = indexer.as_ref() {
            crate::indexer_limits::refund_grab(state, &stored.model);
        }
        return Err(GrabFailure::stop(Problem::internal()));
    }
    let started = Instant::now();
    let result: Result<Grabbed, GrabFailure> = async {
        let delivery = fetch_delivery(state, release, indexer.as_ref())
            .await
            .map_err(GrabFailure::retry)?;
        let category = STANDALONE_CATEGORY.to_owned();
        let client_guard = state.grabs.acquire(&client_lock_key(client.model.id)).await;
        let (client_download_id, _added_by_grab) = add_to_client(
            state,
            &connected,
            client.model.id,
            release,
            &delivery,
            &category,
            indexer.as_ref(),
            false,
        )
        .await?;
        drop(client_guard);
        crate::events::emit(
            state,
            "release.grabbed",
            serde_json::json!({
                "standalone": true,
                "releaseTitle": release.title,
                "indexerId": release.indexer_id,
                "downloadClientId": client.model.id,
                "clientDownloadId": client_download_id,
            }),
            actor,
            Some(&format!(
                "standalone:{}:{}",
                client.model.id, client_download_id
            )),
        )
        .await;
        Ok(Grabbed {
            download_id: None,
            download_client_id: client.model.id,
            client_download_id,
        })
    }
    .await;
    if let Err(failure) = &result
        && should_refund_grab(&failure.problem, contacts_indexer)
        && let Some(stored) = indexer.as_ref()
    {
        crate::indexer_limits::refund_grab(state, &stored.model);
    }
    crate::indexer_history::record_grab(
        &state.indexer_history,
        indexer.as_ref().map(|indexer| indexer.model.id),
        &release.indexer_name,
        source,
        started,
        result.is_ok(),
    );
    result
}

/// Grabs a cached release without an HTTP caller: the scheduler and the
/// per-movie search use it. The id is consumed on success.
pub(crate) async fn grab_cached(
    state: &AppState,
    id: &str,
    actor: &str,
    source: db::indexer_history::Source,
) -> Result<Grabbed, Problem> {
    let _guard = state.grabs.acquire(&release_lock_key(id)).await;
    let mut attempts = GrabAttempts::new();
    grab_group(state, id, actor, source, &mut attempts)
        .await
        .map_err(GrabFailure::into_problem)
}

/// Tries accepted releases in ranked order, each with the other accepted
/// sources of its group, within one attempt budget. Returns the index of the
/// release that succeeded.
pub(crate) async fn grab_first_accepted(
    state: &AppState,
    release_ids: &[&str],
    actor: &str,
    source: db::indexer_history::Source,
) -> Result<Option<(usize, Grabbed)>, Problem> {
    let mut attempts = GrabAttempts::new();
    let mut last = None;
    for (index, id) in release_ids.iter().enumerate() {
        let _guard = state.grabs.acquire(&release_lock_key(id)).await;
        match grab_group(state, id, actor, source, &mut attempts).await {
            Ok(grabbed) => return Ok(Some((index, grabbed))),
            Err(GrabFailure {
                problem,
                retry: true,
            }) => last = Some(problem),
            Err(GrabFailure {
                problem,
                retry: false,
            }) => return Err(problem),
        }
        if attempts.exhausted() {
            break;
        }
    }
    match last {
        Some(problem) => Err(problem),
        None => Ok(None),
    }
}

/// Tries the requested cached source, then the other accepted sources of its
/// group in order, until one succeeds, an attempt stops the chain, or the
/// budget runs out. A successful grab spends the requested and used ids.
async fn grab_group(
    state: &AppState,
    id: &str,
    actor: &str,
    source: db::indexer_history::Source,
    attempts: &mut GrabAttempts,
) -> Result<Grabbed, GrabFailure> {
    let primary = state
        .search_cache
        .get(id)
        .ok_or_else(|| GrabFailure::retry(Problem::not_found()))?;
    if !primary.accepted {
        return Err(GrabFailure::stop(Problem::validation(
            "id",
            "the quality profile rejected this release",
        )));
    }
    let mut candidate_ids = Vec::with_capacity(primary.group.len().max(1));
    candidate_ids.push(id.to_owned());
    for sibling in &primary.group {
        if candidate_ids.iter().any(|seen| seen == sibling) {
            continue;
        }
        if let Some(release) = state.search_cache.get(sibling)
            && release.accepted
        {
            candidate_ids.push(sibling.clone());
        }
    }
    let mut last = None;
    for candidate_id in candidate_ids {
        if attempts.exhausted() {
            break;
        }
        let Some(release) = state.search_cache.get(&candidate_id) else {
            continue;
        };
        match send_to_client(state, &release, actor, source, attempts).await {
            Ok(grabbed) => {
                let _ = state.search_cache.remove(id);
                let _ = state.search_cache.remove(&candidate_id);
                return Ok(grabbed);
            }
            Err(GrabFailure {
                problem,
                retry: true,
            }) => last = Some(problem),
            Err(GrabFailure {
                problem,
                retry: false,
            }) => return Err(GrabFailure::stop(problem)),
        }
    }
    Err(match last {
        Some(problem) => GrabFailure::retry(problem),
        None => GrabFailure::retry(Problem::not_found()),
    })
}

/// Sends an accepted cached release of a movie to the download client that
/// serves it, and records the download as `queued`. The manual grab and the
/// RSS sync share it.
pub(crate) async fn send_to_client(
    state: &AppState,
    release: &CachedRelease,
    actor: &str,
    source: db::indexer_history::Source,
    attempts: &mut GrabAttempts,
) -> Result<Grabbed, GrabFailure> {
    let indexer = db::indexers::find(&state.db, release.indexer_id)
        .await
        .map_err(|error| GrabFailure::stop(failed(error)))?;
    send_to_client_inner(state, release, actor, indexer, source, attempts).await
}

async fn send_to_client_inner(
    state: &AppState,
    release: &CachedRelease,
    actor: &str,
    indexer: Option<db::indexers::Indexer>,
    source: db::indexer_history::Source,
    attempts: &mut GrabAttempts,
) -> Result<Grabbed, GrabFailure> {
    enum Resolved {
        Movie(db::movies::Movie),
        Tv(db::entities::shows::Model),
    }
    // The title lock comes before the profile lock and stays held through
    // the client add and the insert, so a delete of the same title cannot
    // remove the row this grab creates.
    let title_key = match &release.target {
        CachedTarget::Movie { movie_id, .. } => movie_title_lock_key(*movie_id),
        CachedTarget::Tv { show_id, .. } => show_title_lock_key(*show_id),
        CachedTarget::Standalone => return Err(GrabFailure::stop(Problem::internal())),
    };
    let _title_guard = state.grabs.acquire(&title_key).await;
    let resolved = match &release.target {
        CachedTarget::Movie { movie_id, .. } => Resolved::Movie(
            db::movies::find(&state.db, *movie_id)
                .await
                .map_err(|error| GrabFailure::stop(failed(error)))?
                .ok_or_else(|| GrabFailure::stop(Problem::not_found()))?,
        ),
        CachedTarget::Tv { show_id, .. } => Resolved::Tv(
            db::shows::find(&state.db, *show_id)
                .await
                .map_err(|error| GrabFailure::stop(failed(error)))?
                .ok_or_else(|| GrabFailure::stop(Problem::not_found()))?,
        ),
        CachedTarget::Standalone => return Err(GrabFailure::stop(Problem::internal())),
    };
    if !release.accepted {
        return Err(GrabFailure::stop(Problem::validation(
            "id",
            "the quality profile rejected this release",
        )));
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
        CachedTarget::Standalone => return Err(GrabFailure::stop(Problem::internal())),
    };
    let _guard = state.grabs.acquire(&lock_key).await;
    if let Some(message) = active_download(state, release)
        .await
        .map_err(GrabFailure::stop)?
    {
        return Err(GrabFailure::stop(Problem::conflict(
            "download_exists",
            message,
        )));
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
        let input = crate::releases::scoring_input(state, movie, Some(*movie_profile_id))
            .await
            .map_err(GrabFailure::stop)?;
        let normalized = unseenarr_core::scoring::normalize_release_title(&release.title);
        if input
            .blocklisted
            .iter()
            .any(|title| unseenarr_core::scoring::normalize_release_title(title) == normalized)
        {
            return Err(GrabFailure::stop(Problem::validation(
                "id",
                "the release is on the blocklist",
            )));
        }
        let quality = Quality::from_id(release.quality_id).unwrap_or(Quality::Unknown);
        if let (Some(limits), Some(size)) = (input.size_limits.get(&quality), release.size) {
            let runtime = movie
                .model
                .runtime
                .and_then(|minutes| u32::try_from(minutes).ok());
            match limits.check(size, runtime) {
                SizeCheck::Within => {}
                SizeCheck::TooSmall => {
                    return Err(GrabFailure::stop(Problem::validation(
                        "id",
                        "the release is below the profile's minimum size",
                    )));
                }
                SizeCheck::TooLarge => {
                    return Err(GrabFailure::stop(Problem::validation(
                        "id",
                        "the release is above the profile's maximum size",
                    )));
                }
            }
        }
        if let Some(existing) = input.existing {
            if !input.upgrade_allowed {
                return Err(GrabFailure::stop(Problem::validation(
                    "id",
                    "the movie profile does not allow upgrades",
                )));
            }
            let parsed = unseenarr_core::release::parse(&release.title);
            let version = parsed.version;
            let release_score = if existing.indexer_flags_known {
                release.custom_format_score
            } else {
                let language_ids = unseenarr_core::custom_format::release_language_ids(
                    &parsed.languages,
                    movie.model.original_language.as_deref(),
                );
                let size_bytes = release
                    .size
                    .and_then(|size| i64::try_from(size).ok())
                    .unwrap_or(0);
                let mut info = unseenarr_core::custom_format::release_info_from_parsed(
                    &release.title,
                    &parsed,
                    &language_ids,
                    size_bytes,
                    &[],
                    Some(movie.model.year),
                );
                info.indexer_flags = None;
                unseenarr_core::custom_format::score_release(&input.scored_formats, &info)
            };
            if !unseenarr_core::scoring::release_upgrades_file(
                &input.profile,
                input.upgrade_allowed,
                existing,
                quality,
                release_score,
                version,
            ) {
                let message = if unseenarr_core::scoring::below_cutoff(&input.profile, existing) {
                    "the release does not upgrade the existing movie file"
                } else {
                    "the movie profile already meets its cutoff"
                };
                return Err(GrabFailure::stop(Problem::validation("id", message)));
            }
        }
    }
    if let CachedTarget::Tv {
        show_id,
        episode_ids,
        quality_profile_id,
        show_profile_id,
    } = &release.target
        && let Resolved::Tv(show) = &resolved
    {
        let blocklisted = db::downloads::blocklisted_titles_for_show(&state.db, *show_id)
            .await
            .map_err(|error| GrabFailure::stop(failed(error)))?;
        let normalized = unseenarr_core::scoring::normalize_release_title(&release.title);
        if blocklisted
            .iter()
            .any(|title| unseenarr_core::scoring::normalize_release_title(title) == normalized)
        {
            return Err(GrabFailure::stop(Problem::validation(
                "id",
                "the release is on the blocklist",
            )));
        }
        ensure_tv_release_is_wanted(
            state,
            show,
            episode_ids,
            *quality_profile_id,
            *show_profile_id,
            release,
        )
        .await
        .map_err(GrabFailure::stop)?;
    }
    // Every database prerequisite is resolved before the client is asked, so a
    // failure here leaves the client untouched.
    let show_tag_ids = match &resolved {
        Resolved::Tv(show) => db::shows::tag_ids_of(&state.db, show.id)
            .await
            .map_err(|error| GrabFailure::stop(failed(error)))?,
        Resolved::Movie(_) => Vec::new(),
    };
    let indexer_id = indexer.as_ref().map(|indexer| indexer.model.id);
    let usenet = release.protocol == USENET;
    let clients = db::download_clients::list(&state.db)
        .await
        .map_err(|error| GrabFailure::stop(failed(error)))?;
    let target_tag_ids = match &resolved {
        Resolved::Movie(movie) => &movie.tags,
        Resolved::Tv(_) => &show_tag_ids,
    };
    let client = choose_client(&clients, usenet, target_tag_ids).ok_or_else(|| {
        let message = match &resolved {
            Resolved::Movie(_) => "No enabled download client serves this movie",
            Resolved::Tv(_) => "No enabled download client serves this show",
        };
        GrabFailure::stop(Problem::conflict("no_download_client", message))
    })?;
    if download_link(release).is_none() {
        return Err(GrabFailure::retry(Problem::validation(
            "id",
            "the release has no download link",
        )));
    }
    // A failure to build the client is a refusal before any fetch or add
    // starts, so it neither spends an attempt nor writes a grab history row.
    let connected = connect(state, &client.model).map_err(GrabFailure::stop)?;
    let contacts_indexer = delivery_contacts_indexer(release, indexer.as_ref());
    let keep_for_manual = source == db::indexer_history::Source::Automatic
        && crate::indexer_ranking::enabled(state).await;
    if let Some(stored) = indexer.as_ref()
        && let Some(limit) =
            crate::indexer_limits::reserve_grab(state, &stored.model, keep_for_manual)
    {
        let mut problem = Problem::new(
            StatusCode::TOO_MANY_REQUESTS,
            "indexer_grab_limit",
            "The indexer grab limit is reached",
        );
        problem.detail = Some(limit.message);
        return Err(GrabFailure::retry(problem));
    }
    if !attempts.take() {
        if let Some(stored) = indexer.as_ref() {
            crate::indexer_limits::refund_grab(state, &stored.model);
        }
        return Err(GrabFailure::stop(Problem::internal()));
    }
    // One source attempt writes one grab history row once it starts fetching
    // the release file or adding it to the client. The title and profile (or
    // show) locks stay held across the fetch below: narrowing them to the
    // client add would let another grab pass the active-download recheck while
    // the file is in flight and let a delete of the same title remove the row
    // this grab later inserts.
    let started = Instant::now();
    let result: Result<Grabbed, GrabFailure> = async {
        let delivery = fetch_delivery(state, release, indexer.as_ref())
            .await
            .map_err(GrabFailure::retry)?;
        let seed_obligation = grab_seed_obligation(state, release, indexer.as_ref()).await;
        let category = client.model.category.clone();
        // The per-client lock serializes the listing, add, insert and rollback.
        // Grabs for different profiles hold different profile locks, so without
        // this lock one could delete a torrent another grab is recording.
        let client_guard = state.grabs.acquire(&client_lock_key(client.model.id)).await;
        let (client_download_id, added_by_grab) = add_to_client(
            state,
            &connected,
            client.model.id,
            release,
            &delivery,
            &category,
            indexer.as_ref(),
            true,
        )
        .await?;
        // A hash learned only from the client (a torrent URL without an indexer
        // info hash) still has to respect a row that already references it.
        let existing =
            db::downloads::list_for_client_item(&state.db, client.model.id, &client_download_id)
                .await
                .map_err(|error| GrabFailure::stop(failed(error)))?;
        if let Some(conflict) = existing_item_conflict(&existing) {
            return Err(GrabFailure::stop(conflict));
        }
        let size = i64::try_from(release.size.unwrap_or(0)).unwrap_or(i64::MAX);
        let client_item_added = added_by_grab == AddedByGrab::Yes;
        let inserted = match &release.target {
            CachedTarget::Movie {
                movie_id,
                movie_profile_id,
            } => {
                db::downloads::create_with_client_item_added_flags_and_obligation(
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
                    client_item_added,
                    &release.indexer_flags,
                    seed_obligation.as_ref(),
                )
                .await
            }
            CachedTarget::Tv {
                show_id,
                show_profile_id,
                episode_ids,
                ..
            } => {
                db::downloads::create_for_show_with_client_item_added_flags_and_obligation(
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
                    client_item_added,
                    &release.indexer_flags,
                    seed_obligation.as_ref(),
                )
                .await
            }
            CachedTarget::Standalone => {
                return Err(GrabFailure::stop(Problem::internal()));
            }
        };
        let download = match inserted {
            Ok(download) => {
                drop(client_guard);
                download
            }
            Err(error) => {
                return Err(GrabFailure::stop(
                    settle_insert_failure(
                        state,
                        &connected,
                        client.model.id,
                        &category,
                        &client_download_id,
                        added_by_grab,
                        error,
                    )
                    .await,
                ));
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
            Resolved::Tv(show) => {
                let episode_id = match &release.target {
                    CachedTarget::Tv { episode_ids, .. } => episode_ids.first().copied(),
                    CachedTarget::Movie { .. } | CachedTarget::Standalone => None,
                };
                db::history::record_grabbed_show(
                    &state.db,
                    Some(show.id),
                    episode_id,
                    data.to_string(),
                )
                .await
            }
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
                    CachedTarget::Movie { .. } | CachedTarget::Standalone => Vec::new(),
                },
                "downloadId": download.id,
                "releaseTitle": release.title,
                "indexerId": release.indexer_id,
                "qualityId": release.quality_id,
                "size": release.size,
            }),
        };
        crate::events::emit(
            state,
            "release.grabbed",
            payload,
            actor,
            Some(&format!("download:{}", download.id)),
        )
        .await;
        Ok(Grabbed {
            download_id: Some(download.id),
            download_client_id: client.model.id,
            client_download_id,
        })
    }
    .await;
    // An existing-download conflict is a refusal, not a source attempt, even
    // when it is found after the release file was fetched.
    if let Err(failure) = &result
        && should_refund_grab(&failure.problem, contacts_indexer)
        && let Some(stored) = indexer.as_ref()
    {
        crate::indexer_limits::refund_grab(state, &stored.model);
    }
    let record = !matches!(
        &result,
        Err(failure) if failure.problem.code == "download_exists"
    );
    if record {
        crate::indexer_history::record_grab(
            &state.indexer_history,
            indexer_id,
            &release.indexer_name,
            source,
            started,
            result.is_ok(),
        );
    }
    result
}

/// What a grab sends to a download client.
enum Delivery {
    Magnet { link: String, redirected: bool },
    TorrentFile { bytes: Vec<u8>, info_hash: String },
    NzbFile { bytes: Vec<u8> },
}

/// The client item key of a delivery before the add, when the delivery names
/// one.
fn expected_client_hash(delivery: &Delivery, release: &CachedRelease) -> Option<String> {
    match delivery {
        Delivery::TorrentFile { info_hash, .. } => {
            Some(db::downloads::client_item_key(QBITTORRENT, info_hash))
        }
        Delivery::Magnet { link, redirected } => {
            let from_magnet = || {
                unseenarr_core::qbittorrent::magnet_hash(link)
                    .map(|hash| db::downloads::client_item_key(QBITTORRENT, &hash))
            };
            let from_release = || {
                release
                    .info_hash
                    .as_deref()
                    .map(|hash| db::downloads::client_item_key(QBITTORRENT, hash))
            };
            if *redirected {
                from_magnet().or_else(from_release)
            } else {
                from_release().or_else(from_magnet)
            }
        }
        Delivery::NzbFile { .. } => None,
    }
}

/// Lists the category, adds the delivery and reports whether this grab added
/// the client item. The caller holds the client lock.
#[allow(clippy::too_many_arguments)]
async fn add_to_client(
    state: &AppState,
    connected: &ConnectedClient,
    client_id: i32,
    release: &CachedRelease,
    delivery: &Delivery,
    category: &str,
    indexer: Option<&db::indexers::Indexer>,
    check_stored_rows: bool,
) -> Result<(String, AddedByGrab), GrabFailure> {
    let expected_hash = expected_client_hash(delivery, release);
    if check_stored_rows
        && let ConnectedClient::Qbittorrent(_) = connected
        && let Some(hash) = expected_hash.as_deref()
    {
        let rows = db::downloads::list_for_client_item(&state.db, client_id, hash)
            .await
            .map_err(|error| GrabFailure::stop(failed(error)))?;
        if let Some(conflict) = existing_item_conflict(&rows) {
            return Err(GrabFailure::stop(conflict));
        }
    }
    // A refused login or key while listing the category is about the client,
    // not a release the client was asked to add.
    let listed = match connected {
        ConnectedClient::Qbittorrent(qbittorrent) => match qbittorrent.torrents(category).await {
            Ok(torrents) => Some(Ok(torrents)),
            Err(error @ (QbError::Credentials | QbError::ApiKey | QbError::Banned)) => {
                return Err(GrabFailure::stop(qb_error(error)));
            }
            Err(error) => Some(Err(error)),
        },
        ConnectedClient::Sabnzbd(_) => None,
    };
    // Only a known info hash can identify a torrent before the add. A
    // name-only match could be another torrent with the same name.
    let existing_hash = match &listed {
        Some(Ok(torrents)) => expected_hash.as_deref().and_then(|hash| {
            torrents
                .iter()
                .find(|torrent| torrent.hash.eq_ignore_ascii_case(hash))
                .map(|torrent| torrent.hash.clone())
        }),
        _ => None,
    };
    let listing_without_expected = matches!(&listed, Some(Ok(_))) && existing_hash.is_none();
    match connected {
        ConnectedClient::Qbittorrent(qbittorrent) => {
            let hash = match delivery {
                Delivery::TorrentFile { bytes, info_hash } => {
                    let filename = upload_filename(&release.title, "torrent");
                    match qbittorrent.add_file(category, &filename, bytes).await {
                        Ok(()) => info_hash.clone(),
                        // A duplicate upload is refused with `Fails.`. A listed
                        // torrent with the same hash is reused.
                        Err(QbError::Rejected) => match existing_hash.clone() {
                            Some(hash) => hash,
                            None => {
                                return Err(qb_add_failure(
                                    QbError::Rejected,
                                    listing_without_expected,
                                ));
                            }
                        },
                        Err(error) => {
                            return Err(qb_add_failure(error, listing_without_expected));
                        }
                    }
                }
                Delivery::Magnet { link, .. } => match qbittorrent.add(category, link).await {
                    Ok(Some(hash)) => hash,
                    // A magnet without a usable btih hash gives no hash, so
                    // the torrent is found again in the list of the category.
                    Ok(None) => match existing_hash.clone() {
                        Some(hash) => hash,
                        None => find_added_torrent(
                            qbittorrent,
                            category,
                            &release.title,
                            expected_hash.as_deref(),
                            ADDED_TORRENT_ATTEMPTS,
                            ADDED_TORRENT_DELAY,
                        )
                        .await
                        .map_err(GrabFailure::stop)?,
                    },
                    // qBittorrent refuses a duplicate magnet with `Fails.`.
                    // Only a known info hash can name the existing torrent.
                    Err(error) => {
                        match (expected_hash.as_deref(), existing_hash.as_deref(), &error) {
                            (Some(_), Some(hash), QbError::Rejected) => hash.to_owned(),
                            _ => return Err(qb_add_failure(error, listing_without_expected)),
                        }
                    }
                },
                Delivery::NzbFile { .. } => {
                    return Err(GrabFailure::stop(Problem::new(
                        StatusCode::BAD_GATEWAY,
                        "release_rejected",
                        "The download client refused the release",
                    )));
                }
            };
            let key = db::downloads::client_item_key(QBITTORRENT, &hash);
            // Decided on the resolved hash: the lookup above can find a torrent
            // by name that the listing did not match by hash.
            let added_by_grab = match &listed {
                Some(Ok(torrents))
                    if torrents
                        .iter()
                        .any(|torrent| torrent.hash.eq_ignore_ascii_case(&key)) =>
                {
                    AddedByGrab::No
                }
                Some(Ok(_)) => AddedByGrab::Yes,
                _ => AddedByGrab::Unknown,
            };
            if added_by_grab == AddedByGrab::Yes
                && let Some(indexer) = indexer
            {
                apply_seed_goals(qbittorrent, &hash, &indexer.model, release).await;
            }
            Ok((key, added_by_grab))
        }
        ConnectedClient::Sabnzbd(sabnzbd) => {
            let Delivery::NzbFile { bytes } = delivery else {
                return Err(GrabFailure::stop(Problem::new(
                    StatusCode::BAD_GATEWAY,
                    "release_rejected",
                    "The download client refused the release",
                )));
            };
            let id = sabnzbd
                .add_file(
                    category,
                    &upload_filename(&release.title, "nzb"),
                    bytes,
                    Some(&release.title),
                )
                .await
                .map_err(sab_add_failure)?
                .ok_or_else(|| {
                    GrabFailure::stop(Problem::new(
                        StatusCode::BAD_GATEWAY,
                        "client_download_id_missing",
                        "SABnzbd accepted the NZB but returned no id",
                    ))
                })?;
            Ok((id, AddedByGrab::Yes))
        }
    }
}

/// The share limits for a release from one indexer (issue #725). A season
/// pack uses its own seed time when set, and no set goal leaves the client's
/// global rule in force.
fn seed_limits(
    ratio: Option<f64>,
    seed_time_minutes: Option<i32>,
    season_pack_seed_time_minutes: Option<i32>,
    season_pack: bool,
) -> Option<ShareLimits> {
    let seeding_time_minutes = if season_pack {
        season_pack_seed_time_minutes.or(seed_time_minutes)
    } else {
        seed_time_minutes
    }
    .map(i64::from);
    let limits = ShareLimits {
        ratio_limit: ratio,
        seeding_time_minutes,
    };
    limits.is_set().then_some(limits)
}

/// Whether the release is a season pack, whose separate seed time applies.
fn is_season_pack(release: &CachedRelease) -> bool {
    matches!(&release.target, CachedTarget::Tv { .. })
        && matches!(
            unseenarr_core::tv_release::parse(&release.title).release_type,
            unseenarr_core::tv_release::TvReleaseType::SeasonPack
                | unseenarr_core::tv_release::TvReleaseType::MultiSeasonPack
        )
}

/// The literal `minimumratio` and `minimumseedtime` of a stored definition.
/// Dynamic selectors need a fetched page and give no value here.
async fn definition_seed_minimums(
    state: &AppState,
    definition_id: &str,
) -> (Option<f64>, Option<i64>) {
    let row = match db::definitions::find(&state.db, definition_id).await {
        Ok(Some(row)) => row,
        Ok(None) => return (None, None),
        Err(error) => {
            tracing::warn!(
                definition_id,
                %error,
                "could not read the indexer definition seed minimums"
            );
            return (None, None);
        }
    };
    let Some(schema) = u32::try_from(row.schema_version)
        .ok()
        .and_then(|number| definitions::SchemaVersion::from_number(number).ok())
    else {
        tracing::warn!(
            definition_id,
            schema_version = row.schema_version,
            "unknown schema version for the indexer definition seed minimums"
        );
        return (None, None);
    };
    let definition = match definitions::parse_definition(&row.definition_id, schema, &row.content) {
        Ok(definition) => definition,
        Err(error) => {
            tracing::warn!(
                definition_id,
                %error,
                "could not parse the indexer definition seed minimums"
            );
            return (None, None);
        }
    };
    let ratio = definition
        .static_field("minimumratio")
        .and_then(parse_minimum_ratio);
    let time = definition
        .static_field("minimumseedtime")
        .and_then(parse_seed_time_seconds);
    (ratio, time)
}

/// Builds the seeding obligation stored with a torrent grab (issue #738):
/// the feed or definition minimum, overridden by the indexer's seed rules.
pub(crate) async fn grab_seed_obligation(
    state: &AppState,
    release: &CachedRelease,
    indexer: Option<&db::indexers::Indexer>,
) -> Option<SeedObligation> {
    if release.protocol == USENET {
        return None;
    }
    let season_pack = is_season_pack(release);
    let (rule, override_ratio, override_time_minutes) = match indexer {
        Some(indexer) => {
            let rule = SeedRule::parse(&indexer.model.seed_rule).unwrap_or(SeedRule::Both);
            let time = if season_pack {
                indexer
                    .model
                    .season_pack_seed_time_minutes
                    .or(indexer.model.seed_time_minutes)
            } else {
                indexer.model.seed_time_minutes
            };
            (rule, indexer.model.seed_ratio, time)
        }
        None => (SeedRule::Both, None, None),
    };
    let ratio_provided = override_ratio.is_some() || release.minimum_ratio.is_some();
    let time_provided =
        override_time_minutes.is_some() || release.minimum_seed_time_seconds.is_some();
    let (definition_ratio, definition_time) = if ratio_provided && time_provided {
        (None, None)
    } else {
        match indexer.and_then(|indexer| indexer.model.definition_id.as_deref()) {
            Some(definition_id) => definition_seed_minimums(state, definition_id).await,
            None => (None, None),
        }
    };
    SeedObligation::resolve(
        release.minimum_ratio.or(definition_ratio),
        release.minimum_seed_time_seconds.or(definition_time),
        override_ratio,
        override_time_minutes,
        rule,
    )
}

/// Sends the indexer's seed goals to qBittorrent for a torrent the grab just
/// added (issue #725). A refusal is logged without failing the grab.
pub(crate) async fn apply_seed_goals(
    qbittorrent: &QbClient,
    hash: &str,
    indexer: &db::entities::indexers::Model,
    release: &CachedRelease,
) {
    let season_pack = is_season_pack(release);
    let Some(limits) = seed_limits(
        indexer.seed_ratio,
        indexer.seed_time_minutes,
        indexer.season_pack_seed_time_minutes,
        season_pack,
    ) else {
        return;
    };
    if let Err(error) = qbittorrent
        .set_share_limits(&[hash.to_owned()], limits)
        .await
    {
        tracing::warn!(
            indexer_id = indexer.id,
            %error,
            "could not set the per-torrent share limits"
        );
    }
}

/// Whether a grab will ask the indexer for the release file. A magnet chosen
/// before the download URL never reaches the indexer.
fn delivery_contacts_indexer(
    release: &CachedRelease,
    indexer: Option<&db::indexers::Indexer>,
) -> bool {
    let has_magnet = release
        .magnet_url
        .as_deref()
        .is_some_and(|magnet| !magnet.trim().is_empty());
    let prefer_magnet = indexer.is_none_or(|indexer| indexer.model.prefer_magnet);
    if prefer_magnet && has_magnet {
        return false;
    }
    release
        .download_url
        .as_deref()
        .is_some_and(|url| !url.trim().is_empty())
}

/// A refusal that left the indexer without a counted grab: no request reached
/// it, or the client refused the release.
fn should_refund_grab(problem: &Problem, contacts_indexer: bool) -> bool {
    !contacts_indexer
        || matches!(
            problem.code.as_str(),
            "download_exists" | "release_rejected"
        )
}

/// Fetches a release file through its indexer's own client, proxy and pacer.
/// A torrent download may be answered with a redirect to a magnet link. A
/// body that is not a torrent or NZB is refused before a client is asked.
async fn fetch_delivery(
    state: &AppState,
    release: &CachedRelease,
    indexer: Option<&db::indexers::Indexer>,
) -> Result<Delivery, Problem> {
    let magnet = release
        .magnet_url
        .as_deref()
        .filter(|magnet| !magnet.trim().is_empty());
    let prefer_magnet = indexer.is_none_or(|indexer| indexer.model.prefer_magnet);
    if prefer_magnet && let Some(magnet) = magnet {
        return Ok(Delivery::Magnet {
            link: magnet.to_owned(),
            redirected: false,
        });
    }
    let Some(url) = release
        .download_url
        .as_deref()
        .filter(|url| !url.trim().is_empty())
    else {
        return match magnet {
            Some(magnet) => Ok(Delivery::Magnet {
                link: magnet.to_owned(),
                redirected: false,
            }),
            None => Err(Problem::validation(
                "id",
                "the release has no download link",
            )),
        };
    };
    let indexer =
        indexer.ok_or_else(|| release_download_problem("the indexer is no longer configured"))?;
    let api_key = decrypt(&state.secrets, &indexer.model.api_key).map_err(|_| {
        release_download_problem("the stored API key cannot be read; enter it again")
    })?;
    let factory = IndexerFactory::new(state, &[&indexer.model]).await;
    let client = factory
        .build(state, &indexer.model, api_key.expose())
        .map_err(|error| release_download_problem(&error.message()))?;
    let usenet = release.protocol == USENET;
    let item = IndexerRelease {
        protocol: if usenet {
            Protocol::Usenet
        } else {
            Protocol::Torrent
        },
        title: release.title.clone(),
        guid: release.guid.clone(),
        size: release.size,
        download_url: Some(url.to_owned()),
        magnet_url: release.magnet_url.clone(),
        info_hash: release.info_hash.clone(),
        seeders: None,
        peers: None,
        published: None,
        usenet_date: None,
        categories: Vec::new(),
        grabs: None,
        imdb_id: None,
        tmdb_id: None,
        files: None,
        poster: None,
        group: None,
        password_protected: None,
        indexer_flags: release.indexer_flags.clone(),
        minimum_ratio: None,
        minimum_seed_time_seconds: None,
    };
    let downloaded = client.download_release(&item).await.map_err(|error| {
        let detail =
            unseenarr_core::indexer::scrub_download_text(&error.to_string(), url, api_key.expose());
        tracing::warn!(
            indexer_id = indexer.model.id,
            error = %detail,
            "could not download the release file"
        );
        release_download_problem(&detail)
    })?;
    match downloaded {
        DownloadedRelease::Magnet(link) => {
            if usenet {
                return Err(invalid_release_file(
                    "the indexer redirected the NZB download to a magnet link",
                ));
            }
            if unseenarr_core::qbittorrent::magnet_hash(&link).is_none() {
                return Err(invalid_release_file(
                    "the indexer redirected the download to an invalid magnet link",
                ));
            }
            Ok(Delivery::Magnet {
                link,
                redirected: true,
            })
        }
        DownloadedRelease::File(bytes) => {
            let html = looks_like_html(&bytes);
            if usenet {
                nzb::validate(&bytes).map_err(|error| {
                    let detail = nzb_invalid_detail(&bytes, &error);
                    if html {
                        invalid_release_file(detail)
                    } else {
                        malformed_release_file(detail)
                    }
                })?;
                Ok(Delivery::NzbFile { bytes })
            } else {
                let info_hash = torrent::info_hash(&bytes).map_err(|error| {
                    let detail = torrent_invalid_detail(&bytes, &error);
                    if html {
                        invalid_release_file(detail)
                    } else {
                        malformed_release_file(detail)
                    }
                })?;
                Ok(Delivery::TorrentFile { bytes, info_hash })
            }
        }
    }
}

fn release_download_problem(detail: &str) -> Problem {
    let mut problem = Problem::new(
        StatusCode::BAD_GATEWAY,
        "release_download_failed",
        "The release file could not be downloaded",
    );
    problem.detail = Some(detail.to_owned());
    problem
}

fn invalid_release_file(detail: impl Into<String>) -> Problem {
    let mut problem = Problem::new(
        StatusCode::BAD_GATEWAY,
        "release_file_invalid",
        "The indexer did not return a valid release file",
    );
    problem.detail = Some(detail.into());
    problem
}

fn malformed_release_file(detail: impl Into<String>) -> Problem {
    let mut problem = Problem::new(
        StatusCode::BAD_GATEWAY,
        "release_file_malformed",
        "The indexer did not return a valid release file",
    );
    problem.detail = Some(detail.into());
    problem
}

fn looks_like_html(bytes: &[u8]) -> bool {
    let prefix: Vec<u8> = bytes
        .iter()
        .skip_while(|byte| byte.is_ascii_whitespace())
        .take(512)
        .copied()
        .collect();
    let text = String::from_utf8_lossy(&prefix).to_ascii_lowercase();
    [
        "<!doctype html",
        "<html",
        "<head",
        "<body",
        "<form",
        "<title",
    ]
    .iter()
    .any(|marker| text.contains(marker))
}

fn torrent_invalid_detail(bytes: &[u8], error: &torrent::TorrentError) -> String {
    if looks_like_html(bytes) {
        "the indexer answered with an HTML page instead of a torrent file".to_owned()
    } else {
        format!("the answer is not a torrent file: {error}")
    }
}

fn nzb_invalid_detail(bytes: &[u8], error: &nzb::NzbError) -> String {
    if looks_like_html(bytes) {
        "the indexer answered with an HTML page instead of an NZB file".to_owned()
    } else {
        format!("the answer is not an NZB file: {error}")
    }
}

fn upload_filename(title: &str, extension: &str) -> String {
    let stem: String = title
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '.'
            }
        })
        .take(120)
        .collect();
    let stem = stem.trim_matches('.').trim();
    let stem = if stem.is_empty() { "release" } else { stem };
    format!("{stem}.{extension}")
}

/// Checks that the release is still wanted under its show profile
/// (docs/05-api.md, "Release search and grab"). A pack is refused only when
/// no covered episode is wanted. Every refusal names the `id` field, since
/// the grab body carries only the cached release id.
async fn ensure_tv_release_is_wanted(
    state: &AppState,
    show: &db::entities::shows::Model,
    episode_ids: &[i32],
    quality_profile_id: i32,
    show_profile_id: Option<i32>,
    release: &CachedRelease,
) -> Result<(), Problem> {
    let show_id = show.id;
    if quality_profile_id != 0 {
        let model = db::profiles::find(&state.db, quality_profile_id)
            .await
            .map_err(failed)?;
        let Some(model) = model else {
            return Err(Problem::validation(
                "id",
                "the show quality profile was deleted",
            ));
        };
        if model.media_kind != db::profiles::SHOW {
            return Err(Problem::validation(
                "id",
                "the quality profile is no longer a show profile",
            ));
        }
        let links = db::shows::profiles_of(&state.db, show_id)
            .await
            .map_err(failed)?;
        let current = links
            .iter()
            .find(|link| link.quality_profile_id == quality_profile_id);
        match (show_profile_id, current) {
            (Some(_), None) => {
                return Err(Problem::validation(
                    "id",
                    "the show quality profile is no longer attached to the show",
                ));
            }
            (None, None) if !links.is_empty() => {
                return Err(Problem::validation(
                    "id",
                    "the show quality profile is no longer attached to the show",
                ));
            }
            (Some(link), Some(current)) if current.id != link => {
                return Err(Problem::validation(
                    "id",
                    "the show profile changed since the search",
                ));
            }
            _ => {}
        }
    }
    let input = if quality_profile_id == 0 {
        crate::tv_releases::default_tv_scoring_input(state).await?
    } else {
        crate::tv_releases::tv_scoring_input(state, show_id, Some(quality_profile_id)).await?
    };
    if input.quality_profile_id != quality_profile_id || input.show_profile_id != show_profile_id {
        return Err(Problem::validation(
            "id",
            "the show profile changed since the search",
        ));
    }
    let parsed = unseenarr_core::tv_release::parse(&release.title);
    let quality = Quality::from_id(release.quality_id).unwrap_or(Quality::Unknown);
    if let (Some(limits), Some(size)) = (input.size_limits.get(&quality), release.size) {
        let episodes = db::shows::episodes_of(&state.db, show_id)
            .await
            .map_err(failed)?;
        let mut total_runtime = 0u32;
        let mut complete = !episode_ids.is_empty();
        for id in episode_ids {
            let minutes = episodes
                .iter()
                .find(|episode| episode.id == *id)
                .and_then(|episode| episode.runtime.or(show.runtime))
                .and_then(|minutes| u32::try_from(minutes).ok());
            match minutes {
                Some(minutes) => total_runtime += minutes,
                None => {
                    complete = false;
                    break;
                }
            }
        }
        if complete && total_runtime > 0 {
            match limits.check(size, Some(total_runtime)) {
                SizeCheck::Within => {}
                SizeCheck::TooSmall => {
                    return Err(Problem::validation(
                        "id",
                        "the release is below the profile's minimum size",
                    ));
                }
                SizeCheck::TooLarge => {
                    return Err(Problem::validation(
                        "id",
                        "the release is above the profile's maximum size",
                    ));
                }
            }
        }
    }
    let existing = crate::tv_releases::existing_episode_files(
        state,
        show,
        input.show_profile_id,
        &input.scored_formats,
    )
    .await?;
    let version = parsed.version;
    // A file with unknown flags compares with indexer flag conditions
    // ignored on both sides, so both release scores are computed when any
    // covered file has unknown flags.
    let ignore_flags = episode_ids.iter().any(|id| {
        existing
            .get(id)
            .is_some_and(|file| !file.existing.indexer_flags_known)
    });
    let (ignored_score, flagged_score) = if ignore_flags {
        let language_ids = unseenarr_core::custom_format::release_language_ids(
            &parsed.languages,
            show.original_language.as_deref(),
        );
        let size_bytes = release
            .size
            .and_then(|size| i64::try_from(size).ok())
            .unwrap_or(0);
        let mut info = unseenarr_core::custom_format::release_info_from_parsed_tv(
            &release.title,
            &parsed,
            &language_ids,
            size_bytes,
            &release.indexer_flags,
        );
        let flagged = unseenarr_core::custom_format::score_release(&input.scored_formats, &info);
        info.indexer_flags = None;
        let ignored = unseenarr_core::custom_format::score_release(&input.scored_formats, &info);
        (Some(ignored), Some(flagged))
    } else {
        (None, None)
    };
    let release_score = |flags_known: bool| match (flags_known, flagged_score, ignored_score) {
        (true, Some(flagged), _) => flagged,
        (_, _, Some(ignored)) => ignored,
        _ => release.custom_format_score,
    };
    let covered = episode_ids.len();
    let mut wanted = false;
    let mut all_cutoff_met = true;
    let mut covers_blocked = false;
    for id in episode_ids {
        match existing.get(id) {
            None => wanted = true,
            Some(file) => {
                let covers_ok = file.covers <= covered;
                if !covers_ok {
                    covers_blocked = true;
                }
                if covers_ok
                    && unseenarr_core::scoring::release_upgrades_file(
                        &input.profile,
                        input.upgrade_allowed,
                        file.existing,
                        quality,
                        release_score(file.existing.indexer_flags_known),
                        version,
                    )
                {
                    wanted = true;
                }
                if unseenarr_core::scoring::below_cutoff(&input.profile, file.existing) {
                    all_cutoff_met = false;
                }
            }
        }
    }
    if wanted {
        return Ok(());
    }
    let message = if !input.upgrade_allowed {
        "the show profile does not allow upgrades"
    } else if all_cutoff_met {
        "the show profile already meets its cutoff"
    } else if covers_blocked {
        "the release covers fewer episodes than an existing file"
    } else {
        "the release does not upgrade the existing episode files"
    };
    Err(Problem::validation("id", message))
}

/// Finds the torrent qBittorrent added for a release whose add call reported
/// no hash. It lists the category until the torrent appears, by the release
/// info hash when one is known and otherwise by an exact name match. When
/// the listings run out, a known info hash is deleted from the category on a
/// best effort basis, so a torrent that shows up after the last listing does
/// not stay in the category untracked. The delete removes only the torrent
/// entry and keeps its files. Files stay on disk so the delete cannot
/// remove data at a path another download shares. A release without an
/// info hash gives no hash to delete by.
async fn find_added_torrent(
    qbittorrent: &QbClient,
    category: &str,
    title: &str,
    info_hash: Option<&str>,
    attempts: usize,
    delay: Duration,
) -> Result<String, Problem> {
    let wanted = info_hash.map(|hash| db::downloads::client_item_key(QBITTORRENT, hash));
    for attempt in 0..attempts {
        let torrents = qbittorrent.torrents(category).await.map_err(qb_error)?;
        let found = wanted
            .as_deref()
            .and_then(|hash| torrents.iter().find(|torrent| torrent.hash == hash))
            .or_else(|| torrents.iter().find(|torrent| torrent.name == title));
        if let Some(found) = found {
            return Ok(found.hash.clone());
        }
        if attempt + 1 < attempts {
            tokio::time::sleep(delay).await;
        }
    }
    if let Some(hash) = &wanted
        && let Err(error) = qbittorrent
            .delete(category, std::slice::from_ref(hash), false, |_| true)
            .await
    {
        tracing::error!(%error, "could not delete the unlisted torrent from the client");
    }
    Err(Problem::new(
        StatusCode::BAD_GATEWAY,
        "release_torrent_missing",
        "The client accepted the release but did not list it",
    ))
}

/// Whether this grab added the client item, as far as the category listing
/// before the add could tell. The insert error path deletes only an item the
/// grab added.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AddedByGrab {
    Yes,
    No,
    Unknown,
}

/// Handles a failed download insert: another active row means the item is a
/// conflict, a lookup error leaves the item alone, and only an item this
/// grab added is taken back. Runs under the client lock.
async fn settle_insert_failure(
    state: &AppState,
    connected: &ConnectedClient,
    client_id: i32,
    category: &str,
    client_download_id: &str,
    added_by_grab: AddedByGrab,
    insert_error: impl std::fmt::Display,
) -> Problem {
    let rows = match db::downloads::list_for_client_item(&state.db, client_id, client_download_id)
        .await
    {
        Ok(rows) => rows,
        Err(error) => {
            tracing::error!(
                %error,
                client_id,
                client_download_id,
                "could not check whether the client item is referenced; leaving it in the client"
            );
            return failed(insert_error);
        }
    };
    if let Some(conflict) = existing_item_conflict(&rows) {
        tracing::warn!(
            client_download_id,
            "the client item is referenced by another download; leaving it in the client"
        );
        return conflict;
    }
    match added_by_grab {
        AddedByGrab::Yes => {
            let kind = match connected {
                ConnectedClient::Qbittorrent(_) => "qbittorrent",
                ConnectedClient::Sabnzbd(_) => "sabnzbd",
            };
            if let Err(error) = db::downloads::close_seeding_for_client_item(
                &state.db,
                client_id,
                kind,
                client_download_id,
            )
            .await
            {
                tracing::error!(
                    %error,
                    "could not close seeding rows before taking the release back; leaving the item in the client"
                );
                return failed(insert_error);
            }
            let ids = [client_download_id.to_owned()];
            let taken_back = match connected {
                ConnectedClient::Qbittorrent(qbittorrent) => qbittorrent
                    .delete_keeping_shared_files(category, &ids, |_| true)
                    .await
                    .map(|_| ())
                    .map_err(|error| error.to_string()),
                ConnectedClient::Sabnzbd(sabnzbd) => sabnzbd
                    .delete(category, &ids, true)
                    .await
                    .map(|_| ())
                    .map_err(|error| error.to_string()),
            };
            if let Err(error) = taken_back {
                tracing::error!(
                    %error,
                    "could not take the release back from the download client"
                );
            }
        }
        AddedByGrab::No => tracing::warn!(
            client_download_id,
            "leaving a client item this grab did not add"
        ),
        AddedByGrab::Unknown => tracing::warn!(
            client_download_id,
            "the client listing failed, so the ownership of the client item is unknown; leaving it in the client"
        ),
    }
    failed(insert_error)
}

/// An active row already owns the client item, so the grab is a conflict.
/// Final rows are history that a new grab may follow.
fn existing_item_conflict(rows: &[db::entities::downloads::Model]) -> Option<Problem> {
    if rows
        .iter()
        .any(|row| !db::downloads::is_final_state(&row.state))
    {
        return Some(Problem::conflict(
            "download_exists",
            "The download client already has an active download for this release",
        ));
    }
    None
}

/// The tag rule (docs/04-database.md): a client without tags serves every
/// movie or show, one with tags only those that share a tag with it.
fn serves(client: &db::download_clients::Client, target_tags: &[i32]) -> bool {
    client.model.enabled
        && (client.tags.is_empty() || client.tags.iter().any(|tag| target_tags.contains(tag)))
}

/// The client a grab sends to, among the enabled clients that serve the
/// movie or show for the release protocol. Tags only filter: a tagged
/// client has no precedence over an untagged one. The lowest priority
/// number wins; equal priorities fall back to name order, which is the
/// order `list` returns and the choice before priority existed. No match
/// is `None`, and the caller refuses the grab.
pub(crate) fn choose_client<'a>(
    clients: &'a [db::download_clients::Client],
    usenet: bool,
    target_tags: &[i32],
) -> Option<&'a db::download_clients::Client> {
    clients
        .iter()
        .filter(|client| serves(client, target_tags))
        .filter(|client| (client.model.kind == SABNZBD) == usenet)
        .min_by(|a, b| {
            a.model
                .priority
                .cmp(&b.model.priority)
                .then_with(|| a.model.name.cmp(&b.model.name))
                .then_with(|| a.model.id.cmp(&b.model.id))
        })
}

fn failed(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "grab failed");
    Problem::internal()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use serde_json::json;
    use unseenarr_core::http::OutboundClient;
    use unseenarr_core::qbittorrent::{QbAuth, QbClient};
    use wiremock::matchers::{body_string_contains, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::{
        AddedByGrab, choose_client, find_added_torrent, folder_lock_keys, looks_like_html,
        seed_limits, settle_insert_failure,
    };
    use crate::download_clients::ConnectedClient;
    use sea_orm::ConnectionTrait as _;
    use unseenarr_core::qbittorrent::ShareLimits;

    #[test]
    fn an_xml_comment_is_not_an_html_page() {
        assert!(!looks_like_html(b"<!-- comment --><nzb></nzb>"));
        assert!(!looks_like_html(b"  <!-- comment -->"));
        for marker in [
            "<!DOCTYPE html>",
            "<html>",
            "<head>",
            "<body>",
            "<form>",
            "<title>",
        ] {
            assert!(looks_like_html(marker.as_bytes()), "{marker}");
        }
    }

    #[test]
    fn folder_lock_keys_ignore_case_and_separators() {
        assert_eq!(
            folder_lock_keys(1, r"Show\Sub"),
            folder_lock_keys(1, "show/sub")
        );
        assert_ne!(folder_lock_keys(1, "Show"), folder_lock_keys(2, "Show"));
    }

    #[test]
    fn nested_folders_share_an_ancestor_key_but_siblings_do_not() {
        let outer = folder_lock_keys(1, "Outer");
        let inner = folder_lock_keys(1, "Outer/Inner");
        let sibling = folder_lock_keys(1, "Outer/Other");
        let unrelated = folder_lock_keys(1, "Different");
        assert_eq!(outer, vec!["folder:1:outer"]);
        assert_eq!(inner, vec!["folder:1:outer", "folder:1:outer/inner"]);
        assert_eq!(inner[0], outer[0]);
        assert!(sibling.contains(&outer[0]));
        assert_ne!(inner.last(), sibling.last());
        assert!(unrelated.iter().all(|key| !inner.contains(key)));
        assert!(unrelated.iter().all(|key| !outer.contains(key)));
    }

    #[tokio::test]
    async fn acquire_folders_locks_both_folders_in_one_fixed_order() {
        let locks = super::ProfileLocks::default();
        let held = locks
            .acquire_folders(&[(1, "A".to_owned()), (2, "B".to_owned())])
            .await;
        assert!(
            tokio::time::timeout(
                Duration::from_millis(50),
                locks.acquire_folders(&[(2, "B".to_owned()), (1, "A".to_owned())])
            )
            .await
            .is_err(),
            "the opposite order still waits for both folders"
        );
        drop(held);
        let _both = tokio::time::timeout(
            Duration::from_millis(200),
            locks.acquire_folders(&[(2, "B".to_owned()), (1, "A".to_owned())]),
        )
        .await
        .expect("a fixed key order cannot deadlock with itself");
    }

    #[tokio::test]
    async fn nested_folder_locks_wait_and_sibling_folders_do_not() {
        let locks = super::ProfileLocks::default();
        let outer = locks.acquire_folder(1, "Outer").await;
        assert!(
            tokio::time::timeout(
                Duration::from_millis(50),
                locks.acquire_folder(1, "Outer/Inner")
            )
            .await
            .is_err(),
            "a folder inside a locked folder waits"
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(50), locks.acquire_folder(1, "Outer"))
                .await
                .is_err(),
            "the same folder waits"
        );
        drop(outer);
        let _first = locks.acquire_folder(1, "Outer/A").await;
        let _second = tokio::time::timeout(
            Duration::from_millis(200),
            locks.acquire_folder(1, "Outer/B"),
        )
        .await
        .expect("sibling folders do not wait for each other");
        let _unrelated = tokio::time::timeout(
            Duration::from_millis(200),
            locks.acquire_folder(1, "Different"),
        )
        .await
        .expect("folders outside the parent do not wait");
    }

    fn stored_client(
        id: i32,
        name: &str,
        kind: &str,
        priority: i32,
        enabled: bool,
        tags: Vec<i32>,
    ) -> db::download_clients::Client {
        db::download_clients::Client {
            model: db::entities::download_clients::Model {
                id,
                name: name.into(),
                kind: kind.into(),
                url: "http://client.test:8080".into(),
                username: None,
                password: None,
                api_key: None,
                category: "unseenarr".into(),
                remote_path: None,
                local_path: None,
                remove_completed: false,
                priority,
                enabled,
                unreachable_polls: 0,
                created_at: "2026-01-01T00:00:00Z".into(),
            },
            tags,
        }
    }

    #[test]
    fn the_lowest_priority_number_wins_over_name_order() {
        let clients = vec![
            stored_client(1, "Alpha", "qbittorrent", 40, true, vec![]),
            stored_client(2, "Beta", "qbittorrent", 10, true, vec![]),
        ];
        let chosen = choose_client(&clients, false, &[]).unwrap();
        assert_eq!(chosen.model.name, "Beta");
    }

    #[test]
    fn equal_priority_falls_back_to_name_order_not_list_position() {
        let clients = vec![
            stored_client(2, "Beta", "qbittorrent", 25, true, vec![]),
            stored_client(1, "Alpha", "qbittorrent", 25, true, vec![]),
        ];
        let chosen = choose_client(&clients, false, &[]).unwrap();
        assert_eq!(chosen.model.name, "Alpha");
    }

    #[test]
    fn tags_filter_first_and_priority_decides_among_the_matches() {
        let clients = vec![
            stored_client(1, "Alpha", "qbittorrent", 50, true, vec![]),
            stored_client(2, "Beta", "qbittorrent", 10, true, vec![7]),
        ];
        // Both serve a movie with tag 7: untagged clients serve everything.
        assert_eq!(
            choose_client(&clients, false, &[7]).unwrap().model.name,
            "Beta"
        );
        // Only the untagged client serves a movie without the shared tag.
        assert_eq!(
            choose_client(&clients, false, &[8]).unwrap().model.name,
            "Alpha"
        );
        assert_eq!(
            choose_client(&clients, false, &[]).unwrap().model.name,
            "Alpha"
        );
    }

    #[test]
    fn a_tagged_client_has_no_precedence_over_an_untagged_one() {
        let clients = vec![
            stored_client(1, "Alpha", "qbittorrent", 1, true, vec![]),
            stored_client(2, "Beta", "qbittorrent", 50, true, vec![7]),
        ];
        assert_eq!(
            choose_client(&clients, false, &[7]).unwrap().model.name,
            "Alpha"
        );
    }

    #[test]
    fn disabled_clients_and_the_wrong_protocol_never_match() {
        let clients = vec![
            stored_client(1, "Alpha", "qbittorrent", 1, false, vec![]),
            stored_client(2, "Sab", "sabnzbd", 1, true, vec![]),
        ];
        assert!(choose_client(&clients, false, &[]).is_none());
        assert_eq!(
            choose_client(&clients, true, &[]).unwrap().model.name,
            "Sab"
        );
    }

    #[test]
    fn no_serving_client_is_none() {
        let clients = vec![stored_client(1, "Alpha", "qbittorrent", 25, true, vec![7])];
        assert!(choose_client(&clients, false, &[]).is_none());
        assert!(choose_client(&clients, false, &[8]).is_none());
        assert!(choose_client(&[], false, &[]).is_none());
    }

    const CATEGORY: &str = "unseenarr";
    const HASH: &str = "aaaabbbbccccddddeeeeffff0000111122223333";
    const TITLE: &str = "The.Matrix.1999.1080p.BluRay";

    fn client(server: &MockServer) -> QbClient {
        QbClient::new(
            OutboundClient::new().unwrap(),
            &server.uri(),
            QbAuth::Password {
                username: "admin".into(),
                password: "pw".into(),
            },
        )
    }

    async fn login_answer(server: &MockServer) {
        Mock::given(method("POST"))
            .and(path("/api/v2/auth/login"))
            .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
            .mount(server)
            .await;
    }

    fn torrent(name: &str) -> serde_json::Value {
        json!({ "hash": HASH, "name": name, "category": CATEGORY })
    }

    /// `torrents/info` answers `first` for the first `count` listings, then
    /// `second` for every listing after that.
    async fn info_sequence(
        server: &MockServer,
        first: serde_json::Value,
        count: u64,
        second: serde_json::Value,
    ) {
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .respond_with(ResponseTemplate::new(200).set_body_json(first))
            .up_to_n_times(count)
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .respond_with(ResponseTemplate::new(200).set_body_json(second))
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn the_torrent_is_found_on_the_second_listing_by_its_hash() {
        let server = MockServer::start().await;
        login_answer(&server).await;
        // The internal name differs from the release title, so only the
        // known info hash can find this torrent.
        info_sequence(&server, json!([]), 1, json!([torrent("Other Name")])).await;
        let found = find_added_torrent(
            &client(&server),
            CATEGORY,
            TITLE,
            Some(&HASH.to_ascii_uppercase()),
            3,
            Duration::ZERO,
        )
        .await;
        assert_eq!(found.unwrap(), HASH);
    }

    #[tokio::test]
    async fn the_torrent_is_found_by_name_when_the_release_has_no_hash() {
        let server = MockServer::start().await;
        login_answer(&server).await;
        info_sequence(&server, json!([]), 1, json!([torrent(TITLE)])).await;
        let found =
            find_added_torrent(&client(&server), CATEGORY, TITLE, None, 3, Duration::ZERO).await;
        assert_eq!(found.unwrap(), HASH);
    }

    #[tokio::test]
    async fn a_torrent_that_never_appears_is_removed_without_its_files_before_the_error() {
        let server = MockServer::start().await;
        login_answer(&server).await;
        // Three empty polls, then the torrent is there for the listing that
        // the delete makes before it sends anything. The delete sends
        // `deleteFiles=false`, so it removes only the torrent entry.
        info_sequence(&server, json!([]), 3, json!([torrent("Other Name")])).await;
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/delete"))
            .and(body_string_contains(format!(
                "hashes={HASH}&deleteFiles=false"
            )))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        let missing = find_added_torrent(
            &client(&server),
            CATEGORY,
            TITLE,
            Some(HASH),
            3,
            Duration::ZERO,
        )
        .await;
        assert_eq!(missing.unwrap_err().code, "release_torrent_missing");
        server.verify().await;
    }

    #[tokio::test]
    async fn a_missing_torrent_without_a_known_hash_sends_no_delete() {
        let server = MockServer::start().await;
        login_answer(&server).await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/delete"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        let missing =
            find_added_torrent(&client(&server), CATEGORY, TITLE, None, 2, Duration::ZERO).await;
        assert_eq!(missing.unwrap_err().code, "release_torrent_missing");
        server.verify().await;
    }

    #[tokio::test]
    async fn a_failed_insert_with_a_lookup_error_leaves_the_client_item() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/delete"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        let (db, _dir) = db::testing::temp_db().await;
        let state = crate::AppState::new(db, "test secret", None).await.unwrap();
        state
            .db
            .execute_unprepared("DROP TABLE downloads")
            .await
            .unwrap();
        let connected = ConnectedClient::Qbittorrent(client(&server));
        let problem = settle_insert_failure(
            &state,
            &connected,
            1,
            CATEGORY,
            HASH,
            AddedByGrab::Yes,
            "insert failed",
        )
        .await;
        assert_eq!(problem.status, 500);
        assert_eq!(problem.code, "internal");
        server.verify().await;
    }

    #[test]
    fn seed_limits_use_the_season_pack_time_when_set() {
        let limits = |season_pack| seed_limits(Some(1.5), Some(90), Some(240), season_pack);
        assert_eq!(
            limits(false),
            Some(ShareLimits {
                ratio_limit: Some(1.5),
                seeding_time_minutes: Some(90),
            })
        );
        assert_eq!(
            limits(true),
            Some(ShareLimits {
                ratio_limit: Some(1.5),
                seeding_time_minutes: Some(240),
            })
        );
        // A season pack falls back to the normal seed time when unset.
        assert_eq!(
            seed_limits(None, Some(90), None, true),
            Some(ShareLimits {
                ratio_limit: None,
                seeding_time_minutes: Some(90),
            })
        );
        // No goal at all keeps the client's global rule.
        assert_eq!(seed_limits(None, None, None, false), None);
        assert_eq!(seed_limits(None, None, Some(240), false), None);
    }
}
