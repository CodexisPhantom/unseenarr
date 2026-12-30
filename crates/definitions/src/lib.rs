//! Parse and validate Cardigann definition files and render their templates.
//!
//! The crate models the Prowlarr definition schema versions 11 and 12 as
//! typed data. Parsing keeps `search.fields` in file order, rejects unknown
//! fields and values, and reports errors with the file, YAML path and reason.
//! The template engine renders the Go-style template subset definitions use,
//! under fixed source, output, loop and nesting limits.

pub mod model;
mod parse;
mod schema;
pub mod template;

#[cfg(test)]
mod template_tests;
#[cfg(test)]
mod tests;

pub use model::*;
pub use parse::{
    DefinitionError, MAX_DEFINITION_BYTES, parse_definition, parse_definition_bytes,
    parse_definition_file,
};
pub use schema::{SchemaVersion, UnsupportedSchemaVersion};
pub use template::{
    DownloadUri, Escape, MAX_TEMPLATE_BYTES, MAX_TEMPLATE_NESTING, MAX_TEMPLATE_OUTPUT_BYTES,
    MAX_TEMPLATE_RANGE_ITERATIONS, MAX_TEMPLATE_REGEX_BYTES, MAX_TEMPLATE_STEPS, Template,
    TemplateContext, TemplateError, Today, Value, url_encode,
};
