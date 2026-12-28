//! Radarr v3 compatibility movie read endpoints (`GET /movie`,
//! `GET /movie?tmdbId=`, `GET /movie/{id}`,
//! `GET /movie/lookup?term={tmdb:{id}|imdb:{id}|text}`)
//! (docs/14-compatibility.md, section D).

use std::collections::{BTreeSet, HashMap};

use arr_compat::radarr::dto::{
    CustomFormatResource, LookupMovieResource, MediaInfoResource, MovieCollectionResource,
    MovieResource,
};
use arr_compat::radarr::map::{
    self, CustomFormatView, FileView, MapError, MovieEditorRequest, MovieRequest, MovieView,
    UpdateMovie, lookup_movie_resource, movie_resource,
};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use db::entities::movie_files;
use db::movies::Movie as StoredMovie;
use serde::Deserialize;
use serde_json::json;
use unseenarr_core::custom_format::{
    self, CustomFormat, MediaKind, ScoredFormat, Specification, code_language_ids,
    release_info_from_parsed, release_language_ids,
};
use unseenarr_core::metadata::{LookupTerm, MetadataError, MovieDetails, MovieSummary, parse_term};
use unseenarr_core::permission::Permission;
use unseenarr_core::release;

use crate::AppState;
use crate::audit::{Actor, Changes, ClientIp, Event, record};
use crate::compat::{ApiKeyCaller, CompatError, CompatJson, ValidationFailure, from_problem};
use crate::compat_addresses::{CompatAddress, movie_in_address, selected_movie_profile};
use crate::tmdb;

fn db_failed(error: impl std::fmt::Display) -> CompatError {
    tracing::error!(%error, "radarr compat movies");
    CompatError::internal()
}

/// The custom formats a stored file matches and its score, judged like a
/// release named after the file.
fn file_custom_formats(
    file: &movie_files::Model,
    movie_year: i32,
    original_language: Option<&str>,
    resources: &HashMap<String, CustomFormatResource>,
    scored: &[ScoredFormat],
) -> (Vec<CustomFormatResource>, Option<i32>) {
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
    let parsed = release::parse(name);
    let stored_languages: Vec<String> = file
        .languages
        .as_ref()
        .and_then(|value| serde_json::from_value::<Vec<String>>(value.clone()).ok())
        .unwrap_or_default();
    let language_ids = if stored_languages.is_empty() {
        release_language_ids(&parsed.languages, original_language)
    } else {
        code_language_ids(&stored_languages, original_language)
    };
    let stored_flags = crate::releases::stored_indexer_flags(file.indexer_flags.as_ref());
    let mut info = release_info_from_parsed(
        name,
        &parsed,
        &language_ids,
        file.size,
        &[],
        Some(movie_year),
    );
    info.indexer_flags = stored_flags.as_deref();
    if let Some(group) = file.release_group.as_deref() {
        info.release_group = Some(group);
    }
    if let Some(edition) = file.edition.as_deref() {
        info.edition = Some(edition);
    }
    let matched = custom_format::matching_formats(scored, &info)
        .filter_map(|entry| resources.get(&entry.format.name).cloned())
        .collect();
    let score = custom_format::score_release(scored, &info);
    (matched, Some(score))
}

fn file_view(
    file: &movie_files::Model,
    movie_year: i32,
    original_language: Option<&str>,
    resources: &HashMap<String, CustomFormatResource>,
    scored: &[ScoredFormat],
) -> FileView {
    let (custom_formats, custom_format_score) =
        file_custom_formats(file, movie_year, original_language, resources, scored);
    let languages = file
        .languages
        .as_ref()
        .and_then(|value| serde_json::from_value::<Vec<String>>(value.clone()).ok())
        .unwrap_or_default();
    let media_info = file
        .media_info
        .as_ref()
        .and_then(|value| serde_json::from_value::<MediaInfoResource>(value.clone()).ok());
    FileView {
        id: file.id,
        relative_path: file.relative_path.clone(),
        size: file.size,
        quality_id: file.quality_id,
        release_group: file.release_group.clone(),
        edition: file.edition.clone(),
        scene_name: file.scene_name.clone(),
        languages,
        media_info,
        added_at: file.added_at.clone(),
        custom_formats,
        custom_format_score,
    }
}

/// The custom formats of the movies' quality profiles: every format as its
/// Radarr resource by name, and the scored formats per quality profile.
struct ProfileFormats {
    resources: HashMap<String, CustomFormatResource>,
    scored: HashMap<i32, Vec<ScoredFormat>>,
}

fn build_movie_view(
    stored: &StoredMovie,
    root_folders: &HashMap<i32, String>,
    collections: &HashMap<i32, MovieCollectionResource>,
    files: &HashMap<i32, movie_files::Model>,
    formats: &ProfileFormats,
    address: &CompatAddress,
) -> MovieView {
    let model = &stored.model;
    let primary = selected_movie_profile(stored, address);
    let quality_profile_id = primary.map_or(0, |profile| profile.quality_profile_id);
    let file = primary
        .and_then(|profile| profile.file_id)
        .and_then(|file_id| files.get(&file_id))
        .map(|file| {
            let scored = formats
                .scored
                .get(&quality_profile_id)
                .map_or(&[][..], Vec::as_slice);
            file_view(
                file,
                model.year,
                model.original_language.as_deref(),
                &formats.resources,
                scored,
            )
        });
    let root_folder_path = root_folders
        .get(&model.root_folder_id)
        .cloned()
        .unwrap_or_default();
    let collection = model
        .collection_id
        .and_then(|collection_id| collections.get(&collection_id).cloned());

    MovieView {
        id: model.id,
        tmdb_id: model.tmdb_id,
        imdb_id: model.imdb_id.clone(),
        title: model.title.clone(),
        original_title: model.original_title.clone(),
        original_language: model.original_language.clone(),
        sort_title: model.sort_title.clone(),
        year: model.year,
        overview: model.overview.clone(),
        runtime: model.runtime,
        status: model.status.clone(),
        in_cinemas: model.in_cinemas.clone(),
        digital_release: model.digital_release.clone(),
        physical_release: model.physical_release.clone(),
        poster_path: model.poster_path.clone(),
        root_folder_path,
        folder_name: model.folder_name.clone(),
        monitored: model.monitored,
        minimum_availability: model.minimum_availability.clone(),
        added_at: model.added_at.clone(),
        tags: stored.tags.clone(),
        quality_profile_id,
        file,
        collection,
        genres: db::movies::genre_labels(model),
    }
}

pub(crate) async fn load_movie_views(
    state: &AppState,
    movies: &[StoredMovie],
    address: &CompatAddress,
) -> Result<Vec<MovieView>, CompatError> {
    if movies.is_empty() {
        return Ok(Vec::new());
    }

    let primary_file_ids: Vec<i32> = movies
        .iter()
        .filter_map(|movie| {
            selected_movie_profile(movie, address).and_then(|profile| profile.file_id)
        })
        .collect();

    let (root_folders, collections, files) = tokio::try_join!(
        db::root_folders::list(&state.db),
        db::collections::list(&state.db),
        db::movies::files_by_ids(&state.db, &primary_file_ids),
    )
    .map_err(db_failed)?;

    let root_folder_map: HashMap<i32, String> = root_folders
        .into_iter()
        .map(|folder| (folder.id, folder.path))
        .collect();
    let collection_map: HashMap<i32, MovieCollectionResource> = collections
        .into_iter()
        .map(|collection| {
            (
                collection.id,
                MovieCollectionResource {
                    title: collection.title,
                    tmdb_id: collection.tmdb_id,
                },
            )
        })
        .collect();

    let formats = load_profile_formats(state, movies, address).await?;

    Ok(movies
        .iter()
        .map(|movie| {
            build_movie_view(
                movie,
                &root_folder_map,
                &collection_map,
                &files,
                &formats,
                address,
            )
        })
        .collect())
}

async fn load_profile_formats(
    state: &AppState,
    movies: &[StoredMovie],
    address: &CompatAddress,
) -> Result<ProfileFormats, CompatError> {
    let profile_ids: BTreeSet<i32> = movies
        .iter()
        .filter_map(|movie| {
            selected_movie_profile(movie, address).map(|profile| profile.quality_profile_id)
        })
        .collect();

    let mut resources = HashMap::new();
    let mut scored = HashMap::new();
    for profile_id in profile_ids {
        let entries = db::profiles::scored_custom_formats(&state.db, profile_id)
            .await
            .map_err(db_failed)?;
        let mut formats = Vec::new();
        for entry in entries {
            let resource = map::custom_format(&CustomFormatView {
                id: entry.custom_format.id,
                name: entry.custom_format.name.clone(),
                include_custom_format_when_renaming: entry.custom_format.include_when_renaming,
                specifications: entry.custom_format.specifications.clone(),
            });
            resources.insert(entry.custom_format.name.clone(), resource);
            let specifications: Vec<Specification> =
                match serde_json::from_value(entry.custom_format.specifications) {
                    Ok(specs) => specs,
                    Err(error) => {
                        tracing::warn!(
                            custom_format_id = entry.custom_format.id,
                            %error,
                            "skipping custom format with unreadable specifications"
                        );
                        continue;
                    }
                };
            formats.push(ScoredFormat {
                format: CustomFormat {
                    include_custom_format_when_renaming: entry.custom_format.include_when_renaming,
                    name: entry.custom_format.name,
                    kind: MediaKind::parse(&entry.custom_format.media_kind).unwrap_or_default(),
                    specifications,
                },
                score: entry.score,
            });
        }
        scored.insert(profile_id, formats);
    }
    Ok(ProfileFormats { resources, scored })
}

fn details_to_view(details: &MovieDetails) -> MovieView {
    let summary = &details.summary;
    let dates = details.key_dates();
    let non_empty = |text: &str| (!text.is_empty()).then(|| text.to_owned());
    MovieView {
        id: 0,
        tmdb_id: summary.tmdb_id,
        imdb_id: details.imdb_id.clone(),
        title: summary.title.clone(),
        original_title: non_empty(&summary.original_title),
        original_language: summary.original_language.clone(),
        sort_title: unseenarr_core::naming::sort_title(&summary.title),
        year: summary.year().unwrap_or(0),
        overview: non_empty(&summary.overview),
        runtime: details
            .runtime_minutes
            .and_then(|minutes| i32::try_from(minutes).ok()),
        status: details.radarr_status().to_owned(),
        in_cinemas: dates.in_cinemas,
        digital_release: dates.digital,
        physical_release: dates.physical,
        poster_path: summary.poster_path.clone(),
        root_folder_path: String::new(),
        folder_name: String::new(),
        monitored: false,
        minimum_availability: "released".to_owned(),
        added_at: String::new(),
        tags: Vec::new(),
        quality_profile_id: 0,
        file: None,
        collection: details
            .collection
            .as_ref()
            .map(|col| MovieCollectionResource {
                title: col.name.clone(),
                tmdb_id: col.tmdb_id,
            }),
        genres: details.genres.clone(),
    }
}

/// A provider search summary as an outside-library movie view. The summary
/// carries a release date but no release-date breakdown, genre names or
/// IMDb id, so `inCinemas` takes the release date and the rest stay at
/// their defaults. `imdb_id` fills results found by IMDb id, like the
/// native lookup. The `id` stays 0, which the lookup resource omits.
fn summary_to_view(summary: &MovieSummary, imdb_id: Option<&str>) -> MovieView {
    let non_empty = |text: &str| (!text.is_empty()).then(|| text.to_owned());
    let today = db::now();
    let status = match summary.release_date.as_deref() {
        None => "tba",
        Some(date) if date <= today.as_str() => "released",
        Some(_) => "announced",
    };
    MovieView {
        id: 0,
        tmdb_id: summary.tmdb_id,
        imdb_id: imdb_id.map(str::to_owned),
        title: summary.title.clone(),
        original_title: non_empty(&summary.original_title),
        original_language: summary.original_language.clone(),
        sort_title: unseenarr_core::naming::sort_title(&summary.title),
        year: summary.year().unwrap_or(0),
        overview: non_empty(&summary.overview),
        runtime: None,
        status: status.to_owned(),
        in_cinemas: summary.release_date.clone(),
        digital_release: None,
        physical_release: None,
        poster_path: summary.poster_path.clone(),
        root_folder_path: String::new(),
        folder_name: String::new(),
        monitored: false,
        minimum_availability: "released".to_owned(),
        added_at: String::new(),
        tags: Vec::new(),
        quality_profile_id: 0,
        file: None,
        collection: None,
        genres: Vec::new(),
    }
}

/// Whether the caller may see this stored movie under `library:read`.
async fn movie_visible(
    state: &AppState,
    caller: &ApiKeyCaller,
    stored: &StoredMovie,
) -> Result<bool, CompatError> {
    if caller.has_all_libraries(Permission::LibraryRead) {
        return Ok(true);
    }
    Ok(
        db::libraries::library_of_root_folder(&state.db, stored.model.root_folder_id)
            .await
            .map_err(db_failed)?
            .is_some_and(|library_id| {
                caller.allows_in_library(Permission::LibraryRead, library_id)
            }),
    )
}

/// Provider summaries as lookup resources: a visible library movie with the
/// same TMDB id replaces its summary, other summaries keep `id` 0.
async fn summary_resources(
    state: &AppState,
    caller: &ApiKeyCaller,
    summaries: &[MovieSummary],
    imdb_id: Option<&str>,
    address: &CompatAddress,
) -> Result<Vec<LookupMovieResource>, CompatError> {
    let now = db::now();
    let mut out = Vec::with_capacity(summaries.len());
    for summary in summaries {
        let stored = if summary.tmdb_id > 0 {
            db::movies::find_movie_by_tmdb_id(&state.db, summary.tmdb_id)
                .await
                .map_err(db_failed)?
        } else {
            None
        };
        match stored {
            Some(stored)
                if movie_in_address(&stored, address)
                    && movie_visible(state, caller, &stored).await? =>
            {
                let views = load_movie_views(state, &[stored], address).await?;
                out.extend(views.iter().map(|view| lookup_movie_resource(view, &now)));
            }
            _ => out.push(lookup_movie_resource(
                &summary_to_view(summary, imdb_id),
                &now,
            )),
        }
    }
    Ok(out)
}

pub(crate) fn query_param<'a>(params: &'a HashMap<String, String>, name: &str) -> Option<&'a str> {
    params
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

pub(crate) async fn allowed_folders_for_read(
    state: &AppState,
    caller: &ApiKeyCaller,
    permission: Permission,
) -> Result<Option<BTreeSet<i32>>, CompatError> {
    if caller.has_all_libraries(permission) {
        return Ok(None);
    }
    let map = db::libraries::root_folder_library_map(&state.db)
        .await
        .map_err(db_failed)?;
    Ok(Some(
        map.into_iter()
            .filter(|&(_, library_id)| caller.allows_in_library(permission, library_id))
            .map(|(folder_id, _)| folder_id)
            .collect(),
    ))
}

/// `GET /radarr/api/v3/movie` and `GET /radarr/api/v3/movie?tmdbId={tmdbId}`.
pub async fn list_movies(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
    address: CompatAddress,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Json<Vec<MovieResource>>, CompatError> {
    let allowed = allowed_folders_for_read(&state, &caller, Permission::LibraryRead).await?;
    let movies = match query_param(&params, "tmdbId").map(str::trim) {
        Some(raw) if !raw.is_empty() => {
            let tmdb_id = raw
                .parse::<i32>()
                .map_err(|_| CompatError::validation("tmdbId", "must be an integer"))?;
            if tmdb_id <= 0 {
                return Ok(Json(Vec::new()));
            }
            db::movies::find_movie_by_tmdb_id(&state.db, tmdb_id)
                .await
                .map_err(db_failed)?
                .into_iter()
                .collect()
        }
        _ => db::movies::list(&state.db).await.map_err(db_failed)?,
    };
    let movies: Vec<_> = movies
        .into_iter()
        .filter(|movie| movie_in_address(movie, &address))
        .filter(|movie| {
            allowed
                .as_ref()
                .is_none_or(|allowed| allowed.contains(&movie.model.root_folder_id))
        })
        .collect();

    let now = db::now();
    let views = load_movie_views(&state, &movies, &address).await?;
    let resources = views
        .iter()
        .map(|view| movie_resource(view, &now))
        .collect();
    Ok(Json(resources))
}

/// `GET /radarr/api/v3/movie/{id}`.
pub async fn get_movie(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
    address: CompatAddress,
    Path(raw_id): Path<String>,
) -> Result<Json<MovieResource>, CompatError> {
    let id = raw_id
        .parse::<i32>()
        .map_err(|_| CompatError::invalid_id())?;
    if id <= 0 {
        return Err(CompatError::not_found());
    }
    let stored = db::movies::find(&state.db, id)
        .await
        .map_err(db_failed)?
        .filter(|stored| movie_in_address(stored, &address))
        .ok_or_else(CompatError::not_found)?;
    if !caller.has_all_libraries(Permission::LibraryRead) {
        let library_id =
            db::libraries::library_of_root_folder(&state.db, stored.model.root_folder_id)
                .await
                .map_err(db_failed)?
                .ok_or_else(CompatError::not_found)?;
        if !caller.allows_in_library(Permission::LibraryRead, library_id) {
            return Err(CompatError::not_found());
        }
    }
    let now = db::now();
    let views = load_movie_views(&state, &[stored], &address).await?;
    let view = views.first().ok_or_else(CompatError::not_found)?;
    Ok(Json(movie_resource(view, &now)))
}

/// `GET /radarr/api/v3/movie/lookup?term={tmdb:{id}|imdb:{id}|text}`.
///
/// Same term kinds as the native `GET /api/v1/movies/lookup`, over the
/// same TMDB provider: `tmdb:` reads full details, plain text searches by
/// title and `imdb:` finds by IMDb id. Movies have no TVDB ids, so a
/// `tvdb:` term returns an empty list. A movie already in the caller
/// visible library is returned as its library resource; other results
/// keep `id` 0, which the lookup resource omits, so clients can tell
/// library hits from outside results.
pub async fn lookup_movie(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
    address: CompatAddress,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Json<Vec<LookupMovieResource>>, CompatError> {
    let raw_term = query_param(&params, "term").unwrap_or_default();
    let term =
        parse_term(raw_term).map_err(|error| CompatError::validation("term", error.to_string()))?;
    match term {
        LookupTerm::Tvdb(_) => Ok(Json(Vec::new())),
        LookupTerm::Text(text) => {
            let provider = lookup_provider(&state).await?;
            match provider.search(&text).await {
                Ok(summaries) => Ok(Json(
                    summary_resources(&state, &caller, &summaries, None, &address).await?,
                )),
                Err(MetadataError::NotFound) => Ok(Json(Vec::new())),
                Err(error) => {
                    tracing::warn!(%error, "radarr compat lookup: tmdb search failed");
                    Err(CompatError::internal())
                }
            }
        }
        LookupTerm::Imdb(imdb_id) => {
            let provider = lookup_provider(&state).await?;
            match provider.find_by_imdb_id(&imdb_id).await {
                Ok(summaries) => Ok(Json(
                    summary_resources(&state, &caller, &summaries, Some(&imdb_id), &address)
                        .await?,
                )),
                Err(MetadataError::NotFound) => Ok(Json(Vec::new())),
                Err(error) => {
                    tracing::warn!(%error, "radarr compat lookup: tmdb find failed");
                    Err(CompatError::internal())
                }
            }
        }
        LookupTerm::Tmdb(tmdb_id) => lookup_by_tmdb_id(&state, &caller, tmdb_id, &address).await,
    }
}

type LookupProvider = Box<dyn unseenarr_core::metadata::MetadataProvider>;

async fn lookup_provider(state: &AppState) -> Result<LookupProvider, CompatError> {
    tmdb::client(state).await.map_err(|problem| {
        tracing::warn!(code = %problem.code, "radarr compat lookup: tmdb client unavailable");
        CompatError::internal()
    })
}

async fn lookup_by_tmdb_id(
    state: &AppState,
    caller: &ApiKeyCaller,
    tmdb_id: i32,
    address: &CompatAddress,
) -> Result<Json<Vec<LookupMovieResource>>, CompatError> {
    let now = db::now();
    if let Some(stored) = db::movies::find_movie_by_tmdb_id(&state.db, tmdb_id)
        .await
        .map_err(db_failed)?
        && movie_in_address(&stored, address)
        && movie_visible(state, caller, &stored).await?
    {
        let views = load_movie_views(state, &[stored], address).await?;
        let resources = views
            .iter()
            .map(|view| lookup_movie_resource(view, &now))
            .collect();
        return Ok(Json(resources));
    }
    let provider = lookup_provider(state).await?;
    match provider.details(tmdb_id).await {
        Ok(details) => {
            let view = details_to_view(&details);
            Ok(Json(vec![lookup_movie_resource(&view, &now)]))
        }
        Err(MetadataError::NotFound) => Ok(Json(Vec::new())),
        Err(error) => {
            tracing::warn!(%error, tmdb_id, "radarr compat lookup: tmdb failed");
            Err(CompatError::internal())
        }
    }
}

/// `POST /radarr/api/v3/movie`, `PUT /radarr/api/v3/movie` and
/// `DELETE /radarr/api/v3/movie/{id}` (issue #78, docs/14-compatibility.md).
/// Write logic mirrors the native `movies` handlers without sharing code, so
/// native responses stay untouched.
fn map_error(error: MapError) -> CompatError {
    match error {
        MapError::Missing(field) => CompatError::validation(field, format!("{field} is required")),
        MapError::Invalid(field, why) => CompatError::validation(field, why),
    }
}

fn duplicate_tmdb(tmdb_id: i32) -> CompatError {
    CompatError::validation_errors(vec![
        ValidationFailure::new("tmdbId", "A movie with this TMDB ID already exists")
            .attempted_value(tmdb_id)
            .error_code("MovieExistsValidator"),
    ])
}

fn excluded_tmdb(tmdb_id: i32) -> CompatError {
    CompatError::validation_errors(vec![
        ValidationFailure::new(
            "tmdbId",
            "A movie with this TMDB ID is on the import exclusion list",
        )
        .attempted_value(tmdb_id)
        .error_code("ImportExclusionValidator"),
    ])
}

/// The library owning `root_folder_id`, or a scoped `404` when the folder is
/// unknown to the key (ADR 0012, mirroring native handlers).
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
/// unknown path is a Radarr `RootFolderValidator` validation error.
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

async fn check_tags_compat(state: &AppState, ids: &[i32]) -> Result<(), CompatError> {
    for id in ids {
        if db::tags::find(&state.db, *id)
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
    Ok(())
}

async fn check_profile_compat(
    state: &AppState,
    address: &CompatAddress,
    id: i32,
) -> Result<(), CompatError> {
    let found = db::profiles::find(&state.db, id).await.map_err(db_failed)?;
    if !found.is_some_and(|profile| profile.media_kind == db::profiles::MOVIE) {
        return Err(CompatError::validation(
            "qualityProfileId",
            "must be the id of an existing movie quality profile",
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

async fn movie_resource_of(
    state: &AppState,
    stored: &StoredMovie,
    address: &CompatAddress,
) -> Result<MovieResource, CompatError> {
    let now = db::now();
    let views = load_movie_views(state, std::slice::from_ref(stored), address).await?;
    let view = views.into_iter().next().ok_or_else(|| {
        tracing::error!("radarr compat movie: stored movie vanished from view");
        CompatError::internal()
    })?;
    Ok(movie_resource(&view, &now))
}

/// `POST /radarr/api/v3/movie`.
pub async fn create_movie(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
    address: CompatAddress,
    ip: ClientIp,
    body: Result<CompatJson<MovieRequest>, CompatError>,
) -> Result<(StatusCode, Json<MovieResource>), CompatError> {
    let CompatJson(request) = body?;
    let add = request.into_add().map_err(map_error)?;
    let (folder, library_id) = resolve_root_folder(
        &state,
        &caller,
        &add.root_folder_path,
        Permission::LibraryAdd,
        db::profiles::MOVIE,
    )
    .await?;
    check_profile_compat(&state, &address, add.quality_profile_id).await?;
    check_tags_compat(&state, &add.tags).await?;
    if let Some(existing) = db::movies::find_movie_by_tmdb_id(&state.db, add.tmdb_id)
        .await
        .map_err(db_failed)?
    {
        if !address.named() || movie_in_address(&existing, &address) {
            return Err(duplicate_tmdb(add.tmdb_id));
        }
        // A named address sees the title as missing when it has none of the
        // address's profiles: attach the requested one instead of refusing
        // the add as a duplicate.
        let existing_library = library_of_folder(
            &state,
            &caller,
            Permission::LibraryAdd,
            existing.model.root_folder_id,
        )
        .await?;
        let updated = db::movies::attach_address_profile(
            &state.db,
            existing.model.id,
            add.quality_profile_id,
            &address.profile_ids,
        )
        .await
        .map_err(|error| match error {
            db::movies::MovieError::NotFound => CompatError::not_found(),
            db::movies::MovieError::ProfileTaken => duplicate_tmdb(add.tmdb_id),
            db::movies::MovieError::Db(error) => db_failed(error),
            other => {
                tracing::error!(?other, "radarr compat movie add: attach failed");
                CompatError::internal()
            }
        })?;
        let actor = Actor::of(&state, &caller).await;
        let event = Event::new("movie.profile_added")
            .target("movie", updated.model.id)
            .data(json!({ "qualityProfileId": add.quality_profile_id }));
        record(&state, &actor, &ip, event).await;
        state.publish_movie_changed_in_library(updated.model.id, existing_library);
        if add.search_for_movie && updated.model.monitored {
            spawn_movie_search_on_add(
                &state,
                &caller,
                &updated,
                existing_library,
                address.named().then(|| address.profile_ids.clone()),
            );
        }
        return Ok((
            StatusCode::CREATED,
            Json(movie_resource_of(&state, &updated, &address).await?),
        ));
    }
    if db::import_exclusions::is_movie_excluded(&state.db, add.tmdb_id)
        .await
        .map_err(db_failed)?
    {
        return Err(excluded_tmdb(add.tmdb_id));
    }

    let provider = crate::tmdb::client(&state).await.map_err(|problem| {
        tracing::warn!(code = %problem.code, "radarr compat movie add: tmdb client unavailable");
        CompatError::internal()
    })?;
    let details = match provider.details(add.tmdb_id).await {
        Ok(details) => details,
        Err(MetadataError::NotFound) => {
            return Err(CompatError::validation("tmdbId", "is not a movie on TMDB"));
        }
        Err(error) => {
            tracing::warn!(%error, tmdb_id = add.tmdb_id, "radarr compat movie add: tmdb failed");
            return Err(CompatError::internal());
        }
    };
    let metadata = db::movies::Metadata::from_details(&details).ok_or_else(|| {
        CompatError::validation("tmdbId", "has no release date on TMDB yet, so no year")
    })?;
    let collection_name = details.collection.as_ref().map(|item| item.name.as_str());
    let folder_name = crate::naming_settings::movie_folder(&state, &metadata, collection_name)
        .await
        .map_err(|problem| {
            tracing::error!(code = %problem.code, "radarr compat movie add: folder naming failed");
            CompatError::internal()
        })?;
    let collection_id = match &details.collection {
        Some(reference) => Some(
            db::collections::ensure(&state.db, provider.as_ref(), reference)
                .await
                .map_err(db_failed)?,
        ),
        None => None,
    };
    let created = {
        let _folder_guard = state.grabs.acquire_folder(folder.id, &folder_name).await;
        db::movies::create(
            &state.db,
            db::movies::NewMovie {
                metadata,
                root_folder_id: folder.id,
                folder_name,
                monitored: add.monitored,
                minimum_availability: add.minimum_availability.as_str().to_owned(),
                collection_id,
            },
            &[add.quality_profile_id],
            &add.tags,
        )
        .await
        .map_err(|error| match error {
            db::movies::MovieError::TmdbTaken => duplicate_tmdb(add.tmdb_id),
            db::movies::MovieError::Excluded => excluded_tmdb(add.tmdb_id),
            db::movies::MovieError::FolderTaken => CompatError::validation(
                "folderName",
                "Another movie or show in this root folder has the same folder name or a nested folder",
            ),
            db::movies::MovieError::Db(error) => db_failed(error),
            _ => {
                tracing::error!("radarr compat movie add: unexpected create error");
                CompatError::internal()
            }
        })?
    };

    let actor = Actor::of(&state, &caller).await;
    let event = Event::new("movie.created")
        .target("movie", created.model.id)
        .data(json!({ "title": created.model.title, "tmdbId": created.model.tmdb_id }));
    record(&state, &actor, &ip, event).await;
    crate::events::emit(
        &state,
        "movie.added",
        json!({
            "movieId": created.model.id,
            "tmdbId": created.model.tmdb_id,
            "title": created.model.title,
            "year": created.model.year,
            "rootFolderId": folder.id,
            "libraryId": library_id,
        }),
        &actor.event_actor(),
        Some(&format!("movie:{}", created.model.id)),
    )
    .await;
    state.publish_movie_changed_in_library(created.model.id, library_id);
    if add.search_for_movie && created.model.monitored {
        spawn_movie_search_on_add(
            &state,
            &caller,
            &created,
            library_id,
            address.named().then(|| address.profile_ids.clone()),
        );
    }

    Ok((
        StatusCode::CREATED,
        Json(movie_resource_of(&state, &created, &address).await?),
    ))
}

/// Starts the search-on-add task for a newly added or newly attached movie
/// profile, limited to the named address's profiles when there is one.
fn spawn_movie_search_on_add(
    state: &AppState,
    caller: &ApiKeyCaller,
    movie: &StoredMovie,
    library_id: i32,
    allowed_quality_profiles: Option<Vec<i32>>,
) {
    if !caller.allows_in_library(Permission::SearchRun, library_id) {
        tracing::warn!(
            movie_id = movie.model.id,
            "radarr compat movie add: search skipped, key lacks `search:run` in the movie's library"
        );
        return;
    }
    let state = state.clone();
    let movie = movie.clone();
    let search_actor = crate::events::actor_of(caller);
    let shutdown = state.shutdown.clone();
    tokio::spawn(async move {
        if shutdown.is_cancelled() {
            tracing::info!(
                movie_id = movie.model.id,
                "radarr compat search on add skipped because shutdown has begun"
            );
            return;
        }
        tokio::select! {
            biased;
            _ = shutdown.cancelled() => {
                tracing::info!(
                    movie_id = movie.model.id,
                    "radarr compat search on add interrupted by shutdown"
                );
            }
            () = async {
                if crate::automation::paused(&state).await {
                    tracing::info!(
                        movie_id = movie.model.id,
                        "radarr compat search on add skipped because automation is paused"
                    );
                    return;
                }
                if let Err(problem) = crate::missing_search::search_movie_for_profiles(
                    &state,
                    &movie,
                    &search_actor,
                    allowed_quality_profiles.as_deref(),
                )
                .await
                {
                    tracing::warn!(
                        movie_id = movie.model.id,
                        detail = %problem.title,
                        "search on add failed"
                    );
                }
            } => {}
        }
    });
}

/// `PUT /radarr/api/v3/movie` (the id travels in the body, no `/{id}`).
pub async fn update_movie(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
    address: CompatAddress,
    ip: ClientIp,
    body: Result<CompatJson<MovieRequest>, CompatError>,
) -> Result<(StatusCode, Json<MovieResource>), CompatError> {
    let CompatJson(request) = body?;
    let update = request.into_update().map_err(map_error)?;
    apply_movie_update(caller, state, address, ip, update).await
}

#[derive(Debug, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct UpdateMovieByIdQuery {
    move_files: Option<bool>,
}

/// `PUT /radarr/api/v3/movie/{id}` (upstream form). The path id is
/// authoritative: a body id that disagrees is a validation error on `id`.
/// `moveFiles` is accepted and ignored, like `rootFolderPath` in the body:
/// the root folder is set once at add time (docs/14, Known differences).
pub async fn update_movie_by_id(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
    address: CompatAddress,
    ip: ClientIp,
    Path(raw_id): Path<String>,
    Query(query): Query<UpdateMovieByIdQuery>,
    body: Result<CompatJson<MovieRequest>, CompatError>,
) -> Result<(StatusCode, Json<MovieResource>), CompatError> {
    let _ = query.move_files;
    let id = raw_id
        .parse::<i32>()
        .map_err(|_| CompatError::invalid_id())?;
    if id <= 0 {
        return Err(CompatError::not_found());
    }
    let CompatJson(mut request) = body?;
    if let Some(body_id) = request.id.filter(|body_id| *body_id != id) {
        return Err(CompatError::validation_errors(vec![
            ValidationFailure::new("id", "must match the id in the path").attempted_value(body_id),
        ]));
    }
    request.id = Some(id);
    let update = request.into_update().map_err(map_error)?;
    apply_movie_update(caller, state, address, ip, update).await
}

async fn apply_movie_update(
    caller: ApiKeyCaller,
    state: AppState,
    address: CompatAddress,
    ip: ClientIp,
    update: UpdateMovie,
) -> Result<(StatusCode, Json<MovieResource>), CompatError> {
    let stored = db::movies::find(&state.db, update.id)
        .await
        .map_err(db_failed)?
        .filter(|stored| movie_in_address(stored, &address))
        .ok_or_else(CompatError::not_found)?;
    let library_id = library_of_folder(
        &state,
        &caller,
        Permission::LibraryEdit,
        stored.model.root_folder_id,
    )
    .await?;
    let before_monitored = stored.model.monitored;
    let before_availability = stored.model.minimum_availability.clone();
    let before_tags = stored.tags.clone();
    if let Some(tags) = &update.tags {
        check_tags_compat(&state, tags).await?;
    }
    if let Some(profile_id) = update.quality_profile_id {
        check_profile_compat(&state, &address, profile_id).await?;
    }
    // Attaching a new profile is an add, as in native `POST
    // /movies/{id}/profiles` (`library:add`): an edit-only key must not gain
    // it. Decided before any write so a denied attach changes nothing.
    let attach_profile = update.quality_profile_id.filter(|profile_id| {
        !stored
            .profiles
            .iter()
            .any(|profile| profile.quality_profile_id == *profile_id)
    });
    if attach_profile.is_some() && !caller.allows_in_library(Permission::LibraryAdd, library_id) {
        return Err(CompatError::not_found());
    }
    let patch = db::movies::Patch {
        monitored: update.monitored,
        minimum_availability: update
            .minimum_availability
            .map(|value| value.as_str().to_owned()),
        tags: update.tags.clone(),
        primary_profile_id: None,
    };
    let map_update_error = |error| match error {
        db::movies::MovieError::NotFound => CompatError::not_found(),
        db::movies::MovieError::Db(error) => db_failed(error),
        _ => {
            tracing::error!("radarr compat movie update: unexpected update error");
            CompatError::internal()
        }
    };
    // The patch and a newly requested profile attach share one transaction:
    // when the attach fails, the patch is rolled back too.
    let (stored, attached_profile) = match attach_profile {
        Some(profile_id) => {
            let (stored, attached) =
                db::movies::update_with_profile(&state.db, update.id, patch, profile_id)
                    .await
                    .map_err(map_update_error)?;
            (stored, attached.then_some(profile_id))
        }
        None => (
            db::movies::update(&state.db, update.id, patch)
                .await
                .map_err(map_update_error)?,
            None,
        ),
    };
    let event = Event::new("movie.updated").target("movie", update.id).data(
        Changes::new()
            .field("monitored", before_monitored, stored.model.monitored)
            .field(
                "minimumAvailability",
                &before_availability,
                &stored.model.minimum_availability,
            )
            .field("tags", &before_tags, &stored.tags)
            .into_data(),
    );
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    if let Some(profile_id) = attached_profile {
        // Native `POST /movies/{id}/profiles` payload parity.
        let event = Event::new("movie.profile_added")
            .target("movie", update.id)
            .data(json!({ "qualityProfileId": profile_id }));
        record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    }
    state.publish_movie_changed_in_library(update.id, library_id);

    // Upstream `PUT /movie/{id}` answers 202; Seerr's body-id form keeps it.
    Ok((
        StatusCode::ACCEPTED,
        Json(movie_resource_of(&state, &stored, &address).await?),
    ))
}

/// `PUT /radarr/api/v3/movie/editor` (`library:edit`): the bulk form of
/// [`update_movie`]. `qualityProfileId` makes the profile the primary one
/// of every movie, attaching it first when a movie does not have it yet
/// (an attach needs `library:add` in the movie's library, as in
/// `PUT /movie`), which differs from the single update's attach-only
/// behaviour. `tags` follows `applyTags` (`add`, `remove` or `replace`,
/// default `replace`). `rootFolderPath` is accepted and ignored, like
/// `PUT /movie`; the root folder is set at add time (docs/14). Every id
/// must name a movie in scope; one missing or out-of-scope id refuses the
/// whole request and changes nothing.
pub async fn bulk_update_movies(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
    address: CompatAddress,
    ip: ClientIp,
    body: Result<CompatJson<MovieEditorRequest>, CompatError>,
) -> Result<Json<Vec<MovieResource>>, CompatError> {
    let CompatJson(request) = body?;
    let update = request.into_editor().map_err(map_error)?;
    let mut ids: Vec<i32> = Vec::new();
    for id in &update.movie_ids {
        if !ids.contains(id) {
            ids.push(*id);
        }
    }
    let mut tag_ids: Vec<i32> = update.tags.clone().unwrap_or_default();
    tag_ids.extend(update.add_tags.iter().copied());
    tag_ids.extend(update.remove_tags.iter().copied());
    check_tags_compat(&state, &tag_ids).await?;
    if let Some(profile_id) = update.quality_profile_id {
        check_profile_compat(&state, &address, profile_id).await?;
    }
    let stored = db::movies::find_by_ids(&state.db, &ids)
        .await
        .map_err(db_failed)?;
    if stored.len() != ids.len()
        || stored
            .iter()
            .any(|movie| !movie_in_address(movie, &address))
    {
        return Err(CompatError::not_found());
    }
    let mut by_id: HashMap<i32, StoredMovie> = stored
        .into_iter()
        .map(|movie| (movie.model.id, movie))
        .collect();
    let mut ordered: Vec<StoredMovie> = Vec::with_capacity(ids.len());
    for id in &ids {
        ordered.push(by_id.remove(id).expect("count checked above"));
    }
    let mut library_ids: Vec<i32> = Vec::with_capacity(ordered.len());
    for movie in &ordered {
        let library_id = library_of_folder(
            &state,
            &caller,
            Permission::LibraryEdit,
            movie.model.root_folder_id,
        )
        .await?;
        if let Some(profile_id) = update.quality_profile_id
            && !movie
                .profiles
                .iter()
                .any(|link| link.quality_profile_id == profile_id)
            && !caller.allows_in_library(Permission::LibraryAdd, library_id)
        {
            return Err(CompatError::not_found());
        }
        library_ids.push(library_id);
    }
    let before: Vec<StoredMovie> = ordered.clone();
    let updated = db::movies::bulk_update(
        &state.db,
        &ids,
        &db::movies::BulkPatch {
            monitored: update.monitored,
            minimum_availability: update
                .minimum_availability
                .map(|value| value.as_str().to_owned()),
            tags: update.tags.clone(),
            add_tags: update.add_tags.clone(),
            remove_tags: update.remove_tags.clone(),
            quality_profile_id: update.quality_profile_id,
            keep_primary_profile: address.named(),
        },
    )
    .await
    .map_err(|error| match error {
        db::movies::MovieError::NotFound => CompatError::not_found(),
        db::movies::MovieError::Db(error) => db_failed(error),
        other => {
            tracing::error!(
                ?other,
                "radarr compat movie editor: unexpected bulk update error"
            );
            CompatError::internal()
        }
    })?;
    let primary_quality =
        |movie: &StoredMovie| movie.profiles.first().map(|link| link.quality_profile_id);
    let actor = Actor::of(&state, &caller).await;
    for (index, stored) in updated.iter().enumerate() {
        let event = Event::new("movie.updated")
            .target("movie", stored.model.id)
            .data(
                Changes::new()
                    .field(
                        "monitored",
                        before[index].model.monitored,
                        stored.model.monitored,
                    )
                    .field(
                        "minimumAvailability",
                        &before[index].model.minimum_availability,
                        &stored.model.minimum_availability,
                    )
                    .field("tags", &before[index].tags, &stored.tags)
                    .field(
                        "qualityProfileId",
                        primary_quality(&before[index]),
                        primary_quality(stored),
                    )
                    .into_data(),
            );
        record(&state, &actor, &ip, event).await;
        if let Some(profile_id) = update.quality_profile_id
            && !before[index]
                .profiles
                .iter()
                .any(|link| link.quality_profile_id == profile_id)
        {
            let event = Event::new("movie.profile_added")
                .target("movie", stored.model.id)
                .data(json!({ "qualityProfileId": profile_id }));
            record(&state, &actor, &ip, event).await;
        }
        state.publish_movie_changed_in_library(stored.model.id, library_ids[index]);
    }
    let now = db::now();
    let views = load_movie_views(&state, &updated, &address).await?;
    Ok(Json(
        views
            .iter()
            .map(|view| movie_resource(view, &now))
            .collect(),
    ))
}

#[derive(Debug, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct DeleteMovieQuery {
    delete_files: Option<bool>,
    add_import_exclusion: Option<bool>,
}

/// `DELETE /radarr/api/v3/movie/{id}`. With `addImportExclusion=true` the
/// movie joins the import exclusion list once its library record is gone,
/// so no add path (native, compat or instance import) re-adds it.
pub async fn delete_movie(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
    address: CompatAddress,
    ip: ClientIp,
    Path(raw_id): Path<String>,
    Query(params): Query<DeleteMovieQuery>,
) -> Result<StatusCode, CompatError> {
    let id = raw_id
        .parse::<i32>()
        .map_err(|_| CompatError::invalid_id())?;
    if id <= 0 {
        return Err(CompatError::not_found());
    }
    let _title_guard = state
        .grabs
        .acquire(&crate::grab::movie_title_lock_key(id))
        .await;
    let stored = db::movies::find(&state.db, id)
        .await
        .map_err(db_failed)?
        .filter(|stored| movie_in_address(stored, &address))
        .ok_or_else(CompatError::not_found)?;
    let movie = stored.model.clone();
    let library_id = library_of_folder(
        &state,
        &caller,
        Permission::LibraryDelete,
        movie.root_folder_id,
    )
    .await?;
    let add_import_exclusion = params.add_import_exclusion.unwrap_or(false);
    let delete_files = params.delete_files.unwrap_or(false);
    let address_links: Vec<_> = stored
        .profiles
        .iter()
        .filter(|profile| address.contains(profile.quality_profile_id))
        .collect();
    let keeps_other_profiles = address_links.len() < stored.profiles.len();
    if address.named() && keeps_other_profiles {
        let mut active = Vec::new();
        for link in &address_links {
            active.extend(
                db::downloads::list_active_for_movie_profile(&state.db, link.id)
                    .await
                    .map_err(db_failed)?,
            );
        }
        if !active.is_empty() {
            return Err(CompatError::conflict(
                crate::downloads::active_downloads_detail("movie", &active),
            ));
        }
        let actor = Actor::of(&state, &caller).await;
        if delete_files {
            let file_ids: Vec<i32> = address_links
                .iter()
                .filter_map(|link| link.file_id)
                .collect();
            let files = db::movies::files_by_ids(&state.db, &file_ids)
                .await
                .map_err(db_failed)?;
            let mut prepared = Vec::with_capacity(address_links.len());
            for link in &address_links {
                let Some(file_id) = link.file_id else {
                    continue;
                };
                let Some(file) = files.get(&file_id) else {
                    continue;
                };
                let entry = crate::movies::prepare_movie_file_delete(&state, &caller, &movie, file)
                    .await
                    .map_err(|problem| {
                        tracing::error!(
                            movie_id = id,
                            code = %problem.code,
                            detail = ?problem.detail,
                            "radarr compat movie delete: could not check a profile file"
                        );
                        from_problem(problem)
                    })?;
                prepared.push((entry, link.quality_profile_id));
            }
            for (entry, quality_profile_id) in prepared {
                let relative_path = entry.relative_path.clone();
                crate::movies::execute_movie_file_delete(
                    &state,
                    &movie,
                    entry,
                    Some(quality_profile_id),
                )
                .await
                .map_err(|problem| {
                    tracing::error!(
                        movie_id = id,
                        code = %problem.code,
                        detail = ?problem.detail,
                        "radarr compat movie delete: could not delete a profile file"
                    );
                    from_problem(problem)
                })?;
                let event = Event::new("movie.file_deleted")
                    .target("movie", id)
                    .data(json!({ "relativePath": relative_path }));
                record(&state, &actor, &ip, event).await;
            }
        }
        let link_ids: Vec<i32> = address_links.iter().map(|link| link.id).collect();
        db::movies::detach_profiles(&state.db, id, &link_ids, &[])
            .await
            .map_err(|error| match error {
                db::movies::MovieError::NotFound => CompatError::not_found(),
                db::movies::MovieError::Db(error) => db_failed(error),
                other => {
                    tracing::error!(?other, "radarr compat movie delete: detach failed");
                    CompatError::internal()
                }
            })?;
        for link in &address_links {
            let event = Event::new("movie.profile_removed")
                .target("movie", id)
                .data(json!({ "movieProfileId": link.id }));
            record(&state, &actor, &ip, event).await;
        }
        state.publish_movie_changed_in_library(id, library_id);
        return Ok(StatusCode::OK);
    }
    let active = db::downloads::list_active_for_movie(&state.db, id)
        .await
        .map_err(db_failed)?;
    if !active.is_empty() {
        return Err(CompatError::conflict(
            crate::downloads::active_downloads_detail("movie", &active),
        ));
    }
    // Resolve the folder before any change, so a bad path changes nothing.
    let mut outside_files = Vec::new();
    let target = if delete_files {
        let root = db::root_folders::find(&state.db, movie.root_folder_id)
            .await
            .map_err(db_failed)?
            .ok_or_else(|| {
                tracing::error!("radarr compat movie delete: movie without root folder");
                CompatError::internal()
            })?
            .path;
        let dir = crate::movies::movie_dir(&root, &movie.folder_name).ok_or_else(|| {
            tracing::error!("radarr compat movie delete: unsafe folder name");
            CompatError::internal()
        })?;
        if crate::movies::folder_parent_has_symlink(&root, &movie.folder_name) {
            tracing::error!(
                movie_id = id,
                folder = %movie.folder_name,
                "radarr compat movie delete: folder passes through a symlinked folder"
            );
            return Err(CompatError::internal());
        }
        let shared = db::movies::folder_holds_other(
            &state.db,
            movie.root_folder_id,
            &movie.folder_name,
            Some(id),
        )
        .await
        .map_err(db_failed)?;
        if shared {
            tracing::info!(
                movie_id = id,
                folder = %movie.folder_name,
                "radarr compat movie delete: folder holds another title; keeping it"
            );
        } else {
            crate::recycle_bin::check_root_for_source(&root, &dir)
                .await
                .map_err(|error| {
                    tracing::error!(
                        root = %root,
                        %error,
                        "radarr compat movie delete: root folder is not available"
                    );
                    CompatError::internal_message(crate::recycle_bin::root_unavailable_detail(
                        error,
                    ))
                })?;
        }
        outside_files = crate::movies::outside_movie_files_to_discard(
            &state,
            &root,
            movie.root_folder_id,
            Some(&dir),
            movie.id,
        )
        .await
        .map_err(|problem| {
            tracing::error!(
                movie_id = id,
                code = %problem.code,
                detail = ?problem.detail,
                "radarr compat movie delete: could not prepare the outside files"
            );
            CompatError::internal()
        })?;
        let root_ids: BTreeSet<i32> = outside_files
            .iter()
            .map(|file| file.root_folder_id)
            .collect();
        for folder_id in root_ids {
            if folder_id != movie.root_folder_id {
                library_of_folder(&state, &caller, Permission::LibraryDelete, folder_id).await?;
            }
        }
        for file in &outside_files {
            crate::recycle_bin::check_root_for_source(&file.root, &file.path)
                .await
                .map_err(|error| {
                    tracing::error!(
                        root = %file.root,
                        %error,
                        "radarr compat movie delete: root folder is not available"
                    );
                    CompatError::internal_message(crate::recycle_bin::root_unavailable_detail(
                        error,
                    ))
                })?;
        }
        (!shared).then_some((root, dir))
    } else {
        None
    };
    // The library record goes first: a failed request must never leave an
    // entry whose files were already destroyed. A failed discard below only
    // leaves an orphan folder on disk, logged with its path, while the movie
    // is gone; the response then reports that partial failure.
    let txn = db::begin_immediate(&state.db).await.map_err(db_failed)?;
    let deleted: Result<(), CompatError> = async {
        let active = db::downloads::list_active_for_movie(&txn, id)
            .await
            .map_err(db_failed)?;
        if !active.is_empty() {
            return Err(CompatError::conflict(
                crate::downloads::active_downloads_detail("movie", &active),
            ));
        }
        db::movies::delete(&txn, id)
            .await
            .map_err(|error| match error {
                db::movies::MovieError::NotFound => CompatError::not_found(),
                db::movies::MovieError::Db(error) => db_failed(error),
                _ => {
                    tracing::error!("radarr compat movie delete: unexpected delete error");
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
        db::import_exclusions::exclude_movie(&state.db, movie.tmdb_id, &movie.title)
            .await
            .map_err(db_failed)?;
    }
    let mut discard_failed = false;
    if let Some((root, dir)) = target {
        discard_failed = discard_movie_folder(
            &state,
            id,
            movie.root_folder_id,
            &movie.folder_name,
            &root,
            dir,
        )
        .await;
        for file in outside_files {
            let path = file.path;
            let root = file.root;
            let relative = file.relative_path;
            if let Err(problem) =
                crate::recycle_bin::discard_in_root(&state, &root, path.clone(), &relative).await
            {
                tracing::error!(
                    movie_id = id,
                    path = %path.display(),
                    code = %problem.code,
                    detail = ?problem.detail,
                    "radarr compat movie delete: movie deleted, outside file left behind"
                );
                discard_failed = true;
                continue;
            }
            if let Some(subtitles) = file.subtitles
                && let Err(error) = subtitles.execute().await
            {
                tracing::warn!(
                    movie_id = id,
                    path = %path.display(),
                    %error,
                    "radarr compat movie delete: could not discard the outside file's subtitles"
                );
            }
            crate::movies::prune_empty_parents(&path, std::path::Path::new(&root));
        }
    }
    let event = Event::new("movie.deleted")
        .target("movie", id)
        .data(json!({ "title": movie.title, "deleteFiles": delete_files, "addImportExclusion": add_import_exclusion }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    state.publish_movie_changed_in_library(id, library_id);
    if discard_failed {
        return Err(CompatError::internal());
    }
    // Upstream answers 200 with no body; the contract inventory pins this.
    Ok(StatusCode::OK)
}

/// Discards a deleted movie's folder under the folder lock, unless another
/// title still uses the folder or one inside it. Returns true when the
/// discard failed and the folder may be left behind.
async fn discard_movie_folder(
    state: &AppState,
    movie_id: i32,
    root_folder_id: i32,
    folder_name: &str,
    root: &str,
    dir: std::path::PathBuf,
) -> bool {
    let _folder_guard = state
        .grabs
        .acquire_folder(root_folder_id, folder_name)
        .await;
    let still_shared =
        match db::movies::folder_holds_other(&state.db, root_folder_id, folder_name, None).await {
            Ok(shared) => shared,
            Err(error) => {
                tracing::error!(
                    movie_id,
                    %error,
                    "radarr compat movie delete: folder shared check failed; keeping folder"
                );
                true
            }
        };
    if still_shared {
        tracing::info!(
            movie_id,
            folder = folder_name,
            "radarr compat movie delete: folder is shared with another title; keeping it"
        );
        return false;
    }
    let path = dir.display().to_string();
    match crate::recycle_bin::discard_in_root(state, root, dir, folder_name).await {
        Ok(()) => false,
        Err(problem) => {
            tracing::error!(
                movie_id,
                path,
                code = %problem.code,
                detail = ?problem.detail,
                "radarr compat movie delete: movie deleted, folder left behind"
            );
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use db::entities::movies;
    use sea_orm::{ActiveModelTrait, Set};

    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn discard_movie_folder_keeps_a_folder_added_while_waiting_for_the_lock() {
        let (db, temp) = db::testing::temp_db().await;
        let root_dir = temp.path().join("movies");
        std::fs::create_dir_all(&root_dir).unwrap();
        let root_path = root_dir.to_string_lossy().into_owned();
        let root = db::root_folders::create(&db, root_path.clone())
            .await
            .unwrap();
        let folder = root_dir.join("Shared Movie");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("movie.mkv"), b"video").unwrap();
        let state = AppState::new(db, "test secret", None).await.unwrap();

        let held = state.grabs.acquire_folder(root.id, "Shared Movie").await;
        let task_state = state.clone();
        let task_root = root_path.clone();
        let task_dir = folder.clone();
        let task = tokio::spawn(async move {
            discard_movie_folder(
                &task_state,
                1,
                root.id,
                "Shared Movie",
                &task_root,
                task_dir,
            )
            .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        movies::ActiveModel {
            tmdb_id: Set(9001),
            title: Set("Shared Movie Remake".into()),
            sort_title: Set("shared movie remake".into()),
            year: Set(2020),
            status: Set("released".into()),
            genres: Set(serde_json::json!([])),
            folder_name: Set("SHARED MOVIE".into()),
            root_folder_id: Set(root.id),
            monitored: Set(true),
            minimum_availability: Set("released".into()),
            added_at: Set(db::now()),
            updated_at: Set(db::now()),
            ..Default::default()
        }
        .insert(&state.db)
        .await
        .unwrap();
        drop(held);
        let failed = task.await.unwrap();
        assert!(
            !failed,
            "the shared folder is kept without a discard failure"
        );
        assert!(folder.join("movie.mkv").exists(), "the shared folder stays");
    }

    fn scored(name: &str, pattern: &str, score: i32) -> ScoredFormat {
        let specifications: Vec<Specification> = serde_json::from_value(serde_json::json!([{
            "name": name,
            "implementation": "ReleaseTitleSpecification",
            "negate": false,
            "required": false,
            "fields": [{ "name": "value", "value": pattern }]
        }]))
        .unwrap();
        ScoredFormat {
            format: CustomFormat {
                include_custom_format_when_renaming: false,
                name: name.to_owned(),
                kind: MediaKind::Movie,
                specifications,
            },
            score,
        }
    }

    fn resource(id: i32, name: &str) -> CustomFormatResource {
        map::custom_format(&CustomFormatView {
            id,
            name: name.to_owned(),
            include_custom_format_when_renaming: false,
            specifications: serde_json::json!([]),
        })
    }

    fn file() -> movie_files::Model {
        movie_files::Model {
            id: 1,
            movie_id: 1,
            relative_path: "folder/file.mkv".to_owned(),
            size: 1_000,
            quality_id: 7,
            release_group: None,
            edition: None,
            scene_name: Some("Movie.2020.1080p.BluRay.x264-GROUP".to_owned()),
            media_info: None,
            languages: None,
            movie_profile_id: None,
            indexer_flags: None,
            added_at: String::new(),
        }
    }

    fn resources() -> HashMap<String, CustomFormatResource> {
        HashMap::from([
            ("x264".to_owned(), resource(1, "x264")),
            ("x265".to_owned(), resource(2, "x265")),
        ])
    }

    #[test]
    fn matching_format_is_returned_with_its_score() {
        let formats = [scored("x264", "x264", 10), scored("x265", "x265", 5)];
        let (matched, score) = file_custom_formats(&file(), 2020, None, &resources(), &formats);
        assert_eq!(matched, vec![resource(1, "x264")]);
        assert_eq!(score, Some(10));
    }

    #[test]
    fn no_matching_format_scores_zero() {
        let formats = [scored("x265", "x265", 5)];
        let (matched, score) = file_custom_formats(&file(), 2020, None, &resources(), &formats);
        assert!(matched.is_empty());
        assert_eq!(score, Some(0));
    }

    #[test]
    fn stored_indexer_flags_score_and_null_flags_ignore_flag_conditions() {
        let specifications: Vec<Specification> = serde_json::from_value(serde_json::json!([{
            "name": "FreeLeech",
            "implementation": "IndexerFlagSpecification",
            "negate": false,
            "required": true,
            "fields": [{ "name": "value", "value": 1 }]
        }]))
        .unwrap();
        let formats = [ScoredFormat {
            format: CustomFormat {
                include_custom_format_when_renaming: false,
                name: "FreeLeech".to_owned(),
                kind: MediaKind::Movie,
                specifications,
            },
            score: 100,
        }];
        let resources = HashMap::from([("FreeLeech".to_owned(), resource(1, "FreeLeech"))]);

        let mut known = file();
        known.indexer_flags = Some(serde_json::json!([1]));
        let (matched, score) = file_custom_formats(&known, 2020, None, &resources, &formats);
        assert_eq!(matched, vec![resource(1, "FreeLeech")]);
        assert_eq!(score, Some(100));

        let mut unknown = file();
        unknown.indexer_flags = None;
        let (matched, score) = file_custom_formats(&unknown, 2020, None, &resources, &formats);
        assert!(matched.is_empty());
        assert_eq!(score, Some(0));
    }
}
