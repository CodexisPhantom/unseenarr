//! Automatic search for missing monitored movies and aired episodes
//! (issue #69, #91, docs/06-state-machines.md).
//!
//! A wanted item is one movie profile without a file or below its profile
//! cutoff, or one monitored, aired episode of a monitored show without a
//! file (or below its profile cutoff). The scheduler searches up to
//! `search.missing_run_limit` wanted items per run, skips a movie before its
//! minimum availability, searches a season as a pack first when every
//! episode of it is wanted, and grabs the
//! best accepted release of each item. `POST /api/v1/movies/{id}/search`
//! and `POST /api/v1/shows/{id}/search` run the same paths for one title.

use std::collections::{BTreeMap, HashSet};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, State};
use chrono::Utc;
use serde::Serialize;
use unseenarr_core::availability::is_available;
use unseenarr_core::permission::Permission;
use unseenarr_core::scoring::{TvTarget, episode_is_wanted};
use utoipa::ToSchema;

use crate::AppState;
use crate::access::{Require, SearchRun, ensure_root_folder_access};
use crate::error::Problem;
use crate::grab::grab_cached;
use crate::releases::search_movie_profile;
use crate::tv_releases::{
    TvRelease, existing_episode_files, search_tv, tv_episode_refs, tv_scoring_input,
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

struct InFlightGuard(String);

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

fn episode_search_key(show_profile_id: Option<i32>, episode_id: i32) -> String {
    match show_profile_id {
        Some(link) => format!("show-profile:{link}:episode:{episode_id}"),
        None => format!("episode:{episode_id}"),
    }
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

/// The scheduler run: searches the wanted items, newest first, up to the run
/// limit. A failing indexer or grab is logged and does not end the run.
pub async fn run(state: &AppState) -> Result<SearchSummary, String> {
    if crate::automation::paused(state).await {
        tracing::debug!("missing search skipped because automation is paused");
        return Ok(SearchSummary::default());
    }
    let limit = run_limit(state).await;
    if limit == 0 {
        return Ok(SearchSummary::default());
    }
    let delay = indexer_delay_ms(state).await;
    let today = today();
    let wanted = db::movies::wanted(&state.db, usize::MAX)
        .await
        .map_err(|error| error.to_string())?;
    let mut summary = SearchSummary::default();
    for item in wanted {
        if summary.searched as usize >= limit {
            break;
        }
        let movie = &item.movie;
        if !is_available(
            &movie.model.minimum_availability,
            movie.model.in_cinemas.as_deref(),
            movie.model.digital_release.as_deref(),
            movie.model.physical_release.as_deref(),
            &today,
        ) {
            continue;
        }
        match profile_wanted(state, movie, &item.profile).await {
            Ok(true) => {}
            Ok(false) => continue,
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
        let Some(_guard) = InFlightGuard::claim(format!("movie-profile:{}", item.profile.id))
        else {
            continue;
        };
        if db::downloads::has_active_for_profile(&state.db, item.profile.id)
            .await
            .map_err(|error| error.to_string())?
        {
            continue;
        }
        if summary.searched > 0 && delay > 0 {
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
        summary.searched += 1;
        match search_movie_profile(
            state.clone(),
            movie.clone(),
            Some(item.profile.id),
            crate::events::SYSTEM_ACTOR,
        )
        .await
        {
            Ok(found) => {
                summary.grabbed +=
                    grab_best(state, &found.releases, crate::events::SYSTEM_ACTOR).await;
            }
            Err(problem) => {
                tracing::warn!(
                    movie_id = movie.model.id,
                    movie_profile_id = item.profile.id,
                    detail = %problem.title,
                    "missing search failed for a movie profile"
                );
            }
        }
    }

    // Wanted episodes of monitored shows share the run limit.
    if (summary.searched as usize) < limit {
        let shows = db::shows::list(&state.db)
            .await
            .map_err(|error| error.to_string())?;
        for show in shows.iter().filter(|show| show.monitored) {
            let remaining = limit - summary.searched as usize;
            if remaining == 0 {
                break;
            }
            let extra = search_show_missing(
                state,
                show,
                remaining,
                delay,
                summary.searched > 0,
                crate::events::SYSTEM_ACTOR,
            )
            .await;
            summary.searched += extra.searched;
            summary.grabbed += extra.grabbed;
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
    let mut summary = SearchSummary::default();
    if max_searches == 0 {
        return summary;
    }
    let input = match tv_scoring_input(state, show.id, None).await {
        Ok(input) => input,
        Err(problem) => {
            tracing::warn!(
                show_id = show.id,
                detail = %problem.title,
                "missing episode search could not read the quality profile"
            );
            return summary;
        }
    };
    let episodes = match db::shows::episodes_of(&state.db, show.id).await {
        Ok(episodes) => episodes,
        Err(error) => {
            tracing::warn!(show_id = show.id, %error, "missing episode search failed");
            return summary;
        }
    };
    let existing =
        match existing_episode_files(state, show.id, input.show_profile_id, &input.scored_formats)
            .await
        {
            Ok(existing) => existing,
            Err(problem) => {
                tracing::warn!(
                    show_id = show.id,
                    detail = %problem.title,
                    "missing episode search could not read episode files"
                );
                return summary;
            }
        };
    let today = today();
    let refs = tv_episode_refs(&episodes);
    let wanted_ids: HashSet<i32> = refs
        .iter()
        .zip(episodes.iter())
        .filter(|(episode, _)| {
            episode_is_wanted(
                episode,
                existing.get(&episode.id).map(|file| file.existing),
                &input.profile,
                input.upgrade_allowed,
                &today,
            )
        })
        .map(|(episode, _)| episode.id)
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
        let season_episodes: Vec<_> = episodes
            .iter()
            .filter(|episode| episode.season_number == *season)
            .collect();
        let whole_season_wanted = !season_episodes.is_empty()
            && season_episodes
                .iter()
                .all(|episode| wanted_ids.contains(&episode.id));
        let mut season_grabbed = false;
        if whole_season_wanted
            && let Some(_season_guard) =
                InFlightGuard::claim(format!("show-season:{}:{season}", show.id))
        {
            if summary.searched > 0 || delay_first {
                sleep_delay(delay_ms).await;
            }
            summary.searched += 1;
            match search_tv(
                state.clone(),
                show.clone(),
                episodes.clone(),
                TvTarget::Season(*season),
                None,
                false,
                actor,
            )
            .await
            {
                Ok(found) => {
                    let grabbed = grab_best_tv(state, &found.releases, actor).await;
                    summary.grabbed += grabbed;
                    season_grabbed = grabbed > 0;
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
            if season_grabbed {
                continue;
            }
        }
        for episode in wanted {
            if summary.searched as usize >= max_searches {
                break;
            }
            let Some(_guard) =
                InFlightGuard::claim(episode_search_key(input.show_profile_id, episode.id))
            else {
                continue;
            };
            let active = match input.show_profile_id {
                Some(link) => {
                    db::downloads::has_active_for_show_profile(&state.db, link, &[episode.id]).await
                }
                None => db::downloads::has_active_for_episodes(&state.db, &[episode.id]).await,
            };
            match active {
                Ok(true) => continue,
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(episode_id = episode.id, %error, "missing episode search failed");
                    continue;
                }
            }
            if summary.searched > 0 || delay_first {
                sleep_delay(delay_ms).await;
            }
            summary.searched += 1;
            match search_tv(
                state.clone(),
                show.clone(),
                episodes.clone(),
                TvTarget::Episode(episode.id),
                None,
                false,
                actor,
            )
            .await
            {
                Ok(found) => summary.grabbed += grab_best_tv(state, &found.releases, actor).await,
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
    summary
}

/// Searches the given episodes now, whatever their wanted state beyond
/// having aired: used to replace a failed show download. Each episode is
/// checked against active downloads of the failed download's show profile,
/// searched with that profile's quality profile, and its best accepted
/// release is grabbed.
pub(crate) async fn search_tv_episodes(
    state: &AppState,
    episode_ids: &[i32],
    show_profile_id: Option<i32>,
    actor: &str,
) -> Result<SearchSummary, String> {
    let mut summary = SearchSummary::default();
    for episode_id in episode_ids {
        let Some(_guard) = InFlightGuard::claim(episode_search_key(show_profile_id, *episode_id))
        else {
            continue;
        };
        let active = match show_profile_id {
            Some(link) => {
                db::downloads::has_active_for_show_profile(&state.db, link, &[*episode_id]).await
            }
            None => db::downloads::has_active_for_episodes(&state.db, &[*episode_id]).await,
        };
        if active.map_err(|error| error.to_string())? {
            continue;
        }
        let Some(episode) = db::shows::episodes_by_ids(&state.db, &[*episode_id])
            .await
            .map_err(|error| error.to_string())?
            .pop()
        else {
            continue;
        };
        let Some(show) = db::shows::find(&state.db, episode.show_id)
            .await
            .map_err(|error| error.to_string())?
        else {
            continue;
        };
        let episodes = db::shows::episodes_of(&state.db, show.id)
            .await
            .map_err(|error| error.to_string())?;
        let quality_profile_id = match show_profile_id {
            Some(link) => db::shows::profiles_of(&state.db, show.id)
                .await
                .map_err(|error| error.to_string())?
                .into_iter()
                .find(|profile| profile.id == link)
                .map(|profile| profile.quality_profile_id),
            None => None,
        };
        summary.searched += 1;
        match search_tv(
            state.clone(),
            show,
            episodes,
            TvTarget::Episode(*episode_id),
            quality_profile_id,
            false,
            actor,
        )
        .await
        {
            Ok(found) => summary.grabbed += grab_best_tv(state, &found.releases, actor).await,
            Err(problem) => {
                tracing::warn!(
                    episode_id,
                    detail = %problem.title,
                    "episode re-search failed"
                );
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

/// Grabs the best accepted TV release, if any.
async fn grab_best_tv(state: &AppState, releases: &[TvRelease], actor: &str) -> u32 {
    let Some(release) = releases.iter().find(|release| release.accepted) else {
        return 0;
    };
    match grab_cached(state, &release.id, actor).await {
        Ok(_) => 1,
        Err(problem) => {
            tracing::warn!(
                release_id = %release.id,
                detail = %problem.title,
                "could not grab an automatic episode search result"
            );
            0
        }
    }
}

/// Whether one movie profile is wanted: it has no file, or its file is
/// below the profile cutoff while upgrades are allowed
/// (`scoring::wants_file`). Shared by the scheduler run and the per-movie
/// search, so a below-cutoff profile is searched by both.
pub(crate) async fn profile_wanted(
    state: &AppState,
    movie: &db::movies::Movie,
    profile: &db::movies::ProfileLink,
) -> Result<bool, Problem> {
    if profile.file_id.is_none() {
        return Ok(true);
    }
    let input = crate::releases::scoring_input(state, movie, Some(profile.id)).await?;
    Ok(unseenarr_core::scoring::wants_file(
        &input.profile,
        input.upgrade_allowed,
        input.existing,
    ))
}

/// Searches the wanted profiles of one movie now. Used by
/// `POST /api/v1/movies/{id}/search`, by "search on add", and by the
/// poller's re-search after a failed download.
pub(crate) async fn search_movie(
    state: &AppState,
    movie: &db::movies::Movie,
    actor: &str,
) -> Result<SearchSummary, Problem> {
    let today = today();
    if !is_available(
        &movie.model.minimum_availability,
        movie.model.in_cinemas.as_deref(),
        movie.model.digital_release.as_deref(),
        movie.model.physical_release.as_deref(),
        &today,
    ) {
        return Ok(SearchSummary::default());
    }
    let mut summary = SearchSummary::default();
    for profile in &movie.profiles {
        if !profile_wanted(state, movie, profile).await? {
            continue;
        }
        let Some(_guard) = InFlightGuard::claim(format!("movie-profile:{}", profile.id)) else {
            continue;
        };
        if db::downloads::has_active_for_profile(&state.db, profile.id)
            .await
            .map_err(internal)?
        {
            continue;
        }
        summary.searched += 1;
        let found =
            search_movie_profile(state.clone(), movie.clone(), Some(profile.id), actor).await?;
        summary.grabbed += grab_best(state, &found.releases, actor).await;
    }
    Ok(summary)
}

/// Grabs the best accepted release, if any. A failure is logged and does not
/// stop the other profiles.
async fn grab_best(state: &AppState, releases: &[crate::releases::Release], actor: &str) -> u32 {
    let Some(release) = releases.iter().find(|release| release.accepted) else {
        return 0;
    };
    match grab_cached(state, &release.id, actor).await {
        Ok(_) => 1,
        Err(problem) => {
            tracing::warn!(
                release_id = %release.id,
                detail = %problem.title,
                "could not grab an automatic search result"
            );
            0
        }
    }
}

fn today() -> String {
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
