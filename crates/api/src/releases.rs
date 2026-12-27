//! Manual release search for a movie (docs/05-api.md, docs/07-release-scoring.md,
//! docs/08-integrations.md).
//!
//! Queries all enabled indexers in parallel, parses and scores every release
//! against one of the movie's quality profiles, caches the results so a grab
//! can reference them by id, and reports per-indexer failures alongside the
//! merged results.

use std::collections::HashMap;

use axum::Json;
use axum::extract::{Path, Query, State};
use chrono::Utc;
use db::entities::movie_files;
use db::secret::decrypt;
use serde::{Deserialize, Serialize};
use tokio::task::JoinSet;
use unseenarr_core::custom_format::{
    self, CustomFormat, MediaKind, ScoredFormat, Specification, code_language_ids,
    release_info_from_parsed, release_language_ids,
};
use unseenarr_core::newznab::{MovieQuery as NewznabMovieQuery, NewznabClient, NzbRelease};
use unseenarr_core::permission::Permission;
use unseenarr_core::profile::{Item, Profile};
use unseenarr_core::quality::{Quality, SizeLimits};
use unseenarr_core::release;
use unseenarr_core::scoring::{self, ProtocolPreference, ReleaseRef};
use unseenarr_core::search::{CachedRelease, CachedTarget};
use unseenarr_core::torznab::{MovieQuery, Release as TorznabRelease, TorznabClient};
use utoipa::{IntoParams, ToSchema};

use crate::AppState;
use crate::access::{Require, SearchRun, ensure_root_folder_access};
use crate::auth::hex;
use crate::error::Problem;
use crate::indexer_backoff::{
    IndexerFailure, pace, record_failure, record_success, skipped_message,
};
use crate::proxy::indexer_client;

/// Supported indexer kinds.
const TORZNAB: &str = "torznab";
const NEWZNAB: &str = "newznab";

/// Setting for the minimum reported seeders of a torrent
/// (`docs/10-configuration.md`, `search.minimum_seeders`).
pub const MINIMUM_SEEDERS_KEY: &str = "search.minimum_seeders";
/// Default minimum seeders. `0` turns the check off.
pub const DEFAULT_MINIMUM_SEEDERS: i64 = 1;

/// Resolves `search.minimum_seeders`: the environment override
/// (`UNSEENARR_SETTING_SEARCH_MINIMUM_SEEDERS`) wins, then the settings
/// table, then the default. Negative values clamp to 0, which turns the
/// check off.
pub(crate) async fn minimum_seeders(state: &AppState) -> u32 {
    let value = if let Some(raw) = state.settings_overrides.get(MINIMUM_SEEDERS_KEY)
        && let Ok(value) = raw.expose().trim().parse::<i64>()
    {
        value
    } else {
        db::settings::get_i64(&state.db, MINIMUM_SEEDERS_KEY)
            .await
            .ok()
            .flatten()
            .unwrap_or(DEFAULT_MINIMUM_SEEDERS)
    };
    u32::try_from(value.max(0)).unwrap_or(u32::MAX)
}

/// Query of `GET /api/v1/movies/{id}/releases`.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub struct SearchParams {
    /// Movie profile attachment id (`profiles[].id`). Defaults to the movie's
    /// primary profile.
    profile_id: Option<i32>,
}

/// Why a release was rejected by the profile or movie rules.
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseRejection {
    /// Stable machine-readable rejection code, e.g. `quality_not_allowed`.
    pub code: String,
    /// Human-readable explanation.
    pub reason: String,
}

/// The factors used to rank a release (docs/07-release-scoring.md, "Scoring").
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseScore {
    /// 1-based position in the sorted list (1 is best).
    pub rank: u32,
    /// Position of the quality in the profile, higher is better. Absent when
    /// the quality is not listed in the profile.
    pub quality_rank: Option<u32>,
    /// Total custom format score for the profile.
    pub custom_format_score: i32,
    /// Revision number: 1 for a first release, 2 for PROPER/REPACK, and higher
    /// for subsequent revisions.
    pub revision: u8,
    /// Indexer priority (1 to 50; lower wins).
    pub indexer_priority: i32,
    /// Seeders on a log10 scale (`round(log10(seeders + 1))`).
    pub seeder_score: u32,
    /// Distance in bytes from the quality definition's preferred size, when
    /// both are known.
    pub preferred_size_distance: Option<u64>,
}

/// A custom format that matches a release.
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct MatchedFormat {
    pub name: String,
    /// The score the profile assigns to the format.
    pub score: i32,
}

/// One parsed and scored release returned from a manual search.
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Release {
    /// Short-lived cache reference id to pass to grab.
    pub id: String,
    pub guid: String,
    pub title: String,
    pub indexer_id: i32,
    pub indexer_name: String,
    /// Radarr quality id (`0` is `Unknown`).
    pub quality_id: i32,
    /// Radarr quality name, e.g. `Bluray-1080p`.
    pub quality_name: String,
    /// Size in bytes, if reported by the indexer.
    pub size: Option<u64>,
    pub seeders: Option<u32>,
    pub leechers: Option<u32>,
    /// UTC ISO 8601 publish timestamp, if reported by the indexer.
    pub published_at: Option<String>,
    /// Age in hours since `publishedAt`.
    pub age_hours: Option<f64>,
    /// Download protocol (`torrent`).
    pub protocol: String,
    /// Lowercase ISO 639-1 language codes (or `multi`) parsed from the title.
    pub languages: Vec<String>,
    pub release_group: Option<String>,
    pub edition: Option<String>,
    pub proper: bool,
    pub repack: bool,
    pub accepted: bool,
    /// Empty when `accepted` is true; otherwise every broken rule in order.
    pub rejections: Vec<ReleaseRejection>,
    /// The custom formats of the profile that match the release.
    pub custom_formats: Vec<MatchedFormat>,
    pub score: ReleaseScore,
}

/// A failure from one indexer during a manual search.
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct IndexerSearchError {
    pub indexer_id: i32,
    pub indexer_name: String,
    pub message: String,
    /// The instant until which the indexer is backed off, when this
    /// failure backed it off or it was skipped for an active back-off
    /// (issue #336). Absent for failures that carry no back-off.
    pub backoff_until: Option<String>,
    /// Consecutive failures behind the back-off, under the same rule.
    pub consecutive_failures: Option<i32>,
}

impl IndexerSearchError {
    pub(crate) fn plain(indexer_id: i32, indexer_name: String, message: String) -> Self {
        Self {
            indexer_id,
            indexer_name,
            message,
            backoff_until: None,
            consecutive_failures: None,
        }
    }

    /// The skip of an indexer that is backed off (issue #336).
    pub(crate) fn backed_off(model: &db::entities::indexers::Model, message: String) -> Self {
        Self {
            consecutive_failures: (model.consecutive_failures > 0)
                .then_some(model.consecutive_failures),
            backoff_until: model.backoff_until.clone(),
            ..Self::plain(model.id, model.name.clone(), message)
        }
    }
}

/// Result of a manual release search for one movie and one movie profile.
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct MovieReleases {
    pub movie_id: i32,
    pub movie_profile_id: i32,
    pub quality_profile_id: i32,
    /// Accepted releases first, then rejected releases, sorted best-first.
    pub releases: Vec<Release>,
    /// Per-indexer failures; a failing indexer does not fail the search.
    pub indexer_errors: Vec<IndexerSearchError>,
}

enum FetchedPayload {
    Torrent(TorznabRelease),
    Usenet(NzbRelease),
}

impl FetchedPayload {
    fn as_release_ref(&self) -> ReleaseRef<'_> {
        match self {
            Self::Torrent(r) => r.into(),
            Self::Usenet(r) => r.into(),
        }
    }
}

struct FetchedRelease {
    indexer_id: i32,
    indexer_name: String,
    indexer_priority: i32,
    indexer_tags: Vec<i32>,
    /// Retention in days the indexer advertises in its Newznab caps.
    indexer_retention_days: Option<u32>,
    payload: FetchedPayload,
}

struct IndexerOutcome {
    order: usize,
    indexer_id: i32,
    indexer_name: String,
    indexer_priority: i32,
    indexer_tags: Vec<i32>,
    result: Result<(Vec<FetchedPayload>, Option<u32>), IndexerFailure>,
}

fn failed(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "releases");
    Problem::internal()
}

/// Decodes the indexer flags stored on a download or file row. `None` means
/// the flags are unknown: a missing or unreadable column value.
pub(crate) fn stored_indexer_flags(value: Option<&serde_json::Value>) -> Option<Vec<i32>> {
    value?
        .as_array()?
        .iter()
        .map(|flag| flag.as_i64().and_then(|value| i32::try_from(value).ok()))
        .collect()
}

fn existing_file_name(file: &movie_files::Model) -> &str {
    file.scene_name.as_deref().unwrap_or_else(|| {
        file.relative_path
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(&file.relative_path)
    })
}

fn existing_file_decision_info(
    file: &movie_files::Model,
    movie_year: i32,
    original_language: Option<&str>,
    scored_formats: &[ScoredFormat],
) -> scoring::Existing {
    let name = existing_file_name(file);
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
    let stored_flags = stored_indexer_flags(file.indexer_flags.as_ref());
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
    let custom_format_score = custom_format::score_release(scored_formats, &info);
    scoring::Existing {
        quality: Quality::from_id(file.quality_id).unwrap_or(Quality::Unknown),
        version: parsed.version,
        custom_format_score,
        indexer_flags_known: stored_flags.is_some(),
    }
}

/// The profile facts a release is judged against, shared by the manual search
/// and the RSS sync.
pub(crate) struct ScoringInput {
    pub movie_profile_id: i32,
    pub quality_profile_id: i32,
    pub profile: Profile,
    pub upgrade_allowed: bool,
    pub scored_formats: Vec<ScoredFormat>,
    pub size_limits: HashMap<Quality, SizeLimits>,
    pub existing: Option<scoring::Existing>,
    /// Release titles on the movie's blocklist.
    pub blocklisted: Vec<String>,
    /// Minimum reported seeders for a torrent (`search.minimum_seeders`).
    pub minimum_seeders: u32,
    /// Effective protocol preference: the profile preference resolved
    /// against the global setting.
    pub protocol_preference: ProtocolPreference,
    /// Configured Usenet retention limit, or `None` for no limit.
    pub retention_days: Option<u32>,
}

/// The scored custom formats of one quality profile, each with its media
/// kind from the stored row. A format with unreadable specifications is
/// skipped with a warning, as a stored row this old should not fail a
/// search.
pub(crate) async fn scored_formats_for_profile(
    state: &AppState,
    quality_profile_id: i32,
) -> Result<Vec<ScoredFormat>, Problem> {
    let entries = db::profiles::scored_custom_formats(&state.db, quality_profile_id)
        .await
        .map_err(failed)?;
    Ok(entries
        .into_iter()
        .filter_map(|entry| {
            let specifications: Vec<Specification> =
                match serde_json::from_value(entry.custom_format.specifications) {
                    Ok(specs) => specs,
                    Err(error) => {
                        tracing::warn!(
                            custom_format_id = entry.custom_format.id,
                            %error,
                            "skipping custom format with unreadable specifications"
                        );
                        return None;
                    }
                };
            Some(ScoredFormat {
                format: CustomFormat {
                    include_custom_format_when_renaming: entry.custom_format.include_when_renaming,
                    name: entry.custom_format.name,
                    kind: MediaKind::parse(&entry.custom_format.media_kind).unwrap_or_default(),
                    specifications,
                },
                score: entry.score,
            })
        })
        .collect())
}

/// Resolves the movie profile (the given one, else the primary), its quality
/// profile, custom formats, size limits and existing file.
pub(crate) async fn scoring_input(
    state: &AppState,
    movie: &db::movies::Movie,
    profile_id: Option<i32>,
) -> Result<ScoringInput, Problem> {
    let selected_profile = match profile_id {
        Some(profile_id) => movie
            .profiles
            .iter()
            .find(|profile| profile.id == profile_id)
            .ok_or_else(|| Problem::validation("profileId", "must be a profile of this movie"))?,
        None => movie
            .profiles
            .iter()
            .find(|profile| profile.is_primary)
            .or_else(|| movie.profiles.first())
            .ok_or_else(|| failed("movie has no quality profile"))?,
    };

    let quality_profile_model = db::profiles::find(&state.db, selected_profile.quality_profile_id)
        .await
        .map_err(failed)?
        .ok_or_else(|| failed("movie profile references missing quality profile"))?;
    let quality_profile_id = quality_profile_model.id;
    let upgrade_allowed = quality_profile_model.upgrade_allowed;
    let profile_items: Vec<Item> =
        serde_json::from_value(quality_profile_model.items).map_err(failed)?;
    let profile = Profile {
        name: quality_profile_model.name,
        items: profile_items,
        cutoff_quality_id: quality_profile_model.cutoff_quality_id,
        language: quality_profile_model.language,
        min_format_score: quality_profile_model.min_format_score,
        cutoff_format_score: quality_profile_model.cutoff_format_score,
        min_upgrade_format_score: quality_profile_model.min_upgrade_format_score,
    };

    let scored_formats = scored_formats_for_profile(state, quality_profile_id).await?;

    let size_limits: HashMap<Quality, SizeLimits> = db::quality_definitions::list(&state.db)
        .await
        .map_err(failed)?
        .into_iter()
        .filter_map(|row| {
            let quality = Quality::from_id(row.quality_id)?;
            Some((
                quality,
                SizeLimits {
                    min: row.min_size,
                    preferred: row.preferred_size,
                    max: row.max_size,
                },
            ))
        })
        .collect();

    let existing = match selected_profile.file_id {
        Some(file_id) => db::movies::find_file(&state.db, movie.model.id, file_id)
            .await
            .map_err(failed)?
            .map(|file| {
                existing_file_decision_info(
                    &file,
                    movie.model.year,
                    movie.model.original_language.as_deref(),
                    &scored_formats,
                )
            }),
        None => None,
    };

    let blocklisted = db::downloads::list_blocklist_for_movie(&state.db, movie.model.id)
        .await
        .map_err(failed)?
        .into_iter()
        .map(|row| row.release_title_normalized)
        .collect();
    let minimum_seeders = minimum_seeders(state).await;

    let profile_preference = match quality_profile_model.protocol_preference.as_deref() {
        Some(raw) => match ProtocolPreference::parse(raw) {
            Some(preference) => Some(preference),
            None => {
                tracing::warn!(
                    quality_profile_id,
                    value = %raw,
                    "stored protocol_preference is unreadable; inheriting the global setting"
                );
                None
            }
        },
        None => None,
    };
    let protocol_preference = ProtocolPreference::resolve(
        profile_preference,
        crate::scoring_settings::protocol_preference(state).await,
    );
    let retention_days = crate::scoring_settings::retention_days(state).await;

    Ok(ScoringInput {
        movie_profile_id: selected_profile.id,
        quality_profile_id,
        profile,
        upgrade_allowed,
        scored_formats,
        size_limits,
        existing,
        blocklisted,
        minimum_seeders,
        protocol_preference,
        retention_days,
    })
}

/// Queries all enabled indexers in parallel for releases of a movie, parses
/// and scores each result against one of the movie's quality profiles, and
/// caches the results so a grab can reference them by id.
#[utoipa::path(
    get,
    path = "/api/v1/movies/{id}/releases",
    tag = "releases",
    params(
        ("id" = i32, Path, description = "Movie id"),
        SearchParams,
    ),
    responses(
        (status = 200, description = "Scored releases and per-indexer errors", body = MovieReleases),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such movie", body = Problem),
        (status = 422, description = "Invalid profileId", body = Problem),
    )
)]
pub async fn search_movie(
    caller: Require<SearchRun>,
    State(state): State<AppState>,
    Path(id): Path<i32>,
    Query(params): Query<SearchParams>,
) -> Result<Json<MovieReleases>, Problem> {
    let movie = db::movies::find(&state.db, id)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)?;
    ensure_root_folder_access(
        &state,
        &caller,
        Permission::SearchRun,
        movie.model.root_folder_id,
    )
    .await?;

    let actor = crate::events::actor_of(&caller);
    let result = search_movie_profile(state, movie, params.profile_id, &actor).await?;
    Ok(Json(result))
}

/// Queries all enabled indexers in parallel for releases of one movie profile
/// (the given one, else the primary), parses and scores each result, and
/// caches the results so a grab can reference them by id.
///
/// The caller checks access; the scheduler uses this too.
pub(crate) async fn search_movie_profile(
    state: AppState,
    movie: db::movies::Movie,
    profile_id: Option<i32>,
    actor: &str,
) -> Result<MovieReleases, Problem> {
    let scoring_input = scoring_input(&state, &movie, profile_id).await?;

    let enabled_indexers: Vec<_> = db::indexers::list(&state.db)
        .await
        .map_err(failed)?
        .into_iter()
        .filter(|indexer| indexer.model.enabled)
        .collect();

    let proxied_client = if enabled_indexers.iter().any(|i| i.model.use_proxy) {
        Some(indexer_client(&state, true).await)
    } else {
        None
    };
    let direct_client = if enabled_indexers.iter().any(|i| !i.model.use_proxy) {
        Some(indexer_client(&state, false).await)
    } else {
        None
    };

    let mut ordered_errors: Vec<(usize, IndexerSearchError)> = Vec::new();
    let mut join_set: JoinSet<IndexerOutcome> = JoinSet::new();
    let backoff_now = Utc::now();

    for (order, indexer) in enabled_indexers.into_iter().enumerate() {
        let model = indexer.model;
        let kind = model.kind.clone();
        if !matches!(kind.as_str(), TORZNAB | NEWZNAB) {
            ordered_errors.push((
                order,
                IndexerSearchError::plain(
                    model.id,
                    model.name,
                    format!("unsupported indexer kind `{kind}`"),
                ),
            ));
            continue;
        }
        // A backed-off indexer is not hit at all (issue #336); the skip
        // itself is not a failure and does not extend the back-off.
        if let Some(message) = skipped_message(&model, backoff_now) {
            ordered_errors.push((order, IndexerSearchError::backed_off(&model, message)));
            continue;
        }
        let api_key = match decrypt(&state.secrets, &model.api_key) {
            Ok(key) => key,
            Err(_) => {
                ordered_errors.push((
                    order,
                    IndexerSearchError::plain(
                        model.id,
                        model.name,
                        "The stored API key cannot be read; enter it again".to_owned(),
                    ),
                ));
                continue;
            }
        };
        let categories: Vec<i32> = match serde_json::from_value(model.categories) {
            Ok(categories) => categories,
            Err(_) => {
                ordered_errors.push((
                    order,
                    IndexerSearchError::plain(
                        model.id,
                        model.name,
                        "The stored categories could not be read".to_owned(),
                    ),
                ));
                continue;
            }
        };
        let client_res = if model.use_proxy {
            proxied_client.as_ref().expect("built for proxied indexers")
        } else {
            direct_client.as_ref().expect("built for direct indexers")
        };
        let http = match client_res {
            Ok(http) => http.clone(),
            Err(problem) => {
                ordered_errors.push((
                    order,
                    IndexerSearchError::plain(
                        model.id,
                        model.name,
                        problem
                            .detail
                            .clone()
                            .unwrap_or_else(|| problem.title.clone()),
                    ),
                ));
                continue;
            }
        };

        let indexer_id = model.id;
        let indexer_name = model.name;
        let indexer_url = model.url;
        let indexer_priority = model.priority;
        let (min_delay, pacer) = pace(&state, indexer_id, model.minimum_delay_seconds);
        let indexer_tags = indexer.tags;
        let tmdb_id = Some(movie.model.tmdb_id);
        let imdb_id = movie.model.imdb_id.clone();
        let title = movie.model.title.clone();
        let year = Some(movie.model.year);
        let caps_cache = state.indexer_caps.clone();

        join_set.spawn(async move {
            let result = match kind.as_str() {
                NEWZNAB => {
                    let query = NewznabMovieQuery {
                        tmdb_id,
                        imdb_id,
                        title,
                        year,
                        categories,
                    };
                    let client = NewznabClient::new(http, &indexer_url, api_key.expose())
                        .with_min_delay(min_delay, pacer.clone());
                    async {
                        let caps = caps_cache
                            .newznab_caps(
                                indexer_id,
                                &indexer_url,
                                &kind,
                                api_key.expose(),
                                &client,
                            )
                            .await?;
                        let retention_days = caps.retention_days;
                        let items = client.search_movie(&caps, &query).await?;
                        Ok::<_, unseenarr_core::newznab::NewznabError>((items, retention_days))
                    }
                    .await
                    .map(|(items, retention_days)| {
                        (
                            items.into_iter().map(FetchedPayload::Usenet).collect(),
                            retention_days,
                        )
                    })
                    .map_err(|error| IndexerFailure::from_newznab(&error))
                }
                _ => {
                    let query = MovieQuery {
                        tmdb_id,
                        imdb_id,
                        title,
                        year,
                        categories,
                    };
                    let client = TorznabClient::new(http, &indexer_url, api_key.expose())
                        .with_min_delay(min_delay, pacer);
                    async {
                        let caps = caps_cache
                            .torznab_caps(
                                indexer_id,
                                &indexer_url,
                                &kind,
                                api_key.expose(),
                                &client,
                            )
                            .await?;
                        client.search_movie(&caps, &query).await
                    }
                    .await
                    .map(|items| {
                        (
                            items.into_iter().map(FetchedPayload::Torrent).collect(),
                            None,
                        )
                    })
                    .map_err(|error| IndexerFailure::from_torznab(&error))
                }
            };
            IndexerOutcome {
                order,
                indexer_id,
                indexer_name,
                indexer_priority,
                indexer_tags,
                result,
            }
        });
    }

    let mut fetched_batches: Vec<(usize, Vec<FetchedRelease>)> = Vec::new();
    while let Some(joined) = join_set.join_next().await {
        match joined {
            Ok(outcome) => match outcome.result {
                Ok((found, retention_days)) => {
                    record_success(&state, outcome.indexer_id).await;
                    let batch = found
                        .into_iter()
                        .map(|payload| FetchedRelease {
                            indexer_id: outcome.indexer_id,
                            indexer_name: outcome.indexer_name.clone(),
                            indexer_priority: outcome.indexer_priority,
                            indexer_tags: outcome.indexer_tags.clone(),
                            indexer_retention_days: retention_days,
                            payload,
                        })
                        .collect();
                    fetched_batches.push((outcome.order, batch));
                }
                Err(failure) => {
                    tracing::warn!(
                        indexer_id = outcome.indexer_id,
                        indexer = %outcome.indexer_name,
                        error = %failure.message,
                        "indexer search failed"
                    );
                    let recorded = record_failure(&state, outcome.indexer_id, &failure).await;
                    let mut error = IndexerSearchError::plain(
                        outcome.indexer_id,
                        outcome.indexer_name,
                        failure.message,
                    );
                    if let Some((failures, until)) = recorded {
                        error.consecutive_failures = Some(failures);
                        error.backoff_until = until;
                    }
                    ordered_errors.push((outcome.order, error));
                }
            },
            Err(error) => {
                tracing::error!(%error, "indexer search task failed");
            }
        }
    }

    fetched_batches.sort_by_key(|(order, _)| *order);
    let fetched: Vec<FetchedRelease> = fetched_batches
        .into_iter()
        .flat_map(|(_, batch)| batch)
        .collect();

    ordered_errors.sort_by_key(|(order, _)| *order);
    let indexer_errors: Vec<IndexerSearchError> =
        ordered_errors.into_iter().map(|(_, error)| error).collect();

    let now = Utc::now();
    let scoring_ctx = scoring::Context {
        movie: scoring::Movie {
            title: &movie.model.title,
            year: u16::try_from(movie.model.year).ok(),
            runtime_minutes: movie
                .model
                .runtime
                .and_then(|minutes| u32::try_from(minutes).ok()),
            original_language: movie.model.original_language.as_deref(),
            tags: &movie.tags,
        },
        profile: &scoring_input.profile,
        upgrade_allowed: scoring_input.upgrade_allowed,
        size_limits: &scoring_input.size_limits,
        custom_formats: &scoring_input.scored_formats,
        existing: scoring_input.existing,
        blocklisted: &scoring_input.blocklisted,
        protocol_preference: scoring_input.protocol_preference,
        retention_days: scoring_input.retention_days,
        minimum_seeders: scoring_input.minimum_seeders,
        now: Some(now),
    };

    let ranked = scoring::rank_entries(
        &scoring_ctx,
        fetched.iter().map(|item| {
            let candidate = scoring::Candidate {
                release: item.payload.as_release_ref(),
                indexer_priority: item.indexer_priority,
                indexer_tags: &item.indexer_tags,
                indexer_retention_days: item.indexer_retention_days,
            };
            (item, candidate)
        }),
    );

    let now_secs = now.timestamp();
    let mut releases = Vec::with_capacity(ranked.len());
    let mut cache_entries = Vec::with_capacity(ranked.len());

    for (index, (fetched_item, decision)) in ranked.into_iter().enumerate() {
        let release_id = hex(&rand::random::<[u8; 16]>());
        let raw = decision.candidate.release;
        let accepted = decision.accepted();
        let protocol = decision.protocol().as_str().to_owned();
        let (download_url, magnet_url, info_hash, seeders, leechers) = match raw {
            ReleaseRef::Torrent(torrent) => {
                let leechers = torrent
                    .peers
                    .zip(torrent.seeders)
                    .map(|(peers, seeders)| peers.saturating_sub(seeders));
                (
                    torrent.download_url.clone(),
                    torrent.magnet_url.clone(),
                    torrent.info_hash.clone(),
                    torrent.seeders,
                    leechers,
                )
            }
            ReleaseRef::Usenet(nzb) => (Some(nzb.download_url.clone()), None, None, None, None),
        };
        let published = raw.published();
        let published_at = published.map(|dt| dt.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string());
        let age_hours = published.map(|dt| {
            let elapsed = (now_secs - dt.timestamp()).max(0);
            elapsed as f64 / 3600.0
        });
        let languages = decision
            .parsed
            .languages
            .iter()
            .map(|language| language.code().to_owned())
            .collect();
        let rejections = decision
            .rejections
            .iter()
            .map(|rejection| ReleaseRejection {
                code: rejection.code().to_owned(),
                reason: rejection.reason().to_owned(),
            })
            .collect();
        let custom_formats = decision
            .matched_formats()
            .iter()
            .map(|(name, score)| MatchedFormat {
                name: name.clone(),
                score: *score,
            })
            .collect();
        let custom_format_score = decision.custom_format_score();
        let score = ReleaseScore {
            rank: u32::try_from(index + 1).unwrap_or(u32::MAX),
            quality_rank: decision
                .quality_rank()
                .and_then(|rank| u32::try_from(rank).ok()),
            custom_format_score,
            revision: decision.parsed.version,
            indexer_priority: fetched_item.indexer_priority,
            seeder_score: decision.seeder_score(),
            preferred_size_distance: decision.preferred_distance(),
        };

        cache_entries.push((
            release_id.clone(),
            CachedRelease {
                target: CachedTarget::Movie {
                    movie_id: movie.model.id,
                    movie_profile_id: scoring_input.movie_profile_id,
                },
                indexer_id: fetched_item.indexer_id,
                indexer_name: fetched_item.indexer_name.clone(),
                guid: raw.guid().to_owned(),
                title: raw.title().to_owned(),
                indexer_flags: raw.indexer_flags().to_vec(),
                download_url,
                magnet_url,
                info_hash,
                size: raw.size(),
                quality_id: decision.quality.id(),
                custom_format_score,
                protocol: protocol.clone(),
                accepted,
            },
        ));

        releases.push(Release {
            id: release_id,
            guid: raw.guid().to_owned(),
            title: raw.title().to_owned(),
            indexer_id: fetched_item.indexer_id,
            indexer_name: fetched_item.indexer_name.clone(),
            quality_id: decision.quality.id(),
            quality_name: decision.quality.name().to_owned(),
            size: raw.size(),
            seeders,
            leechers,
            published_at,
            age_hours,
            protocol,
            languages,
            release_group: decision.parsed.release_group,
            edition: decision.parsed.edition,
            proper: decision.parsed.proper,
            repack: decision.parsed.repack,
            accepted,
            rejections,
            custom_formats,
            score,
        });
    }

    state.search_cache.insert_batch(cache_entries);

    if !releases.iter().any(|release| release.accepted) {
        crate::events::emit(
            &state,
            "search.empty",
            serde_json::json!({
                "movieId": movie.model.id,
                "movieTitle": movie.model.title,
                "tmdbId": movie.model.tmdb_id,
                "movieProfileId": scoring_input.movie_profile_id,
                "qualityProfileId": scoring_input.quality_profile_id,
                "releases": releases.len(),
                "indexerErrors": indexer_errors.len(),
            }),
            actor,
            None,
        )
        .await;
    }

    Ok(MovieReleases {
        movie_id: movie.model.id,
        movie_profile_id: scoring_input.movie_profile_id,
        quality_profile_id: scoring_input.quality_profile_id,
        releases,
        indexer_errors,
    })
}
