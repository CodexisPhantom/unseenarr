//! The metadata provider trait (docs/08-integrations.md). The rest of the
//! code depends on this trait only; TMDB is the one implementation in V1.

use std::fmt;

use async_trait::async_trait;

/// A movie as a search or a collection lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovieSummary {
    pub tmdb_id: i32,
    pub title: String,
    pub original_title: String,
    /// ISO 639-1 code of the original language, such as `en`. Absent when
    /// the provider sends none.
    pub original_language: Option<String>,
    pub overview: String,
    /// `YYYY-MM-DD`, absent when the movie has no date yet.
    pub release_date: Option<String>,
    /// Path on the provider's image host; the browser loads the image.
    pub poster_path: Option<String>,
}

impl MovieSummary {
    pub fn year(&self) -> Option<i32> {
        self.release_date.as_deref()?.get(..4)?.parse().ok()
    }
}

/// The kind of a release date, with TMDB's numbering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseKind {
    Premiere,
    TheatricalLimited,
    Theatrical,
    Digital,
    Physical,
    Tv,
}

impl ReleaseKind {
    pub fn from_code(code: i64) -> Option<Self> {
        Some(match code {
            1 => Self::Premiere,
            2 => Self::TheatricalLimited,
            3 => Self::Theatrical,
            4 => Self::Digital,
            5 => Self::Physical,
            6 => Self::Tv,
            _ => return None,
        })
    }
}

/// One release date in one country.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseDate {
    /// ISO 3166-1 code.
    pub country: String,
    pub kind: ReleaseKind,
    /// ISO 8601 time stamp, as the provider sends it.
    pub date: String,
    pub certification: Option<String>,
}

/// The collection a movie belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectionRef {
    pub tmdb_id: i32,
    pub name: String,
}

/// One movie with its external ids and release dates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovieDetails {
    pub summary: MovieSummary,
    pub imdb_id: Option<String>,
    pub runtime_minutes: Option<u32>,
    pub status: String,
    pub genres: Vec<String>,
    pub collection: Option<CollectionRef>,
    pub release_dates: Vec<ReleaseDate>,
}

/// The earliest date of each kind that a movie list shows.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct KeyDates {
    pub in_cinemas: Option<String>,
    pub digital: Option<String>,
    pub physical: Option<String>,
}

impl MovieDetails {
    /// The earliest theatrical, digital and physical release over all
    /// countries. Time stamps compare as text because they are ISO 8601 in UTC.
    pub fn key_dates(&self) -> KeyDates {
        let earliest = |kinds: &[ReleaseKind]| {
            self.release_dates
                .iter()
                .filter(|date| kinds.contains(&date.kind))
                .map(|date| date.date.clone())
                .min()
        };
        KeyDates {
            in_cinemas: earliest(&[ReleaseKind::Theatrical, ReleaseKind::TheatricalLimited]),
            digital: earliest(&[ReleaseKind::Digital]),
            physical: earliest(&[ReleaseKind::Physical]),
        }
    }

    /// The status in Radarr's words: `tba`, `announced`, `released` or
    /// `deleted`.
    pub fn radarr_status(&self) -> &'static str {
        match self.status.as_str() {
            "Released" => "released",
            "Post Production" | "In Production" | "Planned" | "Rumored" => "announced",
            "Canceled" => "deleted",
            _ => "tba",
        }
    }
}

/// A collection with its movies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Collection {
    pub tmdb_id: i32,
    pub name: String,
    pub overview: String,
    pub poster_path: Option<String>,
    pub movies: Vec<MovieSummary>,
}

/// Why a provider call failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MetadataError {
    NotFound,
    /// The provider refused the API key.
    Unauthorized,
    /// Still rate limited after the retries.
    RateLimited,
    /// Network failure, server error or an answer that cannot be read.
    Unavailable(String),
}

impl fmt::Display for MetadataError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str("not found"),
            Self::Unauthorized => f.write_str("the metadata provider refused the API key"),
            Self::RateLimited => f.write_str("the metadata provider is rate limiting requests"),
            Self::Unavailable(why) => write!(f, "the metadata provider failed: {why}"),
        }
    }
}

impl std::error::Error for MetadataError {}

#[async_trait]
pub trait MetadataProvider: Send + Sync {
    async fn search(&self, term: &str) -> Result<Vec<MovieSummary>, MetadataError>;
    /// Movies that carry this IMDb id; empty when none does.
    async fn find_by_imdb_id(&self, imdb_id: &str) -> Result<Vec<MovieSummary>, MetadataError>;
    async fn details(&self, tmdb_id: i32) -> Result<MovieDetails, MetadataError>;
    async fn collection(&self, tmdb_id: i32) -> Result<Collection, MetadataError>;
}

/// A show as a search lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShowSummary {
    pub tmdb_id: i32,
    pub tvdb_id: Option<i32>,
    pub title: String,
    pub original_title: String,
    /// ISO 639-1 code of the original language, such as `en`. Absent when
    /// the provider sends none.
    pub original_language: Option<String>,
    pub overview: String,
    /// `YYYY-MM-DD`, absent when the show has no date yet.
    pub first_air_date: Option<String>,
    /// Path on the provider's image host; the browser loads the image.
    pub poster_path: Option<String>,
    /// The genres the search answer names, when it names any.
    pub genres: Vec<String>,
}

impl ShowSummary {
    pub fn year(&self) -> Option<i32> {
        self.first_air_date.as_deref()?.get(..4)?.parse().ok()
    }

    /// The series type to offer for this show: `anime` when it is animated
    /// and its original language is Japanese, else `standard`.
    pub fn proposed_series_type(&self) -> &'static str {
        if is_animated(&self.genres) && is_japanese(self.original_language.as_deref()) {
            "anime"
        } else {
            "standard"
        }
    }
}

/// One season as the show lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeasonSummary {
    /// 0 is the specials.
    pub season_number: i32,
    pub title: String,
    pub overview: String,
    pub air_date: Option<String>,
    pub poster_path: Option<String>,
    pub episode_count: u32,
}

/// One show with its external ids and season list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShowDetails {
    pub summary: ShowSummary,
    pub tvdb_id: Option<i32>,
    pub imdb_id: Option<String>,
    pub status: String,
    pub runtime_minutes: Option<u32>,
    pub network: Option<String>,
    pub genres: Vec<String>,
    /// Keyword names from the provider, such as TMDB's `anime` keyword.
    pub keywords: Vec<String>,
    /// Other titles the provider knows for the show, such as a romaji title
    /// or a translated title.
    pub alternative_titles: Vec<String>,
    pub seasons: Vec<SeasonSummary>,
}

impl ShowDetails {
    /// The status as the library stores it: `continuing`, `ended` or
    /// `upcoming`.
    pub fn show_status(&self) -> &'static str {
        match self.status.as_str() {
            "Returning Series" => "continuing",
            "Ended" | "Canceled" => "ended",
            _ => "upcoming",
        }
    }

    /// The series type to offer for this show: `anime` when it is animated
    /// with Japanese as its original language or it carries the TMDB
    /// keyword `anime`, else `standard`.
    pub fn proposed_series_type(&self) -> &'static str {
        let animated_japanese =
            is_animated(&self.genres) && is_japanese(self.summary.original_language.as_deref());
        let anime_keyword = self
            .keywords
            .iter()
            .any(|keyword| keyword.eq_ignore_ascii_case("anime"));
        if animated_japanese || anime_keyword {
            "anime"
        } else {
            "standard"
        }
    }
}

/// Whether a provider alias is specific enough to match a release title.
/// Aliases with fewer than three letters or digits after normalization are
/// skipped: they match too many unrelated names.
pub fn usable_alias(title: &str) -> bool {
    crate::naming::normalize_title(title).chars().count() >= 3
}

fn is_animated(genres: &[String]) -> bool {
    genres
        .iter()
        .any(|genre| genre.eq_ignore_ascii_case("animation"))
}

fn is_japanese(code: Option<&str>) -> bool {
    matches!(
        code.map(str::to_ascii_lowercase).as_deref(),
        Some("ja" | "jpn" | "japanese")
    )
}

/// One episode of a season.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EpisodeDetails {
    pub tmdb_id: i32,
    pub tvdb_id: Option<i32>,
    pub episode_number: i32,
    /// The running count of regular episodes across seasons, when the
    /// provider gives one. TVDB sends it as `absoluteNumber`; TMDB has no
    /// absolute number, so its client leaves this `None` and the stored
    /// value is derived from the season order instead (docs/03).
    pub absolute_number: Option<i32>,
    pub title: String,
    pub overview: String,
    pub air_date: Option<String>,
    pub runtime_minutes: Option<u32>,
}

/// One season with its episodes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeasonDetails {
    pub season_number: i32,
    pub episodes: Vec<EpisodeDetails>,
}

#[async_trait]
pub trait TvMetadataProvider: Send + Sync {
    async fn search_shows(&self, term: &str) -> Result<Vec<ShowSummary>, MetadataError>;
    /// Shows that carry this IMDb id; empty when none does.
    async fn find_shows_by_imdb_id(&self, imdb_id: &str)
    -> Result<Vec<ShowSummary>, MetadataError>;
    /// Shows that carry this TheTVDB id; empty when none does.
    async fn find_shows_by_tvdb_id(&self, tvdb_id: i32) -> Result<Vec<ShowSummary>, MetadataError>;
    async fn show_details(&self, tmdb_id: i32) -> Result<ShowDetails, MetadataError>;
    async fn season(
        &self,
        tmdb_id: i32,
        season_number: i32,
    ) -> Result<SeasonDetails, MetadataError>;
    async fn show_details_by_tvdb_id(&self, tvdb_id: i32) -> Result<ShowDetails, MetadataError> {
        let hits = self.find_shows_by_tvdb_id(tvdb_id).await?;
        let first = hits.first().ok_or(MetadataError::NotFound)?;
        if first.tmdb_id == 0 {
            return Err(MetadataError::NotFound);
        }
        self.show_details(first.tmdb_id).await
    }
    async fn season_by_tvdb_id(
        &self,
        tvdb_id: i32,
        season_number: i32,
    ) -> Result<SeasonDetails, MetadataError> {
        let hits = self.find_shows_by_tvdb_id(tvdb_id).await?;
        let first = hits.first().ok_or(MetadataError::NotFound)?;
        if first.tmdb_id == 0 {
            return Err(MetadataError::NotFound);
        }
        self.season(first.tmdb_id, season_number).await
    }
}

pub struct OrderedTvProviders {
    pub providers: Vec<Box<dyn TvMetadataProvider>>,
}

#[async_trait]
impl TvMetadataProvider for OrderedTvProviders {
    async fn search_shows(&self, term: &str) -> Result<Vec<ShowSummary>, MetadataError> {
        let mut last_err: Option<MetadataError> = None;
        let mut saw_empty = false;
        for provider in &self.providers {
            match provider.search_shows(term).await {
                Ok(found) if !found.is_empty() => return Ok(found),
                Ok(_) => saw_empty = true,
                Err(error) => last_err = Some(error),
            }
        }
        if saw_empty {
            return Ok(Vec::new());
        }
        Err(last_err.unwrap_or(MetadataError::NotFound))
    }

    async fn find_shows_by_imdb_id(
        &self,
        imdb_id: &str,
    ) -> Result<Vec<ShowSummary>, MetadataError> {
        let mut last_err: Option<MetadataError> = None;
        let mut saw_empty = false;
        for provider in &self.providers {
            match provider.find_shows_by_imdb_id(imdb_id).await {
                Ok(found) if !found.is_empty() => return Ok(found),
                Ok(_) => saw_empty = true,
                Err(error) => last_err = Some(error),
            }
        }
        if saw_empty {
            return Ok(Vec::new());
        }
        Err(last_err.unwrap_or(MetadataError::NotFound))
    }

    async fn find_shows_by_tvdb_id(&self, tvdb_id: i32) -> Result<Vec<ShowSummary>, MetadataError> {
        let mut last_err: Option<MetadataError> = None;
        let mut saw_empty = false;
        for provider in &self.providers {
            match provider.find_shows_by_tvdb_id(tvdb_id).await {
                Ok(found) if !found.is_empty() => return Ok(found),
                Ok(_) => saw_empty = true,
                Err(error) => last_err = Some(error),
            }
        }
        if saw_empty {
            return Ok(Vec::new());
        }
        Err(last_err.unwrap_or(MetadataError::NotFound))
    }

    async fn show_details(&self, tmdb_id: i32) -> Result<ShowDetails, MetadataError> {
        let mut last_err: Option<MetadataError> = None;
        for provider in &self.providers {
            match provider.show_details(tmdb_id).await {
                Ok(details) => return Ok(details),
                Err(error) => last_err = Some(error),
            }
        }
        Err(last_err.unwrap_or(MetadataError::NotFound))
    }

    async fn season(
        &self,
        tmdb_id: i32,
        season_number: i32,
    ) -> Result<SeasonDetails, MetadataError> {
        let mut last_err: Option<MetadataError> = None;
        for provider in &self.providers {
            match provider.season(tmdb_id, season_number).await {
                Ok(details) => return Ok(details),
                Err(error) => last_err = Some(error),
            }
        }
        Err(last_err.unwrap_or(MetadataError::NotFound))
    }

    async fn show_details_by_tvdb_id(&self, tvdb_id: i32) -> Result<ShowDetails, MetadataError> {
        let mut last_err: Option<MetadataError> = None;
        for provider in &self.providers {
            match provider.show_details_by_tvdb_id(tvdb_id).await {
                Ok(details) => return Ok(details),
                Err(error) => last_err = Some(error),
            }
        }
        Err(last_err.unwrap_or(MetadataError::NotFound))
    }

    async fn season_by_tvdb_id(
        &self,
        tvdb_id: i32,
        season_number: i32,
    ) -> Result<SeasonDetails, MetadataError> {
        let mut last_err: Option<MetadataError> = None;
        for provider in &self.providers {
            match provider.season_by_tvdb_id(tvdb_id, season_number).await {
                Ok(details) => return Ok(details),
                Err(error) => last_err = Some(error),
            }
        }
        Err(last_err.unwrap_or(MetadataError::NotFound))
    }
}

/// What the user typed into a lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LookupTerm {
    Text(String),
    Tmdb(i32),
    /// Lower case, `tt` and digits.
    Imdb(String),
    Tvdb(i32),
}

/// A lookup term that is empty or has a malformed id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TermError {
    Empty,
    TmdbId,
    ImdbId,
    TvdbId,
}

impl fmt::Display for TermError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Empty => "must not be empty",
            Self::TmdbId => "needs a number after `tmdb:`, for example `tmdb:603`",
            Self::ImdbId => "needs an id like `tt0133093` after `imdb:`",
            Self::TvdbId => "needs a number after `tvdb:`, for example `tvdb:81189`",
        })
    }
}

impl std::error::Error for TermError {}

/// Reads plain text, `tmdb:123` or `imdb:tt123`. The prefixes ignore case.
pub fn parse_term(term: &str) -> Result<LookupTerm, TermError> {
    let term = term.trim();
    if term.is_empty() {
        return Err(TermError::Empty);
    }
    let prefixed = |prefix: &str| {
        term.get(..prefix.len())
            .filter(|head| head.eq_ignore_ascii_case(prefix))
            .map(|_| term[prefix.len()..].trim())
    };
    if let Some(id) = prefixed("tmdb:") {
        let id = id.parse::<i32>().ok().filter(|id| *id > 0);
        return id.map(LookupTerm::Tmdb).ok_or(TermError::TmdbId);
    }
    if let Some(id) = prefixed("imdb:") {
        let id = id.to_ascii_lowercase();
        let digits = id.strip_prefix("tt").unwrap_or_default();
        let valid = !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit());
        return if valid {
            Ok(LookupTerm::Imdb(id))
        } else {
            Err(TermError::ImdbId)
        };
    }
    if let Some(id) = prefixed("tvdb:") {
        let id = id.parse::<i32>().ok().filter(|id| *id > 0);
        return id.map(LookupTerm::Tvdb).ok_or(TermError::TvdbId);
    }
    Ok(LookupTerm::Text(term.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn details(status: &str, dates: &[(ReleaseKind, &str)]) -> MovieDetails {
        MovieDetails {
            summary: MovieSummary {
                tmdb_id: 1,
                title: "T".into(),
                original_title: "T".into(),
                original_language: None,
                overview: String::new(),
                release_date: None,
                poster_path: None,
            },
            imdb_id: None,
            runtime_minutes: None,
            status: status.into(),
            genres: vec![],
            collection: None,
            release_dates: dates
                .iter()
                .map(|(kind, date)| ReleaseDate {
                    country: "US".into(),
                    kind: *kind,
                    date: (*date).into(),
                    certification: None,
                })
                .collect(),
        }
    }

    #[test]
    fn key_dates_are_the_earliest_per_kind() {
        let found = details(
            "Released",
            &[
                (ReleaseKind::Theatrical, "1999-04-02T00:00:00.000Z"),
                (ReleaseKind::TheatricalLimited, "1999-03-31T00:00:00.000Z"),
                (ReleaseKind::Premiere, "1999-03-01T00:00:00.000Z"),
                (ReleaseKind::Digital, "2000-01-01T00:00:00.000Z"),
                (ReleaseKind::Digital, "1999-12-01T00:00:00.000Z"),
            ],
        )
        .key_dates();
        assert_eq!(
            found.in_cinemas.as_deref(),
            Some("1999-03-31T00:00:00.000Z")
        );
        assert_eq!(found.digital.as_deref(), Some("1999-12-01T00:00:00.000Z"));
        assert_eq!(found.physical, None);
        assert_eq!(details("Released", &[]).key_dates(), KeyDates::default());
    }

    #[test]
    fn tmdb_statuses_map_to_radarr_statuses() {
        for (tmdb, radarr) in [
            ("Released", "released"),
            ("Post Production", "announced"),
            ("In Production", "announced"),
            ("Planned", "announced"),
            ("Rumored", "announced"),
            ("Canceled", "deleted"),
            ("", "tba"),
        ] {
            assert_eq!(details(tmdb, &[]).radarr_status(), radarr, "{tmdb}");
        }
    }

    #[test]
    fn reads_the_three_forms() {
        for (input, expected) in [
            ("The Matrix", Ok(LookupTerm::Text("The Matrix".into()))),
            ("  matrix  ", Ok(LookupTerm::Text("matrix".into()))),
            ("tmdb:603", Ok(LookupTerm::Tmdb(603))),
            ("TMDB: 603", Ok(LookupTerm::Tmdb(603))),
            ("imdb:tt0133093", Ok(LookupTerm::Imdb("tt0133093".into()))),
            ("IMDB:TT0133093", Ok(LookupTerm::Imdb("tt0133093".into()))),
            // A title that merely starts like a prefix is text.
            ("tmdbx", Ok(LookupTerm::Text("tmdbx".into()))),
            ("", Err(TermError::Empty)),
            ("   ", Err(TermError::Empty)),
            ("tmdb:", Err(TermError::TmdbId)),
            ("tmdb:abc", Err(TermError::TmdbId)),
            ("tmdb:0", Err(TermError::TmdbId)),
            ("tmdb:-4", Err(TermError::TmdbId)),
            ("tmdb:99999999999", Err(TermError::TmdbId)),
            ("imdb:", Err(TermError::ImdbId)),
            ("imdb:123", Err(TermError::ImdbId)),
            ("imdb:tt", Err(TermError::ImdbId)),
            ("imdb:ttabc", Err(TermError::ImdbId)),
            ("tvdb:81189", Ok(LookupTerm::Tvdb(81189))),
            ("TVDB: 81189", Ok(LookupTerm::Tvdb(81189))),
            ("tvdb:", Err(TermError::TvdbId)),
            ("tvdb:abc", Err(TermError::TvdbId)),
            ("tvdb:0", Err(TermError::TvdbId)),
            ("tvdb:-4", Err(TermError::TvdbId)),
        ] {
            assert_eq!(parse_term(input), expected, "{input:?}");
        }
    }

    #[test]
    fn a_multibyte_title_is_text() {
        assert_eq!(parse_term("é"), Ok(LookupTerm::Text("é".into())));
        assert_eq!(
            parse_term("日本語の映画"),
            Ok(LookupTerm::Text("日本語の映画".into()))
        );
    }

    #[test]
    fn year_comes_from_the_release_date() {
        let mut movie = MovieSummary {
            tmdb_id: 1,
            title: String::new(),
            original_title: String::new(),
            original_language: None,
            overview: String::new(),
            release_date: Some("1999-03-30".into()),
            poster_path: None,
        };
        assert_eq!(movie.year(), Some(1999));
        movie.release_date = None;
        assert_eq!(movie.year(), None);
        movie.release_date = Some("x".into());
        assert_eq!(movie.year(), None);
    }

    #[test]
    fn release_kinds_follow_tmdb_codes() {
        assert_eq!(ReleaseKind::from_code(3), Some(ReleaseKind::Theatrical));
        assert_eq!(ReleaseKind::from_code(4), Some(ReleaseKind::Digital));
        assert_eq!(ReleaseKind::from_code(0), None);
        assert_eq!(ReleaseKind::from_code(7), None);
    }

    fn show_details(language: Option<&str>, genres: &[&str], keywords: &[&str]) -> ShowDetails {
        ShowDetails {
            summary: ShowSummary {
                tmdb_id: 1,
                tvdb_id: None,
                title: "Show".into(),
                original_title: "Show".into(),
                original_language: language.map(str::to_owned),
                overview: String::new(),
                first_air_date: None,
                poster_path: None,
                genres: genres.iter().map(|genre| (*genre).to_owned()).collect(),
            },
            tvdb_id: None,
            imdb_id: None,
            status: String::new(),
            runtime_minutes: None,
            network: None,
            genres: genres.iter().map(|genre| (*genre).to_owned()).collect(),
            keywords: keywords
                .iter()
                .map(|keyword| (*keyword).to_owned())
                .collect(),
            alternative_titles: Vec::new(),
            seasons: Vec::new(),
        }
    }

    #[test]
    fn proposed_series_type_detects_anime() {
        let japanese_animation = show_details(Some("ja"), &["Animation", "Drama"], &[]);
        assert_eq!(japanese_animation.summary.proposed_series_type(), "anime");
        assert_eq!(japanese_animation.proposed_series_type(), "anime");

        let anime_keyword = show_details(Some("en"), &["Drama"], &["Anime"]);
        assert_eq!(anime_keyword.summary.proposed_series_type(), "standard");
        assert_eq!(anime_keyword.proposed_series_type(), "anime");

        let non_japanese_animation = show_details(Some("en"), &["Animation"], &[]);
        assert_eq!(non_japanese_animation.proposed_series_type(), "standard");

        let japanese_drama = show_details(Some("ja"), &["Drama"], &[]);
        assert_eq!(japanese_drama.proposed_series_type(), "standard");

        let unknown = show_details(None, &[], &[]);
        assert_eq!(unknown.proposed_series_type(), "standard");
    }

    #[test]
    fn provider_aliases_need_three_normalized_characters() {
        assert!(!usable_alias(""));
        assert!(!usable_alias("A"));
        assert!(!usable_alias("TV"));
        assert!(!usable_alias("..."));
        assert!(usable_alias("Mob"));
        assert!(usable_alias("The"));
    }

    #[test]
    fn errors_have_text() {
        for error in [
            MetadataError::NotFound,
            MetadataError::Unauthorized,
            MetadataError::RateLimited,
            MetadataError::Unavailable("boom".into()),
        ] {
            assert!(!error.to_string().is_empty());
        }
        for error in [TermError::Empty, TermError::TmdbId, TermError::ImdbId] {
            assert!(!error.to_string().is_empty());
        }
    }
}
