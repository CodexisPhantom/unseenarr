//! Tracker definition fixtures: recorded request, saved response and expected
//! releases (issue #715).
//!
//! A fixture is one directory with `definition.yml`, `fixture.json` and the
//! saved response body. The request is data only; tests replay the saved
//! response through [`ResponseReader`] and compare the releases with the
//! expected rows. No test contacts a live tracker.

use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Datelike, FixedOffset};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::model::Definition;
use crate::parse::parse_definition;
use crate::response::{ReadResponse, ResponseError, ResponseReader};
use crate::schema::SchemaVersion;
use crate::template::{TemplateContext, Today};

/// Metadata file inside a fixture directory.
pub const FIXTURE_JSON: &str = "fixture.json";
/// Definition file inside a fixture directory.
pub const DEFINITION_YAML: &str = "definition.yml";

fn default_schema_version() -> u32 {
    11
}

/// One recorded tracker request. The harness records it and never sends it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FixtureRequest {
    /// HTTP method.
    pub method: String,
    /// Request URL, with secrets replaced by the recorder.
    pub url: String,
    /// Request headers, with secrets replaced by the recorder.
    #[serde(default)]
    pub headers: IndexMap<String, String>,
    /// Request body, when the request has one.
    #[serde(default)]
    pub body: Option<String>,
}

/// Template variables used while reading the saved response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FixtureContext {
    /// `.Keywords`.
    #[serde(default)]
    pub keywords: String,
    /// `.Query.<name>` values.
    #[serde(default)]
    pub query: IndexMap<String, String>,
    /// `.Config.<name>` values.
    #[serde(default)]
    pub config: IndexMap<String, String>,
    /// `.Categories`.
    #[serde(default)]
    pub categories: Vec<String>,
    /// Fixed reference time for date filters, RFC 3339.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub now: Option<String>,
}

/// The saved response metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FixtureResponse {
    /// Response body file in the same directory.
    pub file: String,
    /// HTTP status of the recorded response.
    #[serde(default = "default_status")]
    pub status: u16,
    /// Content type of the recorded response.
    #[serde(default)]
    pub content_type: String,
}

fn default_status() -> u16 {
    200
}

/// One row skipped while reading a response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExpectedSkippedRow {
    /// Zero based candidate row index.
    pub row_index: usize,
    /// Field that failed, or none for a row filter.
    #[serde(default)]
    pub field: Option<String>,
    /// Why the row was skipped.
    pub reason: String,
}

/// An expected read error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExpectedError {
    /// Field or row block that failed.
    #[serde(default)]
    pub field: Option<String>,
    /// Filter that failed.
    #[serde(default)]
    pub filter: Option<String>,
    /// Exact error reason.
    pub reason: String,
}

/// Expected releases and counters for one fixture.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FixtureExpected {
    /// Expected rows, each a map of field names to values in file order.
    #[serde(default)]
    pub rows: Vec<IndexMap<String, String>>,
    /// Expected skipped rows.
    #[serde(default)]
    pub skipped_rows: Vec<ExpectedSkippedRow>,
    /// Expected dropped row count.
    #[serde(default)]
    pub dropped_rows: usize,
    /// Expected reported result count.
    #[serde(default)]
    pub total_count: Option<i64>,
    /// Expected read error instead of releases.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ExpectedError>,
}

impl FixtureExpected {
    /// Takes the expected value from an actual response.
    #[must_use]
    pub fn from_response(response: &ReadResponse) -> Self {
        Self {
            rows: response
                .rows
                .iter()
                .map(|row| {
                    let fields: IndexMap<String, String> = row
                        .fields
                        .iter()
                        .map(|(name, value)| (name.clone(), value.clone()))
                        .collect();
                    fields
                })
                .collect(),
            skipped_rows: response
                .skipped_rows
                .iter()
                .map(|row| ExpectedSkippedRow {
                    row_index: row.row_index,
                    field: row.field.clone(),
                    reason: row.reason.clone(),
                })
                .collect(),
            dropped_rows: response.dropped_rows,
            total_count: response.total_count,
            error: None,
        }
    }

    /// Takes the expected value from a read error.
    #[must_use]
    pub fn from_error(error: &ResponseError) -> Self {
        Self {
            error: Some(ExpectedError {
                field: error.field.clone(),
                filter: error.filter.clone(),
                reason: error.reason.clone(),
            }),
            ..Self::default()
        }
    }
}

/// The metadata JSON of one fixture directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FixtureSpec {
    /// What the fixture covers.
    #[serde(default)]
    pub description: String,
    /// Definition schema version.
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    /// Recorded request data.
    pub request: FixtureRequest,
    /// Template variables for reading the response.
    #[serde(default)]
    pub context: FixtureContext,
    /// Saved response metadata.
    pub response: FixtureResponse,
    /// Search path index the response belongs to.
    #[serde(default)]
    pub path: usize,
    /// Expected releases or error.
    #[serde(default)]
    pub expected: FixtureExpected,
}

/// One loaded fixture ready to run against the response reader.
#[derive(Debug, Clone)]
pub struct LoadedFixture {
    /// Fixture directory.
    pub dir: PathBuf,
    /// Fixture directory name.
    pub name: String,
    /// Parsed metadata.
    pub spec: FixtureSpec,
    /// Parsed definition.
    pub definition: Definition,
    /// Saved response body bytes.
    pub body: Vec<u8>,
    context: TemplateContext,
    now: Option<DateTime<FixedOffset>>,
}

impl LoadedFixture {
    /// Loads one fixture directory.
    pub fn load(dir: &Path) -> Result<Self, String> {
        let name = dir
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("fixture")
            .to_owned();
        let spec_path = dir.join(FIXTURE_JSON);
        let spec_text = fs::read_to_string(&spec_path)
            .map_err(|error| format!("{}: cannot read {FIXTURE_JSON}: {error}", dir.display()))?;
        let spec: FixtureSpec = serde_json::from_str(&spec_text)
            .map_err(|error| format!("{}: invalid {FIXTURE_JSON}: {error}", dir.display()))?;
        if spec.request.method.trim().is_empty() {
            return Err(format!("{name}: request method is empty"));
        }
        url::Url::parse(&spec.request.url)
            .map_err(|error| format!("{name}: invalid request url: {error}"))?;
        let schema = SchemaVersion::from_number(spec.schema_version)
            .map_err(|error| format!("{name}: {error}"))?;
        let definition_path = dir.join(DEFINITION_YAML);
        let definition_text = fs::read_to_string(&definition_path).map_err(|error| {
            format!("{}: cannot read {DEFINITION_YAML}: {error}", dir.display())
        })?;
        let definition = parse_definition(DEFINITION_YAML, schema, &definition_text)
            .map_err(|error| format!("{name}: {error}"))?;
        let response_path = response_path(dir, &spec.response.file)?;
        let body = fs::read(&response_path).map_err(|error| {
            format!(
                "{}: cannot read {}: {error}",
                dir.display(),
                spec.response.file
            )
        })?;
        let now = match spec.context.now.as_deref() {
            Some(text) => Some(
                DateTime::parse_from_rfc3339(text)
                    .map_err(|error| format!("{name}: invalid context.now: {error}"))?,
            ),
            None => None,
        };
        let mut context = TemplateContext::new();
        for (key, value) in &spec.context.config {
            context.set_config(key.clone(), value.clone());
        }
        for (key, value) in &spec.context.query {
            context.set_query(key.clone(), value.clone());
        }
        context.keywords.clone_from(&spec.context.keywords);
        context.categories.clone_from(&spec.context.categories);
        if let Some(now) = now {
            context.today = Today::new(now.year().to_string());
        }
        Ok(Self {
            dir: dir.to_path_buf(),
            name,
            spec,
            definition,
            body,
            context,
            now,
        })
    }

    /// Reads the saved response through the definition's row and field engine.
    pub fn read(&self) -> Result<ReadResponse, ResponseError> {
        let path = self
            .definition
            .search
            .paths
            .get(self.spec.path)
            .ok_or_else(|| ResponseError {
                definition: self.definition.id.clone(),
                field: None,
                filter: None,
                reason: format!(
                    "fixture path index {} is out of range (definition has {})",
                    self.spec.path,
                    self.definition.search.paths.len()
                ),
            })?;
        let mut reader = ResponseReader::new(&self.definition, &self.context);
        if let Some(now) = self.now {
            reader = reader.with_now(now);
        }
        reader.read_search_path(path, &self.body)
    }

    /// Runs the fixture and compares the result with its expected value.
    pub fn check(&self) -> Result<(), String> {
        match (&self.spec.expected.error, self.read()) {
            (Some(expected), Err(error)) => {
                let actual = ExpectedError {
                    field: error.field.clone(),
                    filter: error.filter.clone(),
                    reason: error.reason.clone(),
                };
                if *expected == actual {
                    Ok(())
                } else {
                    Err(format!(
                        "{}: expected error {expected:?}, got {actual:?}",
                        self.name
                    ))
                }
            }
            (Some(expected), Ok(response)) => Err(format!(
                "{}: expected error {expected:?}, got {} rows",
                self.name,
                response.rows.len()
            )),
            (None, Err(error)) => Err(format!("{}: unexpected error: {error}", self.name)),
            (None, Ok(response)) => {
                let actual = FixtureExpected::from_response(&response);
                if actual == self.spec.expected {
                    Ok(())
                } else {
                    Err(format!(
                        "{}: expected releases do not match\n expected: {}\n actual: {}",
                        self.name,
                        pretty(&self.spec.expected),
                        pretty(&actual)
                    ))
                }
            }
        }
    }
}

fn pretty<T: Serialize>(value: &T) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "<unprintable>".to_owned())
}

fn response_path(dir: &Path, file: &str) -> Result<PathBuf, String> {
    let path = Path::new(file);
    let mut components = path.components();
    let single_file = matches!(
        (components.next(), components.next()),
        (Some(std::path::Component::Normal(_)), None)
    );
    if !single_file || file == FIXTURE_JSON || file == DEFINITION_YAML {
        return Err(format!(
            "{}: response.file must be a plain file name",
            dir.display()
        ));
    }
    Ok(dir.join(path))
}

/// Lists the fixture directories under a root, sorted by path.
pub fn fixture_dirs(root: &Path) -> Result<Vec<PathBuf>, String> {
    let entries =
        fs::read_dir(root).map_err(|error| format!("cannot read {}: {error}", root.display()))?;
    let mut dirs = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| format!("cannot read {}: {error}", root.display()))?;
        let path = entry.path();
        if path.is_dir() && path.join(FIXTURE_JSON).is_file() {
            dirs.push(path);
        }
    }
    dirs.sort();
    Ok(dirs)
}

fn select_dirs(path: &Path) -> Result<Vec<PathBuf>, String> {
    if path.join(FIXTURE_JSON).is_file() {
        Ok(vec![path.to_path_buf()])
    } else {
        fixture_dirs(path)
    }
}

/// Checks one fixture directory or every fixture under a root.
///
/// # Errors
///
/// Returns every mismatch joined into one message.
pub fn check_fixtures(path: &Path) -> Result<usize, String> {
    let dirs = select_dirs(path)?;
    if dirs.is_empty() {
        return Err(format!("no fixtures found under {}", path.display()));
    }
    let mut checked = 0_usize;
    let mut failures = Vec::new();
    for dir in dirs {
        match LoadedFixture::load(&dir).and_then(|fixture| fixture.check()) {
            Ok(()) => checked += 1,
            Err(error) => failures.push(error),
        }
    }
    if failures.is_empty() {
        Ok(checked)
    } else {
        Err(failures.join("\n"))
    }
}

/// Replaces the `expected` section of each fixture with the current result.
pub fn write_expected(path: &Path) -> Result<usize, String> {
    let dirs = select_dirs(path)?;
    if dirs.is_empty() {
        return Err(format!("no fixtures found under {}", path.display()));
    }
    let mut updated = 0_usize;
    for dir in dirs {
        let fixture = LoadedFixture::load(&dir)?;
        let expected = match fixture.read() {
            Ok(response) => FixtureExpected::from_response(&response),
            Err(error) => FixtureExpected::from_error(&error),
        };
        let spec_path = dir.join(FIXTURE_JSON);
        let text = fs::read_to_string(&spec_path)
            .map_err(|error| format!("{}: {error}", spec_path.display()))?;
        let mut value: Value = serde_json::from_str(&text)
            .map_err(|error| format!("{}: {error}", spec_path.display()))?;
        let object = value
            .as_object_mut()
            .ok_or_else(|| format!("{}: expected a JSON object", spec_path.display()))?;
        object.insert(
            "expected".to_owned(),
            serde_json::to_value(&expected)
                .map_err(|error| format!("{}: {error}", spec_path.display()))?,
        );
        let mut output = serde_json::to_string_pretty(&value)
            .map_err(|error| format!("{}: {error}", spec_path.display()))?;
        output.push('\n');
        fs::write(&spec_path, output)
            .map_err(|error| format!("{}: {error}", spec_path.display()))?;
        updated += 1;
    }
    Ok(updated)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/definition_fixtures")
    }

    #[test]
    fn recorded_definition_fixtures_match_expected_releases() {
        let root = fixture_root();
        let checked = check_fixtures(&root).unwrap();
        assert!(
            checked >= 5,
            "expected the recorded fixtures, checked {checked}"
        );
    }

    #[test]
    fn a_fixture_mismatch_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let source = fixture_root().join("html_tracker");
        for entry in fs::read_dir(&source).unwrap() {
            let entry = entry.unwrap();
            fs::copy(entry.path(), dir.path().join(entry.file_name())).unwrap();
        }
        let spec_path = dir.path().join(FIXTURE_JSON);
        let mut spec: FixtureSpec =
            serde_json::from_str(&fs::read_to_string(&spec_path).unwrap()).unwrap();
        spec.expected.rows[0].insert("title".to_owned(), "Wrong".to_owned());
        fs::write(&spec_path, serde_json::to_string_pretty(&spec).unwrap()).unwrap();
        let error = check_fixtures(dir.path()).unwrap_err();
        assert!(error.contains("expected releases do not match"), "{error}");
    }

    #[test]
    fn oversized_response_fixture_hits_the_size_limit() {
        let dir = tempfile::tempdir().unwrap();
        let source = fixture_root().join("html_tracker");
        fs::copy(
            source.join(DEFINITION_YAML),
            dir.path().join(DEFINITION_YAML),
        )
        .unwrap();
        let mut spec: FixtureSpec =
            serde_json::from_str(&fs::read_to_string(source.join(FIXTURE_JSON)).unwrap()).unwrap();
        spec.response.file = "response.html".to_owned();
        spec.expected = FixtureExpected::from_error(&ResponseError {
            definition: "htmlfixture".to_owned(),
            field: None,
            filter: None,
            reason: format!(
                "response exceeds {} bytes",
                unseenarr_core::http::MAX_RESPONSE_BYTES
            ),
        });
        fs::write(
            dir.path().join(FIXTURE_JSON),
            serde_json::to_string_pretty(&spec).unwrap(),
        )
        .unwrap();
        fs::write(
            dir.path().join("response.html"),
            vec![b' '; unseenarr_core::http::MAX_RESPONSE_BYTES + 1],
        )
        .unwrap();
        LoadedFixture::load(dir.path()).unwrap().check().unwrap();
    }

    #[test]
    fn write_expected_updates_only_the_expected_section() {
        let dir = tempfile::tempdir().unwrap();
        let source = fixture_root().join("html_tracker");
        for entry in fs::read_dir(&source).unwrap() {
            let entry = entry.unwrap();
            fs::copy(entry.path(), dir.path().join(entry.file_name())).unwrap();
        }
        let spec_path = dir.path().join(FIXTURE_JSON);
        let before: Value = serde_json::from_str(&fs::read_to_string(&spec_path).unwrap()).unwrap();
        let mut broken = before.clone();
        broken["expected"]["rows"] = serde_json::json!([]);
        fs::write(&spec_path, serde_json::to_string_pretty(&broken).unwrap()).unwrap();
        assert!(write_expected(dir.path()).is_ok());
        let after: Value = serde_json::from_str(&fs::read_to_string(&spec_path).unwrap()).unwrap();
        assert_eq!(after["expected"], before["expected"]);
        assert_eq!(after["request"], before["request"]);
    }

    #[test]
    fn a_fixture_with_an_unknown_field_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let source = fixture_root().join("html_tracker");
        fs::copy(
            source.join(DEFINITION_YAML),
            dir.path().join(DEFINITION_YAML),
        )
        .unwrap();
        fs::copy(
            source.join("response.html"),
            dir.path().join("response.html"),
        )
        .unwrap();
        let mut spec: Value =
            serde_json::from_str(&fs::read_to_string(source.join(FIXTURE_JSON)).unwrap()).unwrap();
        spec["unexpected"] = serde_json::json!(true);
        fs::write(
            dir.path().join(FIXTURE_JSON),
            serde_json::to_string_pretty(&spec).unwrap(),
        )
        .unwrap();
        let error = LoadedFixture::load(dir.path()).unwrap_err();
        assert!(error.contains("unknown field"), "{error}");
    }
}
