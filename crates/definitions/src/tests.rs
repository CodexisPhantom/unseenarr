use std::io::Write;

use super::*;

fn minimal() -> String {
    r#"id: test
name: Test
description: A test definition
language: en-US
type: public
encoding: UTF-8
links:
  - https://example.test/
caps:
  categories:
    '1': Movies
  modes:
    search: [q]
settings: []
search:
  paths:
    - path: search
  rows:
    selector: "table tr"
  fields:
    category:
      selector: a.category
    title:
      selector: a.title
    size:
      selector: td.size
    seeders:
      selector: td.seeders
    download:
      selector: a.download
      attribute: href
"#
    .to_owned()
}

fn parse_ok(yaml: &str) -> Definition {
    parse_definition("test.yml", SchemaVersion::V11, yaml).expect("definition should parse")
}

fn parse_err(yaml: &str) -> DefinitionError {
    parse_definition("test.yml", SchemaVersion::V11, yaml).expect_err("definition should fail")
}

fn field_names(definition: &Definition) -> Vec<&str> {
    definition
        .search
        .fields
        .iter()
        .map(|field| field.name.as_str())
        .collect()
}

#[test]
fn minimal_definition_parses_with_defaults() {
    let definition = parse_ok(&minimal());
    assert_eq!(definition.schema_version, SchemaVersion::V11);
    assert_eq!(definition.id, "test");
    assert_eq!(definition.name, "Test");
    assert_eq!(definition.language.as_str(), "en-US");
    assert_eq!(definition.indexer_type, IndexerType::Public);
    assert_eq!(definition.encoding, "UTF-8");
    assert!(!definition.follow_redirect);
    assert!(definition.test_link_torrent);
    assert_eq!(definition.request_delay, None);
    assert_eq!(definition.links, ["https://example.test/"]);
    assert!(definition.legacy_links.is_empty());
    assert!(definition.certificates.is_empty());
    assert!(definition.settings.is_empty());
    assert!(definition.login.is_none());
    assert!(definition.download.is_none());
    let Categories::Map(categories) = &definition.caps.categories else {
        panic!("expected a category map");
    };
    assert_eq!(categories["1"].as_str(), "Movies");
    assert_eq!(definition.caps.modes.search, [SearchParam::Q]);
    assert!(definition.caps.modes.tv_search.is_empty());
    assert!(!definition.caps.allow_raw_search);
    assert!(!definition.caps.allow_tv_search_imdb);
    assert_eq!(definition.search.paths.len(), 1);
    assert_eq!(definition.search.paths[0].path, "search");
    assert!(definition.search.paths[0].inherit_inputs);
    assert_eq!(definition.search.paths[0].query_separator, "&");
    assert_eq!(definition.search.paths[0].categories, Vec::<String>::new());
    assert_eq!(
        field_names(&definition),
        ["category", "title", "size", "seeders", "download"]
    );
}

#[test]
fn full_definition_parses_all_sections() {
    let yaml = r#"id: full
replaces:
  - old
name: Full
description: A full fixture
language: de-DE
type: semi-private
encoding: windows-1251
followredirect: true
testlinktorrent: false
requestDelay: 2.5
links:
  - https://full.test/
legacylinks:
  - https://old.full.test/
certificates:
  - example-cert
caps:
  categories:
    1: Movies/HD
  modes:
    search: [q]
    tv-search: [q, season, ep, imdbid, tvdbid, tmdbid, tvmazeid, traktid, doubanid, year, genre]
    movie-search: [q, imdbid, tmdbid, traktid, doubanid, year, genre]
    music-search: [q, album, artist, label, track, year, genre]
    book-search: [q, title, author, publisher, year, genre]
  allowrawsearch: true
  allowtvsearchimdb: true
settings:
  - name: username
    label: Username
    type: text
    default: user
    defaults: [first, second]
  - name: password
    type: password
  - name: freeleech
    type: checkbox
    default: false
  - name: sort
    type: select
    default: 4
    options:
      4: created
      yes: Yes
  - name: plain_info
    type: info
  - name: category_info
    type: info_category_8000
  - name: cookie_info
    type: info_cookie
  - name: solver_info
    type: info_flaresolverr
  - name: agent_info
    type: info_useragent
login:
  method: form
  cookies:
    - "session=1"
  path: login.php
  submitpath: /login
  form: form#login
  captcha:
    type: image
    selector: img.captcha
    input: captcha
  inputs:
    username: "{{ .Config.username }}"
    password: "{{ .Config.password }}"
    remember: yes
  selectors: true
  selectorinputs:
    token:
      selector: input[name=token]
      attribute: value
  getselectorinputs:
    query:
      selector: input[name=query]
  error:
    - path: /login
      selector: .error
      message:
        selector: .message
        optional: true
        default: none
        case:
          bad: "Sorry"
        remove: .prefix
        text: "{{ .Config.username }}"
        filters:
          - name: trim
  test:
    path: /
    selector: a.logout
  headers:
    X-Login:
      - one
search:
  paths:
    - path: search/{{ .Keywords }}
      method: get
      followredirect: true
      categories:
        - 1
        - Movies/HD
      inputs:
        query: "{{ .Keywords }}"
        page: 1
      inheritinputs: false
      queryseparator: ";"
      response:
        type: json
        noResultsMessage: No results
  allowEmptyInputs: true
  inputs:
    query: "{{ .Keywords }}"
    flag: true
  headers:
    X-Search:
      - value
  keywordsfilters:
    - name: re_replace
      args: ["a", "b"]
  preprocessingfilters:
    - name: replace
      args: ["x", "y"]
  error:
    - selector: .search-error
  rows:
    after: 1
    dateheaders:
      selector: .date
      optional: true
    selector: tr
    attribute: data-row
    optional: true
    multiple: true
    missingAttributeEqualsNoResults: true
    case:
      "*": fallback
    remove: .ads
    text: row
    count:
      selector: .count
    filters:
      - name: andmatch
        args: 66
  fields:
    _internal:
      selector: .internal
      case:
        False: "{{ .False }}"
        True: "{{ .True }}"
    category:
      selector: .category
      filters:
        - name: querystring
          args: cat
    title:
      selector: a.title
      optional: true
      default: Unknown
      case:
        "": none
      filters:
        - name: replace
          args: ["a", 0]
    size:
      selector: td.size
      filters:
        - name: split
          args: [" ", 1]
    seeders:
      text: 1
    download:
      selector: a.download
      attribute: href
download:
  method: post
  selectors:
    - selector: a.download
      attribute: href
      filters:
        - name: regexp
          args: "(.*)"
  before:
    path: before.php
    method: post
    inputs:
      id: "{{ .Result._internal }}"
    queryseparator: "?"
  infohash:
    hash:
      selector: .hash
      filters:
        - name: trim
    title:
      selector: .title
      usebeforeresponse: true
    usebeforeresponse: true
  headers:
    Referer:
      - "{{ .Config.sitelink }}"
"#;
    let definition = parse_ok(yaml);
    assert_eq!(definition.replaces, ["old"]);
    assert_eq!(definition.language.as_str(), "de-DE");
    assert_eq!(definition.indexer_type, IndexerType::SemiPrivate);
    assert_eq!(definition.encoding, "windows-1251");
    assert!(definition.follow_redirect);
    assert!(!definition.test_link_torrent);
    assert_eq!(definition.request_delay, Some(2.5));
    assert_eq!(definition.legacy_links, ["https://old.full.test/"]);
    assert_eq!(definition.certificates, ["example-cert"]);
    let Categories::Map(categories) = &definition.caps.categories else {
        panic!("expected a category map");
    };
    assert_eq!(categories["1"].as_str(), "Movies/HD");
    assert_eq!(definition.caps.modes.search, [SearchParam::Q]);
    assert_eq!(definition.caps.modes.tv_search.len(), 11);
    assert_eq!(definition.caps.modes.movie_search.len(), 7);
    assert_eq!(definition.caps.modes.music_search.len(), 7);
    assert_eq!(definition.caps.modes.book_search.len(), 6);
    assert_eq!(definition.caps.modes.book_search[4], BookSearchParam::Year);
    assert!(definition.caps.allow_raw_search);
    assert!(definition.caps.allow_tv_search_imdb);

    let settings = &definition.settings;
    assert_eq!(settings.len(), 9);
    assert_eq!(settings[0].setting_type, SettingType::Text);
    assert_eq!(settings[0].default.as_deref(), Some("user"));
    assert_eq!(settings[0].defaults, ["first", "second"]);
    assert_eq!(settings[1].setting_type, SettingType::Password);
    assert_eq!(settings[2].default.as_deref(), Some("false"));
    assert_eq!(settings[3].setting_type, SettingType::Select);
    assert_eq!(settings[3].default.as_deref(), Some("4"));
    let option_keys: Vec<&str> = settings[3].options.keys().map(String::as_str).collect();
    assert_eq!(option_keys, ["4", "yes"]);
    assert_eq!(settings[3].options["yes"], "Yes");
    assert_eq!(settings[4].setting_type, SettingType::Info);
    assert_eq!(settings[5].setting_type, SettingType::InfoCategory8000);
    assert_eq!(settings[6].setting_type, SettingType::InfoCookie);
    assert_eq!(settings[7].setting_type, SettingType::InfoFlareSolverr);
    assert_eq!(settings[8].setting_type, SettingType::InfoUserAgent);

    let login = definition.login.as_ref().expect("login block");
    assert_eq!(login.method, LoginMethod::Form);
    assert_eq!(login.cookies, ["session=1"]);
    assert_eq!(login.path.as_deref(), Some("login.php"));
    assert_eq!(login.submit_path.as_deref(), Some("/login"));
    assert_eq!(login.form.as_deref(), Some("form#login"));
    let captcha = login.captcha.as_ref().expect("captcha block");
    assert_eq!(captcha.captcha_type, CaptchaType::Image);
    assert_eq!(captcha.selector, "img.captcha");
    assert_eq!(captcha.input, "captcha");
    assert_eq!(login.inputs["remember"], "yes");
    assert!(login.selectors);
    assert_eq!(
        login.selector_inputs["token"].attribute.as_deref(),
        Some("value")
    );
    assert_eq!(
        login.get_selector_inputs["query"].selector.as_deref(),
        Some("input[name=query]")
    );
    let login_error = &login.error[0];
    assert_eq!(login_error.selector, ".error");
    let message = login_error.message.as_ref().expect("message block");
    assert!(message.optional);
    assert_eq!(message.default.as_deref(), Some("none"));
    assert_eq!(message.case["bad"], "Sorry");
    assert_eq!(message.remove.as_deref(), Some(".prefix"));
    assert_eq!(message.text.as_deref(), Some("{{ .Config.username }}"));
    assert_eq!(message.filters[0].name, FilterName::Trim);
    assert_eq!(
        login.test.as_ref().unwrap().selector.as_deref(),
        Some("a.logout")
    );
    assert_eq!(login.headers["X-Login"], ["one"]);

    let path = &definition.search.paths[0];
    assert_eq!(path.path, "search/{{ .Keywords }}");
    assert_eq!(path.method.as_deref(), Some("get"));
    assert!(path.follow_redirect);
    assert_eq!(path.categories, ["1", "Movies/HD"]);
    assert_eq!(path.inputs["page"], "1");
    assert!(!path.inherit_inputs);
    assert_eq!(path.query_separator, ";");
    let response = path.response.as_ref().expect("response");
    assert_eq!(response.response_type, ResponseType::Json);
    assert_eq!(response.no_results_message.as_deref(), Some("No results"));
    assert!(definition.search.allow_empty_inputs);
    assert_eq!(definition.search.inputs["flag"], "true");
    assert_eq!(definition.search.headers["X-Search"], ["value"]);
    assert_eq!(
        definition.search.keywords_filters[0].name,
        FilterName::ReReplace
    );
    assert_eq!(
        definition.search.keywords_filters[0].args,
        Some(FilterArgs::List(vec![
            FilterArg::Text("a".to_owned()),
            FilterArg::Text("b".to_owned()),
        ]))
    );
    assert_eq!(
        definition.search.preprocessing_filters[0].name,
        FilterName::Replace
    );
    assert_eq!(definition.search.error[0].selector, ".search-error");

    let rows = &definition.search.rows;
    assert_eq!(rows.after, 1);
    assert!(rows.dateheaders.as_ref().unwrap().optional);
    assert_eq!(rows.selector.as_deref(), Some("tr"));
    assert_eq!(rows.attribute.as_deref(), Some("data-row"));
    assert!(rows.optional);
    assert!(rows.multiple);
    assert!(rows.missing_attribute_equals_no_results);
    assert_eq!(rows.case["*"], "fallback");
    assert_eq!(rows.remove.as_deref(), Some(".ads"));
    assert_eq!(rows.text.as_deref(), Some("row"));
    assert_eq!(
        rows.count.as_ref().unwrap().selector.as_deref(),
        Some(".count")
    );
    assert_eq!(rows.filters[0].name, RowFilterName::AndMatch);
    assert_eq!(
        rows.filters[0].args,
        Some(FilterArgs::Single(FilterArg::Integer(66)))
    );

    assert_eq!(
        field_names(&definition),
        [
            "_internal",
            "category",
            "title",
            "size",
            "seeders",
            "download"
        ]
    );
    let internal = &definition.search.fields[0].selector;
    let case_keys: Vec<&str> = internal.case.keys().map(String::as_str).collect();
    assert_eq!(case_keys, ["False", "True"]);
    assert_eq!(internal.case["False"], "{{ .False }}");
    let title = &definition.search.fields[2].selector;
    assert!(title.optional);
    assert_eq!(title.default.as_deref(), Some("Unknown"));
    assert_eq!(title.case[""], "none");
    assert_eq!(
        title.filters[0].args,
        Some(FilterArgs::List(vec![
            FilterArg::Text("a".to_owned()),
            FilterArg::Integer(0),
        ]))
    );
    assert_eq!(
        definition.search.fields[3].selector.filters[0].args,
        Some(FilterArgs::List(vec![
            FilterArg::Text(" ".to_owned()),
            FilterArg::Integer(1),
        ]))
    );
    assert_eq!(
        definition.search.fields[4].selector.text.as_deref(),
        Some("1")
    );

    let download = definition.download.as_ref().expect("download block");
    assert_eq!(download.method.as_deref(), Some("post"));
    assert_eq!(download.selectors.len(), 1);
    assert_eq!(download.selectors[0].filters[0].name, FilterName::Regexp);
    let before = download.before.as_ref().expect("before block");
    assert_eq!(before.path.as_deref(), Some("before.php"));
    assert_eq!(before.method.as_deref(), Some("post"));
    assert_eq!(before.inputs["id"], "{{ .Result._internal }}");
    assert_eq!(before.query_separator, "?");
    let infohash = download.infohash.as_ref().expect("infohash block");
    assert!(infohash.use_before_response);
    assert_eq!(
        infohash.hash.as_ref().unwrap().filters[0].name,
        FilterName::Trim
    );
    assert!(infohash.title.as_ref().unwrap().use_before_response);
    assert_eq!(download.headers["Referer"], ["{{ .Config.sitelink }}"]);
}

#[test]
fn field_order_is_kept() {
    let yaml = minimal().replace(
        "  fields:\n    category:\n      selector: a.category\n    title:\n      selector: a.title\n    size:\n      selector: td.size\n    seeders:\n      selector: td.seeders\n    download:\n      selector: a.download\n      attribute: href",
        "  fields:\n    title:\n      selector: a.title\n    title_original:\n      selector: a.original\n    category:\n      selector: a.category\n    size:\n      selector: td.size\n    seeders:\n      selector: td.seeders\n    download:\n      selector: a.download\n      attribute: href",
    );
    let definition = parse_ok(&yaml);
    assert_eq!(
        field_names(&definition),
        [
            "title",
            "title_original",
            "category",
            "size",
            "seeders",
            "download"
        ]
    );
    assert_eq!(
        definition.search.fields[1].name.base_name(),
        "title_original"
    );
    assert_eq!(
        definition.search.fields[1]
            .name
            .modifiers()
            .collect::<Vec<_>>(),
        Vec::<&str>::new()
    );

    let repeated = minimal().replace(
        "    title:\n      selector: a.title",
        "    title:\n      selector: a.title\n    title_platform:\n      selector: a.platform\n    title_platform:\n      selector: a.platform2",
    );
    let definition = parse_ok(&repeated);
    assert_eq!(
        field_names(&definition),
        [
            "category",
            "title",
            "title_platform",
            "title_platform",
            "size",
            "seeders",
            "download"
        ]
    );
}

#[test]
fn yaml_anchors_and_aliases_are_rejected_before_expansion() {
    let mut repeated = format!("x: &a {}\nrefs:\n", "a".repeat(128 * 1024));
    for _ in 0..26_000 {
        repeated.push_str("- *a\n");
    }
    assert!(repeated.len() <= MAX_DEFINITION_BYTES);
    let error = parse_definition("repeated.yml", SchemaVersion::V11, &repeated).unwrap_err();
    assert_eq!(error.file, "repeated.yml");
    assert!(error.reason.contains("anchor"), "{}", error.reason);

    let nested = r#"
a: &a [x, x]
b: &b [*a, *a]
c: &c [*b, *b]
"#;
    let error = parse_definition("nested.yml", SchemaVersion::V11, nested).unwrap_err();
    assert_eq!(error.file, "nested.yml");
    assert!(error.reason.contains("anchor"), "{}", error.reason);
    assert!(error.reason.contains("line"));

    let alias = "refs: [*a, *a]\n";
    let error = parse_definition("alias.yml", SchemaVersion::V11, alias).unwrap_err();
    assert_eq!(error.file, "alias.yml");
    assert!(error.reason.contains("alias"), "{}", error.reason);
}

#[test]
fn yaml_anchors_after_libyaml_line_breaks_are_rejected() {
    for line_break in ["\r", "\u{85}", "\u{2028}", "\u{2029}"] {
        let yaml = minimal().replacen("id: test", &format!("# comment{line_break}id: &a test"), 1);
        let error = parse_definition("break.yml", SchemaVersion::V11, &yaml).unwrap_err();
        assert_eq!(error.file, "break.yml");
        assert!(
            error.reason.starts_with("YAML anchors are not supported"),
            "{line_break:?}: {}",
            error.reason
        );
        assert!(
            error.reason.contains("on line 2"),
            "{line_break:?}: {}",
            error.reason
        );
    }
}

#[test]
fn yaml_anchors_in_crlf_files_are_rejected() {
    let anchored = minimal()
        .replacen("id: test", "id: &a test", 1)
        .replace('\n', "\r\n");
    let error = parse_definition("crlf.yml", SchemaVersion::V11, &anchored).unwrap_err();
    assert_eq!(error.file, "crlf.yml");
    assert!(
        error.reason.starts_with("YAML anchors are not supported"),
        "{}",
        error.reason
    );
    assert!(error.reason.contains("on line 1"), "{}", error.reason);

    let valid = minimal().replace('\n', "\r\n");
    assert_eq!(parse_ok(&valid).id, "test");
}

#[test]
fn yaml_libyaml_line_breaks_parse_without_anchors() {
    for line_break in ["\r", "\u{85}", "\u{2028}", "\u{2029}"] {
        let yaml = minimal().replace('\n', line_break);
        assert_eq!(parse_ok(&yaml).id, "test", "{line_break:?}");
    }
}

#[test]
fn yaml_line_break_anchor_bomb_is_rejected_before_expansion() {
    let mut repeated = format!("# comment\rx: &a {}\rrefs:\r", "a".repeat(128 * 1024));
    for _ in 0..26_000 {
        repeated.push_str("- *a\r");
    }
    repeated.push('\n');
    assert!(repeated.len() <= MAX_DEFINITION_BYTES);
    let error = parse_definition("bomb.yml", SchemaVersion::V11, &repeated).unwrap_err();
    assert_eq!(error.file, "bomb.yml");
    assert!(
        error.reason.starts_with("YAML anchors are not supported"),
        "{}",
        error.reason
    );
    assert!(error.reason.contains("on line 2"), "{}", error.reason);
}

#[test]
fn yaml_anchors_are_rejected_at_every_node_position() {
    let cases = [
        (
            "flow sequence node",
            minimal().replace("search: [q]", "search: &a [q]"),
        ),
        (
            "flow sequence entry",
            minimal().replace("search: [q]", "search: [&a q]"),
        ),
        (
            "flow mapping node",
            minimal().replace(
                "  categories:\n    '1': Movies",
                "  categories: &a {'1': Movies}",
            ),
        ),
        (
            "flow mapping entry",
            minimal().replace("'1': Movies", "'1': &a Movies"),
        ),
        (
            "after a tag",
            minimal().replace("id: test", "id: !!str &a test"),
        ),
        (
            "before a tag",
            minimal().replace("id: test", "id: &a !!str test"),
        ),
        ("on a key", minimal().replace("id: test", "&a id: test")),
        (
            "flow mapping key",
            minimal().replace(
                "  categories:\n    '1': Movies",
                "  categories: {&a '1': Movies}",
            ),
        ),
        (
            "on a block scalar",
            minimal().replace(
                "description: A test definition",
                "description: &a |-\n  A test definition",
            ),
        ),
        (
            "after a document marker",
            format!("---\n{}", minimal().replace("id: test", "id: &a test")),
        ),
        ("after a tab", minimal().replace("id: test", "id:\t&a test")),
    ];
    for (name, yaml) in cases {
        let error = parse_definition("anchors.yml", SchemaVersion::V11, &yaml).unwrap_err();
        assert_eq!(error.file, "anchors.yml", "{name}");
        assert!(
            error.reason.starts_with("YAML anchors are not supported"),
            "{name}: {}",
            error.reason
        );
        assert!(error.reason.contains("on line"), "{name}: {}", error.reason);
    }
}

#[test]
fn yaml_anchors_and_aliases_in_later_documents_are_rejected() {
    let anchored = format!("{}---\nid: &a second\n", minimal());
    let error = parse_definition("second.yml", SchemaVersion::V11, &anchored).unwrap_err();
    assert_eq!(error.file, "second.yml");
    assert!(
        error.reason.starts_with("YAML anchors are not supported"),
        "{}",
        error.reason
    );
    assert!(error.reason.contains("on line"), "{}", error.reason);

    let aliased = format!("{}---\nrefs: [*a]\n", minimal());
    let error = parse_definition("second.yml", SchemaVersion::V11, &aliased).unwrap_err();
    assert_eq!(error.file, "second.yml");
    assert!(
        error.reason.starts_with("YAML aliases are not supported"),
        "{}",
        error.reason
    );
    assert!(error.reason.contains("on line"), "{}", error.reason);
}

#[test]
fn yaml_syntax_errors_fail_closed_with_a_line_number() {
    let error = parse_definition("broken.yml", SchemaVersion::V11, "id: [unclosed").unwrap_err();
    assert_eq!(error.file, "broken.yml");
    assert!(error.reason.contains("invalid YAML"), "{}", error.reason);
    assert!(error.reason.contains("on line"), "{}", error.reason);
}

#[test]
fn ampersands_and_stars_in_scalars_are_allowed() {
    let yaml = minimal()
        .replacen(
            "id: test",
            "# & not-an-anchor * not-an-alias\nid: 'test & *'",
            1,
        )
        .replace("name: Test", "name: Test & *")
        .replace(
            "description: A test definition",
            "description: |-\n  A & B\n  * not an alias\n  &a is text",
        )
        .replace("encoding: UTF-8", "encoding: \"UTF-8 & *\"")
        .replace("selector: a.title", "selector: a[href*=\"x\"]");
    let definition = parse_ok(&yaml);
    assert_eq!(definition.id, "test & *");
    assert_eq!(definition.name, "Test & *");
    assert_eq!(definition.encoding, "UTF-8 & *");
    assert!(definition.description.contains("A & B"));
    assert!(definition.description.contains("* not an alias"));
    assert!(definition.description.contains("&a is text"));
}

#[test]
fn duplicate_map_keys_are_rejected() {
    let categories = minimal().replace(
        "  categories:\n    '1': Movies",
        "  categories:\n    '1': Movies\n    '1': Movies/HD",
    );
    let error = parse_err(&categories);
    assert_eq!(error.path, "caps.categories");
    assert!(
        error.reason.contains("duplicate key `1`"),
        "{}",
        error.reason
    );

    let case = minimal().replace(
        "      selector: a.title",
        "      selector: a.title\n      case:\n        a: one\n        a: two",
    );
    let error = parse_err(&case);
    assert_eq!(error.path, "search.fields.title.case");
    assert!(
        error.reason.contains("duplicate key `a`"),
        "{}",
        error.reason
    );

    let inputs = minimal().replace(
        "  rows:",
        "  inputs:\n    query: one\n    query: two\n  rows:",
    );
    let error = parse_err(&inputs);
    assert_eq!(error.path, "search.inputs");
    assert!(
        error.reason.contains("duplicate key `query`"),
        "{}",
        error.reason
    );

    let login = minimal().replace(
        "settings: []",
        "settings: []\nlogin:\n  inputs:\n    user: one\n    user: two",
    );
    let error = parse_err(&login);
    assert_eq!(error.path, "login.inputs");
    assert!(
        error.reason.contains("duplicate key `user`"),
        "{}",
        error.reason
    );
}

#[test]
fn field_names_require_a_suffix_after_underscore() {
    for name in ["_", "title_"] {
        let yaml = minimal().replace(
            "    download:",
            &format!("    {name}:\n      selector: .x\n    download:"),
        );
        let error = parse_err(&yaml);
        assert!(error.path.starts_with("search.fields"), "{}", error.path);
        assert!(
            error
                .reason
                .contains(&format!("unsupported field `{name}`")),
            "{}",
            error.reason
        );
    }
}

#[test]
fn duplicate_required_fields_are_rejected() {
    for (field, selector) in [
        ("category", "a.category"),
        ("title", "a.title"),
        ("size", "td.size"),
        ("seeders", "td.seeders"),
    ] {
        let duplicate = minimal().replace(
            &format!("    {field}:\n      selector: {selector}"),
            &format!(
                "    {field}:\n      selector: {selector}\n    {field}:\n      selector: .other"
            ),
        );
        let error = parse_err(&duplicate);
        assert_eq!(error.path, "search.fields");
        assert!(
            error.reason.contains(&format!("duplicate `{field}`")),
            "{}",
            error.reason
        );
    }
    let duplicate_categorydesc = minimal().replace(
        "    category:\n      selector: a.category",
        "    categorydesc:\n      selector: a.category\n    categorydesc:\n      selector: .other",
    );
    let error = parse_err(&duplicate_categorydesc);
    assert_eq!(error.path, "search.fields");
    assert!(
        error.reason.contains("duplicate `categorydesc`"),
        "{}",
        error.reason
    );
}

#[test]
fn v11_filter_error_path_identifies_repeated_field_occurrence() {
    let yaml = minimal().replace(
        "    title:\n      selector: a.title",
        "    title:\n      selector: a.title\n    title_platform:\n      selector: .first\n    title_platform:\n      selector: .second\n      filters:\n        - name: base64encode",
    );
    let error = parse_definition("v11.yml", SchemaVersion::V11, &yaml).unwrap_err();
    assert_eq!(
        error.path,
        "search.fields.title_platform[1].filters[0].name"
    );
    assert!(error.reason.contains("base64encode"));
}

#[test]
fn raw_scalar_keys_and_values_are_preserved() {
    let yaml = minimal()
        .replace(
            "  categories:\n    '1': Movies",
            "  categories:\n    1: Movies",
        )
        .replace(
            "settings: []",
            "settings:\n  - name: sort\n    type: select\n    default: no\n    options:\n      7: seeders\n      yes: Yes\n      no: No",
        )
        .replace(
            "    download:\n      selector: a.download\n      attribute: href",
            "    _flag:\n      selector: .flag\n      case:\n        False: \"{{ .False }}\"\n        True: \"{{ .True }}\"\n    _number:\n      selector: .number\n      case:\n        0: 1\n        1: 2\n    download:\n      selector: a.download\n      attribute: href",
        );
    let definition = parse_ok(&yaml);
    let Categories::Map(categories) = &definition.caps.categories else {
        panic!("expected a category map");
    };
    assert_eq!(
        categories.keys().map(String::as_str).collect::<Vec<_>>(),
        ["1"]
    );
    assert_eq!(definition.settings[0].default.as_deref(), Some("no"));
    assert_eq!(
        definition.settings[0]
            .options
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["7", "yes", "no"]
    );
    assert_eq!(definition.settings[0].options["yes"], "Yes");
    assert_eq!(definition.settings[0].options["no"], "No");
    let flag = &definition.search.fields[4].selector;
    assert_eq!(
        flag.case.keys().map(String::as_str).collect::<Vec<_>>(),
        ["False", "True"]
    );
    assert_eq!(flag.case["True"], "{{ .True }}");
    let number = &definition.search.fields[5].selector;
    assert_eq!(
        number.case.keys().map(String::as_str).collect::<Vec<_>>(),
        ["0", "1"]
    );
    assert_eq!(number.case["0"], "1");
    assert_eq!(number.case["1"], "2");
}

#[test]
fn v12_filters_are_rejected_for_schema_v11() {
    for name in ["base64decode", "base64encode"] {
        let yaml = format!(
            "{}download:\n  selectors:\n    - selector: a.dl\n      filters:\n        - name: {name}\n",
            minimal()
        );
        let parsed = parse_definition("v12.yml", SchemaVersion::V12, &yaml).unwrap();
        assert_eq!(parsed.schema_version, SchemaVersion::V12);
        let error = parse_definition("v11.yml", SchemaVersion::V11, &yaml).unwrap_err();
        assert_eq!(error.file, "v11.yml");
        assert_eq!(error.path, "download.selectors[0].filters[0].name");
        assert!(error.reason.contains(name));
        assert!(error.reason.contains("version 11"));
    }

    let search_error = minimal().replace(
        "  rows:",
        "  error:\n    - selector: .error\n      message:\n        selector: .message\n        filters:\n          - name: base64encode\n  rows:",
    );
    let error = parse_definition("v11.yml", SchemaVersion::V11, &search_error).unwrap_err();
    assert_eq!(error.path, "search.error[0].message.filters[0].name");
    assert!(error.reason.contains("base64encode"));
}

#[test]
fn unknown_filters_are_named_with_their_path() {
    let keywords = minimal().replace("  rows:", "  keywordsfilters:\n    - name: nope\n  rows:");
    let error = parse_err(&keywords);
    assert_eq!(error.file, "test.yml");
    assert_eq!(error.path, "search.keywordsfilters[0].name");
    assert!(error.reason.contains("unknown filter `nope`"));

    let field = minimal().replace(
        "    title:\n      selector: a.title",
        "    title:\n      selector: a.title\n      filters:\n        - name: nope",
    );
    let error = parse_err(&field);
    assert_eq!(error.path, "search.fields.title.filters[0].name");
    assert!(error.reason.contains("unknown filter `nope`"));

    let row = minimal().replace(
        "    selector: \"table tr\"",
        "    selector: \"table tr\"\n    filters:\n      - name: nope",
    );
    let error = parse_err(&row);
    assert_eq!(error.path, "search.rows.filters[0].name");
    assert!(error.reason.contains("unknown row filter `nope`"));
}

#[test]
fn unknown_login_method_setting_type_and_enums_are_named() {
    let login = minimal().replace("settings: []", "settings: []\nlogin:\n  method: telepathy");
    let error = parse_err(&login);
    assert_eq!(error.path, "login.method");
    assert!(error.reason.contains("unknown login method `telepathy`"));

    let setting = minimal().replace(
        "settings: []",
        "settings:\n  - name: colour\n    type: color",
    );
    let error = parse_err(&setting);
    assert_eq!(error.path, "settings[0].type");
    assert!(error.reason.contains("unknown setting type `color`"));

    let indexer_type = minimal().replace("type: public", "type: secret");
    let error = parse_err(&indexer_type);
    assert_eq!(error.path, "type");
    assert!(error.reason.contains("unknown indexer type `secret`"));

    let language = minimal().replace("language: en-US", "language: xx-YY");
    let error = parse_err(&language);
    assert_eq!(error.path, "language");
    assert!(error.reason.contains("unknown language `xx-YY`"));

    let category = minimal().replace("'1': Movies", "1: Films");
    let error = parse_err(&category);
    assert!(error.path.starts_with("caps.categories"));
    assert!(error.reason.contains("unknown category `Films`"));

    let mode = minimal().replace("search: [q]", "search: [q, album]");
    let error = parse_err(&mode);
    assert_eq!(error.path, "caps.modes.search[1]");
    assert!(error.reason.contains("album"));

    let response = minimal().replace(
        "    - path: search",
        "    - path: search\n      response:\n        type: html",
    );
    let error = parse_err(&response);
    assert_eq!(error.path, "search.paths[0].response.type");
    assert!(error.reason.contains("unknown response type `html`"));

    let captcha = minimal().replace(
        "settings: []",
        "settings: []\nlogin:\n  method: form\n  captcha:\n    type: audio\n    selector: img\n    input: answer",
    );
    let error = parse_err(&captcha);
    assert_eq!(error.path, "login.captcha.type");
    assert!(error.reason.contains("unknown captcha type `audio`"));
}

#[test]
fn unsupported_keys_are_reported() {
    let root = format!("{}ratio: 1\n", minimal());
    let error = parse_err(&root);
    assert_eq!(error.path, "ratio");
    assert!(error.reason.contains("ratio"));

    let nested = minimal().replace("search:\n  paths:", "search:\n  mystery: true\n  paths:");
    let error = parse_err(&nested);
    assert_eq!(error.path, "search.mystery");
    assert!(error.reason.contains("mystery"));

    let field = minimal().replace(
        "    download:\n      selector: a.download\n      attribute: href",
        "    bogus:\n      selector: a.bogus\n    download:\n      selector: a.download\n      attribute: href",
    );
    let error = parse_err(&field);
    assert!(error.path.contains("bogus"));
    assert!(error.reason.contains("bogus"));
}

#[test]
fn schema_conditions_are_enforced() {
    let no_categories = minimal().replace("  categories:\n    '1': Movies\n", "");
    let error = parse_err(&no_categories);
    assert_eq!(error.path, "caps");
    assert!(error.reason.contains("categories"));
    assert!(error.reason.contains("categorymappings"));

    let both_categories = minimal().replace(
        "  categories:\n    '1': Movies",
        "  categories:\n    '1': Movies\n  categorymappings:\n    - id: 1\n      cat: Movies",
    );
    let error = parse_err(&both_categories);
    assert_eq!(error.path, "caps");
    assert!(error.reason.contains("not both"));

    let no_paths = minimal().replace("  paths:\n    - path: search\n", "");
    let error = parse_err(&no_paths);
    assert_eq!(error.path, "search");
    assert!(error.reason.contains("path"));

    let both_paths = minimal().replace(
        "  paths:\n    - path: search",
        "  path: search\n  paths:\n    - path: search",
    );
    let error = parse_err(&both_paths);
    assert_eq!(error.path, "search");
    assert!(error.reason.contains("not both"));

    let single_path = minimal().replace("  paths:\n    - path: search", "  path: search");
    let definition = parse_ok(&single_path);
    assert_eq!(definition.search.paths.len(), 1);
    assert_eq!(definition.search.paths[0].path, "search");
    assert!(definition.search.paths[0].inherit_inputs);
    assert_eq!(definition.search.paths[0].query_separator, "&");

    let before_both = format!(
        "{}download:\n  before:\n    path: a\n    pathselector:\n      selector: .x\n",
        minimal()
    );
    let error = parse_err(&before_both);
    assert_eq!(error.path, "download.before");
    assert!(error.reason.contains("not both"));

    let before_none = format!("{}download:\n  before:\n    method: get\n", minimal());
    let error = parse_err(&before_none);
    assert_eq!(error.path, "download.before");
    assert!(error.reason.contains("pathselector"));

    let default_without_optional = minimal().replace(
        "      selector: a.title",
        "      selector: a.title\n      default: fallback",
    );
    let error = parse_err(&default_without_optional);
    assert_eq!(error.path, "search.fields.title");
    assert!(error.reason.contains("optional"));

    let default_with_optional = minimal().replace(
        "      selector: a.title",
        "      selector: a.title\n      optional: true\n      default: fallback",
    );
    assert_eq!(
        parse_ok(&default_with_optional).search.fields[1]
            .selector
            .default
            .as_deref(),
        Some("fallback")
    );

    let missing_title = minimal().replace("    title:\n      selector: a.title\n", "");
    let error = parse_err(&missing_title);
    assert_eq!(error.path, "search.fields");
    assert!(error.reason.contains("title"));

    let both_categories = minimal().replace(
        "    category:\n      selector: a.category",
        "    category:\n      selector: a.category\n    categorydesc:\n      selector: a.catdesc",
    );
    let error = parse_err(&both_categories);
    assert_eq!(error.path, "search.fields");
    assert!(error.reason.contains("categorydesc"));

    let missing_link = minimal().replace(
        "    download:\n      selector: a.download\n      attribute: href\n",
        "",
    );
    let error = parse_err(&missing_link);
    assert_eq!(error.path, "search.fields");
    assert!(error.reason.contains("infohash"));
}

#[test]
fn request_delay_is_validated() {
    let delay = minimal().replace("links:", "requestDelay: 2.5\nlinks:");
    assert_eq!(parse_ok(&delay).request_delay, Some(2.5));
    let delay = minimal().replace("links:", "requestDelay: 3\nlinks:");
    assert_eq!(parse_ok(&delay).request_delay, Some(3.0));
    for invalid in ["-1", ".nan", ".inf"] {
        let yaml = minimal().replace("links:", &format!("requestDelay: {invalid}\nlinks:"));
        let error = parse_err(&yaml);
        assert_eq!(error.path, "requestDelay");
        assert!(error.reason.contains("requestDelay"));
    }
    let text = minimal().replace("links:", "requestDelay: fast\nlinks:");
    let error = parse_err(&text);
    assert_eq!(error.path, "requestDelay");
    assert!(error.reason.contains("invalid type"));
}

#[test]
fn malformed_large_and_invalid_inputs_return_errors() {
    let error = parse_definition("broken.yml", SchemaVersion::V11, "id: [unclosed").unwrap_err();
    assert_eq!(error.file, "broken.yml");
    assert!(!error.reason.is_empty());

    let root_list = parse_definition("list.yml", SchemaVersion::V11, "- one\n- two\n").unwrap_err();
    assert_eq!(root_list.file, "list.yml");
    assert!(root_list.reason.contains("invalid type"));

    let duplicate = format!("{}id: again\n", minimal());
    let duplicate_error =
        parse_definition("duplicate.yml", SchemaVersion::V11, &duplicate).unwrap_err();
    assert_eq!(duplicate_error.file, "duplicate.yml");
    assert!(duplicate_error.reason.contains("id"));

    let missing_field = minimal().replace("description: A test definition\n", "");
    let missing_error =
        parse_definition("missing.yml", SchemaVersion::V11, &missing_field).unwrap_err();
    assert_eq!(missing_error.file, "missing.yml");
    assert_eq!(missing_error.path, "description");
    assert!(missing_error.reason.contains("missing field `description`"));

    let deep = format!("root: {}1{}", "[".repeat(200), "]".repeat(200));
    let deep_error = parse_definition("deep.yml", SchemaVersion::V11, &deep).unwrap_err();
    assert_eq!(deep_error.file, "deep.yml");
    assert!(!deep_error.reason.is_empty());

    let multiple = format!("{}---\nid: second\n", minimal());
    let multiple_error = parse_definition("multi.yml", SchemaVersion::V11, &multiple).unwrap_err();
    assert_eq!(multiple_error.file, "multi.yml");
    assert!(!multiple_error.reason.is_empty());

    let invalid_utf8 =
        parse_definition_bytes("utf8.yml", SchemaVersion::V11, &[0xff, 0xfe]).unwrap_err();
    assert_eq!(invalid_utf8.file, "utf8.yml");
    assert!(invalid_utf8.reason.contains("UTF-8"));

    let large = vec![b'#'; MAX_DEFINITION_BYTES + 1];
    let large_error = parse_definition_bytes("large.yml", SchemaVersion::V11, &large).unwrap_err();
    assert_eq!(large_error.file, "large.yml");
    assert!(large_error.path.is_empty());
    assert!(large_error.reason.contains("limit"));

    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(&large).unwrap();
    let file_name = file
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let large_file_error = parse_definition_file(file.path(), SchemaVersion::V11).unwrap_err();
    assert_eq!(large_file_error.file, file_name);
    assert!(large_file_error.reason.contains("limit"));

    let mut valid = tempfile::NamedTempFile::new().unwrap();
    valid.write_all(minimal().as_bytes()).unwrap();
    let parsed = parse_definition_file(valid.path(), SchemaVersion::V11).unwrap();
    assert_eq!(parsed.id, "test");

    let missing_path = std::path::Path::new("definitely-missing-definition.yml");
    let missing = parse_definition_file(missing_path, SchemaVersion::V11).unwrap_err();
    assert_eq!(missing.file, "definitely-missing-definition.yml");
    assert!(missing.reason.contains("cannot open"));
}

#[test]
fn utf8_bom_is_accepted() {
    let bom_text = format!("\u{feff}{}", minimal());
    assert_eq!(parse_ok(&bom_text).id, "test");
    let mut bytes = vec![0xEF, 0xBB, 0xBF];
    bytes.extend_from_slice(minimal().as_bytes());
    let parsed = parse_definition_bytes("bom.yml", SchemaVersion::V11, &bytes).unwrap();
    assert_eq!(parsed.id, "test");
}

#[test]
fn login_without_method_defaults_to_form() {
    let yaml = minimal().replace(
        "settings: []",
        "settings: []\nlogin:\n  path: login.php\n  selectorinputs:\n    token:\n      selector: input[name=token]",
    );
    let definition = parse_ok(&yaml);
    assert_eq!(definition.login.as_ref().unwrap().method, LoginMethod::Form);
}

#[test]
fn all_schema_names_are_accepted() {
    for method in ["form", "post", "cookie", "get", "oneurl"] {
        let yaml = minimal().replace(
            "settings: []",
            &format!("settings: []\nlogin:\n  method: {method}"),
        );
        assert_eq!(parse_ok(&yaml).login.unwrap().method.as_str(), method);
    }

    for setting_type in [
        "info",
        "text",
        "password",
        "checkbox",
        "select",
        "info_category_8000",
        "info_cookie",
        "info_flaresolverr",
        "info_useragent",
    ] {
        let yaml = minimal().replace(
            "settings: []",
            &format!("settings:\n  - name: field\n    type: {setting_type}"),
        );
        assert_eq!(
            parse_ok(&yaml).settings[0].setting_type.as_str(),
            setting_type
        );
    }

    for indexer_type in ["public", "semi-private", "private"] {
        let yaml = minimal().replace("type: public", &format!("type: {indexer_type}"));
        assert_eq!(parse_ok(&yaml).indexer_type.as_str(), indexer_type);
    }

    for captcha_type in ["image", "text"] {
        let yaml = minimal().replace(
            "settings: []",
            &format!("settings: []\nlogin:\n  method: form\n  captcha:\n    type: {captcha_type}\n    selector: img\n    input: answer"),
        );
        assert_eq!(
            parse_ok(&yaml)
                .login
                .unwrap()
                .captcha
                .unwrap()
                .captcha_type
                .as_str(),
            captcha_type
        );
    }

    for response_type in ["json", "xml"] {
        let yaml = minimal().replace(
            "    - path: search",
            &format!("    - path: search\n      response:\n        type: {response_type}"),
        );
        assert_eq!(
            parse_ok(&yaml).search.paths[0]
                .response
                .as_ref()
                .unwrap()
                .response_type
                .as_str(),
            response_type
        );
    }

    for row_filter in ["andmatch", "strdump"] {
        let yaml = minimal().replace(
            "    selector: \"table tr\"",
            &format!("    selector: \"table tr\"\n    filters:\n      - name: {row_filter}\n        args: test"),
        );
        assert_eq!(
            parse_ok(&yaml).search.rows.filters[0].name.as_str(),
            row_filter
        );
    }

    let filters = [
        "querystring",
        "timeparse",
        "dateparse",
        "regexp",
        "re_replace",
        "split",
        "replace",
        "trim",
        "prepend",
        "append",
        "tolower",
        "toupper",
        "base64decode",
        "base64encode",
        "urldecode",
        "urlencode",
        "htmldecode",
        "htmlencode",
        "timeago",
        "reltime",
        "fuzzytime",
        "validfilename",
        "diacritics",
        "jsonjoinarray",
        "hexdump",
        "strdump",
        "validate",
    ];
    for name in filters {
        let yaml = format!(
            "{}download:\n  selectors:\n    - selector: .x\n      filters:\n        - name: {name}\n",
            minimal()
        );
        let parsed = parse_definition("filter.yml", SchemaVersion::V12, &yaml).unwrap();
        assert_eq!(
            parsed.download.unwrap().selectors[0].filters[0]
                .name
                .as_str(),
            name
        );
    }
}

#[test]
fn filter_argument_shapes_are_checked() {
    let list = format!(
        "{}download:\n  selectors:\n    - selector: .x\n      filters:\n        - name: append\n          args: [\"a\", 2, 1.5, true]\n",
        minimal()
    );
    let parsed = parse_ok(&list);
    assert_eq!(
        parsed.download.unwrap().selectors[0].filters[0].args,
        Some(FilterArgs::List(vec![
            FilterArg::Text("a".to_owned()),
            FilterArg::Integer(2),
            FilterArg::Number(1.5),
            FilterArg::Bool(true),
        ]))
    );

    for args in ["1.5", "true", "null", "[1, [2]]"] {
        let yaml = format!(
            "{}download:\n  selectors:\n    - selector: .x\n      filters:\n        - name: append\n          args: {args}\n",
            minimal()
        );
        let error = parse_err(&yaml);
        assert!(!error.reason.is_empty());
    }
}

#[test]
fn schema_version_numbers_and_errors() {
    assert_eq!(SchemaVersion::from_number(11), Ok(SchemaVersion::V11));
    assert_eq!(SchemaVersion::from_number(12), Ok(SchemaVersion::V12));
    assert_eq!(SchemaVersion::V11.number(), 11);
    assert_eq!(SchemaVersion::V12.number(), 12);
    assert_eq!(u32::from(SchemaVersion::V11), 11);
    assert_eq!(SchemaVersion::try_from(12), Ok(SchemaVersion::V12));
    let unsupported = SchemaVersion::from_number(10).unwrap_err();
    assert_eq!(unsupported.version, 10);
    assert!(unsupported.to_string().contains("10"));
    assert!(unsupported.to_string().contains("11"));
    assert!(unsupported.to_string().contains("12"));
    let error = SchemaVersion::from_number(13).unwrap_err();
    assert_eq!(error.version, 13);
}

#[test]
fn errors_include_file_path_and_reason() {
    let yaml = minimal().replace("  rows:", "  keywordsfilters:\n    - name: nope\n  rows:");
    let error = parse_err(&yaml);
    assert_eq!(error.file, "test.yml");
    assert_eq!(error.path, "search.keywordsfilters[0].name");
    let text = error.to_string();
    assert!(text.contains("test.yml"));
    assert!(text.contains("search.keywordsfilters[0].name"));
    assert!(text.contains("unknown filter `nope`"));

    let large = vec![b'#'; MAX_DEFINITION_BYTES + 1];
    let error = parse_definition_bytes("large.yml", SchemaVersion::V11, &large).unwrap_err();
    assert_eq!(
        error.to_string(),
        "large.yml: definition file exceeds the 262144 byte limit"
    );
}

#[test]
fn static_fields_read_text_and_case_fallbacks_only() {
    let yaml = minimal().replace(
        "    download:\n      selector: a.download\n      attribute: href",
        "    download:\n      selector: a.download\n      attribute: href\n    minimumratio:\n      text: 1.0\n    minimumseedtime:\n      case:\n        img[title=\"H&R\"]: 259200\n        \"*\": 86400\n    imdb:\n      selector: td.imdb",
    );
    let definition = parse_ok(&yaml);
    assert_eq!(definition.static_field("minimumratio"), Some("1.0"));
    assert_eq!(definition.static_field("minimumseedtime"), Some("86400"));
    assert_eq!(definition.static_field("imdb"), None);
    assert_eq!(definition.static_field("missing"), None);
}

#[test]
fn a_static_field_prefers_an_exact_name_over_a_prefixed_one() {
    let yaml = minimal().replace(
        "    download:\n      selector: a.download\n      attribute: href",
        "    download:\n      selector: a.download\n      attribute: href\n    minimumratio_freeleech:\n      text: 0\n    minimumratio:\n      text: 1.0",
    );
    let definition = parse_ok(&yaml);
    assert_eq!(definition.static_field("minimumratio"), Some("1.0"));
    assert_eq!(definition.static_field("minimumratio_freeleech"), Some("0"));
}

#[test]
fn setting_fields_classify_secrets_required_and_value_rules() {
    let yaml = minimal().replace(
        "settings: []",
        r#"settings:
  - name: username
    type: text
  - name: password
    type: password
  - name: apikey
    type: text
    default: none
  - name: freeleech
    type: checkbox
    default: "false"
  - name: sort
    type: select
    options:
      created: Created
      seeded: Seeders
  - name: hint
    type: info"#,
    );
    let definition = parse_ok(&yaml);
    let fields: Vec<_> = definition
        .settings
        .iter()
        .map(|f| (f.name.as_str(), f))
        .collect();
    assert!(fields[0].1.is_input());
    assert!(fields[0].1.is_required());
    assert!(!fields[0].1.is_secret());
    assert!(fields[1].1.is_required());
    assert!(fields[1].1.is_secret());
    assert!(!fields[2].1.is_required());
    assert!(fields[2].1.is_secret());
    assert!(!fields[3].1.is_required());
    assert!(!fields[3].1.is_secret());
    assert!(!fields[4].1.is_required());
    assert!(!fields[5].1.is_input());
    assert!(!fields[5].1.is_secret());
    assert!(fields[0].1.validate_value("anything").is_ok());
    assert!(fields[3].1.validate_value("true").is_ok());
    assert!(fields[3].1.validate_value("false").is_ok());
    assert!(fields[3].1.validate_value("maybe").is_err());
    assert!(fields[4].1.validate_value("created").is_ok());
    assert!(fields[4].1.validate_value("seeded").is_ok());
    assert!(fields[4].1.validate_value("nope").is_err());
    assert!(fields[5].1.validate_value("x").is_err());
}
