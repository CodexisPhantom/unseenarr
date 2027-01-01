//! Manual release search for episodes and season packs
//! (docs/05-api.md, docs/07-release-scoring.md, docs/08-integrations.md).
//!
//! Queries every enabled Torznab and Newznab indexer with `t=tvsearch`,
//! parses each result with the TV parser, resolves it to the show's episodes,
//! scores it against a quality profile, and caches the results so a grab can
//! reference them by id. The missing search and RSS sync reuse the same path
//! with automatic rules.

use std::collections::{HashMap, HashSet};

use axum::Json;
use axum::extract::{Path, Query, State};
use chrono::Utc;
use db::secret::decrypt;
use serde::Serialize;
use tokio::task::JoinSet;
use unseenarr_core::custom_format::{
    ScoredFormat, code_language_ids, release_info_from_parsed_tv, release_language_ids,
    score_release,
};
use unseenarr_core::grouping::{self, SourceFacts};
use unseenarr_core::indexer::{Caps, IndexerError, IndexerRelease, TvQuery};
use unseenarr_core::naming::normalize_title;
use unseenarr_core::permission::Permission;
use unseenarr_core::profile::{Item, Profile, default_tv_profile};
use unseenarr_core::quality::{Quality, SizeLimits};
use unseenarr_core::scoring::{
    self, Candidate, Existing, ProtocolPreference, ReleaseRef, TvContext, TvEpisode, TvExisting,
    TvShow, TvTarget,
};
use unseenarr_core::search::{CachedRelease, CachedTarget};
use unseenarr_core::tv_release::TvReleaseType;
use utoipa::{IntoParams, ToSchema};

use crate::AppState;
use crate::access::{Require, SearchRun, ensure_root_folder_access};
use crate::auth::hex;
use crate::error::Problem;
use crate::indexer_backoff::{IndexerFailure, record_failure, record_success, skipped_message};
use crate::indexer_factory::IndexerFactory;
use crate::releases::{
    IndexerSearchError, ReleaseRejection, ReleaseScore, ReleaseSource, release_rejections,
    release_source, scored_formats_for_profile, stored_indexer_flags,
};

/// Query of the TV release searches.
#[derive(Debug, Default, serde::Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub struct TvSearchParams {
    /// Quality profile id. Defaults to the stored `Any` profile, else the
    /// first profile, else Sonarr's default TV profile.
    profile_id: Option<i32>,
}

/// One parsed and scored TV release returned from a manual search.
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct TvRelease {
    /// Short-lived cache reference id to pass to grab.
    pub id: String,
    pub guid: String,
    pub title: String,
    pub indexer_id: i32,
    pub indexer_name: String,
    /// Radarr quality id (`0` is `Unknown`).
    pub quality_id: i32,
    /// Radarr quality name, e.g. `WEBDL-1080p`.
    pub quality_name: String,
    /// Size in bytes, if reported by the indexer.
    pub size: Option<u64>,
    pub seeders: Option<u32>,
    pub leechers: Option<u32>,
    /// UTC ISO 8601 publish timestamp, if reported by the indexer.
    pub published_at: Option<String>,
    /// Age in hours since `published_at`.
    pub age_hours: Option<f64>,
    /// Download protocol (`torrent` or `usenet`).
    pub protocol: String,
    /// Lowercase ISO 639-1 language codes (or `multi`) parsed from the title.
    pub languages: Vec<String>,
    pub release_group: Option<String>,
    pub proper: bool,
    pub repack: bool,
    pub accepted: bool,
    /// Empty when `accepted` is true; otherwise every broken rule in order.
    pub rejections: Vec<ReleaseRejection>,
    pub score: ReleaseScore,
    /// Episodes the release covers, in show order.
    pub episode_ids: Vec<i32>,
    /// `episode`, `multi_episode`, `season_pack`, `multi_season_pack` or
    /// `unknown`.
    pub release_type: String,
    /// Every indexer source of the release, the chosen source first.
    pub sources: Vec<ReleaseSource>,
}

/// Result of a manual TV release search.
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct TvReleases {
    pub show_id: i32,
    /// Set for an episode search.
    pub episode_id: Option<i32>,
    /// Set for a season search.
    pub season_number: Option<i32>,
    /// The quality profile the releases were scored against (`0` for the
    /// built-in default TV profile).
    pub quality_profile_id: i32,
    /// The show profile attachment the releases were scored for, when the
    /// search named one.
    pub show_profile_id: Option<i32>,
    /// Accepted releases first, then rejected releases, sorted best-first.
    pub releases: Vec<TvRelease>,
    /// Per-indexer failures; a failing indexer does not fail the search.
    pub indexer_errors: Vec<IndexerSearchError>,
}

fn failed(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "tv releases");
    Problem::internal()
}

/// How many titles one TV search sends as text to an indexer, for the
/// alternative-title TV queries and the anime title searches: the show title
/// and a few alternative titles. More titles would spend the indexer's rate
/// limit without adding useful results.
const MAX_TITLE_QUERIES: usize = 4;

/// The extra plain title search an anime show sends to an indexer besides
/// the season and episode query (docs/08-integrations.md).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AnimeTitleSearch {
    /// Episode search: the show title and the absolute episode number, with
    /// at least two digits.
    Absolute(u32),
    /// Season search: the show title alone, so a batch release without a
    /// season token still matches.
    Season,
}

impl AnimeTitleSearch {
    fn text(self, title: &str) -> String {
        match self {
            Self::Absolute(absolute) => format!("{title} {absolute:02}"),
            Self::Season => title.to_owned(),
        }
    }
}

fn search_titles(show: &db::entities::shows::Model, aliases: &[String]) -> Vec<String> {
    let mut titles = Vec::new();
    let mut seen = HashSet::new();
    for title in std::iter::once(show.title.as_str()).chain(aliases.iter().map(String::as_str)) {
        let trimmed = title.trim();
        let key = normalize_title(trimmed);
        if key.is_empty() || !seen.insert(key) {
            continue;
        }
        titles.push(trimmed.to_owned());
        if titles.len() == MAX_TITLE_QUERIES {
            break;
        }
    }
    titles
}

/// Whether the indexer's TV search sends the query title as text instead of
/// an id. Only then do alternative titles need their own queries.
fn tv_query_uses_title(caps: &Caps, query: &TvQuery) -> bool {
    if let Some(mode) = &caps.tv_search {
        let by_id = (query.tvdb_id.is_some() && mode.supports("tvdbid"))
            || query
                .imdb_id
                .as_deref()
                .map(|id| id.trim().trim_start_matches("tt"))
                .is_some_and(|id| !id.is_empty() && mode.supports("imdbid"))
            || (query.tmdb_id.is_some() && mode.supports("tmdbid"));
        if by_id {
            return false;
        }
        if mode.supports("q") {
            return true;
        }
    }
    caps.search.as_ref().is_some_and(|mode| mode.supports("q"))
}

fn release_type_name(kind: TvReleaseType) -> &'static str {
    match kind {
        TvReleaseType::Unknown => "unknown",
        TvReleaseType::Episode => "episode",
        TvReleaseType::MultiEpisode => "multi_episode",
        TvReleaseType::SeasonPack => "season_pack",
        TvReleaseType::MultiSeasonPack => "multi_season_pack",
    }
}

/// The quality profile facts a TV search scores against.
pub(crate) struct TvScoringInput {
    pub quality_profile_id: i32,
    /// The show profile attachment the search targets, when the show has
    /// one for `quality_profile_id`.
    pub show_profile_id: Option<i32>,
    pub profile: Profile,
    pub upgrade_allowed: bool,
    /// The scored show custom formats of the profile. Empty for the
    /// built-in default profile, which has none.
    pub scored_formats: Vec<ScoredFormat>,
    pub size_limits: HashMap<Quality, SizeLimits>,
    /// Minimum reported seeders for a torrent (`search.minimum_seeders`).
    pub minimum_seeders: u32,
    /// Effective protocol preference: the profile preference resolved
    /// against the global setting.
    pub protocol_preference: ProtocolPreference,
    /// Configured Usenet retention limit, or `None` for no limit.
    pub retention_days: Option<u32>,
}

/// The scoring inputs shared by every TV show of one run: the stored show
/// quality profiles, scoring settings, size limits and minimum seeders.
/// Loading them once per run avoids repeating the same global queries for
/// each show, while scored custom formats are cached per quality profile as
/// they are first needed.
pub(crate) struct TvScoringGlobals {
    models: Vec<db::entities::quality_profiles::Model>,
    global_protocol: ProtocolPreference,
    retention_days: Option<u32>,
    shared_size_limits: HashMap<Quality, SizeLimits>,
    profile_size_limits: HashMap<i32, HashMap<Quality, SizeLimits>>,
    minimum_seeders: u32,
}

impl TvScoringGlobals {
    pub(crate) async fn load(state: &AppState) -> Result<Self, Problem> {
        let models = db::profiles::list_for_kind(&state.db, db::profiles::SHOW)
            .await
            .map_err(failed)?;
        let global_protocol = crate::scoring_settings::protocol_preference(state).await;
        let retention_days = crate::scoring_settings::retention_days(state).await;
        let shared_rows =
            db::quality_definitions::list_for_kind(&state.db, db::quality_definitions::SHOW)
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
        let minimum_seeders = crate::releases::minimum_seeders(state).await;
        Ok(Self {
            models,
            global_protocol,
            retention_days,
            shared_size_limits,
            profile_size_limits,
            minimum_seeders,
        })
    }

    /// The scoring input for one show profile selection, reusing the global
    /// inputs and the scored formats cached for its quality profile.
    pub(crate) async fn input(
        &self,
        state: &AppState,
        links: &[db::entities::show_profiles::Model],
        profile_id: Option<i32>,
        format_cache: &mut HashMap<i32, Vec<ScoredFormat>>,
    ) -> Result<TvScoringInput, Problem> {
        let link_for = |quality_profile_id: i32| {
            links
                .iter()
                .find(|link| link.quality_profile_id == quality_profile_id)
                .map(|link| link.id)
        };
        let chosen = chosen_tv_profile(&self.models, links, profile_id, &link_for)?;
        let (quality_profile_id, profile, upgrade_allowed, stored_preference) = match chosen {
            Some(model) => {
                let items: Vec<Item> =
                    serde_json::from_value(model.items.clone()).map_err(failed)?;
                (
                    model.id,
                    Profile {
                        name: model.name.clone(),
                        items,
                        cutoff_quality_id: model.cutoff_quality_id,
                        language: model.language.clone(),
                        min_format_score: model.min_format_score,
                        cutoff_format_score: model.cutoff_format_score,
                        min_upgrade_format_score: model.min_upgrade_format_score,
                    },
                    model.upgrade_allowed,
                    model.protocol_preference.clone(),
                )
            }
            None => (0, default_tv_profile(), true, None),
        };
        let show_profile_id = (quality_profile_id != 0)
            .then(|| link_for(quality_profile_id))
            .flatten();
        let scored_formats = if quality_profile_id != 0 {
            if let std::collections::hash_map::Entry::Vacant(entry) =
                format_cache.entry(quality_profile_id)
            {
                let formats = scored_formats_for_profile(state, quality_profile_id).await?;
                entry.insert(formats);
            }
            format_cache
                .get(&quality_profile_id)
                .cloned()
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let size_limits = self
            .profile_size_limits
            .get(&quality_profile_id)
            .cloned()
            .unwrap_or_else(|| self.shared_size_limits.clone());
        Ok(self.build_input(
            quality_profile_id,
            show_profile_id,
            profile,
            upgrade_allowed,
            stored_preference,
            scored_formats,
            size_limits,
        ))
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the input needs the profile, its formats, its sizes and the caller preference"
    )]
    fn build_input(
        &self,
        quality_profile_id: i32,
        show_profile_id: Option<i32>,
        profile: Profile,
        upgrade_allowed: bool,
        stored_preference: Option<String>,
        scored_formats: Vec<ScoredFormat>,
        size_limits: HashMap<Quality, SizeLimits>,
    ) -> TvScoringInput {
        let profile_preference = match stored_preference.as_deref() {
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
        let protocol_preference =
            ProtocolPreference::resolve(profile_preference, self.global_protocol);
        TvScoringInput {
            quality_profile_id,
            show_profile_id,
            profile,
            upgrade_allowed,
            scored_formats,
            size_limits,
            minimum_seeders: self.minimum_seeders,
            protocol_preference,
            retention_days: self.retention_days,
        }
    }
}

fn chosen_tv_profile<'a>(
    models: &'a [db::entities::quality_profiles::Model],
    links: &[db::entities::show_profiles::Model],
    profile_id: Option<i32>,
    link_for: &impl Fn(i32) -> Option<i32>,
) -> Result<Option<&'a db::entities::quality_profiles::Model>, Problem> {
    match profile_id {
        Some(id) => {
            let model = models
                .iter()
                .find(|model| model.id == id)
                .ok_or_else(|| Problem::validation("profileId", "no such show quality profile"))?;
            if link_for(id).is_none() && !links.is_empty() {
                return Err(Problem::validation(
                    "profileId",
                    "must be a quality profile of this show",
                ));
            }
            Ok(Some(model))
        }
        None => Ok(links
            .iter()
            .find(|link| link.is_primary)
            .and_then(|link| {
                models
                    .iter()
                    .find(|model| model.id == link.quality_profile_id)
            })
            .or_else(|| models.iter().find(|model| model.name == "Any"))
            .or_else(|| models.first())),
    }
}

/// Resolves the profile for a TV search of one show: the given quality
/// profile (which must be a show profile of this show when the show has
/// profiles), else the show's primary profile, else the stored `Any` show
/// profile, else the first stored show profile, else Sonarr's default TV
/// profile.
pub(crate) async fn tv_scoring_input(
    state: &AppState,
    show_id: i32,
    profile_id: Option<i32>,
) -> Result<TvScoringInput, Problem> {
    let globals = TvScoringGlobals::load(state).await?;
    let links = db::shows::profiles_of(&state.db, show_id)
        .await
        .map_err(failed)?;
    let mut format_cache = HashMap::new();
    globals
        .input(state, &links, profile_id, &mut format_cache)
        .await
}

/// Scoring input for the built-in default TV profile (`quality_profile_id`
/// 0), so a grab of a release searched against it keeps using the same
/// profile even when stored show profiles were added since.
pub(crate) async fn default_tv_scoring_input(state: &AppState) -> Result<TvScoringInput, Problem> {
    let globals = TvScoringGlobals::load(state).await?;
    let size_limits = globals.shared_size_limits.clone();
    Ok(globals.build_input(
        0,
        None,
        default_tv_profile(),
        true,
        None,
        Vec::new(),
        size_limits,
    ))
}

/// The scoring view of episode rows.
pub(crate) fn tv_episode_refs(episodes: &[db::entities::episodes::Model]) -> Vec<TvEpisode<'_>> {
    episodes
        .iter()
        .map(|episode| TvEpisode {
            id: episode.id,
            season: episode.season_number,
            episode: episode.episode_number,
            absolute: episode.absolute_number,
            air_date: episode.air_date.as_deref(),
            air_date_utc: episode.air_date_utc.as_deref(),
            runtime_minutes: episode
                .runtime
                .and_then(|minutes| u32::try_from(minutes).ok()),
            monitored: episode.monitored,
        })
        .collect()
}

/// Groups episode-file links by file id.
pub(crate) fn links_by_file(
    links: &[db::entities::episode_file_episodes::Model],
) -> HashMap<i32, Vec<i32>> {
    let mut by_file: HashMap<i32, Vec<i32>> = HashMap::new();
    for link in links {
        by_file
            .entry(link.episode_file_id)
            .or_default()
            .push(link.episode_id);
    }
    by_file
}

fn stored_file_name(relative_path: &str) -> &str {
    relative_path
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(relative_path)
}

/// The managed file of each episode that has one for `show_profile_id`:
/// the highest-quality file of that profile covering it, with how many
/// episodes that file covers. With no profile named, every file counts, as
/// before show profiles existed.
pub(crate) fn existing_episode_files_from(
    files: &[db::entities::episode_files::Model],
    links_by_file: &HashMap<i32, Vec<i32>>,
    show_profile_id: Option<i32>,
    scored_formats: &[ScoredFormat],
    original_language: Option<&str>,
) -> HashMap<i32, TvExisting> {
    let mut by_episode: HashMap<i32, TvExisting> = HashMap::new();
    for file in files {
        if show_profile_id.is_some_and(|link| file.show_profile_id != Some(link)) {
            continue;
        }
        let linked = links_by_file
            .get(&file.id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let name = file
            .scene_name
            .clone()
            .unwrap_or_else(|| stored_file_name(&file.relative_path).to_owned());
        let parsed = unseenarr_core::tv_release::parse(&name);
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
        let mut info = release_info_from_parsed_tv(&name, &parsed, &language_ids, file.size, &[]);
        info.indexer_flags = stored_flags.as_deref();
        if let Some(group) = file.release_group.as_deref() {
            info.release_group = Some(group);
        }
        let candidate = TvExisting {
            existing: Existing {
                quality: Quality::from_id(file.quality_id).unwrap_or(Quality::Unknown),
                version: parsed.version,
                custom_format_score: score_release(scored_formats, &info),
                indexer_flags_known: stored_flags.is_some(),
            },
            covers: linked.len(),
        };
        for episode_id in linked {
            let replace = by_episode
                .get(episode_id)
                .is_none_or(|current| candidate.existing.quality > current.existing.quality);
            if replace {
                by_episode.insert(*episode_id, candidate);
            }
        }
    }
    by_episode
}

pub(crate) async fn existing_episode_files(
    state: &AppState,
    show: &db::entities::shows::Model,
    show_profile_id: Option<i32>,
    scored_formats: &[ScoredFormat],
) -> Result<HashMap<i32, TvExisting>, Problem> {
    let files = db::shows::files_of(&state.db, show.id)
        .await
        .map_err(failed)?;
    let links = db::shows::file_links_of(&state.db, &[show.id])
        .await
        .map_err(failed)?;
    Ok(existing_episode_files_from(
        &files,
        &links_by_file(&links),
        show_profile_id,
        scored_formats,
        show.original_language.as_deref(),
    ))
}

struct Fetched {
    indexer_id: i32,
    indexer_name: String,
    indexer_priority: i32,
    indexer_tags: Vec<i32>,
    /// Retention in days the indexer advertises in its Newznab caps.
    retention_days: Option<u32>,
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

/// Queries all enabled Torznab and Newznab indexers for one episode or
/// season, scores every result, and caches them for a later grab. The caller
/// checks access; the missing search and RSS sync use this too.
pub(crate) async fn search_tv(
    state: AppState,
    show: db::entities::shows::Model,
    episodes: Vec<db::entities::episodes::Model>,
    target: TvTarget,
    profile_id: Option<i32>,
    search_kind: db::indexers::SearchKind,
    actor: &str,
) -> Result<TvReleases, Problem> {
    let input = tv_scoring_input(&state, show.id, profile_id).await?;
    let existing =
        existing_episode_files(&state, &show, input.show_profile_id, &input.scored_formats).await?;
    let active: Vec<i32> = db::downloads::list_active(&state.db)
        .await
        .map_err(failed)?
        .into_iter()
        .filter(|row| {
            row.show_id == Some(show.id)
                && input
                    .show_profile_id
                    .is_none_or(|link| row.download.show_profile_id == Some(link))
        })
        .flat_map(|row| row.episode_ids)
        .collect();

    let tv_episodes = tv_episode_refs(&episodes);

    let (season_param, episode_param) = match target {
        TvTarget::Episode(id) => {
            let episode = episodes
                .iter()
                .find(|episode| episode.id == id)
                .ok_or_else(Problem::not_found)?;
            (
                u16::try_from(episode.season_number).ok(),
                u16::try_from(episode.episode_number).ok(),
            )
        }
        TvTarget::Season(season) => (u16::try_from(season).ok(), None),
    };

    let manual_override = matches!(search_kind, db::indexers::SearchKind::Interactive);
    let anime_title_search = if show.series_type == "anime" {
        match target {
            TvTarget::Episode(id) => episodes
                .iter()
                .find(|episode| episode.id == id)
                .and_then(|episode| episode.absolute_number)
                .and_then(|number| u32::try_from(number).ok())
                .filter(|number| *number > 0)
                .map(AnimeTitleSearch::Absolute),
            TvTarget::Season(season) if season > 0 => Some(AnimeTitleSearch::Season),
            TvTarget::Season(_) => None,
        }
    } else {
        None
    };
    let aliases = db::shows::unambiguous_aliases_of(&state.db, show.id)
        .await
        .map_err(failed)?;
    let query_titles = search_titles(&show, &aliases);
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
    let now = Utc::now();
    let alias_refs: Vec<&str> = aliases.iter().map(String::as_str).collect();
    let show_tags = db::shows::tag_ids_of(&state.db, show.id)
        .await
        .map_err(failed)?;
    let today = now.format("%Y-%m-%d").to_string();
    let blocklisted = db::downloads::blocklisted_titles_for_show(&state.db, show.id)
        .await
        .map_err(failed)?;
    let context = TvContext {
        show: TvShow {
            title: &show.title,
            original_title: show.original_title.as_deref(),
            original_language: show.original_language.as_deref(),
            aliases: &alias_refs,
            year: u16::try_from(show.year).ok(),
            runtime_minutes: show.runtime.and_then(|minutes| u32::try_from(minutes).ok()),
            tags: &show_tags,
        },
        episodes: &tv_episodes,
        target,
        profile: &input.profile,
        custom_formats: &input.scored_formats,
        upgrade_allowed: input.upgrade_allowed,
        size_limits: &input.size_limits,
        existing: &existing,
        active_episode_ids: &active,
        blocklisted: &blocklisted,
        manual_override,
        minimum_seeders: input.minimum_seeders,
        today: &today,
        protocol_preference: input.protocol_preference,
        retention_days: input.retention_days,
        now: Some(now),
    };
    let groups = if ranking {
        crate::indexer_ranking::plan(
            &state,
            &enabled_indexers,
            db::indexer_ranking::MediaKind::Show,
            &input.profile,
            now,
        )
        .await
    } else {
        vec![(0..enabled_indexers.len()).collect()]
    };

    let mut ordered_errors: Vec<(usize, IndexerSearchError)> = Vec::new();
    let mut fetched: Vec<Fetched> = Vec::new();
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
            // The TV categories when the indexer sets any, else the movie
            // categories, as before `tv_categories` existed.
            let category_json = if model.tv_categories == serde_json::json!([]) {
                model.categories.clone()
            } else {
                model.tv_categories.clone()
            };
            let categories: Vec<i32> = match serde_json::from_value(category_json) {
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
            let tvdb_id = show.tvdb_id;
            let tmdb_id = show.tmdb_id;
            let imdb_id = show.imdb_id.clone();
            let query_titles = query_titles.clone();
            let caps_cache = state.indexer_caps.clone();
            attempted.insert(indexer_id, 0);
            join_set.spawn(async move {
                let query = TvQuery {
                    tvdb_id,
                    tmdb_id,
                    imdb_id,
                    title: query_titles.first().cloned().unwrap_or_default(),
                    season: season_param,
                    episode: episode_param,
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
                    let mut items: Vec<IndexerRelease> = Vec::new();
                    let mut seen: HashSet<String> = HashSet::new();
                    for release in client.search_tv(&caps, &query).await? {
                        if seen.insert(release.guid.clone()) {
                            items.push(release);
                        }
                    }
                    let extras = async {
                        if tv_query_uses_title(&caps, &query) {
                            let mut alias_query = query.clone();
                            for title in query_titles.iter().skip(1) {
                                alias_query.title = title.clone();
                                for release in client.search_tv(&caps, &alias_query).await? {
                                    if seen.insert(release.guid.clone()) {
                                        items.push(release);
                                    }
                                }
                            }
                        }
                        // The title list is capped at MAX_TITLE_QUERIES, so the
                        // extra plain title searches stay limited per indexer.
                        let supports_text_search =
                            caps.search.as_ref().is_some_and(|mode| mode.supports("q"));
                        if let Some(kind) = anime_title_search
                            && supports_text_search
                        {
                            for title in &query_titles {
                                let text = kind.text(title);
                                for release in
                                    client.search_text(&caps, &text, &query.categories).await?
                                {
                                    if seen.insert(release.guid.clone()) {
                                        items.push(release);
                                    }
                                }
                            }
                        }
                        Ok::<(), IndexerError>(())
                    }
                    .await;
                    if let Err(error) = extras {
                        tracing::warn!(
                            indexer_id,
                            indexer = %indexer_name,
                            error = %error,
                            "extra TV title search failed; keeping the TV search results"
                        );
                    }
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

        let mut group_batches: Vec<(usize, Vec<Fetched>)> = Vec::new();
        while let Some(joined) = join_set.join_next().await {
            match joined {
                Ok(outcome) => match outcome.result {
                    Ok((found, retention_days)) => {
                        attempted.insert(outcome.indexer_id, found.len());
                        record_success(&state, outcome.indexer_id).await;
                        let batch = found
                            .into_iter()
                            .map(|payload| Fetched {
                                indexer_id: outcome.indexer_id,
                                indexer_name: outcome.indexer_name.clone(),
                                indexer_priority: outcome.indexer_priority,
                                indexer_tags: outcome.indexer_tags.clone(),
                                retention_days,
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
                            "indexer TV search failed"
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
                    tracing::error!(%error, "indexer TV search task failed");
                }
            }
        }
        group_batches.sort_by_key(|(order, _)| *order);
        for (_, batch) in group_batches {
            fetched.extend(batch);
        }
        if ranking && group_index + 1 < groups.len() {
            let decisions = scoring::rank_tv_entries(
                &context,
                fetched.iter().map(|item| {
                    let release: ReleaseRef<'_> = (&item.payload).into();
                    (
                        item,
                        Candidate {
                            release,
                            indexer_priority: item.indexer_priority,
                            indexer_tags: &item.indexer_tags,
                            indexer_retention_days: item.retention_days,
                            indexer_minimum_seeders: item.indexer_minimum_seeders,
                        },
                    )
                }),
            );
            let cutoff_met = decisions.iter().any(|(_, decision)| {
                decision.accepted()
                    && scoring::meets_cutoff(
                        &input.profile,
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

    let ranked = scoring::rank_tv_entries(
        &context,
        fetched.iter().map(|item| {
            let release: ReleaseRef<'_> = (&item.payload).into();
            (
                item,
                Candidate {
                    release,
                    indexer_priority: item.indexer_priority,
                    indexer_tags: &item.indexer_tags,
                    indexer_retention_days: item.retention_days,
                    indexer_minimum_seeders: item.indexer_minimum_seeders,
                },
            )
        }),
    );

    if ranking {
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
                if scoring::meets_cutoff(&input.profile, rank, score) {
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
            db::indexer_ranking::MediaKind::Show,
            now,
            &outcomes,
        )
        .await;
    }

    let facts: Vec<SourceFacts<'_>> = ranked
        .iter()
        .map(|(item, decision)| {
            let covered = i64::try_from(decision.covered_episode_ids.len()).unwrap_or(i64::MAX);
            let coverage = match target {
                TvTarget::Season(_) => covered,
                TvTarget::Episode(_) => -covered,
            };
            SourceFacts {
                accepted: decision.accepted(),
                quality_rank: decision.quality_rank(),
                custom_format_score: decision.custom_format_score(),
                coverage,
                indexer_id: item.indexer_id,
                indexer_priority: item.indexer_priority,
                protocol: item.payload.protocol,
                title: &item.payload.title,
                size: item.payload.size,
                info_hash: item.payload.info_hash.as_deref(),
                version: decision.parsed.version,
                seeders: item.payload.seeders,
                indexer_flags: &item.payload.indexer_flags,
            }
        })
        .collect();
    let mut groups = grouping::group_sources(&facts);
    drop(facts);
    groups.sort_by(|left, right| {
        scoring::compare_tv_decisions(&ranked[left[0]].1, &ranked[right[0]].1, target)
    });

    let now_secs = now.timestamp();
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
                    target: CachedTarget::Tv {
                        show_id: show.id,
                        episode_ids: decision.covered_episode_ids.clone(),
                        quality_profile_id: input.quality_profile_id,
                        show_profile_id: input.show_profile_id,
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
        let published = release.posted_at();
        let published_at = published.map(|dt| dt.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string());
        let age_hours = published.map(|dt| {
            let elapsed = (now_secs - dt.timestamp()).max(0);
            elapsed as f64 / 3600.0
        });
        let seeders = release.seeders;
        let leechers = release.leechers();
        let protocol = release.protocol.as_str().to_owned();
        let languages = decision
            .parsed
            .languages
            .iter()
            .map(|language| language.code().to_owned())
            .collect();
        let rejections = release_rejections(&decision.rejections);
        let score = ReleaseScore {
            rank: u32::try_from(group_index + 1).unwrap_or(u32::MAX),
            quality_rank: decision
                .quality_rank()
                .and_then(|rank| u32::try_from(rank).ok()),
            custom_format_score: decision.custom_format_score(),
            revision: decision.parsed.version,
            indexer_priority: fetched_item.indexer_priority,
            seeder_score: decision.seeder_score(),
            preferred_size_distance: decision.preferred_distance(),
        };
        let release_id = sources[0].id.clone();
        releases.push(TvRelease {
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
            proper: decision.parsed.proper,
            repack: decision.parsed.repack,
            accepted,
            rejections,
            score,
            episode_ids: decision.covered_episode_ids.clone(),
            release_type: release_type_name(decision.parsed.release_type).to_owned(),
            sources,
        });
    }
    state.search_cache.insert_batch(cache_entries);

    let (episode_id, season_number) = match target {
        TvTarget::Episode(id) => (Some(id), None),
        TvTarget::Season(season) => (None, Some(season)),
    };
    if !releases.iter().any(|release| release.accepted) {
        crate::events::emit(
            &state,
            "search.empty",
            serde_json::json!({
                "showId": show.id,
                "showTitle": show.title,
                "tvdbId": show.tvdb_id,
                "episodeId": episode_id,
                "seasonNumber": season_number,
                "qualityProfileId": input.quality_profile_id,
                "showProfileId": input.show_profile_id,
                "releases": releases.len(),
                "indexerErrors": indexer_errors.len(),
            }),
            actor,
            None,
        )
        .await;
    }
    Ok(TvReleases {
        show_id: show.id,
        episode_id,
        season_number,
        quality_profile_id: input.quality_profile_id,
        show_profile_id: input.show_profile_id,
        releases,
        indexer_errors,
    })
}

async fn load_show(state: &AppState, show_id: i32) -> Result<db::entities::shows::Model, Problem> {
    db::shows::find(&state.db, show_id)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)
}

/// Searches the releases of one episode now.
#[utoipa::path(
    get,
    path = "/api/v1/episodes/{episode_id}/releases",
    tag = "releases",
    params(
        ("episode_id" = i32, Path, description = "Episode id"),
        TvSearchParams,
    ),
    responses(
        (status = 200, description = "Scored releases and per-indexer errors", body = TvReleases),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such episode or show", body = Problem),
        (status = 422, description = "Invalid profileId", body = Problem),
    )
)]
pub async fn search_episode_releases(
    caller: Require<SearchRun>,
    State(state): State<AppState>,
    Path(episode_id): Path<i32>,
    Query(params): Query<TvSearchParams>,
) -> Result<Json<TvReleases>, Problem> {
    let episode = db::shows::episodes_by_ids(&state.db, &[episode_id])
        .await
        .map_err(failed)?
        .pop()
        .ok_or_else(Problem::not_found)?;
    let show = load_show(&state, episode.show_id).await?;
    ensure_root_folder_access(&state, &caller, Permission::SearchRun, show.root_folder_id).await?;
    let episodes = db::shows::episodes_of(&state.db, show.id)
        .await
        .map_err(failed)?;
    let actor = crate::events::actor_of(&caller);
    let result = search_tv(
        state,
        show,
        episodes,
        TvTarget::Episode(episode_id),
        params.profile_id,
        db::indexers::SearchKind::Interactive,
        &actor,
    )
    .await?;
    Ok(Json(result))
}

/// Searches the releases of one season (packs and its episodes) now.
#[utoipa::path(
    get,
    path = "/api/v1/shows/{id}/seasons/{season_number}/releases",
    tag = "releases",
    params(
        ("id" = i32, Path, description = "Show id"),
        ("season_number" = i32, Path, description = "Season number"),
        TvSearchParams,
    ),
    responses(
        (status = 200, description = "Scored releases and per-indexer errors", body = TvReleases),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such show", body = Problem),
        (status = 422, description = "Invalid profileId", body = Problem),
    )
)]
pub async fn search_season_releases(
    caller: Require<SearchRun>,
    State(state): State<AppState>,
    Path((id, season_number)): Path<(i32, i32)>,
    Query(params): Query<TvSearchParams>,
) -> Result<Json<TvReleases>, Problem> {
    let show = load_show(&state, id).await?;
    ensure_root_folder_access(&state, &caller, Permission::SearchRun, show.root_folder_id).await?;
    let episodes = db::shows::episodes_of(&state.db, show.id)
        .await
        .map_err(failed)?;
    let actor = crate::events::actor_of(&caller);
    let result = search_tv(
        state,
        show,
        episodes,
        TvTarget::Season(season_number),
        params.profile_id,
        db::indexers::SearchKind::Interactive,
        &actor,
    )
    .await?;
    Ok(Json(result))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_file_name_splits_both_separators() {
        assert_eq!(
            stored_file_name(r"Season 1\Show.S01E01.1080p.WEB-DL.mkv"),
            "Show.S01E01.1080p.WEB-DL.mkv"
        );
        assert_eq!(stored_file_name("Show.S01E01.mkv"), "Show.S01E01.mkv");
    }

    #[test]
    fn anime_absolute_title_search_pads_the_number_to_two_digits() {
        assert_eq!(AnimeTitleSearch::Absolute(5).text("Show"), "Show 05");
        assert_eq!(AnimeTitleSearch::Absolute(30).text("Show"), "Show 30");
        assert_eq!(AnimeTitleSearch::Absolute(1085).text("Show"), "Show 1085");
        assert_eq!(AnimeTitleSearch::Season.text("Show"), "Show");
    }
}
