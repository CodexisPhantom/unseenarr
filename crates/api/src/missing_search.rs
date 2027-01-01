//! Automatic search for missing monitored movies and aired episodes
//! (issue #69, #91, docs/06-state-machines.md).
//!
//! A wanted item is one movie profile without a file or below its profile
//! cutoff, or one monitored, aired episode of a monitored show and one show
//! profile without a file (or below that profile cutoff). The scheduler
//! searches up to `search.missing_run_limit` wanted items per run, skips a
//! movie before its minimum availability, searches a season as a pack first
//! when every episode of it is wanted for the profile, and grabs the best
//! accepted release of each item. `POST /api/v1/movies/{id}/search`
//! and `POST /api/v1/shows/{id}/search` run the same paths for one title.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, State};
use chrono::Utc;
use serde::Serialize;
use unseenarr_core::availability::is_available;
use unseenarr_core::custom_format::ScoredFormat;
use unseenarr_core::permission::Permission;
use unseenarr_core::scoring::{TvExisting, TvTarget, episode_is_wanted};
use utoipa::ToSchema;

use crate::AppState;
use crate::access::{Require, SearchRun, ensure_root_folder_access};
use crate::error::Problem;
use crate::grab::grab_first_accepted;
use crate::releases::{MovieScoringGlobals, search_movie_profile};
use crate::tv_releases::{
    TvRelease, TvScoringGlobals, TvScoringInput, existing_episode_files,
    existing_episode_files_from, links_by_file, search_tv, tv_episode_refs, tv_scoring_input,
};

/// Setting for the interval between runs (`docs/10-configuration.md`).
pub const MISSING_SEARCH_KEY: &str = "tasks.missing_search_interval_hours";
/// Default interval between runs, in hours.
pub const DEFAULT_MISSING_SEARCH_HOURS: u64 = 24;
/// Setting for the number of wanted items searched in one run.
pub const MISSING_SEARCH_LIMIT_KEY: &str = "search.missing_run_limit";
/// Default number of wanted items searched in one run.
pub const DEFAULT_MISSING_SEARCH_LIMIT: i64 = 10;
/// Setting for the pause between two wanted items, in milliseconds. It keeps
/// a run from hitting every indexer at once.
pub const INDEXER_DELAY_KEY: &str = "search.missing_search_delay_ms";
/// Default pause between two wanted items, in milliseconds.
pub const DEFAULT_INDEXER_DELAY_MS: i64 = 1000;

static IN_FLIGHT: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

pub(crate) struct InFlightGuard(String);

impl InFlightGuard {
    fn claim(key: String) -> Option<Self> {
        let in_flight = IN_FLIGHT.get_or_init(|| Mutex::new(HashSet::new()));
        let mut in_flight = in_flight.lock().unwrap_or_else(|error| error.into_inner());
        in_flight.insert(key.clone()).then(|| Self(key))
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let in_flight = IN_FLIGHT.get_or_init(|| Mutex::new(HashSet::new()));
        let mut in_flight = in_flight.lock().unwrap_or_else(|error| error.into_inner());
        in_flight.remove(&self.0);
    }
}

/// Why a wanted item is still wanted: it has no file, or its file is below
/// the quality profile cutoff while upgrades are allowed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum WantedState {
    Missing,
    BelowCutoff,
}

fn episode_search_key(show_profile_id: Option<i32>, episode_id: i32) -> String {
    match show_profile_id {
        Some(link) => format!("show-profile:{link}:episode:{episode_id}"),
        None => format!("episode:{episode_id}"),
    }
}

fn season_search_key(show_id: i32, show_profile_id: Option<i32>, season: i32) -> String {
    match show_profile_id {
        Some(link) => format!("show-profile:{link}:season:{season}"),
        None => format!("show-season:{show_id}:{season}"),
    }
}

fn profile_param(quality_profile_id: i32) -> Option<i32> {
    (quality_profile_id != 0).then_some(quality_profile_id)
}

async fn mark_show_episodes_searched(
    state: &AppState,
    show_profile_id: Option<i32>,
    episode_ids: &[i32],
    searched_at: &str,
) -> Result<(), String> {
    db::shows::mark_show_episodes_searched(&state.db, show_profile_id, episode_ids, searched_at)
        .await
        .map_err(|error| error.to_string())
}

/// A show and one of its profiles with at least one wanted episode.
pub(crate) struct WantedShow {
    pub(crate) show: db::entities::shows::Model,
    pub(crate) show_profile_id: Option<i32>,
    pub(crate) quality_profile_id: i32,
    is_primary: bool,
    pub(crate) episodes: Vec<db::entities::episodes::Model>,
    episode_index: HashMap<i32, usize>,
    /// Every wanted episode of this show profile, by episode id.
    pub(crate) wanted: HashMap<i32, WantedState>,
}

impl WantedShow {
    /// Why `episode_id` is wanted for this show profile, or `None` when it is
    /// not wanted.
    pub(crate) fn state(&self, episode_id: i32) -> Option<WantedState> {
        self.wanted.get(&episode_id).copied()
    }

    /// The episode row of `episode_id` among every episode of the show.
    pub(crate) fn episode(&self, episode_id: i32) -> Option<&db::entities::episodes::Model> {
        let index = *self.episode_index.get(&episode_id)?;
        self.episodes.get(index)
    }
}

fn wanted_episodes(
    episodes: &[db::entities::episodes::Model],
    existing: &HashMap<i32, TvExisting>,
    input: &TvScoringInput,
    today: &str,
) -> HashMap<i32, WantedState> {
    let refs = tv_episode_refs(episodes);
    let mut wanted = HashMap::new();
    for episode in &refs {
        let file = existing.get(&episode.id);
        if !episode_is_wanted(
            episode,
            file.map(|file| file.existing),
            &input.profile,
            input.upgrade_allowed,
            today,
        ) {
            continue;
        }
        let state = if file.is_some() {
            WantedState::BelowCutoff
        } else {
            WantedState::Missing
        };
        wanted.insert(episode.id, state);
    }
    wanted
}

fn wanted_episode_ids(
    episodes: &[db::entities::episodes::Model],
    existing: &HashMap<i32, TvExisting>,
    input: &TvScoringInput,
    today: &str,
) -> HashSet<i32> {
    wanted_episodes(episodes, existing, input, today)
        .into_keys()
        .collect()
}

fn whole_season_wanted(
    episodes: &[db::entities::episodes::Model],
    season: i32,
    is_wanted: impl Fn(i32) -> bool,
) -> bool {
    let mut any = false;
    for episode in episodes
        .iter()
        .filter(|episode| episode.season_number == season)
    {
        any = true;
        if !is_wanted(episode.id) {
            return false;
        }
    }
    any
}

fn wanted_show_from(
    show: &db::entities::shows::Model,
    is_primary: bool,
    input: &TvScoringInput,
    episodes: &[db::entities::episodes::Model],
    files: &[db::entities::episode_files::Model],
    links_by_file: &HashMap<i32, Vec<i32>>,
    today: &str,
) -> Option<WantedShow> {
    let existing = existing_episode_files_from(
        files,
        links_by_file,
        input.show_profile_id,
        &input.scored_formats,
        show.original_language.as_deref(),
    );
    let wanted = wanted_episodes(episodes, &existing, input, today);
    if wanted.is_empty() {
        return None;
    }
    let episode_index = episodes
        .iter()
        .enumerate()
        .map(|(index, episode)| (episode.id, index))
        .collect();
    Some(WantedShow {
        show: show.clone(),
        show_profile_id: input.show_profile_id,
        quality_profile_id: input.quality_profile_id,
        is_primary,
        episodes: episodes.to_vec(),
        episode_index,
        wanted,
    })
}

fn season_wanted_ids(show: &WantedShow, season: i32) -> Vec<i32> {
    show.episodes
        .iter()
        .filter(|episode| episode.season_number == season && show.wanted.contains_key(&episode.id))
        .map(|episode| episode.id)
        .collect()
}

fn season_whole_wanted(show: &WantedShow, season: i32) -> bool {
    whole_season_wanted(&show.episodes, season, |episode_id| {
        show.wanted.contains_key(&episode_id)
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum RunOrderKind {
    Episode,
    Movie,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct RunOrder {
    kind: RunOrderKind,
    title: String,
    number: i32,
    sub_number: i32,
    profile_order: i32,
    profile_id: i32,
    id: i32,
}

pub(crate) enum RunKind {
    Movie(Box<db::movies::Wanted>),
    Episode { show_index: usize, episode_id: i32 },
}

pub(crate) struct RunItem {
    last_search_at: Option<String>,
    order: RunOrder,
    pub(crate) kind: RunKind,
}

/// What one search did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SearchSummary {
    /// Wanted items searched.
    pub searched: u32,
    /// Releases sent to a download client.
    pub grabbed: u32,
}

/// The wanted episodes of `shows` for every profile of each show, using the
/// same profile choice, scoring inputs, existing-file rules and aired check
/// as the scheduled missing search. A show without a wanted episode under a
/// profile is left out.
pub(crate) async fn load_tv_scoring_globals(state: &AppState) -> Result<TvScoringGlobals, String> {
    match TvScoringGlobals::load(state).await {
        Ok(scoring) => Ok(scoring),
        Err(problem) => {
            tracing::warn!(
                detail = %problem.title,
                "missing search could not read the show scoring settings"
            );
            Err(problem.title)
        }
    }
}

pub(crate) async fn wanted_shows_for(
    state: &AppState,
    mut shows: Vec<db::entities::shows::Model>,
    today: &str,
) -> Result<Vec<WantedShow>, String> {
    shows.retain(|show| show.monitored);
    if shows.is_empty() {
        return Ok(Vec::new());
    }
    let scoring = load_tv_scoring_globals(state).await?;
    wanted_shows_for_with_scoring(state, shows, today, &scoring).await
}

/// [`wanted_shows_for`] using scoring globals already loaded for the request.
pub(crate) async fn wanted_shows_for_with_scoring(
    state: &AppState,
    shows: Vec<db::entities::shows::Model>,
    today: &str,
    scoring: &TvScoringGlobals,
) -> Result<Vec<WantedShow>, String> {
    let shows: Vec<_> = shows.into_iter().filter(|show| show.monitored).collect();
    let show_ids: Vec<i32> = shows.iter().map(|show| show.id).collect();
    if show_ids.is_empty() {
        return Ok(Vec::new());
    }
    let episodes = db::shows::episodes_of_shows(&state.db, &show_ids)
        .await
        .map_err(|error| error.to_string())?;
    let profiles = db::shows::profiles_of_shows(&state.db, &show_ids)
        .await
        .map_err(|error| error.to_string())?;
    let files = db::shows::files_of_shows(&state.db, &show_ids)
        .await
        .map_err(|error| error.to_string())?;
    let links = db::shows::file_links_of(&state.db, &show_ids)
        .await
        .map_err(|error| error.to_string())?;
    let mut episodes_by_show: HashMap<i32, Vec<_>> = HashMap::new();
    for episode in episodes {
        episodes_by_show
            .entry(episode.show_id)
            .or_default()
            .push(episode);
    }
    let mut profiles_by_show: HashMap<i32, Vec<_>> = HashMap::new();
    for profile in profiles {
        profiles_by_show
            .entry(profile.show_id)
            .or_default()
            .push(profile);
    }
    let mut files_by_show: HashMap<i32, Vec<_>> = HashMap::new();
    for file in files {
        files_by_show.entry(file.show_id).or_default().push(file);
    }
    let links_by_file = links_by_file(&links);
    let mut format_cache = HashMap::new();
    let mut wanted_shows = Vec::new();
    for show in shows {
        let show_id = show.id;
        let show_episodes = episodes_by_show.remove(&show_id).unwrap_or_default();
        let show_profiles = profiles_by_show.remove(&show_id).unwrap_or_default();
        let show_files = files_by_show.remove(&show_id).unwrap_or_default();
        let profile_choices: Vec<(Option<i32>, bool)> = if show_profiles.is_empty() {
            vec![(None, true)]
        } else {
            show_profiles
                .iter()
                .map(|profile| (Some(profile.quality_profile_id), profile.is_primary))
                .collect()
        };
        for (profile_choice, is_primary) in profile_choices {
            let input = match scoring
                .input(state, &show_profiles, profile_choice, &mut format_cache)
                .await
            {
                Ok(input) => input,
                Err(problem) => {
                    tracing::warn!(
                        show_id,
                        profile_id = ?profile_choice,
                        detail = %problem.title,
                        "missing search could not read the show's wanted episodes"
                    );
                    continue;
                }
            };
            let Some(context) = wanted_show_from(
                &show,
                is_primary,
                &input,
                &show_episodes,
                &show_files,
                &links_by_file,
                today,
            ) else {
                continue;
            };
            wanted_shows.push(context);
        }
    }
    Ok(wanted_shows)
}

/// The wanted items of the scheduled missing search, in run order: never
/// searched first, then the oldest stored search time, then by title and
/// episode. The Wanted page lists the same items.
pub(crate) struct WantedQueue {
    pub(crate) shows: Vec<WantedShow>,
    pub(crate) items: Vec<RunItem>,
}

pub(crate) async fn collect_wanted(state: &AppState, today: &str) -> Result<WantedQueue, String> {
    collect_wanted_in(state, today, None).await
}

/// [`collect_wanted`] limited to titles in `root_folder_ids` when set.
pub(crate) async fn collect_wanted_in(
    state: &AppState,
    today: &str,
    root_folder_ids: Option<&[i32]>,
) -> Result<WantedQueue, String> {
    if root_folder_ids.is_some_and(|ids| ids.is_empty()) {
        return Ok(WantedQueue {
            shows: Vec::new(),
            items: Vec::new(),
        });
    }
    let wanted = match root_folder_ids {
        Some(ids) => db::movies::wanted_in_root_folders(&state.db, usize::MAX, ids).await,
        None => db::movies::wanted(&state.db, usize::MAX).await,
    }
    .map_err(|error| error.to_string())?;
    let mut queue = Vec::new();
    for item in wanted {
        queue.push(RunItem {
            last_search_at: item.profile.last_search_at.clone(),
            order: RunOrder {
                kind: RunOrderKind::Movie,
                title: item.movie.model.sort_title.clone(),
                number: i32::from(!item.profile.is_primary),
                sub_number: item.profile.id,
                profile_order: 0,
                profile_id: 0,
                id: item.movie.model.id,
            },
            kind: RunKind::Movie(Box::new(item)),
        });
    }
    let show_models: Vec<_> = match root_folder_ids {
        Some(ids) => db::shows::list_monitored_in_root_folders(&state.db, ids)
            .await
            .map_err(|error| error.to_string())?,
        None => db::shows::list(&state.db)
            .await
            .map_err(|error| error.to_string())?
            .into_iter()
            .filter(|show| show.monitored)
            .collect(),
    };
    let shows = wanted_shows_for(state, show_models, today).await?;
    let profile_ids: Vec<i32> = shows
        .iter()
        .filter_map(|show| show.show_profile_id)
        .collect();
    let profile_search_times = db::shows::profile_episode_search_times(&state.db, &profile_ids)
        .await
        .map_err(|error| error.to_string())?;
    for (show_index, show_context) in shows.iter().enumerate() {
        for episode in &show_context.episodes {
            if !show_context.wanted.contains_key(&episode.id) {
                continue;
            }
            let last_search_at = match show_context.show_profile_id {
                Some(link) => profile_search_times.get(&(link, episode.id)).cloned(),
                None => episode.last_search_at.clone(),
            };
            queue.push(RunItem {
                last_search_at,
                order: RunOrder {
                    kind: RunOrderKind::Episode,
                    title: show_context.show.sort_title.clone(),
                    number: episode.season_number,
                    sub_number: episode.episode_number,
                    profile_order: i32::from(!show_context.is_primary),
                    profile_id: show_context.show_profile_id.unwrap_or(0),
                    id: episode.id,
                },
                kind: RunKind::Episode {
                    show_index,
                    episode_id: episode.id,
                },
            });
        }
    }
    queue.sort_by(|a, b| {
        a.last_search_at
            .cmp(&b.last_search_at)
            .then_with(|| a.order.cmp(&b.order))
    });
    Ok(WantedQueue {
        shows,
        items: queue,
    })
}

/// The scheduler run: searches the wanted items, never-searched first and
/// then by the oldest stored search time, up to the run limit
/// (docs/07-release-scoring.md, "Missing search order"). Movie profiles and
/// episodes share the order, which lives in the database so it survives a
/// restart. Each attempted item records its search time whatever the result,
/// so an item that finds no release does not stay at the front. A failing
/// indexer or grab is logged and does not end the run.
pub async fn run(state: &AppState) -> Result<SearchSummary, String> {
    if crate::automation::paused(state).await {
        tracing::info!("missing search skipped because automation is paused");
        return Ok(SearchSummary::default());
    }
    let limit = run_limit(state).await;
    if limit == 0 {
        return Ok(SearchSummary::default());
    }
    let delay = indexer_delay_ms(state).await;
    let today = today();
    let WantedQueue {
        shows,
        items: queue,
    } = collect_wanted(state, &today).await?;

    let mut summary = SearchSummary::default();
    let mut requests = 0usize;
    let mut handled_episodes: HashSet<(usize, i32)> = HashSet::new();
    let mut searched_seasons: HashSet<(usize, i32)> = HashSet::new();
    let mut skipped_seasons: HashSet<(usize, i32)> = HashSet::new();
    for item in queue {
        if summary.searched as usize >= limit {
            break;
        }
        match item.kind {
            RunKind::Movie(item) => {
                let movie = &item.movie;
                match wanted_movie_profile(state, movie, &item.profile, &today).await {
                    Ok(Some(_)) => {}
                    Ok(None) => continue,
                    Err(problem) => {
                        tracing::warn!(
                            movie_id = movie.model.id,
                            movie_profile_id = item.profile.id,
                            detail = %problem.title,
                            "missing search could not score the existing file"
                        );
                        continue;
                    }
                }
                let Some(_guard) = claim_movie_profile_search(state, item.profile.id).await? else {
                    continue;
                };
                if requests > 0 {
                    sleep_delay(delay).await;
                }
                requests += 1;
                summary.searched += 1;
                let searched_at = db::now();
                db::movies::mark_profile_searched(&state.db, item.profile.id, &searched_at)
                    .await
                    .map_err(|error| error.to_string())?;
                summary.grabbed += search_wanted_movie_profile(
                    state,
                    movie,
                    item.profile.id,
                    crate::events::SYSTEM_ACTOR,
                )
                .await
                .grabbed;
            }
            RunKind::Episode {
                show_index,
                episode_id,
            } => {
                if handled_episodes.contains(&(show_index, episode_id)) {
                    continue;
                }
                let show_context = &shows[show_index];
                let show_id = show_context.show.id;
                let show_profile_id = show_context.show_profile_id;
                let search_profile_id = profile_param(show_context.quality_profile_id);
                let Some(season) = show_context
                    .episodes
                    .iter()
                    .find(|episode| episode.id == episode_id)
                    .map(|episode| episode.season_number)
                else {
                    continue;
                };
                if skipped_seasons.contains(&(show_index, season)) {
                    continue;
                }
                let season_ids = season_wanted_ids(show_context, season);
                if season_whole_wanted(show_context, season)
                    && season_ids.first().copied() == Some(episode_id)
                    && !searched_seasons.contains(&(show_index, season))
                {
                    let Some(_season_guard) =
                        InFlightGuard::claim(season_search_key(show_id, show_profile_id, season))
                    else {
                        skipped_seasons.insert((show_index, season));
                        continue;
                    };
                    let season_active = match show_profile_id {
                        Some(link) => {
                            db::downloads::has_active_for_show_profile(&state.db, link, &season_ids)
                                .await
                        }
                        None => {
                            db::downloads::has_active_for_episodes(&state.db, &season_ids).await
                        }
                    };
                    let season_active = match season_active {
                        Ok(active) => active,
                        Err(error) => {
                            tracing::warn!(
                                show_id,
                                season,
                                %error,
                                "missing search could not check active season downloads"
                            );
                            true
                        }
                    };
                    if !season_active {
                        let show = show_context.show.clone();
                        let episodes = show_context.episodes.clone();
                        if requests > 0 {
                            sleep_delay(delay).await;
                        }
                        requests += 1;
                        summary.searched += 1;
                        let searched_at = db::now();
                        mark_show_episodes_searched(
                            state,
                            show_profile_id,
                            &[episode_id],
                            &searched_at,
                        )
                        .await?;
                        searched_seasons.insert((show_index, season));
                        let result = search_tv(
                            state.clone(),
                            show,
                            episodes,
                            TvTarget::Season(season),
                            search_profile_id,
                            db::indexers::SearchKind::Automatic,
                            crate::events::SYSTEM_ACTOR,
                        )
                        .await;
                        match result {
                            Ok(found) => {
                                if let Some(release) = grab_best_tv_release(
                                    state,
                                    &found.releases,
                                    crate::events::SYSTEM_ACTOR,
                                )
                                .await
                                {
                                    summary.grabbed += 1;
                                    let covered: Vec<i32> = release
                                        .episode_ids
                                        .iter()
                                        .copied()
                                        .filter(|id| show_context.wanted.contains_key(id))
                                        .collect();
                                    if !covered.is_empty() {
                                        let searched_at = db::now();
                                        mark_show_episodes_searched(
                                            state,
                                            show_profile_id,
                                            &covered,
                                            &searched_at,
                                        )
                                        .await?;
                                        handled_episodes
                                            .extend(covered.iter().map(|id| (show_index, *id)));
                                        if covered.contains(&episode_id) {
                                            continue;
                                        }
                                    }
                                }
                            }
                            Err(problem) => {
                                tracing::warn!(
                                    show_id,
                                    season,
                                    detail = %problem.title,
                                    "season search failed"
                                );
                            }
                        }
                    }
                }
                let show_context = &shows[show_index];
                let _guard = match claim_episode_search(state, show_profile_id, episode_id).await {
                    Ok(Some(guard)) => guard,
                    Ok(None) => continue,
                    Err(error) => {
                        tracing::warn!(episode_id, %error, "missing episode search failed");
                        continue;
                    }
                };
                if requests > 0 {
                    sleep_delay(delay).await;
                }
                requests += 1;
                summary.searched += 1;
                let searched_at = db::now();
                mark_show_episodes_searched(state, show_profile_id, &[episode_id], &searched_at)
                    .await?;
                let show = show_context.show.clone();
                let episodes = show_context.episodes.clone();
                summary.grabbed += search_wanted_episode(
                    state,
                    &show,
                    &episodes,
                    episode_id,
                    show_context.quality_profile_id,
                    crate::events::SYSTEM_ACTOR,
                )
                .await
                .grabbed;
            }
        }
    }
    Ok(summary)
}

/// Searches the wanted episodes of one show: a season pack first when every
/// episode of the season is wanted, then each wanted episode on its own
/// (docs/07-release-scoring.md, "Season search"). At most `max_searches`
/// searches run; `delay_first` pauses before the first one when an earlier
/// search already ran in this cycle.
pub(crate) async fn search_show_missing(
    state: &AppState,
    show: &db::entities::shows::Model,
    max_searches: usize,
    delay_ms: u64,
    delay_first: bool,
    actor: &str,
) -> SearchSummary {
    search_show_missing_for_profiles(
        state,
        show,
        max_searches,
        delay_ms,
        delay_first,
        actor,
        None,
    )
    .await
}

/// [`search_show_missing`] limited to the given show quality profile ids
/// when `allowed` is set (a named compatibility address). `Some(&[])`
/// searches nothing.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn search_show_missing_for_profiles(
    state: &AppState,
    show: &db::entities::shows::Model,
    max_searches: usize,
    delay_ms: u64,
    delay_first: bool,
    actor: &str,
    allowed: Option<&[i32]>,
) -> SearchSummary {
    let mut summary = SearchSummary::default();
    if max_searches == 0 {
        return summary;
    }
    let episodes = match db::shows::episodes_of(&state.db, show.id).await {
        Ok(episodes) => episodes,
        Err(error) => {
            tracing::warn!(show_id = show.id, %error, "missing episode search failed");
            return summary;
        }
    };
    let links = match db::shows::profiles_of(&state.db, show.id).await {
        Ok(links) => links,
        Err(error) => {
            tracing::warn!(show_id = show.id, %error, "missing episode search failed");
            return summary;
        }
    };
    let links: Vec<_> = match allowed {
        Some(ids) => links
            .into_iter()
            .filter(|link| ids.contains(&link.quality_profile_id))
            .collect(),
        None => links,
    };
    let address_present: HashSet<i32> = if allowed.is_some() {
        let link_ids: HashSet<i32> = links.iter().map(|link| link.id).collect();
        let files = match db::shows::files_of(&state.db, show.id).await {
            Ok(files) => files,
            Err(error) => {
                tracing::warn!(show_id = show.id, %error, "missing episode search could not read episode files");
                return summary;
            }
        };
        let file_ids: HashSet<i32> = files
            .into_iter()
            .filter(|file| {
                file.show_profile_id
                    .is_some_and(|link_id| link_ids.contains(&link_id))
            })
            .map(|file| file.id)
            .collect();
        let file_links = match db::shows::file_links_of(&state.db, &[show.id]).await {
            Ok(links) => links,
            Err(error) => {
                tracing::warn!(show_id = show.id, %error, "missing episode search could not read episode files");
                return summary;
            }
        };
        file_links
            .into_iter()
            .filter(|link| file_ids.contains(&link.episode_file_id))
            .map(|link| link.episode_id)
            .collect()
    } else {
        HashSet::new()
    };
    let choices: Vec<Option<i32>> = if links.is_empty() {
        if allowed.is_some() {
            Vec::new()
        } else {
            vec![None]
        }
    } else {
        links
            .iter()
            .map(|link| Some(link.quality_profile_id))
            .collect()
    };
    let today = today();
    for profile_choice in choices {
        if summary.searched as usize >= max_searches {
            break;
        }
        let input = match tv_scoring_input(state, show.id, profile_choice).await {
            Ok(input) => input,
            Err(problem) => {
                tracing::warn!(
                    show_id = show.id,
                    profile_id = ?profile_choice,
                    detail = %problem.title,
                    "missing episode search could not read the quality profile"
                );
                continue;
            }
        };
        let existing =
            match existing_episode_files(state, show, input.show_profile_id, &input.scored_formats)
                .await
            {
                Ok(existing) => existing,
                Err(problem) => {
                    tracing::warn!(
                        show_id = show.id,
                        profile_id = ?profile_choice,
                        detail = %problem.title,
                        "missing episode search could not read episode files"
                    );
                    continue;
                }
            };
        let wanted_ids: HashSet<i32> = wanted_episode_ids(&episodes, &existing, &input, &today)
            .into_iter()
            .filter(|episode_id| !address_present.contains(episode_id))
            .collect();
        let mut by_season: BTreeMap<i32, Vec<db::entities::episodes::Model>> = BTreeMap::new();
        for episode in episodes
            .iter()
            .filter(|episode| wanted_ids.contains(&episode.id))
        {
            by_season
                .entry(episode.season_number)
                .or_default()
                .push(episode.clone());
        }
        for (season, wanted) in &by_season {
            if summary.searched as usize >= max_searches {
                break;
            }
            let whole_season = whole_season_wanted(&episodes, *season, |episode_id| {
                wanted_ids.contains(&episode_id)
            });
            let mut grabbed_episodes: HashSet<i32> = HashSet::new();
            if whole_season {
                let Some(_season_guard) = InFlightGuard::claim(season_search_key(
                    show.id,
                    input.show_profile_id,
                    *season,
                )) else {
                    continue;
                };
                if summary.searched > 0 || delay_first {
                    sleep_delay(delay_ms).await;
                }
                summary.searched += 1;
                let season_ids: Vec<i32> = wanted.iter().map(|episode| episode.id).collect();
                let searched_at = db::now();
                if let Err(error) = mark_show_episodes_searched(
                    state,
                    input.show_profile_id,
                    &season_ids,
                    &searched_at,
                )
                .await
                {
                    tracing::warn!(
                        show_id = show.id,
                        season,
                        %error,
                        "could not record the season search time"
                    );
                }
                match search_tv(
                    state.clone(),
                    show.clone(),
                    episodes.clone(),
                    TvTarget::Season(*season),
                    profile_param(input.quality_profile_id),
                    db::indexers::SearchKind::Automatic,
                    actor,
                )
                .await
                {
                    Ok(found) => {
                        if let Some(release) =
                            grab_best_tv_release(state, &found.releases, actor).await
                        {
                            summary.grabbed += 1;
                            grabbed_episodes.extend(release.episode_ids.iter().copied());
                        }
                    }
                    Err(problem) => {
                        tracing::warn!(
                            show_id = show.id,
                            season,
                            detail = %problem.title,
                            "season search failed"
                        );
                    }
                }
            }
            for episode in wanted {
                if grabbed_episodes.contains(&episode.id) {
                    continue;
                }
                if summary.searched as usize >= max_searches {
                    break;
                }
                let _guard =
                    match claim_episode_search(state, input.show_profile_id, episode.id).await {
                        Ok(Some(guard)) => guard,
                        Ok(None) => continue,
                        Err(error) => {
                            tracing::warn!(
                                episode_id = episode.id,
                                %error,
                                "missing episode search failed"
                            );
                            continue;
                        }
                    };
                if summary.searched > 0 || delay_first {
                    sleep_delay(delay_ms).await;
                }
                summary.searched += 1;
                let searched_at = db::now();
                if let Err(error) = mark_show_episodes_searched(
                    state,
                    input.show_profile_id,
                    &[episode.id],
                    &searched_at,
                )
                .await
                {
                    tracing::warn!(
                        show_id = show.id,
                        episode_id = episode.id,
                        %error,
                        "could not record the episode search time"
                    );
                }
                match search_tv(
                    state.clone(),
                    show.clone(),
                    episodes.clone(),
                    TvTarget::Episode(episode.id),
                    profile_param(input.quality_profile_id),
                    db::indexers::SearchKind::Automatic,
                    actor,
                )
                .await
                {
                    Ok(found) => {
                        summary.grabbed += grab_best_tv(state, &found.releases, actor).await
                    }
                    Err(problem) => {
                        tracing::warn!(
                            episode_id = episode.id,
                            detail = %problem.title,
                            "episode search failed"
                        );
                    }
                }
            }
        }
    }
    summary
}

/// Searches the given episodes now, whatever their wanted state beyond
/// having aired: used to replace a failed show download. Each episode is
/// checked against active downloads of the failed download's show profile,
/// searched with that profile's quality profile, and its best accepted
/// release is grabbed. When every episode of the season is wanted for the
/// profile, the season is searched first so a season pack can replace the
/// failed download.
pub(crate) async fn search_tv_episodes(
    state: &AppState,
    episode_ids: &[i32],
    show_profile_id: Option<i32>,
    actor: &str,
) -> Result<SearchSummary, String> {
    let mut summary = SearchSummary::default();
    if episode_ids.is_empty() {
        return Ok(summary);
    }
    let failed = db::shows::episodes_by_ids(&state.db, episode_ids)
        .await
        .map_err(|error| error.to_string())?;
    let mut by_show: BTreeMap<i32, Vec<db::entities::episodes::Model>> = BTreeMap::new();
    for episode in failed {
        by_show.entry(episode.show_id).or_default().push(episode);
    }
    for (show_id, mut failed_episodes) in by_show {
        let Some(show) = db::shows::find(&state.db, show_id)
            .await
            .map_err(|error| error.to_string())?
        else {
            continue;
        };
        let episodes = db::shows::episodes_of(&state.db, show.id)
            .await
            .map_err(|error| error.to_string())?;
        let links = db::shows::profiles_of(&state.db, show.id)
            .await
            .map_err(|error| error.to_string())?;
        let quality_profile_id = match show_profile_id {
            Some(link) => links
                .iter()
                .find(|profile| profile.id == link)
                .map(|profile| profile.quality_profile_id),
            None => None,
        };
        let wanted_seasons = match tv_scoring_input(state, show.id, quality_profile_id).await {
            Ok(input) => {
                match existing_episode_files(
                    state,
                    &show,
                    input.show_profile_id,
                    &input.scored_formats,
                )
                .await
                {
                    Ok(existing) => {
                        let today = today();
                        let wanted_ids = wanted_episode_ids(&episodes, &existing, &input, &today);
                        episodes
                            .iter()
                            .map(|episode| episode.season_number)
                            .filter(|season| {
                                whole_season_wanted(&episodes, *season, |episode_id| {
                                    wanted_ids.contains(&episode_id)
                                })
                            })
                            .collect()
                    }
                    Err(problem) => {
                        tracing::warn!(
                            show_id = show.id,
                            detail = %problem.title,
                            "episode re-search could not read episode files"
                        );
                        HashSet::new()
                    }
                }
            }
            Err(problem) => {
                tracing::warn!(
                    show_id = show.id,
                    detail = %problem.title,
                    "episode re-search could not read the quality profile"
                );
                HashSet::new()
            }
        };
        failed_episodes
            .sort_by_key(|episode| (episode.season_number, episode.episode_number, episode.id));
        let mut searched_seasons: HashSet<i32> = HashSet::new();
        let mut handled_episodes: HashSet<i32> = HashSet::new();
        for episode in failed_episodes {
            if handled_episodes.contains(&episode.id) {
                continue;
            }
            let season = episode.season_number;
            if wanted_seasons.contains(&season)
                && !searched_seasons.contains(&season)
                && let Some(_guard) =
                    InFlightGuard::claim(season_search_key(show.id, show_profile_id, season))
            {
                let season_ids: Vec<i32> = episodes
                    .iter()
                    .filter(|episode| episode.season_number == season)
                    .map(|episode| episode.id)
                    .collect();
                let active = match show_profile_id {
                    Some(link) => {
                        db::downloads::has_active_for_show_profile(&state.db, link, &season_ids)
                            .await
                    }
                    None => db::downloads::has_active_for_episodes(&state.db, &season_ids).await,
                };
                let active = match active {
                    Ok(active) => active,
                    Err(error) => {
                        tracing::warn!(
                            show_id = show.id,
                            season,
                            %error,
                            "episode re-search could not check active season downloads"
                        );
                        true
                    }
                };
                searched_seasons.insert(season);
                if !active {
                    summary.searched += 1;
                    match search_tv(
                        state.clone(),
                        show.clone(),
                        episodes.clone(),
                        TvTarget::Season(season),
                        quality_profile_id,
                        db::indexers::SearchKind::Automatic,
                        actor,
                    )
                    .await
                    {
                        Ok(found) => {
                            if let Some(release) =
                                grab_best_tv_release(state, &found.releases, actor).await
                            {
                                summary.grabbed += 1;
                                handled_episodes.extend(release.episode_ids.iter().copied());
                                if release.episode_ids.contains(&episode.id) {
                                    continue;
                                }
                            }
                        }
                        Err(problem) => {
                            tracing::warn!(
                                show_id = show.id,
                                season,
                                detail = %problem.title,
                                "season re-search failed"
                            );
                        }
                    }
                }
            }
            if handled_episodes.contains(&episode.id) {
                continue;
            }
            let _guard = match claim_episode_search(state, show_profile_id, episode.id).await {
                Ok(Some(guard)) => guard,
                Ok(None) => continue,
                Err(error) => {
                    tracing::warn!(
                        episode_id = episode.id,
                        %error,
                        "episode re-search failed"
                    );
                    continue;
                }
            };
            summary.searched += 1;
            match search_tv(
                state.clone(),
                show.clone(),
                episodes.clone(),
                TvTarget::Episode(episode.id),
                quality_profile_id,
                db::indexers::SearchKind::Automatic,
                actor,
            )
            .await
            {
                Ok(found) => summary.grabbed += grab_best_tv(state, &found.releases, actor).await,
                Err(problem) => {
                    tracing::warn!(
                        episode_id = episode.id,
                        detail = %problem.title,
                        "episode re-search failed"
                    );
                }
            }
        }
    }
    Ok(summary)
}

/// The run limit shared by the scheduled run and compat search commands.
pub(crate) async fn run_limit(state: &AppState) -> usize {
    setting_i64(
        state,
        MISSING_SEARCH_LIMIT_KEY,
        DEFAULT_MISSING_SEARCH_LIMIT,
    )
    .await
    .max(0) as usize
}

/// The pause between two searches of a run, shared by compat commands.
pub(crate) async fn indexer_delay_ms(state: &AppState) -> u64 {
    setting_i64(state, INDEXER_DELAY_KEY, DEFAULT_INDEXER_DELAY_MS)
        .await
        .max(0) as u64
}

/// Pauses between two searches when the configured delay is above zero.
pub(crate) async fn sleep_delay(delay_ms: u64) {
    if delay_ms > 0 {
        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
    }
}

/// Grabs the best accepted TV release, if any, and returns the release that
/// was grabbed so its covered episodes can be handled.
async fn grab_best_tv_release<'a>(
    state: &AppState,
    releases: &'a [TvRelease],
    actor: &str,
) -> Option<&'a TvRelease> {
    let accepted: Vec<&'a TvRelease> = releases.iter().filter(|release| release.accepted).collect();
    let ids: Vec<&str> = accepted.iter().map(|release| release.id.as_str()).collect();
    match grab_first_accepted(state, &ids, actor, db::indexer_history::Source::Automatic).await {
        Ok(Some((index, _))) => Some(accepted[index]),
        Ok(None) => None,
        Err(problem) => {
            tracing::warn!(
                detail = problem.detail.as_deref().unwrap_or(&problem.title),
                "could not grab an automatic episode search result"
            );
            None
        }
    }
}

/// Grabs the best accepted TV release, if any.
async fn grab_best_tv(state: &AppState, releases: &[TvRelease], actor: &str) -> u32 {
    u32::from(grab_best_tv_release(state, releases, actor).await.is_some())
}

/// Whether one movie profile is wanted now and why: the movie has reached
/// its minimum availability, and the profile has no file or a file below the
/// profile cutoff while upgrades are allowed (`scoring::wants_file`). Shared
/// by the scheduler run, the per-movie search and the Wanted page, so all
/// three agree on a wanted movie profile.
pub(crate) async fn wanted_movie_profile(
    state: &AppState,
    movie: &db::movies::Movie,
    profile: &db::movies::ProfileLink,
    today: &str,
) -> Result<Option<WantedState>, Problem> {
    if !movie_available(movie, today) {
        return Ok(None);
    }
    let Some(file_id) = profile.file_id else {
        return Ok(Some(WantedState::Missing));
    };
    let scoring = MovieScoringGlobals::load(state).await?;
    let file = db::movies::find_file(&state.db, movie.model.id, file_id)
        .await
        .map_err(internal)?;
    let mut format_cache = HashMap::new();
    wanted_movie_profile_with(
        state,
        movie,
        profile,
        today,
        &scoring,
        file.as_ref(),
        &mut format_cache,
    )
    .await
}

/// [`wanted_movie_profile`] using scoring globals and the existing file row
/// already loaded for the request.
pub(crate) async fn wanted_movie_profile_with(
    state: &AppState,
    movie: &db::movies::Movie,
    profile: &db::movies::ProfileLink,
    today: &str,
    scoring: &MovieScoringGlobals,
    file: Option<&db::entities::movie_files::Model>,
    format_cache: &mut HashMap<i32, Vec<ScoredFormat>>,
) -> Result<Option<WantedState>, Problem> {
    if !movie_available(movie, today) {
        return Ok(None);
    }
    if profile.file_id.is_none() {
        return Ok(Some(WantedState::Missing));
    }
    let file = file.filter(|file| file.movie_id == movie.model.id);
    let input = scoring
        .wanted_input(state, movie, profile, file, format_cache)
        .await?;
    Ok(
        unseenarr_core::scoring::wants_file(&input.profile, input.upgrade_allowed, input.existing)
            .then_some(WantedState::BelowCutoff),
    )
}

fn movie_available(movie: &db::movies::Movie, today: &str) -> bool {
    is_available(
        &movie.model.minimum_availability,
        movie.model.in_cinemas.as_deref(),
        movie.model.digital_release.as_deref(),
        movie.model.physical_release.as_deref(),
        today,
    )
}

/// Claims the search slot for one movie profile unless another search holds
/// it or an active download targets the profile. The guard releases the slot
/// when dropped.
pub(crate) async fn claim_movie_profile_search(
    state: &AppState,
    profile_id: i32,
) -> Result<Option<InFlightGuard>, String> {
    let Some(guard) = InFlightGuard::claim(format!("movie-profile:{profile_id}")) else {
        return Ok(None);
    };
    if db::downloads::has_active_for_profile(&state.db, profile_id)
        .await
        .map_err(|error| error.to_string())?
    {
        return Ok(None);
    }
    Ok(Some(guard))
}

/// Claims the search slot for one episode of a show profile unless another
/// search holds it or an active download covers the episode. The guard
/// releases the slot when dropped.
pub(crate) async fn claim_episode_search(
    state: &AppState,
    show_profile_id: Option<i32>,
    episode_id: i32,
) -> Result<Option<InFlightGuard>, String> {
    let Some(guard) = InFlightGuard::claim(episode_search_key(show_profile_id, episode_id)) else {
        return Ok(None);
    };
    let active = match show_profile_id {
        Some(link) => {
            db::downloads::has_active_for_show_profile(&state.db, link, &[episode_id]).await
        }
        None => db::downloads::has_active_for_episodes(&state.db, &[episode_id]).await,
    };
    match active {
        Ok(true) => Ok(None),
        Ok(false) => Ok(Some(guard)),
        Err(error) => Err(error.to_string()),
    }
}

/// Searches one wanted movie profile as the scheduled run does and grabs the
/// best accepted release. A search failure is logged and counts as no grab.
/// The caller checks the wanted state and claims the profile first.
pub(crate) async fn search_wanted_movie_profile(
    state: &AppState,
    movie: &db::movies::Movie,
    profile_id: i32,
    actor: &str,
) -> SearchSummary {
    let mut summary = SearchSummary {
        searched: 1,
        grabbed: 0,
    };
    match search_movie_profile(
        state.clone(),
        movie.clone(),
        Some(profile_id),
        db::indexers::SearchKind::Automatic,
        actor,
    )
    .await
    {
        Ok(found) => summary.grabbed = grab_best(state, &found.releases, actor).await,
        Err(problem) => {
            tracing::warn!(
                movie_id = movie.model.id,
                movie_profile_id = profile_id,
                detail = %problem.title,
                "missing search failed for a movie profile"
            );
        }
    }
    summary
}

/// Searches one wanted episode as the scheduled run does and grabs the best
/// accepted release. A search failure is logged and counts as no grab. The
/// caller checks the wanted state and claims the episode first.
pub(crate) async fn search_wanted_episode(
    state: &AppState,
    show: &db::entities::shows::Model,
    episodes: &[db::entities::episodes::Model],
    episode_id: i32,
    quality_profile_id: i32,
    actor: &str,
) -> SearchSummary {
    let mut summary = SearchSummary {
        searched: 1,
        grabbed: 0,
    };
    match search_tv(
        state.clone(),
        show.clone(),
        episodes.to_vec(),
        TvTarget::Episode(episode_id),
        profile_param(quality_profile_id),
        db::indexers::SearchKind::Automatic,
        actor,
    )
    .await
    {
        Ok(found) => summary.grabbed += grab_best_tv(state, &found.releases, actor).await,
        Err(problem) => {
            tracing::warn!(
                episode_id,
                detail = %problem.title,
                "episode search failed"
            );
        }
    }
    summary
}

/// Searches the wanted profiles of one movie now. Used by
/// `POST /api/v1/movies/{id}/search`, by "search on add", and by the
/// poller's re-search after a failed download.
pub(crate) async fn search_movie(
    state: &AppState,
    movie: &db::movies::Movie,
    actor: &str,
) -> Result<SearchSummary, Problem> {
    search_movie_for_profiles(state, movie, actor, None).await
}

/// [`search_movie`] limited to the given movie quality profile ids when
/// `allowed` is set (a named compatibility address). `Some(&[])` searches
/// nothing.
pub(crate) async fn search_movie_for_profiles(
    state: &AppState,
    movie: &db::movies::Movie,
    actor: &str,
    allowed: Option<&[i32]>,
) -> Result<SearchSummary, Problem> {
    let today = today();
    if !movie_available(movie, &today) {
        return Ok(SearchSummary::default());
    }
    let mut summary = SearchSummary::default();
    for profile in &movie.profiles {
        if allowed.is_some_and(|ids| !ids.contains(&profile.quality_profile_id)) {
            continue;
        }
        if wanted_movie_profile(state, movie, profile, &today)
            .await?
            .is_none()
        {
            continue;
        }
        let Some(_guard) = claim_movie_profile_search(state, profile.id)
            .await
            .map_err(internal)?
        else {
            continue;
        };
        summary.searched += 1;
        let found = search_movie_profile(
            state.clone(),
            movie.clone(),
            Some(profile.id),
            db::indexers::SearchKind::Automatic,
            actor,
        )
        .await?;
        summary.grabbed += grab_best(state, &found.releases, actor).await;
    }
    Ok(summary)
}

/// Grabs the best accepted release, if any. A failure is logged and does not
/// stop the other profiles.
async fn grab_best(state: &AppState, releases: &[crate::releases::Release], actor: &str) -> u32 {
    let ids: Vec<&str> = releases
        .iter()
        .filter(|release| release.accepted)
        .map(|release| release.id.as_str())
        .collect();
    match grab_first_accepted(state, &ids, actor, db::indexer_history::Source::Automatic).await {
        Ok(Some(_)) => 1,
        Ok(None) => 0,
        Err(problem) => {
            tracing::warn!(
                detail = problem.detail.as_deref().unwrap_or(&problem.title),
                "could not grab an automatic search result"
            );
            0
        }
    }
}

pub(crate) fn today() -> String {
    Utc::now().format("%Y-%m-%d").to_string()
}

async fn setting_i64(state: &AppState, key: &str, default: i64) -> i64 {
    if let Some(raw) = state.settings_overrides.get(key)
        && let Ok(value) = raw.expose().trim().parse::<i64>()
    {
        return value;
    }
    db::settings::get_i64(&state.db, key)
        .await
        .ok()
        .flatten()
        .unwrap_or(default)
}

fn internal(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "missing search");
    Problem::internal()
}

#[cfg(test)]
mod tests {
    use super::InFlightGuard;

    #[test]
    fn profile_can_only_be_claimed_once_until_guard_drops() {
        let key = "movie-profile:-2147483648".to_owned();
        let first = InFlightGuard::claim(key.clone()).expect("first claim should succeed");
        assert!(InFlightGuard::claim(key.clone()).is_none());
        drop(first);
        assert!(InFlightGuard::claim(key).is_some());
    }
}

/// Searches the missing profiles of one movie now.
#[utoipa::path(
    post,
    path = "/api/v1/movies/{id}/search",
    tag = "movies",
    params(("id" = i32, Path, description = "Movie id")),
    responses(
        (status = 200, description = "How many profiles were searched and grabbed", body = SearchSummary),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such movie", body = Problem),
    )
)]
pub async fn search_movie_now(
    caller: Require<SearchRun>,
    State(state): State<AppState>,
    Path(id): Path<i32>,
) -> Result<Json<SearchSummary>, Problem> {
    let movie = db::movies::find(&state.db, id)
        .await
        .map_err(internal)?
        .ok_or_else(Problem::not_found)?;
    ensure_root_folder_access(
        &state,
        &caller,
        Permission::SearchRun,
        movie.model.root_folder_id,
    )
    .await?;
    Ok(Json(
        search_movie(&state, &movie, &crate::events::actor_of(&caller)).await?,
    ))
}

/// Searches the missing episodes of one show now.
#[utoipa::path(
    post,
    path = "/api/v1/shows/{id}/search",
    tag = "shows",
    params(("id" = i32, Path, description = "Show id")),
    responses(
        (status = 200, description = "How many episodes were searched and grabbed", body = SearchSummary),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such show", body = Problem),
    )
)]
pub async fn search_show_now(
    caller: Require<SearchRun>,
    State(state): State<AppState>,
    Path(id): Path<i32>,
) -> Result<Json<SearchSummary>, Problem> {
    let show = db::shows::find(&state.db, id)
        .await
        .map_err(internal)?
        .ok_or_else(Problem::not_found)?;
    ensure_root_folder_access(&state, &caller, Permission::SearchRun, show.root_folder_id).await?;
    Ok(Json(
        search_show_missing(
            &state,
            &show,
            usize::MAX,
            0,
            false,
            &crate::events::actor_of(&caller),
        )
        .await,
    ))
}
