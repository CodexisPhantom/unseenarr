//! Parse and validate Cardigann definition files (issue #705) and build the
//! category mapping and capabilities of a definition (issue #709).
//!
//! The crate models the Prowlarr definition schema versions 11 and 12 as
//! typed data. Parsing keeps `search.fields` in file order, rejects unknown
//! fields and values, and reports errors with the file, YAML path and reason.

pub mod categories;
pub mod model;
mod parse;
mod schema;

#[cfg(test)]
mod categories_tests;
#[cfg(test)]
mod tests;

pub use categories::{
    CATEGORY_8000_HELP_LINK, Category8000Notice, CategoryMap, STANDARD_CATEGORIES,
    StandardCategory, build_caps, custom_category_id, standard_category, standard_category_by_id,
};
pub use model::*;
pub use parse::{
    DefinitionError, MAX_DEFINITION_BYTES, parse_definition, parse_definition_bytes,
    parse_definition_file,
};
pub use schema::{SchemaVersion, UnsupportedSchemaVersion};
