//! HTML response rows and fields.

use std::collections::HashMap;
use std::rc::Rc;
use std::time::Instant;

use ego_tree::NodeId;
use scraper::{ElementRef, Html};

use super::{MAX_ROWS, ParseState, ParsedRow, ReadResponse, ResponseError, RowState, SkippedRow};
use crate::model::SelectorBlock;
use crate::selector::{CssError, CssSelector, ElementNode};

enum CompiledCss {
    Scraper(scraper::Selector),
    Custom(CssSelector),
}

struct HtmlEngine {
    doc: Html,
    cache: HashMap<String, Result<Rc<CompiledCss>, String>>,
}

impl HtmlEngine {
    fn new(doc: Html) -> Self {
        Self {
            doc,
            cache: HashMap::new(),
        }
    }

    fn compile(&mut self, source: &str) -> Result<Rc<CompiledCss>, CssError> {
        if let Some(entry) = self.cache.get(source) {
            return match entry {
                Ok(compiled) => Ok(Rc::clone(compiled)),
                Err(reason) => Err(CssError::new(reason.clone())),
            };
        }
        let result = match scraper::Selector::parse(source) {
            Ok(selector) => Ok(CompiledCss::Scraper(selector)),
            Err(_) => CssSelector::parse(source, true).map(CompiledCss::Custom),
        };
        match result {
            Ok(compiled) => {
                let compiled = Rc::new(compiled);
                self.cache
                    .insert(source.to_owned(), Ok(Rc::clone(&compiled)));
                Ok(compiled)
            }
            Err(error) => {
                self.cache
                    .insert(source.to_owned(), Err(error.reason.clone()));
                Err(error)
            }
        }
    }

    fn query_relative(
        &mut self,
        row: NodeId,
        selector: &str,
        deadline: Option<Instant>,
    ) -> Result<Option<NodeId>, CssError> {
        let compiled = self.compile(selector)?;
        if starts_with_root(selector) {
            return select_first_global(&self.doc, &compiled, deadline);
        }
        if matches_node(&self.doc, &compiled, row, deadline)? {
            return Ok(Some(row));
        }
        select_first_descendant(&self.doc, &compiled, row, deadline)
    }

    fn query_all(
        &mut self,
        selector: &str,
        deadline: Option<Instant>,
    ) -> Result<Vec<NodeId>, CssError> {
        let compiled = self.compile(selector)?;
        select_all(&self.doc, &compiled, deadline)
    }
}

#[derive(Clone, Copy)]
struct HtmlElement<'a>(ElementRef<'a>);

impl<'a> ElementNode for HtmlElement<'a> {
    fn name(&self) -> &str {
        self.0.value().name()
    }

    fn attr(&self, name: &str) -> Option<&str> {
        if let Some(value) = self.0.attr(name) {
            return Some(value);
        }
        self.0
            .value()
            .attrs()
            .find(|(attribute, _)| attribute.eq_ignore_ascii_case(name))
            .map(|(_, value)| value)
    }

    fn parent_element(&self) -> Option<Self> {
        self.0.parent().and_then(ElementRef::wrap).map(Self)
    }

    fn prev_element_sibling(&self) -> Option<Self> {
        self.0
            .prev_siblings()
            .filter_map(ElementRef::wrap)
            .next()
            .map(Self)
    }

    fn next_element_sibling(&self) -> Option<Self> {
        self.0
            .next_siblings()
            .filter_map(ElementRef::wrap)
            .next()
            .map(Self)
    }

    fn same_element(&self, other: &Self) -> bool {
        self.0.id() == other.0.id()
    }

    fn each_child_element(&self, f: &mut dyn FnMut(Self)) {
        for child in self.0.children() {
            if let Some(element) = ElementRef::wrap(child) {
                f(Self(element));
            }
        }
    }

    fn append_text(&self, out: &mut String) {
        for text in self.0.text() {
            out.push_str(text);
        }
    }

    fn is_empty(&self) -> bool {
        !self
            .0
            .children()
            .any(|child| child.value().is_element() || child.value().is_text())
    }
}

pub(super) fn read(state: &mut ParseState<'_>, text: &str) -> Result<ReadResponse, ResponseError> {
    let document = Html::parse_document(text);
    check_parsed_document(&document).map_err(|reason| ResponseError {
        definition: state.definition.id.clone(),
        field: None,
        filter: None,
        reason,
    })?;
    let definition = state.definition;
    let rows = &definition.search.rows;
    let rows_selector = rows
        .selector
        .as_deref()
        .ok_or_else(|| state.selector_error("search.rows.selector", "rows selector is missing"))?;
    let rows_selector = state.render(rows_selector, &state.base, Some("search.rows.selector"))?;
    if rows_selector.trim().is_empty() {
        return Err(state.selector_error("search.rows.selector", "rows selector is empty"));
    }
    let mut engine = HtmlEngine::new(document);
    state.check_deadline(Some("search.rows.selector"))?;
    let selected = engine
        .query_all(&rows_selector, Some(state.deadline))
        .map_err(|error| state.selector_error("search.rows.selector", error.reason))?;
    let groups = if rows.after > 0 {
        merge_html_rows(&mut engine.doc, selected, rows.after as usize)
    } else {
        selected
    };
    let dropped_rows = groups.len().saturating_sub(MAX_ROWS);
    let mut response = ReadResponse {
        dropped_rows,
        ..ReadResponse::default()
    };
    for (index, row_node) in groups.into_iter().take(MAX_ROWS).enumerate() {
        state.check_deadline(Some("search.rows"))?;
        let mut row = RowState::new(&state.base, index);
        let mut keep_row = true;
        for field in &definition.search.fields {
            state.check_deadline(Some(field.name.as_str()))?;
            let outcome = eval_html_block(
                &mut engine,
                state,
                row_node,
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
        if row.date_missing()
            && let Some(dateheaders) = &rows.dateheaders
        {
            state.check_deadline(Some("search.rows.dateheaders"))?;
            let value = scan_dateheaders(&mut engine, state, row_node, dateheaders, &row.context)?;
            match value {
                Some(value) => row.set_date(value),
                None if !dateheaders.optional => {
                    response.skipped_rows.push(SkippedRow {
                        row_index: index,
                        field: Some("date".to_owned()),
                        reason: "no date header row found".to_owned(),
                    });
                    continue;
                }
                None => {}
            }
        }
        response.rows.push(ParsedRow { fields: row.fields });
    }
    Ok(response)
}

fn eval_html_block(
    engine: &mut HtmlEngine,
    state: &mut ParseState<'_>,
    row_node: NodeId,
    block: &SelectorBlock,
    context: &crate::template::TemplateContext,
    label: &str,
) -> Result<Option<String>, ResponseError> {
    if let Some(text) = state.eval_text_block(block, context, label)? {
        return Ok(Some(text));
    }
    let selection = if let Some(raw_selector) = block.selector.as_deref() {
        let selector = state.render(raw_selector, context, Some(label))?;
        if selector.trim().is_empty() {
            return Err(state.selector_error(label, "selector is empty"));
        }
        state.check_deadline(Some(label))?;
        engine
            .query_relative(row_node, &selector, Some(state.deadline))
            .map_err(|error| state.selector_error(label, error.reason))?
    } else {
        Some(row_node)
    };
    let Some(selection) = selection else {
        return Ok(None);
    };
    if let Some(remove) = block.remove.as_deref() {
        state.check_deadline(Some(label))?;
        let compiled = engine
            .compile(remove)
            .map_err(|error| state.selector_error(label, error.reason))?;
        let matched =
            select_descendant_matches(&engine.doc, &compiled, selection, Some(state.deadline))
                .map_err(|error| state.selector_error(label, error.reason))?;
        for id in matched {
            if let Some(mut node) = engine.doc.tree.get_mut(id) {
                node.detach();
            }
        }
    }
    if !block.case.is_empty() {
        let mut chosen: Option<&str> = None;
        for (case_selector, case_value) in &block.case {
            if case_selector.is_empty() {
                continue;
            }
            let matched = if case_selector == "*" {
                true
            } else {
                let compiled = engine.compile(case_selector).map_err(|error| {
                    state.selector_error(
                        label,
                        format!("case selector `{case_selector}`: {}", error.reason),
                    )
                })?;
                matches_node_or_descendant(
                    &engine.doc,
                    &compiled,
                    selection,
                    case_selector,
                    Some(state.deadline),
                )
                .map_err(|error| state.selector_error(label, error.reason))?
            };
            if matched {
                chosen = Some(case_value.as_str());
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
    let raw_value = if let Some(attribute) = block.attribute.as_deref() {
        let Some(element) = engine.doc.tree.get(selection).and_then(ElementRef::wrap) else {
            return Ok(None);
        };
        let Some(value) = html_attr(&element, attribute) else {
            return Ok(None);
        };
        value.to_owned()
    } else {
        let Some(element) = engine.doc.tree.get(selection).and_then(ElementRef::wrap) else {
            return Ok(None);
        };
        let mut text = String::new();
        for part in element.text() {
            text.push_str(part);
        }
        text
    };
    let trimmed = raw_value.trim().to_owned();
    let filtered = state.apply_filters(trimmed, &block.filters, context, Some(label))?;
    Ok(Some(filtered))
}

fn scan_dateheaders(
    engine: &mut HtmlEngine,
    state: &mut ParseState<'_>,
    row_node: NodeId,
    dateheaders: &SelectorBlock,
    context: &crate::template::TemplateContext,
) -> Result<Option<String>, ResponseError> {
    let mut candidate = previous_candidate(&engine.doc, row_node);
    while let Some(node) = candidate {
        state.check_deadline(Some("search.rows.dateheaders"))?;
        if let Some(value) = eval_html_block(
            engine,
            state,
            node,
            dateheaders,
            context,
            "search.rows.dateheaders",
        )? {
            return Ok(Some(value));
        }
        candidate = previous_candidate(&engine.doc, node);
    }
    Ok(None)
}

fn previous_candidate(doc: &Html, node: NodeId) -> Option<NodeId> {
    let element = doc.tree.get(node).and_then(ElementRef::wrap)?;
    if let Some(sibling) = element.prev_siblings().filter_map(ElementRef::wrap).next() {
        return Some(sibling.id());
    }
    let parent = element.parent().and_then(ElementRef::wrap)?;
    parent
        .prev_siblings()
        .filter_map(ElementRef::wrap)
        .next()
        .map(|element| element.id())
}

fn html_attr<'a>(element: &ElementRef<'a>, name: &str) -> Option<&'a str> {
    if let Some(value) = element.attr(name) {
        return Some(value);
    }
    element
        .value()
        .attrs()
        .find(|(attribute, _)| attribute.eq_ignore_ascii_case(name))
        .map(|(_, value)| value)
}

fn merge_html_rows(doc: &mut Html, rows: Vec<NodeId>, after: usize) -> Vec<NodeId> {
    let step = after.saturating_add(1).max(1);
    let mut groups = Vec::new();
    let mut index = 0_usize;
    while index < rows.len() {
        let first = rows[index];
        let end = (index + step).min(rows.len());
        for &following in &rows[index + 1..end] {
            let children: Vec<NodeId> = doc
                .tree
                .get(following)
                .map(|node| node.children().map(|child| child.id()).collect())
                .unwrap_or_default();
            for child in children {
                if let Some(mut parent) = doc.tree.get_mut(first) {
                    parent.append_id(child);
                }
            }
        }
        groups.push(first);
        index = end;
    }
    groups
}

fn check_parsed_document(document: &Html) -> Result<(), String> {
    let mut stack = vec![(document.tree.root(), 0_usize)];
    let mut nodes = 0_usize;
    while let Some((node, depth)) = stack.pop() {
        nodes += 1;
        if nodes > super::MAX_DOCUMENT_NODES {
            return Err(format!(
                "document holds more than {} nodes",
                super::MAX_DOCUMENT_NODES
            ));
        }
        if depth > super::MAX_DOCUMENT_DEPTH {
            return Err(format!(
                "document nesting depth exceeds {}",
                super::MAX_DOCUMENT_DEPTH
            ));
        }
        for child in node.children() {
            stack.push((child, depth + 1));
        }
    }
    Ok(())
}

fn check_timeout(counter: &mut usize, deadline: Option<Instant>) -> Result<(), CssError> {
    *counter = counter.wrapping_add(1);
    if (*counter).is_multiple_of(64) && deadline.is_some_and(|deadline| Instant::now() >= deadline)
    {
        return Err(CssError::timeout());
    }
    Ok(())
}

fn finish_timeout(deadline: Option<Instant>) -> Result<(), CssError> {
    if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
        Err(CssError::timeout())
    } else {
        Ok(())
    }
}

fn select_all(
    doc: &Html,
    compiled: &CompiledCss,
    deadline: Option<Instant>,
) -> Result<Vec<NodeId>, CssError> {
    let mut matches = Vec::new();
    let mut counter = 0_usize;
    match compiled {
        CompiledCss::Scraper(selector) => {
            for node in doc.tree.root().descendants() {
                check_timeout(&mut counter, deadline)?;
                let Some(element) = ElementRef::wrap(node) else {
                    continue;
                };
                if selector.matches(&element) {
                    matches.push(node.id());
                }
            }
        }
        CompiledCss::Custom(custom) => {
            let mut matcher = custom.matcher(deadline);
            for node in doc.tree.root().descendants() {
                let Some(element) = ElementRef::wrap(node) else {
                    continue;
                };
                if matcher.matches(HtmlElement(element)) {
                    matches.push(node.id());
                }
                if matcher.timed_out() {
                    return Err(CssError::timeout());
                }
            }
            matcher.finish()?;
        }
    }
    finish_timeout(deadline)?;
    Ok(matches)
}

fn select_first_global(
    doc: &Html,
    compiled: &CompiledCss,
    deadline: Option<Instant>,
) -> Result<Option<NodeId>, CssError> {
    let mut counter = 0_usize;
    match compiled {
        CompiledCss::Scraper(selector) => {
            for node in doc.tree.root().descendants() {
                check_timeout(&mut counter, deadline)?;
                let Some(element) = ElementRef::wrap(node) else {
                    continue;
                };
                if selector.matches(&element) {
                    return Ok(Some(node.id()));
                }
            }
        }
        CompiledCss::Custom(custom) => {
            let mut matcher = custom.matcher(deadline);
            for node in doc.tree.root().descendants() {
                let Some(element) = ElementRef::wrap(node) else {
                    continue;
                };
                if matcher.matches(HtmlElement(element)) {
                    matcher.finish()?;
                    return Ok(Some(node.id()));
                }
                if matcher.timed_out() {
                    return Err(CssError::timeout());
                }
            }
            matcher.finish()?;
        }
    }
    finish_timeout(deadline)?;
    Ok(None)
}

fn select_first_descendant(
    doc: &Html,
    compiled: &CompiledCss,
    root: NodeId,
    deadline: Option<Instant>,
) -> Result<Option<NodeId>, CssError> {
    let Some(root_node) = doc.tree.get(root) else {
        return Ok(None);
    };
    let mut counter = 0_usize;
    match compiled {
        CompiledCss::Scraper(selector) => {
            for node in root_node.descendants().skip(1) {
                check_timeout(&mut counter, deadline)?;
                let Some(element) = ElementRef::wrap(node) else {
                    continue;
                };
                if selector.matches(&element) {
                    return Ok(Some(node.id()));
                }
            }
        }
        CompiledCss::Custom(custom) => {
            let mut matcher = custom.matcher(deadline);
            for node in root_node.descendants().skip(1) {
                let Some(element) = ElementRef::wrap(node) else {
                    continue;
                };
                if matcher.matches(HtmlElement(element)) {
                    matcher.finish()?;
                    return Ok(Some(node.id()));
                }
                if matcher.timed_out() {
                    return Err(CssError::timeout());
                }
            }
            matcher.finish()?;
        }
    }
    finish_timeout(deadline)?;
    Ok(None)
}

fn select_descendant_matches(
    doc: &Html,
    compiled: &CompiledCss,
    root: NodeId,
    deadline: Option<Instant>,
) -> Result<Vec<NodeId>, CssError> {
    let Some(root_node) = doc.tree.get(root) else {
        return Ok(Vec::new());
    };
    let mut matches = Vec::new();
    let mut counter = 0_usize;
    match compiled {
        CompiledCss::Scraper(selector) => {
            for node in root_node.descendants().skip(1) {
                check_timeout(&mut counter, deadline)?;
                let Some(element) = ElementRef::wrap(node) else {
                    continue;
                };
                if selector.matches(&element) {
                    matches.push(node.id());
                }
            }
        }
        CompiledCss::Custom(custom) => {
            let mut matcher = custom.matcher(deadline);
            for node in root_node.descendants().skip(1) {
                let Some(element) = ElementRef::wrap(node) else {
                    continue;
                };
                if matcher.matches(HtmlElement(element)) {
                    matches.push(node.id());
                }
                if matcher.timed_out() {
                    return Err(CssError::timeout());
                }
            }
            matcher.finish()?;
        }
    }
    finish_timeout(deadline)?;
    Ok(matches)
}

fn matches_node(
    doc: &Html,
    compiled: &CompiledCss,
    node: NodeId,
    deadline: Option<Instant>,
) -> Result<bool, CssError> {
    let Some(element) = doc.tree.get(node).and_then(ElementRef::wrap) else {
        return Ok(false);
    };
    finish_timeout(deadline)?;
    match compiled {
        CompiledCss::Scraper(selector) => Ok(selector.matches(&element)),
        CompiledCss::Custom(custom) => {
            let mut matcher = custom.matcher(deadline);
            let matched = matcher.matches(HtmlElement(element));
            matcher.finish()?;
            Ok(matched)
        }
    }
}

fn matches_node_or_descendant(
    doc: &Html,
    compiled: &CompiledCss,
    selection: NodeId,
    selector_source: &str,
    deadline: Option<Instant>,
) -> Result<bool, CssError> {
    if starts_with_root(selector_source) {
        return Ok(select_first_global(doc, compiled, deadline)?.is_some());
    }
    if matches_node(doc, compiled, selection, deadline)? {
        return Ok(true);
    }
    Ok(select_first_descendant(doc, compiled, selection, deadline)?.is_some())
}

fn starts_with_root(selector: &str) -> bool {
    let trimmed = selector.trim_start();
    let Some(rest) = trimmed.strip_prefix(":root") else {
        return false;
    };
    !rest.chars().next().is_some_and(|character| {
        character.is_alphanumeric() || character == '-' || character == '_'
    })
}
