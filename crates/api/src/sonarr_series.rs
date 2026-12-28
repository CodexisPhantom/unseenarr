//! Sonarr v3 compatibility series endpoints (`GET /series`,
//! `GET /series?tvdbId=`, `GET /series/{id}`, `GET /series/lookup`,
//! `POST /series`, `PUT /series`, `DELETE /series/{id}`)
//! (docs/14-compatibility.md, section D "Sonarr endpoints (M8)").
//!
//! Writes mirror the native `shows` handlers and the Radarr compat movie
//! writes. The resource shows the show's primary quality profile, tags
//! and aliases. On `POST /series` and `PUT /series/editor`,
//! `qualityProfileId` must name an existing show quality profile. A single
//! `PUT /series` accepts and ignores `qualityProfileId` and `tags`. `tags`
//! replace the stored tag set on add and editor writes, and `seriesType` and
//! `seasonFolder` are stored on the show. The
//! episode search behind `addOptions.searchForMissingEpisodes` awaits the
//! compat command work (#79): the add still succeeds and the search is
//! skipped with a `warn` log line.

use std::collections::{BTreeSet, HashMap, HashSet};

use arr_compat::sonarr::dto::SeriesResource;
use arr_compat::sonarr::map::{
    MapError, SeasonPassRequest, SeasonView, SeriesEditorRequest, SeriesRequest, SeriesView,
    series_resource,
};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use db::entities::episode_file_episodes;
use db::entities::episode_files;
use db::entities::episodes;
use db::entities::seasons;
use db::entities::shows::Model as StoredShow;
use serde::Deserialize;
use serde_json::json;
use unseenarr_core::metadata::{LookupTerm, MetadataError, ShowDetails, ShowSummary, parse_term};
use unseenarr_core::permission::Permission;

use crate::AppState;
use crate::audit::{Actor, Changes, ClientIp, Event, record};
use crate::compat::{ApiKeyCaller, CompatError, CompatJson, ValidationFailure};
use crate::compat_addresses::{CompatAddress, selected_series_link, series_in_address};
use crate::radarr_movies::{allowed_folders_for_read, query_param};

fn db_failed(error: impl std::fmt::Display) -> CompatError {
    tracing::error!(%error, "sonarr compat series");
    CompatError::internal()
}

async fn check_profile_compat(
    state: &AppState,
    address: &CompatAddress,
    id: i32,
) -> Result<(), CompatError> {
    let found = db::profiles::find(&state.db, id).await.map_err(db_failed)?;
    if !found.is_some_and(|profile| profile.media_kind == db::profiles::SHOW) {
        return Err(CompatError::validation(
            "qualityProfileId",
            "must be the id of an existing show quality profile",
        ));
    }
    if address.named() && !address.contains(id) {
        return Err(CompatError::validation(
            "qualityProfileId",
            "must be a profile offered by this server address",
        ));
    }
    Ok(())
}

/// Whether a stored show has at least one profile of this address.
pub(crate) async fn show_in_address(
    state: &AppState,
    show_id: i32,
    address: &CompatAddress,
) -> Result<bool, CompatError> {
    if !address.named() {
        return Ok(true);
    }
    let links = db::shows::profiles_of(&state.db, show_id)
        .await
        .map_err(db_failed)?;
    Ok(series_in_address(&links, address))
}

/// The first 19 characters of a timestamp (`2026-11-24T10:00:00`), enough to
/// order ISO 8601 dates lexically.
fn air_key(value: &str) -> &str {
    value
        .char_indices()
        .nth(19)
        .map_or(value, |(at, _)| &value[..at])
}

fn aired(episode: &episodes::Model) -> Option<&str> {
    episode
        .air_date_utc
        .as_deref()
        .or(episode.air_date.as_deref())
}

#[derive(Debug, Default)]
struct Airing {
    previous: Option<String>,
    next: Option<String>,
}

fn airing<'a>(dates: impl Iterator<Item = &'a str>, now: &str) -> Airing {
    let now_key = air_key(now);
    let mut previous: Option<(&str, &str)> = None;
    let mut next: Option<(&str, &str)> = None;
    for date in dates {
        let key = air_key(date);
        if key > now_key {
            if next.is_none_or(|(best, _)| key < best) {
                next = Some((key, date));
            }
        } else if previous.is_none_or(|(best, _)| key > best) {
            previous = Some((key, date));
        }
    }
    Airing {
        previous: previous.map(|(_, date)| date.to_owned()),
        next: next.map(|(_, date)| date.to_owned()),
    }
}

fn season_view(
    season: &seasons::Model,
    season_episodes: &[&episodes::Model],
    files: &HashMap<i32, &episode_files::Model>,
    file_of_episode: &HashMap<i32, i32>,
    now: &str,
) -> SeasonView {
    let mut file_ids = BTreeSet::new();
    let mut episode_file_count = 0;
    for episode in season_episodes {
        if let Some(file_id) = file_of_episode.get(&episode.id) {
            episode_file_count += 1;
            file_ids.insert(*file_id);
        }
    }
    let mut size_on_disk = 0;
    let mut release_groups = Vec::new();
    for file_id in file_ids {
        if let Some(file) = files.get(&file_id) {
            size_on_disk += file.size;
            if let Some(group) = file.release_group.clone()
                && !release_groups.contains(&group)
            {
                release_groups.push(group);
            }
        }
    }
    let airing = airing(season_episodes.iter().filter_map(|e| aired(e)), now);
    SeasonView {
        season_number: season.season_number,
        monitored: season.monitored,
        title: None,
        next_airing: airing.next,
        previous_airing: airing.previous,
        episode_file_count,
        episode_count: i32::try_from(season_episodes.iter().filter(|e| e.monitored).count())
            .unwrap_or(i32::MAX),
        total_episode_count: i32::try_from(season_episodes.len()).unwrap_or(i32::MAX),
        size_on_disk,
        release_groups,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_series_view(
    show: &StoredShow,
    root_folder_path: String,
    seasons: Vec<seasons::Model>,
    episodes: Vec<episodes::Model>,
    files: Vec<episode_files::Model>,
    links: Vec<episode_file_episodes::Model>,
    aliases: Vec<String>,
    tags: Vec<i32>,
    quality_profile_id: i32,
    now: &str,
) -> SeriesView {
    let files: HashMap<i32, &episode_files::Model> =
        files.iter().map(|file| (file.id, file)).collect();
    let file_of_episode: HashMap<i32, i32> = links
        .iter()
        .map(|link| (link.episode_id, link.episode_file_id))
        .collect();
    let mut by_season: HashMap<i32, Vec<&episodes::Model>> = HashMap::new();
    for episode in &episodes {
        by_season
            .entry(episode.season_number)
            .or_default()
            .push(episode);
    }
    let season_views = seasons
        .iter()
        .map(|season| {
            let season_episodes = by_season
                .get(&season.season_number)
                .map_or(&[][..], Vec::as_slice);
            season_view(season, season_episodes, &files, &file_of_episode, now)
        })
        .collect();
    let all = airing(episodes.iter().filter_map(aired), now);
    let first_aired = episodes
        .iter()
        .filter_map(aired)
        .min_by_key(|date| air_key(date))
        .map(str::to_owned);
    SeriesView {
        id: show.id,
        tvdb_id: show.tvdb_id,
        tmdb_id: show.tmdb_id,
        imdb_id: show.imdb_id.clone(),
        title: show.title.clone(),
        original_title: show.original_title.clone(),
        sort_title: show.sort_title.clone(),
        year: show.year,
        overview: show.overview.clone(),
        runtime: show.runtime,
        status: show.status.clone(),
        series_type: show.series_type.clone(),
        network: show.network.clone(),
        poster_path: show.poster_path.clone(),
        season_folder: show.season_folder,
        root_folder_path,
        folder_name: show.folder_name.clone(),
        monitored: show.monitored,
        monitor_new_items: show.monitor_new_items.clone(),
        first_aired,
        last_aired: all.previous.clone(),
        next_airing: all.next,
        previous_airing: all.previous,
        original_language: show.original_language.clone(),
        added_at: show.added_at.clone(),
        aliases,
        tags,
        quality_profile_id,
        seasons: season_views,
    }
}

fn group_by_show<T>(items: Vec<T>, show_id: impl Fn(&T) -> i32) -> HashMap<i32, Vec<T>> {
    let mut grouped: HashMap<i32, Vec<T>> = HashMap::new();
    for item in items {
        grouped.entry(show_id(&item)).or_default().push(item);
    }
    grouped
}

pub(crate) async fn load_series_views(
    state: &AppState,
    shows: &[StoredShow],
    address: &CompatAddress,
) -> Result<Vec<SeriesView>, CompatError> {
    if shows.is_empty() {
        return Ok(Vec::new());
    }
    let folders = db::root_folders::list(&state.db).await.map_err(db_failed)?;
    let paths: HashMap<i32, String> = folders
        .into_iter()
        .map(|folder| (folder.id, folder.path))
        .collect();
    let now = db::now();
    let show_ids: Vec<i32> = shows.iter().map(|show| show.id).collect();
    let (seasons, episodes, files, links, profile_links, tag_links, alias_rows) = tokio::try_join!(
        db::shows::seasons_of_shows(&state.db, &show_ids),
        db::shows::episodes_of_shows(&state.db, &show_ids),
        db::shows::files_of_shows(&state.db, &show_ids),
        db::shows::file_links_of(&state.db, &show_ids),
        db::shows::profiles_of_shows(&state.db, &show_ids),
        db::shows::tag_links_of_shows(&state.db, &show_ids),
        db::shows::aliases_of_shows(&state.db, &show_ids),
    )
    .map_err(db_failed)?;
    let mut aliases_by_show = group_by_show(alias_rows, |row| row.show_id);
    let mut tags_by_show = group_by_show(tag_links, |row| row.show_id);
    let mut profiles_by_show = group_by_show(profile_links, |row| row.show_id);
    let show_of_file: HashMap<i32, i32> =
        files.iter().map(|file| (file.id, file.show_id)).collect();
    let mut seasons_by_show = group_by_show(seasons, |season| season.show_id);
    let mut episodes_by_show = group_by_show(episodes, |episode| episode.show_id);
    let mut files_by_show = group_by_show(files, |file| file.show_id);
    let mut links_by_show: HashMap<i32, Vec<episode_file_episodes::Model>> = HashMap::new();
    for link in links {
        if let Some(show_id) = show_of_file.get(&link.episode_file_id) {
            links_by_show.entry(*show_id).or_default().push(link);
        }
    }
    let mut views = Vec::with_capacity(shows.len());
    for show in shows {
        let aliases = aliases_by_show
            .remove(&show.id)
            .unwrap_or_default()
            .into_iter()
            .map(|row| row.title)
            .collect();
        let tags = tags_by_show
            .remove(&show.id)
            .unwrap_or_default()
            .into_iter()
            .map(|row| row.tag_id)
            .collect();
        let profile_links = profiles_by_show.remove(&show.id).unwrap_or_default();
        let all_files = files_by_show.remove(&show.id).unwrap_or_default();
        let selected = selected_series_link(&profile_links, &all_files, show.id, address);
        let quality_profile_id = selected.map_or(0, |link| link.quality_profile_id);
        let (show_files, show_links) = if address.named() {
            let scoped_files: Vec<episode_files::Model> = all_files
                .into_iter()
                .filter(|file| selected.is_some_and(|link| file.show_profile_id == Some(link.id)))
                .collect();
            let scoped_ids: HashSet<i32> = scoped_files.iter().map(|file| file.id).collect();
            let scoped_links = links_by_show
                .remove(&show.id)
                .unwrap_or_default()
                .into_iter()
                .filter(|link| scoped_ids.contains(&link.episode_file_id))
                .collect();
            (scoped_files, scoped_links)
        } else {
            (
                all_files,
                links_by_show.remove(&show.id).unwrap_or_default(),
            )
        };
        views.push(build_series_view(
            show,
            paths.get(&show.root_folder_id).cloned().unwrap_or_default(),
            seasons_by_show.remove(&show.id).unwrap_or_default(),
            episodes_by_show.remove(&show.id).unwrap_or_default(),
            show_files,
            show_links,
            aliases,
            tags,
            quality_profile_id,
            &now,
        ));
    }
    Ok(views)
}

/// `GET /sonarr/api/v3/series` and `GET /sonarr/api/v3/series?tvdbId={tvdbId}`
/// (`library:read`).
pub async fn list_series(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
    address: CompatAddress,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Json<Vec<SeriesResource>>, CompatError> {
    let allowed = allowed_folders_for_read(&state, &caller, Permission::LibraryRead).await?;
    let models = match query_param(&params, "tvdbId").map(str::trim) {
        Some(raw) if !raw.is_empty() => {
            let tvdb_id = raw
                .parse::<i32>()
                .map_err(|_| CompatError::validation("tvdbId", "must be an integer"))?;
            if tvdb_id <= 0 {
                return Ok(Json(Vec::new()));
            }
            db::shows::find_by_tvdb_id(&state.db, tvdb_id)
                .await
                .map_err(db_failed)?
                .into_iter()
                .collect()
        }
        _ => db::shows::list(&state.db).await.map_err(db_failed)?,
    };
    let mut models: Vec<_> = models
        .into_iter()
        .filter(|show| {
            allowed
                .as_ref()
                .is_none_or(|allowed| allowed.contains(&show.root_folder_id))
        })
        .collect();
    if address.named() {
        let ids: Vec<i32> = models.iter().map(|show| show.id).collect();
        let links = db::shows::profiles_of_shows(&state.db, &ids)
            .await
            .map_err(db_failed)?;
        let in_address: HashSet<i32> = links
            .into_iter()
            .filter(|link| address.contains(link.quality_profile_id))
            .map(|link| link.show_id)
            .collect();
        models.retain(|show| in_address.contains(&show.id));
    }
    let views = load_series_views(&state, &models, &address).await?;
    Ok(Json(views.iter().map(series_resource).collect()))
}

/// `GET /sonarr/api/v3/series/{id}` (`library:read`).
pub async fn get_series(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
    address: CompatAddress,
    Path(raw_id): Path<String>,
) -> Result<Json<SeriesResource>, CompatError> {
    let id = raw_id
        .parse::<i32>()
        .map_err(|_| CompatError::bad_request("invalid series id"))?;
    if id <= 0 {
        return Err(CompatError::not_found());
    }
    let show = db::shows::find(&state.db, id)
        .await
        .map_err(db_failed)?
        .ok_or_else(CompatError::not_found)?;
    if !show_in_address(&state, show.id, &address).await? {
        return Err(CompatError::not_found());
    }
    if !caller.has_all_libraries(Permission::LibraryRead) {
        let library_id = db::libraries::library_of_root_folder(&state.db, show.root_folder_id)
            .await
            .map_err(db_failed)?
            .ok_or_else(CompatError::not_found)?;
        if !caller.allows_in_library(Permission::LibraryRead, library_id) {
            return Err(CompatError::not_found());
        }
    }
    let views = load_series_views(&state, std::slice::from_ref(&show), &address).await?;
    let view = views.first().ok_or_else(CompatError::not_found)?;
    Ok(Json(series_resource(view)))
}

fn map_error(error: MapError) -> CompatError {
    match error {
        MapError::Missing(field) => CompatError::validation(field, format!("{field} is required")),
        MapError::Invalid(field, why) => CompatError::validation(field, why),
    }
}

fn duplicate_tvdb(tvdb_id: i32) -> CompatError {
    CompatError::validation_errors(vec![
        ValidationFailure::new("tvdbId", "A series with this TVDB ID already exists")
            .attempted_value(tvdb_id)
            .error_code("SeriesExistsValidator"),
    ])
}

fn duplicate_tmdb(tmdb_id: i32) -> CompatError {
    CompatError::validation_errors(vec![
        ValidationFailure::new("tmdbId", "A series with this TMDB ID already exists")
            .attempted_value(tmdb_id)
            .error_code("SeriesExistsValidator"),
    ])
}

fn excluded_tvdb(tvdb_id: i32) -> CompatError {
    CompatError::validation_errors(vec![
        ValidationFailure::new(
            "tvdbId",
            "A series with this TVDB ID is on the import exclusion list",
        )
        .attempted_value(tvdb_id)
        .error_code("ImportExclusionValidator"),
    ])
}

/// The library owning `root_folder_id`, or a scoped `404` when the folder is
/// unknown to the key (mirroring the Radarr compat writers).
async fn library_of_folder(
    state: &AppState,
    caller: &ApiKeyCaller,
    permission: Permission,
    root_folder_id: i32,
) -> Result<i32, CompatError> {
    let library_id = db::libraries::library_of_root_folder(&state.db, root_folder_id)
        .await
        .map_err(db_failed)?
        .ok_or_else(CompatError::not_found)?;
    if !caller.allows_in_library(permission, library_id) {
        return Err(CompatError::not_found());
    }
    Ok(library_id)
}

/// The root folder at exactly `path`, with the key's write scope enforced. An
/// unknown path is a `RootFolderValidator` validation error, as on Radarr.
async fn resolve_root_folder(
    state: &AppState,
    caller: &ApiKeyCaller,
    path: &str,
    permission: Permission,
    media_kind: &str,
) -> Result<(db::entities::root_folders::Model, i32), CompatError> {
    let folders = db::root_folders::list(&state.db).await.map_err(db_failed)?;
    let folder = folders
        .into_iter()
        .find(|folder| folder.path == path)
        .ok_or_else(|| {
            CompatError::validation_errors(vec![
                ValidationFailure::new("rootFolderPath", "Path does not exist")
                    .attempted_value(path.to_owned())
                    .error_code("RootFolderValidator"),
            ])
        })?;
    let library_id = library_of_folder(state, caller, permission, folder.id).await?;
    if folder.media_kind != media_kind {
        return Err(CompatError::validation_errors(vec![
            ValidationFailure::new(
                "rootFolderPath",
                format!("Path is not a {media_kind} root folder"),
            )
            .attempted_value(path.to_owned())
            .error_code("RootFolderValidator"),
        ]));
    }
    Ok((folder, library_id))
}

async fn series_resource_of(
    state: &AppState,
    show: &StoredShow,
    address: &CompatAddress,
) -> Result<SeriesResource, CompatError> {
    let views = load_series_views(state, std::slice::from_ref(show), address).await?;
    let view = views.into_iter().next().ok_or_else(|| {
        tracing::error!("sonarr compat series: stored show vanished from view");
        CompatError::internal()
    })?;
    Ok(series_resource(&view))
}

/// Whether the key may see `show` in `library:read` scope.
async fn series_visible(
    state: &AppState,
    caller: &ApiKeyCaller,
    show: &StoredShow,
) -> Result<bool, CompatError> {
    if caller.has_all_libraries(Permission::LibraryRead) {
        return Ok(true);
    }
    let library_id = db::libraries::library_of_root_folder(&state.db, show.root_folder_id)
        .await
        .map_err(db_failed)?;
    Ok(library_id.is_some_and(|id| caller.allows_in_library(Permission::LibraryRead, id)))
}

async fn tv_provider(
    state: &AppState,
) -> Result<Box<dyn unseenarr_core::metadata::TvMetadataProvider>, CompatError> {
    crate::tmdb::tv_client(state).await.map_err(|problem| {
        tracing::warn!(
            code = %problem.code,
            "sonarr compat series: metadata provider unavailable"
        );
        CompatError::internal()
    })
}

fn summary_view(summary: &ShowSummary) -> SeriesView {
    let non_empty = |text: &str| (!text.is_empty()).then(|| text.to_owned());
    SeriesView {
        id: 0,
        tvdb_id: summary.tvdb_id,
        tmdb_id: (summary.tmdb_id > 0).then_some(summary.tmdb_id),
        imdb_id: None,
        title: summary.title.clone(),
        original_title: non_empty(&summary.original_title),
        sort_title: unseenarr_core::naming::sort_title(&summary.title),
        year: summary.year().unwrap_or(0),
        overview: non_empty(&summary.overview),
        runtime: None,
        status: "continuing".to_owned(),
        series_type: "standard".to_owned(),
        network: None,
        poster_path: summary.poster_path.clone(),
        season_folder: true,
        root_folder_path: String::new(),
        folder_name: String::new(),
        monitored: false,
        monitor_new_items: "all".to_owned(),
        first_aired: summary.first_air_date.clone(),
        last_aired: None,
        next_airing: None,
        previous_airing: None,
        original_language: summary.original_language.clone(),
        added_at: "0001-01-01T00:00:00Z".to_owned(),
        aliases: Vec::new(),
        tags: Vec::new(),
        quality_profile_id: 0,
        seasons: Vec::new(),
    }
}

fn details_view(details: &ShowDetails, now: &str) -> SeriesView {
    let mut view = summary_view(&details.summary);
    view.tvdb_id = details.tvdb_id.or(view.tvdb_id);
    view.imdb_id.clone_from(&details.imdb_id);
    view.runtime = details
        .runtime_minutes
        .and_then(|minutes| i32::try_from(minutes).ok());
    view.status = details.show_status().to_owned();
    view.network.clone_from(&details.network);
    view.seasons = details
        .seasons
        .iter()
        .map(|season| {
            let airing = match &season.air_date {
                Some(date) => airing(std::iter::once(date.as_str()), now),
                None => Airing::default(),
            };
            let count = i32::try_from(season.episode_count).unwrap_or(i32::MAX);
            SeasonView {
                season_number: season.season_number,
                monitored: false,
                title: (!season.title.is_empty()).then(|| season.title.clone()),
                next_airing: airing.next,
                previous_airing: airing.previous,
                episode_file_count: 0,
                episode_count: count,
                total_episode_count: count,
                size_on_disk: 0,
                release_groups: Vec::new(),
            }
        })
        .collect();
    view
}

/// Provider summaries as series resources: a visible library show with the
/// same TVDB or TMDB id replaces its summary, other summaries keep `id` 0.
/// `imdb_id` fills results found by IMDb id, like the native shows lookup.
async fn summary_resources(
    state: &AppState,
    caller: &ApiKeyCaller,
    summaries: &[ShowSummary],
    imdb_id: Option<&str>,
    address: &CompatAddress,
) -> Result<Vec<SeriesResource>, CompatError> {
    let mut out = Vec::with_capacity(summaries.len());
    for summary in summaries {
        let stored = match summary.tvdb_id {
            Some(tvdb_id) => db::shows::find_by_tvdb_id(&state.db, tvdb_id)
                .await
                .map_err(db_failed)?,
            None => None,
        };
        let stored = match stored {
            Some(show) => Some(show),
            None if summary.tmdb_id > 0 => db::shows::find_by_tmdb_id(&state.db, summary.tmdb_id)
                .await
                .map_err(db_failed)?,
            None => None,
        };
        match stored {
            Some(show)
                if series_visible(state, caller, &show).await?
                    && (!address.named() || show_in_address(state, show.id, address).await?) =>
            {
                out.push(series_resource_of(state, &show, address).await?);
            }
            _ => {
                let mut view = summary_view(summary);
                view.imdb_id = imdb_id.map(str::to_owned);
                out.push(series_resource(&view));
            }
        }
    }
    Ok(out)
}

/// `GET /sonarr/api/v3/series/lookup?term={text|tvdb:{id}|tmdb:{id}|imdb:{id}}`
/// (`library:read`).
///
/// Same term kinds as the native `GET /api/v1/shows/lookup`, over the same
/// ordered `tv_client` providers, so Seerr's `tvdb:` existence check and
/// title searches resolve before every add. A series already in the
/// (visible) library is returned as its library resource; other results
/// come from the metadata providers with `id` 0, which Seerr reads as "not
/// in the library".
pub async fn lookup_series(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
    address: CompatAddress,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Json<Vec<SeriesResource>>, CompatError> {
    let raw_term = query_param(&params, "term").unwrap_or_default();
    let term =
        parse_term(raw_term).map_err(|error| CompatError::validation("term", error.to_string()))?;
    match term {
        LookupTerm::Tvdb(tvdb_id) => {
            if let Some(show) = db::shows::find_by_tvdb_id(&state.db, tvdb_id)
                .await
                .map_err(db_failed)?
                && series_visible(&state, &caller, &show).await?
                && show_in_address(&state, show.id, &address).await?
            {
                return Ok(Json(vec![
                    series_resource_of(&state, &show, &address).await?,
                ]));
            }
            let provider = tv_provider(&state).await?;
            let now = db::now();
            match provider.show_details_by_tvdb_id(tvdb_id).await {
                Ok(details) => Ok(Json(vec![series_resource(&details_view(&details, &now))])),
                Err(MetadataError::NotFound) => Ok(Json(Vec::new())),
                Err(error) => {
                    tracing::warn!(%error, tvdb_id, "sonarr compat lookup: provider failed");
                    Err(CompatError::internal())
                }
            }
        }
        LookupTerm::Tmdb(tmdb_id) => {
            if let Some(show) = db::shows::find_by_tmdb_id(&state.db, tmdb_id)
                .await
                .map_err(db_failed)?
                && series_visible(&state, &caller, &show).await?
                && show_in_address(&state, show.id, &address).await?
            {
                return Ok(Json(vec![
                    series_resource_of(&state, &show, &address).await?,
                ]));
            }
            let provider = tv_provider(&state).await?;
            let now = db::now();
            match provider.show_details(tmdb_id).await {
                Ok(details) => Ok(Json(vec![series_resource(&details_view(&details, &now))])),
                Err(MetadataError::NotFound) => Ok(Json(Vec::new())),
                Err(error) => {
                    tracing::warn!(%error, tmdb_id, "sonarr compat lookup: provider failed");
                    Err(CompatError::internal())
                }
            }
        }
        LookupTerm::Text(text) => {
            let provider = tv_provider(&state).await?;
            match provider.search_shows(&text).await {
                Ok(summaries) => Ok(Json(
                    summary_resources(&state, &caller, &summaries, None, &address).await?,
                )),
                Err(MetadataError::NotFound) => Ok(Json(Vec::new())),
                Err(error) => {
                    tracing::warn!(%error, "sonarr compat lookup: provider failed");
                    Err(CompatError::internal())
                }
            }
        }
        LookupTerm::Imdb(imdb_id) => {
            let provider = tv_provider(&state).await?;
            match provider.find_shows_by_imdb_id(&imdb_id).await {
                Ok(summaries) => Ok(Json(
                    summary_resources(&state, &caller, &summaries, Some(&imdb_id), &address)
                        .await?,
                )),
                Err(MetadataError::NotFound) => Ok(Json(Vec::new())),
                Err(error) => {
                    tracing::warn!(%error, "sonarr compat lookup: provider failed");
                    Err(CompatError::internal())
                }
            }
        }
    }
}

/// `POST /sonarr/api/v3/series` (`library:add`).
///
/// Seerr sends the TVDB id (no TMDB id), a quality profile id, a root folder
/// path, the season list and `addOptions`. The series type and season
/// folder flag are stored on the new show. `qualityProfileId` must name an
/// existing show quality profile; any other id returns a validation error.
/// Unless `addOptions.monitor` is sent, the season list decides which
/// seasons and episodes start out monitored.
pub async fn create_series(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
    address: CompatAddress,
    ip: ClientIp,
    body: Result<CompatJson<SeriesRequest>, CompatError>,
) -> Result<(StatusCode, Json<SeriesResource>), CompatError> {
    let CompatJson(request) = body?;
    let add = request.into_add().map_err(map_error)?;
    let (folder, library_id) = resolve_root_folder(
        &state,
        &caller,
        &add.root_folder_path,
        Permission::LibraryAdd,
        db::profiles::SHOW,
    )
    .await?;
    check_profile_compat(&state, &address, add.quality_profile_id).await?;
    let existing_tvdb = db::shows::find_by_tvdb_id(&state.db, add.tvdb_id)
        .await
        .map_err(db_failed)?;
    let existing_tmdb = if existing_tvdb.is_none() {
        match add.tmdb_id {
            Some(tmdb_id) => db::shows::find_by_tmdb_id(&state.db, tmdb_id)
                .await
                .map_err(db_failed)?,
            None => None,
        }
    } else {
        None
    };
    if let Some(existing) = existing_tvdb.as_ref().or(existing_tmdb.as_ref()) {
        let duplicate = if existing_tvdb.is_some() {
            duplicate_tvdb(add.tvdb_id)
        } else {
            duplicate_tmdb(add.tmdb_id.unwrap_or(add.tvdb_id))
        };
        if !address.named() || show_in_address(&state, existing.id, &address).await? {
            return Err(duplicate);
        }
        // A named address sees the show as missing when it has none of the
        // address's profiles: attach the requested profile instead of
        // refusing the add as a duplicate.
        let existing_library = library_of_folder(
            &state,
            &caller,
            Permission::LibraryAdd,
            existing.root_folder_id,
        )
        .await?;
        let season_flags: Vec<(i32, bool)> = if add.monitor.is_none() && !add.seasons.is_empty() {
            let stored_seasons = db::shows::seasons_of(&state.db, existing.id)
                .await
                .map_err(db_failed)?;
            let known: BTreeSet<i32> = stored_seasons
                .iter()
                .map(|season| season.season_number)
                .collect();
            if add
                .seasons
                .iter()
                .any(|season| !known.contains(&season.season_number))
            {
                return Err(CompatError::validation(
                    "seasons",
                    "must be season numbers of the series",
                ));
            }
            add.seasons
                .iter()
                .map(|season| (season.season_number, season.monitored))
                .collect()
        } else {
            Vec::new()
        };
        db::shows::add_profile(&state.db, existing.id, add.quality_profile_id)
            .await
            .map_err(|error| match error {
                db::shows::ShowError::NotFound => CompatError::not_found(),
                db::shows::ShowError::ProfileTaken => {
                    CompatError::validation("qualityProfileId", "is already attached to the series")
                }
                db::shows::ShowError::UnknownReference => {
                    CompatError::validation("qualityProfileId", "must be an existing show profile")
                }
                db::shows::ShowError::Db(error) => db_failed(error),
                other => {
                    tracing::error!(?other, "sonarr compat series add: attach failed");
                    CompatError::internal()
                }
            })?;
        let mut merged_tags = db::shows::tag_ids_of(&state.db, existing.id)
            .await
            .map_err(db_failed)?;
        for tag_id in &add.tags {
            if !merged_tags.contains(tag_id) {
                merged_tags.push(*tag_id);
            }
        }
        let updated = db::shows::update_with_seasons(
            &state.db,
            existing.id,
            db::shows::Patch {
                monitored: Some(add.monitored),
                series_type: Some(add.series_type.wire().to_owned()),
                season_folder: Some(add.season_folder),
                monitor_new_items: Some(add.monitor_new_items.wire().to_owned()),
                tags: Some(merged_tags),
                primary_profile_id: None,
            },
            &season_flags,
        )
        .await
        .map_err(|error| match error {
            db::shows::ShowError::NotFound if !season_flags.is_empty() => {
                CompatError::validation("seasons", "must be season numbers of the series")
            }
            db::shows::ShowError::NotFound => CompatError::not_found(),
            db::shows::ShowError::UnknownReference => {
                CompatError::validation("tags", "must be ids of existing tags")
            }
            db::shows::ShowError::Db(error) => db_failed(error),
            other => {
                tracing::error!(?other, "sonarr compat series add: update failed");
                CompatError::internal()
            }
        })?;
        let actor = Actor::of(&state, &caller).await;
        let event = Event::new("show.profile_added")
            .target("show", existing.id)
            .data(json!({ "qualityProfileId": add.quality_profile_id }));
        record(&state, &actor, &ip, event).await;
        state.publish_show_changed_in_library(existing.id, existing_library);
        if (add.search_for_missing_episodes || add.search_for_cutoff_unmet_episodes)
            && updated.monitored
        {
            spawn_show_search_on_add(
                &state,
                &caller,
                &updated,
                existing_library,
                address.named().then(|| address.profile_ids.clone()),
            );
        }
        return Ok((
            StatusCode::CREATED,
            Json(series_resource_of(&state, &updated, &address).await?),
        ));
    }
    if db::import_exclusions::is_show_excluded(&state.db, add.tmdb_id, Some(add.tvdb_id))
        .await
        .map_err(db_failed)?
    {
        return Err(excluded_tvdb(add.tvdb_id));
    }

    let provider = tv_provider(&state).await?;
    let metadata = match db::shows::Metadata::fetch_by_tvdb_id(provider.as_ref(), add.tvdb_id).await
    {
        Ok(metadata) => metadata,
        Err(db::shows::ShowError::NoYear) => {
            return Err(CompatError::validation(
                "tvdbId",
                "has no first air date on TVDB yet, so no year",
            ));
        }
        Err(db::shows::ShowError::Provider(MetadataError::NotFound)) => {
            return Err(CompatError::validation("tvdbId", "is not a show on TVDB"));
        }
        Err(db::shows::ShowError::TvdbTaken) => return Err(duplicate_tvdb(add.tvdb_id)),
        Err(db::shows::ShowError::TmdbTaken) => {
            return Err(duplicate_tmdb(add.tmdb_id.unwrap_or(add.tvdb_id)));
        }
        Err(error @ db::shows::ShowError::Provider(_)) => {
            tracing::warn!(
                ?error,
                tvdb_id = add.tvdb_id,
                "sonarr compat series add: provider failed"
            );
            return Err(CompatError::internal());
        }
        Err(error) => {
            tracing::error!(
                ?error,
                tvdb_id = add.tvdb_id,
                "sonarr compat series add: fetch failed"
            );
            return Err(CompatError::internal());
        }
    };
    let fetched_tmdb_id = metadata.tmdb_id;
    let fetched_tvdb_id = metadata.tvdb_id.unwrap_or(add.tvdb_id);

    // An explicit season list (Seerr always sends one) wins over the default
    // monitoring rule; an explicit `addOptions.monitor` wins over the list.
    let apply_seasons = add.monitor.is_none() && !add.seasons.is_empty();
    if apply_seasons {
        let known: BTreeSet<i32> = metadata
            .seasons
            .iter()
            .map(|season| season.season_number)
            .collect();
        if add
            .seasons
            .iter()
            .any(|season| !known.contains(&season.season_number))
        {
            return Err(CompatError::validation(
                "seasons",
                "must be season numbers of the series",
            ));
        }
    }
    let monitor_option = match add.monitor {
        Some(monitor) => monitor.as_str().to_owned(),
        None if apply_seasons => "none".to_owned(),
        None => "all".to_owned(),
    };
    let series_facts = unseenarr_core::naming::SeriesFacts {
        title: metadata.title.clone(),
        imdb_id: metadata.imdb_id.clone(),
        tvdb_id: metadata.tvdb_id.unwrap_or(0),
        tmdb_id: metadata.tmdb_id,
        year: metadata.year,
    };
    let folder_name = crate::naming_settings::show_folder(&state, &series_facts)
        .await
        .map_err(|problem| {
            tracing::error!(?problem, "sonarr compat series add: naming settings");
            CompatError::internal()
        })?;
    // The season overrides ride in the create transaction: the show, its
    // seasons and its episodes are stored together or not at all.
    let season_flags: Vec<(i32, bool)> = if apply_seasons {
        add.seasons
            .iter()
            .map(|season| (season.season_number, season.monitored))
            .collect()
    } else {
        Vec::new()
    };
    // The fetch by TVDB id can be answered by TMDB when no TVDB key is
    // set; record the provider the fetched episodes came from, as a
    // refresh asks the numbering provider only.
    let metadata_provider = metadata.numbering_provider("tvdb").to_owned();
    let created = {
        let _folder_guard = state.grabs.acquire_folder(folder.id, &folder_name).await;
        db::shows::create_with_season_flags(
            &state.db,
            db::shows::NewShow {
                metadata,
                metadata_provider,
                root_folder_id: folder.id,
                folder_name,
                season_folder: add.season_folder,
                series_type: add.series_type.wire().to_owned(),
                monitored: add.monitored,
                monitor_new_items: add.monitor_new_items.wire().to_owned(),
                monitor_option,
                quality_profile_ids: vec![add.quality_profile_id],
                tag_ids: add.tags.clone(),
            },
            &season_flags,
        )
        .await
        .map_err(|error| match error {
            db::shows::ShowError::TvdbTaken => duplicate_tvdb(fetched_tvdb_id),
            db::shows::ShowError::TmdbTaken => duplicate_tmdb(fetched_tmdb_id),
            db::shows::ShowError::Excluded => excluded_tvdb(fetched_tvdb_id),
            db::shows::ShowError::FolderTaken => CompatError::validation(
                "folderName",
                "Another show or movie in this root folder has the same folder name or a nested folder",
            ),
            db::shows::ShowError::UnknownReference => {
                CompatError::validation("tags", "must be ids of existing tags")
            }
            db::shows::ShowError::Db(error) => db_failed(error),
            other => {
                tracing::error!(?other, "sonarr compat series add: unexpected create error");
                CompatError::internal()
            }
        })?
    };

    let event = Event::new("show.created").target("show", created.id).data(
        json!({ "title": created.title, "tmdbId": created.tmdb_id, "tvdbId": created.tvdb_id }),
    );
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    state.publish_show_changed_in_library(created.id, library_id);
    if (add.search_for_missing_episodes || add.search_for_cutoff_unmet_episodes)
        && created.monitored
    {
        spawn_show_search_on_add(
            &state,
            &caller,
            &created,
            library_id,
            address.named().then(|| address.profile_ids.clone()),
        );
    }

    Ok((
        StatusCode::CREATED,
        Json(series_resource_of(&state, &created, &address).await?),
    ))
}

/// Starts the search-on-add task for a newly added or newly attached show
/// profile, limited to the named address's profiles when there is one.
fn spawn_show_search_on_add(
    state: &AppState,
    caller: &ApiKeyCaller,
    show: &StoredShow,
    library_id: i32,
    allowed_quality_profiles: Option<Vec<i32>>,
) {
    if !caller.allows_in_library(Permission::SearchRun, library_id) {
        tracing::warn!(
            show_id = show.id,
            "sonarr compat series add: search skipped, key lacks `search:run` in the show's library"
        );
        return;
    }
    let state = state.clone();
    let show = show.clone();
    let search_actor = crate::events::actor_of(caller);
    let shutdown = state.shutdown.clone();
    tokio::spawn(async move {
        if shutdown.is_cancelled() {
            tracing::info!(
                show_id = show.id,
                "sonarr compat search on add skipped because shutdown has begun"
            );
            return;
        }
        tokio::select! {
            biased;
            _ = shutdown.cancelled() => {
                tracing::info!(
                    show_id = show.id,
                    "sonarr compat search on add interrupted by shutdown"
                );
            }
            () = async {
                if crate::automation::paused(&state).await {
                    tracing::info!(
                        show_id = show.id,
                        "sonarr compat search on add skipped because automation is paused"
                    );
                    return;
                }
                crate::missing_search::search_show_missing_for_profiles(
                    &state,
                    &show,
                    usize::MAX,
                    0,
                    false,
                    &search_actor,
                    allowed_quality_profiles.as_deref(),
                )
                .await;
            } => {}
        }
    });
}

/// `PUT /sonarr/api/v3/series` (`library:edit`).
///
/// The body carries the whole series resource. Applied here: `monitored`,
/// `monitorNewItems`, `seriesType`, `seasonFolder` and the season list
/// (each season flag cascades to its episodes). `qualityProfileId` and
/// `tags` are accepted and ignored (see the module note).
pub async fn update_series(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
    address: CompatAddress,
    ip: ClientIp,
    body: Result<CompatJson<SeriesRequest>, CompatError>,
) -> Result<Json<SeriesResource>, CompatError> {
    let CompatJson(request) = body?;
    let update = request.into_update().map_err(map_error)?;
    let show = db::shows::find(&state.db, update.id)
        .await
        .map_err(db_failed)?
        .ok_or_else(CompatError::not_found)?;
    if !show_in_address(&state, show.id, &address).await? {
        return Err(CompatError::not_found());
    }
    let library_id = library_of_folder(
        &state,
        &caller,
        Permission::LibraryEdit,
        show.root_folder_id,
    )
    .await?;
    // Validate the season list before any write, so a bad season changes
    // nothing.
    if let Some(seasons) = &update.seasons {
        let stored = db::shows::seasons_of(&state.db, update.id)
            .await
            .map_err(db_failed)?;
        let known: BTreeSet<i32> = stored.iter().map(|season| season.season_number).collect();
        if seasons
            .iter()
            .any(|season| !known.contains(&season.season_number))
        {
            return Err(CompatError::validation(
                "seasons",
                "must be season numbers of the series",
            ));
        }
    }
    let before_monitored = show.monitored;
    let before_series_type = show.series_type.clone();
    let before_monitor_new_items = show.monitor_new_items.clone();
    // Show patch and season flags share one transaction: a failure midway
    // (for example a season deleted since the check above) rolls both
    // back, leaving the stored series unchanged.
    let has_seasons = update.seasons.is_some();
    let season_flags: Vec<(i32, bool)> = update
        .seasons
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .map(|season| (season.season_number, season.monitored))
        .collect();
    let updated = db::shows::update_with_seasons(
        &state.db,
        update.id,
        db::shows::Patch {
            monitored: update.monitored,
            series_type: update.series_type.map(|value| value.wire().to_owned()),
            season_folder: update.season_folder,
            monitor_new_items: update
                .monitor_new_items
                .map(|value| value.wire().to_owned()),
            // Tags on an update keep the accepted-and-ignored behaviour the
            // compat contract has always had; the add path honours them.
            tags: None,
            primary_profile_id: None,
        },
        &season_flags,
    )
    .await
    .map_err(|error| match error {
        db::shows::ShowError::NotFound if has_seasons => {
            CompatError::validation("seasons", "must be season numbers of the series")
        }
        db::shows::ShowError::NotFound => CompatError::not_found(),
        db::shows::ShowError::UnknownReference => {
            CompatError::validation("tags", "must be ids of existing tags")
        }
        db::shows::ShowError::Db(error) => db_failed(error),
        other => {
            tracing::error!(
                ?other,
                "sonarr compat series update: unexpected update error"
            );
            CompatError::internal()
        }
    })?;
    let event = Event::new("show.updated").target("show", update.id).data(
        Changes::new()
            .field("monitored", before_monitored, updated.monitored)
            .field(
                "monitorNewItems",
                &before_monitor_new_items,
                &updated.monitor_new_items,
            )
            .field("seriesType", &before_series_type, &updated.series_type)
            .into_data(),
    );
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    state.publish_show_changed_in_library(update.id, library_id);

    Ok(Json(series_resource_of(&state, &updated, &address).await?))
}

/// `PUT /sonarr/api/v3/series/editor` (`library:edit`): the bulk form of
/// [`update_series`]. `qualityProfileId` makes the profile the primary one
/// of every series, attaching it first when a series does not have it yet
/// (an attach needs `library:add` in the series' library, as in the native
/// profile routes). `tags` follows `applyTags` (`add`, `remove` or
/// `replace`, default `replace`) instead of the single update's
/// accepted-and-ignored tags. `seriesType` and `seasonFolder` are set on
/// every series, as on `PUT /series`. `rootFolderPath`, `language`,
/// `moveFiles`, `deleteFiles` and `addImportListExclusion`
/// are accepted and ignored; the root folder is set
/// at add time (docs/14). Every id must name a series in scope; one
/// missing or out-of-scope id refuses the whole request and changes
/// nothing.
pub async fn bulk_update_series(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
    address: CompatAddress,
    ip: ClientIp,
    body: Result<CompatJson<SeriesEditorRequest>, CompatError>,
) -> Result<Json<Vec<SeriesResource>>, CompatError> {
    let CompatJson(request) = body?;
    let update = request.into_editor().map_err(map_error)?;
    let mut ids: Vec<i32> = Vec::new();
    for id in &update.series_ids {
        if !ids.contains(id) {
            ids.push(*id);
        }
    }
    let mut tag_ids: Vec<i32> = update.tags.clone().unwrap_or_default();
    tag_ids.extend(update.add_tags.iter().copied());
    tag_ids.extend(update.remove_tags.iter().copied());
    for tag_id in &tag_ids {
        if db::tags::find(&state.db, *tag_id)
            .await
            .map_err(db_failed)?
            .is_none()
        {
            return Err(CompatError::validation(
                "tags",
                "must be ids of existing tags",
            ));
        }
    }
    if let Some(profile_id) = update.quality_profile_id {
        check_profile_compat(&state, &address, profile_id).await?;
    }
    let mut shows: Vec<StoredShow> = Vec::with_capacity(ids.len());
    for &id in &ids {
        shows.push(
            db::shows::find(&state.db, id)
                .await
                .map_err(db_failed)?
                .ok_or_else(CompatError::not_found)?,
        );
    }
    let mut library_ids: Vec<i32> = Vec::with_capacity(shows.len());
    struct SeriesBefore {
        monitored: bool,
        series_type: String,
        monitor_new_items: String,
        tags: Vec<i32>,
        quality_profile_id: Option<i32>,
        profile_ids: Vec<i32>,
    }
    let mut before: Vec<SeriesBefore> = Vec::with_capacity(shows.len());
    for show in &shows {
        let library_id = library_of_folder(
            &state,
            &caller,
            Permission::LibraryEdit,
            show.root_folder_id,
        )
        .await?;
        let links = db::shows::profiles_of(&state.db, show.id)
            .await
            .map_err(db_failed)?;
        if !series_in_address(&links, &address) {
            return Err(CompatError::not_found());
        }
        if let Some(profile_id) = update.quality_profile_id
            && !links
                .iter()
                .any(|link| link.quality_profile_id == profile_id)
            && !caller.allows_in_library(Permission::LibraryAdd, library_id)
        {
            return Err(CompatError::not_found());
        }
        let primary_quality = db::shows::primary_profile(&state.db, show.id)
            .await
            .map_err(db_failed)?
            .map(|link| link.quality_profile_id);
        before.push(SeriesBefore {
            monitored: show.monitored,
            series_type: show.series_type.clone(),
            monitor_new_items: show.monitor_new_items.clone(),
            tags: db::shows::tag_ids_of(&state.db, show.id)
                .await
                .map_err(db_failed)?,
            quality_profile_id: primary_quality,
            profile_ids: links.iter().map(|link| link.quality_profile_id).collect(),
        });
        library_ids.push(library_id);
    }
    let updated = db::shows::bulk_update(
        &state.db,
        &ids,
        &db::shows::BulkPatch {
            monitored: update.monitored,
            series_type: update.series_type.map(|value| value.wire().to_owned()),
            season_folder: update.season_folder,
            monitor_new_items: update
                .monitor_new_items
                .map(|value| value.wire().to_owned()),
            tags: update.tags.clone(),
            add_tags: update.add_tags.clone(),
            remove_tags: update.remove_tags.clone(),
            quality_profile_id: update.quality_profile_id,
        },
        &[],
    )
    .await
    .map_err(|error| match error {
        db::shows::ShowError::NotFound => CompatError::not_found(),
        db::shows::ShowError::Db(error) => db_failed(error),
        other => {
            tracing::error!(
                ?other,
                "sonarr compat series editor: unexpected bulk update error"
            );
            CompatError::internal()
        }
    })?;
    let actor = Actor::of(&state, &caller).await;
    for (index, show) in updated.iter().enumerate() {
        let before = &before[index];
        let (before_monitored, before_new_items, before_tags, before_quality, before_profiles) = (
            before.monitored,
            &before.monitor_new_items,
            &before.tags,
            before.quality_profile_id,
            &before.profile_ids,
        );
        let after_tags = db::shows::tag_ids_of(&state.db, show.id)
            .await
            .map_err(db_failed)?;
        let after_quality = db::shows::primary_profile(&state.db, show.id)
            .await
            .map_err(db_failed)?
            .map(|link| link.quality_profile_id);
        let event = Event::new("show.updated").target("show", show.id).data(
            Changes::new()
                .field("monitored", before_monitored, show.monitored)
                .field("monitorNewItems", before_new_items, &show.monitor_new_items)
                .field("tags", before_tags, &after_tags)
                .field("qualityProfileId", before_quality, after_quality)
                .field("seriesType", &before.series_type, &show.series_type)
                .into_data(),
        );
        record(&state, &actor, &ip, event).await;
        if let Some(profile_id) = update.quality_profile_id
            && !before_profiles.contains(&profile_id)
        {
            let event = Event::new("show.profile_added")
                .target("show", show.id)
                .data(json!({ "qualityProfileId": profile_id }));
            record(&state, &actor, &ip, event).await;
        }
        state.publish_show_changed_in_library(show.id, library_ids[index]);
    }
    let mut resources = Vec::with_capacity(updated.len());
    for show in &updated {
        resources.push(series_resource_of(&state, show, &address).await?);
    }
    Ok(Json(resources))
}

/// `POST /sonarr/api/v3/seasonpass` (`library:edit`): sets the monitored
/// flag of each listed series and of each listed season (cascading to its
/// episodes). `monitoringOptions` is accepted and ignored: Unseenarr has
/// no episode-level monitoring rule to apply from it (docs/14). Every
/// series must be in scope and own every listed season; validation runs
/// before any write and the change is one transaction, so a bad entry
/// or a failed write changes nothing.
pub async fn season_pass(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
    address: CompatAddress,
    ip: ClientIp,
    body: Result<CompatJson<SeasonPassRequest>, CompatError>,
) -> Result<Json<Vec<SeriesResource>>, CompatError> {
    let CompatJson(request) = body?;
    let mut entries = request.into_season_pass().map_err(map_error)?;
    // A repeated series id keeps its last entry.
    let mut deduped: Vec<arr_compat::sonarr::map::SeasonPassSeries> = Vec::new();
    for entry in entries.drain(..) {
        if let Some(slot) = deduped.iter_mut().find(|slot| slot.id == entry.id) {
            *slot = entry;
        } else {
            deduped.push(entry);
        }
    }
    let mut library_ids: Vec<i32> = Vec::with_capacity(deduped.len());
    for entry in &deduped {
        let show = db::shows::find(&state.db, entry.id)
            .await
            .map_err(db_failed)?
            .ok_or_else(CompatError::not_found)?;
        if !show_in_address(&state, show.id, &address).await? {
            return Err(CompatError::not_found());
        }
        library_ids.push(
            library_of_folder(
                &state,
                &caller,
                Permission::LibraryEdit,
                show.root_folder_id,
            )
            .await?,
        );
        if !entry.seasons.is_empty() {
            let stored = db::shows::seasons_of(&state.db, entry.id)
                .await
                .map_err(db_failed)?;
            let known: BTreeSet<i32> = stored.iter().map(|season| season.season_number).collect();
            if entry
                .seasons
                .iter()
                .any(|season| !known.contains(&season.season_number))
            {
                return Err(CompatError::validation(
                    "seasons",
                    "must be season numbers of the series",
                ));
            }
        }
    }
    let patches: Vec<db::shows::SeasonPassPatch> = deduped
        .iter()
        .map(|entry| db::shows::SeasonPassPatch {
            id: entry.id,
            patch: db::shows::Patch {
                monitored: entry.monitored,
                ..db::shows::Patch::default()
            },
            seasons: entry
                .seasons
                .iter()
                .map(|season| (season.season_number, season.monitored))
                .collect(),
        })
        .collect();
    let updated = db::shows::bulk_update_with_seasons(&state.db, &patches)
        .await
        .map_err(|error| match error {
            db::shows::ShowError::NotFound => {
                CompatError::validation("seasons", "must be season numbers of the series")
            }
            db::shows::ShowError::Db(error) => db_failed(error),
            other => {
                tracing::error!(?other, "sonarr compat seasonpass: unexpected update error");
                CompatError::internal()
            }
        })?;
    let actor = Actor::of(&state, &caller).await;
    let mut resources = Vec::with_capacity(deduped.len());
    for (index, entry) in deduped.iter().enumerate() {
        let updated = &updated[index];
        let mut data = serde_json::Map::new();
        if let Some(monitored) = entry.monitored {
            data.insert("monitored".into(), json!(monitored));
        }
        if !entry.seasons.is_empty() {
            data.insert(
                "seasons".into(),
                json!(
                    entry
                        .seasons
                        .iter()
                        .map(|season| json!({
                            "seasonNumber": season.season_number,
                            "monitored": season.monitored,
                        }))
                        .collect::<Vec<_>>()
                ),
            );
        }
        let event = Event::new("show.updated")
            .target("show", entry.id)
            .data(serde_json::Value::Object(data));
        record(&state, &actor, &ip, event).await;
        state.publish_show_changed_in_library(entry.id, library_ids[index]);
        resources.push(series_resource_of(&state, updated, &address).await?);
    }
    Ok(Json(resources))
}

#[derive(Debug, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct DeleteSeriesQuery {
    delete_files: Option<bool>,
    add_import_exclusion: Option<bool>,
}

/// Discards a deleted series' folder unless another show in the same root
/// folder references it. The folder lock is shared with show adds, and the
/// folder is checked again under that lock after the library row is gone,
/// so an add that lands in between keeps the folder.
async fn discard_series_folder(
    state: &AppState,
    series_id: i32,
    root_folder_id: i32,
    folder_name: &str,
    root: &str,
    dir: std::path::PathBuf,
) {
    let _folder_guard = state
        .grabs
        .acquire_folder(root_folder_id, folder_name)
        .await;
    let path = dir.display().to_string();
    let still_shared =
        match db::shows::folder_holds_other(&state.db, root_folder_id, folder_name, None).await {
            Ok(shared) => shared,
            Err(error) => {
                tracing::error!(
                    series_id,
                    %error,
                    "sonarr compat series delete: folder shared check failed; keeping folder"
                );
                true
            }
        };
    if still_shared {
        tracing::info!(
            series_id,
            folder = folder_name,
            "sonarr compat series delete: folder is shared with another show; keeping it"
        );
    } else if let Err(problem) =
        crate::recycle_bin::discard_in_root(state, root, dir, folder_name).await
    {
        tracing::error!(
            series_id,
            path,
            code = %problem.code,
            detail = ?problem.detail,
            "sonarr compat series delete: series deleted, folder left behind"
        );
    }
}

/// `DELETE /sonarr/api/v3/series/{id}` (`library:delete`).
/// With `addImportExclusion=true` the show joins the import exclusion list
/// once its library record is gone, so no add path re-adds it. With
/// `deleteFiles=true` the library record goes first and
/// the folder is discarded after it (mirroring the Radarr compat delete):
/// a failed discard leaves an orphan folder on disk, logged with its path,
/// and the removal still reports success — an orphan folder is recoverable,
/// a library entry pointing at deleted files is not. A folder that another
/// show in the same root folder still references is kept on disk. Only this
/// compat handler discards in that order; the native shows delete is
/// unchanged.
pub async fn delete_series(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
    address: CompatAddress,
    ip: ClientIp,
    Path(raw_id): Path<String>,
    Query(params): Query<DeleteSeriesQuery>,
) -> Result<StatusCode, CompatError> {
    let id = raw_id
        .parse::<i32>()
        .map_err(|_| CompatError::bad_request("invalid series id"))?;
    if id <= 0 {
        return Err(CompatError::not_found());
    }
    let show = db::shows::find(&state.db, id)
        .await
        .map_err(db_failed)?
        .ok_or_else(CompatError::not_found)?;
    let links = db::shows::profiles_of(&state.db, id)
        .await
        .map_err(db_failed)?;
    if address.named() && !series_in_address(&links, &address) {
        return Err(CompatError::not_found());
    }
    let library_id = library_of_folder(
        &state,
        &caller,
        Permission::LibraryDelete,
        show.root_folder_id,
    )
    .await?;
    let _title_guard = state
        .grabs
        .acquire(&crate::grab::show_title_lock_key(id))
        .await;
    let add_import_exclusion = params.add_import_exclusion.unwrap_or(false);
    let delete_files = params.delete_files.unwrap_or(false);
    let address_links: Vec<_> = links
        .iter()
        .filter(|link| address.contains(link.quality_profile_id))
        .collect();
    if address.named() && address_links.len() < links.len() {
        let mut active = Vec::new();
        for link in &address_links {
            active.extend(
                db::downloads::list_active_for_show_profile(&state.db, link.id)
                    .await
                    .map_err(db_failed)?,
            );
        }
        if !active.is_empty() {
            return Err(CompatError::conflict(
                crate::downloads::active_downloads_detail("show", &active),
            ));
        }
        if delete_files {
            let files = db::shows::files_of(&state.db, id)
                .await
                .map_err(db_failed)?;
            let profiles_by_link: HashMap<i32, i32> = address_links
                .iter()
                .map(|link| (link.id, link.quality_profile_id))
                .collect();
            for file in &files {
                let Some(link_id) = file.show_profile_id else {
                    continue;
                };
                let Some(quality_profile_id) = profiles_by_link.get(&link_id).copied() else {
                    continue;
                };
                crate::shows::delete_episode_file_now(
                    &state,
                    &caller,
                    &show,
                    file,
                    Some(quality_profile_id),
                )
                .await
                .map_err(|problem| {
                    tracing::error!(
                        show_id = id,
                        code = %problem.code,
                        detail = ?problem.detail,
                        "sonarr compat series delete: could not delete a profile file"
                    );
                    CompatError::internal()
                })?;
            }
        }
        let link_ids: Vec<i32> = address_links.iter().map(|link| link.id).collect();
        db::shows::detach_profiles(&state.db, id, &link_ids, &[])
            .await
            .map_err(|error| match error {
                db::shows::ShowError::NotFound => CompatError::not_found(),
                db::shows::ShowError::Db(error) => db_failed(error),
                other => {
                    tracing::error!(?other, "sonarr compat series delete: detach failed");
                    CompatError::internal()
                }
            })?;
        let actor = Actor::of(&state, &caller).await;
        for link in &address_links {
            let event = Event::new("show.profile_removed")
                .target("show", id)
                .data(json!({ "showProfileId": link.id }));
            record(&state, &actor, &ip, event).await;
        }
        state.publish_show_changed_in_library(id, library_id);
        return Ok(StatusCode::NO_CONTENT);
    }
    let active = db::downloads::list_active_for_show(&state.db, id)
        .await
        .map_err(db_failed)?;
    if !active.is_empty() {
        return Err(CompatError::conflict(
            crate::downloads::active_downloads_detail("show", &active),
        ));
    }
    let shared = if delete_files {
        db::shows::folder_holds_other(&state.db, show.root_folder_id, &show.folder_name, Some(id))
            .await
            .map_err(db_failed)?
    } else {
        false
    };
    // Resolve the folder before any change, so a bad path changes nothing.
    let target = if delete_files && !shared {
        let root = db::root_folders::find(&state.db, show.root_folder_id)
            .await
            .map_err(db_failed)?
            .ok_or_else(|| {
                tracing::error!("sonarr compat series delete: show without root folder");
                CompatError::internal()
            })?
            .path;
        let dir = crate::movies::movie_dir(&root, &show.folder_name).ok_or_else(|| {
            tracing::error!("sonarr compat series delete: unsafe folder name");
            CompatError::internal()
        })?;
        if crate::movies::folder_parent_has_symlink(&root, &show.folder_name) {
            tracing::error!(
                series_id = id,
                folder = %show.folder_name,
                "sonarr compat series delete: folder passes through a symlinked folder"
            );
            return Err(CompatError::internal());
        }
        crate::recycle_bin::check_root_for_source(&root, &dir)
            .await
            .map_err(|error| {
                tracing::error!(
                    root = %root,
                    %error,
                    "sonarr compat series delete: root folder is not available"
                );
                CompatError::internal_message(crate::recycle_bin::root_unavailable_detail(error))
            })?;
        Some((root, dir))
    } else {
        None
    };
    // The library record goes first: if discarding the folder afterwards
    // fails, only an orphan folder is left behind (logged with its path),
    // while the series is gone either way.
    let txn = db::begin_immediate(&state.db).await.map_err(db_failed)?;
    let deleted: Result<(), CompatError> = async {
        let active = db::downloads::list_active_for_show(&txn, id)
            .await
            .map_err(db_failed)?;
        if !active.is_empty() {
            return Err(CompatError::conflict(
                crate::downloads::active_downloads_detail("show", &active),
            ));
        }
        db::shows::delete(&txn, id)
            .await
            .map_err(|error| match error {
                db::shows::ShowError::NotFound => CompatError::not_found(),
                db::shows::ShowError::Db(error) => db_failed(error),
                other => {
                    tracing::error!(
                        ?other,
                        "sonarr compat series delete: unexpected delete error"
                    );
                    CompatError::internal()
                }
            })
    }
    .await;
    match deleted {
        Ok(()) => txn.commit().await.map_err(db_failed)?,
        Err(error) => {
            txn.rollback().await.map_err(db_failed)?;
            return Err(error);
        }
    }
    // Recorded right after the library record goes, so a failed folder
    // discard below does not lose the exclusion.
    if add_import_exclusion {
        db::import_exclusions::exclude_show(&state.db, show.tmdb_id, show.tvdb_id, &show.title)
            .await
            .map_err(db_failed)?;
    }
    if let Some((root, dir)) = target {
        discard_series_folder(
            &state,
            id,
            show.root_folder_id,
            &show.folder_name,
            &root,
            dir,
        )
        .await;
    }
    let event = Event::new("show.deleted")
        .target("show", id)
        .data(json!({ "title": show.title, "deleteFiles": delete_files, "addImportExclusion": add_import_exclusion }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    state.publish_show_changed_in_library(id, library_id);
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use db::entities::shows;
    use sea_orm::{ActiveModelTrait, Set};

    use super::*;

    fn show_row(root_folder_id: i32, folder_name: &str, title: &str) -> shows::ActiveModel {
        shows::ActiveModel {
            tvdb_id: Set(Some(9001)),
            tmdb_id: Set(Some(9001)),
            metadata_provider: Set("tmdb".into()),
            title: Set(title.into()),
            sort_title: Set(title.to_lowercase()),
            year: Set(2020),
            status: Set("continuing".into()),
            series_type: Set("standard".into()),
            folder_name: Set(folder_name.into()),
            root_folder_id: Set(root_folder_id),
            monitored: Set(true),
            added_at: Set(db::now()),
            updated_at: Set(db::now()),
            ..Default::default()
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn discard_series_folder_keeps_a_folder_added_while_waiting_for_the_lock() {
        let (db, temp) = db::testing::temp_db().await;
        let root_dir = temp.path().join("tv");
        std::fs::create_dir_all(&root_dir).unwrap();
        let root_path = root_dir.to_string_lossy().into_owned();
        let root = db::root_folders::create(&db, root_path.clone())
            .await
            .unwrap();
        let folder = root_dir.join("Shared Show");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("ep.mkv"), b"video").unwrap();
        let state = AppState::new(db, "test secret", None).await.unwrap();

        let held = state.grabs.acquire_folder(root.id, "Shared Show").await;
        let task_state = state.clone();
        let task_root = root_path.clone();
        let task_dir = folder.clone();
        let task = tokio::spawn(async move {
            discard_series_folder(&task_state, 1, root.id, "Shared Show", &task_root, task_dir)
                .await;
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        show_row(root.id, "SHARED SHOW", "Shared Show Remake")
            .insert(&state.db)
            .await
            .unwrap();
        drop(held);
        task.await.unwrap();
        assert!(folder.join("ep.mkv").exists(), "the shared folder stays");
    }
}
