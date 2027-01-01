//! Selector compilation for HTML, XML and JSON responses (issue #708).
//!
//! HTML selectors use `scraper` for standard CSS and a small wrapper for the
//! `:contains` and `[attribute!=value]` forms definitions use. XML responses
//! use the same CSS parser over the `roxmltree` document. JSON selectors use
//! the dot path and `:has`, `:not`, `:contains` forms from Prowlarr.

mod css;
mod json;

use std::fmt;

pub(crate) use css::{CssError, CssSelector, ElementNode};
pub(crate) use json::{JsonSelector, json_field_value, parse_json_path, select_json_path};

/// A selector that cannot be compiled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectorError {
    /// Why compilation failed.
    pub reason: String,
}

impl fmt::Display for SelectorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.reason)
    }
}

impl std::error::Error for SelectorError {}

impl From<CssError> for SelectorError {
    fn from(error: CssError) -> Self {
        Self {
            reason: error.reason,
        }
    }
}

/// Checks that an HTML CSS selector compiles in the selector wrapper.
pub fn css_compiles(selector: &str) -> Result<(), SelectorError> {
    match scraper::Selector::parse(selector) {
        Ok(_) => Ok(()),
        Err(scraper_error) => match CssSelector::parse(selector, true) {
            Ok(_) => Ok(()),
            Err(custom_error) => Err(SelectorError {
                reason: format!("{custom_error} (scraper: {scraper_error})"),
            }),
        },
    }
}

/// Checks that an XML CSS selector compiles in the selector wrapper.
pub fn xml_css_compiles(selector: &str) -> Result<(), SelectorError> {
    CssSelector::parse(selector, false)
        .map(|_| ())
        .map_err(SelectorError::from)
}

/// Checks that a JSON path selector compiles.
pub fn json_compiles(selector: &str) -> Result<(), SelectorError> {
    JsonSelector::parse(selector)
        .map(|_| ())
        .map_err(SelectorError::from)
}
