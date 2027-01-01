//! JSON path and selector evaluation matching Prowlarr's Cardigann engine.
//!
//! Paths use the Newtonsoft dot and bracket forms definitions use. The
//! selectors Prowlarr adds on top of a JSON path, `:has`, `:not` and
//! `:contains`, run against the selected token.

use serde_json::Value;

use super::css::CssError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum JsonPathStep {
    Key(String),
    Index(i64),
    Wildcard,
    RecursiveKey(String),
    RecursiveWildcard,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct JsonSelector {
    pub(crate) path: Vec<JsonPathStep>,
    pub(crate) filters: Vec<JsonFilter>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum JsonFilter {
    Contains(String),
    Has(Box<JsonSelector>),
    Not(Box<JsonSelector>),
}

impl JsonSelector {
    pub(crate) fn parse(source: &str) -> Result<Self, CssError> {
        let source = source.trim();
        let (path_text, suffix) = split_path(source);
        let path = parse_json_path(path_text)?;
        let mut filters = Vec::new();
        let mut rest = suffix;
        loop {
            let rest_trimmed = rest.trim_start();
            if rest_trimmed.is_empty() {
                break;
            }
            let Some(after_colon) = rest_trimmed.strip_prefix(':') else {
                return Err(CssError::new(format!(
                    "invalid JSON selector `{source}`: unexpected text `{rest_trimmed}`"
                )));
            };
            let Some(open) = after_colon.find('(') else {
                return Err(CssError::new(format!(
                    "invalid JSON selector `{source}`: expected `(` after `{}`",
                    after_colon.trim()
                )));
            };
            let name = after_colon[..open].trim().to_ascii_lowercase();
            let close = find_matching_paren(after_colon, open).ok_or_else(|| {
                CssError::new(format!(
                    "invalid JSON selector `{source}`: unclosed `{name}` selector"
                ))
            })?;
            let argument = &after_colon[open + 1..close];
            let filter = match name.as_str() {
                "contains" => JsonFilter::Contains(parse_contains_argument(argument)),
                "has" => JsonFilter::Has(Box::new(JsonSelector::parse(argument.trim())?)),
                "not" => JsonFilter::Not(Box::new(JsonSelector::parse(argument.trim())?)),
                other => {
                    return Err(CssError::new(format!(
                        "invalid JSON selector `{source}`: unsupported selector `:{other}`"
                    )));
                }
            };
            filters.push(filter);
            rest = &after_colon[close + 1..];
        }
        Ok(Self { path, filters })
    }

    /// Selects the path part from `root` and applies the selector filters to
    /// the selected token.
    pub(crate) fn evaluate<'a>(&self, root: &'a Value) -> Option<&'a Value> {
        let selected = self.select(root)?;
        if self.filters_match(selected) {
            Some(selected)
        } else {
            None
        }
    }

    pub(crate) fn select<'a>(&self, root: &'a Value) -> Option<&'a Value> {
        select_json_path(root, &self.path)
    }

    pub(crate) fn filters_match(&self, token: &Value) -> bool {
        for filter in &self.filters {
            match filter {
                JsonFilter::Contains(needle) => {
                    if !json_token_text(token).contains(needle) {
                        return false;
                    }
                }
                JsonFilter::Has(inner) => {
                    if inner.evaluate(token).is_none() {
                        return false;
                    }
                }
                JsonFilter::Not(inner) => {
                    if inner.evaluate(token).is_some() {
                        return false;
                    }
                }
            }
        }
        true
    }

    /// Selects the array a rows selector points at.
    pub(crate) fn select_rows<'a>(&self, root: &'a Value) -> Option<&'a Vec<Value>> {
        match self.select(root)? {
            Value::Array(items) => Some(items),
            _ => None,
        }
    }
}

pub(crate) fn parse_json_path(source: &str) -> Result<Vec<JsonPathStep>, CssError> {
    let chars: Vec<char> = source.trim().chars().collect();
    let mut pos = 0_usize;
    let mut steps = Vec::new();
    if chars.first() == Some(&'$') {
        pos += 1;
    }
    while pos < chars.len() {
        match chars[pos] {
            '.' => {
                pos += 1;
                if pos < chars.len() && chars[pos] == '.' {
                    pos += 1;
                    if pos < chars.len() && chars[pos] == '*' {
                        pos += 1;
                        steps.push(JsonPathStep::RecursiveWildcard);
                        continue;
                    }
                    let key = read_path_key(&chars, &mut pos, source)?;
                    steps.push(JsonPathStep::RecursiveKey(key));
                } else if pos < chars.len() && chars[pos] == '[' {
                    continue;
                } else {
                    let key = read_path_key(&chars, &mut pos, source)?;
                    if key == "*" {
                        steps.push(JsonPathStep::Wildcard);
                    } else {
                        steps.push(JsonPathStep::Key(key));
                    }
                }
            }
            '[' => {
                pos += 1;
                let start = pos;
                let mut quote: Option<char> = None;
                while pos < chars.len() {
                    let character = chars[pos];
                    if let Some(active) = quote {
                        if character == '\\' {
                            pos += 2;
                            continue;
                        }
                        if character == active {
                            quote = None;
                        }
                        pos += 1;
                        continue;
                    }
                    match character {
                        '\'' | '"' => {
                            quote = Some(character);
                            pos += 1;
                        }
                        ']' => break,
                        _ => pos += 1,
                    }
                }
                if pos >= chars.len() {
                    return Err(CssError::new(format!(
                        "invalid JSON path `{source}`: unclosed `[`"
                    )));
                }
                let inner: String = chars[start..pos].iter().collect();
                pos += 1;
                steps.push(parse_bracket_step(inner.trim(), source)?);
            }
            _ => {
                let key = read_path_key(&chars, &mut pos, source)?;
                if key == "*" {
                    steps.push(JsonPathStep::Wildcard);
                } else {
                    steps.push(JsonPathStep::Key(key));
                }
            }
        }
    }
    Ok(steps)
}

fn read_path_key(chars: &[char], pos: &mut usize, source: &str) -> Result<String, CssError> {
    let start = *pos;
    while *pos < chars.len() && chars[*pos] != '.' && chars[*pos] != '[' {
        *pos += 1;
    }
    if *pos == start {
        return Err(CssError::new(format!(
            "invalid JSON path `{source}`: empty property name"
        )));
    }
    Ok(chars[start..*pos].iter().collect())
}

fn parse_bracket_step(inner: &str, source: &str) -> Result<JsonPathStep, CssError> {
    if inner == "*" {
        return Ok(JsonPathStep::Wildcard);
    }
    if inner.len() >= 2 {
        let first = inner.chars().next().unwrap_or_default();
        let last = inner.chars().last().unwrap_or_default();
        if (first == '\'' && last == '\'') || (first == '"' && last == '"') {
            return Ok(JsonPathStep::Key(unescape_quoted(
                &inner[first.len_utf8()..inner.len() - last.len_utf8()],
            )));
        }
    }
    if let Ok(index) = inner.parse::<i64>() {
        return Ok(JsonPathStep::Index(index));
    }
    if inner.is_empty() {
        return Err(CssError::new(format!(
            "invalid JSON path `{source}`: empty bracket"
        )));
    }
    if inner.starts_with('?') || inner.contains(':') || inner.contains(',') {
        return Err(CssError::new(format!(
            "unsupported JSON path expression `{inner}` in `{source}`"
        )));
    }
    Ok(JsonPathStep::Key(inner.to_owned()))
}

pub(crate) fn select_json_path<'a>(root: &'a Value, steps: &[JsonPathStep]) -> Option<&'a Value> {
    let Some((first, rest)) = steps.split_first() else {
        return Some(root);
    };
    match first {
        JsonPathStep::Key(key) => match root {
            Value::Object(map) => map.get(key).and_then(|value| select_json_path(value, rest)),
            _ => None,
        },
        JsonPathStep::Index(index) => match root {
            Value::Array(items) => {
                let resolved = if *index >= 0 {
                    usize::try_from(*index).ok()
                } else {
                    let offset = usize::try_from(index.checked_neg()?).ok()?;
                    items.len().checked_sub(offset)
                };
                resolved
                    .and_then(|index| items.get(index))
                    .and_then(|value| select_json_path(value, rest))
            }
            _ => None,
        },
        JsonPathStep::Wildcard => match root {
            Value::Array(items) => items.iter().find_map(|value| select_json_path(value, rest)),
            Value::Object(map) => map.values().find_map(|value| select_json_path(value, rest)),
            _ => None,
        },
        JsonPathStep::RecursiveKey(key) => select_recursive(root, Some(key.as_str()), rest),
        JsonPathStep::RecursiveWildcard => select_recursive(root, None, rest),
    }
}

fn select_recursive<'a>(
    root: &'a Value,
    key: Option<&str>,
    rest: &[JsonPathStep],
) -> Option<&'a Value> {
    match root {
        Value::Object(map) => {
            if let Some(name) = key {
                if let Some(value) = map.get(name)
                    && let Some(found) = select_json_path(value, rest)
                {
                    return Some(found);
                }
            } else if let Some(found) = map.values().find_map(|value| select_json_path(value, rest))
            {
                return Some(found);
            }
            map.values()
                .find_map(|value| select_recursive(value, key, rest))
        }
        Value::Array(items) => {
            if key.is_none()
                && let Some(found) = items.iter().find_map(|value| select_json_path(value, rest))
            {
                return Some(found);
            }
            items
                .iter()
                .find_map(|value| select_recursive(value, key, rest))
        }
        _ => None,
    }
}

fn split_path(source: &str) -> (&str, &str) {
    let mut bracket_depth = 0_i64;
    let mut quote: Option<char> = None;
    let mut chars = source.char_indices().peekable();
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
            '\'' | '"' => quote = Some(character),
            '[' => bracket_depth += 1,
            ']' => bracket_depth -= 1,
            ':' if bracket_depth == 0 => {
                return (source[..index].trim(), &source[index..]);
            }
            _ => {}
        }
    }
    (source.trim(), "")
}

fn find_matching_paren(source: &str, open: usize) -> Option<usize> {
    let mut depth = 0_i64;
    let mut quote: Option<char> = None;
    let mut chars = source[open..].char_indices().peekable();
    while let Some((offset, character)) = chars.next() {
        if let Some(active) = quote {
            if character == '\\' {
                chars.next();
            } else if character == active {
                quote = None;
            }
            continue;
        }
        match character {
            '\'' | '"' => quote = Some(character),
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(open + offset);
                }
            }
            _ => {}
        }
    }
    None
}

fn parse_contains_argument(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 {
        let first = trimmed.chars().next().unwrap_or_default();
        let last = trimmed.chars().last().unwrap_or_default();
        if (first == '\'' && last == '\'') || (first == '"' && last == '"') {
            return unescape_quoted(&trimmed[first.len_utf8()..trimmed.len() - last.len_utf8()]);
        }
    }
    trimmed.to_owned()
}

fn unescape_quoted(input: &str) -> String {
    let mut output = String::new();
    let mut chars = input.chars();
    while let Some(character) = chars.next() {
        if character == '\\' {
            if let Some(next) = chars.next() {
                output.push(next);
            } else {
                output.push('\\');
            }
        } else {
            output.push(character);
        }
    }
    output
}

pub(crate) fn json_token_text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Bool(true) => "True".to_owned(),
        Value::Bool(false) => "False".to_owned(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => text.clone(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

pub(crate) fn json_field_value(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::Array(items) => Some(
            items
                .iter()
                .map(json_token_text)
                .collect::<Vec<_>>()
                .join(","),
        ),
        other => Some(json_token_text(other)),
    }
}
