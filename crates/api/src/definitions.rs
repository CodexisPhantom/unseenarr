//! Indexer definitions: the stored files, the update task and rollback
//! (docs/04-database.md, docs/08-integrations.md, issue #712).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use axum::Json;
use axum::extract::{Path as AxumPath, State};
use axum::http::StatusCode;
use db::definitions::{self as store, Counts, ErrorValue, SourceInput, Values};
use db::entities::definitions as definition_rows;
use definitions::{MAX_ARCHIVE_BYTES, Parsed, parse_archive, parse_folder};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use unseenarr_core::http::check_url_text;
use utoipa::ToSchema;

use crate::AppState;
use crate::access::{IndexersManage, IndexersRead, Require, SettingsManage, SettingsRead};
use crate::audit::{Actor, Changes, ClientIp, Event, record};
use crate::error::Problem;

/// The scheduled task name.
pub const SYNC_TASK: &str = "definitions.sync";
/// Hours between scheduled definition updates.
pub const SYNC_INTERVAL_KEY: &str = "definitions.sync_interval_hours";
/// Default update interval, in hours.
pub const DEFAULT_SYNC_INTERVAL_HOURS: i64 = 24;
const MAX_HOURS: i64 = 8760;
const MAX_COMMITS_BYTES: u64 = 1024 * 1024;

/// On: update archives are downloaded. Off by default until the licence
/// answer in ADR 0016 turns it on (docs/10-configuration.md).
pub const REMOTE_ENABLED_KEY: &str = "definitions.remote_enabled";
/// The user-supplied definitions folder. Empty means none.
pub const CUSTOM_FOLDER_KEY: &str = "definitions.custom_folder";
/// The commits endpoint of the definition source.
pub const COMMITS_URL_KEY: &str = "definitions.commits_url";
/// The archive base URL of the definition source; `{archive}/{sha}` holds one.
pub const ARCHIVE_URL_KEY: &str = "definitions.archive_url";
/// Internal state: the commit of the last downloaded archive.
const COMMIT_KEY: &str = "definitions.commit";
/// Internal state: the ETag of the commits endpoint.
const ETAG_KEY: &str = "definitions.etag";
/// Internal state: when the last update run finished.
const LAST_SYNC_KEY: &str = "definitions.last_sync_at";

/// Default commits endpoint, the `Prowlarr/Indexers` repository.
pub const DEFAULT_COMMITS_URL: &str =
    "https://api.github.com/repos/Prowlarr/Indexers/commits/master";
/// Default archive base URL for a commit.
pub const DEFAULT_ARCHIVE_URL: &str = "https://codeload.github.com/Prowlarr/Indexers/zip";

/// Where definition updates are downloaded from. Tests point this at a mock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateSource {
    pub commits: String,
    pub archive: String,
}

impl Default for UpdateSource {
    fn default() -> Self {
        Self {
            commits: DEFAULT_COMMITS_URL.to_owned(),
            archive: DEFAULT_ARCHIVE_URL.to_owned(),
        }
    }
}

/// One stored definition.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct DefinitionItem {
    /// The definition id from the YAML.
    id: String,
    name: String,
    description: String,
    /// The schema version the stored file was parsed with (11 or 12).
    schema_version: u32,
    /// `custom`, `downloaded` or `imported`. A custom definition wins over a
    /// downloaded one with the same id and reports `custom` here.
    source: String,
    /// `active`, `removed` or `replaced`.
    status: String,
    /// The definition that replaces this one, when `status` is `replaced`.
    replaced_by: Option<String>,
    content_hash: String,
    /// The source commit the stored copy came from, when downloaded.
    source_commit: Option<String>,
    /// True when a custom definition shadows a downloaded definition with the same id.
    shadows_downloaded: bool,
    updated_at: String,
    /// True when a previous working version is stored for rollback.
    can_rollback: bool,
    /// Indexers that use this definition. A removed or replaced definition
    /// reports the indexers still pointing at it.
    indexers: Vec<DefinitionIndexer>,
    /// Setting fields in file order, or absent when the stored file cannot be parsed.
    #[serde(skip_serializing_if = "Option::is_none")]
    settings: Option<Vec<DefinitionSetting>>,
}

/// One setting field of a stored definition.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct DefinitionSetting {
    name: String,
    label: Option<String>,
    /// The field type from the definition, for example `text`, `password`,
    /// `checkbox`, `select` or an `info_*` hint.
    #[serde(rename = "type")]
    setting_type: String,
    default: Option<String>,
    /// Select options in file order.
    options: Vec<DefinitionSettingOption>,
    /// Other accepted default values.
    defaults: Vec<String>,
    /// True when the value is stored encrypted and never returned.
    secret: bool,
    /// True when a missing value fails validation.
    required: bool,
}

/// One select option of a setting field.
#[derive(Serialize, ToSchema)]
pub struct DefinitionSettingOption {
    value: String,
    label: String,
}

/// An indexer that names a definition.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct DefinitionIndexer {
    id: i32,
    name: String,
}

/// A file that could not be parsed or read.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct DefinitionErrorItem {
    /// `custom` or `downloaded`.
    source: String,
    file: String,
    definition_id: Option<String>,
    message: String,
    created_at: String,
}

/// The stored definitions and the errors of the last update.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct DefinitionList {
    definitions: Vec<DefinitionItem>,
    errors: Vec<DefinitionErrorItem>,
    last_sync_at: Option<String>,
}

/// What one update run changed.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct DefinitionSyncResult {
    changed: bool,
    added: usize,
    updated: usize,
    removed: usize,
    replaced: usize,
    unchanged: usize,
    errors: usize,
    /// The commit of the active downloaded definitions, when known.
    commit: Option<String>,
    last_sync_at: Option<String>,
}

/// The definition source settings.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct DefinitionSettings {
    /// Off by default: no update archive is downloaded until it is turned on.
    remote_enabled: bool,
    /// The commits endpoint that names the commit to pin.
    commits_url: String,
    /// The archive base URL; the updater fetches `{archiveUrl}/{commit}`.
    archive_url: String,
    /// The user-supplied definitions folder. Empty means none.
    custom_folder: String,
    /// Hours between scheduled updates.
    sync_interval_hours: i64,
    /// Fields set by an environment variable (`UNSEENARR_SETTING_...`). They
    /// are read-only: a change is refused with 409 `setting_overridden`.
    overridden: Vec<&'static str>,
}

/// A field that is absent keeps the stored value.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct DefinitionSettingsPatch {
    remote_enabled: Option<bool>,
    commits_url: Option<String>,
    archive_url: Option<String>,
    custom_folder: Option<String>,
    sync_interval_hours: Option<i64>,
}

const FIELDS: [(&str, &str); 5] = [
    ("remoteEnabled", REMOTE_ENABLED_KEY),
    ("commitsUrl", COMMITS_URL_KEY),
    ("archiveUrl", ARCHIVE_URL_KEY),
    ("customFolder", CUSTOM_FOLDER_KEY),
    ("syncIntervalHours", SYNC_INTERVAL_KEY),
];

fn internal(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "definitions");
    Problem::internal()
}

fn unavailable(detail: impl std::fmt::Display) -> Problem {
    let mut problem = Problem::new(
        StatusCode::BAD_GATEWAY,
        "definitions_unavailable",
        "The definition update failed",
    );
    problem.detail = Some(detail.to_string());
    problem
}

fn user_agent() -> String {
    format!("Unseenarr/{}", env!("CARGO_PKG_VERSION"))
}

fn is_commit_sha(text: &str) -> bool {
    text.len() == 40 && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

async fn setting_text(state: &AppState, key: &str) -> Result<Option<String>, Problem> {
    if let Some(raw) = state.settings_overrides.get(key) {
        return Ok(Some(raw.expose().to_owned()));
    }
    db::settings::get_string(&state.db, key)
        .await
        .map_err(internal)
}

async fn setting_bool(state: &AppState, key: &str) -> Result<bool, Problem> {
    if let Some(raw) = state.settings_overrides.get(key) {
        return Ok(matches!(
            raw.expose().trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ));
    }
    db::settings::get_bool(&state.db, key)
        .await
        .map_err(internal)
        .map(|value| value.unwrap_or(false))
}

async fn setting_i64(state: &AppState, key: &str, default: i64) -> Result<i64, Problem> {
    if let Some(raw) = state.settings_overrides.get(key) {
        return Ok(raw.expose().trim().parse::<i64>().unwrap_or(default));
    }
    db::settings::get_i64(&state.db, key)
        .await
        .map_err(internal)
        .map(|value| value.unwrap_or(default))
}

async fn update_source(state: &AppState) -> Result<UpdateSource, Problem> {
    if let Some(source) = &state.definitions_source {
        return Ok(source.clone());
    }
    let commits = setting_text(state, COMMITS_URL_KEY)
        .await?
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_COMMITS_URL.to_owned());
    let archive = setting_text(state, ARCHIVE_URL_KEY)
        .await?
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_ARCHIVE_URL.to_owned());
    Ok(UpdateSource { commits, archive })
}

async fn current_settings(state: &AppState) -> Result<DefinitionSettings, Problem> {
    let commits_url = setting_text(state, COMMITS_URL_KEY)
        .await?
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_COMMITS_URL.to_owned());
    let archive_url = setting_text(state, ARCHIVE_URL_KEY)
        .await?
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_ARCHIVE_URL.to_owned());
    let custom_folder = setting_text(state, CUSTOM_FOLDER_KEY)
        .await?
        .unwrap_or_default();
    Ok(DefinitionSettings {
        remote_enabled: setting_bool(state, REMOTE_ENABLED_KEY).await?,
        commits_url,
        archive_url,
        custom_folder,
        sync_interval_hours: setting_i64(state, SYNC_INTERVAL_KEY, DEFAULT_SYNC_INTERVAL_HOURS)
            .await?
            .max(1),
        overridden: FIELDS
            .iter()
            .filter(|(_, key)| state.settings_overrides.contains(key))
            .map(|(field, _)| *field)
            .collect(),
    })
}

fn settings_of(definition: &definitions::Definition) -> Vec<DefinitionSetting> {
    definition
        .settings
        .iter()
        .map(|field| DefinitionSetting {
            name: field.name.clone(),
            label: field.label.clone(),
            setting_type: field.setting_type.as_str().to_owned(),
            default: field.default.clone(),
            options: field
                .options
                .iter()
                .map(|(value, label)| DefinitionSettingOption {
                    value: value.clone(),
                    label: label.clone(),
                })
                .collect(),
            defaults: field.defaults.clone(),
            secret: field.is_secret(),
            required: field.is_required(),
        })
        .collect()
}

fn item_of(
    row: &definition_rows::Model,
    users: &HashMap<String, Vec<(i32, String)>>,
) -> DefinitionItem {
    let settings = crate::definition_indexers::parse_definition_row(row)
        .ok()
        .map(|definition| settings_of(&definition));
    DefinitionItem {
        id: row.definition_id.clone(),
        name: row.name.clone(),
        description: row.description.clone(),
        schema_version: u32::try_from(row.schema_version).unwrap_or(0),
        source: row.source.clone(),
        status: row.status.clone(),
        replaced_by: row.replaced_by.clone(),
        content_hash: row.content_hash.clone(),
        source_commit: row.source_commit.clone(),
        shadows_downloaded: row.source == store::CUSTOM
            && row.previous_source.as_deref() == Some(store::DOWNLOADED),
        updated_at: row.updated_at.clone(),
        can_rollback: row.previous_content.is_some(),
        indexers: users
            .get(&row.definition_id)
            .map(|ids| {
                ids.iter()
                    .map(|(id, name)| DefinitionIndexer {
                        id: *id,
                        name: name.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default(),
        settings,
    }
}

/// The stored definitions, the source errors and when the last update ran.
#[utoipa::path(
    get,
    path = "/api/v1/definitions",
    tag = "definitions",
    responses(
        (status = 200, description = "The stored definitions", body = DefinitionList),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn list(
    _: Require<IndexersRead>,
    State(state): State<AppState>,
) -> Result<Json<DefinitionList>, Problem> {
    let rows = store::list(&state.db).await.map_err(internal)?;
    let errors = store::list_errors(&state.db).await.map_err(internal)?;
    let users = store::indexers_using(&state.db).await.map_err(internal)?;
    let last_sync_at = db::settings::get_string(&state.db, LAST_SYNC_KEY)
        .await
        .map_err(internal)?;
    Ok(Json(DefinitionList {
        definitions: rows.iter().map(|row| item_of(row, &users)).collect(),
        errors: errors
            .into_iter()
            .map(|row| DefinitionErrorItem {
                source: row.source,
                file: row.file,
                definition_id: row.definition_id,
                message: row.message,
                created_at: row.created_at,
            })
            .collect(),
        last_sync_at,
    }))
}

/// Runs a definition update now, reading the custom folder and, when the
/// remote source is enabled, downloading a new archive.
#[utoipa::path(
    post,
    path = "/api/v1/definitions/sync",
    operation_id = "sync_definitions",
    tag = "definitions",
    responses(
        (status = 200, description = "The update result", body = DefinitionSyncResult),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 502, description = "The archive download failed", body = Problem),
    )
)]
pub async fn sync_now(
    caller: Require<IndexersManage>,
    State(state): State<AppState>,
    ip: ClientIp,
) -> Result<Json<DefinitionSyncResult>, Problem> {
    let result = run_sync(&state).await?;
    let event = Event::new("definition.synced").data(json!({
        "changed": result.changed,
        "added": result.added,
        "updated": result.updated,
        "removed": result.removed,
        "replaced": result.replaced,
        "errors": result.errors,
    }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(Json(result))
}

/// Swaps a definition with its previous working version.
#[utoipa::path(
    post,
    path = "/api/v1/definitions/{id}/rollback",
    tag = "definitions",
    params(("id" = String, Path, description = "Definition id")),
    responses(
        (status = 200, description = "The definition after the rollback", body = DefinitionItem),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such definition", body = Problem),
        (status = 409, description = "No previous version is stored", body = Problem),
    )
)]
pub async fn rollback(
    caller: Require<IndexersManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<DefinitionItem>, Problem> {
    let row = match store::rollback(&state.db, &id).await {
        Ok(row) => row,
        Err(store::RollbackError::NotFound) => return Err(Problem::not_found()),
        Err(store::RollbackError::NoPrevious) => {
            return Err(Problem::conflict(
                "no_previous_version",
                "No previous version is stored",
            ));
        }
        Err(store::RollbackError::Db(error)) => return Err(internal(error)),
    };
    let users = store::indexers_using(&state.db).await.map_err(internal)?;
    let event = Event::new("definition.rolled_back")
        .target("definition", &id)
        .data(json!({ "contentHash": row.content_hash }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(Json(item_of(&row, &users)))
}

/// The definition source settings.
#[utoipa::path(
    get,
    path = "/api/v1/settings/definitions",
    operation_id = "get_definition_settings",
    tag = "settings",
    responses(
        (status = 200, description = "The settings", body = DefinitionSettings),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn get_settings(
    _: Require<SettingsRead>,
    State(state): State<AppState>,
) -> Result<Json<DefinitionSettings>, Problem> {
    current_settings(&state).await.map(Json)
}

/// Changes the definition source settings.
#[utoipa::path(
    put,
    path = "/api/v1/settings/definitions",
    operation_id = "update_definition_settings",
    tag = "settings",
    request_body = DefinitionSettingsPatch,
    responses(
        (status = 200, description = "The settings after the change", body = DefinitionSettings),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 409, description = "The environment sets this setting", body = Problem),
        (status = 422, description = "A value is out of range", body = Problem),
    )
)]
pub async fn update_settings(
    caller: Require<SettingsManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<DefinitionSettingsPatch>,
) -> Result<Json<DefinitionSettings>, Problem> {
    let sent = [
        body.remote_enabled.is_some(),
        body.commits_url.is_some(),
        body.archive_url.is_some(),
        body.custom_folder.is_some(),
        body.sync_interval_hours.is_some(),
    ];
    for ((_, key), present) in FIELDS.iter().zip(sent) {
        if present && state.settings_overrides.contains(key) {
            return Err(Problem::setting_overridden(key));
        }
    }
    for (field, value) in [
        ("commitsUrl", body.commits_url.as_deref()),
        ("archiveUrl", body.archive_url.as_deref()),
    ] {
        if let Some(value) = value
            && !value.trim().is_empty()
        {
            if let Err(error) = check_url_text(value.trim()) {
                return Err(Problem::validation(field, &error.to_string()));
            }
            if !is_https_url(value.trim()) {
                return Err(Problem::validation(
                    field,
                    "must be an https URL or empty for the default",
                ));
            }
        }
    }
    if let Some(folder) = &body.custom_folder
        && !folder.trim().is_empty()
        && !Path::new(folder.trim()).is_absolute()
    {
        return Err(Problem::validation(
            "customFolder",
            "must be an absolute path or empty",
        ));
    }
    if let Some(hours) = body.sync_interval_hours
        && !(1..=MAX_HOURS).contains(&hours)
    {
        return Err(Problem::validation(
            "syncIntervalHours",
            &format!("must be between 1 and {MAX_HOURS}"),
        ));
    }

    let before = current_settings(&state).await?;
    if let Some(value) = body.remote_enabled {
        db::settings::set_bool(&state.db, REMOTE_ENABLED_KEY, value)
            .await
            .map_err(internal)?;
    }
    if let Some(value) = &body.commits_url {
        db::settings::set_string(&state.db, COMMITS_URL_KEY, value.trim())
            .await
            .map_err(internal)?;
    }
    if let Some(value) = &body.archive_url {
        db::settings::set_string(&state.db, ARCHIVE_URL_KEY, value.trim())
            .await
            .map_err(internal)?;
    }
    if let Some(value) = &body.custom_folder {
        db::settings::set_string(&state.db, CUSTOM_FOLDER_KEY, value.trim())
            .await
            .map_err(internal)?;
    }
    if let Some(value) = body.sync_interval_hours {
        db::settings::set_i64(&state.db, SYNC_INTERVAL_KEY, value)
            .await
            .map_err(internal)?;
        state.reschedule_tasks();
    }
    let after = current_settings(&state).await?;
    if before.commits_url != after.commits_url || before.archive_url != after.archive_url {
        db::settings::remove(&state.db, COMMIT_KEY)
            .await
            .map_err(internal)?;
        db::settings::remove(&state.db, ETAG_KEY)
            .await
            .map_err(internal)?;
    }

    let changes = Changes::new()
        .field("remoteEnabled", before.remote_enabled, after.remote_enabled)
        .field("commitsUrl", &before.commits_url, &after.commits_url)
        .field("archiveUrl", &before.archive_url, &after.archive_url)
        .field("customFolder", &before.custom_folder, &after.custom_folder)
        .field(
            "syncIntervalHours",
            before.sync_interval_hours,
            after.sync_interval_hours,
        );
    let event = Event::new("setting.updated")
        .target("setting", "definitions")
        .data(changes.into_data());
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(Json(after))
}

fn is_https_url(text: &str) -> bool {
    url::Url::parse(text).is_ok_and(|url| url.scheme() == "https" && url.host().is_some())
}

fn to_source_input(parsed: Parsed, source: &str, commit: Option<&str>) -> SourceInput {
    let values = parsed
        .candidates
        .into_iter()
        .map(|candidate| Values {
            definition_id: candidate.id,
            name: candidate.name,
            description: candidate.description,
            schema_version: i32::try_from(candidate.schema_version.number()).unwrap_or(0),
            source: source.to_owned(),
            content: candidate.content,
            content_hash: candidate.content_hash,
            source_commit: commit.map(str::to_owned),
            replaces: candidate.replaces,
        })
        .collect();
    let errors = parsed
        .errors
        .into_iter()
        .map(|error| ErrorValue {
            source: source.to_owned(),
            file: error.file,
            definition_id: error.definition_id,
            message: error.message,
        })
        .collect();
    SourceInput { values, errors }
}

/// Runs one update: the custom folder when configured, then the remote
/// archive when enabled and its commit changed.
pub(crate) async fn run_sync(state: &AppState) -> Result<DefinitionSyncResult, Problem> {
    let _guard = state.definitions_sync.lock().await;
    let custom_folder = setting_text(state, CUSTOM_FOLDER_KEY)
        .await?
        .unwrap_or_default()
        .trim()
        .to_owned();
    let remote_enabled = setting_bool(state, REMOTE_ENABLED_KEY).await?;
    let mut touched = false;
    let mut hard_error: Option<Problem> = None;

    let custom_input = if custom_folder.is_empty() {
        None
    } else {
        touched = true;
        let folder = PathBuf::from(&custom_folder);
        match tokio::task::spawn_blocking(move || parse_folder(&folder)).await {
            Ok(Ok(parsed)) => Some(to_source_input(parsed, db::definitions::CUSTOM, None)),
            Ok(Err(message)) => {
                // An unreadable folder keeps the stored custom definitions
                // and reports the error instead of dropping them.
                let errors = vec![ErrorValue {
                    source: db::definitions::CUSTOM.to_owned(),
                    file: custom_folder.clone(),
                    definition_id: None,
                    message: message.clone(),
                }];
                store::replace_errors(&state.db, db::definitions::CUSTOM, &errors)
                    .await
                    .map_err(internal)?;
                hard_error = Some(unavailable(format!("the custom folder: {message}")));
                None
            }
            Err(error) => {
                tracing::error!(%error, "definitions folder task");
                hard_error = Some(internal(error));
                None
            }
        }
    };

    let stored_commit = db::settings::get_string(&state.db, COMMIT_KEY)
        .await
        .map_err(internal)?;
    let mut new_commit: Option<String> = None;
    let mut new_etag: Option<String> = None;
    let mut downloaded_input: Option<SourceInput> = None;

    if remote_enabled {
        touched = true;
        let source = update_source(state).await?;
        match fetch_new_commit(state, &source).await {
            Ok(Fetched::NotModified) => {}
            Ok(Fetched::Commit { sha, etag, changed }) => {
                if changed {
                    match fetch_archive(state, &source, &sha).await {
                        Ok(bytes) => {
                            match tokio::task::spawn_blocking(move || parse_archive(&bytes)).await {
                                Ok(Ok(parsed)) => {
                                    downloaded_input = Some(to_source_input(
                                        parsed,
                                        db::definitions::DOWNLOADED,
                                        Some(&sha),
                                    ));
                                    new_commit = Some(sha);
                                    new_etag = etag;
                                }
                                Ok(Err(message)) => {
                                    hard_error = Some(unavailable(format!(
                                        "the definition archive: {message}"
                                    )));
                                }
                                Err(error) => {
                                    tracing::error!(%error, "definitions archive task");
                                    hard_error = Some(internal(error));
                                }
                            }
                        }
                        Err(problem) => hard_error = Some(problem),
                    }
                } else {
                    new_commit = Some(sha);
                    new_etag = etag;
                }
            }
            Err(problem) => hard_error = Some(problem),
        }
    }

    let counts = if custom_input.is_some() || downloaded_input.is_some() {
        store::sync(&state.db, custom_input, downloaded_input)
            .await
            .map_err(internal)?
    } else {
        Counts::default()
    };

    if hard_error.is_none() {
        if let Some(commit) = &new_commit {
            db::settings::set_string(&state.db, COMMIT_KEY, commit)
                .await
                .map_err(internal)?;
        }
        if let Some(etag) = &new_etag {
            db::settings::set_string(&state.db, ETAG_KEY, etag)
                .await
                .map_err(internal)?;
        }
        if touched {
            db::settings::set_string(&state.db, LAST_SYNC_KEY, &db::now())
                .await
                .map_err(internal)?;
        }
    }
    if let Some(problem) = hard_error {
        return Err(problem);
    }

    let last_sync_at = db::settings::get_string(&state.db, LAST_SYNC_KEY)
        .await
        .map_err(internal)?;
    Ok(DefinitionSyncResult {
        changed: counts.changed(),
        added: counts.added,
        updated: counts.updated,
        removed: counts.removed,
        replaced: counts.replaced,
        unchanged: counts.unchanged,
        errors: counts.errors,
        commit: new_commit.or(stored_commit),
        last_sync_at,
    })
}

enum Fetched {
    NotModified,
    Commit {
        sha: String,
        etag: Option<String>,
        changed: bool,
    },
}

async fn fetch_new_commit(state: &AppState, source: &UpdateSource) -> Result<Fetched, Problem> {
    let has_downloaded = store::has_downloaded(&state.db).await.map_err(internal)?;
    let etag = if has_downloaded {
        db::settings::get_string(&state.db, ETAG_KEY)
            .await
            .map_err(internal)?
    } else {
        None
    };
    let mut request = state
        .http
        .get(&source.commits)
        .map_err(|error| unavailable(format!("commits URL: {error}")))?
        .header("User-Agent", user_agent())
        .header("Accept", "application/vnd.github+json");
    if let Some(etag) = &etag {
        request = request.header("If-None-Match", etag.as_str());
    }
    let mut response = request
        .send()
        .await
        .map_err(|error| unavailable(format!("commits: {error}")))?;
    if response.status().as_u16() == 304 {
        if has_downloaded {
            return Ok(Fetched::NotModified);
        }
        return Err(unavailable(
            "the commits endpoint answered 304 with no downloaded definition stored",
        ));
    }
    if !response.status().is_success() {
        return Err(unavailable(format!("commits: {}", response.status())));
    }
    let etag = response
        .headers()
        .get("etag")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    if response
        .content_length()
        .is_some_and(|length| length > MAX_COMMITS_BYTES)
    {
        return Err(unavailable("the commits answer is too large"));
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| unavailable(format!("commits: {error}")))?
    {
        if (body.len() + chunk.len()) as u64 > MAX_COMMITS_BYTES {
            return Err(unavailable("the commits answer is too large"));
        }
        body.extend_from_slice(&chunk);
    }
    let body: Value = serde_json::from_slice(&body)
        .map_err(|error| unavailable(format!("commits answer: {error}")))?;
    let sha = body
        .get("sha")
        .and_then(Value::as_str)
        .ok_or_else(|| unavailable("the commit has no sha"))?
        .to_owned();
    if !is_commit_sha(&sha) {
        return Err(unavailable("the commit sha is invalid"));
    }
    let stored_commit = if has_downloaded {
        db::settings::get_string(&state.db, COMMIT_KEY)
            .await
            .map_err(internal)?
    } else {
        None
    };
    let changed = !has_downloaded || stored_commit.as_deref() != Some(sha.as_str());
    Ok(Fetched::Commit { sha, etag, changed })
}

async fn fetch_archive(
    state: &AppState,
    source: &UpdateSource,
    commit: &str,
) -> Result<Vec<u8>, Problem> {
    let url = format!("{}/{commit}", source.archive.trim_end_matches('/'));
    let mut response = state
        .http
        .get(&url)
        .map_err(|error| unavailable(format!("archive URL: {error}")))?
        .header("User-Agent", user_agent())
        .send()
        .await
        .map_err(|error| unavailable(format!("archive: {error}")))?;
    if !response.status().is_success() {
        return Err(unavailable(format!("archive: {}", response.status())));
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_ARCHIVE_BYTES)
    {
        return Err(unavailable("the definition archive is too large"));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| unavailable(format!("archive: {error}")))?
    {
        if (bytes.len() + chunk.len()) as u64 > MAX_ARCHIVE_BYTES {
            return Err(unavailable("the definition archive is too large"));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// The scheduled update task.
pub(crate) async fn run_scheduled(state: &AppState) -> Result<(), String> {
    run_sync(state).await.map(|_| ()).map_err(|problem| {
        problem.detail.map_or(problem.title.clone(), |detail| {
            format!("{}: {detail}", problem.title)
        })
    })
}
