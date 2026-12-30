//! The shows resource (docs/05-api.md, docs/03-domain-model.md TV section):
//! add by TMDB or TVDB id, edit, monitor seasons and episodes.

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use db::entities::{
    episode_files, episodes, seasons, show_aliases, show_profiles, show_tags, shows,
};
use db::shows::{NewShow as StoredNew, Patch, ShowError};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashMap;
use std::path::PathBuf;
use unseenarr_core::metadata::MetadataError;
use unseenarr_core::permission::Permission;
use unseenarr_core::quality::Quality;
use utoipa::{IntoParams, ToSchema};

use crate::AppState;
use crate::access::{
    Caller, LibraryAdd, LibraryDelete, LibraryEdit, LibraryRead, Require, allowed_root_folders,
    ensure_root_folder_access,
};
use crate::audit::{Actor, Changes, ClientIp, Event, record};
use crate::error::Problem;
use crate::movies::{BulkDeleteRequest, BulkDeleteResult, checked_bulk_delete_ids};
use crate::tmdb::{tv_client, tv_provider_error};

pub(crate) const MONITOR_OPTIONS: [&str; 4] = ["all", "future", "missing", "none"];
pub(crate) const MONITOR_NEW_ITEMS: [&str; 2] = ["all", "none"];
pub(crate) const SERIES_TYPES: [&str; 3] = ["standard", "daily", "anime"];

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Episode {
    id: i32,
    season_number: i32,
    episode_number: i32,
    absolute_number: Option<i32>,
    title: String,
    overview: Option<String>,
    air_date: Option<String>,
    air_date_utc: Option<String>,
    runtime: Option<i32>,
    monitored: bool,
}

impl From<episodes::Model> for Episode {
    fn from(episode: episodes::Model) -> Self {
        Self {
            id: episode.id,
            season_number: episode.season_number,
            episode_number: episode.episode_number,
            absolute_number: episode.absolute_number,
            title: episode.title,
            overview: episode.overview,
            air_date: episode.air_date,
            air_date_utc: episode.air_date_utc,
            runtime: episode.runtime,
            monitored: episode.monitored,
        }
    }
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Season {
    season_number: i32,
    monitored: bool,
    episodes: Vec<Episode>,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ShowProfile {
    /// The id of this attachment, as `DELETE /shows/{id}/profiles/{pid}`
    /// and `primaryProfileId` use it. Not the quality profile id.
    id: i32,
    quality_profile_id: i32,
    is_primary: bool,
}

impl From<show_profiles::Model> for ShowProfile {
    fn from(link: show_profiles::Model) -> Self {
        Self {
            id: link.id,
            quality_profile_id: link.quality_profile_id,
            is_primary: link.is_primary,
        }
    }
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ShowAlias {
    title: String,
    /// `user` for an alias a user added, `metadata` for one the provider
    /// supplied.
    source: String,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Show {
    id: i32,
    tmdb_id: Option<i32>,
    tvdb_id: Option<i32>,
    imdb_id: Option<String>,
    title: String,
    original_title: Option<String>,
    sort_title: String,
    year: i32,
    overview: Option<String>,
    runtime: Option<i32>,
    status: String,
    series_type: String,
    network: Option<String>,
    poster_path: Option<String>,
    root_folder_id: i32,
    folder_name: String,
    /// Whether episode files sit in season folders. Off puts them in the
    /// show folder itself.
    season_folder: bool,
    monitored: bool,
    monitor_new_items: String,
    tags: Vec<i32>,
    /// The primary profile first.
    profiles: Vec<ShowProfile>,
    aliases: Vec<ShowAlias>,
    seasons: Vec<Season>,
    added_at: String,
    updated_at: String,
}

fn assemble(
    models: Vec<shows::Model>,
    seasons: Vec<seasons::Model>,
    episodes: Vec<episodes::Model>,
    profiles: Vec<show_profiles::Model>,
    tag_links: Vec<show_tags::Model>,
    aliases: Vec<show_aliases::Model>,
) -> Vec<Show> {
    let mut by_show: HashMap<i32, Vec<seasons::Model>> = HashMap::new();
    for season in seasons {
        by_show.entry(season.show_id).or_default().push(season);
    }
    let mut profiles_by_show: HashMap<i32, Vec<ShowProfile>> = HashMap::new();
    for link in profiles {
        profiles_by_show
            .entry(link.show_id)
            .or_default()
            .push(link.into());
    }
    let mut tags_by_show: HashMap<i32, Vec<i32>> = HashMap::new();
    for link in tag_links {
        tags_by_show
            .entry(link.show_id)
            .or_default()
            .push(link.tag_id);
    }
    let mut aliases_by_show: HashMap<i32, Vec<ShowAlias>> = HashMap::new();
    for alias in aliases {
        aliases_by_show
            .entry(alias.show_id)
            .or_default()
            .push(ShowAlias {
                title: alias.title,
                source: alias.source,
            });
    }
    let mut episodes_by_season: HashMap<(i32, i32), Vec<episodes::Model>> = HashMap::new();
    for episode in episodes {
        episodes_by_season
            .entry((episode.show_id, episode.season_number))
            .or_default()
            .push(episode);
    }
    models
        .into_iter()
        .map(|model| {
            let seasons = by_show
                .remove(&model.id)
                .unwrap_or_default()
                .into_iter()
                .map(|season| Season {
                    season_number: season.season_number,
                    monitored: season.monitored,
                    episodes: episodes_by_season
                        .remove(&(model.id, season.season_number))
                        .unwrap_or_default()
                        .into_iter()
                        .map(Episode::from)
                        .collect(),
                })
                .collect();
            Show {
                id: model.id,
                tmdb_id: model.tmdb_id,
                tvdb_id: model.tvdb_id,
                imdb_id: model.imdb_id,
                title: model.title,
                original_title: model.original_title,
                sort_title: model.sort_title,
                year: model.year,
                overview: model.overview,
                runtime: model.runtime,
                status: model.status,
                series_type: model.series_type,
                network: model.network,
                poster_path: model.poster_path,
                root_folder_id: model.root_folder_id,
                folder_name: model.folder_name,
                season_folder: model.season_folder,
                monitored: model.monitored,
                monitor_new_items: model.monitor_new_items,
                tags: tags_by_show.remove(&model.id).unwrap_or_default(),
                profiles: profiles_by_show.remove(&model.id).unwrap_or_default(),
                aliases: aliases_by_show.remove(&model.id).unwrap_or_default(),
                seasons,
                added_at: model.added_at,
                updated_at: model.updated_at,
            }
        })
        .collect()
}

fn default_true() -> bool {
    true
}

fn default_all() -> String {
    "all".to_owned()
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NewShow {
    /// TMDB id of the show. Required unless `tvdb_id` is given.
    #[serde(default)]
    tmdb_id: Option<i32>,
    /// TVDB id of the show. Required unless `tmdb_id` is given.
    #[serde(default)]
    tvdb_id: Option<i32>,
    root_folder_id: i32,
    /// Episode files sit in season folders. Default `true`.
    #[serde(default = "default_true")]
    season_folder: bool,
    /// `standard`, `daily` or `anime`: how release names are matched to
    /// episodes. Defaults to the type proposed from the show's metadata:
    /// `anime` for an animated show with Japanese as its original language
    /// or the TMDB keyword `anime`, else `standard`.
    #[serde(default)]
    series_type: Option<String>,
    #[serde(default = "default_true")]
    monitored: bool,
    #[serde(default = "default_all")]
    monitor_new_items: String,
    #[serde(default = "default_all")]
    monitor_option: String,
    /// One or more show quality profiles. The first is the primary
    /// profile. Empty attaches the default show profile (`Any`).
    #[serde(default)]
    quality_profile_ids: Vec<i32>,
    #[serde(default)]
    tags: Vec<i32>,
    /// Search for missing episodes at once after adding the show. Default
    /// `false`. Needs `search:run` in the root folder's library. Without it
    /// the show is added and nothing is searched. Only monitored, aired
    /// episodes are searched, up to the missing-search run limit and pause.
    #[serde(default)]
    search_on_add: bool,
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ShowPatch {
    monitored: Option<bool>,
    /// `standard`, `daily` or `anime`.
    series_type: Option<String>,
    season_folder: Option<bool>,
    monitor_new_items: Option<String>,
    /// Replaces the whole tag set.
    tags: Option<Vec<i32>>,
    /// Makes this profile attachment (`profiles[].id`) the primary one.
    primary_profile_id: Option<i32>,
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NewShowProfile {
    quality_profile_id: i32,
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NewShowAlias {
    /// The alternative title to store.
    title: String,
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ShowAliasTitle {
    /// The alternative title to remove.
    title: String,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ShowAliasParams {
    /// The alternative title to remove.
    title: Option<String>,
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SeasonPatch {
    monitored: bool,
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct EpisodePatch {
    monitored: bool,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct EpisodeFile {
    id: i32,
    /// Relative to the show's folder, or the absolute path of a file kept
    /// outside the show folder.
    relative_path: String,
    /// Bytes.
    size: i64,
    quality_id: i32,
    release_group: Option<String>,
    scene_name: Option<String>,
    /// Lowercase ISO 639-1 language codes (or `"multi"`) stored on the file.
    languages: Vec<String>,
    /// The profile this file belongs to. Absent for an unmanaged file.
    show_profile_id: Option<i32>,
    managed: bool,
    /// Every episode the file covers, in season and episode order.
    episode_ids: Vec<i32>,
    added_at: String,
}

impl EpisodeFile {
    fn from_parts(file: episode_files::Model, episode_ids: Vec<i32>) -> Self {
        let languages = file
            .languages
            .as_ref()
            .and_then(|value| serde_json::from_value::<Vec<String>>(value.clone()).ok())
            .unwrap_or_default();
        Self {
            id: file.id,
            relative_path: file.relative_path,
            size: file.size,
            quality_id: file.quality_id,
            release_group: file.release_group,
            scene_name: file.scene_name,
            languages,
            show_profile_id: file.show_profile_id,
            managed: file.show_profile_id.is_some(),
            episode_ids,
            added_at: file.added_at,
        }
    }
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct EpisodeFilePatch {
    /// A TV quality id from `crates/core/src/quality.rs`.
    quality_id: i32,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub struct DeleteParams {
    /// Also delete the show's folder on disk. Default `false`.
    delete_files: Option<bool>,
    /// Put the show on the import exclusion list, so no add path re-adds
    /// it. Default `false`.
    add_import_exclusion: Option<bool>,
}

fn failed(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "shows");
    Problem::internal()
}

fn show_error(error: ShowError) -> Problem {
    match error {
        ShowError::NotFound => Problem::not_found(),
        ShowError::TmdbTaken | ShowError::TvdbTaken => {
            Problem::conflict("show_exists", "The show is already added")
        }
        ShowError::AliasTaken => {
            Problem::conflict("alias_taken", "The show has this alias already")
        }
        ShowError::InvalidAlias => Problem::validation("title", "must not be empty"),
        ShowError::Excluded => {
            Problem::conflict("show_excluded", "The show is on the import exclusion list")
        }
        ShowError::FolderTaken => Problem::conflict(
            "folder_taken",
            "Another show or movie in this root folder has the same folder name or a nested folder",
        ),
        ShowError::UnknownReference => Problem::validation(
            "primaryProfileId",
            "must be a profile of this show, and profile and tag ids must exist",
        ),
        ShowError::ProfileTaken => {
            Problem::conflict("profile_taken", "The show has this quality profile already")
        }
        ShowError::PrimaryProfile => Problem::conflict(
            "primary_profile",
            "Make another profile primary before removing the primary profile",
        ),
        ShowError::LastProfile => {
            Problem::conflict("last_profile", "A show keeps at least one profile")
        }
        ShowError::ActiveDownloads(active) => {
            crate::downloads::active_downloads_problem("show profile", &active)
        }
        ShowError::NoYear => Problem::validation("tmdbId", "has no first air date yet, so no year"),
        ShowError::NoNumberingId => failed("show without an id for its numbering provider"),
        ShowError::Provider(error) => tv_provider_error(error),
        ShowError::Db(error) => failed(error),
    }
}

pub(crate) fn check_monitor_option(value: &str) -> Result<(), Problem> {
    if MONITOR_OPTIONS.contains(&value) {
        Ok(())
    } else {
        Err(Problem::validation(
            "monitorOption",
            "must be `all`, `future`, `missing` or `none`",
        ))
    }
}

pub(crate) fn check_series_type(value: &str) -> Result<(), Problem> {
    if SERIES_TYPES.contains(&value) {
        Ok(())
    } else {
        Err(Problem::validation(
            "seriesType",
            "must be `standard`, `daily` or `anime`",
        ))
    }
}

pub(crate) fn check_monitor_new_items(value: &str) -> Result<(), Problem> {
    if MONITOR_NEW_ITEMS.contains(&value) {
        Ok(())
    } else {
        Err(Problem::validation(
            "monitorNewItems",
            "must be `all` or `none`",
        ))
    }
}

async fn load(state: &AppState, id: i32) -> Result<shows::Model, Problem> {
    db::shows::find(&state.db, id)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)
}

/// One show with its seasons and episodes, after checking the caller may see
/// its library. Scoped-out shows are 404, never 403.
async fn full(state: &AppState, stored: shows::Model) -> Result<Show, Problem> {
    let id = stored.id;
    let seasons = db::shows::seasons_of(&state.db, id).await.map_err(failed)?;
    let episodes = db::shows::episodes_of(&state.db, id)
        .await
        .map_err(failed)?;
    let profiles = db::shows::profiles_of(&state.db, id)
        .await
        .map_err(failed)?;
    let tag_links = db::shows::tag_links_of_shows(&state.db, &[id])
        .await
        .map_err(failed)?;
    let aliases = db::shows::aliases_of_shows(&state.db, &[id])
        .await
        .map_err(failed)?;
    Ok(assemble(
        vec![stored],
        seasons,
        episodes,
        profiles,
        tag_links,
        aliases,
    )
    .pop()
    .expect("one show in, one show out"))
}

/// Every show, by sort title.
#[utoipa::path(
    get,
    path = "/api/v1/shows",
    tag = "shows",
    responses(
        (status = 200, description = "The library", body = Vec<Show>),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn list_shows(
    caller: Require<LibraryRead>,
    State(state): State<AppState>,
) -> Result<Json<Vec<Show>>, Problem> {
    let allowed = allowed_root_folders(&state, &caller, Permission::LibraryRead).await?;
    let models = db::shows::list(&state.db).await.map_err(failed)?;
    let models = match allowed {
        None => models,
        Some(allowed) => models
            .into_iter()
            .filter(|show| allowed.contains(&show.root_folder_id))
            .collect(),
    };
    let ids: Vec<i32> = models.iter().map(|show| show.id).collect();
    let seasons = db::shows::seasons_of_shows(&state.db, &ids)
        .await
        .map_err(failed)?;
    let episodes = db::shows::episodes_of_shows(&state.db, &ids)
        .await
        .map_err(failed)?;
    let profiles = db::shows::profiles_of_shows(&state.db, &ids)
        .await
        .map_err(failed)?;
    let tag_links = db::shows::tag_links_of_shows(&state.db, &ids)
        .await
        .map_err(failed)?;
    let aliases = db::shows::aliases_of_shows(&state.db, &ids)
        .await
        .map_err(failed)?;
    Ok(Json(assemble(
        models, seasons, episodes, profiles, tag_links, aliases,
    )))
}

/// One show with its seasons and episodes.
#[utoipa::path(
    get,
    path = "/api/v1/shows/{id}",
    tag = "shows",
    params(("id" = i32, Path, description = "Show id")),
    responses(
        (status = 200, description = "The show", body = Show),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such show", body = Problem),
    )
)]
pub async fn get_show(
    caller: Require<LibraryRead>,
    State(state): State<AppState>,
    Path(id): Path<i32>,
) -> Result<Json<Show>, Problem> {
    let stored = load(&state, id).await?;
    ensure_root_folder_access(
        &state,
        &caller,
        Permission::LibraryRead,
        stored.root_folder_id,
    )
    .await?;
    full(&state, stored).await.map(Json)
}

/// Adds a show by TMDB id or TVDB id (at least one is required; when both
/// are given the TMDB path is used). Both ids are stored when the provider
/// that answered knows them. Unseenarr fetches the metadata and names the
/// show folder with the show folder naming template (the Sonarr default
/// `{Series Title}`).
#[utoipa::path(
    post,
    path = "/api/v1/shows",
    tag = "shows",
    request_body = NewShow,
    responses(
        (status = 201, description = "The new show", body = Show),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 409, description = "The show is already added (`show_exists`), on the import exclusion list (`show_excluded`), its folder name is taken (`folder_taken`) or no metadata provider key is set (`provider_not_configured`)", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
        (status = 502, description = "Every configured metadata provider failed (`provider_unavailable`, `provider_rate_limited` or `provider_key_rejected`)", body = Problem),
    )
)]
pub async fn create_show(
    caller: Require<LibraryAdd>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<NewShow>,
) -> Result<(StatusCode, Json<Show>), Problem> {
    check_monitor_option(&body.monitor_option)?;
    check_monitor_new_items(&body.monitor_new_items)?;
    if let Some(value) = &body.series_type {
        check_series_type(value)?;
    }
    if body.tmdb_id.is_none() && body.tvdb_id.is_none() {
        return Err(Problem::validation(
            "tmdbId",
            "one of `tmdbId` or `tvdbId` is required",
        ));
    }
    let root = db::root_folders::find(&state.db, body.root_folder_id)
        .await
        .map_err(failed)?
        .ok_or_else(|| Problem::validation("rootFolderId", "must be the id of a root folder"))?;
    if !caller.allows_in_library(Permission::LibraryAdd, root.library_id) {
        return Err(Problem::not_found());
    }
    crate::root_folders::check_kind(&root, db::profiles::SHOW, "rootFolderId")?;
    for profile_id in &body.quality_profile_ids {
        crate::movies::check_profile_for_kind(
            &state,
            *profile_id,
            "qualityProfileIds",
            db::profiles::SHOW,
        )
        .await?;
    }
    crate::movies::check_tags(&state, &body.tags).await?;
    if let Some(tmdb_id) = body.tmdb_id
        && db::shows::find_by_tmdb_id(&state.db, tmdb_id)
            .await
            .map_err(failed)?
            .is_some()
    {
        return Err(show_error(ShowError::TmdbTaken));
    }
    if let Some(tvdb_id) = body.tvdb_id
        && db::shows::find_by_tvdb_id(&state.db, tvdb_id)
            .await
            .map_err(failed)?
            .is_some()
    {
        return Err(show_error(ShowError::TvdbTaken));
    }
    if db::import_exclusions::is_show_excluded(&state.db, body.tmdb_id, body.tvdb_id)
        .await
        .map_err(failed)?
    {
        return Err(show_error(ShowError::Excluded));
    }

    // With both ids the TMDB path is used; its details carry the TVDB id too.
    let (id_field, not_found, no_year, metadata_provider) = if body.tmdb_id.is_some() {
        (
            "tmdbId",
            "is not a show on TMDB",
            "has no first air date on TMDB yet, so no year",
            "tmdb",
        )
    } else {
        (
            "tvdbId",
            "is not a show on TVDB",
            "has no first air date on TVDB yet, so no year",
            "tvdb",
        )
    };
    let provider = tv_client(&state).await?;
    let fetched = match body.tmdb_id {
        Some(tmdb_id) => db::shows::Metadata::fetch(provider.as_ref(), tmdb_id).await,
        None => {
            db::shows::Metadata::fetch_by_tvdb_id(
                provider.as_ref(),
                body.tvdb_id.expect("one id checked above"),
            )
            .await
        }
    };
    let metadata = match fetched {
        Ok(metadata) => metadata,
        Err(ShowError::NoYear) => return Err(Problem::validation(id_field, no_year)),
        Err(ShowError::Provider(MetadataError::NotFound)) => {
            return Err(Problem::validation(id_field, not_found));
        }
        Err(error) => return Err(show_error(error)),
    };
    // A fetch by TVDB id can be answered by TMDB, so the numbering
    // provider is the one the fetched episodes came from, not the id
    // kind asked with: a refresh later asks that provider only.
    let metadata_provider = metadata.numbering_provider(metadata_provider).to_owned();
    let series_type = body
        .series_type
        .unwrap_or_else(|| metadata.proposed_series_type.clone());
    let series_facts = unseenarr_core::naming::SeriesFacts {
        title: metadata.title.clone(),
        imdb_id: metadata.imdb_id.clone(),
        tvdb_id: metadata.tvdb_id.unwrap_or(0),
        tmdb_id: metadata.tmdb_id,
        year: metadata.year,
    };
    let folder_name = crate::naming_settings::show_folder(&state, &series_facts).await?;
    let created = {
        let _folder_guard = state.grabs.acquire_folder(root.id, &folder_name).await;
        db::shows::create(
            &state.db,
            StoredNew {
                metadata,
                metadata_provider,
                root_folder_id: root.id,
                folder_name,
                season_folder: body.season_folder,
                series_type,
                monitored: body.monitored,
                monitor_new_items: body.monitor_new_items,
                monitor_option: body.monitor_option,
                quality_profile_ids: body.quality_profile_ids,
                tag_ids: body.tags,
            },
        )
        .await
        .map_err(show_error)?
    };
    let actor = Actor::of(&state, &caller).await;
    let event = Event::new("show.created").target("show", created.id).data(
        json!({ "title": created.title, "tmdbId": created.tmdb_id, "tvdbId": created.tvdb_id }),
    );
    record(&state, &actor, &ip, event).await;
    crate::events::emit(
        &state,
        "show.added",
        json!({
            "showId": created.id,
            "tmdbId": created.tmdb_id,
            "tvdbId": created.tvdb_id,
            "title": created.title,
            "year": created.year,
            "rootFolderId": root.id,
            "libraryId": root.library_id,
        }),
        &actor.event_actor(),
        Some(&format!("show:{}", created.id)),
    )
    .await;
    state.publish_show_changed_in_library(created.id, root.library_id);
    if body.search_on_add && created.monitored {
        // Searching needs `search:run` for the show's library, on top of
        // the `library:add` this route already required. Without it the
        // show stays added and no search runs.
        if caller.allows_in_library(Permission::SearchRun, root.library_id) {
            // Indexers can be slow or down. The response must not wait for them.
            let state = state.clone();
            let created = created.clone();
            let search_actor = crate::events::actor_of(&caller);
            let shutdown = state.shutdown.clone();
            tokio::spawn(async move {
                if shutdown.is_cancelled() {
                    tracing::info!(
                        show_id = created.id,
                        "search on add skipped because shutdown has begun"
                    );
                    return;
                }
                tokio::select! {
                    biased;
                    _ = shutdown.cancelled() => {
                        tracing::info!(
                            show_id = created.id,
                            "search on add interrupted by shutdown"
                        );
                    }
                    () = async {
                        if crate::automation::paused(&state).await {
                            tracing::info!(
                                show_id = created.id,
                                "search on add skipped because automation is paused"
                            );
                            return;
                        }
                        let limit = crate::missing_search::run_limit(&state).await;
                        if limit == 0 {
                            return;
                        }
                        let delay = crate::missing_search::indexer_delay_ms(&state).await;
                        crate::missing_search::search_show_missing(
                            &state,
                            &created,
                            limit,
                            delay,
                            false,
                            &search_actor,
                        )
                        .await;
                    } => {}
                }
            });
        } else {
            tracing::warn!(
                show_id = created.id,
                "search on add skipped, caller lacks `search:run` in the show's library"
            );
        }
    }
    Ok((StatusCode::CREATED, Json(full(&state, created).await?)))
}

/// Changes the monitored state of a show.
#[utoipa::path(
    patch,
    path = "/api/v1/shows/{id}",
    tag = "shows",
    params(("id" = i32, Path, description = "Show id")),
    request_body = ShowPatch,
    responses(
        (status = 200, description = "The changed show", body = Show),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such show", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn update_show(
    caller: Require<LibraryEdit>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path(id): Path<i32>,
    Json(body): Json<ShowPatch>,
) -> Result<Json<Show>, Problem> {
    if let Some(value) = &body.monitor_new_items {
        check_monitor_new_items(value)?;
    }
    if let Some(value) = &body.series_type {
        check_series_type(value)?;
    }
    if let Some(tags) = &body.tags {
        crate::movies::check_tags(&state, tags).await?;
    }
    let before_stored = load(&state, id).await?;
    let library_id = ensure_root_folder_access(
        &state,
        &caller,
        Permission::LibraryEdit,
        before_stored.root_folder_id,
    )
    .await?;
    let before_monitored = before_stored.monitored;
    let before_series_type = before_stored.series_type.clone();
    let before_season_folder = before_stored.season_folder;
    let before_monitor_new_items = before_stored.monitor_new_items.clone();
    let before_tags = db::shows::tag_ids_of(&state.db, id).await.map_err(failed)?;
    let before_primary = db::shows::primary_profile(&state.db, id)
        .await
        .map_err(failed)?
        .map(|link| link.id);
    let updated = db::shows::update(
        &state.db,
        id,
        Patch {
            monitored: body.monitored,
            series_type: body.series_type,
            season_folder: body.season_folder,
            monitor_new_items: body.monitor_new_items,
            tags: body.tags,
            primary_profile_id: body.primary_profile_id,
        },
    )
    .await
    .map_err(show_error)?;
    let after_tags = db::shows::tag_ids_of(&state.db, id).await.map_err(failed)?;
    let after_primary = db::shows::primary_profile(&state.db, id)
        .await
        .map_err(failed)?
        .map(|link| link.id);
    let changes = Changes::new()
        .field("monitored", before_monitored, updated.monitored)
        .field("seriesType", &before_series_type, &updated.series_type)
        .field("seasonFolder", before_season_folder, updated.season_folder)
        .field(
            "monitorNewItems",
            &before_monitor_new_items,
            &updated.monitor_new_items,
        )
        .field("tags", &before_tags, &after_tags)
        .field("primaryProfileId", before_primary, after_primary);
    let event = Event::new("show.updated")
        .target("show", id)
        .data(changes.into_data());
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    state.publish_show_changed_in_library(id, library_id);
    full(&state, updated).await.map(Json)
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct BulkSeasonPatch {
    season_number: i32,
    monitored: bool,
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ShowBulkPatch {
    /// Ids of the shows to change. Duplicates are ignored. The change is
    /// applied to every show or to none of them.
    ids: Vec<i32>,
    monitored: Option<bool>,
    /// `standard`, `daily` or `anime`, set on every show.
    series_type: Option<String>,
    season_folder: Option<bool>,
    monitor_new_items: Option<String>,
    /// Replaces the whole tag set of every show. Cannot be combined with
    /// `addTags` or `removeTags`.
    tags: Option<Vec<i32>>,
    /// Tag ids added to every show's tag set.
    add_tags: Option<Vec<i32>>,
    /// Tag ids removed from every show's tag set. An id in both lists is
    /// removed.
    remove_tags: Option<Vec<i32>>,
    /// Makes this quality profile the primary profile of every show,
    /// attaching it first when a show does not have it yet. Attaching
    /// needs `library:add` in the show's library.
    quality_profile_id: Option<i32>,
    /// Sets the monitored flag of each named season (and all its episodes)
    /// on every show that has that season. A repeated season number keeps
    /// its last flag.
    seasons: Option<Vec<BulkSeasonPatch>>,
}

/// The stored values of one bulk-edited show before the change, for the
/// audit event.
struct ShowBefore {
    monitored: bool,
    series_type: String,
    season_folder: bool,
    monitor_new_items: String,
    tags: Vec<i32>,
    primary_profile_id: Option<i32>,
}

/// Changes the same fields of many shows at once, including the monitored
/// flag of named seasons on each of them (the bulk season pass). Every id
/// must name a show in a library the caller may edit; one missing or
/// out-of-scope id refuses the whole request and changes nothing. The
/// root folder is not changed: it is set when the show is added
/// (docs/05-api.md).
#[utoipa::path(
    post,
    path = "/api/v1/shows/bulk-edit",
    tag = "shows",
    request_body = ShowBulkPatch,
    responses(
        (status = 200, description = "The changed shows, in the order of `ids`", body = Vec<Show>),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such show, or a show outside the caller's libraries", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn bulk_update_shows(
    caller: Require<LibraryEdit>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<ShowBulkPatch>,
) -> Result<Json<Vec<Show>>, Problem> {
    let mut ids: Vec<i32> = Vec::new();
    for id in &body.ids {
        if *id <= 0 {
            return Err(Problem::validation("ids", "must be positive show ids"));
        }
        if !ids.contains(id) {
            ids.push(*id);
        }
    }
    if ids.is_empty() {
        return Err(Problem::validation("ids", "must hold at least one show id"));
    }
    let add_tags = body.add_tags.clone().unwrap_or_default();
    let remove_tags = body.remove_tags.clone().unwrap_or_default();
    if body.tags.is_some() && (!add_tags.is_empty() || !remove_tags.is_empty()) {
        return Err(Problem::validation(
            "tags",
            "cannot be combined with `addTags` or `removeTags`",
        ));
    }
    if let Some(value) = &body.monitor_new_items {
        check_monitor_new_items(value)?;
    }
    if let Some(value) = &body.series_type {
        check_series_type(value)?;
    }
    let mut tag_ids: Vec<i32> = body.tags.clone().unwrap_or_default();
    tag_ids.extend(add_tags.iter().copied());
    tag_ids.extend(remove_tags.iter().copied());
    crate::movies::check_tags(&state, &tag_ids).await?;
    if let Some(profile_id) = body.quality_profile_id {
        crate::movies::check_profile_for_kind(
            &state,
            profile_id,
            "qualityProfileId",
            db::profiles::SHOW,
        )
        .await?;
    }
    let season_flags: Vec<(i32, bool)> = body
        .seasons
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .map(|season| (season.season_number, season.monitored))
        .collect();
    if season_flags.iter().any(|(number, _)| *number < 0) {
        return Err(Problem::validation(
            "seasons",
            "season numbers must not be negative",
        ));
    }
    let mut models: Vec<shows::Model> = Vec::with_capacity(ids.len());
    for &id in &ids {
        models.push(load(&state, id).await?);
    }
    let mut library_ids: Vec<i32> = Vec::with_capacity(models.len());
    let mut before: Vec<ShowBefore> = Vec::with_capacity(models.len());
    for show in &models {
        let library_id = ensure_root_folder_access(
            &state,
            &caller,
            Permission::LibraryEdit,
            show.root_folder_id,
        )
        .await?;
        if let Some(profile_id) = body.quality_profile_id {
            let links = db::shows::profiles_of(&state.db, show.id)
                .await
                .map_err(failed)?;
            if !links
                .iter()
                .any(|link| link.quality_profile_id == profile_id)
                && !caller.allows_in_library(Permission::LibraryAdd, library_id)
            {
                return Err(Problem::not_found());
            }
        }
        before.push(ShowBefore {
            monitored: show.monitored,
            series_type: show.series_type.clone(),
            season_folder: show.season_folder,
            monitor_new_items: show.monitor_new_items.clone(),
            tags: db::shows::tag_ids_of(&state.db, show.id)
                .await
                .map_err(failed)?,
            primary_profile_id: db::shows::primary_profile(&state.db, show.id)
                .await
                .map_err(failed)?
                .map(|link| link.id),
        });
        library_ids.push(library_id);
    }
    let updated = db::shows::bulk_update(
        &state.db,
        &ids,
        &db::shows::BulkPatch {
            monitored: body.monitored,
            series_type: body.series_type.clone(),
            season_folder: body.season_folder,
            monitor_new_items: body.monitor_new_items.clone(),
            tags: body.tags.clone(),
            add_tags,
            remove_tags,
            quality_profile_id: body.quality_profile_id,
            keep_primary_profile: false,
        },
        &season_flags,
    )
    .await
    .map_err(show_error)?;
    let actor = Actor::of(&state, &caller).await;
    for (index, show) in updated.iter().enumerate() {
        let before = &before[index];
        let after_tags = db::shows::tag_ids_of(&state.db, show.id)
            .await
            .map_err(failed)?;
        let after_primary = db::shows::primary_profile(&state.db, show.id)
            .await
            .map_err(failed)?
            .map(|link| link.id);
        let mut changes = Changes::new()
            .field("monitored", before.monitored, show.monitored)
            .field(
                "monitorNewItems",
                &before.monitor_new_items,
                &show.monitor_new_items,
            )
            .field("tags", &before.tags, &after_tags);
        if body.season_folder.is_some() {
            changes = changes.field("seasonFolder", before.season_folder, show.season_folder);
        }
        if body.series_type.is_some() {
            changes = changes.field("seriesType", &before.series_type, &show.series_type);
        }
        if body.quality_profile_id.is_some() {
            changes = changes.field("primaryProfileId", before.primary_profile_id, after_primary);
        }
        let mut data = changes.into_data();
        if !season_flags.is_empty() {
            data["seasons"] = json!(
                season_flags
                    .iter()
                    .map(|(number, monitored)| json!({ "seasonNumber": number, "monitored": monitored }))
                    .collect::<Vec<_>>()
            );
        }
        let event = Event::new("show.updated")
            .target("show", show.id)
            .data(data);
        record(&state, &actor, &ip, event).await;
        state.publish_show_changed_in_library(show.id, library_ids[index]);
    }
    let seasons = db::shows::seasons_of_shows(&state.db, &ids)
        .await
        .map_err(failed)?;
    let episodes = db::shows::episodes_of_shows(&state.db, &ids)
        .await
        .map_err(failed)?;
    let profiles = db::shows::profiles_of_shows(&state.db, &ids)
        .await
        .map_err(failed)?;
    let tag_links = db::shows::tag_links_of_shows(&state.db, &ids)
        .await
        .map_err(failed)?;
    let aliases = db::shows::aliases_of_shows(&state.db, &ids)
        .await
        .map_err(failed)?;
    Ok(Json(assemble(
        updated, seasons, episodes, profiles, tag_links, aliases,
    )))
}

async fn root_path(state: &AppState, show: &shows::Model) -> Result<String, Problem> {
    Ok(db::root_folders::find(&state.db, show.root_folder_id)
        .await
        .map_err(failed)?
        .ok_or_else(|| failed("show without root folder"))?
        .path)
}

/// Removes a show from the library. With `deleteFiles=true` the show's
/// folder is deleted from disk too, unless another show in the same root
/// folder references it; by default the folder stays untouched.
/// With `addImportExclusion=true` the show joins the import exclusion
/// list, so no add path re-adds it until the entry is removed.
#[utoipa::path(
    delete,
    path = "/api/v1/shows/{id}",
    tag = "shows",
    params(("id" = i32, Path, description = "Show id"), DeleteParams),
    responses(
        (status = 204, description = "Deleted"),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such show", body = Problem),
        (status = 409, description = "The show has active downloads (`active_downloads`)", body = Problem),
    )
)]
pub async fn delete_show(
    caller: Require<LibraryDelete>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path(id): Path<i32>,
    Query(params): Query<DeleteParams>,
) -> Result<StatusCode, Problem> {
    delete_show_now(
        &state,
        &caller,
        &ip,
        id,
        params.delete_files.unwrap_or(false),
        params.add_import_exclusion.unwrap_or(false),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Deletes one show with the options of [`delete_show`], for the single
/// route and each show of a bulk delete.
async fn delete_show_now(
    state: &AppState,
    caller: &Caller,
    ip: &ClientIp,
    id: i32,
    delete_files: bool,
    add_import_exclusion: bool,
) -> Result<(), Problem> {
    let _title_guard = state
        .grabs
        .acquire(&crate::grab::show_title_lock_key(id))
        .await;
    let show = load(state, id).await?;
    let library_id = ensure_root_folder_access(
        state,
        caller,
        Permission::LibraryDelete,
        show.root_folder_id,
    )
    .await?;
    let active = db::downloads::list_active_for_show(&state.db, id)
        .await
        .map_err(failed)?;
    if !active.is_empty() {
        return Err(crate::downloads::active_downloads_problem("show", &active));
    }
    if delete_files {
        let _folder_guard = state
            .grabs
            .acquire_folder(show.root_folder_id, &show.folder_name)
            .await;
        let shared = db::shows::folder_holds_other(
            &state.db,
            show.root_folder_id,
            &show.folder_name,
            Some(id),
        )
        .await
        .map_err(failed)?;
        if shared {
            tracing::info!(
                show_id = id,
                folder = %show.folder_name,
                "show folder is shared with another show; keeping it on disk"
            );
        } else {
            let root = root_path(state, &show).await?;
            let dir = crate::movies::movie_dir(&root, &show.folder_name)
                .ok_or_else(|| failed(format!("unsafe folder name {:?}", show.folder_name)))?;
            if crate::movies::folder_parent_has_symlink(&root, &show.folder_name) {
                tracing::error!(
                    show_id = id,
                    folder = %show.folder_name,
                    "show delete refused: folder passes through a symlinked folder"
                );
                return Err(failed(format!(
                    "show folder {:?} passes through a symlinked folder",
                    show.folder_name
                )));
            }
            crate::recycle_bin::discard_in_root(state, &root, dir, &show.folder_name).await?;
        }
    }
    let txn = db::begin_immediate(&state.db).await.map_err(failed)?;
    let deleted: Result<(), Problem> = async {
        let active = db::downloads::list_active_for_show(&txn, id)
            .await
            .map_err(failed)?;
        if !active.is_empty() {
            return Err(crate::downloads::active_downloads_problem("show", &active));
        }
        db::shows::delete(&txn, id).await.map_err(show_error)?;
        if add_import_exclusion {
            db::import_exclusions::exclude_show(&txn, show.tmdb_id, show.tvdb_id, &show.title)
                .await
                .map_err(failed)?;
        }
        Ok(())
    }
    .await;
    match deleted {
        Ok(()) => txn.commit().await.map_err(failed)?,
        Err(problem) => {
            txn.rollback().await.map_err(failed)?;
            return Err(problem);
        }
    }
    let event = Event::new("show.deleted")
        .target("show", id)
        .data(json!({ "title": show.title, "deleteFiles": delete_files, "addImportExclusion": add_import_exclusion }));
    record(state, &Actor::of(state, caller).await, ip, event).await;
    state.publish_show_changed_in_library(id, library_id);
    Ok(())
}

/// Deletes many shows at once, with the options of the single delete.
/// Every id must name a show in a library where the caller may delete;
/// one missing or out-of-scope id refuses the whole request and changes
/// nothing. The shows are deleted one by one, so a show with active
/// downloads is refused and named in the result while the others are
/// deleted; a show deleted or moved to another library during the run is
/// refused and named too. Each deleted show records a `show.deleted` audit
/// event and publishes a change event.
#[utoipa::path(
    post,
    path = "/api/v1/shows/bulk-delete",
    tag = "shows",
    request_body = BulkDeleteRequest,
    responses(
        (status = 200, description = "The deleted shows and the shows that were refused", body = BulkDeleteResult),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such show, or a show outside the caller's libraries", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn bulk_delete_shows(
    caller: Require<LibraryDelete>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<BulkDeleteRequest>,
) -> Result<Json<BulkDeleteResult>, Problem> {
    let ids = checked_bulk_delete_ids(&body.ids, "show")?;
    let stored = db::shows::find_by_ids(&state.db, &ids)
        .await
        .map_err(failed)?;
    if stored.len() != ids.len() {
        return Err(Problem::not_found());
    }
    let mut by_id: HashMap<i32, shows::Model> =
        stored.into_iter().map(|show| (show.id, show)).collect();
    let mut targets: Vec<(i32, String)> = Vec::with_capacity(ids.len());
    for id in &ids {
        let show = by_id.remove(id).ok_or_else(Problem::not_found)?;
        ensure_root_folder_access(
            &state,
            &caller,
            Permission::LibraryDelete,
            show.root_folder_id,
        )
        .await?;
        targets.push((*id, show.title));
    }
    let mut result = BulkDeleteResult::default();
    for (id, title) in targets {
        match delete_show_now(
            &state,
            &caller,
            &ip,
            id,
            body.delete_files,
            body.add_import_exclusion,
        )
        .await
        {
            Ok(()) => result.push_deleted(id, title),
            Err(problem) => result.push_refused(id, title, problem),
        }
    }
    Ok(Json(result))
}

/// Monitors or unmonitors one season and all its episodes.
#[utoipa::path(
    patch,
    path = "/api/v1/shows/{id}/seasons/{season_number}",
    tag = "shows",
    params(
        ("id" = i32, Path, description = "Show id"),
        ("season_number" = i32, Path, description = "Season number")
    ),
    request_body = SeasonPatch,
    responses(
        (status = 200, description = "The changed show", body = Show),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such show or season", body = Problem),
    )
)]
pub async fn set_season_monitored(
    caller: Require<LibraryEdit>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path((id, season_number)): Path<(i32, i32)>,
    Json(body): Json<SeasonPatch>,
) -> Result<Json<Show>, Problem> {
    let stored = load(&state, id).await?;
    let library_id = ensure_root_folder_access(
        &state,
        &caller,
        Permission::LibraryEdit,
        stored.root_folder_id,
    )
    .await?;
    db::shows::set_season_monitored(&state.db, id, season_number, body.monitored)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)?;
    let event = Event::new("show.updated")
        .target("show", id)
        .data(json!({ "seasonNumber": season_number, "monitored": body.monitored }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    state.publish_show_changed_in_library(id, library_id);
    full(&state, stored).await.map(Json)
}

/// Monitors or unmonitors one episode.
#[utoipa::path(
    patch,
    path = "/api/v1/shows/{id}/episodes/{episode_id}",
    tag = "shows",
    params(
        ("id" = i32, Path, description = "Show id"),
        ("episode_id" = i32, Path, description = "Episode id")
    ),
    request_body = EpisodePatch,
    responses(
        (status = 200, description = "The changed show", body = Show),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such show or episode", body = Problem),
    )
)]
pub async fn set_episode_monitored(
    caller: Require<LibraryEdit>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path((id, episode_id)): Path<(i32, i32)>,
    Json(body): Json<EpisodePatch>,
) -> Result<Json<Show>, Problem> {
    let stored = load(&state, id).await?;
    let library_id = ensure_root_folder_access(
        &state,
        &caller,
        Permission::LibraryEdit,
        stored.root_folder_id,
    )
    .await?;
    let episode = db::shows::episodes_by_ids(&state.db, &[episode_id])
        .await
        .map_err(failed)?
        .pop()
        .filter(|episode| episode.show_id == id)
        .ok_or_else(Problem::not_found)?;
    db::shows::set_episode_monitored(&state.db, episode.id, body.monitored)
        .await
        .map_err(failed)?;
    let event = Event::new("show.updated")
        .target("show", id)
        .data(json!({ "episodeId": episode_id, "monitored": body.monitored }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    state.publish_show_changed_in_library(id, library_id);
    full(&state, stored).await.map(Json)
}

/// Resolves a stored episode file and checks the caller's permission on the
/// root folder that holds it. A file stored at an absolute path under another
/// root folder needs the permission in that library too.
#[allow(clippy::too_many_arguments)]
async fn resolve_episode_file_for(
    state: &AppState,
    caller: &crate::access::Caller,
    permission: Permission,
    show: &shows::Model,
    root: &str,
    dir: Option<&std::path::Path>,
    roots: &[db::entities::root_folders::Model],
    file: &episode_files::Model,
) -> Result<crate::movies::ResolvedStoredFile, Problem> {
    let roots = roots.to_vec();
    let root = root.to_owned();
    let dir = dir.map(std::path::Path::to_path_buf);
    let show_root_folder_id = show.root_folder_id;
    let relative = file.relative_path.clone();
    let resolved = tokio::task::spawn_blocking(move || {
        crate::movies::resolve_stored_episode_file(
            &roots,
            &root,
            show_root_folder_id,
            dir.as_deref(),
            &relative,
        )
    })
    .await
    .map_err(|error| failed(error.to_string()))?
    .ok_or_else(|| crate::movies::file_outside_library(&file.relative_path))?;
    if resolved.root_folder_id != show.root_folder_id {
        ensure_root_folder_access(state, caller, permission, resolved.root_folder_id).await?;
    }
    Ok(resolved)
}

/// The files of a show, managed and unmanaged. A multi-episode file is one
/// entry whose `episodeIds` lists every episode it covers.
#[utoipa::path(
    get,
    path = "/api/v1/shows/{id}/files",
    tag = "shows",
    params(("id" = i32, Path, description = "Show id")),
    responses(
        (status = 200, description = "The files", body = Vec<EpisodeFile>),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such show", body = Problem),
    )
)]
pub async fn list_episode_files(
    caller: Require<LibraryRead>,
    State(state): State<AppState>,
    Path(id): Path<i32>,
) -> Result<Json<Vec<EpisodeFile>>, Problem> {
    let show = load(&state, id).await?;
    ensure_root_folder_access(
        &state,
        &caller,
        Permission::LibraryRead,
        show.root_folder_id,
    )
    .await?;
    let root = root_path(&state, &show).await?;
    let dir = crate::movies::movie_dir(&root, &show.folder_name);
    let roots = db::root_folders::list(&state.db).await.map_err(failed)?;
    let raw_files = db::shows::files_of(&state.db, id).await.map_err(failed)?;
    let resolved_roots = roots.clone();
    let resolved_root = root.clone();
    let resolved_dir = dir.clone();
    let show_root_folder_id = show.root_folder_id;
    let with_roots = tokio::task::spawn_blocking(move || {
        raw_files
            .into_iter()
            .map(|file| {
                let root_folder_id = crate::movies::resolve_stored_episode_file(
                    &resolved_roots,
                    &resolved_root,
                    show_root_folder_id,
                    resolved_dir.as_deref(),
                    &file.relative_path,
                )
                .map(|resolved| resolved.root_folder_id);
                (file, root_folder_id)
            })
            .collect::<Vec<_>>()
    })
    .await
    .map_err(|error| failed(error.to_string()))?;
    let mut files = Vec::new();
    for (file, root_folder_id) in with_roots {
        if let Some(root_folder_id) = root_folder_id
            && root_folder_id != show.root_folder_id
        {
            match ensure_root_folder_access(
                &state,
                &caller,
                Permission::LibraryRead,
                root_folder_id,
            )
            .await
            {
                Ok(_) => {}
                Err(problem) if problem.status == StatusCode::NOT_FOUND.as_u16() => continue,
                Err(problem) => return Err(problem),
            }
        }
        files.push(file);
    }
    let links = db::shows::file_links_of(&state.db, &[id])
        .await
        .map_err(failed)?;
    let episodes = db::shows::episodes_of(&state.db, id)
        .await
        .map_err(failed)?;
    let order: HashMap<i32, usize> = episodes
        .iter()
        .enumerate()
        .map(|(index, episode)| (episode.id, index))
        .collect();
    let mut by_file: HashMap<i32, Vec<i32>> = HashMap::new();
    for link in links {
        by_file
            .entry(link.episode_file_id)
            .or_default()
            .push(link.episode_id);
    }
    let files = files
        .into_iter()
        .map(|file| {
            let mut episode_ids = by_file.remove(&file.id).unwrap_or_default();
            episode_ids
                .sort_by_key(|episode_id| order.get(episode_id).copied().unwrap_or(usize::MAX));
            EpisodeFile::from_parts(file, episode_ids)
        })
        .collect();
    Ok(Json(files))
}

/// Corrects the quality stored on one episode file. Only a TV quality id is
/// accepted.
#[utoipa::path(
    patch,
    path = "/api/v1/shows/{id}/files/{fid}",
    tag = "shows",
    params(
        ("id" = i32, Path, description = "Show id"),
        ("fid" = i32, Path, description = "File id"),
    ),
    request_body = EpisodeFilePatch,
    responses(
        (status = 200, description = "The changed file", body = EpisodeFile),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such show or file", body = Problem),
        (status = 409, description = "The file is outside the library folders (`file_outside_library`)", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn update_episode_file(
    caller: Require<LibraryEdit>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path((id, fid)): Path<(i32, i32)>,
    Json(body): Json<EpisodeFilePatch>,
) -> Result<Json<EpisodeFile>, Problem> {
    let show = load(&state, id).await?;
    let library_id = ensure_root_folder_access(
        &state,
        &caller,
        Permission::LibraryEdit,
        show.root_folder_id,
    )
    .await?;
    let file = db::shows::find_file(&state.db, id, fid)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)?;
    let root = root_path(&state, &show).await?;
    let dir = crate::movies::movie_dir(&root, &show.folder_name);
    let roots = db::root_folders::list(&state.db).await.map_err(failed)?;
    resolve_episode_file_for(
        &state,
        &caller,
        Permission::LibraryEdit,
        &show,
        &root,
        dir.as_deref(),
        &roots,
        &file,
    )
    .await?;
    if Quality::from_id(body.quality_id).is_none_or(|quality| !quality.is_tv()) {
        return Err(Problem::validation("qualityId", "must be a TV quality"));
    }
    let covered = db::shows::episodes_of_file(&state.db, fid)
        .await
        .map_err(failed)?;
    let episode_ids: Vec<i32> = covered.iter().map(|episode| episode.id).collect();
    if file.quality_id == body.quality_id {
        return Ok(Json(EpisodeFile::from_parts(file, episode_ids)));
    }
    let updated = db::shows::set_file_quality(&state.db, id, fid, body.quality_id)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)?;
    let event = Event::new("show.file_quality_changed")
        .target("show", id)
        .data(json!({
            "fileId": fid,
            "relativePath": file.relative_path,
            "qualityId": { "old": file.quality_id, "new": body.quality_id },
        }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    state.publish_show_changed_in_library(id, library_id);
    Ok(Json(EpisodeFile::from_parts(updated, episode_ids)))
}

/// Deletes one episode file from disk and from the library. A file covering
/// several episodes is deleted once; the subtitle files of the file go with
/// it and the recycle bin receives them when one is set.
#[utoipa::path(
    delete,
    path = "/api/v1/shows/{id}/files/{fid}",
    tag = "shows",
    params(
        ("id" = i32, Path, description = "Show id"),
        ("fid" = i32, Path, description = "File id"),
    ),
    responses(
        (status = 204, description = "Deleted"),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such show or file", body = Problem),
        (status = 409, description = "The file is outside the library folders (`file_outside_library`)", body = Problem),
    )
)]
pub async fn delete_episode_file(
    caller: Require<LibraryDelete>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path((id, fid)): Path<(i32, i32)>,
) -> Result<StatusCode, Problem> {
    let _title_guard = state
        .grabs
        .acquire(&crate::grab::show_title_lock_key(id))
        .await;
    let show = load(&state, id).await?;
    let library_id = ensure_root_folder_access(
        &state,
        &caller,
        Permission::LibraryDelete,
        show.root_folder_id,
    )
    .await?;
    let file = db::shows::find_file(&state.db, id, fid)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)?;
    let quality_profile_id = match file.show_profile_id {
        Some(link) => db::shows::link_quality_profile_id(&state.db, link)
            .await
            .map_err(failed)?,
        None => None,
    };
    let episode_ids =
        delete_episode_file_now(&state, &caller, &show, &file, quality_profile_id).await?;
    let event = Event::new("show.file_deleted")
        .target("show", id)
        .data(json!({
            "fileId": fid,
            "relativePath": &file.relative_path,
            "episodeIds": &episode_ids,
        }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    state.publish_show_changed_in_library(id, library_id);
    Ok(StatusCode::NO_CONTENT)
}

/// Adds an alternative title to a show (`library:edit`). The alias is used
/// for release matching and for the Sonarr `alternateTitles` list. A refresh
/// keeps aliases added by a user.
#[utoipa::path(
    post,
    path = "/api/v1/shows/{id}/aliases",
    tag = "shows",
    params(("id" = i32, Path, description = "Show id")),
    request_body = NewShowAlias,
    responses(
        (status = 201, description = "The show with the new alias", body = Show),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such show", body = Problem),
        (status = 409, description = "The show has this alias already (`alias_taken`)", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn add_show_alias(
    caller: Require<LibraryEdit>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path(id): Path<i32>,
    Json(body): Json<NewShowAlias>,
) -> Result<(StatusCode, Json<Show>), Problem> {
    let title = body.title.trim();
    if title.is_empty() {
        return Err(Problem::validation("title", "must not be empty"));
    }
    let stored = load(&state, id).await?;
    let library_id = ensure_root_folder_access(
        &state,
        &caller,
        Permission::LibraryEdit,
        stored.root_folder_id,
    )
    .await?;
    let updated = db::shows::add_alias(&state.db, id, title)
        .await
        .map_err(show_error)?;
    let event = Event::new("show.alias_added")
        .target("show", id)
        .data(json!({ "title": title }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    state.publish_show_changed_in_library(id, library_id);
    Ok((StatusCode::CREATED, Json(full(&state, updated).await?)))
}

async fn remove_alias_for(
    caller: &crate::access::Caller,
    state: &AppState,
    ip: &ClientIp,
    id: i32,
    title: &str,
) -> Result<StatusCode, Problem> {
    let title = title.trim();
    if title.is_empty() {
        return Err(Problem::validation("title", "must not be empty"));
    }
    let stored = load(state, id).await?;
    let library_id = ensure_root_folder_access(
        state,
        caller,
        Permission::LibraryEdit,
        stored.root_folder_id,
    )
    .await?;
    db::shows::remove_alias(&state.db, id, title)
        .await
        .map_err(show_error)?;
    let event = Event::new("show.alias_removed")
        .target("show", id)
        .data(json!({ "title": title }));
    record(state, &Actor::of(state, caller).await, ip, event).await;
    state.publish_show_changed_in_library(id, library_id);
    Ok(StatusCode::NO_CONTENT)
}

/// Removes an alternative title from a show (`library:edit`). The title can
/// be given in the JSON body as `{ "title": "..." }` or as a `title` query
/// parameter; the body is optional.
#[utoipa::path(
    delete,
    path = "/api/v1/shows/{id}/aliases",
    tag = "shows",
    params(("id" = i32, Path, description = "Show id"), ShowAliasParams),
    request_body = Option<ShowAliasTitle>,
    responses(
        (status = 204, description = "Removed"),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such show or alias", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn remove_show_alias(
    caller: Require<LibraryEdit>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path(id): Path<i32>,
    Query(params): Query<ShowAliasParams>,
    body: Option<Json<ShowAliasTitle>>,
) -> Result<StatusCode, Problem> {
    let title = body
        .map(|Json(body)| body.title)
        .or(params.title)
        .unwrap_or_default();
    remove_alias_for(&caller, &state, &ip, id, &title).await
}

/// Removes an alternative title from a show by its title in the path
/// (`library:edit`).
#[utoipa::path(
    delete,
    path = "/api/v1/shows/{id}/aliases/{title}",
    tag = "shows",
    params(
        ("id" = i32, Path, description = "Show id"),
        ("title" = String, Path, description = "Alias title"),
    ),
    responses(
        (status = 204, description = "Removed"),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such show or alias", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn remove_show_alias_by_title(
    caller: Require<LibraryEdit>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path((id, title)): Path<(i32, String)>,
) -> Result<StatusCode, Problem> {
    remove_alias_for(&caller, &state, &ip, id, &title).await
}

/// A stored episode file resolved and checked for deletion, before anything
/// on disk or in the database changes.
pub(crate) struct PreparedEpisodeFileDelete {
    pub(crate) file_id: i32,
    pub(crate) relative_path: String,
    pub(crate) episode_ids: Vec<i32>,
    quality_id: i32,
    resolved: crate::movies::ResolvedStoredFile,
    subtitles: crate::subtitles::SubtitleDiscard,
}

/// Resolves a stored episode file and checks its roots, the caller's
/// permission and its subtitles without deleting anything.
pub(crate) async fn prepare_episode_file_delete(
    state: &AppState,
    caller: &crate::access::Caller,
    show: &shows::Model,
    file: &episode_files::Model,
) -> Result<PreparedEpisodeFileDelete, Problem> {
    let covered = db::shows::episodes_of_file(&state.db, file.id)
        .await
        .map_err(failed)?;
    let episode_ids: Vec<i32> = covered.iter().map(|episode| episode.id).collect();
    let root = root_path(state, show).await?;
    let dir = crate::movies::movie_dir(&root, &show.folder_name);
    let roots = db::root_folders::list(&state.db).await.map_err(failed)?;
    let resolved = resolve_episode_file_for(
        state,
        caller,
        Permission::LibraryDelete,
        show,
        &root,
        dir.as_deref(),
        &roots,
        file,
    )
    .await?;
    crate::recycle_bin::ensure_root_for_source(&resolved.root, &resolved.path).await?;
    let subtitles = crate::subtitles::SubtitleDiscard::prepare_episode_stored(
        &state.db,
        &roots,
        &root,
        show.root_folder_id,
        dir.as_deref(),
        crate::subtitles::VideoFile {
            target: db::subtitles::Target::EpisodeFile(file.id),
            relative_path: &file.relative_path,
            added_at: &file.added_at,
        },
        crate::subtitles::HistoryOwner::Show(show.id),
        &[],
        crate::subtitles::DiscardTarget::State(state),
    )
    .await
    .map_err(|error| match error {
        crate::subtitles::DiscardSubtitlesError::Discard(error) => {
            crate::recycle_bin::discard_failed(error)
        }
        error => failed(error),
    })?;
    subtitles.ensure_delete_roots(state, caller).await?;
    Ok(PreparedEpisodeFileDelete {
        file_id: file.id,
        relative_path: file.relative_path.clone(),
        episode_ids,
        quality_id: file.quality_id,
        resolved,
        subtitles,
    })
}

/// Discards a prepared episode file from disk and the library and records its
/// deleted history row. Returns the ids of the episodes it covered.
pub(crate) async fn execute_episode_file_delete(
    state: &AppState,
    show: &shows::Model,
    prepared: PreparedEpisodeFileDelete,
    quality_profile_id: Option<i32>,
) -> Result<Vec<i32>, Problem> {
    let PreparedEpisodeFileDelete {
        file_id,
        relative_path,
        episode_ids,
        quality_id,
        resolved,
        subtitles,
    } = prepared;
    let prune_path = resolved.path.clone();
    crate::recycle_bin::discard_in_root(state, &resolved.root, resolved.path, &relative_path)
        .await?;
    subtitles
        .execute()
        .await
        .map_err(crate::subtitles::subtitle_discard_failed)?;
    let prune_base = resolved
        .folder_dir
        .clone()
        .unwrap_or_else(|| PathBuf::from(&resolved.root));
    crate::movies::prune_empty_parents(&prune_path, &prune_base);
    let deleted = db::shows::delete_episode_file(&state.db, file_id)
        .await
        .map_err(failed)?;
    if !deleted {
        return Err(Problem::not_found());
    }
    let mut history = json!({
        "fileId": file_id,
        "relativePath": relative_path,
        "qualityId": quality_id,
        "showId": show.id,
        "episodeIds": &episode_ids,
    });
    if let Some(profile_id) = quality_profile_id {
        history["qualityProfileId"] = json!(profile_id);
    }
    if let Err(error) = db::history::record_file_deleted_show(
        &state.db,
        show.id,
        episode_ids.first().copied(),
        history.to_string(),
    )
    .await
    {
        tracing::warn!(show_id = show.id, file = file_id, %error, "could not record the file delete in history");
    }
    Ok(episode_ids)
}

/// Discards one stored episode file from disk and from the library, then
/// records its deleted history row. Returns the ids of the episodes the
/// file covered. The caller has already checked access to the show's root
/// folder.
pub(crate) async fn delete_episode_file_now(
    state: &AppState,
    caller: &crate::access::Caller,
    show: &shows::Model,
    file: &episode_files::Model,
    quality_profile_id: Option<i32>,
) -> Result<Vec<i32>, Problem> {
    let prepared = prepare_episode_file_delete(state, caller, show, file).await?;
    execute_episode_file_delete(state, show, prepared, quality_profile_id).await
}

/// Attaches one more show quality profile to a show. It is not primary.
#[utoipa::path(
    post,
    path = "/api/v1/shows/{id}/profiles",
    tag = "shows",
    params(("id" = i32, Path, description = "Show id")),
    request_body = NewShowProfile,
    responses(
        (status = 201, description = "The show with the new profile", body = Show),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such show", body = Problem),
        (status = 409, description = "The show has this profile already", body = Problem),
        (status = 422, description = "No such show quality profile", body = Problem),
    )
)]
pub async fn add_show_profile(
    caller: Require<LibraryAdd>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path(id): Path<i32>,
    Json(body): Json<NewShowProfile>,
) -> Result<(StatusCode, Json<Show>), Problem> {
    let stored = load(&state, id).await?;
    let library_id = ensure_root_folder_access(
        &state,
        &caller,
        Permission::LibraryAdd,
        stored.root_folder_id,
    )
    .await?;
    crate::movies::check_profile_for_kind(
        &state,
        body.quality_profile_id,
        "qualityProfileId",
        db::profiles::SHOW,
    )
    .await?;
    let updated = db::shows::add_profile(&state.db, id, body.quality_profile_id)
        .await
        .map_err(show_error)?;
    let event = Event::new("show.profile_added")
        .target("show", id)
        .data(json!({ "qualityProfileId": body.quality_profile_id }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    state.publish_show_changed_in_library(id, library_id);
    Ok((StatusCode::CREATED, Json(full(&state, updated).await?)))
}

/// Detaches a show quality profile. Its episode files stay as unmanaged
/// files. The primary profile cannot be removed while another exists,
/// and the last profile never can. Refused with 409 `active_downloads`
/// while a download outside the final states references the profile;
/// finished download rows keep their history.
#[utoipa::path(
    delete,
    path = "/api/v1/shows/{id}/profiles/{pid}",
    tag = "shows",
    params(
        ("id" = i32, Path, description = "Show id"),
        ("pid" = i32, Path, description = "Profile attachment id (`profiles[].id`)"),
    ),
    responses(
        (status = 204, description = "Removed"),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such show or profile", body = Problem),
        (status = 409, description = "The profile is primary (`primary_profile`), the last one (`last_profile`), or has active downloads (`active_downloads`)", body = Problem),
    )
)]
pub async fn remove_show_profile(
    caller: Require<LibraryDelete>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path((id, pid)): Path<(i32, i32)>,
) -> Result<StatusCode, Problem> {
    let stored = load(&state, id).await?;
    let library_id = ensure_root_folder_access(
        &state,
        &caller,
        Permission::LibraryDelete,
        stored.root_folder_id,
    )
    .await?;
    db::shows::remove_profile(&state.db, id, pid)
        .await
        .map_err(show_error)?;
    let event = Event::new("show.profile_removed")
        .target("show", id)
        .data(json!({ "showProfileId": pid }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    state.publish_show_changed_in_library(id, library_id);
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use better_auth::seaorm::sea_orm::{ActiveModelTrait, Set};
    use db::entities::episode_file_episodes;
    use unseenarr_core::permission::EffectivePermissions;

    #[tokio::test]
    async fn a_failed_subtitle_discard_keeps_the_episode_file_rows() {
        let (db, _db_dir) = db::testing::temp_db().await;
        let state = AppState::new(db, "test secret", None).await.unwrap();
        let media = tempfile::tempdir().unwrap();
        let root = db::root_folders::create_for_kind(
            &state.db,
            media.path().to_string_lossy().into_owned(),
            db::profiles::SHOW,
        )
        .await
        .unwrap();
        let show = shows::ActiveModel {
            tvdb_id: Set(Some(9001)),
            tmdb_id: Set(Some(8001)),
            metadata_provider: Set("tmdb".into()),
            title: Set("Example Show".into()),
            sort_title: Set("example show".into()),
            year: Set(2020),
            status: Set("continuing".into()),
            series_type: Set("standard".into()),
            folder_name: Set("Example Show".into()),
            root_folder_id: Set(root.id),
            monitored: Set(true),
            added_at: Set(db::now()),
            updated_at: Set(db::now()),
            ..Default::default()
        }
        .insert(&state.db)
        .await
        .unwrap();
        seasons::ActiveModel {
            show_id: Set(show.id),
            season_number: Set(1),
            monitored: Set(true),
        }
        .insert(&state.db)
        .await
        .unwrap();
        let episode = episodes::ActiveModel {
            show_id: Set(show.id),
            season_number: Set(1),
            episode_number: Set(1),
            title: Set("Pilot".into()),
            monitored: Set(true),
            added_at: Set(db::now()),
            updated_at: Set(db::now()),
            ..Default::default()
        }
        .insert(&state.db)
        .await
        .unwrap();
        let folder = media.path().join(&show.folder_name).join("Season 1");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("ep.mkv"), b"video").unwrap();
        std::fs::write(folder.join("ep.en.srt"), b"subtitle").unwrap();
        let file = episode_files::ActiveModel {
            show_id: Set(show.id),
            relative_path: Set("Season 1/ep.mkv".into()),
            size: Set(5),
            quality_id: Set(3),
            added_at: Set(db::now()),
            ..Default::default()
        }
        .insert(&state.db)
        .await
        .unwrap();
        episode_file_episodes::ActiveModel {
            episode_file_id: Set(file.id),
            episode_id: Set(episode.id),
        }
        .insert(&state.db)
        .await
        .unwrap();
        db::subtitles::record_external(
            &state.db,
            db::subtitles::Target::EpisodeFile(file.id),
            &[db::subtitles::Found {
                language: "en".into(),
                kind: unseenarr_core::subtitle::Kind::Normal,
                relative_path: "Season 1/ep.en.srt".into(),
            }],
        )
        .await
        .unwrap();
        let caller = crate::access::Caller::new(
            "tester",
            EffectivePermissions::new(false, ["library:delete"]),
            None,
            None,
        );
        crate::subtitles::fail_next_subtitle_discard();
        let problem = delete_episode_file(
            Require::<LibraryDelete>::for_test(caller),
            State(state.clone()),
            ClientIp::default(),
            Path((show.id, file.id)),
        )
        .await
        .expect_err("the subtitle discard failure must surface");

        assert_eq!(problem.code, "recycle_bin_discard_failed");
        assert!(folder.join("ep.en.srt").exists(), "the subtitle stays");
        assert!(
            db::shows::find_file(&state.db, show.id, file.id)
                .await
                .unwrap()
                .is_some(),
            "the episode file row stays"
        );
        assert_eq!(
            db::subtitles::of_file(&state.db, db::subtitles::Target::EpisodeFile(file.id))
                .await
                .unwrap()
                .len(),
            1,
            "the subtitle row stays trackable"
        );
    }
}
