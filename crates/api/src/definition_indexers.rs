//! Settings validation and secret handling for Cardigann definition indexers
//! (issue #713, docs/04-database.md, docs/08-integrations.md).

use std::collections::{BTreeMap, HashMap, HashSet};

use db::entities::definitions as definition_rows;
use db::secret::{Secret, SecretKey, decrypt, encrypt, is_ciphertext};
use definitions::{Definition, SchemaVersion};
use sea_orm::ConnectionTrait;
use serde_json::Value;

use crate::error::Problem;

fn internal(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "definition indexer");
    Problem::internal()
}

/// Parses a stored definition row into the typed model.
pub(crate) fn parse_definition_row(row: &definition_rows::Model) -> Result<Definition, String> {
    let schema = u32::try_from(row.schema_version)
        .ok()
        .and_then(|number| SchemaVersion::from_number(number).ok())
        .ok_or_else(|| {
            format!(
                "definition `{}` has unsupported schema version {}",
                row.definition_id, row.schema_version
            )
        })?;
    definitions::parse_definition(&row.definition_id, schema, &row.content).map_err(|error| {
        format!(
            "definition `{}` could not be parsed: {error}",
            row.definition_id
        )
    })
}

/// The stored definition, or none when the id is unknown.
pub(crate) async fn find_definition(
    db: &impl ConnectionTrait,
    definition_id: &str,
) -> Result<Option<Definition>, Problem> {
    let row = db::definitions::find(db, definition_id)
        .await
        .map_err(internal)?;
    match row {
        Some(row) => parse_definition_row(&row)
            .map(Some)
            .map_err(|message| Problem::validation("definitionId", &message)),
        None => Ok(None),
    }
}

/// The stored definition; an unknown id fails with 422 on `definitionId`.
pub(crate) async fn require_definition(
    db: &impl ConnectionTrait,
    definition_id: &str,
) -> Result<Definition, Problem> {
    find_definition(db, definition_id)
        .await?
        .ok_or_else(|| Problem::validation("definitionId", "must be an existing definition"))
}

/// Replaces a legacy base URL with the definition's current first link.
pub(crate) fn resolve_base_url(definition: &Definition, url: &str) -> Result<String, String> {
    let trimmed = url.trim();
    let legacy = definition
        .legacy_links
        .iter()
        .any(|link| link.trim().trim_end_matches('/') == trimmed.trim_end_matches('/'));
    if trimmed.is_empty() || legacy {
        definition
            .links
            .first()
            .map(|link| link.trim().to_owned())
            .ok_or_else(|| "the definition has no base URL".to_owned())
    } else {
        Ok(trimmed.to_owned())
    }
}

fn setting_field(field: &str) -> String {
    format!("settings.{field}")
}

fn unreadable_secret(field: &str) -> Problem {
    let mut problem = Problem::conflict(
        "indexer_settings_unreadable",
        "A stored setting secret cannot be read; enter it again",
    );
    problem.detail = Some(format!(
        "The secret setting `{field}` must be entered again"
    ));
    problem
}

fn validate_input_names(
    definition: &Definition,
    input: &HashMap<String, String>,
) -> Result<(), Problem> {
    let mut names: Vec<&String> = input.keys().collect();
    names.sort();
    for name in names {
        let Some(field) = definition.settings.iter().find(|field| field.name == *name) else {
            return Err(Problem::validation(
                &setting_field(name),
                "is not a setting of this definition",
            ));
        };
        if !field.is_input() {
            return Err(Problem::validation(
                &setting_field(name),
                "is not a setting you can set",
            ));
        }
    }
    Ok(())
}

/// Validates the incoming settings against the definition, keeps stored
/// secrets that were not supplied again and encrypts new secret values.
/// Only user-supplied keys are stored; defaults stay in the definition.
pub(crate) fn validate_and_store_settings(
    definition: &Definition,
    input: &HashMap<String, String>,
    existing: &Value,
    key: &SecretKey,
) -> Result<Value, Problem> {
    validate_input_names(definition, input)?;
    let existing_map = existing.as_object();
    let mut stored = BTreeMap::new();
    for field in &definition.settings {
        if !field.is_input() {
            continue;
        }
        let path = setting_field(&field.name);
        if field.is_secret() {
            let supplied = input.get(&field.name).map(String::as_str).unwrap_or("");
            if !supplied.trim().is_empty() {
                field
                    .validate_value(supplied)
                    .map_err(|message| Problem::validation(&path, &message))?;
                stored.insert(field.name.clone(), encrypt(key, &Secret::new(supplied)));
            } else if let Some(existing_secret) = existing_map
                .and_then(|map| map.get(&field.name))
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty() && is_ciphertext(value))
            {
                stored.insert(field.name.clone(), existing_secret.to_owned());
            } else if field.is_required() {
                return Err(Problem::validation(&path, "is required"));
            }
        } else if let Some(supplied) = input.get(&field.name) {
            if supplied.trim().is_empty() {
                if field.is_required() {
                    return Err(Problem::validation(&path, "is required"));
                }
            } else {
                field
                    .validate_value(supplied)
                    .map_err(|message| Problem::validation(&path, &message))?;
                stored.insert(field.name.clone(), supplied.clone());
            }
        } else if field.is_required() {
            return Err(Problem::validation(&path, "is required"));
        }
    }
    Ok(Value::Object(
        stored
            .into_iter()
            .map(|(name, value)| (name, Value::String(value)))
            .collect(),
    ))
}

/// Decrypts the stored settings for the engine and the test route. Unknown
/// stored keys are ignored. Errors name the field, never the value.
pub(crate) fn decrypt_settings(
    definition: &Definition,
    stored: &Value,
    key: &SecretKey,
) -> Result<HashMap<String, String>, String> {
    let map = stored
        .as_object()
        .ok_or_else(|| "the stored settings are not a JSON object".to_owned())?;
    let mut settings = HashMap::new();
    for field in &definition.settings {
        if !field.is_input() {
            continue;
        }
        let Some(value) = map.get(&field.name).and_then(Value::as_str) else {
            continue;
        };
        if value.is_empty() {
            continue;
        }
        if field.is_secret() {
            let plain = decrypt(key, value).map_err(|_| {
                format!(
                    "the stored secret for setting `{}` cannot be read",
                    field.name
                )
            })?;
            settings.insert(field.name.clone(), plain.expose().to_owned());
        } else {
            settings.insert(field.name.clone(), value.to_owned());
        }
    }
    Ok(settings)
}

/// Checks stored settings against the definition, including secrets, before
/// an indexer test. A missing required value answers 422 naming the field.
pub(crate) fn validate_stored_settings(
    definition: &Definition,
    stored: &Value,
    key: &SecretKey,
) -> Result<(), Problem> {
    let plain = {
        let map = stored
            .as_object()
            .ok_or_else(|| Problem::validation("settings", "must be a JSON object"))?;
        let mut plain = HashMap::new();
        for field in &definition.settings {
            if !field.is_input() {
                continue;
            }
            let Some(value) = map.get(&field.name).and_then(Value::as_str) else {
                continue;
            };
            if value.is_empty() {
                continue;
            }
            if field.is_secret() {
                let secret = decrypt(key, value).map_err(|_| unreadable_secret(&field.name))?;
                plain.insert(field.name.clone(), secret.expose().to_owned());
            } else {
                plain.insert(field.name.clone(), value.to_owned());
            }
        }
        plain
    };
    for field in &definition.settings {
        if !field.is_input() {
            continue;
        }
        let path = setting_field(&field.name);
        match plain.get(&field.name) {
            Some(value) if !value.trim().is_empty() => {
                field
                    .validate_value(value)
                    .map_err(|message| Problem::validation(&path, &message))?;
            }
            _ if field.is_required() => {
                return Err(Problem::validation(&path, "is required"));
            }
            _ => {}
        }
    }
    Ok(())
}

/// The settings safe to return in a response: every non-secret input value.
pub(crate) fn public_settings(definition: &Definition, stored: &Value) -> BTreeMap<String, String> {
    let Some(map) = stored.as_object() else {
        return BTreeMap::new();
    };
    let mut settings = BTreeMap::new();
    for field in &definition.settings {
        if !field.is_input() || field.is_secret() {
            continue;
        }
        if let Some(value) = map.get(&field.name).and_then(Value::as_str)
            && !value.is_empty()
        {
            settings.insert(field.name.clone(), value.to_owned());
        }
    }
    settings
}

/// True when a stored key that is not in the public settings changed. Secret
/// values never appear in a response, so the audit log records only that a
/// secret changed.
pub(crate) fn secret_settings_changed(
    before: &Value,
    after: &Value,
    public_before: Option<&BTreeMap<String, String>>,
    public_after: Option<&BTreeMap<String, String>>,
) -> bool {
    let before_public: HashSet<&str> = public_before
        .map(|map| map.keys().map(String::as_str).collect())
        .unwrap_or_default();
    let after_public: HashSet<&str> = public_after
        .map(|map| map.keys().map(String::as_str).collect())
        .unwrap_or_default();
    let before_map = before.as_object();
    let after_map = after.as_object();
    let mut keys: HashSet<&str> = HashSet::new();
    if let Some(map) = before_map {
        keys.extend(map.keys().map(String::as_str));
    }
    if let Some(map) = after_map {
        keys.extend(map.keys().map(String::as_str));
    }
    keys.into_iter().any(|key| {
        let before_secret = !before_public.contains(key);
        let after_secret = !after_public.contains(key);
        (before_secret || after_secret)
            && before_map.and_then(|map| map.get(key)) != after_map.and_then(|map| map.get(key))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn public(keys: &[&str]) -> BTreeMap<String, String> {
        keys.iter()
            .map(|key| ((*key).to_owned(), "public".to_owned()))
            .collect()
    }

    #[test]
    fn secret_settings_changed_checks_each_side_for_public_or_secret() {
        let before = json!({"name": "old", "password": "v1:a:b", "token": "same"});
        let after = json!({"name": "new", "password": "v1:c:d", "token": "same"});
        assert!(secret_settings_changed(
            &before,
            &after,
            Some(&public(&["name"])),
            Some(&public(&["name"]))
        ));
        assert!(!secret_settings_changed(
            &before,
            &after,
            Some(&public(&["name", "password"])),
            Some(&public(&["name", "password"]))
        ));
        let after_changed = json!({"name": "old", "password": "v1:e:f", "token": "same"});
        assert!(secret_settings_changed(
            &before,
            &after_changed,
            Some(&public(&["name", "password"])),
            Some(&public(&["name"]))
        ));
        let before_changed = json!({"name": "old", "password": "v1:a:b", "token": "other"});
        assert!(secret_settings_changed(
            &before_changed,
            &before,
            Some(&public(&["name"])),
            Some(&public(&["name", "token"]))
        ));
        assert!(!secret_settings_changed(
            &before,
            &json!({"name": "new", "password": "v1:a:b", "token": "same"}),
            Some(&public(&["name", "password", "token"])),
            Some(&public(&["name", "password", "token"]))
        ));
    }
}
