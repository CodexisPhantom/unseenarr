//! Date parsing and formatting filters.
//!
//! Prowlarr's Cardigann engine parses `dateparse` and `timeparse` layouts
//! with Go reference-time tokens translated to .NET patterns. Real definitions
//! also use .NET layout strings directly. This module accepts both forms and
//! keeps the offset the definition states instead of converting to the host
//! local zone.

use std::sync::LazyLock;

use chrono::format::{Fixed, Item, Numeric, Pad, Parsed};
use chrono::{DateTime, Datelike, Duration, FixedOffset, NaiveDate, NaiveTime, TimeZone, Weekday};
use regex::Regex;

/// The format emitted by `dateparse`, `timeparse`, `timeago`, `reltime` and
/// `fuzzytime`.
///
/// It is Prowlarr's RFC 1123 layout with the full numeric offset. Prowlarr's
/// `z` specifier drops the offset minutes and converts to the host zone.
pub const DATE_OUTPUT_FORMAT: &str = "%a, %d %b %Y %H:%M:%S %:z";

/// Formats a date for a release field.
#[must_use]
pub fn format_filter_date(date: DateTime<FixedOffset>) -> String {
    date.format(DATE_OUTPUT_FORMAT).to_string()
}

/// Parses a date with a definition layout.
///
/// Returns `None` when the input does not match the layout. Missing date parts
/// come from `now` and a missing offset comes from `now`'s offset.
pub(super) fn parse_datetime_with_layout(
    input: &str,
    layout: &str,
    now: DateTime<FixedOffset>,
) -> Option<DateTime<FixedOffset>> {
    let input = input.trim();
    if input.is_empty() || layout.is_empty() {
        return None;
    }
    let tokens = tokenize_layout(layout);
    if tokens.is_empty() {
        return None;
    }
    let mut parsed = Parsed::new();
    let mut remaining = input;

    for token in &tokens {
        match token {
            Token::Item(item) => {
                let item = match item {
                    Item::OwnedLiteral(text) => Item::Literal(text),
                    other => other.clone(),
                };
                let next = chrono::format::parse_and_remainder(
                    &mut parsed,
                    remaining,
                    std::iter::once(item),
                )
                .ok()?;
                remaining = next;
            }
            Token::TimezoneName => {
                let letters = remaining
                    .bytes()
                    .take_while(u8::is_ascii_alphabetic)
                    .count();
                let abbreviation = &remaining[..letters];
                let is_zulu = letters == 1 && abbreviation.eq_ignore_ascii_case("Z");
                if !is_zulu && !(2..=5).contains(&letters) {
                    return None;
                }
                let offset = timezone_abbreviation_offset(abbreviation)?;
                parsed.set_offset(i64::from(offset)).ok()?;
                remaining = &remaining[letters..];
            }
            Token::OffsetHours { allow_zulu } => {
                let (consumed, seconds) = parse_offset_hours(remaining, *allow_zulu)?;
                parsed.set_offset(i64::from(seconds)).ok()?;
                remaining = &remaining[consumed..];
            }
            Token::Fraction {
                digits,
                exact,
                leading_dot,
            } => {
                let (consumed, nanoseconds) =
                    parse_fraction(remaining, *digits, *exact, *leading_dot)?;
                parsed.set_nanosecond(nanoseconds).ok()?;
                remaining = &remaining[consumed..];
            }
        }
    }

    if !remaining.is_empty() {
        return None;
    }
    resolve_parsed(parsed, now)
}

/// Parses a value the way Prowlarr's `DateTimeUtil.FromUnknown` does.
///
/// The input may be an RFC date, a Unix timestamp, a relative time, a
/// `today`/`yesterday`/`tomorrow`/weekday expression or a fuzzy date.
pub fn parse_unknown_date(
    input: &str,
    now: DateTime<FixedOffset>,
) -> Option<DateTime<FixedOffset>> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Ok(date) = DateTime::parse_from_str(trimmed, DATE_OUTPUT_FORMAT) {
        return Some(date);
    }
    if let Some(date) = parse_datetime_with_layout(trimmed, "ddd, dd MMM yyyy HH:mm:ss z", now) {
        return Some(date);
    }
    if let Some(date) = parse_datetime_with_layout(trimmed, "ddd, dd MMM yyyy HH:mm:ss zzz", now) {
        return Some(date);
    }
    if let Ok(date) = DateTime::parse_from_rfc2822(trimmed) {
        return Some(date);
    }
    if let Ok(date) = DateTime::parse_from_rfc3339(trimmed) {
        return Some(date);
    }

    if trimmed.bytes().all(|byte| byte.is_ascii_digit())
        && let Ok(seconds) = trimmed.parse::<i64>()
        && let Some(utc) = DateTime::from_timestamp(seconds, 0)
        && (1..=9999).contains(&utc.year())
    {
        return Some(utc.with_timezone(now.offset()));
    }

    if trimmed.to_lowercase().contains("now") {
        return Some(now);
    }

    if has_ago_word(trimmed) {
        return from_time_ago(trimmed, now).ok();
    }

    if let Some(outcome) = parse_today_like(trimmed, now) {
        return outcome.ok();
    }

    if let Some(outcome) = parse_weekday_at(trimmed, now) {
        return outcome.ok();
    }

    let with_year = add_missing_year(trimmed, now);
    parse_fuzzy(&with_year, now)
}

/// Converts a relative time such as `2 hours ago` or `1 year 30 weeks`.
pub(super) fn from_time_ago(
    input: &str,
    now: DateTime<FixedOffset>,
) -> Result<DateTime<FixedOffset>, String> {
    let lower = input.to_lowercase();
    if lower.contains("now") {
        return Ok(now);
    }

    let cleaned = lower.replace(',', "").replace("ago", "").replace("and", "");
    let Some(regex) = TIME_AGO.as_ref() else {
        return Err("timeago parser is unavailable".to_owned());
    };

    let mut total_seconds = 0.0_f64;
    for captures in regex.captures_iter(&cleaned) {
        let value_text = captures.get(1).map_or("", |matched| matched.as_str());
        let value: f64 = value_text
            .parse()
            .map_err(|_| format!("invalid timeago value `{value_text}`"))?;
        let unit = captures.get(2).map_or("", |matched| matched.as_str());
        let multiplier = if unit.contains("sec") || unit == "s" {
            1.0
        } else if unit.contains("min") || unit == "m" {
            60.0
        } else if unit.contains("hour") || unit.contains("hr") || unit == "h" {
            3_600.0
        } else if unit.contains("day") || unit == "d" {
            86_400.0
        } else if unit.contains("week") || unit.contains("wk") || unit == "w" {
            7.0 * 86_400.0
        } else if unit.contains("month") || unit == "mo" {
            30.0 * 86_400.0
        } else if unit.contains("year") || unit == "y" {
            365.0 * 86_400.0
        } else {
            return Err(format!("unknown timeago unit `{unit}`"));
        };
        total_seconds += value * multiplier;
    }

    if !total_seconds.is_finite() || total_seconds < 0.0 {
        return Err("invalid timeago duration".to_owned());
    }
    let whole_seconds = total_seconds.trunc();
    if whole_seconds > (i64::MAX / 1_000) as f64 {
        return Err("timeago duration is too large".to_owned());
    }
    #[expect(clippy::cast_possible_truncation)]
    let seconds = whole_seconds as i64;
    #[expect(clippy::cast_possible_truncation)]
    let nanoseconds = ((total_seconds - whole_seconds) * 1_000_000_000.0).round() as i64;
    let duration = Duration::try_seconds(seconds)
        .and_then(|duration| duration.checked_add(&Duration::nanoseconds(nanoseconds)))
        .ok_or_else(|| "timeago duration is too large".to_owned())?;
    now.checked_sub_signed(duration)
        .ok_or_else(|| "timeago duration is out of range".to_owned())
}

fn resolve_parsed(mut parsed: Parsed, now: DateTime<FixedOffset>) -> Option<DateTime<FixedOffset>> {
    let offset = match parsed.offset() {
        Some(seconds) => FixedOffset::east_opt(seconds)?,
        None => *now.offset(),
    };
    let reference = now.with_timezone(&offset).naive_local();
    let reference_date = reference.date();
    let has_date = parsed.year().is_some()
        || parsed.year_div_100().is_some()
        || parsed.year_mod_100().is_some()
        || parsed.month().is_some()
        || parsed.day().is_some()
        || parsed.ordinal().is_some()
        || parsed.isoweek().is_some()
        || parsed.week_from_sun().is_some()
        || parsed.week_from_mon().is_some()
        || parsed.weekday().is_some()
        || parsed.quarter().is_some();

    if !has_date {
        parsed.set_year(i64::from(reference_date.year())).ok()?;
        parsed.set_month(i64::from(reference_date.month())).ok()?;
        parsed.set_day(i64::from(reference_date.day())).ok()?;
    } else {
        if parsed.year().is_none()
            && parsed.year_div_100().is_none()
            && parsed.year_mod_100().is_none()
        {
            parsed.set_year(i64::from(reference_date.year())).ok()?;
        }
        let has_week_date = parsed.ordinal().is_some()
            || parsed.isoweek().is_some()
            || parsed.week_from_sun().is_some()
            || parsed.week_from_mon().is_some();
        if parsed.month().is_none() && !has_week_date && parsed.day().is_some() {
            parsed.set_month(i64::from(reference_date.month())).ok()?;
        }
        if parsed.day().is_none() && !has_week_date {
            parsed.set_day(1).ok()?;
        }
    }

    let mut time_result = parsed.to_naive_time();
    if time_result.is_err() && parsed.hour_div_12().is_none() && parsed.hour_mod_12().is_some() {
        parsed.set_ampm(false).ok()?;
        time_result = parsed.to_naive_time();
    }
    let time = match time_result {
        Ok(time) => time,
        Err(_) => {
            if parsed.hour_div_12().is_none() && parsed.hour_mod_12().is_none() {
                parsed.set_hour(0).ok()?;
                parsed.set_minute(0).ok()?;
                parsed.set_second(0).ok()?;
                parsed.to_naive_time().ok()?
            } else if parsed.minute().is_none() {
                parsed.set_minute(0).ok()?;
                parsed.to_naive_time().ok()?
            } else {
                return None;
            }
        }
    };

    let date = parsed.to_naive_date().ok()?;
    let naive = date.and_time(time);
    offset.from_local_datetime(&naive).single()
}

#[derive(Debug, Clone)]
enum Token {
    Item(Item<'static>),
    TimezoneName,
    OffsetHours {
        allow_zulu: bool,
    },
    Fraction {
        digits: usize,
        exact: bool,
        leading_dot: bool,
    },
}

fn tokenize_layout(layout: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut literal = String::new();
    let mut index = 0;

    while index < layout.len() {
        let rest = &layout[index..];
        if rest.starts_with('\'') || rest.starts_with('"') {
            let quote = rest.as_bytes()[0] as char;
            if let Some(end) = rest[1..].find(quote) {
                literal.push_str(&rest[1..1 + end]);
                index += 1 + end + 1;
                continue;
            }
        }
        if let Some(after_slash) = rest.strip_prefix('\\')
            && let Some(character) = after_slash.chars().next()
        {
            literal.push(character);
            index += 1 + character.len_utf8();
            continue;
        }
        if let Some((consumed, token)) = match_fraction(rest) {
            flush_literal(&mut tokens, &mut literal);
            tokens.push(token);
            index += consumed;
            continue;
        }
        if let Some((consumed, token)) = match_token(rest) {
            flush_literal(&mut tokens, &mut literal);
            tokens.push(token);
            index += consumed;
            continue;
        }
        if let Some(character) = rest.chars().next() {
            literal.push(character);
            index += character.len_utf8();
        } else {
            break;
        }
    }
    flush_literal(&mut tokens, &mut literal);
    tokens
}

fn flush_literal(tokens: &mut Vec<Token>, literal: &mut String) {
    if literal.is_empty() {
        return;
    }
    tokens.push(Token::Item(Item::OwnedLiteral(
        std::mem::take(literal).into_boxed_str(),
    )));
}

fn match_fraction(rest: &str) -> Option<(usize, Token)> {
    let bytes = rest.as_bytes();
    if bytes.first() == Some(&b'.') && bytes.len() > 1 {
        let digit = bytes[1];
        if digit == b'0' || digit == b'9' {
            let run = bytes[1..].iter().take_while(|byte| **byte == digit).count();
            if bytes.get(run + 1).is_some_and(|byte| byte.is_ascii_digit()) {
                return None;
            }
            return Some((
                run + 1,
                Token::Fraction {
                    digits: run,
                    exact: digit == b'0',
                    leading_dot: true,
                },
            ));
        }
    }
    if matches!(bytes.first(), Some(b'f' | b'F')) {
        let marker = bytes[0];
        let run = bytes.iter().take_while(|byte| **byte == marker).count();
        if run <= 9 {
            return Some((
                run,
                Token::Fraction {
                    digits: run,
                    exact: marker == b'f',
                    leading_dot: false,
                },
            ));
        }
    }
    None
}

fn match_token(rest: &str) -> Option<(usize, Token)> {
    let direct: &[(&str, Token)] = &[
        ("January", Token::Item(Item::Fixed(Fixed::LongMonthName))),
        ("Jan", Token::Item(Item::Fixed(Fixed::ShortMonthName))),
        ("Monday", Token::Item(Item::Fixed(Fixed::LongWeekdayName))),
        ("Mon", Token::Item(Item::Fixed(Fixed::ShortWeekdayName))),
        ("MST", Token::TimezoneName),
        ("PM", Token::Item(Item::Fixed(Fixed::UpperAmPm))),
        ("pm", Token::Item(Item::Fixed(Fixed::LowerAmPm))),
        ("tt", Token::Item(Item::Fixed(Fixed::UpperAmPm))),
        ("zzz", Token::Item(Item::Fixed(Fixed::TimezoneOffset))),
        ("zz", Token::OffsetHours { allow_zulu: false }),
        ("z", Token::OffsetHours { allow_zulu: false }),
        ("yyyy", Token::Item(Item::Numeric(Numeric::Year, Pad::Zero))),
        (
            "yy",
            Token::Item(Item::Numeric(Numeric::YearMod100, Pad::Zero)),
        ),
        ("MMMM", Token::Item(Item::Fixed(Fixed::LongMonthName))),
        ("MMM", Token::Item(Item::Fixed(Fixed::ShortMonthName))),
        ("MM", Token::Item(Item::Numeric(Numeric::Month, Pad::Zero))),
        ("M", Token::Item(Item::Numeric(Numeric::Month, Pad::None))),
        ("dddd", Token::Item(Item::Fixed(Fixed::LongWeekdayName))),
        ("ddd", Token::Item(Item::Fixed(Fixed::ShortWeekdayName))),
        ("dd", Token::Item(Item::Numeric(Numeric::Day, Pad::Zero))),
        ("d", Token::Item(Item::Numeric(Numeric::Day, Pad::None))),
        ("HH", Token::Item(Item::Numeric(Numeric::Hour, Pad::Zero))),
        ("H", Token::Item(Item::Numeric(Numeric::Hour, Pad::None))),
        ("hh", Token::Item(Item::Numeric(Numeric::Hour12, Pad::Zero))),
        ("h", Token::Item(Item::Numeric(Numeric::Hour12, Pad::None))),
        ("mm", Token::Item(Item::Numeric(Numeric::Minute, Pad::Zero))),
        ("m", Token::Item(Item::Numeric(Numeric::Minute, Pad::None))),
        ("ss", Token::Item(Item::Numeric(Numeric::Second, Pad::Zero))),
        ("s", Token::Item(Item::Numeric(Numeric::Second, Pad::None))),
        ("-07:00", Token::Item(Item::Fixed(Fixed::TimezoneOffset))),
        ("-0700", Token::Item(Item::Fixed(Fixed::TimezoneOffset))),
        ("-07", Token::OffsetHours { allow_zulu: false }),
        ("Z07:00", Token::Item(Item::Fixed(Fixed::TimezoneOffsetZ))),
        ("Z0700", Token::Item(Item::Fixed(Fixed::TimezoneOffsetZ))),
        ("Z07", Token::OffsetHours { allow_zulu: true }),
        ("Z", Token::Item(Item::Fixed(Fixed::TimezoneOffsetZ))),
        ("2006", Token::Item(Item::Numeric(Numeric::Year, Pad::Zero))),
        (
            "06",
            Token::Item(Item::Numeric(Numeric::YearMod100, Pad::Zero)),
        ),
        ("01", Token::Item(Item::Numeric(Numeric::Month, Pad::Zero))),
        ("02", Token::Item(Item::Numeric(Numeric::Day, Pad::Zero))),
        ("15", Token::Item(Item::Numeric(Numeric::Hour, Pad::Zero))),
        ("04", Token::Item(Item::Numeric(Numeric::Minute, Pad::Zero))),
        ("05", Token::Item(Item::Numeric(Numeric::Second, Pad::Zero))),
        ("03", Token::Item(Item::Numeric(Numeric::Hour12, Pad::Zero))),
        ("1", Token::Item(Item::Numeric(Numeric::Month, Pad::None))),
        ("2", Token::Item(Item::Numeric(Numeric::Day, Pad::None))),
        ("3", Token::Item(Item::Numeric(Numeric::Hour12, Pad::None))),
        ("4", Token::Item(Item::Numeric(Numeric::Minute, Pad::None))),
        ("5", Token::Item(Item::Numeric(Numeric::Second, Pad::None))),
    ];

    for (text, token) in direct {
        if rest.starts_with(text) {
            return Some((text.len(), token.clone()));
        }
    }
    None
}

fn parse_offset_hours(rest: &str, allow_zulu: bool) -> Option<(usize, i32)> {
    if allow_zulu && matches!(rest.as_bytes().first(), Some(b'Z' | b'z')) {
        return Some((1, 0));
    }
    let sign = match rest.as_bytes().first() {
        Some(b'+') => 1,
        Some(b'-') => -1,
        _ => return None,
    };
    let after = &rest[1..];
    let digits = after
        .bytes()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    if digits == 0 || digits > 2 {
        return None;
    }
    let hours: i32 = after[..digits].parse().ok()?;
    if hours > 23 {
        return None;
    }
    Some((1 + digits, sign * hours * 3_600))
}

fn parse_fraction(
    rest: &str,
    digits: usize,
    exact: bool,
    leading_dot: bool,
) -> Option<(usize, i64)> {
    let after_dot = if leading_dot {
        if !rest.starts_with('.') {
            return None;
        }
        1
    } else {
        0
    };
    let bytes = rest.as_bytes();
    let mut count = 0;
    while after_dot + count < bytes.len()
        && bytes[after_dot + count].is_ascii_digit()
        && count < digits
    {
        count += 1;
    }
    if exact && count == 0 {
        return None;
    }
    if count > 9 {
        return None;
    }
    let mut value: i64 = 0;
    if count > 0 {
        value = rest[after_dot..after_dot + count].parse().ok()?;
    }
    for _ in count..9 {
        value *= 10;
    }
    Some((after_dot + count, value))
}

fn timezone_abbreviation_offset(abbreviation: &str) -> Option<i32> {
    const HOUR: i32 = 3_600;
    let upper = abbreviation.to_ascii_uppercase();
    match upper.as_str() {
        "UTC" | "GMT" | "UT" | "Z" | "WET" => Some(0),
        "CST" | "MDT" => Some(-6 * HOUR),
        "EST" => Some(-5 * HOUR),
        "MST" | "PDT" => Some(-7 * HOUR),
        "PST" => Some(-8 * HOUR),
        "EDT" | "CDT" | "AST" => Some(-4 * HOUR),
        "AKST" => Some(-9 * HOUR),
        "AKDT" => Some(-8 * HOUR),
        "HST" => Some(-10 * HOUR),
        "NST" => Some(-3 * HOUR - 30 * 60),
        "NDT" => Some(-2 * HOUR - 30 * 60),
        "BST" | "WEST" | "CET" => Some(HOUR),
        "CEST" | "EET" | "SAST" => Some(2 * HOUR),
        "EEST" | "MSK" | "EAT" => Some(3 * HOUR),
        "IST" => Some(5 * HOUR + 30 * 60),
        "SGT" | "HKT" | "AWST" => Some(8 * HOUR),
        "JST" | "KST" => Some(9 * HOUR),
        "ACST" => Some(9 * HOUR + 30 * 60),
        "ACDT" => Some(10 * HOUR + 30 * 60),
        "AEST" => Some(10 * HOUR),
        "AEDT" => Some(11 * HOUR),
        "NZST" => Some(12 * HOUR),
        "NZDT" => Some(13 * HOUR),
        _ => None,
    }
}

static TIME_AGO: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"\s*?([\d.]+)\s*?([^\d\s.]+)\s*?").ok());

const MONTHS: &str = "(?:jan(?:uary)?|feb(?:ruary)?|mar(?:ch)?|apr(?:il)?|may|jun(?:e)?|jul(?:y)?|aug(?:ust)?|sep(?:t(?:ember)?)?|oct(?:ober)?|nov(?:ember)?|dec(?:ember)?)";

fn build_pattern(template: &str) -> Option<Regex> {
    Regex::new(&template.replace("{months}", MONTHS)).ok()
}

static YEAR_FIRST: LazyLock<Option<Regex>> = LazyLock::new(|| {
    build_pattern(
        r"(?P<year>\d{4})\s*[-/.]\s*(?P<month>\d{1,2})\s*[-/.]\s*(?P<day>\d{1,2})(?:[^\d]|$)",
    )
});
static NUMERIC_MIDDLE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    build_pattern(
        r"(?P<first>\d{1,2})\s*(?P<sep1>[./\-\\])\s*(?P<second>\d{1,2})\s*(?P<sep2>[./\-\\])\s*(?P<year>\d{4}|\d{2})(?:[^\d]|$)",
    )
});
static MONTH_DAY_YEAR: LazyLock<Option<Regex>> = LazyLock::new(|| {
    build_pattern(
        r"(?i)(?:^|[^\d\w])(?P<month>{months})\.?\s+(?P<day>\d{1,2})(?:st|nd|rd|th)?,?\s+(?P<year>\d{4})(?:[^\d\w]|$)",
    )
});
static DAY_MONTH_YEAR: LazyLock<Option<Regex>> = LazyLock::new(|| {
    build_pattern(
        r"(?i)(?:^|[^\d\w:])(?P<day>\d{1,2})(?:st|nd|rd|th)?[\s-]+(?P<month>{months})\.?[\s,-]*(?P<year>\d{4}|\d{2})(?:[^\d\w]|$)",
    )
});
static YEAR_MONTH_DAY: LazyLock<Option<Regex>> = LazyLock::new(|| {
    build_pattern(
        r"(?i)(?:^|[^\d\w])(?P<year>\d{4})\s+(?P<month>{months})\.?\s+(?P<day>\d{1,2})(?:st|nd|rd|th)?(?:[^\d\w]|$)",
    )
});
static MONTH_DAY: LazyLock<Option<Regex>> = LazyLock::new(|| {
    build_pattern(
        r"(?i)(?:^|[^\d\w])(?P<month>{months})\.?\s+(?P<day>\d{1,2})(?:st|nd|rd|th)?(?:[^\d\w]|$)",
    )
});
static DAY_MONTH: LazyLock<Option<Regex>> = LazyLock::new(|| {
    build_pattern(
        r"(?i)(?:^|[^\d\w:])(?P<day>\d{1,2})(?:st|nd|rd|th)?[\s-]+(?P<month>{months})\.?(?:[^\d\w]|$)",
    )
});
static MISSING_YEAR_TWO: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^(\d{1,2}\s+\w{3})\s+(\d{1,2}:\d{1,2}.*)$").ok());
static TIME_WITH_COLON: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:^|[^\d])(?P<hour>\d{1,2})\s*:\s*(?P<minute>\d{2})(?:\s*:\s*(?P<second>\d{2}))?(?:\s*(?P<ampm>am|pm))?(?:\s*(?P<tz>utc|gmt|cst|est|mdt|mst|pdt|pst|edt|cdt|cet|cest|eet|eest|msk|jst|kst|hkt|ist|bst|aest|aedt|nzst|nzdt|[+-]\d{2}:?\d{2}|[+-]\d{2}))?",
    )
    .ok()
});
static TIME_WITH_AMPM: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:^|[^\d])(?P<hour>\d{1,2})\s*(?P<ampm>am|pm)(?:\s*(?P<tz>utc|gmt|cst|est|mdt|mst|pdt|pst|edt|cdt|cet|cest|eet|eest|msk|jst|kst|hkt|ist|bst|aest|aedt|nzst|nzdt|[+-]\d{2}:?\d{2}|[+-]\d{2}))?",
    )
    .ok()
});
static TIMEZONE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:^|[^\d])(?P<tz>utc|gmt|cst|est|mdt|mst|pdt|pst|edt|cdt|cet|cest|eet|eest|msk|jst|kst|hkt|ist|bst|aest|aedt|nzst|nzdt|[+-]\d{2}:?\d{2}|[+-]\d{2})",
    )
    .ok()
});

fn parse_today_like(
    input: &str,
    now: DateTime<FixedOffset>,
) -> Option<Result<DateTime<FixedOffset>, ()>> {
    for (keyword, day_offset) in [("today", 0_i64), ("yesterday", -1), ("tomorrow", 1)] {
        let Some((start, end)) = find_keyword_ci(input, keyword) else {
            continue;
        };
        let bytes = input.as_bytes();
        let mut probe = end;
        let before_probe = probe;
        while probe < bytes.len() && matches!(bytes[probe], b' ' | b'\t' | b',' | b'\r' | b'\n') {
            probe += 1;
        }
        if probe > before_probe
            && let Some(at_end) = keyword_at(input, probe, "at")
        {
            probe = at_end;
            while probe < bytes.len() && bytes[probe].is_ascii_whitespace() {
                probe += 1;
            }
        }
        let remainder = format!("{}{}", &input[..start], &input[probe..]);
        let remainder = remainder
            .trim()
            .trim_matches(|ch: char| ch.is_whitespace() || matches!(ch, ',' | '(' | ')'));
        let Some(time) = parse_time_remainder(remainder, now) else {
            return Some(Err(()));
        };
        return Some(build_relative_day(now, day_offset, time).ok_or(()));
    }
    None
}

fn parse_weekday_at(
    input: &str,
    now: DateTime<FixedOffset>,
) -> Option<Result<DateTime<FixedOffset>, ()>> {
    const WEEKDAYS: [(&str, Weekday); 7] = [
        ("monday", Weekday::Mon),
        ("tuesday", Weekday::Tue),
        ("wednesday", Weekday::Wed),
        ("thursday", Weekday::Thu),
        ("friday", Weekday::Fri),
        ("saturday", Weekday::Sat),
        ("sunday", Weekday::Sun),
    ];
    for (keyword, weekday) in WEEKDAYS {
        let Some((start, end)) = find_keyword_ci(input, keyword) else {
            continue;
        };
        let bytes = input.as_bytes();
        let mut probe = end;
        let before_spaces = probe;
        while probe < bytes.len() && bytes[probe].is_ascii_whitespace() {
            probe += 1;
        }
        if probe == before_spaces {
            continue;
        }
        let Some(at_end) = keyword_at(input, probe, "at") else {
            continue;
        };
        probe = at_end;
        let before_spaces = probe;
        while probe < bytes.len() && bytes[probe].is_ascii_whitespace() {
            probe += 1;
        }
        if probe == before_spaces {
            continue;
        }
        let remainder = format!("{}{}", &input[..start], &input[probe..]);
        let remainder = remainder.trim();
        let Some(time) = parse_time_remainder(remainder, now) else {
            return Some(Err(()));
        };
        let offset = time.offset.unwrap_or(*now.offset());
        let mut date = now.with_timezone(&offset).date_naive();
        for _ in 0..7 {
            if date.weekday() == weekday {
                break;
            }
            match date.checked_sub_days(chrono::Days::new(1)) {
                Some(previous) => date = previous,
                None => return Some(Err(())),
            }
        }
        if date.weekday() != weekday {
            return Some(Err(()));
        }
        return Some(
            offset
                .from_local_datetime(&date.and_time(time.time))
                .single()
                .ok_or(()),
        );
    }
    None
}

struct ParsedTime {
    time: NaiveTime,
    offset: Option<FixedOffset>,
}

fn parse_time_remainder(input: &str, now: DateTime<FixedOffset>) -> Option<ParsedTime> {
    let input = input.trim();
    if input.is_empty() {
        return Some(ParsedTime {
            time: NaiveTime::MIN,
            offset: None,
        });
    }
    const BASE_LAYOUTS: &[&str] = &[
        "H:mm",
        "HH:mm",
        "H:mm:ss",
        "HH:mm:ss",
        "h:mm tt",
        "h:mmtt",
        "hh:mm tt",
        "hh:mmtt",
        "htt",
        "hhtt",
        "h:mm:ss tt",
        "h:mm:sstt",
        "hh:mm:ss tt",
        "hh:mm:sstt",
        "h tt",
        "hh tt",
    ];
    for base in BASE_LAYOUTS {
        for suffix in ["", " zzz", " z", " MST"] {
            let layout = format!("{base}{suffix}");
            let Some(parsed) = parse_datetime_with_layout(input, &layout, now) else {
                continue;
            };
            let time = parsed.naive_local().time();
            let offset = if suffix.is_empty() {
                None
            } else {
                Some(*parsed.offset())
            };
            return Some(ParsedTime { time, offset });
        }
    }
    None
}

fn build_relative_day(
    now: DateTime<FixedOffset>,
    day_offset: i64,
    time: ParsedTime,
) -> Option<DateTime<FixedOffset>> {
    let offset = time.offset.unwrap_or(*now.offset());
    let base = now.with_timezone(&offset).date_naive();
    let target = base.checked_add_signed(Duration::days(day_offset))?;
    offset
        .from_local_datetime(&target.and_time(time.time))
        .single()
}

fn find_keyword_ci(input: &str, keyword: &str) -> Option<(usize, usize)> {
    let key = keyword.as_bytes();
    if key.is_empty() || input.len() < key.len() {
        return None;
    }
    let bytes = input.as_bytes();
    for start in 0..=bytes.len() - key.len() {
        if !bytes[start..start + key.len()].eq_ignore_ascii_case(key) {
            continue;
        }
        let end = start + key.len();
        let start_ok = input[..start]
            .chars()
            .next_back()
            .is_none_or(|ch| !is_word_char(ch));
        let end_ok = input[end..]
            .chars()
            .next()
            .is_none_or(|ch| !is_word_char(ch));
        if start_ok && end_ok {
            return Some((start, end));
        }
    }
    None
}

fn keyword_at(input: &str, offset: usize, keyword: &str) -> Option<usize> {
    let key = keyword.as_bytes();
    let bytes = input.as_bytes();
    if offset + key.len() > bytes.len() {
        return None;
    }
    if !bytes[offset..offset + key.len()].eq_ignore_ascii_case(key) {
        return None;
    }
    let end = offset + key.len();
    let end_ok = input[end..]
        .chars()
        .next()
        .is_none_or(|ch| !is_word_char(ch));
    if end_ok { Some(end) } else { None }
}

fn is_word_char(character: char) -> bool {
    character.is_alphanumeric() || character == '_'
}

fn has_ago_word(input: &str) -> bool {
    let lower = input.to_lowercase();
    for (start, _) in lower.match_indices("ago") {
        let boundary = lower[..start]
            .chars()
            .next_back()
            .is_none_or(|ch| !is_word_char(ch));
        if boundary {
            return true;
        }
    }
    false
}

fn add_missing_year(input: &str, now: DateTime<FixedOffset>) -> String {
    let reference_year = reference_year_for(input, now);
    if let Some((prefix, rest)) = input.split_once(char::is_whitespace) {
        if let Some(enough) = split_two_digit_date(prefix) {
            return format!("{}-{enough} {rest}", reference_year);
        }
    } else if let Some(enough) = split_two_digit_date(input) {
        return format!("{}-{enough}", reference_year);
    }

    if let Some(regex) = MISSING_YEAR_TWO.as_ref()
        && let Some(captures) = regex.captures(input)
        && let (Some(date), Some(time)) = (captures.get(1), captures.get(2))
    {
        return format!("{} {} {}", date.as_str(), reference_year, time.as_str());
    }
    input.to_owned()
}

fn reference_year_for(input: &str, now: DateTime<FixedOffset>) -> i32 {
    let offset = find_time_in(input)
        .and_then(|parsed| parsed.offset)
        .or_else(|| trailing_timezone(input))
        .unwrap_or(*now.offset());
    now.with_timezone(&offset).year()
}

fn trailing_timezone(input: &str) -> Option<FixedOffset> {
    let trimmed = input.trim();
    if let Some(offset) = parse_trailing_timezone(trimmed) {
        return Some(offset);
    }
    let regex = TIMEZONE.as_ref()?;
    for captures in regex.captures_iter(trimmed) {
        let Some(zone) = captures.name("tz") else {
            continue;
        };
        if zone.end() == trimmed.len() {
            return parse_timezone(zone.as_str());
        }
    }
    None
}

fn split_two_digit_date(prefix: &str) -> Option<&str> {
    let (first, second) = prefix.split_once('-')?;
    let first_ok =
        !first.is_empty() && first.len() <= 2 && first.bytes().all(|b| b.is_ascii_digit());
    let second_ok =
        !second.is_empty() && second.len() <= 2 && second.bytes().all(|b| b.is_ascii_digit());
    (first_ok && second_ok).then_some(prefix)
}

fn parse_fuzzy(input: &str, now: DateTime<FixedOffset>) -> Option<DateTime<FixedOffset>> {
    let patterns: [&LazyLock<Option<Regex>>; 7] = [
        &YEAR_FIRST,
        &NUMERIC_MIDDLE,
        &MONTH_DAY_YEAR,
        &DAY_MONTH_YEAR,
        &YEAR_MONTH_DAY,
        &MONTH_DAY,
        &DAY_MONTH,
    ];
    let mut saw_date_candidate = false;
    for pattern in patterns {
        let Some(regex) = pattern.as_ref() else {
            continue;
        };
        for captures in regex.captures_iter(input) {
            let Some(full) = captures.get(0) else {
                continue;
            };
            saw_date_candidate = true;
            let remainder = format!("{}{}", &input[..full.start()], &input[full.end()..]);
            let (time, offset) = if let Some(parsed_time) = find_time_in(&remainder) {
                (
                    parsed_time.time,
                    parsed_time.offset.unwrap_or(*now.offset()),
                )
            } else if let Some(offset) = parse_trailing_timezone(remainder.trim()) {
                (NaiveTime::MIN, offset)
            } else {
                (NaiveTime::MIN, *now.offset())
            };
            let reference_year = now.with_timezone(&offset).year();
            let Some(date) = parse_fuzzy_capture(&captures, reference_year) else {
                continue;
            };
            return offset.from_local_datetime(&date.and_time(time)).single();
        }
    }

    if saw_date_candidate {
        return None;
    }
    let parsed_time = find_time_in(input)?;
    let offset = parsed_time.offset.unwrap_or(*now.offset());
    let date = now.with_timezone(&offset).date_naive();
    offset
        .from_local_datetime(&date.and_time(parsed_time.time))
        .single()
}

fn parse_fuzzy_capture(captures: &regex::Captures<'_>, reference_year: i32) -> Option<NaiveDate> {
    if let (Some(month), Some(day)) = (captures.name("month"), captures.name("day")) {
        let year = match captures.name("year") {
            Some(year) => parse_year(year.as_str())?,
            None => reference_year,
        };
        let month_value = parse_month(month.as_str())?;
        let day_value: u32 = day.as_str().parse().ok()?;
        return NaiveDate::from_ymd_opt(year, month_value, day_value);
    }
    if let (Some(first), Some(second), Some(year)) = (
        captures.name("first"),
        captures.name("second"),
        captures.name("year"),
    ) {
        if let Some(sep1) = captures.name("sep1")
            && captures
                .name("sep2")
                .is_none_or(|sep2| sep2.as_str() != sep1.as_str())
        {
            return None;
        }
        let first_value: u32 = first.as_str().parse().ok()?;
        let second_value: u32 = second.as_str().parse().ok()?;
        let (month, day) = if first_value > 12 && second_value <= 12 {
            (second_value, first_value)
        } else {
            (first_value, second_value)
        };
        let year_value = parse_year(year.as_str())?;
        return NaiveDate::from_ymd_opt(year_value, month, day);
    }
    None
}

fn parse_month(month: &str) -> Option<u32> {
    if let Ok(number) = month.parse::<u32>() {
        Some(number)
    } else {
        month_number(month)
    }
}

fn parse_year(text: &str) -> Option<i32> {
    if text.len() <= 2 {
        let year: i32 = text.parse().ok()?;
        Some(if year > 30 { year + 1900 } else { year + 2000 })
    } else {
        text.parse().ok()
    }
}

fn month_number(name: &str) -> Option<u32> {
    let lower = name.to_ascii_lowercase();
    let prefix = lower.get(..3)?;
    match prefix {
        "jan" => Some(1),
        "feb" => Some(2),
        "mar" => Some(3),
        "apr" => Some(4),
        "may" => Some(5),
        "jun" => Some(6),
        "jul" => Some(7),
        "aug" => Some(8),
        "sep" => Some(9),
        "oct" => Some(10),
        "nov" => Some(11),
        "dec" => Some(12),
        _ => None,
    }
}

fn find_time_in(input: &str) -> Option<ParsedTime> {
    for regex in [TIME_WITH_COLON.as_ref(), TIME_WITH_AMPM.as_ref()]
        .into_iter()
        .flatten()
    {
        for captures in regex.captures_iter(input) {
            let Some(hour_match) = captures.name("hour") else {
                continue;
            };
            let Some(minute_match) = captures.name("minute") else {
                if let Some(ampm) = captures.name("ampm") {
                    let Ok(hour) = hour_match.as_str().parse::<u32>() else {
                        continue;
                    };
                    if hour == 0 || hour > 12 {
                        continue;
                    }
                    let hour = apply_ampm(hour, ampm.as_str());
                    let Some(time) = NaiveTime::from_hms_opt(hour, 0, 0) else {
                        continue;
                    };
                    let offset = timezone_from_captures(&captures);
                    return Some(ParsedTime { time, offset });
                }
                continue;
            };
            let Ok(mut hour) = hour_match.as_str().parse::<u32>() else {
                continue;
            };
            let Ok(minute) = minute_match.as_str().parse::<u32>() else {
                continue;
            };
            let second = match captures.name("second") {
                Some(matched) => match matched.as_str().parse::<u32>() {
                    Ok(value) => value,
                    Err(_) => continue,
                },
                None => 0,
            };
            if let Some(ampm) = captures.name("ampm") {
                if hour == 0 || hour > 12 {
                    continue;
                }
                hour = apply_ampm(hour, ampm.as_str());
            } else if hour > 23 {
                continue;
            }
            if minute > 59 || second > 59 {
                continue;
            }
            let Some(time) = NaiveTime::from_hms_opt(hour, minute, second) else {
                continue;
            };
            let offset = timezone_from_captures(&captures);
            return Some(ParsedTime { time, offset });
        }
    }
    None
}

fn apply_ampm(hour: u32, ampm: &str) -> u32 {
    if ampm.eq_ignore_ascii_case("pm") {
        if hour < 12 { hour + 12 } else { hour }
    } else if hour == 12 {
        0
    } else {
        hour
    }
}

fn timezone_from_captures(captures: &regex::Captures<'_>) -> Option<FixedOffset> {
    let matched = captures.name("tz")?;
    parse_timezone(matched.as_str())
}

fn parse_trailing_timezone(text: &str) -> Option<FixedOffset> {
    if text.is_empty() {
        return None;
    }
    let regex = TIMEZONE.as_ref()?;
    let captures = regex.captures(text)?;
    let full = captures.get(0)?;
    if full.start() == 0 && full.end() == text.len() {
        return parse_timezone(captures.name("tz")?.as_str());
    }
    None
}

fn parse_timezone(text: &str) -> Option<FixedOffset> {
    let bytes = text.as_bytes();
    if matches!(bytes.first(), Some(b'+' | b'-')) {
        let sign = if bytes[0] == b'-' { -1_i32 } else { 1_i32 };
        let digits: String = bytes[1..]
            .iter()
            .filter(|byte| byte.is_ascii_digit())
            .map(|byte| char::from(*byte))
            .collect();
        if digits.len() < 2 || digits.len() > 4 {
            return None;
        }
        let hours: i32 = digits[..2].parse().ok()?;
        let minutes: i32 = if digits.len() >= 4 {
            digits[2..4].parse().ok()?
        } else {
            0
        };
        if hours > 23 || minutes > 59 {
            return None;
        }
        return FixedOffset::east_opt(sign * (hours * 3_600 + minutes * 60));
    }
    timezone_abbreviation_offset(text).and_then(FixedOffset::east_opt)
}
