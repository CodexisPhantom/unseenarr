//! JSON response rows and fields.

use std::collections::HashMap;
use std::rc::Rc;

use serde_json::Value;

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

pub(super) fn read(state: &mut ParseState<'_>, text: &str) -> Result<ReadResponse, ResponseError> {
    let root: Value = serde_json::from_str(text).map_err(|error| ResponseError {
        definition: state.definition.id.clone(),
        field: None,
        filter: None,
        reason: format!("invalid JSON response: {error}"),
    })?;
    check_json_limits(&root, &state.definition.id)?;
    let definition = state.definition;
    let rows = &definition.search.rows;
    let base_context = state.base.clone();
    let mut cache = JsonCache::new();
    let mut response = ReadResponse::default();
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
    let rows_selector_raw = rows
        .selector
        .as_deref()
        .ok_or_else(|| state.selector_error("search.rows.selector", "rows selector is missing"))?;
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
        if rows.missing_attribute_equals_no_results {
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
        let raw_selector = raw_selector.trim_start_matches('.');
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

fn check_json_limits(value: &Value, definition: &str) -> Result<(), ResponseError> {
    let mut stack = vec![(value, 0_usize)];
    let mut nodes = 0_usize;
    while let Some((value, depth)) = stack.pop() {
        nodes += 1;
        if nodes > MAX_DOCUMENT_NODES {
            return Err(ResponseError {
                definition: definition.to_owned(),
                field: None,
                filter: None,
                reason: format!("JSON document holds more than {MAX_DOCUMENT_NODES} nodes"),
            });
        }
        if depth > MAX_DOCUMENT_DEPTH {
            return Err(ResponseError {
                definition: definition.to_owned(),
                field: None,
                filter: None,
                reason: format!("JSON document nesting depth exceeds {MAX_DOCUMENT_DEPTH}"),
            });
        }
        match value {
            Value::Array(items) => {
                for item in items {
                    stack.push((item, depth + 1));
                }
            }
            Value::Object(map) => {
                for item in map.values() {
                    stack.push((item, depth + 1));
                }
            }
            _ => {}
        }
    }
    Ok(())
}
