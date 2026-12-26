//! Declarative rule filters over persisted event fields and prompt templates
//! (ADR 0015, issue #526). Filter values are data, never expressions.

use serde_json::{Map, Value};

const OPERATORS: [&str; 12] = [
    "eq",
    "ne",
    "in",
    "notIn",
    "contains",
    "startsWith",
    "endsWith",
    "exists",
    "gt",
    "gte",
    "lt",
    "lte",
];

/// The fields of one persisted domain event that filters and templates read.
#[derive(Debug, Clone, Copy)]
pub struct RuleEvent<'a> {
    pub id: i32,
    pub kind: &'a str,
    pub actor: &'a str,
    pub payload: &'a Value,
    pub dedupe_key: Option<&'a str>,
    pub created_at: &'a str,
}

/// Checks that `filters` is a JSON object of field paths to conditions.
/// Each condition is a literal value or an object of supported operators.
pub fn validate_filters(filters: &Value) -> Result<(), String> {
    let Some(map) = filters.as_object() else {
        return Err("must be an object of field paths to conditions".to_owned());
    };
    for (path, condition) in map {
        validate_path(path)?;
        validate_condition(path, condition)?;
    }
    Ok(())
}

fn validate_path(path: &str) -> Result<(), String> {
    if path.is_empty() || path.split('.').any(|part| part.is_empty()) {
        return Err(format!("field `{path}` must be a non-empty dotted path"));
    }
    Ok(())
}

fn is_operator_object(condition: &Value) -> Option<&Map<String, Value>> {
    let map = condition.as_object()?;
    if map.keys().any(|key| OPERATORS.contains(&key.as_str())) {
        Some(map)
    } else {
        None
    }
}

fn validate_condition(path: &str, condition: &Value) -> Result<(), String> {
    let Some(operators) = is_operator_object(condition) else {
        return Ok(());
    };
    for (operator, operand) in operators {
        if !OPERATORS.contains(&operator.as_str()) {
            return Err(format!(
                "condition on `{path}` uses unknown operator `{operator}`"
            ));
        }
        let valid = match operator.as_str() {
            "in" | "notIn" => operand.is_array(),
            "startsWith" | "endsWith" => operand.is_string(),
            "exists" => operand.is_boolean(),
            "gt" | "gte" | "lt" | "lte" => operand.is_number() || operand.is_string(),
            _ => true,
        };
        if !valid {
            return Err(format!(
                "operator `{operator}` on `{path}` has an invalid operand"
            ));
        }
    }
    Ok(())
}

enum Resolved<'a> {
    Borrowed(&'a Value),
    Owned(Value),
}

impl Resolved<'_> {
    fn value(&self) -> &Value {
        match self {
            Self::Borrowed(value) => value,
            Self::Owned(value) => value,
        }
    }
}

/// Whether `event` satisfies every filter condition. An empty or missing
/// filter object matches every event.
pub fn matches_filters(filters: &Value, event: &RuleEvent<'_>) -> bool {
    let Some(map) = filters.as_object() else {
        return false;
    };
    if map.is_empty() {
        return true;
    }
    map.iter().all(|(path, condition)| {
        let value = resolve(event, path);
        matches_condition(value.as_ref().map(Resolved::value), condition)
    })
}

fn resolve<'a>(event: &RuleEvent<'a>, path: &str) -> Option<Resolved<'a>> {
    match path {
        "id" => Some(Resolved::Owned(Value::from(event.id))),
        "kind" => Some(Resolved::Owned(Value::String(event.kind.to_owned()))),
        "actor" => Some(Resolved::Owned(Value::String(event.actor.to_owned()))),
        "dedupeKey" => Some(Resolved::Owned(match event.dedupe_key {
            Some(key) => Value::String(key.to_owned()),
            None => Value::Null,
        })),
        "createdAt" => Some(Resolved::Owned(Value::String(event.created_at.to_owned()))),
        "payload" => Some(Resolved::Borrowed(event.payload)),
        _ if let Some(rest) = path.strip_prefix("payload.") => {
            resolve_in(event.payload, rest).map(Resolved::Borrowed)
        }
        _ => resolve_in(event.payload, path).map(Resolved::Borrowed),
    }
}

fn resolve_in<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    let mut current = root;
    for part in path.split('.') {
        current = current.as_object()?.get(part)?;
    }
    Some(current)
}

fn matches_condition(actual: Option<&Value>, condition: &Value) -> bool {
    let Some(operators) = is_operator_object(condition) else {
        return actual == Some(condition);
    };
    operators
        .iter()
        .all(|(operator, operand)| match operator.as_str() {
            "eq" => actual == Some(operand),
            "ne" => actual != Some(operand),
            "in" => operand
                .as_array()
                .is_some_and(|values| actual.is_some_and(|value| values.contains(value))),
            "notIn" => operand
                .as_array()
                .is_some_and(|values| actual.is_none_or(|value| !values.contains(value))),
            "contains" => match (actual, operand) {
                (Some(Value::String(text)), Value::String(needle)) => text.contains(needle),
                (Some(Value::Array(items)), expected) => items.contains(expected),
                _ => false,
            },
            "startsWith" => match (actual, operand) {
                (Some(Value::String(text)), Value::String(prefix)) => text.starts_with(prefix),
                _ => false,
            },
            "endsWith" => match (actual, operand) {
                (Some(Value::String(text)), Value::String(suffix)) => text.ends_with(suffix),
                _ => false,
            },
            "exists" => operand
                .as_bool()
                .is_some_and(|wanted| actual.is_some() == wanted),
            "gt" | "gte" | "lt" | "lte" => compare(actual, operand, operator.as_str()),
            _ => false,
        })
}

fn compare(actual: Option<&Value>, operand: &Value, operator: &str) -> bool {
    let Some(actual) = actual else {
        return false;
    };
    let Some(ordering) = ordering(actual, operand) else {
        return false;
    };
    match operator {
        "gt" => ordering.is_gt(),
        "gte" => ordering.is_ge(),
        "lt" => ordering.is_lt(),
        "lte" => ordering.is_le(),
        _ => false,
    }
}

fn ordering(actual: &Value, operand: &Value) -> Option<std::cmp::Ordering> {
    match (actual, operand) {
        (Value::Number(left), Value::Number(right)) => compare_numbers(left, right),
        (Value::String(left), Value::String(right)) => Some(left.cmp(right)),
        _ => None,
    }
}

fn compare_numbers(
    left: &serde_json::Number,
    right: &serde_json::Number,
) -> Option<std::cmp::Ordering> {
    if let (Some(left), Some(right)) = (left.as_i64(), right.as_i64()) {
        return Some(left.cmp(&right));
    }
    if let (Some(left), Some(right)) = (left.as_u64(), right.as_u64()) {
        return Some(left.cmp(&right));
    }
    if let (Some(left), Some(right)) = (left.as_u64(), right.as_i64()) {
        if right < 0 {
            return Some(std::cmp::Ordering::Greater);
        }
        return Some(left.cmp(&(right as u64)));
    }
    if let (Some(left), Some(right)) = (left.as_i64(), right.as_u64()) {
        if left < 0 {
            return Some(std::cmp::Ordering::Less);
        }
        return Some((left as u64).cmp(&right));
    }
    left.as_f64()?.partial_cmp(&right.as_f64()?)
}

/// Replaces `{{path}}` placeholders in `template` with event fields. Paths
/// resolve against the event (`kind`, `actor`, `payload`, `id`, `dedupeKey`,
/// `createdAt`) and then against `payload` directly. A missing or null field
/// renders as empty; a non-string value renders as JSON.
pub fn render_prompt(template: &str, event: &RuleEvent<'_>) -> String {
    let mut rendered = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        rendered.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            rendered.push_str(&rest[start..]);
            return rendered;
        };
        let path = after[..end].trim();
        if let Some(value) = resolve(event, path) {
            match value.value() {
                Value::Null => {}
                Value::String(text) => rendered.push_str(text),
                other => rendered.push_str(&other.to_string()),
            }
        }
        rest = &after[end + 2..];
    }
    rendered.push_str(rest);
    rendered
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn event(payload: Value) -> RuleEvent<'static> {
        RuleEvent {
            id: 7,
            kind: "release.grabbed",
            actor: "u1",
            payload: Box::leak(Box::new(payload)),
            dedupe_key: Some("download:7"),
            created_at: "2026-12-20T00:00:00.000Z",
        }
    }

    #[test]
    fn validates_paths_operators_and_operands() {
        assert!(validate_filters(&json!({})).is_ok());
        assert!(
            validate_filters(&json!({
                "movieId": 7,
                "title": { "contains": "Dune" },
                "year": { "gte": 2020 },
                "libraryId": { "in": [1, 2] },
                "nested": { "exists": true },
                "tags": ["a", "b"],
            }))
            .is_ok()
        );
        assert!(validate_filters(&json!([])).is_err());
        assert!(validate_filters(&json!({ "": 1 })).is_err());
        assert!(validate_filters(&json!({ "a..b": 1 })).is_err());
        assert!(validate_filters(&json!({ "a": { "eq": 1, "wat": 2 } })).is_err());
        assert!(validate_filters(&json!({ "a": { "in": 1 } })).is_err());
        assert!(validate_filters(&json!({ "a": { "exists": "yes" } })).is_err());
    }

    #[test]
    fn matches_literal_equality_and_declarative_operators() {
        let event = event(json!({
            "movieId": 7,
            "title": "Dune Part Two",
            "year": 2024,
            "tags": ["sci-fi", "drama"],
            "nested": { "kind": "remux" }
        }));
        assert!(matches_filters(&json!({}), &event));
        assert!(matches_filters(&json!({ "movieId": 7 }), &event));
        assert!(!matches_filters(&json!({ "movieId": 8 }), &event));
        assert!(matches_filters(
            &json!({ "title": { "contains": "Dune", "startsWith": "Dune", "endsWith": "Two" } }),
            &event
        ));
        assert!(matches_filters(
            &json!({ "year": { "gte": 2024, "lt": 2025 } }),
            &event
        ));
        assert!(matches_filters(
            &json!({ "movieId": { "ne": 8, "in": [7, 9] } }),
            &event
        ));
        assert!(!matches_filters(
            &json!({ "movieId": { "notIn": [7, 9] } }),
            &event
        ));
        assert!(matches_filters(
            &json!({ "tags": { "contains": "sci-fi" } }),
            &event
        ));
        assert!(matches_filters(&json!({ "nested.kind": "remux" }), &event));
        assert!(matches_filters(
            &json!({ "payload.nested.kind": "remux" }),
            &event
        ));
        assert!(matches_filters(
            &json!({ "kind": "release.grabbed", "actor": "u1" }),
            &event
        ));
        assert!(matches_filters(
            &json!({ "missing": { "exists": false } }),
            &event
        ));
        assert!(!matches_filters(
            &json!({ "missing": { "exists": true } }),
            &event
        ));
        assert!(!matches_filters(
            &json!({ "missing": { "eq": null } }),
            &event
        ));
    }

    #[test]
    fn integer_comparisons_keep_precision_above_two_to_the_53() {
        let event = event(json!({
            "big": 9007199254740993i64,
            "same": 9007199254740992i64,
            "huge": 18446744073709551615u64,
        }));
        assert!(matches_filters(
            &json!({ "big": { "gt": 9007199254740992i64 } }),
            &event
        ));
        assert!(!matches_filters(
            &json!({ "same": { "gt": 9007199254740992i64 } }),
            &event
        ));
        assert!(matches_filters(
            &json!({ "huge": { "gt": 9007199254740993i64 } }),
            &event
        ));
        assert!(!matches_filters(
            &json!({ "big": { "lte": 9007199254740992i64 } }),
            &event
        ));
    }

    #[test]
    fn renders_prompt_placeholders_from_event_and_payload() {
        let event = event(json!({
            "movieId": 7,
            "title": "Dune",
            "nested": { "ok": true }
        }));
        let rendered = render_prompt(
            "{{kind}} by {{actor}} (#{{id}}): {{title}} payload={{payload.movieId}} nested={{nested.ok}} missing={{nope}}",
            &event,
        );
        assert_eq!(
            rendered,
            "release.grabbed by u1 (#7): Dune payload=7 nested=true missing="
        );
        assert_eq!(
            render_prompt("no placeholders {{ broken", &event),
            "no placeholders {{ broken"
        );
    }
}
