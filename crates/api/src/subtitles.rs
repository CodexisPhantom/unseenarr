//! Language profiles, the subtitle settings and the subtitle files of a
//! movie (docs/03-domain-model.md, "Subtitles (M10)"). Subtitle files next
//! to a video are recorded when a library folder is adopted and when a
//! movie is scanned again; nothing on disk is changed.

use std::collections::HashMap;
use std::path::{Path as FsPath, PathBuf};

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use db::entities::{language_profiles, movie_files, movies, subtitles};
use db::secret::Secret;
use db::settings::{SecretSetting, get_bool, get_i64, get_secret, get_string};
use db::subtitles::{Found, ProfileError, Values};
use serde::Deserializer;
use serde::{Deserialize, Serialize};
use serde_json::json;
use unseenarr_core::opensubtitles::{OpenSubtitlesClient, hash_file};
use unseenarr_core::permission::Permission;
use unseenarr_core::subtitle::{self, Item, Kind, Profile};
use unseenarr_core::subtitle_provider::{
    self, Match, Quota, SubtitleError, SubtitleKind as ProviderKind, SubtitleProvider,
    SubtitleQuery,
};
use utoipa::ToSchema;

use crate::AppState;
use crate::access::{LibraryRead, Require, SubtitlesManage, ensure_root_folder_access};
use crate::audit::{Actor, Changes, ClientIp, Event, record};
use crate::error::Problem;
use crate::movies::{movie_dir, movie_file_path, root_path};

fn failed(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "subtitles");
    Problem::internal()
}

/// What a subtitle is for.
#[derive(Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum SubtitleKind {
    Normal,
    /// Hearing impaired (SDH).
    Hi,
    /// Foreign parts only.
    Forced,
}

impl From<SubtitleKind> for Kind {
    fn from(kind: SubtitleKind) -> Self {
        match kind {
            SubtitleKind::Normal => Self::Normal,
            SubtitleKind::Hi => Self::Hi,
            SubtitleKind::Forced => Self::Forced,
        }
    }
}

impl From<Kind> for SubtitleKind {
    fn from(kind: Kind) -> Self {
        match kind {
            Kind::Normal => Self::Normal,
            Kind::Hi => Self::Hi,
            Kind::Forced => Self::Forced,
        }
    }
}

/// One wanted subtitle.
#[derive(Clone, Serialize, Deserialize, ToSchema)]
pub struct LanguageItem {
    /// A lower case ISO 639-1 code, with an upper case region where it
    /// matters: `en`, `pt-BR`.
    language: String,
    kind: SubtitleKind,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct LanguageProfile {
    id: i32,
    name: String,
    /// In order of preference.
    items: Vec<LanguageItem>,
    /// Index into `items`: once that item and every item before it exist,
    /// Unseenarr stops looking. Absent: look for every item.
    cutoff: Option<i32>,
    created_at: String,
    updated_at: String,
}

impl TryFrom<language_profiles::Model> for LanguageProfile {
    type Error = serde_json::Error;

    fn try_from(model: language_profiles::Model) -> Result<Self, Self::Error> {
        Ok(Self {
            id: model.id,
            name: model.name,
            items: serde_json::from_value(model.items)?,
            cutoff: model.cutoff,
            created_at: model.created_at,
            updated_at: model.updated_at,
        })
    }
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NewLanguageProfile {
    name: String,
    items: Vec<LanguageItem>,
    #[serde(default)]
    cutoff: Option<i32>,
}

fn profile_error(error: ProfileError) -> Problem {
    match error {
        ProfileError::NotFound => Problem::not_found(),
        ProfileError::NameTaken => {
            Problem::conflict("name_taken", "A language profile has this name")
        }
        ProfileError::InUse => Problem::conflict(
            "profile_in_use",
            "A movie uses this language profile; change the movie first",
        ),
        ProfileError::Db(error) => failed(error),
    }
}

fn response(model: language_profiles::Model) -> Result<LanguageProfile, Problem> {
    model.try_into().map_err(failed)
}

/// Checks the rules and turns the profile into what the database stores.
fn checked(mut profile: NewLanguageProfile) -> Result<Values, Problem> {
    profile.name = profile.name.trim().to_owned();
    subtitle::validate(&Profile {
        name: profile.name.clone(),
        items: profile
            .items
            .iter()
            .map(|item| Item {
                language: item.language.clone(),
                kind: item.kind.into(),
            })
            .collect(),
        cutoff: profile
            .cutoff
            .map(|cutoff| usize::try_from(cutoff).unwrap_or(usize::MAX)),
    })
    .map_err(|(field, message)| Problem::validation(field, &message))?;
    Ok(Values {
        name: profile.name,
        items: serde_json::to_value(profile.items).map_err(failed)?,
        cutoff: profile.cutoff,
    })
}

async fn load_profile(state: &AppState, id: i32) -> Result<language_profiles::Model, Problem> {
    db::subtitles::find_profile(&state.db, id)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)
}

/// A language profile id that must exist, for the field `field`.
async fn check_profile(state: &AppState, id: i32, field: &str) -> Result<(), Problem> {
    db::subtitles::find_profile(&state.db, id)
        .await
        .map_err(failed)?
        .map(|_| ())
        .ok_or_else(|| Problem::validation(field, "must be the id of a language profile"))
}

/// Every language profile, ordered by name.
#[utoipa::path(
    get,
    path = "/api/v1/language-profiles",
    tag = "subtitles",
    responses(
        (status = 200, description = "The profiles", body = Vec<LanguageProfile>),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn list_language_profiles(
    _: Require<LibraryRead>,
    State(state): State<AppState>,
) -> Result<Json<Vec<LanguageProfile>>, Problem> {
    db::subtitles::list_profiles(&state.db)
        .await
        .map_err(failed)?
        .into_iter()
        .map(response)
        .collect::<Result<_, _>>()
        .map(Json)
}

/// Creates a language profile. The items are the wanted subtitles in order;
/// the cutoff is the index of one of them.
#[utoipa::path(
    post,
    path = "/api/v1/language-profiles",
    tag = "subtitles",
    request_body = NewLanguageProfile,
    responses(
        (status = 201, description = "The new profile", body = LanguageProfile),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 409, description = "The name is taken", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn create_language_profile(
    caller: Require<SubtitlesManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<NewLanguageProfile>,
) -> Result<(StatusCode, Json<LanguageProfile>), Problem> {
    let created = db::subtitles::create_profile(&state.db, checked(body)?)
        .await
        .map_err(profile_error)?;
    let event = Event::new("language_profile.created")
        .target("language_profile", created.id)
        .data(json!({ "name": created.name }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok((StatusCode::CREATED, Json(response(created)?)))
}

/// Replaces a language profile. The result must satisfy the same rules as a
/// new profile.
#[utoipa::path(
    put,
    path = "/api/v1/language-profiles/{id}",
    tag = "subtitles",
    params(("id" = i32, Path, description = "Profile id")),
    request_body = NewLanguageProfile,
    responses(
        (status = 200, description = "The changed profile", body = LanguageProfile),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such profile", body = Problem),
        (status = 409, description = "The name is taken", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn update_language_profile(
    caller: Require<SubtitlesManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path(id): Path<i32>,
    Json(body): Json<NewLanguageProfile>,
) -> Result<Json<LanguageProfile>, Problem> {
    let before = response(load_profile(&state, id).await?)?;
    let updated = db::subtitles::update_profile(&state.db, id, checked(body)?)
        .await
        .map_err(profile_error)?;
    let after = response(updated)?;
    let changed = Changes::new()
        .field("name", &before.name, &after.name)
        .field("items", &before.items, &after.items)
        .field("cutoff", before.cutoff, after.cutoff);
    let event = Event::new("language_profile.updated")
        .target("language_profile", id)
        .data(changed.into_data());
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(Json(after))
}

/// Deletes a language profile that no movie uses. When it is the default
/// profile, the default is cleared.
#[utoipa::path(
    delete,
    path = "/api/v1/language-profiles/{id}",
    tag = "subtitles",
    params(("id" = i32, Path, description = "Profile id")),
    responses(
        (status = 204, description = "Deleted"),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such profile", body = Problem),
        (status = 409, description = "A movie uses the profile", body = Problem),
    )
)]
pub async fn delete_language_profile(
    caller: Require<SubtitlesManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path(id): Path<i32>,
) -> Result<StatusCode, Problem> {
    let current = load_profile(&state, id).await?;
    db::subtitles::delete_profile(&state.db, id)
        .await
        .map_err(profile_error)?;
    let event = Event::new("language_profile.deleted")
        .target("language_profile", id)
        .data(json!({ "name": current.name }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(StatusCode::NO_CONTENT)
}

/// The subtitle settings (docs/10-configuration.md).
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SubtitleSettings {
    /// The language profile of a new movie. Absent: new movies want no
    /// subtitles.
    default_profile_id: Option<i32>,
    /// The lowest score a candidate may have to be downloaded.
    minimum_score: i32,
    /// Machine and AI translated subtitles are not downloaded.
    exclude_machine_translated: bool,
    /// An API key is stored and readable.
    has_api_key: bool,
    /// A key is stored but cannot be decrypted: enter it again.
    api_key_must_be_reentered: bool,
    /// An OpenSubtitles username and password are stored.
    has_credentials: bool,
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SubtitleSettingsPatch {
    /// `null` clears the default profile.
    #[serde(default, deserialize_with = "nullable_profile_id")]
    #[schema(value_type = Option<i32>, nullable = true)]
    default_profile_id: Option<Option<i32>>,
    /// 0 to 100. Absent keeps the stored value.
    minimum_score: Option<i32>,
    /// Absent keeps the stored value.
    exclude_machine_translated: Option<bool>,
    /// A new key. Absent keeps the stored one.
    api_key: Option<String>,
    /// A new username. Absent keeps the stored one.
    username: Option<String>,
    /// A new password. Absent keeps the stored one.
    password: Option<String>,
}

/// Tells an absent field from a `null` one.
fn nullable_profile_id<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Option<i32>>, D::Error> {
    Option::<i32>::deserialize(deserializer).map(Some)
}

/// The settings as the API returns them.
async fn settings_view(state: &AppState) -> Result<SubtitleSettings, Problem> {
    let key = stored_secret(state, API_KEY).await?;
    Ok(SubtitleSettings {
        default_profile_id: db::subtitles::default_profile(&state.db)
            .await
            .map_err(failed)?,
        minimum_score: minimum_score(state).await,
        exclude_machine_translated: exclude_machine_translated(state).await,
        has_api_key: matches!(key, Some(SecretSetting::Set(_))),
        api_key_must_be_reentered: matches!(key, Some(SecretSetting::MustReenter)),
        has_credentials: matches!(
            (
                stored_secret(state, USERNAME_KEY).await?,
                stored_secret(state, PASSWORD_KEY).await?
            ),
            (Some(SecretSetting::Set(_)), Some(SecretSetting::Set(_)))
        ),
    })
}

/// The subtitle settings.
#[utoipa::path(
    get,
    path = "/api/v1/settings/subtitles",
    tag = "settings",
    responses(
        (status = 200, description = "The settings", body = SubtitleSettings),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn get_settings(
    _: Require<LibraryRead>,
    State(state): State<AppState>,
) -> Result<Json<SubtitleSettings>, Problem> {
    Ok(Json(settings_view(&state).await?))
}

/// Changes the subtitle settings. `null` clears the default profile; an
/// absent field keeps its stored value.
#[utoipa::path(
    put,
    path = "/api/v1/settings/subtitles",
    tag = "settings",
    request_body = SubtitleSettingsPatch,
    responses(
        (status = 200, description = "The settings after the change", body = SubtitleSettings),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn update_settings(
    caller: Require<SubtitlesManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<SubtitleSettingsPatch>,
) -> Result<Json<SubtitleSettings>, Problem> {
    let before = settings_view(&state).await?;
    match body.default_profile_id {
        Some(Some(id)) => {
            check_profile(&state, id, "defaultProfileId").await?;
            db::settings::set_i64(&state.db, db::subtitles::DEFAULT_PROFILE_KEY, id.into())
                .await
                .map_err(failed)?;
        }
        Some(None) => db::settings::remove(&state.db, db::subtitles::DEFAULT_PROFILE_KEY)
            .await
            .map_err(failed)?,
        None => {}
    }
    if let Some(score) = body.minimum_score {
        if !(0..=100).contains(&score) {
            return Err(Problem::validation(
                "minimumScore",
                "must be between 0 and 100",
            ));
        }
        db::settings::set_i64(&state.db, MINIMUM_SCORE_KEY, score.into())
            .await
            .map_err(failed)?;
    }
    if let Some(exclude) = body.exclude_machine_translated {
        db::settings::set_bool(&state.db, EXCLUDE_MACHINE_KEY, exclude)
            .await
            .map_err(failed)?;
    }
    for (key, value) in [
        (API_KEY, body.api_key),
        (USERNAME_KEY, body.username),
        (PASSWORD_KEY, body.password),
    ] {
        match value {
            Some(value) if value.trim().is_empty() => {
                db::settings::remove(&state.db, key).await.map_err(failed)?
            }
            Some(value) => {
                db::settings::set_secret(
                    &state.db,
                    &state.secrets,
                    key,
                    &Secret::new(value.trim()),
                )
                .await
                .map_err(failed)?;
            }
            None => {}
        }
    }
    let after = settings_view(&state).await?;
    let changes = Changes::new()
        .field(
            "defaultProfileId",
            before.default_profile_id,
            after.default_profile_id,
        )
        .field("minimumScore", before.minimum_score, after.minimum_score)
        .field(
            "excludeMachineTranslated",
            before.exclude_machine_translated,
            after.exclude_machine_translated,
        );
    let event = Event::new("setting.updated")
        .target("setting", "subtitles")
        .data(changes.into_data());
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(Json(after))
}

/// A subtitle file of a movie file.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Subtitle {
    id: i32,
    movie_file_id: i32,
    /// `en`, `pt-BR`, or `und` when the file name has no language.
    language: String,
    kind: String,
    /// Relative to the movie's folder.
    relative_path: String,
    /// `opensubtitles` for a downloaded subtitle. Absent for a file that was
    /// found next to the video.
    provider: Option<String>,
    score: Option<i32>,
    added_at: String,
}

impl From<subtitles::Model> for Subtitle {
    fn from(row: subtitles::Model) -> Self {
        Self {
            id: row.id,
            movie_file_id: row.movie_file_id,
            language: row.language,
            kind: row.kind,
            relative_path: row.relative_path,
            provider: row.provider,
            score: row.score,
            added_at: row.added_at,
        }
    }
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct MovieSubtitles {
    /// The movie's language profile. Absent: no subtitles are wanted.
    language_profile_id: Option<i32>,
    subtitles: Vec<Subtitle>,
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct MovieLanguageProfile {
    /// `null` clears the profile: no subtitles are wanted.
    language_profile_id: Option<i32>,
}

async fn load_movie(state: &AppState, id: i32) -> Result<movies::Model, Problem> {
    Ok(db::movies::find(&state.db, id)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)?
        .model)
}

async fn movie_subtitles(state: &AppState, id: i32) -> Result<Json<MovieSubtitles>, Problem> {
    let movie = load_movie(state, id).await?;
    let rows = db::subtitles::of_movie(&state.db, id)
        .await
        .map_err(failed)?;
    Ok(Json(MovieSubtitles {
        language_profile_id: movie.language_profile_id,
        subtitles: rows.into_iter().map(Subtitle::from).collect(),
    }))
}

/// The movie's language profile and the subtitle files of all its video
/// files.
#[utoipa::path(
    get,
    path = "/api/v1/movies/{id}/subtitles",
    tag = "subtitles",
    params(("id" = i32, Path, description = "Movie id")),
    responses(
        (status = 200, description = "The subtitles", body = MovieSubtitles),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such movie", body = Problem),
    )
)]
pub async fn list_movie_subtitles(
    caller: Require<LibraryRead>,
    State(state): State<AppState>,
    Path(id): Path<i32>,
) -> Result<Json<MovieSubtitles>, Problem> {
    let movie = load_movie(&state, id).await?;
    ensure_root_folder_access(
        &state,
        &caller,
        Permission::LibraryRead,
        movie.root_folder_id,
    )
    .await?;
    movie_subtitles(&state, id).await
}

/// Sets or clears the language profile of a movie.
#[utoipa::path(
    put,
    path = "/api/v1/movies/{id}/language-profile",
    tag = "subtitles",
    params(("id" = i32, Path, description = "Movie id")),
    request_body = MovieLanguageProfile,
    responses(
        (status = 200, description = "The movie's subtitles after the change", body = MovieSubtitles),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such movie", body = Problem),
        (status = 422, description = "No such language profile", body = Problem),
    )
)]
pub async fn set_movie_language_profile(
    caller: Require<SubtitlesManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path(id): Path<i32>,
    Json(body): Json<MovieLanguageProfile>,
) -> Result<Json<MovieSubtitles>, Problem> {
    let movie = load_movie(&state, id).await?;
    ensure_root_folder_access(
        &state,
        &caller,
        Permission::SubtitlesManage,
        movie.root_folder_id,
    )
    .await?;
    if let Some(profile_id) = body.language_profile_id {
        check_profile(&state, profile_id, "languageProfileId").await?;
    }
    db::subtitles::set_movie_profile(&state.db, id, body.language_profile_id)
        .await
        .map_err(failed)?;
    let changes = Changes::new().field(
        "languageProfileId",
        movie.language_profile_id,
        body.language_profile_id,
    );
    let event = Event::new("movie.language_profile_changed")
        .target("movie", id)
        .data(changes.into_data());
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    movie_subtitles(&state, id).await
}

/// Looks for subtitle files next to the video files of a movie, and records
/// them. A subtitle whose file is gone is forgotten; one that came from a
/// provider is left alone. Nothing on disk changes.
#[utoipa::path(
    post,
    path = "/api/v1/movies/{id}/subtitles/scan",
    tag = "subtitles",
    params(("id" = i32, Path, description = "Movie id")),
    responses(
        (status = 200, description = "The subtitles after the scan", body = MovieSubtitles),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such movie", body = Problem),
    )
)]
pub async fn scan_subtitles(
    caller: Require<SubtitlesManage>,
    State(state): State<AppState>,
    Path(id): Path<i32>,
) -> Result<Json<MovieSubtitles>, Problem> {
    let movie = load_movie(&state, id).await?;
    ensure_root_folder_access(
        &state,
        &caller,
        Permission::SubtitlesManage,
        movie.root_folder_id,
    )
    .await?;
    scan_movie(&state, &movie).await?;
    movie_subtitles(&state, id).await
}

/// Preference when two files have the same language and kind: the common
/// text format first.
fn extension_rank(name: &str) -> usize {
    let extension = name.rsplit_once('.').map_or("", |(_, e)| e);
    subtitle::EXTENSIONS
        .iter()
        .position(|known| known.eq_ignore_ascii_case(extension))
        .unwrap_or(usize::MAX)
}

/// The subtitle files in the folder of `video`, found by name.
fn sidecars_of(dir: &std::path::Path, relative_video: &str) -> std::io::Result<Vec<Found>> {
    let (folder, video_name) = relative_video
        .rsplit_once('/')
        .map_or(("", relative_video), |(folder, name)| (folder, name));
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir.join(folder))? {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !entry.file_type()?.is_file() {
            continue;
        }
        if let Some(sidecar) = subtitle::parse_sidecar(video_name, &name) {
            found.push(Found {
                language: sidecar.language,
                kind: sidecar.kind,
                relative_path: if folder.is_empty() {
                    name
                } else {
                    format!("{folder}/{name}")
                },
            });
        }
    }
    found.sort_by_key(|f| (extension_rank(&f.relative_path), f.relative_path.clone()));
    Ok(found)
}

/// Records the subtitle files next to every video file of `movie`. Used by
/// adoption and by the scan route.
pub(crate) async fn scan_movie(state: &AppState, movie: &movies::Model) -> Result<(), Problem> {
    let root = root_path(state, movie).await?;
    let Some(dir) = movie_dir(&root, &movie.folder_name) else {
        return Ok(());
    };
    let files: Vec<movie_files::Model> = db::movies::files_of(&state.db, movie.id)
        .await
        .map_err(failed)?;
    let found = tokio::task::spawn_blocking(move || {
        files
            .into_iter()
            .filter(|file| movie_file_path(&dir, &file.relative_path).is_some())
            // A folder that cannot be read keeps what is recorded.
            .filter_map(|file| {
                sidecars_of(&dir, &file.relative_path)
                    .map_err(|error| {
                        tracing::warn!(%error, file = %file.relative_path, "subtitle scan");
                    })
                    .ok()
                    .map(|found| (file.id, found))
            })
            .collect::<Vec<_>>()
    })
    .await
    .map_err(failed)?;
    for (file_id, found) in found {
        db::subtitles::sync_external(&state.db, file_id, &found)
            .await
            .map_err(failed)?;
    }
    Ok(())
}

/// Settings keys (docs/10-configuration.md).
const MINIMUM_SCORE_KEY: &str = "subtitles.minimum_score";
const EXCLUDE_MACHINE_KEY: &str = "subtitles.exclude_machine_translated";
const API_KEY: &str = "subtitles.opensubtitles.api_key";
const USERNAME_KEY: &str = "subtitles.opensubtitles.username";
const PASSWORD_KEY: &str = "subtitles.opensubtitles.password";
/// The provider's last quota answer, written by Unseenarr.
const QUOTA_KEY: &str = "subtitles.opensubtitles.quota";
/// The name stored on a subtitle that a provider delivered.
const PROVIDER: &str = "opensubtitles";
/// The score a candidate needs by default.
pub const DEFAULT_MINIMUM_SCORE: i32 = 60;

fn provider_kind(kind: Kind) -> ProviderKind {
    match kind {
        Kind::Normal => ProviderKind::Normal,
        Kind::Hi => ProviderKind::HearingImpaired,
        Kind::Forced => ProviderKind::Forced,
    }
}

/// The secret from the environment, else the stored one.
async fn stored_secret(state: &AppState, key: &str) -> Result<Option<SecretSetting>, Problem> {
    if let Some(value) = state.settings_overrides.get(key) {
        return Ok(Some(SecretSetting::Set(value.clone())));
    }
    get_secret(&state.db, &state.secrets, key)
        .await
        .map_err(failed)
}

async fn provider_secret(state: &AppState, key: &str) -> Result<Option<Secret>, String> {
    match stored_secret(state, key).await {
        Ok(Some(SecretSetting::Set(secret))) => Ok(Some(secret)),
        Ok(_) => Ok(None),
        Err(_) => Err(format!("could not read {key}")),
    }
}

/// The lowest score a candidate may have to be downloaded.
async fn minimum_score(state: &AppState) -> i32 {
    let stored = match state.settings_overrides.get(MINIMUM_SCORE_KEY) {
        Some(value) => value.expose().trim().parse::<i64>().ok(),
        None => get_i64(&state.db, MINIMUM_SCORE_KEY).await.ok().flatten(),
    };
    stored
        .and_then(|score| i32::try_from(score).ok())
        .unwrap_or(DEFAULT_MINIMUM_SCORE)
        .clamp(0, 100)
}

/// Whether machine and AI translated subtitles are left out.
async fn exclude_machine_translated(state: &AppState) -> bool {
    match state.settings_overrides.get(EXCLUDE_MACHINE_KEY) {
        Some(value) => value.expose().trim().parse::<bool>().ok(),
        None => get_bool(&state.db, EXCLUDE_MACHINE_KEY)
            .await
            .ok()
            .flatten(),
    }
    .unwrap_or(true)
}

/// The quota from the provider's last answer, so a restart does not call it
/// while the quota is used up.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredQuota {
    remaining: u32,
    resets_at: Option<DateTime<Utc>>,
}

async fn stored_quota(state: &AppState) -> Option<Quota> {
    let raw = get_string(&state.db, QUOTA_KEY).await.ok().flatten()?;
    let stored: StoredQuota = serde_json::from_str(&raw).ok()?;
    Some(Quota {
        remaining: stored.remaining,
        resets_at: stored.resets_at,
    })
}

async fn save_quota(state: &AppState, quota: Option<Quota>) {
    let Some(quota) = quota else {
        return;
    };
    let stored = StoredQuota {
        remaining: quota.remaining,
        resets_at: quota.resets_at,
    };
    match serde_json::to_string(&stored) {
        Ok(raw) => {
            if let Err(error) = db::settings::set_string(&state.db, QUOTA_KEY, &raw).await {
                tracing::warn!(%error, "could not store the subtitle quota");
            }
        }
        Err(error) => tracing::warn!(%error, "could not encode the subtitle quota"),
    }
}

/// The provider built from the stored settings. An environment override wins
/// over the table, as for TMDB.
pub(crate) async fn provider(state: &AppState) -> Result<OpenSubtitlesClient, String> {
    let Some(api_key) = provider_secret(state, API_KEY).await? else {
        return Err("the OpenSubtitles API key is not set".to_owned());
    };
    let Some(username) = provider_secret(state, USERNAME_KEY).await? else {
        return Err("the OpenSubtitles username is not set".to_owned());
    };
    let Some(password) = provider_secret(state, PASSWORD_KEY).await? else {
        return Err("the OpenSubtitles password is not set".to_owned());
    };
    Ok(OpenSubtitlesClient::new(
        state.http.clone(),
        &state.opensubtitles_base_url,
        api_key.expose(),
        username.expose(),
        password.expose(),
    )
    .with_min_delay(state.subtitles_min_delay)
    .with_quota(stored_quota(state).await))
}

/// One fetch at a time. Two overlapping fetches would each start from the same
/// stored quota, spend it twice and write the same temporary file.
static FETCH_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// What one fetch did.
#[derive(Debug, Default)]
pub struct Fetch {
    pub downloaded: usize,
    pub failed: usize,
}

/// Searches and downloads the subtitles that one movie still wants. Used
/// after an import. Stops when the quota is used up or the provider refuses
/// the credentials.
pub async fn fetch_movie(state: &AppState, movie_id: i32) -> Result<Fetch, String> {
    let _running = FETCH_LOCK.lock().await;
    let wanted = db::subtitles::wanted(&state.db)
        .await
        .map_err(|error| format!("could not list wanted subtitles: {error}"))?
        .into_iter()
        .filter(|wanted| wanted.movie.id == movie_id)
        .collect();
    fetch(state, wanted).await
}

/// Searches and downloads every wanted subtitle. Used by the schedule. Stops
/// when the quota is used up or the provider refuses the credentials.
pub async fn fetch_wanted(state: &AppState) -> Result<Fetch, String> {
    let _running = FETCH_LOCK.lock().await;
    let wanted = db::subtitles::wanted(&state.db)
        .await
        .map_err(|error| format!("could not list wanted subtitles: {error}"))?;
    fetch(state, wanted).await
}

async fn fetch(state: &AppState, wanted: Vec<db::subtitles::Wanted>) -> Result<Fetch, String> {
    let mut summary = Fetch::default();
    if wanted.is_empty() {
        return Ok(summary);
    }
    let client = provider(state).await?;
    let minimum = minimum_score(state).await;
    let exclude = exclude_machine_translated(state).await;
    let mut hashes: HashMap<i32, Option<String>> = HashMap::new();
    let mut first_error: Option<String> = None;
    for item in wanted {
        let Some(video) = video_path(state, &item).await? else {
            continue;
        };
        if !tokio::fs::try_exists(&video).await.unwrap_or(false) {
            tracing::warn!(
                movie = item.movie.id,
                file = %item.file.relative_path,
                "skipping subtitles, the video file is missing"
            );
            continue;
        }
        let hash = match hashes.get(&item.file.id) {
            Some(hash) => hash.clone(),
            None => {
                let computed = tokio::task::spawn_blocking(move || hash_file(&video))
                    .await
                    .map_err(|error| error.to_string())?
                    .map_err(|error| error.to_string())?;
                hashes.insert(item.file.id, computed.clone());
                computed
            }
        };
        let video_name = item
            .file
            .relative_path
            .rsplit('/')
            .next()
            .unwrap_or(&item.file.relative_path)
            .to_owned();
        let query = SubtitleQuery {
            tmdb_id: Some(item.movie.tmdb_id),
            imdb_id: item.movie.imdb_id.clone(),
            title: item.movie.title.clone(),
            year: Some(item.movie.year),
            languages: vec![item.language.clone()],
            kinds: vec![provider_kind(item.kind)],
            hash,
            file_name: Some(video_name.clone()),
        };
        let candidates = match client.search(&query).await {
            Ok(candidates) => candidates,
            Err(SubtitleError::Unauthorized) => {
                save_quota(state, client.quota()).await;
                return Err("the subtitle provider refused the API key or the login".to_owned());
            }
            Err(error) => {
                tracing::warn!(
                    %error,
                    movie = item.movie.id,
                    language = %item.language,
                    "subtitle search failed"
                );
                summary.failed += 1;
                first_error.get_or_insert_with(|| format!("{error}"));
                continue;
            }
        };
        let target = Match {
            video_name: &video_name,
            by_id: query.tmdb_id.is_some() || query.imdb_id.is_some(),
        };
        let Some((candidate, score)) = subtitle_provider::best(
            &candidates,
            &item.language,
            provider_kind(item.kind),
            target,
            minimum,
            exclude,
        ) else {
            continue;
        };
        let downloaded = match client.download(&candidate.id).await {
            Ok(downloaded) => downloaded,
            Err(SubtitleError::QuotaExhausted { resets_at }) => {
                save_quota(
                    state,
                    Some(Quota {
                        remaining: 0,
                        resets_at: Some(resets_at),
                    }),
                )
                .await;
                break;
            }
            Err(SubtitleError::Unauthorized) => {
                save_quota(state, client.quota()).await;
                return Err("the subtitle provider refused the API key or the login".to_owned());
            }
            Err(error) => {
                tracing::warn!(
                    %error,
                    movie = item.movie.id,
                    language = %item.language,
                    "subtitle download failed"
                );
                summary.failed += 1;
                first_error.get_or_insert_with(|| format!("{error}"));
                continue;
            }
        };
        save_quota(state, downloaded.quota).await;
        let relative = subtitle_relative_path(
            &item.file.relative_path,
            &item.language,
            item.kind,
            &downloaded.extension,
        );
        let Some(dir) = movie_dir_for(state, &item.movie).await? else {
            continue;
        };
        let Some(target) = movie_file_path(&dir, &relative) else {
            summary.failed += 1;
            continue;
        };
        let bytes = downloaded.bytes;
        let written_path = target.clone();
        let written = tokio::task::spawn_blocking(move || write_subtitle(&target, &bytes))
            .await
            .map_err(|error| error.to_string())?
            .map_err(|error| error.to_string())?;
        if !written {
            continue;
        }
        let recorded = db::subtitles::insert_provider(
            &state.db,
            db::subtitles::Downloaded {
                movie_file_id: item.file.id,
                language: item.language.clone(),
                kind: item.kind,
                relative_path: relative,
                provider: PROVIDER.to_owned(),
                provider_id: candidate.id.clone(),
                score,
            },
        )
        .await;
        let recorded = match recorded {
            Ok(recorded) => recorded,
            Err(error) => {
                if let Err(remove) = tokio::fs::remove_file(&written_path).await {
                    tracing::warn!(%remove, "could not remove a subtitle that has no row");
                }
                return Err(format!("could not record the subtitle: {error}"));
            }
        };
        if recorded {
            summary.downloaded += 1;
        }
    }
    if summary.failed > 0 {
        return Err(format!(
            "{} subtitle(s) failed: {}",
            summary.failed,
            first_error.unwrap_or_default()
        ));
    }
    Ok(summary)
}

/// The folder of a movie, when it is on a valid path.
async fn movie_dir_for(state: &AppState, movie: &movies::Model) -> Result<Option<PathBuf>, String> {
    let root = db::root_folders::find(&state.db, movie.root_folder_id)
        .await
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "the movie's root folder does not exist".to_owned())?;
    Ok(movie_dir(&root.path, &movie.folder_name))
}

async fn video_path(
    state: &AppState,
    wanted: &db::subtitles::Wanted,
) -> Result<Option<PathBuf>, String> {
    Ok(movie_dir_for(state, &wanted.movie)
        .await?
        .and_then(|dir| movie_file_path(&dir, &wanted.file.relative_path)))
}

/// The name of a downloaded subtitle (docs/09-filesystem.md): the video's base
/// name, the language, the kind when it is not normal, and the extension.
fn subtitle_relative_path(video: &str, language: &str, kind: Kind, extension: &str) -> String {
    let (folder, name) = video
        .rsplit_once('/')
        .map_or(("", video), |(folder, name)| (folder, name));
    let base = name.rsplit_once('.').map_or(name, |(base, _)| base);
    let suffix = match kind {
        Kind::Normal => "",
        Kind::Hi => ".hi",
        Kind::Forced => ".forced",
    };
    let file = format!("{base}.{language}{suffix}.{extension}");
    if folder.is_empty() {
        file
    } else {
        format!("{folder}/{file}")
    }
}

/// Writes a subtitle through a temporary file and a rename, so a media server
/// never sees a half file. `false` when the target name exists: a subtitle is
/// never overwritten.
fn write_subtitle(target: &FsPath, bytes: &[u8]) -> std::io::Result<bool> {
    if target.exists() {
        return Ok(false);
    }
    let dir = target
        .parent()
        .ok_or_else(|| std::io::Error::other("a subtitle without a folder"))?;
    let name = target
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| std::io::Error::other("a subtitle without a name"))?;
    let temp = dir.join(format!(".{name}.tmp"));
    std::fs::write(&temp, bytes)?;
    std::fs::rename(&temp, target)?;
    Ok(true)
}
