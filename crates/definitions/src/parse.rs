//! Entry points that turn definition bytes into a validated model.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use saphyr_parser::{Event, Parser, ScanError};

use crate::model::{Definition, Filter, SelectorBlock, SelectorField};
use crate::schema::SchemaVersion;

/// The largest definition file the parser accepts, as set in ADR 0016.
pub const MAX_DEFINITION_BYTES: usize = 256 * 1024;

/// A definition that could not be read, parsed or validated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefinitionError {
    /// The file name or label supplied by the caller.
    pub file: String,
    /// The YAML path of the failing value, empty for a file level error.
    pub path: String,
    /// What is wrong.
    pub reason: String,
}

impl DefinitionError {
    pub(crate) fn new(
        file: impl Into<String>,
        path: impl Into<String>,
        reason: impl Into<String>,
    ) -> Self {
        Self {
            file: file.into(),
            path: path.into(),
            reason: reason.into(),
        }
    }
}

impl fmt::Display for DefinitionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.file.is_empty() {
            f.write_str(&self.file)?;
            if !self.path.is_empty() {
                f.write_str(": ")?;
                f.write_str(&self.path)?;
            }
            f.write_str(": ")?;
        } else if !self.path.is_empty() {
            f.write_str(&self.path)?;
            f.write_str(": ")?;
        }
        f.write_str(&self.reason)
    }
}

impl std::error::Error for DefinitionError {}

fn too_large() -> String {
    format!("definition file exceeds the {MAX_DEFINITION_BYTES} byte limit")
}

fn file_label(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// Best-effort definition id of a file that failed validation, taken from
/// its YAML when a top-level `id` string is readable.
pub(crate) fn definition_id_hint(bytes: &[u8]) -> Option<String> {
    if bytes.len() > MAX_DEFINITION_BYTES {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    reject_yaml_anchors_and_aliases("", text).ok()?;
    let value: serde_yaml::Value = serde_yaml::from_str(text).ok()?;
    value.get("id")?.as_str().map(str::to_owned)
}

/// Parses a definition from UTF-8 text with the chosen schema version.
pub fn parse_definition(
    file: &str,
    schema: SchemaVersion,
    definition: &str,
) -> Result<Definition, DefinitionError> {
    parse_definition_bytes(file, schema, definition.as_bytes())
}

/// Parses a definition from raw bytes, checking the file size and UTF-8 first.
pub fn parse_definition_bytes(
    file: &str,
    schema: SchemaVersion,
    bytes: &[u8],
) -> Result<Definition, DefinitionError> {
    if bytes.len() > MAX_DEFINITION_BYTES {
        return Err(DefinitionError::new(file, "", too_large()));
    }
    let text = std::str::from_utf8(bytes).map_err(|error| {
        DefinitionError::new(
            file,
            "",
            format!("definition file is not valid UTF-8: {error}"),
        )
    })?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    reject_yaml_anchors_and_aliases(file, text)?;
    let deserializer = serde_yaml::Deserializer::from_str(text);
    let parsed: Result<Definition, _> = serde_path_to_error::deserialize(deserializer);
    let mut definition = match parsed {
        Ok(definition) => definition,
        Err(error) => return Err(serde_error(file, &error)),
    };
    definition.schema_version = schema;
    if schema == SchemaVersion::V11 {
        check_v11_filters(file, &definition)?;
    }
    Ok(definition)
}

/// Reads and parses one definition file.
///
/// The file is read through a limit of [`MAX_DEFINITION_BYTES`] plus one byte,
/// so a very large file fails before it is loaded or parsed.
pub fn parse_definition_file(
    path: &Path,
    schema: SchemaVersion,
) -> Result<Definition, DefinitionError> {
    let file = file_label(path);
    let handle = File::open(path).map_err(|error| {
        DefinitionError::new(
            file.clone(),
            "",
            format!("cannot open definition file: {error}"),
        )
    })?;
    let mut limited = handle.take(MAX_DEFINITION_BYTES as u64 + 1);
    let mut bytes = Vec::new();
    limited.read_to_end(&mut bytes).map_err(|error| {
        DefinitionError::new(
            file.clone(),
            "",
            format!("cannot read definition file: {error}"),
        )
    })?;
    if bytes.len() > MAX_DEFINITION_BYTES {
        return Err(DefinitionError::new(file, "", too_large()));
    }
    parse_definition_bytes(&file, schema, &bytes)
}

// serde_yaml 0.9.34+deprecated caps repetition but not alias expansion, so a
// small file can allocate gigabytes. The pinned Prowlarr definitions use no
// anchors or aliases, so reject them before deserializing. Walk parser events
// without building a document tree so this check stays bounded by the input
// size. A parser migration must keep this memory bound.
fn reject_yaml_anchors_and_aliases(file: &str, text: &str) -> Result<(), DefinitionError> {
    // libyaml ends lines and comments at CR, U+0085, U+2028 and U+2029, while
    // saphyr follows YAML 1.2 and ends them only at CR and LF. Normalize the
    // guard input to libyaml's line structure so neither parser can hide an
    // anchor from the other. serde_yaml still receives the original text.
    let normalized = normalize_line_breaks(text);
    let mut parser = Parser::new_from_str(&normalized);
    while let Some(event) = parser.next_event() {
        let (event, span) = match event {
            Ok(event) => event,
            Err(error) => return Err(parser_error(file, &error)),
        };
        let line = span.start.line();
        match event {
            Event::Alias(_) => return Err(alias_error(file, line)),
            Event::Scalar(_, _, anchor_id, _)
            | Event::SequenceStart(anchor_id, _)
            | Event::MappingStart(anchor_id, _)
                if anchor_id != 0 =>
            {
                return Err(anchor_error(file, line));
            }
            _ => {}
        }
    }
    Ok(())
}

fn normalize_line_breaks(text: &str) -> Cow<'_, str> {
    if !text
        .chars()
        .any(|ch| matches!(ch, '\r' | '\u{85}' | '\u{2028}' | '\u{2029}'))
    {
        return Cow::Borrowed(text);
    }
    let mut normalized = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                normalized.push('\n');
            }
            '\u{85}' | '\u{2028}' | '\u{2029}' => normalized.push('\n'),
            _ => normalized.push(ch),
        }
    }
    Cow::Owned(normalized)
}

fn anchor_error(file: &str, line: usize) -> DefinitionError {
    DefinitionError::new(
        file,
        "",
        format!("YAML anchors are not supported; found `&` on line {line}"),
    )
}

fn alias_error(file: &str, line: usize) -> DefinitionError {
    DefinitionError::new(
        file,
        "",
        format!("YAML aliases are not supported; found `*` on line {line}"),
    )
}

fn parser_error(file: &str, error: &ScanError) -> DefinitionError {
    let line = error.marker().line();
    // saphyr resolves aliases as it parses, so an alias that names no anchor
    // in the current document is reported as this scan error instead of an
    // Event::Alias.
    if error.info() == "while parsing node, found unknown anchor" {
        return alias_error(file, line);
    }
    DefinitionError::new(
        file,
        "",
        format!("invalid YAML: {} on line {line}", error.info()),
    )
}

fn serde_error(
    file: &str,
    error: &serde_path_to_error::Error<serde_yaml::Error>,
) -> DefinitionError {
    let mut path = error.path().to_string();
    if path == "." {
        path.clear();
    }
    let reason = error.inner().to_string();
    if let Some(field) = missing_field_name(&reason) {
        if path.is_empty() {
            path = field.to_owned();
        } else {
            path.push('.');
            path.push_str(field);
        }
    }
    DefinitionError::new(file, path, reason)
}

fn missing_field_name(reason: &str) -> Option<&str> {
    let rest = reason.strip_prefix("missing field `")?;
    let end = rest.find('`')?;
    Some(&rest[..end])
}

fn check_v11_filters(file: &str, definition: &Definition) -> Result<(), DefinitionError> {
    let search = &definition.search;
    check_filters(file, "search.keywordsfilters", &search.keywords_filters)?;
    check_filters(
        file,
        "search.preprocessingfilters",
        &search.preprocessing_filters,
    )?;
    let counts: HashMap<&str, usize> =
        search
            .fields
            .iter()
            .fold(HashMap::new(), |mut counts, field| {
                *counts.entry(field.name.as_str()).or_default() += 1;
                counts
            });
    let mut seen: HashMap<&str, usize> = HashMap::new();
    for field in &search.fields {
        let occurrence = seen.get(field.name.as_str()).copied().unwrap_or(0);
        seen.insert(field.name.as_str(), occurrence + 1);
        let path = if counts[field.name.as_str()] > 1 {
            format!("search.fields.{}[{occurrence}]", field.name)
        } else {
            format!("search.fields.{}", field.name)
        };
        check_selector(file, &path, &field.selector)?;
    }
    if let Some(selector) = &search.rows.dateheaders {
        check_selector(file, "search.rows.dateheaders", selector)?;
    }
    if let Some(selector) = &search.rows.count {
        check_selector(file, "search.rows.count", selector)?;
    }
    for (index, error) in search.error.iter().enumerate() {
        if let Some(selector) = &error.message {
            check_selector(file, &format!("search.error[{index}].message"), selector)?;
        }
    }
    if let Some(login) = &definition.login {
        for (index, error) in login.error.iter().enumerate() {
            if let Some(selector) = &error.message {
                check_selector(file, &format!("login.error[{index}].message"), selector)?;
            }
        }
        for (name, selector) in &login.selector_inputs {
            check_selector(file, &format!("login.selectorinputs.{name}"), selector)?;
        }
        for (name, selector) in &login.get_selector_inputs {
            check_selector(file, &format!("login.getselectorinputs.{name}"), selector)?;
        }
    }
    if let Some(download) = &definition.download {
        for (index, selector) in download.selectors.iter().enumerate() {
            check_selector(file, &format!("download.selectors[{index}]"), selector)?;
        }
        if let Some(before) = &download.before
            && let Some(selector) = &before.path_selector
        {
            check_selector_field(file, "download.before.pathselector", selector)?;
        }
        if let Some(infohash) = &download.infohash {
            if let Some(selector) = &infohash.hash {
                check_selector_field(file, "download.infohash.hash", selector)?;
            }
            if let Some(selector) = &infohash.title {
                check_selector_field(file, "download.infohash.title", selector)?;
            }
        }
    }
    Ok(())
}

fn check_selector(file: &str, path: &str, selector: &SelectorBlock) -> Result<(), DefinitionError> {
    check_filters(file, &format!("{path}.filters"), &selector.filters)
}

fn check_selector_field(
    file: &str,
    path: &str,
    selector: &SelectorField,
) -> Result<(), DefinitionError> {
    check_filters(file, &format!("{path}.filters"), &selector.filters)
}

fn check_filters(file: &str, path: &str, filters: &[Filter]) -> Result<(), DefinitionError> {
    for (index, filter) in filters.iter().enumerate() {
        if filter.name.requires_v12() {
            let filter_path = format!("{path}[{index}].name");
            let reason = format!(
                "filter `{}` is not available in schema version 11",
                filter.name.as_str()
            );
            return Err(DefinitionError::new(file, filter_path, reason));
        }
    }
    Ok(())
}
