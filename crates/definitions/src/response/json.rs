//! JSON response rows and fields.

use std::collections::HashMap;
use std::fmt;
use std::rc::Rc;

use serde::de::{self, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Number, Value};

use super::{
    MAX_DOCUMENT_DEPTH, MAX_DOCUMENT_NODES, MAX_ROWS, ParseState, ParsedRow, ReadResponse,
    ResponseError, RowState,
};
use crate::model::SelectorBlock;
use crate::selector::{
    CssError, JsonSelector, json_field_value, parse_json_path, select_json_path,
};

type JsonCache = HashMap<String, Result<Rc<JsonSelector>, String>>;

fn compile_json(cache: &mut JsonCache, source: &str) -> Result<Rc<JsonSelector>, CssError> {
    if let Some(entry) = cache.get(source) {
        return match entry {
            Ok(selector) => Ok(Rc::clone(selector)),
            Err(reason) => Err(CssError::new(reason.clone())),
        };
    }
    match JsonSelector::parse(source) {
        Ok(selector) => {
            let selector = Rc::new(selector);
            cache.insert(source.to_owned(), Ok(Rc::clone(&selector)));
            Ok(selector)
        }
        Err(error) => {
            cache.insert(source.to_owned(), Err(error.reason.clone()));
            Err(error)
        }
    }
}

pub(super) fn error(
    state: &mut ParseState<'_>,
    text: &str,
    block: &crate::model::ErrorBlock,
) -> Result<Option<String>, ResponseError> {
    if text.trim().is_empty() {
        return Ok(None);
    }
    let root: Value = serde_json::from_str(text)
        .map_err(|error| json_parse_error(&state.definition.id, error))?;
    let base = state.base.clone();
    let selector = state.render(&block.selector, &base, Some("search.error"))?;
    if selector.trim().is_empty() {
        return Err(state.selector_error("search.error", "selector is empty"));
    }
    let mut cache = JsonCache::new();
    let compiled = compile_json(&mut cache, &selector)
        .map_err(|error| state.selector_error("search.error", error.reason))?;
    state.check_deadline(Some("search.error"))?;
    let Some(token) = compiled.evaluate(&root) else {
        return Ok(None);
    };
    if let Some(message_block) = &block.message {
        let value = eval_json_block(
            state,
            &mut cache,
            token,
            message_block,
            &base,
            "search.error.message",
        )?;
        if let Some(value) = value {
            let trimmed = value.trim().to_owned();
            if !trimmed.is_empty() {
                return Ok(Some(trimmed));
            }
        }
    }
    Ok(Some(
        json_field_value(token)
            .unwrap_or_default()
            .trim()
            .to_owned(),
    ))
}

pub(super) fn read(state: &mut ParseState<'_>, text: &str) -> Result<ReadResponse, ResponseError> {
    let mut limit_state = JsonLimitState { nodes: 0 };
    let mut deserializer = serde_json::Deserializer::from_str(text);
    let root = LimitedJson {
        state: &mut limit_state,
        depth: 0,
    }
    .deserialize(&mut deserializer)
    .map_err(|error| json_parse_error(&state.definition.id, error))?;
    deserializer
        .end()
        .map_err(|error| json_parse_error(&state.definition.id, error))?;
    let definition = state.definition;
    let rows = &definition.search.rows;
    let base_context = state.base.clone();
    let mut cache = JsonCache::new();
    let mut response = ReadResponse::default();
    if rows.remove.is_some() {
        return Err(state.selector_error(
            "search.rows.remove",
            "rows.remove is not supported for JSON responses",
        ));
    }
    if let Some(count_block) = &rows.count {
        state.check_deadline(Some("search.rows.count"))?;
        let value = eval_json_block(
            state,
            &mut cache,
            &root,
            count_block,
            &base_context,
            "search.rows.count",
        )?;
        if let Some(value) = value
            && let Ok(count) = value.trim().parse::<i64>()
        {
            response.total_count = Some(count);
            if count < 1 {
                return Ok(response);
            }
        }
    }
    let rows_selector_raw = match rows.selector.as_deref() {
        Some(selector) => selector,
        None if rows.optional => return Ok(response),
        None => {
            return Err(state.selector_error("search.rows.selector", "rows selector is missing"));
        }
    };
    let rows_selector_text = state.render(
        rows_selector_raw,
        &base_context,
        Some("search.rows.selector"),
    )?;
    if rows_selector_text.trim().is_empty() {
        return Err(state.selector_error("search.rows.selector", "rows selector is empty"));
    }
    state.check_deadline(Some("search.rows.selector"))?;
    let rows_selector = compile_json(&mut cache, &rows_selector_text)
        .map_err(|error| state.selector_error("search.rows.selector", error.reason))?;
    let Some(items) = rows_selector.select_rows(&root) else {
        if rows.missing_attribute_equals_no_results || rows.optional {
            return Ok(response);
        }
        return Err(state.selector_error(
            "search.rows.selector",
            format!("rows selector `{rows_selector_text}` did not select a JSON array"),
        ));
    };
    let attribute_steps = match rows.attribute.as_deref() {
        Some(source) => Some(
            parse_json_path(source)
                .map_err(|error| state.selector_error("search.rows.attribute", error.reason))?,
        ),
        None => None,
    };
    let mut candidate_index = 0_usize;
    for item in items {
        state.check_deadline(Some("search.rows"))?;
        if !item.is_object() {
            continue;
        }
        if !rows_selector.filters_match(item) {
            continue;
        }
        let attribute_value = match &attribute_steps {
            Some(steps) => {
                let selected = select_json_path(item, steps);
                if selected.is_none() {
                    if rows.missing_attribute_equals_no_results {
                        continue;
                    }
                    return Err(state.selector_error(
                        "search.rows.attribute",
                        format!(
                            "row attribute `{}` is missing",
                            rows.attribute.as_deref().unwrap_or_default()
                        ),
                    ));
                }
                selected
            }
            None => Some(item),
        };
        let Some(attribute_value) = attribute_value else {
            continue;
        };
        let sub_rows = row_objects(attribute_value, rows.multiple);
        for sub_row in sub_rows {
            if candidate_index >= MAX_ROWS {
                response.dropped_rows += 1;
                candidate_index += 1;
                continue;
            }
            let index = candidate_index;
            candidate_index += 1;
            let mut row = RowState::new(&base_context, index);
            let mut keep_row = true;
            for field in &definition.search.fields {
                state.check_deadline(Some(field.name.as_str()))?;
                let parent = if field
                    .selector
                    .selector
                    .as_deref()
                    .is_some_and(|selector| selector.starts_with(".."))
                {
                    item
                } else {
                    sub_row
                };
                let outcome = eval_json_block(
                    state,
                    &mut cache,
                    parent,
                    &field.selector,
                    &row.context,
                    field.name.as_str(),
                )?;
                if !state.finish_field(&mut row, field, outcome, &mut response.skipped_rows)? {
                    keep_row = false;
                    break;
                }
            }
            if !keep_row {
                continue;
            }
            if !state.apply_row_filters(&row, &mut response.skipped_rows)? {
                continue;
            }
            response.rows.push(ParsedRow { fields: row.fields });
        }
    }
    Ok(response)
}

fn row_objects(value: &Value, multiple: bool) -> Vec<&Value> {
    if multiple {
        match value {
            Value::Array(items) => items.iter().filter(|item| item.is_object()).collect(),
            Value::Object(map) => map.values().filter(|item| item.is_object()).collect(),
            _ => Vec::new(),
        }
    } else if value.is_object() {
        vec![value]
    } else {
        Vec::new()
    }
}

fn eval_json_block(
    state: &mut ParseState<'_>,
    cache: &mut JsonCache,
    parent: &Value,
    block: &SelectorBlock,
    context: &crate::template::TemplateContext,
    label: &str,
) -> Result<Option<String>, ResponseError> {
    if let Some(text) = state.eval_text_block(block, context, label)? {
        return Ok(Some(text));
    }
    state.check_deadline(Some(label))?;
    let mut value: Option<String> = None;
    if let Some(raw_selector) = block.selector.as_deref() {
        let rendered = state.render(raw_selector, context, Some(label))?;
        if rendered.trim().is_empty() {
            return Ok(None);
        }
        let selector = compile_json(cache, &rendered)
            .map_err(|error| state.selector_error(label, error.reason))?;
        let Some(token) = selector.evaluate(parent) else {
            return Ok(None);
        };
        value = json_field_value(token);
    }
    if !block.case.is_empty() {
        let mut chosen: Option<&str> = None;
        for (key, template) in &block.case {
            let matches = key == "*" || value.as_deref().is_some_and(|value| value == key.as_str());
            if matches {
                chosen = Some(template.as_str());
                break;
            }
        }
        let Some(chosen) = chosen else {
            return Ok(None);
        };
        let rendered = state.render(chosen, context, Some(label))?;
        let trimmed = rendered.trim().to_owned();
        let filtered = state.apply_filters(trimmed, &block.filters, context, Some(label))?;
        return Ok(Some(filtered));
    }
    let Some(value) = value else {
        return Ok(None);
    };
    let trimmed = value.trim().to_owned();
    let filtered = state.apply_filters(trimmed, &block.filters, context, Some(label))?;
    Ok(Some(filtered))
}

struct JsonLimitState {
    nodes: usize,
}

struct LimitedJson<'a> {
    state: &'a mut JsonLimitState,
    depth: usize,
}

impl<'de> DeserializeSeed<'de> for LimitedJson<'_> {
    type Value = Value;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        self.state.nodes += 1;
        if self.state.nodes > MAX_DOCUMENT_NODES {
            return Err(de::Error::custom(format!(
                "JSON document holds more than {MAX_DOCUMENT_NODES} nodes"
            )));
        }
        if self.depth > MAX_DOCUMENT_DEPTH {
            return Err(de::Error::custom(format!(
                "JSON document nesting depth exceeds {MAX_DOCUMENT_DEPTH}"
            )));
        }
        deserializer.deserialize_any(LimitedJsonVisitor {
            state: self.state,
            depth: self.depth,
        })
    }
}

struct LimitedJsonVisitor<'a> {
    state: &'a mut JsonLimitState,
    depth: usize,
}

impl<'de> Visitor<'de> for LimitedJsonVisitor<'_> {
    type Value = Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("any JSON value")
    }

    fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E> {
        Ok(Value::Bool(value))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E> {
        Ok(Value::Number(value.into()))
    }

    fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E> {
        Ok(Value::Number(value.into()))
    }

    fn visit_f64<E>(self, value: f64) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Number::from_f64(value)
            .map(Value::Number)
            .ok_or_else(|| E::custom("non-finite JSON number"))
    }

    fn visit_str<E>(self, value: &str) -> Result<Self::Value, E> {
        Ok(Value::String(value.to_owned()))
    }

    fn visit_string<E>(self, value: String) -> Result<Self::Value, E> {
        Ok(Value::String(value))
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(Value::Null)
    }

    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok(Value::Null)
    }

    fn visit_some<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        LimitedJson {
            state: self.state,
            depth: self.depth,
        }
        .deserialize(deserializer)
    }

    fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        let mut items = Vec::new();
        while let Some(value) = seq.next_element_seed(LimitedJson {
            state: &mut *self.state,
            depth: self.depth + 1,
        })? {
            items.push(value);
        }
        Ok(Value::Array(items))
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let mut object = serde_json::Map::new();
        while let Some(key) = map.next_key::<String>()? {
            let value = map.next_value_seed(LimitedJson {
                state: &mut *self.state,
                depth: self.depth + 1,
            })?;
            object.insert(key, value);
        }
        Ok(Value::Object(object))
    }
}

fn json_parse_error(definition: &str, error: serde_json::Error) -> ResponseError {
    let message = error.to_string();
    let reason = if message.contains("JSON document holds more than")
        || message.contains("JSON document nesting depth")
    {
        message
            .split(" at line ")
            .next()
            .unwrap_or(message.as_str())
            .to_owned()
    } else if message.contains("recursion limit exceeded") {
        format!("JSON document nesting depth exceeds {MAX_DOCUMENT_DEPTH}")
    } else {
        format!("invalid JSON response: {message}")
    };
    ResponseError {
        definition: definition.to_owned(),
        field: None,
        filter: None,
        reason,
    }
}
