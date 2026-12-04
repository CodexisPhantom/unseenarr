//! Automatic search for missing monitored movies (issue #69,
//! docs/06-state-machines.md).
//!
//! A wanted item is one movie profile without a file. The scheduler searches
//! up to `search.missing_run_limit` wanted items per run, skips a movie before
//! its minimum availability, and grabs the best accepted release of each
//! profile. `POST /api/v1/movies/{id}/search` runs the same path for one movie.

use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, State};
use chrono::Utc;
use serde::Serialize;
use unseenarr_core::availability::is_available;
use unseenarr_core::permission::Permission;
use utoipa::ToSchema;

use crate::AppState;
use crate::access::{Require, SearchRun, ensure_root_folder_access};
use crate::error::Problem;
use crate::grab::grab_cached;
use crate::releases::search_movie_profile;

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

static IN_FLIGHT: OnceLock<Mutex<HashSet<i32>>> = OnceLock::new();

struct InFlightGuard(i32);

impl InFlightGuard {
    fn claim(profile_id: i32) -> Option<Self> {
        let in_flight = IN_FLIGHT.get_or_init(|| Mutex::new(HashSet::new()));
        let mut in_flight = in_flight.lock().unwrap_or_else(|error| error.into_inner());
        in_flight.insert(profile_id).then(|| Self(profile_id))
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let in_flight = IN_FLIGHT.get_or_init(|| Mutex::new(HashSet::new()));
        let mut in_flight = in_flight.lock().unwrap_or_else(|error| error.into_inner());
        in_flight.remove(&self.0);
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
    let limit = setting_i64(
        state,
        MISSING_SEARCH_LIMIT_KEY,
        DEFAULT_MISSING_SEARCH_LIMIT,
    )
    .await
    .max(0) as usize;
    if limit == 0 {
        return Ok(SearchSummary::default());
    }
    let delay = setting_i64(state, INDEXER_DELAY_KEY, DEFAULT_INDEXER_DELAY_MS)
        .await
        .max(0) as u64;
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
        if item.profile.file_id.is_some() {
            let input =
                match crate::releases::scoring_input(state, movie, Some(item.profile.id)).await {
                    Ok(input) => input,
                    Err(problem) => {
                        tracing::warn!(
                            movie_id = movie.model.id,
                            movie_profile_id = item.profile.id,
                            detail = %problem.title,
                            "missing search could not score the existing file"
                        );
                        continue;
                    }
                };
            if !unseenarr_core::scoring::wants_file(
                &input.profile,
                input.upgrade_allowed,
                input.existing,
            ) {
                continue;
            }
        }
        let Some(_guard) = InFlightGuard::claim(item.profile.id) else {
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
        match search_movie_profile(state.clone(), movie.clone(), Some(item.profile.id)).await {
            Ok(found) => summary.grabbed += grab_best(state, &found.releases).await,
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
    Ok(summary)
}

/// Searches the wanted profiles of one movie now. Used by
/// `POST /api/v1/movies/{id}/search` and by "search on add".
pub(crate) async fn search_movie(
    state: &AppState,
    movie: &db::movies::Movie,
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
    for profile in movie
        .profiles
        .iter()
        .filter(|profile| profile.file_id.is_none())
    {
        let Some(_guard) = InFlightGuard::claim(profile.id) else {
            continue;
        };
        if db::downloads::has_active_for_profile(&state.db, profile.id)
            .await
            .map_err(internal)?
        {
            continue;
        }
        summary.searched += 1;
        let found = search_movie_profile(state.clone(), movie.clone(), Some(profile.id)).await?;
        summary.grabbed += grab_best(state, &found.releases).await;
    }
    Ok(summary)
}

/// Grabs the best accepted release, if any. A failure is logged and does not
/// stop the other profiles.
async fn grab_best(state: &AppState, releases: &[crate::releases::Release]) -> u32 {
    let Some(release) = releases.iter().find(|release| release.accepted) else {
        return 0;
    };
    match grab_cached(state, &release.id).await {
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
        let first = InFlightGuard::claim(i32::MIN).expect("first claim should succeed");
        assert!(InFlightGuard::claim(i32::MIN).is_none());
        drop(first);
        assert!(InFlightGuard::claim(i32::MIN).is_some());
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
    Ok(Json(search_movie(&state, &movie).await?))
}
