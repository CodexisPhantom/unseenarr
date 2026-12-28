use super::*;
use std::path::{Path, PathBuf};

use crate::release::{self, Language, Modifier, ParsedRelease, Resolution, Source};
use serde_json::Value;

const GIB: i64 = 1024 * 1024 * 1024;

fn fixture_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/custom_formats")
        .join(name)
}

fn radarr_export_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/radarr/customformat.json")
}

fn fixture(name: &str) -> Vec<CustomFormat> {
    CustomFormat::from_json(&std::fs::read_to_string(fixture_path(name)).expect("fixture"))
        .expect("fixture parses")
}

fn radarr_export() -> Vec<CustomFormat> {
    CustomFormat::from_json(&std::fs::read_to_string(radarr_export_path()).expect("export"))
        .expect("export parses")
}

fn fields(entries: &[(&str, Value)]) -> Vec<Field> {
    entries
        .iter()
        .map(|(name, value)| Field {
            name: (*name).to_owned(),
            value: value.clone(),
        })
        .collect()
}

fn number(value: i64) -> Value {
    Value::from(value)
}

fn string(value: &str) -> Value {
    Value::from(value)
}

fn test_format(specifications: Vec<Specification>) -> CustomFormat {
    CustomFormat {
        include_custom_format_when_renaming: false,
        name: "Test".to_owned(),
        kind: MediaKind::Movie,
        specifications,
    }
}

fn test_show_format(specifications: Vec<Specification>) -> CustomFormat {
    CustomFormat {
        kind: MediaKind::Show,
        ..test_format(specifications)
    }
}

fn test_specification(
    implementation: &str,
    required: bool,
    negate: bool,
    fields: Vec<Field>,
) -> Specification {
    Specification {
        name: implementation.to_owned(),
        implementation: implementation.to_owned(),
        negate,
        required,
        fields,
    }
}

fn source_id(source: Source) -> i32 {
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

fn resolution_id(resolution: Resolution) -> i32 {
    match resolution {
        Resolution::R480p => 480,
        Resolution::R576p => 576,
        Resolution::R720p => 720,
        Resolution::R1080p => 1080,
        Resolution::R2160p => 2160,
    }
}

fn modifier_id(modifier: Modifier) -> i32 {
    match modifier {
        Modifier::None => 0,
        Modifier::Regional => 1,
        Modifier::Screener => 2,
        Modifier::RawHd => 3,
        Modifier::BrDisk => 4,
        Modifier::Remux => 5,
    }
}

fn info<'a>(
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

fn matched_names(formats: &[CustomFormat], release: &ReleaseInfo<'_>) -> Vec<String> {
    let mut names: Vec<String> = formats
        .iter()
        .filter(|format| format.matches(release))
        .map(|format| format.name.clone())
        .collect();
    names.sort();
    names
}

#[test]
fn every_fixture_and_the_radarr_export_parse() {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/custom_formats");
    let mut count = 0;
    for entry in std::fs::read_dir(&directory).expect("fixtures/custom_formats") {
        let path = entry.expect("directory entry").path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
            continue;
        }
        count += 1;
        let text = std::fs::read_to_string(&path).expect("fixture text");
        let formats = CustomFormat::from_json(&text)
            .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        assert_eq!(formats.len(), 1, "{}: one format", path.display());
        assert!(
            !formats[0].name.trim().is_empty(),
            "{}: empty name",
            path.display()
        );
        formats[0].validate().unwrap_or_else(|error| {
            panic!("{}: {}: {}", path.display(), error.field, error.message)
        });
    }
    assert!(count >= 20, "expected at least 20 fixtures, found {count}");

    let formats = radarr_export();
    assert_eq!(formats.len(), 2);
    assert_eq!(formats[0].name, "x265 (HD)");
    assert_eq!(formats[1].name, "Remux Tier 01");
    for format in &formats {
        format
            .validate()
            .unwrap_or_else(|error| panic!("{}: {}: {}", format.name, error.field, error.message));
    }
}

#[test]
fn the_trash_dual_audio_formats_match_and_keep_their_written_patterns() {
    let anime_text = std::fs::read_to_string(fixture_path("anime-dual-audio.json")).unwrap();
    assert!(anime_text.contains("[([]dual[])]"), "{anime_text}");
    let anime = fixture("anime-dual-audio.json").remove(0);
    let dubs = fixture("dubs-only.json").remove(0);
    assert_eq!(anime.name, "Anime Dual Audio");
    assert_eq!(dubs.name, "Dubs Only");
    anime.validate().expect("Anime Dual Audio validates");
    dubs.validate().expect("Dubs Only validates");
    let stored = serde_json::to_value(&anime).unwrap().to_string();
    assert!(stored.contains("[([]dual[])]"), "{stored}");

    fn info<'a>(title: &'a str, languages: &'a [i32]) -> ReleaseInfo<'a> {
        ReleaseInfo {
            kind: MediaKind::Movie,
            title,
            release_group: Some("Group"),
            edition: None,
            languages,
            source: Some(7),
            resolution: Some(1080),
            quality_modifier: Some(0),
            size_bytes: 0,
            indexer_flags: Some(&[]),
            year: None,
            movie_year: None,
            release_type: None,
        }
    }
    let languages = [8];
    assert!(
        anime.matches(&info(
            "[Group] Example Show - 102 [dual] 1080p.WEB-DL.x264",
            &languages
        )),
        "the bracketed [dual] branch matches"
    );
    assert!(!anime.matches(&info(
        "[Group] Example Show - 102 1080p.WEB-DL.x264",
        &languages
    )));

    assert!(dubs.matches(&info(
        "Example.Show.S01E01.Dub.1080p.WEB-DL.x264",
        &languages
    )));
    assert!(!dubs.matches(&info("Example.Show.S01E01.1080p.WEB-DL.x264", &languages)));
}

#[test]
fn both_field_shapes_are_read() {
    let radarr = r#"[{
        "name": "Radarr",
        "includeCustomFormatWhenRenaming": false,
        "specifications": [{
            "name": "Resolution",
            "implementation": "ResolutionSpecification",
            "negate": false,
            "required": true,
            "fields": [{
                "order": 0,
                "name": "value",
                "label": "Resolution",
                "value": 1080,
                "type": "select"
            }]
        }]
    }]"#;
    let trash = r#"{
        "name": "TRaSH",
        "includeCustomFormatWhenRenaming": false,
        "specifications": [{
            "name": "Resolution",
            "implementation": "ResolutionSpecification",
            "negate": false,
            "required": true,
            "fields": {"value": 1080}
        }]
    }"#;
    let radarr_formats = CustomFormat::from_json(radarr).expect("Radarr list fields");
    let trash_formats = CustomFormat::from_json(trash).expect("TRaSH map fields");
    assert_eq!(
        radarr_formats[0].specifications[0].fields,
        trash_formats[0].specifications[0].fields
    );
    assert_eq!(
        radarr_formats[0].specifications[0].fields[0],
        Field {
            name: "value".to_owned(),
            value: Value::from(1080),
        }
    );

    let parsed = fixture("x265.json");
    let serialized = serde_json::to_value(&parsed[0]).expect("serializes");
    assert!(serialized["specifications"][0]["fields"].is_array());
    let again = CustomFormat::from_json(&serialized.to_string()).expect("round trip");
    assert_eq!(again[0].name, parsed[0].name);
    assert_eq!(
        again[0].specifications[0].fields,
        parsed[0].specifications[0].fields
    );
}

#[test]
fn a_release_name_match_table() {
    let mut formats = radarr_export();
    formats.extend(fixture("x265.json"));
    formats.extend(fixture("hdr.json"));

    let cases: &[(&str, &[&str])] = &[
        ("Movie.2019.1080p.BluRay.x264-GROUP", &[]),
        ("Movie.2019.1080p.BluRay.x265-GROUP", &["x265", "x265 (HD)"]),
        ("Movie.2019.2160p.BluRay.x265-GROUP", &["x265"]),
        (
            "Movie.2019.1080p.BluRay.REMUX.AVC-FraMeSToR",
            &["Remux Tier 01"],
        ),
        (
            "Movie.2020.2160p.BluRay.REMUX.HEVC.HDR10-FraMeSToR",
            &["HDR", "Remux Tier 01"],
        ),
        ("Movie.2021.1080p.WEB-DL.DDP5.1.H.264-GROUP", &[]),
    ];
    for (name, expected) in cases {
        let parsed = release::parse(name);
        let release = info(name, &parsed, &[], 0, &[], None);
        let expected: Vec<String> = expected.iter().map(|name| (*name).to_owned()).collect();
        assert_eq!(matched_names(&formats, &release), expected, "{name}");
    }
}

fn check_kind(
    implementation: &str,
    matching: Vec<Field>,
    missing: Vec<Field>,
    release: &ReleaseInfo<'_>,
) {
    let one = |fields: Vec<Field>, negate: bool| {
        test_format(vec![test_specification(
            implementation,
            true,
            negate,
            fields,
        )])
        .matches(release)
    };
    assert!(
        one(matching.clone(), false),
        "{implementation}: a matching required specification matches"
    );
    assert!(
        !one(matching.clone(), true),
        "{implementation}: negate flips the result"
    );
    assert!(
        !one(missing.clone(), false),
        "{implementation}: a non-matching required specification fails"
    );
    let two = test_format(vec![
        test_specification(implementation, true, false, matching),
        test_specification(implementation, true, false, missing),
    ]);
    assert!(
        !two.matches(release),
        "{implementation}: two required specifications, one failing"
    );
}

#[test]
fn required_and_negate_cover_every_type() {
    let name = "Movie.2019.1080p.BluRay.REMUX.IMAX.HEVC.DTS-HD.MA.5.1-GROUP";
    let parsed = release::parse(name);
    assert_eq!(parsed.release_group.as_deref(), Some("GROUP"));
    assert_eq!(parsed.edition.as_deref(), Some("IMAX"));
    assert_eq!(parsed.source, Source::Bluray);
    assert_eq!(parsed.modifier, Modifier::Remux);
    assert_eq!(parsed.resolution, Some(Resolution::R1080p));
    let flags = [3];
    let release = info(name, &parsed, &[], 15 * GIB, &flags, Some(2005));

    check_kind(
        "ReleaseTitleSpecification",
        fields(&[("value", string(r"\bMovie\b"))]),
        fields(&[("value", string(r"\bDune\b"))]),
        &release,
    );
    check_kind(
        "ReleaseGroupSpecification",
        fields(&[("value", string("^GROUP$"))]),
        fields(&[("value", string("^OTHER$"))]),
        &release,
    );
    check_kind(
        "EditionSpecification",
        fields(&[("value", string(r"\bIMAX\b"))]),
        fields(&[("value", string(r"\bExtended\b"))]),
        &release,
    );
    check_kind(
        "SourceSpecification",
        fields(&[("value", number(9))]),
        fields(&[("value", number(7))]),
        &release,
    );
    check_kind(
        "ResolutionSpecification",
        fields(&[("value", number(1080))]),
        fields(&[("value", number(2160))]),
        &release,
    );
    check_kind(
        "QualityModifierSpecification",
        fields(&[("value", number(5))]),
        fields(&[("value", number(0))]),
        &release,
    );
    check_kind(
        "SizeSpecification",
        fields(&[("min", number(10)), ("max", number(20))]),
        fields(&[("min", number(20)), ("max", number(30))]),
        &release,
    );
    check_kind(
        "IndexerFlagSpecification",
        fields(&[("value", number(3))]),
        fields(&[("value", number(4))]),
        &release,
    );
    check_kind(
        "YearSpecification",
        fields(&[("min", number(2010)), ("max", number(2020))]),
        fields(&[("min", number(2000)), ("max", number(2010))]),
        &release,
    );

    let german_name = "Movie.2019.German.1080p.BluRay.REMUX.IMAX.HEVC.DTS-HD.MA.5.1-GROUP";
    let german = release::parse(german_name);
    assert_eq!(german.languages, vec![Language::German]);
    let german_flags = [3];
    let german_release = info(
        german_name,
        &german,
        &[4],
        15 * GIB,
        &german_flags,
        Some(2005),
    );
    check_kind(
        "LanguageSpecification",
        fields(&[("value", number(4))]),
        fields(&[("value", number(1))]),
        &german_release,
    );
    let except_german = test_format(vec![test_specification(
        "LanguageSpecification",
        true,
        false,
        fields(&[("value", number(4)), ("exceptLanguage", Value::Bool(true))]),
    )]);
    assert!(!except_german.matches(&german_release));
    let except_english = test_format(vec![test_specification(
        "LanguageSpecification",
        true,
        false,
        fields(&[("value", number(1)), ("exceptLanguage", Value::Bool(true))]),
    )]);
    assert!(except_english.matches(&german_release));
}

#[test]
fn unknown_indexer_flags_ignore_flag_conditions() {
    let name = "Movie.2019.1080p.BluRay.x264-GROUP";
    let parsed = release::parse(name);
    let flags = [1];
    let known = info(name, &parsed, &[], 0, &flags, None);
    let mut unknown = info(name, &parsed, &[], 0, &flags, None);
    unknown.indexer_flags = None;

    let flagged = test_format(vec![test_specification(
        "IndexerFlagSpecification",
        true,
        false,
        fields(&[("value", number(1))]),
    )]);
    assert!(flagged.matches(&known));
    assert!(!flagged.matches(&unknown));

    let not_flagged = test_format(vec![test_specification(
        "IndexerFlagSpecification",
        true,
        true,
        fields(&[("value", number(1))]),
    )]);
    assert!(!not_flagged.matches(&known));
    assert!(
        !not_flagged.matches(&unknown),
        "an ignored condition does not match through negation"
    );

    let title_and_flag = test_format(vec![
        test_specification(
            "ReleaseTitleSpecification",
            true,
            false,
            fields(&[("value", string(r"\bMovie\b"))]),
        ),
        test_specification(
            "IndexerFlagSpecification",
            true,
            false,
            fields(&[("value", number(1))]),
        ),
    ]);
    assert!(title_and_flag.matches(&known));
    assert!(
        title_and_flag.matches(&unknown),
        "the title condition still decides when the flag condition is ignored"
    );
    let wrong_title = test_format(vec![
        test_specification(
            "ReleaseTitleSpecification",
            true,
            false,
            fields(&[("value", string(r"\bDune\b"))]),
        ),
        test_specification(
            "IndexerFlagSpecification",
            true,
            false,
            fields(&[("value", number(1))]),
        ),
    ]);
    assert!(!wrong_title.matches(&unknown));
}

#[test]
fn except_language_does_not_match_multilingual_release_containing_excluded_language() {
    let name = "Movie.2019.1080p.BluRay.x264-GROUP";
    let parsed = release::parse(name);
    let languages = [4, 1];
    let release = info(name, &parsed, &languages, 0, &[], None);
    let except_german = test_format(vec![test_specification(
        "LanguageSpecification",
        true,
        false,
        fields(&[("value", number(4)), ("exceptLanguage", Value::Bool(true))]),
    )]);

    assert!(!except_german.matches(&release));
}

#[test]
fn except_language_matches_release_without_excluded_language() {
    let name = "Movie.2019.1080p.BluRay.x264-GROUP";
    let parsed = release::parse(name);
    let languages = [1];
    let release = info(name, &parsed, &languages, 0, &[], None);
    let except_german = test_format(vec![test_specification(
        "LanguageSpecification",
        true,
        false,
        fields(&[("value", number(4)), ("exceptLanguage", Value::Bool(true))]),
    )]);

    assert!(except_german.matches(&release));
}

#[test]
fn non_required_specifications_are_grouped_by_implementation() {
    let name = "Movie.2019.1080p.BluRay.x264-GROUP";
    let parsed = release::parse(name);
    let release = info(name, &parsed, &[], 0, &[], None);

    let grouped = test_format(vec![
        test_specification(
            "ReleaseGroupSpecification",
            false,
            false,
            fields(&[("value", string("^GROUP$"))]),
        ),
        test_specification(
            "ReleaseGroupSpecification",
            false,
            false,
            fields(&[("value", string("^OTHER$"))]),
        ),
    ]);
    assert!(grouped.matches(&release));

    let other_name = "Movie.2019.1080p.BluRay.x264-RELEASE";
    let other = release::parse(other_name);
    let other_release = info(other_name, &other, &[], 0, &[], None);
    assert!(!grouped.matches(&other_release));

    let two_groups = test_format(vec![
        test_specification(
            "ReleaseTitleSpecification",
            false,
            false,
            fields(&[("value", string("Movie"))]),
        ),
        test_specification(
            "ReleaseGroupSpecification",
            false,
            false,
            fields(&[("value", string("^OTHER$"))]),
        ),
    ]);
    assert!(!two_groups.matches(&release));

    let required_match = test_format(vec![
        test_specification(
            "ReleaseGroupSpecification",
            true,
            false,
            fields(&[("value", string("^GROUP$"))]),
        ),
        test_specification(
            "ReleaseGroupSpecification",
            false,
            false,
            fields(&[("value", string("^OTHER$"))]),
        ),
    ]);
    assert!(required_match.matches(&release));

    let required_miss = test_format(vec![
        test_specification(
            "ReleaseGroupSpecification",
            true,
            false,
            fields(&[("value", string("^OTHER$"))]),
        ),
        test_specification(
            "ReleaseGroupSpecification",
            false,
            false,
            fields(&[("value", string("^GROUP$"))]),
        ),
    ]);
    assert!(!required_miss.matches(&release));

    let empty = test_format(Vec::new());
    assert!(empty.matches(&release));
    assert!(empty.matches(&other_release));
}

#[test]
fn unknown_implementations_and_bad_patterns_do_not_match_or_panic() {
    let name = "Movie.2019.1080p.BluRay.x264-GROUP";
    let parsed = release::parse(name);
    let release = info(name, &parsed, &[], 0, &[], None);

    let unknown = test_format(vec![test_specification(
        "FutureSpecification",
        true,
        false,
        fields(&[("value", number(1))]),
    )]);
    assert!(!unknown.matches(&release));

    let unknown_negated = test_format(vec![test_specification(
        "FutureSpecification",
        false,
        true,
        fields(&[("value", number(1))]),
    )]);
    assert!(!unknown_negated.matches(&release));

    let bad = test_format(vec![test_specification(
        "ReleaseTitleSpecification",
        true,
        false,
        fields(&[("value", string("("))]),
    )]);
    assert!(!bad.matches(&release));

    let empty = test_format(vec![test_specification(
        "ReleaseTitleSpecification",
        true,
        false,
        fields(&[("value", string("   "))]),
    )]);
    assert!(!empty.matches(&release));
}

#[test]
fn size_bounds_are_strict_at_the_lower_edge_and_inclusive_at_the_upper() {
    let name = "Movie.2019.1080p.BluRay.x264-GROUP";
    let parsed = release::parse(name);
    let format = test_format(vec![test_specification(
        "SizeSpecification",
        false,
        false,
        fields(&[("min", number(10)), ("max", number(20))]),
    )]);
    let matches_size = |size_bytes: i64| {
        let release = info(name, &parsed, &[], size_bytes, &[], None);
        format.matches(&release)
    };
    assert!(!matches_size(10 * GIB));
    assert!(matches_size(10 * GIB + 1));
    assert!(matches_size(20 * GIB));
    assert!(!matches_size(20 * GIB + 1));
    assert!(!matches_size(0));
}

#[test]
fn year_bounds_are_inclusive_and_fall_back_to_the_movie_year() {
    let format = test_format(vec![test_specification(
        "YearSpecification",
        false,
        false,
        fields(&[("min", number(2000)), ("max", number(2010))]),
    )]);
    let matches_year = |name: &str, movie_year: Option<i32>| {
        let parsed = release::parse(name);
        let release = info(name, &parsed, &[], 0, &[], movie_year);
        format.matches(&release)
    };
    assert!(matches_year("Movie.2000.1080p.BluRay.x264-GROUP", None));
    assert!(matches_year("Movie.2010.1080p.BluRay.x264-GROUP", None));
    assert!(!matches_year("Movie.1999.1080p.BluRay.x264-GROUP", None));
    assert!(!matches_year("Movie.2011.1080p.BluRay.x264-GROUP", None));
    assert!(matches_year("Movie.1080p.BluRay.x264-GROUP", Some(2005)));
    assert!(!matches_year("Movie.1080p.BluRay.x264-GROUP", None));
    assert!(!matches_year(
        "Movie.2019.1080p.BluRay.x264-GROUP",
        Some(2005)
    ));
}

#[test]
fn regexes_are_case_insensitive() {
    let format = test_format(vec![test_specification(
        "ReleaseTitleSpecification",
        true,
        false,
        fields(&[("value", string("x265"))]),
    )]);
    let name = "Movie.2019.1080p.BluRay.X265-GROUP";
    let parsed = release::parse(name);
    let release = info(name, &parsed, &[], 0, &[], None);
    assert!(format.matches(&release));
}

#[test]
fn regexes_against_a_missing_group_or_edition_do_not_match() {
    let name = "Movie.2019.1080p.BluRay.x264";
    let parsed = release::parse(name);
    assert_eq!(parsed.release_group, None);
    assert_eq!(parsed.edition, None);
    let release = info(name, &parsed, &[], 0, &[], None);
    let group = test_format(vec![test_specification(
        "ReleaseGroupSpecification",
        true,
        false,
        fields(&[("value", string(".*"))]),
    )]);
    let edition = test_format(vec![test_specification(
        "EditionSpecification",
        true,
        false,
        fields(&[("value", string(".*"))]),
    )]);
    assert!(!group.matches(&release));
    assert!(!edition.matches(&release));
}

#[test]
fn validate_rejects_empty_name_and_invalid_regex_with_position() {
    let empty_name = CustomFormat {
        include_custom_format_when_renaming: false,
        name: "   ".to_owned(),
        kind: MediaKind::Movie,
        specifications: Vec::new(),
    };
    let err = empty_name.validate().unwrap_err();
    assert_eq!(err.field, "name");

    let bad_regex = test_format(vec![test_specification(
        "ReleaseTitleSpecification",
        true,
        false,
        fields(&[("value", string("abc[def"))]),
    )]);
    let err = bad_regex.validate().unwrap_err();
    assert_eq!(err.field, "specifications[0].fields.value");
    assert!(
        err.message.contains("position 7"),
        "expected position 7 in: {}",
        err.message
    );

    let good_lookbehind = test_format(vec![test_specification(
        "ReleaseTitleSpecification",
        true,
        false,
        fields(&[("value", string(r"(?<!WEB[-_. ]?)\b(DL)\b"))]),
    )]);
    assert!(good_lookbehind.validate().is_ok());
}

#[test]
fn validate_rejects_unknown_implementations_with_the_specification_index() {
    let format = test_format(vec![
        test_specification(
            "ReleaseTitleSpecification",
            true,
            false,
            fields(&[("value", string("x265"))]),
        ),
        test_specification(
            "FutureSpecification",
            false,
            true,
            fields(&[("value", number(1))]),
        ),
    ]);
    let err = format.validate().unwrap_err();
    assert_eq!(err.field, "specifications[1].implementation");
    assert!(
        err.message.contains("FutureSpecification"),
        "expected the unknown type in: {}",
        err.message
    );

    // A mistyped known type is unknown too (matching is exact).
    let mistyped = test_format(vec![test_specification(
        "ReleaseTitleSpecifications",
        true,
        false,
        fields(&[("value", string("x265"))]),
    )]);
    let err = mistyped.validate().unwrap_err();
    assert_eq!(err.field, "specifications[0].implementation");
}

#[test]
fn validate_accepts_every_supported_implementation() {
    let cases: Vec<Specification> = vec![
        test_specification(
            "ReleaseTitleSpecification",
            true,
            false,
            fields(&[("value", string("x"))]),
        ),
        test_specification(
            "ReleaseGroupSpecification",
            true,
            false,
            fields(&[("value", string("x"))]),
        ),
        test_specification(
            "EditionSpecification",
            true,
            false,
            fields(&[("value", string("x"))]),
        ),
        test_specification(
            "LanguageSpecification",
            true,
            false,
            fields(&[("value", number(1))]),
        ),
        test_specification(
            "SourceSpecification",
            true,
            false,
            fields(&[("value", number(9))]),
        ),
        test_specification(
            "ResolutionSpecification",
            true,
            false,
            fields(&[("value", number(1080))]),
        ),
        test_specification(
            "QualityModifierSpecification",
            true,
            false,
            fields(&[("value", number(5))]),
        ),
        test_specification(
            "SizeSpecification",
            true,
            false,
            fields(&[("min", number(10)), ("max", number(20))]),
        ),
        test_specification(
            "IndexerFlagSpecification",
            true,
            false,
            fields(&[("value", number(1))]),
        ),
        test_specification(
            "YearSpecification",
            true,
            false,
            fields(&[("min", number(2000)), ("max", number(2010))]),
        ),
    ];
    for specification in cases {
        let format = test_format(vec![specification]);
        assert!(
            format.validate().is_ok(),
            "{} should validate",
            format.specifications[0].implementation
        );
    }
}

#[test]
fn validate_rejects_empty_and_missing_regex_patterns() {
    for fields in [
        fields(&[("value", string("   "))]),
        fields(&[("value", string(""))]),
        Vec::new(),
    ] {
        let format = test_format(vec![test_specification(
            "ReleaseGroupSpecification",
            true,
            false,
            fields,
        )]);
        let err = format.validate().unwrap_err();
        assert_eq!(err.field, "specifications[0].fields.value");
    }
}

#[test]
fn validate_rejects_size_ranges_that_cannot_match() {
    let cases: Vec<Vec<Field>> = vec![
        // min == max: the lower bound is exclusive, so no size matches.
        fields(&[("min", number(10)), ("max", number(10))]),
        fields(&[("min", number(20)), ("max", number(10))]),
        // Missing max (0): no size is at most 0 and above min.
        fields(&[("min", number(10))]),
        fields(&[("min", number(0)), ("max", number(0))]),
        Vec::new(),
    ];
    for fields in cases {
        let format = test_format(vec![test_specification(
            "SizeSpecification",
            true,
            false,
            fields,
        )]);
        let err = format.validate().unwrap_err();
        assert_eq!(err.field, "specifications[0].fields.max");
    }

    let satisfiable = test_format(vec![test_specification(
        "SizeSpecification",
        true,
        false,
        fields(&[("min", number(0)), ("max", number(20))]),
    )]);
    assert!(satisfiable.validate().is_ok());
}

#[test]
fn validate_rejects_year_ranges_that_cannot_match() {
    let cases: Vec<Vec<Field>> = vec![
        fields(&[("min", number(2010)), ("max", number(2000))]),
        // Missing max (0) with a real min.
        fields(&[("min", number(2000))]),
        // Both missing.
        Vec::new(),
    ];
    for fields in cases {
        let format = test_format(vec![test_specification(
            "YearSpecification",
            true,
            false,
            fields,
        )]);
        let err = format.validate().unwrap_err();
        assert_eq!(err.field, "specifications[0].fields.max");
    }

    for fields in [
        fields(&[("min", number(2000)), ("max", number(2000))]),
        fields(&[("min", number(0)), ("max", number(2020))]),
    ] {
        let format = test_format(vec![test_specification(
            "YearSpecification",
            true,
            false,
            fields,
        )]);
        assert!(format.validate().is_ok());
    }
}

fn tv_info<'a>(title: &'a str, parsed: &'a crate::tv_release::ParsedTvRelease) -> ReleaseInfo<'a> {
    let languages = release_language_ids(&parsed.languages, None);
    // The language ids must outlive the info; leak in tests.
    let languages: &'static [i32] = Box::leak(Box::new(languages));
    release_info_from_parsed_tv(title, parsed, languages, 0, &[])
}

#[test]
fn a_show_release_type_condition_matches_the_parsed_release_type() {
    let pack_name = "Example.Show.S01.1080p.WEBDL.x264-GRP";
    let pack = crate::tv_release::parse(pack_name);
    let episode_name = "Example.Show.S01E02.1080p.WEBDL.x264-GRP";
    let episode = crate::tv_release::parse(episode_name);
    let by_id = test_show_format(vec![test_specification(
        "ReleaseTypeSpecification",
        true,
        false,
        fields(&[("value", number(3))]),
    )]);
    let by_name = test_show_format(vec![test_specification(
        "ReleaseTypeSpecification",
        true,
        false,
        fields(&[("value", string("seasonPack"))]),
    )]);
    let by_id_text = test_show_format(vec![test_specification(
        "ReleaseTypeSpecification",
        true,
        false,
        fields(&[("value", string("3"))]),
    )]);
    assert!(by_id.matches(&tv_info(pack_name, &pack)));
    assert!(by_name.matches(&tv_info(pack_name, &pack)));
    assert!(by_id_text.matches(&tv_info(pack_name, &pack)));
    assert_eq!(release_type_id(pack.release_type), 3);
    assert!(!by_id.matches(&tv_info(episode_name, &episode)));
}

#[test]
fn a_format_matches_only_a_release_of_its_own_kind() {
    let spec = || {
        vec![test_specification(
            "ReleaseTitleSpecification",
            true,
            false,
            fields(&[("value", string("Example"))]),
        )]
    };
    let show_format = test_show_format(spec());
    let movie_format = test_format(spec());
    let tv_name = "Example.Show.S01E02.1080p.WEBDL.x264-GRP";
    let tv_parsed = crate::tv_release::parse(tv_name);
    let tv = tv_info(tv_name, &tv_parsed);
    let movie_name = "Example.Movie.2026.1080p.WEBDL.x264-GRP";
    let movie_parsed = release::parse(movie_name);
    let movie = info(movie_name, &movie_parsed, &[], 0, &[], None);
    assert!(show_format.matches(&tv));
    assert!(!show_format.matches(&movie));
    assert!(movie_format.matches(&movie));
    assert!(!movie_format.matches(&tv));
    let scored = vec![
        ScoredFormat {
            format: movie_format,
            score: 5,
        },
        ScoredFormat {
            format: show_format,
            score: 7,
        },
    ];
    assert_eq!(score_release(&scored, &tv), 7);
    assert_eq!(score_release(&scored, &movie), 5);
}

#[test]
fn validation_uses_the_supported_specifications_of_the_format_kind() {
    let edition = test_show_format(vec![test_specification(
        "EditionSpecification",
        true,
        false,
        fields(&[("value", string("Imax"))]),
    )]);
    let err = edition.validate().unwrap_err();
    assert_eq!(err.field, "specifications[0].implementation");
    assert!(err.message.contains("EditionSpecification"));

    let release_type = test_format(vec![test_specification(
        "ReleaseTypeSpecification",
        true,
        false,
        fields(&[("value", number(1))]),
    )]);
    let err = release_type.validate().unwrap_err();
    assert_eq!(err.field, "specifications[0].implementation");

    let known = test_show_format(vec![test_specification(
        "ReleaseTypeSpecification",
        true,
        false,
        fields(&[("value", number(1))]),
    )]);
    assert!(known.validate().is_ok());

    let unknown = test_show_format(vec![test_specification(
        "ReleaseTypeSpecification",
        true,
        false,
        fields(&[("value", number(9))]),
    )]);
    let err = unknown.validate().unwrap_err();
    assert_eq!(err.field, "specifications[0].fields.value");
}

#[test]
fn the_kind_serialises_only_for_show_formats() {
    let movie = test_format(vec![]);
    let value = serde_json::to_value(&movie).unwrap();
    assert!(value.get("mediaKind").is_none(), "{value}");
    let show = test_show_format(vec![]);
    let value = serde_json::to_value(&show).unwrap();
    assert_eq!(value["mediaKind"], "show");
    let parsed =
        CustomFormat::from_json(r#"[{"name": "Pack", "mediaKind": "show", "specifications": []}]"#)
            .unwrap();
    assert_eq!(parsed[0].kind, MediaKind::Show);
}
