//! Release rejection and scoring against a quality profile, as specified in
//! `docs/07-release-scoring.md` ("Rejection rules", "Scoring", "Upgrade
//! rules").

use std::cmp::Ordering;
use std::collections::HashMap;
use std::fmt;

use chrono::{DateTime, Utc};

use crate::custom_format::{
    self, ScoredFormat, release_info_from_parsed, release_info_from_parsed_tv, release_language_ids,
};
use crate::indexer::IndexerRelease;
use crate::naming::normalize_title;
use crate::newznab::NzbRelease;
use crate::profile::{Item, LANGUAGE_ANY, LANGUAGE_ORIGINAL, Profile};
use crate::quality::{Quality, SizeCheck, SizeLimits};
use crate::release::{self, Language, ParsedRelease};
use crate::torznab::Release as TorznabRelease;
use crate::tv_release::{ParsedTvRelease, TvReleaseType};

/// Download protocol of a release.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Protocol {
    Torrent,
    Usenet,
}

impl Protocol {
    /// Stable lowercase identifier used in API responses and settings.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Torrent => "torrent",
            Self::Usenet => "usenet",
        }
    }
}

/// Which download protocol is preferred or allowed when comparing torrent and
/// Usenet releases.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ProtocolPreference {
    /// Neither protocol is preferred over the other.
    #[default]
    None,
    /// Prefer Usenet over torrents when quality and revision tie.
    PreferUsenet,
    /// Prefer torrents over Usenet when quality and revision tie.
    PreferTorrent,
    /// Accept only Usenet releases; reject torrents.
    OnlyUsenet,
    /// Accept only torrent releases; reject Usenet releases.
    OnlyTorrent,
}

impl ProtocolPreference {
    /// Resolves an optional per-profile preference against a global default.
    #[must_use]
    pub const fn resolve(profile: Option<Self>, global: Self) -> Self {
        match profile {
            Some(pref) => pref,
            None => global,
        }
    }

    /// Stable machine-readable identifier for API and settings storage.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::PreferUsenet => "prefer_usenet",
            Self::PreferTorrent => "prefer_torrent",
            Self::OnlyUsenet => "only_usenet",
            Self::OnlyTorrent => "only_torrent",
        }
    }

    /// Parses a stored preference string.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "none" => Some(Self::None),
            "prefer_usenet" => Some(Self::PreferUsenet),
            "prefer_torrent" => Some(Self::PreferTorrent),
            "only_usenet" => Some(Self::OnlyUsenet),
            "only_torrent" => Some(Self::OnlyTorrent),
            _ => None,
        }
    }

    /// Whether a release of `protocol` is allowed by this preference.
    #[must_use]
    pub const fn allows(self, protocol: Protocol) -> bool {
        !matches!(
            (self, protocol),
            (Self::OnlyUsenet, Protocol::Torrent) | (Self::OnlyTorrent, Protocol::Usenet)
        )
    }

    /// Whether `protocol` is the preferred protocol under this preference.
    #[must_use]
    pub const fn prefers(self, protocol: Protocol) -> bool {
        matches!(
            (self, protocol),
            (Self::PreferUsenet | Self::OnlyUsenet, Protocol::Usenet)
                | (Self::PreferTorrent | Self::OnlyTorrent, Protocol::Torrent)
        )
    }
}

/// A release from either a Torznab (torrent) or Newznab (Usenet) indexer.
#[derive(Debug, Clone, Copy)]
pub enum ReleaseRef<'a> {
    Torrent(&'a TorznabRelease),
    Usenet(&'a NzbRelease),
    Indexer(&'a IndexerRelease),
}

impl<'a> ReleaseRef<'a> {
    #[must_use]
    pub const fn protocol(self) -> Protocol {
        match self {
            Self::Torrent(_) => Protocol::Torrent,
            Self::Usenet(_) => Protocol::Usenet,
            Self::Indexer(r) => r.protocol,
        }
    }

    #[must_use]
    pub fn title(self) -> &'a str {
        match self {
            Self::Torrent(r) => &r.title,
            Self::Usenet(r) => &r.title,
            Self::Indexer(r) => &r.title,
        }
    }

    #[must_use]
    pub fn guid(self) -> &'a str {
        match self {
            Self::Torrent(r) => &r.guid,
            Self::Usenet(r) => &r.guid,
            Self::Indexer(r) => &r.guid,
        }
    }

    #[must_use]
    pub const fn size(self) -> Option<u64> {
        match self {
            Self::Torrent(r) => r.size,
            Self::Usenet(r) => r.size,
            Self::Indexer(r) => r.size,
        }
    }

    #[must_use]
    pub const fn seeders(self) -> Option<u32> {
        match self {
            Self::Torrent(r) => r.seeders,
            Self::Usenet(_) => None,
            Self::Indexer(r) => r.seeders,
        }
    }

    /// Whether the indexer marks the release password protected. The
    /// `password` attribute is a flag, not the password itself, so
    /// `Some(true)` means Unseenarr has no password to give SABnzbd.
    /// Torrents and unmarked NZBs answer `None` or `Some(false)`.
    #[must_use]
    pub const fn password_protected(self) -> Option<bool> {
        match self {
            Self::Torrent(_) => None,
            Self::Usenet(r) => r.password_protected,
            Self::Indexer(r) => r.password_protected,
        }
    }

    /// Radarr indexer flags the indexer reported for this release
    /// (`G_Freeleech` is 1), for `IndexerFlagSpecification` matching.
    /// Empty when the indexer reported none.
    #[must_use]
    pub fn indexer_flags(self) -> &'a [i32] {
        match self {
            Self::Torrent(r) => &r.indexer_flags,
            Self::Usenet(r) => &r.indexer_flags,
            Self::Indexer(r) => &r.indexer_flags,
        }
    }

    /// Posting date on Usenet (`usenetdate` falling back to `pubDate`) for
    /// NZBs, or `pubDate` for torrents.
    #[must_use]
    pub fn published(self) -> Option<DateTime<Utc>> {
        match self {
            Self::Torrent(r) => r.published,
            Self::Usenet(r) => r.posted_at(),
            Self::Indexer(r) => r.posted_at(),
        }
    }

    /// Age in whole hours relative to `now`, clamped to 0 for future dates.
    #[must_use]
    pub fn age_hours(self, now: DateTime<Utc>) -> Option<u64> {
        let posted = self.published()?;
        let seconds = now.signed_duration_since(posted).num_seconds().max(0);
        Some(u64::try_from(seconds).unwrap_or(0) / 3600)
    }

    /// Age in whole days relative to `now`, clamped to 0 for future dates.
    #[must_use]
    pub fn age_days(self, now: DateTime<Utc>) -> Option<u64> {
        Some(self.age_hours(now)? / 24)
    }
}

impl<'a> From<&'a TorznabRelease> for ReleaseRef<'a> {
    fn from(release: &'a TorznabRelease) -> Self {
        Self::Torrent(release)
    }
}

impl<'a> From<&'a NzbRelease> for ReleaseRef<'a> {
    fn from(release: &'a NzbRelease) -> Self {
        Self::Usenet(release)
    }
}

impl<'a> From<&'a IndexerRelease> for ReleaseRef<'a> {
    fn from(release: &'a IndexerRelease) -> Self {
        Self::Indexer(release)
    }
}

/// The movie a release is for.
#[derive(Debug, Clone, Copy)]
pub struct Movie<'a> {
    pub title: &'a str,
    pub year: Option<u16>,
    pub runtime_minutes: Option<u32>,
    /// ISO 639-1 code of the original language, such as `en`.
    pub original_language: Option<&'a str>,
    /// Ids of the tags of the movie.
    pub tags: &'a [i32],
}

/// The file the movie already has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Existing {
    pub quality: Quality,
    /// Revision of the file: 1 for a first release, 2 for a proper or repack.
    pub version: u8,
    /// Custom format score of the existing file under this profile.
    pub custom_format_score: i32,
    /// Whether the indexer flags of the file are known. When they are
    /// unknown, indexer flag conditions are ignored on both sides of the
    /// comparison.
    pub indexer_flags_known: bool,
}

/// Everything a decision depends on besides the release itself.
#[derive(Debug, Clone, Copy)]
pub struct Context<'a> {
    pub movie: Movie<'a>,
    pub profile: &'a Profile,
    pub upgrade_allowed: bool,
    /// Size limits per quality. A quality without an entry has no limits.
    pub size_limits: &'a HashMap<Quality, SizeLimits>,
    /// Custom formats and the scores this profile assigns to them.
    pub custom_formats: &'a [ScoredFormat],
    pub existing: Option<Existing>,
    /// Release titles on the movie's blocklist. A release whose title matches
    /// one of these after [`normalize_release_title`] is rejected.
    pub blocklisted: &'a [String],
    /// Effective protocol preference (use [`ProtocolPreference::resolve`] to
    /// combine a profile override with a global default).
    pub protocol_preference: ProtocolPreference,
    /// Maximum age in days for Usenet releases (`None` or `Some(0)` means
    /// unlimited). Torrents ignore this limit.
    pub retention_days: Option<u32>,
    /// Minimum reported seeders for a torrent (`0` turns the check off).
    /// The indexer's own minimum in [`Candidate::indexer_minimum_seeders`]
    /// wins when set. Usenet releases and torrents without a seeder count
    /// skip the check.
    pub minimum_seeders: u32,
    /// Reference timestamp used to compute release age for Usenet retention
    /// and age scoring. `None` skips age-based rules.
    pub now: Option<DateTime<Utc>>,
}

/// A release found by an indexer, with the facts of that indexer.
#[derive(Debug, Clone, Copy)]
pub struct Candidate<'a> {
    pub release: ReleaseRef<'a>,
    /// 1 to 50. A lower number wins.
    pub indexer_priority: i32,
    pub indexer_tags: &'a [i32],
    /// Retention in days the indexer advertises in its Newznab caps
    /// (`None` when it advertises none, or for Torznab indexers). A Usenet
    /// release older than this cannot be fetched from that indexer, so
    /// scoring rejects it when the context limit and this limit both pass
    /// it: the smaller positive limit wins. Only ever set for Usenet
    /// releases.
    pub indexer_retention_days: Option<u32>,
    /// Minimum seeders the indexer sets for its releases (issue #725).
    /// `None` keeps [`Context::minimum_seeders`]; `Some(0)` turns the check
    /// off for this indexer.
    pub indexer_minimum_seeders: Option<u32>,
}

/// Why a release is rejected. The variants are in the order of the rules in
/// docs/07.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Rejection {
    /// The title or the year does not match the movie.
    WrongMovie,
    /// The quality is not allowed in the profile.
    QualityNotAllowed,
    /// The release is on the movie's blocklist.
    Blocklisted,
    /// The size is below the minimum of the quality definition.
    TooSmall,
    /// The size is above the maximum of the quality definition.
    TooLarge,
    /// The language does not satisfy the language of the profile.
    Language,
    /// The custom format score is below `minFormatScore`.
    MinFormatScore,
    /// The movie has a file and the profile does not allow upgrades.
    UpgradesDisabled,
    /// The existing file meets the cutoff.
    CutoffMet,
    /// The release is not better than the existing file.
    NotAnUpgrade,
    /// The indexer has tags and shares none with the movie or show.
    IndexerTags,
    /// The release's protocol is disallowed by the protocol preference.
    ProtocolNotAllowed,
    /// The Usenet release is older than the configured retention limit.
    RetentionExceeded,
    /// The torrent reports fewer seeders than the applicable minimum.
    TooFewSeeders { minimum: u32, from_indexer: bool },
    /// The title or the year does not match the show (TV searches).
    WrongShow,
    /// The release name matches no episode of the show, or none of the
    /// searched episode or season (TV searches).
    WrongEpisode,
    /// The release is a pack of several seasons (TV searches).
    MultiSeasonPack,
    /// The release is one part of a split episode (TV searches).
    SplitEpisode,
    /// A covered episode is not wanted: unmonitored, not aired, or its file
    /// would not be upgraded by this release (TV searches).
    EpisodeNotWanted,
    /// A covered episode is already in an active download (TV searches).
    AlreadyDownloading,
    /// The NZB is password protected and the indexer gives no password to
    /// pass to SABnzbd, so the release cannot be unpacked.
    PasswordProtected,
}

impl Rejection {
    /// Stable machine-readable code for API responses.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::WrongMovie => "wrong_movie",
            Self::QualityNotAllowed => "quality_not_allowed",
            Self::Blocklisted => "blocklisted",
            Self::TooSmall => "size_too_small",
            Self::TooLarge => "size_too_large",
            Self::Language => "language_not_allowed",
            Self::MinFormatScore => "min_format_score",
            Self::UpgradesDisabled => "upgrades_disabled",
            Self::CutoffMet => "cutoff_met",
            Self::NotAnUpgrade => "not_an_upgrade",
            Self::IndexerTags => "indexer_tags_mismatch",
            Self::ProtocolNotAllowed => "protocol_not_allowed",
            Self::RetentionExceeded => "retention_exceeded",
            Self::TooFewSeeders { .. } => "too_few_seeders",
            Self::WrongShow => "wrong_show",
            Self::WrongEpisode => "wrong_episode",
            Self::MultiSeasonPack => "multi_season_pack",
            Self::SplitEpisode => "split_episode",
            Self::EpisodeNotWanted => "episode_not_wanted",
            Self::AlreadyDownloading => "already_downloading",
            Self::PasswordProtected => "password_protected",
        }
    }

    /// Human-readable explanation of why the release was rejected.
    #[must_use]
    pub fn reason(self) -> String {
        match self {
            Self::WrongMovie => "Title or year does not match the movie",
            Self::QualityNotAllowed => "Quality is not allowed in the quality profile",
            Self::Blocklisted => "Release is on the blocklist",
            Self::TooSmall => "Size is below the quality definition minimum",
            Self::TooLarge => "Size is above the quality definition maximum",
            Self::Language => "Language does not match the quality profile",
            Self::MinFormatScore => "Custom format score is below the quality profile minimum",
            Self::UpgradesDisabled => "Movie already has a file and upgrades are disabled",
            Self::CutoffMet => "Existing file already meets the quality profile cutoff",
            Self::NotAnUpgrade => "Release is not an upgrade over the existing file",
            Self::IndexerTags => "Indexer tags do not match any tag on the movie or show",
            Self::ProtocolNotAllowed => "Protocol is not allowed by the protocol preference",
            Self::RetentionExceeded => "Release age exceeds the configured Usenet retention limit",
            Self::TooFewSeeders {
                minimum,
                from_indexer: true,
            } => return format!("Torrent has fewer seeders than the indexer minimum of {minimum}"),
            Self::TooFewSeeders {
                minimum,
                from_indexer: false,
            } => {
                return format!(
                    "Torrent has fewer seeders than the configured minimum of {minimum}"
                );
            }
            Self::WrongShow => "Title or year does not match the show",
            Self::WrongEpisode => "Release matches no episode of the show",
            Self::MultiSeasonPack => "A multi-season pack can only be grabbed by hand",
            Self::SplitEpisode => "A split episode can only be grabbed by hand",
            Self::EpisodeNotWanted => "An episode this release covers is not wanted",
            Self::AlreadyDownloading => "An episode this release covers is already downloading",
            Self::PasswordProtected => "Release is password protected",
        }
        .to_owned()
    }
}

impl fmt::Display for Rejection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.reason())
    }
}

/// The verdict on one release.
#[derive(Debug, Clone)]
pub struct Decision<'a> {
    pub candidate: Candidate<'a>,
    pub parsed: ParsedRelease,
    pub quality: Quality,
    /// Empty when the release is accepted, else every rule it breaks.
    pub rejections: Vec<Rejection>,
    /// Position of the quality in the profile, higher is better. `None` when
    /// the profile does not list the quality.
    rank: Option<usize>,
    /// Total custom format score for the profile.
    custom_format_score: i32,
    /// The custom formats that match, with the score each adds.
    matched_formats: Vec<(String, i32)>,
    /// Whether this release's protocol is preferred by the context.
    preferred_protocol: bool,
    /// Age of the release in whole hours when a timestamp and `now` are known.
    age_hours: Option<u64>,
    /// Age bucket on a log10 scale for Usenet releases; smaller is newer.
    age_bucket: Option<u32>,
    /// Bytes between the size and the preferred size, when both are known.
    preferred_distance: Option<u64>,
}

impl Decision<'_> {
    pub fn accepted(&self) -> bool {
        self.rejections.is_empty()
    }

    /// Download protocol of the candidate release.
    #[must_use]
    pub const fn protocol(&self) -> Protocol {
        self.candidate.release.protocol()
    }

    /// Whether this release's protocol is the preferred one under the scoring
    /// context.
    #[must_use]
    pub const fn preferred_protocol(&self) -> bool {
        self.preferred_protocol
    }

    /// Position of the quality in the profile, higher is better.
    #[must_use]
    pub fn quality_rank(&self) -> Option<usize> {
        self.rank
    }

    /// Total custom format score for the profile.
    #[must_use]
    pub const fn custom_format_score(&self) -> i32 {
        self.custom_format_score
    }

    /// The custom formats that match the release, with the score each adds.
    #[must_use]
    pub fn matched_formats(&self) -> &[(String, i32)] {
        &self.matched_formats
    }

    /// Seeders bucketed on a log10 scale (`round(log10(seeders + 1))`).
    /// Returns `0` for Usenet releases.
    #[must_use]
    pub fn seeder_score(&self) -> u32 {
        seeder_bucket(self.candidate.release.seeders())
    }

    /// Age of the release in whole hours, when a posting timestamp and `now`
    /// were supplied.
    #[must_use]
    pub const fn age_hours(&self) -> Option<u64> {
        self.age_hours
    }

    /// Age bucket on a log10 scale (`round(log10(age_hours + 1))`) for Usenet
    /// releases; smaller is newer. `None` for torrents or unknown timestamps.
    #[must_use]
    pub const fn age_score(&self) -> Option<u32> {
        self.age_bucket
    }

    /// Distance in bytes from the quality definition's preferred size, when
    /// both the preferred size and release size are known.
    #[must_use]
    pub fn preferred_distance(&self) -> Option<u64> {
        self.preferred_distance
    }
}

/// The Radarr quality of a parsed release name.
pub fn quality_of(parsed: &ParsedRelease) -> Quality {
    let name = release::quality_name(parsed.source, parsed.modifier, parsed.resolution);
    Quality::ALL
        .into_iter()
        .find(|quality| quality.name() == name)
        .unwrap_or(Quality::Unknown)
}

/// Position of the item that holds `quality`, with its allowed flag.
fn find_item(profile: &Profile, quality: Quality) -> Option<(usize, bool)> {
    profile
        .items
        .iter()
        .enumerate()
        .find_map(|(index, item)| match item {
            Item::Quality {
                quality_id,
                allowed,
            } if *quality_id == quality.id() => Some((index, *allowed)),
            Item::Group {
                quality_ids,
                allowed,
                ..
            } if quality_ids.contains(&quality.id()) => Some((index, *allowed)),
            _ => None,
        })
}

/// Position of the item the cutoff names.
fn cutoff_rank(profile: &Profile) -> Option<usize> {
    profile.items.iter().position(|item| match item {
        Item::Quality { quality_id, .. } => *quality_id == profile.cutoff_quality_id,
        Item::Group { id, .. } => *id == profile.cutoff_quality_id,
    })
}

/// Position of `quality` in the profile's ordered items, higher is better.
#[must_use]
pub fn quality_rank_in(profile: &Profile, quality: Quality) -> Option<usize> {
    find_item(profile, quality).map(|(rank, _)| rank)
}

/// Position of the profile's cutoff item in its ordered list.
#[must_use]
pub fn cutoff_rank_in(profile: &Profile) -> Option<usize> {
    cutoff_rank(profile)
}

/// Whether a release of the profile's `quality_rank` with `format_score`
/// meets both the quality cutoff and the format score cutoff.
#[must_use]
pub fn meets_cutoff(profile: &Profile, quality_rank: Option<usize>, format_score: i32) -> bool {
    quality_rank
        .zip(cutoff_rank(profile))
        .is_some_and(|(rank, cutoff)| rank >= cutoff)
        && format_score >= profile.cutoff_format_score
}

/// The blocklist key for one release title (docs/06-state-machines.md,
/// "Blocklist"): lower case, every run of non-alphanumeric characters becomes
/// one space, and leading and trailing separators are dropped. Titles that
/// differ only in case or separators (`The.Matrix.1999`,
/// `the matrix 1999`, `THE_MATRIX_1999`) share one key; different words do
/// not. Normalizing an already normalized title returns it unchanged.
#[must_use]
pub fn normalize_release_title(title: &str) -> String {
    let mut normalized = String::with_capacity(title.len());
    let mut separator = true;
    for character in title.chars().flat_map(char::to_lowercase) {
        if character.is_alphanumeric() {
            normalized.push(character);
            separator = false;
        } else if !separator {
            normalized.push(' ');
            separator = true;
        }
    }
    if normalized.ends_with(' ') {
        normalized.pop();
    }
    normalized
}

fn same_movie(movie: &Movie, parsed: &ParsedRelease) -> bool {
    let parsed_title = normalize_title(&parsed.title);
    !parsed_title.is_empty()
        && parsed_title == normalize_title(movie.title)
        && match (movie.year, parsed.year) {
            (Some(expected), Some(found)) => expected == found,
            _ => true,
        }
}

fn language_of_code(code: &str) -> Option<Language> {
    Language::from_code(code)
}

/// A name without a language tag counts as the original language of the
/// movie. A `MULTI` release satisfies any language. A language code that the
/// parser has no tag for cannot be matched by a tagged release.
fn language_ok(profile: &Profile, movie: &Movie, parsed: &ParsedRelease) -> bool {
    language_ok_values(profile, movie.original_language, &parsed.languages)
}

fn language_ok_values(
    profile: &Profile,
    original_language: Option<&str>,
    languages: &[Language],
) -> bool {
    let wanted = match profile.language.as_str() {
        LANGUAGE_ANY => return true,
        LANGUAGE_ORIGINAL => original_language,
        code => Some(code),
    };
    if languages.is_empty() {
        // The release is in the original language. Unknown: give the doubt.
        return match (wanted, original_language) {
            (Some(wanted), Some(original)) => wanted == original,
            _ => true,
        };
    }
    languages.contains(&Language::Multi)
        || wanted
            .and_then(language_of_code)
            .is_some_and(|language| languages.contains(&language))
}

/// Whether the release replaces the existing file, as in the "Upgrade rules"
/// of docs/07. Equal quality, score and revision is not an upgrade.
fn is_upgrade(
    profile: &Profile,
    upgrade_allowed: bool,
    existing: Existing,
    rank: usize,
    custom_format_score: i32,
    version: u8,
) -> bool {
    if !upgrade_allowed {
        return false;
    }
    let Some((current, _)) = find_item(profile, existing.quality) else {
        // The profile dropped the quality of the file: anything allowed is
        // better.
        return true;
    };
    match rank.cmp(&current) {
        Ordering::Greater => cutoff_rank(profile).is_none_or(|cutoff| current < cutoff),
        Ordering::Equal => {
            let score_upgrade = existing.custom_format_score < profile.cutoff_format_score
                && custom_format_score
                    >= existing
                        .custom_format_score
                        .saturating_add(profile.min_upgrade_format_score);
            let revision_upgrade =
                custom_format_score == existing.custom_format_score && version > existing.version;
            score_upgrade || revision_upgrade
        }
        Ordering::Less => false,
    }
}

/// Whether the existing file is still below the profile cutoff: its quality
/// ranks below the cutoff item, or its custom format score is below
/// `cutoff_format_score`.
pub fn below_cutoff(profile: &Profile, existing: Existing) -> bool {
    let quality_below = match find_item(profile, existing.quality) {
        // The profile dropped the quality of the file: anything allowed is
        // better.
        None => true,
        Some((current, _)) => cutoff_rank(profile).is_some_and(|cutoff| current < cutoff),
    };
    quality_below || existing.custom_format_score < profile.cutoff_format_score
}

/// Whether the search should keep looking for this profile. No file: yes. A
/// file: only when upgrades are allowed and the file is below the cutoff. A
/// file at the cutoff is never wanted.
pub fn wants_file(profile: &Profile, upgrade_allowed: bool, existing: Option<Existing>) -> bool {
    existing.is_none_or(|existing| upgrade_allowed && below_cutoff(profile, existing))
}

/// Whether a release of `quality` with `custom_format_score` and `version`
/// replaces the existing file under the profile's upgrade rules (docs/07,
/// "Upgrade rules"). False when upgrades are disabled, the quality is not
/// allowed by the profile, or the release is not an upgrade. TV callers also
/// check that the existing file covers no more episodes than the release.
#[must_use]
pub fn release_upgrades_file(
    profile: &Profile,
    upgrade_allowed: bool,
    existing: Existing,
    quality: Quality,
    custom_format_score: i32,
    version: u8,
) -> bool {
    if !upgrade_allowed {
        return false;
    }
    let Some((rank, allowed)) = find_item(profile, quality) else {
        return false;
    };
    allowed
        && is_upgrade(
            profile,
            upgrade_allowed,
            existing,
            rank,
            custom_format_score,
            version,
        )
}

/// Judges one release: parses it and lists every rule it breaks.
pub fn evaluate<'a>(ctx: &Context<'a>, candidate: Candidate<'a>) -> Decision<'a> {
    let release = candidate.release;
    let protocol = release.protocol();
    let parsed = release::parse(release.title());
    let quality = quality_of(&parsed);
    let item = find_item(ctx.profile, quality);
    let rank = item.map(|(index, _)| index);
    let limits = ctx.size_limits.get(&quality);
    let age_hours = ctx.now.and_then(|now| release.age_hours(now));
    let language_ids = release_language_ids(&parsed.languages, ctx.movie.original_language);
    let size_bytes = release
        .size()
        .and_then(|size| i64::try_from(size).ok())
        .unwrap_or(0);
    let mut release_info = release_info_from_parsed(
        release.title(),
        &parsed,
        &language_ids,
        size_bytes,
        release.indexer_flags(),
        ctx.movie.year.map(i32::from),
    );
    if ctx
        .existing
        .is_some_and(|existing| !existing.indexer_flags_known)
    {
        release_info.indexer_flags = None;
    }
    let matched_formats: Vec<(String, i32)> =
        custom_format::matching_formats(ctx.custom_formats, &release_info)
            .map(|entry| (entry.format.name.clone(), entry.score))
            .collect();
    let custom_format_score = matched_formats
        .iter()
        .fold(0i32, |total, (_, score)| total.saturating_add(*score));
    let mut rejections = Vec::new();

    if !same_movie(&ctx.movie, &parsed) {
        rejections.push(Rejection::WrongMovie);
    }
    let allowed = item.is_some_and(|(_, allowed)| allowed);
    if !allowed {
        rejections.push(Rejection::QualityNotAllowed);
    }
    let normalized_title = normalize_release_title(release.title());
    if ctx
        .blocklisted
        .iter()
        .any(|title| normalize_release_title(title) == normalized_title)
    {
        rejections.push(Rejection::Blocklisted);
    }
    if let (Some(limits), Some(size)) = (limits, release.size()) {
        match limits.check(size, ctx.movie.runtime_minutes) {
            SizeCheck::Within => {}
            SizeCheck::TooSmall => rejections.push(Rejection::TooSmall),
            SizeCheck::TooLarge => rejections.push(Rejection::TooLarge),
        }
    }
    if !language_ok(ctx.profile, &ctx.movie, &parsed) {
        rejections.push(Rejection::Language);
    }
    if custom_format_score < ctx.profile.min_format_score {
        rejections.push(Rejection::MinFormatScore);
    }
    if let (Some(existing), Some(rank), true) = (ctx.existing, rank, allowed) {
        if !ctx.upgrade_allowed {
            rejections.push(Rejection::UpgradesDisabled);
        } else if !is_upgrade(
            ctx.profile,
            ctx.upgrade_allowed,
            existing,
            rank,
            custom_format_score,
            parsed.version,
        ) {
            let quality_met = find_item(ctx.profile, existing.quality)
                .zip(cutoff_rank(ctx.profile))
                .is_some_and(|((current, _), cutoff)| current >= cutoff);
            let format_met = existing.custom_format_score >= ctx.profile.cutoff_format_score;
            // Below either cutoff a non-upgrading release is simply no gain;
            // when both cutoffs are met the file is already as good as the
            // profile asks.
            rejections.push(if quality_met && format_met {
                Rejection::CutoffMet
            } else {
                Rejection::NotAnUpgrade
            });
        }
    }
    if !candidate.indexer_tags.is_empty()
        && !candidate
            .indexer_tags
            .iter()
            .any(|tag| ctx.movie.tags.contains(tag))
    {
        rejections.push(Rejection::IndexerTags);
    }
    if !ctx.protocol_preference.allows(protocol) {
        rejections.push(Rejection::ProtocolNotAllowed);
    }
    if protocol == Protocol::Usenet
        && retention_exceeded(
            age_hours,
            ctx.retention_days,
            candidate.indexer_retention_days,
        )
    {
        rejections.push(Rejection::RetentionExceeded);
    }
    let minimum_seeders = effective_minimum_seeders(ctx.minimum_seeders, candidate);
    if too_few_seeders(release, minimum_seeders) {
        rejections.push(Rejection::TooFewSeeders {
            minimum: minimum_seeders,
            from_indexer: candidate.indexer_minimum_seeders.is_some(),
        });
    }
    if release.password_protected() == Some(true) {
        rejections.push(Rejection::PasswordProtected);
    }

    let preferred_distance = limits
        .and_then(|limits| limits.preferred_bytes(ctx.movie.runtime_minutes))
        .zip(release.size())
        .map(|(preferred, size)| (size as f64 - preferred).abs() as u64);
    let age_bucket = if protocol == Protocol::Usenet {
        age_bucket(age_hours)
    } else {
        None
    };
    Decision {
        candidate,
        parsed,
        quality,
        rejections,
        rank,
        custom_format_score,
        matched_formats,
        preferred_protocol: ctx.protocol_preference.prefers(protocol),
        age_hours,
        age_bucket,
        preferred_distance,
    }
}

/// The minimum seeders that applies to one candidate: the indexer's own
/// minimum when it is set, else the configured `search.minimum_seeders`.
fn effective_minimum_seeders(configured: u32, candidate: Candidate<'_>) -> u32 {
    candidate.indexer_minimum_seeders.unwrap_or(configured)
}

/// Whether a torrent reports fewer seeders than the configured minimum.
/// A minimum of 0 turns the check off. Usenet releases carry no seeder
/// count, and a torrent without one cannot be shown to be below the
/// minimum, so both skip the check.
fn too_few_seeders(release: ReleaseRef<'_>, minimum: u32) -> bool {
    minimum > 0
        && release.protocol() == Protocol::Torrent
        && release.seeders().is_some_and(|seeders| seeders < minimum)
}

/// The retention limit that applies to one release: the smaller positive
/// limit of the configured limit and the limit the indexer advertises.
/// `None` and `Some(0)` on either side mean that side sets no limit.
fn effective_retention(configured: Option<u32>, advertised: Option<u32>) -> Option<u32> {
    [configured, advertised]
        .into_iter()
        .flatten()
        .filter(|days| *days > 0)
        .min()
}

/// Whether a Usenet release is older than the retention limit that applies
/// to it. The comparison is in whole hours against `limit * 24`, so a
/// release one hour past a one day limit is already over it. An age exactly
/// at the limit is not older than it. A missing age or no limit passes.
fn retention_exceeded(
    age_hours: Option<u64>,
    configured: Option<u32>,
    advertised: Option<u32>,
) -> bool {
    match (age_hours, effective_retention(configured, advertised)) {
        (Some(hours), Some(limit)) => hours > u64::from(limit) * 24,
        _ => false,
    }
}

/// Seeders on a log scale, so 40 and 45 seeders count as equal.
fn seeder_bucket(seeders: Option<u32>) -> u32 {
    (f64::from(seeders.unwrap_or(0)) + 1.0).log10().round() as u32
}

/// Age in hours on a log10 scale, so Usenet releases of similar age count as
/// equal and fall through to size. Smaller is newer (better).
fn age_bucket(age_hours: Option<u64>) -> Option<u32> {
    age_hours.map(|hours| (hours as f64 + 1.0).log10().round() as u32)
}

/// Saturation point of the shared health scale. Both health metrics are
/// `round(log10(x + 1))` buckets: a seeder bucket of 6 already means over
/// 300000 seeders and an age bucket of 6 means an age of over 36 years, so
/// no real release sits past either end.
const HEALTH_SATURATION: u32 = 6;
/// Badness of a Usenet release with no known age: worse than any known age
/// and than any torrent, even one with no seeders.
const HEALTH_UNKNOWN_AGE: u32 = HEALTH_SATURATION + 1;

/// Protocol health on one shared badness scale, smaller is healthier. A
/// Usenet release counts by its age bucket (newer is healthier, unknown age
/// is [`HEALTH_UNKNOWN_AGE`]). A torrent counts by how far its seeder bucket
/// sits below the saturation point (more seeders is healthier). One numeric
/// key keeps `compare` a strict total order when
/// [`ProtocolPreference::None`] mixes both protocols, and neither protocol
/// wins every mixed comparison: a torrent with many seeders beats an old
/// NZB, and a new NZB beats a torrent with few seeders.
fn health_badness(protocol: Protocol, seeder_score: u32, age_bucket: Option<u32>) -> u32 {
    match protocol {
        Protocol::Usenet => {
            age_bucket.map_or(HEALTH_UNKNOWN_AGE, |bucket| bucket.min(HEALTH_SATURATION))
        }
        Protocol::Torrent => HEALTH_SATURATION - seeder_score.min(HEALTH_SATURATION),
    }
}

impl Decision<'_> {
    fn health(&self) -> u32 {
        health_badness(self.protocol(), self.seeder_score(), self.age_bucket)
    }
}

/// `Less` when `a` is the better release: accepted before rejected, then
/// quality rank, custom format score, revision, protocol preference, indexer
/// priority, protocol health on the shared badness scale (see
/// [`health_badness`]) and size (docs/07, "Scoring"). The title and the guid
/// end every tie, so the order is total.
/// `Less` when `a` ranks before `b` in the movie scoring order
/// (docs/07-release-scoring.md, "Scoring").
#[must_use]
pub fn compare(a: &Decision, b: &Decision) -> Ordering {
    let (ra, rb) = (a.candidate.release, b.candidate.release);
    let size = |x: &Decision, y: &Decision| match (x.preferred_distance, y.preferred_distance) {
        // Closest to the preferred size; on a tie the larger release.
        (Some(dx), Some(dy)) => dx
            .cmp(&dy)
            .then(y.candidate.release.size().cmp(&x.candidate.release.size())),
        // No preferred size: larger wins.
        _ => y.candidate.release.size().cmp(&x.candidate.release.size()),
    };
    b.accepted()
        .cmp(&a.accepted())
        .then(b.rank.cmp(&a.rank))
        .then(b.custom_format_score.cmp(&a.custom_format_score))
        .then(b.parsed.version.cmp(&a.parsed.version))
        .then(b.preferred_protocol.cmp(&a.preferred_protocol))
        .then(
            a.candidate
                .indexer_priority
                .cmp(&b.candidate.indexer_priority),
        )
        .then(a.health().cmp(&b.health()))
        .then_with(|| size(a, b))
        .then_with(|| ra.title().cmp(rb.title()))
        .then_with(|| ra.guid().cmp(rb.guid()))
}

/// Judges and orders releases, best first. Accepted releases come first;
/// rejected ones follow, with their reasons, for manual search.
pub fn rank<'a>(
    ctx: &Context<'a>,
    candidates: impl IntoIterator<Item = Candidate<'a>>,
) -> Vec<Decision<'a>> {
    rank_entries(ctx, candidates.into_iter().map(|candidate| ((), candidate)))
        .into_iter()
        .map(|((), decision)| decision)
        .collect()
}

/// Judges and orders items paired with their candidates, best first, keeping
/// caller metadata alongside each [`Decision`].
pub fn rank_entries<'a, T>(
    ctx: &Context<'a>,
    entries: impl IntoIterator<Item = (T, Candidate<'a>)>,
) -> Vec<(T, Decision<'a>)> {
    let mut decisions: Vec<_> = entries
        .into_iter()
        .map(|(meta, candidate)| (meta, evaluate(ctx, candidate)))
        .collect();
    decisions.sort_by(|(_, a), (_, b)| compare(a, b));
    decisions
}

/// The show a TV release is for.
#[derive(Debug, Clone, Copy)]
pub struct TvShow<'a> {
    pub title: &'a str,
    pub original_title: Option<&'a str>,
    /// ISO 639-1 code of the original language, such as `ja`.
    pub original_language: Option<&'a str>,
    /// Alternate titles of the show. A release title matching an alias
    /// counts as a match for `[`title`]` (docs/07, TV rule 1).
    pub aliases: &'a [&'a str],
    pub year: Option<u16>,
    /// Fallback runtime (minutes) for episodes without one.
    pub runtime_minutes: Option<u32>,
    /// Ids of the tags of the show.
    pub tags: &'a [i32],
}

/// One episode of a show, as scoring and import need it.
#[derive(Debug, Clone, Copy)]
pub struct TvEpisode<'a> {
    pub id: i32,
    pub season: i32,
    pub episode: i32,
    pub absolute: Option<i32>,
    /// `YYYY-MM-DD`, optionally with a time after it.
    pub air_date: Option<&'a str>,
    pub air_date_utc: Option<&'a str>,
    pub runtime_minutes: Option<u32>,
    pub monitored: bool,
}

impl<'a> TvEpisode<'a> {
    /// The air date as `YYYY-MM-DD`, from the UTC stamp when present.
    #[must_use]
    pub fn aired_date(self) -> Option<&'a str> {
        self.air_date_utc
            .and_then(|date| date.get(..10))
            .or_else(|| self.air_date.and_then(|date| date.get(..10)))
    }

    /// Whether the episode aired before `today` (`YYYY-MM-DD`). An episode
    /// without an air date has not aired (docs/06-state-machines.md).
    #[must_use]
    pub fn aired_before(self, today: &str) -> bool {
        self.aired_date().is_some_and(|date| date < today)
    }
}

/// The file an episode already has, for the upgrade rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TvExisting {
    pub existing: Existing,
    /// How many episodes the file covers: a release covering fewer episodes
    /// never replaces a multi-episode file.
    pub covers: usize,
}

/// What a search is looking for: one episode, or one season (pack or
/// episodes of it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TvTarget {
    Episode(i32),
    Season(i32),
}

/// Everything a TV decision depends on besides the release itself. The
/// custom formats are the show formats of the profile; a format of the
/// movie kind never scores a TV release.
#[derive(Debug, Clone, Copy)]
pub struct TvContext<'a> {
    pub show: TvShow<'a>,
    pub episodes: &'a [TvEpisode<'a>],
    pub target: TvTarget,
    pub profile: &'a Profile,
    /// Custom formats and the scores this profile assigns to them.
    pub custom_formats: &'a [ScoredFormat],
    pub upgrade_allowed: bool,
    pub size_limits: &'a HashMap<Quality, SizeLimits>,
    /// The managed file of an episode, by episode id.
    pub existing: &'a HashMap<i32, TvExisting>,
    /// Episodes already in an active download.
    pub active_episode_ids: &'a [i32],
    /// Release titles on the show's blocklist.
    pub blocklisted: &'a [String],
    /// A manual search: a hand grab may override the multi-season, split
    /// episode and not-wanted rules (docs/07-release-scoring.md). Automatic
    /// searches (missing, RSS) never override.
    pub manual_override: bool,
    /// Minimum reported seeders for a torrent (`0` turns the check off).
    /// Usenet releases and torrents without a seeder count skip the check.
    /// A hand grab does not override this rule.
    pub minimum_seeders: u32,
    /// Reference date (`YYYY-MM-DD`) for the aired check.
    pub today: &'a str,
    /// Effective protocol preference, as for movie scoring.
    pub protocol_preference: ProtocolPreference,
    /// Configured maximum age in days for Usenet releases (`None` or
    /// `Some(0)` means unlimited). The smaller positive limit of this and
    /// [`Candidate::indexer_retention_days`] applies.
    pub retention_days: Option<u32>,
    /// Reference timestamp used to compute release age for Usenet retention
    /// and age scoring. `None` skips age-based rules.
    pub now: Option<DateTime<Utc>>,
}

/// The verdict on one TV release.
#[derive(Debug, Clone)]
pub struct TvDecision<'a> {
    pub candidate: Candidate<'a>,
    pub parsed: ParsedTvRelease,
    pub quality: Quality,
    /// Episodes the release name resolves to, in show order.
    pub covered_episode_ids: Vec<i32>,
    /// Empty when the release is accepted, else every rule it breaks.
    pub rejections: Vec<Rejection>,
    rank: Option<usize>,
    /// Total custom format score for the profile.
    custom_format_score: i32,
    /// The custom formats that match, with the score each adds.
    matched_formats: Vec<(String, i32)>,
    preferred_distance: Option<u64>,
    /// Whether this release's protocol is preferred by the context.
    preferred_protocol: bool,
    /// Age bucket on a log10 scale for Usenet releases; smaller is newer.
    age_bucket: Option<u32>,
}

impl TvDecision<'_> {
    pub fn accepted(&self) -> bool {
        self.rejections.is_empty()
    }

    #[must_use]
    pub const fn protocol(&self) -> Protocol {
        self.candidate.release.protocol()
    }

    /// Whether this release's protocol is the preferred one under the
    /// scoring context.
    #[must_use]
    pub const fn preferred_protocol(&self) -> bool {
        self.preferred_protocol
    }

    /// Age bucket on a log10 scale (`round(log10(age_hours + 1))`) for
    /// Usenet releases; smaller is newer. `None` for torrents or unknown
    /// timestamps.
    #[must_use]
    pub const fn age_score(&self) -> Option<u32> {
        self.age_bucket
    }

    #[must_use]
    pub fn quality_rank(&self) -> Option<usize> {
        self.rank
    }

    /// Total custom format score for the profile.
    #[must_use]
    pub const fn custom_format_score(&self) -> i32 {
        self.custom_format_score
    }

    /// The custom formats that match the release, with the score each adds.
    #[must_use]
    pub fn matched_formats(&self) -> &[(String, i32)] {
        &self.matched_formats
    }

    #[must_use]
    pub fn seeder_score(&self) -> u32 {
        seeder_bucket(self.candidate.release.seeders())
    }

    #[must_use]
    pub fn preferred_distance(&self) -> Option<u64> {
        self.preferred_distance
    }

    fn health(&self) -> u32 {
        health_badness(self.protocol(), self.seeder_score(), self.age_bucket)
    }
}

/// The episodes a parsed TV release name covers, by the show's numbering
/// (docs/07-release-scoring.md, "Matching a parsed name"): season and
/// episode numbers when the name has them, the air date for a daily name,
/// the absolute number for an anime name, and every episode of the named
/// seasons for a season pack. A partial season pack matches nothing, as in
/// Sonarr. Episode ids come back in show order, without duplicates.
fn push_id(ids: &mut Vec<i32>, id: i32) {
    if !ids.contains(&id) {
        ids.push(id);
    }
}

#[must_use]
pub fn matched_episode_ids(parsed: &ParsedTvRelease, episodes: &[TvEpisode<'_>]) -> Vec<i32> {
    if parsed.is_partial_season {
        return Vec::new();
    }
    let mut ids: Vec<i32> = Vec::new();
    if let Some(air_date) = &parsed.air_date {
        for episode in episodes {
            if episode.aired_date() == Some(air_date.as_str()) {
                push_id(&mut ids, episode.id);
            }
        }
        return ids;
    }
    if !parsed.seasons.is_empty() && !parsed.episodes.is_empty() {
        let seasons: Vec<i32> = parsed.seasons.iter().map(|s| i32::from(*s)).collect();
        for episode in episodes {
            if seasons.contains(&episode.season)
                && parsed.episodes.contains(&(episode.episode as u16))
            {
                push_id(&mut ids, episode.id);
            }
        }
        if !ids.is_empty() || parsed.absolute_episodes.is_empty() {
            return ids;
        }
    }
    if !parsed.seasons.is_empty() && parsed.episodes.is_empty() {
        let seasons: Vec<i32> = parsed.seasons.iter().map(|s| i32::from(*s)).collect();
        for episode in episodes {
            if seasons.contains(&episode.season) {
                push_id(&mut ids, episode.id);
            }
        }
        return ids;
    }
    if !parsed.absolute_episodes.is_empty() {
        for episode in episodes {
            if episode
                .absolute
                .is_some_and(|absolute| parsed.absolute_episodes.contains(&(absolute as u16)))
            {
                push_id(&mut ids, episode.id);
            }
        }
    }
    ids
}

fn same_show(show: &TvShow<'_>, parsed: &ParsedTvRelease) -> bool {
    let parsed_title = normalize_title(&parsed.title);
    let title_matches = !parsed_title.is_empty()
        && (parsed_title == normalize_title(show.title)
            || show
                .original_title
                .is_some_and(|title| parsed_title == normalize_title(title))
            || show
                .aliases
                .iter()
                .any(|title| parsed_title == normalize_title(title)));
    let year_matches = match (show.year, parsed.year) {
        (Some(expected), Some(found)) => expected == found,
        _ => true,
    };
    title_matches && year_matches
}

/// Whether an episode is wanted without a release in hand: monitored, aired
/// and either without a file or with one below the profile cutoff while
/// upgrades are allowed (docs/03-domain-model.md, "Wanted episode").
#[must_use]
pub fn episode_is_wanted(
    episode: &TvEpisode<'_>,
    existing: Option<Existing>,
    profile: &Profile,
    upgrade_allowed: bool,
    today: &str,
) -> bool {
    episode.monitored
        && episode.aired_before(today)
        && existing.is_none_or(|file| wants_file(profile, upgrade_allowed, Some(file)))
}

/// Whether this release upgrades the file `episode` already has.
fn upgrades_episode(
    ctx: &TvContext<'_>,
    episode: i32,
    covered: usize,
    rank: Option<usize>,
    allowed: bool,
    format_score: i32,
    version: u8,
) -> bool {
    let Some(file) = ctx.existing.get(&episode) else {
        return true;
    };
    if file.covers > covered {
        return false;
    }
    match rank {
        Some(rank) if allowed => is_upgrade(
            ctx.profile,
            ctx.upgrade_allowed,
            file.existing,
            rank,
            format_score,
            version,
        ),
        _ => false,
    }
}

/// Judges one TV release against a show, its episodes and the searched
/// target, in the rule order of docs/07-release-scoring.md ("Rejection
/// rules for TV").
pub fn evaluate_tv<'a>(ctx: &TvContext<'a>, candidate: Candidate<'a>) -> TvDecision<'a> {
    let release = candidate.release;
    let protocol = release.protocol();
    let age_hours = ctx.now.and_then(|now| release.age_hours(now));
    let parsed = crate::tv_release::parse(release.title());
    let parsed = crate::tv_release::resolve_title_season(
        &parsed,
        ctx.show.title,
        ctx.show.original_title,
        ctx.show.aliases,
    )
    .unwrap_or(parsed);
    let quality = parsed.quality;
    let item = find_item(ctx.profile, quality);
    let rank = item.map(|(index, _)| index);
    let allowed = item.is_some_and(|(_, allowed)| allowed);
    let language_ids = release_language_ids(&parsed.languages, ctx.show.original_language);
    let size_bytes = release
        .size()
        .and_then(|size| i64::try_from(size).ok())
        .unwrap_or(0);
    let covered = matched_episode_ids(&parsed, ctx.episodes);
    let mut release_info = release_info_from_parsed_tv(
        release.title(),
        &parsed,
        &language_ids,
        size_bytes,
        release.indexer_flags(),
    );
    // A file without stored flags ignores indexer flag conditions on both
    // sides of its comparison. Each covered episode compares against the
    // release score that matches whether its file's flags are known.
    let ignore_flags = covered.iter().any(|id| {
        ctx.existing
            .get(id)
            .is_some_and(|file| !file.existing.indexer_flags_known)
    });
    let flagged_score =
        ignore_flags.then(|| custom_format::score_release(ctx.custom_formats, &release_info));
    if ignore_flags {
        release_info.indexer_flags = None;
    }
    let matched_formats: Vec<(String, i32)> =
        custom_format::matching_formats(ctx.custom_formats, &release_info)
            .map(|entry| (entry.format.name.clone(), entry.score))
            .collect();
    let custom_format_score = matched_formats
        .iter()
        .fold(0i32, |total, (_, score)| total.saturating_add(*score));
    let score_for = |flags_known: bool| {
        if flags_known {
            flagged_score.unwrap_or(custom_format_score)
        } else {
            custom_format_score
        }
    };
    let by_id: HashMap<i32, TvEpisode<'a>> = ctx
        .episodes
        .iter()
        .map(|episode| (episode.id, *episode))
        .collect();

    let mut rejections = Vec::new();
    // 1. Title and year.
    if !same_show(&ctx.show, &parsed) {
        rejections.push(Rejection::WrongShow);
    }
    // 2. The name matches episodes, and the searched target among them.
    let target_matches = match ctx.target {
        TvTarget::Episode(id) => covered.contains(&id),
        TvTarget::Season(season) => covered
            .iter()
            .any(|id| by_id.get(id).is_some_and(|ep| ep.season == season)),
    };
    if covered.is_empty() || !target_matches {
        rejections.push(Rejection::WrongEpisode);
    }
    // 3. Multi-season packs and split episodes: hand grabs only.
    if !ctx.manual_override {
        if parsed.release_type == TvReleaseType::MultiSeasonPack {
            rejections.push(Rejection::MultiSeasonPack);
        }
        if parsed.is_split_episode {
            rejections.push(Rejection::SplitEpisode);
        }
    }
    // 4. Every covered episode must be wanted (or upgradeable by hand).
    if !ctx.manual_override && !covered.is_empty() {
        let unwanted = covered.iter().any(|id| {
            let Some(episode) = by_id.get(id) else {
                return true;
            };
            if !episode.monitored || !episode.aired_before(ctx.today) {
                return true;
            }
            if ctx.active_episode_ids.contains(id) {
                // Rule 5 names this one.
                return false;
            }
            let score = ctx.existing.get(id).map_or(custom_format_score, |file| {
                score_for(file.existing.indexer_flags_known)
            });
            !upgrades_episode(
                ctx,
                *id,
                covered.len(),
                rank,
                allowed,
                score,
                parsed.version,
            )
        });
        if unwanted {
            rejections.push(Rejection::EpisodeNotWanted);
        }
    }
    // 5. No covered episode may already be downloading.
    if covered.iter().any(|id| ctx.active_episode_ids.contains(id)) {
        rejections.push(Rejection::AlreadyDownloading);
    }
    // 6. Quality allowed in the profile.
    if !allowed {
        rejections.push(Rejection::QualityNotAllowed);
    }
    // 7. Blocklist.
    if ctx
        .blocklisted
        .iter()
        .any(|title| normalize_release_title(title) == normalize_release_title(release.title()))
    {
        rejections.push(Rejection::Blocklisted);
    }
    // 8. Size, scaled by the summed runtime of the covered episodes. A
    // covered episode without any runtime skips the check.
    let total_runtime: Option<u32> = {
        let mut sum = 0u32;
        let mut complete = !covered.is_empty();
        for id in &covered {
            match by_id
                .get(id)
                .and_then(|ep| ep.runtime_minutes.or(ctx.show.runtime_minutes))
            {
                Some(minutes) => sum += minutes,
                None => complete = false,
            }
        }
        complete.then_some(sum)
    };
    let limits = ctx.size_limits.get(&quality);
    if let (Some(limits), Some(size), Some(minutes)) = (limits, release.size(), total_runtime)
        && minutes > 0
    {
        match limits.check(size, Some(minutes)) {
            SizeCheck::Within => {}
            SizeCheck::TooSmall => rejections.push(Rejection::TooSmall),
            SizeCheck::TooLarge => rejections.push(Rejection::TooLarge),
        }
    }
    // 9. Language.
    if !language_ok_values(ctx.profile, ctx.show.original_language, &parsed.languages) {
        rejections.push(Rejection::Language);
    }
    // 10. Minimum custom format score.
    if custom_format_score < ctx.profile.min_format_score {
        rejections.push(Rejection::MinFormatScore);
    }
    // 11 and 12. Upgrades, per covered episode with a file.
    if allowed && let Some(rank) = rank {
        let mut upgrades_disabled = false;
        let mut not_upgrade = false;
        let mut cutoff_met = !covered.is_empty();
        for id in &covered {
            let Some(file) = ctx.existing.get(id) else {
                continue;
            };
            if !ctx.upgrade_allowed {
                upgrades_disabled = true;
                cutoff_met = false;
                continue;
            }
            let upgrades = file.covers <= covered.len()
                && is_upgrade(
                    ctx.profile,
                    true,
                    file.existing,
                    rank,
                    score_for(file.existing.indexer_flags_known),
                    parsed.version,
                );
            if !upgrades {
                not_upgrade = true;
                let quality_met = find_item(ctx.profile, file.existing.quality)
                    .zip(cutoff_rank(ctx.profile))
                    .is_some_and(|((current, _), cutoff)| current >= cutoff);
                let format_met =
                    file.existing.custom_format_score >= ctx.profile.cutoff_format_score;
                if !(quality_met && format_met) {
                    cutoff_met = false;
                }
            }
        }
        if upgrades_disabled {
            rejections.push(Rejection::UpgradesDisabled);
        } else if not_upgrade {
            rejections.push(if cutoff_met {
                Rejection::CutoffMet
            } else {
                Rejection::NotAnUpgrade
            });
        }
    }
    // 13. Indexer tags: a tagged indexer must share a tag with the show.
    if !candidate.indexer_tags.is_empty()
        && !candidate
            .indexer_tags
            .iter()
            .any(|tag| ctx.show.tags.contains(tag))
    {
        rejections.push(Rejection::IndexerTags);
    }
    // 14. Protocol preference.
    if !ctx.protocol_preference.allows(protocol) {
        rejections.push(Rejection::ProtocolNotAllowed);
    }
    // 15. Usenet retention.
    if protocol == Protocol::Usenet
        && retention_exceeded(
            age_hours,
            ctx.retention_days,
            candidate.indexer_retention_days,
        )
    {
        rejections.push(Rejection::RetentionExceeded);
    }
    // 16. Minimum seeders (torrents only; a hand grab does not override it).
    let minimum_seeders = effective_minimum_seeders(ctx.minimum_seeders, candidate);
    if too_few_seeders(release, minimum_seeders) {
        rejections.push(Rejection::TooFewSeeders {
            minimum: minimum_seeders,
            from_indexer: candidate.indexer_minimum_seeders.is_some(),
        });
    }
    // 17. Password protected NZB. The indexer gives no password to pass
    // to SABnzbd, as for movies.
    if release.password_protected() == Some(true) {
        rejections.push(Rejection::PasswordProtected);
    }

    let preferred_distance = limits
        .and_then(|limits| limits.preferred_bytes(total_runtime.filter(|m| *m > 0)))
        .zip(release.size())
        .map(|(preferred, size)| (size as f64 - preferred).abs() as u64);
    let age_bucket = if protocol == Protocol::Usenet {
        age_bucket(age_hours)
    } else {
        None
    };
    TvDecision {
        candidate,
        parsed,
        quality,
        covered_episode_ids: covered,
        rejections,
        rank,
        custom_format_score,
        matched_formats,
        preferred_distance,
        preferred_protocol: ctx.protocol_preference.prefers(protocol),
        age_bucket,
    }
}

/// `Less` when `a` is the better TV release: the movie order, with coverage
/// after the revision — a season search prefers the release covering more
/// episodes, an episode search the one covering fewer (docs/07, "Season
/// search").
/// `Less` when `a` ranks before `b` in the TV scoring order for `target`.
#[must_use]
pub fn compare_tv_decisions(a: &TvDecision<'_>, b: &TvDecision<'_>, target: TvTarget) -> Ordering {
    let coverage = match target {
        TvTarget::Season(_) => b
            .covered_episode_ids
            .len()
            .cmp(&a.covered_episode_ids.len()),
        TvTarget::Episode(_) => a
            .covered_episode_ids
            .len()
            .cmp(&b.covered_episode_ids.len()),
    };
    let size =
        |x: &TvDecision<'_>, y: &TvDecision<'_>| match (x.preferred_distance, y.preferred_distance)
        {
            (Some(dx), Some(dy)) => dx
                .cmp(&dy)
                .then(y.candidate.release.size().cmp(&x.candidate.release.size())),
            _ => y.candidate.release.size().cmp(&x.candidate.release.size()),
        };
    b.accepted()
        .cmp(&a.accepted())
        .then(b.rank.cmp(&a.rank))
        .then(b.custom_format_score.cmp(&a.custom_format_score))
        .then(b.parsed.version.cmp(&a.parsed.version))
        .then(coverage)
        .then(b.preferred_protocol.cmp(&a.preferred_protocol))
        .then(
            a.candidate
                .indexer_priority
                .cmp(&b.candidate.indexer_priority),
        )
        .then(a.health().cmp(&b.health()))
        .then_with(|| size(a, b))
        .then_with(|| a.candidate.release.title().cmp(b.candidate.release.title()))
        .then_with(|| a.candidate.release.guid().cmp(b.candidate.release.guid()))
}

/// Judges and orders TV releases, best first.
pub fn rank_tv<'a>(
    ctx: &TvContext<'a>,
    candidates: impl IntoIterator<Item = Candidate<'a>>,
) -> Vec<TvDecision<'a>> {
    rank_tv_entries(ctx, candidates.into_iter().map(|c| ((), c)))
        .into_iter()
        .map(|((), decision)| decision)
        .collect()
}

/// Judges and orders items paired with their candidates, best first, keeping
/// caller metadata alongside each [`TvDecision`].
pub fn rank_tv_entries<'a, T>(
    ctx: &TvContext<'a>,
    entries: impl IntoIterator<Item = (T, Candidate<'a>)>,
) -> Vec<(T, TvDecision<'a>)> {
    let mut decisions: Vec<_> = entries
        .into_iter()
        .map(|(meta, candidate)| (meta, evaluate_tv(ctx, candidate)))
        .collect();
    decisions.sort_by(|(_, a), (_, b)| compare_tv_decisions(a, b, ctx.target));
    decisions
}

#[cfg(test)]
mod tests;
