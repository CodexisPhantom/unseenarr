//! Contract test: the Prowlarr v1 DTOs serialise to the pinned upstream
//! OpenAPI document (docs/12-testing.md, "Compat contract tests", step 2).
//!
//! As for Radarr and Sonarr, every property of a schema must be present and
//! keys outside the schema are errors. A `null` is accepted where the schema
//! allows it and for the two objects Prowlarr itself leaves out.

use std::path::PathBuf;

use arr_compat::prowlarr::PROWLARR_VERSION;
use arr_compat::prowlarr::dto::*;
use serde::Serialize;
use serde_json::{Value, json};

const NULL_OBJECTS: [&str; 2] = ["IndexerResource.message", "IndexerResource.status"];

fn pinned_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/prowlarr")
        .join(format!("openapi-{PROWLARR_VERSION}.json"))
}

fn pinned() -> Value {
    let text = std::fs::read_to_string(pinned_path()).expect("the pinned OpenAPI document");
    serde_json::from_str(&text).expect("valid JSON")
}

struct Checker {
    document: Value,
}

impl Checker {
    fn new() -> Self {
        Self { document: pinned() }
    }

    fn schema(&self, name: &str) -> &Value {
        &self.document["components"]["schemas"][name]
    }

    fn problems(&self, name: &str, value: &impl Serialize) -> Vec<String> {
        let value = serde_json::to_value(value).expect("serialisable");
        let mut found = Vec::new();
        assert!(
            !self.schema(name).is_null(),
            "the pinned document has no schema {name}"
        );
        self.check(self.schema(name), &value, name, name, &mut found);
        found
    }

    fn check(
        &self,
        schema: &Value,
        value: &Value,
        owner: &str,
        path: &str,
        found: &mut Vec<String>,
    ) {
        if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
            let name = reference.rsplit('/').next().expect("a name");
            return self.check(self.schema(name), value, name, path, found);
        }
        if value.is_null() {
            if schema["nullable"] != true && !NULL_OBJECTS.contains(&path) {
                // Null objects are keyed by the property path the checker
                // reaches, so match the owner.property form too.
                let property = path.rsplit_once('.').map(|(_, key)| key).unwrap_or(path);
                if !NULL_OBJECTS.contains(&format!("{owner}.{property}").as_str()) {
                    found.push(format!("{path}: null where the schema is not nullable"));
                }
            }
            return;
        }
        if let Some(allowed) = schema.get("enum").and_then(Value::as_array) {
            if !allowed.contains(value) {
                found.push(format!("{path}: {value} is not one of {allowed:?}"));
            }
            return;
        }
        let kind = schema.get("type").and_then(Value::as_str);
        let format = schema.get("format").and_then(Value::as_str);
        let fits = match kind {
            None => true,
            Some("string") => value.is_string(),
            Some("boolean") => value.is_boolean(),
            Some("number") => value.is_number(),
            Some("integer") => match format {
                Some("int32") => value
                    .as_i64()
                    .is_some_and(|number| i32::try_from(number).is_ok()),
                _ => value.is_i64() || value.is_u64(),
            },
            Some("array") => value.is_array(),
            Some("object") => value.is_object(),
            Some(other) => panic!("{path}: unexpected schema type {other}"),
        };
        if !fits {
            found.push(format!(
                "{path}: {value} is not of type {kind:?} {format:?}"
            ));
            return;
        }
        match (kind, format, value) {
            (Some("string"), Some("date-time"), Value::String(text))
                if chrono::DateTime::parse_from_rfc3339(text).is_err() =>
            {
                found.push(format!("{path}: {text:?} is not an RFC 3339 date-time"));
            }
            (Some("array"), _, Value::Array(items)) => {
                for (index, item) in items.iter().enumerate() {
                    self.check(
                        &schema["items"],
                        item,
                        owner,
                        &format!("{path}[{index}]"),
                        found,
                    );
                }
            }
            (Some("object"), _, Value::Object(map)) => {
                let properties = schema["properties"]
                    .as_object()
                    .cloned()
                    .unwrap_or_default();
                for (key, sub) in &properties {
                    match map.get(key) {
                        None => found.push(format!("{path}.{key}: missing")),
                        Some(inner) => {
                            self.check(sub, inner, owner, &format!("{path}.{key}"), found)
                        }
                    }
                }
                if schema["additionalProperties"] == false {
                    for key in map.keys().filter(|key| !properties.contains_key(*key)) {
                        found.push(format!("{path}.{key}: not in the schema"));
                    }
                }
            }
            _ => {}
        }
    }
}

fn assert_valid(name: &str, value: &impl Serialize) {
    let problems = Checker::new().problems(name, value);
    assert!(problems.is_empty(), "{name}: {problems:#?}");
}

#[test]
fn the_pinned_document_is_the_pinned_version() {
    let name = pinned_path();
    let name = name.file_name().unwrap().to_string_lossy();
    assert_eq!(name, format!("openapi-{PROWLARR_VERSION}.json"));
    assert_eq!(pinned()["info"]["title"], "Prowlarr");
}

#[test]
fn system_and_status_resources_match_the_schema() {
    assert_valid("SystemResource", &SystemResource::default());
    assert_valid(
        "SystemResource",
        &SystemResource {
            app_name: "Prowlarr".to_owned(),
            database_version: "3.45.3".to_owned(),
            ..SystemResource::default()
        },
    );
    assert_valid("IndexerStatusResource", &IndexerStatusResource::default());
    assert_valid(
        "IndexerStatusResource",
        &IndexerStatusResource {
            id: 1,
            indexer_id: 7,
            disabled_till: Some("2026-12-01T00:00:00.000Z".to_owned()),
            ..IndexerStatusResource::default()
        },
    );
}

#[test]
fn indexer_resources_match_the_schema() {
    assert_valid("IndexerResource", &IndexerResource::default());
    let field = Field {
        order: 0,
        name: "apiKey".to_owned(),
        label: "API Key".to_owned(),
        value: Some(json!("********")),
        kind: "textbox".to_owned(),
        privacy: "apiKey".to_owned(),
        ..Field::default()
    };
    assert_valid("Field", &field);
    assert_valid(
        "IndexerCapabilityResource",
        &IndexerCapabilityResource::default(),
    );
    let category = IndexerCategory {
        id: 2000,
        name: "Movies".to_owned(),
        sub_categories: Some(vec![IndexerCategory {
            id: 2040,
            name: "Movies/HD".to_owned(),
            ..IndexerCategory::default()
        }]),
        ..IndexerCategory::default()
    };
    assert_valid("IndexerCategory", &category);
    let indexer = IndexerResource {
        id: 7,
        name: "Tracker".to_owned(),
        fields: vec![field],
        implementation: "Torznab".to_owned(),
        implementation_name: "Torznab".to_owned(),
        config_contract: "TorznabSettings".to_owned(),
        info_link: "https://wiki.servarr.com/prowlarr/supported-indexers#torznab".to_owned(),
        tags: vec![1],
        indexer_urls: vec!["https://tracker.example/api".to_owned()],
        definition_name: "torznab".to_owned(),
        enable: true,
        supports_rss: true,
        supports_search: true,
        protocol: "torrent".to_owned(),
        privacy: "private".to_owned(),
        capabilities: IndexerCapabilityResource {
            categories: vec![category],
            ..IndexerCapabilityResource::default()
        },
        added: "2026-12-01T00:00:00.000Z".to_owned(),
        sort_name: "tracker".to_owned(),
        ..IndexerResource::default()
    };
    assert_valid("IndexerResource", &indexer);
}

#[test]
fn release_resources_match_the_schema() {
    assert_valid("ReleaseResource", &ReleaseResource::default());
    let release = ReleaseResource {
        guid: "abc".to_owned(),
        size: 8_589_934_592,
        files: Some(2),
        grabs: Some(7),
        indexer_id: 7,
        indexer: "Tracker".to_owned(),
        title: "The.Matrix.1999.1080p".to_owned(),
        sort_title: "the matrix 1999 1080p".to_owned(),
        imdb_id: 133_093,
        publish_date: "2026-11-22T18:30:00.000Z".to_owned(),
        download_url: Some("http://unseenarr.test/prowlarr/7/download?link=x".to_owned()),
        info_url: Some("http://unseenarr.test/prowlarr/7/download?link=x".to_owned()),
        indexer_flags: vec!["G_Freeleech".to_owned()],
        categories: vec![IndexerCategory {
            id: 2040,
            name: "Movies/HD".to_owned(),
            ..IndexerCategory::default()
        }],
        info_hash: Some("aaaabbbbccccddddeeeeffff0000111122223333".to_owned()),
        seeders: Some(42),
        leechers: Some(3),
        protocol: "torrent".to_owned(),
        file_name: "The.Matrix.1999.1080p.torrent".to_owned(),
        ..ReleaseResource::default()
    };
    assert_valid("ReleaseResource", &release);
}
