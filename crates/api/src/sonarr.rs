//! Sonarr v3 compatibility API mounted at `/sonarr/api/v3`
//! (docs/14-compatibility.md, section D "Sonarr endpoints (M8)").
//!
//! Shared endpoints (`system/status`, `qualityprofile`, `rootfolder`,
//! `languageprofile`, and `tag`) are served here, the series endpoints
//! (reads, lookup, add, update and delete) live in
//! [`crate::sonarr_series`], the episode endpoints live in
//! [`crate::sonarr_episodes`], and the dashboard reads (health, disk
//! space, calendar, wanted, history and the queue reads) live in
//! [`crate::sonarr_dashboard`]. `command` runs `MissingEpisodeSearch` and
//! `RefreshMonitoredDownloads` in spawned tasks and answers any other command
//! name with the logged `501 Not Implemented` fallback.

use std::path::Path;

use arr_compat::sonarr::dto::{
    CommandResource, CommandStatus, LanguageProfileResource, QualityProfileResource,
    RootFolderResource, SystemResource, TagResource,
};
use arr_compat::sonarr::map::{
    self, CommandKind, CommandRequest, CommandView, MapError, ProfileView, RootFolderView,
    SystemView,
};
use axum::Json;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path as UrlPath, State};
use axum::http::{Method, StatusCode};
use db::tags::TagError;
use serde_json::json;
use unseenarr_core::permission::Permission;
use unseenarr_core::profile::Item;
use unseenarr_core::root_folder;

use crate::AppState;
use crate::access::{Caller, LibraryEdit, LibraryRead, ProfilesRead, SettingsRead};
use crate::audit::{Actor, ClientIp, Event, record};
use crate::compat::{ApiKeyCaller, CompatError, CompatJson, CompatRouter, RequireApiKey};
use crate::compat_addresses::{CompatAddress, profiles_for_address};

/// Mount prefix for the Sonarr v3 compatibility router.
pub const API_BASE: &str = "/sonarr/api/v3";

/// Mount prefix for the Sonarr calendar feed, outside `/api/v3` like
/// upstream (`/feed/v3/calendar/sonarr.ics`).
pub const FEED_BASE: &str = "/sonarr/feed/v3";

/// Every Sonarr v3 compatibility route is registered here with its required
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
            Permission::SettingsRead,
            Method::GET,
            "/rootfolder",
            list_root_folders,
        )
        .require(
            Permission::ProfilesRead,
            Method::GET,
            "/languageprofile",
            list_language_profiles,
        )
        .require(
            Permission::LibraryRead,
            Method::GET,
            "/series",
            crate::sonarr_series::list_series,
        )
        .require(
            Permission::LibraryRead,
            Method::GET,
            "/series/lookup",
            crate::sonarr_series::lookup_series,
        )
        .require(
            Permission::LibraryRead,
            Method::GET,
            "/series/{id}",
            crate::sonarr_series::get_series,
        )
        .require(
            Permission::LibraryAdd,
            Method::POST,
            "/series",
            crate::sonarr_series::create_series,
        )
        .require(
            Permission::LibraryEdit,
            Method::PUT,
            "/series",
            crate::sonarr_series::update_series,
        )
        .require(
            Permission::LibraryEdit,
            Method::PUT,
            "/series/editor",
            crate::sonarr_series::bulk_update_series,
        )
        .require(
            Permission::LibraryEdit,
            Method::POST,
            "/seasonpass",
            crate::sonarr_series::season_pass,
        )
        .require(
            Permission::LibraryDelete,
            Method::DELETE,
            "/series/{id}",
            crate::sonarr_series::delete_series,
        )
        .require(
            Permission::LibraryRead,
            Method::GET,
            "/episode",
            crate::sonarr_episodes::list_episodes,
        )
        .require(
            Permission::LibraryRead,
            Method::GET,
            "/episode/{id}",
            crate::sonarr_episodes::get_episode,
        )
        .require(
            Permission::LibraryEdit,
            Method::PUT,
            "/episode/monitor",
            crate::sonarr_episodes::monitor_episodes,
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
        .merge(crate::sonarr_dashboard::routes())
}

fn failed(context: &'static str, error: impl std::fmt::Display) -> CompatError {
    tracing::error!(%error, context, "sonarr compat");
    CompatError::internal()
}

fn parse_tag_label(resource: &TagResource) -> Result<String, CompatError> {
    let raw = map::tag_label(resource).map_err(|err| match err {
        MapError::Missing(field) => CompatError::validation(field, "must not be empty"),
        MapError::Invalid(field, msg) => CompatError::validation(field, msg),
    })?;
    let label = raw.to_ascii_lowercase();
    if label.len() > 64 {
        return Err(CompatError::validation(
            "label",
            "must have 1 to 64 characters",
        ));
    }
    if !label
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(CompatError::validation(
            "label",
            "may hold only letters, digits and `-`",
        ));
    }
    Ok(label)
}

fn tag_error(error: TagError) -> CompatError {
    match error {
        TagError::NotFound => CompatError::not_found(),
        TagError::LabelTaken => {
            CompatError::validation("label", "A tag with this label already exists")
        }
        TagError::InUse => CompatError::validation("id", "Tag is currently in use"),
        TagError::Db(err) => failed("tags", err),
    }
}

/// `GET /sonarr/api/v3/system/status` (`settings:read`).
async fn system_status(
    _: RequireApiKey<SettingsRead>,
    State(state): State<AppState>,
    address: CompatAddress,
) -> Result<Json<SystemResource>, CompatError> {
    let sqlite_version = db::sqlite_version(&state.db)
        .await
        .map_err(|err| failed("sqlite_version", err))?;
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
        sqlite_version,
    });
    if address.named() {
        resource.url_base = format!(
            "{}{}/{}",
            state.base_path,
            arr_compat::sonarr::URL_BASE,
            address.slug
        );
    } else if !state.base_path.is_empty() {
        resource.url_base = format!("{}{}", state.base_path, arr_compat::sonarr::URL_BASE);
    }
    Ok(Json(resource))
}

/// `GET /sonarr/api/v3/qualityprofile` (and `/qualityProfile`) (`profiles:read`).
async fn list_quality_profiles(
    _: RequireApiKey<ProfilesRead>,
    State(state): State<AppState>,
    address: CompatAddress,
) -> Result<Json<Vec<QualityProfileResource>>, CompatError> {
    let models = profiles_for_address(&state, &address, db::profiles::SHOW)
        .await
        .map_err(|err| failed("quality_profiles", err))?;
    let ids: Vec<i32> = models.iter().map(|model| model.id).collect();
    let mut scores = db::profiles::format_scores_for_profiles(&state.db, &ids)
        .await
        .map_err(|err| failed("quality_profile_formats", err))?;
    let mut out = Vec::with_capacity(models.len());
    for model in models {
        let items: Vec<Item> = serde_json::from_value(model.items)
            .map_err(|err| failed("quality_profile_items", err))?;
        let format_scores = scores.remove(&model.id).unwrap_or_default();
        let view = ProfileView {
            id: model.id,
            name: model.name,
            upgrade_allowed: model.upgrade_allowed,
            cutoff_quality_id: model.cutoff_quality_id,
            items,
            min_format_score: model.min_format_score,
            cutoff_format_score: model.cutoff_format_score,
            min_upgrade_format_score: model.min_upgrade_format_score,
            format_scores: format_scores
                .into_iter()
                .map(|entry| map::ProfileFormatScoreView {
                    custom_format_id: entry.custom_format_id,
                    name: entry.name,
                    score: entry.score,
                })
                .collect(),
        };
        out.push(map::quality_profile(&view));
    }
    Ok(Json(out))
}

pub(crate) fn describe_root_folder(id: i32, path: String, known: &[String]) -> RootFolderResource {
    let dir = Path::new(&path);
    let on_disk = list_subdir_names(dir);
    let accessible = on_disk.is_ok();
    let (free_space, total_space) = if accessible {
        (
            fs4::available_space(dir)
                .ok()
                .and_then(|bytes| i64::try_from(bytes).ok()),
            fs4::total_space(dir)
                .ok()
                .and_then(|bytes| i64::try_from(bytes).ok()),
        )
    } else {
        (None, None)
    };
    let unmapped = root_folder::unmapped(on_disk.unwrap_or_default(), known);
    map::root_folder(&RootFolderView {
        id,
        path,
        accessible,
        free_space,
        total_space,
        unmapped,
    })
}

fn list_subdir_names(path: &Path) -> std::io::Result<Vec<String>> {
    Ok(std::fs::read_dir(path)?
        .filter_map(Result::ok)
        .filter(|entry| entry.path().is_dir())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect())
}

/// Root folders in the caller's `settings:read` scope, described on disk off
/// the async runtime. On the Sonarr mount the mapped folders are the show
/// folders of each root folder.
pub(crate) async fn load_show_root_folders(
    state: &AppState,
    caller: &Caller,
) -> Result<Vec<RootFolderResource>, CompatError> {
    let models = db::root_folders::list(&state.db)
        .await
        .map_err(|err| failed("root_folders", err))?;
    let mut folders = Vec::with_capacity(models.len());
    for model in models {
        if model.media_kind != db::profiles::SHOW
            || !caller.allows_in_library(Permission::SettingsRead, model.library_id)
        {
            continue;
        }
        let known = db::root_folders::show_folder_names(&state.db, model.id)
            .await
            .map_err(|err| failed("root_folder_known_names", err))?;
        folders.push((model.id, model.path, known));
    }
    tokio::task::spawn_blocking(move || {
        folders
            .into_iter()
            .map(|(id, path, known)| describe_root_folder(id, path, &known))
            .collect()
    })
    .await
    .map_err(|err| failed("root_folders_blocking", err))
}

/// `GET /sonarr/api/v3/rootfolder` (`settings:read`).
async fn list_root_folders(
    caller: RequireApiKey<SettingsRead>,
    State(state): State<AppState>,
) -> Result<Json<Vec<RootFolderResource>>, CompatError> {
    Ok(Json(load_show_root_folders(&state, &caller).await?))
}

/// `GET /sonarr/api/v3/languageprofile` (`profiles:read`).
///
/// Stubbed as an empty list per docs/14-compatibility.md: Sonarr v4+ has no
/// language profiles and Seerr tolerates an empty list.
async fn list_language_profiles(
    _: RequireApiKey<ProfilesRead>,
) -> Json<Vec<LanguageProfileResource>> {
    Json(Vec::new())
}

/// `GET /sonarr/api/v3/tag` (`library:read`).
async fn list_tags(
    _: RequireApiKey<LibraryRead>,
    State(state): State<AppState>,
) -> Result<Json<Vec<TagResource>>, CompatError> {
    let tags = db::tags::list(&state.db)
        .await
        .map_err(|err| failed("tags", err))?;
    Ok(Json(
        tags.into_iter()
            .map(|tag| map::tag(tag.id, &tag.label))
            .collect(),
    ))
}

/// `POST /sonarr/api/v3/tag` (`library:edit`).
async fn create_tag(
    caller: RequireApiKey<LibraryEdit>,
    State(state): State<AppState>,
    ip: ClientIp,
    body: Result<CompatJson<TagResource>, CompatError>,
) -> Result<(StatusCode, Json<TagResource>), CompatError> {
    let CompatJson(body) = body?;
    let label = parse_tag_label(&body)?;
    let created = db::tags::create(&state.db, label)
        .await
        .map_err(tag_error)?;
    let event = Event::new("tag.created")
        .target("tag", created.id)
        .data(json!({ "label": created.label }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok((
        StatusCode::CREATED,
        Json(map::tag(created.id, &created.label)),
    ))
}

/// `PUT /sonarr/api/v3/tag/{id}` (`library:edit`).
async fn update_tag(
    caller: RequireApiKey<LibraryEdit>,
    State(state): State<AppState>,
    ip: ClientIp,
    id: Result<UrlPath<i32>, PathRejection>,
    body: Result<CompatJson<TagResource>, CompatError>,
) -> Result<Json<TagResource>, CompatError> {
    let UrlPath(id) = id.map_err(|err| CompatError::bad_request(err.body_text()))?;
    let CompatJson(body) = body?;
    let label = parse_tag_label(&body)?;
    let before = db::tags::find(&state.db, id)
        .await
        .map_err(|err| failed("tags", err))?
        .ok_or_else(CompatError::not_found)?;
    let renamed = db::tags::rename(&state.db, id, label)
        .await
        .map_err(tag_error)?;
    let event = Event::new("tag.renamed")
        .target("tag", id)
        .data(json!({ "old": before.label, "new": renamed.label }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(Json(map::tag(renamed.id, &renamed.label)))
}

/// `POST /sonarr/api/v3/command` (`MissingEpisodeSearch`, `RefreshMonitoredDownloads`).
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
        CommandKind::MissingEpisodeSearch { series_id } => {
            if !caller.has(Permission::SearchRun) {
                return Err(CompatError::forbidden(Permission::SearchRun));
            }
            let limit = crate::missing_search::run_limit(&state).await;
            let state = state.clone();
            let caller = caller.clone();
            let address = address.clone();
            tokio::spawn(async move {
                if crate::automation::paused(&state).await {
                    tracing::warn!(
                        "sonarr compat MissingEpisodeSearch: search skipped because automation is paused"
                    );
                    return;
                }
                let delay = crate::missing_search::indexer_delay_ms(&state).await;
                let shows = match series_id {
                    Some(show_id) => match db::shows::find(&state.db, show_id).await {
                        Ok(Some(show)) => vec![show],
                        Ok(None) => {
                            tracing::warn!(
                                show_id,
                                "sonarr compat MissingEpisodeSearch: no such series"
                            );
                            return;
                        }
                        Err(error) => {
                            tracing::warn!(
                                show_id,
                                %error,
                                "sonarr compat MissingEpisodeSearch: series lookup failed"
                            );
                            return;
                        }
                    },
                    None => match db::shows::list(&state.db).await {
                        Ok(shows) => shows.into_iter().filter(|show| show.monitored).collect(),
                        Err(error) => {
                            tracing::warn!(
                                %error,
                                "sonarr compat MissingEpisodeSearch: series lookup failed"
                            );
                            return;
                        }
                    },
                };
                let actor = crate::events::actor_of(&caller);
                let mut searched = 0u32;
                for show in shows {
                    if searched as usize >= limit {
                        break;
                    }
                    let allowed = match db::libraries::library_of_root_folder(
                        &state.db,
                        show.root_folder_id,
                    )
                    .await
                    {
                        Ok(Some(library_id)) => {
                            caller.allows_in_library(Permission::SearchRun, library_id)
                        }
                        Ok(None) => false,
                        Err(error) => {
                            tracing::warn!(
                                show_id = show.id,
                                %error,
                                "sonarr compat MissingEpisodeSearch: library lookup failed, skipping series"
                            );
                            false
                        }
                    };
                    if !allowed {
                        tracing::warn!(
                            show_id = show.id,
                            "sonarr compat MissingEpisodeSearch: series outside the key's libraries"
                        );
                        continue;
                    }
                    let remaining = limit.saturating_sub(searched as usize);
                    let part = crate::missing_search::search_show_missing_for_profiles(
                        &state,
                        &show,
                        remaining,
                        delay,
                        searched > 0,
                        &actor,
                        address.profile_filter(),
                    )
                    .await;
                    searched += part.searched;
                }
            });
            "MissingEpisodeSearch"
        }
        CommandKind::RefreshMonitoredDownloads => {
            if !caller.has(Permission::QueueRead) {
                return Err(CompatError::forbidden(Permission::QueueRead));
            }
            let interval = crate::downloads::compat_refresh_interval(&state).await;
            if state.compat_refresh.allow(interval).await {
                let state = state.clone();
                tokio::spawn(async move {
                    let mut poller = crate::downloads::Poller::new();
                    let now = chrono::Utc::now().timestamp();
                    if let Err(error) = poller.poll(&state, now, 2).await {
                        tracing::warn!(%error, "sonarr compat RefreshMonitoredDownloads: poll failed");
                    }
                });
            } else {
                tracing::debug!(
                    "sonarr compat RefreshMonitoredDownloads: inside the refresh interval, skipping poll"
                );
            }
            "RefreshMonitoredDownloads"
        }
        CommandKind::Unsupported(name) => {
            tracing::warn!(
                method = "POST",
                path = "/sonarr/api/v3/command",
                command = %name,
                "unimplemented compat endpoint"
            );
            return Err(CompatError::not_implemented(
                &Method::POST,
                "/sonarr/api/v3/command",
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_base_matches_arr_compat_url_base() {
        assert_eq!(API_BASE, format!("{}/api/v3", arr_compat::sonarr::URL_BASE));
    }

    #[test]
    fn every_sonarr_route_declares_a_permission() {
        assert_eq!(routes().verify(), Ok(()));
    }
}
