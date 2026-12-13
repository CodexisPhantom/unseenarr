//! The committed `openapi.json` must match the generated document (#378).
//!
//! `just gen` rewrites the file. Tests compare the parsed values with
//! object keys sorted, not the bytes. utoipa stores operation extensions
//! in a `HashMap`, so the key order inside an extension object such as
//! `x-permission` next to `x-owner-only` changes between runs. A byte
//! comparison would flake on that flip alone. A content change still
//! fails here, and CI also runs `just gen` and diffs the generated
//! TypeScript client.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::Value;

fn sorted(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let ordered: BTreeMap<String, Value> = map.into_iter().collect();
            Value::Object(
                ordered
                    .into_iter()
                    .map(|(key, item)| (key, sorted(item)))
                    .collect(),
            )
        }
        Value::Array(items) => Value::Array(items.into_iter().map(sorted).collect()),
        other => other,
    }
}

#[test]
fn committed_openapi_matches_generated_document() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../openapi.json");
    let committed_text =
        std::fs::read_to_string(&path).expect("openapi.json is committed at the repository root");
    let committed: Value =
        serde_json::from_str(&committed_text).expect("committed openapi.json parses as JSON");
    let generated =
        serde_json::to_value(api::openapi()).expect("generated OpenAPI document serializes");
    assert_eq!(
        sorted(generated),
        sorted(committed),
        "openapi.json is stale. Run `just gen` and commit the result"
    );
}
