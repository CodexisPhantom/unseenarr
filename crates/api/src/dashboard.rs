//! Shared helpers for the dashboard compatibility reads on both mounts
//! (Homarr and Homepage widgets, docs/14 section D): query parsing for
//! paging, sort direction and date windows, plus the iCalendar text
//! building the calendar feeds need.

use std::collections::HashMap;

use arr_compat::radarr::dto::SortDirection as RadarrSortDirection;
use arr_compat::sonarr::dto::SortDirection as SonarrSortDirection;
use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};

use crate::compat::CompatError;
use crate::radarr_movies::query_param;

/// A boolean query flag (`true` or `1`, case-insensitive), false when the
/// parameter is absent or holds anything else. Clients send proper
/// booleans; this only has to recognise them.
pub(crate) fn flag(params: &HashMap<String, String>, name: &str) -> bool {
    query_param(params, name).is_some_and(|value| {
        let value = value.trim();
        value.eq_ignore_ascii_case("true") || value == "1"
    })
}

/// A boolean query parameter with a default when absent; a present value
/// that is not a boolean is a validation error, as upstream binding would
/// fail.
pub(crate) fn bool_param_or_default(
    params: &HashMap<String, String>,
    name: &str,
    default: bool,
) -> Result<bool, CompatError> {
    match query_param(params, name).map(str::trim) {
        None | Some("") => Ok(default),
        Some(value) if value.eq_ignore_ascii_case("true") || value == "1" => Ok(true),
        Some(value) if value.eq_ignore_ascii_case("false") || value == "0" => Ok(false),
        Some(_) => Err(CompatError::validation(name, "must be a boolean")),
    }
}

/// Sort direction as sent, before either app's wire enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Direction {
    #[default]
    Default,
    Ascending,
    Descending,
}

impl Direction {
    pub(crate) fn to_radarr(self) -> RadarrSortDirection {
        match self {
            Self::Default => RadarrSortDirection::Default,
            Self::Ascending => RadarrSortDirection::Ascending,
            Self::Descending => RadarrSortDirection::Descending,
        }
    }

    pub(crate) fn to_sonarr(self) -> SonarrSortDirection {
        match self {
            Self::Default => SonarrSortDirection::Default,
            Self::Ascending => SonarrSortDirection::Ascending,
            Self::Descending => SonarrSortDirection::Descending,
        }
    }
}

/// The largest `pageSize` a dashboard paging read accepts. The native
/// history and audit listings cap at the same 500 and reject larger
/// values (docs/14 section D); Homarr and Homepage pages sit far below
/// it, and the pinned upstream documents state no bound, so this is
/// Unseenarr's own aligning with its native listings.
pub(crate) const MAX_PAGE_SIZE: i32 = 500;

/// `page`/`pageSize`/`sortKey`/`sortDirection` as the *arr paging
/// endpoints read them (defaults page 1, size 10 and at most
/// [`MAX_PAGE_SIZE`]; the direction `default` when the caller sends
/// none).
pub(crate) struct Paging {
    pub page: i32,
    pub page_size: i32,
    pub sort_key: String,
    pub direction: Direction,
}

fn positive_int(
    params: &HashMap<String, String>,
    name: &str,
    default: i32,
) -> Result<i32, CompatError> {
    match query_param(params, name).map(str::trim) {
        None | Some("") => Ok(default),
        Some(raw) => raw
            .parse::<i32>()
            .ok()
            .filter(|value| *value >= 1)
            .ok_or_else(|| CompatError::validation(name, "must be a positive integer")),
    }
}

pub(crate) fn paging(params: &HashMap<String, String>) -> Result<Paging, CompatError> {
    let direction = match query_param(params, "sortDirection")
        .map(str::trim)
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "" | "default" => Direction::Default,
        "ascending" | "asc" => Direction::Ascending,
        "descending" | "desc" => Direction::Descending,
        _ => {
            return Err(CompatError::validation(
                "sortDirection",
                "must be ascending or descending",
            ));
        }
    };
    let page_size = positive_int(params, "pageSize", 10)?;
    if page_size > MAX_PAGE_SIZE {
        return Err(CompatError::validation("pageSize", "must be 1 to 500"));
    }
    Ok(Paging {
        page: positive_int(params, "page", 1)?,
        page_size,
        sort_key: query_param(params, "sortKey")
            .unwrap_or_default()
            .trim()
            .to_owned(),
        direction,
    })
}

/// The slice of `records` one page holds (already sorted by the caller).
pub(crate) fn page_slice<T>(records: &[T], page: i32, page_size: i32) -> &[T] {
    let start = ((page - 1).saturating_mul(page_size).max(0) as usize).min(records.len());
    let end = (start + page_size.max(0) as usize).min(records.len());
    &records[start..end]
}

/// An integer list query value (`1,2,3`); empty or absent is no list.
/// Repeated parameters collapse in the query map, so the comma form is
/// the one dashboard clients use.
pub(crate) fn int_list(
    params: &HashMap<String, String>,
    name: &str,
) -> Result<Vec<i32>, CompatError> {
    let Some(raw) = query_param(params, name) else {
        return Ok(Vec::new());
    };
    let mut values = Vec::new();
    for part in raw.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        values.push(
            part.parse::<i32>()
                .map_err(|_| CompatError::validation(name, "must be a list of integers"))?,
        );
    }
    Ok(values)
}

/// The date part of a stored or sent date value (`2026-09-15` or the
/// first ten characters of a date-time).
pub(crate) fn date_of(text: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(text.trim().get(..10)?, "%Y-%m-%d").ok()
}

/// A stored or sent date/date-time as an instant. A bare date is midnight
/// UTC that day. Returns `None` for text that is neither.
pub(crate) fn parse_instant(text: &str) -> Option<DateTime<Utc>> {
    let text = text.trim();
    if text.len() == 10 {
        return date_of(text)?
            .and_hms_opt(0, 0, 0)
            .map(|time| time.and_utc());
    }
    if let Ok(parsed) = DateTime::parse_from_rfc3339(text) {
        return Some(parsed.with_timezone(&Utc));
    }
    for format in [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%d %H:%M:%S%.f",
    ] {
        if let Ok(parsed) = NaiveDateTime::parse_from_str(text, format) {
            return Some(parsed.and_utc());
        }
    }
    date_of(text)?
        .and_hms_opt(0, 0, 0)
        .map(|time| time.and_utc())
}

/// The `start`/`end` window of `GET /calendar`: upstream defaults to
/// today and today plus two days when a bound is absent.
pub(crate) struct Window {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
}

pub(crate) fn window(params: &HashMap<String, String>) -> Result<Window, CompatError> {
    let today = Utc::now().date_naive();
    let start = bound(params, "start")?
        .unwrap_or_else(|| today.and_hms_opt(0, 0, 0).expect("midnight").and_utc());
    let end = bound(params, "end")?.unwrap_or_else(|| {
        (today + chrono::Days::new(2))
            .and_hms_opt(0, 0, 0)
            .expect("midnight")
            .and_utc()
    });
    Ok(Window { start, end })
}

fn bound(
    params: &HashMap<String, String>,
    name: &str,
) -> Result<Option<DateTime<Utc>>, CompatError> {
    match query_param(params, name).map(str::trim) {
        None | Some("") => Ok(None),
        Some(raw) => parse_instant(raw)
            .map(Some)
            .ok_or_else(|| CompatError::validation(name, "must be an ISO 8601 date or date-time")),
    }
}

/// The feed window [`today - pastDays`, `today + futureDays`] as dates,
/// with the day counts clamped so a huge value cannot overflow the
/// calendar arithmetic.
pub(crate) fn feed_window(
    params: &HashMap<String, String>,
) -> Result<(NaiveDate, NaiveDate), CompatError> {
    let past = feed_days(params, "pastDays", 7)?;
    let future = feed_days(params, "futureDays", 28)?;
    let today = Utc::now().date_naive();
    let days = |value: i32| chrono::Days::new(u64::try_from(value.min(3_650)).unwrap_or(0));
    Ok((today - days(past), today + days(future)))
}

/// Days-before/after-today feed bounds (`pastDays`/`futureDays` of the
/// ICS feeds), each defaulting as upstream.
pub(crate) fn feed_days(
    params: &HashMap<String, String>,
    name: &str,
    default: i32,
) -> Result<i32, CompatError> {
    match query_param(params, name).map(str::trim) {
        None | Some("") => Ok(default),
        Some(raw) => raw
            .parse::<i32>()
            .ok()
            .filter(|value| *value >= 0)
            .ok_or_else(|| CompatError::validation(name, "must be a non-negative integer")),
    }
}

/// A comma-separated tag label list (`tags=a,b`) resolved to tag ids.
/// A label Unseenarr does not know resolves to nothing, so a filter with
/// only unknown labels matches nothing.
pub(crate) async fn tag_ids(
    state: &crate::AppState,
    params: &HashMap<String, String>,
) -> Result<Vec<i32>, CompatError> {
    let Some(raw) = query_param(params, "tags") else {
        return Ok(Vec::new());
    };
    let labels: Vec<&str> = raw
        .split(',')
        .map(str::trim)
        .filter(|label| !label.is_empty())
        .collect();
    if labels.is_empty() {
        return Ok(Vec::new());
    }
    let tags = db::tags::list(&state.db).await.map_err(|error| {
        tracing::error!(%error, "dashboard compat tags");
        CompatError::internal()
    })?;
    Ok(tags
        .into_iter()
        .filter(|tag| {
            labels
                .iter()
                .any(|label| tag.label.eq_ignore_ascii_case(label))
        })
        .map(|tag| tag.id)
        .collect())
}

// ------------------------------------------------------------ ICS feeds

/// One calendar event of an ICS feed.
pub(crate) struct IcsEvent {
    pub uid: String,
    /// `CONFIRMED` or `TENTATIVE`.
    pub status: &'static str,
    pub start: IcsDate,
    pub end: Option<IcsDate>,
    pub summary: String,
    pub description: Option<String>,
}

#[derive(Clone, Copy)]
pub(crate) enum IcsDate {
    Date(NaiveDate),
    DateTime(DateTime<Utc>),
}

impl IcsDate {
    fn render(&self) -> String {
        match self {
            Self::Date(date) => format!("DTSTART;VALUE=DATE:{}", date.format("%Y%m%d")),
            Self::DateTime(time) => format!("DTSTART:{}", time.format("%Y%m%dT%H%M%SZ")),
        }
    }

    fn render_end(&self) -> String {
        self.render().replacen("DTSTART", "DTEND", 1)
    }
}

fn ics_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            ';' => out.push_str("\\;"),
            ',' => out.push_str("\\,"),
            '\n' => out.push_str("\\n"),
            '\r' => {}
            other => out.push(other),
        }
    }
    out
}

/// Folds one logical line to at most 75 octets per physical line
/// (continuations start with a space), as RFC 5545 asks.
fn ics_fold(line: &str) -> String {
    let mut out = String::new();
    let mut rest = line;
    let mut budget = 75;
    loop {
        if rest.len() <= budget {
            out.push_str(rest);
            break;
        }
        let mut split = budget;
        while !rest.is_char_boundary(split) {
            split -= 1;
        }
        out.push_str(&rest[..split]);
        out.push_str("\r\n ");
        rest = &rest[split..];
        budget = 74;
    }
    out
}

/// A whole `VCALENDAR` document with CRLF lines.
pub(crate) fn ics_calendar(
    name: &str,
    product: &str,
    stamp: DateTime<Utc>,
    events: &[IcsEvent],
) -> String {
    let mut lines = vec![
        "BEGIN:VCALENDAR".to_owned(),
        "VERSION:2.0".to_owned(),
        format!("PRODID:{product}"),
        format!("NAME:{}", ics_escape(name)),
        format!("X-WR-CALNAME:{}", ics_escape(name)),
    ];
    for event in events {
        lines.push("BEGIN:VEVENT".to_owned());
        lines.push(format!("UID:{}", event.uid));
        lines.push(format!("DTSTAMP:{}", stamp.format("%Y%m%dT%H%M%SZ")));
        lines.push(event.start.render());
        if let Some(end) = &event.end {
            lines.push(end.render_end());
        }
        lines.push(format!("STATUS:{}", event.status));
        lines.push(format!("SUMMARY:{}", ics_escape(&event.summary)));
        if let Some(description) = &event.description
            && !description.is_empty()
        {
            lines.push(format!("DESCRIPTION:{}", ics_escape(description)));
        }
        lines.push("END:VEVENT".to_owned());
    }
    lines.push("END:VCALENDAR".to_owned());
    lines
        .iter()
        .map(|line| ics_fold(line))
        .collect::<Vec<_>>()
        .join("\r\n")
        + "\r\n"
}

/// A `200 text/calendar` response carrying one ICS document.
pub(crate) fn ics_response(
    name: &str,
    product: &str,
    events: Vec<IcsEvent>,
) -> Result<axum::response::Response, axum::http::Error> {
    let body = ics_calendar(name, product, Utc::now(), &events);
    axum::response::Response::builder()
        .status(axum::http::StatusCode::OK)
        .header(axum::http::header::CONTENT_TYPE, "text/calendar")
        .body(axum::body::Body::from(body))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    #[test]
    fn instants_parse_dates_and_date_times() {
        let date = NaiveDate::from_ymd_opt(2026, 9, 15).unwrap();
        assert_eq!(parse_instant("2026-09-15").unwrap().date_naive(), date);
        assert_eq!(
            parse_instant("2026-09-15T10:30:00Z")
                .unwrap()
                .format("%H:%M:%S")
                .to_string(),
            "10:30:00"
        );
        assert!(parse_instant("2026-09-15T10:30:00+02:00").is_some());
        assert_eq!(parse_instant("nope"), None);
        assert_eq!(date_of("2026-09-15T10:00:00Z"), Some(date));
    }

    #[test]
    fn window_defaults_and_bounds() {
        let today = Utc::now().date_naive();
        let windowed = window(&params(&[])).unwrap();
        assert_eq!(windowed.start.date_naive(), today);
        assert_eq!(windowed.end.date_naive(), today + chrono::Days::new(2));
        let windowed = window(&params(&[
            ("start", "2026-01-01"),
            ("end", "2026-01-31T00:00:00Z"),
        ]))
        .unwrap();
        assert_eq!(windowed.start.date_naive().to_string(), "2026-01-01");
        assert_eq!(windowed.end.date_naive().to_string(), "2026-01-31");
        assert!(window(&params(&[("start", "soon")])).is_err());
    }

    #[test]
    fn paging_and_lists_parse() {
        let parsed = paging(&params(&[])).unwrap();
        assert_eq!((parsed.page, parsed.page_size), (1, 10));
        assert_eq!(parsed.direction, Direction::Default);
        assert_eq!(parsed.direction.to_radarr(), RadarrSortDirection::Default);
        assert_eq!(parsed.direction.to_sonarr(), SonarrSortDirection::Default);
        let parsed = paging(&params(&[("page", "2"), ("pageSize", "0")]));
        assert!(parsed.is_err());
        assert_eq!(
            paging(&params(&[("pageSize", "500")])).unwrap().page_size,
            MAX_PAGE_SIZE
        );
        let oversized = paging(&params(&[("pageSize", "501")]));
        assert!(oversized.is_err());
        assert!(paging(&params(&[("pageSize", "2147483647")])).is_err());
        assert_eq!(
            int_list(&params(&[("eventType", "1, 3")]), "eventType").unwrap(),
            vec![1, 3]
        );
        assert!(int_list(&params(&[("eventType", "x")]), "eventType").is_err());
        assert!(flag(&params(&[("unmonitored", "true")]), "unmonitored"));
        assert!(!flag(&params(&[("unmonitored", "yes")]), "unmonitored"));
        assert!(
            !bool_param_or_default(&params(&[("monitored", "false")]), "monitored", true).unwrap()
        );
    }

    #[test]
    fn ics_escapes_folds_and_renders() {
        assert_eq!(ics_escape("a,b;c\\d\ne"), "a\\,b\\;c\\\\d\\ne");
        let long = "x".repeat(200);
        let folded = ics_fold(&long);
        for line in folded.split("\r\n") {
            assert!(line.len() <= 75, "{}", line.len());
        }
        let stamp = parse_instant("2026-09-15T00:00:00Z").unwrap();
        let text = ics_calendar(
            "Radarr Movies Calendar",
            "-//Unseenarr//Radarr//EN",
            stamp,
            &[IcsEvent {
                uid: "Unseenarr_movie_7_digital".to_owned(),
                status: "CONFIRMED",
                start: IcsDate::Date(NaiveDate::from_ymd_opt(2026, 9, 20).unwrap()),
                end: None,
                summary: "The Matrix (Digital Release)".to_owned(),
                description: Some("A hacker, with commas".to_owned()),
            }],
        );
        assert!(text.contains("BEGIN:VCALENDAR"));
        assert!(text.contains("DTSTART;VALUE=DATE:20260920"));
        assert!(text.contains("SUMMARY:The Matrix (Digital Release)"));
        assert!(text.contains("DESCRIPTION:A hacker\\, with commas"));
        assert!(text.ends_with("END:VCALENDAR\r\n"));
    }
}
