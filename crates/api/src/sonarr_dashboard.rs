//! Sonarr v3 dashboard compatibility reads for Homarr and Homepage
//! (docs/14 section D, issue #114): `GET /health`, `/diskspace`,
//! `/calendar`, `/wanted/missing`, `/history` and the queue reads
//! (`/queue`, `/queue/status`, `/queue/details`), plus the calendar
//! ICS feed mounted outside `/api/v3`.

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap, HashSet};

use arr_compat::sonarr::dto::{
    DiskSpaceResource, DownloadProtocol, EpisodeHistoryEventType, EpisodeResource,
    HealthCheckResult, HealthResource, HistoryResourcePagingResource, QueueResource,
    QueueResourcePagingResource, QueueStatusResource,
};
use arr_compat::sonarr::map::{self, DiskSpaceView, HealthView, HistoryView, QueueView};
use axum::Json;
use axum::extract::{Query, State};
use axum::http::Method;
use axum::response::Response;
use chrono::{DateTime, Utc};
use db::entities::episodes::Model as StoredEpisode;
use db::entities::shows::Model as StoredShow;
use unseenarr_core::permission::Permission;

use crate::AppState;
use crate::compat::{ApiKeyCaller, CompatError, CompatRouter};
use crate::compat_addresses::CompatAddress;
use crate::dashboard::{
    Direction, IcsDate, IcsEvent, bool_param_or_default, feed_window, flag, int_list, page_slice,
    paging, parse_instant, window,
};
use crate::radarr_movies::{allowed_folders_for_read, query_param};
use crate::sonarr_episodes::{episode_view, show_path};
use crate::sonarr_series::load_series_views;

fn failed(error: impl std::fmt::Display) -> CompatError {
    tracing::error!(%error, "sonarr dashboard compat");
    CompatError::internal()
}

/// Every dashboard read route, registered with its permission.
#[must_use]
pub fn routes() -> CompatRouter {
    CompatRouter::with_base(crate::sonarr::API_BASE)
        .require(Permission::SettingsRead, Method::GET, "/health", health)
        .require(
            Permission::SettingsRead,
            Method::GET,
            "/diskspace",
            diskspace,
        )
        .require(Permission::LibraryRead, Method::GET, "/calendar", calendar)
        .require(
            Permission::LibraryRead,
            Method::GET,
            "/wanted/missing",
            wanted_missing,
        )
        .require(Permission::QueueRead, Method::GET, "/history", history)
        .require(Permission::QueueRead, Method::GET, "/queue", list_queue)
        .require(
            Permission::QueueRead,
            Method::GET,
            "/queue/status",
            queue_status,
        )
        .require(
            Permission::QueueRead,
            Method::GET,
            "/queue/details",
            queue_details,
        )
}

/// The ICS feed route (mounted at [`crate::sonarr::FEED_BASE`]).
#[must_use]
pub fn feed_routes() -> CompatRouter {
    CompatRouter::with_base(crate::sonarr::FEED_BASE).require(
        Permission::LibraryRead,
        Method::GET,
        "/calendar/sonarr.ics",
        feed_calendar,
    )
}

/// Root folders in the caller's `settings:read` scope, described on disk
/// off the async runtime, as `GET /rootfolder` does.
async fn described_folders(
    state: &AppState,
    caller: &ApiKeyCaller,
) -> Result<Vec<arr_compat::sonarr::dto::RootFolderResource>, CompatError> {
    crate::sonarr::load_show_root_folders(state, caller).await
}

/// `GET /sonarr/api/v3/health` (`settings:read`): the checks that are not
/// passing, as upstream returns them. An empty list is a healthy server.
async fn health(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
) -> Result<Json<Vec<HealthResource>>, CompatError> {
    let mut views: Vec<HealthView> = Vec::new();
    if let Err(error) = state.db.ping().await {
        tracing::error!(%error, "sonarr compat health: database ping failed");
        views.push(HealthView {
            id: 0,
            source: Some("Database".to_owned()),
            kind: HealthCheckResult::Error,
            message: Some("The database does not answer".to_owned()),
            wiki_url: None,
        });
    }
    for folder in described_folders(&state, &caller).await? {
        if !folder.accessible {
            views.push(HealthView {
                id: 0,
                source: Some("RootFolder".to_owned()),
                kind: HealthCheckResult::Warning,
                message: Some(format!("{} is not accessible", folder.path)),
                wiki_url: None,
            });
        }
    }
    for (index, view) in views.iter_mut().enumerate() {
        view.id = i32::try_from(index + 1).unwrap_or(i32::MAX);
    }
    Ok(Json(views.iter().map(map::health).collect()))
}

/// `GET /sonarr/api/v3/diskspace` (`settings:read`): per root folder in
/// the caller's scope, the free and total space of its disk.
async fn diskspace(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
) -> Result<Json<Vec<DiskSpaceResource>>, CompatError> {
    let folders = described_folders(&state, &caller).await?;
    Ok(Json(
        folders
            .iter()
            .map(|folder| {
                map::disk_space(&DiskSpaceView {
                    id: folder.id,
                    path: folder.path.clone(),
                    label: folder.path.clone(),
                    free_space: folder.free_space.unwrap_or(0),
                    total_space: folder.total_space.unwrap_or(0),
                })
            })
            .collect(),
    ))
}

/// Shows in the caller's `library:read` scope, by id.
async fn scoped_shows(
    state: &AppState,
    caller: &ApiKeyCaller,
    address: &CompatAddress,
) -> Result<HashMap<i32, StoredShow>, CompatError> {
    let allowed = allowed_folders_for_read(state, caller, Permission::LibraryRead).await?;
    let shows = db::shows::list(&state.db).await.map_err(failed)?;
    let mut shows: Vec<StoredShow> = shows
        .into_iter()
        .filter(|show| {
            allowed
                .as_ref()
                .is_none_or(|allowed| allowed.contains(&show.root_folder_id))
        })
        .collect();
    if address.named() {
        let ids: Vec<i32> = shows.iter().map(|show| show.id).collect();
        let links = db::shows::profiles_of_shows(&state.db, &ids)
            .await
            .map_err(failed)?;
        let in_address: HashSet<i32> = links
            .into_iter()
            .filter(|link| address.contains(link.quality_profile_id))
            .map(|link| link.show_id)
            .collect();
        shows.retain(|show| in_address.contains(&show.id));
    }
    Ok(shows.into_iter().map(|show| (show.id, show)).collect())
}

fn air_instant(episode: &StoredEpisode) -> Option<DateTime<Utc>> {
    episode
        .air_date_utc
        .as_deref()
        .and_then(parse_instant)
        .or_else(|| episode.air_date.as_deref().and_then(parse_instant))
}

fn asked_tags(params: &HashMap<String, String>) -> bool {
    query_param(params, "tags")
        .is_some_and(|raw| raw.split(',').any(|label| !label.trim().is_empty()))
}

/// `GET /sonarr/api/v3/calendar` (`library:read`): episodes airing in
/// the window, earliest first. A `tags` filter matches nothing: shows
/// carry no tags in Unseenarr (docs/14).
async fn calendar(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
    address: CompatAddress,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Json<Vec<EpisodeResource>>, CompatError> {
    let window = window(&params)?;
    if asked_tags(&params) {
        return Ok(Json(Vec::new()));
    }
    let include_unmonitored = flag(&params, "unmonitored");
    let include_series = flag(&params, "includeSeries");
    let include_episode_file = flag(&params, "includeEpisodeFile");
    let shows = scoped_shows(&state, &caller, &address).await?;
    let show_ids: Vec<i32> = shows.keys().copied().collect();
    let mut episodes = db::shows::episodes_of_shows(&state.db, &show_ids)
        .await
        .map_err(failed)?
        .into_iter()
        .filter(|episode| show_ids.contains(&episode.show_id))
        .filter(|episode| include_unmonitored || episode.monitored)
        .filter(|episode| {
            air_instant(episode)
                .is_some_and(|instant| instant >= window.start && instant <= window.end)
        })
        .collect::<Vec<_>>();
    episodes.sort_by_key(air_instant);
    Ok(Json(
        episode_resources(
            &state,
            &shows,
            &episodes,
            include_series,
            include_episode_file,
            &address,
        )
        .await?,
    ))
}

/// Episode resources for `episodes` (already filtered and ordered),
/// embedding the series and the episode file only when asked, as
/// upstream's include flags decide. Episode images are not stored and
/// stay empty.
async fn episode_resources(
    state: &AppState,
    shows: &HashMap<i32, StoredShow>,
    episodes: &[StoredEpisode],
    include_series: bool,
    include_episode_file: bool,
    address: &CompatAddress,
) -> Result<Vec<EpisodeResource>, CompatError> {
    let show_ids: Vec<i32> = episodes
        .iter()
        .map(|episode| episode.show_id)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let series_by_id: HashMap<i32, arr_compat::sonarr::dto::SeriesResource> = if include_series {
        let present: Vec<StoredShow> = show_ids
            .iter()
            .filter_map(|id| shows.get(id).cloned())
            .collect();
        load_series_views(state, &present, address)
            .await?
            .into_iter()
            .map(|view| (view.id, map::series_resource(&view)))
            .collect()
    } else {
        HashMap::new()
    };
    let (files, links) = if include_episode_file {
        tokio::try_join!(
            db::shows::files_of_shows(&state.db, &show_ids),
            db::shows::file_links_of(&state.db, &show_ids),
        )
        .map_err(failed)?
    } else {
        (Vec::new(), Vec::new())
    };
    let (files, links) =
        crate::sonarr_episodes::scope_show_files(state, &show_ids, files, links, address).await?;
    let file_details =
        crate::sonarr_episodes::load_file_details(state, &files, &links, address).await?;
    let files: HashMap<i32, db::entities::episode_files::Model> =
        files.into_iter().map(|file| (file.id, file)).collect();
    let file_of_episode: HashMap<i32, i32> = links
        .into_iter()
        .map(|link| (link.episode_id, link.episode_file_id))
        .collect();
    let root_folders: HashMap<i32, String> = db::root_folders::list(&state.db)
        .await
        .map_err(failed)?
        .into_iter()
        .map(|folder| (folder.id, folder.path))
        .collect();
    let mut resources = Vec::with_capacity(episodes.len());
    for episode in episodes {
        let Some(show) = shows.get(&episode.show_id) else {
            continue;
        };
        let path = show_path(
            root_folders
                .get(&show.root_folder_id)
                .map_or("", String::as_str),
            show,
        );
        let view = episode_view(episode, &files, &file_of_episode, &file_details);
        let mut resource = map::episode_resource(&view, &path);
        if !include_episode_file {
            resource.episode_file = None;
        }
        if include_series {
            resource.series = series_by_id.get(&show.id).cloned();
        }
        resources.push(resource);
    }
    Ok(resources)
}

/// `GET /sonarr/api/v3/wanted/missing` (`library:read`): episodes
/// without a file, paged. `monitored=true` (the default) lists episodes
/// of monitored series that are themselves monitored; false lists the
/// rest, as upstream filters them.
async fn wanted_missing(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
    address: CompatAddress,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Json<arr_compat::sonarr::dto::EpisodeResourcePagingResource>, CompatError> {
    let paging = paging(&params)?;
    let monitored = bool_param_or_default(&params, "monitored", true)?;
    let include_series = flag(&params, "includeSeries");
    let shows = scoped_shows(&state, &caller, &address).await?;
    let show_ids: Vec<i32> = shows.keys().copied().collect();
    let (episodes, links) = tokio::try_join!(
        db::shows::episodes_of_shows(&state.db, &show_ids),
        db::shows::file_links_of(&state.db, &show_ids),
    )
    .map_err(failed)?;
    let links = if address.named() {
        let files = db::shows::files_of_shows(&state.db, &show_ids)
            .await
            .map_err(failed)?;
        let (_, links) =
            crate::sonarr_episodes::scope_show_files(&state, &show_ids, files, links, &address)
                .await?;
        links
    } else {
        links
    };
    let with_file: BTreeSet<i32> = links.iter().map(|link| link.episode_id).collect();
    let mut episodes: Vec<StoredEpisode> = episodes
        .into_iter()
        .filter(|episode| !with_file.contains(&episode.id))
        .filter(|episode| {
            let Some(show) = shows.get(&episode.show_id) else {
                return false;
            };
            if monitored {
                episode.monitored && show.monitored
            } else {
                !episode.monitored || !show.monitored
            }
        })
        .collect();
    let descending = paging.direction == Direction::Descending;
    let key = paging
        .sort_key
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    episodes.sort_by(|a, b| {
        let show_title = |episode: &StoredEpisode| {
            shows
                .get(&episode.show_id)
                .map(|show| show.sort_title.as_str())
                .unwrap_or_default()
        };
        let order = match key.as_str() {
            "title" => a.title.cmp(&b.title),
            "seriestitle" | "sorttitle" => show_title(a).cmp(show_title(b)),
            _ => air_instant(a).cmp(&air_instant(b)),
        };
        if descending { order.reverse() } else { order }
    });
    let total = i32::try_from(episodes.len()).unwrap_or(i32::MAX);
    let page = page_slice(&episodes, paging.page, paging.page_size);
    let records = episode_resources(&state, &shows, page, include_series, false, &address).await?;
    Ok(Json(map::page(
        records,
        paging.page,
        paging.page_size,
        total,
        &paging.sort_key,
        paging.direction.to_sonarr(),
    )))
}

fn payload_text(payload: &serde_json::Value, key: &str) -> Option<String> {
    payload
        .get(key)
        .and_then(serde_json::Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn payload_int(payload: &serde_json::Value, key: &str) -> Option<i32> {
    payload
        .get(key)
        .and_then(serde_json::Value::as_i64)
        .and_then(|value| i32::try_from(value).ok())
}

fn payload_ints(payload: &serde_json::Value, key: &str) -> Vec<i32> {
    payload
        .get(key)
        .and_then(serde_json::Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(serde_json::Value::as_i64)
                .filter_map(|value| i32::try_from(value).ok())
                .collect()
        })
        .unwrap_or_default()
}

/// `GET /sonarr/api/v3/history` (`queue:read`): one page of show
/// history, newest first unless `sortDirection=ascending`. Episode and
/// series ids are read from the payload, falling back to the download
/// the payload names; a row whose payload kept neither reads id 0.
/// `eventType` takes the pinned enum integers.
async fn history(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
    address: CompatAddress,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Json<HistoryResourcePagingResource>, CompatError> {
    let paging = paging(&params)?;
    let mut events = Vec::new();
    for index in int_list(&params, "eventType")? {
        let kind = map::history_event_type_from_index(index).ok_or_else(|| {
            CompatError::validation("eventType", "must be a known history event type")
        })?;
        events.push(match kind {
            EpisodeHistoryEventType::Grabbed => "grabbed".to_owned(),
            EpisodeHistoryEventType::DownloadFolderImported => "imported".to_owned(),
            EpisodeHistoryEventType::DownloadFailed => "failed".to_owned(),
            EpisodeHistoryEventType::EpisodeFileDeleted => "deleted".to_owned(),
            other => other.wire().to_owned(),
        });
    }
    let series_ids = int_list(&params, "seriesIds")?;
    let episode_filter = match query_param(&params, "episodeId").map(str::trim) {
        None | Some("") => None,
        Some(raw) => Some(
            raw.parse::<i32>()
                .map_err(|_| CompatError::validation("episodeId", "must be an integer"))?,
        ),
    };
    let download_id = query_param(&params, "downloadId")
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    let include_series = flag(&params, "includeSeries");
    let include_episode = flag(&params, "includeEpisode");
    let allowed = allowed_folders_for_read(&state, &caller, Permission::QueueRead).await?;
    // Filtering (events, series and episode ids, the client's download
    // id), the library scope, the order and the page itself all happen
    // in the database, scoped by the resolved series; only this page is
    // enriched below.
    let filter = db::history::Filter {
        events,
        kind: db::history::Kind::Shows,
        ascending: paging.direction == Direction::Ascending,
        client_download_id: download_id,
        episode_id: episode_filter,
        series_ids,
        quality_profile_ids: if address.named() {
            address.profile_ids.clone()
        } else {
            Vec::new()
        },
        ..Default::default()
    };
    let (rows, db_total) = db::history::list_page(
        &state.db,
        &filter,
        allowed.as_ref(),
        u64::try_from(paging.page).unwrap_or(1),
        u64::try_from(paging.page_size).unwrap_or(10),
    )
    .await
    .map_err(failed)?;

    // Resolve ids from payloads and their downloads in batches.
    let mut payloads: Vec<serde_json::Value> = Vec::with_capacity(rows.len());
    let mut internal_ids = BTreeSet::new();
    let mut payload_episode_ids = BTreeSet::new();
    for row in &rows {
        let payload: serde_json::Value =
            serde_json::from_str(&row.entry.data).unwrap_or(serde_json::Value::Null);
        if let Some(id) = payload_int(&payload, "downloadId") {
            internal_ids.insert(id);
        }
        payload_episode_ids.extend(payload_ints(&payload, "episodeIds"));
        payloads.push(payload);
    }
    // Both per-download lookups are batched: one `IN` query for the
    // download rows and one grouped lookup for their episodes, however
    // many distinct downloads this page names.
    let mut client_ids: HashMap<i32, String> = HashMap::new();
    let mut download_shows: HashMap<i32, i32> = HashMap::new();
    let mut download_episodes: HashMap<i32, i32> = HashMap::new();
    let internal_ids: Vec<i32> = internal_ids.into_iter().collect();
    for row in db::downloads::find_by_ids(&state.db, &internal_ids)
        .await
        .map_err(failed)?
    {
        if !row.client_download_id.is_empty() {
            client_ids.insert(row.id, row.client_download_id);
        }
        if let Some(show_id) = row.show_id {
            download_shows.insert(row.id, show_id);
        }
    }
    for (id, episode_ids) in db::shows::episode_ids_of_downloads(&state.db, &internal_ids)
        .await
        .map_err(failed)?
    {
        if let Some(first) = episode_ids.first() {
            download_episodes.insert(id, *first);
            payload_episode_ids.insert(*first);
        }
    }
    let episode_models: HashMap<i32, StoredEpisode> = db::shows::episodes_by_ids(
        &state.db,
        &payload_episode_ids.iter().copied().collect::<Vec<_>>(),
    )
    .await
    .map_err(failed)?
    .into_iter()
    .map(|episode| (episode.id, episode))
    .collect();
    let resolve = |row: &db::history::Entry, payload: &serde_json::Value| {
        let internal = payload_int(payload, "downloadId");
        let from_payload = payload_ints(payload, "episodeIds")
            .into_iter()
            .next()
            .or_else(|| internal.and_then(|id| download_episodes.get(&id).copied()));
        let episode_id = from_payload.unwrap_or(0);
        let series_id = payload_int(payload, "showId")
            .or(row.show_id)
            .or_else(|| {
                episode_models
                    .get(&episode_id)
                    .map(|episode| episode.show_id)
            })
            .or_else(|| internal.and_then(|id| download_shows.get(&id).copied()))
            .unwrap_or(0);
        let download_id = payload_text(payload, "clientDownloadId")
            .or_else(|| internal.and_then(|id| client_ids.get(&id).cloned()));
        (episode_id, series_id, download_id)
    };
    let mut views: Vec<HistoryView> = Vec::with_capacity(rows.len());
    for (row, payload) in rows.iter().zip(payloads.iter()) {
        let (episode_id, series_id, download) = resolve(row, payload);
        views.push(HistoryView {
            id: row.entry.id,
            episode_id,
            series_id,
            source_title: payload_text(payload, "releaseTitle"),
            quality_id: payload_int(payload, "qualityId").unwrap_or(0),
            date: row.entry.created_at.clone(),
            download_id: download,
            event_type: map::history_event_type(&row.entry.event),
            data: map::history_data(payload),
            episode: None,
            series: None,
        });
    }
    let total = i32::try_from(db_total).unwrap_or(i32::MAX);
    let mut page_views = views;
    if include_episode || include_series {
        let shows = scoped_shows(&state, &caller, &address).await?;
        if include_episode {
            let present: Vec<StoredEpisode> = page_views
                .iter()
                .filter_map(|view| episode_models.get(&view.episode_id).cloned())
                .collect();
            let show_ids: Vec<i32> = present
                .iter()
                .map(|episode| episode.show_id)
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            let (files, links) = tokio::try_join!(
                db::shows::files_of_shows(&state.db, &show_ids),
                db::shows::file_links_of(&state.db, &show_ids),
            )
            .map_err(failed)?;
            let (files, links) =
                crate::sonarr_episodes::scope_show_files(&state, &show_ids, files, links, &address)
                    .await?;
            let file_details =
                crate::sonarr_episodes::load_file_details(&state, &files, &links, &address).await?;
            let files: HashMap<i32, db::entities::episode_files::Model> =
                files.into_iter().map(|file| (file.id, file)).collect();
            let file_of_episode: HashMap<i32, i32> = links
                .into_iter()
                .map(|link| (link.episode_id, link.episode_file_id))
                .collect();
            let by_id: HashMap<i32, StoredEpisode> = present
                .into_iter()
                .map(|episode| (episode.id, episode))
                .collect();
            for view in &mut page_views {
                if let Some(episode) = by_id.get(&view.episode_id) {
                    view.episode = Some(episode_view(
                        episode,
                        &files,
                        &file_of_episode,
                        &file_details,
                    ));
                }
            }
        }
        if include_series {
            let present: Vec<StoredShow> = page_views
                .iter()
                .filter_map(|view| shows.get(&view.series_id).cloned())
                .collect();
            let by_id: HashMap<i32, map::SeriesView> =
                load_series_views(&state, &present, &address)
                    .await?
                    .into_iter()
                    .map(|view| (view.id, view))
                    .collect();
            for view in &mut page_views {
                view.series = by_id.get(&view.series_id).cloned();
            }
        }
    }
    let records = page_views.iter().map(map::history_item).collect();
    Ok(Json(map::page(
        records,
        paging.page,
        paging.page_size,
        total,
        &paging.sort_key,
        paging.direction.to_sonarr(),
    )))
}

/// How one stored download state reads to a Sonarr client, mirroring the
/// Radarr queue mapping (docs/14).
fn queue_statuses(
    state: &str,
) -> (
    arr_compat::sonarr::dto::QueueStatus,
    arr_compat::sonarr::dto::TrackedDownloadStatus,
    arr_compat::sonarr::dto::TrackedDownloadState,
) {
    use arr_compat::sonarr::dto::QueueStatus as S;
    use arr_compat::sonarr::dto::TrackedDownloadState as T;
    use arr_compat::sonarr::dto::TrackedDownloadStatus as R;
    match state {
        "queued" => (S::Queued, R::Ok, T::Downloading),
        "downloading" => (S::Downloading, R::Ok, T::Downloading),
        "paused" => (S::Paused, R::Ok, T::Downloading),
        "completed" => (S::Completed, R::Ok, T::ImportPending),
        "importing" => (S::Completed, R::Ok, T::Importing),
        "importFailed" => (S::Failed, R::Error, T::ImportBlocked),
        "failed" => (S::Failed, R::Error, T::Failed),
        "imported" => (S::Completed, R::Ok, T::Imported),
        _ => (S::Unknown, R::Warning, T::Ignored),
    }
}

/// The queue views every Sonarr queue read shares (`/queue`,
/// `/queue/status`, `/queue/details`): active show downloads in the
/// caller's libraries with live client progress, newest grab first.
/// Movie downloads are not Sonarr's and stay out.
async fn load_queue_views(
    caller: &ApiKeyCaller,
    state: &AppState,
    address: &CompatAddress,
) -> Result<Vec<QueueView>, CompatError> {
    let allowed = allowed_folders_for_read(state, caller, Permission::QueueRead).await?;
    let rows = db::downloads::list_active(&state.db)
        .await
        .map_err(failed)?
        .into_iter()
        .filter(|row| row.show_id.is_some())
        .filter(|row| {
            allowed
                .as_ref()
                .is_none_or(|allowed| allowed.contains(&row.root_folder_id))
        })
        .collect::<Vec<_>>();
    let rows: Vec<_> = if address.named() {
        let show_ids: Vec<i32> = rows
            .iter()
            .filter_map(|row| row.show_id)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let profiles = db::shows::profiles_of_shows(&state.db, &show_ids)
            .await
            .map_err(failed)?;
        let allowed_links: HashSet<i32> = profiles
            .into_iter()
            .filter(|link| address.contains(link.quality_profile_id))
            .map(|link| link.id)
            .collect();
        rows.into_iter()
            .filter(|row| {
                row.download
                    .show_profile_id
                    .is_some_and(|link| allowed_links.contains(&link))
            })
            .collect()
    } else {
        rows
    };
    let rows_by_id: HashMap<i32, db::downloads::QueuedDownload> = rows
        .iter()
        .map(|row| (row.download.id, row.clone()))
        .collect();
    let items = crate::queue::active_queue_items_compat(state, rows).await;

    let show_ids: Vec<i32> = items
        .iter()
        .filter_map(|item| item.show_id)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let shows: HashMap<i32, StoredShow> = db::shows::list(&state.db)
        .await
        .map_err(failed)?
        .into_iter()
        .filter(|show| show_ids.contains(&show.id))
        .map(|show| (show.id, show))
        .collect();
    let series_by_id: HashMap<i32, map::SeriesView> =
        load_series_views(state, &shows.values().cloned().collect::<Vec<_>>(), address)
            .await?
            .into_iter()
            .map(|view| (view.id, view))
            .collect();
    let episode_ids: Vec<i32> = items
        .iter()
        .flat_map(|item| item.episode_ids.iter().copied())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let (episode_models, files, links) = tokio::try_join!(
        db::shows::episodes_by_ids(&state.db, &episode_ids),
        db::shows::files_of_shows(&state.db, &show_ids),
        db::shows::file_links_of(&state.db, &show_ids),
    )
    .map_err(failed)?;
    let episodes_by_id: HashMap<i32, StoredEpisode> = episode_models
        .into_iter()
        .map(|episode| (episode.id, episode))
        .collect();
    let (files, links) =
        crate::sonarr_episodes::scope_show_files(state, &show_ids, files, links, address).await?;
    let file_details =
        crate::sonarr_episodes::load_file_details(state, &files, &links, address).await?;
    let files: HashMap<i32, db::entities::episode_files::Model> =
        files.into_iter().map(|file| (file.id, file)).collect();
    let file_of_episode: HashMap<i32, i32> = links
        .into_iter()
        .map(|link| (link.episode_id, link.episode_file_id))
        .collect();

    let mut views = Vec::with_capacity(items.len());
    for item in &items {
        let Some(row) = rows_by_id.get(&item.id) else {
            continue;
        };
        let (status, tracked_status, tracked_state) = queue_statuses(&item.state);
        let progress = if matches!(
            item.state.as_str(),
            "completed" | "importing" | "importFailed"
        ) {
            1.0
        } else {
            item.progress.clamp(0.0, 1.0)
        };
        let size = item.size.max(0) as f64;
        let first_episode = item
            .episode_ids
            .iter()
            .filter_map(|id| episodes_by_id.get(id))
            .min_by_key(|episode| (episode.season_number, episode.episode_number));
        views.push(QueueView {
            id: item.id,
            series: item.show_id.and_then(|id| series_by_id.get(&id).cloned()),
            episode: first_episode
                .map(|episode| episode_view(episode, &files, &file_of_episode, &file_details)),
            season_number: first_episode.map(|episode| episode.season_number),
            quality_id: item.quality_id,
            languages: Vec::new(),
            title: item.release_title.clone(),
            size,
            size_left: size * (1.0 - progress),
            time_left_seconds: item.eta.filter(|eta| *eta >= 0).map(|eta| eta as u64),
            estimated_completion: item.eta.filter(|eta| *eta >= 0).and_then(|eta| {
                Utc::now()
                    .checked_add_signed(chrono::TimeDelta::seconds(eta))
                    .map(|time| time.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
            }),
            added: Some(item.grabbed_at.clone()),
            status,
            tracked_status,
            tracked_state,
            status_messages: item.error.as_ref().map_or_else(Vec::new, |error| {
                let title = if item.state == "importFailed" {
                    "Import failed"
                } else {
                    "Error"
                };
                vec![(title.to_owned(), vec![error.clone()])]
            }),
            error_message: item.error.clone(),
            download_id: Some(row.download.client_download_id.clone()),
            protocol: match row.client.as_ref().map(|client| client.kind.as_str()) {
                Some("qbittorrent") => DownloadProtocol::Torrent,
                Some("sabnzbd") => DownloadProtocol::Usenet,
                _ => DownloadProtocol::Unknown,
            },
            download_client: item.download_client_name.clone(),
            indexer: None,
            output_path: row.download.content_path.clone(),
        });
    }
    Ok(views)
}

fn sort_queue(views: &mut [QueueView], sort_key: &str, descending: bool) {
    let flip = |ordering: Ordering| {
        if descending {
            ordering.reverse()
        } else {
            ordering
        }
    };
    match sort_key.to_ascii_lowercase().as_str() {
        "timeleft" => views.sort_by(|a, b| match (a.time_left_seconds, b.time_left_seconds) {
            (Some(left), Some(right)) => flip(left.cmp(&right)),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        }),
        "sizeleft" => views.sort_by(|a, b| flip(a.size_left.total_cmp(&b.size_left))),
        "size" => views.sort_by(|a, b| flip(a.size.total_cmp(&b.size))),
        "added" => views.sort_by(|a, b| flip(a.added.cmp(&b.added))),
        "title" => views.sort_by(|a, b| flip(a.title.cmp(&b.title))),
        "estimatedcompletiontime" => {
            views.sort_by(
                |a, b| match (&a.estimated_completion, &b.estimated_completion) {
                    (Some(left), Some(right)) => flip(left.cmp(right)),
                    (Some(_), None) => Ordering::Less,
                    (None, Some(_)) => Ordering::Greater,
                    (None, None) => Ordering::Equal,
                },
            )
        }
        "downloadclient" => views.sort_by(|a, b| flip(a.download_client.cmp(&b.download_client))),
        "" => {}
        other => {
            tracing::warn!(sort_key = %other, "sonarr compat queue: unknown sortKey, keeping stored order");
        }
    }
}

fn queue_resources(
    views: &[QueueView],
    include_series: bool,
    include_episode: bool,
) -> Vec<QueueResource> {
    views
        .iter()
        .map(|view| {
            let mut resource = map::queue_item(view);
            if !include_series {
                resource.series = None;
            }
            if !include_episode {
                resource.episode = None;
            }
            resource
        })
        .collect()
}

/// `GET /sonarr/api/v3/queue` (`queue:read`): one page of active show
/// downloads with live client progress (Homarr's and Homepage's queue
/// blocks read this).
async fn list_queue(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
    address: CompatAddress,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Json<QueueResourcePagingResource>, CompatError> {
    let paging = paging(&params)?;
    let include_series = flag(&params, "includeSeries");
    let include_episode = flag(&params, "includeEpisode");
    let mut views = load_queue_views(&caller, &state, &address).await?;
    sort_queue(
        &mut views,
        &paging.sort_key,
        paging.direction == Direction::Descending,
    );
    let total = i32::try_from(views.len()).unwrap_or(i32::MAX);
    let page = page_slice(&views, paging.page, paging.page_size);
    Ok(Json(map::page(
        queue_resources(page, include_series, include_episode),
        paging.page,
        paging.page_size,
        total,
        &paging.sort_key,
        paging.direction.to_sonarr(),
    )))
}

/// `GET /sonarr/api/v3/queue/details` (`queue:read`): every queue
/// record, unpaged, in stored order (Homepage's queue block reads this).
async fn queue_details(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
    address: CompatAddress,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Json<Vec<QueueResource>>, CompatError> {
    let views = load_queue_views(&caller, &state, &address).await?;
    Ok(Json(queue_resources(
        &views,
        flag(&params, "includeSeries"),
        flag(&params, "includeEpisode"),
    )))
}

/// `GET /sonarr/api/v3/queue/status` (`queue:read`): totals and
/// error/warning flags, split by whether the series is known, as
/// upstream counts them.
async fn queue_status(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
    address: CompatAddress,
) -> Result<Json<QueueStatusResource>, CompatError> {
    let views = load_queue_views(&caller, &state, &address).await?;
    use arr_compat::sonarr::dto::TrackedDownloadStatus;
    let known = |view: &QueueView| view.series.is_some();
    let is_error = |view: &QueueView| view.tracked_status == TrackedDownloadStatus::Error;
    let is_warning = |view: &QueueView| view.tracked_status == TrackedDownloadStatus::Warning;
    let count = |pick: &dyn Fn(&QueueView) -> bool| {
        i32::try_from(views.iter().filter(|view| pick(view)).count()).unwrap_or(i32::MAX)
    };
    Ok(Json(map::queue_status(&map::QueueStatusView {
        total_count: count(&|_| true),
        count: count(&|view| known(view)),
        unknown_count: count(&|view| !known(view)),
        errors: views.iter().any(|view| known(view) && is_error(view)),
        warnings: views.iter().any(|view| known(view) && is_warning(view)),
        unknown_errors: views.iter().any(|view| !known(view) && is_error(view)),
        unknown_warnings: views.iter().any(|view| !known(view) && is_warning(view)),
    })))
}

/// `GET /sonarr/feed/v3/calendar/sonarr.ics` (`library:read`): one event
/// per episode airing in the window, as upstream's feed builds them.
async fn feed_calendar(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
    address: CompatAddress,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, CompatError> {
    let include_unmonitored = flag(&params, "unmonitored");
    let premieres_only = flag(&params, "premieresOnly");
    let as_all_day = flag(&params, "asAllDay");
    let ics = |events: Vec<IcsEvent>| {
        crate::dashboard::ics_response("Sonarr TV Schedule", "-//Unseenarr//Sonarr//EN", events)
            .map_err(failed)
    };
    if asked_tags(&params) {
        return ics(Vec::new());
    }
    let (start_date, end_date) = feed_window(&params)?;
    let shows = scoped_shows(&state, &caller, &address).await?;
    let show_ids: Vec<i32> = shows.keys().copied().collect();
    let (episodes, links) = tokio::try_join!(
        db::shows::episodes_of_shows(&state.db, &show_ids),
        db::shows::file_links_of(&state.db, &show_ids),
    )
    .map_err(failed)?;
    let links = if address.named() {
        let files = db::shows::files_of_shows(&state.db, &show_ids)
            .await
            .map_err(failed)?;
        let (_, links) =
            crate::sonarr_episodes::scope_show_files(&state, &show_ids, files, links, &address)
                .await?;
        links
    } else {
        links
    };
    let with_file: BTreeSet<i32> = links.iter().map(|link| link.episode_id).collect();
    let mut episodes: Vec<StoredEpisode> = episodes
        .into_iter()
        .filter(|episode| shows.contains_key(&episode.show_id))
        .filter(|episode| include_unmonitored || episode.monitored)
        .filter(|episode| {
            if premieres_only {
                episode.season_number != 0 && episode.episode_number == 1
            } else {
                true
            }
        })
        .filter(|episode| {
            air_instant(episode).is_some_and(|instant| {
                let day = instant.date_naive();
                day >= start_date && day <= end_date
            })
        })
        .collect();
    episodes.sort_by_key(air_instant);
    let mut events = Vec::with_capacity(episodes.len());
    for episode in &episodes {
        let Some(show) = shows.get(&episode.show_id) else {
            continue;
        };
        let Some(air) = air_instant(episode) else {
            continue;
        };
        let summary = if show.series_type == "daily" {
            format!("{} - {}", show.title, episode.title)
        } else {
            format!(
                "{} - {}x{:02} - {}",
                show.title, episode.season_number, episode.episode_number, episode.title
            )
        };
        let (start, end) = if as_all_day {
            (IcsDate::Date(air.date_naive()), None)
        } else {
            let end = episode
                .runtime
                .filter(|runtime| *runtime > 0)
                .and_then(|runtime| {
                    air.checked_add_signed(chrono::TimeDelta::minutes(i64::from(runtime)))
                        .map(IcsDate::DateTime)
                });
            (IcsDate::DateTime(air), end)
        };
        events.push(IcsEvent {
            uid: format!("Unseenarr_episode_{}", episode.id),
            status: if with_file.contains(&episode.id) {
                "CONFIRMED"
            } else {
                "TENTATIVE"
            },
            start,
            end,
            summary,
            description: episode.overview.clone(),
        });
    }
    ics(events)
}
