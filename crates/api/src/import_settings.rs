//! The import settings (docs/09-filesystem.md, "Import").

use axum::Json;
use axum::extract::State;
use db::settings::{set_bool, set_string};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::AppState;
use crate::access::{Require, SettingsManage, SettingsRead};
use crate::audit::{Actor, Changes, ClientIp, Event, record};
use crate::error::Problem;
use crate::importer::{
    EXTRA_FILE_EXTENSIONS, SKIP_FREE_SPACE_CHECK, USE_HARDLINKS, extra_file_extensions,
    filesystem_warning, parse_extensions, setting,
};

/// A field that is absent keeps the stored value.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ImportSettingsPatch {
    /// Off: imported files are always copied.
    use_hardlinks: Option<bool>,
    /// On: an import no longer refuses when the disk looks full.
    skip_free_space_check: Option<bool>,
    /// Comma separated extensions of the files imported next to a video
    /// (`srt,ass`). Empty: no sidecar file is imported.
    extra_file_extensions: Option<String>,
}

/// The import settings.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ImportSettings {
    /// On: an imported file hardlinks to the download when both paths share a
    /// filesystem, and copies when they do not.
    use_hardlinks: bool,
    /// On: an import no longer refuses when the disk looks full.
    skip_free_space_check: bool,
    /// Comma separated extensions of the files imported next to a video
    /// (`srt,ass`). Empty: no sidecar file is imported.
    extra_file_extensions: String,
    /// A download client and a root folder on different filesystems, where
    /// hardlinks are impossible. None when every pair is compatible.
    filesystem_warning: Option<String>,
    /// Fields set by an environment variable (`UNSEENARR_SETTING_...`). They are
    /// read-only: a change is refused with 409 `setting_overridden`.
    overridden: Vec<&'static str>,
}

const FIELDS: [(&str, &str); 3] = [
    ("useHardlinks", USE_HARDLINKS),
    ("skipFreeSpaceCheck", SKIP_FREE_SPACE_CHECK),
    ("extraFileExtensions", EXTRA_FILE_EXTENSIONS),
];

fn failed(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "import settings");
    Problem::internal()
}

fn overridden(key: &str) -> Problem {
    let mut problem = Problem::conflict("setting_overridden", "The environment sets this setting");
    problem.detail = Some(format!(
        "Change {} in the environment instead.",
        db::settings::Overrides::var_name(key)
    ));
    problem
}

async fn current(state: &AppState) -> Result<ImportSettings, Problem> {
    Ok(ImportSettings {
        use_hardlinks: setting(state, USE_HARDLINKS, true).await,
        skip_free_space_check: setting(state, SKIP_FREE_SPACE_CHECK, false).await,
        extra_file_extensions: extra_file_extensions(state).await.join(","),
        filesystem_warning: filesystem_warning(state).await,
        overridden: FIELDS
            .iter()
            .filter(|(_, key)| state.settings_overrides.contains(key))
            .map(|(field, _)| *field)
            .collect(),
    })
}

/// The import settings.
#[utoipa::path(
    get,
    path = "/api/v1/settings/import",
    tag = "settings",
    responses(
        (status = 200, description = "The settings", body = ImportSettings),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn get_import(
    _: Require<SettingsRead>,
    State(state): State<AppState>,
) -> Result<Json<ImportSettings>, Problem> {
    current(&state).await.map(Json)
}

/// Changes the import settings.
#[utoipa::path(
    put,
    path = "/api/v1/settings/import",
    tag = "settings",
    request_body = ImportSettingsPatch,
    responses(
        (status = 200, description = "The settings after the change", body = ImportSettings),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 409, description = "The environment sets this setting", body = Problem),
    )
)]
pub async fn update_import(
    caller: Require<SettingsManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<ImportSettingsPatch>,
) -> Result<Json<ImportSettings>, Problem> {
    let sent = [
        body.use_hardlinks.is_some(),
        body.skip_free_space_check.is_some(),
        body.extra_file_extensions.is_some(),
    ];
    for ((_, key), sent) in FIELDS.iter().zip(sent) {
        if sent && state.settings_overrides.contains(key) {
            return Err(overridden(key));
        }
    }

    let before = current(&state).await?;
    let db = &state.db;
    if let Some(value) = body.use_hardlinks {
        set_bool(db, USE_HARDLINKS, value).await.map_err(failed)?;
    }
    if let Some(value) = body.skip_free_space_check {
        set_bool(db, SKIP_FREE_SPACE_CHECK, value)
            .await
            .map_err(failed)?;
    }
    if let Some(value) = &body.extra_file_extensions {
        set_string(
            db,
            EXTRA_FILE_EXTENSIONS,
            &parse_extensions(value).join(","),
        )
        .await
        .map_err(failed)?;
    }
    let after = current(&state).await?;

    let changes = Changes::new()
        .field("useHardlinks", before.use_hardlinks, after.use_hardlinks)
        .field(
            "skipFreeSpaceCheck",
            before.skip_free_space_check,
            after.skip_free_space_check,
        )
        .field(
            "extraFileExtensions",
            &before.extra_file_extensions,
            &after.extra_file_extensions,
        );
    let event = Event::new("setting.updated")
        .target("setting", "import")
        .data(changes.into_data());
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(Json(after))
}
