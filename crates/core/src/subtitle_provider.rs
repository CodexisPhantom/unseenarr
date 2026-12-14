//! The subtitle provider trait (docs/08-integrations.md). The rest of the
//! code depends on this trait only; OpenSubtitles is the one implementation
//! in V1. Scoring of candidates is not here: it lives in `core` so that a
//! second provider needs no new scoring code.

use std::fmt;

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use crate::release;

/// What a subtitle is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SubtitleKind {
    Normal,
    /// Hearing impaired (SDH).
    HearingImpaired,
    /// Foreign parts only.
    Forced,
}

/// What to look for, for one movie or one episode of a show.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SubtitleQuery {
    pub tmdb_id: Option<i32>,
    /// With or without the `tt` prefix.
    pub imdb_id: Option<String>,
    pub title: String,
    pub year: Option<i32>,
    /// Season and episode number, for an episode search. Both set makes
    /// the query an episode query, so a provider does not answer with
    /// subtitles of another episode of the same show.
    pub season_number: Option<i32>,
    pub episode_number: Option<i32>,
    /// Language codes as stored: `en`, `fr`, `pt-BR`. Empty means any.
    pub languages: Vec<String>,
    /// Empty means any kind.
    pub kinds: Vec<SubtitleKind>,
    /// The 64-bit OpenSubtitles hash of the video file: 16 hex digits.
    pub hash: Option<String>,
    pub file_name: Option<String>,
}

/// One subtitle that a provider offers.
#[derive(Debug, Clone, PartialEq)]
pub struct SubtitleCandidate {
    /// The provider's id, to give to [`SubtitleProvider::download`].
    pub id: String,
    pub language: String,
    pub kind: SubtitleKind,
    pub release: String,
    pub hash_match: bool,
    pub trusted: bool,
    pub download_count: u64,
    pub rating: f64,
    /// Machine or AI translated.
    pub machine_translated: bool,
}

/// The downloads a provider still allows, as its last answer said.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Quota {
    pub remaining: u32,
    pub resets_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadedSubtitle {
    pub bytes: Vec<u8>,
    /// Without the dot: `srt`, `ass`.
    pub extension: String,
    pub quota: Option<Quota>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubtitleError {
    NotFound,
    /// The provider refused the API key or the login.
    Unauthorized,
    /// No download is left. The provider is not called again before
    /// `resets_at`.
    QuotaExhausted {
        resets_at: DateTime<Utc>,
    },
    /// Still rate limited after the retries.
    RateLimited,
    /// No answer, or an answer that is not from the provider.
    Unavailable(String),
}

impl fmt::Display for SubtitleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str("the subtitle provider does not know this subtitle"),
            Self::Unauthorized => {
                f.write_str("the subtitle provider refused the API key or the login")
            }
            Self::QuotaExhausted { resets_at } => write!(
                f,
                "the download quota is used up until {}",
                resets_at.format("%Y-%m-%d %H:%M UTC")
            ),
            Self::RateLimited => f.write_str("the subtitle provider is rate limiting"),
            Self::Unavailable(reason) => {
                write!(f, "the subtitle provider is not available: {reason}")
            }
        }
    }
}

impl std::error::Error for SubtitleError {}

/// What the candidates are compared against for scoring
/// (docs/08-integrations.md, "Which subtitle is chosen").
#[derive(Debug, Clone, Copy)]
pub struct Match<'a> {
    /// The video file name: the release group, the source and the resolution
    /// are read from it.
    pub video_name: &'a str,
    /// The search used a TMDB or IMDb id, so every candidate is for this
    /// movie.
    pub by_id: bool,
}

/// The score out of 100 of one candidate. Kinds and languages are the
/// caller's filter.
#[must_use]
pub fn score(candidate: &SubtitleCandidate, target: Match<'_>) -> i32 {
    let video = release::parse(target.video_name);
    let subtitle = release::parse(&candidate.release);
    let mut points = 0;
    if target.by_id {
        points += 40;
    }
    if candidate.hash_match {
        points += 30;
    }
    if let (Some(video), Some(subtitle)) = (&video.release_group, &subtitle.release_group)
        && video.eq_ignore_ascii_case(subtitle)
    {
        points += 12;
    }
    if video.source != release::Source::Unknown && video.source == subtitle.source {
        points += 8;
    }
    if let (Some(video), Some(subtitle)) = (video.resolution, subtitle.resolution)
        && video == subtitle
    {
        points += 5;
    }
    if candidate.trusted {
        points += 5;
    }
    points
}

/// The candidate to download for one wanted subtitle: the highest score at or
/// above `minimum`, a tie going to the higher download count. A candidate of
/// another language or kind is never chosen, and neither is a machine or AI
/// translated one while `exclude_machine_translated` is on.
#[must_use]
pub fn best<'a>(
    candidates: &'a [SubtitleCandidate],
    language: &str,
    kind: SubtitleKind,
    target: Match<'_>,
    minimum: i32,
    exclude_machine_translated: bool,
) -> Option<(&'a SubtitleCandidate, i32)> {
    let mut best: Option<(&SubtitleCandidate, i32)> = None;
    for candidate in candidates {
        if candidate.kind != kind
            || !candidate.language.eq_ignore_ascii_case(language)
            || (exclude_machine_translated && candidate.machine_translated)
        {
            continue;
        }
        let points = score(candidate, target);
        if points < minimum {
            continue;
        }
        let better = match best {
            None => true,
            Some((current, current_points)) => {
                points > current_points
                    || (points == current_points
                        && candidate.download_count > current.download_count)
            }
        };
        if better {
            best = Some((candidate, points));
        }
    }
    best
}

#[async_trait]
pub trait SubtitleProvider: Send + Sync {
    /// Candidates for one movie, best provider order first. No quota used.
    async fn search(&self, query: &SubtitleQuery) -> Result<Vec<SubtitleCandidate>, SubtitleError>;

    /// The subtitle file of one candidate. Uses one unit of quota.
    async fn download(&self, id: &str) -> Result<DownloadedSubtitle, SubtitleError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(id: &str, language: &str, kind: SubtitleKind, release: &str) -> SubtitleCandidate {
        SubtitleCandidate {
            id: id.to_owned(),
            language: language.to_owned(),
            kind,
            release: release.to_owned(),
            hash_match: false,
            trusted: false,
            download_count: 0,
            rating: 0.0,
            machine_translated: false,
        }
    }

    fn target(video_name: &str) -> Match<'_> {
        Match {
            video_name,
            by_id: true,
        }
    }

    #[test]
    fn the_points_of_the_design_doc_are_earned() {
        // The hash and the id are enough (70).
        let mut hash = candidate("1", "en", SubtitleKind::Normal, "Unknown.Release");
        hash.hash_match = true;
        assert_eq!(score(&hash, target("The.Matrix.1999.mkv")), 70);

        // The id, the release group and the source are enough (60).
        let group = candidate(
            "2",
            "en",
            SubtitleKind::Normal,
            "The.Matrix.1999.BluRay.x264-GROUP",
        );
        assert_eq!(
            score(&group, target("The.Matrix.1999.BluRay.x264-GROUP.mkv")),
            60
        );

        // The id alone is not.
        let alone = candidate("3", "en", SubtitleKind::Normal, "");
        assert_eq!(score(&alone, target("The.Matrix.1999.mkv")), 40);

        // A trusted uploader is worth five points.
        let mut trusted = candidate("4", "en", SubtitleKind::Normal, "");
        trusted.trusted = true;
        assert_eq!(score(&trusted, target("The.Matrix.1999.mkv")), 45);
    }

    #[test]
    fn best_takes_the_highest_score_and_a_tie_goes_to_the_download_count() {
        let mut low = candidate("low", "en", SubtitleKind::Normal, "");
        low.download_count = 9_999;
        let mut high = candidate("high", "en", SubtitleKind::Normal, "");
        high.hash_match = true;
        let candidates = [low, high];
        let chosen = best(
            &candidates,
            "en",
            SubtitleKind::Normal,
            target("The.Matrix.1999.mkv"),
            60,
            true,
        )
        .unwrap();
        assert_eq!((chosen.0.id.as_str(), chosen.1), ("high", 70));

        let mut first = candidate("first", "en", SubtitleKind::Normal, "");
        first.hash_match = true;
        first.download_count = 10;
        let mut second = candidate("second", "en", SubtitleKind::Normal, "");
        second.hash_match = true;
        second.download_count = 20;
        let candidates = [first, second];
        let chosen = best(
            &candidates,
            "en",
            SubtitleKind::Normal,
            target("The.Matrix.1999.mkv"),
            60,
            true,
        )
        .unwrap();
        assert_eq!(chosen.0.id, "second");
    }

    #[test]
    fn another_language_kind_or_a_machine_translation_is_never_chosen() {
        let mut wrong_kind = candidate("a", "en", SubtitleKind::HearingImpaired, "");
        wrong_kind.hash_match = true;
        let mut wrong_language = candidate("b", "fr", SubtitleKind::Normal, "");
        wrong_language.hash_match = true;
        let mut machine = candidate("c", "en", SubtitleKind::Normal, "");
        machine.hash_match = true;
        machine.machine_translated = true;
        let candidates = [wrong_kind, wrong_language, machine];

        let chosen = best(
            &candidates,
            "en",
            SubtitleKind::Normal,
            target("The.Matrix.1999.mkv"),
            60,
            true,
        );
        assert!(chosen.is_none());

        // Allowed, a machine translation can be chosen.
        let chosen = best(
            &candidates,
            "en",
            SubtitleKind::Normal,
            target("The.Matrix.1999.mkv"),
            60,
            false,
        );
        assert_eq!(chosen.unwrap().0.id, "c");
    }
}
