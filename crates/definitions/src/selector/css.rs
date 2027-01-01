//! CSS selector parser and matcher for HTML and XML pages.
//!
//! The parser accepts the CSS forms the pinned definitions use, including the
//! jQuery `:contains` form and the non-standard `[attribute!=value]` form,
//! plus the standard pseudo-classes `:has`, `:not`, `:root` and the `nth`
//! family. Standard HTML selectors are matched through `scraper`; this
//! matcher handles the forms `scraper` does not, and XML responses.

use std::time::Instant;

use thiserror::Error;

/// A selector that could not be parsed or matched.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{reason}")]
pub(crate) struct CssError {
    pub(crate) reason: String,
}

impl CssError {
    pub(crate) fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }

    pub(crate) fn timeout() -> Self {
        Self::new("parse deadline exceeded while matching a selector")
    }
}

const MAX_SELECTOR_NESTING: usize = 32;

/// One node in either DOM backend.
///
/// Implementations must return element children in document order.
pub(crate) trait ElementNode: Copy + Clone {
    fn name(&self) -> &str;
    fn attr(&self, name: &str) -> Option<&str>;
    fn parent_element(&self) -> Option<Self>;
    fn prev_element_sibling(&self) -> Option<Self>;
    fn next_element_sibling(&self) -> Option<Self>;
    fn same_element(&self, other: &Self) -> bool;
    fn each_child_element(&self, f: &mut dyn FnMut(Self));
    fn append_text(&self, out: &mut String);
    fn is_empty(&self) -> bool;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CssSelector {
    selectors: Vec<ComplexSelector>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ComplexSelector {
    compounds: Vec<CompoundSelector>,
    combinators: Vec<Combinator>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Combinator {
    Descendant,
    Child,
    NextSibling,
    LaterSibling,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct CompoundSelector {
    type_name: Option<String>,
    id: Option<String>,
    classes: Vec<String>,
    attributes: Vec<AttributeSelector>,
    pseudos: Vec<PseudoClass>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AttributeSelector {
    name: String,
    op: Option<AttributeOp>,
    value: String,
    case_insensitive: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AttributeOp {
    Equal,
    NotEqual,
    Prefix,
    Suffix,
    Contains,
    Includes,
    DashMatch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PseudoClass {
    Root,
    Empty,
    Contains(String),
    Has(Vec<RelativeSelector>),
    Not(Vec<ComplexSelector>),
    Is(Vec<ComplexSelector>),
    FirstChild,
    LastChild,
    FirstOfType,
    LastOfType,
    OnlyChild,
    OnlyOfType,
    Nth { kind: NthKind, a: i64, b: i64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NthKind {
    Child,
    LastChild,
    OfType,
    LastOfType,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RelativeSelector {
    leading: Combinator,
    complex: ComplexSelector,
}

impl CssSelector {
    pub(crate) fn parse(source: &str, html_names: bool) -> Result<Self, CssError> {
        let mut parser = Parser::new(source, html_names);
        let selectors = parser
            .parse_list()
            .map_err(|reason| CssError::new(format!("invalid selector `{source}`: {reason}")))?;
        if selectors.is_empty() {
            return Err(CssError::new(format!(
                "invalid selector `{source}`: empty selector"
            )));
        }
        Ok(Self { selectors })
    }

    pub(crate) fn matcher(&self, deadline: Option<Instant>) -> CssMatcher<'_> {
        CssMatcher {
            selector: self,
            context: MatchContext {
                deadline,
                steps: 0,
                timed_out: false,
            },
        }
    }
}

pub(crate) struct CssMatcher<'a> {
    selector: &'a CssSelector,
    context: MatchContext,
}

impl CssMatcher<'_> {
    pub(crate) fn matches<E: ElementNode>(&mut self, element: E) -> bool {
        self.selector
            .selectors
            .iter()
            .any(|complex| self.matches_complex(element, complex))
    }

    pub(crate) fn timed_out(&self) -> bool {
        self.context.timed_out
            || self
                .context
                .deadline
                .is_some_and(|deadline| Instant::now() >= deadline)
    }

    pub(crate) fn finish(&self) -> Result<(), CssError> {
        if self.timed_out() {
            Err(CssError::timeout())
        } else {
            Ok(())
        }
    }

    fn tick(&mut self) -> bool {
        if self.context.timed_out {
            return false;
        }
        self.context.steps = self.context.steps.wrapping_add(1);
        if let Some(deadline) = self.context.deadline
            && self.context.steps.is_multiple_of(64)
            && Instant::now() >= deadline
        {
            self.context.timed_out = true;
            return false;
        }
        true
    }

    fn matches_complex<E: ElementNode>(&mut self, element: E, complex: &ComplexSelector) -> bool {
        self.match_complex_at(element, complex, complex.compounds.len() - 1)
    }

    fn match_complex_at<E: ElementNode>(
        &mut self,
        element: E,
        complex: &ComplexSelector,
        index: usize,
    ) -> bool {
        if !self.tick() || !self.matches_compound(element, &complex.compounds[index]) {
            return false;
        }
        if index == 0 {
            return true;
        }
        match complex.combinators[index - 1] {
            Combinator::Child => element
                .parent_element()
                .is_some_and(|parent| self.match_complex_at(parent, complex, index - 1)),
            Combinator::Descendant => {
                let mut current = element.parent_element();
                while let Some(ancestor) = current {
                    if self.match_complex_at(ancestor, complex, index - 1) {
                        return true;
                    }
                    if self.context.timed_out {
                        return false;
                    }
                    current = ancestor.parent_element();
                }
                false
            }
            Combinator::NextSibling => element
                .prev_element_sibling()
                .is_some_and(|sibling| self.match_complex_at(sibling, complex, index - 1)),
            Combinator::LaterSibling => {
                let mut current = element.prev_element_sibling();
                while let Some(sibling) = current {
                    if self.match_complex_at(sibling, complex, index - 1) {
                        return true;
                    }
                    if self.context.timed_out {
                        return false;
                    }
                    current = sibling.prev_element_sibling();
                }
                false
            }
        }
    }

    fn matches_compound<E: ElementNode>(
        &mut self,
        element: E,
        compound: &CompoundSelector,
    ) -> bool {
        if !self.tick() {
            return false;
        }
        if let Some(type_name) = &compound.type_name
            && type_name != "*"
            && element.name() != type_name
        {
            return false;
        }
        if let Some(id) = &compound.id
            && element.attr("id") != Some(id.as_str())
        {
            return false;
        }
        for class in &compound.classes {
            let Some(classes) = element.attr("class") else {
                return false;
            };
            if !classes.split_ascii_whitespace().any(|name| name == class) {
                return false;
            }
        }
        for attribute in &compound.attributes {
            if !matches_attribute(element, attribute) {
                return false;
            }
        }
        for pseudo in &compound.pseudos {
            if !self.matches_pseudo(element, pseudo) {
                return false;
            }
        }
        true
    }

    fn matches_pseudo<E: ElementNode>(&mut self, element: E, pseudo: &PseudoClass) -> bool {
        match pseudo {
            PseudoClass::Root => element.parent_element().is_none(),
            PseudoClass::Empty => element.is_empty(),
            PseudoClass::Contains(text) => {
                if text.is_empty() {
                    return true;
                }
                let mut content = String::new();
                element.append_text(&mut content);
                content.contains(text)
            }
            PseudoClass::Not(selectors) => !selectors
                .iter()
                .any(|complex| self.matches_complex(element, complex)),
            PseudoClass::Is(selectors) => selectors
                .iter()
                .any(|complex| self.matches_complex(element, complex)),
            PseudoClass::Has(relatives) => relatives
                .iter()
                .any(|relative| self.matches_relative(element, relative)),
            PseudoClass::FirstChild => nth_position(element, false, false).0 == 1,
            PseudoClass::LastChild => nth_position(element, false, true).0 == 1,
            PseudoClass::FirstOfType => nth_position(element, true, false).0 == 1,
            PseudoClass::LastOfType => nth_position(element, true, true).0 == 1,
            PseudoClass::OnlyChild => {
                let (position, total) = nth_position(element, false, false);
                position == 1 && total == 1
            }
            PseudoClass::OnlyOfType => {
                let (position, total) = nth_position(element, true, false);
                position == 1 && total == 1
            }
            PseudoClass::Nth { kind, a, b } => {
                let (of_type, from_end) = match kind {
                    NthKind::Child => (false, false),
                    NthKind::LastChild => (false, true),
                    NthKind::OfType => (true, false),
                    NthKind::LastOfType => (true, true),
                };
                let (position, _) = nth_position(element, of_type, from_end);
                nth_matches(position, *a, *b)
            }
        }
    }

    fn matches_relative<E: ElementNode>(&mut self, anchor: E, relative: &RelativeSelector) -> bool {
        match relative.leading {
            Combinator::Descendant | Combinator::Child => {
                let mut found = false;
                visit_descendants_until(anchor, &mut |candidate| {
                    if self.context.timed_out {
                        return true;
                    }
                    if self.matches_relative_candidate(candidate, anchor, relative) {
                        found = true;
                        return true;
                    }
                    self.context.timed_out
                });
                found
            }
            Combinator::NextSibling | Combinator::LaterSibling => {
                let single_compound = relative.complex.compounds.len() == 1;
                let next_only = relative.leading == Combinator::NextSibling;
                let mut sibling = anchor.next_element_sibling();
                let mut found = false;
                while let Some(current) = sibling {
                    if self.context.timed_out {
                        return false;
                    }
                    if self.matches_relative_candidate(current, anchor, relative) {
                        return true;
                    }
                    if single_compound {
                        if next_only {
                            return false;
                        }
                    } else {
                        visit_descendants_until(current, &mut |candidate| {
                            if self.context.timed_out {
                                return true;
                            }
                            if self.matches_relative_candidate(candidate, anchor, relative) {
                                found = true;
                                return true;
                            }
                            self.context.timed_out
                        });
                        if found || self.context.timed_out {
                            return found;
                        }
                    }
                    sibling = current.next_element_sibling();
                }
                false
            }
        }
    }

    fn matches_relative_candidate<E: ElementNode>(
        &mut self,
        candidate: E,
        anchor: E,
        relative: &RelativeSelector,
    ) -> bool {
        self.match_complex_relative_at(
            candidate,
            anchor,
            relative.leading,
            &relative.complex,
            relative.complex.compounds.len() - 1,
        )
    }

    fn match_complex_relative_at<E: ElementNode>(
        &mut self,
        element: E,
        anchor: E,
        leading: Combinator,
        complex: &ComplexSelector,
        index: usize,
    ) -> bool {
        if !self.tick() || !self.matches_compound(element, &complex.compounds[index]) {
            return false;
        }
        if index == 0 {
            return match leading {
                Combinator::Descendant => is_descendant(element, anchor),
                Combinator::Child => element
                    .parent_element()
                    .is_some_and(|parent| parent.same_element(&anchor)),
                Combinator::NextSibling => anchor
                    .next_element_sibling()
                    .is_some_and(|next| next.same_element(&element)),
                Combinator::LaterSibling => is_later_sibling(element, anchor),
            };
        }
        match complex.combinators[index - 1] {
            Combinator::Child => element.parent_element().is_some_and(|parent| {
                self.match_complex_relative_at(parent, anchor, leading, complex, index - 1)
            }),
            Combinator::Descendant => {
                let mut current = element.parent_element();
                while let Some(ancestor) = current {
                    if self.match_complex_relative_at(ancestor, anchor, leading, complex, index - 1)
                    {
                        return true;
                    }
                    if self.context.timed_out {
                        return false;
                    }
                    current = ancestor.parent_element();
                }
                false
            }
            Combinator::NextSibling => element.prev_element_sibling().is_some_and(|sibling| {
                self.match_complex_relative_at(sibling, anchor, leading, complex, index - 1)
            }),
            Combinator::LaterSibling => {
                let mut current = element.prev_element_sibling();
                while let Some(sibling) = current {
                    if self.match_complex_relative_at(sibling, anchor, leading, complex, index - 1)
                    {
                        return true;
                    }
                    if self.context.timed_out {
                        return false;
                    }
                    current = sibling.prev_element_sibling();
                }
                false
            }
        }
    }
}

struct MatchContext {
    deadline: Option<Instant>,
    steps: u64,
    timed_out: bool,
}

fn matches_attribute<E: ElementNode>(element: E, attribute: &AttributeSelector) -> bool {
    let value = element.attr(attribute.name.as_str());
    let Some(op) = attribute.op else {
        return value.is_some();
    };
    let eq = |left: &str, right: &str| {
        if attribute.case_insensitive {
            left.eq_ignore_ascii_case(right)
        } else {
            left == right
        }
    };
    match op {
        AttributeOp::NotEqual => value.is_none_or(|value| {
            !if attribute.case_insensitive {
                value.eq_ignore_ascii_case(&attribute.value)
            } else {
                value == attribute.value
            }
        }),
        AttributeOp::Equal => value.is_some_and(|value| eq(value, &attribute.value)),
        AttributeOp::Prefix => value
            .is_some_and(|value| starts_with(value, &attribute.value, attribute.case_insensitive)),
        AttributeOp::Suffix => value
            .is_some_and(|value| ends_with(value, &attribute.value, attribute.case_insensitive)),
        AttributeOp::Contains => {
            value.is_some_and(|value| contains(value, &attribute.value, attribute.case_insensitive))
        }
        AttributeOp::Includes => value.is_some_and(|value| {
            value
                .split_ascii_whitespace()
                .any(|word| eq(word, &attribute.value))
        }),
        AttributeOp::DashMatch => value.is_some_and(|value| {
            eq(value, &attribute.value)
                || value
                    .get(..attribute.value.len())
                    .is_some_and(|prefix| eq(prefix, &attribute.value))
                    && value.as_bytes().get(attribute.value.len()) == Some(&b'-')
        }),
    }
}

fn starts_with(value: &str, prefix: &str, insensitive: bool) -> bool {
    if insensitive {
        value
            .get(..prefix.len())
            .is_some_and(|part| part.eq_ignore_ascii_case(prefix))
    } else {
        value.starts_with(prefix)
    }
}

fn ends_with(value: &str, suffix: &str, insensitive: bool) -> bool {
    if insensitive {
        value
            .get(value.len().saturating_sub(suffix.len())..)
            .is_some_and(|part| part.eq_ignore_ascii_case(suffix))
    } else {
        value.ends_with(suffix)
    }
}

fn contains(value: &str, needle: &str, insensitive: bool) -> bool {
    if insensitive {
        value
            .to_ascii_lowercase()
            .contains(&needle.to_ascii_lowercase())
    } else {
        value.contains(needle)
    }
}

fn nth_position<E: ElementNode>(element: E, of_type: bool, from_end: bool) -> (i64, i64) {
    let type_name = if of_type { Some(element.name()) } else { None };
    let matches_type = |other: E| type_name.is_none_or(|name| other.name() == name);
    let mut position = 1_i64;
    let mut current = if from_end {
        element.next_element_sibling()
    } else {
        element.prev_element_sibling()
    };
    while let Some(sibling) = current {
        if matches_type(sibling) {
            position += 1;
        }
        current = if from_end {
            sibling.next_element_sibling()
        } else {
            sibling.prev_element_sibling()
        };
    }
    let Some(parent) = element.parent_element() else {
        return (1, 1);
    };
    let mut total = 0_i64;
    parent.each_child_element(&mut |child| {
        if matches_type(child) {
            total += 1;
        }
    });
    (position, total.max(1))
}

fn nth_matches(index: i64, a: i64, b: i64) -> bool {
    if a == 0 {
        index == b
    } else {
        let diff = i128::from(index) - i128::from(b);
        let a = i128::from(a);
        diff % a == 0 && diff / a >= 0
    }
}

fn is_descendant<E: ElementNode>(element: E, ancestor: E) -> bool {
    let mut current = element.parent_element();
    while let Some(parent) = current {
        if parent.same_element(&ancestor) {
            return true;
        }
        current = parent.parent_element();
    }
    false
}

fn is_later_sibling<E: ElementNode>(element: E, anchor: E) -> bool {
    let mut current = anchor.next_element_sibling();
    while let Some(sibling) = current {
        if sibling.same_element(&element) {
            return true;
        }
        current = sibling.next_element_sibling();
    }
    false
}

fn visit_descendants_until<E: ElementNode>(root: E, f: &mut dyn FnMut(E) -> bool) -> bool {
    let mut stack = Vec::new();
    root.each_child_element(&mut |child| stack.push(child));
    while let Some(element) = stack.pop() {
        if f(element) {
            return true;
        }
        element.each_child_element(&mut |child| stack.push(child));
    }
    false
}

struct Parser {
    chars: Vec<char>,
    pos: usize,
    html_names: bool,
    depth: usize,
}

impl Parser {
    fn new(source: &str, html_names: bool) -> Self {
        Self::new_at_depth(source, html_names, 0)
    }

    fn new_at_depth(source: &str, html_names: bool, depth: usize) -> Self {
        Self {
            chars: source.chars().collect(),
            pos: 0,
            html_names,
            depth,
        }
    }

    fn enter_nested(&self, kind: &str) -> Result<usize, String> {
        let depth = self.depth + 1;
        if depth > MAX_SELECTOR_NESTING {
            return Err(format!(
                "selector nesting in `:{kind}` exceeds {MAX_SELECTOR_NESTING} levels"
            ));
        }
        Ok(depth)
    }

    fn eof(&self) -> bool {
        self.pos >= self.chars.len()
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let character = self.peek()?;
        self.pos += 1;
        Some(character)
    }

    fn skip_ws(&mut self) -> bool {
        let start = self.pos;
        loop {
            while self.peek().is_some_and(char::is_whitespace) {
                self.pos += 1;
            }
            if self.peek() == Some('/') && self.chars.get(self.pos + 1) == Some(&'*') {
                self.pos += 2;
                while self.pos < self.chars.len() {
                    if self.peek() == Some('*') && self.chars.get(self.pos + 1) == Some(&'/') {
                        self.pos += 2;
                        break;
                    }
                    self.pos += 1;
                }
                continue;
            }
            break;
        }
        self.pos > start
    }

    fn parse_list(&mut self) -> Result<Vec<ComplexSelector>, String> {
        let mut selectors = Vec::new();
        loop {
            self.skip_ws();
            if self.eof() {
                break;
            }
            if self.peek() == Some(',') {
                return Err("empty selector before `,`".to_owned());
            }
            let complex = self.parse_complex()?;
            selectors.push(complex);
            self.skip_ws();
            if self.eof() {
                break;
            }
            if self.peek() == Some(',') {
                self.bump();
                continue;
            }
            return Err(format!(
                "unexpected `{}` in selector",
                self.peek().unwrap_or_default()
            ));
        }
        Ok(selectors)
    }

    fn parse_complex(&mut self) -> Result<ComplexSelector, String> {
        self.skip_ws();
        let mut compounds = vec![self.parse_compound()?];
        let mut combinators = Vec::new();
        loop {
            let had_ws = self.skip_ws();
            if self.eof() || self.peek() == Some(',') {
                break;
            }
            let combinator = match self.peek() {
                Some('>') => {
                    self.bump();
                    Combinator::Child
                }
                Some('+') => {
                    self.bump();
                    Combinator::NextSibling
                }
                Some('~') => {
                    self.bump();
                    Combinator::LaterSibling
                }
                Some(character) if had_ws || is_ident_start(character) || character == '\\' => {
                    Combinator::Descendant
                }
                Some(other) => {
                    return Err(format!("unexpected `{other}` after selector"));
                }
                None => break,
            };
            self.skip_ws();
            if self.eof() || self.peek() == Some(',') {
                return Err("selector ends with a combinator".to_owned());
            }
            combinators.push(combinator);
            compounds.push(self.parse_compound()?);
        }
        Ok(ComplexSelector {
            compounds,
            combinators,
        })
    }

    fn parse_compound(&mut self) -> Result<CompoundSelector, String> {
        let mut compound = CompoundSelector::default();
        let mut parts = 0_usize;
        loop {
            match self.peek() {
                Some('*') => {
                    self.bump();
                    compound.type_name = Some("*".to_owned());
                    parts += 1;
                }
                Some('.') => {
                    self.bump();
                    let name = self.read_ident()?;
                    compound.classes.push(name);
                    parts += 1;
                }
                Some('#') => {
                    self.bump();
                    let name = self.read_ident()?;
                    compound.id = Some(name);
                    parts += 1;
                }
                Some('[') => {
                    compound.attributes.push(self.parse_attribute()?);
                    parts += 1;
                }
                Some(':') => {
                    compound.pseudos.push(self.parse_pseudo()?);
                    parts += 1;
                }
                Some(character) if is_ident_start(character) || character == '\\' => {
                    if compound.type_name.is_some() {
                        break;
                    }
                    let mut name = self.read_ident()?;
                    if self.html_names {
                        name = name.to_ascii_lowercase();
                    }
                    compound.type_name = Some(name);
                    parts += 1;
                }
                _ => break,
            }
        }
        if parts == 0 {
            return Err(match self.peek() {
                Some(character) => format!("expected a selector, found `{character}`"),
                None => "expected a selector".to_owned(),
            });
        }
        Ok(compound)
    }

    fn read_ident(&mut self) -> Result<String, String> {
        let mut output = String::new();
        loop {
            match self.peek() {
                Some('\\') => output.push(self.read_escape()?),
                Some(character)
                    if !character.is_whitespace()
                        && !matches!(
                            character,
                            '.' | '#'
                                | '['
                                | ']'
                                | ':'
                                | '('
                                | ')'
                                | ','
                                | '>'
                                | '+'
                                | '~'
                                | '*'
                                | '='
                                | '!'
                                | '^'
                                | '$'
                                | '|'
                                | '\''
                                | '"'
                                | '/'
                        ) =>
                {
                    output.push(character);
                    self.bump();
                }
                _ => break,
            }
        }
        if output.is_empty() {
            return Err("expected a name".to_owned());
        }
        Ok(output)
    }

    fn read_escape(&mut self) -> Result<char, String> {
        if self.bump() != Some('\\') {
            return Err("expected a backslash escape".to_owned());
        }
        let Some(next) = self.peek() else {
            return Err("trailing backslash in selector".to_owned());
        };
        if next.is_ascii_hexdigit() {
            let mut hex = String::new();
            for _ in 0..6 {
                let Some(character) = self.peek() else {
                    break;
                };
                if character.is_ascii_hexdigit() {
                    hex.push(character);
                    self.bump();
                } else {
                    break;
                }
            }
            if self.peek().is_some_and(char::is_whitespace) {
                self.bump();
            }
            let value = u32::from_str_radix(&hex, 16)
                .map_err(|_| "invalid hexadecimal escape".to_owned())?;
            Ok(char::from_u32(value).unwrap_or('\u{fffd}'))
        } else {
            self.bump();
            Ok(next)
        }
    }

    fn read_string(&mut self) -> Result<String, String> {
        let quote = self
            .bump()
            .filter(|character| matches!(character, '\'' | '"'))
            .ok_or_else(|| "expected a quoted string".to_owned())?;
        let mut output = String::new();
        loop {
            match self.peek() {
                Some(character) if character == quote => {
                    self.bump();
                    return Ok(output);
                }
                Some('\\') => output.push(self.read_escape()?),
                Some(character) => {
                    self.bump();
                    output.push(character);
                }
                None => return Err("unclosed quoted string".to_owned()),
            }
        }
    }

    fn parse_attribute(&mut self) -> Result<AttributeSelector, String> {
        if self.bump() != Some('[') {
            return Err("expected `[`".to_owned());
        }
        self.skip_ws();
        let mut name = self.read_attribute_name()?;
        if self.html_names {
            name = name.to_ascii_lowercase();
        }
        self.skip_ws();
        if self.peek() == Some(']') {
            self.bump();
            return Ok(AttributeSelector {
                name,
                op: None,
                value: String::new(),
                case_insensitive: false,
            });
        }
        let op = match (self.peek(), self.chars.get(self.pos + 1).copied()) {
            (Some('='), _) => {
                self.bump();
                AttributeOp::Equal
            }
            (Some('!'), Some('=')) => {
                self.bump();
                self.bump();
                AttributeOp::NotEqual
            }
            (Some('^'), Some('=')) => {
                self.bump();
                self.bump();
                AttributeOp::Prefix
            }
            (Some('$'), Some('=')) => {
                self.bump();
                self.bump();
                AttributeOp::Suffix
            }
            (Some('*'), Some('=')) => {
                self.bump();
                self.bump();
                AttributeOp::Contains
            }
            (Some('~'), Some('=')) => {
                self.bump();
                self.bump();
                AttributeOp::Includes
            }
            (Some('|'), Some('=')) => {
                self.bump();
                self.bump();
                AttributeOp::DashMatch
            }
            _ => return Err("expected an attribute operator".to_owned()),
        };
        self.skip_ws();
        let value = if matches!(self.peek(), Some('\'' | '"')) {
            self.read_string()?
        } else {
            self.read_unquoted_attribute_value()?
        };
        self.skip_ws();
        let mut case_insensitive = false;
        if let Some(flag @ ('i' | 'I' | 's' | 'S')) = self.peek() {
            self.bump();
            case_insensitive = matches!(flag, 'i' | 'I');
            self.skip_ws();
        }
        if self.bump() != Some(']') {
            return Err("expected `]` after attribute selector".to_owned());
        }
        Ok(AttributeSelector {
            name,
            op: Some(op),
            value,
            case_insensitive,
        })
    }

    fn read_attribute_name(&mut self) -> Result<String, String> {
        let mut output = String::new();
        loop {
            match self.peek() {
                Some('\\') => output.push(self.read_escape()?),
                Some(character)
                    if !character.is_whitespace()
                        && !matches!(character, ']' | '=' | '!' | '^' | '$' | '*' | '~' | '|') =>
                {
                    output.push(character);
                    self.bump();
                }
                _ => break,
            }
        }
        if output.is_empty() {
            return Err("empty attribute name".to_owned());
        }
        Ok(output)
    }

    fn read_unquoted_attribute_value(&mut self) -> Result<String, String> {
        let mut output = String::new();
        loop {
            match self.peek() {
                Some('\\') => output.push(self.read_escape()?),
                Some(character)
                    if !character.is_whitespace()
                        && character != ']'
                        && character != '"'
                        && character != '\'' =>
                {
                    output.push(character);
                    self.bump();
                }
                _ => break,
            }
        }
        if output.is_empty() {
            return Err("empty attribute value".to_owned());
        }
        Ok(output)
    }

    fn parse_pseudo(&mut self) -> Result<PseudoClass, String> {
        if self.bump() != Some(':') {
            return Err("expected `:`".to_owned());
        }
        if self.peek() == Some(':') {
            return Err("pseudo-elements are not supported".to_owned());
        }
        let name = self.read_ident()?.to_ascii_lowercase();
        if self.peek() == Some('(') {
            self.bump();
            let content = self.read_balanced_parens()?;
            match name.as_str() {
                "contains" => Ok(PseudoClass::Contains(parse_contains_argument(&content)?)),
                "has" => {
                    let depth = self.enter_nested("has")?;
                    Ok(PseudoClass::Has(parse_relative_list(
                        &content,
                        self.html_names,
                        depth,
                    )?))
                }
                "not" => {
                    let depth = self.enter_nested("not")?;
                    Ok(PseudoClass::Not(parse_selector_list_str(
                        &content,
                        self.html_names,
                        depth,
                    )?))
                }
                "is" | "where" => {
                    let depth = self.enter_nested(&name)?;
                    Ok(PseudoClass::Is(parse_selector_list_str(
                        &content,
                        self.html_names,
                        depth,
                    )?))
                }
                "nth-child" => {
                    let (a, b) = parse_nth(&content)?;
                    Ok(PseudoClass::Nth {
                        kind: NthKind::Child,
                        a,
                        b,
                    })
                }
                "nth-last-child" => {
                    let (a, b) = parse_nth(&content)?;
                    Ok(PseudoClass::Nth {
                        kind: NthKind::LastChild,
                        a,
                        b,
                    })
                }
                "nth-of-type" => {
                    let (a, b) = parse_nth(&content)?;
                    Ok(PseudoClass::Nth {
                        kind: NthKind::OfType,
                        a,
                        b,
                    })
                }
                "nth-last-of-type" => {
                    let (a, b) = parse_nth(&content)?;
                    Ok(PseudoClass::Nth {
                        kind: NthKind::LastOfType,
                        a,
                        b,
                    })
                }
                other => Err(format!("unsupported pseudo-class `:{other}`")),
            }
        } else {
            match name.as_str() {
                "root" => Ok(PseudoClass::Root),
                "empty" => Ok(PseudoClass::Empty),
                "first-child" => Ok(PseudoClass::FirstChild),
                "last-child" => Ok(PseudoClass::LastChild),
                "first-of-type" => Ok(PseudoClass::FirstOfType),
                "last-of-type" => Ok(PseudoClass::LastOfType),
                "only-child" => Ok(PseudoClass::OnlyChild),
                "only-of-type" => Ok(PseudoClass::OnlyOfType),
                other
                    if matches!(
                        other,
                        "contains"
                            | "has"
                            | "not"
                            | "is"
                            | "where"
                            | "nth-child"
                            | "nth-last-child"
                            | "nth-of-type"
                            | "nth-last-of-type"
                    ) =>
                {
                    Err(format!("pseudo-class `:{other}` requires an argument"))
                }
                other => Err(format!("unsupported pseudo-class `:{other}`")),
            }
        }
    }

    fn read_balanced_parens(&mut self) -> Result<String, String> {
        let mut content = String::new();
        let mut depth = 1_usize;
        let mut quote: Option<char> = None;
        while let Some(character) = self.bump() {
            if let Some(active_quote) = quote {
                content.push(character);
                if character == '\\' {
                    if let Some(next) = self.bump() {
                        content.push(next);
                    }
                } else if character == active_quote {
                    quote = None;
                }
                continue;
            }
            match character {
                '\\' => {
                    content.push(character);
                    if let Some(next) = self.bump() {
                        content.push(next);
                    }
                }
                '\'' | '"' => {
                    quote = Some(character);
                    content.push(character);
                }
                '(' => {
                    depth += 1;
                    content.push(character);
                }
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        return Ok(content);
                    }
                    content.push(character);
                }
                _ => content.push(character),
            }
        }
        Err("unclosed pseudo-class argument".to_owned())
    }
}

fn is_ident_start(character: char) -> bool {
    character.is_alphabetic() || character == '_' || character == '-' || !character.is_ascii()
}

fn parse_selector_list_str(
    content: &str,
    html_names: bool,
    depth: usize,
) -> Result<Vec<ComplexSelector>, String> {
    let mut parser = Parser::new_at_depth(content, html_names, depth);
    let selectors = parser.parse_list()?;
    if selectors.is_empty() {
        return Err("empty selector list".to_owned());
    }
    Ok(selectors)
}

fn parse_relative_list(
    content: &str,
    html_names: bool,
    depth: usize,
) -> Result<Vec<RelativeSelector>, String> {
    let mut relatives = Vec::new();
    for part in split_top_level_commas(content)? {
        let part = part.trim();
        if part.is_empty() {
            return Err("empty selector in `:has`".to_owned());
        }
        let mut chars = part.chars();
        let first = chars.next().unwrap_or_default();
        let (leading, rest) = match first {
            '>' => (Combinator::Child, &part[1..]),
            '+' => (Combinator::NextSibling, &part[1..]),
            '~' => (Combinator::LaterSibling, &part[1..]),
            _ => (Combinator::Descendant, part),
        };
        let rest = rest.trim();
        if rest.is_empty() {
            return Err("selector ends with a combinator in `:has`".to_owned());
        }
        let selectors = parse_selector_list_str(rest, html_names, depth)?;
        for complex in selectors {
            relatives.push(RelativeSelector { leading, complex });
        }
    }
    if relatives.is_empty() {
        return Err("empty `:has` argument".to_owned());
    }
    Ok(relatives)
}

fn split_top_level_commas(content: &str) -> Result<Vec<&str>, String> {
    let mut parts = Vec::new();
    let mut start = 0_usize;
    let mut depth = 0_i64;
    let mut quote: Option<char> = None;
    let mut chars = content.char_indices().peekable();
    while let Some((index, character)) = chars.next() {
        if let Some(active_quote) = quote {
            if character == '\\' {
                chars.next();
            } else if character == active_quote {
                quote = None;
            }
            continue;
        }
        match character {
            '\\' => {
                chars.next();
            }
            '\'' | '"' => quote = Some(character),
            '(' | '[' => depth += 1,
            ')' | ']' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(&content[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    if depth != 0 || quote.is_some() {
        return Err("unclosed grouping in selector argument".to_owned());
    }
    parts.push(&content[start..]);
    Ok(parts)
}

fn parse_contains_argument(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 {
        let bytes = trimmed.as_bytes();
        let first = bytes[0];
        let last = bytes[bytes.len() - 1];
        if (first == b'\'' && last == b'\'') || (first == b'"' && last == b'"') {
            return Ok(unescape_css(&trimmed[1..trimmed.len() - 1]));
        }
    }
    Ok(unescape_css(trimmed))
}

fn unescape_css(input: &str) -> String {
    let mut output = String::new();
    let mut chars = input.chars().peekable();
    while let Some(character) = chars.next() {
        if character != '\\' {
            output.push(character);
            continue;
        }
        let Some(next) = chars.peek().copied() else {
            output.push('\\');
            break;
        };
        if next.is_ascii_hexdigit() {
            let mut hex = String::new();
            for _ in 0..6 {
                match chars.peek().copied() {
                    Some(character) if character.is_ascii_hexdigit() => {
                        hex.push(character);
                        chars.next();
                    }
                    _ => break,
                }
            }
            if chars
                .peek()
                .is_some_and(|character| character.is_whitespace())
            {
                chars.next();
            }
            if let Ok(value) = u32::from_str_radix(&hex, 16) {
                output.push(char::from_u32(value).unwrap_or('\u{fffd}'));
            }
        } else {
            output.push(next);
            chars.next();
        }
    }
    output
}

fn parse_nth(raw: &str) -> Result<(i64, i64), String> {
    let compact: String = raw
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect();
    if compact.eq_ignore_ascii_case("odd") {
        return Ok((2, 1));
    }
    if compact.eq_ignore_ascii_case("even") {
        return Ok((2, 0));
    }
    if let Some(index) = compact.find(['n', 'N']) {
        let a_part = &compact[..index];
        let b_part = &compact[index + 1..];
        let a = match a_part {
            "" | "+" => 1,
            "-" => -1,
            other => other
                .parse::<i64>()
                .map_err(|_| format!("invalid nth argument `{raw}`"))?,
        };
        let b = if b_part.is_empty() {
            0
        } else {
            if !b_part.starts_with(['+', '-']) {
                return Err(format!("invalid nth argument `{raw}`"));
            }
            b_part
                .parse::<i64>()
                .map_err(|_| format!("invalid nth argument `{raw}`"))?
        };
        Ok((a, b))
    } else {
        let b = compact
            .parse::<i64>()
            .map_err(|_| format!("invalid nth argument `{raw}`"))?;
        Ok((0, b))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Tree {
        nodes: Vec<Node>,
    }

    struct Node {
        name: String,
        attrs: Vec<(String, String)>,
        children: Vec<usize>,
        text: String,
        parent: Option<usize>,
    }

    impl Tree {
        fn new() -> Self {
            Self {
                nodes: vec![Node {
                    name: "document".to_owned(),
                    attrs: Vec::new(),
                    children: Vec::new(),
                    text: String::new(),
                    parent: None,
                }],
            }
        }

        fn add(&mut self, parent: usize, name: &str, attrs: &[(&str, &str)], text: &str) -> usize {
            let id = self.nodes.len();
            self.nodes.push(Node {
                name: name.to_owned(),
                attrs: attrs
                    .iter()
                    .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                    .collect(),
                children: Vec::new(),
                text: text.to_owned(),
                parent: Some(parent),
            });
            self.nodes[parent].children.push(id);
            id
        }
    }

    #[derive(Clone, Copy)]
    struct E<'a> {
        tree: &'a Tree,
        id: usize,
    }

    impl<'a> ElementNode for E<'a> {
        fn name(&self) -> &str {
            &self.tree.nodes[self.id].name
        }

        fn attr(&self, name: &str) -> Option<&str> {
            self.tree.nodes[self.id]
                .attrs
                .iter()
                .find(|(attribute, _)| attribute == name)
                .map(|(_, value)| value.as_str())
        }

        fn parent_element(&self) -> Option<Self> {
            let parent = self.tree.nodes[self.id].parent?;
            if parent == 0 {
                None
            } else {
                Some(Self {
                    tree: self.tree,
                    id: parent,
                })
            }
        }

        fn prev_element_sibling(&self) -> Option<Self> {
            let parent = self.tree.nodes[self.id].parent?;
            let siblings = &self.tree.nodes[parent].children;
            let position = siblings.iter().position(|id| *id == self.id)?;
            siblings[..position].last().map(|id| Self {
                tree: self.tree,
                id: *id,
            })
        }

        fn next_element_sibling(&self) -> Option<Self> {
            let parent = self.tree.nodes[self.id].parent?;
            let siblings = &self.tree.nodes[parent].children;
            let position = siblings.iter().position(|id| *id == self.id)?;
            siblings[position + 1..].first().map(|id| Self {
                tree: self.tree,
                id: *id,
            })
        }

        fn same_element(&self, other: &Self) -> bool {
            self.id == other.id
        }

        fn each_child_element(&self, f: &mut dyn FnMut(Self)) {
            for id in &self.tree.nodes[self.id].children {
                f(Self {
                    tree: self.tree,
                    id: *id,
                });
            }
        }

        fn append_text(&self, out: &mut String) {
            let node = &self.tree.nodes[self.id];
            out.push_str(&node.text);
            for id in &node.children {
                Self {
                    tree: self.tree,
                    id: *id,
                }
                .append_text(out);
            }
        }

        fn is_empty(&self) -> bool {
            let node = &self.tree.nodes[self.id];
            node.children.is_empty() && node.text.is_empty()
        }
    }

    fn sample() -> (Tree, usize) {
        let mut tree = Tree::new();
        let root = tree.add(
            0,
            "div",
            &[("id", "root"), ("data-ci", "AbC"), ("lang", "en-US")],
            "",
        );
        let list = tree.add(root, "ul", &[("class", "list big")], "");
        let first = tree.add(
            list,
            "li",
            &[("data-tags", "alpha beta"), ("data-x", "on")],
            "One",
        );
        let second = tree.add(list, "li", &[("data-tags", "gamma")], "Two");
        let para = tree.add(root, "p", &[], "Para");
        tree.add(para, "span", &[("class", "x")], "Inner");
        let empty = tree.add(root, "br", &[], "");
        let _ = empty;
        let sibling = tree.add(root, "h1", &[], "Title");
        let text = tree.add(root, "em", &[], "contains me");
        let _ = (first, second, sibling, text);
        (tree, root)
    }

    fn matches(tree: &Tree, id: usize, selector: &str) -> bool {
        let parsed = CssSelector::parse(selector, false).expect("selector compiles");
        parsed.matcher(None).matches(E { tree, id })
    }

    #[test]
    fn attribute_operators_and_case_flag_match() {
        let (tree, root) = sample();
        let list = tree.nodes[root].children[0];
        let first = tree.nodes[list].children[0];
        let second = tree.nodes[list].children[1];
        assert!(!matches(&tree, list, "ul#root"));
        assert!(matches(&tree, list, "ul.list.big"));
        assert!(matches(&tree, list, "ul[class~=\"big\"]"));
        assert!(!matches(&tree, list, "ul[class~=\"huge\"]"));
        assert!(matches(&tree, root, "div[lang|=\"en\"]"));
        assert!(!matches(&tree, root, "div[lang|=\"fr\"]"));
        assert!(matches(&tree, root, "div[data-ci=\"abc\" i]"));
        assert!(!matches(&tree, root, "div[data-ci=\"abc\"]"));
        assert!(matches(&tree, root, "div[data-ci!=\"x\"]"));
        assert!(matches(&tree, first, "li[data-tags^=\"alpha\"]"));
        assert!(matches(&tree, first, "li[data-tags$=\"beta\"]"));
        assert!(matches(&tree, first, "li[data-tags*=\"ha b\"]"));
        assert!(matches(&tree, first, "li[data-x]"));
        assert!(!matches(&tree, second, "li[data-x]"));
        assert!(matches(&tree, root, "div[missing!=\"x\"]"));
        assert!(matches(&tree, list, "*"));
        assert!(matches(&tree, list, "ul, p"));
        assert!(!matches(&tree, list, "p"));
    }

    #[test]
    fn combinators_and_structural_pseudo_classes_match() {
        let (tree, root) = sample();
        let list = tree.nodes[root].children[0];
        let first = tree.nodes[list].children[0];
        let second = tree.nodes[list].children[1];
        let para = tree.nodes[root].children[1];
        let span = tree.nodes[para].children[0];
        let br = tree.nodes[root].children[2];
        let heading = tree.nodes[root].children[3];
        assert!(matches(&tree, span, "div > p > span"));
        assert!(matches(&tree, span, "div span"));
        assert!(!matches(&tree, list, "ul + p"));
        assert!(matches(&tree, para, "ul + p"));
        assert!(matches(&tree, heading, "p ~ h1"));
        assert!(!matches(&tree, para, "p ~ h1"));
        assert!(matches(&tree, root, ":root"));
        assert!(!matches(&tree, para, ":root"));
        assert!(matches(&tree, first, "li:first-child"));
        assert!(matches(&tree, second, "li:last-child"));
        assert!(matches(&tree, first, "li:nth-child(1)"));
        assert!(matches(&tree, second, "li:nth-child(2)"));
        assert!(matches(&tree, second, "li:nth-last-child(1)"));
        assert!(!matches(&tree, first, "li:only-of-type"));
        assert!(matches(&tree, para, "p:only-of-type"));
        assert!(!matches(&tree, list, "ul:only-child"));
        assert!(matches(&tree, span, "span:only-child"));
        assert!(matches(&tree, br, "br:empty"));
        assert!(!matches(&tree, para, "p:empty"));
        assert!(matches(&tree, first, "li:nth-child(odd)"));
        assert!(matches(&tree, second, "li:nth-child(even)"));
        assert!(matches(&tree, second, "li:nth-child(2n)"));
        assert!(matches(&tree, first, "li:nth-child(2n+1)"));
        assert!(matches(&tree, first, "li:nth-of-type(1)"));
        assert!(matches(&tree, second, "li:nth-last-of-type(1)"));
        assert!(matches(&tree, first, "li:first-of-type"));
        assert!(matches(&tree, second, "li:last-of-type"));
        assert!(matches(&tree, root, ":is(span, div)"));
        assert!(matches(&tree, span, ":where(span)"));
        assert!(matches(&tree, span, ":not(p)"));
    }

    #[test]
    fn contains_has_and_attribute_escape_match() {
        let (tree, root) = sample();
        let para = tree.nodes[root].children[1];
        let span = tree.nodes[para].children[0];
        let br = tree.nodes[root].children[2];
        let heading = tree.nodes[root].children[3];
        assert!(matches(&tree, span, "span:contains(\"Inner\")"));
        assert!(matches(&tree, para, "p:contains(\"Inner\")"));
        assert!(!matches(&tree, span, "span:contains(\"inner\")"));
        assert!(matches(&tree, para, "p:not(:contains(\"Nope\"))"));
        assert!(matches(&tree, root, "div:has(span.x)"));
        assert!(matches(&tree, root, "div:has(> p)"));
        assert!(matches(&tree, br, "br:has(+ h1)"));
        assert!(matches(&tree, heading, "h1:has(~ em)"));
        assert!(matches(&tree, para, "p:has(+ br)"));
        assert!(matches(&tree, root, "div:not(:has(td))"));
        assert!(matches(&tree, span, "span:contains(Inner)"));
        let escaped = CssSelector::parse("span:contains(\\49 nner)", false).expect("escape");
        assert!(escaped.matcher(None).matches(E {
            tree: &tree,
            id: span
        }));
    }

    #[test]
    fn invalid_selectors_are_rejected_with_reasons() {
        for source in [
            "",
            "  ",
            "div[",
            "div[attr=]",
            "div:unknown",
            "div:has(",
            "div:nth-child(x)",
            "div >",
            "div..",
            "> div",
            "div::before",
            "div:not(",
            "div[a=\"x]",
            "div:contains(",
        ] {
            let error = CssSelector::parse(source, false).expect_err(source);
            assert!(!error.reason.is_empty(), "{source}");
            assert!(error.reason.contains("selector"), "{source}: {error}");
        }
    }

    #[test]
    fn html_name_parsing_is_case_insensitive() {
        let mut tree = Tree::new();
        let root = tree.add(0, "div", &[("data-value", "x")], "");
        let selector =
            CssSelector::parse("DIV[data-value=\"x\"]:contains(\"\")", true).expect("selector");
        assert!(selector.matcher(None).matches(E {
            tree: &tree,
            id: root
        }));
    }

    #[test]
    fn nth_child_extreme_arguments_do_not_overflow() {
        let (tree, root) = sample();
        assert!(matches(
            &tree,
            root,
            "div:nth-child(1n-9223372036854775808)"
        ));
        assert!(!matches(
            &tree,
            root,
            "div:nth-child(1n+9223372036854775807)"
        ));
        assert!(!matches(&tree, root, "div:nth-child(-9223372036854775808)"));
    }

    #[test]
    fn nested_pseudo_selectors_beyond_the_limit_are_rejected() {
        let not = format!("{}a{}", ":not(".repeat(5000), ")".repeat(5000));
        let error = CssSelector::parse(&not, false).expect_err("deep :not");
        assert!(error.reason.contains("nesting"), "{}", error.reason);
        let has = format!("{}a{}", ":has(".repeat(2000), ")".repeat(2000));
        let error = CssSelector::parse(&has, false).expect_err("deep :has");
        assert!(error.reason.contains("nesting"), "{}", error.reason);
    }

    #[test]
    fn has_stops_traversing_when_the_deadline_expires() {
        let mut tree = Tree::new();
        let root = tree.add(0, "div", &[], "");
        for _ in 0..200 {
            tree.add(root, "em", &[], "");
        }
        let deadline = Instant::now()
            .checked_sub(std::time::Duration::from_secs(1))
            .expect("past deadline");
        let selector = CssSelector::parse("div:has(span)", false).expect("selector");
        let mut matcher = selector.matcher(Some(deadline));
        let matched = matcher.matches(E {
            tree: &tree,
            id: root,
        });
        assert!(!matched);
        assert!(matcher.timed_out());
        assert!(matcher.finish().is_err());
    }
}
