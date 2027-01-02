//! Cardigann value and row filters (issue #707).
//!
//! Filter names, arguments and results follow Prowlarr's Cardigann engine.
//! Limits from ADR 0016 apply to every evaluation: at most 64 filters per
//! value, 64 KiB of filter output, 64 compiled regular expressions per
//! definition, 10,000 regular expression applications per response, patterns
//! of at most 4 KiB and a 100,000 step backtrack limit.

mod date;
mod html;
mod html_entities;
mod regex_replace;

#[cfg(test)]
mod tests;

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::alphabet;
use base64::engine::DecodePaddingMode;
use base64::engine::general_purpose::{self, GeneralPurpose, GeneralPurposeConfig};
use chrono::{DateTime, FixedOffset, Utc};
use encoding_rs::{EncoderResult, Encoding};
use fancy_regex::Regex;
use serde_json::Value as JsonValue;
use unicode_general_category::{GeneralCategory, get_general_category};
use unicode_normalization::UnicodeNormalization;

use crate::model::{Filter, FilterArg, FilterArgs, FilterName, RowFilter, RowFilterName};

pub use date::{DATE_OUTPUT_FORMAT, format_filter_date, parse_unknown_date};

/// The largest number of filters one field may carry.
pub const MAX_FILTERS_PER_FIELD: usize = 64;
/// The largest filter result, in bytes.
pub const MAX_FILTER_OUTPUT_BYTES: usize = 64 * 1024;
/// The largest regular expression pattern, in bytes.
pub const MAX_REGEX_PATTERN_BYTES: usize = 4 * 1024;
/// The largest number of distinct regular expressions one definition may compile.
pub const MAX_COMPILED_REGEXES: usize = 64;
/// The largest number of regular expression applications in one response.
pub const MAX_REGEX_APPLICATIONS: usize = 10_000;

const REGEX_MAX_PROGRAM_SIZE: usize = 100_000;
const REGEX_DELEGATE_SIZE_LIMIT: usize = 1024 * 1024;
const REGEX_BACKTRACK_LIMIT: usize = 100_000;

/// A failed filter evaluation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilterError {
    /// The definition id or file name the filter belongs to.
    pub definition: String,
    /// The filter name.
    pub filter: String,
    /// What went wrong.
    pub reason: String,
}

impl fmt::Display for FilterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.definition.is_empty() {
            write!(f, "filter `{}`: {}", self.filter, self.reason)
        } else {
            write!(
                f,
                "{}: filter `{}`: {}",
                self.definition, self.filter, self.reason
            )
        }
    }
}

impl std::error::Error for FilterError {}

/// Expands template text found in filter arguments.
///
/// Prowlarr runs `replace`, `re_replace`, `prepend` and `append` arguments
/// through its Go template renderer. The engine passes the template renderer
/// as an implementor of this trait so this module does not depend on #706.
pub trait TemplateExpander {
    /// Renders one template string.
    fn expand(&self, template: &str) -> Result<String, String>;
}

/// Leaves template text unchanged.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoTemplateExpansion;

impl TemplateExpander for NoTemplateExpansion {
    fn expand(&self, template: &str) -> Result<String, String> {
        Ok(template.to_owned())
    }
}

/// One release row offered to the row filters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RowFilterInput<'a> {
    /// The release title.
    pub title: &'a str,
    /// The release description.
    pub description: &'a str,
    /// The search query for `andmatch`, or `None` for RSS and id searches
    /// where Prowlarr skips the filter.
    pub query: Option<&'a str>,
}

/// Evaluates the filters of one definition.
#[derive(Debug, Clone)]
pub struct FilterEngine {
    definition: String,
    encoding_label: String,
    encoding: Option<&'static Encoding>,
    now: DateTime<FixedOffset>,
    deadline: Option<Instant>,
    regexes: HashMap<String, Regex>,
    regex_applications: usize,
}

impl FilterEngine {
    /// Creates an engine for one definition with UTF-8 text, the current UTC
    /// time and no template expansion.
    #[must_use]
    pub fn new(definition: impl Into<String>) -> Self {
        Self {
            definition: definition.into(),
            encoding_label: "UTF-8".to_owned(),
            encoding: Some(encoding_rs::UTF_8),
            now: current_utc(),
            deadline: None,
            regexes: HashMap::new(),
            regex_applications: 0,
        }
    }

    /// Sets the definition encoding label, such as `windows-1251`.
    ///
    /// An unknown label is reported when a URL filter needs the encoding.
    #[must_use]
    pub fn with_encoding(mut self, label: &str) -> Self {
        self.encoding_label = label.to_owned();
        self.encoding = Encoding::for_label(label.trim().as_bytes());
        self
    }

    /// Sets the reference time for relative and time-only filters.
    #[must_use]
    pub fn with_now(mut self, now: DateTime<FixedOffset>) -> Self {
        self.now = now;
        self
    }

    /// Sets the deadline after which filter evaluation stops with an error.
    #[must_use]
    pub fn with_deadline(mut self, deadline: Instant) -> Self {
        self.deadline = Some(deadline);
        self
    }

    /// Sets a timeout from now after which filter evaluation stops with an error.
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.deadline = Some(Instant::now() + timeout);
        self
    }

    /// The definition id or file name.
    #[must_use]
    pub fn definition(&self) -> &str {
        &self.definition
    }

    /// Clears the per-response regular expression application count.
    pub fn reset_response_limits(&mut self) {
        self.regex_applications = 0;
    }

    /// Applies a filter chain without template expansion.
    pub fn apply_filters(
        &mut self,
        input: &str,
        filters: &[Filter],
    ) -> Result<String, FilterError> {
        self.apply_filters_with(input, filters, &NoTemplateExpansion)
    }

    /// Applies a filter chain, expanding template arguments with `expander`.
    pub fn apply_filters_with(
        &mut self,
        input: &str,
        filters: &[Filter],
        expander: &dyn TemplateExpander,
    ) -> Result<String, FilterError> {
        if filters.len() > MAX_FILTERS_PER_FIELD {
            let name = filters
                .get(MAX_FILTERS_PER_FIELD)
                .map_or("filters", |filter| filter.name.as_str());
            return Err(self.error(
                name,
                format!("a field may have at most {MAX_FILTERS_PER_FIELD} filters"),
            ));
        }
        if filters.is_empty() {
            return Ok(input.to_owned());
        }

        let mut data = input.to_owned();
        for filter in filters {
            self.check_deadline(filter.name.as_str())?;
            data = self.apply_filter(&data, filter, expander)?;
            self.check_deadline(filter.name.as_str())?;
            if data.len() > MAX_FILTER_OUTPUT_BYTES {
                return Err(self.error(
                    filter.name.as_str(),
                    format!("filter output exceeds {MAX_FILTER_OUTPUT_BYTES} bytes"),
                ));
            }
        }
        Ok(data)
    }

    /// Applies row filters to one release.
    ///
    /// Returns `true` when the row is kept. Prowlarr ignores the arguments of
    /// `andmatch` and uses the search query; `None` skips the check.
    pub fn apply_row_filters(
        &mut self,
        input: RowFilterInput<'_>,
        filters: &[RowFilter],
    ) -> Result<bool, FilterError> {
        if filters.len() > MAX_FILTERS_PER_FIELD {
            let name = filters
                .get(MAX_FILTERS_PER_FIELD)
                .map_or("filters", |filter| filter.name.as_str());
            return Err(self.error(
                name,
                format!("a row may have at most {MAX_FILTERS_PER_FIELD} row filters"),
            ));
        }
        for filter in filters {
            match filter.name {
                RowFilterName::AndMatch => {
                    if let Some(query) = input.query
                        && !andmatch_matches(input.title, input.description, query)
                    {
                        return Ok(false);
                    }
                }
                RowFilterName::StrDump => {}
            }
        }
        Ok(true)
    }

    fn apply_filter(
        &mut self,
        input: &str,
        filter: &Filter,
        expander: &dyn TemplateExpander,
    ) -> Result<String, FilterError> {
        let name = filter.name.as_str();
        let args = filter.args.as_ref();
        match filter.name {
            FilterName::QueryString => {
                let parameter = self.scalar_arg(name, args)?;
                if parameter.is_empty() {
                    return Err(self.error(name, "query parameter name must not be empty"));
                }
                Ok(query_string_value(input, &parameter))
            }
            FilterName::TimeParse | FilterName::DateParse => {
                let layout = self.scalar_arg(name, args)?;
                if layout.is_empty() {
                    return Err(self.error(name, "date layout must not be empty"));
                }
                Ok(date::parse_datetime_with_layout(input, &layout, self.now)
                    .map_or_else(|| input.to_owned(), date::format_filter_date))
            }
            FilterName::Regexp => {
                let pattern = self.scalar_arg(name, args)?;
                self.count_regex_application(name)?;
                let regex = self.compiled_regex(name, &pattern)?;
                let captures = regex
                    .captures(input)
                    .map_err(|error| self.regex_error(name, error))?;
                let value = captures
                    .and_then(|captures| captures.get(1))
                    .map_or_else(String::new, |matched| matched.as_str().to_owned());
                Ok(value)
            }
            FilterName::ReReplace => {
                let items = self.list_args(name, args)?;
                if items.len() != 2 {
                    return Err(self.error(name, "expected pattern and replacement arguments"));
                }
                let pattern = arg_text(&items[0]);
                let replacement = arg_text(&items[1]);
                let replacement = self.expand_argument(name, expander, &replacement)?;
                self.count_regex_application(name)?;
                let regex = self.compiled_regex(name, &pattern)?;
                regex_replace::replace_all_bounded(
                    &regex,
                    input,
                    &replacement,
                    MAX_FILTER_OUTPUT_BYTES,
                    self.deadline,
                )
                .map_err(|error| match error {
                    regex_replace::ReplaceError::Regex(error) => self.regex_error(name, error),
                    regex_replace::ReplaceError::OutputTooLarge => self.error(
                        name,
                        format!("filter output exceeds {MAX_FILTER_OUTPUT_BYTES} bytes"),
                    ),
                    regex_replace::ReplaceError::DeadlineExceeded => {
                        self.error(name, "filter deadline exceeded")
                    }
                })
            }
            FilterName::Split => {
                let items = self.list_args(name, args)?;
                if items.len() != 2 {
                    return Err(self.error(name, "expected separator and position arguments"));
                }
                let separator = arg_text(&items[0]);
                let Some(separator) = separator.chars().next() else {
                    return Err(self.error(name, "separator must not be empty"));
                };
                let position = match &items[1] {
                    FilterArg::Integer(value) => *value,
                    FilterArg::Text(text) => text
                        .trim()
                        .parse::<i64>()
                        .map_err(|_| self.error(name, "position argument must be an integer"))?,
                    _ => return Err(self.error(name, "position argument must be an integer")),
                };
                let parts: Vec<&str> = input.split(separator).collect();
                let index = if position < 0 {
                    position.saturating_add(parts.len() as i64)
                } else {
                    position
                };
                let index = usize::try_from(index)
                    .ok()
                    .and_then(|index| parts.get(index));
                index.map(|part| (*part).to_owned()).ok_or_else(|| {
                    self.error(
                        name,
                        format!(
                            "position {position} is out of range for {} parts",
                            parts.len()
                        ),
                    )
                })
            }
            FilterName::Replace => {
                let items = self.list_args(name, args)?;
                if items.len() != 2 {
                    return Err(self.error(name, "expected search and replacement arguments"));
                }
                let from = arg_text(&items[0]);
                if from.is_empty() {
                    return Err(self.error(name, "search text must not be empty"));
                }
                let to = arg_text(&items[1]);
                let to = self.expand_argument(name, expander, &to)?;
                replace_all_bounded(input, &from, &to, MAX_FILTER_OUTPUT_BYTES).map_err(|()| {
                    self.error(
                        name,
                        format!("filter output exceeds {MAX_FILTER_OUTPUT_BYTES} bytes"),
                    )
                })
            }
            FilterName::Trim => match args {
                None => Ok(input.trim().to_owned()),
                Some(FilterArgs::List(items)) if items.is_empty() => Ok(input.trim().to_owned()),
                Some(_) => {
                    let cutset = self.scalar_arg(name, args)?;
                    let Some(cutset) = cutset.chars().next() else {
                        return Err(self.error(name, "trim set must not be empty"));
                    };
                    Ok(input.trim_matches(cutset).to_owned())
                }
            },
            FilterName::Prepend => {
                let prefix = self.scalar_arg(name, args)?;
                let prefix = self.expand_argument(name, expander, &prefix)?;
                if input.len().saturating_add(prefix.len()) > MAX_FILTER_OUTPUT_BYTES {
                    return Err(self.error(
                        name,
                        format!("filter output exceeds {MAX_FILTER_OUTPUT_BYTES} bytes"),
                    ));
                }
                let mut output = String::with_capacity(input.len() + prefix.len());
                output.push_str(&prefix);
                output.push_str(input);
                Ok(output)
            }
            FilterName::Append => {
                let suffix = self.scalar_arg(name, args)?;
                let suffix = self.expand_argument(name, expander, &suffix)?;
                if input.len().saturating_add(suffix.len()) > MAX_FILTER_OUTPUT_BYTES {
                    return Err(self.error(
                        name,
                        format!("filter output exceeds {MAX_FILTER_OUTPUT_BYTES} bytes"),
                    ));
                }
                let mut output = String::with_capacity(input.len() + suffix.len());
                output.push_str(input);
                output.push_str(&suffix);
                Ok(output)
            }
            FilterName::ToLower => map_case(input, MAX_FILTER_OUTPUT_BYTES, false).map_err(|()| {
                self.error(
                    name,
                    format!("filter output exceeds {MAX_FILTER_OUTPUT_BYTES} bytes"),
                )
            }),
            FilterName::ToUpper => map_case(input, MAX_FILTER_OUTPUT_BYTES, true).map_err(|()| {
                self.error(
                    name,
                    format!("filter output exceeds {MAX_FILTER_OUTPUT_BYTES} bytes"),
                )
            }),
            FilterName::Base64Decode => {
                const DECODE: GeneralPurpose = GeneralPurpose::new(
                    &alphabet::STANDARD,
                    GeneralPurposeConfig::new()
                        .with_decode_allow_trailing_bits(true)
                        .with_decode_padding_mode(DecodePaddingMode::Indifferent),
                );
                let mut normalized = String::with_capacity(input.len());
                for character in input.chars() {
                    if character.is_ascii_whitespace() {
                        continue;
                    }
                    normalized.push(match character {
                        '-' => '+',
                        '_' => '/',
                        other => other,
                    });
                }
                let bytes = DECODE
                    .decode(normalized.as_bytes())
                    .map_err(|_| self.error(name, "input is not valid base64"))?;
                Ok(String::from_utf8_lossy(&bytes).into_owned())
            }
            FilterName::Base64Encode => {
                if input.len() > MAX_FILTER_OUTPUT_BYTES {
                    return Err(self.error(
                        name,
                        format!("filter output exceeds {MAX_FILTER_OUTPUT_BYTES} bytes"),
                    ));
                }
                Ok(general_purpose::URL_SAFE_NO_PAD.encode(input.as_bytes()))
            }
            FilterName::UrlDecode => {
                let encoding = self.resolve_encoding(name)?;
                Ok(url_decode(input, encoding))
            }
            FilterName::UrlEncode => {
                let encoding = self.resolve_encoding(name)?;
                url_encode(input, encoding, MAX_FILTER_OUTPUT_BYTES).map_err(|()| {
                    self.error(
                        name,
                        format!("filter output exceeds {MAX_FILTER_OUTPUT_BYTES} bytes"),
                    )
                })
            }
            FilterName::HtmlDecode => Ok(html::decode(input)),
            FilterName::HtmlEncode => html::encode(input, MAX_FILTER_OUTPUT_BYTES).map_err(|()| {
                self.error(
                    name,
                    format!("filter output exceeds {MAX_FILTER_OUTPUT_BYTES} bytes"),
                )
            }),
            FilterName::TimeAgo | FilterName::RelTime => date::from_time_ago(input, self.now)
                .map(date::format_filter_date)
                .map_err(|reason| self.error(name, reason)),
            FilterName::FuzzyTime => date::parse_unknown_date(input, self.now)
                .map(date::format_filter_date)
                .ok_or_else(|| self.error(name, format!("cannot parse date `{input}`"))),
            FilterName::ValidFileName => Ok(valid_file_name(input)),
            FilterName::Diacritics => {
                let mode = self.scalar_arg(name, args)?;
                if mode != "replace" {
                    return Err(self.error(name, "unsupported diacritics filter argument"));
                }
                Ok(input
                    .nfd()
                    .filter(|character| {
                        get_general_category(*character) != GeneralCategory::NonspacingMark
                    })
                    .nfc()
                    .collect())
            }
            FilterName::JsonJoinArray => {
                let items = self.list_args(name, args)?;
                if items.len() != 2 {
                    return Err(self.error(name, "expected JSON path and separator arguments"));
                }
                let path = arg_text(&items[0]);
                let separator = arg_text(&items[1]);
                json_join_array(input, &path, &separator).map_err(|reason| self.error(name, reason))
            }
            FilterName::HexDump | FilterName::StrDump => Ok(input.to_owned()),
            FilterName::Validate => {
                let args = self.scalar_arg(name, args)?;
                Ok(validate_values(input, &args))
            }
        }
    }

    fn error(&self, filter: &str, reason: impl Into<String>) -> FilterError {
        FilterError {
            definition: self.definition.clone(),
            filter: filter.to_owned(),
            reason: reason.into(),
        }
    }

    fn check_deadline(&self, filter: &str) -> Result<(), FilterError> {
        if self
            .deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            return Err(self.error(filter, "filter deadline exceeded"));
        }
        Ok(())
    }

    fn scalar_arg<'a>(
        &self,
        filter: &str,
        args: Option<&'a FilterArgs>,
    ) -> Result<Cow<'a, str>, FilterError> {
        match args {
            None => Err(self.error(filter, "missing argument")),
            Some(FilterArgs::Single(arg)) => Ok(arg_text(arg)),
            Some(FilterArgs::List(items)) if items.is_empty() => {
                Err(self.error(filter, "missing argument"))
            }
            Some(FilterArgs::List(items)) => match items.as_slice() {
                [arg] => Ok(arg_text(arg)),
                _ => Err(self.error(filter, "expected a single argument")),
            },
        }
    }

    fn list_args<'a>(
        &self,
        filter: &str,
        args: Option<&'a FilterArgs>,
    ) -> Result<&'a [FilterArg], FilterError> {
        match args {
            Some(FilterArgs::List(items)) => Ok(items),
            Some(FilterArgs::Single(_)) => Err(self.error(filter, "expected a list of arguments")),
            None => Err(self.error(filter, "missing arguments")),
        }
    }

    fn expand_argument(
        &self,
        filter: &str,
        expander: &dyn TemplateExpander,
        template: &str,
    ) -> Result<String, FilterError> {
        if template.is_empty() || !template.contains("{{") {
            return Ok(template.to_owned());
        }
        expander
            .expand(template)
            .map_err(|reason| self.error(filter, format!("template argument failed: {reason}")))
    }

    fn resolve_encoding(&self, filter: &str) -> Result<&'static Encoding, FilterError> {
        self.encoding.ok_or_else(|| {
            self.error(
                filter,
                format!("unknown encoding `{}`", self.encoding_label),
            )
        })
    }

    fn count_regex_application(&mut self, filter: &str) -> Result<(), FilterError> {
        if self.regex_applications >= MAX_REGEX_APPLICATIONS {
            return Err(self.error(
                filter,
                format!(
                    "a response may run at most {MAX_REGEX_APPLICATIONS} regular expression applications"
                ),
            ));
        }
        self.regex_applications += 1;
        Ok(())
    }

    fn compiled_regex(&mut self, filter: &str, pattern: &str) -> Result<Regex, FilterError> {
        if pattern.len() > MAX_REGEX_PATTERN_BYTES {
            return Err(self.error(
                filter,
                format!("regular expression pattern exceeds {MAX_REGEX_PATTERN_BYTES} bytes"),
            ));
        }
        if let Some(regex) = self.regexes.get(pattern) {
            return Ok(regex.clone());
        }
        if self.regexes.len() >= MAX_COMPILED_REGEXES {
            return Err(self.error(
                filter,
                format!(
                    "a definition may compile at most {MAX_COMPILED_REGEXES} regular expressions"
                ),
            ));
        }
        let translated = regex_replace::translate_pattern(pattern);
        let mut builder = fancy_regex::RegexBuilder::new(&translated);
        builder
            .max_prog_size(REGEX_MAX_PROGRAM_SIZE)
            .delegate_size_limit(REGEX_DELEGATE_SIZE_LIMIT)
            .delegate_dfa_size_limit(REGEX_DELEGATE_SIZE_LIMIT)
            .backtrack_limit(REGEX_BACKTRACK_LIMIT);
        let regex = builder.build().map_err(|error| {
            self.error(
                filter,
                format!("invalid regular expression `{pattern}`: {error}"),
            )
        })?;
        self.regexes.insert(pattern.to_owned(), regex.clone());
        Ok(regex)
    }

    fn regex_error(&self, filter: &str, error: fancy_regex::Error) -> FilterError {
        let reason = match error {
            fancy_regex::Error::RuntimeError(fancy_regex::RuntimeError::BacktrackLimitExceeded) => {
                "regular expression exceeded the backtrack limit".to_owned()
            }
            fancy_regex::Error::RuntimeError(fancy_regex::RuntimeError::StackOverflow) => {
                "regular expression exceeded the stack limit".to_owned()
            }
            other => format!("regular expression failed: {other}"),
        };
        self.error(filter, reason)
    }
}

fn current_utc() -> DateTime<FixedOffset> {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| {
            i64::try_from(duration.as_secs()).unwrap_or(i64::MAX)
        });
    DateTime::from_timestamp(seconds, 0)
        .unwrap_or(DateTime::<Utc>::UNIX_EPOCH)
        .fixed_offset()
}

fn arg_text(arg: &FilterArg) -> Cow<'_, str> {
    match arg {
        FilterArg::Text(value) => Cow::Borrowed(value),
        FilterArg::Integer(value) => Cow::Owned(value.to_string()),
        FilterArg::Number(value) => Cow::Owned(value.to_string()),
        FilterArg::Bool(value) => Cow::Borrowed(if *value { "true" } else { "false" }),
    }
}

fn andmatch_matches(title: &str, description: &str, query: &str) -> bool {
    const COMMON_WORDS: [&str; 4] = ["and", "the", "an", "of"];
    let terms: Vec<String> = query
        .split(|character: char| !(character.is_alphanumeric() || character == '_'))
        .filter(|term| !term.is_empty())
        .filter(|term| term.chars().count() > 1)
        .filter(|term| {
            !COMMON_WORDS
                .iter()
                .any(|word| term.eq_ignore_ascii_case(word))
        })
        .map(str::to_lowercase)
        .collect();
    let title = title.to_lowercase();
    let description = description.to_lowercase();
    let matched = terms
        .iter()
        .filter(|term| title.contains(term.as_str()) || description.contains(term.as_str()))
        .count();
    if terms.len() > 1 {
        matched >= 2
    } else {
        matched >= 1
    }
}

fn query_string_value(url: &str, parameter: &str) -> String {
    let Some((_, rest)) = url.split_once('?') else {
        return String::new();
    };
    let query = rest.split_once('#').map_or(rest, |(query, _)| query);
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        if percent_decode(key).eq_ignore_ascii_case(parameter) {
            return percent_decode(value);
        }
    }
    String::new()
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => {
                output.push(b' ');
                index += 1;
            }
            b'%' if index + 2 < bytes.len() => {
                match (hex_value(bytes[index + 1]), hex_value(bytes[index + 2])) {
                    (Some(high), Some(low)) => {
                        output.push((high << 4) | low);
                        index += 3;
                    }
                    _ => {
                        output.push(b'%');
                        index += 1;
                    }
                }
            }
            byte => {
                output.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&output).into_owned()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Encodes a query component in `encoding` as Prowlarr's `WebUtility.UrlEncode`
/// does on those bytes: unreserved characters stay, space is `+`, everything
/// else is `%XX`, and characters the encoding cannot represent become `?`.
pub(crate) fn url_encode_encoded(input: &str, encoding: &'static Encoding) -> String {
    url_encode(input, encoding, usize::MAX).unwrap_or_default()
}

fn url_encode(input: &str, encoding: &'static Encoding, limit: usize) -> Result<String, ()> {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut output = String::new();
    for_each_encoded_byte(input, encoding, |byte| {
        let character = char::from(byte);
        if character.is_ascii_alphanumeric()
            || matches!(character, '-' | '_' | '.' | '!' | '*' | '(' | ')')
        {
            push_char_bounded(&mut output, character, limit)
        } else if byte == b' ' {
            push_char_bounded(&mut output, '+', limit)
        } else {
            if output.len().saturating_add(3) > limit {
                return Err(());
            }
            output.push('%');
            output.push(char::from(HEX[usize::from(byte >> 4)]));
            output.push(char::from(HEX[usize::from(byte & 0x0f)]));
            Ok(())
        }
    })?;
    Ok(output)
}

fn url_decode(input: &str, encoding: &'static Encoding) -> String {
    let mut bytes = Vec::with_capacity(input.len());
    let _ = for_each_encoded_byte(input, encoding, |byte| {
        bytes.push(byte);
        Ok(())
    });
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'+' {
            decoded.push(b' ');
            index += 1;
        } else if byte == b'%' && index + 2 < bytes.len() {
            match (hex_value(bytes[index + 1]), hex_value(bytes[index + 2])) {
                (Some(high), Some(low)) => {
                    decoded.push((high << 4) | low);
                    index += 3;
                }
                _ => {
                    decoded.push(byte);
                    index += 1;
                }
            }
        } else {
            decoded.push(byte);
            index += 1;
        }
    }
    let (text, _) = encoding.decode_without_bom_handling(&decoded);
    text.into_owned()
}

fn for_each_encoded_byte(
    input: &str,
    encoding: &'static Encoding,
    mut sink: impl FnMut(u8) -> Result<(), ()>,
) -> Result<(), ()> {
    if encoding == encoding_rs::UTF_8 {
        for &byte in input.as_bytes() {
            sink(byte)?;
        }
        return Ok(());
    }
    let mut encoder = encoding.new_encoder();
    let mut buffer = [0_u8; 256];
    let mut remaining = input;
    loop {
        let last = remaining.is_empty();
        let (result, read, written) =
            encoder.encode_from_utf8_without_replacement(remaining, &mut buffer, last);
        for &byte in &buffer[..written] {
            sink(byte)?;
        }
        remaining = &remaining[read..];
        match result {
            EncoderResult::InputEmpty => {
                if last {
                    return Ok(());
                }
            }
            EncoderResult::OutputFull => {}
            EncoderResult::Unmappable(_) => {
                sink(b'?')?;
                if read == 0 && !remaining.is_empty() {
                    let character = remaining.chars().next().ok_or(())?;
                    remaining = &remaining[character.len_utf8()..];
                }
            }
        }
    }
}

fn push_char_bounded(output: &mut String, character: char, limit: usize) -> Result<(), ()> {
    if output.len().saturating_add(character.len_utf8()) > limit {
        return Err(());
    }
    output.push(character);
    Ok(())
}

fn map_case(input: &str, limit: usize, upper: bool) -> Result<String, ()> {
    let mut output = String::new();
    for character in input.chars() {
        if upper {
            for mapped in character.to_uppercase() {
                push_char_bounded(&mut output, mapped, limit)?;
            }
        } else {
            for mapped in character.to_lowercase() {
                push_char_bounded(&mut output, mapped, limit)?;
            }
        }
    }
    Ok(output)
}

fn valid_file_name(input: &str) -> String {
    if input.is_empty() {
        return "_".to_owned();
    }
    input
        .chars()
        .map(|character| {
            if character < ' '
                || matches!(
                    character,
                    '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'
                )
            {
                '_'
            } else {
                character
            }
        })
        .collect()
}

fn validate_values(input: &str, args: &str) -> String {
    let is_delimiter = |character: char| {
        matches!(
            character,
            ',' | '/' | ')' | '(' | '.' | ';' | '[' | ']' | '"' | '|' | ':'
        ) || character.is_whitespace()
    };
    let allowed: Vec<String> = args
        .to_lowercase()
        .split(is_delimiter)
        .filter(|token| !token.is_empty())
        .map(str::to_owned)
        .collect();
    let present: HashSet<String> = input
        .to_lowercase()
        .split(is_delimiter)
        .filter(|token| !token.is_empty())
        .map(str::to_owned)
        .collect();
    let mut seen = HashSet::new();
    let mut matched = Vec::new();
    for token in allowed {
        if present.contains(&token) && seen.insert(token.clone()) {
            matched.push(token);
        }
    }
    matched.join(", ")
}

fn replace_all_bounded(input: &str, from: &str, to: &str, limit: usize) -> Result<String, ()> {
    let mut output = String::new();
    let mut rest = input;
    loop {
        match rest.find(from) {
            Some(index) => {
                if output.len().saturating_add(index).saturating_add(to.len()) > limit {
                    return Err(());
                }
                output.push_str(&rest[..index]);
                output.push_str(to);
                rest = &rest[index + from.len()..];
            }
            None => {
                if output.len().saturating_add(rest.len()) > limit {
                    return Err(());
                }
                output.push_str(rest);
                return Ok(output);
            }
        }
    }
}

enum JsonPathSegment {
    Key(String),
    Index(usize),
    Wildcard,
}

fn json_join_array(data: &str, path: &str, separator: &str) -> Result<String, String> {
    let root: JsonValue =
        serde_json::from_str(data).map_err(|error| format!("invalid JSON input: {error}"))?;
    let segments = parse_json_path(path)?;
    let mut current = vec![&root];
    for segment in segments {
        let mut next = Vec::new();
        for value in current {
            match &segment {
                JsonPathSegment::Key(key) => {
                    if let JsonValue::Object(map) = value
                        && let Some(child) = map.get(key)
                    {
                        next.push(child);
                    }
                }
                JsonPathSegment::Index(index) => {
                    if let JsonValue::Array(items) = value
                        && let Some(child) = items.get(*index)
                    {
                        next.push(child);
                    }
                }
                JsonPathSegment::Wildcard => match value {
                    JsonValue::Array(items) => next.extend(items.iter()),
                    JsonValue::Object(map) => next.extend(map.values()),
                    _ => {}
                },
            }
        }
        if next.is_empty() {
            return Err(format!("JSON path `{path}` matched nothing"));
        }
        current = next;
    }

    let mut output = String::new();
    let mut first = true;
    for value in current {
        append_json_value(&mut output, value, separator, &mut first)?;
    }
    Ok(output)
}

fn append_json_value(
    output: &mut String,
    value: &JsonValue,
    separator: &str,
    first: &mut bool,
) -> Result<(), String> {
    match value {
        JsonValue::Array(items) => {
            for item in items {
                append_json_scalar(output, item, separator, first)?;
            }
            Ok(())
        }
        JsonValue::Object(map) => {
            for item in map.values() {
                append_json_scalar(output, item, separator, first)?;
            }
            Ok(())
        }
        other => append_json_scalar(output, other, separator, first),
    }
}

fn append_json_scalar(
    output: &mut String,
    value: &JsonValue,
    separator: &str,
    first: &mut bool,
) -> Result<(), String> {
    let text: Cow<'_, str> = match value {
        JsonValue::String(text) => Cow::Borrowed(text),
        JsonValue::Null => Cow::Borrowed(""),
        other => Cow::Owned(other.to_string()),
    };
    let separator_length = if *first { 0 } else { separator.len() };
    if output
        .len()
        .saturating_add(separator_length)
        .saturating_add(text.len())
        > MAX_FILTER_OUTPUT_BYTES
    {
        return Err(format!(
            "filter output exceeds {MAX_FILTER_OUTPUT_BYTES} bytes"
        ));
    }
    if !*first {
        output.push_str(separator);
    }
    *first = false;
    output.push_str(&text);
    Ok(())
}

fn parse_json_path(path: &str) -> Result<Vec<JsonPathSegment>, String> {
    let mut chars = path.trim().chars().peekable();
    if chars.peek() == Some(&'$') {
        chars.next();
    }
    let mut segments = Vec::new();
    while let Some(&character) = chars.peek() {
        match character {
            '.' => {
                chars.next();
                if chars.peek() == Some(&'.') {
                    return Err("recursive JSON paths are not supported".to_owned());
                }
                let mut key = String::new();
                while let Some(&next) = chars.peek() {
                    if next == '.' || next == '[' {
                        break;
                    }
                    key.push(next);
                    chars.next();
                }
                if key.is_empty() {
                    return Err(format!("invalid JSON path `{path}`"));
                }
                segments.push(JsonPathSegment::Key(key));
            }
            '[' => {
                chars.next();
                let mut inner = String::new();
                let mut closed = false;
                for next in chars.by_ref() {
                    if next == ']' {
                        closed = true;
                        break;
                    }
                    inner.push(next);
                }
                if !closed {
                    return Err(format!("unclosed bracket in JSON path `{path}`"));
                }
                let inner = inner.trim();
                if inner == "*" {
                    segments.push(JsonPathSegment::Wildcard);
                } else if (inner.starts_with('\'') && inner.ends_with('\''))
                    || (inner.starts_with('"') && inner.ends_with('"'))
                {
                    if inner.len() < 2 {
                        return Err(format!("invalid JSON path `{path}`"));
                    }
                    segments.push(JsonPathSegment::Key(inner[1..inner.len() - 1].to_owned()));
                } else if let Ok(index) = inner.parse::<usize>() {
                    segments.push(JsonPathSegment::Index(index));
                } else if inner.is_empty() {
                    return Err(format!("empty bracket in JSON path `{path}`"));
                } else {
                    segments.push(JsonPathSegment::Key(inner.to_owned()));
                }
            }
            _ => {
                let mut key = String::new();
                while let Some(&next) = chars.peek() {
                    if next == '.' || next == '[' {
                        break;
                    }
                    key.push(next);
                    chars.next();
                }
                if key.is_empty() {
                    return Err(format!("invalid JSON path `{path}`"));
                }
                segments.push(JsonPathSegment::Key(key));
            }
        }
    }
    Ok(segments)
}
