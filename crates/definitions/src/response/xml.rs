//! XML response rows and fields.

use std::time::Instant;

use roxmltree::Document;

use super::{
    MAX_DOCUMENT_DEPTH, MAX_DOCUMENT_NODES, MAX_ROWS, ParseState, ParsedRow, ReadResponse,
    ResponseError, RowState, SkippedRow,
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
    removed: bool,
}

struct XmlDoc {
    nodes: Vec<XmlNode>,
    root: Option<usize>,
}

#[derive(Clone, Copy)]
struct XmlElement<'a> {
    doc: &'a XmlDoc,
    id: usize,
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
                removed: false,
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

    fn for_each_element(&self, f: &mut dyn FnMut(XmlElement<'_>) -> bool) -> bool {
        let Some(root) = self.root else {
            return false;
        };
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            let node = &self.nodes[id];
            if node.removed {
                continue;
            }
            if matches!(node.kind, XmlNodeKind::Element { .. }) && f(XmlElement { doc: self, id }) {
                return true;
            }
            for child in node.children.iter().rev() {
                if !self.nodes[*child].removed {
                    stack.push(*child);
                }
            }
        }
        false
    }

    fn for_each_descendant_element(
        &self,
        root: usize,
        f: &mut dyn FnMut(XmlElement<'_>) -> bool,
    ) -> bool {
        let Some(node) = self.nodes.get(root) else {
            return false;
        };
        let mut stack: Vec<usize> = node
            .children
            .iter()
            .rev()
            .filter(|id| !self.nodes[**id].removed)
            .copied()
            .collect();
        while let Some(id) = stack.pop() {
            let node = &self.nodes[id];
            if node.removed {
                continue;
            }
            if matches!(node.kind, XmlNodeKind::Element { .. }) && f(XmlElement { doc: self, id }) {
                return true;
            }
            for child in node.children.iter().rev() {
                if !self.nodes[*child].removed {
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
            && !self.doc.nodes[parent].removed
        {
            Some(Self {
                doc: self.doc,
                id: parent,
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
                !self.doc.nodes[**id].removed
                    && matches!(self.doc.nodes[**id].kind, XmlNodeKind::Element { .. })
            })
            .map(|id| Self {
                doc: self.doc,
                id: *id,
            })
    }

    fn next_element_sibling(&self) -> Option<Self> {
        let parent = self.doc.nodes[self.id].parent?;
        let children = &self.doc.nodes[parent].children;
        let position = children.iter().position(|id| *id == self.id)?;
        children[position + 1..]
            .iter()
            .find(|id| {
                !self.doc.nodes[**id].removed
                    && matches!(self.doc.nodes[**id].kind, XmlNodeKind::Element { .. })
            })
            .map(|id| Self {
                doc: self.doc,
                id: *id,
            })
    }

    fn same_element(&self, other: &Self) -> bool {
        self.id == other.id && std::ptr::eq(self.doc, other.doc)
    }

    fn each_child_element(&self, f: &mut dyn FnMut(Self)) {
        for id in &self.doc.nodes[self.id].children {
            if !self.doc.nodes[*id].removed
                && matches!(self.doc.nodes[*id].kind, XmlNodeKind::Element { .. })
            {
                f(Self {
                    doc: self.doc,
                    id: *id,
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
            let node = &self.doc.nodes[id];
            if node.removed {
                continue;
            }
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
            !self.doc.nodes[*id].removed
                && matches!(
                    self.doc.nodes[*id].kind,
                    XmlNodeKind::Element { .. } | XmlNodeKind::Text(_)
                )
        })
    }
}

pub(super) fn read(state: &mut ParseState<'_>, text: &str) -> Result<ReadResponse, ResponseError> {
    let document = Document::parse(text).map_err(|error| ResponseError {
        definition: state.definition.id.clone(),
        field: None,
        filter: None,
        reason: format!("invalid XML response: {error}"),
    })?;
    let mut doc = XmlDoc::from_document(&document).map_err(|reason| ResponseError {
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
    state.check_deadline(Some("search.rows.selector"))?;
    let compiled = CssSelector::parse(&rows_selector, false)
        .map_err(|error| state.selector_error("search.rows.selector", error.reason))?;
    let selected = query_all(&doc, &compiled, Some(state.deadline))
        .map_err(|error| state.selector_error("search.rows.selector", error.reason))?;
    let groups = if rows.after > 0 {
        merge_xml_rows(&mut doc, selected, rows.after as usize)
    } else {
        selected
    };
    let dropped_rows = groups.len().saturating_sub(MAX_ROWS);
    let mut response = ReadResponse {
        dropped_rows,
        ..ReadResponse::default()
    };
    for (index, row_id) in groups.into_iter().take(MAX_ROWS).enumerate() {
        state.check_deadline(Some("search.rows"))?;
        let mut row = RowState::new(&state.base, index);
        let mut keep_row = true;
        for field in &definition.search.fields {
            state.check_deadline(Some(field.name.as_str()))?;
            let outcome = eval_xml_block(
                &mut doc,
                state,
                row_id,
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
            let value = scan_dateheaders(&mut doc, state, row_id, dateheaders, &row.context)?;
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
    doc: &mut XmlDoc,
    state: &mut ParseState<'_>,
    row_id: usize,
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
        let compiled = CssSelector::parse(&selector, false)
            .map_err(|error| state.selector_error(label, error.reason))?;
        if starts_with_root(&selector) {
            query_first(doc, &compiled, Some(state.deadline))
                .map_err(|error| state.selector_error(label, error.reason))?
        } else if matches_node(doc, &compiled, row_id, Some(state.deadline))
            .map_err(|error| state.selector_error(label, error.reason))?
        {
            Some(row_id)
        } else {
            query_first_descendant(doc, &compiled, row_id, Some(state.deadline))
                .map_err(|error| state.selector_error(label, error.reason))?
        }
    } else {
        Some(row_id)
    };
    let Some(selection) = selection else {
        return Ok(None);
    };
    if let Some(remove) = block.remove.as_deref() {
        state.check_deadline(Some(label))?;
        let compiled = CssSelector::parse(remove, false)
            .map_err(|error| state.selector_error(label, error.reason))?;
        let matched = descendant_matches(doc, &compiled, selection, Some(state.deadline))
            .map_err(|error| state.selector_error(label, error.reason))?;
        for id in matched {
            doc.nodes[id].removed = true;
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
                let compiled = CssSelector::parse(case_selector, false).map_err(|error| {
                    state.selector_error(
                        label,
                        format!("case selector `{case_selector}`: {}", error.reason),
                    )
                })?;
                if starts_with_root(case_selector) {
                    query_first(doc, &compiled, Some(state.deadline))
                        .map_err(|error| state.selector_error(label, error.reason))?
                        .is_some()
                } else {
                    matches_node(doc, &compiled, selection, Some(state.deadline))
                        .map_err(|error| state.selector_error(label, error.reason))?
                        || query_first_descendant(doc, &compiled, selection, Some(state.deadline))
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
    let element = XmlElement { doc, id: selection };
    if !matches!(doc.nodes[selection].kind, XmlNodeKind::Element { .. }) {
        return Ok(None);
    }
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
    doc: &mut XmlDoc,
    state: &mut ParseState<'_>,
    row_id: usize,
    dateheaders: &SelectorBlock,
    context: &crate::template::TemplateContext,
) -> Result<Option<String>, ResponseError> {
    let mut candidate = previous_candidate(doc, row_id);
    while let Some(node_id) = candidate {
        state.check_deadline(Some("search.rows.dateheaders"))?;
        if let Some(value) = eval_xml_block(
            doc,
            state,
            node_id,
            dateheaders,
            context,
            "search.rows.dateheaders",
        )? {
            return Ok(Some(value));
        }
        candidate = previous_candidate(doc, node_id);
    }
    Ok(None)
}

fn previous_candidate(doc: &XmlDoc, node_id: usize) -> Option<usize> {
    let element = XmlElement { doc, id: node_id };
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
) -> Result<Vec<usize>, CssError> {
    let mut matcher = compiled.matcher(deadline);
    let mut matches = Vec::new();
    doc.for_each_element(&mut |element| {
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
) -> Result<Option<usize>, CssError> {
    let mut matcher = compiled.matcher(deadline);
    let mut found = None;
    doc.for_each_element(&mut |element| {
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
) -> Result<Option<usize>, CssError> {
    let mut matcher = compiled.matcher(deadline);
    let mut found = None;
    doc.for_each_descendant_element(root, &mut |element| {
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
) -> Result<Vec<usize>, CssError> {
    let mut matcher = compiled.matcher(deadline);
    let mut matches = Vec::new();
    doc.for_each_descendant_element(root, &mut |element| {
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
) -> Result<bool, CssError> {
    if doc.nodes[node_id].removed {
        return Ok(false);
    }
    let mut matcher = compiled.matcher(deadline);
    let matched = matcher.matches(XmlElement { doc, id: node_id });
    matcher.finish()?;
    Ok(matched)
}

fn finish_deadline(deadline: Option<Instant>) -> Result<(), CssError> {
    check_deadline(deadline)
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
