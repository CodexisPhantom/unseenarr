//! XML response rows and fields.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Instant;

use roxmltree::{Document, ParsingOptions};

use super::{
    MAX_DOCUMENT_DEPTH, MAX_DOCUMENT_NODES, MAX_ROWS, ParseState, ParsedRow, ReadResponse,
    ResponseError, RowState, SkippedRow, selector_uses_root,
};
use crate::model::SelectorBlock;
use crate::selector::{CssError, CssSelector, ElementNode};

enum XmlNodeKind {
    Element {
        name: String,
        attrs: Vec<(String, String)>,
    },
    Text(String),
}

struct XmlNode {
    parent: Option<usize>,
    children: Vec<usize>,
    kind: XmlNodeKind,
}

struct XmlDoc {
    nodes: Vec<XmlNode>,
    root: Option<usize>,
}

#[derive(Clone, Copy, Default)]
struct XmlVisible<'a> {
    primary: Option<&'a HashSet<usize>>,
    secondary: Option<&'a HashSet<usize>>,
}

impl<'a> XmlVisible<'a> {
    fn none() -> Self {
        Self::default()
    }

    fn one(set: &'a HashSet<usize>) -> Self {
        Self {
            primary: Some(set),
            secondary: None,
        }
    }

    fn contains(&self, id: usize) -> bool {
        self.primary.is_some_and(|set| set.contains(&id))
            || self.secondary.is_some_and(|set| set.contains(&id))
    }
}

#[derive(Clone, Copy)]
struct XmlElement<'a> {
    doc: &'a XmlDoc,
    id: usize,
    visible: XmlVisible<'a>,
}

pub(super) struct XmlEngine {
    doc: XmlDoc,
    cache: HashMap<String, Result<Rc<CssSelector>, String>>,
}

impl XmlEngine {
    fn new(doc: XmlDoc) -> Self {
        Self {
            doc,
            cache: HashMap::new(),
        }
    }

    fn compile(&mut self, source: &str) -> Result<Rc<CssSelector>, CssError> {
        if let Some(entry) = self.cache.get(source) {
            return match entry {
                Ok(compiled) => Ok(Rc::clone(compiled)),
                Err(reason) => Err(CssError::new(reason.clone())),
            };
        }
        match CssSelector::parse(source, false) {
            Ok(selector) => {
                let selector = Rc::new(selector);
                self.cache
                    .insert(source.to_owned(), Ok(Rc::clone(&selector)));
                Ok(selector)
            }
            Err(error) => {
                self.cache
                    .insert(source.to_owned(), Err(error.reason.clone()));
                Err(error)
            }
        }
    }
}

impl XmlDoc {
    fn from_document(document: &Document<'_>) -> Result<Self, String> {
        let root = document
            .root()
            .children()
            .find(|node| node.is_element())
            .ok_or_else(|| "XML response has no root element".to_owned())?;
        let mut doc = Self {
            nodes: Vec::new(),
            root: None,
        };
        struct Pending<'a> {
            node: roxmltree::Node<'a, 'a>,
            parent: Option<usize>,
            depth: usize,
        }
        let mut stack = vec![Pending {
            node: root,
            parent: None,
            depth: 0,
        }];
        let mut count = 0_usize;
        while let Some(pending) = stack.pop() {
            if pending.depth > MAX_DOCUMENT_DEPTH {
                return Err(format!(
                    "XML document nesting depth exceeds {MAX_DOCUMENT_DEPTH}"
                ));
            }
            let kind = if pending.node.is_element() {
                let name = pending.node.tag_name().name().to_owned();
                let attrs = pending
                    .node
                    .attributes()
                    .map(|attribute| (attribute.name().to_owned(), attribute.value().to_owned()))
                    .collect();
                XmlNodeKind::Element { name, attrs }
            } else if pending.node.is_text() {
                XmlNodeKind::Text(pending.node.text().unwrap_or_default().to_owned())
            } else {
                continue;
            };
            count += 1;
            if count > MAX_DOCUMENT_NODES {
                return Err(format!(
                    "XML document holds more than {MAX_DOCUMENT_NODES} nodes"
                ));
            }
            let id = doc.nodes.len();
            doc.nodes.push(XmlNode {
                parent: pending.parent,
                children: Vec::new(),
                kind,
            });
            if let Some(parent) = pending.parent {
                doc.nodes[parent].children.push(id);
            } else {
                doc.root = Some(id);
            }
            if pending.node.is_element() {
                let children: Vec<roxmltree::Node<'_, '_>> = pending
                    .node
                    .children()
                    .filter(|child| child.is_element() || child.is_text())
                    .collect();
                for child in children.into_iter().rev() {
                    stack.push(Pending {
                        node: child,
                        parent: Some(id),
                        depth: pending.depth + 1,
                    });
                }
            }
        }
        Ok(doc)
    }

    fn for_each_element<'a>(
        &'a self,
        visible: XmlVisible<'a>,
        f: &mut dyn FnMut(XmlElement<'a>) -> bool,
    ) -> bool {
        let Some(root) = self.root else {
            return false;
        };
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            if visible.contains(id) {
                continue;
            }
            let node = &self.nodes[id];
            if matches!(node.kind, XmlNodeKind::Element { .. })
                && f(XmlElement {
                    doc: self,
                    id,
                    visible,
                })
            {
                return true;
            }
            for child in node.children.iter().rev() {
                if !visible.contains(*child) {
                    stack.push(*child);
                }
            }
        }
        false
    }

    fn for_each_descendant_element<'a>(
        &'a self,
        root: usize,
        visible: XmlVisible<'a>,
        f: &mut dyn FnMut(XmlElement<'a>) -> bool,
    ) -> bool {
        let Some(node) = self.nodes.get(root) else {
            return false;
        };
        let mut stack: Vec<usize> = node
            .children
            .iter()
            .rev()
            .filter(|id| !visible.contains(**id))
            .copied()
            .collect();
        while let Some(id) = stack.pop() {
            if visible.contains(id) {
                continue;
            }
            let node = &self.nodes[id];
            if matches!(node.kind, XmlNodeKind::Element { .. })
                && f(XmlElement {
                    doc: self,
                    id,
                    visible,
                })
            {
                return true;
            }
            for child in node.children.iter().rev() {
                if !visible.contains(*child) {
                    stack.push(*child);
                }
            }
        }
        false
    }
}

impl<'a> ElementNode for XmlElement<'a> {
    fn name(&self) -> &str {
        match &self.doc.nodes[self.id].kind {
            XmlNodeKind::Element { name, .. } => name.as_str(),
            XmlNodeKind::Text(_) => "",
        }
    }

    fn attr(&self, name: &str) -> Option<&str> {
        match &self.doc.nodes[self.id].kind {
            XmlNodeKind::Element { attrs, .. } => attrs
                .iter()
                .find(|(attribute, _)| attribute == name)
                .map(|(_, value)| value.as_str()),
            XmlNodeKind::Text(_) => None,
        }
    }

    fn parent_element(&self) -> Option<Self> {
        let parent = self.doc.nodes[self.id].parent?;
        if matches!(self.doc.nodes[parent].kind, XmlNodeKind::Element { .. })
            && !self.visible.contains(parent)
        {
            Some(Self {
                doc: self.doc,
                id: parent,
                visible: self.visible,
            })
        } else {
            None
        }
    }

    fn prev_element_sibling(&self) -> Option<Self> {
        let parent = self.doc.nodes[self.id].parent?;
        let children = &self.doc.nodes[parent].children;
        let position = children.iter().position(|id| *id == self.id)?;
        children[..position]
            .iter()
            .rev()
            .find(|id| {
                !self.visible.contains(**id)
                    && matches!(self.doc.nodes[**id].kind, XmlNodeKind::Element { .. })
            })
            .map(|id| Self {
                doc: self.doc,
                id: *id,
                visible: self.visible,
            })
    }

    fn next_element_sibling(&self) -> Option<Self> {
        let parent = self.doc.nodes[self.id].parent?;
        let children = &self.doc.nodes[parent].children;
        let position = children.iter().position(|id| *id == self.id)?;
        children[position + 1..]
            .iter()
            .find(|id| {
                !self.visible.contains(**id)
                    && matches!(self.doc.nodes[**id].kind, XmlNodeKind::Element { .. })
            })
            .map(|id| Self {
                doc: self.doc,
                id: *id,
                visible: self.visible,
            })
    }

    fn same_element(&self, other: &Self) -> bool {
        self.id == other.id && std::ptr::eq(self.doc, other.doc)
    }

    fn each_child_element(&self, f: &mut dyn FnMut(Self)) {
        for id in &self.doc.nodes[self.id].children {
            if !self.visible.contains(*id)
                && matches!(self.doc.nodes[*id].kind, XmlNodeKind::Element { .. })
            {
                f(Self {
                    doc: self.doc,
                    id: *id,
                    visible: self.visible,
                });
            }
        }
    }

    fn append_text(&self, out: &mut String) {
        let mut stack: Vec<usize> = self.doc.nodes[self.id]
            .children
            .iter()
            .rev()
            .copied()
            .collect();
        while let Some(id) = stack.pop() {
            if self.visible.contains(id) {
                continue;
            }
            let node = &self.doc.nodes[id];
            match &node.kind {
                XmlNodeKind::Text(text) => out.push_str(text),
                XmlNodeKind::Element { .. } => {
                    for child in node.children.iter().rev() {
                        stack.push(*child);
                    }
                }
            }
        }
    }

    fn is_empty(&self) -> bool {
        !self.doc.nodes[self.id].children.iter().any(|id| {
            !self.visible.contains(*id)
                && matches!(
                    self.doc.nodes[*id].kind,
                    XmlNodeKind::Element { .. } | XmlNodeKind::Text(_)
                )
        })
    }
}

pub(super) fn error_engine(state: &ParseState<'_>, text: &str) -> Result<XmlEngine, ResponseError> {
    check_xml_bounds(text).map_err(|reason| ResponseError {
        definition: state.definition.id.clone(),
        field: Some("search.error".to_owned()),
        filter: None,
        reason,
    })?;
    let document = Document::parse_with_options(
        text,
        ParsingOptions {
            nodes_limit: (MAX_DOCUMENT_NODES + 1) as u32,
            ..ParsingOptions::default()
        },
    )
    .map_err(|error| ResponseError {
        definition: state.definition.id.clone(),
        field: Some("search.error".to_owned()),
        filter: None,
        reason: match error {
            roxmltree::Error::NodesLimitReached => {
                format!("XML document holds more than {MAX_DOCUMENT_NODES} nodes")
            }
            other => format!("invalid XML response: {other}"),
        },
    })?;
    let doc = XmlDoc::from_document(&document).map_err(|reason| ResponseError {
        definition: state.definition.id.clone(),
        field: Some("search.error".to_owned()),
        filter: None,
        reason,
    })?;
    Ok(XmlEngine::new(doc))
}

pub(super) fn error(
    state: &mut ParseState<'_>,
    mut engine: &mut XmlEngine,
    block: &crate::model::ErrorBlock,
) -> Result<Option<String>, ResponseError> {
    let base = state.base.clone();
    let selector = state.render(&block.selector, &base, Some("search.error"))?;
    if selector.trim().is_empty() {
        return Err(state.selector_error("search.error", "selector is empty"));
    }
    state.check_deadline(Some("search.error"))?;
    let compiled = engine
        .compile(&selector)
        .map_err(|error| state.selector_error("search.error", error.reason))?;
    let selection = query_first(
        &engine.doc,
        &compiled,
        Some(state.deadline),
        XmlVisible::none(),
    )
    .map_err(|error| state.selector_error("search.error", error.reason))?;
    let Some(selection) = selection else {
        return Ok(None);
    };
    let Some(root_id) = engine.doc.root else {
        return Ok(None);
    };
    if let Some(message_block) = &block.message {
        let value = eval_xml_block(
            &mut engine,
            state,
            root_id,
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
    let element = XmlElement {
        doc: &engine.doc,
        id: selection,
        visible: XmlVisible::none(),
    };
    element.append_text(&mut message);
    Ok(Some(message.trim().to_owned()))
}

pub(super) fn read(state: &mut ParseState<'_>, text: &str) -> Result<ReadResponse, ResponseError> {
    check_xml_bounds(text).map_err(|reason| ResponseError {
        definition: state.definition.id.clone(),
        field: None,
        filter: None,
        reason,
    })?;
    let document = Document::parse_with_options(
        text,
        ParsingOptions {
            nodes_limit: (MAX_DOCUMENT_NODES + 1) as u32,
            ..ParsingOptions::default()
        },
    )
    .map_err(|error| ResponseError {
        definition: state.definition.id.clone(),
        field: None,
        filter: None,
        reason: match error {
            roxmltree::Error::NodesLimitReached => {
                format!("XML document holds more than {MAX_DOCUMENT_NODES} nodes")
            }
            other => format!("invalid XML response: {other}"),
        },
    })?;
    let doc = XmlDoc::from_document(&document).map_err(|reason| ResponseError {
        definition: state.definition.id.clone(),
        field: None,
        filter: None,
        reason,
    })?;
    let definition = state.definition;
    let rows = &definition.search.rows;
    let base_context = state.base.clone();
    let mut engine = XmlEngine::new(doc);
    let mut response = ReadResponse::default();
    if let Some(count_block) = &rows.count {
        state.check_deadline(Some("search.rows.count"))?;
        let Some(root_id) = engine.doc.root else {
            return Ok(response);
        };
        let value = eval_xml_block(
            &mut engine,
            state,
            root_id,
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
    let compiled = engine
        .compile(&rows_selector)
        .map_err(|error| state.selector_error("search.rows.selector", error.reason))?;
    let selected = query_all(
        &engine.doc,
        &compiled,
        Some(state.deadline),
        XmlVisible::none(),
    )
    .map_err(|error| state.selector_error("search.rows.selector", error.reason))?;
    let groups = if rows.after > 0 {
        merge_xml_rows(&mut engine.doc, selected, rows.after as usize)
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
    for (index, row_id) in groups.into_iter().take(MAX_ROWS).enumerate() {
        state.check_deadline(Some("search.rows"))?;
        let row_removed: HashSet<usize> = match &rows_remove {
            Some(compiled) => descendant_matches(
                &engine.doc,
                compiled,
                row_id,
                Some(state.deadline),
                XmlVisible::none(),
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
            let outcome = eval_xml_block(
                &mut engine,
                state,
                row_id,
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
            let value = scan_dateheaders(&mut engine, state, row_id, dateheaders, &row.context)?;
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

fn eval_xml_block(
    engine: &mut XmlEngine,
    state: &mut ParseState<'_>,
    row_id: usize,
    block: &SelectorBlock,
    context: &crate::template::TemplateContext,
    label: &str,
    row_hidden: Option<&HashSet<usize>>,
) -> Result<Option<String>, ResponseError> {
    if let Some(text) = state.eval_text_block(block, context, label)? {
        return Ok(Some(text));
    }
    let base_visible = match row_hidden {
        Some(set) => XmlVisible::one(set),
        None => XmlVisible::none(),
    };
    let selection = if let Some(raw_selector) = block.selector.as_deref() {
        let selector = state.render(raw_selector, context, Some(label))?;
        if selector.trim().is_empty() {
            return Err(state.selector_error(label, "selector is empty"));
        }
        state.check_deadline(Some(label))?;
        let compiled = engine
            .compile(&selector)
            .map_err(|error| state.selector_error(label, error.reason))?;
        if selector_uses_root(&selector) {
            query_first(&engine.doc, &compiled, Some(state.deadline), base_visible)
                .map_err(|error| state.selector_error(label, error.reason))?
        } else if matches_node(
            &engine.doc,
            &compiled,
            row_id,
            Some(state.deadline),
            base_visible,
        )
        .map_err(|error| state.selector_error(label, error.reason))?
        {
            Some(row_id)
        } else {
            query_first_descendant(
                &engine.doc,
                &compiled,
                row_id,
                Some(state.deadline),
                base_visible,
            )
            .map_err(|error| state.selector_error(label, error.reason))?
        }
    } else {
        Some(row_id)
    };
    let Some(selection) = selection else {
        return Ok(None);
    };
    let field_removed: HashSet<usize> = if let Some(remove) = block.remove.as_deref() {
        state.check_deadline(Some(label))?;
        let compiled = engine
            .compile(remove)
            .map_err(|error| state.selector_error(label, error.reason))?;
        descendant_matches(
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
        (Some(row), Some(field)) => XmlVisible {
            primary: Some(row),
            secondary: Some(field),
        },
        (None, Some(field)) => XmlVisible::one(field),
        (Some(row), None) => XmlVisible::one(row),
        (None, None) => XmlVisible::none(),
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
                if selector_uses_root(case_selector) {
                    query_first(&engine.doc, &compiled, Some(state.deadline), visible)
                        .map_err(|error| state.selector_error(label, error.reason))?
                        .is_some()
                } else {
                    matches_node(
                        &engine.doc,
                        &compiled,
                        selection,
                        Some(state.deadline),
                        visible,
                    )
                    .map_err(|error| state.selector_error(label, error.reason))?
                        || query_first_descendant(
                            &engine.doc,
                            &compiled,
                            selection,
                            Some(state.deadline),
                            visible,
                        )
                        .map_err(|error| state.selector_error(label, error.reason))?
                        .is_some()
                }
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
    if !matches!(
        engine.doc.nodes[selection].kind,
        XmlNodeKind::Element { .. }
    ) {
        return Ok(None);
    }
    let element = XmlElement {
        doc: &engine.doc,
        id: selection,
        visible,
    };
    let raw_value = if let Some(attribute) = block.attribute.as_deref() {
        let Some(value) = element.attr(attribute) else {
            return Ok(None);
        };
        value.to_owned()
    } else {
        let mut text = String::new();
        element.append_text(&mut text);
        text
    };
    let trimmed = raw_value.trim().to_owned();
    let filtered = state.apply_filters(trimmed, &block.filters, context, Some(label))?;
    Ok(Some(filtered))
}

fn scan_dateheaders(
    engine: &mut XmlEngine,
    state: &mut ParseState<'_>,
    row_id: usize,
    dateheaders: &SelectorBlock,
    context: &crate::template::TemplateContext,
) -> Result<Option<String>, ResponseError> {
    let mut candidate = previous_candidate(&engine.doc, row_id);
    while let Some(node_id) = candidate {
        state.check_deadline(Some("search.rows.dateheaders"))?;
        if let Some(value) = eval_xml_block(
            engine,
            state,
            node_id,
            dateheaders,
            context,
            "search.rows.dateheaders",
            None,
        )? {
            return Ok(Some(value));
        }
        candidate = previous_candidate(&engine.doc, node_id);
    }
    Ok(None)
}

fn previous_candidate(doc: &XmlDoc, node_id: usize) -> Option<usize> {
    let element = XmlElement {
        doc,
        id: node_id,
        visible: XmlVisible::none(),
    };
    if let Some(sibling) = element.prev_element_sibling() {
        return Some(sibling.id);
    }
    let parent = element.parent_element()?;
    parent.prev_element_sibling().map(|sibling| sibling.id)
}

fn merge_xml_rows(doc: &mut XmlDoc, rows: Vec<usize>, after: usize) -> Vec<usize> {
    let step = after.saturating_add(1).max(1);
    let mut groups = Vec::new();
    let mut index = 0_usize;
    while index < rows.len() {
        let first = rows[index];
        let end = (index + step).min(rows.len());
        for &following in &rows[index + 1..end] {
            let children: Vec<usize> = doc.nodes[following].children.clone();
            doc.nodes[following].children.clear();
            for child in children {
                doc.nodes[child].parent = Some(first);
                doc.nodes[first].children.push(child);
            }
        }
        groups.push(first);
        index = end;
    }
    groups
}

fn check_deadline(deadline: Option<Instant>) -> Result<(), CssError> {
    if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
        Err(CssError::timeout())
    } else {
        Ok(())
    }
}

fn query_all(
    doc: &XmlDoc,
    compiled: &CssSelector,
    deadline: Option<Instant>,
    visible: XmlVisible<'_>,
) -> Result<Vec<usize>, CssError> {
    let mut matcher = compiled.matcher(deadline);
    let mut matches = Vec::new();
    doc.for_each_element(visible, &mut |element| {
        if matcher.matches(element) {
            matches.push(element.id);
        }
        matcher.timed_out()
    });
    matcher.finish()?;
    finish_deadline(deadline)?;
    Ok(matches)
}

fn query_first(
    doc: &XmlDoc,
    compiled: &CssSelector,
    deadline: Option<Instant>,
    visible: XmlVisible<'_>,
) -> Result<Option<usize>, CssError> {
    let mut matcher = compiled.matcher(deadline);
    let mut found = None;
    doc.for_each_element(visible, &mut |element| {
        if matcher.matches(element) {
            found = Some(element.id);
            return true;
        }
        matcher.timed_out()
    });
    matcher.finish()?;
    finish_deadline(deadline)?;
    Ok(found)
}

fn query_first_descendant(
    doc: &XmlDoc,
    compiled: &CssSelector,
    root: usize,
    deadline: Option<Instant>,
    visible: XmlVisible<'_>,
) -> Result<Option<usize>, CssError> {
    let mut matcher = compiled.matcher(deadline);
    let mut found = None;
    doc.for_each_descendant_element(root, visible, &mut |element| {
        if matcher.matches(element) {
            found = Some(element.id);
            return true;
        }
        matcher.timed_out()
    });
    matcher.finish()?;
    finish_deadline(deadline)?;
    Ok(found)
}

fn descendant_matches(
    doc: &XmlDoc,
    compiled: &CssSelector,
    root: usize,
    deadline: Option<Instant>,
    visible: XmlVisible<'_>,
) -> Result<Vec<usize>, CssError> {
    let mut matcher = compiled.matcher(deadline);
    let mut matches = Vec::new();
    doc.for_each_descendant_element(root, visible, &mut |element| {
        if matcher.matches(element) {
            matches.push(element.id);
        }
        matcher.timed_out()
    });
    matcher.finish()?;
    finish_deadline(deadline)?;
    Ok(matches)
}

fn matches_node(
    doc: &XmlDoc,
    compiled: &CssSelector,
    node_id: usize,
    deadline: Option<Instant>,
    visible: XmlVisible<'_>,
) -> Result<bool, CssError> {
    if visible.contains(node_id) {
        return Ok(false);
    }
    let mut matcher = compiled.matcher(deadline);
    let matched = matcher.matches(XmlElement {
        doc,
        id: node_id,
        visible,
    });
    matcher.finish()?;
    Ok(matched)
}

fn finish_deadline(deadline: Option<Instant>) -> Result<(), CssError> {
    check_deadline(deadline)
}

fn check_xml_bounds(text: &str) -> Result<(), String> {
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
            while pos < bytes.len() && is_tag_name_byte(bytes[pos]) {
                pos += 1;
            }
            let name = &text[name_start..pos];
            let mut end = pos;
            while end < bytes.len() && bytes[end] != b'>' {
                end += 1;
            }
            if let Some(position) = stack.iter().rposition(|open| *open == name) {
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
        if pos >= bytes.len() || !is_tag_name_start_byte(bytes[pos]) {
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
                "XML document holds more than {MAX_DOCUMENT_NODES} nodes"
            ));
        }
        index = pos + 1;
        if self_closing {
            continue;
        }
        stack.push(name);
        if stack.len() > MAX_DOCUMENT_DEPTH + 1 {
            return Err(format!(
                "XML document nesting depth exceeds {MAX_DOCUMENT_DEPTH}"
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

fn is_tag_name_start_byte(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_' || byte == b':'
}

fn is_tag_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':')
}
