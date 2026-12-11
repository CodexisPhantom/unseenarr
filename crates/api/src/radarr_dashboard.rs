//! Radarr v3 dashboard compatibility reads for Homarr and Homepage
//! (docs/14 section D, issue #114): `GET /health`, `/diskspace`,
//! `/calendar`, `/wanted/missing` and `/history`, plus the calendar
//! ICS feed mounted outside `/api/v3`.

use std::collections::{BTreeSet, HashMap, HashSet};

use arr_compat::radarr::dto::{
    DiskSpaceResource, HealthCheckResult, HealthResource, HistoryResourcePagingResource,
    MovieHistoryEventType, MovieResource,
};
use arr_compat::radarr::map::{self, DiskSpaceView, HealthView, HistoryView};
use axum::Json;
use axum::extract::{Query, State};
use axum::http::Method;
use axum::response::Response;
use chrono::{DateTime, Utc};
use unseenarr_core::permission::Permission;

use crate::AppState;
use crate::compat::{ApiKeyCaller, CompatError, CompatRouter};
use crate::dashboard::{
    Direction, IcsDate, IcsEvent, bool_param_or_default, date_of, feed_window, flag, int_list,
    page_slice, paging, parse_instant, tag_ids, window,
};
use crate::radarr_movies::{allowed_folders_for_read, load_movie_views, query_param};
use crate::{radarr, root_folders};

fn failed(error: impl std::fmt::Display) -> CompatError {
    tracing::error!(%error, "radarr dashboard compat");
    CompatError::internal()
}

/// Every dashboard read route, registered with its permission.
#[must_use]
pub fn routes() -> CompatRouter {
    CompatRouter::with_base(radarr::API_BASE)
        .require(Permission::SettingsRead, Method::GET, "/health", health)
        .require(
            Permission::SettingsRead,
            Method::GET,
            "/diskspace",
            diskspace,
        )
        .require(Permission::LibraryRead, Method::GET, "/calendar", calendar)
        .require(
            Permission::LibraryRead,
            Method::GET,
            "/wanted/missing",
            wanted_missing,
        )
        .require(Permission::QueueRead, Method::GET, "/history", history)
}

/// The ICS feed route (mounted at [`radarr::FEED_BASE`]).
#[must_use]
pub fn feed_routes() -> CompatRouter {
    CompatRouter::with_base(radarr::FEED_BASE).require(
        Permission::LibraryRead,
        Method::GET,
        "/calendar/radarr.ics",
        feed_calendar,
    )
}

/// `GET /radarr/api/v3/health` (`settings:read`): the checks that are not
/// passing, as upstream returns them. An empty list is a healthy server.
async fn health(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
) -> Result<Json<Vec<HealthResource>>, CompatError> {
    let mut views: Vec<HealthView> = Vec::new();
    if let Err(error) = state.db.ping().await {
        tracing::error!(%error, "radarr compat health: database ping failed");
        views.push(HealthView {
            id: 0,
            source: Some("Database".to_owned()),
            kind: HealthCheckResult::Error,
            message: Some("The database does not answer".to_owned()),
            wiki_url: None,
        });
    }
    let folders = root_folders::load_all_for_caller(&state, &caller, Permission::SettingsRead)
        .await
        .map_err(failed)?;
    for folder in folders {
        if !folder.accessible {
            views.push(HealthView {
                id: 0,
                source: Some("RootFolder".to_owned()),
                kind: HealthCheckResult::Warning,
                message: Some(format!("{} is not accessible", folder.path)),
                wiki_url: None,
            });
        }
    }
    for (index, view) in views.iter_mut().enumerate() {
        view.id = i32::try_from(index + 1).unwrap_or(i32::MAX);
    }
    Ok(Json(views.iter().map(map::health).collect()))
}

/// `GET /radarr/api/v3/diskspace` (`settings:read`): per root folder in
/// the caller's scope, the free and total space of its disk.
async fn diskspace(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
) -> Result<Json<Vec<DiskSpaceResource>>, CompatError> {
    let folders = root_folders::load_all_for_caller(&state, &caller, Permission::SettingsRead)
        .await
        .map_err(failed)?;
    let inputs: Vec<(i32, String, Option<u64>, bool)> = folders
        .into_iter()
        .map(|folder| (folder.id, folder.path, folder.free_space, folder.accessible))
        .collect();
    let described = tokio::task::spawn_blocking(move || {
        inputs
            .into_iter()
            .map(|(id, path, free_space, accessible)| DiskSpaceView {
                total_space: if accessible {
                    fs4::total_space(std::path::Path::new(&path))
                        .ok()
                        .and_then(|bytes| i64::try_from(bytes).ok())
                        .unwrap_or(0)
                } else {
                    0
                },
                free_space: free_space
                    .and_then(|bytes| i64::try_from(bytes).ok())
                    .unwrap_or(0),
                label: path.clone(),
                path,
                id,
            })
            .collect::<Vec<_>>()
    })
    .await
    .map_err(failed)?;
    Ok(Json(described.iter().map(map::disk_space).collect()))
}

fn in_window(text: &Option<String>, start: DateTime<Utc>, end: DateTime<Utc>) -> bool {
    text.as_deref()
        .and_then(parse_instant)
        .is_some_and(|instant| instant >= start && instant <= end)
}

/// Movies of the caller's libraries, with the calendar filters applied
/// (monitored unless `unmonitored`, any release date in the window, and
/// any of the asked tags). Shared by `/calendar` and the ICS feed, whose
/// windows differ.
async fn calendar_movies(
    state: &AppState,
    caller: &ApiKeyCaller,
    include_unmonitored: bool,
    tag_ids: &[i32],
    contains: impl Fn(&db::movies::Movie) -> bool,
) -> Result<Vec<db::movies::Movie>, CompatError> {
    let allowed = allowed_folders_for_read(state, caller, Permission::LibraryRead).await?;
    let movies = db::movies::list(&state.db).await.map_err(failed)?;
    Ok(movies
        .into_iter()
        .filter(|movie| {
            allowed
                .as_ref()
                .is_none_or(|allowed| allowed.contains(&movie.model.root_folder_id))
        })
        .filter(|movie| include_unmonitored || movie.model.monitored)
        .filter(|movie| tag_ids.is_empty() || movie.tags.iter().any(|tag| tag_ids.contains(tag)))
        .filter(|movie| contains(movie))
        .collect())
}

/// `GET /radarr/api/v3/calendar` (`library:read`): movies with a cinema,
/// digital or physical release in the window, ordered by those dates as
/// upstream orders them.
async fn calendar(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Json<Vec<MovieResource>>, CompatError> {
    let window = window(&params)?;
    let tags = tag_ids(&state, &params).await?;
    let asked_tags = query_param(&params, "tags")
        .is_some_and(|raw| raw.split(',').any(|label| !label.trim().is_empty()));
    if asked_tags && tags.is_empty() {
        return Ok(Json(Vec::new()));
    }
    let movies = calendar_movies(
        &state,
        &caller,
        flag(&params, "unmonitored"),
        &tags,
        |movie| {
            in_window(&movie.model.in_cinemas, window.start, window.end)
                || in_window(&movie.model.digital_release, window.start, window.end)
                || in_window(&movie.model.physical_release, window.start, window.end)
        },
    )
    .await?;
    let key = |text: &Option<String>| text.as_deref().and_then(parse_instant);
    let mut movies = movies;
    movies.sort_by(|a, b| {
        (
            key(&a.model.in_cinemas),
            key(&a.model.digital_release),
            key(&a.model.physical_release),
        )
            .cmp(&(
                key(&b.model.in_cinemas),
                key(&b.model.digital_release),
                key(&b.model.physical_release),
            ))
    });
    let now = db::now();
    let views = load_movie_views(&state, &movies).await?;
    Ok(Json(
        views
            .iter()
            .map(|view| map::movie_resource(view, &now))
            .collect(),
    ))
}

/// `preferred` matches a wanted/missing sort key to the movie field it
/// sorts by; upstream keys arrive with their resource prefix stripped
/// here (only the last dotted segment counts).
fn sort_key_field(key: &str) -> &str {
    key.rsplit('.').next().unwrap_or(key)
}

fn wanted_sort(movies: &mut [db::movies::Movie], sort_key: &str, descending: bool) {
    let date = |text: &Option<String>| text.as_deref().and_then(parse_instant);
    let ordering = |a: &db::movies::Movie, b: &db::movies::Movie| {
        let field = sort_key_field(sort_key).to_ascii_lowercase();
        match field.as_str() {
            "year" => a.model.year.cmp(&b.model.year),
            "digitalrelease" => date(&a.model.digital_release).cmp(&date(&b.model.digital_release)),
            "incinemas" => date(&a.model.in_cinemas).cmp(&date(&b.model.in_cinemas)),
            "physicalrelease" => {
                date(&a.model.physical_release).cmp(&date(&b.model.physical_release))
            }
            "releasedate" => {
                let first = |movie: &db::movies::Movie| {
                    date(&movie.model.in_cinemas)
                        .or_else(|| date(&movie.model.digital_release))
                        .or_else(|| date(&movie.model.physical_release))
                };
                first(a).cmp(&first(b))
            }
            // `title`, `sortTitle` and anything unrecognised: sort title,
            // upstream's default (and the key Homarr sends is `title`).
            _ => a.model.sort_title.cmp(&b.model.sort_title),
        }
    };
    movies.sort_by(|a, b| {
        let order = ordering(a, b);
        if descending { order.reverse() } else { order }
    });
}

/// `GET /radarr/api/v3/wanted/missing` (`library:read`): movies without
/// a file, paged. `monitored` matches upstream exactly: true lists only
/// monitored movies, false only unmonitored ones.
async fn wanted_missing(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Json<arr_compat::radarr::dto::MovieResourcePagingResource>, CompatError> {
    let paging = paging(&params)?;
    let monitored = bool_param_or_default(&params, "monitored", true)?;
    let mut movies = calendar_movies(&state, &caller, true, &[], |movie| {
        movie.model.monitored == monitored
            && !movie
                .profiles
                .iter()
                .find(|profile| profile.is_primary)
                .or_else(|| movie.profiles.first())
                .is_some_and(|profile| profile.file_id.is_some())
    })
    .await?;
    wanted_sort(
        &mut movies,
        &paging.sort_key,
        paging.direction == Direction::Descending,
    );
    let total = i32::try_from(movies.len()).unwrap_or(i32::MAX);
    let page = page_slice(&movies, paging.page, paging.page_size);
    let now = db::now();
    let views = load_movie_views(&state, page).await?;
    let records = views
        .iter()
        .map(|view| map::movie_resource(view, &now))
        .collect();
    Ok(Json(map::page(
        records,
        paging.page,
        paging.page_size,
        total,
        &paging.sort_key,
        paging.direction.to_radarr(),
    )))
}

/// The client download id and quality of one history payload, enriched
/// from the download row when the payload kept only the internal id.
fn payload_text(payload: &serde_json::Value, key: &str) -> Option<String> {
    payload
        .get(key)
        .and_then(serde_json::Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn payload_int(payload: &serde_json::Value, key: &str) -> Option<i32> {
    payload
        .get(key)
        .and_then(serde_json::Value::as_i64)
        .and_then(|value| i32::try_from(value).ok())
}

async fn client_download_ids(
    state: &AppState,
    internal_ids: &BTreeSet<i32>,
) -> Result<HashMap<i32, String>, CompatError> {
    let mut found = HashMap::new();
    for id in internal_ids {
        if let Some(row) = db::downloads::find(&state.db, *id).await.map_err(failed)?
            && !row.client_download_id.is_empty()
        {
            found.insert(*id, row.client_download_id);
        }
    }
    Ok(found)
}

/// `GET /radarr/api/v3/history` (`queue:read`): one page of movie
/// history, newest first unless `sortDirection=ascending`. `eventType`
/// takes the pinned enum integers; `downloadId` matches the download
/// client's id; `includeMovie` embeds the movie.
async fn history(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Json<HistoryResourcePagingResource>, CompatError> {
    let paging = paging(&params)?;
    let ascending = paging.direction == Direction::Ascending;
    let mut events = Vec::new();
    for index in int_list(&params, "eventType")? {
        let kind = map::history_event_type_from_index(index).ok_or_else(|| {
            CompatError::validation("eventType", "must be a known history event type")
        })?;
        events.push(match kind {
            MovieHistoryEventType::Grabbed => "grabbed".to_owned(),
            MovieHistoryEventType::DownloadFolderImported => "imported".to_owned(),
            MovieHistoryEventType::DownloadFailed => "failed".to_owned(),
            other => other.wire().to_owned(),
        });
    }
    let movie_ids = int_list(&params, "movieIds")?;
    let download_id = query_param(&params, "downloadId")
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    let include_movie = flag(&params, "includeMovie");
    let allowed = allowed_folders_for_read(&state, &caller, Permission::QueueRead).await?;
    let filter = db::history::Filter {
        movie_ids,
        events,
        kind: db::history::Kind::Movies,
        ..Default::default()
    };
    let fetch_all = ascending || download_id.is_some();
    let (rows, total) = if fetch_all {
        let (_, total) = db::history::list_page(&state.db, &filter, allowed.as_ref(), 1, 1)
            .await
            .map_err(failed)?;
        let (all, _) =
            db::history::list_page(&state.db, &filter, allowed.as_ref(), 1, total.max(1))
                .await
                .map_err(failed)?;
        (all, total)
    } else {
        db::history::list_page(
            &state.db,
            &filter,
            allowed.as_ref(),
            u64::try_from(paging.page).unwrap_or(1),
            u64::try_from(paging.page_size).unwrap_or(10),
        )
        .await
        .map_err(failed)?
    };

    // Enrich every row of the (possibly whole) listing first; the
    // downloadId filter and the ascending order apply to the enriched
    // rows, then the page is sliced.
    let mut payloads: Vec<serde_json::Value> = Vec::with_capacity(rows.len());
    let mut internal_ids = BTreeSet::new();
    for row in &rows {
        let payload: serde_json::Value =
            serde_json::from_str(&row.entry.data).unwrap_or(serde_json::Value::Null);
        if let Some(id) = payload_int(&payload, "downloadId") {
            internal_ids.insert(id);
        }
        payloads.push(payload);
    }
    let client_ids = client_download_ids(&state, &internal_ids).await?;
    let resolved_download_id = |payload: &serde_json::Value| {
        payload_text(payload, "clientDownloadId").or_else(|| {
            payload_int(payload, "downloadId").and_then(|id| client_ids.get(&id).cloned())
        })
    };
    let mut views: Vec<HistoryView> = Vec::with_capacity(rows.len());
    for (row, payload) in rows.iter().zip(payloads.iter()) {
        views.push(HistoryView {
            id: row.entry.id,
            movie_id: row.entry.movie_id.unwrap_or(0),
            source_title: payload_text(payload, "releaseTitle"),
            quality_id: payload_int(payload, "qualityId").unwrap_or(0),
            date: row.entry.created_at.clone(),
            download_id: resolved_download_id(payload),
            event_type: map::history_event_type(&row.entry.event),
            data: map::history_data(payload),
            movie: None,
        });
    }
    if let Some(wanted) = &download_id {
        views.retain(|view| view.download_id.as_deref() == Some(wanted.as_str()));
    }
    if ascending {
        views.reverse();
    }
    let total = if fetch_all {
        i32::try_from(views.len()).unwrap_or(i32::MAX)
    } else {
        i32::try_from(total).unwrap_or(i32::MAX)
    };
    let page_views = if fetch_all {
        page_slice(&views, paging.page, paging.page_size).to_vec()
    } else {
        views
    };
    if include_movie {
        let movie_ids: Vec<i32> = page_views
            .iter()
            .map(|view| view.movie_id)
            .filter(|id| *id > 0)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let mut stored = Vec::new();
        for id in &movie_ids {
            if let Some(movie) = db::movies::find(&state.db, *id).await.map_err(failed)? {
                stored.push(movie);
            }
        }
        let movies: HashMap<i32, arr_compat::radarr::map::MovieView> =
            load_movie_views(&state, &stored)
                .await?
                .into_iter()
                .map(|view| (view.id, view))
                .collect();
        let mut page_views = page_views;
        for view in &mut page_views {
            view.movie = movies.get(&view.movie_id).cloned();
        }
        let now = db::now();
        let records = page_views
            .iter()
            .map(|view| map::history_item(view, &now))
            .collect();
        return Ok(Json(map::page(
            records,
            paging.page,
            paging.page_size,
            total,
            &paging.sort_key,
            paging.direction.to_radarr(),
        )));
    }
    let now = db::now();
    let records = page_views
        .iter()
        .map(|view| map::history_item(view, &now))
        .collect();
    Ok(Json(map::page(
        records,
        paging.page,
        paging.page_size,
        total,
        &paging.sort_key,
        paging.direction.to_radarr(),
    )))
}

fn ics_date(text: &str) -> Option<IcsDate> {
    let date = date_of(text)?;
    if text.trim().len() == 10 {
        Some(IcsDate::Date(date))
    } else {
        parse_instant(text).map(IcsDate::DateTime)
    }
}

/// `GET /radarr/feed/v3/calendar/radarr.ics` (`library:read`): one event
/// per release type in the window, as upstream's feed builds them.
async fn feed_calendar(
    caller: ApiKeyCaller,
    State(state): State<AppState>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, CompatError> {
    let mut release_types: HashSet<&str> = HashSet::new();
    if let Some(raw) = query_param(&params, "releaseTypes") {
        for part in raw.split(',') {
            let part = part.trim().to_ascii_lowercase();
            if part.is_empty() {
                continue;
            }
            match part.as_str() {
                "cinemarelease" | "cinematic" => {
                    release_types.insert("cinematic");
                }
                "digitalrelease" | "digital" => {
                    release_types.insert("digital");
                }
                "physicalrelease" | "physical" => {
                    release_types.insert("physical");
                }
                _ => {
                    return Err(CompatError::validation(
                        "releaseTypes",
                        "must be cinemaRelease, digitalRelease or physicalRelease",
                    ));
                }
            }
        }
    }
    let tags = tag_ids(&state, &params).await?;
    let asked_tags = query_param(&params, "tags")
        .is_some_and(|raw| raw.split(',').any(|label| !label.trim().is_empty()));
    if asked_tags && tags.is_empty() {
        return crate::dashboard::ics_response(
            "Radarr Movies Calendar",
            "-//Unseenarr//Radarr//EN",
            Vec::new(),
        )
        .map_err(failed);
    }
    let (start_date, end_date) = feed_window(&params)?;
    let movies = calendar_movies(
        &state,
        &caller,
        flag(&params, "unmonitored"),
        &tags,
        |movie| {
            [
                movie.model.in_cinemas.as_deref(),
                movie.model.digital_release.as_deref(),
                movie.model.physical_release.as_deref(),
            ]
            .into_iter()
            .flatten()
            .filter_map(date_of)
            .any(|date| date >= start_date && date <= end_date)
        },
    )
    .await?;
    let mut events: Vec<(IcsDate, IcsEvent)> = Vec::new();
    for movie in &movies {
        let releases = [
            ("cinematic", "Theatrical Release", &movie.model.in_cinemas),
            ("digital", "Digital Release", &movie.model.digital_release),
            (
                "physical",
                "Physical Release",
                &movie.model.physical_release,
            ),
        ];
        for (kind, label, when) in releases {
            if !release_types.is_empty() && !release_types.contains(kind) {
                continue;
            }
            let Some(when) = when.as_deref() else {
                continue;
            };
            let Some(date) = date_of(when).filter(|date| *date >= start_date && *date <= end_date)
            else {
                continue;
            };
            let start = ics_date(when).unwrap_or(IcsDate::Date(date));
            events.push((
                start,
                IcsEvent {
                    uid: format!("Unseenarr_movie_{}_{kind}", movie.model.id),
                    status: if movie.model.status == "announced" {
                        "TENTATIVE"
                    } else {
                        "CONFIRMED"
                    },
                    start,
                    end: None,
                    summary: format!("{} ({label})", movie.model.title),
                    description: movie.model.overview.clone(),
                },
            ));
        }
    }
    events.sort_by_key(|(start, event)| {
        let day = match start {
            IcsDate::Date(date) => *date,
            IcsDate::DateTime(time) => time.date_naive(),
        };
        (day, event.uid.clone())
    });
    let events: Vec<IcsEvent> = events.into_iter().map(|(_, event)| event).collect();
    crate::dashboard::ics_response("Radarr Movies Calendar", "-//Unseenarr//Radarr//EN", events)
        .map_err(failed)
}
