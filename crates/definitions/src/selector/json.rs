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

const MAX_JSON_SELECTOR_NESTING: usize = 32;

impl JsonSelector {
    pub(crate) fn parse(source: &str) -> Result<Self, CssError> {
        Self::parse_at_depth(source, 0)
    }

    fn parse_at_depth(source: &str, depth: usize) -> Result<Self, CssError> {
        if depth > MAX_JSON_SELECTOR_NESTING {
            return Err(CssError::new(format!(
                "invalid JSON selector `{source}`: nesting exceeds {MAX_JSON_SELECTOR_NESTING} levels"
            )));
        }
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
                "has" => {
                    JsonFilter::Has(Box::new(Self::parse_at_depth(argument.trim(), depth + 1)?))
                }
                "not" => {
                    JsonFilter::Not(Box::new(Self::parse_at_depth(argument.trim(), depth + 1)?))
                }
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
            ':' if bracket_depth == 0 && starts_filter(&source[index..]) => {
                return (source[..index].trim(), &source[index..]);
            }
            _ => {}
        }
    }
    (source.trim(), "")
}

fn starts_filter(rest: &str) -> bool {
    let Some(after_colon) = rest.strip_prefix(':') else {
        return false;
    };
    if after_colon.trim().is_empty() {
        return true;
    }
    let name_len = after_colon
        .chars()
        .take_while(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
        .map(char::len_utf8)
        .sum::<usize>();
    if name_len == 0 {
        return false;
    }
    let name = &after_colon[..name_len];
    let remainder = after_colon[name_len..].trim_start();
    if remainder.starts_with('(') {
        return true;
    }
    remainder.is_empty()
        && ["contains", "has", "not"]
            .iter()
            .any(|filter| name.eq_ignore_ascii_case(filter))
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

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn paths_select_dot_bracket_wildcard_and_recursive_values() {
        let json: Value = serde_json::from_str(
            r#"{
                "data": {"items": [{"name": "first", "meta": {"year": 2026}}, {"name": "second"}]},
                "quoted": {"a.b": "value"},
                "negative": [1, 2, 3],
                "nested": {"a": {"x": {"b": "deep"}}}
            }"#,
        )
        .expect("json");
        let select = |path: &str| {
            let steps = parse_json_path(path).expect("path");
            select_json_path(&json, &steps).cloned()
        };
        assert_eq!(select("data.items[0].name"), Some(Value::from("first")));
        assert_eq!(select("$.data.items[1].name"), Some(Value::from("second")));
        assert_eq!(select("quoted['a.b']"), Some(Value::from("value")));
        assert_eq!(select("data.items[*].name"), Some(Value::from("first")));
        assert_eq!(select("negative[-1]"), Some(Value::from(3)));
        assert_eq!(select("data.items[9].name"), None);
        assert_eq!(select("nested..b"), Some(Value::from("deep")));
        assert_eq!(select("$"), Some(json.clone()));
        assert_eq!(select("missing.path"), None);
        assert_eq!(select("data.*"), Some(json["data"]["items"].clone()));
    }

    #[test]
    fn selectors_apply_contains_has_and_not_filters() {
        let json: Value = serde_json::from_str(
            r#"{
                "name": "Alpha VOSE",
                "ref": "tt12345",
                "meta": {"poster": "https://img.test/p.jpg", "tags": ["a", "b"]},
                "promotion": {"down": 0.5},
                "username": "bob"
            }"#,
        )
        .expect("json");
        let evaluate = |source: &str| {
            JsonSelector::parse(source)
                .expect("selector")
                .evaluate(&json)
                .cloned()
        };
        assert_eq!(evaluate("name"), Some(Value::from("Alpha VOSE")));
        assert_eq!(
            evaluate("name:contains(VOSE)"),
            Some(Value::from("Alpha VOSE"))
        );
        assert!(evaluate("name:contains(VOSE)").is_some());
        assert_eq!(
            evaluate("name:contains(\"VOSE\")"),
            Some(Value::from("Alpha VOSE"))
        );
        assert_eq!(evaluate("name:contains(missing)"), None);
        assert_eq!(evaluate("ref:contains(tt)"), Some(Value::from("tt12345")));
        assert_eq!(
            evaluate("meta.poster:has(:contains(https))"),
            Some(Value::from("https://img.test/p.jpg"))
        );
        assert_eq!(evaluate("meta.poster:has(:contains(ftp))"), None);
        assert_eq!(
            evaluate("username:not(:contains(alice))"),
            Some(Value::from("bob"))
        );
        assert_eq!(evaluate("username:not(:contains(bob))"), None);
        assert_eq!(evaluate(":has(username:contains(bob))"), Some(json.clone()));
        assert_eq!(
            evaluate("promotion.down:contains(0.5)"),
            Some(Value::from(0.5))
        );
        assert_eq!(evaluate("promotion.down:contains(1)"), None);
        assert_eq!(
            evaluate("meta.tags:contains(b)"),
            Some(Value::from(vec!["a", "b"]))
        );
        assert_eq!(
            evaluate("$:not(username:contains(alice))"),
            Some(json.clone())
        );
        assert_eq!(evaluate("$:has(username:contains(alice))"), None);
    }

    #[test]
    fn rows_selector_selects_arrays_and_items() {
        let json: Value = serde_json::from_str(
            r#"{"results": [{"name": "a", "username": "alice"}, {"name": "b", "username": "bob"}]}"#,
        )
        .expect("json");
        let selector =
            JsonSelector::parse("results:has(username:contains(bob))").expect("selector");
        let rows = selector.select_rows(&json).expect("array");
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().any(|row| selector.filters_match(row)));
        assert!(!selector.filters_match(&rows[0]));
        assert_eq!(selector.select(&json), Some(&json["results"]));
        let missing = JsonSelector::parse("missing").expect("selector");
        assert!(missing.select_rows(&json).is_none());
        assert_eq!(missing.select(&json), None);
        let invalid = json!({"not":"array"});
        assert!(
            JsonSelector::parse("not")
                .expect("selector")
                .select_rows(&invalid)
                .is_none()
        );
    }

    #[test]
    fn invalid_json_paths_and_selectors_are_rejected() {
        for source in [
            "data[",
            "data[0",
            "..",
            "data:",
            "data:unknown(x)",
            "data:contains(",
            "data:not",
            "data[?(@.x)]",
            "data[0:2]",
            "data[0,1]",
            "",
        ] {
            let result = JsonSelector::parse(source);
            if source.is_empty() {
                assert!(result.is_ok());
            } else {
                let error = result.expect_err(source);
                assert!(!error.reason.is_empty(), "{source}");
            }
        }
    }

    #[test]
    fn token_text_and_field_values_follow_prowlarr() {
        assert_eq!(json_token_text(&Value::Null), "");
        assert_eq!(json_token_text(&Value::Bool(true)), "True");
        assert_eq!(json_token_text(&Value::Bool(false)), "False");
        assert_eq!(json_token_text(&Value::from(42)), "42");
        assert_eq!(json_token_text(&Value::from("text")), "text");
        assert_eq!(json_token_text(&serde_json::json!(["a", 1])), r#"["a",1]"#);
        assert_eq!(json_field_value(&Value::Null), None);
        assert_eq!(
            json_field_value(&serde_json::json!(["a", 1, true])),
            Some("a,1,True".to_owned())
        );
        assert_eq!(
            json_field_value(&Value::from("text")),
            Some("text".to_owned())
        );
        assert_eq!(parse_json_path("$").expect("root").len(), 0);
        assert!(parse_bracket_step("?", "$").is_err());
        assert!(parse_bracket_step("", "$").is_err());
    }

    #[test]
    fn colons_in_unquoted_property_names_belong_to_the_key() {
        let json: Value =
            serde_json::from_str(r#"{"data": {"ns:title": "Namespaced"}}"#).expect("json");
        let selector = JsonSelector::parse("data.ns:title").expect("selector");
        assert_eq!(selector.evaluate(&json), Some(&Value::from("Namespaced")));
        assert!(JsonSelector::parse("data.ns:title:contains(Namespaced)").is_ok());
        assert!(JsonSelector::parse("data:unknown(x)").is_err());
    }

    #[test]
    fn deeply_nested_json_selectors_are_rejected() {
        let deep = format!("{}a{}", ":not(".repeat(2000), ")".repeat(2000));
        let error = JsonSelector::parse(&deep).expect_err("deep selector");
        assert!(error.reason.contains("nesting"), "{}", error.reason);
        let has = format!("{}a{}", ":has(".repeat(2000), ")".repeat(2000));
        let error = JsonSelector::parse(&has).expect_err("deep has selector");
        assert!(error.reason.contains("nesting"), "{}", error.reason);
    }
}
