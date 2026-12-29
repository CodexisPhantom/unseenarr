//! The Wanted page (`GET /api/v1/wanted`, `POST /api/v1/wanted/search`,
//! issue #684): missing movies and episodes, and items below their profile
//! cutoff. The list uses the same wanted rules and order as the scheduled
//! missing search (`missing_search`), is paged on the server, and hides items
//! outside the caller's libraries. The search runs the same per-item search
//! as the scheduled run for one item or a selection.

use std::collections::{HashMap, HashSet};

use axum::Json;
use axum::extract::{Query, State};
use serde::{Deserialize, Serialize};
use unseenarr_core::permission::Permission;
use utoipa::{IntoParams, ToSchema};

use crate::AppState;
use crate::access::{
    LibraryRead, Require, SearchRun, allowed_root_folders, ensure_root_folder_access,
};
use crate::error::Problem;
use crate::missing_search::{
    RunKind, SearchSummary, WantedQueue, WantedShow, WantedState, claim_episode_search,
    claim_movie_profile_search, collect_wanted_in, indexer_delay_ms, load_tv_scoring_globals,
    search_wanted_episode, search_wanted_movie_profile, sleep_delay, today, wanted_movie_profile,
    wanted_movie_profile_with, wanted_shows_for_with_scoring,
};
use crate::releases::MovieScoringGlobals;
use crate::tv_releases::TvScoringGlobals;

const DEFAULT_PAGE_SIZE: u64 = 50;
const MAX_PAGE_SIZE: u64 = 500;
const MAX_SEARCH_ITEMS: usize = 500;

fn internal(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "wanted");
    Problem::internal()
}

/// Query of `GET /api/v1/wanted`.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub struct WantedParams {
    /// Starts at 1.
    page: Option<u64>,
    /// 1 to 500. Default 50.
    page_size: Option<u64>,
}

/// One wanted item of the Wanted page.
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum WantedItem {
    /// One profile of a monitored movie.
    #[serde(rename_all = "camelCase")]
    Movie {
        movie_id: i32,
        /// The movie profile attachment id (`profiles[].id` of the movie).
        movie_profile_id: i32,
        title: String,
        year: i32,
        quality_profile_id: i32,
        quality_profile_name: String,
        state: WantedState,
    },
    /// One episode of a monitored show for one show profile.
    #[serde(rename_all = "camelCase")]
    Episode {
        show_id: i32,
        /// The show profile attachment id (`profiles[].id` of the show), or
        /// `null` when the show has no profile and uses the default profile.
        show_profile_id: Option<i32>,
        episode_id: i32,
        title: String,
        year: i32,
        season_number: i32,
        episode_number: i32,
        episode_title: String,
        quality_profile_id: i32,
        quality_profile_name: String,
        state: WantedState,
    },
}

/// One server-paged list of wanted items.
#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct WantedPage {
    pub items: Vec<WantedItem>,
    pub page: u64,
    pub page_size: u64,
    pub total: u64,
}

/// One wanted item to search.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum WantedTarget {
    /// One movie profile of the Wanted page.
    #[serde(rename_all = "camelCase")]
    Movie {
        movie_id: i32,
        /// The movie profile attachment id (`profiles[].id` of the movie).
        movie_profile_id: i32,
    },
    /// One episode of a show profile on the Wanted page.
    #[serde(rename_all = "camelCase")]
    Episode {
        episode_id: i32,
        /// The show profile attachment id (`profiles[].id` of the show), or
        /// `null` when the show has no profile and uses the default profile.
        #[serde(default)]
        show_profile_id: Option<i32>,
    },
}

/// Selection search request of `POST /api/v1/wanted/search`.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SearchWantedRequest {
    /// At least one and at most 500 wanted items.
    pub items: Vec<WantedTarget>,
}

fn profile_name(names: &HashMap<i32, String>, id: i32) -> String {
    names.get(&id).cloned().unwrap_or_else(|| {
        if id == 0 {
            unseenarr_core::profile::default_tv_profile().name
        } else {
            format!("Profile {id}")
        }
    })
}

/// One page of wanted items, in the scheduled missing search order. The list
/// holds monitored movie profiles with no file or a file below the cutoff
/// while upgrades are allowed, and monitored, aired episodes of monitored
/// shows that are missing or below their show profile cutoff.
#[utoipa::path(
    get,
    path = "/api/v1/wanted",
    operation_id = "list_wanted",
    tag = "wanted",
    params(WantedParams),
    responses(
        (status = 200, description = "One page of wanted items", body = WantedPage),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn list_wanted(
    caller: Require<LibraryRead>,
    State(state): State<AppState>,
    Query(params): Query<WantedParams>,
) -> Result<Json<WantedPage>, Problem> {
    let page = params.page.unwrap_or(1);
    let page_size = params.page_size.unwrap_or(DEFAULT_PAGE_SIZE);
    if page == 0 {
        return Err(Problem::validation("page", "starts at 1"));
    }
    if !(1..=MAX_PAGE_SIZE).contains(&page_size) {
        return Err(Problem::validation("pageSize", "must be 1 to 500"));
    }
    let allowed = allowed_root_folders(&state, &caller, Permission::LibraryRead).await?;
    let allowed_roots: Option<Vec<i32>> = allowed
        .as_ref()
        .map(|allowed| allowed.iter().copied().collect());
    let today = today();
    let WantedQueue { shows, items } = collect_wanted_in(&state, &today, allowed_roots.as_deref())
        .await
        .map_err(internal)?;
    let movie_scoring = MovieScoringGlobals::load(&state).await?;
    let movie_file_ids: Vec<i32> = items
        .iter()
        .filter_map(|item| match &item.kind {
            RunKind::Movie(wanted) => wanted.profile.file_id,
            RunKind::Episode { .. } => None,
        })
        .collect();
    let movie_files = db::movies::files_by_ids(&state.db, &movie_file_ids)
        .await
        .map_err(internal)?;
    let mut format_cache = HashMap::new();
    // Movie rows use movie profiles and episode rows use show profiles. Read
    // both kinds so a row always names its quality profile.
    let profile_names: HashMap<i32, String> = db::profiles::list_all(&state.db)
        .await
        .map_err(internal)?
        .into_iter()
        .map(|profile| (profile.id, profile.name))
        .collect();
    let mut rows: Vec<WantedItem> = Vec::new();
    for item in items {
        match item.kind {
            RunKind::Movie(wanted) => {
                let db::movies::Wanted { movie, profile } = *wanted;
                if allowed
                    .as_ref()
                    .is_some_and(|allowed| !allowed.contains(&movie.model.root_folder_id))
                {
                    continue;
                }
                let file = profile.file_id.and_then(|id| movie_files.get(&id));
                let wanted_state = match wanted_movie_profile_with(
                    &state,
                    &movie,
                    &profile,
                    &today,
                    &movie_scoring,
                    file,
                    &mut format_cache,
                )
                .await
                {
                    Ok(Some(wanted_state)) => wanted_state,
                    Ok(None) => continue,
                    Err(problem) => {
                        tracing::warn!(
                            movie_id = movie.model.id,
                            movie_profile_id = profile.id,
                            detail = %problem.title,
                            "wanted could not score the existing file"
                        );
                        continue;
                    }
                };
                rows.push(WantedItem::Movie {
                    movie_id: movie.model.id,
                    movie_profile_id: profile.id,
                    title: movie.model.title,
                    year: movie.model.year,
                    quality_profile_id: profile.quality_profile_id,
                    quality_profile_name: profile_name(&profile_names, profile.quality_profile_id),
                    state: wanted_state,
                });
            }
            RunKind::Episode {
                show_index,
                episode_id,
            } => {
                let context = &shows[show_index];
                if allowed
                    .as_ref()
                    .is_some_and(|allowed| !allowed.contains(&context.show.root_folder_id))
                {
                    continue;
                }
                let Some(episode) = context.episode(episode_id) else {
                    continue;
                };
                let Some(wanted_state) = context.state(episode_id) else {
                    continue;
                };
                rows.push(WantedItem::Episode {
                    show_id: context.show.id,
                    show_profile_id: context.show_profile_id,
                    episode_id,
                    title: context.show.title.clone(),
                    year: context.show.year,
                    season_number: episode.season_number,
                    episode_number: episode.episode_number,
                    episode_title: episode.title.clone(),
                    quality_profile_id: context.quality_profile_id,
                    quality_profile_name: profile_name(&profile_names, context.quality_profile_id),
                    state: wanted_state,
                });
            }
        }
    }
    let total = rows.len() as u64;
    let start = (page - 1).saturating_mul(page_size);
    let items = rows
        .into_iter()
        .skip(usize::try_from(start).unwrap_or(usize::MAX))
        .take(usize::try_from(page_size).unwrap_or(usize::MAX))
        .collect();
    Ok(Json(WantedPage {
        items,
        page,
        page_size,
        total,
    }))
}

enum PlannedSearch {
    Movie {
        movie: db::movies::Movie,
        movie_profile_id: i32,
    },
    Episode {
        show: db::entities::shows::Model,
        episodes: Vec<db::entities::episodes::Model>,
        episode_id: i32,
        show_profile_id: Option<i32>,
        quality_profile_id: i32,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum TargetKey {
    Movie {
        movie_id: i32,
        movie_profile_id: i32,
    },
    Episode {
        episode_id: i32,
        show_profile_id: Option<i32>,
    },
}

async fn tv_scoring_for_request<'a>(
    state: &AppState,
    slot: &'a mut Option<TvScoringGlobals>,
) -> Result<&'a TvScoringGlobals, Problem> {
    if slot.is_none() {
        *slot = Some(load_tv_scoring_globals(state).await.map_err(internal)?);
    }
    slot.as_ref().ok_or_else(Problem::internal)
}

/// Searches one wanted item or a selection as the scheduled missing search
/// does. Each target must name a profile of the movie or show; a target that
/// is no longer wanted, is already being searched or has an active download
/// is skipped and not counted. The response is the total searched and grabbed.
#[utoipa::path(
    post,
    path = "/api/v1/wanted/search",
    operation_id = "search_wanted",
    tag = "wanted",
    request_body = SearchWantedRequest,
    responses(
        (status = 200, description = "How many wanted items were searched and grabbed", body = SearchSummary),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such movie, show or episode, or one outside the caller's libraries", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn search_wanted(
    caller: Require<SearchRun>,
    State(state): State<AppState>,
    Json(body): Json<SearchWantedRequest>,
) -> Result<Json<SearchSummary>, Problem> {
    if body.items.is_empty() {
        return Err(Problem::validation(
            "items",
            "must hold at least one wanted item",
        ));
    }
    if body.items.len() > MAX_SEARCH_ITEMS {
        return Err(Problem::validation(
            "items",
            "must hold at most 500 wanted items",
        ));
    }
    let mut unique: Vec<WantedTarget> = Vec::with_capacity(body.items.len());
    let mut seen: HashSet<TargetKey> = HashSet::with_capacity(body.items.len());
    for target in body.items {
        let key = match &target {
            WantedTarget::Movie {
                movie_id,
                movie_profile_id,
            } => TargetKey::Movie {
                movie_id: *movie_id,
                movie_profile_id: *movie_profile_id,
            },
            WantedTarget::Episode {
                episode_id,
                show_profile_id,
            } => TargetKey::Episode {
                episode_id: *episode_id,
                show_profile_id: *show_profile_id,
            },
        };
        if seen.insert(key) {
            unique.push(target);
        }
    }
    let today = today();
    let mut planned: Vec<PlannedSearch> = Vec::new();
    let mut shows: HashMap<i32, Vec<WantedShow>> = HashMap::new();
    let mut tv_scoring: Option<TvScoringGlobals> = None;
    for target in unique {
        match target {
            WantedTarget::Movie {
                movie_id,
                movie_profile_id,
            } => {
                if movie_id <= 0 {
                    return Err(Problem::validation(
                        "movieId",
                        "must be a positive movie id",
                    ));
                }
                if movie_profile_id <= 0 {
                    return Err(Problem::validation(
                        "movieProfileId",
                        "must be a positive movie profile id",
                    ));
                }
                let movie = db::movies::find(&state.db, movie_id)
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
                let profile = movie
                    .profiles
                    .iter()
                    .find(|profile| profile.id == movie_profile_id)
                    .ok_or_else(|| {
                        Problem::validation("movieProfileId", "must be a profile of this movie")
                    })?;
                if !movie.model.monitored {
                    continue;
                }
                if wanted_movie_profile(&state, &movie, profile, &today)
                    .await?
                    .is_none()
                {
                    continue;
                }
                planned.push(PlannedSearch::Movie {
                    movie,
                    movie_profile_id,
                });
            }
            WantedTarget::Episode {
                episode_id,
                show_profile_id,
            } => {
                if episode_id <= 0 {
                    return Err(Problem::validation(
                        "episodeId",
                        "must be a positive episode id",
                    ));
                }
                if show_profile_id.is_some_and(|id| id <= 0) {
                    return Err(Problem::validation(
                        "showProfileId",
                        "must be a positive show profile id",
                    ));
                }
                let episode = db::shows::episodes_by_ids(&state.db, &[episode_id])
                    .await
                    .map_err(internal)?
                    .pop()
                    .ok_or_else(Problem::not_found)?;
                let show = db::shows::find(&state.db, episode.show_id)
                    .await
                    .map_err(internal)?
                    .ok_or_else(Problem::not_found)?;
                ensure_root_folder_access(
                    &state,
                    &caller,
                    Permission::SearchRun,
                    show.root_folder_id,
                )
                .await?;
                let links = db::shows::profiles_of(&state.db, show.id)
                    .await
                    .map_err(internal)?;
                let valid_profile = match show_profile_id {
                    Some(link_id) => links.iter().any(|link| link.id == link_id),
                    None => links.is_empty(),
                };
                if !valid_profile {
                    return Err(Problem::validation(
                        "showProfileId",
                        "must be a profile of this show",
                    ));
                }
                if !show.monitored {
                    continue;
                }
                if let std::collections::hash_map::Entry::Vacant(entry) = shows.entry(show.id) {
                    let scoring = tv_scoring_for_request(&state, &mut tv_scoring).await?;
                    let contexts =
                        wanted_shows_for_with_scoring(&state, vec![show.clone()], &today, scoring)
                            .await
                            .map_err(internal)?;
                    entry.insert(contexts);
                }
                let Some(context) = shows.get(&show.id).and_then(|contexts| {
                    contexts
                        .iter()
                        .find(|context| context.show_profile_id == show_profile_id)
                }) else {
                    continue;
                };
                if context.state(episode_id).is_none() {
                    continue;
                }
                planned.push(PlannedSearch::Episode {
                    show: context.show.clone(),
                    episodes: context.episodes.clone(),
                    episode_id,
                    show_profile_id,
                    quality_profile_id: context.quality_profile_id,
                });
            }
        }
    }
    let delay = indexer_delay_ms(&state).await;
    let actor = crate::events::actor_of(&caller);
    let mut summary = SearchSummary::default();
    let mut requests = 0usize;
    for item in planned {
        match item {
            PlannedSearch::Movie {
                movie,
                movie_profile_id,
            } => {
                let _guard = match claim_movie_profile_search(&state, movie_profile_id).await {
                    Ok(Some(guard)) => guard,
                    Ok(None) => continue,
                    Err(error) => {
                        tracing::warn!(movie_profile_id, %error, "wanted movie search failed");
                        continue;
                    }
                };
                if requests > 0 {
                    sleep_delay(delay).await;
                }
                requests += 1;
                let part =
                    search_wanted_movie_profile(&state, &movie, movie_profile_id, &actor).await;
                summary.searched += part.searched;
                summary.grabbed += part.grabbed;
            }
            PlannedSearch::Episode {
                show,
                episodes,
                episode_id,
                show_profile_id,
                quality_profile_id,
            } => {
                let _guard = match claim_episode_search(&state, show_profile_id, episode_id).await {
                    Ok(Some(guard)) => guard,
                    Ok(None) => continue,
                    Err(error) => {
                        tracing::warn!(episode_id, %error, "wanted episode search failed");
                        continue;
                    }
                };
                if requests > 0 {
                    sleep_delay(delay).await;
                }
                requests += 1;
                let part = search_wanted_episode(
                    &state,
                    &show,
                    &episodes,
                    episode_id,
                    quality_profile_id,
                    &actor,
                )
                .await;
                summary.searched += part.searched;
                summary.grabbed += part.grabbed;
            }
        }
    }
    Ok(Json(summary))
}
