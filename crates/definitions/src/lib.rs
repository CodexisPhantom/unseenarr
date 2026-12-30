//! Parse Cardigann definitions and evaluate their filters (issues #705, #707).
//!
//! The crate models the Prowlarr definition schema versions 11 and 12 as
//! typed data. Parsing keeps `search.fields` in file order, rejects unknown
//! fields and values, and reports errors with the file, YAML path and reason.
//! Filter evaluation runs value filters and row filters with the limits from
//! ADR 0016.

mod filters;
pub mod model;
mod parse;
mod schema;

#[cfg(test)]
mod tests;

pub use model::*;
pub use parse::{
    DefinitionError, MAX_DEFINITION_BYTES, parse_definition, parse_definition_bytes,
    parse_definition_file,
};
pub use schema::{SchemaVersion, UnsupportedSchemaVersion};

pub use filters::{
    DATE_OUTPUT_FORMAT, FilterEngine, FilterError, MAX_COMPILED_REGEXES, MAX_FILTER_OUTPUT_BYTES,
    MAX_FILTERS_PER_FIELD, MAX_REGEX_APPLICATIONS, MAX_REGEX_PATTERN_BYTES, NoTemplateExpansion,
    RowFilterInput, TemplateExpander, format_filter_date, parse_unknown_date,
};
