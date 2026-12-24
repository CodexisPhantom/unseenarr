use super::*;

fn quality(parsed: &ParsedRelease) -> &'static str {
    quality_name(parsed.source, parsed.modifier, parsed.resolution)
}

/// Rows of the table under `## Test table` in docs/07, as trimmed cells.
fn doc_rows() -> Vec<Vec<String>> {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/07-release-scoring.md"
    );
    let doc = std::fs::read_to_string(path).expect("docs/07 is readable");
    doc.lines()
        .skip_while(|line| line.trim() != "## Test table")
        .skip(1)
        .take_while(|line| !line.starts_with("## "))
        .filter(|line| line.starts_with('|'))
        .skip(2) // header and separator
        .map(|line| {
            line.trim()
                .trim_matches('|')
                .split('|')
                .map(|cell| cell.trim().to_string())
                .collect()
        })
        .collect()
}

/// Checks one comma-separated item of the Notes column. Items that are not
/// an assertion (`bracket style`, `year-like title`) are comments.
fn note_holds(note: &str, parsed: &ParsedRelease) -> bool {
    if let Some(edition) = note.strip_prefix("edition ") {
        return parsed.edition.as_deref() == Some(edition);
    }
    if let Some(language) = note.strip_prefix("language ") {
        return parsed
            .languages
            .iter()
            .any(|l| format!("{l:?}") == language);
    }
    match note {
        "HDR10" => parsed.hdr.contains(&Hdr::Hdr10),
        "HDR10+" => parsed.hdr.contains(&Hdr::Hdr10Plus),
        "DV" => parsed.hdr.contains(&Hdr::DolbyVision),
        "Atmos" => parsed.audio.contains(&Audio::Atmos),
        "proper" => parsed.proper && parsed.version == 2,
        "repack" => parsed.repack && parsed.version == 2,
        _ => true,
    }
}

#[test]
fn every_row_of_the_doc_07_test_table_passes() {
    let rows = doc_rows();
    assert!(
        rows.len() >= 16,
        "table not found or shrunk: {} rows",
        rows.len()
    );
    let mut failures = Vec::new();
    for row in &rows {
        let [name, title, year, expected_quality, group, notes] = row.as_slice() else {
            failures.push(format!("not 6 cells: {row:?}"));
            continue;
        };
        let parsed = parse(name.trim_matches('`'));
        let notes_hold = notes
            .split(',')
            .all(|note| note_holds(note.trim(), &parsed));
        if parsed.title != *title
            || parsed.year != year.parse().ok()
            || quality(&parsed) != expected_quality
            || parsed.release_group.as_deref() != Some(group.as_str())
            || !notes_hold
        {
            failures.push(format!(
                "{row:?}\n  got {parsed:?} quality {}",
                quality(&parsed)
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn title_year_quality_and_group() {
    // (name, title, year, quality, group)
    type Case = (
        &'static str,
        &'static str,
        Option<u16>,
        &'static str,
        Option<&'static str>,
    );
    let cases: &[Case] = &[
        (
            "Blade.Runner.2049.2017.2160p.UHD.BluRay.x265-TERMiNAL",
            "Blade Runner 2049",
            Some(2017),
            "Bluray-2160p",
            Some("TERMiNAL"),
        ),
        (
            "1917.2019.1080p.BluRay.x264-SPARKS",
            "1917",
            Some(2019),
            "Bluray-1080p",
            Some("SPARKS"),
        ),
        (
            "2012.1080p.BluRay.x264-GROUP",
            "2012",
            None,
            "Bluray-1080p",
            Some("GROUP"),
        ),
        (
            "Some.Movie.720p.WEB-DL.x264-GROUP",
            "Some Movie",
            None,
            "WEBDL-720p",
            Some("GROUP"),
        ),
        (
            "Spider-Man.2002.1080p.BluRay.x264-GROUP",
            "Spider-Man",
            Some(2002),
            "Bluray-1080p",
            Some("GROUP"),
        ),
        ("Spider-Man", "Spider-Man", None, "Unknown", None),
        (
            "Charlottes.Web.2006.720p.HDTV.x264-GROUP",
            "Charlottes Web",
            Some(2006),
            "HDTV-720p",
            Some("GROUP"),
        ),
        (
            "Some_Movie_2019_1080p_WEBRip_x264-GROUP.mkv",
            "Some Movie",
            Some(2019),
            "WEBRip-1080p",
            Some("GROUP"),
        ),
        (
            "[www.example.com] - Some.Movie.2019.1080p.BluRay.x264-GROUP",
            "Some Movie",
            Some(2019),
            "Bluray-1080p",
            Some("GROUP"),
        ),
        (
            "Some.Movie.2019.1080p.WEB-DL",
            "Some Movie",
            Some(2019),
            "WEBDL-1080p",
            None,
        ),
        (
            "Some.Movie.2019.1080p.BluRay.DTS-HD.MA.5.1",
            "Some Movie",
            Some(2019),
            "Bluray-1080p",
            None,
        ),
        (
            "Some Movie (2019) [BluRay] [1080p]",
            "Some Movie",
            Some(2019),
            "Bluray-1080p",
            None,
        ),
        (
            "Some.Movie.2019.1080p.BluRay.x264-GROUP[rarbg]",
            "Some Movie",
            Some(2019),
            "Bluray-1080p",
            Some("GROUP"),
        ),
        ("Some.Movie.2019", "Some Movie", Some(2019), "Unknown", None),
        (
            "(500).Days.of.Summer.2009.BDRip.x264-GROUP",
            "(500) Days of Summer",
            Some(2009),
            "Bluray-720p",
            Some("GROUP"),
        ),
    ];
    for (name, title, year, expected_quality, group) in cases {
        let parsed = parse(name);
        assert_eq!(parsed.title, *title, "{name}");
        assert_eq!(parsed.year, *year, "{name}");
        assert_eq!(quality(&parsed), *expected_quality, "{name}");
        assert_eq!(parsed.release_group.as_deref(), *group, "{name}");
    }
}

#[test]
fn title_words_that_look_like_a_website_are_kept() {
    let parsed = parse("Call.Me.By.Your.Name.2017.1080p.BluRay.x264-GRP");
    assert_eq!(parsed.title, "Call Me By Your Name");
    assert_eq!(parsed.year, Some(2017));
}

#[test]
fn movie_website_prefixes_are_stripped() {
    for name in [
        "(www.example.com) Some.Movie.2019.1080p.BluRay.x264-GROUP",
        "[example.com] Some.Movie.2019.1080p.BluRay.x264-GROUP",
        "[www.example.com] - Some.Movie.2019.1080p.BluRay.x264-GROUP",
        "(www.example.com).Some.Movie.2019.1080p.BluRay.x264-GROUP",
        "www.sub.example.com.Some.Movie.2019.1080p.BluRay.x264-GROUP",
        "www.sub.example.com - Some.Movie.2019.1080p.BluRay.x264-GROUP",
        "example.com - Some.Movie.2019.1080p.BluRay.x264-GROUP",
    ] {
        let parsed = parse(name);
        assert_eq!(parsed.title, "Some Movie", "{name}");
        assert_eq!(parsed.year, Some(2019), "{name}");
    }
}

#[test]
fn bare_movie_domains_need_a_spaced_hyphen() {
    for (name, title) in [
        (
            "example.com.Some.Movie.2019.1080p.BluRay.x264-GROUP",
            "example com Some Movie",
        ),
        (
            "example.com Some.Movie.2019.1080p.BluRay.x264-GROUP",
            "example com Some Movie",
        ),
    ] {
        let parsed = parse(name);
        assert_eq!(parsed.title, title, "{name}");
        assert_eq!(parsed.year, Some(2019), "{name}");
    }
}

#[test]
fn movie_language_and_site_words_are_kept_in_the_title() {
    for (name, title, year, group) in [
        (
            "Movie.Title.2019.PL.1080p.BluRay.x264-GRP",
            "Movie Title",
            2019,
            "GRP",
        ),
        (
            "Startup.com.2001.1080p.BluRay.x264-GRP",
            "Startup com",
            2001,
            "GRP",
        ),
    ] {
        let parsed = parse(name);
        assert_eq!(parsed.title, title, "{name}");
        assert_eq!(parsed.year, Some(year), "{name}");
        assert_eq!(parsed.release_group.as_deref(), Some(group), "{name}");
    }
}

#[test]
fn movie_prefix_stripping_never_leaves_an_empty_title() {
    for name in ["[www.example.com]", "www.example.com - "] {
        assert!(!parse(name).title.is_empty(), "{name}");
    }
}

#[test]
fn movie_prefix_stripping_keeps_a_title_when_only_a_year_or_tags_remain() {
    for (name, title, year, group) in [
        (
            "My.TV - 2019.1080p.BluRay.x264-GRP",
            "My TV",
            Some(2019),
            Some("GRP"),
        ),
        (
            "Startup.com - 2001.1080p.BluRay.x264-GRP",
            "Startup com",
            Some(2001),
            Some("GRP"),
        ),
        (
            "Startup.com - 1080p.BluRay.x264-GRP",
            "Startup com",
            None,
            Some("GRP"),
        ),
        (
            "[example.com].1080p.BluRay.x264-GRP",
            "[example com]",
            None,
            Some("GRP"),
        ),
    ] {
        let parsed = parse(name);
        assert_eq!(parsed.title, title, "{name}");
        assert_eq!(parsed.year, year, "{name}");
        assert_eq!(quality(&parsed), "Bluray-1080p", "{name}");
        assert_eq!(parsed.release_group.as_deref(), group, "{name}");
    }
    let numeric = parse("www.example.com - 1917.2019.1080p.BluRay.x264-GRP");
    assert_eq!(numeric.title, "1917");
    assert_eq!(numeric.year, Some(2019));
    assert_eq!(quality(&numeric), "Bluray-1080p");
    assert_eq!(numeric.release_group.as_deref(), Some("GRP"));
}

#[test]
fn www_website_prefixes_accept_any_short_tld_without_eating_title_words() {
    for (name, title) in [
        (
            "www.yts.mx.Some.Movie.2019.1080p.BluRay.x264-GRP",
            "Some Movie",
        ),
        (
            "www.yts.lt.Some.Movie.2019.1080p.BluRay.x264-GRP",
            "Some Movie",
        ),
        (
            "www.yts.am - Some.Movie.2019.1080p.BluRay.x264-GRP",
            "Some Movie",
        ),
        (
            "[www.yts.ru] Some.Movie.2019.1080p.BluRay.x264-GRP",
            "Some Movie",
        ),
        (
            "(www.yts.mx) Some.Movie.2019.1080p.BluRay.x264-GRP",
            "Some Movie",
        ),
    ] {
        let parsed = parse(name);
        assert_eq!(parsed.title, title, "{name}");
        assert_eq!(parsed.year, Some(2019), "{name}");
        assert_eq!(quality(&parsed), "Bluray-1080p", "{name}");
        assert_eq!(parsed.release_group.as_deref(), Some("GRP"), "{name}");
    }
}

#[test]
fn bracketed_domains_without_www_are_not_website_prefixes() {
    for (name, title) in [
        (
            "[How.To].Get.Away.2019.1080p.BluRay.x264-GRP",
            "[How To] Get Away",
        ),
        (
            "[My.Awesome.TV].Show.2019.1080p.BluRay.x264-GRP",
            "[My Awesome TV] Show",
        ),
        (
            "(Movie.Name.PL).Director.2019.1080p.BluRay.x264-GRP",
            "(Movie Name PL) Director",
        ),
    ] {
        let parsed = parse(name);
        assert_eq!(parsed.title, title, "{name}");
        assert_eq!(parsed.year, Some(2019), "{name}");
        assert_eq!(quality(&parsed), "Bluray-1080p", "{name}");
        assert_eq!(parsed.release_group.as_deref(), Some("GRP"), "{name}");
    }
}

#[test]
fn movie_parser_rejects_an_unmatched_website_bracket() {
    let parsed = parse("[www.example.com Some.Movie.2019.1080p.BluRay.x264-GROUP");
    assert!(parsed.title.starts_with("[www"), "{parsed:?}");
}

#[test]
fn quality_of_each_source_tag() {
    let cases = [
        ("WORKPRINT", "WORKPRINT"),
        ("CAM", "CAM"),
        ("HDCAM", "CAM"),
        ("CAMRip", "CAM"),
        ("TELESYNC", "TELESYNC"),
        ("HDTS", "TELESYNC"),
        ("TC", "TELECINE"),
        ("TELECINE", "TELECINE"),
        ("R5", "REGIONAL"),
        ("DVDSCR", "DVDSCR"),
        ("SCREENER", "DVDSCR"),
        ("SDTV", "SDTV"),
        ("HDTV", "SDTV"),
        ("DVDRip", "DVD"),
        ("DVD", "DVD"),
        ("DVD-R", "DVD-R"),
        ("DVD9", "DVD-R"),
        ("DVD.ISO", "DVD"),
        ("WEB-DL", "WEBDL-480p"),
        ("WEBRip", "WEBRip-480p"),
        ("480p.BluRay", "Bluray-480p"),
        ("576p.BluRay", "Bluray-576p"),
        ("BluRay", "Bluray-720p"),
        ("720p.WEBRip", "WEBRip-720p"),
        ("720p.Blu-Ray", "Bluray-720p"),
        ("1080p.HDTV", "HDTV-1080p"),
        ("1080i.HDTV", "HDTV-1080p"),
        ("1080p.WEB.DL", "WEBDL-1080p"),
        ("1080p.BRRip", "Bluray-1080p"),
        ("1080p.BDRemux", "Remux-1080p"),
        ("1080p.REMUX", "Remux-1080p"),
        ("BluRay.REMUX", "Remux-1080p"),
        ("720p.BluRay.REMUX", "Bluray-720p"),
        ("2160p.HDTV", "HDTV-2160p"),
        ("2160p.WEBRip", "WEBRip-2160p"),
        ("4K.WEB", "WEBDL-2160p"),
        ("UHD.BluRay", "Bluray-2160p"),
        ("2160p.UHD.BluRay.REMUX", "Remux-2160p"),
        ("BD50", "BR-DISK"),
        ("1080p.BluRay.ISO", "BR-DISK"),
        ("1080p.RawHD", "Raw-HD"),
        ("1080p", "Unknown"),
        ("360p", "Unknown"),
        ("", "Unknown"),
    ];
    for (tags, expected) in cases {
        let name = format!("Some.Movie.2020.{tags}.x264-GROUP");
        assert_eq!(quality(&parse(&name)), expected, "{name}");
    }
}

#[test]
fn codec_audio_and_hdr_tags() {
    type Case = (
        &'static str,
        Option<Codec>,
        &'static [Audio],
        &'static [Hdr],
    );
    let cases: &[Case] = &[
        ("x264.AAC2.0", Some(Codec::X264), &[Audio::Aac], &[]),
        ("H.264.DD5.1", Some(Codec::X264), &[Audio::Ac3], &[]),
        ("AVC.AC3", Some(Codec::X264), &[Audio::Ac3], &[]),
        ("x265.DD+5.1", Some(Codec::X265), &[Audio::Eac3], &[]),
        (
            "HEVC.EAC3.HDR10+",
            Some(Codec::X265),
            &[Audio::Eac3],
            &[Hdr::Hdr10Plus],
        ),
        (
            "H265.DDP5.1.Atmos.HDR10Plus.DoVi",
            Some(Codec::X265),
            &[Audio::Eac3, Audio::Atmos],
            &[Hdr::Hdr10Plus, Hdr::DolbyVision],
        ),
        (
            "AV1.DTS.HDR10",
            Some(Codec::Av1),
            &[Audio::Dts],
            &[Hdr::Hdr10],
        ),
        (
            "XviD.DTS-HD.MA.7.1",
            Some(Codec::Xvid),
            &[Audio::DtsHdMa],
            &[],
        ),
        (
            "TrueHD.7.1.Atmos.Dolby.Vision",
            None,
            &[Audio::TrueHd, Audio::Atmos],
            &[Hdr::DolbyVision],
        ),
        ("1080p", None, &[], &[]),
    ];
    for (tags, codec, audio, hdr) in cases {
        let name = format!("Some.Movie.2020.{tags}-GROUP");
        let parsed = parse(&name);
        assert_eq!(parsed.codec, *codec, "{name}");
        assert_eq!(parsed.audio, *audio, "{name}");
        assert_eq!(parsed.hdr, *hdr, "{name}");
    }
}

#[test]
fn audio_channels_are_read_from_tags() {
    for (name, expected) in [
        (
            "Some.Movie.2020.1080p.BluRay.DDP5.1.x264-GROUP",
            Some("5.1"),
        ),
        (
            "Some.Movie.2020.1080p.BluRay.AAC2.0.x264-GROUP",
            Some("2.0"),
        ),
        (
            "Some.Movie.2020.1080p.BluRay.TrueHD.7.1.Atmos-GROUP",
            Some("7.1"),
        ),
        ("Some.Movie.2020.1080p.BluRay.x264-GROUP", None),
    ] {
        assert_eq!(parse(name).audio_channels.as_deref(), expected, "{name}");
    }
}

#[test]
fn edition_tags() {
    let cases = [
        ("Directors.Cut", Some("Directors Cut")),
        ("Extended.Edition", Some("Extended Edition")),
        ("EXTENDED", Some("EXTENDED")),
        ("Theatrical.Cut", Some("Theatrical Cut")),
        (
            "Special.Edition.Remastered",
            Some("Special Edition Remastered"),
        ),
        ("25th.Anniversary.Edition", Some("25th Anniversary Edition")),
        ("UNRATED", Some("UNRATED")),
        ("Open.Matte", Some("Open Matte")),
        ("1080p", None),
    ];
    for (tags, edition) in cases {
        let name = format!("Some.Movie.2020.{tags}.BluRay.x264-GROUP");
        assert_eq!(parse(&name).edition.as_deref(), edition, "{name}");
    }
    // Without a year the edition ends the title.
    let parsed = parse("Some.Movie.Extended.1080p.BluRay.x264-GROUP");
    assert_eq!(parsed.title, "Some Movie");
    assert_eq!(parsed.edition.as_deref(), Some("Extended"));
}

#[test]
fn revision_tags() {
    // (tags, proper, repack, version)
    let cases = [
        ("1080p", false, false, 1),
        ("PROPER", true, false, 2),
        ("REPACK", false, true, 2),
        ("RERIP", false, true, 2),
        ("REPACK2", false, true, 3),
        ("PROPER.REPACK", true, true, 2),
    ];
    for (tags, proper, repack, version) in cases {
        let name = format!("Some.Movie.2020.{tags}.BluRay.x264-GROUP");
        let parsed = parse(&name);
        assert_eq!(
            (parsed.proper, parsed.repack, parsed.version),
            (proper, repack, version),
            "{name}"
        );
    }
}

#[test]
fn language_and_flag_tags() {
    let parsed = parse("Some.Movie.2020.MULTI.TRUEFRENCH.FRENCH.German.3D.HC.1080p.BluRay-GROUP");
    assert_eq!(
        parsed.languages,
        [Language::Multi, Language::French, Language::German]
    );
    assert!(parsed.three_d && parsed.hardcoded_subs);

    // The wider tag list covers the rest of Radarr's languages.
    for (tag, language) in [
        ("GREEK", Language::Greek),
        ("TURKISH", Language::Turkish),
        ("UKRAINIAN", Language::Ukrainian),
        ("ARABIC", Language::Arabic),
        ("HEBREW", Language::Hebrew),
        ("CZECH", Language::Czech),
        ("VIETNAMESE", Language::Vietnamese),
        ("INDONESIAN", Language::Indonesian),
        ("IRISH", Language::Irish),
    ] {
        let parsed = parse(&format!("Some.Movie.2020.{tag}.1080p.BluRay.x264-GROUP"));
        assert_eq!(parsed.languages, [language], "{tag}");
    }

    // A language word in the title is not a tag.
    let parsed = parse("The.French.Dispatch.2021.1080p.BluRay.x264-GROUP");
    assert_eq!(parsed.title, "The French Dispatch");
    assert!(parsed.languages.is_empty());
    assert!(!parsed.three_d && !parsed.hardcoded_subs);
}

#[test]
fn odd_inputs_do_not_panic() {
    let long = "A.".repeat(50_000) + "2019.1080p.BluRay.x264-GROUP";
    let odd = [
        "",
        " ",
        "...",
        "-_. -_.",
        "-",
        "[]",
        "()",
        "[[[",
        "2019",
        "1080p",
        "-GROUP",
        "Амели.2001.1080p.BluRay.x264-ГРУППА",
        "千と千尋の神隠し (2001) [1080p]",
        "Amélie_2001_1080p\u{0301}🎬-é",
        "\0\n\t\r",
        long.as_str(),
    ];
    for name in odd {
        let parsed = parse(name);
        if parsed.source == Source::Unknown {
            assert_eq!(quality(&parsed), "Unknown", "{name:?}");
        }
    }
    assert_eq!(parse("").title, "");
    assert_eq!(parse("Амели.2001.1080p.BluRay.x264-GROUP").title, "Амели");
    assert_eq!(parse(&long).year, Some(2019));
}

/// Fuzz without a dependency: random mixes of tokens, separators and odd
/// characters from a fixed-seed generator. Every result must be a quality
/// of docs/07 and no input may panic.
#[test]
fn random_names_never_panic() {
    const QUALITIES: &str = "Unknown, WORKPRINT, CAM, TELESYNC, TELECINE, REGIONAL, DVDSCR, \
        SDTV, DVD, DVD-R, WEBDL-480p, WEBRip-480p, Bluray-480p, Bluray-576p, HDTV-720p, \
        WEBDL-720p, WEBRip-720p, Bluray-720p, HDTV-1080p, WEBDL-1080p, WEBRip-1080p, \
        Bluray-1080p, Remux-1080p, HDTV-2160p, WEBDL-2160p, WEBRip-2160p, Bluray-2160p, \
        Remux-2160p, BR-DISK, Raw-HD";
    const PARTS: &[&str] = &[
        "Some",
        "Movie",
        "2019",
        "1968",
        "1080p",
        "2160p",
        "720p",
        "BluRay",
        "WEB-DL",
        "WEB",
        "REMUX",
        "COMPLETE",
        "HDTV",
        "TS",
        "CAM",
        "DVD-R",
        "x264",
        "H.265",
        "DTS-HD.MA",
        "DD+",
        "HDR10+",
        "DV",
        "IMAX",
        "The.Final.Cut",
        "PROPER",
        "REPACK2",
        "FRENCH",
        "-GROUP",
        "[YTS.MX]",
        "(",
        ")",
        "[",
        "]",
        "-",
        ".",
        " ",
        "_",
        "é",
        "千",
        "🎬",
        "\u{0301}",
        "www.",
        ".mkv",
        "",
    ];
    let mut state: u64 = 53;
    let mut next = |bound: usize| {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (state >> 33) as usize % bound
    };
    for _ in 0..5_000 {
        let name: String = (0..next(12)).map(|_| PARTS[next(PARTS.len())]).collect();
        let parsed = parse(&name);
        let quality = quality(&parsed);
        assert!(QUALITIES.split(", ").any(|q| q == quality), "{name:?}");
        assert!(parsed.version >= 1, "{name:?}");
    }
}

#[test]
fn release_group_matches_the_tv_parser_rules() {
    // (name, group)
    let cases: &[(&str, Option<&str>)] = &[
        // Repost suffixes come off the real group, as in the TV parser.
        (
            "Some.Movie.2019.1080p.WEB-DL.x264-NTb-Obfuscated",
            Some("NTb"),
        ),
        (
            "Some.Movie.2019.1080p.WEB-DL.x264-NTb-Obfuscated-rp",
            Some("NTb"),
        ),
        // A two-part hyphen ending is one group.
        ("Some.Movie.2019.1080p.BluRay.x264-YTS-MX", Some("YTS-MX")),
        // A trailing tag or a pure number is no group.
        ("Some.Movie.2019.1080p.BluRay.x265", None),
        ("Some.Movie.2019.1080p.BluRay.x264-666", None),
        ("Some.Movie.2019.1080p.WEB-DL", None),
        // A bracket group may hold spaces; a bracket tag is no group.
        (
            "Some Movie (2019) [1080p] [BluRay] [My Group]",
            Some("My Group"),
        ),
        ("Some Movie (2019) [BluRay] [x264]", None),
    ];
    for (name, group) in cases {
        assert_eq!(parse(name).release_group.as_deref(), *group, "{name}");
    }

    // A trailing tag still counts as a tag once it is not taken for the group.
    let parsed = parse("Some.Movie.2019.1080p.BluRay.x264-PROPER");
    assert_eq!(parsed.release_group, None);
    assert!(parsed.proper && parsed.version == 2);

    // A language word after the group does not hide it, and still counts.
    let parsed = parse("Some.Movie.2019.1080p.WEBRip.x264-SKGTV English");
    assert_eq!(parsed.release_group.as_deref(), Some("SKGTV"));
    assert_eq!(parsed.languages, [Language::English]);
}

#[test]
fn every_language_has_a_unique_code() {
    let all = [
        (Language::English, "en"),
        (Language::French, "fr"),
        (Language::Spanish, "es"),
        (Language::German, "de"),
        (Language::Italian, "it"),
        (Language::Danish, "da"),
        (Language::Dutch, "nl"),
        (Language::Japanese, "ja"),
        (Language::Icelandic, "is"),
        (Language::Chinese, "zh"),
        (Language::Russian, "ru"),
        (Language::Polish, "pl"),
        (Language::Vietnamese, "vi"),
        (Language::Swedish, "sv"),
        (Language::Norwegian, "no"),
        (Language::Finnish, "fi"),
        (Language::Turkish, "tr"),
        (Language::Portuguese, "pt"),
        (Language::Greek, "el"),
        (Language::Korean, "ko"),
        (Language::Hungarian, "hu"),
        (Language::Hebrew, "he"),
        (Language::Lithuanian, "lt"),
        (Language::Czech, "cs"),
        (Language::Hindi, "hi"),
        (Language::Romanian, "ro"),
        (Language::Thai, "th"),
        (Language::Bulgarian, "bg"),
        (Language::Arabic, "ar"),
        (Language::Ukrainian, "uk"),
        (Language::Persian, "fa"),
        (Language::Bengali, "bn"),
        (Language::Slovak, "sk"),
        (Language::Latvian, "lv"),
        (Language::Catalan, "ca"),
        (Language::Croatian, "hr"),
        (Language::Serbian, "sr"),
        (Language::Bosnian, "bs"),
        (Language::Estonian, "et"),
        (Language::Tamil, "ta"),
        (Language::Indonesian, "id"),
        (Language::Telugu, "te"),
        (Language::Macedonian, "mk"),
        (Language::Slovenian, "sl"),
        (Language::Malayalam, "ml"),
        (Language::Kannada, "kn"),
        (Language::Albanian, "sq"),
        (Language::Afrikaans, "af"),
        (Language::Marathi, "mr"),
        (Language::Tagalog, "tl"),
        (Language::Urdu, "ur"),
        (Language::Romansh, "rm"),
        (Language::Mongolian, "mn"),
        (Language::Georgian, "ka"),
        (Language::Irish, "ga"),
        (Language::Multi, "multi"),
    ];
    for (lang, expected) in all {
        assert_eq!(lang.code(), expected);
        if lang != Language::Multi {
            assert_eq!(Language::from_code(expected), Some(lang), "{expected}");
        }
    }
    assert_eq!(Language::from_code("nb"), Some(Language::Norwegian));
    for unknown in ["multi", "any", "original", "xyz", "fra", ""] {
        assert_eq!(Language::from_code(unknown), None, "{unknown}");
    }
    let unique: std::collections::HashSet<_> = all.iter().map(|(lang, _)| lang.code()).collect();
    assert_eq!(unique.len(), all.len(), "two languages share a code");
}
