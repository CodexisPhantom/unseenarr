//! Bounded Go-style template engine for Cardigann definitions (issue #706).
//!
//! Definitions use templates in paths, inputs, headers, selectors and text
//! fields. The engine supports the subset Prowlarr definitions use:
//! variables, `if`, `else`, `end`, `range`, `and`, `or`, `eq`, `ne`, `join`
//! and `re_replace`. It is not a general Go template interpreter.
//!
//! The limits from ADR 0016 apply to every parse and render: a source of at
//! most 16 KiB, output of at most 64 KiB, 10,000 evaluation steps, 1,000
//! `range` iterations and nesting depth 32. A regex pattern is at most 4 KiB
//! and compiles with `fancy-regex` limits.
//!
//! Values from the context, including `.Result` fields read from a tracker
//! page, are written as data. They are never parsed as template source.
//!
//! # Escaping
//!
//! [`Template::render_with`] can encode each substituted value with
//! [`Escape::Url`] for a raw query template or [`Escape::UrlPath`] for a path
//! template. [`url_encode`] encodes a whole rendered value for a query
//! parameter, matching Prowlarr's `WebUtility.UrlEncode`.
//!
//! [`Escape::UrlPath`] turns every `+` in the rendered output into `%20`,
//! including `+` characters in literal template text.
//!
//! # Examples
//!
//! ```
//! use definitions::{Template, TemplateContext};
//!
//! let template = Template::parse(r#"{{ if .Keywords }}q={{ .Keywords }}{{ end }}"#)?;
//! let mut context = TemplateContext::new();
//! context.keywords = "big buck bunny".to_owned();
//! context.set_config("sitelink", "https://example.test/");
//! assert_eq!(template.render(&context)?, "q=big buck bunny");
//! assert_eq!(
//!     template.render_with(&context, definitions::Escape::Url)?,
//!     "q=big+buck+bunny"
//! );
//! # Ok::<(), definitions::TemplateError>(())
//! ```

use std::collections::HashMap;
use std::fmt;

use fancy_regex::{Captures, Regex, RegexBuilder};
use indexmap::IndexMap;
use url::Url;

/// Largest template source accepted, in bytes, as set in ADR 0016.
pub const MAX_TEMPLATE_BYTES: usize = 16 * 1024;
/// Largest rendered output accepted, in bytes, as set in ADR 0016.
pub const MAX_TEMPLATE_OUTPUT_BYTES: usize = 64 * 1024;
/// Largest number of evaluation steps in one render, as set in ADR 0016.
pub const MAX_TEMPLATE_STEPS: usize = 10_000;
/// Largest number of `range` iterations in one render, as set in ADR 0016.
pub const MAX_TEMPLATE_RANGE_ITERATIONS: usize = 1_000;
/// Largest block, expression and interpolation nesting depth, as set in ADR 0016.
pub const MAX_TEMPLATE_NESTING: usize = 32;
/// Largest `re_replace` pattern accepted, in bytes, as set in ADR 0016.
pub const MAX_TEMPLATE_REGEX_BYTES: usize = 4 * 1024;

const REGEX_MAX_PROG_SIZE: usize = 100_000;
const REGEX_DELEGATE_SIZE_LIMIT: usize = 1024 * 1024;
const REGEX_DELEGATE_DFA_SIZE_LIMIT: usize = 1024 * 1024;
const REGEX_BACKTRACK_LIMIT: usize = 100_000;
const MAX_TEMPLATE_REGEXES: usize = 64;

/// A template that could not be parsed or rendered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateError {
    /// Byte offset in the template source, when the error has a position.
    pub offset: Option<usize>,
    /// What went wrong.
    pub reason: String,
}

impl TemplateError {
    fn at(offset: usize, reason: impl Into<String>) -> Self {
        Self {
            offset: Some(offset),
            reason: reason.into(),
        }
    }

    fn limit(reason: impl Into<String>) -> Self {
        Self {
            offset: None,
            reason: reason.into(),
        }
    }
}

impl fmt::Display for TemplateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(offset) = self.offset {
            write!(f, "template error at byte {offset}: {}", self.reason)
        } else {
            write!(f, "template error: {}", self.reason)
        }
    }
}

impl std::error::Error for TemplateError {}

/// A value in a [`TemplateContext`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    /// An absent value. It renders as empty text and is false in a condition.
    Null,
    /// A text value.
    String(String),
    /// An ordered list of text values, such as the mapped categories.
    List(Vec<String>),
}

impl Value {
    fn is_truthy(&self) -> bool {
        match self {
            Self::Null => false,
            Self::String(text) => !text.trim().is_empty(),
            Self::List(items) => !items.is_empty(),
        }
    }
}

impl From<&str> for Value {
    fn from(text: &str) -> Self {
        Self::String(text.to_owned())
    }
}

impl From<String> for Value {
    fn from(text: String) -> Self {
        Self::String(text)
    }
}

impl From<Option<String>> for Value {
    fn from(value: Option<String>) -> Self {
        value.map_or(Self::Null, Self::String)
    }
}

impl From<Option<&str>> for Value {
    fn from(value: Option<&str>) -> Self {
        value.map_or(Self::Null, |text| Self::String(text.to_owned()))
    }
}

impl From<bool> for Value {
    fn from(value: bool) -> Self {
        if value {
            Self::String("True".to_owned())
        } else {
            Self::Null
        }
    }
}

impl From<Vec<String>> for Value {
    fn from(items: Vec<String>) -> Self {
        Self::List(items)
    }
}

impl From<Vec<&str>> for Value {
    fn from(items: Vec<&str>) -> Self {
        Self::List(items.into_iter().map(str::to_owned).collect())
    }
}

/// The `.Today` variables.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Today {
    /// The current year as text, used by `.Today.Year`.
    pub year: String,
}

impl Today {
    /// Creates today variables for the given year.
    #[must_use]
    pub fn new(year: impl Into<String>) -> Self {
        Self { year: year.into() }
    }
}

/// The `.DownloadUri` variables of a download link.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DownloadUri {
    /// The full URI, used by `.DownloadUri.AbsoluteUri`.
    pub absolute_uri: String,
    /// The path part, used by `.DownloadUri.AbsolutePath`.
    pub absolute_path: String,
    /// The scheme, used by `.DownloadUri.Scheme`.
    pub scheme: String,
    /// The host without the port, used by `.DownloadUri.Host`.
    pub host: String,
    /// The port, used by `.DownloadUri.Port`.
    pub port: String,
    /// The path and query, used by `.DownloadUri.PathAndQuery`.
    pub path_and_query: String,
    /// The raw query with its leading `?`, used by `.DownloadUri.Query`.
    pub query: String,
    /// Decoded query parameters, used by `.DownloadUri.Query.<name>`.
    pub query_values: IndexMap<String, String>,
}

impl DownloadUri {
    /// Builds the variables from a parsed URL.
    #[must_use]
    pub fn from_url(url: &Url) -> Self {
        let mut query_values: IndexMap<String, String> = IndexMap::new();
        for (key, value) in url.query_pairs() {
            if let Some((_, existing)) = query_values
                .iter_mut()
                .find(|(parameter, _)| parameter.eq_ignore_ascii_case(&key))
            {
                existing.push(',');
                existing.push_str(value.as_ref());
            } else {
                query_values.insert(key.into_owned(), value.into_owned());
            }
        }
        let query = url
            .query()
            .map_or_else(String::new, |query| format!("?{query}"));
        let path_and_query = match url.query() {
            Some(query) => format!("{}?{query}", url.path()),
            None => url.path().to_owned(),
        };
        Self {
            absolute_uri: url.as_str().to_owned(),
            absolute_path: url.path().to_owned(),
            scheme: url.scheme().to_owned(),
            host: url.host_str().unwrap_or_default().to_owned(),
            port: url
                .port_or_known_default()
                .map_or_else(String::new, |port| port.to_string()),
            path_and_query,
            query,
            query_values,
        }
    }

    /// Parses a URL string into the variables.
    ///
    /// # Errors
    ///
    /// Returns the `url` crate error when the text is not an absolute URL.
    pub fn parse(text: &str) -> Result<Self, url::ParseError> {
        Url::parse(text).map(|url| Self::from_url(&url))
    }

    fn resolve(&self, key: &str) -> Value {
        let value = match key {
            "AbsoluteUri" => &self.absolute_uri,
            "AbsolutePath" => &self.absolute_path,
            "Scheme" => &self.scheme,
            "Host" => &self.host,
            "Port" => &self.port,
            "PathAndQuery" => &self.path_and_query,
            "Query" => &self.query,
            _ => {
                if let Some(name) = key.strip_prefix("Query.") {
                    return self
                        .query_values
                        .iter()
                        .find(|(parameter, _)| parameter.eq_ignore_ascii_case(name))
                        .map_or(Value::Null, |(_, value)| Value::String(value.clone()));
                }
                return Value::Null;
            }
        };
        Value::String(value.clone())
    }
}

/// Values available to a template.
///
/// Missing variables resolve to [`Value::Null`], which renders as empty text
/// and is false in a condition.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TemplateContext {
    /// `.Config.<name>` values.
    pub config: IndexMap<String, Value>,
    /// `.Keywords`.
    pub keywords: String,
    /// `.Query.<name>` values.
    pub query: IndexMap<String, Value>,
    /// `.Categories`.
    pub categories: Vec<String>,
    /// `.Result.<name>` values read from a result row.
    pub result: IndexMap<String, Value>,
    /// `.Today.<name>` values.
    pub today: Today,
    /// `.DownloadUri` values, when a download link is being resolved.
    pub download_uri: Option<DownloadUri>,
}

impl TemplateContext {
    /// Creates an empty context.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets one `.Config.<name>` value.
    pub fn set_config(&mut self, name: impl Into<String>, value: impl Into<Value>) -> &mut Self {
        self.config.insert(name.into(), value.into());
        self
    }

    /// Sets one `.Query.<name>` value.
    pub fn set_query(&mut self, name: impl Into<String>, value: impl Into<Value>) -> &mut Self {
        self.query.insert(name.into(), value.into());
        self
    }

    /// Sets one `.Result.<name>` value.
    pub fn set_result(&mut self, name: impl Into<String>, value: impl Into<Value>) -> &mut Self {
        self.result.insert(name.into(), value.into());
        self
    }

    fn resolve(&self, path: &str) -> Value {
        match path {
            "True" => Value::String("True".to_owned()),
            "False" => Value::Null,
            "Keywords" => Value::String(self.keywords.clone()),
            "Categories" => Value::List(self.categories.clone()),
            _ => {
                if let Some(name) = path.strip_prefix("Config.") {
                    self.config.get(name).cloned().unwrap_or(Value::Null)
                } else if let Some(name) = path.strip_prefix("Query.") {
                    self.query.get(name).cloned().unwrap_or(Value::Null)
                } else if let Some(name) = path.strip_prefix("Result.") {
                    self.result.get(name).cloned().unwrap_or(Value::Null)
                } else if let Some(name) = path.strip_prefix("Today.") {
                    if name == "Year" {
                        Value::String(self.today.year.clone())
                    } else {
                        Value::Null
                    }
                } else if let Some(name) = path.strip_prefix("DownloadUri.") {
                    self.download_uri
                        .as_ref()
                        .map_or(Value::Null, |uri| uri.resolve(name))
                } else {
                    Value::Null
                }
            }
        }
    }
}

/// How substituted values are escaped while rendering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Escape {
    /// Write substituted values unchanged.
    #[default]
    None,
    /// URL-encode each substituted value, as Prowlarr does for raw queries.
    Url,
    /// URL-encode each substituted value and write `+` as `%20`. Prowlarr uses
    /// this for search paths, and turns every `+` in the rendered output into
    /// `%20`, literal template text included.
    UrlPath,
}

/// Encodes one value as Prowlarr's query-string builder encodes it.
///
/// Spaces become `+`. Letters, digits and `-_.!*()` are written as is, and
/// every other UTF-8 byte is written as `%XX` with upper-case hex digits.
#[must_use]
pub fn url_encode(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(value.len());
    for &byte in value.as_bytes() {
        match byte {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'!'
            | b'*'
            | b'('
            | b')' => encoded.push(char::from(byte)),
            b' ' => encoded.push('+'),
            _ => {
                encoded.push('%');
                encoded.push(char::from(HEX[usize::from(byte >> 4)]));
                encoded.push(char::from(HEX[usize::from(byte & 0x0f)]));
            }
        }
    }
    encoded
}

/// A parsed template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Template {
    source: String,
    nodes: Vec<Node>,
}

impl Template {
    /// Parses a template source.
    ///
    /// `{{` and `}}` inside a quoted string start a nested template, matching
    /// Prowlarr's treatment of definition 97d.
    ///
    /// # Errors
    ///
    /// Returns an error when the source is over 16 KiB, has a syntax error,
    /// nests deeper than 32 levels, or names a function outside the supported
    /// subset.
    pub fn parse(source: &str) -> Result<Self, TemplateError> {
        if source.len() > MAX_TEMPLATE_BYTES {
            return Err(TemplateError::limit(format!(
                "template source exceeds the {MAX_TEMPLATE_BYTES} byte limit"
            )));
        }
        let mut parser = Parser::new(source);
        let (nodes, end) = parser.parse_nodes(false, false)?;
        match end {
            BlockEnd::Eof => Ok(Self {
                source: source.to_owned(),
                nodes,
            }),
            BlockEnd::Else(offset) => Err(TemplateError::at(offset, "unexpected `else`")),
            BlockEnd::End(offset) => Err(TemplateError::at(offset, "unexpected `end`")),
        }
    }

    /// The template source text.
    #[must_use]
    pub fn source(&self) -> &str {
        &self.source
    }

    /// Renders the template without escaping substituted values.
    ///
    /// # Errors
    ///
    /// Returns an error when evaluation hits a limit, a function gets a value
    /// of the wrong type, or a `re_replace` pattern is invalid or fails.
    pub fn render(&self, context: &TemplateContext) -> Result<String, TemplateError> {
        self.render_with(context, Escape::None)
    }

    /// Renders the template with the chosen value escaping.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Template::render`], and an error when the
    /// escaped output is over 64 KiB.
    pub fn render_with(
        &self,
        context: &TemplateContext,
        escape: Escape,
    ) -> Result<String, TemplateError> {
        let mut evaluator = Evaluator {
            context,
            escape,
            output: String::new(),
            steps: 0,
            range_iterations: 0,
            dot: None,
            locals: Vec::new(),
            regexes: HashMap::new(),
        };
        evaluator.render_nodes(&self.nodes)?;
        Ok(evaluator.output)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Node {
    Text {
        text: String,
        offset: usize,
    },
    Action {
        expr: Expr,
        offset: usize,
    },
    If {
        condition: Expr,
        then_nodes: Vec<Node>,
        else_nodes: Vec<Node>,
        offset: usize,
    },
    Range {
        index: Option<String>,
        element: Option<String>,
        list: Expr,
        body: Vec<Node>,
        offset: usize,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Expr {
    Dot {
        offset: usize,
    },
    Variable {
        path: String,
        offset: usize,
    },
    Local {
        name: String,
        offset: usize,
    },
    String {
        parts: Vec<StringPart>,
        offset: usize,
    },
    Call {
        function: Function,
        args: Vec<Expr>,
        offset: usize,
    },
}

impl Expr {
    fn offset(&self) -> usize {
        match self {
            Self::Dot { offset }
            | Self::Variable { offset, .. }
            | Self::Local { offset, .. }
            | Self::String { offset, .. }
            | Self::Call { offset, .. } => *offset,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum StringPart {
    Text(String),
    Expr(Expr),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Function {
    And,
    Or,
    Eq,
    Ne,
    Join,
    ReReplace,
}

impl Function {
    fn from_name(name: &str) -> Option<Self> {
        match name {
            "and" => Some(Self::And),
            "or" => Some(Self::Or),
            "eq" => Some(Self::Eq),
            "ne" => Some(Self::Ne),
            "join" => Some(Self::Join),
            "re_replace" => Some(Self::ReReplace),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::And => "and",
            Self::Or => "or",
            Self::Eq => "eq",
            Self::Ne => "ne",
            Self::Join => "join",
            Self::ReReplace => "re_replace",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Terminator {
    Action,
    Paren,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BlockEnd {
    Eof,
    Else(usize),
    End(usize),
}

struct Parser<'a> {
    source: &'a str,
    pos: usize,
    depth: usize,
}

impl<'a> Parser<'a> {
    fn new(source: &'a str) -> Self {
        Self {
            source,
            pos: 0,
            depth: 0,
        }
    }

    fn rest(&self) -> &'a str {
        &self.source[self.pos..]
    }

    fn peek_char(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek_char()?;
        self.pos += ch.len_utf8();
        Some(ch)
    }

    fn eat(&mut self, text: &str) -> bool {
        if self.rest().starts_with(text) {
            self.pos += text.len();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, text: &str, label: &str) -> Result<(), TemplateError> {
        if self.eat(text) {
            Ok(())
        } else {
            Err(TemplateError::at(self.pos, format!("expected {label}")))
        }
    }

    fn skip_whitespace(&mut self) {
        while let Some(ch) = self.peek_char() {
            if ch.is_whitespace() {
                self.pos += ch.len_utf8();
            } else {
                break;
            }
        }
    }

    fn peek_word(&self) -> &'a str {
        let rest = self.rest();
        let end = rest
            .char_indices()
            .find(|(_, ch)| !(ch.is_ascii_alphanumeric() || *ch == '_'))
            .map_or(rest.len(), |(index, _)| index);
        &rest[..end]
    }

    fn enter(&mut self, offset: usize) -> Result<(), TemplateError> {
        if self.depth >= MAX_TEMPLATE_NESTING {
            return Err(TemplateError::at(
                offset,
                format!("template nesting exceeds the {MAX_TEMPLATE_NESTING} level limit"),
            ));
        }
        self.depth += 1;
        Ok(())
    }

    fn leave(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    fn parse_nodes(
        &mut self,
        allow_else: bool,
        allow_end: bool,
    ) -> Result<(Vec<Node>, BlockEnd), TemplateError> {
        let mut nodes = Vec::new();
        loop {
            if self.pos >= self.source.len() {
                return Ok((nodes, BlockEnd::Eof));
            }
            let Some(relative) = self.source[self.pos..].find("{{") else {
                let start = self.pos;
                let text = &self.source[start..];
                nodes.push(Node::Text {
                    text: text.to_owned(),
                    offset: start,
                });
                self.pos = self.source.len();
                return Ok((nodes, BlockEnd::Eof));
            };
            if relative > 0 {
                let start = self.pos;
                let text = &self.source[start..start + relative];
                nodes.push(Node::Text {
                    text: text.to_owned(),
                    offset: start,
                });
                self.pos = start + relative;
            }
            let action_offset = self.pos;
            self.pos += 2;
            self.skip_whitespace();
            if self.pos >= self.source.len() {
                return Err(TemplateError::at(action_offset, "unclosed action"));
            }
            if self.rest().starts_with("}}") {
                return Err(TemplateError::at(action_offset, "empty action"));
            }
            let word = self.peek_word();
            match word {
                "else" => {
                    if !allow_else {
                        return Err(TemplateError::at(action_offset, "unexpected `else`"));
                    }
                    self.pos += word.len();
                    self.skip_whitespace();
                    self.expect("}}", "`}}`")?;
                    return Ok((nodes, BlockEnd::Else(action_offset)));
                }
                "end" => {
                    if !allow_end {
                        return Err(TemplateError::at(action_offset, "unexpected `end`"));
                    }
                    self.pos += word.len();
                    self.skip_whitespace();
                    self.expect("}}", "`}}`")?;
                    return Ok((nodes, BlockEnd::End(action_offset)));
                }
                "if" => {
                    self.pos += word.len();
                    self.skip_whitespace();
                    let condition = self.parse_command(Terminator::Action)?;
                    self.skip_whitespace();
                    self.expect("}}", "`}}`")?;
                    self.enter(action_offset)?;
                    let (then_nodes, end) = self.parse_nodes(true, true)?;
                    let else_nodes = match end {
                        BlockEnd::Else(_) => {
                            let (else_nodes, end) = self.parse_nodes(false, true)?;
                            match end {
                                BlockEnd::End(_) => else_nodes,
                                BlockEnd::Else(offset) => {
                                    return Err(TemplateError::at(offset, "unexpected `else`"));
                                }
                                BlockEnd::Eof => {
                                    return Err(TemplateError::at(action_offset, "unclosed `if`"));
                                }
                            }
                        }
                        BlockEnd::End(_) => Vec::new(),
                        BlockEnd::Eof => {
                            return Err(TemplateError::at(action_offset, "unclosed `if`"));
                        }
                    };
                    self.leave();
                    nodes.push(Node::If {
                        condition,
                        then_nodes,
                        else_nodes,
                        offset: action_offset,
                    });
                }
                "range" => {
                    self.pos += word.len();
                    self.skip_whitespace();
                    let (index, element) = self.parse_range_vars()?;
                    let list = self.parse_command(Terminator::Action)?;
                    self.skip_whitespace();
                    self.expect("}}", "`}}`")?;
                    self.enter(action_offset)?;
                    let (body, end) = self.parse_nodes(false, true)?;
                    self.leave();
                    match end {
                        BlockEnd::End(_) => {}
                        BlockEnd::Else(offset) => {
                            return Err(TemplateError::at(offset, "unexpected `else`"));
                        }
                        BlockEnd::Eof => {
                            return Err(TemplateError::at(action_offset, "unclosed `range`"));
                        }
                    }
                    nodes.push(Node::Range {
                        index,
                        element,
                        list,
                        body,
                        offset: action_offset,
                    });
                }
                _ => {
                    let expr = self.parse_command(Terminator::Action)?;
                    self.skip_whitespace();
                    self.expect("}}", "`}}`")?;
                    nodes.push(Node::Action {
                        expr,
                        offset: action_offset,
                    });
                }
            }
        }
    }

    fn parse_range_vars(&mut self) -> Result<(Option<String>, Option<String>), TemplateError> {
        self.skip_whitespace();
        if self.peek_char() != Some('$') {
            return Ok((None, None));
        }
        let start = self.pos;
        let first = self.parse_local_name()?;
        self.skip_whitespace();
        let second = if self.peek_char() == Some(',') {
            self.bump();
            self.skip_whitespace();
            Some(self.parse_local_name()?)
        } else {
            None
        };
        self.skip_whitespace();
        if !self.eat(":=") {
            return Err(TemplateError::at(
                start,
                "range variables must be followed by `:=`",
            ));
        }
        self.skip_whitespace();
        if let Some(second) = second {
            Ok((Some(first), Some(second)))
        } else {
            Ok((None, Some(first)))
        }
    }

    fn at_terminator(&self, terminator: Terminator) -> bool {
        if self.pos >= self.source.len() {
            return true;
        }
        match terminator {
            Terminator::Action => self.rest().starts_with("}}"),
            Terminator::Paren => self.rest().starts_with(')'),
        }
    }

    fn parse_command(&mut self, terminator: Terminator) -> Result<Expr, TemplateError> {
        self.skip_whitespace();
        let offset = self.pos;
        if self.at_terminator(terminator) {
            return Err(TemplateError::at(offset, "expected expression"));
        }
        let Some(first) = self.peek_char() else {
            return Err(TemplateError::at(offset, "unexpected end of template"));
        };
        if first.is_ascii_alphabetic() || first == '_' {
            let word = self.peek_word().to_owned();
            let function = Function::from_name(&word)
                .ok_or_else(|| TemplateError::at(offset, format!("unknown function `{word}`")))?;
            self.pos += word.len();
            let mut args = Vec::new();
            loop {
                self.skip_whitespace();
                if self.at_terminator(terminator) {
                    break;
                }
                args.push(self.parse_operand()?);
            }
            self.check_arity(function, args.len(), offset)?;
            Ok(Expr::Call {
                function,
                args,
                offset,
            })
        } else {
            let expr = self.parse_operand()?;
            self.skip_whitespace();
            if !self.at_terminator(terminator) {
                return Err(TemplateError::at(
                    self.pos,
                    "unexpected token after expression",
                ));
            }
            Ok(expr)
        }
    }

    fn parse_operand(&mut self) -> Result<Expr, TemplateError> {
        self.skip_whitespace();
        let offset = self.pos;
        let Some(ch) = self.peek_char() else {
            return Err(TemplateError::at(offset, "unexpected end of template"));
        };
        match ch {
            '(' => {
                self.bump();
                self.enter(offset)?;
                self.skip_whitespace();
                let expr = self.parse_command(Terminator::Paren)?;
                self.skip_whitespace();
                self.expect(")", "`)`")?;
                self.leave();
                Ok(expr)
            }
            '"' => self.parse_string(),
            '.' => self.parse_variable_or_dot(),
            '$' => self.parse_local(),
            _ if ch.is_ascii_alphabetic() || ch == '_' => Err(TemplateError::at(
                offset,
                "nested function calls need parentheses",
            )),
            _ => Err(TemplateError::at(
                offset,
                format!("unexpected character `{ch}`"),
            )),
        }
    }

    fn parse_variable_or_dot(&mut self) -> Result<Expr, TemplateError> {
        let offset = self.pos;
        self.bump();
        let start = self.pos;
        while let Some(ch) = self.peek_char() {
            if ch.is_whitespace() || matches!(ch, '(' | ')' | '{' | '}' | '"' | ',') {
                break;
            }
            self.bump();
        }
        let path = &self.source[start..self.pos];
        if path.is_empty() {
            Ok(Expr::Dot { offset })
        } else {
            Ok(Expr::Variable {
                path: path.to_owned(),
                offset,
            })
        }
    }

    fn parse_local(&mut self) -> Result<Expr, TemplateError> {
        let offset = self.pos;
        let name = self.parse_local_name()?;
        Ok(Expr::Local { name, offset })
    }

    fn parse_local_name(&mut self) -> Result<String, TemplateError> {
        let offset = self.pos;
        if !self.eat("$") {
            return Err(TemplateError::at(offset, "expected `$`"));
        }
        let start = self.pos;
        while let Some(ch) = self.peek_char() {
            if ch.is_ascii_alphanumeric() || ch == '_' {
                self.bump();
            } else {
                break;
            }
        }
        if start == self.pos {
            return Err(TemplateError::at(offset, "empty loop variable name"));
        }
        Ok(self.source[start..self.pos].to_owned())
    }

    fn parse_string(&mut self) -> Result<Expr, TemplateError> {
        let offset = self.pos;
        self.bump();
        let mut parts = Vec::new();
        let mut text = String::new();
        loop {
            let Some(ch) = self.peek_char() else {
                return Err(TemplateError::at(offset, "unterminated string literal"));
            };
            match ch {
                '"' => {
                    self.bump();
                    break;
                }
                '\\' => {
                    self.bump();
                    let Some(next) = self.peek_char() else {
                        return Err(TemplateError::at(offset, "unterminated string literal"));
                    };
                    if next == '"' {
                        self.bump();
                        text.push('"');
                    } else {
                        text.push('\\');
                        self.bump();
                        text.push(next);
                    }
                }
                '{' if self.rest().starts_with("{{") => {
                    let brace_offset = self.pos;
                    self.eat("{{");
                    if !text.is_empty() {
                        parts.push(StringPart::Text(std::mem::take(&mut text)));
                    }
                    self.skip_whitespace();
                    self.enter(brace_offset)?;
                    let expr = self.parse_command(Terminator::Action)?;
                    self.skip_whitespace();
                    self.expect("}}", "`}}`")?;
                    self.leave();
                    parts.push(StringPart::Expr(expr));
                }
                _ => {
                    self.bump();
                    text.push(ch);
                }
            }
        }
        if !text.is_empty() || parts.is_empty() {
            parts.push(StringPart::Text(text));
        }
        Ok(Expr::String { parts, offset })
    }

    fn check_arity(
        &self,
        function: Function,
        count: usize,
        offset: usize,
    ) -> Result<(), TemplateError> {
        let valid = match function {
            Function::And | Function::Or => count >= 1,
            Function::Eq | Function::Ne => count == 2,
            Function::Join => count == 2,
            Function::ReReplace => count == 3,
        };
        if valid {
            return Ok(());
        }
        let expected = match function {
            Function::And | Function::Or => "at least one argument",
            Function::Eq | Function::Ne => "two arguments",
            Function::Join => "a list and a separator",
            Function::ReReplace => "a value, a pattern and a replacement",
        };
        Err(TemplateError::at(
            offset,
            format!("`{}` needs {expected}", function.name()),
        ))
    }
}

struct Evaluator<'a> {
    context: &'a TemplateContext,
    escape: Escape,
    output: String,
    steps: usize,
    range_iterations: usize,
    dot: Option<Value>,
    locals: Vec<Vec<(String, Value)>>,
    regexes: HashMap<String, Regex>,
}

impl Evaluator<'_> {
    fn step(&mut self, offset: usize) -> Result<(), TemplateError> {
        self.steps += 1;
        if self.steps > MAX_TEMPLATE_STEPS {
            return Err(TemplateError::at(
                offset,
                format!("template evaluation exceeds the {MAX_TEMPLATE_STEPS} step limit"),
            ));
        }
        Ok(())
    }

    fn push_output(&mut self, text: &str, offset: usize) -> Result<(), TemplateError> {
        if self.output.len().saturating_add(text.len()) > MAX_TEMPLATE_OUTPUT_BYTES {
            return Err(TemplateError::at(
                offset,
                format!("template output exceeds the {MAX_TEMPLATE_OUTPUT_BYTES} byte limit"),
            ));
        }
        self.output.push_str(text);
        Ok(())
    }

    fn push_output_char(&mut self, ch: char, offset: usize) -> Result<(), TemplateError> {
        let mut buffer = [0u8; 4];
        self.push_output(ch.encode_utf8(&mut buffer), offset)
    }

    fn push_text(&mut self, text: &str, offset: usize) -> Result<(), TemplateError> {
        if self.escape != Escape::UrlPath || !text.contains('+') {
            return self.push_output(text, offset);
        }
        let mut start = 0usize;
        for (index, _) in text.match_indices('+') {
            self.push_output(&text[start..index], offset)?;
            self.push_output("%20", offset)?;
            start = index + 1;
        }
        self.push_output(&text[start..], offset)
    }

    fn push_escaped(&mut self, value: &str, offset: usize) -> Result<(), TemplateError> {
        match self.escape {
            Escape::None => self.push_output(value, offset),
            Escape::Url => self.push_encoded(value, offset, false),
            Escape::UrlPath => self.push_encoded(value, offset, true),
        }
    }

    fn push_encoded(
        &mut self,
        value: &str,
        offset: usize,
        replace_space_with_percent: bool,
    ) -> Result<(), TemplateError> {
        const HEX: &[u8; 16] = b"0123456789ABCDEF";
        for &byte in value.as_bytes() {
            match byte {
                b'A'..=b'Z'
                | b'a'..=b'z'
                | b'0'..=b'9'
                | b'-'
                | b'_'
                | b'.'
                | b'!'
                | b'*'
                | b'('
                | b')' => self.push_output_char(char::from(byte), offset)?,
                b' ' if replace_space_with_percent => self.push_output("%20", offset)?,
                b' ' => self.push_output_char('+', offset)?,
                _ => {
                    self.push_output_char('%', offset)?;
                    self.push_output_char(char::from(HEX[usize::from(byte >> 4)]), offset)?;
                    self.push_output_char(char::from(HEX[usize::from(byte & 0x0f)]), offset)?;
                }
            }
        }
        Ok(())
    }

    fn render_nodes(&mut self, nodes: &[Node]) -> Result<(), TemplateError> {
        for node in nodes {
            match node {
                Node::Text { text, offset } => {
                    self.step(*offset)?;
                    self.push_text(text, *offset)?;
                }
                Node::Action { expr, offset } => {
                    self.step(*offset)?;
                    let value = self.eval_expr(expr)?;
                    let text = value_to_text(value, *offset)?;
                    self.push_escaped(&text, *offset)?;
                }
                Node::If {
                    condition,
                    then_nodes,
                    else_nodes,
                    offset,
                } => {
                    self.step(*offset)?;
                    let condition = self.eval_expr(condition)?;
                    if condition.is_truthy() {
                        self.render_nodes(then_nodes)?;
                    } else {
                        self.render_nodes(else_nodes)?;
                    }
                }
                Node::Range {
                    index,
                    element,
                    list,
                    body,
                    offset,
                } => {
                    self.step(*offset)?;
                    let value = self.eval_expr(list)?;
                    let items = match value {
                        Value::Null => Vec::new(),
                        Value::List(items) => items,
                        Value::String(_) => {
                            return Err(TemplateError::at(*offset, "range expects a list value"));
                        }
                    };
                    let saved_dot = self.dot.take();
                    for (position, item) in items.into_iter().enumerate() {
                        self.range_iterations += 1;
                        if self.range_iterations > MAX_TEMPLATE_RANGE_ITERATIONS {
                            self.dot = saved_dot;
                            return Err(TemplateError::at(
                                *offset,
                                format!(
                                    "template evaluation exceeds the {MAX_TEMPLATE_RANGE_ITERATIONS} range iteration limit"
                                ),
                            ));
                        }
                        let mut frame = Vec::with_capacity(2);
                        if let Some(index_name) = index {
                            frame.push((index_name.clone(), Value::String(position.to_string())));
                        }
                        if let Some(element_name) = element {
                            frame.push((element_name.clone(), Value::String(item.clone())));
                        }
                        self.locals.push(frame);
                        self.dot = Some(Value::String(item));
                        let result = self.render_nodes(body);
                        self.locals.pop();
                        if let Err(error) = result {
                            self.dot = saved_dot;
                            return Err(error);
                        }
                    }
                    self.dot = saved_dot;
                }
            }
        }
        Ok(())
    }

    fn eval_expr(&mut self, expr: &Expr) -> Result<Value, TemplateError> {
        let offset = expr.offset();
        self.step(offset)?;
        match expr {
            Expr::Dot { .. } => Ok(self.dot.clone().unwrap_or(Value::Null)),
            Expr::Variable { path, .. } => Ok(self.context.resolve(path)),
            Expr::Local { name, .. } => Ok(self.lookup_local(name)),
            Expr::String { parts, offset } => {
                let mut output = String::new();
                for part in parts {
                    match part {
                        StringPart::Text(text) => push_limited(&mut output, text, *offset)?,
                        StringPart::Expr(inner) => {
                            let value = self.eval_expr(inner)?;
                            let text = value_to_text(value, *offset)?;
                            push_limited(&mut output, &text, *offset)?;
                        }
                    }
                }
                Ok(Value::String(output))
            }
            Expr::Call {
                function,
                args,
                offset,
            } => self.eval_call(*function, args, *offset),
        }
    }

    fn lookup_local(&self, name: &str) -> Value {
        for frame in self.locals.iter().rev() {
            for (key, value) in frame.iter().rev() {
                if key == name {
                    return value.clone();
                }
            }
        }
        Value::Null
    }

    fn eval_call(
        &mut self,
        function: Function,
        args: &[Expr],
        offset: usize,
    ) -> Result<Value, TemplateError> {
        match function {
            Function::And | Function::Or => {
                let mut values = Vec::with_capacity(args.len());
                for arg in args {
                    values.push(self.eval_expr(arg)?);
                }
                let want_truthy = function == Function::Or;
                let mut chosen = Value::Null;
                for value in values {
                    let truthy = value.is_truthy();
                    chosen = value;
                    if truthy == want_truthy {
                        break;
                    }
                }
                Ok(chosen)
            }
            Function::Eq | Function::Ne => {
                let [left, right] = args else {
                    return Err(TemplateError::at(
                        offset,
                        format!("`{}` needs two arguments", function.name()),
                    ));
                };
                let left = self.eval_expr(left)?;
                let right = self.eval_expr(right)?;
                let equal = left == right;
                let result = if function == Function::Eq {
                    equal
                } else {
                    !equal
                };
                Ok(if result {
                    Value::String("True".to_owned())
                } else {
                    Value::Null
                })
            }
            Function::Join => {
                let [list, separator] = args else {
                    return Err(TemplateError::at(
                        offset,
                        "`join` needs a list and a separator",
                    ));
                };
                let list_value = self.eval_expr(list)?;
                let separator_value = self.eval_expr(separator)?;
                let separator = value_to_text(separator_value, offset)?;
                let items = match list_value {
                    Value::Null => Vec::new(),
                    Value::List(items) => items,
                    Value::String(_) => {
                        return Err(TemplateError::at(offset, "`join` expects a list value"));
                    }
                };
                join_items(&items, &separator, offset).map(Value::String)
            }
            Function::ReReplace => {
                let [input, pattern, replacement] = args else {
                    return Err(TemplateError::at(
                        offset,
                        "`re_replace` needs a value, a pattern and a replacement",
                    ));
                };
                let input_value = self.eval_expr(input)?;
                let pattern_value = self.eval_expr(pattern)?;
                let replacement_value = self.eval_expr(replacement)?;
                let input = value_to_text(input_value, offset)?;
                let pattern = value_to_text(pattern_value, offset)?;
                let replacement = value_to_text(replacement_value, offset)?;
                let result = self.re_replace(&input, &pattern, &replacement, offset)?;
                Ok(Value::String(result))
            }
        }
    }

    fn compiled_regex(&mut self, pattern: &str, offset: usize) -> Result<Regex, TemplateError> {
        if pattern.len() > MAX_TEMPLATE_REGEX_BYTES {
            return Err(TemplateError::at(
                offset,
                format!("regex pattern exceeds the {MAX_TEMPLATE_REGEX_BYTES} byte limit"),
            ));
        }
        if let Some(regex) = self.regexes.get(pattern) {
            return Ok(regex.clone());
        }
        if self.regexes.len() >= MAX_TEMPLATE_REGEXES {
            return Err(TemplateError::at(
                offset,
                format!("template evaluation may compile at most {MAX_TEMPLATE_REGEXES} regexes"),
            ));
        }
        let mut builder = RegexBuilder::new(pattern);
        builder
            .max_prog_size(REGEX_MAX_PROG_SIZE)
            .delegate_size_limit(REGEX_DELEGATE_SIZE_LIMIT)
            .delegate_dfa_size_limit(REGEX_DELEGATE_DFA_SIZE_LIMIT)
            .backtrack_limit(REGEX_BACKTRACK_LIMIT);
        let regex = builder.build().map_err(|error| {
            TemplateError::at(offset, format!("invalid `re_replace` pattern: {error}"))
        })?;
        self.regexes.insert(pattern.to_owned(), regex.clone());
        Ok(regex)
    }

    fn re_replace(
        &mut self,
        input: &str,
        pattern: &str,
        replacement: &str,
        offset: usize,
    ) -> Result<String, TemplateError> {
        let regex = self.compiled_regex(pattern, offset)?;
        let mut output = String::new();
        let mut last = 0usize;
        for captures in regex.captures_iter(input) {
            let captures = captures.map_err(|error| {
                TemplateError::at(offset, format!("`re_replace` failed: {error}"))
            })?;
            self.step(offset)?;
            let Some(matched) = captures.get(0) else {
                continue;
            };
            let start = matched.start();
            let end = matched.end();
            if start < last {
                continue;
            }
            push_limited(&mut output, &input[last..start], offset)?;
            append_replacement(
                &mut output,
                replacement,
                &captures,
                &regex,
                input,
                start..end,
                offset,
            )?;
            last = end;
        }
        push_limited(&mut output, &input[last..], offset)?;
        Ok(output)
    }
}

fn append_replacement(
    output: &mut String,
    template: &str,
    captures: &Captures<'_, str>,
    regex: &Regex,
    input: &str,
    match_range: std::ops::Range<usize>,
    offset: usize,
) -> Result<(), TemplateError> {
    let (match_start, match_end) = (match_range.start, match_range.end);
    let mut index = 0usize;
    while index < template.len() {
        let Some(ch) = template[index..].chars().next() else {
            break;
        };
        if ch != '$' {
            let next = index + ch.len_utf8();
            let end = template[next..]
                .find('$')
                .map_or(template.len(), |relative| next + relative);
            push_limited(output, &template[index..end], offset)?;
            index = end;
            continue;
        }
        let after = index + 1;
        let rest = &template[after..];
        let Some(next) = rest.chars().next() else {
            push_limited(output, "$", offset)?;
            index = after;
            continue;
        };
        match next {
            '$' => {
                push_limited(output, "$", offset)?;
                index = after + 1;
            }
            '&' => {
                push_group(output, captures, 0, offset)?;
                index = after + 1;
            }
            '0'..='9' => {
                let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
                if let Ok(group) = rest[..digits].parse::<usize>()
                    && group < captures.len()
                {
                    push_group(output, captures, group, offset)?;
                    index = after + digits;
                } else {
                    push_limited(output, "$", offset)?;
                    index = after;
                }
            }
            '{' => {
                let inner = &rest[1..];
                let digits = inner.bytes().take_while(u8::is_ascii_digit).count();
                if digits > 0 {
                    if inner.as_bytes().get(digits) == Some(&b'}')
                        && let Ok(group) = inner[..digits].parse::<usize>()
                        && group < captures.len()
                    {
                        push_group(output, captures, group, offset)?;
                        index = after + 1 + digits + 1;
                    } else {
                        push_limited(output, "$", offset)?;
                        index = after;
                    }
                    continue;
                }
                let name_end = inner
                    .char_indices()
                    .find(|(_, character)| !is_replacement_word_char(*character))
                    .map_or(inner.len(), |(position, _)| position);
                if name_end > 0
                    && inner.as_bytes().get(name_end) == Some(&b'}')
                    && regex
                        .capture_names()
                        .flatten()
                        .any(|name| name == &inner[..name_end])
                {
                    let value = captures
                        .name(&inner[..name_end])
                        .map_or("", |matched| matched.as_str());
                    push_limited(output, value, offset)?;
                    index = after + 1 + name_end + 1;
                } else {
                    push_limited(output, "$", offset)?;
                    index = after;
                }
            }
            '`' => {
                push_limited(output, &input[..match_start], offset)?;
                index = after + 1;
            }
            '\'' => {
                push_limited(output, &input[match_end..], offset)?;
                index = after + 1;
            }
            '+' => {
                if let Some(value) = (1..captures.len())
                    .rev()
                    .find_map(|group| captures.get(group).map(|matched| matched.as_str()))
                {
                    push_limited(output, value, offset)?;
                }
                index = after + 1;
            }
            '_' => {
                push_limited(output, input, offset)?;
                index = after + 1;
            }
            _ => {
                push_limited(output, "$", offset)?;
                index = after;
            }
        }
    }
    Ok(())
}

fn is_replacement_word_char(character: char) -> bool {
    character.is_alphanumeric() || character == '_'
}

fn push_group(
    output: &mut String,
    captures: &Captures<'_, str>,
    group: usize,
    offset: usize,
) -> Result<(), TemplateError> {
    let value = captures.get(group).map_or("", |matched| matched.as_str());
    push_limited(output, value, offset)
}

fn value_to_text(value: Value, offset: usize) -> Result<String, TemplateError> {
    match value {
        Value::Null => Ok(String::new()),
        Value::String(text) => Ok(text),
        Value::List(_) => Err(TemplateError::at(
            offset,
            "expected a string value, found a list",
        )),
    }
}

fn push_limited(target: &mut String, text: &str, offset: usize) -> Result<(), TemplateError> {
    if target.len().saturating_add(text.len()) > MAX_TEMPLATE_OUTPUT_BYTES {
        return Err(TemplateError::at(
            offset,
            format!("template value exceeds the {MAX_TEMPLATE_OUTPUT_BYTES} byte limit"),
        ));
    }
    target.push_str(text);
    Ok(())
}

fn join_items(items: &[String], separator: &str, offset: usize) -> Result<String, TemplateError> {
    let mut total = 0usize;
    for (position, item) in items.iter().enumerate() {
        if position > 0 {
            total = total
                .checked_add(separator.len())
                .ok_or_else(|| value_limit_error(offset))?;
        }
        total = total
            .checked_add(item.len())
            .ok_or_else(|| value_limit_error(offset))?;
        if total > MAX_TEMPLATE_OUTPUT_BYTES {
            return Err(value_limit_error(offset));
        }
    }
    let mut output = String::with_capacity(total);
    for (position, item) in items.iter().enumerate() {
        if position > 0 {
            output.push_str(separator);
        }
        output.push_str(item);
    }
    Ok(output)
}

fn value_limit_error(offset: usize) -> TemplateError {
    TemplateError::at(
        offset,
        format!("template value exceeds the {MAX_TEMPLATE_OUTPUT_BYTES} byte limit"),
    )
}
