//! Native calendar (`GET /api/v1/calendar`, issue #685): movie release
//! dates and episode air dates in the caller's readable libraries.

use std::collections::HashMap;

use axum::Json;
use axum::extract::{Query, State};
use chrono::{DateTime, Datelike, Days, Months, NaiveDate, NaiveDateTime, Utc};
use serde::{Deserialize, Serialize};
use unseenarr_core::permission::Permission;
use utoipa::{IntoParams, ToSchema};

use crate::AppState;
use crate::access::{LibraryRead, Require, allowed_root_folders};
use crate::error::Problem;

fn failed(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "calendar");
    Problem::internal()
}

/// Query of `GET /api/v1/calendar`.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct CalendarParams {
    /// First day of the window, in `YYYY-MM-DD` form. Defaults to the first
    /// day of the month that `end` falls in, or of the current month.
    start: Option<String>,
    /// Last day of the window, inclusive, in `YYYY-MM-DD` form. Defaults to
    /// the last day of the month that `start` falls in.
    end: Option<String>,
}

/// Which release date of a movie a calendar event marks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum CalendarReleaseType {
    Cinema,
    Digital,
    Physical,
}

/// One item on the calendar: a movie release or an episode air date.
#[derive(Clone, Debug, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum CalendarEvent {
    /// A cinema, digital or physical release of a movie.
    #[serde(rename_all = "camelCase")]
    Movie {
        /// Day of the release, `YYYY-MM-DD`.
        date: String,
        movie_id: i32,
        title: String,
        year: i32,
        release_type: CalendarReleaseType,
        poster_path: Option<String>,
    },
    /// An episode air date.
    #[serde(rename_all = "camelCase")]
    Episode {
        /// Day of the air date, `YYYY-MM-DD`.
        date: String,
        show_id: i32,
        episode_id: i32,
        /// The show title.
        title: String,
        season_number: i32,
        episode_number: i32,
        /// The episode title.
        episode_title: String,
        poster_path: Option<String>,
    },
}

/// The stored date or timestamp as a UTC calendar day.
fn day_of(text: &str) -> Option<NaiveDate> {
    let text = text.trim();
    if let Ok(day) = NaiveDate::parse_from_str(text, "%Y-%m-%d") {
        return Some(day);
    }
    if let Ok(instant) = DateTime::parse_from_rfc3339(text) {
        return Some(instant.with_timezone(&Utc).date_naive());
    }
    for format in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S"] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(text, format) {
            return Some(naive.date());
        }
    }
    None
}

fn episode_day(episode: &db::entities::episodes::Model) -> Option<NaiveDate> {
    episode
        .air_date_utc
        .as_deref()
        .and_then(day_of)
        .or_else(|| episode.air_date.as_deref().and_then(day_of))
}

fn parse_day(name: &str, text: Option<&str>) -> Result<Option<NaiveDate>, Problem> {
    match text.map(str::trim) {
        None | Some("") => Ok(None),
        Some(raw) => NaiveDate::parse_from_str(raw, "%Y-%m-%d")
            .map(Some)
            .map_err(|_| Problem::validation(name, "must be a date in YYYY-MM-DD form")),
    }
}

/// First and last day of the month that `day` falls in.
fn month_bounds(day: NaiveDate) -> Option<(NaiveDate, NaiveDate)> {
    let first = day.with_day(1)?;
    let next = first.checked_add_months(Months::new(1))?;
    let last = next.checked_sub_days(Days::new(1))?;
    Some((first, last))
}

fn window(params: &CalendarParams) -> Result<(NaiveDate, NaiveDate), Problem> {
    let start_arg = parse_day("start", params.start.as_deref())?;
    let end_arg = parse_day("end", params.end.as_deref())?;
    let today = Utc::now().date_naive();
    let start = match start_arg {
        Some(day) => day,
        None => {
            month_bounds(end_arg.unwrap_or(today))
                .ok_or_else(|| Problem::validation("start", "is out of range"))?
                .0
        }
    };
    let end = match end_arg {
        Some(day) => day,
        None => {
            month_bounds(start)
                .ok_or_else(|| Problem::validation("end", "is out of range"))?
                .1
        }
    };
    if end < start {
        return Err(Problem::validation("end", "must not be before start"));
    }
    Ok((start, end))
}

type SortParts<'a> = (&'a str, u8, &'a str, i32);

fn sort_parts(event: &CalendarEvent) -> SortParts<'_> {
    match event {
        CalendarEvent::Movie {
            date,
            title,
            movie_id,
            ..
        } => (date, 0, title, *movie_id),
        CalendarEvent::Episode {
            date,
            title,
            show_id,
            ..
        } => (date, 1, title, *show_id),
    }
}

/// Movie release dates and episode air dates in the caller's readable
/// libraries, from `start` to `end` inclusive, ordered by day.
#[utoipa::path(
    get,
    path = "/api/v1/calendar",
    operation_id = "list_calendar",
    tag = "calendar",
    params(CalendarParams),
    responses(
        (status = 200, description = "Movie releases and episode air dates in the window", body = Vec<CalendarEvent>),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn list_calendar(
    caller: Require<LibraryRead>,
    State(state): State<AppState>,
    Query(params): Query<CalendarParams>,
) -> Result<Json<Vec<CalendarEvent>>, Problem> {
    let (start, end) = window(&params)?;
    let allowed = allowed_root_folders(&state, &caller, Permission::LibraryRead).await?;
    let mut events = Vec::new();

    let movies = db::movies::list(&state.db).await.map_err(failed)?;
    for movie in movies {
        if allowed
            .as_ref()
            .is_some_and(|allowed| !allowed.contains(&movie.model.root_folder_id))
        {
            continue;
        }
        let releases = [
            (CalendarReleaseType::Cinema, &movie.model.in_cinemas),
            (CalendarReleaseType::Digital, &movie.model.digital_release),
            (CalendarReleaseType::Physical, &movie.model.physical_release),
        ];
        for (release_type, value) in releases {
            let Some(day) = value.as_deref().and_then(day_of) else {
                continue;
            };
            if day < start || day > end {
                continue;
            }
            events.push(CalendarEvent::Movie {
                date: day.format("%Y-%m-%d").to_string(),
                movie_id: movie.model.id,
                title: movie.model.title.clone(),
                year: movie.model.year,
                release_type,
                poster_path: movie.model.poster_path.clone(),
            });
        }
    }

    let shows: Vec<db::entities::shows::Model> = db::shows::list(&state.db)
        .await
        .map_err(failed)?
        .into_iter()
        .filter(|show| {
            allowed
                .as_ref()
                .is_none_or(|allowed| allowed.contains(&show.root_folder_id))
        })
        .collect();
    let show_ids: Vec<i32> = shows.iter().map(|show| show.id).collect();
    let shows_by_id: HashMap<i32, &db::entities::shows::Model> =
        shows.iter().map(|show| (show.id, show)).collect();
    let episodes = db::shows::episodes_of_shows(&state.db, &show_ids)
        .await
        .map_err(failed)?;
    for episode in episodes {
        let Some(show) = shows_by_id.get(&episode.show_id) else {
            continue;
        };
        let Some(day) = episode_day(&episode) else {
            continue;
        };
        if day < start || day > end {
            continue;
        }
        events.push(CalendarEvent::Episode {
            date: day.format("%Y-%m-%d").to_string(),
            show_id: show.id,
            episode_id: episode.id,
            title: show.title.clone(),
            season_number: episode.season_number,
            episode_number: episode.episode_number,
            episode_title: episode.title,
            poster_path: show.poster_path.clone(),
        });
    }

    events.sort_by(|a, b| {
        let (date_a, kind_a, title_a, id_a) = sort_parts(a);
        let (date_b, kind_b, title_b, id_b) = sort_parts(b);
        date_a
            .cmp(date_b)
            .then_with(|| kind_a.cmp(&kind_b))
            .then_with(|| title_a.to_lowercase().cmp(&title_b.to_lowercase()))
            .then_with(|| id_a.cmp(&id_b))
    });
    Ok(Json(events))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(start: Option<&str>, end: Option<&str>) -> CalendarParams {
        CalendarParams {
            start: start.map(str::to_owned),
            end: end.map(str::to_owned),
        }
    }

    fn day(year: i32, month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, day).unwrap()
    }

    #[test]
    fn stored_dates_and_timestamps_map_to_their_utc_day() {
        assert_eq!(day_of("2026-03-02"), Some(day(2026, 3, 2)));
        assert_eq!(day_of("2026-03-02T23:30:00-02:00"), Some(day(2026, 3, 3)));
        assert_eq!(day_of("2026-03-02T12:00:00Z"), Some(day(2026, 3, 2)));
        assert_eq!(day_of("2026-03-02T12:00:00"), Some(day(2026, 3, 2)));
        assert_eq!(day_of("not a date"), None);
    }

    #[test]
    fn defaults_cover_the_whole_month() {
        let today = Utc::now().date_naive();
        let (first, last) = month_bounds(today).unwrap();
        assert_eq!(window(&params(None, None)).unwrap(), (first, last));

        let (start, end) = window(&params(Some("2024-02-10"), None)).unwrap();
        assert_eq!((start, end), (day(2024, 2, 10), day(2024, 2, 29)));

        let (start, end) = window(&params(None, Some("2026-02-10"))).unwrap();
        assert_eq!((start, end), (day(2026, 2, 1), day(2026, 2, 10)));
    }

    #[test]
    fn malformed_and_reversed_bounds_are_validation_errors() {
        let bad = window(&params(Some("2026-13-01"), None)).unwrap_err();
        assert_eq!(bad.status, 422);
        assert_eq!(bad.errors[0].field, "start");

        let reversed = window(&params(Some("2026-03-31"), Some("2026-03-01"))).unwrap_err();
        assert_eq!(reversed.status, 422);
        assert_eq!(reversed.errors[0].field, "end");
    }
}
