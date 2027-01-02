//! Parse Cardigann definitions, render their templates, evaluate their filters
//! and build their category mapping and capabilities
//! (issues #705, #706, #707, #709).
//!
//! The crate models the Prowlarr definition schema versions 11 and 12 as
//! typed data. Parsing keeps `search.fields` in file order, rejects unknown
//! fields and values, and reports errors with the file, YAML path and reason.
//! The template engine renders the Go-style template subset definitions use,
//! under fixed source, output, loop and nesting limits.
//! Filter evaluation runs value filters and row filters with the limits from
//! ADR 0016. The selector layer compiles and matches HTML and XML CSS selectors
//! and JSON paths, and the response reader turns HTML, JSON and XML pages into
//! rows and fields under the same limits (issue #708). The source reader reads
//! the repository archive and a user-supplied folder under the same limits
//! (issue #712).

/// Request headers a definition may not set.
pub(crate) const FORBIDDEN_HEADERS: &[&str] = &[
    "host",
    "cookie",
    "authorization",
    "proxy-authorization",
    "content-length",
    "transfer-encoding",
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-connection",
    "te",
    "trailer",
    "upgrade",
];

pub mod categories;
mod filters;
pub mod fixture;
pub mod indexer;
pub mod model;
mod parse;
pub mod response;
mod schema;
pub mod selector;
pub mod source;
pub mod support;
pub mod template;

#[cfg(test)]
mod categories_tests;
#[cfg(test)]
mod indexer_tests;
#[cfg(test)]
mod response_tests;
#[cfg(test)]
mod selector_tests;
#[cfg(test)]
mod template_tests;
#[cfg(test)]
mod tests;

pub use categories::{
    CATEGORY_8000_HELP_LINK, Category8000Notice, CategoryMap, STANDARD_CATEGORIES,
    StandardCategory, build_caps, custom_category_id, standard_category, standard_category_by_id,
};
pub use indexer::{DefinitionIndexer, HostAllowlist};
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
pub use fixture::{
    DEFINITION_YAML, ExpectedError, ExpectedSkippedRow, FIXTURE_JSON, FixtureContext,
    FixtureExpected, FixtureRequest, FixtureResponse, FixtureSpec, LoadedFixture, check_fixtures,
    fixture_dirs, write_expected,
};
pub use response::{
    DEFAULT_PARSE_TIMEOUT, MAX_DOCUMENT_DEPTH, MAX_DOCUMENT_NODES, MAX_FIELDS_PER_ROW, MAX_ROWS,
    PageFormat, ParsedRow, ReadResponse, ResponseError, ResponseReader, SkippedRow,
};
pub use selector::{SelectorError, css_compiles, json_compiles, xml_css_compiles};
pub use source::{
    Candidate, FileError, MAX_ARCHIVE_BYTES, MAX_ARCHIVE_ENTRIES, MAX_ARCHIVE_ENTRY_BYTES,
    MAX_ARCHIVE_UNPACKED_BYTES, MAX_FOLDER_DEPTH, MAX_FOLDER_FILES, MAX_STORED_BYTES, Parsed,
    parse_archive, parse_folder,
};
pub use support::{
    DefinitionSupport, SupportBaseline, SupportRegression, SupportReport, SupportSummary,
    UnsupportedFeature, check_definition, support_report_archive, support_report_folder,
    support_report_from_parsed,
};
pub use template::{
    DownloadUri, Escape, MAX_TEMPLATE_BYTES, MAX_TEMPLATE_NESTING, MAX_TEMPLATE_OUTPUT_BYTES,
    MAX_TEMPLATE_RANGE_ITERATIONS, MAX_TEMPLATE_REGEX_BYTES, MAX_TEMPLATE_STEPS, Template,
    TemplateContext, TemplateError, Today, Value, url_encode,
};
