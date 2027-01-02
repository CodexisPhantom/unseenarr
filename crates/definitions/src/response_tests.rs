use std::time::Duration;

use chrono::{DateTime, FixedOffset};
use unseenarr_core::http::MAX_RESPONSE_BYTES;

use super::*;

const HTML_PAGE: &[u8] = include_bytes!("../../../fixtures/definition_pages/html_tracker.html");
const HTML_MISSING_FIELD: &[u8] =
    include_bytes!("../../../fixtures/definition_pages/html_missing_field.html");
const HTML_AFTER: &[u8] = include_bytes!("../../../fixtures/definition_pages/html_after.html");
const HTML_DATEHEADERS: &[u8] =
    include_bytes!("../../../fixtures/definition_pages/html_dateheaders.html");
const JSON_PAGE: &[u8] = include_bytes!("../../../fixtures/definition_pages/json_tracker.json");
const XML_PAGE: &[u8] = include_bytes!("../../../fixtures/definition_pages/xml_tracker.xml");
const WINDOWS_1251_PAGE: &[u8] =
    include_bytes!("../../../fixtures/definition_pages/windows_1251.html");

fn parse_definition(yaml: &str) -> Definition {
    crate::parse_definition("fixture.yml", SchemaVersion::V11, yaml)
        .expect("fixture definition should parse")
}

fn context() -> TemplateContext {
    let mut context = TemplateContext::new();
    context.set_config("sitelink", "https://tracker.test/");
    context.keywords = "example".to_owned();
    context.set_query("Keywords", "example");
    context
}

fn read_html(definition: &Definition, page: &[u8]) -> ReadResponse {
    ResponseReader::new(definition, &context())
        .read(PageFormat::Html, page)
        .expect("HTML page should parse")
}

fn read_json(definition: &Definition, page: &[u8]) -> ReadResponse {
    ResponseReader::new(definition, &context())
        .read(PageFormat::Json, page)
        .expect("JSON page should parse")
}

fn read_xml(definition: &Definition, page: &[u8]) -> ReadResponse {
    ResponseReader::new(definition, &context())
        .read(PageFormat::Xml, page)
        .expect("XML page should parse")
}

fn html_definition() -> Definition {
    parse_definition(
        r#"id: htmlfixture
name: HTML Fixture
description: HTML tracker fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    '14': Movies
  modes:
    search: [q]
search:
  path: search
  rows:
    selector: table.results > tbody > tr.row:has(a[href^="details.php?id="]):not(.ad)
  fields:
    _id:
      selector: a[href^="details.php?id="]
      attribute: href
      filters:
        - name: querystring
          args: id
    category:
      selector: td.cat a[href^="browse.php?cat="]
      attribute: href
      filters:
        - name: querystring
          args: cat
    title:
      selector: td:nth-child(2) a[href^="details.php?id="]
      remove: span.tag
    title_optional:
      selector: a.missing
      optional: true
      default: "{{ .Result.title }} (default)"
    _note:
      text: "{{ if eq .Result.category \"14\" }}movie{{ else }}tv{{ end }}"
    size:
      selector: td:nth-child(3):nth-last-child(5)
      filters:
        - name: split
          args: [" ", 0]
    seeders:
      selector: td.seeders a
      filters:
        - name: regexp
          args: "(\\d+)"
    leechers:
      selector: td.leechers
    download:
      text: "download.php?id={{ .Result._id }}"
    details:
      selector: td.name a[href^="details.php?id="]
      attribute: href
    date:
      selector: span.time
      attribute: data-time
      filters:
        - name: append
          args: " +00:00"
        - name: dateparse
          args: "yyyy-MM-dd HH:mm:ss zzz"
    uploadvolumefactor:
      case:
        a.free: "0"
        "*": "1"
    description:
      selector: td.cat
      filters:
        - name: append
          args: " ({{ .Result.category }})"
    imdbid:
      selector: a.imdb
    genre:
      selector: a.genre
"#,
    )
}

#[test]
fn html_tracker_page_gives_expected_releases() {
    let definition = html_definition();
    // The fixture definition used a JSON path only to keep the model small;
    // callers pass the HTML format directly.
    let response = read_html(&definition, HTML_PAGE);
    assert_eq!(response.rows.len(), 2);
    assert_eq!(response.skipped_count(), 0);
    assert_eq!(response.dropped_rows, 0);
    let first = &response.rows[0];
    assert_eq!(first.get("_id"), Some("101"));
    assert_eq!(first.get("category"), Some("14"));
    assert_eq!(first.get("title"), Some("Example Release 1080p"));
    assert_eq!(
        first.get("title_optional"),
        Some("Example Release 1080p (default)")
    );
    assert_eq!(first.get("_note"), Some("movie"));
    assert_eq!(first.get("size"), Some("1.5"));
    assert_eq!(first.get("seeders"), Some("12"));
    assert_eq!(first.get("leechers"), Some("3"));
    assert_eq!(first.get("download"), Some("download.php?id=101"));
    assert_eq!(first.get("details"), Some("details.php?id=101"));
    assert_eq!(first.get("date"), Some("Fri, 02 Jan 2026 03:04:05 +00:00"));
    assert_eq!(first.get("uploadvolumefactor"), Some("0"));
    assert_eq!(first.get("description"), Some("Movies (14)"));
    assert!(!first.fields.contains_key("imdbid"));
    assert!(!first.fields.contains_key("genre"));
    let second = &response.rows[1];
    assert_eq!(second.get("_id"), Some("202"));
    assert_eq!(second.get("category"), Some("20"));
    assert_eq!(second.get("title"), Some("Another Show 720p"));
    assert_eq!(
        second.get("title_optional"),
        Some("Another Show 720p (default)")
    );
    assert_eq!(second.get("_note"), Some("tv"));
    assert_eq!(second.get("size"), Some("700"));
    assert_eq!(second.get("seeders"), Some("5"));
    assert_eq!(second.get("uploadvolumefactor"), Some("1"));
    assert_eq!(second.get("description"), Some("TV (20)"));
}

#[test]
fn json_tracker_page_gives_expected_releases() {
    let definition = parse_definition(
        r#"id: jsonfixture
name: JSON Fixture
description: JSON tracker fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    '44': Movies/HD
  modes:
    search: [q]
search:
  path: search
  rows:
    selector: data.movies
    attribute: torrents
    multiple: true
    missingAttributeEqualsNoResults: true
    count:
      selector: movie_count
  fields:
    category:
      selector: quality
      case:
        "1080p": "44"
        "720p": "45"
        "*": "45"
    year:
      selector: ..year
    title_default:
      selector: ..title
      filters:
        - name: append
          args: " ({{ .Result.year }})"
    title:
      selector: ..title_long
      optional: true
      default: "{{ .Result.title_default }}"
      filters:
        - name: replace
          args: [":", ""]
    files:
      selector: files[0].name
      optional: true
    _genres:
      selector: meta.genres
    _poster:
      selector: meta.poster:has(:contains(https))
      optional: true
    _ref:
      selector: ref_id:contains(tt)
      optional: true
    _free:
      selector: is_free
      case:
        "True": free
        "*": normal
    details:
      selector: ..url
    download:
      selector: url
    infohash:
      selector: hash
    date:
      selector: date_uploaded_unix
    size:
      selector: size_bytes
    seeders:
      selector: seeds
    leechers:
      selector: peers
"#,
    );
    let response = read_json(&definition, JSON_PAGE);
    assert_eq!(response.total_count, Some(2));
    assert_eq!(response.rows.len(), 2);
    assert_eq!(response.skipped_count(), 0);
    let first = &response.rows[0];
    assert_eq!(first.get("category"), Some("44"));
    assert_eq!(first.get("year"), Some("2026"));
    assert_eq!(first.get("title_default"), Some("Movie One (2026)"));
    assert_eq!(first.get("title"), Some("Movie One (2026)"));
    assert_eq!(first.get("files"), Some("movie.one.1080p.mkv"));
    assert_eq!(first.get("_genres"), Some("Action,Sci-Fi"));
    assert_eq!(first.get("_poster"), Some("https://img.test/1.jpg"));
    assert_eq!(first.get("_ref"), Some("tt1234567"));
    assert_eq!(first.get("_free"), Some("free"));
    assert_eq!(first.get("details"), Some("https://tracker.test/movie/1"));
    assert_eq!(first.get("download"), Some("https://tracker.test/dl/1"));
    assert_eq!(first.get("infohash"), Some("ABC123"));
    assert_eq!(first.get("date"), Some("1767323045"));
    assert_eq!(first.get("size"), Some("1500000000"));
    assert_eq!(first.get("seeders"), Some("10"));
    assert_eq!(first.get("leechers"), Some("2"));
    let second = &response.rows[1];
    assert_eq!(second.get("category"), Some("45"));
    assert_eq!(second.get("title"), Some("Movie Two Extended"));
    assert_eq!(second.get("_genres"), Some("Comedy"));
    assert!(!second.fields.contains_key("_poster"));
    assert!(!second.fields.contains_key("_ref"));
    assert_eq!(second.get("_free"), Some("normal"));
    assert_eq!(second.get("files"), Some("movie.two.720p.mkv"));
}

#[test]
fn xml_tracker_page_gives_expected_releases() {
    let definition = parse_definition(
        r#"id: xmlfixture
name: XML Fixture
description: XML tracker fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    '2000': Movies
  modes:
    search: [q]
search:
  paths:
    - path: api
      response:
        type: xml
  rows:
    selector: rss > channel > item
  fields:
    category_parent:
      selector: "[name=category]"
      attribute: value
    category_sub:
      selector: "[name=category]:nth-of-type(2):not([value^=\"100\"]):not([value=\"5070\"])"
      attribute: value
      optional: true
    category:
      text: "{{ if .Result.category_sub }}{{ .Result.category_sub }}{{ else }}{{ .Result.category_parent }}{{ end }}"
    category|append:
      selector: "[name=category][value=\"5070\"]"
      attribute: value
      optional: true
    title:
      selector: title
    details:
      selector: comments
    download:
      selector: enclosure
      attribute: url
    infohash:
      selector: "[name=infohash]"
      attribute: value
    size:
      selector: "[name=size]"
      attribute: value
    seeders:
      selector: "[name=seeders]"
      attribute: value
    leechers:
      selector: "[name=peers]"
      attribute: value
    date:
      selector: pubDate
    _promo:
      selector: "free_button:contains(Only Upload)"
      optional: true
"#,
    );
    let response = read_xml(&definition, XML_PAGE);
    assert_eq!(response.rows.len(), 2);
    let first = &response.rows[0];
    assert_eq!(first.get("category_parent"), Some("2000"));
    assert_eq!(first.get("category_sub"), Some("2040"));
    assert_eq!(first.get("category"), Some("2040"));
    assert!(!first.fields.contains_key("category|append"));
    assert_eq!(first.get("title"), Some("XML Release One"));
    assert_eq!(
        first.get("details"),
        Some("https://tracker.test/comments/1")
    );
    assert_eq!(
        first.get("download"),
        Some("https://tracker.test/download/1.torrent")
    );
    assert_eq!(first.get("infohash"), Some("ABC123"));
    assert_eq!(first.get("size"), Some("1500000000"));
    assert_eq!(first.get("seeders"), Some("25"));
    assert_eq!(first.get("leechers"), Some("7"));
    assert_eq!(first.get("date"), Some("Fri, 02 Jan 2026 03:04:05 +0000"));
    assert_eq!(first.get("_promo"), Some("Only Upload"));
    let second = &response.rows[1];
    assert_eq!(second.get("category_parent"), Some("2000"));
    assert!(!second.fields.contains_key("category_sub"));
    assert_eq!(second.get("category"), Some("2000"));
    assert_eq!(second.get("category|append"), Some("5070"));
    assert!(!second.fields.contains_key("_promo"));
}

#[test]
fn windows_1251_page_gives_cyrillic_titles() {
    let definition = parse_definition(
        r#"id: cyrillicfixture
name: Cyrillic Fixture
description: windows-1251 tracker fixture
language: ru-RU
type: public
encoding: windows-1251
links:
  - https://tracker.test/
caps:
  categories:
    '1': Movies
  modes:
    search: [q]
search:
  path: search
  rows:
    selector: tr.row
  fields:
    category:
      selector: td.cat a
      attribute: href
      filters:
        - name: querystring
          args: cat
    title:
      selector: td.name a
    size:
      selector: td.size
    seeders:
      selector: td.seeders
    download:
      selector: td.name a
      attribute: href
"#,
    );
    let response = read_html(&definition, WINDOWS_1251_PAGE);
    assert_eq!(response.rows.len(), 2);
    assert_eq!(response.rows[0].get("title"), Some("Привет Мир 1080p"));
    assert_eq!(response.rows[0].get("size"), Some("1 ГБ"));
    assert_eq!(response.rows[1].get("title"), Some("Второй Релиз"));
}

#[test]
fn missing_required_field_skips_and_counts_the_row() {
    let definition = parse_definition(
        r#"id: skipfixture
name: Skip Fixture
description: Missing field fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    '14': Movies
  modes:
    search: [q]
search:
  path: search
  rows:
    selector: tr.row
  fields:
    category:
      selector: td.cat a
      attribute: href
      filters:
        - name: querystring
          args: cat
    title:
      selector: td.name a
    size:
      selector: td.size
    seeders:
      selector: td.seeders
    download:
      selector: td.name a
      attribute: href
"#,
    );
    let response = read_html(&definition, HTML_MISSING_FIELD);
    assert_eq!(response.rows.len(), 2);
    assert_eq!(response.skipped_count(), 1);
    let skipped = &response.skipped_rows[0];
    assert_eq!(skipped.row_index, 1);
    assert_eq!(skipped.field.as_deref(), Some("title"));
    assert_eq!(response.rows[0].get("title"), Some("Good Release"));
    assert_eq!(response.rows[1].get("title"), Some("Other Release"));
}

#[test]
fn rows_after_merges_following_rows() {
    let definition = parse_definition(
        r#"id: afterfixture
name: After Fixture
description: Row after fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    '14': Movies
  modes:
    search: [q]
search:
  path: search
  rows:
    selector: "tr.main, tr.detail"
    after: 1
  fields:
    category:
      text: "14"
    title:
      selector: td.name a
    size:
      selector: td.size
    seeders:
      selector: td.seeders
    download:
      selector: td.name a
      attribute: href
"#,
    );
    let response = read_html(&definition, HTML_AFTER);
    assert_eq!(response.rows.len(), 2);
    assert_eq!(response.rows[0].get("title"), Some("Release One"));
    assert_eq!(response.rows[0].get("size"), Some("1.5 GB"));
    assert_eq!(response.rows[0].get("seeders"), Some("9"));
    assert_eq!(response.rows[1].get("title"), Some("Release Two"));
    assert_eq!(response.rows[1].get("size"), Some("2.5 GB"));
    assert_eq!(response.rows[1].get("seeders"), Some("8"));
}

#[test]
fn dateheaders_fill_the_missing_date() {
    let definition = parse_definition(
        r#"id: dateheadersfixture
name: Dateheaders Fixture
description: Date headers fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    '14': Movies
  modes:
    search: [q]
search:
  path: search
  rows:
    selector: tr.result
    dateheaders:
      selector: td.header
      filters:
        - name: replace
          args: ["Added ", ""]
  fields:
    category:
      selector: td.cat a
      attribute: href
      filters:
        - name: querystring
          args: cat
    title:
      selector: td.name a
    size:
      selector: td.size
    seeders:
      selector: td.seeders
    download:
      selector: td.name a
      attribute: href
"#,
    );
    let response = read_html(&definition, HTML_DATEHEADERS);
    assert_eq!(response.rows.len(), 2);
    assert_eq!(response.rows[0].get("date"), Some("2026-01-02"));
    assert_eq!(response.rows[1].get("date"), Some("2026-01-03"));
}

#[test]
fn missing_dateheader_with_optional_false_skips_the_row() {
    let definition = parse_definition(
        r#"id: missingdatefixture
name: Missing Date Fixture
description: Date header missing fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    '14': Movies
  modes:
    search: [q]
search:
  path: search
  rows:
    selector: tr.row
    dateheaders:
      selector: td.header
  fields:
    category:
      selector: td.cat a
      attribute: href
      filters:
        - name: querystring
          args: cat
    title:
      selector: td.name a
    size:
      selector: td.size
    seeders:
      selector: td.seeders
    download:
      selector: td.name a
      attribute: href
"#,
    );
    let page = r#"<html><body><table><tbody><tr class="row">
      <td class="cat"><a href="browse.php?cat=14">Movies</a></td>
      <td class="name"><a href="details.php?id=1">Release</a></td>
      <td class="size">1 GB</td><td class="seeders">2</td>
    </tr></tbody></table></body></html>"#;
    let response = read_html(&definition, page.as_bytes());
    assert!(response.rows.is_empty());
    assert_eq!(response.skipped_count(), 1);
    assert_eq!(response.skipped_rows[0].field.as_deref(), Some("date"));
}

#[test]
fn root_and_attribute_not_equal_selectors_work() {
    let definition = parse_definition(
        r#"id: rootfixture
name: Root Fixture
description: Root and not-equal selector fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    '14': Movies
  modes:
    search: [q]
search:
  path: search
  rows:
    selector: "tr.row[id!=\"skip\"]"
  fields:
    category:
      text: "14"
    title:
      selector: td.name
      filters:
        - name: replace
          args: ["Release ", ""]
    _global:
      selector: ":root a.global"
      attribute: href
    size:
      text: "1"
    seeders:
      text: "1"
    download:
      selector: a.download
      attribute: href
"#,
    );
    let page = r#"<html><body>
      <a class="global" href="global.php">Global</a>
      <table><tbody>
        <tr class="row" id="keep">
          <td class="name">Release One</td>
          <td><a class="download" href="dl/1">Download</a></td>
        </tr>
        <tr class="row" id="skip">
          <td class="name">Release Two</td>
          <td><a class="download" href="dl/2">Download</a></td>
        </tr>
      </tbody></table>
    </body></html>"#;
    let response = read_html(&definition, page.as_bytes());
    assert_eq!(response.rows.len(), 1);
    assert_eq!(response.rows[0].get("title"), Some("One"));
    assert_eq!(response.rows[0].get("_global"), Some("global.php"));
}

#[test]
fn css_contains_escape_matches_non_breaking_space() {
    let definition = parse_definition(
        r#"id: nbspfixture
name: NBSP Fixture
description: NBSP selector fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    '14': Movies
  modes:
    search: [q]
search:
  path: search
  rows:
    selector: tr.row
  fields:
    category:
      text: "14"
    title:
      selector: td.name
    size:
      selector: "td:contains(\\00a0GB)"
    seeders:
      selector: td.seeders
    download:
      text: "download"
"#,
    );
    let page = "<html><body><table><tbody><tr class=\"row\">\
        <td class=\"name\">Release</td><td>12\u{a0}GB</td><td class=\"seeders\">2</td>\
        </tr></tbody></table></body></html>";
    let response = read_html(&definition, page.as_bytes());
    assert_eq!(response.rows.len(), 1);
    assert_eq!(response.rows[0].get("size"), Some("12\u{a0}GB"));
}

#[test]
fn json_row_filters_has_and_contains_work() {
    let definition = parse_definition(
        r#"id: jsonrulesfixture
name: JSON Rules Fixture
description: JSON row selectors fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    '1': Movies
  modes:
    search: [q]
search:
  path: search
  rows:
    selector: "results:not(promotion.down_multiplier:contains(1))"
  fields:
    category:
      text: "1"
    title:
      selector: name
    size:
      selector: size
    seeders:
      selector: seeders
    download:
      selector: url
"#,
    );
    let page = r#"{"results":[
      {"name":"Alpha","size":1,"seeders":1,"url":"u1","promotion":{"down_multiplier":1}},
      {"name":"Beta","size":2,"seeders":2,"url":"u2","promotion":{"down_multiplier":0.5}}
    ]}"#;
    let response = read_json(&definition, page.as_bytes());
    assert_eq!(response.rows.len(), 1);
    assert_eq!(response.rows[0].get("title"), Some("Beta"));
}

#[test]
fn json_root_array_rows_selector_with_has_and_config_works() {
    let definition = parse_definition(
        r#"id: rootarrayfixture
name: Root Array Fixture
description: JSON root array fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    '1': Movies
  modes:
    search: [q]
search:
  path: search
  rows:
    selector: "${{ if .Config.uploader }}:has(username:contains({{ .Config.uploader }})){{ else }}{{ end }}"
  fields:
    category:
      text: "1"
    title:
      selector: name
    size:
      selector: size
    seeders:
      selector: seeders
    download:
      selector: url
"#,
    );
    let page = r#"[
      {"name":"Alpha","username":"alice","size":1,"seeders":1,"url":"u1"},
      {"name":"Beta","username":"bob","size":2,"seeders":2,"url":"u2"}
    ]"#;
    let mut context = context();
    context.set_config("uploader", "bob");
    let response = ResponseReader::new(&definition, &context)
        .read(PageFormat::Json, page.as_bytes())
        .expect("JSON page should parse");
    assert_eq!(response.rows.len(), 1);
    assert_eq!(response.rows[0].get("title"), Some("Beta"));
}

#[test]
fn json_missing_attribute_equals_no_results() {
    let definition = parse_definition(
        r#"id: missingattrfixture
name: Missing Attribute Fixture
description: JSON missing attribute fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    '1': Movies
  modes:
    search: [q]
search:
  path: search
  rows:
    selector: data.movies
    attribute: torrents
    missingAttributeEqualsNoResults: true
  fields:
    category:
      text: "1"
    title:
      selector: title
    size:
      selector: size
    seeders:
      selector: seeders
    download:
      selector: url
"#,
    );
    let missing_rows = read_json(&definition, br#"{"data":{}}"#);
    assert!(missing_rows.rows.is_empty());
    let missing_attribute = read_json(
        &definition,
        br#"{"data":{"movies":[{"title":"No Torrents","size":1,"seeders":1,"url":"u"}]}}"#,
    );
    assert!(missing_attribute.rows.is_empty());
    assert_eq!(missing_attribute.skipped_count(), 0);
}

#[test]
fn json_missing_rows_selector_without_flag_is_an_error() {
    let definition = parse_definition(
        r#"id: strictjsonfixture
name: Strict JSON Fixture
description: JSON missing rows fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    '1': Movies
  modes:
    search: [q]
search:
  path: search
  rows:
    selector: data.movies
  fields:
    category:
      text: "1"
    title:
      selector: title
    size:
      selector: size
    seeders:
      selector: seeders
    download:
      selector: url
"#,
    );
    let error = ResponseReader::new(&definition, &context())
        .read(PageFormat::Json, br#"{"data":{}}"#)
        .expect_err("missing rows selector");
    assert_eq!(error.field.as_deref(), Some("search.rows.selector"));
    assert!(error.reason.contains("data.movies"));
}

#[test]
fn json_count_zero_stops_parsing() {
    let definition = parse_definition(
        r#"id: countfixture
name: Count Fixture
description: JSON count fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    '1': Movies
  modes:
    search: [q]
search:
  path: search
  rows:
    selector: results
    count:
      selector: total
  fields:
    category:
      text: "1"
    title:
      selector: name
    size:
      selector: size
    seeders:
      selector: seeders
    download:
      selector: url
"#,
    );
    let page = r#"{"total":0,"results":[{"name":"Alpha","size":1,"seeders":1,"url":"u"}]}"#;
    let response = read_json(&definition, page.as_bytes());
    assert!(response.rows.is_empty());
    assert_eq!(response.total_count, Some(0));
}

#[test]
fn json_missing_required_field_skips_and_counts_the_row() {
    let definition = parse_definition(
        r#"id: jsonskipfixture
name: JSON Skip Fixture
description: JSON missing field fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    '1': Movies
  modes:
    search: [q]
search:
  path: search
  rows:
    selector: results
  fields:
    category:
      text: "1"
    title:
      selector: name
    size:
      selector: size
    seeders:
      selector: seeders
    download:
      selector: url
"#,
    );
    let page = r#"{"results":[
      {"name":"Good","size":1,"seeders":1,"url":"u1"},
      {"name":"Broken","size":1,"seeders":1}
    ]}"#;
    let response = read_json(&definition, page.as_bytes());
    assert_eq!(response.rows.len(), 1);
    assert_eq!(response.rows[0].get("title"), Some("Good"));
    assert_eq!(response.skipped_count(), 1);
    assert_eq!(response.skipped_rows[0].field.as_deref(), Some("download"));
}

#[test]
fn json_no_results_message_short_circuits() {
    let definition = parse_definition(
        r#"id: noresultsfixture
name: No Results Fixture
description: JSON no results fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    '1': Movies
  modes:
    search: [q]
search:
  paths:
    - path: search
      response:
        type: json
        noResultsMessage: "No Torrents Found"
  rows:
    selector: results
  fields:
    category:
      text: "1"
    title:
      selector: name
    size:
      selector: size
    seeders:
      selector: seeders
    download:
      selector: url
"#,
    );
    let path = &definition.search.paths[0];
    let response = ResponseReader::new(&definition, &context())
        .read_search_path(path, br#"{"message":"No Torrents Found"}"#)
        .expect("no results checks short circuit");
    assert!(response.rows.is_empty());
    let page = r#"{"results":[{"name":"Alpha","size":1,"seeders":1,"url":"u"}]}"#;
    let response = ResponseReader::new(&definition, &context())
        .read_search_path(path, page.as_bytes())
        .expect("normal page parses");
    assert_eq!(response.rows.len(), 1);
}

#[test]
fn row_filters_andmatch_use_the_query() {
    let definition = parse_definition(
        r#"id: andmatchfixture
name: AndMatch Fixture
description: Row filter fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    '14': Movies
  modes:
    search: [q]
search:
  path: search
  rows:
    selector: tr.row
    filters:
      - name: andmatch
  fields:
    category:
      text: "14"
    title:
      selector: td.name a
    size:
      selector: td.size
    seeders:
      selector: td.seeders
    download:
      selector: td.name a
      attribute: href
"#,
    );
    let page = r#"<html><body><table><tbody>
      <tr class="row"><td class="name"><a href="d1">Example Release</a></td><td class="size">1</td><td class="seeders">1</td></tr>
      <tr class="row"><td class="name"><a href="d2">Other Thing</a></td><td class="size">1</td><td class="seeders">1</td></tr>
    </tbody></table></body></html>"#;
    let response = ResponseReader::new(&definition, &context())
        .with_query("example release")
        .read(PageFormat::Html, page.as_bytes())
        .expect("page parses");
    assert_eq!(response.rows.len(), 1);
    assert_eq!(response.rows[0].get("title"), Some("Example Release"));
    assert_eq!(response.skipped_count(), 1);
}

#[test]
fn filter_error_names_definition_field_and_filter() {
    let definition = parse_definition(
        r#"id: filtererrorfixture
name: Filter Error Fixture
description: Filter error fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    '14': Movies
  modes:
    search: [q]
search:
  path: search
  rows:
    selector: tr.row
  fields:
    category:
      text: "14"
    title:
      selector: td.name
      filters:
        - name: regexp
          args: "("
    size:
      selector: td.size
    seeders:
      selector: td.seeders
    download:
      text: "d"
"#,
    );
    let page = r#"<html><body><table><tbody><tr class="row">
      <td class="name">Release</td><td class="size">1</td><td class="seeders">1</td>
    </tr></tbody></table></body></html>"#;
    let error = ResponseReader::new(&definition, &context())
        .read(PageFormat::Html, page.as_bytes())
        .expect_err("filter error");
    assert_eq!(error.definition, "filtererrorfixture");
    assert_eq!(error.field.as_deref(), Some("title"));
    assert_eq!(error.filter.as_deref(), Some("regexp"));
    assert!(error.reason.contains("invalid"), "{}", error.reason);
}

#[test]
fn parse_deadline_and_response_size_limits_fail_the_read() {
    let definition = html_definition();
    let error = ResponseReader::new(&definition, &context())
        .with_timeout(Duration::ZERO)
        .read(PageFormat::Html, HTML_PAGE)
        .expect_err("deadline");
    assert!(error.reason.contains("deadline"), "{}", error.reason);

    let oversized = vec![b' '; MAX_RESPONSE_BYTES + 1];
    let error = ResponseReader::new(&definition, &context())
        .read(PageFormat::Html, &oversized)
        .expect_err("size limit");
    assert!(error.reason.contains(&MAX_RESPONSE_BYTES.to_string()));
}

#[test]
fn unknown_encoding_is_reported_by_name() {
    let yaml = r#"id: badencodingfixture
name: Bad Encoding Fixture
description: Unknown encoding fixture
language: en-US
type: public
encoding: no-such-encoding
links:
  - https://tracker.test/
caps:
  categories:
    '1': Movies
  modes:
    search: [q]
search:
  path: search
  rows:
    selector: tr
  fields:
    category:
      text: "1"
    title:
      selector: td
    size:
      text: "1"
    seeders:
      text: "1"
    download:
      text: "1"
"#;
    let definition = parse_definition(yaml);
    let error = ResponseReader::new(&definition, &context())
        .read(PageFormat::Html, b"<html></html>")
        .expect_err("unknown encoding");
    assert!(error.reason.contains("no-such-encoding"));
}

#[test]
fn document_depth_limit_is_enforced() {
    let definition = html_definition();
    let mut page = String::from("<html><body>");
    for _ in 0..=MAX_DOCUMENT_DEPTH {
        page.push_str("<div>");
    }
    page.push_str("x</div>");
    for _ in 0..=MAX_DOCUMENT_DEPTH {
        page.push_str("</div>");
    }
    page.push_str("</body></html>");
    let error = ResponseReader::new(&definition, &context())
        .read(PageFormat::Html, page.as_bytes())
        .expect_err("depth limit");
    assert!(error.reason.contains("depth"), "{}", error.reason);

    let xml = format!(
        "{}{}x{}{}",
        "<rss><channel>",
        "<a>".repeat(MAX_DOCUMENT_DEPTH + 1),
        "</a>".repeat(MAX_DOCUMENT_DEPTH + 1),
        "</channel></rss>"
    );
    let xml_definition = parse_definition(
        r#"id: xmldepth
name: XML Depth
description: XML depth fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    '2000': Movies
  modes:
    search: [q]
search:
  path: api
  rows:
    selector: item
  fields:
    category:
      text: "2000"
    title:
      selector: title
    size:
      text: "1"
    seeders:
      text: "1"
    download:
      text: "d"
"#,
    );
    let error = ResponseReader::new(&xml_definition, &context())
        .read(PageFormat::Xml, xml.as_bytes())
        .expect_err("XML depth limit");
    assert!(error.reason.contains("depth"), "{}", error.reason);
}

#[test]
fn preprocessing_filters_change_the_page_before_selectors_run() {
    let definition = parse_definition(
        r#"id: preprocessfixture
name: Preprocess Fixture
description: Preprocess fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    '14': Movies
  modes:
    search: [q]
search:
  path: search
  preprocessingfilters:
    - name: replace
      args: ["__TITLE__", "Release"]
  rows:
    selector: tr.row
  fields:
    category:
      text: "14"
    title:
      selector: td.name
    size:
      selector: td.size
    seeders:
      selector: td.seeders
    download:
      text: "d"
"#,
    );
    let page = r#"<html><body><table><tbody><tr class="row">
      <td class="name">__TITLE__</td><td class="size">1</td><td class="seeders">1</td>
    </tr></tbody></table></body></html>"#;
    let response = read_html(&definition, page.as_bytes());
    assert_eq!(response.rows[0].get("title"), Some("Release"));
}

#[test]
fn fixed_now_is_passed_to_date_filters() {
    let fixed = DateTime::parse_from_rfc3339("2026-01-10T12:00:00+00:00").expect("fixed now");
    let now: DateTime<FixedOffset> = fixed;
    let definition = parse_definition(
        r#"id: nowfixture
name: Now Fixture
description: Fixed now fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    '14': Movies
  modes:
    search: [q]
search:
  path: search
  rows:
    selector: tr.row
  fields:
    category:
      text: "14"
    title:
      selector: td.name
    size:
      selector: td.size
    seeders:
      selector: td.seeders
    download:
      text: "d"
    date:
      selector: td.date
      filters:
        - name: dateparse
          args: "HH:mm"
"#,
    );
    let page = r#"<html><body><table><tbody><tr class="row">
      <td class="name">Release</td><td class="size">1</td><td class="seeders">1</td>
      <td class="date">03:04</td>
    </tr></tbody></table></body></html>"#;
    let response = ResponseReader::new(&definition, &context())
        .with_now(now)
        .read(PageFormat::Html, page.as_bytes())
        .expect("page parses");
    assert_eq!(
        response.rows[0].get("date"),
        Some("Sat, 10 Jan 2026 03:04:00 +00:00")
    );
}

#[test]
fn iso_8859_2_page_gives_correct_titles() {
    let definition = parse_definition(
        r#"id: latin2fixture
name: Latin2 Fixture
description: ISO-8859-2 tracker fixture
language: hu-HU
type: public
encoding: ISO-8859-2
links:
  - https://tracker.test/
caps:
  categories:
    '1': Movies
  modes:
    search: [q]
search:
  path: search
  rows:
    selector: tr.row
  fields:
    category:
      selector: td.cat a
      attribute: href
      filters:
        - name: querystring
          args: cat
    title:
      selector: td.name a
    size:
      selector: td.size
    seeders:
      selector: td.seeders
    download:
      selector: td.name a
      attribute: href
"#,
    );
    let page = include_bytes!("../../../fixtures/definition_pages/iso_8859_2.html");
    let response = read_html(&definition, page);
    assert_eq!(response.rows.len(), 1);
    assert_eq!(response.rows[0].get("title"), Some("Könyvek és Filmek"));
}

#[test]
fn custom_css_matcher_handles_has_not_nth_and_contains() {
    let definition = parse_definition(
        r#"id: customcssfixture
name: Custom CSS Fixture
description: Custom CSS matcher fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    '14': Movies
  modes:
    search: [q]
search:
  path: search
  rows:
    selector: "tr:has(td.name:contains(\"Release\")):not(:has(td.bad))"
  fields:
    category:
      text: "14"
    title:
      selector: "td:nth-of-type(2):contains(\"Release\")"
    size:
      selector: "td:contains(\"GB\")"
    seeders:
      selector: "td:nth-child(4)"
    download:
      text: "d"
"#,
    );
    let page = r#"<html><body><table><tbody>
      <tr class="row"><td>Movies</td><td class="name">Release One</td><td>1.5 GB</td><td>12</td></tr>
      <tr class="row"><td class="bad">bad</td><td class="name">Release Two</td><td>2 GB</td><td>5</td></tr>
    </tbody></table></body></html>"#;
    let response = read_html(&definition, page.as_bytes());
    assert_eq!(response.rows.len(), 1);
    assert_eq!(response.rows[0].get("title"), Some("Release One"));
    assert_eq!(response.rows[0].get("size"), Some("1.5 GB"));
    assert_eq!(response.rows[0].get("seeders"), Some("12"));
}

#[test]
fn json_row_attribute_object_is_single_row() {
    let definition = parse_definition(
        r#"id: unit3dfixture
name: Unit3D Fixture
description: JSON attribute object fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    '1': Movies
  modes:
    search: [q]
search:
  path: search
  rows:
    selector: data
    attribute: attributes
  fields:
    category:
      selector: category_id
    title:
      selector: name
      filters:
        - name: replace
          args: [".", " "]
    size:
      selector: size
    seeders:
      selector: seeders
    download:
      selector: download_link
"#,
    );
    let page = r#"{"data":[{"attributes":{
      "category_id": 14,
      "name": "Release.Name",
      "size": 1024,
      "seeders": 3,
      "download_link": "https://tracker.test/dl"
    }}]}"#;
    let response = read_json(&definition, page.as_bytes());
    assert_eq!(response.rows.len(), 1);
    assert_eq!(response.rows[0].get("category"), Some("14"));
    assert_eq!(response.rows[0].get("title"), Some("Release Name"));
    assert_eq!(
        response.rows[0].get("download"),
        Some("https://tracker.test/dl")
    );
}

#[test]
fn missing_optional_dateheaders_keeps_the_row() {
    let definition = parse_definition(
        r#"id: optionaldatefixture
name: Optional Date Fixture
description: Optional date header fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    '14': Movies
  modes:
    search: [q]
search:
  path: search
  rows:
    selector: tr.row
    dateheaders:
      selector: td.header
      optional: true
  fields:
    category:
      selector: td.cat a
      attribute: href
      filters:
        - name: querystring
          args: cat
    title:
      selector: td.name a
    size:
      selector: td.size
    seeders:
      selector: td.seeders
    download:
      selector: td.name a
      attribute: href
"#,
    );
    let page = r#"<html><body><table><tbody><tr class="row">
      <td class="cat"><a href="browse.php?cat=14">Movies</a></td>
      <td class="name"><a href="details.php?id=1">Release</a></td>
      <td class="size">1 GB</td><td class="seeders">2</td>
    </tr></tbody></table></body></html>"#;
    let response = read_html(&definition, page.as_bytes());
    assert_eq!(response.rows.len(), 1);
    assert!(!response.rows[0].fields.contains_key("date"));
}

#[test]
fn rows_beyond_the_cap_are_dropped_and_counted() {
    let definition = parse_definition(
        r#"id: capfixture
name: Cap Fixture
description: Row cap fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    '14': Movies
  modes:
    search: [q]
search:
  path: search
  rows:
    selector: tr.row
  fields:
    category:
      text: "14"
    title:
      selector: td.name
    size:
      text: "1"
    seeders:
      text: "1"
    download:
      text: "d"
"#,
    );
    let mut page = String::from("<html><body><table><tbody>");
    for index in 0..=MAX_ROWS {
        page.push_str(&format!(
            "<tr class=\"row\"><td class=\"name\">Release {index}</td></tr>"
        ));
    }
    page.push_str("</tbody></table></body></html>");
    let response = read_html(&definition, page.as_bytes());
    assert_eq!(response.rows.len(), MAX_ROWS);
    assert_eq!(response.dropped_rows, 1);
}

#[test]
fn field_count_limit_is_enforced_when_parsing() {
    let mut fields = String::new();
    for index in 0..=MAX_FIELDS_PER_ROW {
        fields.push_str(&format!("    _extra{index}:\n      text: \"x\"\n"));
    }
    let yaml = format!(
        "{}search:\n  rows:\n    selector: tr\n  fields:\n    category:\n      text: \"1\"\n    title:\n      text: \"t\"\n    size:\n      text: \"1\"\n    seeders:\n      text: \"1\"\n    download:\n      text: \"d\"\n{fields}",
        r#"id: manyfields
name: Many Fields
description: Many fields fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    '1': Movies
  modes:
    search: [q]
"#
    );
    let error = crate::parse_definition("many.yml", SchemaVersion::V11, &yaml)
        .expect_err("more than 128 fields");
    assert!(error.to_string().contains("128"), "{error}");
}

fn xml_base_definition(rows: &str, fields: &str) -> Definition {
    let yaml = format!(
        r#"id: xmlbranchfixture
name: XML Branch Fixture
description: XML branches fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    '2000': Movies
  modes:
    search: [q]
search:
  path: api
  rows:
{rows}
  fields:
{fields}"#
    );
    parse_definition(&yaml)
}

#[test]
fn xml_rows_after_remove_case_default_and_dateheaders_work() {
    let page = r#"<?xml version="1.0" encoding="utf-8"?>
<rss><channel>
  <header>Added 2026-01-02</header>
  <item class="main">
    <title>XML Release One</title>
    <description>Hello <b>World</b> mark</description>
    <category value="2040">Movies</category>
  </item>
  <item class="detail">
    <size>1500</size>
    <seeders>9</seeders>
  </item>
  <header>Added 2026-01-03</header>
  <item class="main">
    <title>XML Release Two</title>
    <description>Plain</description>
    <category value="2000">Movies</category>
  </item>
  <item class="detail">
    <size>700</size>
    <seeders>5</seeders>
  </item>
</channel></rss>"#;
    let definition = xml_base_definition(
        r#"    selector: "item.main, item.detail"
    after: 1
    dateheaders:
      selector: header
      filters:
        - name: replace
          args: ["Added ", ""]"#,
        r#"    category:
      text: "2000"
    title:
      selector: title
    size:
      selector: size
      filters:
        - name: append
          args: " MB"
    seeders:
      selector: seeders
    download:
      text: "d"
    description:
      selector: description
      remove: b
    _kind:
      case:
        "category[value=\"2040\"]": "movie"
        "*": "tv"
    genre:
      selector: missing
      optional: true
      default: "Unknown""#,
    );
    let response = read_xml(&definition, page.as_bytes());
    assert_eq!(response.rows.len(), 2);
    assert_eq!(response.rows[0].get("title"), Some("XML Release One"));
    assert_eq!(response.rows[0].get("size"), Some("1500 MB"));
    assert_eq!(response.rows[0].get("seeders"), Some("9"));
    assert_eq!(response.rows[0].get("description"), Some("Hello  mark"));
    assert_eq!(response.rows[0].get("_kind"), Some("movie"));
    assert_eq!(response.rows[0].get("genre"), Some("Unknown"));
    assert_eq!(response.rows[0].get("date"), Some("2026-01-02"));
    assert_eq!(response.rows[1].get("title"), Some("XML Release Two"));
    assert_eq!(response.rows[1].get("size"), Some("700 MB"));
    assert_eq!(response.rows[1].get("_kind"), Some("tv"));
    assert_eq!(response.rows[1].get("date"), Some("2026-01-03"));
}

#[test]
fn xml_missing_required_field_and_invalid_xml_are_reported() {
    let page = r#"<?xml version="1.0"?>
<rss><channel>
  <item><title>Good</title><size>1</size><seeders>2</seeders></item>
  <item><size>2</size><seeders>3</seeders></item>
</channel></rss>"#;
    let definition = xml_base_definition(
        "    selector: item",
        r#"    category:
      text: "2000"
    title:
      selector: title
    size:
      selector: size
    seeders:
      selector: seeders
    download:
      text: "d""#,
    );
    let response = read_xml(&definition, page.as_bytes());
    assert_eq!(response.rows.len(), 1);
    assert_eq!(response.rows[0].get("title"), Some("Good"));
    assert_eq!(response.skipped_count(), 1);
    assert_eq!(response.skipped_rows[0].field.as_deref(), Some("title"));

    let error = ResponseReader::new(&definition, &context())
        .read(PageFormat::Xml, b"<rss><channel>")
        .expect_err("invalid XML");
    assert!(error.reason.contains("invalid XML"), "{}", error.reason);
}

#[test]
fn xml_missing_optional_dateheaders_keeps_the_row_and_optional_false_skips() {
    let page = r#"<rss><channel>
  <item><title>Release</title><size>1</size><seeders>2</seeders></item>
</channel></rss>"#;
    let optional = xml_base_definition(
        r#"    selector: item
    dateheaders:
      selector: header
      optional: true"#,
        r#"    category:
      text: "2000"
    title:
      selector: title
    size:
      selector: size
    seeders:
      selector: seeders
    download:
      text: "d""#,
    );
    let response = read_xml(&optional, page.as_bytes());
    assert_eq!(response.rows.len(), 1);
    assert!(!response.rows[0].fields.contains_key("date"));

    let required = xml_base_definition(
        r#"    selector: item
    dateheaders:
      selector: header"#,
        r#"    category:
      text: "2000"
    title:
      selector: title
    size:
      selector: size
    seeders:
      selector: seeders
    download:
      text: "d""#,
    );
    let response = read_xml(&required, page.as_bytes());
    assert!(response.rows.is_empty());
    assert_eq!(response.skipped_count(), 1);
    assert_eq!(response.skipped_rows[0].field.as_deref(), Some("date"));
}

#[test]
fn json_invalid_response_and_row_attribute_without_flag_are_errors() {
    let definition = parse_definition(
        r#"id: jsonerrorfixture
name: JSON Error Fixture
description: JSON error fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    '1': Movies
  modes:
    search: [q]
search:
  path: search
  rows:
    selector: results
    attribute: torrents
  fields:
    category:
      text: "1"
    title:
      selector: name
    size:
      selector: size
    seeders:
      selector: seeders
    download:
      selector: url
"#,
    );
    let error = ResponseReader::new(&definition, &context())
        .read(PageFormat::Json, b"{not json")
        .expect_err("invalid JSON");
    assert!(error.reason.contains("invalid JSON"), "{}", error.reason);
    let page = r#"{"results":[{"name":"Alpha","size":1,"seeders":1,"url":"u"}]}"#;
    let error = ResponseReader::new(&definition, &context())
        .read(PageFormat::Json, page.as_bytes())
        .expect_err("missing row attribute");
    assert_eq!(error.field.as_deref(), Some("search.rows.attribute"));
}

#[test]
fn template_errors_name_the_field() {
    let definition = parse_definition(
        r#"id: templateerrorfixture
name: Template Error Fixture
description: Template error fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    '1': Movies
  modes:
    search: [q]
search:
  path: search
  rows:
    selector: tr.row
  fields:
    category:
      text: "1"
    title:
      text: "{{ unclosed"
    size:
      text: "1"
    seeders:
      text: "1"
    download:
      text: "d"
"#,
    );
    let page =
        r#"<html><body><table><tbody><tr class="row"><td></td></tr></tbody></table></body></html>"#;
    let error = ResponseReader::new(&definition, &context())
        .read(PageFormat::Html, page.as_bytes())
        .expect_err("template error");
    assert_eq!(error.field.as_deref(), Some("title"));
    assert!(error.reason.contains("template"), "{}", error.reason);
}

#[test]
fn html_remove_does_not_hide_nodes_from_later_fields() {
    let definition = parse_definition(
        r#"id: htmlremoveisolation
name: HTML Remove Isolation
description: HTML remove isolation fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    '14': Movies
  modes:
    search: [q]
search:
  path: search
  rows:
    selector: tr.row
  fields:
    category:
      text: "14"
    title:
      selector: td.name a
      remove: span.badge
    _quality:
      selector: td.name span.badge
    size:
      selector: td.size
    seeders:
      selector: td.seeders
    download:
      selector: td.name a
      attribute: href
"#,
    );
    let page = r#"<html><body><table><tbody><tr class="row">
      <td class="name"><a href="d">Title <span class="badge">HD</span></a></td>
      <td class="size">1 GB</td><td class="seeders">2</td>
    </tr></tbody></table></body></html>"#;
    let response = read_html(&definition, page.as_bytes());
    assert_eq!(response.rows.len(), 1);
    assert_eq!(response.rows[0].get("title"), Some("Title"));
    assert_eq!(response.rows[0].get("_quality"), Some("HD"));
}

#[test]
fn xml_remove_does_not_hide_nodes_from_later_fields() {
    let definition = xml_base_definition(
        "    selector: item",
        r#"    category:
      text: "2000"
    title:
      selector: title
      remove: b
    _quality:
      selector: title b
    size:
      selector: size
    seeders:
      selector: seeders
    download:
      text: "d""#,
    );
    let page = r#"<rss><channel><item>
      <title>Title <b>HD</b></title>
      <size>1</size><seeders>2</seeders>
    </item></channel></rss>"#;
    let response = read_xml(&definition, page.as_bytes());
    assert_eq!(response.rows.len(), 1);
    assert_eq!(response.rows[0].get("title"), Some("Title"));
    assert_eq!(response.rows[0].get("_quality"), Some("HD"));
}

#[test]
fn rows_remove_hides_matching_nodes_for_every_field() {
    let definition = parse_definition(
        r#"id: rowsremovefixture
name: Rows Remove Fixture
description: Rows remove fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    '14': Movies
  modes:
    search: [q]
search:
  path: search
  rows:
    selector: tr.row
    remove: span.badge
  fields:
    category:
      text: "14"
    title:
      selector: td.name a
    _quality:
      selector: td.name span.badge
      optional: true
    size:
      selector: td.size
    seeders:
      selector: td.seeders
    download:
      selector: td.name a
      attribute: href
"#,
    );
    let page = r#"<html><body><table><tbody><tr class="row">
      <td class="name"><a href="d">Title <span class="badge">HD</span></a></td>
      <td class="size">1 GB</td><td class="seeders">2</td>
    </tr></tbody></table></body></html>"#;
    let response = read_html(&definition, page.as_bytes());
    assert_eq!(response.rows.len(), 1);
    assert_eq!(response.rows[0].get("title"), Some("Title"));
    assert!(!response.rows[0].fields.contains_key("quality"));

    let xml_definition = xml_base_definition(
        "    selector: item\n    remove: b",
        r#"    category:
      text: "2000"
    title:
      selector: title
    size:
      selector: size
    seeders:
      selector: seeders
    download:
      text: "d""#,
    );
    let xml_page = r#"<rss><channel><item>
      <title>Title <b>HD</b></title>
      <size>1</size><seeders>2</seeders>
    </item></channel></rss>"#;
    let response = read_xml(&xml_definition, xml_page.as_bytes());
    assert_eq!(response.rows.len(), 1);
    assert_eq!(response.rows[0].get("title"), Some("Title"));
}

#[test]
fn optional_modifier_fields_use_the_base_field_name() {
    let definition = parse_definition(
        r#"id: fieldmodifierfixture
name: Field Modifier Fixture
description: Field modifier fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    '14': Movies
  modes:
    search: [q]
search:
  path: search
  rows:
    selector: tr.row
  fields:
    category:
      text: "14"
    title:
      selector: td.name a
    description|append:
      selector: span.missing
    size:
      selector: td.size
    seeders:
      selector: td.seeders
    download:
      text: "d"
"#,
    );
    let page = r#"<html><body><table><tbody><tr class="row">
      <td class="name"><a href="d">Title</a></td><td class="size">1</td>
      <td class="seeders">2</td>
    </tr></tbody></table></body></html>"#;
    let response = read_html(&definition, page.as_bytes());
    assert_eq!(response.rows.len(), 1);
    assert_eq!(response.skipped_count(), 0);
    assert!(!response.rows[0].fields.contains_key("description|append"));

    let base = context();
    let mut row = crate::response::RowState::new(&base, 0);
    assert!(row.date_missing());
    row.fields
        .insert("date|append".to_owned(), "2026-01-02".to_owned());
    assert!(!row.date_missing());
}

#[test]
fn json_recursive_descent_finds_nested_parent_field() {
    let definition = parse_definition(
        r#"id: jsonnesteddotdot
name: JSON Nested DotDot
description: JSON nested parent selector fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    '1': Movies
  modes:
    search: [q]
search:
  path: search
  rows:
    selector: results
  fields:
    category:
      text: "1"
    title:
      selector: name
    year:
      selector: ..year
    size:
      selector: size
    seeders:
      selector: seeders
    download:
      selector: url
"#,
    );
    let page =
        r#"{"results":[{"meta":{"year":2026},"name":"Film","size":1,"seeders":2,"url":"u"}]}"#;
    let response = read_json(&definition, page.as_bytes());
    assert_eq!(response.rows.len(), 1);
    assert_eq!(response.rows[0].get("year"), Some("2026"));
}

#[test]
fn html_and_xml_rows_count_set_total_and_short_circuit() {
    let html = parse_definition(
        r#"id: htmlcountfixture
name: HTML Count Fixture
description: HTML count fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    '14': Movies
  modes:
    search: [q]
search:
  path: search
  rows:
    selector: tr.row
    count:
      selector: span.total
  fields:
    category:
      text: "14"
    title:
      selector: td.name
    size:
      text: "1"
    seeders:
      text: "1"
    download:
      text: "d"
"#,
    );
    let zero = r#"<html><body><span class="total">0</span><table><tbody>
      <tr class="row"><td class="name">Release</td></tr>
    </tbody></table></body></html>"#;
    let response = read_html(&html, zero.as_bytes());
    assert!(response.rows.is_empty());
    assert_eq!(response.total_count, Some(0));
    let nonzero = r#"<html><body><span class="total">5</span><table><tbody>
      <tr class="row"><td class="name">Release</td></tr>
    </tbody></table></body></html>"#;
    let response = read_html(&html, nonzero.as_bytes());
    assert_eq!(response.rows.len(), 1);
    assert_eq!(response.total_count, Some(5));

    let xml = xml_base_definition(
        r#"    selector: item
    count:
      selector: total"#,
        r#"    category:
      text: "2000"
    title:
      selector: title
    size:
      selector: size
    seeders:
      selector: seeders
    download:
      text: "d""#,
    );
    let xml_page = r#"<rss><channel><total>0</total><item>
      <title>Release</title><size>1</size><seeders>2</seeders>
    </item></channel></rss>"#;
    let response = read_xml(&xml, xml_page.as_bytes());
    assert!(response.rows.is_empty());
    assert_eq!(response.total_count, Some(0));
}

#[test]
fn json_rows_optional_means_no_results_and_rows_remove_is_rejected() {
    let optional = parse_definition(
        r#"id: jsonoptionalfixture
name: JSON Optional Fixture
description: JSON optional rows fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    '1': Movies
  modes:
    search: [q]
search:
  path: search
  rows:
    selector: data.movies
    optional: true
  fields:
    category:
      text: "1"
    title:
      selector: name
    size:
      selector: size
    seeders:
      selector: seeders
    download:
      selector: url
"#,
    );
    let response = read_json(&optional, b"{}");
    assert!(response.rows.is_empty());

    let remove = parse_definition(
        r#"id: jsonremovefixture
name: JSON Remove Fixture
description: JSON rows remove fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    '1': Movies
  modes:
    search: [q]
search:
  path: search
  rows:
    selector: results
    remove: ".ad"
  fields:
    category:
      text: "1"
    title:
      selector: name
    size:
      selector: size
    seeders:
      selector: seeders
    download:
      selector: url
"#,
    );
    let error = ResponseReader::new(&remove, &context())
        .read(PageFormat::Json, br#"{"results":[]}"#)
        .expect_err("rows.remove is rejected for JSON");
    assert_eq!(error.field.as_deref(), Some("search.rows.remove"));
}

#[test]
fn root_selector_is_found_in_any_comma_branch() {
    let definition = parse_definition(
        r#"id: rootbranchfixture
name: Root Branch Fixture
description: Root branch fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    '14': Movies
  modes:
    search: [q]
search:
  path: search
  rows:
    selector: tr.row
  fields:
    category:
      text: "14"
    title:
      selector: td.name
    _global:
      selector: "div.local, :root a.global"
      attribute: href
    size:
      text: "1"
    seeders:
      text: "1"
    download:
      text: "d"
"#,
    );
    let page = r#"<html><body><a class="global" href="global.php">Global</a>
      <table><tbody><tr class="row"><td class="name">Release</td></tr></tbody></table>
    </body></html>"#;
    let response = read_html(&definition, page.as_bytes());
    assert_eq!(response.rows.len(), 1);
    assert_eq!(response.rows[0].get("_global"), Some("global.php"));

    let xml = xml_base_definition(
        "    selector: item",
        r#"    category:
      text: "2000"
    title:
      selector: title
    _global:
      selector: "foo, :root bar"
      attribute: href
    size:
      selector: size
    seeders:
      selector: seeders
    download:
      text: "d""#,
    );
    let xml_page = r#"<rss><channel><bar href="global.xml"/><item>
      <title>Release</title><size>1</size><seeders>2</seeders>
    </item></channel></rss>"#;
    let response = read_xml(&xml, xml_page.as_bytes());
    assert_eq!(response.rows.len(), 1);
    assert_eq!(response.rows[0].get("_global"), Some("global.xml"));
}

#[test]
fn windows_1251_xml_and_iso_8859_2_json_decode_before_selectors() {
    let xml_page = r#"<rss><channel><item>
      <title>Привет Мир 1080p</title><size>1</size><seeders>2</seeders>
    </item></channel></rss>"#;
    let (encoded_xml, _, _) = encoding_rs::WINDOWS_1251.encode(xml_page);
    let xml_definition = xml_base_definition(
        "    selector: item",
        r#"    category:
      text: "2000"
    title:
      selector: title
    size:
      selector: size
    seeders:
      selector: seeders
    download:
      text: "d""#,
    );
    let mut xml_definition = xml_definition;
    xml_definition.encoding = "windows-1251".to_owned();
    let response = read_xml(&xml_definition, encoded_xml.as_ref());
    assert_eq!(response.rows.len(), 1);
    assert_eq!(response.rows[0].get("title"), Some("Привет Мир 1080p"));

    let json_page = r#"{"results":[{"name":"Könyvek és Filmek","size":1,"seeders":2,"url":"u"}]}"#;
    let (encoded_json, _, _) = encoding_rs::ISO_8859_2.encode(json_page);
    let json_definition = parse_definition(
        r#"id: latin2jsonfixture
name: Latin2 JSON Fixture
description: ISO-8859-2 JSON fixture
language: hu-HU
type: public
encoding: ISO-8859-2
links:
  - https://tracker.test/
caps:
  categories:
    '1': Movies
  modes:
    search: [q]
search:
  path: search
  rows:
    selector: results
  fields:
    category:
      text: "1"
    title:
      selector: name
    size:
      selector: size
    seeders:
      selector: seeders
    download:
      selector: url
"#,
    );
    let response = read_json(&json_definition, encoded_json.as_ref());
    assert_eq!(response.rows.len(), 1);
    assert_eq!(response.rows[0].get("title"), Some("Könyvek és Filmek"));
}

#[test]
fn document_node_limits_abort_during_parsing() {
    let json_definition = parse_definition(
        r#"id: jsonlimitfixture
name: JSON Limit Fixture
description: JSON limit fixture
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categories:
    '1': Movies
  modes:
    search: [q]
search:
  path: search
  rows:
    selector: results
  fields:
    category:
      text: "1"
    title:
      selector: name
    size:
      selector: size
    seeders:
      selector: seeders
    download:
      selector: url
"#,
    );
    let many_values = format!("[{}0]", "0,".repeat(MAX_DOCUMENT_NODES + 10));
    let error = ResponseReader::new(&json_definition, &context())
        .read(PageFormat::Json, many_values.as_bytes())
        .expect_err("JSON node limit");
    assert!(error.reason.contains("more than"), "{}", error.reason);
    let deep = format!(
        "{}0{}",
        "[".repeat(MAX_DOCUMENT_DEPTH + 10),
        "]".repeat(MAX_DOCUMENT_DEPTH + 10)
    );
    let error = ResponseReader::new(&json_definition, &context())
        .read(PageFormat::Json, deep.as_bytes())
        .expect_err("JSON depth limit");
    assert!(error.reason.contains("depth"), "{}", error.reason);

    let xml_definition = xml_base_definition(
        "    selector: item",
        r#"    category:
      text: "2000"
    title:
      selector: title
    size:
      selector: size
    seeders:
      selector: seeders
    download:
      text: "d""#,
    );
    let many_elements = format!(
        "<rss><channel>{}</channel></rss>",
        "<a/>".repeat(MAX_DOCUMENT_NODES + 10)
    );
    let error = ResponseReader::new(&xml_definition, &context())
        .read(PageFormat::Xml, many_elements.as_bytes())
        .expect_err("XML node limit");
    assert!(error.reason.contains("more than"), "{}", error.reason);

    let html_definition = html_definition();
    let many_nodes = format!(
        "<html><body>{}</body></html>",
        "<div>x</div>".repeat(MAX_DOCUMENT_NODES + 10)
    );
    let error = ResponseReader::new(&html_definition, &context())
        .read(PageFormat::Html, many_nodes.as_bytes())
        .expect_err("HTML node limit");
    assert!(error.reason.contains("more than"), "{}", error.reason);
}

fn error_block(selector: &str, message_selector: Option<&str>) -> ErrorBlock {
    ErrorBlock {
        path: None,
        selector: selector.to_owned(),
        message: message_selector.map(|selector| SelectorBlock {
            selector: Some(selector.to_owned()),
            attribute: None,
            optional: false,
            default: None,
            case: indexmap::IndexMap::new(),
            remove: None,
            text: None,
            filters: Vec::new(),
        }),
    }
}

#[test]
fn find_error_parses_once_and_applies_the_json_node_limit() {
    let definition = html_definition();
    let reader = ResponseReader::new(&definition, &context());
    let block = error_block("error", Some("message"));
    let oversized = format!("{{\"error\": [{}0]}}", "0,".repeat(MAX_DOCUMENT_NODES + 10));
    let error = reader
        .find_error(&[block], PageFormat::Json, oversized.as_bytes())
        .expect_err("JSON error block enforces the node limit");
    assert!(error.reason.contains("more than"), "{}", error.reason);

    let json_blocks = [
        error_block("missing", Some("message")),
        error_block("error", Some("message")),
    ];
    let found = reader
        .find_error(
            &json_blocks,
            PageFormat::Json,
            br#"{"error": {"message": "json second"}}"#,
        )
        .expect("json error blocks parse")
        .expect("second json block matches");
    assert_eq!(found, "json second");

    let xml_blocks = [
        error_block("missing", Some("message")),
        error_block("error", Some("message")),
    ];
    let found = reader
        .find_error(
            &xml_blocks,
            PageFormat::Xml,
            b"<response><error><message>xml second</message></error></response>",
        )
        .expect("xml error blocks parse")
        .expect("second xml block matches");
    assert_eq!(found, "xml second");

    let html_blocks = [
        error_block("div.missing", Some("span.message")),
        error_block("div.error", Some("span.message")),
    ];
    let found = reader
        .find_error(
            &html_blocks,
            PageFormat::Html,
            br#"<div class="error"><span class="message">html second</span></div>"#,
        )
        .expect("html error blocks parse")
        .expect("second html block matches");
    assert_eq!(found, "html second");
}
