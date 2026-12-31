use std::cell::RefCell;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use chrono::{DateTime, FixedOffset};

use super::*;
use crate::model::{Filter, FilterArg, FilterArgs, FilterName, RowFilter, RowFilterName};

fn fixed_now() -> DateTime<FixedOffset> {
    DateTime::parse_from_rfc3339("2024-01-10T12:00:00+00:00").expect("fixed time")
}

fn new_engine(definition: &str) -> FilterEngine {
    FilterEngine::new(definition).with_now(fixed_now())
}

fn text(value: &str) -> FilterArg {
    FilterArg::Text(value.to_owned())
}

fn single(name: FilterName, value: &str) -> Filter {
    Filter {
        name,
        args: Some(FilterArgs::Single(text(value))),
    }
}

fn list(name: FilterName, args: Vec<FilterArg>) -> Filter {
    Filter {
        name,
        args: Some(FilterArgs::List(args)),
    }
}

fn no_args(name: FilterName) -> Filter {
    Filter { name, args: None }
}

fn apply(definition: &str, input: &str, filters: &[Filter]) -> Result<String, FilterError> {
    new_engine(definition).apply_filters(input, filters)
}

fn formatted(rfc3339: &str) -> String {
    format_filter_date(DateTime::parse_from_rfc3339(rfc3339).expect("valid date"))
}

fn andmatch(args: Option<FilterArgs>) -> RowFilter {
    RowFilter {
        name: RowFilterName::AndMatch,
        args,
    }
}

fn row_keep(
    definition: &str,
    title: &str,
    description: &str,
    query: Option<&str>,
    filters: &[RowFilter],
) -> Result<bool, FilterError> {
    let mut engine = new_engine(definition);
    engine.apply_row_filters(
        RowFilterInput {
            title,
            description,
            query,
        },
        filters,
    )
}

struct MapExpander {
    values: HashMap<String, String>,
    calls: RefCell<Vec<String>>,
}

impl MapExpander {
    fn new(values: &[(&str, &str)]) -> Self {
        Self {
            values: values
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect(),
            calls: RefCell::new(Vec::new()),
        }
    }
}

impl TemplateExpander for MapExpander {
    fn expand(&self, template: &str) -> Result<String, String> {
        self.calls.borrow_mut().push(template.to_owned());
        self.values
            .get(template)
            .cloned()
            .ok_or_else(|| format!("unknown template `{template}`"))
    }
}

#[test]
fn querystring_reads_real_definition_parameters() {
    // aftershock: querystring cat / name on browse.php and details.php links.
    let category = single(FilterName::QueryString, "cat");
    assert_eq!(
        apply(
            "aftershock",
            "/browse.php?cat=14&name=Some+Title&x=%D0%9F",
            &[category]
        )
        .expect("category"),
        "14"
    );
    assert_eq!(
        apply(
            "aftershock",
            "/browse.php?cat=14&name=Some+Title&x=%D0%9F",
            &[single(FilterName::QueryString, "name")]
        )
        .expect("name"),
        "Some Title"
    );
    assert_eq!(
        apply(
            "aftershock",
            "/browse.php?cat=14&name=Some+Title&x=%D0%9F",
            &[single(FilterName::QueryString, "x")]
        )
        .expect("utf8"),
        "П"
    );

    // crnaberza uses category[0], encoded as category%5B0%5D on the page.
    assert_eq!(
        apply(
            "crnaberza",
            "details.php?category%5B0%5D=3#top",
            &[single(FilterName::QueryString, "category[0]")]
        )
        .expect("bracket key"),
        "3"
    );
    assert_eq!(
        apply(
            "dummy",
            "/browse.php?CAT=7",
            &[single(FilterName::QueryString, "cat")]
        )
        .expect("case insensitive"),
        "7"
    );
    assert_eq!(
        apply(
            "dummy",
            "/browse.php?cat=7",
            &[single(FilterName::QueryString, "missing")]
        )
        .expect("missing parameter"),
        ""
    );
    assert_eq!(
        apply(
            "dummy",
            "/browse.php",
            &[single(FilterName::QueryString, "cat")]
        )
        .expect("no query"),
        ""
    );
}

#[test]
fn split_uses_first_separator_character_and_signed_indices() {
    // 0daykiev, filemood, nyaasi and Bittorrentfiles: split arguments.
    let separator = |sep: &str, index: FilterArg| list(FilterName::Split, vec![text(sep), index]);
    assert_eq!(
        apply(
            "0daykiev",
            "Group|Release|MKV",
            &[separator("|", FilterArg::Integer(1))]
        )
        .expect("second"),
        "Release"
    );
    assert_eq!(
        apply(
            "0daykiev",
            "Group|Release|MKV",
            &[separator("|", FilterArg::Integer(0))]
        )
        .expect("first"),
        "Group"
    );
    assert_eq!(
        apply("nyaasi", "a=b=c", &[separator("=", FilterArg::Integer(-1))]).expect("last"),
        "c"
    );
    assert_eq!(
        apply(
            "Bittorrentfiles",
            "abc",
            &[separator("b", FilterArg::Integer(0))]
        )
        .expect("first char of separator"),
        "a"
    );
    assert_eq!(
        apply(
            "aidoruonline",
            "one two three",
            &[separator(" ", FilterArg::Text("1".to_owned()))]
        )
        .expect("text position"),
        "two"
    );
    assert_eq!(
        apply("dummy", "a|b|c", &[separator("|", FilterArg::Integer(-4))])
            .expect_err("out of range"),
        FilterError {
            definition: "dummy".to_owned(),
            filter: "split".to_owned(),
            reason: "position -4 is out of range for 3 parts".to_owned(),
        }
    );
    let empty = apply("dummy", "abc", &[separator("", FilterArg::Integer(0))])
        .expect_err("empty separator");
    assert_eq!(empty.definition, "dummy");
    assert_eq!(empty.filter, "split");
    let bad_position = apply(
        "dummy",
        "abc",
        &[separator("|", FilterArg::Text("last".to_owned()))],
    )
    .expect_err("bad position");
    assert_eq!(bad_position.filter, "split");
    assert!(bad_position.reason.contains("integer"));
}

#[test]
fn replace_filters_use_real_arguments_and_expand_templates() {
    // 0daykiev replaces Russian size units in titles.
    assert_eq!(
        apply(
            "0daykiev",
            "1.5 ТБ",
            &[list(FilterName::Replace, vec![text("ТБ"), text("TB")])]
        )
        .expect("replace"),
        "1.5 TB"
    );
    // kickasstorrents-ws uses an unquoted numeric replacement.
    assert_eq!(
        apply(
            "kickasstorrents-ws",
            "N/A",
            &[list(
                FilterName::Replace,
                vec![text("N/A"), FilterArg::Integer(0)]
            )]
        )
        .expect("integer replacement"),
        "0"
    );

    let expander = MapExpander::new(&[("January {{ .Today.Year }}", "January 2024")]);
    let mut engine = new_engine("animelayer");
    assert_eq!(
        engine
            .apply_filters_with(
                "5 января",
                &[list(
                    FilterName::Replace,
                    vec![text("января"), text("January {{ .Today.Year }}")]
                )],
                &expander
            )
            .expect("templated replacement"),
        "5 January 2024"
    );
    assert_eq!(
        expander.calls.borrow().as_slice(),
        ["January {{ .Today.Year }}"]
    );

    let failing = MapExpander::new(&[]);
    let error = engine
        .apply_filters_with(
            "x",
            &[list(
                FilterName::Replace,
                vec![text("x"), text("{{ .Config.missing }}")],
            )],
            &failing,
        )
        .expect_err("expander error");
    assert_eq!(error.definition, "animelayer");
    assert_eq!(error.filter, "replace");
    assert!(error.reason.contains("template argument failed"));

    let empty_from = apply(
        "dummy",
        "abc",
        &[list(FilterName::Replace, vec![text(""), text("x")])],
    )
    .expect_err("empty search text");
    assert_eq!(empty_from.filter, "replace");
    assert_eq!(empty_from.definition, "dummy");
}

#[test]
fn re_replace_follows_dotnet_replacement_and_lookaround() {
    // 0dayfiles-api and 1337x use these patterns on titles.
    assert_eq!(
        apply(
            "0dayfiles-api",
            "Some.Release.Name",
            &[list(FilterName::ReReplace, vec![text("\\."), text(" ")])]
        )
        .expect("dots"),
        "Some Release Name"
    );
    assert_eq!(
        apply(
            "1337x",
            "Title-Group",
            &[list(
                FilterName::ReReplace,
                vec![text("-([\\w]+(?:[\\[\\]\\(\\)\\w]+)?)$"), text("~$1")]
            )]
        )
        .expect("hyphen"),
        "Title~Group"
    );
    // $1S is group 1 then S, not a group named 1S as fancy-regex reads it.
    assert_eq!(
        apply(
            "1337x",
            "Show.S02E04 05.mkv",
            &[list(
                FilterName::ReReplace,
                vec![
                    text("(?i)([-_. ])S(\\d{1,2})\\s?E\\s?(\\d{1,2})\\s(E?\\s?\\d{1,2})([-_. ])"),
                    text("$1S$2E$3-$4$5"),
                ]
            )]
        )
        .expect("episode range"),
        "Show.S02E04-05.mkv"
    );
    assert_eq!(
        apply(
            "dummy",
            "1-2",
            &[list(
                FilterName::ReReplace,
                vec![text("(\\d+)-(\\d+)"), text("$1S$2E")]
            )]
        )
        .expect("literal suffix"),
        "1S2E"
    );
    assert_eq!(
        apply(
            "dummy",
            "abc xyz",
            &[list(
                FilterName::ReReplace,
                vec![text("(?i)abc"), text("[$0] $$")]
            )]
        )
        .expect("whole match and dollar"),
        "[abc] $ xyz"
    );
    assert_eq!(
        apply(
            "dummy",
            "AB",
            &[list(
                FilterName::ReReplace,
                vec![text("(A)(B)"), text("$2$1")]
            )]
        )
        .expect("swap"),
        "BA"
    );
    // Existing groups that did not participate expand to empty. Missing
    // groups and names stay literal.
    assert_eq!(
        apply(
            "dummy",
            "a",
            &[list(
                FilterName::ReReplace,
                vec![text("(a)|(b)"), text("<$1><$2>")]
            )]
        )
        .expect("unmatched numeric group"),
        "<a><>"
    );
    assert_eq!(
        apply(
            "dummy",
            "a",
            &[list(
                FilterName::ReReplace,
                vec![text("(?P<x>a)|(?P<y>b)"), text("<${x}><${y}>")]
            )]
        )
        .expect("unmatched named group"),
        "<a><>"
    );
    assert_eq!(
        apply(
            "dummy",
            "a",
            &[list(FilterName::ReReplace, vec![text("(a)"), text("$2")])]
        )
        .expect("missing numeric group"),
        "$2"
    );
    assert_eq!(
        apply(
            "dummy",
            "a",
            &[list(
                FilterName::ReReplace,
                vec![text("(a)"), text("${missing}")]
            )]
        )
        .expect("missing named group"),
        "${missing}"
    );
    // .NET treats a leading ] after [ or [^ as a class member.
    assert_eq!(
        apply(
            "dummy",
            "a]b[c",
            &[list(FilterName::ReReplace, vec![text("[]a[b]"), text(".")])]
        )
        .expect("leading bracket class"),
        "....c"
    );
    assert_eq!(
        apply(
            "dummy",
            "a]b[c",
            &[list(
                FilterName::ReReplace,
                vec![text("[^]a[b]"), text(".")]
            )]
        )
        .expect("negated leading bracket class"),
        "a]b[."
    );

    // Lookaround from arabp2p and animetosho-xyz.
    assert_eq!(
        apply(
            "arabp2p",
            "12 34",
            &[list(
                FilterName::ReReplace,
                vec![text("(?<=\\d)\\s+(?=\\d)"), text("")]
            )]
        )
        .expect("lookaround"),
        "1234"
    );
    assert_eq!(
        apply(
            "animetosho-xyz",
            "Anime OVA",
            &[single(
                FilterName::Regexp,
                "(?i)(?<![A-Za-z0-9])(Movies?|OVA|OAV)(?![A-Za-z0-9])"
            )]
        )
        .expect("lookbehind"),
        "OVA"
    );
    assert_eq!(
        apply(
            "animetosho-xyz",
            "XOVA",
            &[single(
                FilterName::Regexp,
                "(?i)(?<![A-Za-z0-9])(Movies?|OVA|OAV)(?![A-Za-z0-9])"
            )]
        )
        .expect("lookbehind rejection"),
        ""
    );

    // .NET property names from 0daykiev and thepiratebay.
    assert_eq!(
        apply(
            "0daykiev",
            "Hello Привет",
            &[list(
                FilterName::ReReplace,
                vec![text("([\\p{IsCyrillic}\\W]+)"), text(".")]
            )]
        )
        .expect("cyrillic property"),
        "Hello."
    );
    assert_eq!(
        apply(
            "thepiratebay",
            "Movie 中文 Title",
            &[list(
                FilterName::ReReplace,
                vec![text("([\\p{IsCJKUnifiedIdeographs}\\W]+)"), text(".")]
            )]
        )
        .expect("cjk property"),
        "Movie.Title"
    );

    // .NET character classes allow a bare '[' and a range starting at a class
    // escape; girotorrent and puntotorrent use both forms.
    assert_eq!(
        apply(
            "girotorrent",
            "A[B]C:D",
            &[list(
                FilterName::ReReplace,
                vec![
                    text("[\\[!\"#$%&'()*+,\\-.\\/:;<=>?@[\\]^_`{|}~]"),
                    text(" "),
                ]
            )]
        )
        .expect("punctuation class"),
        "A B C D"
    );
    assert_eq!(
        apply(
            "puntotorrent",
            "T05",
            &[list(
                FilterName::ReReplace,
                vec![text("(?i)T[\\s-_]?(\\d{1,2})\\b"), text("$1")]
            )]
        )
        .expect("class escape range"),
        "05"
    );

    let expander = MapExpander::new(&[(
        "{{ if .Config.stripcyrillic }}{{ else }}$1$2$3$4{{ end }}",
        "$1$2$3$4",
    )]);
    let mut engine = new_engine("0daykiev");
    assert_eq!(
        engine
            .apply_filters_with(
                "Title (Привет)",
                &[list(
                    FilterName::ReReplace,
                    vec![
                        text("(\\([\\p{IsCyrillic}\\W]+\\))|(^[\\p{IsCyrillic}\\W\\d]+\\/ )|([\\p{IsCyrillic} \\-]+,+)|([\\p{IsCyrillic}]+)"),
                        text("{{ if .Config.stripcyrillic }}{{ else }}$1$2$3$4{{ end }}"),
                    ]
                )],
                &expander
            )
            .expect("templated re_replace"),
        "Title (Привет)"
    );
    let strip = MapExpander::new(&[(
        "{{ if .Config.stripcyrillic }}{{ else }}$1$2$3$4{{ end }}",
        "",
    )]);
    assert_eq!(
        engine
            .apply_filters_with(
                "Title (Привет)",
                &[list(
                    FilterName::ReReplace,
                    vec![
                        text("(\\([\\p{IsCyrillic}\\W]+\\))|(^[\\p{IsCyrillic}\\W\\d]+\\/ )|([\\p{IsCyrillic} \\-]+,+)|([\\p{IsCyrillic}]+)"),
                        text("{{ if .Config.stripcyrillic }}{{ else }}$1$2$3$4{{ end }}"),
                    ]
                )],
                &strip
            )
            .expect("templated strip"),
        "Title "
    );
}

#[test]
fn regexp_takes_capture_one_and_handles_no_match() {
    // 0magnet hashes and bitturk dates.
    assert_eq!(
        apply(
            "0magnet",
            "magnet:?xt=urn:btih:ABCDEF0123456789ABCDEF0123456789ABCDEF01&dn=x",
            &[single(FilterName::Regexp, "([A-F|a-f|0-9]{40})")]
        )
        .expect("hash"),
        "ABCDEF0123456789ABCDEF0123456789ABCDEF01"
    );
    assert_eq!(
        apply(
            "bitturk",
            "Uploaded Yesterday at 23:57 by uploader",
            &[single(FilterName::Regexp, "Uploaded (.+?) by")]
        )
        .expect("date text"),
        "Yesterday at 23:57"
    );
    assert_eq!(
        apply(
            "dummy",
            "nothing here",
            &[single(FilterName::Regexp, "(\\d+)")]
        )
        .expect("no match"),
        ""
    );
    assert_eq!(
        apply("dummy", "an ova", &[single(FilterName::Regexp, "(?i)OVA")])
            .expect("no capture group"),
        ""
    );
    let invalid = apply("bad", "x", &[single(FilterName::Regexp, "(")]).expect_err("bad regex");
    assert_eq!(invalid.definition, "bad");
    assert_eq!(invalid.filter, "regexp");
    assert!(invalid.reason.contains("invalid regular expression"));
}

#[test]
fn costly_regular_expression_stops_at_the_backtrack_limit() {
    let input = format!("{}b", "a".repeat(40));
    let mut engine = new_engine("costly");
    let error = engine
        .apply_filters(
            &input,
            &[list(
                FilterName::ReReplace,
                vec![text("^(a+)+\\1$"), text("")],
            )],
        )
        .expect_err("backtrack limit");
    assert_eq!(error.definition, "costly");
    assert_eq!(error.filter, "re_replace");
    assert!(error.reason.contains("backtrack limit"), "{}", error.reason);

    let error = engine
        .apply_filters(&input, &[single(FilterName::Regexp, "^(a+)+\\1$")])
        .expect_err("regexp backtrack limit");
    assert_eq!(error.filter, "regexp");
    assert!(error.reason.contains("backtrack limit"), "{}", error.reason);
}

#[test]
fn regex_pattern_and_session_limits_are_enforced() {
    let long_pattern = "a".repeat(MAX_REGEX_PATTERN_BYTES + 1);
    let mut engine = new_engine("limits");
    let error = engine
        .apply_filters("a", &[single(FilterName::Regexp, &long_pattern)])
        .expect_err("pattern limit");
    assert_eq!(error.definition, "limits");
    assert_eq!(error.filter, "regexp");
    assert!(error.reason.contains("4096"));

    let mut engine = new_engine("limits");
    for index in 0..MAX_COMPILED_REGEXES {
        let pattern = format!("a{{{index}}}");
        engine
            .apply_filters("aaa", &[single(FilterName::Regexp, &pattern)])
            .expect("pattern within limit");
    }
    let error = engine
        .apply_filters("aaa", &[single(FilterName::Regexp, "a{1,3}")])
        .expect_err("too many regexes");
    assert_eq!(error.filter, "regexp");
    assert!(error.reason.contains("64"));

    let mut engine = new_engine("limits");
    let filter = single(FilterName::Regexp, "(a)");
    for _ in 0..MAX_REGEX_APPLICATIONS {
        assert_eq!(
            engine
                .apply_filters("a", std::slice::from_ref(&filter))
                .expect("within limit"),
            "a"
        );
    }
    let error = engine
        .apply_filters("a", std::slice::from_ref(&filter))
        .expect_err("application limit");
    assert_eq!(error.definition, "limits");
    assert_eq!(error.filter, "regexp");
    assert!(error.reason.contains("10000"));

    engine.reset_response_limits();
    assert_eq!(
        engine
            .apply_filters("a", std::slice::from_ref(&filter))
            .expect("reset"),
        "a"
    );
}

#[test]
fn trim_prepend_append_and_case_filters_match_definitions() {
    assert_eq!(
        apply("dummy", "\t Title \n", &[no_args(FilterName::Trim)]).expect("trim"),
        "Title"
    );
    assert_eq!(
        apply("dummy", "...Title...", &[single(FilterName::Trim, ".")]).expect("trim dots"),
        "Title"
    );
    assert_eq!(
        apply("dummy", "//path//", &[single(FilterName::Trim, "/")]).expect("trim slash"),
        "path"
    );
    let empty_cutset = apply("dummy", "x", &[single(FilterName::Trim, "")]).expect_err("empty");
    assert_eq!(empty_cutset.filter, "trim");

    assert_eq!(
        apply(
            "ilcorsaroblu",
            "abc",
            &[single(
                FilterName::Prepend,
                "https://itorrents.net/torrent/"
            )]
        )
        .expect("prepend"),
        "https://itorrents.net/torrent/abc"
    );
    assert_eq!(
        apply(
            "13city-api",
            "2023-05-10 14:30:00",
            &[single(FilterName::Append, " +08:00")]
        )
        .expect("append"),
        "2023-05-10 14:30:00 +08:00"
    );

    let expander = MapExpander::new(&[
        ("{{ .Today.Year }}.", "2024."),
        (
            "{{ if .Config.addrussiantotitle }} RUS{{ else }}{{ end }}",
            " RUS",
        ),
    ]);
    let mut engine = new_engine("animebybelka");
    assert_eq!(
        engine
            .apply_filters_with(
                "Title",
                &[
                    single(FilterName::Prepend, "{{ .Today.Year }}."),
                    single(
                        FilterName::Append,
                        "{{ if .Config.addrussiantotitle }} RUS{{ else }}{{ end }}"
                    ),
                ],
                &expander
            )
            .expect("templated append and prepend"),
        "2024.Title RUS"
    );
    let plain_expander = MapExpander::new(&[]);
    engine
        .apply_filters_with(
            "Title",
            &[single(FilterName::Append, " +03:00")],
            &plain_expander,
        )
        .expect("plain append");
    assert!(plain_expander.calls.borrow().is_empty());

    assert_eq!(
        apply("filemood", "HDDVD", &[no_args(FilterName::ToLower)]).expect("tolower"),
        "hddvd"
    );
    assert_eq!(
        apply("magico", "hd", &[no_args(FilterName::ToUpper)]).expect("toupper"),
        "HD"
    );

    let too_long = "a".repeat(MAX_FILTER_OUTPUT_BYTES);
    let error =
        apply("dummy", &too_long, &[single(FilterName::Append, "b")]).expect_err("append limit");
    assert_eq!(error.filter, "append");
    assert!(error.reason.contains("65536"));
}

#[test]
fn dateparse_and_timeparse_keep_the_definition_timezone() {
    // Real layouts and values from the pinned definitions. The offset from the
    // page stays on the result instead of moving to the host zone.
    let cases = [
        (
            "yyyy-MM-dd HH:mm:ss zzz",
            "2023-05-10 14:30:00 +08:00",
            "2023-05-10T14:30:00+08:00",
        ),
        (
            "yyyy-MM-dd HH:mm:ss zzz",
            "2023-05-10 14:30:00 +05:30",
            "2023-05-10T14:30:00+05:30",
        ),
        (
            "yyyy-MM-dd HH:mm:ss zzz",
            "2022-08-08 02:07:39 -02:00",
            "2022-08-08T02:07:39-02:00",
        ),
    ];
    for (layout, input, expected) in cases {
        let output =
            apply("dummy", input, &[single(FilterName::DateParse, layout)]).expect("dateparse");
        assert_eq!(output, formatted(expected), "{layout} {input}");
        assert!(output.contains(&expected[19..]));
    }

    let go_cases = [
        (
            "2006-01-02 15:04:05 -07:00",
            "2022-08-08 02:07:39 -02:00",
            "2022-08-08T02:07:39-02:00",
        ),
        (
            "2006-01-02T15:04:05Z07:00",
            "2023-05-10T14:30:00Z",
            "2023-05-10T14:30:00+00:00",
        ),
        (
            "2006-01-02T15:04:05Z07:00",
            "2023-05-10T14:30:00+08:00",
            "2023-05-10T14:30:00+08:00",
        ),
        (
            "2006-01-02 15:04:05",
            "2023-05-10 14:30:00",
            "2023-05-10T14:30:00+00:00",
        ),
        (
            "Mon Jan 2 15:04:05 MST 2006",
            "Wed May 10 14:30:00 UTC 2023",
            "2023-05-10T14:30:00+00:00",
        ),
        (
            "2006-01-02T15:04:05.000Z07:00",
            "2023-05-10T14:30:00.123Z",
            "2023-05-10T14:30:00+00:00",
        ),
        (
            "02 Jan 06 15:04 MST",
            "10 May 23 14:30 UTC",
            "2023-05-10T14:30:00+00:00",
        ),
        (
            "2006-01-02 15:04:05 -07",
            "2023-05-10 14:30:00 +08",
            "2023-05-10T14:30:00+08:00",
        ),
        ("2006.01.02", "2023.05.10", "2023-05-10T00:00:00+00:00"),
        ("02.01.2006", "10.05.2023", "2023-05-10T00:00:00+00:00"),
        (
            "2006-01-02 15:04:05Z",
            "2023-05-10 14:30:00Z",
            "2023-05-10T14:30:00+00:00",
        ),
        (
            "2006-01-02 15:04:05 Z",
            "2023-05-10 14:30:00 Z",
            "2023-05-10T14:30:00+00:00",
        ),
        (
            "2006-01-02 15:04:05 MST",
            "2023-05-10 14:30:00 MDT",
            "2023-05-10T14:30:00-06:00",
        ),
        (
            "2006-01-02 15:04:05 MST",
            "2023-05-10 14:30:00 Z",
            "2023-05-10T14:30:00+00:00",
        ),
    ];
    for (layout, input, expected) in go_cases {
        let output =
            apply("dummy", input, &[single(FilterName::DateParse, layout)]).expect("go layout");
        assert_eq!(output, formatted(expected), "{layout} {input}");
    }

    let layouts = [
        (
            "yyyy-MM-ddHH:mm:ss zzz",
            "2023-05-1014:30:00 +01:00",
            "2023-05-10T14:30:00+01:00",
        ),
        (
            "MM/dd/yyyy HH:mm:ss zzz",
            "05/10/2023 14:30:00 +00:00",
            "2023-05-10T14:30:00+00:00",
        ),
        (
            "ddd, dd MMM yyyy HH:mm:ss zzz",
            "Wed, 10 May 2023 14:30:00 +08:00",
            "2023-05-10T14:30:00+08:00",
        ),
        (
            "dd.MM.yyyy HH:mm:ss zzz",
            "10.05.2023 14:30:00 +02:00",
            "2023-05-10T14:30:00+02:00",
        ),
        ("yyyy-MM-dd", "2023-05-10", "2023-05-10T00:00:00+00:00"),
        (
            "d MMMM HH:mm zzz",
            "5 December 23:30 +03:00",
            "2024-12-05T23:30:00+03:00",
        ),
        ("MM.dd", "05.10", "2024-05-10T00:00:00+00:00"),
        (
            "MMM d yyyy hh:mm tt zzz",
            "Aug 6 2021 07:25 PM +00:00",
            "2021-08-06T19:25:00+00:00",
        ),
        (
            "dd MMM yyyy zzz",
            "06 Aug 2021 +09:00",
            "2021-08-06T00:00:00+09:00",
        ),
    ];
    for (layout, input, expected) in layouts {
        let output =
            apply("dummy", input, &[single(FilterName::DateParse, layout)]).expect("date layout");
        assert_eq!(output, formatted(expected), "{layout} {input}");
    }

    let plus_two = DateTime::parse_from_rfc3339("2024-01-10T12:00:00+02:00").expect("fixed time");
    assert_eq!(
        new_engine("dummy")
            .with_now(plus_two)
            .apply_filters(
                "2023-05-10 14:30:00Z",
                &[single(FilterName::DateParse, "yyyy-MM-dd HH:mm:ssZ")],
            )
            .expect("zulu suffix"),
        formatted("2023-05-10T14:30:00+00:00")
    );
    assert_eq!(
        apply(
            "dummy",
            "2023-05-10 14:30:00 XYZ",
            &[single(FilterName::DateParse, "yyyy-MM-dd HH:mm:ss MST")]
        )
        .expect("unknown timezone"),
        "2023-05-10 14:30:00 XYZ"
    );

    // timeparse from comicat uses the current date with the stated offset.
    let output = new_engine("comicat")
        .apply_filters(
            "14:30 +08:00",
            &[single(FilterName::TimeParse, "HH:mm zzz")],
        )
        .expect("timeparse");
    assert_eq!(output, formatted("2024-01-10T14:30:00+08:00"));

    let output = new_engine("dummy")
        .apply_filters("2:30PM", &[single(FilterName::TimeParse, "3:04PM")])
        .expect("go time layout");
    assert_eq!(output, formatted("2024-01-10T14:30:00+00:00"));

    // append and replace chains used by 13city-api and btdirectory.
    let output = apply(
        "13city-api",
        "2023-05-10 14:30:00",
        &[
            single(FilterName::Append, " +08:00"),
            single(FilterName::DateParse, "yyyy-MM-dd HH:mm:ss zzz"),
        ],
    )
    .expect("append and dateparse");
    assert_eq!(output, formatted("2023-05-10T14:30:00+08:00"));

    let output = apply(
        "btdirectory",
        "2023-05-10 14:30:00 Z",
        &[
            list(FilterName::Replace, vec![text("Z"), text("+01:00")]),
            single(FilterName::DateParse, "yyyy-MM-dd HH:mm:ss zzz"),
        ],
    )
    .expect("replace and dateparse");
    assert_eq!(output, formatted("2023-05-10T14:30:00+01:00"));

    // Unparseable dates stay unchanged, as in Prowlarr.
    assert_eq!(
        apply(
            "dummy",
            "not a date",
            &[single(FilterName::DateParse, "yyyy-MM-dd")]
        )
        .expect("invalid date input"),
        "not a date"
    );

    // A missing offset uses the context offset.
    let plus_two = DateTime::parse_from_rfc3339("2024-01-10T12:00:00+02:00").expect("fixed time");
    let output = new_engine("dummy")
        .with_now(plus_two)
        .apply_filters(
            "2023-05-10 14:30:00",
            &[single(FilterName::DateParse, "yyyy-MM-dd HH:mm:ss")],
        )
        .expect("context offset");
    assert_eq!(output, formatted("2023-05-10T14:30:00+02:00"));
}

#[test]
fn timeago_reltime_and_fuzzytime_follow_prowlarr() {
    let now = fixed_now();
    let expected = |rfc3339: &str| formatted(rfc3339);

    assert_eq!(
        new_engine("comicat")
            .apply_filters("2 days", &[no_args(FilterName::TimeAgo)])
            .expect("2 days"),
        expected("2024-01-08T12:00:00+00:00")
    );
    assert_eq!(
        new_engine("borgzelle")
            .apply_filters("2 hours 57 minutes ago", &[no_args(FilterName::TimeAgo)])
            .expect("hours and minutes"),
        expected("2024-01-10T09:03:00+00:00")
    );
    assert_eq!(
        new_engine("bitbazis")
            .apply_filters("1 year 30 weeks", &[no_args(FilterName::TimeAgo)])
            .expect("years and weeks"),
        format_filter_date(fixed_now() - chrono::Duration::days(365 + 30 * 7))
    );
    assert_eq!(
        new_engine("dummy")
            .apply_filters("now", &[no_args(FilterName::TimeAgo)])
            .expect("now"),
        expected("2024-01-10T12:00:00+00:00")
    );
    assert_eq!(
        new_engine("dummy")
            .apply_filters("3 hours ago", &[no_args(FilterName::RelTime)])
            .expect("reltime"),
        expected("2024-01-10T09:00:00+00:00")
    );
    let error = new_engine("dummy")
        .apply_filters("5 fortnights", &[no_args(FilterName::TimeAgo)])
        .expect_err("unknown unit");
    assert_eq!(error.definition, "dummy");
    assert_eq!(error.filter, "timeago");
    assert!(error.reason.contains("unknown timeago unit"));

    let fuzzy_cases = [
        ("Yesterday 6:00 AM", "2024-01-09T06:00:00+00:00"),
        ("Today at 00:48", "2024-01-10T00:48:00+00:00"),
        ("Friday at 05:11", "2024-01-05T05:11:00+00:00"),
        ("12:25am", "2024-01-10T00:25:00+00:00"),
        ("Aug 6 2021 7:25 PM", "2021-08-06T19:25:00+00:00"),
        ("30-01-2019 15:02", "2019-01-30T15:02:00+00:00"),
        ("12 Jan 2019, 11:26", "2019-01-12T11:26:00+00:00"),
        ("yesterday", "2024-01-09T00:00:00+00:00"),
        ("2022-08-08 02:07:39 -02:00", "2022-08-08T02:07:39-02:00"),
        ("05-10 14:00", "2024-05-10T14:00:00+00:00"),
        ("1 Jan 10:30", "2024-01-01T10:30:00+00:00"),
        ("1672531200", "2023-01-01T00:00:00+00:00"),
        ("now", "2024-01-10T12:00:00+00:00"),
    ];
    for (input, expected_date) in fuzzy_cases {
        let output = new_engine("fuzzy")
            .apply_filters(input, &[no_args(FilterName::FuzzyTime)])
            .expect(input);
        assert_eq!(output, expected(expected_date), "{input}");
    }

    assert_eq!(
        new_engine("bluebird")
            .apply_filters("Yesterday 22:47 +03:00", &[no_args(FilterName::FuzzyTime)])
            .expect("offset in relative date"),
        expected("2024-01-09T22:47:00+03:00")
    );
    assert_eq!(
        new_engine("comicat")
            .apply_filters("12:25am", &[no_args(FilterName::FuzzyTime)])
            .expect("no space am/pm"),
        expected("2024-01-10T00:25:00+00:00")
    );
    let plus_two = DateTime::parse_from_rfc3339("2024-01-10T12:00:00+02:00").expect("fixed time");
    assert_eq!(
        new_engine("dummy")
            .with_now(plus_two)
            .apply_filters("Aug 6 2021 7:25 PM", &[no_args(FilterName::FuzzyTime)])
            .expect("context offset"),
        expected("2021-08-06T19:25:00+02:00")
    );

    let error = new_engine("dummy")
        .apply_filters("not a date", &[no_args(FilterName::FuzzyTime)])
        .expect_err("bad fuzzy date");
    assert_eq!(error.definition, "dummy");
    assert_eq!(error.filter, "fuzzytime");
    assert!(error.reason.contains("cannot parse date"));

    let parsed = parse_unknown_date(&formatted("2023-05-10T14:30:00+08:00"), now).expect("parse");
    assert_eq!(
        format_filter_date(parsed),
        formatted("2023-05-10T14:30:00+08:00")
    );
}

#[test]
fn fuzzytime_rejects_invalid_dates_and_respects_offsets() {
    for input in ["15-05 14:00", "05/10-2023", "05/10-2023 14:00"] {
        let error = new_engine("fuzzy")
            .apply_filters(input, &[no_args(FilterName::FuzzyTime)])
            .expect_err(input);
        assert_eq!(error.filter, "fuzzytime", "{input}");
        assert!(error.reason.contains("cannot parse date"), "{input}");
    }
    assert_eq!(
        new_engine("fuzzy")
            .apply_filters("05/10/2023", &[no_args(FilterName::FuzzyTime)])
            .expect("same separators"),
        formatted("2023-05-10T00:00:00+00:00")
    );

    // The reference year for a date without a year follows the parsed offset.
    let boundary = DateTime::parse_from_rfc3339("2024-12-31T23:30:00+00:00").expect("fixed time");
    assert_eq!(
        new_engine("fuzzy")
            .with_now(boundary)
            .apply_filters("01-01 10:00 +02:00", &[no_args(FilterName::FuzzyTime)])
            .expect("offset reference year"),
        formatted("2025-01-01T10:00:00+02:00")
    );

    // hh tt in relative time parsing.
    assert_eq!(
        new_engine("fuzzy")
            .apply_filters("Today at 01 PM", &[no_args(FilterName::FuzzyTime)])
            .expect("hour with am/pm"),
        formatted("2024-01-10T13:00:00+00:00")
    );

    // Unix timestamps are limited to years 1 through 9999.
    let now = fixed_now();
    assert!(parse_unknown_date("253402300799", now).is_some());
    assert!(parse_unknown_date("253402300800", now).is_none());
    // Prowlarr FromUnknown reads every all-digit value as Unix seconds,
    // including an eight-digit YYYYMMDD value.
    assert_eq!(
        parse_unknown_date("20230510", now),
        DateTime::from_timestamp(20230510, 0).map(|utc| utc.with_timezone(now.offset()))
    );
}

#[test]
fn html_filters_decode_and_encode_like_webutility() {
    assert_eq!(
        apply(
            "hdspace",
            "Some &amp; Title &#039;x&#39; &quot;y&quot; &lt;z&gt;",
            &[no_args(FilterName::HtmlDecode)]
        )
        .expect("decode"),
        "Some & Title 'x' \"y\" <z>"
    );
    // hdspace applies htmldecode twice on purpose.
    assert_eq!(
        apply(
            "hdspace",
            "A &amp;amp; B",
            &[
                no_args(FilterName::HtmlDecode),
                no_args(FilterName::HtmlDecode)
            ]
        )
        .expect("double decode"),
        "A & B"
    );
    assert_eq!(
        apply(
            "dummy",
            "&bogus; &amp &#x27; &#x110000; &euro; &nbsp; &Aacute; &aacute;",
            &[no_args(FilterName::HtmlDecode)]
        )
        .expect("entities"),
        "&bogus; &amp ' &#x110000; € \u{a0} Á á"
    );
    assert_eq!(
        apply(
            "dummy",
            "A & <B> \"c\" 'd' é 😀 Ā",
            &[no_args(FilterName::HtmlEncode)]
        )
        .expect("encode"),
        "A &amp; &lt;B&gt; &quot;c&quot; &#39;d&#39; &#233; &#128512; Ā"
    );
    assert_eq!(
        apply(
            "dummy",
            "&#+65; &#x+41;",
            &[no_args(FilterName::HtmlDecode)]
        )
        .expect("signed numeric entities"),
        "&#+65; &#x+41;"
    );
}

#[test]
fn url_filters_use_the_definition_encoding() {
    // 1337x decodes a percent-encoded title from a torrent href.
    assert_eq!(
        new_engine("1337x")
            .apply_filters(
                "%D0%9F%D1%80%D0%B8%D0%B2%D0%B5%D1%82-Release%2F1+test%ZZ",
                &[no_args(FilterName::UrlDecode)]
            )
            .expect("utf8 urldecode"),
        "Привет-Release/1 test%ZZ"
    );
    // aftershock uses iso-8859-1; nordic bytes decode in that code page.
    assert_eq!(
        new_engine("aftershock")
            .with_encoding("iso-8859-1")
            .apply_filters("%E9+%F1", &[no_args(FilterName::UrlDecode)])
            .expect("latin1 urldecode"),
        "é ñ"
    );
    assert_eq!(
        new_engine("0daykiev")
            .with_encoding("windows-1251")
            .apply_filters("%CF%F0%E8%E2%E5%F2", &[no_args(FilterName::UrlDecode)])
            .expect("windows-1251 urldecode"),
        "Привет"
    );
    let error = new_engine("bad-encoding")
        .with_encoding("no-such-encoding")
        .apply_filters("x", &[no_args(FilterName::UrlDecode)])
        .expect_err("unknown encoding");
    assert_eq!(error.definition, "bad-encoding");
    assert_eq!(error.filter, "urldecode");
    assert!(error.reason.contains("encoding"));

    // milkie urlencodes an API key. The safe set and uppercase hex match
    // WebUtility.UrlEncodeToBytes.
    assert_eq!(
        new_engine("milkie")
            .apply_filters("a/b c+d~'é", &[no_args(FilterName::UrlEncode)])
            .expect("utf8 urlencode"),
        "a%2Fb+c%2Bd%7E%27%C3%A9"
    );
    assert_eq!(
        new_engine("0daykiev")
            .with_encoding("windows-1251")
            .apply_filters("Привет", &[no_args(FilterName::UrlEncode)])
            .expect("windows-1251 urlencode"),
        "%CF%F0%E8%E2%E5%F2"
    );
    assert_eq!(
        new_engine("milkie")
            .apply_filters("A_Z-9.!*()", &[no_args(FilterName::UrlEncode)])
            .expect("safe characters"),
        "A_Z-9.!*()"
    );
    // Characters outside the definition code page become ? like .NET
    // Encoding.GetBytes, not an HTML numeric character reference.
    assert_eq!(
        new_engine("0daykiev")
            .with_encoding("windows-1251")
            .apply_filters("😀", &[no_args(FilterName::UrlDecode)])
            .expect("unmappable urldecode"),
        "?"
    );
    assert_eq!(
        new_engine("0daykiev")
            .with_encoding("windows-1251")
            .apply_filters("😀", &[no_args(FilterName::UrlEncode)])
            .expect("unmappable urlencode"),
        "%3F"
    );
}

#[test]
fn base64_filters_use_url_safe_no_padding() {
    // blueroms (schema v12) decodes a base64url magnet link.
    assert_eq!(
        apply(
            "blueroms",
            "c3ViamVjdHM_X2Q",
            &[no_args(FilterName::Base64Decode)]
        )
        .expect("base64url"),
        "subjects?_d"
    );
    assert_eq!(
        apply(
            "blueroms",
            "c3ViamVjdHM/X2Q=",
            &[no_args(FilterName::Base64Decode)]
        )
        .expect("standard base64"),
        "subjects?_d"
    );
    let magnet = "magnet:?xt=urn:btih:ABCDEF0123456789ABCDEF0123456789ABCDEF01&dn=Test";
    let encoded = apply("dummy", magnet, &[no_args(FilterName::Base64Encode)]).expect("encode");
    assert!(!encoded.contains('='));
    assert!(!encoded.contains('+'));
    assert!(!encoded.contains('/'));
    assert_eq!(
        apply("blueroms", &encoded, &[no_args(FilterName::Base64Decode)]).expect("roundtrip"),
        magnet
    );
    let error =
        apply("bad-base64", "a", &[no_args(FilterName::Base64Decode)]).expect_err("invalid base64");
    assert_eq!(error.definition, "bad-base64");
    assert_eq!(error.filter, "base64decode");
    assert!(error.reason.contains("base64"));
}

#[test]
fn validfilename_diacritics_and_validate_match_definitions() {
    assert_eq!(
        apply(
            "0magnet",
            "Some/Title: With? Bad*Chars<>\"",
            &[no_args(FilterName::ValidFileName)]
        )
        .expect("validfilename"),
        "Some_Title_ With_ Bad_Chars___"
    );
    assert_eq!(
        apply("dummy", "a\u{0007}b", &[no_args(FilterName::ValidFileName)])
            .expect("control character"),
        "a_b"
    );
    assert_eq!(
        apply("dummy", "", &[no_args(FilterName::ValidFileName)]).expect("empty"),
        "_"
    );

    // 0daykiev strips diacritics from keywords.
    assert_eq!(
        apply(
            "0daykiev",
            "ŠĐĆŽ - šđčćž",
            &[single(FilterName::Diacritics, "replace")]
        )
        .expect("diacritics"),
        "SĐCZ - sđccz"
    );
    assert_eq!(
        apply(
            "dummy",
            "Café Ąžuolas",
            &[single(FilterName::Diacritics, "replace")]
        )
        .expect("latin diacritics"),
        "Cafe Azuolas"
    );
    let bad_mode = apply(
        "bad-diacritics",
        "x",
        &[single(FilterName::Diacritics, "strip")],
    )
    .expect_err("bad mode");
    assert_eq!(bad_mode.definition, "bad-diacritics");
    assert_eq!(bad_mode.filter, "diacritics");
    assert!(
        bad_mode
            .reason
            .contains("unsupported diacritics filter argument")
    );

    // cathoderaytube uses validate on category descriptions.
    let genres = "Action, Adventure, Animation, Comedy, Crime, Documentary, Drama, Family, Fantasy, History, Horror, Kids, Music, Mystery, News, Reality, Romance, SciFi, Soap, Talk, Thriller, War, Western";
    assert_eq!(
        apply(
            "cathoderaytube",
            "SciFi, Action, Drama, Action, Unknown",
            &[single(FilterName::Validate, genres)]
        )
        .expect("validate"),
        "action, drama, scifi"
    );
    assert_eq!(
        apply(
            "cathoderaytube",
            "Action/Animation.Thriller;Unknown",
            &[single(FilterName::Validate, genres)]
        )
        .expect("delimiters"),
        "action, animation, thriller"
    );
    assert_eq!(
        apply(
            "carpathians",
            "Dráma, Akció",
            &[single(FilterName::Validate, "Akció, Animáció, Dráma")]
        )
        .expect("accents"),
        "akció, dráma"
    );
}

#[test]
fn jsonjoinarray_reads_arrays_and_reports_bad_input() {
    let data = r#"{"data":{"items":[{"name":"One"},{"name":"Two"}]},"ids":[1,2,3]}"#;
    assert_eq!(
        apply(
            "dummy",
            data,
            &[list(
                FilterName::JsonJoinArray,
                vec![text("data.items[*].name"), text(", ")]
            )]
        )
        .expect("json path"),
        "One, Two"
    );
    assert_eq!(
        apply(
            "dummy",
            data,
            &[list(
                FilterName::JsonJoinArray,
                vec![text("$.ids[*]"), text("|")]
            )]
        )
        .expect("array"),
        "1|2|3"
    );
    assert_eq!(
        apply(
            "dummy",
            data,
            &[list(
                FilterName::JsonJoinArray,
                vec![text("$.ids[1]"), text(",")]
            )]
        )
        .expect("index"),
        "2"
    );
    let missing = apply(
        "dummy",
        data,
        &[list(
            FilterName::JsonJoinArray,
            vec![text("data.missing[*]"), text(",")],
        )],
    )
    .expect_err("missing path");
    assert_eq!(missing.filter, "jsonjoinarray");
    assert!(missing.reason.contains("matched nothing"));
    let invalid = apply(
        "dummy",
        "{",
        &[list(
            FilterName::JsonJoinArray,
            vec![text("$.a"), text(",")],
        )],
    )
    .expect_err("bad json");
    assert_eq!(invalid.filter, "jsonjoinarray");
    assert!(invalid.reason.contains("invalid JSON"));
}

#[test]
fn hexdump_and_strdump_leave_values_unchanged() {
    for filter in [
        no_args(FilterName::HexDump),
        single(FilterName::StrDump, "tag"),
        no_args(FilterName::StrDump),
    ] {
        assert_eq!(
            apply("dummy", "value\r\n", &[filter]).expect("debug filter"),
            "value\r\n"
        );
    }
}

#[test]
fn andmatch_row_filter_requires_query_term_matches() {
    let real_args = Some(FilterArgs::Single(FilterArg::Integer(66)));
    let title = "The Matrix 1999 1080p BluRay";
    assert!(
        row_keep(
            "backups",
            title,
            "",
            Some("Matrix 1999"),
            &[andmatch(real_args.clone())]
        )
        .expect("two matches")
    );
    assert!(
        row_keep(
            "backups",
            title,
            "",
            Some("Matrix 1080p"),
            &[andmatch(None)]
        )
        .expect("two matches no args")
    );
    assert!(
        !row_keep(
            "torrentlt",
            title,
            "",
            Some("Matrix missing"),
            &[andmatch(real_args)]
        )
        .expect("one of two matches")
    );
    assert!(
        row_keep("dummy", title, "", Some("Matrix"), &[andmatch(None)]).expect("one term matches")
    );
    assert!(
        !row_keep("dummy", title, "", Some("Missing"), &[andmatch(None)])
            .expect("one term missing")
    );
    // Prowlarr removes common words; a query of only common words filters all rows.
    assert!(
        !row_keep("dummy", title, "", Some("the of and an"), &[andmatch(None)])
            .expect("only common words")
    );
    assert!(
        row_keep(
            "dummy",
            "Something",
            "the matrix description",
            Some("matrix"),
            &[andmatch(None)]
        )
        .expect("description counts")
    );
    assert!(
        row_keep(
            "dummy",
            "No title match",
            "",
            Some("TITLE"),
            &[andmatch(None)]
        )
        .expect("case-insensitive query")
    );
    // RSS and id searches skip andmatch.
    assert!(row_keep("dummy", "Anything", "", None, &[andmatch(None)]).expect("rss skips"));
    assert!(!row_keep("dummy", title, "", Some(""), &[andmatch(None)]).expect("empty query"));
    assert!(
        row_keep(
            "dummy",
            "Matrix",
            "",
            Some("matrix"),
            &[RowFilter {
                name: RowFilterName::StrDump,
                args: Some(FilterArgs::Single(text("row"))),
            }]
        )
        .expect("strdump keeps")
    );
}

#[test]
fn bad_arguments_name_the_filter_and_definition() {
    let bad_filters: Vec<(&str, Filter)> = vec![
        ("querystring", no_args(FilterName::QueryString)),
        (
            "querystring",
            list(FilterName::QueryString, vec![text("a"), text("b")]),
        ),
        ("dateparse", no_args(FilterName::DateParse)),
        ("dateparse", single(FilterName::DateParse, "")),
        ("timeparse", no_args(FilterName::TimeParse)),
        ("regexp", no_args(FilterName::Regexp)),
        ("re_replace", no_args(FilterName::ReReplace)),
        ("re_replace", list(FilterName::ReReplace, vec![text("a")])),
        (
            "re_replace",
            list(FilterName::ReReplace, vec![text("a"), text("b"), text("c")]),
        ),
        ("split", no_args(FilterName::Split)),
        ("split", list(FilterName::Split, vec![text("|")])),
        (
            "split",
            list(
                FilterName::Split,
                vec![text("|"), FilterArg::Integer(0), text("extra")],
            ),
        ),
        ("replace", no_args(FilterName::Replace)),
        ("replace", list(FilterName::Replace, vec![text("a")])),
        (
            "replace",
            list(FilterName::Replace, vec![text("a"), text("b"), text("c")]),
        ),
        ("trim", list(FilterName::Trim, vec![text("a"), text("b")])),
        ("prepend", no_args(FilterName::Prepend)),
        ("append", no_args(FilterName::Append)),
        ("diacritics", no_args(FilterName::Diacritics)),
        ("diacritics", single(FilterName::Diacritics, "remove")),
        ("jsonjoinarray", no_args(FilterName::JsonJoinArray)),
        (
            "jsonjoinarray",
            list(FilterName::JsonJoinArray, vec![text("$.a")]),
        ),
        (
            "jsonjoinarray",
            list(
                FilterName::JsonJoinArray,
                vec![text("$.a"), text(","), text("extra")],
            ),
        ),
        ("validate", no_args(FilterName::Validate)),
        ("regexp", single(FilterName::Regexp, "(")),
    ];
    for (expected_filter, filter) in bad_filters {
        let error = apply("bad.yml", "value", &[filter]).expect_err(expected_filter);
        assert_eq!(error.definition, "bad.yml", "{expected_filter}");
        assert_eq!(error.filter, expected_filter);
        assert!(!error.reason.is_empty(), "{expected_filter}");
        let text = error.to_string();
        assert!(text.contains("bad.yml"), "{text}");
        assert!(text.contains(expected_filter), "{text}");
    }
}

#[test]
fn filter_chain_limits_are_enforced() {
    let mut filters: Vec<Filter> = (0..MAX_FILTERS_PER_FIELD)
        .map(|_| no_args(FilterName::Trim))
        .collect();
    assert_eq!(
        apply("dummy", " value ", &filters).expect("64 filters"),
        "value"
    );
    filters.push(no_args(FilterName::Trim));
    let error = apply("dummy", " value ", &filters).expect_err("65 filters");
    assert_eq!(error.definition, "dummy");
    assert_eq!(error.filter, "trim");
    assert!(error.reason.contains("64"));

    let error = apply(
        "dummy",
        "a",
        &[list(
            FilterName::ReReplace,
            vec![text("a"), text(&"b".repeat(MAX_FILTER_OUTPUT_BYTES + 1))],
        )],
    )
    .expect_err("re_replace output limit");
    assert_eq!(error.filter, "re_replace");
    assert!(error.reason.contains("65536"));

    let error = apply(
        "dummy",
        &"a".repeat(MAX_FILTER_OUTPUT_BYTES + 1),
        &[single(FilterName::Trim, "z")],
    )
    .expect_err("filter output limit");
    assert_eq!(error.filter, "trim");
    assert!(error.reason.contains("65536"));

    let html_too_long = "😀".repeat(MAX_FILTER_OUTPUT_BYTES / 9 + 1);
    let error = apply("dummy", &html_too_long, &[no_args(FilterName::HtmlEncode)])
        .expect_err("htmlencode output limit");
    assert_eq!(error.filter, "htmlencode");
    assert!(error.reason.contains("65536"));

    let url_too_long = "😀".repeat(MAX_FILTER_OUTPUT_BYTES / 12 + 1);
    let error = apply("dummy", &url_too_long, &[no_args(FilterName::UrlEncode)])
        .expect_err("urlencode output limit");
    assert_eq!(error.filter, "urlencode");
    assert!(error.reason.contains("65536"));

    let upper_too_long = "ß".repeat(MAX_FILTER_OUTPUT_BYTES / 2 + 1);
    let error = apply("dummy", &upper_too_long, &[no_args(FilterName::ToUpper)])
        .expect_err("toupper output limit");
    assert_eq!(error.filter, "toupper");
    assert!(error.reason.contains("65536"));

    let lower_too_long = "İ".repeat(MAX_FILTER_OUTPUT_BYTES / 3 + 1);
    let error = apply("dummy", &lower_too_long, &[no_args(FilterName::ToLower)])
        .expect_err("tolower output limit");
    assert_eq!(error.filter, "tolower");
    assert!(error.reason.contains("65536"));

    let row_filters: Vec<RowFilter> = (0..=MAX_FILTERS_PER_FIELD)
        .map(|_| RowFilter {
            name: RowFilterName::StrDump,
            args: None,
        })
        .collect();
    let error = row_keep("dummy", "t", "", None, &row_filters).expect_err("row filters");
    assert_eq!(error.definition, "dummy");
    assert!(error.reason.contains("64"));
}

#[test]
fn parsed_definition_filters_run_end_to_end() {
    let yaml = r#"id: chain
name: Chain
description: A chain fixture
language: en-US
type: public
encoding: windows-1251
links:
  - https://example.test/
caps:
  categories:
    '1': Movies
  modes:
    search: [q]
search:
  paths:
    - path: search
  rows:
    selector: "table tr"
    filters:
      - name: andmatch
        args: 55
  fields:
    category:
      selector: a.category
    title:
      selector: a.title
      filters:
        - name: urldecode
        - name: replace
          args: ["ТБ", "TB"]
        - name: append
          args: " Rim"
        - name: trim
    size:
      selector: td.size
    seeders:
      selector: td.seeders
    download:
      selector: a.download
      attribute: href
"#;
    let definition = crate::parse_definition("chain.yml", crate::SchemaVersion::V11, yaml)
        .expect("definition parses");
    let field = definition
        .search
        .fields
        .iter()
        .find(|field| field.name.as_str() == "title")
        .expect("title field");
    let mut engine = FilterEngine::new(definition.id.clone())
        .with_encoding(&definition.encoding)
        .with_now(fixed_now());
    let title = engine
        .apply_filters("%CF%F0%E8%E2%E5%F2 1+%D2%C1", &field.selector.filters)
        .expect("field filters");
    assert_eq!(title, "Привет 1 TB Rim");
    assert!(
        engine
            .apply_row_filters(
                RowFilterInput {
                    title: "Привет 1 TB",
                    description: "",
                    query: Some("Привет TB"),
                },
                &definition.search.rows.filters,
            )
            .expect("row filters")
    );
}

#[test]
fn filter_deadline_stops_evaluation() {
    let expired = Instant::now()
        .checked_sub(Duration::from_secs(1))
        .unwrap_or_else(Instant::now);
    let mut engine = new_engine("deadline").with_deadline(expired);
    let error = engine
        .apply_filters("x", &[no_args(FilterName::Trim)])
        .expect_err("expired deadline");
    assert_eq!(error.definition, "deadline");
    assert_eq!(error.filter, "trim");
    assert!(error.reason.contains("deadline"));

    let mut engine = new_engine("deadline").with_timeout(Duration::from_secs(60));
    assert_eq!(
        engine
            .apply_filters(" value ", &[no_args(FilterName::Trim)])
            .expect("within deadline"),
        "value"
    );

    let regex = fancy_regex::Regex::new("a").expect("regex");
    let error = regex_replace::replace_all_bounded(
        &regex,
        "a",
        "b",
        MAX_FILTER_OUTPUT_BYTES,
        Some(expired),
    )
    .expect_err("deadline inside replace");
    assert!(matches!(
        error,
        regex_replace::ReplaceError::DeadlineExceeded
    ));
}
