//! Names that Unseenarr derives from movie and show metadata: the naming
//! templates of docs/09-filesystem.md ("Naming templates" and "Naming
//! templates for TV").
//!
//! The engine follows Radarr's and Sonarr's `FileNameBuilder`: the same token
//! syntax (separator and case variants, prefix and suffix inside the braces),
//! the same cleaning of token values and the same trimming of the result. TV
//! templates add the series and episode tokens, number formats after a colon
//! (`{season:00}`) and the multi-episode styles of docs/09. On top of that the
//! result is safe on every platform: characters that Windows forbids,
//! trailing dots and spaces and reserved device names never reach a path, and
//! a rendered name can never leave its root folder.

use std::fmt;
use std::sync::LazyLock;

use regex::{Captures, Regex};
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

#[cfg(test)]
mod tests;

/// Radarr's default movie folder template.
pub const DEFAULT_MOVIE_FOLDER: &str = "{Movie Title} ({Release Year})";
/// Radarr's default movie file template.
pub const DEFAULT_MOVIE_FILE: &str = "{Movie Title} ({Release Year}) {Quality Full}";
/// Sonarr's default show folder template (docs/09-filesystem.md).
pub const DEFAULT_SHOW_FOLDER: &str = "{Series Title}";
/// Sonarr's default season folder template.
pub const DEFAULT_SEASON_FOLDER: &str = "Season {season}";
/// Sonarr's default specials folder template.
pub const DEFAULT_SPECIALS_FOLDER: &str = "Specials";
/// Sonarr's default standard episode file template.
pub const DEFAULT_EPISODE_STANDARD: &str =
    "{Series Title} - S{season:00}E{episode:00} - {Episode Title} {Quality Full}";
/// Sonarr's default daily episode file template.
pub const DEFAULT_EPISODE_DAILY: &str =
    "{Series Title} - {Air-Date} - {Episode Title} {Quality Full}";
/// Sonarr's default anime episode file template. It has no absolute number.
pub const DEFAULT_EPISODE_ANIME: &str =
    "{Series Title} - S{season:00}E{episode:00} - {Episode Title} {Quality Full}";
/// The longest name a rendered episode file may have, in bytes (docs/09).
/// Only the episode title is shortened to fit, and it then ends in `...`.
pub const MAX_EPISODE_FILE_BYTES: usize = 255;
/// Stands in for the `...` of a shortened episode title while the name is
/// cleaned (see [`NamingConfig::episode_file`]).
const ELLIPSIS_PLACEHOLDER: char = '\u{E000}';
/// What `{Release Group}` renders when the file has no group and the token
/// has no prefix or suffix. Radarr writes its own name here.
pub const UNKNOWN_RELEASE_GROUP: &str = "Unseenarr";

/// How Radarr's "colon replacement" setting writes a `:` in a name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColonReplacement {
    /// `A: B` becomes `A B`.
    Delete,
    /// `A: B` becomes `A- B`.
    Dash,
    /// `A: B` becomes `A - B`; `A:B` becomes `A -B`.
    SpaceDash,
    /// `A: B` becomes `A - B`; `A:B` becomes `A - B`.
    SpaceDashSpace,
    /// `A: B` becomes `A - B`; `A:B` becomes `A-B`. Radarr's default.
    #[default]
    Smart,
}

impl ColonReplacement {
    pub const ALL: [Self; 5] = [
        Self::Delete,
        Self::Dash,
        Self::SpaceDash,
        Self::SpaceDashSpace,
        Self::Smart,
    ];

    /// The name in the API (the same words as Radarr's JSON, in camel case).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Delete => "delete",
            Self::Dash => "dash",
            Self::SpaceDash => "spaceDash",
            Self::SpaceDashSpace => "spaceDashSpace",
            Self::Smart => "smart",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|value| value.as_str() == text)
    }
}

/// How a file covering several episodes writes their numbers (docs/09).
/// The examples use episodes 1 to 3 of season 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MultiEpisodeStyle {
    /// `S01E01-02-03`
    Extend,
    /// The whole `S01E01` pattern once per episode: `S01E01S01E02S01E03`
    Duplicate,
    /// `S01E01E02E03`
    Repeat,
    /// `S01E01-E02-E03`
    Scene,
    /// `S01E01-03`
    Range,
    /// `S01E01-E03`. The Sonarr default.
    #[default]
    PrefixedRange,
}

impl MultiEpisodeStyle {
    pub const ALL: [Self; 6] = [
        Self::Extend,
        Self::Duplicate,
        Self::Repeat,
        Self::Scene,
        Self::Range,
        Self::PrefixedRange,
    ];

    /// The name in the settings table and the API (docs/10-configuration.md).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Extend => "extend",
            Self::Duplicate => "duplicate",
            Self::Repeat => "repeat",
            Self::Scene => "scene",
            Self::Range => "range",
            Self::PrefixedRange => "prefixed_range",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|value| value.as_str() == text)
    }
}

/// The naming settings (docs/10-configuration.md). The TV templates share
/// `replace_illegal_characters` and `colon_replacement` with the movies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamingConfig {
    pub movie_folder: String,
    pub movie_file: String,
    /// Off: an imported file keeps its original name.
    pub rename_movies: bool,
    pub show_folder: String,
    pub season_folder: String,
    pub specials_folder: String,
    pub episode_standard: String,
    pub episode_daily: String,
    pub episode_anime: String,
    pub multi_episode_style: MultiEpisodeStyle,
    /// Off: an imported episode file keeps its original name.
    pub rename_episodes: bool,
    /// Off: illegal characters are removed instead of replaced.
    pub replace_illegal_characters: bool,
    pub colon_replacement: ColonReplacement,
}

impl Default for NamingConfig {
    fn default() -> Self {
        Self {
            movie_folder: DEFAULT_MOVIE_FOLDER.to_owned(),
            movie_file: DEFAULT_MOVIE_FILE.to_owned(),
            rename_movies: false,
            show_folder: DEFAULT_SHOW_FOLDER.to_owned(),
            season_folder: DEFAULT_SEASON_FOLDER.to_owned(),
            specials_folder: DEFAULT_SPECIALS_FOLDER.to_owned(),
            episode_standard: DEFAULT_EPISODE_STANDARD.to_owned(),
            episode_daily: DEFAULT_EPISODE_DAILY.to_owned(),
            episode_anime: DEFAULT_EPISODE_ANIME.to_owned(),
            multi_episode_style: MultiEpisodeStyle::default(),
            rename_episodes: false,
            replace_illegal_characters: true,
            colon_replacement: ColonReplacement::default(),
        }
    }
}

/// What the show tokens read: the show itself, without an episode.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SeriesFacts {
    pub title: String,
    pub imdb_id: Option<String>,
    /// `0` renders as `0`, as `{TmdbId}` does for a movie.
    pub tvdb_id: i32,
    pub tmdb_id: i32,
    /// `0` renders as nothing.
    pub year: i32,
}

/// What the movie tokens read.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MovieFacts {
    pub title: String,
    pub original_title: Option<String>,
    /// `0` renders as nothing.
    pub year: i32,
    pub collection: Option<String>,
    pub imdb_id: Option<String>,
    pub tmdb_id: i32,
}

/// The quality of a file as `{Quality ...}` shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QualityFacts {
    /// The title of the quality definition, for example `Bluray-1080p`.
    pub title: String,
    /// The revision: 2 and up is a proper or repack.
    pub version: u8,
}

/// The `{MediaInfo ...}` values as text, in Radarr's spelling (`x264`,
/// `DTS`, `5.1`, `HDR10`). Until a media probe exists (docs/09, open
/// question) the caller fills them from the release name.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MediaFacts {
    pub video_codec: String,
    pub audio_codec: String,
    pub audio_channels: String,
    pub video_dynamic_range_type: String,
    pub three_d: bool,
}

/// A custom format that matched the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomFormatFacts {
    pub name: String,
    /// The format's `includeWhenRenaming` flag. Only these show in
    /// `{Custom Formats}`.
    pub include_when_renaming: bool,
}

/// What the file tokens read. The movie folder has no file.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FileFacts {
    pub quality: Option<QualityFacts>,
    pub media: Option<MediaFacts>,
    pub release_group: Option<String>,
    pub edition: Option<String>,
    /// The release name the file came from.
    pub scene_name: Option<String>,
    /// The name of the file on disk, without the extension.
    pub original_file_name: Option<String>,
    pub custom_formats: Vec<CustomFormatFacts>,
}

/// Why a template cannot be saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TemplateError {
    /// Nothing is left of the template.
    Empty,
    /// The text between braces is not a token of this version.
    UnknownToken(String),
    /// A `:` option this token does not take (`{Movie Title:30}` on a movie
    /// template, `{season:abc}` on a TV template).
    UnsupportedModifier(String),
}

impl fmt::Display for TemplateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("must not be empty"),
            Self::UnknownToken(text) => write!(f, "has an unknown token {text}"),
            Self::UnsupportedModifier(text) => {
                write!(f, "uses {text}, but the `:` options are not supported")
            }
        }
    }
}

impl std::error::Error for TemplateError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Token {
    MovieTitle,
    MovieCleanTitle,
    MovieTitleThe,
    MovieOriginalTitle,
    MovieTitleFirstCharacter,
    MovieCollection,
    ReleaseYear,
    ImdbId,
    TmdbId,
    TvdbId,
    QualityFull,
    QualityTitle,
    MediaInfoSimple,
    MediaInfoVideoCodec,
    MediaInfoAudioCodec,
    MediaInfoAudioChannels,
    MediaInfoVideoDynamicRangeType,
    MediaInfo3d,
    ReleaseGroup,
    EditionTags,
    OriginalTitle,
    OriginalFilename,
    CustomFormats,
    SeriesTitle,
    SeriesCleanTitle,
    SeriesTitleYear,
    SeriesCleanTitleYear,
    SeriesTitleWithoutYear,
    SeriesTitleThe,
    SeriesTitleTheYear,
    SeriesTitleFirstCharacter,
    SeriesYear,
    Season,
    Episode,
    Absolute,
    AirDate,
    EpisodeTitle,
    EpisodeCleanTitle,
}

impl Token {
    /// The tokens a movie folder or file template may hold (docs/09).
    fn is_movie(self) -> bool {
        matches!(
            self,
            Self::MovieTitle
                | Self::MovieCleanTitle
                | Self::MovieTitleThe
                | Self::MovieOriginalTitle
                | Self::MovieTitleFirstCharacter
                | Self::MovieCollection
                | Self::ReleaseYear
                | Self::ImdbId
                | Self::TmdbId
                | Self::QualityFull
                | Self::QualityTitle
                | Self::MediaInfoSimple
                | Self::MediaInfoVideoCodec
                | Self::MediaInfoAudioCodec
                | Self::MediaInfoAudioChannels
                | Self::MediaInfoVideoDynamicRangeType
                | Self::MediaInfo3d
                | Self::ReleaseGroup
                | Self::EditionTags
                | Self::OriginalTitle
                | Self::OriginalFilename
                | Self::CustomFormats
        )
    }

    /// The tokens a show, season or episode template may hold (docs/09).
    fn is_tv(self) -> bool {
        matches!(
            self,
            Self::SeriesTitle
                | Self::SeriesCleanTitle
                | Self::SeriesTitleYear
                | Self::SeriesCleanTitleYear
                | Self::SeriesTitleWithoutYear
                | Self::SeriesTitleThe
                | Self::SeriesTitleTheYear
                | Self::SeriesTitleFirstCharacter
                | Self::SeriesYear
                | Self::Season
                | Self::Episode
                | Self::Absolute
                | Self::AirDate
                | Self::EpisodeTitle
                | Self::EpisodeCleanTitle
                | Self::ImdbId
                | Self::TvdbId
                | Self::TmdbId
                | Self::QualityFull
                | Self::QualityTitle
                | Self::MediaInfoSimple
                | Self::MediaInfoVideoCodec
                | Self::MediaInfoAudioCodec
                | Self::MediaInfoAudioChannels
                | Self::MediaInfoVideoDynamicRangeType
                | Self::MediaInfo3d
                | Self::ReleaseGroup
                | Self::EditionTags
                | Self::OriginalTitle
                | Self::OriginalFilename
                | Self::CustomFormats
        )
    }

    /// The tokens that take a number format after a colon: the format is a
    /// run of `0` characters and gives the width (`{season:00}` is `01`).
    fn is_numeric(self) -> bool {
        matches!(self, Self::Season | Self::Episode | Self::Absolute)
    }
}

/// Radarr compares token names without case and without the separators
/// `- . _` and space, so `{Movie.Title}`, `{movie_title}` and `{MovieTitle}`
/// are one token.
const TOKENS: [(&str, Token); 38] = [
    ("movietitle", Token::MovieTitle),
    ("moviecleantitle", Token::MovieCleanTitle),
    ("movietitlethe", Token::MovieTitleThe),
    ("movieoriginaltitle", Token::MovieOriginalTitle),
    ("movietitlefirstcharacter", Token::MovieTitleFirstCharacter),
    ("moviecollection", Token::MovieCollection),
    ("releaseyear", Token::ReleaseYear),
    ("imdbid", Token::ImdbId),
    ("tmdbid", Token::TmdbId),
    ("qualityfull", Token::QualityFull),
    ("qualitytitle", Token::QualityTitle),
    ("mediainfosimple", Token::MediaInfoSimple),
    ("mediainfovideocodec", Token::MediaInfoVideoCodec),
    ("mediainfoaudiocodec", Token::MediaInfoAudioCodec),
    ("mediainfoaudiochannels", Token::MediaInfoAudioChannels),
    (
        "mediainfovideodynamicrangetype",
        Token::MediaInfoVideoDynamicRangeType,
    ),
    ("mediainfo3d", Token::MediaInfo3d),
    ("releasegroup", Token::ReleaseGroup),
    ("editiontags", Token::EditionTags),
    ("originaltitle", Token::OriginalTitle),
    ("originalfilename", Token::OriginalFilename),
    ("customformats", Token::CustomFormats),
    ("tvdbid", Token::TvdbId),
    ("seriestitle", Token::SeriesTitle),
    ("seriescleantitle", Token::SeriesCleanTitle),
    ("seriestitleyear", Token::SeriesTitleYear),
    ("seriescleantitleyear", Token::SeriesCleanTitleYear),
    ("seriestitlewithoutyear", Token::SeriesTitleWithoutYear),
    ("seriestitlethe", Token::SeriesTitleThe),
    ("seriestitletheyear", Token::SeriesTitleTheYear),
    (
        "seriestitlefirstcharacter",
        Token::SeriesTitleFirstCharacter,
    ),
    ("seriesyear", Token::SeriesYear),
    ("season", Token::Season),
    ("episode", Token::Episode),
    ("absolute", Token::Absolute),
    ("airdate", Token::AirDate),
    ("episodetitle", Token::EpisodeTitle),
    ("episodecleantitle", Token::EpisodeCleanTitle),
];

impl Token {
    fn find(written: &str) -> Option<Self> {
        let key: String = written
            .chars()
            .filter(|c| !matches!(c, '-' | ' ' | '.' | '_'))
            .flat_map(char::to_lowercase)
            .collect();
        TOKENS
            .iter()
            .find_map(|(name, token)| (*name == key).then_some(*token))
    }
}

/// Radarr's `TitleRegex`. The optional `tag` is what makes
/// `{imdb-{ImdbId}}` and `{{Edition Tags}}` work: braces in the prefix and
/// suffix are kept when the value is not empty and dropped with it when it is.
static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)(?P<tag>\{[-{ ._\[(]*(?:imdb(?:id)?-|edition-))?",
        r"\{(?P<prefix>[-{ ._\[(]*)",
        r"(?P<token>[a-z0-9]+(?:(?P<separator>[- ._]+)[a-z0-9]+)?)",
        r"(?::(?P<modifier>[ ,a-z0-9|+-]*[,a-z0-9|+]))?",
        r"(?P<suffix>[-} ._)\]]*)\}",
    ))
    .expect("static regex is valid")
});

/// A `{...}` group the token regex did not take: a typo, not a token.
static LEFTOVER_GROUP: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{[^{}]*\}").expect("static regex is valid"));

static TITLE_PREFIX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(The|An|A) (.*?)((?: *\([^)]+\))*)$").expect("static regex is valid")
});

static ORDINAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)((?:\b|_)\d{1,3}(?:st|th|rd|nd|mm)(?:\b|_))").expect("static regex is valid")
});

static EDITION_ACRONYM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)((?:\b|_)(?:IMAX|3D|SDR|HDR|DV)(?:\b|_))").expect("static regex is valid")
});

/// Checks that a movie template holds only movie tokens and no `:` option.
/// Run it before a template is saved; [`NamingConfig::movie_folder`] and
/// [`NamingConfig::movie_file`] render an unknown token as nothing, as
/// Radarr does.
pub fn validate_template(template: &str) -> Result<(), TemplateError> {
    validate(template, false)
}

/// Checks that a TV template (show folder, season folder or episode file)
/// holds only TV tokens. The number tokens also take a `:` format: a run of
/// `0` characters for the width, as in `{season:00}`. Any other `:` option
/// is refused. Run it before a template is saved; the render methods show
/// an unknown token as nothing, as Sonarr does.
pub fn validate_tv_template(template: &str) -> Result<(), TemplateError> {
    validate(template, true)
}

fn validate(template: &str, tv: bool) -> Result<(), TemplateError> {
    if components(template).all(|part| part.trim().is_empty()) {
        return Err(TemplateError::Empty);
    }
    let mut end = 0;
    for caps in TOKEN.captures_iter(template) {
        let whole = caps.get(0).expect("group 0 always exists");
        check_gap(&template[end..whole.start()])?;
        end = whole.end();
        let allowed = |token: Token| if tv { token.is_tv() } else { token.is_movie() };
        let Some(token) = Token::find(&caps["token"]).filter(|found| allowed(*found)) else {
            return Err(TemplateError::UnknownToken(whole.as_str().to_owned()));
        };
        if let Some(modifier) = caps.name("modifier") {
            let text = modifier.as_str();
            let number_format =
                tv && token.is_numeric() && !text.is_empty() && text.chars().all(|c| c == '0');
            if !number_format {
                return Err(TemplateError::UnsupportedModifier(
                    whole.as_str().to_owned(),
                ));
            }
        }
    }
    check_gap(&template[end..])
}

fn check_gap(text: &str) -> Result<(), TemplateError> {
    match LEFTOVER_GROUP.find(text) {
        Some(group) => Err(TemplateError::UnknownToken(group.as_str().to_owned())),
        None => Ok(()),
    }
}

/// The path parts of a template. Radarr splits before it replaces tokens, so
/// a `/` inside a value never makes a folder.
fn components(template: &str) -> impl Iterator<Item = &str> {
    template.split(['\\', '/']).filter(|part| !part.is_empty())
}

impl NamingConfig {
    /// The folder of a movie, relative to its root folder. Parts are joined
    /// with `/`. Empty when nothing is left of the template.
    pub fn movie_folder(&self, movie: &MovieFacts) -> String {
        let facts = RenderFacts {
            movie: Some(movie),
            ..RenderFacts::default()
        };
        self.render_template(&self.movie_folder, &facts, false)
    }

    /// The file name of a movie without its extension. Not affected by
    /// `rename_movies`: that setting decides whether the caller uses it.
    pub fn movie_file(&self, movie: &MovieFacts, file: &FileFacts) -> String {
        let facts = RenderFacts {
            movie: Some(movie),
            file: Some(file),
            ..RenderFacts::default()
        };
        self.render_template(&self.movie_file, &facts, true)
    }

    /// The folder of a show, relative to its root folder. Empty when nothing
    /// is left of the template.
    pub fn show_folder(&self, series: &SeriesFacts) -> String {
        let facts = RenderFacts {
            series: Some(series),
            ..RenderFacts::default()
        };
        self.render_template(&self.show_folder, &facts, false)
    }

    /// The season folder of an episode file, relative to the show folder:
    /// the season folder template, the specials folder template for season
    /// 0, and nothing when the show has season folders turned off.
    pub fn season_folder(&self, series: &SeriesFacts, season_folders: bool, season: i32) -> String {
        if !season_folders {
            return String::new();
        }
        let template = if season == 0 {
            &self.specials_folder
        } else {
            &self.season_folder
        };
        let facts = RenderFacts {
            series: Some(series),
            season: Some(season),
            ..RenderFacts::default()
        };
        self.render_template(template, &facts, false)
    }

    /// The episode file template for a series type: `daily` and `anime`
    /// have their own, every other type uses the standard one.
    pub fn episode_template(&self, series_type: &str) -> &str {
        match series_type {
            "daily" => &self.episode_daily,
            "anime" => &self.episode_anime,
            _ => &self.episode_standard,
        }
    }

    /// The file name of an episode file without its extension, from the
    /// template for the series type. Not affected by `rename_episodes`:
    /// that setting decides whether the caller uses it. A file covering
    /// several episodes follows `multi_episode_style`, and a name longer
    /// than 255 bytes has its episode title shortened (docs/09). Empty
    /// when nothing is left of the template; the caller decides the
    /// fallback.
    pub fn episode_file(&self, facts: &EpisodeFacts) -> String {
        let rendered = self.render_episode(facts);
        if rendered.len() <= MAX_EPISODE_FILE_BYTES {
            return rendered;
        }
        let joined = episode_titles_joined(facts);
        let mut keep = joined.len();
        while keep > 0 {
            keep = previous_boundary(&joined, keep);
            let mut shortened = facts.clone();
            // The ellipsis rides through the cleaning as one private-use
            // character (same byte length as `...`): three dots in a row
            // would merge into one separator when the name is trimmed.
            shortened.episode_titles = vec![format!("{}{ELLIPSIS_PLACEHOLDER}", &joined[..keep])];
            let rendered = self
                .render_episode(&shortened)
                .replace(ELLIPSIS_PLACEHOLDER, "...");
            if !rendered.is_empty() && rendered.len() <= MAX_EPISODE_FILE_BYTES {
                return rendered;
            }
        }
        truncate_bytes(&rendered, MAX_EPISODE_FILE_BYTES)
    }

    /// The name an import keeps when `rename_movies` or `rename_episodes`
    /// is off: the source file name without its extension, cleaned with the
    /// same rules as a rendered template name. Empty when nothing usable
    /// remains of it.
    pub fn original_file_name(&self, stem: &str) -> String {
        let file = FileFacts {
            original_file_name: Some(stem.to_owned()),
            ..FileFacts::default()
        };
        let movie = MovieFacts::default();
        let facts = RenderFacts {
            movie: Some(&movie),
            file: Some(&file),
            ..RenderFacts::default()
        };
        self.render_template("{Original Filename}", &facts, true)
    }

    /// Renders one episode template. A multi-episode file first expands its
    /// season and episode pattern (the `S{season:00}E{episode:00}` part)
    /// with the configured style, so the style sees the literal text the
    /// template writes around those tokens. Without such a pattern the
    /// episode token itself holds the expanded numbers.
    fn render_episode(&self, facts: &EpisodeFacts) -> String {
        let mut template = self.episode_template(&facts.series_type).to_owned();
        if !facts.absolute_applicable() {
            template = strip_token_runs(&template, |token| token == Token::Absolute);
        }
        if episode_titles_joined(facts).is_empty() {
            // An empty title drops its segment with one separator run, as
            // the hardcoded builder did: `S02E05 - {title} {quality}`
            // keeps no dash before the quality.
            template = strip_token_runs(&template, |token| {
                matches!(token, Token::EpisodeTitle | Token::EpisodeCleanTitle)
            });
        }
        let mut file = facts.file.clone();
        if file.quality.is_none()
            && let Some(title) = &facts.quality_title
        {
            file.quality = Some(QualityFacts {
                title: title.clone(),
                version: 1,
            });
        }
        let mut expanded = false;
        if facts.episodes.len() > 1
            && let Some(text) = self.expand_numbering_segment(&template, facts, &file)
        {
            template = text;
            expanded = true;
        }
        let series = facts.series_facts();
        let render_facts = RenderFacts {
            series: Some(&series),
            episode: Some(facts),
            file: Some(&file),
            multi_episode_style: self.multi_episode_style,
            expand_episode_token: !expanded && facts.episodes.len() > 1,
            ..RenderFacts::default()
        };
        self.render_template(&template, &render_facts, true)
    }

    /// Replaces the pattern from the season token to the episode token
    /// (with the literal run before the season token, such as the `S` in
    /// `S{season:00}`) with the multi-episode form for each run of episodes
    /// in one season, joined with `-` between seasons. `None` when the
    /// template has no season token followed directly by an episode token.
    fn expand_numbering_segment(
        &self,
        template: &str,
        facts: &EpisodeFacts,
        file: &FileFacts,
    ) -> Option<String> {
        let matches: Vec<(usize, usize, Token, String)> = TOKEN
            .captures_iter(template)
            .filter_map(|caps| {
                let whole = caps.get(0)?;
                Some((
                    whole.start(),
                    whole.end(),
                    Token::find(&caps["token"])?,
                    caps.name("modifier")
                        .map_or_else(String::new, |m| m.as_str().to_owned()),
                ))
            })
            .collect();
        let season_at = matches
            .iter()
            .position(|(_, _, token, _)| *token == Token::Season)?;
        let episode_at = season_at + 1;
        let (_, episode_match) = matches.get(episode_at).map(|found| (episode_at, found))?;
        if episode_match.2 != Token::Episode {
            return None;
        }
        let (season_start, season_end, _, _) = matches[season_at];
        let (episode_start, episode_end, _, ref episode_modifier) = matches[episode_at];
        let between = &template[season_end..episode_start];
        let bytes = template.as_bytes();
        let mut segment_start = season_start;
        while segment_start > 0 && bytes[segment_start - 1].is_ascii_alphabetic() {
            segment_start -= 1;
        }
        let segment = &template[segment_start..episode_end];
        let series = facts.series_facts();
        let segment_for = |index: usize| {
            let mut single = facts.clone();
            single.episodes = vec![facts.episodes[index]];
            single.episode_titles =
                vec![facts.episode_titles.get(index).cloned().unwrap_or_default()];
            single.absolute_numbers = vec![facts.absolute_number(index)];
            let render_facts = RenderFacts {
                series: Some(&series),
                episode: Some(&single),
                file: Some(file),
                ..RenderFacts::default()
            };
            self.render_template(segment, &render_facts, true)
        };
        let number_for = |index: usize| format_number(facts.episodes[index].1, episode_modifier);
        let mut groups: Vec<String> = Vec::new();
        let mut start = 0;
        while start < facts.episodes.len() {
            let season = facts.episodes[start].0;
            let mut end = start;
            while end + 1 < facts.episodes.len() && facts.episodes[end + 1].0 == season {
                end += 1;
            }
            let indices: Vec<usize> = (start..=end).collect();
            let first = segment_for(indices[0]);
            let rest = &indices[1..];
            let text = match self.multi_episode_style {
                MultiEpisodeStyle::Extend => rest
                    .iter()
                    .fold(first, |text, i| format!("{text}-{}", number_for(*i))),
                MultiEpisodeStyle::Repeat => rest.iter().fold(first, |text, i| {
                    format!("{text}{between}{}", number_for(*i))
                }),
                MultiEpisodeStyle::Duplicate => indices.iter().map(|i| segment_for(*i)).collect(),
                MultiEpisodeStyle::Scene => rest.iter().fold(first, |text, i| {
                    format!("{text}-{between}{}", number_for(*i))
                }),
                MultiEpisodeStyle::Range => match rest.last() {
                    Some(last) => format!("{first}-{}", number_for(*last)),
                    None => first,
                },
                MultiEpisodeStyle::PrefixedRange => match rest.last() {
                    Some(last) => format!("{first}-{between}{}", number_for(*last)),
                    None => first,
                },
            };
            groups.push(text);
            start = end + 1;
        }
        let mut out = String::with_capacity(template.len());
        out.push_str(&template[..segment_start]);
        out.push_str(&groups.join("-"));
        out.push_str(&template[episode_end..]);
        Some(out)
    }

    fn render_template(&self, template: &str, facts: &RenderFacts<'_>, is_file: bool) -> String {
        let mut facts = *facts;
        facts.multiple_tokens = TOKEN.find_iter(template).count() > 1;
        let parts: Vec<String> = components(template)
            .map(|part| {
                let replaced = TOKEN
                    .replace_all(part, |caps: &Captures| self.replace_token(caps, &facts))
                    .into_owned();
                let replaced = strip_forbidden(&replaced);
                if is_file {
                    file_component(&replaced)
                } else {
                    folder_component(&replaced)
                }
            })
            .map(|part| reserved_device_name(&part))
            .filter(|part| !part.trim().is_empty())
            .collect();
        parts.join("/")
    }

    fn replace_token(&self, caps: &Captures, facts: &RenderFacts<'_>) -> String {
        let token = &caps["token"];
        let group = |name| caps.name(name).map_or("", |m| m.as_str());
        let (tag, prefix, separator, suffix) = (
            group("tag"),
            group("prefix"),
            group("separator"),
            group("suffix"),
        );

        let value = Token::find(token)
            .map(|found| {
                token_value(
                    facts,
                    found,
                    group("modifier"),
                    prefix.is_empty() && suffix.is_empty(),
                )
            })
            .unwrap_or_default();
        let mut text = value.trim().to_owned();

        if token
            .chars()
            .all(|c| !c.is_alphabetic() || c.is_lowercase())
        {
            text = text.to_lowercase();
        } else if token
            .chars()
            .all(|c| !c.is_alphabetic() || c.is_uppercase())
        {
            text = text.to_uppercase();
        }
        if !separator.trim().is_empty() {
            text = text.replace(' ', separator);
        }
        let text = self.clean_file_name(&text);
        if text.trim().is_empty() {
            String::new()
        } else {
            format!("{tag}{prefix}{text}{suffix}")
        }
    }

    /// Radarr's `CleanFileName` for the value of one token.
    fn clean_file_name(&self, name: &str) -> String {
        clean_file_name(
            name,
            self.replace_illegal_characters,
            self.colon_replacement,
        )
    }
}

/// Radarr's `CleanFileName`: the colon rule, then the other illegal
/// characters (`\ /` become `+`, `?` becomes `!`, `*` becomes `-`, `< > | "`
/// go), then leading spaces and dots and trailing spaces go. With `replace`
/// off every one of them is removed.
fn clean_file_name(name: &str, replace: bool, colon: ColonReplacement) -> String {
    let mut result = if !replace {
        name.replace(':', "")
    } else {
        match colon {
            ColonReplacement::Smart => name.replace(": ", " - ").replace(':', "-"),
            ColonReplacement::Delete => name.replace(':', ""),
            ColonReplacement::Dash => name.replace(':', "-"),
            ColonReplacement::SpaceDash => name.replace(':', " -"),
            ColonReplacement::SpaceDashSpace => name.replace(':', " - "),
        }
    };
    for (bad, good) in [
        ('\\', "+"),
        ('/', "+"),
        ('<', ""),
        ('>', ""),
        ('?', "!"),
        ('*', "-"),
        ('|', ""),
        ('"', ""),
    ] {
        result = result.replace(bad, if replace { good } else { "" });
    }
    result
        .trim_start_matches([' ', '.'])
        .trim_end_matches(' ')
        .to_owned()
}

/// Removes what no platform accepts in a name, from the literal parts of a
/// template too (token values are clean already). Radarr leaves a literal
/// `:` in a template alone; Windows cannot hold it.
fn strip_forbidden(text: &str) -> String {
    text.chars()
        .filter(|c| {
            !matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*' | '/' | '\\') && !c.is_control()
        })
        .collect()
}

/// `([- ._])\1+` becomes the one character.
fn collapse_separators(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut previous = None;
    for c in text.chars() {
        if matches!(c, '-' | ' ' | '.' | '_') && previous == Some(c) {
            continue;
        }
        out.push(c);
        previous = Some(c);
    }
    out
}

/// A part of a file name: trimmed, repeated separators merged, separators at
/// the end removed (which also removes trailing dots and spaces).
fn file_component(text: &str) -> String {
    collapse_separators(text.trim())
        .trim_end_matches(['-', ' ', '.', '_'])
        .to_owned()
}

/// A part of a folder name, as Radarr's `CleanFolderName`.
fn folder_component(text: &str) -> String {
    collapse_separators(text)
        .trim_matches([' ', '.'])
        .to_owned()
}

/// Windows cannot hold a file or folder named like a device (`CON`,
/// `NUL.txt`). Radarr writes `Con_Game` for `Con.Game`; a name that is the
/// device name alone gets a `_` after it.
fn reserved_device_name(part: &str) -> String {
    let (stem, rest) = match part.split_once('.') {
        Some((stem, rest)) => (stem, Some(rest)),
        None => (part, None),
    };
    let lower = stem.trim_end().to_ascii_lowercase();
    let numbered = |prefix: &str| {
        lower
            .strip_prefix(prefix)
            .is_some_and(|digit| matches!(digit.as_bytes(), [b'1'..=b'9']))
    };
    let reserved = matches!(lower.as_str(), "aux" | "con" | "nul" | "prn")
        || numbered("com")
        || numbered("lpt");
    match (reserved, rest) {
        (false, _) => part.to_owned(),
        (true, Some(rest)) => format!("{stem}_{rest}"),
        (true, None) => format!("{stem}_"),
    }
}

fn not_blank(text: &Option<String>) -> Option<&str> {
    text.as_deref().filter(|text| !text.trim().is_empty())
}

/// What one render reads. A movie render has `movie`, a show or episode
/// render has `series`, an episode render also has `episode`. `season` is
/// set only for a season folder template, which has no episode.
#[derive(Debug, Clone, Copy, Default)]
struct RenderFacts<'a> {
    movie: Option<&'a MovieFacts>,
    series: Option<&'a SeriesFacts>,
    episode: Option<&'a EpisodeFacts>,
    file: Option<&'a FileFacts>,
    season: Option<i32>,
    multi_episode_style: MultiEpisodeStyle,
    /// Set when no numbering segment was expanded and the episode token
    /// itself must hold the numbers of every covered episode.
    expand_episode_token: bool,
    /// Radarr leaves `{Original Filename}` empty when the template has more
    /// than one token, so the new name cannot contain itself.
    multiple_tokens: bool,
}

/// The raw value of a token; empty when the facts have nothing for it.
/// `bare` is true when the token has no prefix and no suffix. `modifier` is
/// the text after the colon, used only by the number tokens.
fn token_value(facts: &RenderFacts<'_>, token: Token, modifier: &str, bare: bool) -> String {
    let movie = facts.movie;
    let series = facts.series;
    let episode = facts.episode;
    let file = facts.file;
    let media = || file.and_then(|f| f.media.as_ref());
    let blank = String::new();
    match token {
        Token::MovieTitle => movie.map_or_else(|| blank.clone(), |m| m.title.clone()),
        Token::MovieCleanTitle => movie.map_or_else(|| blank.clone(), |m| clean_title(&m.title)),
        Token::MovieTitleThe => movie.map_or_else(|| blank.clone(), |m| title_the(&m.title)),
        Token::MovieOriginalTitle => movie
            .and_then(|m| m.original_title.clone())
            .unwrap_or_default(),
        Token::MovieTitleFirstCharacter => movie.map_or_else(
            || blank.clone(),
            |m| title_first_character(&title_the(&m.title)),
        ),
        Token::MovieCollection => movie.and_then(|m| m.collection.clone()).unwrap_or_default(),
        Token::ReleaseYear => match movie {
            Some(m) if m.year != 0 => m.year.to_string(),
            _ => blank.clone(),
        },
        Token::SeriesTitle => series.map_or_else(|| blank.clone(), |s| s.title.clone()),
        Token::SeriesCleanTitle => series.map_or_else(|| blank.clone(), |s| clean_title(&s.title)),
        Token::SeriesTitleYear => {
            series.map_or_else(|| blank.clone(), |s| title_year(&s.title, s.year))
        }
        Token::SeriesCleanTitleYear => series.map_or_else(
            || blank.clone(),
            |s| title_year(&clean_title(&s.title), s.year),
        ),
        Token::SeriesTitleWithoutYear => {
            series.map_or_else(|| blank.clone(), |s| title_without_year(&s.title))
        }
        Token::SeriesTitleThe => series.map_or_else(|| blank.clone(), |s| title_the(&s.title)),
        Token::SeriesTitleTheYear => series.map_or_else(
            || blank.clone(),
            |s| title_year(&title_the(&s.title), s.year),
        ),
        Token::SeriesTitleFirstCharacter => series.map_or_else(
            || blank.clone(),
            |s| title_first_character(&title_the(&s.title)),
        ),
        Token::SeriesYear => match series {
            Some(s) if s.year != 0 => s.year.to_string(),
            _ => blank.clone(),
        },
        Token::Season => {
            let season = facts
                .season
                .or_else(|| episode.and_then(|e| e.episodes.first()).map(|pair| pair.0));
            season.map_or_else(|| blank.clone(), |value| format_number(value, modifier))
        }
        Token::Episode => episode.map_or_else(
            || blank.clone(),
            |e| {
                if facts.expand_episode_token && e.episodes.len() > 1 {
                    expand_episode_numbers(e, modifier, facts.multi_episode_style)
                } else {
                    e.episodes
                        .first()
                        .map_or_else(|| blank.clone(), |pair| format_number(pair.1, modifier))
                }
            },
        ),
        Token::Absolute => {
            if episode.is_some_and(|e| e.absolute_applicable()) {
                episode
                    .and_then(|e| e.absolute_number(0))
                    .map_or_else(|| blank.clone(), |value| format_number(value, modifier))
            } else {
                blank.clone()
            }
        }
        Token::AirDate => episode.and_then(|e| e.air_date.as_deref()).map_or_else(
            || blank.clone(),
            |date| {
                date.trim()
                    .split('T')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_owned()
            },
        ),
        Token::EpisodeTitle => episode.map_or_else(|| blank.clone(), episode_titles_joined),
        Token::EpisodeCleanTitle => {
            episode.map_or_else(|| blank.clone(), episode_clean_titles_joined)
        }
        Token::ImdbId => {
            if let Some(s) = series {
                s.imdb_id.clone().unwrap_or_default()
            } else {
                movie.and_then(|m| m.imdb_id.clone()).unwrap_or_default()
            }
        }
        Token::TmdbId => {
            if let Some(s) = series {
                s.tmdb_id.to_string()
            } else {
                movie.map_or_else(|| blank.clone(), |m| m.tmdb_id.to_string())
            }
        }
        Token::TvdbId => series.map_or_else(|| blank.clone(), |s| s.tvdb_id.to_string()),
        Token::QualityFull | Token::QualityTitle => {
            let Some(quality) = file.and_then(|f| f.quality.as_ref()) else {
                return blank;
            };
            if token == Token::QualityTitle || quality.version <= 1 {
                quality.title.clone()
            } else {
                format!("{} Proper", quality.title)
            }
        }
        Token::MediaInfoSimple => media()
            .map(|m| format!("{} {}", m.video_codec, m.audio_codec))
            .unwrap_or_default(),
        Token::MediaInfoVideoCodec => media().map(|m| m.video_codec.clone()).unwrap_or_default(),
        Token::MediaInfoAudioCodec => media().map(|m| m.audio_codec.clone()).unwrap_or_default(),
        Token::MediaInfoAudioChannels => media()
            .map(|m| m.audio_channels.clone())
            .unwrap_or_default(),
        Token::MediaInfoVideoDynamicRangeType => media()
            .map(|m| m.video_dynamic_range_type.clone())
            .unwrap_or_default(),
        Token::MediaInfo3d => match media() {
            Some(m) if m.three_d => "3D".to_owned(),
            _ => blank.clone(),
        },
        Token::ReleaseGroup => {
            let Some(file) = file else {
                return blank;
            };
            match not_blank(&file.release_group) {
                Some(group) => group.to_owned(),
                None if bare => UNKNOWN_RELEASE_GROUP.to_owned(),
                None => blank.clone(),
            }
        }
        Token::EditionTags => file
            .and_then(|f| not_blank(&f.edition))
            .map(edition_tags)
            .unwrap_or_default(),
        Token::OriginalTitle => {
            let Some(file) = file else {
                return blank;
            };
            // Radarr cleans this with its default settings, whatever the
            // user chose; the token's own cleaning follows.
            let clean = |text: &str| clean_file_name(text, true, ColonReplacement::default());
            match not_blank(&file.scene_name) {
                Some(scene) => clean(scene),
                None => clean(&original_file_name(facts)),
            }
        }
        Token::OriginalFilename => original_file_name(facts),
        Token::CustomFormats => file
            .map(|f| {
                f.custom_formats
                    .iter()
                    .filter(|format| format.include_when_renaming)
                    .map(|format| format.name.as_str())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default(),
    }
}

fn original_file_name(facts: &RenderFacts<'_>) -> String {
    if facts.multiple_tokens {
        return String::new();
    }
    facts
        .file
        .and_then(|f| f.original_file_name.clone())
        .unwrap_or_default()
}

/// A number with a `0` run format: `{season:00}` writes `01`, `{episode}`
/// writes `2`. A format that is not all `0` characters (a template saved
/// before validation, or from the environment) gives the plain number.
fn format_number(value: i32, modifier: &str) -> String {
    let width = if !modifier.is_empty() && modifier.chars().all(|c| c == '0') {
        modifier.len()
    } else {
        0
    };
    if value < 0 || width == 0 {
        value.to_string()
    } else {
        format!("{value:0>width$}")
    }
}

/// The episode numbers of a multi-episode file without a numbering segment
/// in the template, for example `01-03` for prefixed range.
fn expand_episode_numbers(
    facts: &EpisodeFacts,
    modifier: &str,
    style: MultiEpisodeStyle,
) -> String {
    let numbers: Vec<String> = facts
        .episodes
        .iter()
        .map(|pair| format_number(pair.1, modifier))
        .collect();
    let empty = String::new();
    let (first, rest) = numbers.split_first().unwrap_or((&empty, &[]));
    let last = numbers.last().unwrap_or(first);
    match style {
        MultiEpisodeStyle::Extend | MultiEpisodeStyle::Scene => numbers.join("-"),
        MultiEpisodeStyle::Repeat | MultiEpisodeStyle::Duplicate => numbers.concat(),
        MultiEpisodeStyle::Range | MultiEpisodeStyle::PrefixedRange => {
            if rest.is_empty() {
                first.clone()
            } else {
                format!("{first}-{last}")
            }
        }
    }
}

/// The episode titles of a file, joined with ` + `, as docs/09 writes the
/// `{Episode Title}` token for a multi-episode file.
fn episode_titles_joined(facts: &EpisodeFacts) -> String {
    facts
        .episode_titles
        .iter()
        .filter(|title| !title.trim().is_empty())
        .map(|title| title.as_str())
        .collect::<Vec<_>>()
        .join(" + ")
}

/// The cleaned episode titles joined with ` and `, for `{Episode CleanTitle}`.
fn episode_clean_titles_joined(facts: &EpisodeFacts) -> String {
    facts
        .episode_titles
        .iter()
        .filter(|title| !title.trim().is_empty())
        .map(|title| clean_title(title))
        .filter(|title| !title.trim().is_empty())
        .collect::<Vec<_>>()
        .join(" and ")
}

/// `Title (2024)`: the title with its year in brackets. No year, no brackets.
fn title_year(title: &str, year: i32) -> String {
    if year == 0 || title.trim().is_empty() {
        title.to_owned()
    } else {
        format!("{title} ({year})")
    }
}

/// The title without a trailing `(YYYY)` year, when it has one.
fn title_without_year(title: &str) -> String {
    let trimmed = title.trim_end();
    if trimmed.ends_with(')')
        && let Some(open) = trimmed.rfind('(')
    {
        let inside = &trimmed[open + 1..trimmed.len() - 1];
        if inside.len() == 4 && inside.chars().all(|c| c.is_ascii_digit()) {
            return trimmed[..open].trim_end().to_owned();
        }
    }
    title.to_owned()
}

/// Removes each matching token with one adjacent separator run: the
/// longer of the runs before and after it, the run after it on a tie (the
/// run before it when nothing but a token follows). A template such as
/// `{Series Title} - {absolute:000} - {Episode Title}` then leaves no
/// doubled separator when the number does not render (docs/09).
fn strip_token_runs(template: &str, matching: impl Fn(Token) -> bool) -> String {
    let bytes = template.as_bytes();
    let separator = |byte: u8| matches!(byte, b' ' | b'-' | b'.' | b'_');
    let mut spans: Vec<(usize, usize)> = Vec::new();
    for caps in TOKEN.captures_iter(template) {
        if !Token::find(&caps["token"]).is_some_and(&matching) {
            continue;
        }
        let whole = caps.get(0).expect("group 0 always exists");
        let (mut start, mut end) = (whole.start(), whole.end());
        let mut after = end;
        while after < bytes.len() && separator(bytes[after]) {
            after += 1;
        }
        let mut before = start;
        while before > 0 && separator(bytes[before - 1]) {
            before -= 1;
        }
        if after - end >= start - before {
            end = after;
        } else {
            start = before;
        }
        spans.push((start, end));
    }
    if spans.is_empty() {
        return template.to_owned();
    }
    let mut out = String::with_capacity(template.len());
    let mut at = 0;
    for (start, end) in spans {
        let start = start.max(at);
        if start > at {
            out.push_str(&template[at..start]);
        }
        at = end.max(at);
    }
    out.push_str(&template[at..]);
    out
}

/// The largest char boundary in `text` strictly below `position`.
fn previous_boundary(text: &str, position: usize) -> usize {
    text[..position.min(text.len())]
        .char_indices()
        .map(|(index, _)| index)
        .rfind(|index| *index < position)
        .unwrap_or(0)
}

/// `text` cut to at most `max` bytes on a char boundary, with trailing
/// separators removed.
fn truncate_bytes(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut end = max.min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end]
        .trim_end_matches(['-', ' ', '.', '_'])
        .to_owned()
}

/// `{Movie CleanTitle}`: the title as a scene release writes it. Quotes
/// before `s`, `t` and the like and brackets go, `&` becomes `and`, `/`
/// becomes a space and accents go.
fn clean_title(title: &str) -> String {
    let text: Vec<char> = title
        .replace('&', "and")
        .replace('/', " ")
        .chars()
        .collect();
    let follows = |index: usize, words: &[&str]| {
        let rest = &text[index + 1..];
        match rest.first() {
            None => true,
            Some(next) if next.is_whitespace() => true,
            Some(_) => words.iter().any(|word| {
                let word: Vec<char> = word.chars().collect();
                rest.len() > word.len()
                    && rest[..word.len()]
                        .iter()
                        .zip(&word)
                        .all(|(a, b)| a.to_ascii_lowercase() == *b)
                    && rest[word.len()].is_whitespace()
            }),
        }
    };
    let kept: String = text
        .iter()
        .enumerate()
        .filter(|(index, c)| {
            let space_before = *index > 0 && text[index - 1].is_whitespace();
            let space_after = text.get(index + 1).is_some_and(|n| n.is_whitespace());
            let lonely_mark =
                space_before && space_after && ",<>/\\;:'\"|`’~!?@%*-_=".contains(**c);
            let contraction = matches!(**c, '\'' | '`' | '’' | ':' | '?' | ',')
                && follows(*index, &["s", "m", "t", "ve", "ll", "d", "re"]);
            let bracket = matches!(**c, '(' | ')' | '[' | ']' | '{' | '}');
            !(lonely_mark || contraction || bracket)
        })
        .map(|(_, c)| *c)
        .collect();
    remove_diacritics(&kept)
}

/// `The Matrix` becomes `Matrix, The`; a trailing `(2010)` stays last.
fn title_the(title: &str) -> String {
    if title.trim().is_empty() {
        return String::new();
    }
    TITLE_PREFIX.replace(title, "${2}, ${1}${3}").into_owned()
}

/// The first letter or digit of the first two characters, in upper case and
/// without accent; `_` when there is none.
fn title_first_character(title: &str) -> String {
    title
        .chars()
        .take(2)
        .find(|c| c.is_alphanumeric())
        .and_then(|c| {
            let upper: String = c.to_uppercase().collect();
            remove_diacritics(&upper).chars().next()
        })
        .map_or_else(|| "_".to_owned(), String::from)
}

/// `Beyoncé` becomes `Beyonce`. Only Latin letters with accents change; other
/// scripts stay as they are. Title matching reuses this so a TMDB title with
/// an accent matches the unaccented scene name (`Amélie` matches `Amelie`).
#[must_use]
pub fn remove_diacritics(text: &str) -> String {
    let composed: String = text.nfc().collect();
    let mut out = String::with_capacity(composed.len());
    for c in composed.chars() {
        if c.is_ascii() {
            out.push(c);
            continue;
        }
        match c {
            'Æ' => out.push_str("AE"),
            'æ' => out.push_str("ae"),
            'Œ' => out.push_str("OE"),
            'œ' => out.push_str("oe"),
            'ß' => out.push_str("ss"),
            'Ø' => out.push('O'),
            'ø' => out.push('o'),
            'Ł' => out.push('L'),
            'ł' => out.push('l'),
            'Đ' | 'Ð' => out.push('D'),
            'đ' | 'ð' => out.push('d'),
            _ => {
                let mut parts = c.nfd();
                match parts.next() {
                    Some(base) if base.is_ascii_alphabetic() && parts.all(is_combining_mark) => {
                        out.push(base);
                    }
                    _ => out.push(c),
                }
            }
        }
    }
    out
}

/// The key used to match a movie or show title against a release name:
/// lower case, diacritics folded, punctuation dropped and a leading whole
/// word `the` removed. A title made only of `the` words keeps them, so
/// `The The` does not collide with `The`. Diacritics fold before the leading
/// word is checked, so `Thé Example` loses `Thé` like `The Example`; that
/// trade-off is what lets an accented title match its unaccented scene name.
#[must_use]
pub fn normalize_title(title: &str) -> String {
    fn is_the(part: &str) -> bool {
        part.chars().flat_map(char::to_lowercase).eq("the".chars())
    }

    let folded = remove_diacritics(title);
    let parts = || {
        folded
            .split(|character: char| !(character.is_alphanumeric() || is_combining_mark(character)))
            .filter(|part| !part.is_empty())
    };
    let only_the = parts().all(is_the);
    let mut normalized = String::with_capacity(folded.len());
    let mut first = true;
    for part in parts() {
        if !(first && !only_the && is_the(part)) {
            normalized.extend(part.chars().flat_map(char::to_lowercase));
        }
        first = false;
    }
    normalized
}

/// `{Edition Tags}`: title case, with `1st`, `35mm` in lower case and `IMAX`,
/// `3D`, `SDR`, `HDR`, `DV` in upper case.
fn edition_tags(edition: &str) -> String {
    let mut titled = String::with_capacity(edition.len());
    let mut in_word = false;
    for c in edition.to_lowercase().chars() {
        if c.is_alphabetic() {
            if in_word {
                titled.push(c);
            } else {
                titled.extend(c.to_uppercase());
                in_word = true;
            }
        } else {
            in_word = c == '\'' && in_word;
            titled.push(c);
        }
    }
    let titled = ORDINAL.replace_all(&titled, |caps: &Captures| caps[1].to_lowercase());
    EDITION_ACRONYM
        .replace_all(&titled, |caps: &Captures| caps[1].to_uppercase())
        .into_owned()
}

/// The folder of a movie with the default template.
pub fn movie_folder_name(title: &str, year: i32) -> String {
    NamingConfig::default().movie_folder(&MovieFacts {
        title: title.to_owned(),
        year,
        ..MovieFacts::default()
    })
}

/// What an episode file name is built from. `episodes` holds one
/// `(season, episode)` pair per covered episode, in order, and
/// `episode_titles` and `absolute_numbers` are parallel to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EpisodeFacts {
    pub series_title: String,
    /// `standard`, `daily` or `anime`: picks the episode template.
    pub series_type: String,
    pub episodes: Vec<(i32, i32)>,
    pub episode_titles: Vec<String>,
    /// `YYYY-MM-DD` for a daily episode: the first covered episode's date.
    pub air_date: Option<String>,
    /// The `{Quality Full}` value, for example `WEBDL-1080p`. Used when
    /// `file.quality` is not set.
    pub quality_title: Option<String>,
    pub series_year: i32,
    pub imdb_id: Option<String>,
    pub tvdb_id: i32,
    pub tmdb_id: i32,
    /// The absolute number of each covered episode, where the show has
    /// one. A shorter list reads as missing numbers.
    pub absolute_numbers: Vec<Option<i32>>,
    /// The file tokens (`{Quality Full}`, `{MediaInfo ...}`,
    /// `{Release Group}`, `{Custom Formats}` and the rest).
    pub file: FileFacts,
}

impl EpisodeFacts {
    /// The show tokens of this file.
    pub fn series_facts(&self) -> SeriesFacts {
        SeriesFacts {
            title: self.series_title.clone(),
            imdb_id: self.imdb_id.clone(),
            tvdb_id: self.tvdb_id,
            tmdb_id: self.tmdb_id,
            year: self.series_year,
        }
    }

    /// The absolute number of the covered episode at `index`, if it has one.
    pub fn absolute_number(&self, index: usize) -> Option<i32> {
        self.absolute_numbers.get(index).copied().flatten()
    }

    /// `{absolute}` renders only for an anime show whose covered episodes
    /// all have an absolute number (docs/09).
    pub fn absolute_applicable(&self) -> bool {
        self.series_type == "anime"
            && !self.episodes.is_empty()
            && (0..self.episodes.len()).all(|index| self.absolute_number(index).is_some())
    }
}

/// The episode file name for `facts` from `config`, without the extension
/// (docs/09-filesystem.md, "Naming templates for TV"). Empty facts give
/// `Untitled`, as an import needs a name to write.
pub fn episode_file_name(config: &NamingConfig, facts: &EpisodeFacts) -> String {
    let name = config.episode_file(facts);
    if name.is_empty() {
        "Untitled".to_owned()
    } else {
        name
    }
}

/// The season folder from the config templates. The show facts are empty
/// here: this helper has no show, so a template that names the series
/// renders that part as nothing. Callers that know the show use
/// [`NamingConfig::season_folder`] instead.
pub fn season_folder_name(config: &NamingConfig, season_folders: bool, season: i32) -> String {
    config.season_folder(&SeriesFacts::default(), season_folders, season)
}

/// The show and one episode of Sonarr style examples, for the TV preview
/// in settings. The episode is season 1 episode 2, aired 2024-05-17, with
/// absolute number 14 so an anime template can show `{absolute}`.
pub fn tv_sample() -> (SeriesFacts, EpisodeFacts) {
    let series = SeriesFacts {
        title: "The Series: Title".to_owned(),
        imdb_id: Some("tt1234567".to_owned()),
        tvdb_id: 456_789,
        tmdb_id: 123_456,
        year: 2024,
    };
    let facts = EpisodeFacts {
        series_title: series.title.clone(),
        series_type: "standard".to_owned(),
        episodes: vec![(1, 2)],
        episode_titles: vec!["The Episode Title".to_owned()],
        air_date: Some("2024-05-17".to_owned()),
        quality_title: Some("WEBDL-1080p".to_owned()),
        series_year: series.year,
        imdb_id: series.imdb_id.clone(),
        tvdb_id: series.tvdb_id,
        tmdb_id: series.tmdb_id,
        absolute_numbers: vec![Some(14)],
        file: FileFacts {
            quality: Some(QualityFacts {
                title: "WEBDL-1080p".to_owned(),
                version: 1,
            }),
            release_group: Some("EVOLVE".to_owned()),
            scene_name: Some("The.Series.Title.S01E02.1080p.WEBDL.x264-EVOLVE".to_owned()),
            original_file_name: Some("The.Series.Title.S01E02.1080p.WEBDL.x264-EVOLVE".to_owned()),
            ..FileFacts::default()
        },
    };
    (series, facts)
}

/// The movie and file of Radarr's naming examples
/// (`FileNameSampleService`), for the preview in settings.
pub fn sample() -> (MovieFacts, FileFacts) {
    let scene = "The.Movie.Title.2010.1080p.BluRay.DTS.x264-EVOLVE";
    let movie = MovieFacts {
        title: "The Movie: Title".to_owned(),
        original_title: Some("The Original Movie Title".to_owned()),
        year: 2010,
        collection: Some("The Movie Collection".to_owned()),
        imdb_id: Some("tt0066921".to_owned()),
        tmdb_id: 345_691,
    };
    let file = FileFacts {
        quality: Some(QualityFacts {
            title: "Bluray-1080p".to_owned(),
            version: 2,
        }),
        media: Some(MediaFacts {
            video_codec: "x264".to_owned(),
            audio_codec: "DTS".to_owned(),
            audio_channels: "5.1".to_owned(),
            video_dynamic_range_type: "HLG".to_owned(),
            three_d: true,
        }),
        release_group: Some("EVOLVE".to_owned()),
        edition: Some("Ultimate extended edition".to_owned()),
        scene_name: Some(scene.to_owned()),
        original_file_name: Some(scene.to_owned()),
        custom_formats: ["Surround Sound", "x264"]
            .map(|name| CustomFormatFacts {
                name: name.to_owned(),
                include_when_renaming: true,
            })
            .to_vec(),
    };
    (movie, file)
}

/// The title to sort by: lower case without a leading article.
pub fn sort_title(title: &str) -> String {
    let lower = title.trim().to_lowercase();
    ["the ", "an ", "a "]
        .iter()
        .find_map(|article| lower.strip_prefix(article))
        .unwrap_or(&lower)
        .trim_start()
        .to_owned()
}
