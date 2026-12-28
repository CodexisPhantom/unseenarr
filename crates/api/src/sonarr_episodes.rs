//! Sonarr v3 compatibility episode endpoints (`GET /episode`,
//! `GET /episode/{id}`, `PUT /episode/monitor`)
//! (docs/14-compatibility.md, section D "Sonarr endpoints (M8)").

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use arr_compat::sonarr::dto::{
    CustomFormatResource, EpisodeResource, MediaInfoResource, ReleaseType,
};
use arr_compat::sonarr::map::{
    self, CustomFormatView, EpisodeFileView, EpisodeMonitorRequest, EpisodeView, MapError,
    episode_resource, series_resource,
};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use db::entities::shows::Model as StoredShow;
use db::entities::{episode_file_episodes, episode_files, episodes, show_profiles};
use unseenarr_core::custom_format::{
    self, CustomFormat, MediaKind, ScoredFormat, Specification, code_language_ids,
    release_info_from_parsed_tv, release_language_ids,
};
use unseenarr_core::permission::Permission;
use unseenarr_core::profile::{Item, Profile};
use unseenarr_core::quality::Quality;
use unseenarr_core::scoring::{Existing, below_cutoff};
use unseenarr_core::tv_release;

use crate::AppState;
use crate::access::{Caller, LibraryEdit, LibraryRead};
use crate::audit::{Actor, ClientIp, Event, record};
use crate::compat::{CompatError, CompatJson, RequireApiKey};
use crate::compat_addresses::{CompatAddress, selected_series_link};
use crate::dashboard::int_list;
use crate::radarr_movies::query_param;

fn db_failed(error: impl std::fmt::Display) -> CompatError {
    tracing::error!(%error, "sonarr compat episodes");
    CompatError::internal()
}

fn map_error(error: MapError) -> CompatError {
    match error {
        MapError::Missing(field) => CompatError::validation(field, "must not be empty"),
        MapError::Invalid(field, msg) => CompatError::validation(field, msg),
    }
}

fn required_series_id(params: &HashMap<String, String>) -> Result<i32, CompatError> {
    let raw = query_param(params, "seriesId")
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| CompatError::validation("seriesId", "must be a positive integer"))?;
    match raw.parse::<i32>() {
        Ok(id) if id > 0 => Ok(id),
        _ => Err(CompatError::validation(
            "seriesId",
            "must be a positive integer",
        )),
    }
}

fn optional_int(params: &HashMap<String, String>, name: &str) -> Result<Option<i32>, CompatError> {
    match query_param(params, name).map(str::trim) {
        None | Some("") => Ok(None),
        Some(raw) => raw
            .parse::<i32>()
            .map(Some)
            .map_err(|_| CompatError::validation(name, "must be an integer")),
    }
}

fn flag(params: &HashMap<String, String>, name: &str) -> bool {
    query_param(params, name).is_some_and(|value| {
        let value = value.trim();
        value.eq_ignore_ascii_case("true") || value == "1"
    })
}

async fn ensure_library_access(
    state: &AppState,
    caller: &Caller,
    permission: Permission,
    root_folder_id: i32,
) -> Result<(), CompatError> {
    if caller.has_all_libraries(permission) {
        return Ok(());
    }
    let library_id = db::libraries::library_of_root_folder(&state.db, root_folder_id)
        .await
        .map_err(db_failed)?
        .ok_or_else(CompatError::not_found)?;
    if !caller.allows_in_library(permission, library_id) {
        return Err(CompatError::not_found());
    }
    Ok(())
}

/// The folder Sonarr shows as the file's parent: the root folder joined with
/// the show folder.
pub(crate) fn show_path(root_path: &str, show: &StoredShow) -> String {
    if root_path.is_empty() || show.folder_name.is_empty() {
        String::new()
    } else {
        map::join(root_path, &show.folder_name)
    }
}

/// What an episode file's compat resource needs beyond its stored columns:
/// matched custom formats and score under the show's primary profile, whether
/// the file is below that profile's cutoff, and how many episodes it covers.
#[derive(Debug, Clone, Default)]
pub(crate) struct EpisodeFileDetails {
    pub release_type: ReleaseType,
    pub custom_formats: Vec<CustomFormatResource>,
    pub custom_format_score: i32,
    pub quality_cutoff_not_met: bool,
}

struct ShowFormatContext {
    profile: Option<Profile>,
    resources: HashMap<String, CustomFormatResource>,
    scored_formats: Vec<ScoredFormat>,
}

struct ShowFormats {
    context: Arc<ShowFormatContext>,
    original_language: Option<String>,
}

fn parse_profile(model: &db::entities::quality_profiles::Model) -> Result<Profile, CompatError> {
    let items: Vec<Item> = serde_json::from_value(model.items.clone()).map_err(db_failed)?;
    Ok(Profile {
        name: model.name.clone(),
        items,
        cutoff_quality_id: model.cutoff_quality_id,
        language: model.language.clone(),
        min_format_score: model.min_format_score,
        cutoff_format_score: model.cutoff_format_score,
        min_upgrade_format_score: model.min_upgrade_format_score,
    })
}

/// The primary show profile and show custom formats for each show in
/// `show_ids`, shared by the episode resources that embed episode files.
async fn load_show_formats(
    state: &AppState,
    show_ids: &[i32],
    address: &CompatAddress,
) -> Result<HashMap<i32, ShowFormats>, CompatError> {
    if show_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let profile_models = db::profiles::list_for_kind(&state.db, db::profiles::SHOW)
        .await
        .map_err(db_failed)?;
    let profile_by_id: HashMap<i32, &db::entities::quality_profiles::Model> = profile_models
        .iter()
        .map(|model| (model.id, model))
        .collect();
    let links = db::shows::profiles_of_shows(&state.db, show_ids)
        .await
        .map_err(db_failed)?;
    let mut chosen: HashMap<i32, i32> = HashMap::new();
    if address.named() {
        let files = db::shows::files_of_shows(&state.db, show_ids)
            .await
            .map_err(db_failed)?;
        let mut links_by_show: HashMap<i32, Vec<show_profiles::Model>> = HashMap::new();
        for link in links {
            links_by_show.entry(link.show_id).or_default().push(link);
        }
        let mut files_by_show: HashMap<i32, Vec<episode_files::Model>> = HashMap::new();
        for file in files {
            files_by_show.entry(file.show_id).or_default().push(file);
        }
        for show_id in show_ids {
            let Some(show_links) = links_by_show.get(show_id) else {
                continue;
            };
            let show_files = files_by_show.get(show_id).map_or(&[][..], Vec::as_slice);
            if let Some(link) = selected_series_link(show_links, show_files, *show_id, address) {
                chosen.insert(*show_id, link.quality_profile_id);
            }
        }
    } else {
        for link in &links {
            if link.is_primary || !chosen.contains_key(&link.show_id) {
                chosen.insert(link.show_id, link.quality_profile_id);
            }
        }
        let fallback = profile_models
            .iter()
            .find(|model| model.name == "Any")
            .or_else(|| profile_models.iter().min_by_key(|model| model.id))
            .map(|model| model.id);
        for show_id in show_ids {
            if !chosen.contains_key(show_id)
                && let Some(fallback) = fallback
            {
                chosen.insert(*show_id, fallback);
            }
        }
    }
    let profile_ids: BTreeSet<i32> = chosen.values().copied().collect();
    let profile_ids: Vec<i32> = profile_ids.into_iter().collect();
    let mut scores = db::profiles::format_scores_for_profiles(&state.db, &profile_ids)
        .await
        .map_err(db_failed)?;
    let formats = db::custom_formats::list_for_kind(&state.db, db::profiles::SHOW)
        .await
        .map_err(db_failed)?;
    let mut contexts_by_profile: HashMap<i32, Arc<ShowFormatContext>> = HashMap::new();
    for &profile_id in &profile_ids {
        let Some(model) = profile_by_id.get(&profile_id) else {
            continue;
        };
        let profile = parse_profile(model)?;
        let score_map: HashMap<i32, i32> = scores
            .remove(&profile_id)
            .unwrap_or_default()
            .into_iter()
            .map(|entry| (entry.custom_format_id, entry.score))
            .collect();
        let mut resources = HashMap::with_capacity(formats.len());
        let mut scored_formats = Vec::with_capacity(formats.len());
        for format in &formats {
            let view = CustomFormatView {
                id: format.id,
                name: format.name.clone(),
                include_custom_format_when_renaming: format.include_when_renaming,
                specifications: format.specifications.clone(),
            };
            resources.insert(format.name.clone(), map::custom_format(&view));
            let specifications: Vec<Specification> =
                match serde_json::from_value(format.specifications.clone()) {
                    Ok(specifications) => specifications,
                    Err(error) => {
                        tracing::warn!(
                            custom_format_id = format.id,
                            %error,
                            "skipping custom format with unreadable specifications"
                        );
                        continue;
                    }
                };
            scored_formats.push(ScoredFormat {
                format: CustomFormat {
                    include_custom_format_when_renaming: format.include_when_renaming,
                    name: format.name.clone(),
                    kind: MediaKind::Show,
                    specifications,
                },
                score: score_map.get(&format.id).copied().unwrap_or(0),
            });
        }
        contexts_by_profile.insert(
            profile_id,
            Arc::new(ShowFormatContext {
                profile: Some(profile),
                resources,
                scored_formats,
            }),
        );
    }
    let mut languages: HashMap<i32, Option<String>> = db::shows::find_by_ids(&state.db, show_ids)
        .await
        .map_err(db_failed)?
        .into_iter()
        .map(|show| (show.id, show.original_language))
        .collect();
    let mut by_show = HashMap::with_capacity(show_ids.len());
    for show_id in show_ids {
        if let Some(profile_id) = chosen.get(show_id)
            && let Some(context) = contexts_by_profile.get(profile_id)
        {
            by_show.insert(
                *show_id,
                ShowFormats {
                    context: Arc::clone(context),
                    original_language: languages.remove(show_id).flatten(),
                },
            );
        }
    }
    Ok(by_show)
}

/// Scores the custom formats of each file under its show's primary profile,
/// decides whether the file is below that profile's cutoff, and derives the
/// release type from how many episodes the file covers.
pub(crate) async fn load_file_details(
    state: &AppState,
    files: &[episode_files::Model],
    links: &[episode_file_episodes::Model],
    address: &CompatAddress,
) -> Result<HashMap<i32, EpisodeFileDetails>, CompatError> {
    if files.is_empty() {
        return Ok(HashMap::new());
    }
    let show_ids: BTreeSet<i32> = files.iter().map(|file| file.show_id).collect();
    let show_ids: Vec<i32> = show_ids.into_iter().collect();
    let contexts = load_show_formats(state, &show_ids, address).await?;
    let mut episode_counts: HashMap<i32, usize> = HashMap::new();
    for link in links {
        *episode_counts.entry(link.episode_file_id).or_default() += 1;
    }
    let mut details = HashMap::with_capacity(files.len());
    for file in files {
        let release_type = match episode_counts.get(&file.id).copied().unwrap_or(0) {
            0 => ReleaseType::Unknown,
            1 => ReleaseType::SingleEpisode,
            _ => ReleaseType::MultiEpisode,
        };
        let mut entry = EpisodeFileDetails {
            release_type,
            ..EpisodeFileDetails::default()
        };
        if let Some(formats) = contexts.get(&file.show_id) {
            let context = &formats.context;
            let name = file
                .scene_name
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| {
                    file.relative_path
                        .rsplit(['/', '\\'])
                        .next()
                        .unwrap_or(&file.relative_path)
                });
            let parsed = tv_release::parse(name);
            let stored_languages: Vec<String> = file
                .languages
                .as_ref()
                .and_then(|value| serde_json::from_value::<Vec<String>>(value.clone()).ok())
                .unwrap_or_default();
            let original_language = formats.original_language.as_deref();
            let language_ids = if stored_languages.is_empty() {
                release_language_ids(&parsed.languages, original_language)
            } else {
                code_language_ids(&stored_languages, original_language)
            };
            let stored_flags = crate::releases::stored_indexer_flags(file.indexer_flags.as_ref());
            let mut info =
                release_info_from_parsed_tv(name, &parsed, &language_ids, file.size, &[]);
            info.indexer_flags = stored_flags.as_deref();
            if let Some(group) = file.release_group.as_deref() {
                info.release_group = Some(group);
            }
            entry.custom_formats = custom_format::matching_formats(&context.scored_formats, &info)
                .filter_map(|matched| context.resources.get(&matched.format.name).cloned())
                .collect();
            entry.custom_format_score =
                custom_format::score_release(&context.scored_formats, &info);
            if let Some(profile) = context.profile.as_ref() {
                entry.quality_cutoff_not_met = below_cutoff(
                    profile,
                    Existing {
                        quality: Quality::from_id(file.quality_id).unwrap_or(Quality::Unknown),
                        version: parsed.version,
                        custom_format_score: entry.custom_format_score,
                        indexer_flags_known: stored_flags.is_some(),
                    },
                );
            }
        }
        details.insert(file.id, entry);
    }
    Ok(details)
}

/// The chosen show profile link of a show under a named address, if any.
async fn chosen_series_link(
    state: &AppState,
    show_id: i32,
    address: &CompatAddress,
) -> Result<Option<show_profiles::Model>, CompatError> {
    if !address.named() {
        return Ok(None);
    }
    let links = db::shows::profiles_of(&state.db, show_id)
        .await
        .map_err(db_failed)?;
    let files = db::shows::files_of(&state.db, show_id)
        .await
        .map_err(db_failed)?;
    Ok(selected_series_link(&links, &files, show_id, address).cloned())
}

/// Narrows a batch of show files and links to each show's chosen profile on
/// a named address. The default mount keeps every file as it did.
pub(crate) async fn scope_show_files(
    state: &AppState,
    show_ids: &[i32],
    files: Vec<episode_files::Model>,
    links: Vec<episode_file_episodes::Model>,
    address: &CompatAddress,
) -> Result<(Vec<episode_files::Model>, Vec<episode_file_episodes::Model>), CompatError> {
    if !address.named() {
        return Ok((files, links));
    }
    if show_ids.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let profiles = db::shows::profiles_of_shows(&state.db, show_ids)
        .await
        .map_err(db_failed)?;
    let mut profiles_by_show: HashMap<i32, Vec<show_profiles::Model>> = HashMap::new();
    for link in profiles {
        profiles_by_show.entry(link.show_id).or_default().push(link);
    }
    let mut allowed: BTreeSet<i32> = BTreeSet::new();
    for show_id in show_ids {
        let Some(show_links) = profiles_by_show.get(show_id) else {
            continue;
        };
        let show_files: Vec<episode_files::Model> = files
            .iter()
            .filter(|file| file.show_id == *show_id)
            .cloned()
            .collect();
        if let Some(chosen) = selected_series_link(show_links, &show_files, *show_id, address) {
            for file in show_files {
                if file.show_profile_id == Some(chosen.id) {
                    allowed.insert(file.id);
                }
            }
        }
    }
    let files = files
        .into_iter()
        .filter(|file| allowed.contains(&file.id))
        .collect();
    let links = links
        .into_iter()
        .filter(|link| allowed.contains(&link.episode_file_id))
        .collect();
    Ok((files, links))
}

/// Narrows files and their episode links to the chosen show profile on a
/// named address. The default mount keeps every file as it did.
fn scope_series_files(
    files: Vec<episode_files::Model>,
    links: Vec<episode_file_episodes::Model>,
    chosen: Option<&show_profiles::Model>,
    address: &CompatAddress,
) -> (Vec<episode_files::Model>, Vec<episode_file_episodes::Model>) {
    if !address.named() {
        return (files, links);
    }
    let Some(chosen) = chosen else {
        return (Vec::new(), Vec::new());
    };
    let files: Vec<episode_files::Model> = files
        .into_iter()
        .filter(|file| file.show_profile_id == Some(chosen.id))
        .collect();
    let ids: BTreeSet<i32> = files.iter().map(|file| file.id).collect();
    let links = links
        .into_iter()
        .filter(|link| ids.contains(&link.episode_file_id))
        .collect();
    (files, links)
}

pub(crate) fn episode_view(
    episode: &episodes::Model,
    files: &HashMap<i32, episode_files::Model>,
    file_of_episode: &HashMap<i32, i32>,
    file_details: &HashMap<i32, EpisodeFileDetails>,
) -> EpisodeView {
    let file = file_of_episode
        .get(&episode.id)
        .and_then(|file_id| files.get(file_id))
        .map(|file| {
            let details = file_details.get(&file.id).cloned().unwrap_or_default();
            EpisodeFileView {
                id: file.id,
                series_id: file.show_id,
                season_number: episode.season_number,
                relative_path: file.relative_path.clone(),
                size: file.size,
                quality_id: file.quality_id,
                release_group: file.release_group.clone(),
                scene_name: file.scene_name.clone(),
                languages: file
                    .languages
                    .clone()
                    .and_then(|value| serde_json::from_value::<Vec<String>>(value).ok())
                    .unwrap_or_default(),
                release_type: details.release_type,
                media_info: file
                    .media_info
                    .clone()
                    .and_then(|value| serde_json::from_value::<MediaInfoResource>(value).ok()),
                custom_formats: details.custom_formats,
                custom_format_score: details.custom_format_score,
                quality_cutoff_not_met: details.quality_cutoff_not_met,
                added_at: file.added_at.clone(),
            }
        });
    EpisodeView {
        id: episode.id,
        series_id: episode.show_id,
        tvdb_id: episode.tvdb_id,
        season_number: episode.season_number,
        episode_number: episode.episode_number,
        absolute_number: episode.absolute_number,
        title: episode.title.clone(),
        overview: episode.overview.clone(),
        air_date: episode.air_date.clone(),
        air_date_utc: episode.air_date_utc.clone(),
        runtime: episode.runtime,
        monitored: episode.monitored,
        file,
    }
}

/// `GET /sonarr/api/v3/episode?seriesId={seriesId}` (`library:read`).
///
/// `seasonNumber`, `episodeIds`, and `episodeFileId` narrow the list;
/// `includeEpisodeFile` and `includeSeries` default to false like Sonarr,
/// which Seerr relies on for the light list. `includeImages` is accepted and
/// ignored: episode images are not stored.
pub async fn list_episodes(
    caller: RequireApiKey<LibraryRead>,
    State(state): State<AppState>,
    address: CompatAddress,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Json<Vec<EpisodeResource>>, CompatError> {
    let show_id = required_series_id(&params)?;
    let season_number = optional_int(&params, "seasonNumber")?;
    let episode_ids = int_list(&params, "episodeIds")?;
    let episode_file_id = optional_int(&params, "episodeFileId")?;
    let include_episode_file = flag(&params, "includeEpisodeFile");
    let include_series = flag(&params, "includeSeries");
    let show = db::shows::find(&state.db, show_id)
        .await
        .map_err(db_failed)?
        .ok_or_else(CompatError::not_found)?;
    if !crate::sonarr_series::show_in_address(&state, show.id, &address).await? {
        return Err(CompatError::not_found());
    }
    ensure_library_access(
        &state,
        &caller,
        Permission::LibraryRead,
        show.root_folder_id,
    )
    .await?;
    let root_path = db::root_folders::find(&state.db, show.root_folder_id)
        .await
        .map_err(db_failed)?
        .map(|folder| folder.path)
        .unwrap_or_default();
    let (episodes, files, links) = tokio::try_join!(
        async {
            match season_number {
                Some(season_number) => {
                    db::shows::episodes_of_season(&state.db, show_id, season_number).await
                }
                None => db::shows::episodes_of(&state.db, show_id).await,
            }
        },
        db::shows::files_of(&state.db, show_id),
        async {
            let show_ids = [show_id];
            db::shows::file_links_of(&state.db, &show_ids).await
        },
    )
    .map_err(db_failed)?;
    let chosen = chosen_series_link(&state, show_id, &address).await?;
    let (files, links) = scope_series_files(files, links, chosen.as_ref(), &address);
    let series = if include_series {
        crate::sonarr_series::load_series_views(&state, std::slice::from_ref(&show), &address)
            .await?
            .into_iter()
            .next()
            .map(|view| series_resource(&view))
    } else {
        None
    };
    let file_details = load_file_details(&state, &files, &links, &address).await?;
    let files: HashMap<i32, episode_files::Model> =
        files.into_iter().map(|file| (file.id, file)).collect();
    let file_of_episode: HashMap<i32, i32> = links
        .into_iter()
        .map(|link| (link.episode_id, link.episode_file_id))
        .collect();
    let episodes: Vec<episodes::Model> = episodes
        .into_iter()
        .filter(|episode| {
            (episode_ids.is_empty() || episode_ids.contains(&episode.id))
                && episode_file_id
                    .is_none_or(|file_id| file_of_episode.get(&episode.id) == Some(&file_id))
        })
        .collect();
    let path = show_path(&root_path, &show);
    let resources = episodes
        .iter()
        .map(|episode| {
            let view = episode_view(episode, &files, &file_of_episode, &file_details);
            let mut resource = episode_resource(&view, &path);
            if !include_episode_file {
                resource.episode_file = None;
            }
            resource.series.clone_from(&series);
            resource
        })
        .collect();
    Ok(Json(resources))
}

/// `GET /sonarr/api/v3/episode/{id}` (`library:read`): one episode with its
/// managed file embedded.
pub async fn get_episode(
    caller: RequireApiKey<LibraryRead>,
    State(state): State<AppState>,
    address: CompatAddress,
    Path(raw_id): Path<String>,
) -> Result<Json<EpisodeResource>, CompatError> {
    let id = raw_id
        .parse::<i32>()
        .map_err(|_| CompatError::invalid_id())?;
    if id <= 0 {
        return Err(CompatError::not_found());
    }
    let episode = db::shows::episodes_by_ids(&state.db, &[id])
        .await
        .map_err(db_failed)?
        .into_iter()
        .next()
        .ok_or_else(CompatError::not_found)?;
    let show = db::shows::find(&state.db, episode.show_id)
        .await
        .map_err(db_failed)?
        .ok_or_else(CompatError::not_found)?;
    if !crate::sonarr_series::show_in_address(&state, show.id, &address).await? {
        return Err(CompatError::not_found());
    }
    ensure_library_access(
        &state,
        &caller,
        Permission::LibraryRead,
        show.root_folder_id,
    )
    .await?;
    let root_path = db::root_folders::find(&state.db, show.root_folder_id)
        .await
        .map_err(db_failed)?
        .map(|folder| folder.path)
        .unwrap_or_default();
    let show_ids = [show.id];
    let (files, links) = tokio::try_join!(
        db::shows::files_of(&state.db, show.id),
        db::shows::file_links_of(&state.db, &show_ids),
    )
    .map_err(db_failed)?;
    let chosen = chosen_series_link(&state, show.id, &address).await?;
    let (files, links) = scope_series_files(files, links, chosen.as_ref(), &address);
    let file_details = load_file_details(&state, &files, &links, &address).await?;
    let files: HashMap<i32, episode_files::Model> =
        files.into_iter().map(|file| (file.id, file)).collect();
    let file_of_episode: HashMap<i32, i32> = links
        .into_iter()
        .map(|link| (link.episode_id, link.episode_file_id))
        .collect();
    let path = show_path(&root_path, &show);
    let view = episode_view(&episode, &files, &file_of_episode, &file_details);
    Ok(Json(episode_resource(&view, &path)))
}

/// `PUT /sonarr/api/v3/episode/monitor` (`library:edit`).
pub async fn monitor_episodes(
    caller: RequireApiKey<LibraryEdit>,
    State(state): State<AppState>,
    address: CompatAddress,
    ip: ClientIp,
    body: Result<CompatJson<EpisodeMonitorRequest>, CompatError>,
) -> Result<StatusCode, CompatError> {
    let CompatJson(body) = body?;
    let monitor = body.into_monitor().map_err(map_error)?;
    let mut ids = monitor.episode_ids;
    ids.sort_unstable();
    ids.dedup();
    let found = db::shows::episodes_by_ids(&state.db, &ids)
        .await
        .map_err(db_failed)?;
    if found.len() != ids.len() {
        return Err(CompatError::not_found());
    }
    let show_ids: BTreeSet<i32> = found.iter().map(|episode| episode.show_id).collect();
    for show_id in show_ids {
        let show = db::shows::find(&state.db, show_id)
            .await
            .map_err(db_failed)?
            .ok_or_else(CompatError::not_found)?;
        if !crate::sonarr_series::show_in_address(&state, show.id, &address).await? {
            return Err(CompatError::not_found());
        }
        ensure_library_access(
            &state,
            &caller,
            Permission::LibraryEdit,
            show.root_folder_id,
        )
        .await?;
    }
    let actor = Actor::of(&state, &caller).await;
    db::shows::set_episodes_monitored(&state.db, &ids, monitor.monitored)
        .await
        .map_err(db_failed)?;
    for id in ids {
        let event = Event::new("episode.monitored")
            .target("episode", id)
            .data(serde_json::json!({ "monitored": monitor.monitored }));
        record(&state, &actor, &ip, event).await;
    }
    Ok(StatusCode::OK)
}
