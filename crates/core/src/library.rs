//! Adopting an existing library (docs/09-filesystem.md, "Adopting an
//! existing library"): what a folder name says about its movie, which files
//! of a folder are videos, and when a TMDB result is a confident match. No
//! disk access here.

use std::sync::LazyLock;

use regex::Regex;

use crate::metadata::{MovieSummary, ShowSummary};
use crate::release;
use crate::scoring::{TvEpisode, matched_episode_ids};
use crate::tv_release::ParsedTvRelease;

/// What the name of a movie folder says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderGuess {
    pub title: String,
    pub year: Option<i32>,
    /// From `{tmdb-123}`, `[tmdbid-123]` and the like.
    pub tmdb_id: Option<i32>,
    /// From `{imdb-tt123}`, `[imdbid-tt123]` and the like; lower case.
    pub imdb_id: Option<String>,
    /// From `{tvdb-123}`, `[tvdbid-123]` and the like. Shows only; a movie
    /// folder never carries one.
    pub tvdb_id: Option<i32>,
}

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a fixed pattern")
}

static TMDB_TAG: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)\s*[\{\[]\s*tmdb(?:id)?\s*[-=: ]\s*(\d+)\s*[\}\]]"));
static IMDB_TAG: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)\s*[\{\[]\s*imdb(?:id)?\s*[-=: ]\s*(tt\d+)\s*[\}\]]"));
static TVDB_TAG: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)\s*[\{\[]\s*tvdb(?:id)?\s*[-=: ]\s*(\d+)\s*[\}\]]"));
/// Radarr's default folder name: `Title (2020)`.
static TITLE_YEAR: LazyLock<Regex> = LazyLock::new(|| re(r"^(.*?)\s*\((\d{4})\)\s*$"));

/// Reads the title, the year and the id tags of a folder name. A name that
/// does not end in `(YYYY)` goes through the release-name parser.
pub fn guess_folder(name: &str) -> FolderGuess {
    let tmdb_id = TMDB_TAG
        .captures(name)
        .and_then(|found| found[1].parse().ok());
    let imdb_id = IMDB_TAG
        .captures(name)
        .map(|found| found[1].to_ascii_lowercase());
    let tvdb_id = TVDB_TAG
        .captures(name)
        .and_then(|found| found[1].parse().ok());
    let stripped = TMDB_TAG.replace_all(name, "");
    let stripped = IMDB_TAG.replace_all(&stripped, "");
    let stripped = TVDB_TAG.replace_all(&stripped, "");
    let stripped = stripped.trim();
    let (title, year) = match TITLE_YEAR.captures(stripped) {
        Some(found) if !found[1].trim().is_empty() => {
            (found[1].trim().to_owned(), found[2].parse().ok())
        }
        _ => {
            let parsed = release::parse(stripped);
            (parsed.title, parsed.year.map(i32::from))
        }
    };
    FolderGuess {
        title,
        year,
        tmdb_id,
        imdb_id,
        tvdb_id,
    }
}

const VIDEO_EXTENSIONS: [&str; 11] = [
    "mkv", "mp4", "m4v", "avi", "mov", "wmv", "ts", "m2ts", "mpg", "mpeg", "webm",
];

/// Sub-folders that hold extras, not the movie (Plex and Jellyfin names).
const EXTRA_FOLDERS: [&str; 14] = [
    "sample",
    "samples",
    "extras",
    "extra",
    "featurettes",
    "behind the scenes",
    "deleted scenes",
    "interviews",
    "scenes",
    "shorts",
    "trailers",
    "other",
    "subs",
    "subtitles",
];

static SAMPLE_NAME: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)(?:^|[^a-z0-9])sample(?:$|[^a-z0-9])"));

/// True for a folder that holds extras and is skipped.
pub fn is_extras_folder(name: &str) -> bool {
    let name = name.trim().to_lowercase();
    EXTRA_FOLDERS.contains(&name.as_str())
}

/// True for a video file that can be the movie: a known video extension and
/// not a sample.
pub fn is_movie_video(file_name: &str) -> bool {
    let Some((stem, extension)) = file_name.rsplit_once('.') else {
        return false;
    };
    VIDEO_EXTENSIONS.contains(&extension.to_ascii_lowercase().as_str())
        && !SAMPLE_NAME.is_match(stem)
}

/// Titles compare by their letters and digits with accents folded and a
/// leading whole word "the" dropped, so `Mission: Impossible` and the folder
/// `Mission Impossible` are the same, and `Amélie Poulain` matches the folder
/// `Amelie Poulain`.
pub fn same_title(a: &str, b: &str) -> bool {
    let a = crate::naming::normalize_title(a);
    !a.is_empty() && a == crate::naming::normalize_title(b)
}

/// The one result with the folder's year and title, or `None`. A folder
/// without a year, or with two or no such results, is not guessed.
pub fn confident_match<'a>(
    guess: &FolderGuess,
    results: &'a [MovieSummary],
) -> Option<&'a MovieSummary> {
    let year = guess.year?;
    let mut found = results.iter().filter(|movie| {
        movie.year() == Some(year)
            && (same_title(&movie.title, &guess.title)
                || same_title(&movie.original_title, &guess.title))
    });
    let first = found.next()?;
    found.next().is_none().then_some(first)
}

/// The one show result assumed for a show folder, or `None`. A Sonarr
/// show folder is the series title alone, without a year, so a yearless
/// folder needs exactly one result with its title; a folder with a year
/// needs that title in that year, as [`confident_match`] does for movies.
pub fn confident_show_match<'a>(
    guess: &FolderGuess,
    results: &'a [ShowSummary],
) -> Option<&'a ShowSummary> {
    let mut found = results.iter().filter(|show| {
        (same_title(&show.title, &guess.title) || same_title(&show.original_title, &guess.title))
            && guess.year.is_none_or(|year| show.year() == Some(year))
    });
    let first = found.next()?;
    found.next().is_none().then_some(first)
}

/// The season a folder name says (`Season 1`, `Specials` -> 0), for a file
/// whose own name carries no season (docs/09-filesystem.md, "Adopting a
/// Sonarr library").
pub fn folder_season_number(name: &str) -> Option<i32> {
    let lower = name.trim().to_lowercase();
    if lower == "specials" {
        return Some(0);
    }
    let rest = lower
        .strip_prefix("season")?
        .trim_start_matches([' ', '-', '_', '.']);
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

/// An episode of a show as it is known before the show is stored: enough
/// to say which episodes a file name covers, without a database row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownEpisode {
    pub season_number: i32,
    pub episode_number: i32,
    pub absolute_number: Option<i32>,
    /// `YYYY-MM-DD` for daily shows.
    pub air_date: Option<String>,
}

impl KnownEpisode {
    pub fn new(season_number: i32, episode_number: i32) -> Self {
        Self {
            season_number,
            episode_number,
            absolute_number: None,
            air_date: None,
        }
    }
}

/// The episodes an episode file covers, as `(season, episode)` pairs in
/// show order. The number and air-date rules are
/// [`matched_episode_ids`], as at download import; when the name carries
/// episode numbers but no season, the season folder supplies it. A file
/// name that starts with the episode number alone (`03 - Title.mkv`) uses
/// the narrow file-name helper when the folder supplies a season. A
/// partial-season or unnumbered name matches nothing.
pub fn match_episode_file(
    name: &str,
    parsed: &ParsedTvRelease,
    episodes: &[KnownEpisode],
    folder_season: Option<i32>,
    show_title: Option<&str>,
) -> Vec<(i32, i32)> {
    let leading = crate::tv_release::leading_episode_file(name, parsed, folder_season, show_title);
    let parsed = leading.as_ref().unwrap_or(parsed);
    let known: Vec<TvEpisode<'_>> = episodes
        .iter()
        .enumerate()
        .map(|(index, episode)| TvEpisode {
            id: index as i32,
            season: episode.season_number,
            episode: episode.episode_number,
            absolute: episode.absolute_number,
            air_date: episode.air_date.as_deref(),
            air_date_utc: None,
            runtime_minutes: None,
            monitored: true,
        })
        .collect();
    let matched = matched_episode_ids(parsed, &known);
    if !matched.is_empty() {
        return matched
            .iter()
            .filter_map(|index| episodes.get(*index as usize))
            .map(|episode| (episode.season_number, episode.episode_number))
            .collect();
    }
    let Some(season) =
        folder_season.filter(|_| parsed.seasons.is_empty() && !parsed.episodes.is_empty())
    else {
        return Vec::new();
    };
    episodes
        .iter()
        .filter(|episode| {
            episode.season_number == season
                && parsed.episodes.contains(&(episode.episode_number as u16))
        })
        .map(|episode| (episode.season_number, episode.episode_number))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn guess(name: &str) -> (String, Option<i32>, Option<i32>, Option<String>) {
        let g = guess_folder(name);
        (g.title, g.year, g.tmdb_id, g.imdb_id)
    }

    #[test]
    fn the_radarr_default_name_gives_title_and_year() {
        assert_eq!(
            guess("The Matrix (1999)"),
            ("The Matrix".to_owned(), Some(1999), None, None)
        );
        assert_eq!(
            guess("2001 A Space Odyssey (1968)"),
            ("2001 A Space Odyssey".to_owned(), Some(1968), None, None)
        );
        assert_eq!(
            guess("Blade Runner 2049 (2017)"),
            ("Blade Runner 2049".to_owned(), Some(2017), None, None)
        );
    }

    #[test]
    fn id_tags_are_read_and_removed_from_the_title() {
        assert_eq!(
            guess("The Matrix (1999) {tmdb-603}"),
            ("The Matrix".to_owned(), Some(1999), Some(603), None)
        );
        assert_eq!(
            guess("The Matrix (1999) [imdbid-tt0133093]"),
            (
                "The Matrix".to_owned(),
                Some(1999),
                None,
                Some("tt0133093".to_owned())
            )
        );
        assert_eq!(
            guess("Alien (1979) {imdb-TT0078748} {tmdb-348}"),
            (
                "Alien".to_owned(),
                Some(1979),
                Some(348),
                Some("tt0078748".to_owned())
            )
        );
    }

    #[test]
    fn a_release_style_name_goes_through_the_parser() {
        assert_eq!(
            guess("Dune.2021.1080p.BluRay.x264-GRP"),
            ("Dune".to_owned(), Some(2021), None, None)
        );
        assert_eq!(guess("Stray"), ("Stray".to_owned(), None, None, None));
    }

    #[test]
    fn video_files_exclude_samples_and_other_files() {
        for yes in [
            "The Matrix (1999) Bluray-1080p.mkv",
            "movie.MP4",
            "a.b.c.avi",
            "Sampler Pack Movie.mkv",
        ] {
            assert!(is_movie_video(yes), "{yes}");
        }
        for no in [
            "movie-sample.mkv",
            "Sample.mkv",
            "movie.sample.mp4",
            "movie.nfo",
            "poster.jpg",
            "movie.srt",
            "noextension",
        ] {
            assert!(!is_movie_video(no), "{no}");
        }
    }

    #[test]
    fn extras_folders_are_skipped_without_regard_to_case() {
        assert!(is_extras_folder("Extras"));
        assert!(is_extras_folder("sample"));
        assert!(is_extras_folder("Behind The Scenes"));
        assert!(!is_extras_folder("CD1"));
    }

    fn summary(id: i32, title: &str, date: &str) -> MovieSummary {
        MovieSummary {
            tmdb_id: id,
            title: title.to_owned(),
            original_title: title.to_owned(),
            original_language: None,
            overview: String::new(),
            release_date: Some(date.to_owned()),
            poster_path: None,
        }
    }

    #[test]
    fn a_match_needs_the_same_year_and_title() {
        let results = [
            summary(1, "Dune", "1984-12-14"),
            summary(2, "Dune", "2021-09-15"),
            summary(3, "Dune: Part Two", "2024-02-27"),
        ];
        let found = confident_match(&guess_folder("Dune (2021)"), &results);
        assert_eq!(found.map(|m| m.tmdb_id), Some(2));
        // Punctuation does not matter.
        let results = [summary(9, "Mission: Impossible - Fallout", "2018-07-25")];
        let found = confident_match(
            &guess_folder("Mission Impossible - Fallout (2018)"),
            &results,
        );
        assert_eq!(found.map(|m| m.tmdb_id), Some(9));
    }

    #[test]
    fn titles_match_with_accents_folded() {
        assert!(same_title("Amélie Poulain", "Amelie Poulain"));
        assert!(same_title("Beyoncé Movie", "Beyonce Movie"));
        assert!(!same_title("Amélie", "Amelia"));
        assert!(same_title("The Example", "Example"));
        assert!(same_title("Example", "The Example"));
        assert!(same_title("Theodosia", "Theodosia"));
        assert!(!same_title("Theodosia", "Odosia"));
        assert!(same_title("The", "The"));

        let results = [summary(4, "Amélie Poulain", "2001-04-25")];
        let found = confident_match(&guess_folder("Amelie Poulain (2001)"), &results);
        assert_eq!(found.map(|m| m.tmdb_id), Some(4));
    }

    #[test]
    fn a_doubtful_match_is_none() {
        let results = [summary(2, "Dune", "2021-09-15")];
        // Wrong year, no year, other title.
        assert!(confident_match(&guess_folder("Dune (2020)"), &results).is_none());
        assert!(confident_match(&guess_folder("Dune"), &results).is_none());
        assert!(confident_match(&guess_folder("Duna (2021)"), &results).is_none());
        // Two results with the same title and year.
        let twice = [
            summary(1, "Dune", "2021-01-01"),
            summary(2, "Dune", "2021-09-15"),
        ];
        assert!(confident_match(&guess_folder("Dune (2021)"), &twice).is_none());
        assert!(confident_match(&guess_folder("Dune (2021)"), &[]).is_none());
    }

    #[test]
    fn tvdb_tags_are_read_and_removed_from_the_title() {
        let found = guess_folder("Test Show {tvdb-2001}");
        assert_eq!(found.tvdb_id, Some(2001));
        assert_eq!(found.title, "Test Show");
        let found = guess_folder("Test Show (2020) [tvdbid-2001]");
        assert_eq!(
            (found.title.as_str(), found.year, found.tvdb_id),
            ("Test Show", Some(2020), Some(2001))
        );
    }

    fn show_summary(id: i32, title: &str, date: &str) -> ShowSummary {
        ShowSummary {
            tmdb_id: id,
            tvdb_id: None,
            title: title.to_owned(),
            original_title: title.to_owned(),
            original_language: None,
            overview: String::new(),
            first_air_date: Some(date.to_owned()),
            poster_path: None,
            genres: Vec::new(),
        }
    }

    #[test]
    fn a_show_needs_one_title_match_and_the_year_when_given() {
        let results = [
            show_summary(1, "Test Show", "2020-01-01"),
            show_summary(2, "Test Show", "1999-01-01"),
            show_summary(3, "Other Show", "2020-01-01"),
        ];
        // No year in a Sonarr show folder: two hits are not confident.
        assert!(confident_show_match(&guess_folder("Test Show"), &results).is_none());
        // With a year only the show of that year qualifies.
        let found = confident_show_match(&guess_folder("Test Show (2020)"), &results);
        assert_eq!(found.map(|show| show.tmdb_id), Some(1));
        assert!(confident_show_match(&guess_folder("Missing"), &results).is_none());
        let one = [show_summary(7, "Alone Show", "2015-05-05")];
        let found = confident_show_match(&guess_folder("Alone Show"), &one);
        assert_eq!(found.map(|show| show.tmdb_id), Some(7));
    }

    #[test]
    fn season_folder_names_give_their_season() {
        assert_eq!(folder_season_number("Season 1"), Some(1));
        assert_eq!(folder_season_number("Season 12"), Some(12));
        assert_eq!(folder_season_number("Specials"), Some(0));
        assert_eq!(folder_season_number("specials"), Some(0));
        assert_eq!(folder_season_number("Extras"), None);
        assert_eq!(folder_season_number("The Show"), None);
        assert_eq!(folder_season_number("Season"), None);
    }

    #[test]
    fn a_file_matches_the_episodes_its_name_covers() {
        let episodes = vec![
            KnownEpisode::new(0, 1),
            KnownEpisode::new(1, 1),
            KnownEpisode::new(1, 2),
            KnownEpisode::new(1, 3),
            KnownEpisode::new(2, 1),
        ];
        let matched = |name: &str, folder: Option<i32>| {
            let parsed = crate::tv_release::parse(name);
            match_episode_file(name, &parsed, &episodes, folder, None)
        };
        assert_eq!(
            matched("Test Show - S01E02 - Second WEBDL-1080p.mkv", None),
            [(1, 2)]
        );
        assert_eq!(
            matched("Test Show - S01E01-E02 - Both WEBDL-1080p.mkv", None),
            [(1, 1), (1, 2)]
        );
        assert_eq!(
            matched("Test Show - S00E01 - Special WEBDL-1080p.mkv", Some(0)),
            [(0, 1)]
        );
        // Episode numbers without a season take the season folder's.
        let mut seasonless = crate::tv_release::parse("Test Show - S01E03.mkv");
        seasonless.seasons.clear();
        assert_eq!(
            match_episode_file(
                "Test Show - S01E03.mkv",
                &seasonless,
                &episodes,
                Some(1),
                None
            ),
            [(1, 3)]
        );
        assert!(
            match_episode_file("Test Show - S01E03.mkv", &seasonless, &episodes, None, None)
                .is_empty()
        );
        // A season in the name wins over the season folder.
        assert!(matched("Test Show - S02E03.mkv", Some(1)).is_empty());
        // A bare episode number takes the season folder's.
        assert_eq!(matched("03 - Title.mkv", Some(1)), [(1, 3)]);
        assert!(matched("00 - Title.mkv", Some(1)).is_empty());
        assert!(matched("random.mkv", Some(1)).is_empty());
        assert!(matched("Test Show - S09E01.mkv", None).is_empty());
        // A number followed by the show title is not an episode.
        let monkeys = [KnownEpisode::new(1, 12)];
        let parsed = crate::tv_release::parse("12 - Monkeys 1080p.mkv");
        assert!(
            match_episode_file(
                "12 - Monkeys 1080p.mkv",
                &parsed,
                &monkeys,
                Some(1),
                Some("Monkeys")
            )
            .is_empty()
        );
        assert_eq!(
            match_episode_file(
                "12 - Monkeys 1080p.mkv",
                &parsed,
                &monkeys,
                Some(1),
                Some("Other Show")
            ),
            [(1, 12)]
        );
    }

    #[test]
    fn a_daily_file_matches_by_air_date() {
        let mut episode = KnownEpisode::new(1, 4);
        episode.air_date = Some("2024-05-17".to_owned());
        let episodes = [KnownEpisode::new(1, 3), episode];
        let parsed = crate::tv_release::parse("Daily Show 2024-05-17 - Episode WEBDL-1080p.mkv");
        assert_eq!(
            match_episode_file(
                "Daily Show 2024-05-17 - Episode WEBDL-1080p.mkv",
                &parsed,
                &episodes,
                None,
                None
            ),
            [(1, 4)]
        );
    }
}
