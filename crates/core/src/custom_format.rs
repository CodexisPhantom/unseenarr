//! Radarr custom formats and their matching rules.
//!
//! A specification matches a release on its own, and a format combines its
//! specifications: every required one must match, and each implementation
//! group needs at least one match.

use fancy_regex::Regex;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::release::{Language, Modifier, ParsedRelease, Resolution, Source};
use crate::tv_release::{ParsedTvRelease, TvReleaseType};

#[cfg(test)]
mod tests;

const BYTES_PER_GIB: f64 = 1024.0 * 1024.0 * 1024.0;

/// The media kind of a custom format, as stored in the `media_kind`
/// column: `movie` for Radarr formats, `show` for Sonarr formats. A
/// profile scores only formats of its own kind (docs/07, "Custom formats
/// for TV").
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MediaKind {
    /// A movie custom format (Radarr).
    #[default]
    Movie,
    /// A show custom format (Sonarr).
    Show,
}

impl MediaKind {
    /// The stored form, `movie` or `show`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Movie => "movie",
            Self::Show => "show",
        }
    }

    /// The kind as stored, or `None` for any other text.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "movie" => Some(Self::Movie),
            "show" => Some(Self::Show),
            _ => None,
        }
    }

    const fn is_movie(&self) -> bool {
        matches!(self, Self::Movie)
    }
}

/// The specification types the matcher implements for movie formats
/// (docs/07, "Custom formats"). Must mirror the arms of
/// [`Specification::matches`].
const MOVIE_IMPLEMENTATIONS: [&str; 10] = [
    "ReleaseTitleSpecification",
    "ReleaseGroupSpecification",
    "EditionSpecification",
    "LanguageSpecification",
    "SourceSpecification",
    "ResolutionSpecification",
    "QualityModifierSpecification",
    "SizeSpecification",
    "IndexerFlagSpecification",
    "YearSpecification",
];

/// The specification types the matcher implements for show formats
/// (docs/07, "Custom formats for TV"): the movie list without edition,
/// quality modifier and year, plus the release type.
const SHOW_IMPLEMENTATIONS: [&str; 8] = [
    "ReleaseTitleSpecification",
    "ReleaseGroupSpecification",
    "LanguageSpecification",
    "SourceSpecification",
    "ResolutionSpecification",
    "SizeSpecification",
    "IndexerFlagSpecification",
    "ReleaseTypeSpecification",
];

fn supported_implementations(kind: MediaKind) -> &'static [&'static str] {
    match kind {
        MediaKind::Movie => &MOVIE_IMPLEMENTATIONS,
        MediaKind::Show => &SHOW_IMPLEMENTATIONS,
    }
}

/// Radarr's language id for a movie's original language.
pub const ORIGINAL_LANGUAGE_ID: i32 = -2;

/// A custom format paired with the score a quality profile assigns to it.
#[derive(Debug, Clone)]
pub struct ScoredFormat {
    pub format: CustomFormat,
    pub score: i32,
}

/// Validation error for a custom format definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationError {
    pub field: String,
    pub message: String,
}

/// Converts a parsed release [`Source`] to its Radarr custom format source id.
#[must_use]
pub const fn source_id(source: Source) -> i32 {
    match source {
        Source::Unknown => 0,
        Source::Cam => 1,
        Source::Telesync => 2,
        Source::Telecine => 3,
        Source::Workprint => 4,
        Source::Dvd => 5,
        Source::Tv => 6,
        Source::WebDl => 7,
        Source::WebRip => 8,
        Source::Bluray => 9,
    }
}

/// Converts a parsed release [`Resolution`] to its Radarr custom format resolution id.
#[must_use]
pub const fn resolution_id(resolution: Resolution) -> i32 {
    match resolution {
        Resolution::R480p => 480,
        Resolution::R576p => 576,
        Resolution::R720p => 720,
        Resolution::R1080p => 1080,
        Resolution::R2160p => 2160,
    }
}

/// Converts a parsed release [`Modifier`] to its Radarr custom format quality modifier id.
#[must_use]
pub const fn modifier_id(modifier: Modifier) -> i32 {
    match modifier {
        Modifier::None => 0,
        Modifier::Regional => 1,
        Modifier::Screener => 2,
        Modifier::RawHd => 3,
        Modifier::BrDisk => 4,
        Modifier::Remux => 5,
    }
}

/// Converts a parsed release [`Language`] to its Radarr language id, if one exists.
#[must_use]
pub const fn language_id(language: Language) -> Option<i32> {
    match language {
        Language::English => Some(1),
        Language::French => Some(2),
        Language::Spanish => Some(3),
        Language::German => Some(4),
        Language::Italian => Some(5),
        Language::Danish => Some(6),
        Language::Dutch => Some(7),
        Language::Japanese => Some(8),
        Language::Icelandic => Some(9),
        Language::Chinese => Some(10),
        Language::Russian => Some(11),
        Language::Polish => Some(12),
        Language::Vietnamese => Some(13),
        Language::Swedish => Some(14),
        Language::Norwegian => Some(15),
        Language::Finnish => Some(16),
        Language::Turkish => Some(17),
        Language::Portuguese => Some(18),
        Language::Greek => Some(20),
        Language::Korean => Some(21),
        Language::Hungarian => Some(22),
        Language::Hebrew => Some(23),
        Language::Lithuanian => Some(24),
        Language::Czech => Some(25),
        Language::Hindi => Some(26),
        Language::Romanian => Some(27),
        Language::Thai => Some(28),
        Language::Bulgarian => Some(29),
        Language::Arabic => Some(31),
        Language::Ukrainian => Some(32),
        Language::Persian => Some(33),
        Language::Bengali => Some(34),
        Language::Slovak => Some(35),
        Language::Latvian => Some(36),
        Language::Catalan => Some(38),
        Language::Croatian => Some(39),
        Language::Serbian => Some(40),
        Language::Bosnian => Some(41),
        Language::Estonian => Some(42),
        Language::Tamil => Some(43),
        Language::Indonesian => Some(44),
        Language::Telugu => Some(45),
        Language::Macedonian => Some(46),
        Language::Slovenian => Some(47),
        Language::Malayalam => Some(48),
        Language::Kannada => Some(49),
        Language::Albanian => Some(50),
        Language::Afrikaans => Some(51),
        Language::Marathi => Some(52),
        Language::Tagalog => Some(53),
        Language::Urdu => Some(54),
        Language::Romansh => Some(55),
        Language::Mongolian => Some(56),
        Language::Georgian => Some(57),
        Language::Irish => Some(58),
        Language::Multi => None,
    }
}

/// Builds a [`ReleaseInfo`] from a raw release title and its parsed fields.
#[must_use]
pub fn release_info<'a>(
    title: &'a str,
    parsed: &'a ParsedRelease,
    languages: &'a [i32],
    size_bytes: i64,
    indexer_flags: &'a [i32],
    movie_year: Option<i32>,
) -> ReleaseInfo<'a> {
    ReleaseInfo {
        kind: MediaKind::Movie,
        title,
        release_group: parsed.release_group.as_deref(),
        edition: parsed.edition.as_deref(),
        languages,
        source: Some(source_id(parsed.source)),
        resolution: parsed.resolution.map(resolution_id),
        quality_modifier: Some(modifier_id(parsed.modifier)),
        size_bytes,
        indexer_flags: Some(indexer_flags),
        year: parsed.year.map(i32::from),
        movie_year,
        release_type: None,
    }
}

/// Builds a [`ReleaseInfo`] from a parsed TV release. There is no edition
/// for a TV release, and the parsed year stands in for `movie_year`.
#[must_use]
pub fn release_info_from_parsed_tv<'a>(
    title: &'a str,
    parsed: &'a ParsedTvRelease,
    languages: &'a [i32],
    size_bytes: i64,
    indexer_flags: &'a [i32],
) -> ReleaseInfo<'a> {
    ReleaseInfo {
        kind: MediaKind::Show,
        title,
        release_group: parsed.release_group.as_deref(),
        edition: None,
        languages,
        source: Some(source_id(parsed.source)),
        resolution: parsed.resolution.map(resolution_id),
        quality_modifier: Some(modifier_id(parsed.modifier)),
        size_bytes,
        indexer_flags: Some(indexer_flags),
        year: parsed.year.map(i32::from),
        movie_year: parsed.year.map(i32::from),
        release_type: Some(parsed.release_type),
    }
}

/// Sonarr's numeric id for a [`TvReleaseType`], in enum order.
#[must_use]
pub const fn release_type_id(release_type: TvReleaseType) -> i32 {
    match release_type {
        TvReleaseType::Unknown => 0,
        TvReleaseType::Episode => 1,
        TvReleaseType::MultiEpisode => 2,
        TvReleaseType::SeasonPack => 3,
        TvReleaseType::MultiSeasonPack => 4,
    }
}

fn release_type_from_id(id: i64) -> Option<TvReleaseType> {
    Some(match id {
        0 => TvReleaseType::Unknown,
        1 => TvReleaseType::Episode,
        2 => TvReleaseType::MultiEpisode,
        3 => TvReleaseType::SeasonPack,
        4 => TvReleaseType::MultiSeasonPack,
        _ => return None,
    })
}

fn release_type_from_name(name: &str) -> Option<TvReleaseType> {
    let text = name.trim();
    if let Ok(id) = text.parse::<i64>() {
        return release_type_from_id(id);
    }
    Some(match text.to_ascii_lowercase().as_str() {
        "unknown" => TvReleaseType::Unknown,
        "episode" | "singleepisode" | "single_episode" => TvReleaseType::Episode,
        "multiepisode" | "multi_episode" => TvReleaseType::MultiEpisode,
        "seasonpack" | "season_pack" => TvReleaseType::SeasonPack,
        "multiseasonpack" | "multi_season_pack" => TvReleaseType::MultiSeasonPack,
        _ => return None,
    })
}

/// The release type a release-type condition asks for: its `value` field
/// as a Sonarr id or name. A `releaseType` field is read as a fallback.
fn release_type_field(specification: &Specification) -> Option<TvReleaseType> {
    let value = field(specification, "value").or_else(|| field(specification, "releaseType"))?;
    match value {
        Value::Number(number) => release_type_from_id(number.as_i64()?),
        Value::String(text) => release_type_from_name(text.trim()),
        _ => None,
    }
}

/// A custom format as Radarr and the TRaSH guides export it.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CustomFormat {
    #[serde(default, rename = "includeCustomFormatWhenRenaming")]
    pub include_custom_format_when_renaming: bool,
    pub name: String,
    /// `movie` (the default, not serialised in the Radarr shape) or `show`.
    #[serde(
        default,
        rename = "mediaKind",
        skip_serializing_if = "MediaKind::is_movie"
    )]
    pub kind: MediaKind,
    #[serde(default)]
    pub specifications: Vec<Specification>,
}

/// One condition of a custom format.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Specification {
    #[serde(default)]
    pub name: String,
    pub implementation: String,
    #[serde(default)]
    pub negate: bool,
    #[serde(default)]
    pub required: bool,
    #[serde(default, deserialize_with = "deserialize_fields")]
    pub fields: Vec<Field>,
}

/// One field of a specification.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Field {
    pub name: String,
    pub value: Value,
}

/// The facts a custom format matches against.
#[derive(Debug, Clone, Copy)]
pub struct ReleaseInfo<'a> {
    /// The media kind of the release. A format matches only a release of
    /// its own kind.
    pub kind: MediaKind,
    pub title: &'a str,
    pub release_group: Option<&'a str>,
    pub edition: Option<&'a str>,
    pub languages: &'a [i32],
    pub source: Option<i32>,
    pub resolution: Option<i32>,
    pub quality_modifier: Option<i32>,
    pub size_bytes: i64,
    /// Radarr indexer flags of the release. `None` means the flags are
    /// unknown, so `IndexerFlagSpecification` conditions are ignored.
    pub indexer_flags: Option<&'a [i32]>,
    pub year: Option<i32>,
    pub movie_year: Option<i32>,
    /// The kind of TV release, for the release-type condition. `None` for
    /// movie releases, which have no release type.
    pub release_type: Option<TvReleaseType>,
}

impl CustomFormat {
    /// Evaluates this format against a release. A format matches only a
    /// release of its own kind.
    pub fn matches(&self, release: &ReleaseInfo<'_>) -> bool {
        if self.kind != release.kind {
            return false;
        }
        let mut groups: Vec<(&str, bool)> = Vec::new();
        for specification in &self.specifications {
            // Unknown flags cannot confirm or deny a flag condition, so the
            // condition is ignored. A format made only of ignored conditions
            // matches nothing instead of matching every release.
            if release.indexer_flags.is_none()
                && specification.implementation == "IndexerFlagSpecification"
            {
                continue;
            }
            let result = specification.matches(release);
            if specification.required && !result {
                return false;
            }
            match groups.iter_mut().find(|(implementation, _)| {
                *implementation == specification.implementation.as_str()
            }) {
                Some((_, matched)) => *matched |= result,
                None => groups.push((&specification.implementation, result)),
            }
        }
        if groups.is_empty() {
            return self.specifications.is_empty();
        }
        groups.iter().all(|(_, matched)| *matched)
    }

    /// Parses one format object or an array of them.
    pub fn from_json(text: &str) -> Result<Vec<CustomFormat>, serde_json::Error> {
        Self::from_value(serde_json::from_str(text)?)
    }

    /// Parses one format value or an array of them.
    pub fn from_value(value: Value) -> Result<Vec<CustomFormat>, serde_json::Error> {
        match value {
            Value::Array(values) => values.into_iter().map(serde_json::from_value).collect(),
            value => Ok(vec![serde_json::from_value(value)?]),
        }
    }

    /// Checks the format's name and specifications: the implementation must
    /// be a supported type, regex patterns must be non-empty and compile, and
    /// size and year ranges must be able to match a release.
    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.name.trim().is_empty() {
            return Err(ValidationError {
                field: "name".to_owned(),
                message: "must not be empty".to_owned(),
            });
        }
        for (index, specification) in self.specifications.iter().enumerate() {
            if specification.implementation.trim().is_empty() {
                return Err(ValidationError {
                    field: format!("specifications[{index}].implementation"),
                    message: "must not be empty".to_owned(),
                });
            }
            if !supported_implementations(self.kind)
                .contains(&specification.implementation.as_str())
            {
                return Err(ValidationError {
                    field: format!("specifications[{index}].implementation"),
                    message: format!(
                        "unknown specification type `{}`",
                        specification.implementation
                    ),
                });
            }
            match specification.implementation.as_str() {
                "ReleaseTitleSpecification"
                | "ReleaseGroupSpecification"
                | "EditionSpecification" => {
                    let Some(pattern) = text_field(specification, "value")
                        .filter(|pattern| !pattern.trim().is_empty())
                    else {
                        return Err(ValidationError {
                            field: format!("specifications[{index}].fields.value"),
                            message: "must be a non-empty string".to_owned(),
                        });
                    };
                    if let Err(message) = validate_regex(pattern) {
                        return Err(ValidationError {
                            field: format!("specifications[{index}].fields.value"),
                            message,
                        });
                    }
                }
                "SizeSpecification" => {
                    let min = number_field(specification, "min").unwrap_or(0.0);
                    let max = number_field(specification, "max").unwrap_or(0.0);
                    if min < 0.0 {
                        return Err(ValidationError {
                            field: format!("specifications[{index}].fields.min"),
                            message: "must be 0 or greater".to_owned(),
                        });
                    }
                    if max < 0.0 {
                        return Err(ValidationError {
                            field: format!("specifications[{index}].fields.max"),
                            message: "must be 0 or greater".to_owned(),
                        });
                    }
                    // Matching needs min < size <= max, so max must exceed min;
                    // a missing max (0) can never match.
                    if max <= min {
                        return Err(ValidationError {
                            field: format!("specifications[{index}].fields.max"),
                            message: "must be greater than min".to_owned(),
                        });
                    }
                }
                "YearSpecification" => {
                    let min = integer_field(specification, "min").unwrap_or(0);
                    let max = integer_field(specification, "max").unwrap_or(0);
                    if max < min {
                        return Err(ValidationError {
                            field: format!("specifications[{index}].fields.max"),
                            message: "must be greater than or equal to min".to_owned(),
                        });
                    }
                    // Matching needs a year inside [min, max]; max 0 (missing
                    // or explicit) admits no real year.
                    if max == 0 {
                        return Err(ValidationError {
                            field: format!("specifications[{index}].fields.max"),
                            message: "must be greater than 0".to_owned(),
                        });
                    }
                }
                "ReleaseTypeSpecification" if release_type_field(specification).is_none() => {
                    return Err(ValidationError {
                        field: format!("specifications[{index}].fields.value"),
                        message: "must be a known release type".to_owned(),
                    });
                }
                _ => {}
            }
        }
        Ok(())
    }
}

/// Validates a `fancy_regex` pattern, reporting the position on failure.
pub fn validate_regex(pattern: &str) -> Result<(), String> {
    let normalized = normalized_pattern(pattern);
    if let Err(error) = Regex::new(&normalized) {
        return Err(match error {
            fancy_regex::Error::ParseError(pos, inner) => {
                format!("invalid regex at position {pos}: {inner}")
            }
            other => format!("invalid regex at position 0: {other}"),
        });
    }
    Ok(())
}

impl Specification {
    fn matches(&self, release: &ReleaseInfo<'_>) -> bool {
        let result = match self.implementation.as_str() {
            "ReleaseTitleSpecification" => {
                regex_matches(text_field(self, "value"), Some(release.title))
            }
            "ReleaseGroupSpecification" => {
                regex_matches(text_field(self, "value"), release.release_group)
            }
            "EditionSpecification" => regex_matches(text_field(self, "value"), release.edition),
            "LanguageSpecification" => {
                let value = integer_field(self, "value").unwrap_or(0) as i32;
                if boolean_field(self, "exceptLanguage").unwrap_or(false) {
                    !release.languages.contains(&value)
                } else {
                    release.languages.contains(&value)
                }
            }
            "SourceSpecification" => {
                integer_field(self, "value").unwrap_or(0) as i32 == release.source.unwrap_or(0)
            }
            "ResolutionSpecification" => {
                integer_field(self, "value").unwrap_or(0) as i32 == release.resolution.unwrap_or(0)
            }
            "QualityModifierSpecification" => {
                integer_field(self, "value").unwrap_or(0) as i32
                    == release.quality_modifier.unwrap_or(0)
            }
            "SizeSpecification" => {
                let min = number_field(self, "min").unwrap_or(0.0) * BYTES_PER_GIB;
                let max = number_field(self, "max").unwrap_or(0.0) * BYTES_PER_GIB;
                let size = release.size_bytes as f64;
                size > min && size <= max
            }
            "IndexerFlagSpecification" => {
                let value = integer_field(self, "value").unwrap_or(0) as i32;
                release
                    .indexer_flags
                    .is_some_and(|flags| flags.contains(&value))
            }
            "ReleaseTypeSpecification" => release_type_field(self)
                .is_some_and(|requested| release.release_type == Some(requested)),
            "YearSpecification" => {
                let year = release.year.filter(|year| *year > 0).or(release.movie_year);
                let min = integer_field(self, "min").unwrap_or(0);
                let max = integer_field(self, "max").unwrap_or(0);
                year.is_some_and(|year| i64::from(year) >= min && i64::from(year) <= max)
            }
            // Unreachable for validated formats. A stored format with an
            // unknown type (written before validation existed) must never
            // match, not even negated, and must not panic.
            _ => return false,
        };
        result != self.negate
    }
}

fn field<'a>(specification: &'a Specification, name: &str) -> Option<&'a Value> {
    specification
        .fields
        .iter()
        .find(|field| field.name == name)
        .map(|field| &field.value)
}

fn text_field<'a>(specification: &'a Specification, name: &str) -> Option<&'a str> {
    field(specification, name).and_then(Value::as_str)
}

fn integer_field(specification: &Specification, name: &str) -> Option<i64> {
    field(specification, name).and_then(Value::as_i64)
}

fn number_field(specification: &Specification, name: &str) -> Option<f64> {
    field(specification, name).and_then(Value::as_f64)
}

fn boolean_field(specification: &Specification, name: &str) -> Option<bool> {
    field(specification, name).and_then(Value::as_bool)
}

/// Escapes a bare `[` inside a character class, plus a leading `]`, so the
/// pattern compiles in `fancy_regex` the way .NET reads it. The stored pattern
/// is never changed.
fn normalized_pattern(pattern: &str) -> String {
    let mut out = String::with_capacity(pattern.len());
    let mut chars = pattern.chars();
    let mut in_class = false;
    let mut class_has_content = false;
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            out.push(ch);
            if let Some(escaped) = chars.next() {
                out.push(escaped);
                if in_class {
                    class_has_content = true;
                }
            }
            continue;
        }
        if in_class {
            match ch {
                '[' => {
                    out.push_str("\\[");
                    class_has_content = true;
                }
                ']' if !class_has_content => {
                    out.push_str("\\]");
                    class_has_content = true;
                }
                ']' => {
                    out.push(ch);
                    in_class = false;
                }
                '^' if !class_has_content => out.push(ch),
                _ => {
                    out.push(ch);
                    class_has_content = true;
                }
            }
        } else if ch == '[' {
            out.push(ch);
            in_class = true;
            class_has_content = false;
        } else {
            out.push(ch);
        }
    }
    out
}

fn regex_matches(pattern: Option<&str>, text: Option<&str>) -> bool {
    let Some(pattern) = pattern.map(str::trim).filter(|pattern| !pattern.is_empty()) else {
        return false;
    };
    let Some(text) = text else {
        return false;
    };
    let pattern = normalized_pattern(pattern);
    Regex::new(&format!("(?i){pattern}"))
        .ok()
        .and_then(|regex| regex.is_match(text).ok())
        .unwrap_or(false)
}

/// Radarr's numeric language id for an ISO 639-1 code (or `"original"` / `"any"`).
#[must_use]
pub fn language_code_id(code: &str) -> Option<i32> {
    Some(match code.trim().to_ascii_lowercase().as_str() {
        "original" => ORIGINAL_LANGUAGE_ID,
        "any" => -1,
        "en" => 1,
        "fr" => 2,
        "es" => 3,
        "de" => 4,
        "it" => 5,
        "da" => 6,
        "nl" => 7,
        "ja" => 8,
        "is" => 9,
        "zh" => 10,
        "ru" => 11,
        "pl" => 12,
        "vi" => 13,
        "sv" => 14,
        "no" | "nb" => 15,
        "fi" => 16,
        "tr" => 17,
        "pt" => 18,
        "el" => 20,
        "ko" => 21,
        "hu" => 22,
        "he" => 23,
        "lt" => 24,
        "cs" => 25,
        "hi" => 26,
        "ro" => 27,
        "th" => 28,
        "bg" => 29,
        "ar" => 31,
        "uk" => 32,
        "fa" => 33,
        "bn" => 34,
        "sk" => 35,
        "lv" => 36,
        "ca" => 38,
        "hr" => 39,
        "sr" => 40,
        "bs" => 41,
        "et" => 42,
        "ta" => 43,
        "id" => 44,
        "te" => 45,
        "mk" => 46,
        "sl" => 47,
        "ml" => 48,
        "kn" => 49,
        "sq" => 50,
        "af" => 51,
        "mr" => 52,
        "tl" => 53,
        "ur" => 54,
        "rm" => 55,
        "mn" => 56,
        "ka" => 57,
        "ga" => 58,
        _ => return None,
    })
}

/// Maps parsed release languages to Radarr language ids. An untagged release
/// counts as the movie's original language (including [`ORIGINAL_LANGUAGE_ID`]);
/// a tagged release that includes the movie's original language also includes
/// [`ORIGINAL_LANGUAGE_ID`].
#[must_use]
pub fn release_language_ids(
    parsed_languages: &[Language],
    original_language: Option<&str>,
) -> Vec<i32> {
    let orig_id = original_language.and_then(language_code_id);
    let mut ids = Vec::new();
    if parsed_languages.is_empty() {
        ids.push(ORIGINAL_LANGUAGE_ID);
        if let Some(id) = orig_id {
            ids.push(id);
        }
        return ids;
    }
    for &lang in parsed_languages {
        if let Some(id) = language_id(lang)
            && !ids.contains(&id)
        {
            ids.push(id);
        }
    }
    if let Some(id) = orig_id
        && ids.contains(&id)
        && !ids.contains(&ORIGINAL_LANGUAGE_ID)
    {
        ids.push(ORIGINAL_LANGUAGE_ID);
    }
    ids
}

/// Maps stored ISO 639-1 language codes (as kept on `movie_files.languages`) to
/// Radarr language ids, with the same original-language rule as
/// [`release_language_ids`].
#[must_use]
pub fn code_language_ids(language_codes: &[String], original_language: Option<&str>) -> Vec<i32> {
    let orig_id = original_language.and_then(language_code_id);
    let mut ids = Vec::new();
    if language_codes.is_empty() {
        ids.push(ORIGINAL_LANGUAGE_ID);
        if let Some(id) = orig_id {
            ids.push(id);
        }
        return ids;
    }
    for code in language_codes {
        if let Some(id) = language_code_id(code)
            && !ids.contains(&id)
        {
            ids.push(id);
        }
    }
    if let Some(id) = orig_id
        && ids.contains(&id)
        && !ids.contains(&ORIGINAL_LANGUAGE_ID)
    {
        ids.push(ORIGINAL_LANGUAGE_ID);
    }
    ids
}

/// Builds a [`ReleaseInfo`] from a release title, its parsed fields, Radarr
/// language ids, size in bytes, indexer flags, and the movie's year.
#[must_use]
pub fn release_info_from_parsed<'a>(
    title: &'a str,
    parsed: &'a ParsedRelease,
    languages: &'a [i32],
    size_bytes: i64,
    indexer_flags: &'a [i32],
    movie_year: Option<i32>,
) -> ReleaseInfo<'a> {
    ReleaseInfo {
        kind: MediaKind::Movie,
        title,
        release_group: parsed.release_group.as_deref(),
        edition: parsed.edition.as_deref(),
        languages,
        source: Some(source_id(parsed.source)),
        resolution: parsed.resolution.map(resolution_id),
        quality_modifier: Some(modifier_id(parsed.modifier)),
        size_bytes,
        indexer_flags: Some(indexer_flags),
        year: parsed.year.map(i32::from),
        movie_year,
        release_type: None,
    }
}

/// The custom formats that match `release`, in the order of `formats`.
pub fn matching_formats<'a>(
    formats: &'a [ScoredFormat],
    release: &'a ReleaseInfo<'_>,
) -> impl Iterator<Item = &'a ScoredFormat> {
    formats
        .iter()
        .filter(move |entry| entry.format.matches(release))
}

/// Sums the scores of every custom format that matches `release`.
#[must_use]
pub fn score_release(formats: &[ScoredFormat], release: &ReleaseInfo<'_>) -> i32 {
    matching_formats(formats, release).fold(0i32, |total, entry| total.saturating_add(entry.score))
}

/// Reads Radarr's field list or the TRaSH guide's field map.
fn deserialize_fields<'de, D>(deserializer: D) -> Result<Vec<Field>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    match value {
        Value::Array(entries) => entries
            .into_iter()
            .map(|entry| serde_json::from_value(entry).map_err(serde::de::Error::custom))
            .collect(),
        Value::Object(entries) => Ok(entries
            .into_iter()
            .map(|(name, value)| Field { name, value })
            .collect()),
        _ => Err(serde::de::Error::custom(
            "fields must be a list of field objects or a map",
        )),
    }
}
