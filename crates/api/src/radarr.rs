//! Radarr v3 compatibility API mounted at `/radarr/api/v3`
//! (docs/14-compatibility.md, section D).

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use arr_compat::radarr::dto::{
    CommandResource, CommandStatus, DownloadProtocol, LanguageResource, QualityProfileResource,
    QueueResource, QueueResourcePagingResource, QueueStatus, QueueStatusResource,
    RootFolderResource, SortDirection, SystemResource, TagResource, TrackedDownloadState,
    TrackedDownloadStatus,
};
use arr_compat::radarr::map::{
    self, CommandKind, CommandRequest, CommandView, ProfileFormatScoreView, ProfileView,
    QueueStatusView, QueueView, RootFolderView, SystemView,
};
use axum::Json;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, Query, State};
use axum::http::{Method, StatusCode};
use db::tags::TagError;
use serde_json::json;
use unseenarr_core::permission::Permission;
use unseenarr_core::profile::Item;

use crate::AppState;
use crate::audit::{Actor, ClientIp, Event, record};
use crate::compat::{ApiKeyCaller, CompatError, CompatJson, CompatRouter, ValidationFailure};
use crate::compat_addresses::{CompatAddress, movie_in_address, profiles_for_address};
use crate::queue::QueueItem;
use crate::radarr_movies::{allowed_folders_for_read, load_movie_views, query_param};
use crate::tags::{LabelError, validate_label};
use crate::{downloads, missing_search, radarr_movies, radarr_recyclarr};

/// Mount prefix for the Radarr v3 compatibility router.
pub const API_BASE: &str = "/radarr/api/v3";

/// Mount prefix for the Radarr calendar feed, outside `/api/v3` like
/// upstream (`/feed/v3/calendar/radarr.ics`).
pub const FEED_BASE: &str = "/radarr/feed/v3";

/// Every Radarr v3 compatibility route is registered here with its required
/// permission. Routes are served case-insensitively with API-key-only auth;
/// anything unimplemented falls back to a logged `501 Not Implemented` JSON
/// response.
#[must_use]
pub fn routes() -> CompatRouter {
    CompatRouter::with_base(API_BASE)
        .require(
            Permission::SettingsRead,
            Method::GET,
            "/system/status",
            system_status,
        )
        .require(
            Permission::ProfilesRead,
            Method::GET,
            "/qualityprofile",
            list_quality_profiles,
        )
        .require(
            Permission::ProfilesRead,
            Method::GET,
            "/language",
            list_languages,
        )
        .require(
            Permission::SettingsRead,
            Method::GET,
            "/rootfolder",
            list_root_folders,
        )
        .require(
            Permission::LibraryRead,
            Method::GET,
            "/movie",
            radarr_movies::list_movies,
        )
        .require(
            Permission::LibraryRead,
            Method::GET,
            "/movie/lookup",
            radarr_movies::lookup_movie,
        )
        .require(
            Permission::LibraryRead,
            Method::GET,
            "/movie/{id}",
            radarr_movies::get_movie,
        )
        .require(
            Permission::LibraryAdd,
            Method::POST,
            "/movie",
            radarr_movies::create_movie,
        )
        .require(
            Permission::LibraryEdit,
            Method::PUT,
            "/movie",
            radarr_movies::update_movie,
        )
        .require(
            Permission::LibraryEdit,
            Method::PUT,
            "/movie/{id}",
            radarr_movies::update_movie_by_id,
        )
        .require(
            Permission::LibraryEdit,
            Method::PUT,
            "/movie/editor",
            radarr_movies::bulk_update_movies,
        )
        .require(
            Permission::LibraryDelete,
            Method::DELETE,
            "/movie/{id}",
            radarr_movies::delete_movie,
        )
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
        .require_any(
            &[Permission::SearchRun, Permission::QueueRead],
            Method::POST,
            "/command",
            run_command,
        )
        .require(Permission::LibraryRead, Method::GET, "/tag", list_tags)
        .require(Permission::LibraryEdit, Method::POST, "/tag", create_tag)
        .require(
            Permission::LibraryEdit,
            Method::PUT,
            "/tag/{id}",
            update_tag,
        )
        .merge(crate::radarr_dashboard::routes())
        .merge(radarr_recyclarr::routes())
}

fn failed(error: impl std::fmt::Display) -> CompatError {
    tracing::error!(%error, "radarr compat");
    CompatError::internal()
}

async fn system_status(
    State(state): State<AppState>,
    address: CompatAddress,
) -> Json<SystemResource> {
    let startup_path = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(|dir| dir.to_string_lossy().into_owned()))
        .unwrap_or_default();
    let app_data = state
        .logs_dir
        .parent()
        .map(|dir| dir.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut resource = map::system(&SystemView {
        start_time: state.started_at.clone(),
        startup_path,
        app_data,
        os_name: std::env::consts::OS.to_owned(),
        os_version: String::new(),
    });
    if address.named() {
        resource.url_base = format!(
            "{}{}/{}",
            state.base_path,
            arr_compat::radarr::URL_BASE,
            address.slug
        );
    } else if !state.base_path.is_empty() {
        resource.url_base = format!("{}{}", state.base_path, arr_compat::radarr::URL_BASE);
    }
    Json(resource)
}

async fn list_languages() -> Json<Vec<LanguageResource>> {
    Json(map::language_resources())
}

async fn list_quality_profiles(
    State(state): State<AppState>,
    address: CompatAddress,
) -> Result<Json<Vec<QualityProfileResource>>, CompatError> {
    let profiles = profiles_for_address(&state, &address, db::profiles::MOVIE)
        .await
        .map_err(failed)?;
    let ids: Vec<i32> = profiles.iter().map(|profile| profile.id).collect();
    let mut scores = db::profiles::format_scores_for_profiles(&state.db, &ids)
        .await
        .map_err(failed)?;
    let resources = profiles
        .into_iter()
        .map(|model| {
            let format_scores = scores.remove(&model.id).unwrap_or_default();
            profile_resource(model, format_scores)
        })
        .collect::<Result<Vec<_>, CompatError>>()?;
    Ok(Json(resources))
}

/// A stored profile as Radarr's `QualityProfileResource`.
pub(crate) fn profile_resource(
    model: db::entities::quality_profiles::Model,
    format_scores: Vec<db::profiles::ProfileFormatScore>,
) -> Result<QualityProfileResource, CompatError> {
    let items: Vec<Item> = serde_json::from_value(model.items).map_err(failed)?;
    Ok(map::quality_profile(&ProfileView {
        id: model.id,
        name: model.name,
        upgrade_allowed: model.upgrade_allowed,
        cutoff_quality_id: model.cutoff_quality_id,
        items,
        language: model.language,
        min_format_score: model.min_format_score,
        cutoff_format_score: model.cutoff_format_score,
        min_upgrade_format_score: model.min_upgrade_format_score,
        format_scores: format_scores
            .into_iter()
            .map(|entry| ProfileFormatScoreView {
                custom_format_id: entry.custom_format_id,
                name: entry.name,
                score: entry.score,
            })
            .collect(),
    }))
}

async fn list_root_folders(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
) -> Result<Json<Vec<RootFolderResource>>, CompatError> {
    let folders =
        crate::root_folders::load_all_for_caller(&state, &caller, Permission::SettingsRead)
            .await
            .map_err(failed)?;
    let resources = folders
        .into_iter()
        .filter(|folder| folder.media_kind == db::profiles::MOVIE)
        .map(|folder| {
            map::root_folder(&RootFolderView {
                id: folder.id,
                path: folder.path,
                accessible: folder.accessible,
                free_space: folder
                    .free_space
                    .map(|bytes| i64::try_from(bytes).unwrap_or(i64::MAX)),
                unmapped: folder.unmapped_folders,
            })
        })
        .collect();
    Ok(Json(resources))
}

fn validate_tag_label(raw: &str) -> Result<String, CompatError> {
    validate_label(raw).map_err(|error| {
        let code = match error {
            LabelError::Empty => "NotEmptyValidator",
            LabelError::TooLong => "MaximumLengthValidator",
            LabelError::InvalidChars => "RegularExpressionValidator",
        };
        CompatError::validation_errors(vec![
            ValidationFailure::new("label", error.message())
                .attempted_value(raw)
                .error_code(code),
        ])
    })
}

fn tag_error(error: TagError, attempted_label: &str) -> CompatError {
    match error {
        TagError::NotFound => CompatError::not_found(),
        TagError::LabelTaken => CompatError::validation_errors(vec![
            ValidationFailure::new("label", "A tag with this label already exists")
                .attempted_value(attempted_label)
                .error_code("TagExistsValidator"),
        ]),
        TagError::InUse => CompatError::bad_request("Tag is in use"),
        TagError::Db(error) => failed(error),
    }
}

async fn list_tags(State(state): State<AppState>) -> Result<Json<Vec<TagResource>>, CompatError> {
    let tags = db::tags::list(&state.db).await.map_err(failed)?;
    Ok(Json(
        tags.into_iter()
            .map(|tag| map::tag(tag.id, &tag.label))
            .collect(),
    ))
}

async fn create_tag(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
    ip: ClientIp,
    body: Result<CompatJson<TagResource>, CompatError>,
) -> Result<(StatusCode, Json<TagResource>), CompatError> {
    let CompatJson(body) = body?;
    let label = validate_tag_label(&body.label)?;
    let created = db::tags::create(&state.db, label.clone())
        .await
        .map_err(|error| tag_error(error, &label))?;
    let event = Event::new("tag.created")
        .target("tag", created.id)
        .data(json!({ "label": created.label }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok((
        StatusCode::CREATED,
        Json(map::tag(created.id, &created.label)),
    ))
}

async fn update_tag(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
    ip: ClientIp,
    path: Result<Path<i32>, PathRejection>,
    body: Result<CompatJson<TagResource>, CompatError>,
) -> Result<(StatusCode, Json<TagResource>), CompatError> {
    let Path(id) = path.map_err(|_| CompatError::invalid_id())?;
    let CompatJson(body) = body?;
    let label = validate_tag_label(&body.label)?;
    let before = db::tags::find(&state.db, id)
        .await
        .map_err(failed)?
        .ok_or_else(CompatError::not_found)?;
    let renamed = db::tags::rename(&state.db, id, label.clone())
        .await
        .map_err(|error| tag_error(error, &label))?;
    let event = Event::new("tag.renamed")
        .target("tag", id)
        .data(json!({ "old": before.label, "new": renamed.label }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok((
        StatusCode::ACCEPTED,
        Json(map::tag(renamed.id, &renamed.label)),
    ))
}

/// `POST /radarr/api/v3/command` (`MoviesSearch`, `RefreshMonitoredDownloads`).
///
/// The route gate accepts either permission; the command name picks the
/// specific one (`search:run` to search, `queue:read` to refresh), enforced
/// here. Any other name is `501`, as in docs/14. Work runs in a spawned task
/// like search-on-add, and the response is a queued `CommandResource` with
/// id `0`: there is no command store and no `GET /command/{id}` polling.
async fn run_command(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
    address: CompatAddress,
    body: Result<CompatJson<CommandRequest>, CompatError>,
) -> Result<(StatusCode, Json<CommandResource>), CompatError> {
    let CompatJson(request) = body?;
    let name = match request.kind() {
        CommandKind::MoviesSearch { movie_ids } => {
            if !caller.has(Permission::SearchRun) {
                return Err(CompatError::forbidden(Permission::SearchRun));
            }
            let limit = missing_search::run_limit(&state).await;
            let skipped = movie_ids.len().saturating_sub(limit);
            if skipped > 0 {
                tracing::warn!(
                    skipped,
                    limit,
                    "radarr compat MoviesSearch: run limit reached, skipping remaining movies"
                );
            }
            let state = state.clone();
            let caller = caller.clone();
            let address = address.clone();
            tokio::spawn(async move {
                if crate::automation::paused(&state).await {
                    tracing::warn!(
                        "radarr compat MoviesSearch: search skipped because automation is paused"
                    );
                    return;
                }
                let delay = missing_search::indexer_delay_ms(&state).await;
                let actor = crate::events::actor_of(&caller);
                let mut searched = 0usize;
                for movie_id in movie_ids.into_iter().take(limit) {
                    let movie = match db::movies::find(&state.db, movie_id).await {
                        Ok(Some(movie)) => movie,
                        Ok(None) => {
                            tracing::warn!(movie_id, "radarr compat MoviesSearch: no such movie");
                            continue;
                        }
                        Err(error) => {
                            tracing::warn!(movie_id, %error, "radarr compat MoviesSearch: movie lookup failed");
                            continue;
                        }
                    };
                    if !movie_in_address(&movie, &address) {
                        tracing::warn!(
                            movie_id,
                            "radarr compat MoviesSearch: movie is not on this server address"
                        );
                        continue;
                    }
                    // Fail closed: only search when the movie's library is
                    // known and the key may search in it. A lookup error or
                    // an unknown root folder skips the movie, exactly like a
                    // movie outside the key's libraries (the queued response
                    // is identical either way, so existence is not leaked).
                    let allowed = match db::libraries::library_of_root_folder(
                        &state.db,
                        movie.model.root_folder_id,
                    )
                    .await
                    {
                        Ok(Some(library_id)) => {
                            caller.allows_in_library(Permission::SearchRun, library_id)
                        }
                        Ok(None) => false,
                        Err(error) => {
                            tracing::warn!(
                                movie_id,
                                %error,
                                "radarr compat MoviesSearch: library lookup failed, skipping movie"
                            );
                            false
                        }
                    };
                    if !allowed {
                        tracing::warn!(
                            movie_id,
                            "radarr compat MoviesSearch: movie outside the key's libraries"
                        );
                        continue;
                    }
                    if searched > 0 {
                        missing_search::sleep_delay(delay).await;
                    }
                    searched += 1;
                    if let Err(problem) = missing_search::search_movie_for_profiles(
                        &state,
                        &movie,
                        &actor,
                        address.profile_filter(),
                    )
                    .await
                    {
                        tracing::warn!(
                            movie_id,
                            detail = %problem.title,
                            "radarr compat MoviesSearch: search failed"
                        );
                    }
                }
            });
            "MoviesSearch"
        }
        CommandKind::RefreshMonitoredDownloads => {
            if !caller.has(Permission::QueueRead) {
                return Err(CompatError::forbidden(Permission::QueueRead));
            }
            let interval = downloads::compat_refresh_interval(&state).await;
            if state.compat_refresh.allow(interval).await {
                let state = state.clone();
                tokio::spawn(async move {
                    let mut poller = downloads::Poller::new();
                    let now = chrono::Utc::now().timestamp();
                    if let Err(error) = poller.poll(&state, now, 2).await {
                        tracing::warn!(%error, "radarr compat RefreshMonitoredDownloads: poll failed");
                    }
                });
            } else {
                tracing::debug!(
                    "radarr compat RefreshMonitoredDownloads: inside the refresh interval, skipping poll"
                );
            }
            "RefreshMonitoredDownloads"
        }
        CommandKind::Unsupported(name) => {
            tracing::warn!(
                method = "POST",
                path = "/radarr/api/v3/command",
                command = %name,
                "unimplemented compat endpoint"
            );
            return Err(CompatError::not_implemented(
                &Method::POST,
                "/radarr/api/v3/command",
            ));
        }
    };
    Ok((
        StatusCode::CREATED,
        Json(map::command(&CommandView {
            id: 0,
            name: name.to_owned(),
            status: CommandStatus::Queued,
            queued: db::now(),
            started: None,
            ended: None,
        })),
    ))
}

/// How one stored download state reads to a Radarr client: the queue
/// `status`, the tracked-download status Seerr acts on, and the tracked
/// state. A failed import is the download client's finished work blocked at
/// import: `failed` / `error` / `importBlocked`.
fn queue_statuses(state: &str) -> (QueueStatus, TrackedDownloadStatus, TrackedDownloadState) {
    use QueueStatus as S;
    use TrackedDownloadState as T;
    use TrackedDownloadStatus as R;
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

fn queue_view(
    item: &QueueItem,
    row: &db::downloads::QueuedDownload,
    movie: Option<arr_compat::radarr::map::MovieView>,
) -> QueueView {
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
    let estimated_completion = item.eta.filter(|eta| *eta >= 0).and_then(|eta| {
        chrono::Utc::now()
            .checked_add_signed(chrono::TimeDelta::seconds(eta))
            .map(|time| time.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
    });
    QueueView {
        id: item.id,
        movie,
        quality_id: item.quality_id,
        title: item.release_title.clone(),
        size,
        size_left: size * (1.0 - progress),
        time_left_seconds: item.eta.filter(|eta| *eta >= 0).map(|eta| eta as u64),
        estimated_completion,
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
        custom_formats: Vec::new(),
        custom_format_score: item.custom_format_score,
    }
}

/// Orders queue records by a Radarr `sortKey`. Missing values (an unknown
/// time left, say) sort last in both directions. An unrecognised key keeps
/// the stored order (newest grab first).
fn sort_queue(records: &mut [QueueView], sort_key: &str, descending: bool) {
    let flip = |ordering: Ordering| {
        if descending {
            ordering.reverse()
        } else {
            ordering
        }
    };
    match sort_key.to_ascii_lowercase().as_str() {
        "timeleft" => records.sort_by(|a, b| match (a.time_left_seconds, b.time_left_seconds) {
            (Some(left), Some(right)) => flip(left.cmp(&right)),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        }),
        "sizeleft" => records.sort_by(|a, b| flip(a.size_left.total_cmp(&b.size_left))),
        "size" => records.sort_by(|a, b| flip(a.size.total_cmp(&b.size))),
        "added" => records.sort_by(|a, b| flip(a.added.cmp(&b.added))),
        "title" => records.sort_by(|a, b| flip(a.title.cmp(&b.title))),
        "estimatedcompletiontime" => {
            records.sort_by(
                |a, b| match (&a.estimated_completion, &b.estimated_completion) {
                    (Some(left), Some(right)) => flip(left.cmp(right)),
                    (Some(_), None) => Ordering::Less,
                    (None, Some(_)) => Ordering::Greater,
                    (None, None) => Ordering::Equal,
                },
            )
        }
        "downloadclient" => records.sort_by(|a, b| flip(a.download_client.cmp(&b.download_client))),
        "" => {}
        other => {
            tracing::warn!(sort_key = %other, "radarr compat queue: unknown sortKey, keeping stored order");
        }
    }
}

fn paging_param(
    params: &HashMap<String, String>,
    name: &str,
    default: i32,
) -> Result<i32, CompatError> {
    match query_param(params, name).map(str::trim) {
        None | Some("") => Ok(default),
        Some(raw) => raw
            .parse::<i32>()
            .ok()
            .filter(|value| *value >= 1)
            .ok_or_else(|| CompatError::validation(name, "must be a positive integer")),
    }
}

/// The queue views every Radarr queue read shares (`/queue`,
/// `/queue/status`, `/queue/details`): active downloads in the caller's
/// libraries with live client progress, newest grab first. Downloads
/// without a movie (show downloads) keep `movie: null`, as before.
async fn load_queue_views(
    caller: &ApiKeyCaller,
    state: &AppState,
    address: &CompatAddress,
) -> Result<Vec<QueueView>, CompatError> {
    let allowed = allowed_folders_for_read(state, caller, Permission::QueueRead).await?;
    let rows = db::downloads::list_active(&state.db)
        .await
        .map_err(failed)?;
    let rows_by_id: HashMap<i32, db::downloads::QueuedDownload> = rows
        .iter()
        .map(|row| (row.download.id, row.clone()))
        .collect();
    let rows: Vec<_> = match allowed {
        None => rows,
        Some(allowed) => rows
            .into_iter()
            .filter(|row| allowed.contains(&row.root_folder_id))
            .collect(),
    };
    let items = crate::queue::active_queue_items_compat(state, rows).await;

    let movie_ids: Vec<i32> = items
        .iter()
        .filter_map(|item| item.movie_id)
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let mut stored = Vec::new();
    for movie_id in movie_ids {
        if let Some(movie) = db::movies::find(&state.db, movie_id)
            .await
            .map_err(failed)?
        {
            stored.push(movie);
        }
    }
    let allowed_links: HashSet<i32> = stored
        .iter()
        .flat_map(|movie| movie.profiles.iter())
        .filter(|profile| address.contains(profile.quality_profile_id))
        .map(|profile| profile.id)
        .collect();
    let items: Vec<_> = if address.named() {
        items
            .into_iter()
            .filter(|item| {
                rows_by_id
                    .get(&item.id)
                    .and_then(|row| row.download.movie_profile_id)
                    .is_some_and(|link| allowed_links.contains(&link))
            })
            .collect()
    } else {
        items
    };
    let movies: HashMap<i32, arr_compat::radarr::map::MovieView> =
        load_movie_views(state, &stored, address)
            .await?
            .into_iter()
            .map(|view| (view.id, view))
            .collect();

    let views: Vec<QueueView> = items
        .iter()
        .filter_map(|item| {
            rows_by_id.get(&item.id).map(|row| {
                queue_view(
                    item,
                    row,
                    item.movie_id
                        .and_then(|movie_id| movies.get(&movie_id).cloned()),
                )
            })
        })
        .collect();
    Ok(views)
}

/// `GET /radarr/api/v3/queue`: one page of active downloads with live client
/// progress, mapped like Radarr's queue records (docs/14).
async fn list_queue(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
    address: CompatAddress,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Json<QueueResourcePagingResource>, CompatError> {
    let page = paging_param(&params, "page", 1)?;
    let page_size = paging_param(&params, "pageSize", 10)?;
    // Same page-size bound as the dashboard paging reads (docs/14).
    if page_size > crate::dashboard::MAX_PAGE_SIZE {
        return Err(CompatError::validation("pageSize", "must be 1 to 500"));
    }
    let sort_key = query_param(&params, "sortKey")
        .unwrap_or_default()
        .to_owned();
    let sort_direction = match query_param(&params, "sortDirection")
        .map(str::trim)
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "" | "default" => SortDirection::Default,
        "ascending" | "asc" => SortDirection::Ascending,
        "descending" | "desc" => SortDirection::Descending,
        _ => {
            return Err(CompatError::validation(
                "sortDirection",
                "must be ascending or descending",
            ));
        }
    };
    let mut views = load_queue_views(&caller, &state, &address).await?;
    // Radarr treats the default direction as ascending for a named sort key.
    sort_queue(
        &mut views,
        &sort_key,
        sort_direction == SortDirection::Descending,
    );
    let now = db::now();
    let total = i32::try_from(views.len()).unwrap_or(i32::MAX);
    let start = (page - 1).saturating_mul(page_size).max(0) as usize;
    let page_records: Vec<QueueResource> = views
        .iter()
        .skip(start)
        .take(page_size.max(0) as usize)
        .map(|view| map::queue_item(view, &now))
        .collect();
    Ok(Json(map::page(
        page_records,
        page,
        page_size,
        total,
        &sort_key,
        sort_direction,
    )))
}

/// `GET /radarr/api/v3/queue/details`: every queue record, unpaged, in
/// stored order (Homepage's queue block reads this).
async fn queue_details(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
    address: CompatAddress,
) -> Result<Json<Vec<QueueResource>>, CompatError> {
    let views = load_queue_views(&caller, &state, &address).await?;
    let now = db::now();
    Ok(Json(
        views
            .iter()
            .map(|view| map::queue_item(view, &now))
            .collect(),
    ))
}

/// `GET /radarr/api/v3/queue/status`: totals and error/warning flags,
/// split by whether the movie is known, as upstream counts them.
async fn queue_status(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
    address: CompatAddress,
) -> Result<Json<QueueStatusResource>, CompatError> {
    let views = load_queue_views(&caller, &state, &address).await?;
    let known = |view: &QueueView| view.movie.is_some();
    let is_error = |view: &QueueView| view.tracked_status == TrackedDownloadStatus::Error;
    let is_warning = |view: &QueueView| view.tracked_status == TrackedDownloadStatus::Warning;
    let count = |pick: &dyn Fn(&QueueView) -> bool| {
        i32::try_from(views.iter().filter(|view| pick(view)).count()).unwrap_or(i32::MAX)
    };
    Ok(Json(map::queue_status(&QueueStatusView {
        total_count: count(&|_| true),
        count: count(&|view| known(view)),
        unknown_count: count(&|view| !known(view)),
        errors: views.iter().any(|view| known(view) && is_error(view)),
        warnings: views.iter().any(|view| known(view) && is_warning(view)),
        unknown_errors: views.iter().any(|view| !known(view) && is_error(view)),
        unknown_warnings: views.iter().any(|view| !known(view) && is_warning(view)),
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_base_matches_arr_compat_url_base() {
        assert_eq!(API_BASE, format!("{}/api/v3", arr_compat::radarr::URL_BASE));
    }

    #[test]
    fn queue_status_mapping_covers_every_download_state() {
        use QueueStatus as S;
        use TrackedDownloadState as T;
        use TrackedDownloadStatus as R;
        assert_eq!(queue_statuses("queued"), (S::Queued, R::Ok, T::Downloading));
        assert_eq!(
            queue_statuses("downloading"),
            (S::Downloading, R::Ok, T::Downloading)
        );
        assert_eq!(queue_statuses("paused"), (S::Paused, R::Ok, T::Downloading));
        assert_eq!(
            queue_statuses("completed"),
            (S::Completed, R::Ok, T::ImportPending)
        );
        assert_eq!(
            queue_statuses("importing"),
            (S::Completed, R::Ok, T::Importing)
        );
        assert_eq!(
            queue_statuses("importFailed"),
            (S::Failed, R::Error, T::ImportBlocked)
        );
        assert_eq!(queue_statuses("failed"), (S::Failed, R::Error, T::Failed));
        assert_eq!(
            queue_statuses("imported"),
            (S::Completed, R::Ok, T::Imported)
        );
        assert_eq!(
            queue_statuses("bogus"),
            (S::Unknown, R::Warning, T::Ignored)
        );
    }
}
