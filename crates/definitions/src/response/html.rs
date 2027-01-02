//! HTML response rows and fields.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Instant;

use ego_tree::NodeId;
use scraper::{ElementRef, Html};

use super::{
    MAX_DOCUMENT_DEPTH, MAX_DOCUMENT_NODES, MAX_ROWS, ParseState, ParsedRow, ReadResponse,
    ResponseError, RowState, SkippedRow, selector_uses_root,
};
use crate::model::SelectorBlock;
use crate::selector::{CssError, CssSelector, ElementNode};

enum CompiledCss {
    Scraper(scraper::Selector),
    Custom(CssSelector),
}

pub(super) struct HtmlEngine {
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
        visible: HtmlVisible<'_>,
    ) -> Result<Option<NodeId>, CssError> {
        let compiled = self.compile(selector)?;
        if selector_uses_root(selector) {
            return select_first_global(&self.doc, &compiled, deadline, visible);
        }
        if matches_node(&self.doc, &compiled, row, deadline, visible)? {
            return Ok(Some(row));
        }
        select_first_descendant(&self.doc, &compiled, row, deadline, visible)
    }

    fn query_all(
        &mut self,
        selector: &str,
        deadline: Option<Instant>,
        visible: HtmlVisible<'_>,
    ) -> Result<Vec<NodeId>, CssError> {
        let compiled = self.compile(selector)?;
        select_all(&self.doc, &compiled, deadline, visible)
    }
}

#[derive(Clone, Copy, Default)]
struct HtmlVisible<'a> {
    primary: Option<&'a HashSet<NodeId>>,
    secondary: Option<&'a HashSet<NodeId>>,
}

impl<'a> HtmlVisible<'a> {
    fn none() -> Self {
        Self::default()
    }

    fn one(set: &'a HashSet<NodeId>) -> Self {
        Self {
            primary: Some(set),
            secondary: None,
        }
    }

    fn contains(&self, id: NodeId) -> bool {
        self.primary.is_some_and(|set| set.contains(&id))
            || self.secondary.is_some_and(|set| set.contains(&id))
    }

    fn active(&self) -> bool {
        self.primary.is_some() || self.secondary.is_some()
    }
}

fn node_is_hidden(element: &ElementRef<'_>, visible: HtmlVisible<'_>) -> bool {
    if !visible.active() {
        return false;
    }
    if visible.contains(element.id()) {
        return true;
    }
    let mut current = element.parent();
    while let Some(node) = current {
        if visible.contains(node.id()) {
            return true;
        }
        current = node.parent();
    }
    false
}

fn append_visible_text(element: ElementRef<'_>, visible: HtmlVisible<'_>, out: &mut String) {
    for child in element.children() {
        if visible.contains(child.id()) {
            continue;
        }
        if let Some(text) = child.value().as_text() {
            out.push_str(text);
        } else if let Some(child_element) = ElementRef::wrap(child) {
            append_visible_text(child_element, visible, out);
        }
    }
}

#[derive(Clone, Copy)]
struct HtmlElement<'a> {
    element: ElementRef<'a>,
    visible: HtmlVisible<'a>,
}

impl<'a> ElementNode for HtmlElement<'a> {
    fn name(&self) -> &str {
        self.element.value().name()
    }

    fn attr(&self, name: &str) -> Option<&str> {
        if let Some(value) = self.element.attr(name) {
            return Some(value);
        }
        self.element
            .value()
            .attrs()
            .find(|(attribute, _)| attribute.eq_ignore_ascii_case(name))
            .map(|(_, value)| value)
    }

    fn parent_element(&self) -> Option<Self> {
        let parent = self.element.parent().and_then(ElementRef::wrap)?;
        if self.visible.contains(parent.id()) {
            return None;
        }
        Some(Self {
            element: parent,
            visible: self.visible,
        })
    }

    fn prev_element_sibling(&self) -> Option<Self> {
        self.element
            .prev_siblings()
            .filter_map(ElementRef::wrap)
            .find(|element| !self.visible.contains(element.id()))
            .map(|element| Self {
                element,
                visible: self.visible,
            })
    }

    fn next_element_sibling(&self) -> Option<Self> {
        self.element
            .next_siblings()
            .filter_map(ElementRef::wrap)
            .find(|element| !self.visible.contains(element.id()))
            .map(|element| Self {
                element,
                visible: self.visible,
            })
    }

    fn same_element(&self, other: &Self) -> bool {
        self.element.id() == other.element.id()
    }

    fn each_child_element(&self, f: &mut dyn FnMut(Self)) {
        for child in self.element.children() {
            if let Some(element) = ElementRef::wrap(child)
                && !self.visible.contains(element.id())
            {
                f(Self {
                    element,
                    visible: self.visible,
                });
            }
        }
    }

    fn append_text(&self, out: &mut String) {
        append_visible_text(self.element, self.visible, out);
    }

    fn is_empty(&self) -> bool {
        !self.element.children().any(|child| {
            !self.visible.contains(child.id())
                && (child.value().is_element() || child.value().is_text())
        })
    }
}

pub(super) fn error_engine(
    state: &ParseState<'_>,
    text: &str,
) -> Result<HtmlEngine, ResponseError> {
    check_html_bounds(text).map_err(|reason| ResponseError {
        definition: state.definition.id.clone(),
        field: Some("search.error".to_owned()),
        filter: None,
        reason,
    })?;
    let document = Html::parse_document(text);
    check_parsed_document(&document).map_err(|reason| ResponseError {
        definition: state.definition.id.clone(),
        field: Some("search.error".to_owned()),
        filter: None,
        reason,
    })?;
    Ok(HtmlEngine::new(document))
}

pub(super) fn error(
    state: &mut ParseState<'_>,
    engine: &mut HtmlEngine,
    block: &crate::model::ErrorBlock,
) -> Result<Option<String>, ResponseError> {
    let base = state.base.clone();
    let selector = state.render(&block.selector, &base, Some("search.error"))?;
    if selector.trim().is_empty() {
        return Err(state.selector_error("search.error", "selector is empty"));
    }
    state.check_deadline(Some("search.error"))?;
    let selection = engine
        .query_all(&selector, Some(state.deadline), HtmlVisible::none())
        .map_err(|error| state.selector_error("search.error", error.reason))?
        .into_iter()
        .next();
    let Some(selection) = selection else {
        return Ok(None);
    };
    let root_node = engine.doc.tree.root().id();
    if let Some(message_block) = &block.message {
        let value = eval_html_block(
            engine,
            state,
            root_node,
            message_block,
            &base,
            "search.error.message",
            None,
        )?;
        if let Some(value) = value {
            let trimmed = value.trim().to_owned();
            if !trimmed.is_empty() {
                return Ok(Some(trimmed));
            }
        }
    }
    let mut message = String::new();
    if let Some(element) = engine.doc.tree.get(selection).and_then(ElementRef::wrap) {
        append_visible_text(element, HtmlVisible::none(), &mut message);
    }
    Ok(Some(message.trim().to_owned()))
}

pub(super) fn read(state: &mut ParseState<'_>, text: &str) -> Result<ReadResponse, ResponseError> {
    check_html_bounds(text).map_err(|reason| ResponseError {
        definition: state.definition.id.clone(),
        field: None,
        filter: None,
        reason,
    })?;
    let document = Html::parse_document(text);
    check_parsed_document(&document).map_err(|reason| ResponseError {
        definition: state.definition.id.clone(),
        field: None,
        filter: None,
        reason,
    })?;
    let definition = state.definition;
    let rows = &definition.search.rows;
    let base_context = state.base.clone();
    let mut engine = HtmlEngine::new(document);
    let mut response = ReadResponse::default();
    if let Some(count_block) = &rows.count {
        state.check_deadline(Some("search.rows.count"))?;
        let root_node = engine.doc.tree.root().id();
        let value = eval_html_block(
            &mut engine,
            state,
            root_node,
            count_block,
            &base_context,
            "search.rows.count",
            None,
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
    let rows_selector = match rows.selector.as_deref() {
        Some(selector) => selector,
        None if rows.optional => return Ok(response),
        None => {
            return Err(state.selector_error("search.rows.selector", "rows selector is missing"));
        }
    };
    let rows_selector = state.render(rows_selector, &state.base, Some("search.rows.selector"))?;
    if rows_selector.trim().is_empty() {
        return Err(state.selector_error("search.rows.selector", "rows selector is empty"));
    }
    state.check_deadline(Some("search.rows.selector"))?;
    let selected = engine
        .query_all(&rows_selector, Some(state.deadline), HtmlVisible::none())
        .map_err(|error| state.selector_error("search.rows.selector", error.reason))?;
    let groups = if rows.after > 0 {
        merge_html_rows(&mut engine.doc, selected, rows.after as usize)
    } else {
        selected
    };
    let rows_remove = match rows.remove.as_deref() {
        Some(source) => Some(
            engine
                .compile(source)
                .map_err(|error| state.selector_error("search.rows.remove", error.reason))?,
        ),
        None => None,
    };
    response.dropped_rows = groups.len().saturating_sub(MAX_ROWS);
    for (index, row_node) in groups.into_iter().take(MAX_ROWS).enumerate() {
        state.check_deadline(Some("search.rows"))?;
        let row_removed: HashSet<NodeId> = match &rows_remove {
            Some(compiled) => select_descendant_matches(
                &engine.doc,
                compiled,
                row_node,
                Some(state.deadline),
                HtmlVisible::none(),
            )
            .map_err(|error| state.selector_error("search.rows.remove", error.reason))?
            .into_iter()
            .collect(),
            None => HashSet::new(),
        };
        let row_hidden = (!row_removed.is_empty()).then_some(&row_removed);
        let mut row = RowState::new(&base_context, index);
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
                row_hidden,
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

pub(super) fn select_block(
    state: &mut ParseState<'_>,
    text: &str,
    block: &SelectorBlock,
    label: &str,
) -> Result<Option<String>, ResponseError> {
    check_html_bounds(text).map_err(|reason| ResponseError {
        definition: state.definition.id.clone(),
        field: Some(label.to_owned()),
        filter: None,
        reason,
    })?;
    let document = Html::parse_document(text);
    check_parsed_document(&document).map_err(|reason| ResponseError {
        definition: state.definition.id.clone(),
        field: Some(label.to_owned()),
        filter: None,
        reason,
    })?;
    let mut engine = HtmlEngine::new(document);
    let root_node = engine.doc.tree.root().id();
    let context = state.base.clone();
    eval_html_block(&mut engine, state, root_node, block, &context, label, None)
}

fn eval_html_block(
    engine: &mut HtmlEngine,
    state: &mut ParseState<'_>,
    row_node: NodeId,
    block: &SelectorBlock,
    context: &crate::template::TemplateContext,
    label: &str,
    row_hidden: Option<&HashSet<NodeId>>,
) -> Result<Option<String>, ResponseError> {
    if let Some(text) = state.eval_text_block(block, context, label)? {
        return Ok(Some(text));
    }
    let base_visible = match row_hidden {
        Some(set) => HtmlVisible::one(set),
        None => HtmlVisible::none(),
    };
    let selection = if let Some(raw_selector) = block.selector.as_deref() {
        let selector = state.render(raw_selector, context, Some(label))?;
        if selector.trim().is_empty() {
            return Err(state.selector_error(label, "selector is empty"));
        }
        state.check_deadline(Some(label))?;
        engine
            .query_relative(row_node, &selector, Some(state.deadline), base_visible)
            .map_err(|error| state.selector_error(label, error.reason))?
    } else {
        Some(row_node)
    };
    let Some(selection) = selection else {
        return Ok(None);
    };
    let field_removed: HashSet<NodeId> = if let Some(remove) = block.remove.as_deref() {
        state.check_deadline(Some(label))?;
        let compiled = engine
            .compile(remove)
            .map_err(|error| state.selector_error(label, error.reason))?;
        select_descendant_matches(
            &engine.doc,
            &compiled,
            selection,
            Some(state.deadline),
            base_visible,
        )
        .map_err(|error| state.selector_error(label, error.reason))?
        .into_iter()
        .collect()
    } else {
        HashSet::new()
    };
    let field_hidden = (!field_removed.is_empty()).then_some(&field_removed);
    let visible = match (row_hidden, field_hidden) {
        (Some(row), Some(field)) => HtmlVisible {
            primary: Some(row),
            secondary: Some(field),
        },
        (None, Some(field)) => HtmlVisible::one(field),
        (Some(row), None) => HtmlVisible::one(row),
        (None, None) => HtmlVisible::none(),
    };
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
                    visible,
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
        append_visible_text(element, visible, &mut text);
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
            None,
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
    visible: HtmlVisible<'_>,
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
                if node_is_hidden(&element, visible) {
                    continue;
                }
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
                if node_is_hidden(&element, visible) {
                    continue;
                }
                if matcher.matches(HtmlElement { element, visible }) {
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
    visible: HtmlVisible<'_>,
) -> Result<Option<NodeId>, CssError> {
    let mut counter = 0_usize;
    match compiled {
        CompiledCss::Scraper(selector) => {
            for node in doc.tree.root().descendants() {
                check_timeout(&mut counter, deadline)?;
                let Some(element) = ElementRef::wrap(node) else {
                    continue;
                };
                if node_is_hidden(&element, visible) {
                    continue;
                }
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
                if node_is_hidden(&element, visible) {
                    continue;
                }
                if matcher.matches(HtmlElement { element, visible }) {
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
    visible: HtmlVisible<'_>,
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
                if node_is_hidden(&element, visible) {
                    continue;
                }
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
                if node_is_hidden(&element, visible) {
                    continue;
                }
                if matcher.matches(HtmlElement { element, visible }) {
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
    visible: HtmlVisible<'_>,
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
                if node_is_hidden(&element, visible) {
                    continue;
                }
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
                if node_is_hidden(&element, visible) {
                    continue;
                }
                if matcher.matches(HtmlElement { element, visible }) {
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
    visible: HtmlVisible<'_>,
) -> Result<bool, CssError> {
    let Some(element) = doc.tree.get(node).and_then(ElementRef::wrap) else {
        return Ok(false);
    };
    if node_is_hidden(&element, visible) {
        return Ok(false);
    }
    finish_timeout(deadline)?;
    match compiled {
        CompiledCss::Scraper(selector) => Ok(selector.matches(&element)),
        CompiledCss::Custom(custom) => {
            let mut matcher = custom.matcher(deadline);
            let matched = matcher.matches(HtmlElement { element, visible });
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
    visible: HtmlVisible<'_>,
) -> Result<bool, CssError> {
    if selector_uses_root(selector_source) {
        return Ok(select_first_global(doc, compiled, deadline, visible)?.is_some());
    }
    if matches_node(doc, compiled, selection, deadline, visible)? {
        return Ok(true);
    }
    Ok(select_first_descendant(doc, compiled, selection, deadline, visible)?.is_some())
}

fn check_html_bounds(text: &str) -> Result<(), String> {
    let bytes = text.as_bytes();
    let mut stack: Vec<&str> = Vec::new();
    let mut starts = 0_usize;
    let mut index = 0_usize;
    while index < bytes.len() {
        if bytes[index] != b'<' {
            index += 1;
            continue;
        }
        let rest = &text[index..];
        if rest.starts_with("<!--") {
            index = skip_after(text, index + 4, "-->");
            continue;
        }
        if rest.starts_with("<![CDATA[") {
            index = skip_after(text, index + 9, "]]>");
            continue;
        }
        if rest.starts_with("<?") {
            index = skip_after(text, index + 2, "?>");
            continue;
        }
        if rest.starts_with("<!") {
            index = skip_declaration(bytes, index + 2);
            continue;
        }
        if bytes.get(index + 1) == Some(&b'/') {
            let mut pos = index + 2;
            let name_start = pos;
            if pos < bytes.len() && bytes[pos].is_ascii_alphabetic() {
                while pos < bytes.len() && is_tag_name_byte(bytes[pos]) {
                    pos += 1;
                }
            }
            let name = &text[name_start..pos];
            let mut end = pos;
            while end < bytes.len() && bytes[end] != b'>' {
                end += 1;
            }
            if let Some(position) = stack
                .iter()
                .rposition(|open| open.eq_ignore_ascii_case(name))
            {
                stack.truncate(position);
            }
            index = if end < bytes.len() {
                end + 1
            } else {
                bytes.len()
            };
            continue;
        }
        let mut pos = index + 1;
        if pos >= bytes.len() || !bytes[pos].is_ascii_alphabetic() {
            index += 1;
            continue;
        }
        let name_start = pos;
        while pos < bytes.len() && is_tag_name_byte(bytes[pos]) {
            pos += 1;
        }
        let name = &text[name_start..pos];
        let mut quote: Option<u8> = None;
        let mut last_significant = 0_u8;
        while pos < bytes.len() {
            let byte = bytes[pos];
            if let Some(active) = quote {
                if byte == active {
                    quote = None;
                }
            } else if byte == b'"' || byte == b'\'' {
                quote = Some(byte);
            } else if byte == b'>' {
                break;
            }
            if !byte.is_ascii_whitespace() {
                last_significant = byte;
            }
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        let self_closing = last_significant == b'/';
        starts += 1;
        if starts > MAX_DOCUMENT_NODES {
            return Err(format!(
                "document holds more than {MAX_DOCUMENT_NODES} nodes"
            ));
        }
        index = pos + 1;
        if self_closing {
            continue;
        }
        if is_html_raw_text_tag(name) {
            stack.push(name);
            if stack.len() > MAX_DOCUMENT_DEPTH + 1 {
                return Err(format!(
                    "document nesting depth exceeds {MAX_DOCUMENT_DEPTH}"
                ));
            }
            index = skip_html_raw_text(bytes, index, name);
            stack.pop();
            continue;
        }
        if is_html_void_tag(name) {
            continue;
        }
        apply_html_auto_close(&mut stack, name);
        stack.push(name);
        if stack.len() > MAX_DOCUMENT_DEPTH + 1 {
            return Err(format!(
                "document nesting depth exceeds {MAX_DOCUMENT_DEPTH}"
            ));
        }
    }
    Ok(())
}

fn skip_after(text: &str, start: usize, needle: &str) -> usize {
    text.get(start..)
        .and_then(|rest| {
            rest.find(needle)
                .map(|offset| start + offset + needle.len())
        })
        .unwrap_or(text.len())
}

fn skip_declaration(bytes: &[u8], start: usize) -> usize {
    let mut index = start;
    let mut quote: Option<u8> = None;
    let mut bracket_depth = 0_usize;
    while index < bytes.len() {
        let byte = bytes[index];
        if let Some(active) = quote {
            if byte == active {
                quote = None;
            }
        } else {
            match byte {
                b'"' | b'\'' => quote = Some(byte),
                b'[' => bracket_depth += 1,
                b']' => bracket_depth = bracket_depth.saturating_sub(1),
                b'>' if bracket_depth == 0 => return index + 1,
                _ => {}
            }
        }
        index += 1;
    }
    bytes.len()
}

fn is_tag_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b':')
}

fn is_html_void_tag(name: &str) -> bool {
    [
        "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param",
        "source", "track", "wbr",
    ]
    .iter()
    .any(|tag| name.eq_ignore_ascii_case(tag))
}

fn is_html_raw_text_tag(name: &str) -> bool {
    [
        "script",
        "style",
        "xmp",
        "iframe",
        "noembed",
        "noframes",
        "plaintext",
        "textarea",
        "title",
    ]
    .iter()
    .any(|tag| name.eq_ignore_ascii_case(tag))
}

fn skip_html_raw_text(bytes: &[u8], start: usize, name: &str) -> usize {
    let needle = name.as_bytes();
    let mut index = start;
    while index + needle.len() + 2 <= bytes.len() {
        if bytes[index] == b'<'
            && bytes[index + 1] == b'/'
            && bytes[index + 2..index + 2 + needle.len()].eq_ignore_ascii_case(needle)
        {
            let after = index + 2 + needle.len();
            if after < bytes.len()
                && (bytes[after] == b'>'
                    || bytes[after] == b'/'
                    || bytes[after].is_ascii_whitespace())
            {
                let mut end = after;
                while end < bytes.len() && bytes[end] != b'>' {
                    end += 1;
                }
                return if end < bytes.len() {
                    end + 1
                } else {
                    bytes.len()
                };
            }
        }
        index += 1;
    }
    bytes.len()
}

fn apply_html_auto_close(stack: &mut Vec<&str>, name: &str) {
    while let Some(&top) = stack.last() {
        let closes = if name.eq_ignore_ascii_case("li") {
            top.eq_ignore_ascii_case("li")
        } else if name.eq_ignore_ascii_case("dt") || name.eq_ignore_ascii_case("dd") {
            top.eq_ignore_ascii_case("dt") || top.eq_ignore_ascii_case("dd")
        } else if name.eq_ignore_ascii_case("tr") {
            top.eq_ignore_ascii_case("td")
                || top.eq_ignore_ascii_case("th")
                || top.eq_ignore_ascii_case("tr")
        } else if name.eq_ignore_ascii_case("td") || name.eq_ignore_ascii_case("th") {
            top.eq_ignore_ascii_case("td") || top.eq_ignore_ascii_case("th")
        } else if name.eq_ignore_ascii_case("thead")
            || name.eq_ignore_ascii_case("tbody")
            || name.eq_ignore_ascii_case("tfoot")
        {
            top.eq_ignore_ascii_case("td")
                || top.eq_ignore_ascii_case("th")
                || top.eq_ignore_ascii_case("tr")
                || top.eq_ignore_ascii_case("thead")
                || top.eq_ignore_ascii_case("tbody")
                || top.eq_ignore_ascii_case("tfoot")
        } else if name.eq_ignore_ascii_case("option") {
            top.eq_ignore_ascii_case("option")
        } else if name.eq_ignore_ascii_case("optgroup") {
            top.eq_ignore_ascii_case("option") || top.eq_ignore_ascii_case("optgroup")
        } else if name.eq_ignore_ascii_case("p") {
            top.eq_ignore_ascii_case("p")
        } else {
            false
        };
        if closes {
            stack.pop();
        } else {
            break;
        }
    }
}
