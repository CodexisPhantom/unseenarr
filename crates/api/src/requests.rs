//! Native requests (docs/04-database.md, "Request tables", ADR 0013,
//! issues #395 and #396): the expiry task, the request endpoints that
//! create and decide requests, and fulfilment of an approval through the
//! normal movie and show add paths.

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use db::entities::media_requests;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use unseenarr_core::metadata::{MetadataError, parse_term};
use unseenarr_core::permission::Permission;
use unseenarr_core::request::{State as RequestState, TargetKind};
use utoipa::{IntoParams, ToSchema};

use crate::AppState;
use crate::access::{Caller, RequestsApprove, RequestsCreate, Require};
use crate::audit::{Actor, ClientIp, Event, record};
use crate::error::Problem;
use crate::notifications::notify;
use crate::root_folders::load_all_for_caller;
use crate::tmdb::{client, provider_error, tv_client, tv_provider_error};

/// The name of the expiry task in `scheduled_tasks`.
pub const EXPIRE_TASK: &str = "requests.expire";
/// Setting for the expiry interval (`docs/10-configuration.md`).
pub const EXPIRE_INTERVAL_KEY: &str = "tasks.requests_expire_interval_hours";
/// Default expiry interval, in hours.
pub const DEFAULT_EXPIRE_HOURS: u64 = 24;

/// Expires every due `pending` request and writes one `request.expired`
/// audit row per request, with the system as the actor
/// (docs/11-security.md, "Audit log"), publishing `request.updated` like
/// every other transition.
pub(crate) async fn expire_requests(state: &AppState) -> Result<Option<u64>, String> {
    let expired = db::requests::expire_due(&state.db, &db::now())
        .await
        .map_err(|error| error.to_string())?;
    if expired.is_empty() {
        return Ok(None);
    }
    let actor = Actor::unknown("system");
    let ip = ClientIp::default();
    for row in &expired {
        let event = Event::new("request.expired")
            .target("request", row.id)
            .data(json!({ "libraryId": row.library_id, "state": "expired" }));
        record(state, &actor, &ip, event).await;
        publish_updated(state, row);
    }
    tracing::info!(count = expired.len(), "requests expired");
    Ok(None)
}

fn failed(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "requests");
    Problem::internal()
}

/// A request as the API writes it: the stored snapshot plus its state and
/// decision trail.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct MediaRequest {
    id: i32,
    /// `movie` or `show`.
    target_kind: String,
    tmdb_id: Option<i32>,
    tvdb_id: Option<i32>,
    title: String,
    year: Option<i32>,
    library_id: i32,
    root_folder_id: Option<i32>,
    quality_profile_id: Option<i32>,
    /// The chosen profile's name at creation, kept even when the profile
    /// is deleted later (fulfilment then falls back to the add defaults).
    quality_profile_name: Option<String>,
    message: Option<String>,
    requester_id: Option<String>,
    requester_name: String,
    /// `pending`, `approved`, `denied`, `cancelled`, `expired`,
    /// `fulfilled` or `failed`.
    state: String,
    deny_reason: Option<String>,
    failure_reason: Option<String>,
    movie_id: Option<i32>,
    show_id: Option<i32>,
    decided_by: Option<String>,
    decided_by_name: Option<String>,
    decided_at: Option<String>,
    expires_at: Option<String>,
    created_at: String,
    updated_at: String,
}

impl From<media_requests::Model> for MediaRequest {
    fn from(row: media_requests::Model) -> Self {
        Self {
            id: row.id,
            target_kind: row.target_kind,
            tmdb_id: row.tmdb_id,
            tvdb_id: row.tvdb_id,
            title: row.title,
            year: row.year,
            library_id: row.library_id,
            root_folder_id: row.root_folder_id,
            quality_profile_id: row.quality_profile_id,
            quality_profile_name: row.quality_profile_name,
            message: row.message,
            requester_id: row.requester_id,
            requester_name: row.requester_name,
            state: row.state,
            deny_reason: row.deny_reason,
            failure_reason: row.failure_reason,
            movie_id: row.movie_id,
            show_id: row.show_id,
            decided_by: row.decided_by,
            decided_by_name: row.decided_by_name,
            decided_at: row.decided_at,
            expires_at: row.expires_at,
            created_at: row.created_at,
            updated_at: row.updated_at,
        }
    }
}

async fn load(state: &AppState, id: i32) -> Result<media_requests::Model, Problem> {
    db::requests::find(&state.db, id)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)
}

/// Loads a request the caller may approve in its library. Out-of-scope
/// requests are 404, never 403 (ADR 0012).
async fn load_for_approver(
    state: &AppState,
    caller: &Caller,
    id: i32,
) -> Result<media_requests::Model, Problem> {
    let row = load(state, id).await?;
    if !caller.allows_in_library(Permission::RequestsApprove, row.library_id) {
        return Err(Problem::not_found());
    }
    Ok(row)
}

fn state_conflict(row: &media_requests::Model) -> Problem {
    let mut problem = Problem::conflict(
        "invalid_request_state",
        "Request is not in a state that allows this action",
    );
    problem.detail = Some(format!("request is `{}`", row.state));
    problem
}

/// The caller's display name, copied onto the request like the audit actor
/// name so the row stays readable after the user is renamed or deleted.
async fn user_name(state: &AppState, caller: &Caller) -> String {
    match db::users::find(&state.db, caller.user_id()).await {
        Ok(Some(detail)) => detail.user.name,
        _ => caller.user_id().to_owned(),
    }
}

/// The internal notification payload (ADR 0013): request id, target kind
/// and ids, title, library and new state. `notify` adds the event name.
fn notification_payload(row: &media_requests::Model) -> Value {
    json!({
        "requestId": row.id,
        "targetKind": row.target_kind,
        "tmdbId": row.tmdb_id,
        "tvdbId": row.tvdb_id,
        "title": row.title,
        "year": row.year,
        "libraryId": row.library_id,
        "state": row.state,
        "movieId": row.movie_id,
        "showId": row.show_id,
    })
}

/// `request.updated` goes to the requester and to holders of
/// `requests:approve` in the request's library: one event whose audience
/// is the named user or the permission holders.
fn publish_updated(state: &AppState, row: &media_requests::Model) {
    state.events.publish(crate::events::AppEvent {
        kind: "request.updated".to_owned(),
        data: json!({ "id": row.id, "state": row.state }),
        permission: Some(Permission::RequestsApprove),
        library_id: Some(row.library_id),
        target_user: row.requester_id.clone(),
        target_user_or_permission: true,
        target_api_key: None,
    });
}

fn trimmed(value: Option<String>) -> Option<String> {
    value.and_then(|text| {
        let text = text.trim().to_owned();
        (!text.is_empty()).then_some(text)
    })
}

/// Query of `GET /api/v1/requests/lookup`.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub struct RequestLookupParams {
    /// Text to search for, `tmdb:123`, `tvdb:123` or `imdb:tt0133093`.
    term: Option<String>,
    /// `movie` or `show`.
    target_kind: Option<String>,
}

/// One provider match in a requester lookup. Movies fill `releaseDate`,
/// shows fill `firstAirDate` and may carry `tvdbId` alongside `tmdbId`.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RequestLookupItem {
    /// `movie` or `show`.
    target_kind: String,
    tmdb_id: i32,
    tvdb_id: Option<i32>,
    imdb_id: Option<String>,
    title: String,
    original_title: String,
    year: Option<i32>,
    /// `YYYY-MM-DD`, movies only.
    release_date: Option<String>,
    /// `YYYY-MM-DD`, shows only.
    first_air_date: Option<String>,
    overview: String,
    /// Path on the provider's image host; the browser loads the image.
    poster_path: Option<String>,
    /// `continuing`, `ended` or `upcoming`, shows only.
    status: Option<String>,
}

/// Finds movies or shows on the metadata providers for a requester, who
/// holds `requests:create` but needs no `library:add`. The `targetKind`
/// query parameter picks the form; an id that matches nothing gives an
/// empty list, as on the `library:add` lookup routes.
#[utoipa::path(
    get,
    path = "/api/v1/requests/lookup",
    tag = "requests",
    params(RequestLookupParams),
    responses(
        (status = 200, description = "The matches", body = Vec<RequestLookupItem>),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 409, description = "No metadata provider is configured", body = Problem),
        (status = 422, description = "The term is empty or malformed, or `targetKind` is not `movie` or `show`", body = Problem),
        (status = 502, description = "The metadata provider failed", body = Problem),
    )
)]
pub async fn lookup_request_target(
    _: Require<RequestsCreate>,
    State(state): State<AppState>,
    Query(params): Query<RequestLookupParams>,
) -> Result<Json<Vec<RequestLookupItem>>, Problem> {
    let kind = params.target_kind.as_deref().unwrap_or_default();
    let term = parse_term(params.term.as_deref().unwrap_or_default())
        .map_err(|error| Problem::validation("term", &error.to_string()))?;
    let items = match kind {
        "movie" => crate::lookup::search_movies(&state, &term)
            .await?
            .into_iter()
            .map(|movie| RequestLookupItem {
                target_kind: TargetKind::Movie.as_str().to_owned(),
                tmdb_id: movie.tmdb_id,
                tvdb_id: None,
                imdb_id: movie.imdb_id,
                title: movie.title,
                original_title: movie.original_title,
                year: movie.year,
                release_date: movie.release_date,
                first_air_date: None,
                overview: movie.overview,
                poster_path: movie.poster_path,
                status: None,
            })
            .collect(),
        "show" => crate::lookup::search_shows(&state, &term)
            .await?
            .into_iter()
            .map(|show| RequestLookupItem {
                target_kind: TargetKind::Show.as_str().to_owned(),
                tmdb_id: show.tmdb_id,
                tvdb_id: show.tvdb_id,
                imdb_id: show.imdb_id,
                title: show.title,
                original_title: show.original_title,
                year: show.year,
                release_date: None,
                first_air_date: show.first_air_date,
                overview: show.overview,
                poster_path: show.poster_path,
                status: show.status,
            })
            .collect(),
        _ => {
            return Err(Problem::validation(
                "targetKind",
                "must be `movie` or `show`",
            ));
        }
    };
    Ok(Json(items))
}

/// A root folder a requester may choose: only folders in the libraries
/// the caller holds `requests:create` for.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RequestRootFolder {
    id: i32,
    path: String,
    /// `movie` or `show`.
    media_kind: String,
    library_id: i32,
    /// False when the folder is missing or cannot be read right now.
    accessible: bool,
}

/// A quality profile a requester may choose, or leave out for the add
/// defaults.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RequestQualityProfile {
    id: i32,
    name: String,
    /// `movie` or `show`.
    media_kind: String,
}

/// The choices the request form offers a caller with `requests:create`.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RequestOptions {
    root_folders: Vec<RequestRootFolder>,
    quality_profiles: Vec<RequestQualityProfile>,
}

/// The request form's choices: root folders of the caller's libraries and
/// the quality profiles of both kinds.
#[utoipa::path(
    get,
    path = "/api/v1/requests/options",
    tag = "requests",
    responses(
        (status = 200, description = "The root folders and quality profiles a requester may choose", body = RequestOptions),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn request_options(
    caller: Require<RequestsCreate>,
    State(state): State<AppState>,
) -> Result<Json<RequestOptions>, Problem> {
    let folders = load_all_for_caller(&state, &caller, Permission::RequestsCreate)
        .await
        .map_err(failed)?;
    let root_folders = folders
        .into_iter()
        .map(|folder| RequestRootFolder {
            id: folder.id,
            path: folder.path,
            media_kind: folder.media_kind,
            library_id: folder.library_id,
            accessible: folder.accessible,
        })
        .collect();
    let mut quality_profiles = Vec::new();
    for kind in [db::profiles::MOVIE, db::profiles::SHOW] {
        let rows = db::profiles::list_for_kind(&state.db, kind)
            .await
            .map_err(failed)?;
        quality_profiles.extend(rows.into_iter().map(|profile| RequestQualityProfile {
            id: profile.id,
            name: profile.name,
            media_kind: profile.media_kind,
        }));
    }
    Ok(Json(RequestOptions {
        root_folders,
        quality_profiles,
    }))
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NewMediaRequest {
    /// `movie` or `show`.
    target_kind: String,
    /// Required for a movie. For a show, `tmdbId` or `tvdbId` (or both)
    /// is required.
    #[serde(default)]
    tmdb_id: Option<i32>,
    /// Shows only.
    #[serde(default)]
    tvdb_id: Option<i32>,
    root_folder_id: i32,
    /// Optional quality profile of the target kind. Without one, the add
    /// defaults apply at fulfilment.
    #[serde(default)]
    quality_profile_id: Option<i32>,
    /// Optional message for the approver.
    #[serde(default)]
    message: Option<String>,
}

/// The snapshot a creation copies from the provider: title, year and the
/// ids the lookup knows.
struct Snapshot {
    title: String,
    year: Option<i32>,
    tmdb_id: Option<i32>,
    tvdb_id: Option<i32>,
}

async fn snapshot(
    state: &AppState,
    kind: TargetKind,
    tmdb_id: Option<i32>,
    tvdb_id: Option<i32>,
) -> Result<Snapshot, Problem> {
    match kind {
        TargetKind::Movie => {
            let Some(tmdb_id) = tmdb_id else {
                return Err(Problem::validation(
                    "tmdbId",
                    "is required for a movie request",
                ));
            };
            let provider = client(state).await?;
            let details = match provider.details(tmdb_id).await {
                Ok(details) => details,
                Err(MetadataError::NotFound) => {
                    return Err(Problem::validation("tmdbId", "is not a movie on TMDB"));
                }
                Err(error) => return Err(provider_error(error)),
            };
            let year = details.summary.year();
            Ok(Snapshot {
                title: details.summary.title,
                year,
                tmdb_id: Some(tmdb_id),
                tvdb_id: None,
            })
        }
        TargetKind::Show => {
            let provider = tv_client(state).await?;
            let (field, not_found) = if tmdb_id.is_some() {
                ("tmdbId", "is not a show on TMDB")
            } else {
                ("tvdbId", "is not a show on TVDB")
            };
            let fetched = match tmdb_id {
                Some(id) => provider.show_details(id).await,
                None => match tvdb_id {
                    Some(id) => provider.show_details_by_tvdb_id(id).await,
                    None => {
                        return Err(Problem::validation(
                            "tvdbId",
                            "one of `tmdbId` or `tvdbId` is required for a show request",
                        ));
                    }
                },
            };
            let details = match fetched {
                Ok(details) => details,
                Err(MetadataError::NotFound) => {
                    return Err(Problem::validation(field, not_found));
                }
                Err(error) => return Err(tv_provider_error(error)),
            };
            let summary_tmdb = (details.summary.tmdb_id != 0).then_some(details.summary.tmdb_id);
            let resolved_tvdb = details.tvdb_id.or(details.summary.tvdb_id);
            // A caller supplying both ids must supply the pair of one show:
            // storing a mismatched pair would block and link by the wrong
            // title's ids. The provider's pair is authoritative; a supplied
            // id is kept only where the provider does not know one.
            if let (Some(wanted), Some(resolved)) = (tmdb_id, summary_tmdb)
                && wanted != resolved
            {
                return Err(Problem::validation(
                    "tmdbId",
                    "does not name the show the metadata provider returned",
                ));
            }
            if let (Some(wanted), Some(resolved)) = (tvdb_id, resolved_tvdb)
                && wanted != resolved
            {
                return Err(Problem::validation(
                    "tvdbId",
                    "is not the TVDB id of this show",
                ));
            }
            Ok(Snapshot {
                title: details.summary.title.clone(),
                year: details.summary.year(),
                tmdb_id: tmdb_id.or(summary_tmdb),
                tvdb_id: resolved_tvdb.or(tvdb_id),
            })
        }
    }
}

/// Whether the title is already in the library, matched on either id a
/// show carries.
async fn in_library(
    state: &AppState,
    kind: TargetKind,
    tmdb_id: Option<i32>,
    tvdb_id: Option<i32>,
) -> Result<bool, Problem> {
    match kind {
        TargetKind::Movie => Ok(match tmdb_id {
            Some(id) => db::movies::find_by_tmdb_id(&state.db, id)
                .await
                .map_err(failed)?
                .is_some(),
            None => false,
        }),
        TargetKind::Show => {
            if let Some(id) = tmdb_id
                && db::shows::find_by_tmdb_id(&state.db, id)
                    .await
                    .map_err(failed)?
                    .is_some()
            {
                return Ok(true);
            }
            Ok(match tvdb_id {
                Some(id) => db::shows::find_by_tvdb_id(&state.db, id)
                    .await
                    .map_err(failed)?
                    .is_some(),
                None => false,
            })
        }
    }
}

/// Creates a `pending` request for a movie or a show that is not in the
/// library yet. Title, year and ids are copied from the provider now; the
/// add at fulfilment re-reads the provider item.
#[utoipa::path(
    post,
    path = "/api/v1/requests",
    tag = "requests",
    request_body = NewMediaRequest,
    responses(
        (status = 201, description = "The new pending request", body = MediaRequest),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "The root folder sits outside the caller's libraries", body = Problem),
        (status = 409, description = "The title is already in the library (`already_in_library`), an open request for it exists (`request_already_open`) or the per-user open limit is reached (`request_limit_reached`)", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
        (status = 502, description = "The metadata provider failed", body = Problem),
    )
)]
pub async fn create_request(
    caller: Require<RequestsCreate>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<NewMediaRequest>,
) -> Result<(StatusCode, Json<MediaRequest>), Problem> {
    let kind = TargetKind::parse(&body.target_kind)
        .ok_or_else(|| Problem::validation("targetKind", "must be `movie` or `show`"))?;
    match kind {
        TargetKind::Movie => {
            if body.tmdb_id.is_none() {
                return Err(Problem::validation(
                    "tmdbId",
                    "is required for a movie request",
                ));
            }
            if body.tvdb_id.is_some() {
                return Err(Problem::validation(
                    "tvdbId",
                    "must be absent for a movie request",
                ));
            }
        }
        TargetKind::Show => {
            if body.tmdb_id.is_none() && body.tvdb_id.is_none() {
                return Err(Problem::validation(
                    "tmdbId",
                    "one of `tmdbId` or `tvdbId` is required for a show request",
                ));
            }
        }
    }
    let root = db::root_folders::find(&state.db, body.root_folder_id)
        .await
        .map_err(failed)?
        .ok_or_else(|| Problem::validation("rootFolderId", "must be the id of a root folder"))?;
    if !caller.allows_in_library(Permission::RequestsCreate, root.library_id) {
        return Err(Problem::not_found());
    }
    crate::root_folders::check_kind(&root, kind.as_str(), "rootFolderId")?;
    let profile_name = match body.quality_profile_id {
        Some(profile_id) => {
            let profile = db::profiles::find(&state.db, profile_id)
                .await
                .map_err(failed)?;
            let profile = profile
                .filter(|profile| profile.media_kind == kind.as_str())
                .ok_or_else(|| {
                    Problem::validation(
                        "qualityProfileId",
                        "must be the id of an existing quality profile for this kind of media",
                    )
                })?;
            Some(profile.name)
        }
        None => None,
    };
    if in_library(&state, kind, body.tmdb_id, body.tvdb_id).await? {
        return Err(Problem::conflict(
            "already_in_library",
            "The title is already in the library",
        ));
    }
    let snap = snapshot(&state, kind, body.tmdb_id, body.tvdb_id).await?;
    if in_library(&state, kind, snap.tmdb_id, snap.tvdb_id).await? {
        return Err(Problem::conflict(
            "already_in_library",
            "The title is already in the library",
        ));
    }
    if db::requests::open_for_target(
        &state.db,
        kind.as_str(),
        snap.tmdb_id,
        snap.tvdb_id,
        root.library_id,
    )
    .await
    .map_err(failed)?
    .is_some()
    {
        let mut problem = Problem::conflict(
            "request_already_open",
            "An open request for this title already exists",
        );
        problem.detail =
            Some("a request for this title is already open in this library".to_owned());
        return Err(problem);
    }
    let max_open = db::requests::effective_max_open_per_user(
        &state.db,
        &state.settings_overrides,
        root.library_id,
    )
    .await
    .map_err(failed)?;
    if max_open > 0
        && db::requests::count_open(&state.db, caller.user_id(), root.library_id)
            .await
            .map_err(failed)?
            >= max_open
    {
        return Err(Problem::conflict(
            "request_limit_reached",
            "The open request limit for this library is reached",
        ));
    }
    let expiry_days =
        db::requests::effective_expiry_days(&state.db, &state.settings_overrides, root.library_id)
            .await
            .map_err(failed)?;
    let expires_at = (expiry_days > 0)
        .then(|| db::notifications::later((expiry_days as u64).saturating_mul(86_400)));
    let created = db::requests::create(
        &state.db,
        db::requests::NewRequest {
            target_kind: kind.as_str().to_owned(),
            tmdb_id: snap.tmdb_id,
            tvdb_id: snap.tvdb_id,
            title: snap.title,
            year: snap.year,
            library_id: root.library_id,
            root_folder_id: Some(root.id),
            quality_profile_id: body.quality_profile_id,
            quality_profile_name: profile_name,
            message: trimmed(body.message),
            requester_id: Some(caller.user_id().to_owned()),
            requester_name: user_name(&state, &caller).await,
            expires_at,
        },
        max_open,
    )
    .await
    .map_err(|error| match error {
        db::requests::RequestError::AlreadyOpen => Problem::conflict(
            "request_already_open",
            "An open request for this title already exists",
        ),
        // The count the endpoint checked above can be overtaken by a
        // concurrent creation; the insert rechecks it atomically.
        db::requests::RequestError::LimitReached => Problem::conflict(
            "request_limit_reached",
            "The open request limit for this library is reached",
        ),
        db::requests::RequestError::Db(error) => failed(error),
    })?;
    let data = json!({
        "libraryId": created.library_id,
        "state": "pending",
        "targetKind": created.target_kind,
        "title": created.title,
    });
    let event = Event::new("request.created")
        .target("request", created.id)
        .data(data);
    let actor = Actor::of(&state, &caller).await;
    record(&state, &actor, &ip, event).await;
    match kind {
        TargetKind::Movie => {
            crate::events::emit(
                &state,
                "movie.requested",
                notification_payload(&created),
                &actor.event_actor(),
                Some(&format!("request:{}", created.id)),
            )
            .await;
        }
        TargetKind::Show => {
            crate::events::emit(
                &state,
                "show.requested",
                notification_payload(&created),
                &actor.event_actor(),
                Some(&format!("request:{}", created.id)),
            )
            .await;
            notify(&state, "request_created", notification_payload(&created)).await;
        }
    }
    publish_updated(&state, &created);
    Ok((StatusCode::CREATED, Json(created.into())))
}

/// The caller's own requests, newest first.
#[utoipa::path(
    get,
    path = "/api/v1/me/requests",
    tag = "requests",
    responses(
        (status = 200, description = "The caller's own requests", body = Vec<MediaRequest>),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn list_my_requests(
    caller: Require<RequestsCreate>,
    State(state): State<AppState>,
) -> Result<Json<Vec<MediaRequest>>, Problem> {
    let rows = db::requests::list_for_user(&state.db, caller.user_id())
        .await
        .map_err(failed)?;
    Ok(Json(rows.into_iter().map(MediaRequest::from).collect()))
}

/// The approver inbox: the requests of the libraries the caller holds
/// `requests:approve` for, `pending` first.
#[utoipa::path(
    get,
    path = "/api/v1/requests",
    tag = "requests",
    responses(
        (status = 200, description = "The approver inbox", body = Vec<MediaRequest>),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn list_requests(
    caller: Require<RequestsApprove>,
    State(state): State<AppState>,
) -> Result<Json<Vec<MediaRequest>>, Problem> {
    let library_ids = caller.scope(Permission::RequestsApprove).and_then(|scope| {
        scope
            .library_ids()
            .map(|ids| ids.iter().copied().collect::<Vec<_>>())
    });
    let rows = db::requests::list_for_libraries(&state.db, library_ids.as_deref())
        .await
        .map_err(failed)?;
    Ok(Json(rows.into_iter().map(MediaRequest::from).collect()))
}

/// One request, visible to its requester and to holders of
/// `requests:approve` in its library. Everyone else gets a 404: the
/// handler checks visibility because both audiences must reach the route
/// (docs/05-api.md).
#[utoipa::path(
    get,
    path = "/api/v1/requests/{id}",
    tag = "requests",
    params(("id" = i32, Path, description = "Request id")),
    responses(
        (status = 200, description = "The request", body = MediaRequest),
        (status = 401, description = "Not signed in", body = Problem),
        (status = 404, description = "No such request, or one outside the caller's visibility", body = Problem),
    )
)]
pub async fn get_request(
    caller: Caller,
    State(state): State<AppState>,
    Path(id): Path<i32>,
) -> Result<Json<MediaRequest>, Problem> {
    let row = load(&state, id).await?;
    let is_requester = row.requester_id.as_deref() == Some(caller.user_id());
    if !is_requester && !caller.allows_in_library(Permission::RequestsApprove, row.library_id) {
        return Err(Problem::not_found());
    }
    Ok(Json(row.into()))
}

/// Cancels the caller's own `pending` request. Another user's request,
/// or one outside the caller's libraries, answers 404.
#[utoipa::path(
    post,
    path = "/api/v1/requests/{id}/cancel",
    tag = "requests",
    params(("id" = i32, Path, description = "Request id")),
    responses(
        (status = 200, description = "The cancelled request", body = MediaRequest),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such request, or one the caller may not act on", body = Problem),
        (status = 409, description = "The request is not `pending`", body = Problem),
    )
)]
pub async fn cancel_request(
    caller: Require<RequestsCreate>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path(id): Path<i32>,
) -> Result<Json<MediaRequest>, Problem> {
    let row = load(&state, id).await?;
    if row.requester_id.as_deref() != Some(caller.user_id())
        || !caller.allows_in_library(Permission::RequestsCreate, row.library_id)
    {
        return Err(Problem::not_found());
    }
    if RequestState::parse(&row.state) != Some(RequestState::Pending) {
        return Err(state_conflict(&row));
    }
    if !db::requests::mark_cancelled(&state.db, id)
        .await
        .map_err(failed)?
    {
        return Err(state_conflict(&row));
    }
    let updated = load(&state, id).await?;
    let event = Event::new("request.cancelled")
        .target("request", id)
        .data(json!({ "libraryId": updated.library_id, "state": "cancelled" }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    publish_updated(&state, &updated);
    Ok(Json(updated.into()))
}

#[derive(Deserialize, ToSchema, Default)]
#[serde(rename_all = "camelCase")]
pub struct DenyRequest {
    /// Optional reason the requester can read on the request.
    #[serde(default)]
    reason: Option<String>,
}

/// Denies a `pending` request, with an optional reason the requester can
/// read.
#[utoipa::path(
    post,
    path = "/api/v1/requests/{id}/deny",
    tag = "requests",
    params(("id" = i32, Path, description = "Request id")),
    request_body = DenyRequest,
    responses(
        (status = 200, description = "The denied request", body = MediaRequest),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such request, or one outside the caller's libraries", body = Problem),
        (status = 409, description = "The request is not `pending`", body = Problem),
    )
)]
pub async fn deny_request(
    caller: Require<RequestsApprove>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path(id): Path<i32>,
    body: Option<Json<DenyRequest>>,
) -> Result<Json<MediaRequest>, Problem> {
    let row = load_for_approver(&state, &caller, id).await?;
    if RequestState::parse(&row.state) != Some(RequestState::Pending) {
        return Err(state_conflict(&row));
    }
    let reason = body.and_then(|Json(body)| trimmed(body.reason));
    let name = user_name(&state, &caller).await;
    if !db::requests::mark_denied(&state.db, id, caller.user_id(), &name, reason.as_deref())
        .await
        .map_err(failed)?
    {
        return Err(state_conflict(&row));
    }
    let updated = load(&state, id).await?;
    let mut data = json!({ "libraryId": updated.library_id, "state": "denied" });
    if let Some(reason) = &reason {
        data["reason"] = json!(reason);
    }
    let event = Event::new("request.denied")
        .target("request", id)
        .data(data);
    let actor = Actor::of(&state, &caller).await;
    record(&state, &actor, &ip, event).await;
    let mut payload = notification_payload(&updated);
    if let Some(reason) = reason {
        payload["reason"] = json!(reason);
    }
    crate::events::emit(
        &state,
        "request.denied",
        payload,
        &actor.event_actor(),
        Some(&format!("request:{}", updated.id)),
    )
    .await;
    notify(&state, "request_denied", notification_payload(&updated)).await;
    publish_updated(&state, &updated);
    Ok(Json(updated.into()))
}

/// What a fulfilment attempt produced.
struct Fulfilment {
    fulfilled: bool,
    movie_id: Option<i32>,
    show_id: Option<i32>,
    reason: Option<String>,
    quality_profile_id: Option<i32>,
    profile_fallback: bool,
    already_in_library: bool,
}

impl Fulfilment {
    fn failed(reason: String) -> Self {
        Self {
            fulfilled: false,
            movie_id: None,
            show_id: None,
            reason: Some(reason),
            quality_profile_id: None,
            profile_fallback: false,
            already_in_library: false,
        }
    }
}

/// The result of running the normal add for one request.
enum AddResult {
    Created(i32),
    AlreadyInLibrary(i32),
    Failed(String),
}

fn problem_reason(problem: &Problem) -> String {
    match &problem.detail {
        Some(detail) => format!("{}: {detail}", problem.title),
        None => problem.title.clone(),
    }
}

/// The profile a fulfilment adds with: the stored choice while it exists
/// for this kind, else the add defaults (the `Any` profile of the kind,
/// else its first by name, mirroring the show add). The second value says
/// a stored choice had to fall back.
async fn resolve_profile(
    state: &AppState,
    row: &media_requests::Model,
    kind: TargetKind,
) -> Result<(i32, bool), String> {
    let mut fallback = false;
    if let Some(profile_id) = row.quality_profile_id {
        let found = db::profiles::find(&state.db, profile_id)
            .await
            .map_err(|error| error.to_string())?;
        if found.is_some_and(|profile| profile.media_kind == kind.as_str()) {
            return Ok((profile_id, false));
        }
        fallback = true;
    } else if row.quality_profile_name.is_some() {
        // The chosen profile was deleted: its id went null, its name stayed.
        fallback = true;
    }
    let profiles = db::profiles::list_for_kind(&state.db, kind.as_str())
        .await
        .map_err(|error| error.to_string())?;
    let chosen = profiles
        .iter()
        .find(|profile| profile.name == "Any")
        .or_else(|| profiles.first())
        .ok_or_else(|| {
            format!(
                "no {} quality profile exists to add the title with",
                kind.as_str()
            )
        })?;
    Ok((chosen.id, fallback))
}

fn existing_check_failed(error: impl std::fmt::Display) -> String {
    tracing::error!(%error, "requests fulfilment: existing title check");
    "could not check whether the title is already in the library".to_owned()
}

/// The id of the library row holding the requested title, matched on
/// either id a show carries. A database error is a failed fulfilment,
/// never silently treated as "not in the library".
async fn existing_title(
    state: &AppState,
    row: &media_requests::Model,
    kind: TargetKind,
) -> Result<Option<i32>, String> {
    match kind {
        TargetKind::Movie => match row.tmdb_id {
            Some(id) => db::movies::find_by_tmdb_id(&state.db, id)
                .await
                .map(|movie| movie.map(|movie| movie.id))
                .map_err(existing_check_failed),
            None => Ok(None),
        },
        TargetKind::Show => {
            if let Some(id) = row.tmdb_id
                && let Some(show) = db::shows::find_by_tmdb_id(&state.db, id)
                    .await
                    .map_err(existing_check_failed)?
            {
                return Ok(Some(show.id));
            }
            match row.tvdb_id {
                Some(id) => db::shows::find_by_tvdb_id(&state.db, id)
                    .await
                    .map(|show| show.map(|show| show.id))
                    .map_err(existing_check_failed),
                None => Ok(None),
            }
        }
    }
}

/// Adds the requested movie exactly as `POST /movies` does, minus the
/// caller's own checks, which fulfilment has already run.
async fn add_movie(
    state: &AppState,
    actor: &Actor,
    ip: &ClientIp,
    row: &media_requests::Model,
    root_folder_id: i32,
    profile_id: i32,
) -> AddResult {
    let Some(tmdb_id) = row.tmdb_id else {
        return AddResult::Failed("the movie request carries no TMDB id".to_owned());
    };
    match db::import_exclusions::is_movie_excluded(&state.db, tmdb_id).await {
        Ok(true) => {
            return AddResult::Failed("the movie is on the import exclusion list".to_owned());
        }
        Ok(false) => {}
        Err(error) => {
            tracing::error!(%error, "requests fulfilment: movie exclusion check");
            return AddResult::Failed("could not check the import exclusion list".to_owned());
        }
    }
    let provider = match client(state).await {
        Ok(provider) => provider,
        Err(problem) => return AddResult::Failed(problem_reason(&problem)),
    };
    let details = match provider.details(tmdb_id).await {
        Ok(details) => details,
        Err(MetadataError::NotFound) => {
            return AddResult::Failed("the movie is not on TMDB".to_owned());
        }
        Err(error) => return AddResult::Failed(format!("TMDB failed: {error}")),
    };
    let metadata = match db::movies::Metadata::from_details(&details) {
        Some(metadata) => metadata,
        None => {
            return AddResult::Failed("the movie has no release date on TMDB yet".to_owned());
        }
    };
    let collection = details.collection.as_ref().map(|item| item.name.as_str());
    let folder_name = match crate::naming_settings::movie_folder(state, &metadata, collection).await
    {
        Ok(folder) => folder,
        Err(problem) => return AddResult::Failed(problem_reason(&problem)),
    };
    let collection_id = match &details.collection {
        Some(reference) => {
            match db::collections::ensure(&state.db, provider.as_ref(), reference).await {
                Ok(id) => Some(id),
                Err(error) => {
                    tracing::error!(%error, "requests fulfilment: collection");
                    return AddResult::Failed("could not store the movie collection".to_owned());
                }
            }
        }
        None => None,
    };
    let created = {
        let _folder_guard = state
            .grabs
            .acquire_folder(root_folder_id, &folder_name)
            .await;
        db::movies::create(
            &state.db,
            db::movies::NewMovie {
                metadata,
                root_folder_id,
                folder_name,
                monitored: true,
                minimum_availability: "released".to_owned(),
                collection_id,
            },
            &[profile_id],
            &[],
        )
        .await
    };
    match created {
        Ok(created) => {
            let event = Event::new("movie.created")
                .target("movie", created.model.id)
                .data(json!({ "title": created.model.title, "tmdbId": created.model.tmdb_id }));
            record(state, actor, ip, event).await;
            crate::events::emit(
                state,
                "movie.added",
                json!({
                    "movieId": created.model.id,
                    "tmdbId": created.model.tmdb_id,
                    "title": created.model.title,
                    "year": created.model.year,
                    "rootFolderId": root_folder_id,
                    "libraryId": row.library_id,
                }),
                &actor.event_actor(),
                Some(&format!("movie:{}", created.model.id)),
            )
            .await;
            state.publish_movie_changed_in_library(created.model.id, row.library_id);
            AddResult::Created(created.model.id)
        }
        Err(db::movies::MovieError::TmdbTaken) => {
            match existing_title(state, row, TargetKind::Movie).await {
                Ok(Some(existing_id)) => AddResult::AlreadyInLibrary(existing_id),
                Ok(None) => AddResult::Failed("the movie already exists".to_owned()),
                Err(reason) => AddResult::Failed(reason),
            }
        }
        Err(db::movies::MovieError::Excluded) => {
            AddResult::Failed("the movie is on the import exclusion list".to_owned())
        }
        Err(db::movies::MovieError::FolderTaken) => AddResult::Failed(
            "another movie or show in this root folder has the same or a nested folder name"
                .to_owned(),
        ),
        Err(error) => {
            tracing::error!(error = ?error, "requests fulfilment: add movie");
            AddResult::Failed("could not add the movie".to_owned())
        }
    }
}

/// Adds the requested show exactly as `POST /shows` does, minus the
/// caller's own checks, which fulfilment has already run.
async fn add_show(
    state: &AppState,
    actor: &Actor,
    ip: &ClientIp,
    row: &media_requests::Model,
    root_folder_id: i32,
    profile_id: i32,
) -> AddResult {
    match db::import_exclusions::is_show_excluded(&state.db, row.tmdb_id, row.tvdb_id).await {
        Ok(true) => {
            return AddResult::Failed("the show is on the import exclusion list".to_owned());
        }
        Ok(false) => {}
        Err(error) => {
            tracing::error!(%error, "requests fulfilment: show exclusion check");
            return AddResult::Failed("could not check the import exclusion list".to_owned());
        }
    }
    let provider = match tv_client(state).await {
        Ok(provider) => provider,
        Err(problem) => return AddResult::Failed(problem_reason(&problem)),
    };
    let fetched = match row.tmdb_id {
        Some(id) => db::shows::Metadata::fetch(provider.as_ref(), id).await,
        None => match row.tvdb_id {
            Some(id) => db::shows::Metadata::fetch_by_tvdb_id(provider.as_ref(), id).await,
            None => {
                return AddResult::Failed("the show request carries no provider id".to_owned());
            }
        },
    };
    let metadata = match fetched {
        Ok(metadata) => metadata,
        Err(db::shows::ShowError::NoYear) => {
            return AddResult::Failed(
                "the show has no first air date on its metadata provider yet".to_owned(),
            );
        }
        Err(db::shows::ShowError::Provider(MetadataError::NotFound)) => {
            return AddResult::Failed("the show is not on its metadata provider".to_owned());
        }
        Err(db::shows::ShowError::Provider(error)) => {
            return AddResult::Failed(format!("the metadata provider failed: {error}"));
        }
        Err(error) => {
            tracing::error!(error = ?error, "requests fulfilment: fetch show");
            return AddResult::Failed("could not fetch the show metadata".to_owned());
        }
    };
    // The show folder comes from the naming settings, as on `POST /shows`.
    let series_facts = unseenarr_core::naming::SeriesFacts {
        title: metadata.title.clone(),
        imdb_id: metadata.imdb_id.clone(),
        tvdb_id: metadata.tvdb_id.unwrap_or(0),
        tmdb_id: metadata.tmdb_id,
        year: metadata.year,
    };
    let folder_name = match crate::naming_settings::show_folder(state, &series_facts).await {
        Ok(folder) => folder,
        Err(problem) => return AddResult::Failed(problem_reason(&problem)),
    };
    // As on `POST /shows`, record the numbering the fetched episodes
    // carry (a TVDB-id fetch can be answered by TMDB).
    let metadata_provider = metadata
        .numbering_provider(if row.tmdb_id.is_some() {
            "tmdb"
        } else {
            "tvdb"
        })
        .to_owned();
    let series_type = metadata.proposed_series_type.clone();
    let created = {
        let _folder_guard = state
            .grabs
            .acquire_folder(root_folder_id, &folder_name)
            .await;
        db::shows::create(
            &state.db,
            db::shows::NewShow {
                metadata,
                metadata_provider,
                root_folder_id,
                folder_name,
                // The `POST /shows` default: episode files sit in season folders.
                season_folder: true,
                // A request carries no series type choice, so the show gets
                // the type proposed from its metadata.
                series_type,
                monitored: true,
                monitor_new_items: "all".to_owned(),
                monitor_option: "all".to_owned(),
                quality_profile_ids: vec![profile_id],
                tag_ids: Vec::new(),
            },
        )
        .await
    };
    match created {
        Ok(created) => {
            let event = Event::new("show.created")
                .target("show", created.id)
                .data(json!({ "title": created.title, "tmdbId": created.tmdb_id, "tvdbId": created.tvdb_id }));
            record(state, actor, ip, event).await;
            crate::events::emit(
                state,
                "show.added",
                json!({
                    "showId": created.id,
                    "tmdbId": created.tmdb_id,
                    "tvdbId": created.tvdb_id,
                    "title": created.title,
                    "year": created.year,
                    "rootFolderId": root_folder_id,
                    "libraryId": row.library_id,
                }),
                &actor.event_actor(),
                Some(&format!("show:{}", created.id)),
            )
            .await;
            state.publish_show_changed_in_library(created.id, row.library_id);
            AddResult::Created(created.id)
        }
        Err(db::shows::ShowError::TmdbTaken | db::shows::ShowError::TvdbTaken) => {
            match existing_title(state, row, TargetKind::Show).await {
                Ok(Some(existing_id)) => AddResult::AlreadyInLibrary(existing_id),
                Ok(None) => AddResult::Failed("the show already exists".to_owned()),
                Err(reason) => AddResult::Failed(reason),
            }
        }
        Err(db::shows::ShowError::Excluded) => {
            AddResult::Failed("the show is on the import exclusion list".to_owned())
        }
        Err(db::shows::ShowError::FolderTaken) => AddResult::Failed(
            "another show or movie in this root folder has the same or a nested folder name"
                .to_owned(),
        ),
        Err(error) => {
            tracing::error!(error = ?error, "requests fulfilment: add show");
            AddResult::Failed("could not add the show".to_owned())
        }
    }
}

/// Runs one fulfilment attempt for a request already marked `approved`:
/// an existing title links, a missing `library:add` fails, and otherwise
/// the normal add runs.
async fn fulfil(
    state: &AppState,
    caller: &Caller,
    actor: &Actor,
    ip: &ClientIp,
    row: &media_requests::Model,
) -> Fulfilment {
    let Some(kind) = TargetKind::parse(&row.target_kind) else {
        tracing::error!(kind = %row.target_kind, "requests fulfilment: unknown target kind");
        return Fulfilment::failed("the request has an unknown target kind".to_owned());
    };
    // A title that entered the library meanwhile fulfils the request as it
    // stands, without an add (and so without `library:add`).
    let existing = match existing_title(state, row, kind).await {
        Ok(existing) => existing,
        Err(reason) => return Fulfilment::failed(reason),
    };
    if let Some(existing_id) = existing {
        return Fulfilment {
            fulfilled: true,
            movie_id: (kind == TargetKind::Movie).then_some(existing_id),
            show_id: (kind == TargetKind::Show).then_some(existing_id),
            reason: None,
            quality_profile_id: None,
            profile_fallback: false,
            already_in_library: true,
        };
    }
    if !caller.allows_in_library(Permission::LibraryAdd, row.library_id) {
        return Fulfilment::failed("the approver lacks `library:add` in this library".to_owned());
    }
    let root_id = match row.root_folder_id {
        Some(id) => id,
        None => {
            return Fulfilment::failed("the requested root folder no longer exists".to_owned());
        }
    };
    let root = match db::root_folders::find(&state.db, root_id).await {
        Ok(Some(root)) => root,
        Ok(None) => {
            return Fulfilment::failed("the requested root folder no longer exists".to_owned());
        }
        Err(error) => {
            tracing::error!(%error, "requests fulfilment: root folder");
            return Fulfilment::failed("could not load the requested root folder".to_owned());
        }
    };
    if root.library_id != row.library_id {
        return Fulfilment::failed(
            "the requested root folder is no longer in the request's library".to_owned(),
        );
    }
    if let Err(problem) = crate::root_folders::check_kind(&root, kind.as_str(), "rootFolderId") {
        return Fulfilment::failed(problem_reason(&problem));
    }
    let (profile_id, fallback) = match resolve_profile(state, row, kind).await {
        Ok(resolved) => resolved,
        Err(reason) => return Fulfilment::failed(reason),
    };
    let result = match kind {
        TargetKind::Movie => add_movie(state, actor, ip, row, root.id, profile_id).await,
        TargetKind::Show => add_show(state, actor, ip, row, root.id, profile_id).await,
    };
    match result {
        AddResult::Created(id) | AddResult::AlreadyInLibrary(id) => Fulfilment {
            fulfilled: true,
            movie_id: (kind == TargetKind::Movie).then_some(id),
            show_id: (kind == TargetKind::Show).then_some(id),
            reason: None,
            quality_profile_id: Some(profile_id),
            profile_fallback: fallback,
            already_in_library: matches!(result, AddResult::AlreadyInLibrary(_)),
        },
        AddResult::Failed(reason) => Fulfilment {
            quality_profile_id: Some(profile_id),
            profile_fallback: fallback,
            ..Fulfilment::failed(reason)
        },
    }
}

/// Records `approved`, runs fulfilment, and records the outcome. The
/// request row is in `from` when this is called; both audit rows and both
/// state events fire, with the outcome in the response.
async fn decide_and_fulfil(
    state: &AppState,
    caller: &Caller,
    ip: &ClientIp,
    row: &media_requests::Model,
    from: RequestState,
    self_approval: bool,
    retry: bool,
) -> Result<media_requests::Model, Problem> {
    let actor = Actor::of(state, caller).await;
    let name = user_name(state, caller).await;
    if !db::requests::mark_approved(&state.db, row.id, from, caller.user_id(), &name)
        .await
        .map_err(failed)?
    {
        return Err(state_conflict(row));
    }
    let approved = match load(state, row.id).await {
        Ok(approved) => approved,
        Err(error) => {
            tracing::error!(title = %error.title, "requests fulfilment: reload after approval");
            // The approval transition already landed; fulfil from the row
            // as decided rather than stranding it in `approved`.
            let mut approved = row.clone();
            approved.state = RequestState::Approved.as_str().to_owned();
            approved.decided_by = Some(caller.user_id().to_owned());
            approved.decided_by_name = Some(name.clone());
            approved
        }
    };
    let mut approved_data = json!({
        "libraryId": approved.library_id,
        "state": "approved",
        "selfApproval": self_approval,
    });
    if retry {
        approved_data["retry"] = json!(true);
    }
    let event = Event::new("request.approved")
        .target("request", approved.id)
        .data(approved_data);
    record(state, &actor, ip, event).await;
    let mut approved_payload = notification_payload(&approved);
    approved_payload["selfApproval"] = json!(self_approval);
    if retry {
        approved_payload["retry"] = json!(true);
    }
    crate::events::emit(
        state,
        "request.approved",
        approved_payload,
        &actor.event_actor(),
        Some(&format!("request:{}", approved.id)),
    )
    .await;
    notify(state, "request_approved", notification_payload(&approved)).await;
    publish_updated(state, &approved);

    let outcome = fulfil(state, caller, &actor, ip, &approved).await;
    // Recording a fulfilled outcome can fail after the add already ran
    // (a transient database error). Downgrade to `failed` then, which an
    // approver can retry (linking the title that was added), rather than
    // stranding the row in `approved`, a state no route can act on.
    let mut recording_failed_reason: Option<String> = None;
    if outcome.fulfilled {
        match db::requests::mark_fulfilled(&state.db, row.id, outcome.movie_id, outcome.show_id)
            .await
        {
            Ok(true) => {
                let updated = load(state, row.id).await?;
                let mut data = json!({
                    "libraryId": updated.library_id,
                    "state": "fulfilled",
                    "selfApproval": self_approval,
                    "alreadyInLibrary": outcome.already_in_library,
                });
                if let Some(movie_id) = updated.movie_id {
                    data["movieId"] = json!(movie_id);
                }
                if let Some(show_id) = updated.show_id {
                    data["showId"] = json!(show_id);
                }
                if let Some(profile_id) = outcome.quality_profile_id {
                    data["qualityProfileId"] = json!(profile_id);
                }
                if outcome.profile_fallback {
                    data["profileFallback"] = json!(true);
                    if let Some(chosen) = &row.quality_profile_name {
                        data["chosenQualityProfileName"] = json!(chosen);
                    }
                }
                let event = Event::new("request.fulfilled")
                    .target("request", row.id)
                    .data(data);
                record(state, &actor, ip, event).await;
                notify(state, "request_fulfilled", notification_payload(&updated)).await;
                publish_updated(state, &updated);
                return Ok(updated);
            }
            Ok(false) => {
                if let Ok(current) = load(state, row.id).await
                    && current.state == RequestState::Fulfilled.as_str()
                {
                    return Ok(current);
                }
                recording_failed_reason = Some("fulfilment could not be recorded".to_owned());
            }
            Err(error) => {
                tracing::error!(%error, "requests fulfilment: recording fulfilled");
                recording_failed_reason = Some("fulfilment could not be recorded".to_owned());
            }
        }
    }
    let reason = recording_failed_reason
        .as_deref()
        .or(outcome.reason.as_deref())
        .unwrap_or("fulfilment failed");
    let recorded = db::requests::mark_failed(&state.db, row.id, reason)
        .await
        .map_err(failed)?;
    if !recorded {
        let current = load(state, row.id).await?;
        if current.state == RequestState::Fulfilled.as_str() {
            return Ok(current);
        }
        return Err(state_conflict(&approved));
    }
    let updated = load(state, row.id).await?;
    let mut data = json!({
        "libraryId": updated.library_id,
        "state": "failed",
        "reason": reason,
        "selfApproval": self_approval,
    });
    if let Some(profile_id) = outcome.quality_profile_id {
        data["qualityProfileId"] = json!(profile_id);
    }
    if outcome.profile_fallback {
        data["profileFallback"] = json!(true);
        if let Some(chosen) = &row.quality_profile_name {
            data["chosenQualityProfileName"] = json!(chosen);
        }
    }
    let event = Event::new("request.failed")
        .target("request", row.id)
        .data(data);
    record(state, &actor, ip, event).await;
    publish_updated(state, &updated);
    Ok(updated)
}

fn self_approval_refused(row: &media_requests::Model, caller: &Caller) -> Option<Problem> {
    let is_requester = row.requester_id.as_deref() == Some(caller.user_id());
    (is_requester && !caller.is_owner()).then(|| {
        Problem::refused(
            "self_approval_refused",
            "You cannot approve your own request",
        )
    })
}

/// Approves a `pending` request and fulfils it through the normal add,
/// under the approver's `library:add` at this moment. The response is the
/// fulfilled request, or the `failed` one with its reason.
#[utoipa::path(
    post,
    path = "/api/v1/requests/{id}/approve",
    tag = "requests",
    params(("id" = i32, Path, description = "Request id")),
    responses(
        (status = 200, description = "The fulfilled or failed request", body = MediaRequest),
        (status = 403, description = "Permission denied, or the requester approving their own request", body = Problem),
        (status = 404, description = "No such request, or one outside the caller's libraries", body = Problem),
        (status = 409, description = "The request is not `pending`", body = Problem),
    )
)]
pub async fn approve_request(
    caller: Require<RequestsApprove>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path(id): Path<i32>,
) -> Result<Json<MediaRequest>, Problem> {
    let row = load_for_approver(&state, &caller, id).await?;
    if let Some(problem) = self_approval_refused(&row, &caller) {
        return Err(problem);
    }
    if RequestState::parse(&row.state) != Some(RequestState::Pending) {
        return Err(state_conflict(&row));
    }
    let self_approval = row.requester_id.as_deref() == Some(caller.user_id());
    let updated = decide_and_fulfil(
        &state,
        &caller,
        &ip,
        &row,
        RequestState::Pending,
        self_approval,
        false,
    )
    .await?;
    Ok(Json(updated.into()))
}

/// Re-runs fulfilment for a `failed` request, under the retrying
/// approver's `library:add` now.
#[utoipa::path(
    post,
    path = "/api/v1/requests/{id}/retry-fulfilment",
    tag = "requests",
    params(("id" = i32, Path, description = "Request id")),
    responses(
        (status = 200, description = "The fulfilled or failed request", body = MediaRequest),
        (status = 403, description = "Permission denied, or the requester retrying their own request", body = Problem),
        (status = 404, description = "No such request, or one outside the caller's libraries", body = Problem),
        (status = 409, description = "The request is not `failed`", body = Problem),
    )
)]
pub async fn retry_fulfilment(
    caller: Require<RequestsApprove>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path(id): Path<i32>,
) -> Result<Json<MediaRequest>, Problem> {
    let row = load_for_approver(&state, &caller, id).await?;
    if let Some(problem) = self_approval_refused(&row, &caller) {
        return Err(problem);
    }
    if RequestState::parse(&row.state) != Some(RequestState::Failed) {
        return Err(state_conflict(&row));
    }
    let self_approval = row.requester_id.as_deref() == Some(caller.user_id());
    let updated = decide_and_fulfil(
        &state,
        &caller,
        &ip,
        &row,
        RequestState::Failed,
        self_approval,
        true,
    )
    .await?;
    Ok(Json(updated.into()))
}
