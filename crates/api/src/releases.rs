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
use unseenarr_core::grouping::{self, SourceFacts};
use unseenarr_core::indexer::{INDEXER_FLAG_FREELEECH, IndexerError, IndexerRelease, MovieQuery};
use unseenarr_core::permission::Permission;
use unseenarr_core::profile::{Item, Profile};
use unseenarr_core::quality::{Quality, SizeLimits};
use unseenarr_core::release;
use unseenarr_core::scoring::{self, ProtocolPreference, ReleaseRef};
use unseenarr_core::search::{CachedRelease, CachedTarget};
use utoipa::{IntoParams, ToSchema};

use crate::AppState;
use crate::access::{Require, SearchRun, ensure_root_folder_access};
use crate::auth::hex;
use crate::error::Problem;
use crate::indexer_backoff::{IndexerFailure, record_failure, record_success, skipped_message};
use crate::indexer_factory::IndexerFactory;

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

/// One indexer source of a grouped release.
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseSource {
    /// Short-lived cache reference id to grab this source.
    pub id: String,
    pub guid: String,
    pub indexer_id: i32,
    pub indexer_name: String,
    /// Size in bytes, if reported by the indexer.
    pub size: Option<u64>,
    pub seeders: Option<u32>,
    pub leechers: Option<u32>,
    /// Whether the indexer marks this source freeleech.
    pub freeleech: bool,
    /// Whether scoring accepted this source.
    pub accepted: bool,
    /// Empty when `accepted` is true; otherwise every broken rule in order.
    pub rejections: Vec<ReleaseRejection>,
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
    /// Every indexer source of the release, the chosen source first.
    pub sources: Vec<ReleaseSource>,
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
    /// The instant the query limit opens again, when this skip came from a
    /// reached query limit (issue #724).
    pub available_again: Option<String>,
}

impl IndexerSearchError {
    pub(crate) fn plain(indexer_id: i32, indexer_name: String, message: String) -> Self {
        Self {
            indexer_id,
            indexer_name,
            message,
            backoff_until: None,
            consecutive_failures: None,
            available_again: None,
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

    /// The skip of an indexer whose query limit is reached (issue #724).
    pub(crate) fn limit_reached(
        model: &db::entities::indexers::Model,
        limit: crate::indexer_limits::LimitReached,
    ) -> Self {
        Self {
            available_again: Some(limit.available_again),
            ..Self::plain(model.id, model.name.clone(), limit.message)
        }
    }
}

pub(crate) fn release_source(
    id: String,
    payload: &IndexerRelease,
    indexer_id: i32,
    indexer_name: &str,
    accepted: bool,
    rejections: Vec<ReleaseRejection>,
) -> ReleaseSource {
    ReleaseSource {
        id,
        guid: payload.guid.clone(),
        indexer_id,
        indexer_name: indexer_name.to_owned(),
        size: payload.size,
        seeders: payload.seeders,
        leechers: payload.leechers(),
        freeleech: payload.indexer_flags.contains(&INDEXER_FLAG_FREELEECH),
        accepted,
        rejections,
    }
}

/// Maps scoring rejections into the API form, in the order scoring broke the
/// rules.
pub(crate) fn release_rejections(rejections: &[scoring::Rejection]) -> Vec<ReleaseRejection> {
    rejections
        .iter()
        .map(|rejection| ReleaseRejection {
            code: rejection.code().to_owned(),
            reason: rejection.reason().to_owned(),
        })
        .collect()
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

struct FetchedRelease {
    indexer_id: i32,
    indexer_name: String,
    indexer_priority: i32,
    indexer_tags: Vec<i32>,
    /// Retention in days the indexer advertises in its Newznab caps.
    indexer_retention_days: Option<u32>,
    /// The indexer's minimum seeders (issue #725).
    indexer_minimum_seeders: Option<u32>,
    payload: IndexerRelease,
}

struct IndexerOutcome {
    order: usize,
    indexer_id: i32,
    indexer_name: String,
    indexer_priority: i32,
    indexer_tags: Vec<i32>,
    indexer_minimum_seeders: Option<u32>,
    result: Result<(Vec<IndexerRelease>, Option<u32>), IndexerFailure>,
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

/// The scoring input needed to decide whether a movie file is below the
/// profile cutoff.
pub(crate) struct WantedMovieInput {
    pub profile: Profile,
    pub upgrade_allowed: bool,
    pub existing: Option<scoring::Existing>,
}

/// The scoring inputs shared by every movie of one request: the stored movie
/// quality profiles, scoring settings, size limits and minimum seeders.
/// Loading them once avoids repeating the same global queries for each movie,
/// while scored custom formats are cached per quality profile as they are
/// first needed.
pub(crate) struct MovieScoringGlobals {
    models: Vec<db::entities::quality_profiles::Model>,
    global_protocol: ProtocolPreference,
    retention_days: Option<u32>,
    shared_size_limits: HashMap<Quality, SizeLimits>,
    profile_size_limits: HashMap<i32, HashMap<Quality, SizeLimits>>,
    minimum_seeders: u32,
}

struct MovieProfileFacts {
    quality_profile_id: i32,
    profile: Profile,
    upgrade_allowed: bool,
    scored_formats: Vec<ScoredFormat>,
    size_limits: HashMap<Quality, SizeLimits>,
    protocol_preference: ProtocolPreference,
}

impl MovieScoringGlobals {
    pub(crate) async fn load(state: &AppState) -> Result<Self, Problem> {
        let models = db::profiles::list_all(&state.db).await.map_err(failed)?;
        let global_protocol = crate::scoring_settings::protocol_preference(state).await;
        let retention_days = crate::scoring_settings::retention_days(state).await;
        let shared_rows =
            db::quality_definitions::list_for_kind(&state.db, db::quality_definitions::MOVIE)
                .await
                .map_err(failed)?;
        let shared_size_limits = crate::profiles::effective_size_limits(&shared_rows, &[]);
        let profile_size_limits = models
            .iter()
            .map(|model| {
                let overrides = crate::profiles::stored_quality_sizes(model.quality_sizes.as_ref());
                (
                    model.id,
                    crate::profiles::effective_size_limits(&shared_rows, &overrides),
                )
            })
            .collect();
        let minimum_seeders = minimum_seeders(state).await;
        Ok(Self {
            models,
            global_protocol,
            retention_days,
            shared_size_limits,
            profile_size_limits,
            minimum_seeders,
        })
    }

    async fn profile_facts(
        &self,
        state: &AppState,
        quality_profile_id: i32,
        format_cache: &mut HashMap<i32, Vec<ScoredFormat>>,
    ) -> Result<MovieProfileFacts, Problem> {
        let model = self
            .models
            .iter()
            .find(|model| model.id == quality_profile_id)
            .ok_or_else(|| failed("movie profile references missing quality profile"))?;
        let profile_items: Vec<Item> =
            serde_json::from_value(model.items.clone()).map_err(failed)?;
        let profile = Profile {
            name: model.name.clone(),
            items: profile_items,
            cutoff_quality_id: model.cutoff_quality_id,
            language: model.language.clone(),
            min_format_score: model.min_format_score,
            cutoff_format_score: model.cutoff_format_score,
            min_upgrade_format_score: model.min_upgrade_format_score,
        };
        let profile_preference = match model.protocol_preference.as_deref() {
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
        let upgrade_allowed = model.upgrade_allowed;
        let scored_formats = match format_cache.entry(quality_profile_id) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.get().clone(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let formats = scored_formats_for_profile(state, quality_profile_id).await?;
                entry.insert(formats).clone()
            }
        };
        let size_limits = self
            .profile_size_limits
            .get(&quality_profile_id)
            .cloned()
            .unwrap_or_else(|| self.shared_size_limits.clone());
        let protocol_preference =
            ProtocolPreference::resolve(profile_preference, self.global_protocol);
        Ok(MovieProfileFacts {
            quality_profile_id,
            profile,
            upgrade_allowed,
            scored_formats,
            size_limits,
            protocol_preference,
        })
    }

    /// The full scoring input of one movie profile, resolving its existing
    /// file and blocklist.
    pub(crate) async fn input(
        &self,
        state: &AppState,
        movie: &db::movies::Movie,
        profile_id: Option<i32>,
        format_cache: &mut HashMap<i32, Vec<ScoredFormat>>,
    ) -> Result<ScoringInput, Problem> {
        let selected_profile = match profile_id {
            Some(profile_id) => movie
                .profiles
                .iter()
                .find(|profile| profile.id == profile_id)
                .ok_or_else(|| {
                    Problem::validation("profileId", "must be a profile of this movie")
                })?,
            None => movie
                .profiles
                .iter()
                .find(|profile| profile.is_primary)
                .or_else(|| movie.profiles.first())
                .ok_or_else(|| failed("movie has no quality profile"))?,
        };
        let facts = self
            .profile_facts(state, selected_profile.quality_profile_id, format_cache)
            .await?;
        let existing = match selected_profile.file_id {
            Some(file_id) => db::movies::find_file(&state.db, movie.model.id, file_id)
                .await
                .map_err(failed)?
                .map(|file| {
                    existing_file_decision_info(
                        &file,
                        movie.model.year,
                        movie.model.original_language.as_deref(),
                        &facts.scored_formats,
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
        Ok(ScoringInput {
            movie_profile_id: selected_profile.id,
            quality_profile_id: facts.quality_profile_id,
            profile: facts.profile,
            upgrade_allowed: facts.upgrade_allowed,
            scored_formats: facts.scored_formats,
            size_limits: facts.size_limits,
            existing,
            blocklisted,
            minimum_seeders: self.minimum_seeders,
            protocol_preference: facts.protocol_preference,
            retention_days: self.retention_days,
        })
    }

    /// The scoring facts needed to decide whether the profile has a file
    /// below its cutoff, using a file row the caller already loaded.
    pub(crate) async fn wanted_input(
        &self,
        state: &AppState,
        movie: &db::movies::Movie,
        profile: &db::movies::ProfileLink,
        file: Option<&movie_files::Model>,
        format_cache: &mut HashMap<i32, Vec<ScoredFormat>>,
    ) -> Result<WantedMovieInput, Problem> {
        let facts = self
            .profile_facts(state, profile.quality_profile_id, format_cache)
            .await?;
        let existing = file.map(|file| {
            existing_file_decision_info(
                file,
                movie.model.year,
                movie.model.original_language.as_deref(),
                &facts.scored_formats,
            )
        });
        Ok(WantedMovieInput {
            profile: facts.profile,
            upgrade_allowed: facts.upgrade_allowed,
            existing,
        })
    }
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
    let globals = MovieScoringGlobals::load(state).await?;
    let mut format_cache = HashMap::new();
    globals
        .input(state, movie, profile_id, &mut format_cache)
        .await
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
    let result = search_movie_profile(
        state,
        movie,
        params.profile_id,
        db::indexers::SearchKind::Interactive,
        &actor,
    )
    .await?;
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
    search_kind: db::indexers::SearchKind,
    actor: &str,
) -> Result<MovieReleases, Problem> {
    let scoring_input = scoring_input(&state, &movie, profile_id).await?;
    let now = Utc::now();

    let enabled_indexers: Vec<_> = db::indexers::list(&state.db)
        .await
        .map_err(failed)?
        .into_iter()
        .filter(|indexer| search_kind.allowed(&indexer.model))
        .collect();

    let proxy_ids: Vec<_> = enabled_indexers.iter().map(|i| i.model.proxy_id).collect();
    let factory = IndexerFactory::new(&state, proxy_ids).await;
    let source = db::indexer_history::Source::from(search_kind);
    let ranking = matches!(search_kind, db::indexers::SearchKind::Automatic)
        && crate::indexer_ranking::enabled(&state).await;
    let groups = if ranking {
        crate::indexer_ranking::plan(
            &state,
            &enabled_indexers,
            db::indexer_ranking::MediaKind::Movie,
            &scoring_input.profile,
            now,
        )
        .await
    } else {
        vec![(0..enabled_indexers.len()).collect()]
    };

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

    let mut ordered_errors: Vec<(usize, IndexerSearchError)> = Vec::new();
    let mut fetched: Vec<FetchedRelease> = Vec::new();
    let mut attempted: HashMap<i32, usize> = HashMap::new();
    let backoff_now = now;

    for (group_index, group) in groups.iter().enumerate() {
        let mut join_set: JoinSet<IndexerOutcome> = JoinSet::new();
        for &index_pos in group {
            let order = index_pos;
            let indexer = &enabled_indexers[index_pos];
            let model = &indexer.model;
            if let Err(error) = IndexerFactory::check_kind(&model.kind) {
                if ranking {
                    crate::indexer_ranking::log_skip(
                        model,
                        &format!("cannot be used: {}", error.message()),
                    );
                }
                ordered_errors.push((
                    order,
                    IndexerSearchError::plain(model.id, model.name.clone(), error.message()),
                ));
                continue;
            }
            // A backed-off indexer is not hit at all (issue #336); the skip
            // itself is not a failure and does not extend the back-off.
            if let Some(message) = skipped_message(model, backoff_now) {
                if ranking {
                    crate::indexer_ranking::log_skip(model, &message);
                }
                ordered_errors.push((order, IndexerSearchError::backed_off(model, message)));
                continue;
            }
            let api_key = match decrypt(&state.secrets, &model.api_key) {
                Ok(key) => key,
                Err(_) => {
                    let message = "The stored API key cannot be read; enter it again";
                    if ranking {
                        crate::indexer_ranking::log_skip(model, message);
                    }
                    ordered_errors.push((
                        order,
                        IndexerSearchError::plain(model.id, model.name.clone(), message.to_owned()),
                    ));
                    continue;
                }
            };
            let categories: Vec<i32> = match serde_json::from_value(model.categories.clone()) {
                Ok(categories) => categories,
                Err(_) => {
                    let message = "The stored categories could not be read";
                    if ranking {
                        crate::indexer_ranking::log_skip(model, message);
                    }
                    ordered_errors.push((
                        order,
                        IndexerSearchError::plain(model.id, model.name.clone(), message.to_owned()),
                    ));
                    continue;
                }
            };
            let client = match factory.build(&state, model, api_key.expose()) {
                Ok(client) => client,
                Err(error) => {
                    if ranking {
                        crate::indexer_ranking::log_skip(model, &error.message());
                    }
                    ordered_errors.push((
                        order,
                        IndexerSearchError::plain(model.id, model.name.clone(), error.message()),
                    ));
                    continue;
                }
            };
            let limit = if ranking {
                crate::indexer_limits::reserve_automatic_query(&state, model, true)
            } else {
                crate::indexer_limits::reserve_query(&state, model)
            };
            if let Some(limit) = limit {
                if ranking {
                    crate::indexer_ranking::log_skip(model, &limit.message);
                }
                ordered_errors.push((order, IndexerSearchError::limit_reached(model, limit)));
                continue;
            }

            let indexer_id = model.id;
            let indexer_name = model.name.clone();
            let client = crate::indexer_history::recorded_client(
                state.indexer_history.clone(),
                client,
                indexer_id,
                indexer_name.clone(),
                source,
            );
            let indexer_url = model.url.clone();
            let indexer_kind = model.kind.clone();
            let stored_key = model.api_key.clone();
            let indexer_priority = model.priority;
            let indexer_tags = indexer.tags.clone();
            let indexer_minimum_seeders = model
                .minimum_seeders
                .and_then(|value| u32::try_from(value).ok());
            let tmdb_id = Some(movie.model.tmdb_id);
            let imdb_id = movie.model.imdb_id.clone();
            let title = movie.model.title.clone();
            let year = Some(movie.model.year);
            let caps_cache = state.indexer_caps.clone();
            attempted.insert(indexer_id, 0);

            join_set.spawn(async move {
                let query = MovieQuery {
                    tmdb_id,
                    imdb_id,
                    title,
                    year,
                    categories,
                };
                let result = async {
                    let caps = caps_cache
                        .caps(
                            indexer_id,
                            &indexer_url,
                            &indexer_kind,
                            &stored_key,
                            client.as_ref(),
                        )
                        .await?;
                    let retention_days = caps.retention_days;
                    let items = client.search_movie(&caps, &query).await?;
                    Ok::<_, IndexerError>((items, retention_days))
                }
                .await
                .map_err(|error| IndexerFailure::from_indexer(&error));
                IndexerOutcome {
                    order,
                    indexer_id,
                    indexer_name,
                    indexer_priority,
                    indexer_tags,
                    indexer_minimum_seeders,
                    result,
                }
            });
        }

        let mut group_batches: Vec<(usize, Vec<FetchedRelease>)> = Vec::new();
        while let Some(joined) = join_set.join_next().await {
            match joined {
                Ok(outcome) => match outcome.result {
                    Ok((found, retention_days)) => {
                        attempted.insert(outcome.indexer_id, found.len());
                        record_success(&state, outcome.indexer_id).await;
                        let batch = found
                            .into_iter()
                            .map(|payload| FetchedRelease {
                                indexer_id: outcome.indexer_id,
                                indexer_name: outcome.indexer_name.clone(),
                                indexer_priority: outcome.indexer_priority,
                                indexer_tags: outcome.indexer_tags.clone(),
                                indexer_retention_days: retention_days,
                                indexer_minimum_seeders: outcome.indexer_minimum_seeders,
                                payload,
                            })
                            .collect();
                        group_batches.push((outcome.order, batch));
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
        group_batches.sort_by_key(|(order, _)| *order);
        for (_, batch) in group_batches {
            fetched.extend(batch);
        }
        if ranking && group_index + 1 < groups.len() {
            let decisions = scoring::rank_entries(
                &scoring_ctx,
                fetched.iter().map(|item| {
                    let release: ReleaseRef<'_> = (&item.payload).into();
                    let candidate = scoring::Candidate {
                        release,
                        indexer_priority: item.indexer_priority,
                        indexer_tags: &item.indexer_tags,
                        indexer_retention_days: item.indexer_retention_days,
                        indexer_minimum_seeders: item.indexer_minimum_seeders,
                    };
                    (item, candidate)
                }),
            );
            let cutoff_met = decisions.iter().any(|(_, decision)| {
                decision.accepted()
                    && scoring::meets_cutoff(
                        &scoring_input.profile,
                        decision.quality_rank(),
                        decision.custom_format_score(),
                    )
            });
            drop(decisions);
            if cutoff_met {
                for later in &groups[group_index + 1..] {
                    for &pos in later {
                        crate::indexer_ranking::log_skip(
                            &enabled_indexers[pos].model,
                            "a release in an earlier group met the quality profile cutoff",
                        );
                    }
                }
                break;
            }
        }
    }

    ordered_errors.sort_by_key(|(order, _)| *order);
    let indexer_errors: Vec<IndexerSearchError> =
        ordered_errors.into_iter().map(|(_, error)| error).collect();

    let ranked = scoring::rank_entries(
        &scoring_ctx,
        fetched.iter().map(|item| {
            let release: ReleaseRef<'_> = (&item.payload).into();
            let candidate = scoring::Candidate {
                release,
                indexer_priority: item.indexer_priority,
                indexer_tags: &item.indexer_tags,
                indexer_retention_days: item.indexer_retention_days,
                indexer_minimum_seeders: item.indexer_minimum_seeders,
            };
            (item, candidate)
        }),
    );

    if ranking {
        let profile = &scoring_input.profile;
        let mut outcomes = Vec::with_capacity(attempted.len());
        for (&indexer_id, &results) in &attempted {
            let mut accepted = 0usize;
            let mut cutoff = false;
            let mut best: Option<(Option<usize>, i32, i32)> = None;
            for (item, decision) in &ranked {
                if item.indexer_id != indexer_id || !decision.accepted() {
                    continue;
                }
                accepted += 1;
                let rank = decision.quality_rank();
                let score = decision.custom_format_score();
                if scoring::meets_cutoff(profile, rank, score) {
                    cutoff = true;
                }
                if best.is_none_or(|(best_rank, best_score, _)| {
                    (rank, score) > (best_rank, best_score)
                }) {
                    best = Some((rank, score, decision.quality.id()));
                }
            }
            outcomes.push(crate::indexer_ranking::SearchOutcome {
                indexer_id,
                results,
                accepted,
                cutoff,
                best_quality_id: best.map_or(0, |(_, _, quality_id)| quality_id),
            });
        }
        crate::indexer_ranking::record_outcomes(
            &state,
            db::indexer_ranking::MediaKind::Movie,
            now,
            &outcomes,
        )
        .await;
    }

    let now_secs = now.timestamp();
    let facts: Vec<SourceFacts<'_>> = ranked
        .iter()
        .map(|(item, decision)| SourceFacts {
            accepted: decision.accepted(),
            quality_rank: decision.quality_rank(),
            custom_format_score: decision.custom_format_score(),
            coverage: 0,
            indexer_id: item.indexer_id,
            indexer_priority: item.indexer_priority,
            protocol: item.payload.protocol,
            title: &item.payload.title,
            size: item.payload.size,
            info_hash: item.payload.info_hash.as_deref(),
            version: decision.parsed.version,
            seeders: item.payload.seeders,
            indexer_flags: &item.payload.indexer_flags,
        })
        .collect();
    let mut groups = grouping::group_sources(&facts);
    drop(facts);
    groups.sort_by(|left, right| scoring::compare(&ranked[left[0]].1, &ranked[right[0]].1));

    let mut releases = Vec::with_capacity(groups.len());
    let mut cache_entries = Vec::with_capacity(ranked.len());

    for (group_index, group) in groups.into_iter().enumerate() {
        let source_ids: Vec<String> = group
            .iter()
            .map(|_| hex(&rand::random::<[u8; 16]>()))
            .collect();
        let mut sources = Vec::with_capacity(group.len());
        for (source_index, member) in group.iter().enumerate() {
            let release_id = source_ids[source_index].clone();
            let (fetched_item, decision) = &ranked[*member];
            let release = &fetched_item.payload;
            cache_entries.push((
                release_id.clone(),
                CachedRelease {
                    target: CachedTarget::Movie {
                        movie_id: movie.model.id,
                        movie_profile_id: scoring_input.movie_profile_id,
                    },
                    indexer_id: fetched_item.indexer_id,
                    indexer_name: fetched_item.indexer_name.clone(),
                    guid: release.guid.clone(),
                    title: release.title.clone(),
                    indexer_flags: release.indexer_flags.clone(),
                    minimum_ratio: release.minimum_ratio,
                    minimum_seed_time_seconds: release.minimum_seed_time_seconds,
                    download_url: release.download_url.clone(),
                    magnet_url: release.magnet_url.clone(),
                    info_hash: release.info_hash.clone(),
                    size: release.size,
                    quality_id: decision.quality.id(),
                    custom_format_score: decision.custom_format_score(),
                    protocol: decision.protocol().as_str().to_owned(),
                    accepted: decision.accepted(),
                    group: source_ids.clone(),
                },
            ));
            sources.push(release_source(
                release_id,
                release,
                fetched_item.indexer_id,
                fetched_item.indexer_name.as_str(),
                decision.accepted(),
                release_rejections(&decision.rejections),
            ));
        }

        let (fetched_item, decision) = &ranked[group[0]];
        let release = &fetched_item.payload;
        let accepted = decision.accepted();
        let protocol = decision.protocol().as_str().to_owned();
        let (seeders, leechers) = (release.seeders, release.leechers());
        let published = release.posted_at();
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
        let rejections = release_rejections(&decision.rejections);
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
            rank: u32::try_from(group_index + 1).unwrap_or(u32::MAX),
            quality_rank: decision
                .quality_rank()
                .and_then(|rank| u32::try_from(rank).ok()),
            custom_format_score,
            revision: decision.parsed.version,
            indexer_priority: fetched_item.indexer_priority,
            seeder_score: decision.seeder_score(),
            preferred_size_distance: decision.preferred_distance(),
        };

        let release_id = sources[0].id.clone();
        releases.push(Release {
            id: release_id,
            guid: release.guid.clone(),
            title: release.title.clone(),
            indexer_id: fetched_item.indexer_id,
            indexer_name: fetched_item.indexer_name.clone(),
            quality_id: decision.quality.id(),
            quality_name: decision.quality.name().to_owned(),
            size: release.size,
            seeders,
            leechers,
            published_at,
            age_hours,
            protocol,
            languages,
            release_group: decision.parsed.release_group.clone(),
            edition: decision.parsed.edition.clone(),
            proper: decision.parsed.proper,
            repack: decision.parsed.repack,
            accepted,
            rejections,
            custom_formats,
            score,
            sources,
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
