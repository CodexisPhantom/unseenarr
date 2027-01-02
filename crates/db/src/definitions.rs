//! Stored Cardigann definitions, their source errors and the definitions
//! indexers use (docs/04-database.md, issue #712).
//!
//! One row per definition id holds the active copy and the last working
//! version for rollback. A custom definition wins over a downloaded one with
//! the same id. A definition that disappears from a source keeps its stored
//! copy, is marked `removed` or `replaced`, and is reported on the indexers
//! that use it.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DbErr, EntityTrait,
    QueryFilter, QueryOrder, Set,
};

use crate::entities::{definition_errors, definitions, indexers};

/// The definition came from the user-supplied folder.
pub const CUSTOM: &str = "custom";
/// The definition came from the downloaded update archive.
pub const DOWNLOADED: &str = "downloaded";
/// The definition came from a migrated Prowlarr installation (issue #735).
pub const IMPORTED: &str = "imported";

pub const ACTIVE: &str = "active";
pub const REMOVED: &str = "removed";
pub const REPLACED: &str = "replaced";

/// One parsed definition a source supplied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Values {
    pub definition_id: String,
    pub name: String,
    pub description: String,
    pub schema_version: i32,
    pub source: String,
    pub content: String,
    pub content_hash: String,
    pub source_commit: Option<String>,
    pub replaces: Vec<String>,
}

/// One file a source failed to parse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorValue {
    pub source: String,
    pub file: String,
    pub definition_id: Option<String>,
    pub message: String,
}

/// One source's result for a sync run.
#[derive(Debug, Default, Clone)]
pub struct SourceInput {
    pub values: Vec<Values>,
    pub errors: Vec<ErrorValue>,
}

/// What one sync run changed.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Counts {
    pub added: usize,
    pub updated: usize,
    pub removed: usize,
    pub replaced: usize,
    pub unchanged: usize,
    pub errors: usize,
}

impl Counts {
    pub fn changed(&self) -> bool {
        self.added + self.updated + self.removed + self.replaced > 0
    }
}

#[derive(Debug)]
pub enum RollbackError {
    NotFound,
    NoPrevious,
    Db(DbErr),
}

impl From<DbErr> for RollbackError {
    fn from(error: DbErr) -> Self {
        Self::Db(error)
    }
}

/// Every stored definition, by id.
pub async fn list(db: &DatabaseConnection) -> Result<Vec<definitions::Model>, DbErr> {
    definitions::Entity::find()
        .order_by_asc(definitions::Column::DefinitionId)
        .all(db)
        .await
}

pub async fn find(
    db: &impl ConnectionTrait,
    id: &str,
) -> Result<Option<definitions::Model>, DbErr> {
    definitions::Entity::find_by_id(id.to_owned()).one(db).await
}

/// True when at least one downloaded definition is stored.
pub async fn has_downloaded(db: &impl ConnectionTrait) -> Result<bool, DbErr> {
    let row = db
        .query_one_raw(sea_orm::Statement::from_sql_and_values(
            db.get_database_backend(),
            "SELECT EXISTS(SELECT 1 FROM definitions WHERE source = ?) AS present",
            [DOWNLOADED.into()],
        ))
        .await?;
    Ok(row
        .and_then(|row| row.try_get::<i32>("", "present").ok())
        .is_some_and(|present| present != 0))
}

/// Every recorded source error, in insertion order.
pub async fn list_errors(db: &DatabaseConnection) -> Result<Vec<definition_errors::Model>, DbErr> {
    definition_errors::Entity::find()
        .order_by_asc(definition_errors::Column::Id)
        .all(db)
        .await
}

/// The id and name of every indexer that names a definition.
pub async fn indexers_using(
    db: &impl ConnectionTrait,
) -> Result<HashMap<String, Vec<(i32, String)>>, DbErr> {
    let rows = indexers::Entity::find()
        .filter(indexers::Column::DefinitionId.is_not_null())
        .order_by_asc(indexers::Column::Name)
        .all(db)
        .await?;
    let mut out: HashMap<String, Vec<(i32, String)>> = HashMap::new();
    for row in rows {
        if let Some(definition_id) = row.definition_id {
            out.entry(definition_id)
                .or_default()
                .push((row.id, row.name));
        }
    }
    Ok(out)
}

/// Replaces the recorded errors of one source without touching its stored
/// definitions. A failed folder read uses this so the stored definitions
/// stay and the error is reported.
pub async fn replace_errors(
    db: &DatabaseConnection,
    source: &str,
    errors: &[ErrorValue],
) -> Result<usize, DbErr> {
    let txn = crate::begin_immediate(db).await?;
    replace_errors_in(&txn, source, errors).await?;
    txn.commit().await?;
    Ok(errors.len())
}

async fn replace_errors_in(
    db: &impl ConnectionTrait,
    source: &str,
    errors: &[ErrorValue],
) -> Result<(), DbErr> {
    definition_errors::Entity::delete_many()
        .filter(definition_errors::Column::Source.eq(source))
        .exec(db)
        .await?;
    let now = crate::now();
    for error in errors {
        definition_errors::ActiveModel {
            source: Set(error.source.clone()),
            file: Set(error.file.clone()),
            definition_id: Set(error.definition_id.clone()),
            message: Set(error.message.clone()),
            created_at: Set(now.clone()),
            ..Default::default()
        }
        .insert(db)
        .await?;
    }
    Ok(())
}

fn replaces_json(replaces: &[String]) -> serde_json::Value {
    serde_json::Value::Array(
        replaces
            .iter()
            .cloned()
            .map(serde_json::Value::String)
            .collect(),
    )
}

fn replaces_from_json(value: &serde_json::Value) -> Vec<String> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// The content columns of a definition version.
#[derive(Debug, Clone)]
struct Snapshot {
    name: String,
    description: String,
    schema_version: i32,
    source: String,
    content: String,
    content_hash: String,
    source_commit: Option<String>,
    replaces: serde_json::Value,
    updated_at: String,
}

impl PartialEq for Snapshot {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
            && self.description == other.description
            && self.schema_version == other.schema_version
            && self.source == other.source
            && self.content == other.content
            && self.content_hash == other.content_hash
            && self.source_commit == other.source_commit
            && self.replaces == other.replaces
    }
}

fn snapshot_of(model: &definitions::Model) -> Snapshot {
    Snapshot {
        name: model.name.clone(),
        description: model.description.clone(),
        schema_version: model.schema_version,
        source: model.source.clone(),
        content: model.content.clone(),
        content_hash: model.content_hash.clone(),
        source_commit: model.source_commit.clone(),
        replaces: model.replaces.clone(),
        updated_at: model.updated_at.clone(),
    }
}

fn snapshot_of_values(values: &Values, updated_at: &str) -> Snapshot {
    Snapshot {
        name: values.name.clone(),
        description: values.description.clone(),
        schema_version: values.schema_version,
        source: values.source.clone(),
        content: values.content.clone(),
        content_hash: values.content_hash.clone(),
        source_commit: values.source_commit.clone(),
        replaces: replaces_json(&values.replaces),
        updated_at: updated_at.to_owned(),
    }
}

fn previous_of(model: &definitions::Model) -> Option<Snapshot> {
    Some(Snapshot {
        name: model.previous_name.clone()?,
        description: model.previous_description.clone()?,
        schema_version: model.previous_schema_version?,
        source: model.previous_source.clone()?,
        content: model.previous_content.clone()?,
        content_hash: model.previous_content_hash.clone()?,
        source_commit: model.previous_source_commit.clone(),
        replaces: model
            .previous_replaces
            .clone()
            .unwrap_or_else(|| serde_json::json!([])),
        updated_at: model.previous_updated_at.clone()?,
    })
}

fn set_previous(model: &mut definitions::Model, previous: &Snapshot) {
    model.previous_name = Some(previous.name.clone());
    model.previous_description = Some(previous.description.clone());
    model.previous_schema_version = Some(previous.schema_version);
    model.previous_source = Some(previous.source.clone());
    model.previous_content = Some(previous.content.clone());
    model.previous_content_hash = Some(previous.content_hash.clone());
    model.previous_source_commit = previous.source_commit.clone();
    model.previous_replaces = Some(previous.replaces.clone());
    model.previous_updated_at = Some(previous.updated_at.clone());
}

fn clear_previous(model: &mut definitions::Model) {
    model.previous_name = None;
    model.previous_description = None;
    model.previous_schema_version = None;
    model.previous_source = None;
    model.previous_content = None;
    model.previous_content_hash = None;
    model.previous_source_commit = None;
    model.previous_replaces = None;
    model.previous_updated_at = None;
}

fn apply_snapshot(model: &mut definitions::Model, current: &Snapshot) {
    model.name = current.name.clone();
    model.description = current.description.clone();
    model.schema_version = current.schema_version;
    model.source = current.source.clone();
    model.content = current.content.clone();
    model.content_hash = current.content_hash.clone();
    model.source_commit = current.source_commit.clone();
    model.replaces = current.replaces.clone();
    model.updated_at = current.updated_at.clone();
}

fn new_model(definition_id: &str, values: &Values, now: &str) -> definitions::Model {
    let current = snapshot_of_values(values, now);
    definitions::Model {
        definition_id: definition_id.to_owned(),
        name: current.name,
        description: current.description,
        schema_version: current.schema_version,
        source: current.source,
        content: current.content,
        content_hash: current.content_hash,
        source_commit: current.source_commit,
        replaces: current.replaces,
        updated_at: current.updated_at,
        status: ACTIVE.to_owned(),
        replaced_by: None,
        previous_name: None,
        previous_description: None,
        previous_schema_version: None,
        previous_source: None,
        previous_content: None,
        previous_content_hash: None,
        previous_source_commit: None,
        previous_replaces: None,
        previous_updated_at: None,
        rolled_back_hash: None,
    }
}

fn active_from(model: &definitions::Model) -> definitions::ActiveModel {
    definitions::ActiveModel {
        definition_id: Set(model.definition_id.clone()),
        name: Set(model.name.clone()),
        description: Set(model.description.clone()),
        schema_version: Set(model.schema_version),
        source: Set(model.source.clone()),
        content: Set(model.content.clone()),
        content_hash: Set(model.content_hash.clone()),
        source_commit: Set(model.source_commit.clone()),
        replaces: Set(model.replaces.clone()),
        updated_at: Set(model.updated_at.clone()),
        status: Set(model.status.clone()),
        replaced_by: Set(model.replaced_by.clone()),
        previous_name: Set(model.previous_name.clone()),
        previous_description: Set(model.previous_description.clone()),
        previous_schema_version: Set(model.previous_schema_version),
        previous_source: Set(model.previous_source.clone()),
        previous_content: Set(model.previous_content.clone()),
        previous_content_hash: Set(model.previous_content_hash.clone()),
        previous_source_commit: Set(model.previous_source_commit.clone()),
        previous_replaces: Set(model.previous_replaces.clone()),
        previous_updated_at: Set(model.previous_updated_at.clone()),
        rolled_back_hash: Set(model.rolled_back_hash.clone()),
    }
}

/// Applies one sync run in a single transaction. `custom` and `downloaded`
/// are `Some` only for a source that was read successfully this run. A
/// source that is not refreshed keeps its stored definitions and errors.
///
/// A valid candidate replaces the stored copy only when its content, source
/// or metadata changed; the old working copy is kept for rollback. A
/// definition that no longer appears in a refreshed source keeps its copy
/// and is marked `removed`. A definition listed in another active
/// definition's `replaces` is marked `replaced`.
pub async fn sync(
    db: &DatabaseConnection,
    custom: Option<SourceInput>,
    downloaded: Option<SourceInput>,
) -> Result<Counts, DbErr> {
    let txn = crate::begin_immediate(db).await?;
    let now = crate::now();
    let existing = definitions::Entity::find().all(&txn).await?;
    let original: HashMap<String, definitions::Model> = existing
        .iter()
        .cloned()
        .map(|model| (model.definition_id.clone(), model))
        .collect();
    let mut rows: BTreeMap<String, definitions::Model> = original
        .iter()
        .map(|(id, model)| (id.clone(), model.clone()))
        .collect();

    let custom_refreshed = custom.is_some();
    let downloaded_refreshed = downloaded.is_some();
    let custom_errors = custom.as_ref().map(|source| source.errors.clone());
    let downloaded_errors = downloaded.as_ref().map(|source| source.errors.clone());
    // A file that failed to parse still exists in its source: the old copy
    // stays active and is not reported as removed.
    let custom_failed = failed_ids(custom.as_ref());
    let downloaded_failed = failed_ids(downloaded.as_ref());
    let custom_values: BTreeMap<String, Values> = custom
        .into_iter()
        .flat_map(|source| source.values)
        .map(|values| (values.definition_id.clone(), values))
        .collect();
    let downloaded_values: BTreeMap<String, Values> = downloaded
        .into_iter()
        .flat_map(|source| source.values)
        .map(|values| (values.definition_id.clone(), values))
        .collect();

    let mut ids: BTreeSet<String> = rows.keys().cloned().collect();
    ids.extend(custom_values.keys().cloned());
    ids.extend(downloaded_values.keys().cloned());

    for id in &ids {
        let custom_value = custom_values.get(id);
        let downloaded_value = downloaded_values.get(id);
        let existing_source = rows.get(id).map(|model| model.source.clone());
        let custom_failed_here = custom_failed.contains(id);
        let downloaded_failed_here = downloaded_failed.contains(id);
        // A custom definition stays active while the custom folder is not
        // being read, and when its file failed to parse, so a remote sync
        // cannot replace it with the download.
        let custom_held =
            existing_source.as_deref() == Some(CUSTOM) && (!custom_refreshed || custom_failed_here);
        if custom_held {
            if downloaded_refreshed && let Some(model) = rows.get_mut(id) {
                if let Some(downloaded_value) = downloaded_value {
                    let shadow = snapshot_of_values(downloaded_value, &now);
                    if model.previous_source.as_deref() != Some(CUSTOM)
                        && previous_of(model).as_ref() != Some(&shadow)
                    {
                        set_previous(model, &shadow);
                    }
                } else if !downloaded_failed_here
                    && model.previous_source.as_deref() == Some(DOWNLOADED)
                {
                    clear_previous(model);
                }
            }
            continue;
        }
        // A valid custom candidate still wins; a corrupted download keeps
        // the old downloaded copy instead of marking it removed.
        let preferred: Option<&Values> = if custom_refreshed && custom_value.is_some() {
            custom_value
        } else if downloaded_refreshed && downloaded_value.is_some() {
            downloaded_value
        } else {
            None
        };

        if let Some(values) = preferred {
            let current = snapshot_of_values(values, &now);
            if let Some(model) = rows.get_mut(id) {
                if model.rolled_back_hash.is_some() {
                    if values.source == CUSTOM
                        && model.source == CUSTOM
                        && model.rolled_back_hash.as_deref() == Some(values.content_hash.as_str())
                    {
                        continue;
                    }
                    model.rolled_back_hash = None;
                }
                let previous = snapshot_of(model);
                if previous == current {
                    if model.status != ACTIVE || model.replaced_by.is_some() {
                        model.status = ACTIVE.to_owned();
                        model.replaced_by = None;
                    }
                    if values.source == CUSTOM {
                        // Keep the latest downloaded copy while the custom
                        // file shadows it, for the fallback when the custom
                        // file is removed.
                        if downloaded_refreshed {
                            if let Some(downloaded_value) = downloaded_value {
                                let shadow = snapshot_of_values(downloaded_value, &now);
                                if model.previous_source.as_deref() != Some(CUSTOM)
                                    && previous_of(model).as_ref() != Some(&shadow)
                                {
                                    set_previous(model, &shadow);
                                }
                            } else if !downloaded_failed_here
                                && model.previous_source.as_deref() == Some(DOWNLOADED)
                            {
                                clear_previous(model);
                            }
                        }
                    }
                } else {
                    // The downloaded repository dropped the old copy in this
                    // same run: keeping it as the previous version would
                    // offer a rollback to a file that is gone.
                    let old_source_gone = model.source == DOWNLOADED
                        && downloaded_refreshed
                        && !downloaded_failed_here
                        && !downloaded_values.contains_key(id);
                    if old_source_gone {
                        clear_previous(model);
                    } else {
                        set_previous(model, &previous);
                    }
                    apply_snapshot(model, &current);
                    model.status = ACTIVE.to_owned();
                    model.replaced_by = None;
                }
            } else {
                rows.insert(id.clone(), new_model(id, values, &now));
            }
        } else if let Some(model) = rows.get_mut(id) {
            if custom_refreshed && model.source == CUSTOM {
                model.rolled_back_hash = None;
            }
            // The custom file is gone and the remote source was not read:
            // fall back to the stored downloaded copy when there is one.
            if custom_refreshed
                && model.source == CUSTOM
                && !downloaded_refreshed
                && model.previous_source.as_deref() == Some(DOWNLOADED)
                && let Some(previous) = previous_of(model)
            {
                let old = snapshot_of(model);
                apply_snapshot(model, &previous);
                set_previous(model, &old);
            }
            if downloaded_refreshed
                && model.source == CUSTOM
                && model.previous_source.as_deref() == Some(DOWNLOADED)
                && !downloaded_failed_here
                && !downloaded_values.contains_key(id)
            {
                clear_previous(model);
            }
        }
    }

    // Presence in a refreshed source decides the base status.
    let mut present: BTreeSet<String> = BTreeSet::new();
    for (id, model) in &rows {
        let is_present = match model.source.as_str() {
            CUSTOM => !custom_refreshed || custom_values.contains_key(id),
            DOWNLOADED => !downloaded_refreshed || downloaded_values.contains_key(id),
            IMPORTED => true,
            _ => false,
        } || custom_failed.contains(id)
            || downloaded_failed.contains(id);
        if is_present {
            present.insert(id.clone());
        }
    }

    // A definition named in the `replaces` list of a present definition is
    // reported as replaced so indexers using it can be pointed at the new id.
    let mut replaced_by: HashMap<String, String> = HashMap::new();
    for (id, model) in &rows {
        if !present.contains(id) {
            continue;
        }
        for target in replaces_from_json(&model.replaces) {
            if target != *id {
                replaced_by.entry(target).or_insert_with(|| id.clone());
            }
        }
    }

    let mut counts = Counts::default();
    for (id, model) in &mut rows {
        let status = if let Some(by) = replaced_by.get(id) {
            model.replaced_by = Some(by.clone());
            REPLACED
        } else {
            model.replaced_by = None;
            if present.contains(id) {
                ACTIVE
            } else {
                REMOVED
            }
        };
        model.status = status.to_owned();
        let before = original.get(id);
        let Some(before) = before else {
            counts.added += 1;
            continue;
        };
        let current_same = before.content_hash == model.content_hash
            && before.source == model.source
            && before.name == model.name
            && before.description == model.description
            && before.schema_version == model.schema_version
            && before.source_commit == model.source_commit
            && before.replaces == model.replaces;
        let status_changed =
            before.status != model.status || before.replaced_by != model.replaced_by;
        let became_removed = model.status == REMOVED && before.status != REMOVED;
        let became_replaced = model.status == REPLACED && before.status != REPLACED;
        if current_same && !status_changed {
            counts.unchanged += 1;
        } else if current_same && (became_removed || became_replaced) {
            // Counted under removed or replaced below.
        } else {
            counts.updated += 1;
        }
        if became_removed {
            counts.removed += 1;
        }
        if became_replaced {
            counts.replaced += 1;
        }
    }

    for (id, model) in &rows {
        match original.get(id) {
            None => {
                active_from(model).insert(&txn).await?;
            }
            Some(before) if before == model => {}
            Some(_) => {
                active_from(model).update(&txn).await?;
            }
        }
    }

    if let Some(errors) = &custom_errors {
        replace_errors_in(&txn, CUSTOM, errors).await?;
        counts.errors += errors.len();
    }
    if let Some(errors) = &downloaded_errors {
        replace_errors_in(&txn, DOWNLOADED, errors).await?;
        counts.errors += errors.len();
    }

    txn.commit().await?;
    Ok(counts)
}

/// The definition ids of the files a source failed to parse.
fn failed_ids(source: Option<&SourceInput>) -> BTreeSet<String> {
    source
        .into_iter()
        .flat_map(|source| source.errors.iter())
        .filter_map(|error| error.definition_id.clone())
        .collect()
}

/// Swaps the active version of a definition with its previous working
/// version. The version left behind becomes the previous one, so a rollback
/// can be undone the same way. The definition becomes `active`.
pub async fn rollback(
    db: &DatabaseConnection,
    id: &str,
) -> Result<definitions::Model, RollbackError> {
    let txn = crate::begin_immediate(db).await?;
    let Some(mut model) = definitions::Entity::find_by_id(id.to_owned())
        .one(&txn)
        .await?
    else {
        return Err(RollbackError::NotFound);
    };
    let Some(previous) = previous_of(&model) else {
        return Err(RollbackError::NoPrevious);
    };
    let current = snapshot_of(&model);
    apply_snapshot(&mut model, &previous);
    set_previous(&mut model, &current);
    model.updated_at = crate::now();
    model.status = ACTIVE.to_owned();
    model.replaced_by = None;
    model.rolled_back_hash = (model.source == CUSTOM).then(|| current.content_hash.clone());
    active_from(&model).update(&txn).await?;
    txn.commit().await?;
    Ok(model)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::temp_db;

    fn values(id: &str, source: &str, content: &str) -> Values {
        Values {
            definition_id: id.to_owned(),
            name: format!("{id} name"),
            description: format!("{id} description"),
            schema_version: 11,
            source: source.to_owned(),
            content: content.to_owned(),
            content_hash: format!("hash:{content}"),
            source_commit: (source == DOWNLOADED).then(|| "c1".to_owned()),
            replaces: Vec::new(),
        }
    }

    fn input(values: Vec<Values>) -> SourceInput {
        SourceInput {
            values,
            errors: Vec::new(),
        }
    }

    fn failed(source: &str, id: &str) -> ErrorValue {
        ErrorValue {
            source: source.to_owned(),
            file: format!("{id}.yml"),
            definition_id: Some(id.to_owned()),
            message: "bad yaml".to_owned(),
        }
    }

    #[tokio::test]
    async fn sync_adds_and_updates_while_keeping_the_previous_version() {
        let (db, _dir) = temp_db().await;
        let first = sync(&db, None, Some(input(vec![values("a", DOWNLOADED, "v1")])))
            .await
            .unwrap();
        assert_eq!(first.added, 1);
        assert_eq!(first.updated, 0);
        assert!(first.changed());

        let second = sync(&db, None, Some(input(vec![values("a", DOWNLOADED, "v1")])))
            .await
            .unwrap();
        assert!(!second.changed());
        assert_eq!(second.unchanged, 1);

        let third = sync(&db, None, Some(input(vec![values("a", DOWNLOADED, "v2")])))
            .await
            .unwrap();
        assert_eq!(third.updated, 1);
        let row = find(&db, "a").await.unwrap().unwrap();
        assert_eq!(row.content, "v2");
        assert_eq!(row.previous_content.as_deref(), Some("v1"));

        let rolled = rollback(&db, "a").await.unwrap();
        assert_eq!(rolled.content, "v1");
        assert_eq!(rolled.previous_content.as_deref(), Some("v2"));
        let again = rollback(&db, "a").await.unwrap();
        assert_eq!(again.content, "v2");
    }

    #[tokio::test]
    async fn rollback_without_a_previous_version_is_refused() {
        let (db, _dir) = temp_db().await;
        sync(&db, None, Some(input(vec![values("a", DOWNLOADED, "v1")])))
            .await
            .unwrap();
        assert!(matches!(
            rollback(&db, "a").await,
            Err(RollbackError::NoPrevious)
        ));
        assert!(matches!(
            rollback(&db, "missing").await,
            Err(RollbackError::NotFound)
        ));
    }

    #[tokio::test]
    async fn a_custom_definition_wins_and_a_downloaded_copy_returns_when_it_is_removed() {
        let (db, _dir) = temp_db().await;
        sync(
            &db,
            None,
            Some(input(vec![values("a", DOWNLOADED, "downloaded")])),
        )
        .await
        .unwrap();
        sync(
            &db,
            Some(input(vec![values("a", CUSTOM, "custom")])),
            Some(input(vec![values("a", DOWNLOADED, "downloaded")])),
        )
        .await
        .unwrap();
        let row = find(&db, "a").await.unwrap().unwrap();
        assert_eq!(row.source, CUSTOM);
        assert_eq!(row.content, "custom");
        assert_eq!(row.previous_source.as_deref(), Some(DOWNLOADED));

        // The custom file is gone and the remote source was not read: the
        // stored downloaded copy becomes active again.
        sync(&db, Some(input(Vec::new())), None).await.unwrap();
        let row = find(&db, "a").await.unwrap().unwrap();
        assert_eq!(row.source, DOWNLOADED);
        assert_eq!(row.content, "downloaded");
        assert_eq!(row.previous_source.as_deref(), Some(CUSTOM));
        assert_eq!(row.status, ACTIVE);
    }

    #[tokio::test]
    async fn a_parse_failure_keeps_the_old_definition_active() {
        let (db, _dir) = temp_db().await;
        sync(&db, None, Some(input(vec![values("a", DOWNLOADED, "v1")])))
            .await
            .unwrap();
        let counts = sync(
            &db,
            None,
            Some(SourceInput {
                values: Vec::new(),
                errors: vec![failed(DOWNLOADED, "a")],
            }),
        )
        .await
        .unwrap();
        assert_eq!(counts.removed, 0);
        let row = find(&db, "a").await.unwrap().unwrap();
        assert_eq!(row.status, ACTIVE);
        assert_eq!(row.content, "v1");
        let errors = list_errors(&db).await.unwrap();
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].definition_id.as_deref(), Some("a"));
    }

    #[tokio::test]
    async fn a_removed_definition_keeps_its_copy_and_is_marked_removed() {
        let (db, _dir) = temp_db().await;
        sync(
            &db,
            None,
            Some(input(vec![
                values("a", DOWNLOADED, "a1"),
                values("b", DOWNLOADED, "b1"),
            ])),
        )
        .await
        .unwrap();
        let counts = sync(&db, None, Some(input(vec![values("b", DOWNLOADED, "b1")])))
            .await
            .unwrap();
        assert_eq!(counts.removed, 1);
        let row = find(&db, "a").await.unwrap().unwrap();
        assert_eq!(row.status, REMOVED);
        assert_eq!(row.content, "a1");
    }

    #[tokio::test]
    async fn a_replaced_definition_names_the_replacement() {
        let (db, _dir) = temp_db().await;
        sync(
            &db,
            None,
            Some(input(vec![values("old", DOWNLOADED, "old")])),
        )
        .await
        .unwrap();
        let mut new = values("new", DOWNLOADED, "new");
        new.replaces = vec!["old".to_owned()];
        let counts = sync(&db, None, Some(input(vec![new]))).await.unwrap();
        assert_eq!(counts.replaced, 1);
        let row = find(&db, "old").await.unwrap().unwrap();
        assert_eq!(row.status, REPLACED);
        assert_eq!(row.replaced_by.as_deref(), Some("new"));
        assert_eq!(row.content, "old");
    }

    #[tokio::test]
    async fn an_unread_custom_source_leaves_custom_definitions_active() {
        let (db, _dir) = temp_db().await;
        sync(&db, Some(input(vec![values("a", CUSTOM, "custom")])), None)
            .await
            .unwrap();
        // Remote enabled later, custom folder unreadable (None).
        sync(
            &db,
            None,
            Some(input(vec![values("a", DOWNLOADED, "downloaded")])),
        )
        .await
        .unwrap();
        let row = find(&db, "a").await.unwrap().unwrap();
        assert_eq!(row.source, CUSTOM);
        assert_eq!(row.content, "custom");
        assert_eq!(row.previous_source.as_deref(), Some(DOWNLOADED));
    }

    #[tokio::test]
    async fn an_unchanged_sync_keeps_the_older_previous_version() {
        let (db, _dir) = temp_db().await;
        sync(&db, None, Some(input(vec![values("a", DOWNLOADED, "v1")])))
            .await
            .unwrap();
        sync(&db, None, Some(input(vec![values("a", DOWNLOADED, "v2")])))
            .await
            .unwrap();
        let before = find(&db, "a").await.unwrap().unwrap();
        assert_eq!(before.previous_content.as_deref(), Some("v1"));
        let previous_updated = before.previous_updated_at.clone();

        let again = sync(&db, None, Some(input(vec![values("a", DOWNLOADED, "v2")])))
            .await
            .unwrap();
        assert_eq!(again.unchanged, 1);
        assert_eq!(again.updated, 0);

        let after = find(&db, "a").await.unwrap().unwrap();
        assert_eq!(after.previous_content.as_deref(), Some("v1"));
        assert_eq!(after.previous_updated_at, previous_updated);
    }

    #[tokio::test]
    async fn a_remote_sync_keeps_a_custom_previous_version() {
        let (db, _dir) = temp_db().await;
        sync(
            &db,
            Some(input(vec![values("a", CUSTOM, "custom v1")])),
            None,
        )
        .await
        .unwrap();
        sync(
            &db,
            Some(input(vec![values("a", CUSTOM, "custom v2")])),
            None,
        )
        .await
        .unwrap();
        let row = find(&db, "a").await.unwrap().unwrap();
        assert_eq!(row.previous_source.as_deref(), Some(CUSTOM));
        assert_eq!(row.previous_content.as_deref(), Some("custom v1"));

        sync(
            &db,
            None,
            Some(input(vec![values("a", DOWNLOADED, "downloaded")])),
        )
        .await
        .unwrap();
        let row = find(&db, "a").await.unwrap().unwrap();
        assert_eq!(row.source, CUSTOM);
        assert_eq!(row.content, "custom v2");
        assert_eq!(row.previous_source.as_deref(), Some(CUSTOM));
        assert_eq!(row.previous_content.as_deref(), Some("custom v1"));
    }

    #[tokio::test]
    async fn a_custom_rollback_is_not_reapplied_until_the_file_changes() {
        let (db, _dir) = temp_db().await;
        sync(&db, Some(input(vec![values("a", CUSTOM, "v1")])), None)
            .await
            .unwrap();
        sync(&db, Some(input(vec![values("a", CUSTOM, "v2")])), None)
            .await
            .unwrap();
        rollback(&db, "a").await.unwrap();
        let row = find(&db, "a").await.unwrap().unwrap();
        assert_eq!(row.content, "v1");
        assert_eq!(row.rolled_back_hash.as_deref(), Some("hash:v2"));

        let counts = sync(&db, Some(input(vec![values("a", CUSTOM, "v2")])), None)
            .await
            .unwrap();
        assert_eq!(counts.unchanged, 1);
        let row = find(&db, "a").await.unwrap().unwrap();
        assert_eq!(row.content, "v1");

        sync(&db, Some(input(vec![values("a", CUSTOM, "v3")])), None)
            .await
            .unwrap();
        let row = find(&db, "a").await.unwrap().unwrap();
        assert_eq!(row.content, "v3");
        assert_eq!(row.previous_content.as_deref(), Some("v1"));
        assert_eq!(row.rolled_back_hash, None);
    }

    #[tokio::test]
    async fn removed_and_replaced_definitions_are_not_counted_as_updated() {
        let (db, _dir) = temp_db().await;
        sync(
            &db,
            None,
            Some(input(vec![
                values("gone", DOWNLOADED, "gone"),
                values("old", DOWNLOADED, "old"),
                values("kept", DOWNLOADED, "kept"),
            ])),
        )
        .await
        .unwrap();
        let mut new = values("new", DOWNLOADED, "new");
        new.replaces = vec!["old".to_owned()];
        let counts = sync(
            &db,
            None,
            Some(input(vec![values("kept", DOWNLOADED, "kept"), new])),
        )
        .await
        .unwrap();
        assert_eq!(counts.added, 1);
        assert_eq!(counts.removed, 1);
        assert_eq!(counts.replaced, 1);
        assert_eq!(counts.updated, 0);
    }

    #[tokio::test]
    async fn indexers_using_groups_by_definition_id() {
        let (db, _dir) = temp_db().await;
        let indexer = crate::indexers::create(
            &db,
            crate::indexers::Values {
                name: "Tracker".to_owned(),
                kind: "cardigann".to_owned(),
                url: "https://tracker.test/".to_owned(),
                api_key: String::new(),
                categories: serde_json::json!([2000]),
                tv_categories: serde_json::json!([]),
                priority: 25,
                proxy_id: None,
                enabled: true,
                enable_rss: true,
                enable_automatic_search: true,
                enable_interactive_search: true,
                enable_cross_seed: false,
                minimum_delay_seconds: 0,
                query_limit: 0,
                query_limit_period: "day".to_owned(),
                grab_limit: 0,
                grab_limit_period: "day".to_owned(),
                request_timeout_seconds: crate::indexers::DEFAULT_REQUEST_TIMEOUT_SECONDS,
                minimum_seeders: None,
                seed_ratio: None,
                seed_time_minutes: None,
                season_pack_seed_time_minutes: None,
                seed_rule: "both".into(),
                prefer_magnet: true,
                definition_id: None,
                settings: serde_json::json!({}),
                tags: Vec::new(),
            },
        )
        .await
        .unwrap();
        let mut active: indexers::ActiveModel = indexer.model.into();
        active.definition_id = Set(Some("a".to_owned()));
        active.update(&db).await.unwrap();
        let map = indexers_using(&db).await.unwrap();
        assert_eq!(
            map.get("a"),
            Some(&vec![(
                indexer_id(&db, "Tracker").await,
                "Tracker".to_owned()
            )])
        );
    }

    async fn indexer_id(db: &DatabaseConnection, name: &str) -> i32 {
        let rows = crate::indexers::list(db).await.unwrap();
        rows.into_iter()
            .find(|row| row.model.name == name)
            .unwrap()
            .model
            .id
    }
}
