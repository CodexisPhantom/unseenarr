//! Support report over a set of Cardigann definitions (issue #715).
//!
//! The report checks every definition's encoding, selectors, templates,
//! headers and features the engine does not implement yet. Baselines compare
//! a report against a pinned set so a definition that was supported cannot
//! stop being supported without failing the check.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use encoding_rs::Encoding;
use serde::{Deserialize, Serialize};

use crate::FORBIDDEN_HEADERS;
use crate::model::{
    Definition, Filter, FilterArg, FilterArgs, ResponseType, SelectorBlock, SelectorField,
};
use crate::parse::parse_definition_bytes;
use crate::selector::{css_compiles, json_compiles, xml_css_compiles};
use crate::source::{Parsed, parse_archive, parse_folder};
use crate::template::Template;

const FEATURE_PARSE: &str = "parse";
const FEATURE_SELECTOR: &str = "selector";
const FEATURE_TEMPLATE: &str = "template";
const FEATURE_ENCODING: &str = "encoding";
const FEATURE_LOGIN: &str = "login";
const FEATURE_CAPTCHA: &str = "captcha";
const FEATURE_DOWNLOAD_RESOLUTION: &str = "download_resolution";
const FEATURE_ROWS_REMOVE_JSON: &str = "rows_remove_json";
const FEATURE_FORBIDDEN_HEADER: &str = "forbidden_header";
const FEATURE_SEARCH_PATHS: &str = "search_paths";

/// One feature a definition uses that the engine does not support.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnsupportedFeature {
    /// Stable feature code, such as `login` or `selector`.
    pub code: String,
    /// Where the feature is declared in the definition.
    pub path: String,
    /// Why the engine reports it as unsupported.
    pub reason: String,
}

impl UnsupportedFeature {
    fn new(code: &str, path: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            code: code.to_owned(),
            path: path.into(),
            reason: reason.into(),
        }
    }

    /// A stable descriptor for support baselines: the code and path.
    #[must_use]
    pub fn descriptor(&self) -> String {
        format!("{} @ {}", self.code, self.path)
    }
}

/// The support status of one definition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DefinitionSupport {
    /// Definition id.
    pub id: String,
    /// File name or path in its source.
    pub file: String,
    /// Display name, empty for a file that failed to parse.
    pub name: String,
    /// Schema version, when the file parsed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_version: Option<u32>,
    /// True when the engine supports every feature the definition declares.
    pub supported: bool,
    /// Unsupported features in the definition, sorted by code and path.
    pub unsupported: Vec<UnsupportedFeature>,
}

/// Counts across one support report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SupportSummary {
    /// Definitions checked.
    pub total: usize,
    /// Definitions with no unsupported feature.
    pub supported: usize,
    /// Definitions with at least one unsupported feature.
    pub unsupported: usize,
    /// Number of definitions per unsupported feature code.
    pub by_feature: BTreeMap<String, usize>,
}

/// The support report over a set of definitions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SupportReport {
    /// Per definition results, sorted by id and file.
    pub definitions: Vec<DefinitionSupport>,
    /// Totals over the set.
    pub summary: SupportSummary,
}

impl SupportReport {
    /// Finds one definition's result by id.
    #[must_use]
    pub fn get(&self, id: &str) -> Option<&DefinitionSupport> {
        self.definitions.iter().find(|entry| entry.id == id)
    }
}

/// The expected unsupported features of a pinned definition set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SupportBaseline {
    /// Commit of the pinned definition source.
    #[serde(default)]
    pub commit: String,
    /// SHA-256 of the pinned archive, lowercase hex.
    #[serde(default)]
    pub archive_sha256: String,
    /// Definition id to sorted unsupported feature descriptors.
    pub definitions: BTreeMap<String, Vec<String>>,
}

impl SupportBaseline {
    /// Builds a baseline from a report and the pinned source details.
    #[must_use]
    pub fn from_report(
        report: &SupportReport,
        commit: impl Into<String>,
        archive_sha256: impl Into<String>,
    ) -> Self {
        let mut definitions: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for entry in &report.definitions {
            let descriptors = definitions.entry(entry.id.clone()).or_default();
            for feature in &entry.unsupported {
                descriptors.insert(feature.descriptor());
            }
        }
        Self {
            commit: commit.into(),
            archive_sha256: archive_sha256.into(),
            definitions: definitions
                .into_iter()
                .map(|(id, descriptors)| (id, descriptors.into_iter().collect()))
                .collect(),
        }
    }

    /// Lists definitions in the report that need support the baseline did not
    /// allow, or that disappeared from the set.
    #[must_use]
    pub fn regressions(&self, report: &SupportReport) -> Vec<SupportRegression> {
        let mut current: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
        for entry in &report.definitions {
            let descriptors = current.entry(entry.id.as_str()).or_default();
            for feature in &entry.unsupported {
                descriptors.insert(feature.descriptor());
            }
        }
        let mut regressions = Vec::new();
        for (id, expected) in &self.definitions {
            let expected: BTreeSet<&str> = expected.iter().map(String::as_str).collect();
            match current.get(id.as_str()) {
                None => regressions.push(SupportRegression {
                    id: id.clone(),
                    features: vec!["definition is missing from the set".to_owned()],
                }),
                Some(actual) => {
                    let added: Vec<String> = actual
                        .iter()
                        .filter(|descriptor| !expected.contains(descriptor.as_str()))
                        .cloned()
                        .collect();
                    if !added.is_empty() {
                        regressions.push(SupportRegression {
                            id: id.clone(),
                            features: added,
                        });
                    }
                }
            }
        }
        regressions
    }
}

/// One definition that stopped being supported or disappeared.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SupportRegression {
    /// Definition id.
    pub id: String,
    /// Unsupported feature descriptors the baseline did not allow.
    pub features: Vec<String>,
}

/// Builds a support report from the parsed files of one source.
#[must_use]
pub fn support_report_from_parsed(parsed: &Parsed) -> SupportReport {
    let mut definitions = Vec::new();
    for error in &parsed.errors {
        definitions.push(DefinitionSupport {
            id: error
                .definition_id
                .clone()
                .unwrap_or_else(|| error.file.clone()),
            file: error.file.clone(),
            name: String::new(),
            schema_version: None,
            supported: false,
            unsupported: vec![UnsupportedFeature::new(
                FEATURE_PARSE,
                error.file.as_str(),
                error.message.clone(),
            )],
        });
    }
    for candidate in &parsed.candidates {
        match parse_definition_bytes(
            &candidate.file,
            candidate.schema_version,
            candidate.content.as_bytes(),
        ) {
            Ok(definition) => {
                let unsupported = check_definition(&definition);
                definitions.push(DefinitionSupport {
                    id: definition.id,
                    file: candidate.file.clone(),
                    name: definition.name,
                    schema_version: Some(candidate.schema_version.number()),
                    supported: unsupported.is_empty(),
                    unsupported,
                });
            }
            Err(error) => definitions.push(DefinitionSupport {
                id: candidate.id.clone(),
                file: candidate.file.clone(),
                name: candidate.name.clone(),
                schema_version: Some(candidate.schema_version.number()),
                supported: false,
                unsupported: vec![UnsupportedFeature::new(
                    FEATURE_PARSE,
                    candidate.file.as_str(),
                    error.to_string(),
                )],
            }),
        }
    }
    definitions.sort_by(|left, right| {
        left.id
            .cmp(&right.id)
            .then_with(|| left.file.cmp(&right.file))
    });
    let mut by_feature: BTreeMap<String, usize> = BTreeMap::new();
    let mut supported = 0_usize;
    for entry in &definitions {
        if entry.supported {
            supported += 1;
        }
        let codes: BTreeSet<&str> = entry
            .unsupported
            .iter()
            .map(|feature| feature.code.as_str())
            .collect();
        for code in codes {
            *by_feature.entry(code.to_owned()).or_default() += 1;
        }
    }
    let total = definitions.len();
    SupportReport {
        definitions,
        summary: SupportSummary {
            total,
            supported,
            unsupported: total.saturating_sub(supported),
            by_feature,
        },
    }
}

/// Builds a support report for every definition under a folder.
pub fn support_report_folder(root: &Path) -> Result<SupportReport, String> {
    parse_folder(root).map(|parsed| support_report_from_parsed(&parsed))
}

/// Builds a support report for every definition in an update archive.
pub fn support_report_archive(bytes: &[u8]) -> Result<SupportReport, String> {
    parse_archive(bytes).map(|parsed| support_report_from_parsed(&parsed))
}

/// Lists the features of one parsed definition the engine does not support.
#[must_use]
pub fn check_definition(definition: &Definition) -> Vec<UnsupportedFeature> {
    let mut checker = Checker::default();
    if Encoding::for_label(definition.encoding.trim().as_bytes()).is_none() {
        checker.push(
            FEATURE_ENCODING,
            "encoding",
            format!("unknown encoding `{}`", definition.encoding.trim()),
        );
    }
    if let Some(login) = &definition.login {
        checker.push(
            FEATURE_LOGIN,
            "login",
            "tracker login is not implemented yet",
        );
        if login.captcha.is_some() {
            checker.push(
                FEATURE_CAPTCHA,
                "login.captcha",
                "login CAPTCHA handling is not implemented yet",
            );
        }
        checker.template("login.path", login.path.as_deref().unwrap_or_default());
        checker.template(
            "login.submitpath",
            login.submit_path.as_deref().unwrap_or_default(),
        );
        for (name, value) in &login.inputs {
            checker.template(&format!("login.inputs.{name}"), value);
        }
        for (name, block) in &login.selector_inputs {
            checker.block(&format!("login.selectorinputs.{name}"), block, None);
        }
        for (name, block) in &login.get_selector_inputs {
            checker.block(&format!("login.getselectorinputs.{name}"), block, None);
        }
        for (index, error) in login.error.iter().enumerate() {
            checker.selector(
                &format!("login.error[{index}].selector"),
                &error.selector,
                None,
            );
            if let Some(message) = &error.message {
                checker.block(&format!("login.error[{index}].message"), message, None);
            }
        }
        checker.headers("login.headers", &login.headers);
    }
    if let Some(download) = &definition.download {
        checker.push(
            FEATURE_DOWNLOAD_RESOLUTION,
            "download",
            "download link resolution is not implemented yet",
        );
        checker.headers("download.headers", &download.headers);
        for (index, block) in download.selectors.iter().enumerate() {
            checker.block(&format!("download.selectors[{index}]"), block, None);
        }
        if let Some(before) = &download.before {
            checker.template(
                "download.before.path",
                before.path.as_deref().unwrap_or_default(),
            );
            if let Some(field) = &before.path_selector {
                checker.selector_field("download.before.pathselector", field);
            }
            for (name, value) in &before.inputs {
                checker.template(&format!("download.before.inputs.{name}"), value);
            }
        }
        if let Some(infohash) = &download.infohash {
            if let Some(field) = &infohash.hash {
                checker.selector_field("download.infohash.hash", field);
            }
            if let Some(field) = &infohash.title {
                checker.selector_field("download.infohash.title", field);
            }
        }
    }
    checker.headers("search.headers", &definition.search.headers);
    for (name, value) in &definition.search.inputs {
        checker.template(&format!("search.inputs.{name}"), value);
    }
    for (index, filter) in definition.search.keywords_filters.iter().enumerate() {
        checker.filter(&format!("search.keywordsfilters[{index}]"), filter);
    }
    for (index, filter) in definition.search.preprocessing_filters.iter().enumerate() {
        checker.filter(&format!("search.preprocessingfilters[{index}]"), filter);
    }
    if definition.search.paths.is_empty() {
        checker.push(
            FEATURE_SEARCH_PATHS,
            "search.paths",
            "the definition has no search paths",
        );
    }
    let rows = &definition.search.rows;
    if rows.selector.is_none() && !rows.optional {
        checker.push(
            FEATURE_SELECTOR,
            "search.rows.selector",
            "the rows selector is missing",
        );
    }
    for (path_index, search_path) in definition.search.paths.iter().enumerate() {
        let format = search_path
            .response
            .as_ref()
            .map(|response| response.response_type);
        let prefix = format!("search.paths[{path_index}]");
        checker.template(&format!("{prefix}.path"), &search_path.path);
        if let Some(method) = &search_path.method {
            checker.template(&format!("{prefix}.method"), method);
        }
        for (name, value) in &search_path.inputs {
            checker.template(&format!("{prefix}.inputs.{name}"), value);
        }
        if let Some(selector) = rows.selector.as_deref() {
            let selector_path = format!("{prefix}.rows.selector");
            if selector.trim().is_empty() && !selector.contains("{{") {
                checker.push(
                    FEATURE_SELECTOR,
                    selector_path,
                    "the rows selector is empty",
                );
            } else {
                checker.selector(&selector_path, selector, format);
            }
        }
        if let Some(remove) = rows.remove.as_deref() {
            if matches!(format, Some(ResponseType::Json)) {
                checker.push(
                    FEATURE_ROWS_REMOVE_JSON,
                    format!("{prefix}.rows.remove"),
                    "rows.remove is not supported for JSON responses",
                );
            } else {
                checker.selector(&format!("{prefix}.rows.remove"), remove, format);
            }
        }
        if let Some(attribute) = rows.attribute.as_deref()
            && matches!(format, Some(ResponseType::Json))
        {
            checker.selector(&format!("{prefix}.rows.attribute"), attribute, format);
        }
        checker.template(
            &format!("{prefix}.rows.text"),
            rows.text.as_deref().unwrap_or(""),
        );
        for (index, value) in rows.case.values().enumerate() {
            checker.template(&format!("{prefix}.rows.case[{index}]"), value);
        }
        if let Some(dateheaders) = &rows.dateheaders {
            checker.block(&format!("{prefix}.rows.dateheaders"), dateheaders, format);
        }
        if let Some(count) = &rows.count {
            checker.block(&format!("{prefix}.rows.count"), count, format);
        }
        for (field_index, field) in definition.search.fields.iter().enumerate() {
            checker.block(
                &format!("{prefix}.fields.{}({field_index})", field.name.as_str()),
                &field.selector,
                format,
            );
        }
        for (index, error) in definition.search.error.iter().enumerate() {
            checker.selector(
                &format!("{prefix}.error[{index}].selector"),
                &error.selector,
                format,
            );
            if let Some(message) = &error.message {
                checker.block(&format!("{prefix}.error[{index}].message"), message, format);
            }
        }
    }
    checker.features.sort_by(|left, right| {
        left.code
            .cmp(&right.code)
            .then_with(|| left.path.cmp(&right.path))
            .then_with(|| left.reason.cmp(&right.reason))
    });
    checker.features.dedup();
    checker.features
}

#[derive(Default)]
struct Checker {
    features: Vec<UnsupportedFeature>,
}

impl Checker {
    fn push(&mut self, code: &str, path: impl Into<String>, reason: impl Into<String>) {
        self.features
            .push(UnsupportedFeature::new(code, path, reason));
    }

    fn template(&mut self, path: &str, source: &str) {
        if !source.contains("{{") {
            return;
        }
        if let Err(error) = Template::parse(source) {
            self.push(FEATURE_TEMPLATE, path, error.to_string());
        }
    }

    fn selector(&mut self, path: &str, source: &str, format: Option<ResponseType>) {
        if source.contains("{{") {
            self.template(path, source);
            return;
        }
        let result = match format {
            Some(ResponseType::Json) => json_compiles(source),
            Some(ResponseType::Xml) => xml_css_compiles(source),
            None => css_compiles(source),
        };
        if let Err(error) = result {
            self.push(FEATURE_SELECTOR, path, error.reason);
        }
    }

    fn block(&mut self, path: &str, block: &SelectorBlock, format: Option<ResponseType>) {
        if let Some(selector) = block.selector.as_deref() {
            self.selector(&format!("{path}.selector"), selector, format);
        }
        if let Some(remove) = block.remove.as_deref()
            && !matches!(format, Some(ResponseType::Json))
        {
            self.selector(&format!("{path}.remove"), remove, format);
        }
        self.template(&format!("{path}.text"), block.text.as_deref().unwrap_or(""));
        self.template(
            &format!("{path}.default"),
            block.default.as_deref().unwrap_or(""),
        );
        for (index, (key, value)) in block.case.iter().enumerate() {
            if key != "*" && !key.is_empty() && !matches!(format, Some(ResponseType::Json)) {
                self.selector(&format!("{path}.case[{index}]"), key, format);
            }
            self.template(&format!("{path}.case[{index}].value"), value);
        }
        for (index, filter) in block.filters.iter().enumerate() {
            self.filter(&format!("{path}.filters[{index}]"), filter);
        }
    }

    fn selector_field(&mut self, path: &str, field: &SelectorField) {
        if let Some(selector) = field.selector.as_deref() {
            self.selector(path, selector, None);
        }
        for (index, filter) in field.filters.iter().enumerate() {
            self.filter(&format!("{path}.filters[{index}]"), filter);
        }
    }

    fn filter(&mut self, path: &str, filter: &Filter) {
        let Some(args) = &filter.args else {
            return;
        };
        match args {
            FilterArgs::Single(arg) => self.filter_arg(&format!("{path}.args"), arg),
            FilterArgs::List(items) => {
                for (index, arg) in items.iter().enumerate() {
                    self.filter_arg(&format!("{path}.args[{index}]"), arg);
                }
            }
        }
    }

    fn filter_arg(&mut self, path: &str, arg: &FilterArg) {
        if let FilterArg::Text(text) = arg {
            self.template(path, text);
        }
    }

    fn headers(&mut self, path: &str, headers: &indexmap::IndexMap<String, Vec<String>>) {
        let mut connection_headers: BTreeSet<String> = BTreeSet::new();
        if let Some((_, values)) = headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("connection"))
        {
            for value in values {
                for token in value.split(',') {
                    let token = token.trim().to_ascii_lowercase();
                    if !token.is_empty() {
                        connection_headers.insert(token);
                    }
                }
            }
        }
        for (name, values) in headers {
            let lower = name.to_ascii_lowercase();
            if FORBIDDEN_HEADERS.contains(&lower.as_str()) || connection_headers.contains(&lower) {
                self.push(
                    FEATURE_FORBIDDEN_HEADER,
                    format!("{path}.{name}"),
                    format!("header `{name}` is refused by the engine"),
                );
            }
            for (index, value) in values.iter().enumerate() {
                self.template(&format!("{path}.{name}[{index}]"), value);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn yaml(id: &str, extra: &str) -> String {
        format!(
            r#"id: {id}
name: {id}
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
{extra}
search:
  path: search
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
        )
    }

    fn report_of(definitions: &[&str]) -> SupportReport {
        let dir = tempfile::tempdir().unwrap();
        for (index, text) in definitions.iter().enumerate() {
            std::fs::write(dir.path().join(format!("{index}.yml")), text).unwrap();
        }
        support_report_folder(dir.path()).unwrap()
    }

    #[test]
    fn supported_definition_has_no_unsupported_feature() {
        let report = report_of(&[&yaml("plain", "")]);
        let entry = report.get("plain").unwrap();
        assert!(entry.supported, "{:?}", entry.unsupported);
        assert!(entry.unsupported.is_empty());
        assert_eq!(report.summary.supported, 1);
    }

    #[test]
    fn report_lists_login_captcha_download_and_forbidden_headers() {
        let extra = r#"login:
  path: login
  captcha:
    type: image
    selector: img.captcha
    input: captcha
  headers:
    Cookie: ["session=1"]
download:
  selectors:
    - selector: a.download
      attribute: href
"#;
        let report = report_of(&[&yaml("private", extra)]);
        let entry = report.get("private").unwrap();
        assert!(!entry.supported);
        let codes: Vec<&str> = entry
            .unsupported
            .iter()
            .map(|feature| feature.code.as_str())
            .collect();
        assert!(codes.contains(&FEATURE_LOGIN), "{codes:?}");
        assert!(codes.contains(&FEATURE_CAPTCHA), "{codes:?}");
        assert!(codes.contains(&FEATURE_DOWNLOAD_RESOLUTION), "{codes:?}");
        assert!(codes.contains(&FEATURE_FORBIDDEN_HEADER), "{codes:?}");
        assert!(report.summary.by_feature.contains_key(FEATURE_LOGIN));
    }

    #[test]
    fn report_lists_selector_template_encoding_and_json_rows_remove() {
        let definition = r#"id: broken
name: Broken
description: A broken definition
language: en-US
type: public
encoding: no-such-encoding
links:
  - https://example.test/
caps:
  categories:
    '1': Movies
  modes:
    search: [q]
search:
  paths:
    - path: "search"
      response:
        type: json
  rows:
    selector: "data:not(a"
    remove: "bad"
  fields:
    category:
      text: "1"
    title:
      selector: "data.name"
      filters:
        - name: re_replace
          args: ["x", "{{ unknown }"]
    size:
      text: "1"
    seeders:
      text: "1"
    download:
      text: "download"
"#;
        let report = report_of(&[definition]);
        let entry = report.get("broken").unwrap();
        let codes: Vec<&str> = entry
            .unsupported
            .iter()
            .map(|feature| feature.code.as_str())
            .collect();
        assert!(codes.contains(&FEATURE_ENCODING), "{codes:?}");
        assert!(codes.contains(&FEATURE_SELECTOR), "{codes:?}");
        assert!(codes.contains(&FEATURE_TEMPLATE), "{codes:?}");
        assert!(codes.contains(&FEATURE_ROWS_REMOVE_JSON), "{codes:?}");
    }

    #[test]
    fn report_lists_a_file_that_fails_to_parse() {
        let report = report_of(&[&yaml("good", ""), "id: [unclosed"]);
        assert_eq!(report.summary.total, 2);
        let failed: Vec<&DefinitionSupport> = report
            .definitions
            .iter()
            .filter(|entry| !entry.supported)
            .collect();
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].unsupported[0].code, FEATURE_PARSE);
    }

    #[test]
    fn regression_fails_when_a_supported_definition_stops_being_supported() {
        let before = report_of(&[&yaml("supported", "")]);
        let baseline = SupportBaseline::from_report(&before, "commit", "sha256");
        assert!(baseline.regressions(&before).is_empty());

        let broken =
            yaml("supported", "").replace("selector: a.title", "selector: \"div:unknown\"");
        let after = report_of(&[&broken]);
        let regressions = baseline.regressions(&after);
        assert_eq!(regressions.len(), 1);
        assert_eq!(regressions[0].id, "supported");
        assert!(
            regressions[0]
                .features
                .iter()
                .any(|feature| feature.starts_with("selector @")),
            "{:?}",
            regressions[0].features
        );
    }

    #[test]
    fn regression_allows_a_feature_to_become_supported() {
        let before = report_of(&[&yaml("private", "login:\n  path: login\n")]);
        let baseline = SupportBaseline::from_report(&before, "commit", "sha256");
        let after = report_of(&[&yaml("private", "")]);
        assert!(baseline.regressions(&after).is_empty());
    }

    #[test]
    fn report_marks_missing_search_paths_and_rows_selector_unsupported() {
        let no_paths = yaml("nopaths", "").replace("  path: search\n", "  paths: []\n");
        let report = report_of(&[&no_paths]);
        let entry = report.get("nopaths").unwrap();
        assert!(!entry.supported);
        assert!(
            entry
                .unsupported
                .iter()
                .any(|feature| feature.code == FEATURE_SEARCH_PATHS),
            "{:?}",
            entry.unsupported
        );

        let missing_selector = yaml("norows", "").replace("    selector: \"table tr\"\n", "");
        let report = report_of(&[&missing_selector]);
        let entry = report.get("norows").unwrap();
        assert!(!entry.supported);
        assert!(
            entry
                .unsupported
                .iter()
                .any(|feature| feature.code == FEATURE_SELECTOR
                    && feature.path == "search.rows.selector"),
            "{:?}",
            entry.unsupported
        );

        let optional_missing = yaml("optionalrows", "").replace(
            "  rows:\n    selector: \"table tr\"\n",
            "  rows:\n    optional: true\n",
        );
        let report = report_of(&[&optional_missing]);
        let entry = report.get("optionalrows").unwrap();
        assert!(entry.supported, "{:?}", entry.unsupported);
    }

    #[test]
    fn report_marks_a_blank_json_rows_selector_unsupported() {
        let json = yaml("blankjson", "").replace(
            "  path: search\n  rows:\n    selector: \"table tr\"\n",
            "  paths:\n    - path: search\n      response:\n        type: json\n  rows:\n    selector: \"   \"\n",
        );
        let report = report_of(&[&json]);
        let entry = report.get("blankjson").unwrap();
        assert!(!entry.supported);
        assert!(
            entry
                .unsupported
                .iter()
                .any(|feature| feature.code == FEATURE_SELECTOR
                    && feature.path == "search.paths[0].rows.selector"),
            "{:?}",
            entry.unsupported
        );
    }

    #[test]
    fn regression_reports_a_missing_definition() {
        let before = report_of(&[&yaml("one", ""), &yaml("two", "")]);
        let baseline = SupportBaseline::from_report(&before, "commit", "sha256");
        let after = report_of(&[&yaml("one", "")]);
        let regressions = baseline.regressions(&after);
        assert_eq!(regressions.len(), 1);
        assert_eq!(regressions[0].id, "two");
    }
}
