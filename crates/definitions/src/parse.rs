//! Entry points that turn definition bytes into a validated model.

use std::collections::HashMap;
use std::fmt;
use std::fs::File;
use std::io::Read;
use std::path::Path;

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
// anchors or aliases, so reject them before deserializing. A parser migration
// must keep this memory bound.
fn reject_yaml_anchors_and_aliases(file: &str, text: &str) -> Result<(), DefinitionError> {
    YamlScan::new(text).run(file)
}

struct YamlScan<'a> {
    bytes: &'a [u8],
    index: usize,
    line: usize,
    flow_depth: usize,
    node_start: bool,
    at_line_start: bool,
    line_indent: usize,
    plain_continuation: Option<usize>,
}

impl<'a> YamlScan<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            bytes: text.as_bytes(),
            index: 0,
            line: 1,
            flow_depth: 0,
            node_start: true,
            at_line_start: true,
            line_indent: 0,
            plain_continuation: None,
        }
    }

    fn run(mut self, file: &str) -> Result<(), DefinitionError> {
        while self.index < self.bytes.len() {
            let byte = self.bytes[self.index];
            if byte == b'\r' {
                self.index += 1;
                continue;
            }
            if byte == b'\n' {
                self.line += 1;
                self.index += 1;
                self.at_line_start = true;
                self.node_start = true;
                continue;
            }
            if self.at_line_start {
                self.at_line_start = false;
                let line_start = self.index;
                let mut cursor = line_start;
                while cursor < self.bytes.len() && self.bytes[cursor] == b' ' {
                    cursor += 1;
                }
                let indent = cursor - line_start;
                self.line_indent = indent;
                let next = self.bytes.get(cursor).copied();
                if matches!(next, None | Some(b'\n' | b'\r' | b'#')) {
                    self.index = cursor;
                    if next == Some(b'#') {
                        self.plain_continuation = None;
                    }
                    self.node_start = false;
                    continue;
                }
                if indent == 0 && next == Some(b'%') {
                    self.plain_continuation = None;
                    self.skip_to_line_end();
                    continue;
                }
                if indent == 0 && self.is_document_marker(cursor) {
                    self.plain_continuation = None;
                    self.index = cursor + 3;
                    self.node_start = true;
                    continue;
                }
                if let Some(base) = self.plain_continuation
                    && indent > base
                {
                    self.index = cursor;
                    self.node_start = false;
                    self.scan_plain_scalar();
                    continue;
                }
                self.plain_continuation = None;
                self.index = cursor;
                self.node_start = true;
                continue;
            }
            if matches!(byte, b' ' | b'\t') {
                self.index += 1;
                continue;
            }
            if byte == b'#' {
                self.plain_continuation = None;
                self.skip_to_line_end();
                continue;
            }
            if matches!(byte, b'&' | b'*') && self.node_start {
                return Err(self.indicator_error(file, byte));
            }
            match byte {
                b'"' if self.node_start => {
                    self.index += 1;
                    self.scan_double_quoted();
                    self.node_start = false;
                }
                b'\'' if self.node_start => {
                    self.index += 1;
                    self.scan_single_quoted();
                    self.node_start = false;
                }
                b'|' | b'>' if self.node_start => {
                    self.scan_block_scalar();
                }
                b'!' if self.node_start => {
                    self.index += 1;
                    while self.index < self.bytes.len()
                        && !matches!(
                            self.bytes[self.index],
                            b' ' | b'\t' | b'\n' | b'\r' | b',' | b'[' | b']' | b'{' | b'}'
                        )
                    {
                        self.index += 1;
                    }
                    self.node_start = true;
                }
                b'[' | b'{' => {
                    self.flow_depth += 1;
                    self.node_start = true;
                    self.index += 1;
                }
                b']' | b'}' => {
                    self.flow_depth = self.flow_depth.saturating_sub(1);
                    self.node_start = false;
                    self.index += 1;
                }
                b',' if self.flow_depth > 0 => {
                    self.node_start = true;
                    self.index += 1;
                }
                b':' => {
                    self.index += 1;
                    let next = self.bytes.get(self.index).copied();
                    let separator = next
                        .is_none_or(|byte| matches!(byte, b' ' | b'\t' | b'\n' | b'\r'))
                        || (self.flow_depth > 0 && matches!(next, Some(b',' | b']' | b'}')));
                    self.node_start = separator;
                    if separator {
                        self.plain_continuation = None;
                    }
                }
                b'-' | b'?' if self.node_start => {
                    let next = self.bytes.get(self.index + 1).copied();
                    if next.is_none_or(|byte| matches!(byte, b' ' | b'\t' | b'\n' | b'\r')) {
                        self.index += 1;
                        self.node_start = true;
                        self.plain_continuation = None;
                    } else {
                        self.scan_plain_scalar();
                        self.node_start = false;
                    }
                }
                _ if self.node_start => {
                    self.scan_plain_scalar();
                    self.node_start = false;
                }
                _ => {
                    self.index += 1;
                }
            }
        }
        Ok(())
    }

    fn indicator_error(&self, file: &str, indicator: u8) -> DefinitionError {
        let kind = if indicator == b'&' {
            "anchors"
        } else {
            "aliases"
        };
        DefinitionError::new(
            file,
            "",
            format!(
                "YAML {kind} are not supported; found `{}` on line {}",
                indicator as char, self.line
            ),
        )
    }

    fn skip_to_line_end(&mut self) {
        while self.index < self.bytes.len() && self.bytes[self.index] != b'\n' {
            self.index += 1;
        }
    }

    fn is_document_marker(&self, cursor: usize) -> bool {
        if cursor + 3 > self.bytes.len() {
            return false;
        }
        let marker = &self.bytes[cursor..cursor + 3];
        if marker != b"---" && marker != b"..." {
            return false;
        }
        matches!(
            self.bytes.get(cursor + 3).copied(),
            None | Some(b' ' | b'\t' | b'\n' | b'\r')
        )
    }

    fn scan_double_quoted(&mut self) {
        while self.index < self.bytes.len() {
            match self.bytes[self.index] {
                b'\\' => {
                    self.index += 1;
                    if self.index < self.bytes.len() {
                        if self.bytes[self.index] == b'\n' {
                            self.line += 1;
                        }
                        self.index += 1;
                    }
                }
                b'"' => {
                    self.index += 1;
                    break;
                }
                b'\n' => {
                    self.line += 1;
                    self.index += 1;
                }
                _ => self.index += 1,
            }
        }
    }

    fn scan_single_quoted(&mut self) {
        while self.index < self.bytes.len() {
            match self.bytes[self.index] {
                b'\'' => {
                    if self.bytes.get(self.index + 1) == Some(&b'\'') {
                        self.index += 2;
                    } else {
                        self.index += 1;
                        break;
                    }
                }
                b'\n' => {
                    self.line += 1;
                    self.index += 1;
                }
                _ => self.index += 1,
            }
        }
    }

    fn scan_plain_scalar(&mut self) {
        let mut previous_was_space = false;
        let mut ended_at_line_end = false;
        while self.index < self.bytes.len() {
            let byte = self.bytes[self.index];
            if matches!(byte, b'\n' | b'\r') {
                ended_at_line_end = true;
                break;
            }
            if self.flow_depth > 0 && matches!(byte, b',' | b'[' | b']' | b'{' | b'}') {
                break;
            }
            if byte == b':' {
                let next = self.bytes.get(self.index + 1).copied();
                let separator = next
                    .is_none_or(|byte| matches!(byte, b' ' | b'\t' | b'\n' | b'\r'))
                    || (self.flow_depth > 0 && matches!(next, Some(b',' | b']' | b'}')));
                if separator {
                    break;
                }
                previous_was_space = false;
                self.index += 1;
                continue;
            }
            if byte == b'#' && previous_was_space {
                break;
            }
            previous_was_space = matches!(byte, b' ' | b'\t');
            self.index += 1;
        }
        if ended_at_line_end {
            self.plain_continuation.get_or_insert(self.line_indent);
        } else {
            self.plain_continuation = None;
        }
    }

    fn scan_block_scalar(&mut self) {
        let header_indent = self.line_indent;
        self.plain_continuation = None;
        self.skip_to_line_end();
        if self.index >= self.bytes.len() {
            self.at_line_start = true;
            self.node_start = true;
            return;
        }
        self.line += 1;
        self.index += 1;
        loop {
            if self.index >= self.bytes.len() {
                break;
            }
            let line_start = self.index;
            let mut cursor = line_start;
            while cursor < self.bytes.len() && self.bytes[cursor] == b' ' {
                cursor += 1;
            }
            let indent = cursor - line_start;
            if cursor >= self.bytes.len() {
                self.index = cursor;
                break;
            }
            if self.bytes[cursor] == b'\n' {
                self.line += 1;
                self.index = cursor + 1;
                continue;
            }
            if self.bytes[cursor] == b'\r' && self.bytes.get(cursor + 1) == Some(&b'\n') {
                self.line += 1;
                self.index = cursor + 2;
                continue;
            }
            if indent <= header_indent {
                self.index = line_start;
                self.at_line_start = true;
                self.node_start = true;
                return;
            }
            self.index = cursor;
            self.skip_to_line_end();
            if self.index >= self.bytes.len() {
                break;
            }
            self.line += 1;
            self.index += 1;
        }
        self.at_line_start = true;
        self.node_start = true;
    }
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
