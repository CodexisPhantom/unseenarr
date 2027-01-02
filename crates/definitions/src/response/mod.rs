//! Read rows and fields from HTML, JSON and XML tracker responses (issue #708).
//!
//! Rows and fields follow Prowlarr's Cardigann engine. Pages are decoded with
//! the definition encoding before selectors run. Limits from ADR 0016 apply:
//! a response of at most 4 MiB, 1,000 rows, 128 fields per row, 100,000
//! document nodes, depth 128 and a 2 second parse deadline.

mod html;
mod json;
mod xml;

use std::time::{Duration, Instant};

use thiserror::Error;

use chrono::{DateTime, FixedOffset};
use encoding_rs::Encoding;
use indexmap::IndexMap;
use unseenarr_core::http::MAX_RESPONSE_BYTES;

use crate::filters::{FilterEngine, FilterError, RowFilterInput, TemplateExpander};
use crate::model::{
    Definition, ErrorBlock, Field, Filter, ResponseType, SearchPath, SearchResponse, SelectorBlock,
    SelectorField,
};
use crate::template::{Template, TemplateContext, Value};

/// Most rows one response may produce. Later rows are dropped and counted.
pub const MAX_ROWS: usize = 1_000;
/// Most fields one definition may declare per row.
pub const MAX_FIELDS_PER_ROW: usize = 128;
/// Most nodes one parsed HTML or XML document may hold.
pub const MAX_DOCUMENT_NODES: usize = 100_000;
/// Deepest node nesting one parsed document may hold.
pub const MAX_DOCUMENT_DEPTH: usize = 128;
/// Default parse deadline for one response.
pub const DEFAULT_PARSE_TIMEOUT: Duration = Duration::from_secs(2);

/// The body format of a search response path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageFormat {
    /// HTML page.
    Html,
    /// JSON document.
    Json,
    /// XML document.
    Xml,
}

impl PageFormat {
    /// The format selected by a search path's `response` block.
    #[must_use]
    pub fn from_response(response: Option<&SearchResponse>) -> Self {
        match response.map(|response| response.response_type) {
            Some(ResponseType::Json) => Self::Json,
            Some(ResponseType::Xml) => Self::Xml,
            None => Self::Html,
        }
    }
}

/// A response that could not be parsed.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error(
    "{}",
    response_error_message(
        .definition.as_str(),
        .field.as_deref(),
        .filter.as_deref(),
        .reason.as_str(),
    )
)]
pub struct ResponseError {
    /// The definition id.
    pub definition: String,
    /// The field or row block that failed, when known.
    pub field: Option<String>,
    /// The filter that failed, when known.
    pub filter: Option<String>,
    /// What went wrong.
    pub reason: String,
}

fn response_error_message(
    definition: &str,
    field: Option<&str>,
    filter: Option<&str>,
    reason: &str,
) -> String {
    let mut message = String::new();
    if !definition.is_empty() {
        message.push_str(definition);
        message.push_str(": ");
    }
    if let Some(field) = field {
        message.push_str(field);
        message.push_str(": ");
    }
    if let Some(filter) = filter {
        message.push_str("filter `");
        message.push_str(filter);
        message.push_str("`: ");
    }
    message.push_str(reason);
    message
}

/// One row skipped because a required field was missing or a row was rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedRow {
    /// Zero based candidate row index.
    pub row_index: usize,
    /// The field that failed, or `None` for a row filter.
    pub field: Option<String>,
    /// Why the row was skipped.
    pub reason: String,
}

/// One release row read from a response.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParsedRow {
    /// Field values keyed by the field name from the definition, in file order.
    pub fields: IndexMap<String, String>,
}

impl ParsedRow {
    /// Reads one field by its full name, including modifiers.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&str> {
        self.fields.get(name).map(String::as_str)
    }
}

/// The rows and counters read from one response.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReadResponse {
    /// Parsed release rows.
    pub rows: Vec<ParsedRow>,
    /// Rows skipped because a required field was missing or a filter rejected them.
    pub skipped_rows: Vec<SkippedRow>,
    /// Rows dropped because the response exceeded [`MAX_ROWS`].
    pub dropped_rows: usize,
    /// The count the response reported, when a `rows.count` selector read one.
    pub total_count: Option<i64>,
}

impl ReadResponse {
    /// Number of skipped rows.
    #[must_use]
    pub fn skipped_count(&self) -> usize {
        self.skipped_rows.len()
    }
}

/// Reads the search rows of a response for one definition.
#[derive(Debug, Clone)]
pub struct ResponseReader<'a> {
    definition: &'a Definition,
    context: TemplateContext,
    query: Option<String>,
    timeout: Duration,
    now: Option<DateTime<FixedOffset>>,
}

impl<'a> ResponseReader<'a> {
    /// Creates a reader for `definition` with a request template context.
    #[must_use]
    pub fn new(definition: &'a Definition, context: &TemplateContext) -> Self {
        Self {
            definition,
            context: context.clone(),
            query: None,
            timeout: DEFAULT_PARSE_TIMEOUT,
            now: None,
        }
    }

    /// Sets the query used by the `andmatch` row filter.
    #[must_use]
    pub fn with_query(mut self, query: impl Into<String>) -> Self {
        self.query = Some(query.into());
        self
    }

    /// Sets the parse deadline.
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Sets the reference time used by relative date filters.
    #[must_use]
    pub fn with_now(mut self, now: DateTime<FixedOffset>) -> Self {
        self.now = Some(now);
        self
    }

    /// Reads one response in the given format.
    pub fn read(&self, format: PageFormat, body: &[u8]) -> Result<ReadResponse, ResponseError> {
        self.read_with_response(format, None, body)
    }

    /// Reads a single HTML value with a selector block, for download links
    /// and download-page fields. Returns `None` when the selector matches
    /// nothing.
    pub fn select_html_block(
        &self,
        block: &SelectorBlock,
        body: &[u8],
        label: &str,
    ) -> Result<Option<String>, ResponseError> {
        let (text, mut state) = self.decode_body(body)?;
        html::select_block(&mut state, &text, block, label)
    }

    /// Reads a single HTML value with a `SelectorField`.
    pub fn select_html_field(
        &self,
        field: &SelectorField,
        body: &[u8],
        label: &str,
    ) -> Result<Option<String>, ResponseError> {
        let block = SelectorBlock {
            selector: field.selector.clone(),
            attribute: field.attribute.clone(),
            optional: false,
            default: None,
            case: IndexMap::new(),
            remove: None,
            text: None,
            filters: field.filters.clone(),
        };
        self.select_html_block(&block, body, label)
    }

    /// Reads one search path's response, including its `noResultsMessage`.
    pub fn read_search_path(
        &self,
        path: &SearchPath,
        body: &[u8],
    ) -> Result<ReadResponse, ResponseError> {
        let format = PageFormat::from_response(path.response.as_ref());
        self.read_with_response(format, path.response.as_ref(), body)
    }

    fn decode_body(&self, body: &[u8]) -> Result<(String, ParseState<'_>), ResponseError> {
        let definition_id = self.definition.id.clone();
        if body.len() > MAX_RESPONSE_BYTES {
            return Err(ResponseError {
                definition: definition_id,
                field: None,
                filter: None,
                reason: format!("response exceeds {MAX_RESPONSE_BYTES} bytes"),
            });
        }
        let encoding =
            Encoding::for_label(self.definition.encoding.trim().as_bytes()).ok_or_else(|| {
                ResponseError {
                    definition: definition_id.clone(),
                    field: None,
                    filter: None,
                    reason: format!("unknown encoding `{}`", self.definition.encoding.trim()),
                }
            })?;
        let (decoded, _, _) = encoding.decode(body);
        let text = decoded.into_owned();
        let deadline = Instant::now() + self.timeout;
        let state = ParseState::new(
            self.definition,
            &self.context,
            self.query.clone(),
            deadline,
            self.now,
        );
        Ok((text, state))
    }

    /// Finds the first `search.error` block that matches a response and
    /// returns the tracker's message. An empty list checks nothing.
    pub fn find_error(
        &self,
        blocks: &[ErrorBlock],
        format: PageFormat,
        body: &[u8],
    ) -> Result<Option<String>, ResponseError> {
        if blocks.is_empty() {
            return Ok(None);
        }
        let (text, mut state) = self.decode_body(body)?;
        if text.trim().is_empty() {
            return Ok(None);
        }
        match format {
            PageFormat::Json => {
                let root = json::parse_root(&state, &text)?;
                for block in blocks {
                    if let Some(message) = json::error(&mut state, &root, block)? {
                        return Ok(Some(message));
                    }
                }
            }
            PageFormat::Xml => {
                let mut engine = xml::error_engine(&state, &text)?;
                for block in blocks {
                    if let Some(message) = xml::error(&mut state, &mut engine, block)? {
                        return Ok(Some(message));
                    }
                }
            }
            PageFormat::Html => {
                let mut engine = html::error_engine(&state, &text)?;
                for block in blocks {
                    if let Some(message) = html::error(&mut state, &mut engine, block)? {
                        return Ok(Some(message));
                    }
                }
            }
        }
        Ok(None)
    }

    fn read_with_response(
        &self,
        format: PageFormat,
        response: Option<&SearchResponse>,
        body: &[u8],
    ) -> Result<ReadResponse, ResponseError> {
        let definition_id = self.definition.id.clone();
        if self.definition.search.fields.len() > MAX_FIELDS_PER_ROW {
            return Err(ResponseError {
                definition: definition_id,
                field: Some("search.fields".to_owned()),
                filter: None,
                reason: format!("definition has more than {MAX_FIELDS_PER_ROW} fields per row"),
            });
        }
        let (text, mut state) = self.decode_body(body)?;
        let text = text.as_str();
        if format == PageFormat::Json
            && let Some(response) = response
            && let Some(message) = response.no_results_message.as_deref()
        {
            let no_results = if message.trim().is_empty() {
                text.trim().is_empty()
            } else {
                text.contains(message)
            };
            if no_results {
                return Ok(ReadResponse::default());
            }
        }
        if format == PageFormat::Json {
            return json::read(&mut state, text);
        }
        if !state.definition.search.preprocessing_filters.is_empty() {
            let context = state.base.clone();
            let filters = &state.definition.search.preprocessing_filters;
            let filtered = state.apply_filters(
                text.to_owned(),
                filters,
                &context,
                Some("search.preprocessingfilters"),
            )?;
            if format == PageFormat::Xml {
                return xml::read(&mut state, &filtered);
            }
            return html::read(&mut state, &filtered);
        }
        if format == PageFormat::Xml {
            xml::read(&mut state, text)
        } else {
            html::read(&mut state, text)
        }
    }
}

pub(super) struct ParseState<'a> {
    pub(super) definition: &'a Definition,
    pub(super) base: TemplateContext,
    query: Option<String>,
    pub(super) deadline: Instant,
    filters: FilterEngine,
}

impl<'a> ParseState<'a> {
    fn new(
        definition: &'a Definition,
        base: &TemplateContext,
        query: Option<String>,
        deadline: Instant,
        now: Option<DateTime<FixedOffset>>,
    ) -> Self {
        let mut filters = FilterEngine::new(definition.id.clone())
            .with_encoding(&definition.encoding)
            .with_deadline(deadline);
        if let Some(now) = now {
            filters = filters.with_now(now);
        }
        Self {
            definition,
            base: base.clone(),
            query,
            deadline,
            filters,
        }
    }

    pub(super) fn check_deadline(&self, field: Option<&str>) -> Result<(), ResponseError> {
        if Instant::now() >= self.deadline {
            return Err(ResponseError {
                definition: self.definition.id.clone(),
                field: field.map(str::to_owned),
                filter: None,
                reason: "parse deadline exceeded".to_owned(),
            });
        }
        Ok(())
    }

    pub(super) fn render(
        &self,
        source: &str,
        context: &TemplateContext,
        field: Option<&str>,
    ) -> Result<String, ResponseError> {
        if !source.contains("{{") {
            return Ok(source.to_owned());
        }
        let template = Template::parse(source).map_err(|error| ResponseError {
            definition: self.definition.id.clone(),
            field: field.map(str::to_owned),
            filter: None,
            reason: format!("template failed: {error}"),
        })?;
        template.render(context).map_err(|error| ResponseError {
            definition: self.definition.id.clone(),
            field: field.map(str::to_owned),
            filter: None,
            reason: format!("template failed: {error}"),
        })
    }

    pub(super) fn apply_filters(
        &mut self,
        input: String,
        filters: &[Filter],
        context: &TemplateContext,
        field: Option<&str>,
    ) -> Result<String, ResponseError> {
        if filters.is_empty() {
            return Ok(input);
        }
        self.check_deadline(field)?;
        let expander = ContextExpander(context);
        let result = match self.filters.apply_filters_with(&input, filters, &expander) {
            Ok(result) => result,
            Err(error) => return Err(self.filter_error(field, error)),
        };
        self.check_deadline(field)?;
        Ok(result)
    }

    pub(super) fn eval_text_block(
        &mut self,
        block: &SelectorBlock,
        context: &TemplateContext,
        field: &str,
    ) -> Result<Option<String>, ResponseError> {
        let Some(text) = block.text.as_deref() else {
            return Ok(None);
        };
        let rendered = self.render(text, context, Some(field))?;
        let filtered = self.apply_filters(rendered, &block.filters, context, Some(field))?;
        Ok(Some(filtered))
    }

    pub(super) fn finish_field(
        &mut self,
        row: &mut RowState,
        field: &Field,
        outcome: Option<String>,
        skipped: &mut Vec<SkippedRow>,
    ) -> Result<bool, ResponseError> {
        let full_name = field.name.as_str().to_owned();
        let base_name = field.name.base_name().to_owned();
        let optional = field_is_optional(field);
        let value = match outcome {
            Some(value) if !(optional && value.trim().is_empty()) => Some(value),
            other => {
                if other.is_none() && !optional {
                    skipped.push(SkippedRow {
                        row_index: row.index,
                        field: Some(full_name.clone()),
                        reason: format!("missing required field `{full_name}`"),
                    });
                    return Ok(false);
                }
                let Some(default) = field.selector.default.as_deref() else {
                    row.context.set_result(base_name, Value::Null);
                    return Ok(true);
                };
                let rendered = self.render(default, &row.context, Some(&full_name))?;
                if rendered.trim().is_empty() {
                    row.context.set_result(base_name, Value::Null);
                    return Ok(true);
                }
                Some(rendered)
            }
        };
        if let Some(value) = value {
            row.fields.insert(full_name, value.clone());
            row.context.set_result(base_name, value);
        }
        Ok(true)
    }

    pub(super) fn apply_row_filters(
        &mut self,
        row: &RowState,
        skipped: &mut Vec<SkippedRow>,
    ) -> Result<bool, ResponseError> {
        let filters = &self.definition.search.rows.filters;
        if filters.is_empty() {
            return Ok(true);
        }
        self.check_deadline(None)?;
        let title = row_release_text(&row.fields, "title");
        let description = row_release_text(&row.fields, "description");
        let query = self.row_query();
        let result = self.filters.apply_row_filters(
            RowFilterInput {
                title: &title,
                description: &description,
                query: query.as_deref(),
            },
            filters,
        );
        match result {
            Ok(true) => Ok(true),
            Ok(false) => {
                skipped.push(SkippedRow {
                    row_index: row.index,
                    field: None,
                    reason: "row filter rejected the row".to_owned(),
                });
                Ok(false)
            }
            Err(error) => Err(self.filter_error(Some("search.rows.filters"), error)),
        }
    }

    fn row_query(&self) -> Option<String> {
        if let Some(query) = &self.query {
            return Some(query.clone());
        }
        if let Some(Value::String(text)) = self.base.query.get("Keywords") {
            return Some(text.clone());
        }
        if let Some(Value::String(text)) = self.base.query.get("Q") {
            return Some(text.clone());
        }
        if !self.base.keywords.is_empty() {
            return Some(self.base.keywords.clone());
        }
        None
    }

    fn filter_error(&self, field: Option<&str>, error: FilterError) -> ResponseError {
        ResponseError {
            definition: self.definition.id.clone(),
            field: field.map(str::to_owned),
            filter: Some(error.filter),
            reason: error.reason,
        }
    }

    pub(super) fn selector_error(&self, field: &str, reason: impl Into<String>) -> ResponseError {
        ResponseError {
            definition: self.definition.id.clone(),
            field: Some(field.to_owned()),
            filter: None,
            reason: reason.into(),
        }
    }
}

pub(super) struct RowState {
    pub(super) index: usize,
    pub(super) fields: IndexMap<String, String>,
    pub(super) context: TemplateContext,
}

impl RowState {
    pub(super) fn new(base: &TemplateContext, index: usize) -> Self {
        let mut context = base.clone();
        context.result.clear();
        Self {
            index,
            fields: IndexMap::new(),
            context,
        }
    }

    pub(super) fn date_missing(&self) -> bool {
        row_release_text(&self.fields, "date").trim().is_empty()
    }

    pub(super) fn set_date(&mut self, value: String) {
        self.fields.insert("date".to_owned(), value.clone());
        self.context.set_result("date", value);
    }
}

struct ContextExpander<'a>(&'a TemplateContext);

impl TemplateExpander for ContextExpander<'_> {
    fn expand(&self, template: &str) -> Result<String, String> {
        let parsed = Template::parse(template).map_err(|error| error.to_string())?;
        parsed.render(self.0).map_err(|error| error.to_string())
    }
}

const OPTIONAL_FIELDS: &[&str] = &[
    "imdb",
    "imdbid",
    "tmdbid",
    "rageid",
    "tvdbid",
    "tvmazeid",
    "traktid",
    "doubanid",
    "poster",
    "banner",
    "description",
    "genre",
];

fn field_is_optional(field: &Field) -> bool {
    OPTIONAL_FIELDS.contains(&field.name.base_name())
        || field
            .name
            .modifiers()
            .any(|modifier| modifier == "optional")
        || field.selector.optional
}

/// Whether any top-level selector branch starts with `:root`, which runs the
/// query against the whole document instead of the current row.
pub(super) fn selector_uses_root(selector: &str) -> bool {
    let mut start = 0_usize;
    let mut depth = 0_i64;
    let mut quote: Option<char> = None;
    let mut chars = selector.char_indices().peekable();
    while let Some((index, character)) = chars.next() {
        if let Some(active) = quote {
            if character == '\\' {
                chars.next();
            } else if character == active {
                quote = None;
            }
            continue;
        }
        match character {
            '\\' => {
                chars.next();
            }
            '\'' | '"' => quote = Some(character),
            '(' | '[' => depth += 1,
            ')' | ']' => depth -= 1,
            ',' if depth == 0 => {
                if branch_starts_with_root(&selector[start..index]) {
                    return true;
                }
                start = index + 1;
            }
            _ => {}
        }
    }
    branch_starts_with_root(&selector[start..])
}

fn branch_starts_with_root(selector: &str) -> bool {
    let Some(rest) = selector.trim_start().strip_prefix(":root") else {
        return false;
    };
    !rest.chars().next().is_some_and(|character| {
        character.is_alphanumeric() || character == '-' || character == '_'
    })
}

pub(super) fn row_release_text(fields: &IndexMap<String, String>, base: &str) -> String {
    let mut value = String::new();
    for (name, field_value) in fields {
        let (field_base, modifiers) = name
            .split_once('|')
            .map_or((name.as_str(), ""), |(base, modifiers)| (base, modifiers));
        if field_base != base {
            continue;
        }
        if modifiers.split('|').any(|modifier| modifier == "append") {
            value.push_str(field_value);
        } else {
            value.clone_from(field_value);
        }
    }
    value
}
