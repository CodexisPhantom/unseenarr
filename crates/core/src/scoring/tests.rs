use std::collections::HashMap;

use chrono::{DateTime, Duration, TimeZone, Utc};

use super::{
    Candidate, Context, Existing, Movie, Protocol, ProtocolPreference, Rejection as R, ReleaseRef,
    below_cutoff, cutoff_rank_in, evaluate, meets_cutoff, normalize_release_title, quality_rank_in,
    rank, wants_file,
};
use crate::custom_format::{CustomFormat, Field, MediaKind, ScoredFormat, Specification};
use crate::newznab::NzbRelease;
use crate::profile::{Item, Profile};
use crate::quality::{Quality, SizeLimits};
use crate::torznab::Release;

const MB: u64 = 1024 * 1024;

fn fixed_now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 26, 12, 0, 0).unwrap()
}

fn release(title: &str, size_mb: u64, seeders: Option<u32>) -> Release {
    Release {
        title: title.to_owned(),
        guid: title.to_owned(),
        size: Some(size_mb * MB),
        download_url: None,
        magnet_url: None,
        info_hash: None,
        seeders,
        peers: None,
        published: None,
        categories: Vec::new(),
        indexer_flags: Vec::new(),
        minimum_ratio: None,
        minimum_seed_time_seconds: None,
    }
}

fn nzb(title: &str, size_mb: u64, age_hours: Option<i64>) -> NzbRelease {
    let usenet_date = age_hours.map(|hours| fixed_now() - Duration::hours(hours));
    NzbRelease {
        title: title.to_owned(),
        guid: title.to_owned(),
        download_url: format!("https://nzb.example/dl/{title}"),
        size: Some(size_mb * MB),
        published: None,
        usenet_date,
        categories: Vec::new(),
        grabs: None,
        imdb_id: None,
        tmdb_id: None,
        files: None,
        poster: None,
        group: None,
        password_protected: None,
        indexer_flags: Vec::new(),
    }
}

/// HDTV-720p, the WEB 1080p group, Bluray-1080p (cutoff) and Remux-1080p
/// (not allowed), lowest first.
fn profile(language: &str) -> Profile {
    Profile {
        name: "HD".into(),
        items: vec![
            Item::Quality {
                quality_id: Quality::Hdtv720p.id(),
                allowed: true,
            },
            Item::Group {
                id: 1002,
                name: "WEB 1080p".into(),
                quality_ids: vec![Quality::WebDl1080p.id(), Quality::WebRip1080p.id()],
                allowed: true,
            },
            Item::Quality {
                quality_id: Quality::Bluray1080p.id(),
                allowed: true,
            },
            Item::Quality {
                quality_id: Quality::Remux1080p.id(),
                allowed: false,
            },
        ],
        cutoff_quality_id: Quality::Bluray1080p.id(),
        language: language.into(),
        min_format_score: 0,
        cutoff_format_score: 0,
        min_upgrade_format_score: 1,
    }
}

/// 10 to 100 MB per minute, 50 preferred, for the three allowed qualities.
fn limits() -> HashMap<Quality, SizeLimits> {
    [
        Quality::Hdtv720p,
        Quality::WebDl1080p,
        Quality::WebRip1080p,
        Quality::Bluray1080p,
    ]
    .into_iter()
    .map(|quality| {
        let limits = SizeLimits {
            min: 10.0,
            preferred: Some(50.0),
            max: Some(100.0),
        };
        (quality, limits)
    })
    .collect()
}

struct Fixture {
    profile: Profile,
    upgrade_allowed: bool,
    existing: Option<Existing>,
    limits: HashMap<Quality, SizeLimits>,
    custom_formats: Vec<ScoredFormat>,
    original_language: Option<&'static str>,
    movie_tags: Vec<i32>,
    blocklisted: Vec<String>,
    protocol_preference: ProtocolPreference,
    retention_days: Option<u32>,
    minimum_seeders: u32,
    now: Option<DateTime<Utc>>,
}

impl Fixture {
    fn new() -> Self {
        Self {
            profile: profile("any"),
            upgrade_allowed: true,
            existing: None,
            limits: limits(),
            custom_formats: Vec::new(),
            original_language: Some("en"),
            movie_tags: vec![1],
            blocklisted: Vec::new(),
            protocol_preference: ProtocolPreference::None,
            retention_days: None,
            minimum_seeders: 1,
            now: Some(fixed_now()),
        }
    }

    fn ctx(&self) -> Context<'_> {
        Context {
            movie: Movie {
                title: "The Matrix",
                year: Some(1999),
                runtime_minutes: Some(100),
                original_language: self.original_language,
                tags: &self.movie_tags,
            },
            profile: &self.profile,
            upgrade_allowed: self.upgrade_allowed,
            size_limits: &self.limits,
            custom_formats: &self.custom_formats,
            existing: self.existing,
            blocklisted: &self.blocklisted,
            protocol_preference: self.protocol_preference,
            retention_days: self.retention_days,
            minimum_seeders: self.minimum_seeders,
            now: self.now,
        }
    }

    fn rejections<'a>(&self, release: impl Into<ReleaseRef<'a>>, tags: &[i32]) -> Vec<R> {
        let candidate = Candidate {
            release: release.into(),
            indexer_priority: 25,
            indexer_tags: tags,
            indexer_retention_days: None,
            indexer_minimum_seeders: None,
        };
        evaluate(&self.ctx(), candidate).rejections
    }
}

const GOOD: &str = "The.Matrix.1999.1080p.BluRay.x264-SPARKS";
const FRENCH: &str = "The.Matrix.1999.FRENCH.1080p.BluRay.x264-A";

#[test]
fn a_blocklisted_release_is_rejected_and_others_are_not() {
    let mut fixture = Fixture::new();
    fixture.blocklisted = vec![GOOD.to_string()];
    assert_eq!(
        fixture.rejections(&release(GOOD, 5000, None), &[]),
        vec![R::Blocklisted]
    );
    assert_eq!(
        fixture.rejections(
            &release("The.Matrix.1999.1080p.BluRay.x264-OTHER", 5000, None),
            &[]
        ),
        vec![]
    );
}

#[test]
fn normalize_release_title_unifies_case_and_separators_only() {
    let dotted = normalize_release_title("The.Matrix.1999.1080p.BluRay.x264-ALPHA");
    assert_eq!(dotted, "the matrix 1999 1080p bluray x264 alpha");
    assert_eq!(
        normalize_release_title("the matrix 1999 1080p bluray x264 alpha"),
        dotted
    );
    assert_eq!(
        normalize_release_title("  THE_MATRIX--1999.[1080p].BLURAY_x264.alpha "),
        dotted
    );
    // Normalizing is idempotent, and different words stay different.
    assert_eq!(normalize_release_title(&dotted), dotted);
    assert_ne!(
        normalize_release_title("The.Matrix.1999.1080p.BluRay.x264-OTHER"),
        dotted
    );
    assert_eq!(normalize_release_title("..."), "");
}

#[test]
fn title_matching_folds_diacritics() {
    use crate::naming::normalize_title;
    // Scene names strip accents; the TMDB title keeps them.
    assert_eq!(
        normalize_title("Amélie Poulain"),
        normalize_title("Amelie Poulain")
    );
    assert_eq!(
        normalize_title("Beyoncé Movie"),
        normalize_title("Beyonce Movie")
    );
    assert_eq!(normalize_title("Æsop Weiß"), normalize_title("Aesop Weiss"));
    assert_ne!(normalize_title("Amélie"), normalize_title("Amelia"));

    let fixture = Fixture::new();
    let mut ctx = fixture.ctx();
    ctx.movie.title = "Amélie Poulain";
    ctx.movie.year = Some(2001);
    let release = release("Amelie.Poulain.2001.1080p.BluRay.x264-GROUP", 5000, None);
    let candidate = Candidate {
        release: (&release).into(),
        indexer_priority: 25,
        indexer_tags: &[],
        indexer_retention_days: None,
        indexer_minimum_seeders: None,
    };
    assert_eq!(evaluate(&ctx, candidate).rejections, vec![]);
}

#[test]
fn movie_title_matching_ignores_a_leading_the_in_both_directions() {
    let fixture = Fixture::new();
    let example = release("Example.2020.1080p.BluRay.x264-GROUP", 5000, None);
    let candidate = Candidate {
        release: (&example).into(),
        indexer_priority: 25,
        indexer_tags: &[],
        indexer_retention_days: None,
        indexer_minimum_seeders: None,
    };
    let mut ctx = fixture.ctx();
    ctx.movie.title = "The Example";
    ctx.movie.year = Some(2020);
    assert_eq!(evaluate(&ctx, candidate).rejections, vec![]);

    let the_example = release("The.Example.2020.1080p.BluRay.x264-GROUP", 5000, None);
    let candidate = Candidate {
        release: (&the_example).into(),
        indexer_priority: 25,
        indexer_tags: &[],
        indexer_retention_days: None,
        indexer_minimum_seeders: None,
    };
    let mut ctx = fixture.ctx();
    ctx.movie.title = "Example";
    ctx.movie.year = Some(2020);
    assert_eq!(evaluate(&ctx, candidate).rejections, vec![]);
}

#[test]
fn tv_title_matching_folds_diacritics_too() {
    let show = TvShow {
        title: "Amélie Show",
        original_title: None,
        original_language: None,
        aliases: &[],
        year: Some(2026),
        runtime_minutes: None,
        tags: &[],
    };
    let parsed = crate::tv_release::parse("Amelie.Show.S01E01.1080p.WEBDL.x264-GRP");
    assert!(super::same_show(&show, &parsed));
}

#[test]
fn tv_title_matching_ignores_a_leading_the_in_both_directions() {
    let show = TvShow {
        title: "The Example",
        original_title: None,
        original_language: None,
        aliases: &[],
        year: Some(2020),
        runtime_minutes: None,
        tags: &[],
    };
    let parsed = crate::tv_release::parse("Example.S01E01.1080p.WEBDL.x264-GRP");
    assert!(super::same_show(&show, &parsed));

    let show = TvShow {
        title: "Example",
        ..show
    };
    let parsed = crate::tv_release::parse("The.Example.S01E01.1080p.WEBDL.x264-GRP");
    assert!(super::same_show(&show, &parsed));
}

#[test]
fn tv_title_matching_does_not_drop_the_inside_theodosia() {
    let show = TvShow {
        title: "Theodosia",
        original_title: None,
        original_language: None,
        aliases: &[],
        year: Some(2020),
        runtime_minutes: None,
        tags: &[],
    };
    let parsed = crate::tv_release::parse("Odosia.S01E01.1080p.WEBDL.x264-GRP");
    assert!(!super::same_show(&show, &parsed));
}

#[test]
fn punctuation_only_titles_do_not_match() {
    let fixture = Fixture::new();
    let mut ctx = fixture.ctx();
    ctx.movie.title = "...";
    assert!(!super::same_movie(
        &ctx.movie,
        &crate::release::parse("...")
    ));
    let show = TvShow {
        title: "...",
        original_title: None,
        original_language: None,
        aliases: &[],
        year: None,
        runtime_minutes: None,
        tags: &[],
    };
    assert!(!super::same_show(&show, &crate::tv_release::parse("...")));
}

#[test]
fn tv_title_matching_accepts_a_show_alias() {
    let show = TvShow {
        title: "Example Show",
        original_title: None,
        original_language: None,
        aliases: &["Example Show Alias"],
        year: Some(2026),
        runtime_minutes: None,
        tags: &[],
    };
    let parsed = crate::tv_release::parse("Example.Show.Alias.S01E01.1080p.WEBDL.x264-GRP");
    assert!(super::same_show(&show, &parsed));
}

#[test]
fn tv_alias_with_a_later_season_matches_that_season_not_season_one() {
    let show = TvShow {
        title: "Mob Psycho 100",
        original_title: None,
        original_language: None,
        aliases: &["Mob Psycho 100 II"],
        year: Some(2016),
        runtime_minutes: None,
        tags: &[],
    };
    let parsed =
        crate::tv_release::parse("[LowPower-Raws] Mob Psycho 100 II - 07 (BD 1080P x264 FLACx2)");
    let parsed = crate::tv_release::resolve_title_season(
        &parsed,
        show.title,
        show.original_title,
        show.aliases,
    )
    .unwrap_or(parsed);
    assert!(super::same_show(&show, &parsed));
    let episodes = [
        crate::scoring::TvEpisode {
            id: 1,
            season: 1,
            episode: 7,
            absolute: Some(7),
            air_date: None,
            air_date_utc: None,
            runtime_minutes: None,
            monitored: true,
        },
        crate::scoring::TvEpisode {
            id: 2,
            season: 2,
            episode: 7,
            absolute: Some(19),
            air_date: None,
            air_date_utc: None,
            runtime_minutes: None,
            monitored: true,
        },
    ];
    assert_eq!(super::matched_episode_ids(&parsed, &episodes), [2]);
}

#[test]
fn tv_title_matching_rejects_an_alias_release_with_the_wrong_year() {
    let show = TvShow {
        title: "Example Show",
        original_title: None,
        original_language: None,
        aliases: &["Example Show Alias"],
        year: Some(2026),
        runtime_minutes: None,
        tags: &[],
    };
    let parsed = crate::tv_release::parse("Example.Show.Alias.2025.S01E01.1080p.WEBDL.x264-GRP");
    assert!(!super::same_show(&show, &parsed));
}

#[test]
fn a_blocklisted_release_is_rejected_under_a_retitled_variant() {
    let mut fixture = Fixture::new();
    fixture.blocklisted = vec![GOOD.to_string()];
    assert_eq!(
        fixture.rejections(
            &release("the matrix 1999 1080p bluray x264 sparks", 5000, None),
            &[]
        ),
        vec![R::Blocklisted]
    );
}

#[test]
fn a_matching_release_is_accepted() {
    let fixture = Fixture::new();
    assert_eq!(fixture.rejections(&release(GOOD, 5000, None), &[]), vec![]);
}

type Tweak = fn(&mut Fixture);

/// Name, release title, size in MB, fixture change, indexer tags, expected.
type Case<'a> = (&'a str, &'a str, u64, Tweak, &'a [i32], Vec<R>);

fn nothing(_: &mut Fixture) {}

#[test]
fn each_rejection_reason() {
    let other_title = "The.Matrix.Reloaded.2003.1080p.BluRay.x264-A";
    let other_year = "The.Matrix.2003.1080p.BluRay.x264-A";
    let dvd = "The.Matrix.1999.480p.DVDRip.XviD-A";
    let remux = "The.Matrix.1999.1080p.BluRay.REMUX.AVC-A";
    let multi = "The.Matrix.1999.MULTI.1080p.BluRay.x264-A";
    let cases: Vec<Case> = vec![
        (
            "other title",
            other_title,
            5000,
            nothing,
            &[],
            vec![R::WrongMovie],
        ),
        (
            "other year",
            other_year,
            5000,
            nothing,
            &[],
            vec![R::WrongMovie],
        ),
        (
            "case and punctuation are ignored",
            "the matrix (1999) [1080p] [BluRay]",
            5000,
            nothing,
            &[],
            vec![],
        ),
        (
            "quality not in profile",
            dvd,
            5000,
            nothing,
            &[],
            vec![R::QualityNotAllowed],
        ),
        (
            "quality listed but not allowed",
            remux,
            5000,
            nothing,
            &[],
            vec![R::QualityNotAllowed],
        ),
        (
            "below the minimum",
            GOOD,
            999,
            nothing,
            &[],
            vec![R::TooSmall],
        ),
        ("at the minimum", GOOD, 1000, nothing, &[], vec![]),
        ("at the maximum", GOOD, 10_000, nothing, &[], vec![]),
        (
            "above the maximum",
            GOOD,
            10_001,
            nothing,
            &[],
            vec![R::TooLarge],
        ),
        (
            "quality without limits",
            GOOD,
            1,
            |f| f.limits.clear(),
            &[],
            vec![],
        ),
        (
            "tagged language is wrong",
            FRENCH,
            5000,
            |f| f.profile.language = "en".into(),
            &[],
            vec![R::Language],
        ),
        (
            "tagged language is right",
            FRENCH,
            5000,
            |f| f.profile.language = "fr".into(),
            &[],
            vec![],
        ),
        (
            "untagged counts as original",
            GOOD,
            5000,
            |f| f.profile.language = "fr".into(),
            &[],
            vec![R::Language],
        ),
        (
            "untagged in the original language",
            GOOD,
            5000,
            |f| f.profile.language = "en".into(),
            &[],
            vec![],
        ),
        (
            "untagged with profile original",
            GOOD,
            5000,
            |f| f.profile.language = "original".into(),
            &[],
            vec![],
        ),
        (
            "multi satisfies any language",
            multi,
            5000,
            |f| f.profile.language = "fr".into(),
            &[],
            vec![],
        ),
        (
            "tagged, profile original",
            FRENCH,
            5000,
            |f| f.profile.language = "original".into(),
            &[],
            vec![R::Language],
        ),
        (
            "tagged in the movie original language, profile original",
            FRENCH,
            5000,
            |f| {
                f.profile.language = "original".into();
                f.original_language = Some("fr");
            },
            &[],
            vec![],
        ),
        (
            "untagged counts as a non-English original language",
            GOOD,
            5000,
            |f| {
                f.profile.language = "original".into();
                f.original_language = Some("fr");
            },
            &[],
            vec![],
        ),
        (
            "tagged greek satisfies a greek profile",
            "The.Matrix.1999.GREEK.1080p.BluRay.x264-A",
            5000,
            |f| f.profile.language = "el".into(),
            &[],
            vec![],
        ),
        (
            "tagged greek does not satisfy a french profile",
            "The.Matrix.1999.GREEK.1080p.BluRay.x264-A",
            5000,
            |f| f.profile.language = "fr".into(),
            &[],
            vec![R::Language],
        ),
        (
            "indexer tags share none",
            GOOD,
            5000,
            nothing,
            &[2, 3],
            vec![R::IndexerTags],
        ),
        (
            "indexer tags share one",
            GOOD,
            5000,
            nothing,
            &[2, 1],
            vec![],
        ),
    ];
    for (name, title, size, tweak, tags, expected) in cases {
        let mut fixture = Fixture::new();
        tweak(&mut fixture);
        let actual = fixture.rejections(&release(title, size, None), tags);
        assert_eq!(actual, expected, "{name}");
    }
}

#[test]
fn a_release_without_a_size_or_limits_skips_the_size_check() {
    let fixture = Fixture::new();
    let mut sized = release(GOOD, 1, None);
    assert_eq!(fixture.rejections(&sized, &[]), vec![R::TooSmall]);
    sized.size = None;
    assert_eq!(fixture.rejections(&sized, &[]), vec![]);

    // The quality has no entry in the size limits.
    let mut fixture = Fixture::new();
    fixture.limits.clear();
    assert_eq!(fixture.rejections(&release(GOOD, 1, None), &[]), vec![]);
}

#[test]
fn a_movie_without_a_runtime_skips_the_size_check() {
    let fixture = Fixture::new();
    let mut ctx = fixture.ctx();
    ctx.movie.runtime_minutes = None;
    let release = release(GOOD, 1, None);
    let candidate = Candidate {
        release: (&release).into(),
        indexer_priority: 25,
        indexer_tags: &[],
        indexer_retention_days: None,
        indexer_minimum_seeders: None,
    };
    assert_eq!(evaluate(&ctx, candidate).rejections, vec![]);
}

#[test]
fn every_broken_rule_is_listed_in_the_order_of_the_doc() {
    let fixture = Fixture::new();
    let wrong = release("Other.Film.2003.480p.DVDRip.XviD-A", 1, None);
    assert_eq!(
        fixture.rejections(&wrong, &[9]),
        vec![R::WrongMovie, R::QualityNotAllowed, R::IndexerTags]
    );
}

#[test]
fn upgrade_decisions_against_an_existing_file() {
    let existing = |quality, version| {
        Some(Existing {
            quality,
            version,
            custom_format_score: 0,
            indexer_flags_known: true,
        })
    };
    let hdtv = Quality::Hdtv720p;
    let web = Quality::WebDl1080p;
    let bluray = Quality::Bluray1080p;
    let proper = "The.Matrix.1999.PROPER.1080p.BluRay.x264-A";
    let web_rip = "The.Matrix.1999.1080p.WEBRip.x264-A";
    let web_dl = "The.Matrix.1999.1080p.WEB-DL.x264-A";
    let hdtv_name = "The.Matrix.1999.720p.HDTV.x264-A";
    let cases = [
        ("no file", None, true, GOOD, vec![]),
        (
            "better quality below the cutoff",
            existing(hdtv, 1),
            true,
            GOOD,
            vec![],
        ),
        (
            "equal to the existing file",
            existing(bluray, 1),
            true,
            GOOD,
            vec![R::CutoffMet],
        ),
        (
            "equal below the cutoff",
            existing(web, 1),
            true,
            web_dl,
            vec![R::NotAnUpgrade],
        ),
        (
            "group members are equal",
            existing(web, 1),
            true,
            web_rip,
            vec![R::NotAnUpgrade],
        ),
        (
            "lower quality",
            existing(web, 1),
            true,
            hdtv_name,
            vec![R::NotAnUpgrade],
        ),
        (
            "lower quality at the cutoff",
            existing(bluray, 1),
            true,
            web_dl,
            vec![R::CutoffMet],
        ),
        (
            "upgrades off",
            existing(hdtv, 1),
            false,
            GOOD,
            vec![R::UpgradesDisabled],
        ),
        (
            "proper replaces the same quality",
            existing(bluray, 1),
            true,
            proper,
            vec![],
        ),
        (
            "same revision again",
            existing(bluray, 2),
            true,
            proper,
            vec![R::CutoffMet],
        ),
        (
            "proper below the cutoff",
            existing(web, 1),
            true,
            "The.Matrix.1999.PROPER.1080p.WEB-DL.x264-A",
            vec![],
        ),
    ];
    for (name, existing, upgrade_allowed, title, expected) in cases {
        let mut fixture = Fixture::new();
        fixture.existing = existing;
        fixture.upgrade_allowed = upgrade_allowed;
        let actual = fixture.rejections(&release(title, 5000, None), &[]);
        assert_eq!(actual, expected, "{name}");
    }
}

fn order(fixture: &Fixture, candidates: &[(Release, i32)]) -> Vec<String> {
    let list = candidates.iter().map(|(release, priority)| Candidate {
        release: release.into(),
        indexer_priority: *priority,
        indexer_tags: &[],
        indexer_retention_days: None,
        indexer_minimum_seeders: None,
    });
    rank(&fixture.ctx(), list)
        .into_iter()
        .map(|decision| decision.candidate.release.title().to_owned())
        .collect()
}

#[test]
fn releases_compare_by_quality_then_revision_and_rejected_ones_come_last() {
    let fixture = Fixture::new();
    let name = |tag: &str| format!("The.Matrix.1999.{tag}-A");
    let bluray = name("1080p.BluRay.x264");
    let proper = name("PROPER.1080p.BluRay.x264");
    let web = name("1080p.WEB-DL.x264");
    let hdtv = name("720p.HDTV.x264");
    let remux = name("1080p.BluRay.REMUX.AVC");
    let candidates = [
        (release(&hdtv, 5000, Some(900)), 1),
        (release(&web, 5000, Some(900)), 1),
        (release(&remux, 5000, Some(900)), 1),
        (release(&bluray, 5000, Some(10)), 25),
        (release(&proper, 5000, Some(1)), 40),
    ];
    assert_eq!(
        order(&fixture, &candidates),
        [proper, bluray, web, hdtv, remux]
    );
}

#[test]
fn priority_seeders_and_size_break_ties_in_turn() {
    let fixture = Fixture::new();
    let title = |tag: &str| format!("The.Matrix.1999.1080p.BluRay.x264-{tag}");
    // A lower priority number wins over more seeders.
    let candidates = [
        (release(&title("A"), 5000, Some(1000)), 30),
        (release(&title("B"), 5000, Some(1)), 10),
    ];
    assert_eq!(order(&fixture, &candidates), [title("B"), title("A")]);
    // Seeders count on a log scale.
    let candidates = [
        (release(&title("A"), 5000, Some(10)), 25),
        (release(&title("B"), 5000, Some(1000)), 25),
    ];
    assert_eq!(order(&fixture, &candidates), [title("B"), title("A")]);
    // 40 and 45 seeders are equal, so the size decides: closest to the
    // preferred 5000 MB wins.
    let candidates = [
        (release(&title("A"), 9000, Some(45)), 25),
        (release(&title("B"), 4000, Some(40)), 25),
        (release(&title("C"), 5200, Some(40)), 25),
    ];
    assert_eq!(
        order(&fixture, &candidates),
        [title("C"), title("B"), title("A")]
    );
}

#[test]
fn without_a_preferred_size_the_larger_release_wins() {
    let mut fixture = Fixture::new();
    for limits in fixture.limits.values_mut() {
        limits.preferred = None;
    }
    let title = |tag: &str| format!("The.Matrix.1999.1080p.BluRay.x264-{tag}");
    let candidates = [
        (release(&title("A"), 3000, None), 25),
        (release(&title("B"), 8000, None), 25),
    ];
    assert_eq!(order(&fixture, &candidates), [title("B"), title("A")]);
}

#[test]
fn the_order_does_not_depend_on_the_input_order() {
    let fixture = Fixture::new();
    let title = |tag: &str| format!("The.Matrix.1999.1080p.BluRay.x264-{tag}");
    // Equal for every criterion: only the title decides.
    let mut candidates: Vec<_> = ["C", "A", "D", "B"]
        .into_iter()
        .map(|tag| (release(&title(tag), 5000, Some(5)), 25))
        .collect();
    let expected = order(&fixture, &candidates);
    assert_eq!(expected, [title("A"), title("B"), title("C"), title("D")]);
    for _ in 0..candidates.len() {
        candidates.rotate_left(1);
        assert_eq!(order(&fixture, &candidates), expected);
    }
    candidates.reverse();
    assert_eq!(order(&fixture, &candidates), expected);
}

#[test]
fn torrents_below_the_minimum_seeders_are_rejected_at_the_boundary() {
    type SeederCase<'a> = (&'a str, u32, Option<u32>, Vec<R>);
    let cases: Vec<SeederCase<'_>> = vec![
        (
            "one below the minimum is rejected",
            3,
            Some(2),
            vec![R::TooFewSeeders {
                minimum: 3,
                from_indexer: false,
            }],
        ),
        (
            "zero seeders is rejected",
            3,
            Some(0),
            vec![R::TooFewSeeders {
                minimum: 3,
                from_indexer: false,
            }],
        ),
        ("at the minimum is accepted", 3, Some(3), vec![]),
        ("above the minimum is accepted", 3, Some(4), vec![]),
        ("a minimum of zero turns the check off", 0, Some(0), vec![]),
        ("an unknown seeder count skips the check", 3, None, vec![]),
    ];
    for (name, minimum, seeders, expected) in cases {
        let mut fixture = Fixture::new();
        fixture.minimum_seeders = minimum;
        assert_eq!(
            fixture.rejections(&release(GOOD, 5000, seeders), &[]),
            expected,
            "{name}"
        );
    }
    // Usenet releases carry no seeder count and are exempt.
    let mut fixture = Fixture::new();
    fixture.minimum_seeders = 3;
    assert_eq!(fixture.rejections(&nzb(GOOD, 5000, Some(1)), &[]), vec![]);
}

#[test]
fn the_indexer_minimum_seeders_overrides_the_configured_minimum() {
    let mut fixture = Fixture::new();
    fixture.minimum_seeders = 1;
    let release = release(GOOD, 5000, Some(2));
    let candidate = |indexer_minimum_seeders| Candidate {
        release: (&release).into(),
        indexer_priority: 25,
        indexer_tags: &[],
        indexer_retention_days: None,
        indexer_minimum_seeders,
    };
    // Above the configured minimum, below the indexer's own minimum.
    assert_eq!(
        evaluate(&fixture.ctx(), candidate(Some(3))).rejections,
        vec![R::TooFewSeeders {
            minimum: 3,
            from_indexer: true,
        }]
    );
    assert_eq!(
        evaluate(&fixture.ctx(), candidate(Some(2))).rejections,
        vec![]
    );
    // Zero turns the check off for this indexer.
    assert_eq!(
        evaluate(&fixture.ctx(), candidate(Some(0))).rejections,
        vec![]
    );
    // Unset keeps the configured minimum.
    fixture.minimum_seeders = 3;
    assert_eq!(
        evaluate(&fixture.ctx(), candidate(None)).rejections,
        vec![R::TooFewSeeders {
            minimum: 3,
            from_indexer: false,
        }]
    );
}

#[test]
fn rejection_codes_and_reasons_are_stable_and_distinct() {
    let all = [
        R::WrongMovie,
        R::QualityNotAllowed,
        R::Blocklisted,
        R::TooSmall,
        R::TooLarge,
        R::Language,
        R::MinFormatScore,
        R::UpgradesDisabled,
        R::CutoffMet,
        R::NotAnUpgrade,
        R::IndexerTags,
        R::ProtocolNotAllowed,
        R::RetentionExceeded,
        R::TooFewSeeders {
            minimum: 3,
            from_indexer: false,
        },
        R::PasswordProtected,
    ];
    let mut codes = std::collections::BTreeSet::new();
    for rejection in all {
        assert!(codes.insert(rejection.code()), "duplicate code");
        assert!(!rejection.reason().is_empty());
        assert_eq!(rejection.to_string(), rejection.reason());
    }
    assert_eq!(codes.len(), all.len());
    assert_eq!(
        R::IndexerTags.reason(),
        "Indexer tags do not match any tag on the movie or show"
    );
}

#[test]
fn decision_exposes_ranking_factors_and_rank_entries_keeps_metadata() {
    let fixture = Fixture::new();
    let bluray = release("The.Matrix.1999.1080p.BluRay.x264-A", 5200, Some(42));
    let web = release("The.Matrix.1999.1080p.WEB-DL.x264-B", 5000, Some(100));
    let ranked = super::rank_entries(
        &fixture.ctx(),
        [
            (
                "indexer-web",
                Candidate {
                    release: (&web).into(),
                    indexer_priority: 10,
                    indexer_tags: &[],
                    indexer_retention_days: None,
                    indexer_minimum_seeders: None,
                },
            ),
            (
                "indexer-bluray",
                Candidate {
                    release: (&bluray).into(),
                    indexer_priority: 25,
                    indexer_tags: &[],
                    indexer_retention_days: None,
                    indexer_minimum_seeders: None,
                },
            ),
        ],
    );
    assert_eq!(ranked.len(), 2);
    assert_eq!(ranked[0].0, "indexer-bluray");
    assert_eq!(ranked[0].1.quality_rank(), Some(2));
    assert_eq!(ranked[0].1.seeder_score(), 2);
    assert_eq!(ranked[0].1.preferred_distance(), Some(200 * MB));
    assert_eq!(ranked[1].0, "indexer-web");
    assert_eq!(ranked[1].1.quality_rank(), Some(1));
    assert_eq!(ranked[1].1.seeder_score(), 2);
    assert_eq!(ranked[1].1.preferred_distance(), Some(0));
}

enum AnyRelease {
    Torrent(Release),
    Usenet(NzbRelease),
}

impl AnyRelease {
    fn as_ref(&self) -> ReleaseRef<'_> {
        match self {
            Self::Torrent(r) => r.into(),
            Self::Usenet(r) => r.into(),
        }
    }
}

fn order_mixed(fixture: &Fixture, candidates: &[(AnyRelease, i32)]) -> Vec<String> {
    let list = candidates.iter().map(|(release, priority)| Candidate {
        release: release.as_ref(),
        indexer_priority: *priority,
        indexer_tags: &[],
        indexer_retention_days: None,
        indexer_minimum_seeders: None,
    });
    rank(&fixture.ctx(), list)
        .into_iter()
        .map(|decision| decision.candidate.release.title().to_owned())
        .collect()
}

#[test]
fn protocol_preference_resolution_and_round_trip() {
    use ProtocolPreference as P;
    let cases = [
        (
            "profile overrides global",
            Some(P::PreferUsenet),
            P::PreferTorrent,
            P::PreferUsenet,
        ),
        (
            "profile explicit none overrides global",
            Some(P::None),
            P::PreferUsenet,
            P::None,
        ),
        (
            "profile none inherits global",
            None,
            P::PreferTorrent,
            P::PreferTorrent,
        ),
        ("both none", None, P::None, P::None),
        (
            "profile only usenet overrides global",
            Some(P::OnlyUsenet),
            P::PreferTorrent,
            P::OnlyUsenet,
        ),
    ];
    for (name, profile_pref, global_pref, expected) in cases {
        assert_eq!(P::resolve(profile_pref, global_pref), expected, "{name}");
    }
    for pref in [
        P::None,
        P::PreferUsenet,
        P::PreferTorrent,
        P::OnlyUsenet,
        P::OnlyTorrent,
    ] {
        assert_eq!(P::parse(pref.as_str()), Some(pref));
    }
    assert_eq!(P::parse("unknown"), None);
    assert_eq!(Protocol::Torrent.as_str(), "torrent");
    assert_eq!(Protocol::Usenet.as_str(), "usenet");
}

#[test]
fn usenet_retention_and_protocol_rejection_table() {
    use ProtocolPreference as P;
    let torrent_old = {
        let mut r = release(GOOD, 5000, Some(50));
        r.published = Some(fixed_now() - Duration::days(5000));
        r
    };
    let nzb_at_limit = nzb(GOOD, 5000, Some(1000 * 24));
    let nzb_limit_plus_23h = nzb(GOOD, 5000, Some(1000 * 24 + 23));
    let nzb_over_limit = nzb(GOOD, 5000, Some(1001 * 24));
    let nzb_under_one_day = nzb(GOOD, 5000, Some(23));
    let nzb_at_one_day = nzb(GOOD, 5000, Some(24));
    let nzb_one_hour_over_one_day = nzb(GOOD, 5000, Some(25));
    let nzb_almost_two_days = nzb(GOOD, 5000, Some(47));
    let nzb_unknown_age = nzb(GOOD, 5000, None);
    let nzb_future = nzb(GOOD, 5000, Some(-12));
    // usenet_date (1200 days) takes precedence over pubDate (5 days).
    let mut nzb_usenet_date_old = nzb(GOOD, 5000, Some(1200 * 24));
    nzb_usenet_date_old.published = Some(fixed_now() - Duration::days(5));
    // Falls back to pubDate when usenet_date is missing.
    let mut nzb_pubdate_fallback_old = nzb(GOOD, 5000, None);
    nzb_pubdate_fallback_old.published = Some(fixed_now() - Duration::days(1200));

    type RetentionCase<'a> = (
        &'a str,
        ReleaseRef<'a>,
        P,
        Option<u32>,
        Option<DateTime<Utc>>,
        Vec<R>,
    );
    let cases: Vec<RetentionCase<'_>> = vec![
        (
            "nzb at retention boundary is accepted",
            (&nzb_at_limit).into(),
            P::None,
            Some(1000),
            Some(fixed_now()),
            vec![],
        ),
        (
            "nzb 1000d23h is over a 1000 day limit by hours",
            (&nzb_limit_plus_23h).into(),
            P::None,
            Some(1000),
            Some(fixed_now()),
            vec![R::RetentionExceeded],
        ),
        (
            "nzb just under a one day limit is accepted",
            (&nzb_under_one_day).into(),
            P::None,
            Some(1),
            Some(fixed_now()),
            vec![],
        ),
        (
            "nzb exactly at a one day limit is accepted",
            (&nzb_at_one_day).into(),
            P::None,
            Some(1),
            Some(fixed_now()),
            vec![],
        ),
        (
            "nzb one hour over a one day limit is rejected",
            (&nzb_one_hour_over_one_day).into(),
            P::None,
            Some(1),
            Some(fixed_now()),
            vec![R::RetentionExceeded],
        ),
        (
            "nzb almost 48 hours old is over a one day limit",
            (&nzb_almost_two_days).into(),
            P::None,
            Some(1),
            Some(fixed_now()),
            vec![R::RetentionExceeded],
        ),
        (
            "nzb over retention is rejected",
            (&nzb_over_limit).into(),
            P::None,
            Some(1000),
            Some(fixed_now()),
            vec![R::RetentionExceeded],
        ),
        (
            "retention 0 means unlimited",
            (&nzb_over_limit).into(),
            P::None,
            Some(0),
            Some(fixed_now()),
            vec![],
        ),
        (
            "retention None means unlimited",
            (&nzb_over_limit).into(),
            P::None,
            None,
            Some(fixed_now()),
            vec![],
        ),
        (
            "now None skips retention check",
            (&nzb_over_limit).into(),
            P::None,
            Some(1000),
            None,
            vec![],
        ),
        (
            "nzb with unknown age skips retention",
            (&nzb_unknown_age).into(),
            P::None,
            Some(1000),
            Some(fixed_now()),
            vec![],
        ),
        (
            "nzb with future timestamp clamps to 0",
            (&nzb_future).into(),
            P::None,
            Some(1),
            Some(fixed_now()),
            vec![],
        ),
        (
            "usenet_date overrides pubDate for retention",
            (&nzb_usenet_date_old).into(),
            P::None,
            Some(1000),
            Some(fixed_now()),
            vec![R::RetentionExceeded],
        ),
        (
            "pubDate fallback used for retention",
            (&nzb_pubdate_fallback_old).into(),
            P::None,
            Some(1000),
            Some(fixed_now()),
            vec![R::RetentionExceeded],
        ),
        (
            "torrent ignores retention limit",
            (&torrent_old).into(),
            P::None,
            Some(10),
            Some(fixed_now()),
            vec![],
        ),
        (
            "only_usenet rejects torrent",
            (&torrent_old).into(),
            P::OnlyUsenet,
            None,
            Some(fixed_now()),
            vec![R::ProtocolNotAllowed],
        ),
        (
            "only_usenet accepts nzb",
            (&nzb_at_limit).into(),
            P::OnlyUsenet,
            Some(2000),
            Some(fixed_now()),
            vec![],
        ),
        (
            "only_torrent rejects nzb",
            (&nzb_at_limit).into(),
            P::OnlyTorrent,
            None,
            Some(fixed_now()),
            vec![R::ProtocolNotAllowed],
        ),
        (
            "only_torrent accepts torrent",
            (&torrent_old).into(),
            P::OnlyTorrent,
            None,
            Some(fixed_now()),
            vec![],
        ),
        (
            "only_torrent + expired nzb lists both reasons in order",
            (&nzb_over_limit).into(),
            P::OnlyTorrent,
            Some(1000),
            Some(fixed_now()),
            vec![R::ProtocolNotAllowed, R::RetentionExceeded],
        ),
    ];

    for (name, rel, pref, retention, now, expected) in cases {
        let mut fixture = Fixture::new();
        fixture.protocol_preference = pref;
        fixture.retention_days = retention;
        fixture.now = now;
        assert_eq!(fixture.rejections(rel, &[]), expected, "{name}");
    }
}

#[test]
fn a_password_protected_nzb_is_rejected_and_an_unprotected_one_is_not() {
    let fixture = Fixture::new();
    let mut protected = nzb(GOOD, 5000, Some(24));
    protected.password_protected = Some(true);
    assert_eq!(
        fixture.rejections(&protected, &[]),
        vec![R::PasswordProtected]
    );
    assert_eq!(R::PasswordProtected.code(), "password_protected");

    let mut clean = nzb(GOOD, 5000, Some(24));
    clean.password_protected = Some(false);
    assert_eq!(fixture.rejections(&clean, &[]), vec![]);
    let unmarked = nzb(GOOD, 5000, Some(24));
    assert_eq!(fixture.rejections(&unmarked, &[]), vec![]);
    // Torrents carry no password flag and are never rejected for it.
    assert_eq!(fixture.rejections(&release(GOOD, 5000, None), &[]), vec![]);
}

#[test]
fn protocol_preference_chooses_preferred_protocol_when_both_are_available() {
    use ProtocolPreference as P;
    let title = |tag: &str| format!("The.Matrix.1999.1080p.BluRay.x264-{tag}");
    let web_title = "The.Matrix.1999.1080p.WEB-DL.x264-WEB";
    let proper_title = "The.Matrix.1999.PROPER.1080p.BluRay.x264-PROPER";

    // Table of (case name, preference, candidates, expected top title).
    type PreferenceCase<'a> = (&'a str, P, Vec<(AnyRelease, i32)>, String);
    let cases: Vec<PreferenceCase<'_>> = vec![
        (
            "prefer_usenet picks usenet over higher-priority torrent of same quality",
            P::PreferUsenet,
            vec![
                (
                    AnyRelease::Torrent(release(&title("TOR"), 5000, Some(500))),
                    1,
                ),
                (AnyRelease::Usenet(nzb(&title("NZB"), 5000, Some(200))), 40),
            ],
            title("NZB"),
        ),
        (
            "prefer_torrent picks torrent over higher-priority usenet of same quality",
            P::PreferTorrent,
            vec![
                (AnyRelease::Usenet(nzb(&title("NZB"), 5000, Some(1))), 1),
                (
                    AnyRelease::Torrent(release(&title("TOR"), 5000, Some(2))),
                    40,
                ),
            ],
            title("TOR"),
        ),
        (
            "higher quality still beats protocol preference",
            P::PreferUsenet,
            vec![
                (AnyRelease::Usenet(nzb(web_title, 5000, Some(1))), 1),
                (
                    AnyRelease::Torrent(release(&title("TOR"), 5000, Some(10))),
                    25,
                ),
            ],
            title("TOR"),
        ),
        (
            "higher revision still beats protocol preference",
            P::PreferUsenet,
            vec![
                (AnyRelease::Usenet(nzb(&title("NZB"), 5000, Some(1))), 1),
                (
                    AnyRelease::Torrent(release(proper_title, 5000, Some(10))),
                    25,
                ),
            ],
            proper_title.to_owned(),
        ),
        (
            "no preference lets indexer priority decide across protocols",
            P::None,
            vec![
                (AnyRelease::Usenet(nzb(&title("NZB"), 5000, Some(1))), 30),
                (
                    AnyRelease::Torrent(release(&title("TOR"), 5000, Some(10))),
                    10,
                ),
            ],
            title("TOR"),
        ),
        (
            "only_usenet accepts usenet and pushes rejected torrent last",
            P::OnlyUsenet,
            vec![
                (
                    AnyRelease::Torrent(release(proper_title, 5000, Some(999))),
                    1,
                ),
                (AnyRelease::Usenet(nzb(web_title, 5000, Some(500))), 50),
            ],
            web_title.to_owned(),
        ),
        (
            "only_torrent accepts torrent and pushes rejected usenet last",
            P::OnlyTorrent,
            vec![
                (AnyRelease::Usenet(nzb(proper_title, 5000, Some(1))), 1),
                (AnyRelease::Torrent(release(web_title, 5000, Some(1))), 50),
            ],
            web_title.to_owned(),
        ),
    ];

    for (name, pref, candidates, expected_first) in cases {
        let mut fixture = Fixture::new();
        fixture.protocol_preference = pref;
        let ordered = order_mixed(&fixture, &candidates);
        assert_eq!(ordered[0], expected_first, "{name}: got {ordered:?}");
    }
}

#[test]
fn usenet_age_replaces_seeders_and_falls_through_to_size_within_same_bucket() {
    let fixture = Fixture::new();
    let title = |tag: &str| format!("The.Matrix.1999.1080p.BluRay.x264-{tag}");

    // Newer age bucket beats older age bucket even when the older one is closer
    // to preferred size (5000 MB).
    let candidates = [
        (
            AnyRelease::Usenet(nzb(&title("OLD"), 5000, Some(24 * 60))),
            25,
        ), // bucket 3 (~60d)
        (AnyRelease::Usenet(nzb(&title("NEW"), 9000, Some(1))), 25), // bucket 0 (1h)
        (
            AnyRelease::Usenet(nzb(&title("MID"), 5000, Some(24 * 5))),
            25,
        ), // bucket 2 (5d)
        (AnyRelease::Usenet(nzb(&title("UNK"), 5000, None)), 25),    // unknown age
    ];
    assert_eq!(
        order_mixed(&fixture, &candidates),
        [title("NEW"), title("MID"), title("OLD"), title("UNK")]
    );

    // Within the same age bucket (~100d vs ~105d are both bucket 3), size decides
    // (closest to 5000 MB wins).
    let same_bucket = [
        (
            AnyRelease::Usenet(nzb(&title("FAR"), 9000, Some(24 * 100))),
            25,
        ),
        (
            AnyRelease::Usenet(nzb(&title("MID"), 4000, Some(24 * 102))),
            25,
        ),
        (
            AnyRelease::Usenet(nzb(&title("NEAR"), 5200, Some(24 * 105))),
            25,
        ),
    ];
    assert_eq!(
        order_mixed(&fixture, &same_bucket),
        [title("NEAR"), title("MID"), title("FAR")]
    );

    // Decision exposes age_hours and age_score for Usenet releases, and 0 seeder_score.
    let rel = nzb(&title("CHECK"), 5000, Some(10));
    let decision = evaluate(
        &fixture.ctx(),
        Candidate {
            release: (&rel).into(),
            indexer_priority: 25,
            indexer_tags: &[],
            indexer_retention_days: None,
            indexer_minimum_seeders: None,
        },
    );
    assert_eq!(decision.protocol(), Protocol::Usenet);
    assert_eq!(decision.age_hours(), Some(10));
    assert_eq!(decision.age_score(), Some(1));
    assert_eq!(decision.seeder_score(), 0);
}

#[test]
fn mixed_protocol_order_is_transitive_and_independent_of_input_order() {
    let title = |tag: &str| format!("The.Matrix.1999.1080p.BluRay.x264-{tag}");
    for pref in [
        ProtocolPreference::None,
        ProtocolPreference::PreferUsenet,
        ProtocolPreference::PreferTorrent,
    ] {
        let mut fixture = Fixture::new();
        fixture.protocol_preference = pref;
        let mut candidates = vec![
            (
                AnyRelease::Torrent(release(&title("T1"), 4000, Some(1000))),
                25,
            ),
            (
                AnyRelease::Torrent(release(&title("T2"), 5000, Some(10))),
                25,
            ),
            (AnyRelease::Usenet(nzb(&title("U1"), 4500, Some(1))), 25),
            (
                AnyRelease::Usenet(nzb(&title("U2"), 5000, Some(24 * 200))),
                25,
            ),
        ];
        let expected = order_mixed(&fixture, &candidates);
        for _ in 0..candidates.len() {
            candidates.rotate_left(1);
            assert_eq!(order_mixed(&fixture, &candidates), expected, "{pref:?}");
        }
        candidates.reverse();
        assert_eq!(order_mixed(&fixture, &candidates), expected, "{pref:?}");
    }
}

#[test]
fn mixed_protocols_compare_health_on_one_scale_under_no_preference() {
    // Same quality, revision and indexer priority for every case, so only
    // protocol health and then size decide. The preferred size is 5000 MB.
    // The minimum seeders check is off so a torrent with no seeders is
    // accepted and health alone decides against it.
    let mut fixture = Fixture::new();
    fixture.minimum_seeders = 0;
    let title = |tag: &str| format!("The.Matrix.1999.1080p.BluRay.x264-{tag}");

    // A torrent with 5000 seeders (bucket 4, badness 2) beats a 400 day old
    // NZB (bucket 4, badness 4), even though the NZB is further from the
    // preferred size only after health: health comes first.
    let ordered = order_mixed(
        &fixture,
        &[
            (
                AnyRelease::Usenet(nzb(&title("OLD"), 9000, Some(24 * 400))),
                25,
            ),
            (
                AnyRelease::Torrent(release(&title("TOR"), 4000, Some(5000))),
                25,
            ),
        ],
    );
    assert_eq!(ordered, [title("TOR"), title("OLD")]);

    // A brand new NZB (bucket 0, badness 0) beats a torrent with no seeders
    // (bucket 0, badness 6).
    let ordered = order_mixed(
        &fixture,
        &[
            (
                AnyRelease::Torrent(release(&title("TOR"), 9000, Some(0))),
                25,
            ),
            (AnyRelease::Usenet(nzb(&title("NEW"), 4000, Some(1))), 25),
        ],
    );
    assert_eq!(ordered, [title("NEW"), title("TOR")]);

    // An NZB of unknown age (badness 7) loses to a torrent with no seeders
    // (badness 6).
    let ordered = order_mixed(
        &fixture,
        &[
            (AnyRelease::Usenet(nzb(&title("UNK"), 9000, None)), 25),
            (
                AnyRelease::Torrent(release(&title("TOR"), 4000, Some(0))),
                25,
            ),
        ],
    );
    assert_eq!(ordered, [title("TOR"), title("UNK")]);

    // Equal badness (99 seeders and a 400 day old NZB are both badness 4)
    // falls through to size: the NZB at the preferred size wins over the
    // torrent far from it, and the other way round when the sizes swap.
    let ordered = order_mixed(
        &fixture,
        &[
            (
                AnyRelease::Torrent(release(&title("TOR"), 9000, Some(99))),
                25,
            ),
            (
                AnyRelease::Usenet(nzb(&title("NZBP"), 5000, Some(24 * 400))),
                25,
            ),
        ],
    );
    assert_eq!(ordered, [title("NZBP"), title("TOR")]);
    let ordered = order_mixed(
        &fixture,
        &[
            (
                AnyRelease::Usenet(nzb(&title("NZBP"), 9000, Some(24 * 400))),
                25,
            ),
            (
                AnyRelease::Torrent(release(&title("TOR"), 5000, Some(99))),
                25,
            ),
        ],
    );
    assert_eq!(ordered, [title("TOR"), title("NZBP")]);
}

#[test]
fn indexer_advertised_retention_combines_with_the_configured_limit() {
    let title = "The.Matrix.1999.1080p.BluRay.x264-SPARKS";
    type RetentionCase = (&'static str, NzbRelease, Option<u32>, Option<u32>, Vec<R>);
    let cases: Vec<RetentionCase> = vec![
        (
            "advertised limit alone rejects",
            nzb(title, 5000, Some(1001 * 24)),
            None,
            Some(1000),
            vec![R::RetentionExceeded],
        ),
        (
            "the smaller advertised limit wins over the configured one",
            nzb(title, 5000, Some(1500 * 24)),
            Some(2000),
            Some(1000),
            vec![R::RetentionExceeded],
        ),
        (
            "the smaller configured limit wins over the advertised one",
            nzb(title, 5000, Some(1500 * 24)),
            Some(1000),
            Some(2000),
            vec![R::RetentionExceeded],
        ),
        (
            "within both limits is accepted",
            nzb(title, 5000, Some(500 * 24)),
            Some(1000),
            Some(2000),
            vec![],
        ),
        (
            "an advertised limit of 0 sets no limit",
            nzb(title, 5000, Some(5000 * 24)),
            None,
            Some(0),
            vec![],
        ),
    ];
    for (name, rel, configured, advertised, expected) in cases {
        let mut fixture = Fixture::new();
        fixture.retention_days = configured;
        let decision = evaluate(
            &fixture.ctx(),
            Candidate {
                release: (&rel).into(),
                indexer_priority: 25,
                indexer_tags: &[],
                indexer_retention_days: advertised,
                indexer_minimum_seeders: None,
            },
        );
        assert_eq!(decision.rejections, expected, "{name}");
    }

    // Torrents ignore the advertised limit too.
    let rel = release(title, 5000, Some(50));
    let fixture = Fixture::new();
    let decision = evaluate(
        &fixture.ctx(),
        Candidate {
            release: (&rel).into(),
            indexer_priority: 25,
            indexer_tags: &[],
            indexer_retention_days: Some(1),
            indexer_minimum_seeders: None,
        },
    );
    assert_eq!(decision.rejections, Vec::<R>::new());
}

fn title_format(name: &str, pattern: &str, score: i32) -> ScoredFormat {
    ScoredFormat {
        format: CustomFormat {
            include_custom_format_when_renaming: false,
            name: name.to_owned(),
            kind: MediaKind::Movie,
            specifications: vec![Specification {
                name: name.to_owned(),
                implementation: "ReleaseTitleSpecification".to_owned(),
                negate: false,
                required: true,
                fields: vec![Field {
                    name: "value".to_owned(),
                    value: serde_json::Value::from(pattern),
                }],
            }],
        },
        score,
    }
}

fn flag_format(name: &str, kind: MediaKind, value: i32, score: i32) -> ScoredFormat {
    ScoredFormat {
        format: CustomFormat {
            include_custom_format_when_renaming: false,
            name: name.to_owned(),
            kind,
            specifications: vec![Specification {
                name: name.to_owned(),
                implementation: "IndexerFlagSpecification".to_owned(),
                negate: false,
                required: true,
                fields: vec![Field {
                    name: "value".to_owned(),
                    value: serde_json::Value::from(value),
                }],
            }],
        },
        score,
    }
}

#[test]
fn an_indexer_flag_format_scores_only_flagged_releases() {
    // TRaSH's FreeLeech format asks for flag 1 and scores it 100 here, so
    // the flag alone decides the minimum format score.
    let mut fixture = Fixture::new();
    fixture.profile.min_format_score = 100;
    fixture.custom_formats = vec![
        flag_format("FreeLeech", MediaKind::Movie, 1, 100),
        flag_format("Scene", MediaKind::Movie, 128, 50),
    ];
    let ctx = fixture.ctx();
    fn candidate<'a>(release: ReleaseRef<'a>) -> Candidate<'a> {
        Candidate {
            release,
            indexer_priority: 25,
            indexer_tags: &[],
            indexer_retention_days: None,
            indexer_minimum_seeders: None,
        }
    }

    let mut flagged = release(GOOD, 5000, Some(10));
    flagged.indexer_flags = vec![1];
    let decision = evaluate(&ctx, candidate((&flagged).into()));
    assert_eq!(decision.custom_format_score(), 100);
    assert_eq!(decision.matched_formats(), [("FreeLeech".to_owned(), 100)]);
    assert!(decision.accepted(), "{:?}", decision.rejections);

    let plain = release(GOOD, 5000, Some(10));
    let decision = evaluate(&ctx, candidate((&plain).into()));
    assert_eq!(decision.custom_format_score(), 0);
    assert!(decision.matched_formats().is_empty());
    assert_eq!(decision.rejections, vec![R::MinFormatScore]);

    let mut scene = nzb(GOOD, 5000, Some(10));
    scene.indexer_flags = vec![128];
    let decision = evaluate(&ctx, candidate((&scene).into()));
    assert_eq!(decision.custom_format_score(), 50);
    assert_eq!(decision.matched_formats(), [("Scene".to_owned(), 50)]);
}

#[test]
fn unknown_file_flags_ignore_indexer_flag_conditions_on_both_sides() {
    let mut fixture = Fixture::new();
    fixture.profile.cutoff_format_score = 200;
    fixture.profile.min_upgrade_format_score = 1;
    fixture.custom_formats = vec![flag_format("FreeLeech", MediaKind::Movie, 1, 100)];
    fixture.existing = Some(Existing {
        quality: Quality::Bluray1080p,
        version: 1,
        custom_format_score: 0,
        indexer_flags_known: false,
    });
    let mut flagged = release(GOOD, 5000, Some(10));
    flagged.indexer_flags = vec![1];
    let decision = evaluate(
        &fixture.ctx(),
        Candidate {
            release: (&flagged).into(),
            indexer_priority: 25,
            indexer_tags: &[],
            indexer_retention_days: None,
            indexer_minimum_seeders: None,
        },
    );
    assert_eq!(
        decision.custom_format_score(),
        0,
        "flag conditions are ignored on the release side"
    );
    assert!(decision.matched_formats().is_empty());
    assert_eq!(decision.rejections, vec![R::NotAnUpgrade]);

    // With known flags on the file the release scores its flag; it is
    // still not an upgrade because the file already has the same score.
    fixture.existing = Some(Existing {
        quality: Quality::Bluray1080p,
        version: 1,
        custom_format_score: 100,
        indexer_flags_known: true,
    });
    let decision = evaluate(
        &fixture.ctx(),
        Candidate {
            release: (&flagged).into(),
            indexer_priority: 25,
            indexer_tags: &[],
            indexer_retention_days: None,
            indexer_minimum_seeders: None,
        },
    );
    assert_eq!(decision.custom_format_score(), 100);
    assert_eq!(decision.rejections, vec![R::NotAnUpgrade]);
}

#[test]
fn higher_custom_format_score_wins_for_same_quality_but_not_over_higher_quality() {
    let mut fixture = Fixture::new();
    fixture.custom_formats = vec![
        title_format("HDR", r"\bHDR\b", 500),
        title_format("Atmos", r"\bAtmos\b", 250),
        title_format("BadGroup", r"-BAD$", -1000),
    ];

    let plain = "The.Matrix.1999.PROPER.1080p.BluRay.x264-PLAIN";
    let hdr = "The.Matrix.1999.1080p.BluRay.HDR.x264-HDR";
    let hdr_atmos = "The.Matrix.1999.1080p.BluRay.HDR.Atmos.x264-BOTH";
    let web_hdr_atmos = "The.Matrix.1999.1080p.WEB-DL.HDR.Atmos.x264-WEB";

    let candidates = [
        (release(web_hdr_atmos, 5000, Some(1000)), 1),
        (release(plain, 5000, Some(1000)), 1),
        (release(hdr, 5000, Some(10)), 30),
        (release(hdr_atmos, 5000, Some(1)), 50),
    ];
    // Bluray-1080p beats WEB-DL-1080p even when WEB-DL has a higher format score;
    // within Bluray-1080p, score 750 > 500 > 0 (even though plain is PROPER with better priority & seeders).
    assert_eq!(
        order(&fixture, &candidates),
        [hdr_atmos, hdr, plain, web_hdr_atmos]
    );

    let scored = release(hdr_atmos, 5000, Some(1));
    let decision = evaluate(
        &fixture.ctx(),
        Candidate {
            release: (&scored).into(),
            indexer_priority: 25,
            indexer_tags: &[],
            indexer_retention_days: None,
            indexer_minimum_seeders: None,
        },
    );
    assert_eq!(decision.custom_format_score(), 750);
}

#[test]
fn release_below_min_format_score_is_rejected_with_that_reason() {
    let mut fixture = Fixture::new();
    fixture.profile.min_format_score = 100;
    fixture.custom_formats = vec![
        title_format("HDR", r"\bHDR\b", 200),
        title_format("Bad", r"\bBAD\b", -500),
    ];

    let below = release("The.Matrix.1999.1080p.BluRay.x264-A", 5000, Some(10));
    let negative = release("The.Matrix.1999.1080p.BluRay.BAD.x264-A", 5000, Some(10));
    let passing = release("The.Matrix.1999.1080p.BluRay.HDR.x264-A", 5000, Some(10));

    assert_eq!(fixture.rejections(&below, &[]), vec![R::MinFormatScore]);
    assert_eq!(fixture.rejections(&negative, &[]), vec![R::MinFormatScore]);
    assert_eq!(fixture.rejections(&passing, &[]), vec![]);

    // Rejection order: Language before MinFormatScore before UpgradesDisabled.
    fixture.profile.language = "fr".into();
    fixture.upgrade_allowed = false;
    fixture.existing = Some(Existing {
        quality: Quality::Bluray1080p,
        version: 1,
        custom_format_score: 0,
        indexer_flags_known: true,
    });
    assert_eq!(
        fixture.rejections(&below, &[]),
        vec![R::Language, R::MinFormatScore, R::UpgradesDisabled]
    );
}

#[test]
fn custom_format_score_upgrade_and_cutoff_rules() {
    let mut fixture = Fixture::new();
    fixture.profile.cutoff_format_score = 500;
    fixture.profile.min_upgrade_format_score = 100;
    fixture.custom_formats = vec![
        title_format("Plus50", r"\bP50\b", 50),
        title_format("Plus100", r"\bP100\b", 100),
        title_format("Plus600", r"\bP600\b", 600),
    ];

    let bluray = Quality::Bluray1080p; // at quality cutoff
    let web = Quality::WebDl1080p; // below quality cutoff

    // Same quality, existing below cutoffFormatScore (200 < 500), gain is 100 (>= 100): upgrades.
    fixture.existing = Some(Existing {
        quality: bluray,
        version: 1,
        custom_format_score: 200,
        indexer_flags_known: true,
    });
    assert_eq!(
        fixture.rejections(
            &release("The.Matrix.1999.1080p.BluRay.P600.x264-A", 5000, None),
            &[]
        ),
        vec![]
    );

    // Same quality, existing below cutoffFormatScore (0 < 500), gain is 50 (< 100): NotAnUpgrade.
    fixture.existing = Some(Existing {
        quality: bluray,
        version: 1,
        custom_format_score: 0,
        indexer_flags_known: true,
    });
    assert_eq!(
        fixture.rejections(
            &release("The.Matrix.1999.1080p.BluRay.P50.x264-A", 5000, None),
            &[]
        ),
        vec![R::NotAnUpgrade]
    );

    // Existing at both quality cutoff and cutoffFormatScore (500 >= 500): not upgraded for score.
    fixture.existing = Some(Existing {
        quality: bluray,
        version: 1,
        custom_format_score: 500,
        indexer_flags_known: true,
    });
    assert_eq!(
        fixture.rejections(
            &release("The.Matrix.1999.1080p.BluRay.P600.x264-A", 5000, None),
            &[]
        ),
        vec![R::CutoffMet]
    );

    // Existing below quality cutoff but at cutoffFormatScore (500 >= 500):
    // same quality with higher score is rejected, higher quality still upgrades.
    fixture.existing = Some(Existing {
        quality: web,
        version: 1,
        custom_format_score: 500,
        indexer_flags_known: true,
    });
    assert_eq!(
        fixture.rejections(
            &release("The.Matrix.1999.1080p.WEB-DL.P600.x264-A", 5000, None),
            &[]
        ),
        vec![R::NotAnUpgrade]
    );
    assert_eq!(
        fixture.rejections(
            &release("The.Matrix.1999.1080p.BluRay.x264-A", 5000, None),
            &[]
        ),
        vec![]
    );

    // Same quality and same score (100), higher revision (PROPER) still upgrades.
    fixture.existing = Some(Existing {
        quality: bluray,
        version: 1,
        custom_format_score: 100,
        indexer_flags_known: true,
    });
    assert_eq!(
        fixture.rejections(
            &release(
                "The.Matrix.1999.PROPER.1080p.BluRay.P100.x264-A",
                5000,
                None
            ),
            &[]
        ),
        vec![]
    );

    // Same quality, lower score than existing, higher revision (PROPER) does NOT upgrade.
    assert_eq!(
        fixture.rejections(
            &release("The.Matrix.1999.PROPER.1080p.BluRay.x264-A", 5000, None),
            &[]
        ),
        vec![R::NotAnUpgrade]
    );
}

#[test]
fn a_movie_without_a_file_is_wanted() {
    assert!(wants_file(&profile("en"), true, None));
}

#[test]
fn a_file_below_the_cutoff_keeps_the_search_wanted() {
    let existing = Existing {
        quality: Quality::WebDl1080p,
        version: 1,
        custom_format_score: 0,
        indexer_flags_known: true,
    };
    assert!(below_cutoff(&profile("en"), existing));
    assert!(wants_file(&profile("en"), true, Some(existing)));
}

#[test]
fn a_file_at_the_cutoff_is_never_wanted() {
    let existing = Existing {
        quality: Quality::Bluray1080p,
        version: 1,
        custom_format_score: 0,
        indexer_flags_known: true,
    };
    assert!(!below_cutoff(&profile("en"), existing));
    assert!(!wants_file(&profile("en"), true, Some(existing)));
}

#[test]
fn upgrades_disabled_wants_no_file() {
    let existing = Existing {
        quality: Quality::WebDl1080p,
        version: 1,
        custom_format_score: 0,
        indexer_flags_known: true,
    };
    assert!(!wants_file(&profile("en"), false, Some(existing)));
}

use super::{
    TvContext, TvEpisode, TvExisting, TvShow, TvTarget, episode_is_wanted, evaluate_tv, rank_tv,
};

fn tv_episode(
    id: i32,
    season: i32,
    episode: i32,
    air_date: Option<&'static str>,
) -> TvEpisode<'static> {
    TvEpisode {
        id,
        season,
        episode,
        absolute: Some(season * 100 + episode),
        air_date,
        air_date_utc: None,
        runtime_minutes: Some(60),
        monitored: true,
    }
}

fn tv_episodes() -> Vec<TvEpisode<'static>> {
    vec![
        tv_episode(1, 1, 1, Some("2026-01-01")),
        tv_episode(2, 1, 2, Some("2026-01-08")),
        tv_episode(3, 1, 3, Some("2026-01-15")),
        tv_episode(4, 2, 1, Some("2027-01-01")),
    ]
}

struct TvFixture {
    episodes: Vec<TvEpisode<'static>>,
    existing: HashMap<i32, TvExisting>,
    active: Vec<i32>,
    blocklisted: Vec<String>,
    manual_override: bool,
    seeders: Option<u32>,
    minimum_seeders: u32,
    protocol_preference: ProtocolPreference,
    retention_days: Option<u32>,
    now: Option<DateTime<Utc>>,
    custom_formats: Vec<ScoredFormat>,
    min_format_score: i32,
    cutoff_format_score: i32,
    min_upgrade_format_score: i32,
    limits: HashMap<Quality, SizeLimits>,
    show_runtime_minutes: Option<u32>,
    show_original_language: Option<&'static str>,
    show_tags: Vec<i32>,
    indexer_tags: Vec<i32>,
}

impl TvFixture {
    fn new() -> Self {
        Self {
            episodes: tv_episodes(),
            existing: HashMap::new(),
            active: Vec::new(),
            blocklisted: Vec::new(),
            manual_override: false,
            seeders: Some(10),
            minimum_seeders: 1,
            protocol_preference: ProtocolPreference::None,
            retention_days: None,
            now: Some(fixed_now()),
            custom_formats: Vec::new(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_format_score: 1,
            limits: limits(),
            show_runtime_minutes: Some(60),
            show_original_language: Some("en"),
            show_tags: vec![1],
            indexer_tags: Vec::new(),
        }
    }

    fn decide(&self, title: &str, size_mb: u64) -> super::TvDecision<'static> {
        self.decide_target(title, size_mb, TvTarget::Episode(2))
    }

    fn decide_target(
        &self,
        title: &str,
        size_mb: u64,
        target: TvTarget,
    ) -> super::TvDecision<'static> {
        let rel = release(title, size_mb, self.seeders);
        self.decide_release(ReleaseRef::Torrent(Box::leak(Box::new(rel))), target)
    }

    fn decide_usenet(&self, release: NzbRelease, target: TvTarget) -> super::TvDecision<'static> {
        self.decide_release(ReleaseRef::Usenet(Box::leak(Box::new(release))), target)
    }

    fn decide_release(
        &self,
        release: ReleaseRef<'static>,
        target: TvTarget,
    ) -> super::TvDecision<'static> {
        let mut profile = profile("any");
        profile.min_format_score = self.min_format_score;
        profile.cutoff_format_score = self.cutoff_format_score;
        profile.min_upgrade_format_score = self.min_upgrade_format_score;
        let profile = Box::leak(Box::new(profile));
        let custom_formats: &'static [ScoredFormat] =
            Box::leak(Box::new(self.custom_formats.clone()));
        let limits = Box::leak(Box::new(self.limits.clone()));
        // The decision borrows the context pieces, so leak clones for the
        // `'static` test helper.
        let episodes: &'static [TvEpisode<'static>] = Box::leak(Box::new(self.episodes.clone()));
        let existing: &'static HashMap<i32, TvExisting> =
            Box::leak(Box::new(self.existing.clone()));
        let active: &'static [i32] = Box::leak(Box::new(self.active.clone()));
        let blocklisted: &'static [String] = Box::leak(Box::new(self.blocklisted.clone()));
        let show_tags: &'static [i32] = Box::leak(Box::new(self.show_tags.clone()));
        let indexer_tags: &'static [i32] = Box::leak(Box::new(self.indexer_tags.clone()));
        let ctx = TvContext {
            show: TvShow {
                title: "Example Show",
                original_title: None,
                original_language: self.show_original_language,
                aliases: &[],
                year: Some(2026),
                runtime_minutes: self.show_runtime_minutes,
                tags: show_tags,
            },
            episodes,
            target,
            profile,
            custom_formats,
            upgrade_allowed: true,
            size_limits: limits,
            existing,
            active_episode_ids: active,
            blocklisted,
            manual_override: self.manual_override,
            minimum_seeders: self.minimum_seeders,
            today: "2026-06-01",
            protocol_preference: self.protocol_preference,
            retention_days: self.retention_days,
            now: self.now,
        };
        evaluate_tv(
            &ctx,
            Candidate {
                release,
                indexer_priority: 1,
                indexer_tags,
                indexer_retention_days: None,
                indexer_minimum_seeders: None,
            },
        )
    }
}

#[test]
fn a_matching_episode_release_is_accepted() {
    let d = TvFixture::new().decide("Example.Show.S01E02.1080p.WEBDL.x264-GRP", 3000);
    assert_eq!(d.covered_episode_ids, [2]);
    assert_eq!(d.quality, Quality::WebDl1080p);
    assert!(d.accepted(), "{:?}", d.rejections);
}

#[test]
fn a_tagged_indexer_without_a_shared_show_tag_is_rejected() {
    let title = "Example.Show.S01E02.1080p.WEBDL.x264-GRP";
    let mut fixture = TvFixture::new();
    fixture.show_tags = vec![1];
    fixture.indexer_tags = vec![2];
    assert_eq!(fixture.decide(title, 3000).rejections, vec![R::IndexerTags]);
}

#[test]
fn a_tagged_indexer_is_rejected_when_the_show_has_no_tags() {
    let title = "Example.Show.S01E02.1080p.WEBDL.x264-GRP";
    let mut fixture = TvFixture::new();
    fixture.show_tags = vec![];
    fixture.indexer_tags = vec![1];
    assert_eq!(fixture.decide(title, 3000).rejections, vec![R::IndexerTags]);
}

#[test]
fn an_indexer_sharing_a_show_tag_is_accepted() {
    let title = "Example.Show.S01E02.1080p.WEBDL.x264-GRP";
    let mut fixture = TvFixture::new();
    fixture.show_tags = vec![1];
    fixture.indexer_tags = vec![2, 1];
    assert!(fixture.decide(title, 3000).accepted());
}

#[test]
fn an_untagged_indexer_is_accepted() {
    let title = "Example.Show.S01E02.1080p.WEBDL.x264-GRP";
    let mut fixture = TvFixture::new();
    fixture.show_tags = vec![1];
    fixture.indexer_tags = vec![];
    assert!(fixture.decide(title, 3000).accepted());
}

#[test]
fn a_season_search_rejects_a_tagged_indexer_without_a_shared_show_tag() {
    let mut fixture = TvFixture::new();
    fixture.show_tags = vec![1];
    fixture.indexer_tags = vec![2];
    let decision = fixture.decide_target(
        "Example.Show.S01.1080p.WEBDL.x264-GRP",
        9000,
        TvTarget::Season(1),
    );
    assert_eq!(decision.rejections, vec![R::IndexerTags]);
}

#[test]
fn every_broken_tv_rule_is_listed_in_the_order_of_the_doc() {
    let mut fixture = TvFixture::new();
    fixture.manual_override = true;
    fixture.existing.insert(
        2,
        TvExisting {
            existing: Existing {
                quality: Quality::WebDl1080p,
                version: 1,
                custom_format_score: 0,
                indexer_flags_known: true,
            },
            covers: 1,
        },
    );
    fixture.show_tags = vec![1];
    fixture.indexer_tags = vec![2];
    fixture.protocol_preference = ProtocolPreference::OnlyUsenet;
    let decision = fixture.decide("Example.Show.S01E02.1080p.WEBDL.x264-GRP", 3000);
    assert_eq!(
        decision.rejections,
        vec![R::NotAnUpgrade, R::IndexerTags, R::ProtocolNotAllowed]
    );
}

#[test]
fn tv_size_check_skips_when_runtime_limits_or_size_are_missing() {
    let title = "Example.Show.S01E02.1080p.WEBDL.x264-GRP";
    // With limits and a runtime, 1 MB is below the 10 MB/min minimum.
    let d = TvFixture::new().decide(title, 1);
    assert_eq!(d.rejections, vec![R::TooSmall]);

    // The covered episode and the show have no runtime.
    let mut fixture = TvFixture::new();
    fixture.episodes[1].runtime_minutes = None;
    fixture.show_runtime_minutes = None;
    assert!(fixture.decide(title, 1).accepted());

    // The covered episode has no runtime of its own, but the show does:
    // the show runtime stands in, so the check still applies.
    let mut fixture = TvFixture::new();
    fixture.episodes[1].runtime_minutes = None;
    let d = fixture.decide(title, 1);
    assert_eq!(d.rejections, vec![R::TooSmall]);

    // A pack is skipped when any covered episode has no runtime, even
    // though the other covered episode has one of its own.
    let pack = "Example.Show.S01E02E03.1080p.WEBDL.x264-GRP";
    let d = TvFixture::new().decide(pack, 1);
    assert_eq!(d.rejections, vec![R::TooSmall]);
    let mut fixture = TvFixture::new();
    fixture.episodes[2].runtime_minutes = None;
    fixture.show_runtime_minutes = None;
    let d = fixture.decide(pack, 1);
    assert!(d.accepted(), "{:?}", d.rejections);

    // The quality has no entry in the size limits.
    let mut fixture = TvFixture::new();
    fixture.limits.clear();
    assert!(fixture.decide(title, 1).accepted());

    // The release reports no size.
    let mut rel = release(title, 1, Some(10));
    rel.size = None;
    let d = TvFixture::new().decide_release(
        ReleaseRef::Torrent(Box::leak(Box::new(rel))),
        TvTarget::Episode(2),
    );
    assert!(d.accepted(), "{:?}", d.rejections);
}

#[test]
fn a_blocklisted_tv_release_is_rejected_under_a_retitled_variant() {
    let mut fixture = TvFixture::new();
    fixture.blocklisted = vec!["Example.Show.S01E02.1080p.WEBDL.x264-GRP".to_string()];
    // The same release under a case and separator variant shares the
    // normalized blocklist key.
    let d = fixture.decide("example show s01e02 1080p webdl x264 grp", 3000);
    assert!(!d.accepted());
    assert!(d.rejections.contains(&R::Blocklisted), "{:?}", d.rejections);
    // A different release of the same episode is not blocked.
    let d = fixture.decide("Example.Show.S01E02.720p.WEBDL.x264-GRP", 1500);
    assert!(
        !d.rejections.contains(&R::Blocklisted),
        "{:?}",
        d.rejections
    );
}

#[test]
fn a_tv_torrent_below_the_minimum_seeders_is_rejected_even_by_hand() {
    let title = "Example.Show.S01E02.1080p.WEBDL.x264-GRP";
    let mut fixture = TvFixture::new();
    fixture.minimum_seeders = 3;
    fixture.seeders = Some(2);
    let below = fixture.decide(title, 3000);
    assert_eq!(
        below.rejections,
        vec![R::TooFewSeeders {
            minimum: 3,
            from_indexer: false,
        }]
    );
    fixture.manual_override = true;
    let by_hand = fixture.decide(title, 3000);
    assert_eq!(
        by_hand.rejections,
        vec![R::TooFewSeeders {
            minimum: 3,
            from_indexer: false,
        }]
    );
    fixture.manual_override = false;
    fixture.seeders = Some(3);
    assert!(fixture.decide(title, 3000).accepted());
    fixture.seeders = None;
    assert!(fixture.decide(title, 3000).accepted());
}

#[test]
fn a_release_for_another_episode_or_show_is_rejected() {
    let fixture = TvFixture::new();
    let other_episode = fixture.decide("Example.Show.S01E03.1080p.WEBDL.x264-GRP", 3000);
    assert!(other_episode.rejections.contains(&R::WrongEpisode));
    let other_show = fixture.decide("Other.Show.S01E02.1080p.WEBDL.x264-GRP", 3000);
    assert!(other_show.rejections.contains(&R::WrongShow));
}

#[test]
fn a_season_pack_covers_the_whole_season() {
    let d = TvFixture::new().decide_target(
        "Example.Show.S01.1080p.WEBDL.x264-GRP",
        9000,
        TvTarget::Season(1),
    );
    assert_eq!(d.covered_episode_ids, [1, 2, 3]);
    assert!(d.accepted(), "{:?}", d.rejections);
}

#[test]
fn a_password_protected_nzb_pack_is_rejected_for_tv() {
    let mut protected = nzb("Example.Show.S01.1080p.WEBDL.x264-GRP", 9000, Some(24));
    protected.password_protected = Some(true);
    let d = TvFixture::new().decide_usenet(protected, TvTarget::Season(1));
    assert_eq!(d.rejections, vec![R::PasswordProtected]);
    assert!(!d.accepted());

    let mut clean = nzb("Example.Show.S01.1080p.WEBDL.x264-GRP", 9000, Some(24));
    clean.password_protected = Some(false);
    let d = TvFixture::new().decide_usenet(clean, TvTarget::Season(1));
    assert!(d.accepted(), "{:?}", d.rejections);
}

#[test]
fn an_unmonitored_or_unaired_episode_is_not_wanted() {
    let mut fixture = TvFixture::new();
    fixture.episodes[1].monitored = false;
    let d = fixture.decide("Example.Show.S01E02.1080p.WEBDL.x264-GRP", 3000);
    assert!(
        d.rejections.contains(&R::EpisodeNotWanted),
        "{:?}",
        d.rejections
    );

    let mut fixture = TvFixture::new();
    fixture.episodes[1].air_date = Some("2027-01-01");
    let d = fixture.decide("Example.Show.S01E02.1080p.WEBDL.x264-GRP", 3000);
    assert!(
        d.rejections.contains(&R::EpisodeNotWanted),
        "{:?}",
        d.rejections
    );
    assert!(!episode_is_wanted(
        &fixture.episodes[1],
        None,
        &profile("any"),
        true,
        "2026-06-01"
    ));
}

#[test]
fn an_episode_in_an_active_download_is_refused_even_by_hand() {
    let mut fixture = TvFixture::new();
    fixture.active = vec![2];
    fixture.manual_override = true;
    let d = fixture.decide("Example.Show.S01E02.1080p.WEBDL.x264-GRP", 3000);
    assert!(
        d.rejections.contains(&R::AlreadyDownloading),
        "{:?}",
        d.rejections
    );
    assert!(!d.accepted());
}

#[test]
fn a_multi_season_pack_is_hand_grabbed_only() {
    let title = "Example.Show.S01-S02.1080p.WEBDL.x264-GRP";
    let automatic = TvFixture::new().decide_target(title, 12000, TvTarget::Season(1));
    assert!(
        automatic.rejections.contains(&R::MultiSeasonPack),
        "{:?}",
        automatic.rejections
    );
    let mut manual = TvFixture::new();
    manual.manual_override = true;
    let grabbed = manual.decide_target(title, 12000, TvTarget::Season(1));
    assert!(grabbed.accepted(), "{:?}", grabbed.rejections);
}

#[test]
fn a_better_quality_upgrades_an_existing_episode_file() {
    let mut fixture = TvFixture::new();
    fixture.existing.insert(
        2,
        TvExisting {
            existing: Existing {
                quality: Quality::Hdtv720p,
                version: 1,
                custom_format_score: 0,
                indexer_flags_known: true,
            },
            covers: 1,
        },
    );
    let upgrade = fixture.decide("Example.Show.S01E02.1080p.WEBDL.x264-GRP", 3000);
    assert!(upgrade.accepted(), "{:?}", upgrade.rejections);
    let same = fixture.decide("Example.Show.S01E02.720p.HDTV.x264-GRP", 3000);
    assert!(!same.accepted(), "{:?}", same.rejections);
    assert!(
        same.rejections
            .iter()
            .any(|r| matches!(r, R::NotAnUpgrade | R::CutoffMet | R::EpisodeNotWanted))
    );
}

#[test]
fn an_anime_absolute_release_matches_by_number() {
    let d = TvFixture::new().decide("[Erai-raws] Example Show - 102 [1080p]", 3000);
    assert_eq!(d.covered_episode_ids, [2]);
}

#[test]
fn anime_dual_audio_matches_an_untagged_release_of_a_japanese_show() {
    let mut fixture = TvFixture::new();
    fixture.show_original_language = Some("ja");
    let mut format = crate::custom_format::CustomFormat::from_json(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/custom_formats/anime-dual-audio.json"
    )))
    .expect("fixture parses")
    .remove(0);
    format.kind = MediaKind::Show;
    assert_eq!(format.name, "Anime Dual Audio");
    fixture.custom_formats = vec![ScoredFormat { format, score: 25 }];

    let decision = fixture.decide(
        "[Group] Example Show - 102 [Dual Audio] 1080p.WEB-DL.x264",
        3000,
    );

    assert!(decision.accepted(), "{:?}", decision.rejections);
    assert_eq!(decision.covered_episode_ids, [2]);
    assert_eq!(
        decision.matched_formats(),
        [("Anime Dual Audio".to_owned(), 25)]
    );
    assert_eq!(decision.custom_format_score(), 25);
}

#[test]
fn anime_dual_audio_does_not_match_an_english_show() {
    let mut fixture = TvFixture::new();
    fixture.show_original_language = Some("en");
    let mut format = crate::custom_format::CustomFormat::from_json(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/custom_formats/anime-dual-audio.json"
    )))
    .expect("fixture parses")
    .remove(0);
    format.kind = MediaKind::Show;
    fixture.custom_formats = vec![ScoredFormat { format, score: 25 }];

    let decision = fixture.decide(
        "[Group] Example Show - 102 [Dual Audio] 1080p.WEB-DL.x264",
        3000,
    );

    assert!(decision.accepted(), "{:?}", decision.rejections);
    assert!(decision.matched_formats().is_empty());
    assert_eq!(decision.custom_format_score(), 0);
}

#[test]
fn tv_protocol_preference_and_retention_reject_and_order() {
    use ProtocolPreference as P;
    // A torrent of S01E02 under OnlyUsenet is rejected for its protocol.
    let mut fixture = TvFixture::new();
    fixture.protocol_preference = P::OnlyUsenet;
    let decision = fixture.decide("Example.Show.S01E02.1080p.WEBDL.x264-GRP", 3000);
    assert_eq!(decision.rejections, vec![R::ProtocolNotAllowed]);
    assert_eq!(decision.protocol(), Protocol::Torrent);

    // The same torrent under OnlyTorrent is accepted.
    let mut fixture = TvFixture::new();
    fixture.protocol_preference = P::OnlyTorrent;
    let decision = fixture.decide("Example.Show.S01E02.1080p.WEBDL.x264-GRP", 3000);
    assert_eq!(decision.rejections, Vec::<R>::new());

    // A Usenet release of the same episode: rejected under OnlyTorrent,
    // rejected for retention when older than the configured limit or the
    // limit the indexer advertises, accepted within both.
    let profile: &'static Profile = Box::leak(Box::new(profile("any")));
    let limits: &'static HashMap<Quality, SizeLimits> = Box::leak(Box::new(limits()));
    let episodes: &'static [TvEpisode<'static>] = Box::leak(Box::new(tv_episodes()));
    let existing: &'static HashMap<i32, TvExisting> = Box::leak(HashMap::new().into());
    let check = |preference: P,
                 retention: Option<u32>,
                 advertised: Option<u32>,
                 rel: NzbRelease|
     -> Vec<R> {
        let ctx = TvContext {
            show: TvShow {
                title: "Example Show",
                original_title: None,
                original_language: None,
                aliases: &[],
                year: Some(2026),
                runtime_minutes: Some(60),
                tags: &[],
            },
            episodes,
            target: TvTarget::Episode(2),
            profile,
            custom_formats: &[],
            upgrade_allowed: true,
            size_limits: limits,
            existing,
            active_episode_ids: &[],
            blocklisted: &[],
            manual_override: false,
            minimum_seeders: 1,
            today: "2026-06-01",
            protocol_preference: preference,
            retention_days: retention,
            now: Some(fixed_now()),
        };
        evaluate_tv(
            &ctx,
            Candidate {
                release: ReleaseRef::Usenet(Box::leak(Box::new(rel))),
                indexer_priority: 1,
                indexer_tags: &[],
                indexer_retention_days: advertised,
                indexer_minimum_seeders: None,
            },
        )
        .rejections
    };
    let episode_title = "Example.Show.S01E02.1080p.WEBDL.x264-GRP";
    assert_eq!(
        check(
            P::OnlyTorrent,
            None,
            None,
            nzb(episode_title, 3000, Some(24))
        ),
        vec![R::ProtocolNotAllowed]
    );
    assert_eq!(
        check(
            P::None,
            Some(1000),
            None,
            nzb(episode_title, 3000, Some(2000 * 24))
        ),
        vec![R::RetentionExceeded]
    );
    assert_eq!(
        check(
            P::None,
            None,
            Some(1000),
            nzb(episode_title, 3000, Some(2000 * 24))
        ),
        vec![R::RetentionExceeded]
    );
    assert_eq!(
        check(
            P::None,
            Some(1000),
            Some(2000),
            nzb(episode_title, 3000, Some(500 * 24))
        ),
        Vec::<R>::new()
    );
    // Boundary at a one day limit, in hours: just under and exactly at the
    // limit pass, one hour over and almost 48 hours old do not.
    assert_eq!(
        check(P::None, Some(1), None, nzb(episode_title, 3000, Some(23))),
        Vec::<R>::new()
    );
    assert_eq!(
        check(P::None, Some(1), None, nzb(episode_title, 3000, Some(24))),
        Vec::<R>::new()
    );
    assert_eq!(
        check(P::None, Some(1), None, nzb(episode_title, 3000, Some(25))),
        vec![R::RetentionExceeded]
    );
    assert_eq!(
        check(P::None, Some(1), None, nzb(episode_title, 3000, Some(47))),
        vec![R::RetentionExceeded]
    );
    // The same boundary applies to a limit the indexer advertises alone.
    assert_eq!(
        check(P::None, None, Some(1), nzb(episode_title, 3000, Some(25))),
        vec![R::RetentionExceeded]
    );
}

#[test]
fn tv_protocol_preference_orders_before_indexer_priority() {
    use ProtocolPreference as P;
    let profile = profile("any");
    let limits = limits();
    let episodes = tv_episodes();
    let existing = HashMap::new();
    let torrent = release("Example.Show.S01E02.1080p.WEBDL.x264-TOR", 3000, Some(5000));
    let usenet = nzb("Example.Show.S01E02.1080p.WEBDL.x264-NZB", 3000, Some(1));
    let candidates = [
        Candidate {
            release: ReleaseRef::Torrent(&torrent),
            indexer_priority: 1,
            indexer_tags: &[],
            indexer_retention_days: None,
            indexer_minimum_seeders: None,
        },
        Candidate {
            release: ReleaseRef::Usenet(&usenet),
            indexer_priority: 50,
            indexer_tags: &[],
            indexer_retention_days: None,
            indexer_minimum_seeders: None,
        },
    ];
    for (preference, expected_protocol) in [
        (P::PreferUsenet, Protocol::Usenet),
        (P::PreferTorrent, Protocol::Torrent),
    ] {
        let ctx = TvContext {
            show: TvShow {
                title: "Example Show",
                original_title: None,
                original_language: None,
                aliases: &[],
                year: Some(2026),
                runtime_minutes: Some(60),
                tags: &[],
            },
            episodes: &episodes,
            target: TvTarget::Episode(2),
            profile: &profile,
            custom_formats: &[],
            upgrade_allowed: true,
            size_limits: &limits,
            existing: &existing,
            active_episode_ids: &[],
            blocklisted: &[],
            manual_override: false,
            minimum_seeders: 1,
            today: "2026-06-01",
            protocol_preference: preference,
            retention_days: None,
            now: Some(fixed_now()),
        };
        let ranked = rank_tv(&ctx, candidates);
        assert_eq!(ranked[0].protocol(), expected_protocol, "{preference:?}");
        assert!(ranked[0].preferred_protocol(), "{preference:?}");
    }
}

#[test]
fn a_season_search_prefers_the_pack_and_an_episode_search_the_single() {
    let fixture = TvFixture::new();
    let profile = profile("any");
    let limits = limits();
    let pack = release("Example.Show.S01.1080p.WEBDL.x264-GRP", 9000, Some(10));
    let single = release("Example.Show.S01E02.1080p.WEBDL.x264-GRP", 3000, Some(10));
    let candidates = |items: &'static [Release]| {
        items
            .iter()
            .map(|rel| Candidate {
                release: ReleaseRef::Torrent(rel),
                indexer_priority: 1,
                indexer_tags: &[],
                indexer_retention_days: None,
                indexer_minimum_seeders: None,
            })
            .collect::<Vec<_>>()
    };
    let both: &'static [Release] = Box::leak(Box::new([pack.clone(), single.clone()]));
    let season_ctx = TvContext {
        show: TvShow {
            title: "Example Show",
            original_title: None,
            original_language: None,
            aliases: &[],
            year: Some(2026),
            runtime_minutes: Some(60),
            tags: &[],
        },
        episodes: &fixture.episodes,
        target: TvTarget::Season(1),
        profile: &profile,
        custom_formats: &[],
        upgrade_allowed: true,
        size_limits: &limits,
        existing: &fixture.existing,
        active_episode_ids: &fixture.active,
        blocklisted: &[],
        manual_override: false,
        minimum_seeders: 1,
        today: "2026-06-01",
        protocol_preference: ProtocolPreference::None,
        retention_days: None,
        now: Some(fixed_now()),
    };
    let ranked = rank_tv(&season_ctx, candidates(both));
    assert_eq!(
        ranked[0].covered_episode_ids,
        [1, 2, 3],
        "the pack wins a season search"
    );

    let episode_ctx = TvContext {
        target: TvTarget::Episode(2),
        ..season_ctx
    };
    let ranked = rank_tv(&episode_ctx, candidates(both));
    assert_eq!(
        ranked[0].covered_episode_ids,
        [2],
        "the single wins an episode search"
    );
}

#[test]
fn a_file_below_the_cutoff_format_score_keeps_the_search_wanted() {
    let mut profile = profile("en");
    profile.cutoff_format_score = 5;
    let existing = Existing {
        quality: Quality::Bluray1080p,
        version: 1,
        custom_format_score: 4,
        indexer_flags_known: true,
    };
    assert!(below_cutoff(&profile, existing));
    assert!(wants_file(&profile, true, Some(existing)));
}

fn show_format(
    name: &str,
    implementation: &str,
    value: serde_json::Value,
    score: i32,
) -> ScoredFormat {
    ScoredFormat {
        format: CustomFormat {
            include_custom_format_when_renaming: false,
            name: name.to_owned(),
            kind: MediaKind::Show,
            specifications: vec![Specification {
                name: name.to_owned(),
                implementation: implementation.to_owned(),
                negate: false,
                required: true,
                fields: vec![Field {
                    name: "value".to_owned(),
                    value,
                }],
            }],
        },
        score,
    }
}

#[test]
fn a_tv_release_scores_its_show_custom_formats() {
    let mut fixture = TvFixture::new();
    fixture.custom_formats = vec![show_format(
        "GRP",
        "ReleaseTitleSpecification",
        serde_json::Value::from("GRP"),
        10,
    )];
    let d = fixture.decide("Example.Show.S01E02.1080p.WEBDL.x264-GRP", 3000);
    assert!(d.accepted(), "{:?}", d.rejections);
    assert_eq!(d.custom_format_score(), 10);
    assert_eq!(d.matched_formats(), [("GRP".to_owned(), 10)]);
    let d = fixture.decide("Example.Show.S01E02.1080p.WEBDL.x264-OTH", 3000);
    assert_eq!(d.custom_format_score(), 0);
    assert!(d.matched_formats().is_empty());
}

#[test]
fn a_tv_release_scores_a_flagged_show_format() {
    let mut fixture = TvFixture::new();
    fixture.custom_formats = vec![flag_format("Internal", MediaKind::Show, 32, 25)];
    let title = "Example.Show.S01E02.1080p.WEBDL.x264-GRP";
    let mut flagged = release(title, 3000, Some(10));
    flagged.indexer_flags = vec![32];
    let d = fixture.decide_release(
        ReleaseRef::Torrent(Box::leak(Box::new(flagged))),
        TvTarget::Episode(2),
    );
    assert!(d.accepted(), "{:?}", d.rejections);
    assert_eq!(d.custom_format_score(), 25);
    assert_eq!(d.matched_formats(), [("Internal".to_owned(), 25)]);
    let d = fixture.decide(title, 3000);
    assert_eq!(d.custom_format_score(), 0);
    assert!(d.matched_formats().is_empty());
}

#[test]
fn unknown_episode_file_flags_ignore_indexer_flag_conditions_on_both_sides() {
    let mut fixture = TvFixture::new();
    fixture.manual_override = true;
    fixture.custom_formats = vec![flag_format("Internal", MediaKind::Show, 32, 25)];
    fixture.existing.insert(
        2,
        TvExisting {
            existing: Existing {
                quality: Quality::WebDl1080p,
                version: 1,
                custom_format_score: 0,
                indexer_flags_known: false,
            },
            covers: 1,
        },
    );
    let title = "Example.Show.S01E02.1080p.WEBDL.x264-GRP";
    let mut flagged = release(title, 3000, Some(10));
    flagged.indexer_flags = vec![32];
    let d = fixture.decide_release(
        ReleaseRef::Torrent(Box::leak(Box::new(flagged))),
        TvTarget::Episode(2),
    );
    assert_eq!(
        d.custom_format_score(),
        0,
        "flag conditions are ignored on the release side"
    );
    assert!(d.matched_formats().is_empty());
    assert!(!d.accepted());
    assert_eq!(d.rejections, vec![R::NotAnUpgrade]);
}

#[test]
fn a_mixed_pack_does_not_count_a_flagged_release_as_an_upgrade_for_a_known_file() {
    let mut fixture = TvFixture::new();
    fixture.manual_override = true;
    fixture.cutoff_format_score = 200;
    fixture.min_upgrade_format_score = 1;
    fixture.custom_formats = vec![flag_format("Nuked", MediaKind::Show, 2048, -100)];
    fixture.existing.insert(
        1,
        TvExisting {
            existing: Existing {
                quality: Quality::WebDl1080p,
                version: 1,
                custom_format_score: -50,
                indexer_flags_known: false,
            },
            covers: 1,
        },
    );
    fixture.existing.insert(
        2,
        TvExisting {
            existing: Existing {
                quality: Quality::WebDl1080p,
                version: 1,
                custom_format_score: -100,
                indexer_flags_known: true,
            },
            covers: 1,
        },
    );
    let title = "Example.Show.S01E01E02.1080p.WEBDL.x264-GRP";
    let mut flagged = release(title, 6000, Some(10));
    flagged.indexer_flags = vec![2048];
    let d = fixture.decide_release(
        ReleaseRef::Torrent(Box::leak(Box::new(flagged))),
        TvTarget::Episode(2),
    );
    assert!(!d.accepted(), "the known file is not upgraded");
    assert_eq!(d.rejections, vec![R::NotAnUpgrade]);
}

#[test]
fn a_mixed_pack_keeps_a_flagged_upgrade_for_a_known_file() {
    let mut fixture = TvFixture::new();
    fixture.cutoff_format_score = 200;
    fixture.min_upgrade_format_score = 1;
    fixture.custom_formats = vec![
        flag_format("Internal", MediaKind::Show, 32, 100),
        show_format(
            "GRP",
            "ReleaseTitleSpecification",
            serde_json::Value::from("GRP"),
            50,
        ),
    ];
    fixture.existing.insert(
        1,
        TvExisting {
            existing: Existing {
                quality: Quality::WebDl1080p,
                version: 1,
                custom_format_score: 0,
                indexer_flags_known: false,
            },
            covers: 1,
        },
    );
    fixture.existing.insert(
        2,
        TvExisting {
            existing: Existing {
                quality: Quality::WebDl1080p,
                version: 1,
                custom_format_score: 100,
                indexer_flags_known: true,
            },
            covers: 1,
        },
    );
    let title = "Example.Show.S01E01E02.1080p.WEBDL.x264-GRP";
    let mut flagged = release(title, 6000, Some(10));
    flagged.indexer_flags = vec![32];
    let d = fixture.decide_release(
        ReleaseRef::Torrent(Box::leak(Box::new(flagged))),
        TvTarget::Episode(2),
    );
    assert!(d.accepted(), "{:?}", d.rejections);
}

#[test]
fn a_movie_custom_format_never_scores_a_tv_release() {
    let mut fixture = TvFixture::new();
    fixture.custom_formats = vec![ScoredFormat {
        format: CustomFormat {
            include_custom_format_when_renaming: false,
            name: "GRP".to_owned(),
            kind: MediaKind::Movie,
            specifications: vec![Specification {
                name: "GRP".to_owned(),
                implementation: "ReleaseTitleSpecification".to_owned(),
                negate: false,
                required: true,
                fields: vec![Field {
                    name: "value".to_owned(),
                    value: serde_json::Value::from("GRP"),
                }],
            }],
        },
        score: 10,
    }];
    let d = fixture.decide("Example.Show.S01E02.1080p.WEBDL.x264-GRP", 3000);
    assert_eq!(d.custom_format_score(), 0);
}

#[test]
fn a_tv_release_below_the_minimum_format_score_is_rejected() {
    let mut fixture = TvFixture::new();
    fixture.min_format_score = 5;
    fixture.custom_formats = vec![show_format(
        "GRP",
        "ReleaseTitleSpecification",
        serde_json::Value::from("GRP"),
        10,
    )];
    let d = fixture.decide("Example.Show.S01E02.1080p.WEBDL.x264-OTH", 3000);
    assert_eq!(d.rejections, [R::MinFormatScore]);
    let d = fixture.decide("Example.Show.S01E02.1080p.WEBDL.x264-GRP", 3000);
    assert!(d.accepted(), "{:?}", d.rejections);
}

#[test]
fn a_season_pack_scores_by_its_release_type() {
    let mut fixture = TvFixture::new();
    fixture.custom_formats = vec![show_format(
        "Pack",
        "ReleaseTypeSpecification",
        serde_json::Value::from(3),
        7,
    )];
    let pack = fixture.decide_target(
        "Example.Show.S01.1080p.WEBDL.x264-GRP",
        9000,
        TvTarget::Season(1),
    );
    assert!(pack.accepted(), "{:?}", pack.rejections);
    assert_eq!(pack.custom_format_score(), 7);
    let single = fixture.decide("Example.Show.S01E02.1080p.WEBDL.x264-GRP", 3000);
    assert_eq!(single.custom_format_score(), 0);
}

#[test]
fn a_format_score_gain_upgrades_the_episode_file() {
    let mut fixture = TvFixture::new();
    fixture.cutoff_format_score = 50;
    fixture.min_upgrade_format_score = 5;
    fixture.existing.insert(
        2,
        TvExisting {
            existing: Existing {
                quality: Quality::WebDl1080p,
                version: 1,
                custom_format_score: 0,
                indexer_flags_known: true,
            },
            covers: 1,
        },
    );
    let plain = fixture.decide("Example.Show.S01E02.1080p.WEBDL.x264-OTH", 3000);
    assert!(!plain.accepted(), "{:?}", plain.rejections);
    fixture.custom_formats = vec![show_format(
        "GRP",
        "ReleaseTitleSpecification",
        serde_json::Value::from("GRP"),
        10,
    )];
    let scored = fixture.decide("Example.Show.S01E02.1080p.WEBDL.x264-GRP", 3000);
    assert!(scored.accepted(), "{:?}", scored.rejections);
}

#[test]
fn a_higher_format_score_wins_a_tv_comparison_at_equal_quality() {
    let fixture = TvFixture::new();
    let profile = profile("any");
    let limits = limits();
    let formats = vec![show_format(
        "GRP",
        "ReleaseTitleSpecification",
        serde_json::Value::from("GRP"),
        10,
    )];
    let plain = release("Example.Show.S01E02.1080p.WEBDL.x264-OTH", 3000, Some(10));
    let scored_rel = release("Example.Show.S01E02.1080p.WEBDL.x264-GRP", 3000, Some(10));
    let both: &'static [Release] = Box::leak(Box::new([plain, scored_rel]));
    let ctx = TvContext {
        show: TvShow {
            title: "Example Show",
            original_title: None,
            original_language: None,
            aliases: &[],
            year: Some(2026),
            runtime_minutes: Some(60),
            tags: &[],
        },
        episodes: &fixture.episodes,
        target: TvTarget::Episode(2),
        profile: &profile,
        custom_formats: &formats,
        upgrade_allowed: true,
        size_limits: &limits,
        existing: &fixture.existing,
        active_episode_ids: &fixture.active,
        blocklisted: &[],
        manual_override: false,
        minimum_seeders: 1,
        today: "2026-06-01",
        protocol_preference: ProtocolPreference::None,
        retention_days: None,
        now: Some(fixed_now()),
    };
    let candidates = both.iter().map(|rel| Candidate {
        release: ReleaseRef::Torrent(rel),
        indexer_priority: 1,
        indexer_tags: &[],
        indexer_retention_days: None,
        indexer_minimum_seeders: None,
    });
    let ranked = rank_tv(&ctx, candidates);
    assert_eq!(ranked[0].candidate.release.title(), both[1].title);
    assert_eq!(ranked[0].custom_format_score(), 10);
}

#[test]
fn meets_cutoff_needs_both_the_quality_and_format_cutoffs() {
    let mut profile = profile("any");
    profile.cutoff_format_score = 10;
    let below_cutoff_rank = quality_rank_in(&profile, Quality::WebDl1080p);
    let at_cutoff_rank = quality_rank_in(&profile, Quality::Bluray1080p);
    assert!(cutoff_rank_in(&profile).is_some());
    assert!(!meets_cutoff(&profile, at_cutoff_rank, 0));
    assert!(meets_cutoff(&profile, at_cutoff_rank, 10));
    assert!(!meets_cutoff(&profile, below_cutoff_rank, 100));
    assert!(!meets_cutoff(&profile, None, 100));
}
