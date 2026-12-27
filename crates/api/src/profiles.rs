//! Quality profiles (docs/07-release-scoring.md, "Quality profile").

use std::collections::{BTreeSet, HashMap};

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use db::entities::quality_profiles;
use db::profiles::{FormatScore, ProfileError, ProfileFormatScore as StoredFormatScore, Values};
use sea_orm::ConnectionTrait;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::json;
use unseenarr_core::profile::{self, Item, Profile};
use unseenarr_core::quality::{Quality, SizeLimits};
use unseenarr_core::scoring::ProtocolPreference;
use utoipa::ToSchema;

use crate::AppState;
use crate::access::{ProfilesManage, ProfilesRead, Require};
use crate::audit::{Actor, Changes, ClientIp, Event, record};
use crate::error::Problem;

/// One entry of the ordered list, lowest quality first.
#[derive(Clone, Serialize, Deserialize, ToSchema)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ProfileItem {
    #[serde(rename_all = "camelCase")]
    Quality { quality_id: i32, allowed: bool },
    /// Qualities that count as equal. The id is 1000 or more.
    #[serde(rename_all = "camelCase")]
    Group {
        id: i32,
        name: String,
        quality_ids: Vec<i32>,
        allowed: bool,
    },
}

impl From<Item> for ProfileItem {
    fn from(item: Item) -> Self {
        match item {
            Item::Quality {
                quality_id,
                allowed,
            } => Self::Quality {
                quality_id,
                allowed,
            },
            Item::Group {
                id,
                name,
                quality_ids,
                allowed,
            } => Self::Group {
                id,
                name,
                quality_ids,
                allowed,
            },
        }
    }
}

impl From<ProfileItem> for Item {
    fn from(item: ProfileItem) -> Self {
        match item {
            ProfileItem::Quality {
                quality_id,
                allowed,
            } => Self::Quality {
                quality_id,
                allowed,
            },
            ProfileItem::Group {
                id,
                name,
                quality_ids,
                allowed,
            } => Self::Group {
                id,
                name,
                quality_ids,
                allowed,
            },
        }
    }
}

/// One custom format and the score this profile assigns to it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProfileFormatScore {
    custom_format_id: i32,
    name: String,
    score: i32,
}

impl From<StoredFormatScore> for ProfileFormatScore {
    fn from(entry: StoredFormatScore) -> Self {
        Self {
            custom_format_id: entry.custom_format_id,
            name: entry.name,
            score: entry.score,
        }
    }
}

/// A score assignment sent when creating or updating a profile.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct FormatScoreInput {
    custom_format_id: i32,
    score: i32,
}

/// Size limits a profile sets for one quality. A quality without an entry
/// uses the shared limits of its media kind.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ProfileQualitySize {
    pub(crate) quality_id: i32,
    pub(crate) min_size: f64,
    pub(crate) preferred_size: Option<f64>,
    pub(crate) max_size: Option<f64>,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct QualityProfile {
    id: i32,
    name: String,
    /// `movie` or `show`. A name is unique within one kind, and a profile
    /// scores only custom formats of its own kind.
    media_kind: String,
    /// A better release replaces an existing file until the cutoff.
    upgrade_allowed: bool,
    /// The id of an allowed quality or group at which upgrades stop.
    cutoff: i32,
    items: Vec<ProfileItem>,
    /// `any`, `original` or a language code.
    language: String,
    min_format_score: i32,
    cutoff_format_score: i32,
    min_upgrade_format_score: i32,
    /// Protocol preference of this profile, or absent to inherit the global
    /// `scoring.protocol_preference` setting.
    protocol_preference: Option<String>,
    /// Every custom format, ordered by name, with its score for this profile.
    format_scores: Vec<ProfileFormatScore>,
    /// Size limits this profile sets. A quality absent from this list uses
    /// the shared limits of the profile's media kind.
    quality_sizes: Vec<ProfileQualitySize>,
    created_at: String,
    updated_at: String,
}

fn into_response(
    model: quality_profiles::Model,
    format_scores: Vec<StoredFormatScore>,
) -> Result<QualityProfile, Problem> {
    let quality_sizes = stored_quality_sizes(model.quality_sizes.as_ref());
    let items: Vec<Item> = serde_json::from_value(model.items).map_err(failed)?;
    Ok(QualityProfile {
        id: model.id,
        name: model.name,
        media_kind: model.media_kind,
        upgrade_allowed: model.upgrade_allowed,
        cutoff: model.cutoff_quality_id,
        items: items.into_iter().map(Into::into).collect(),
        language: model.language,
        min_format_score: model.min_format_score,
        cutoff_format_score: model.cutoff_format_score,
        min_upgrade_format_score: model.min_upgrade_format_score,
        protocol_preference: model.protocol_preference,
        format_scores: format_scores.into_iter().map(Into::into).collect(),
        quality_sizes,
        created_at: model.created_at,
        updated_at: model.updated_at,
    })
}

fn default_true() -> bool {
    true
}

fn default_media_kind() -> String {
    db::profiles::MOVIE.to_owned()
}

fn default_language() -> String {
    profile::LANGUAGE_ANY.to_owned()
}

fn default_min_upgrade() -> i32 {
    1
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NewQualityProfile {
    name: String,
    /// `movie` or `show`. Defaults to `movie`.
    #[serde(default = "default_media_kind")]
    media_kind: String,
    #[serde(default = "default_true")]
    upgrade_allowed: bool,
    cutoff: i32,
    items: Vec<ProfileItem>,
    #[serde(default = "default_language")]
    language: String,
    #[serde(default)]
    min_format_score: i32,
    #[serde(default)]
    cutoff_format_score: i32,
    #[serde(default = "default_min_upgrade")]
    min_upgrade_format_score: i32,
    /// Protocol preference of the new profile. Absent inherits the global
    /// `scoring.protocol_preference` setting.
    #[serde(default)]
    protocol_preference: Option<String>,
    #[serde(default)]
    format_scores: Vec<FormatScoreInput>,
    /// Size limits this profile sets. Absent or empty uses the shared limits.
    #[serde(default)]
    quality_sizes: Vec<ProfileQualitySize>,
}

impl NewQualityProfile {
    /// A profile sent through the Radarr compatibility API.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_compat(
        name: String,
        upgrade_allowed: bool,
        cutoff: i32,
        items: Vec<Item>,
        language: String,
        min_format_score: i32,
        cutoff_format_score: i32,
        min_upgrade_format_score: i32,
        format_scores: Vec<(i32, i32)>,
    ) -> Self {
        Self {
            name,
            media_kind: db::profiles::MOVIE.to_owned(),
            upgrade_allowed,
            cutoff,
            items: items.into_iter().map(Into::into).collect(),
            language,
            min_format_score,
            cutoff_format_score,
            min_upgrade_format_score,
            protocol_preference: None,
            format_scores: format_scores
                .into_iter()
                .map(|(custom_format_id, score)| FormatScoreInput {
                    custom_format_id,
                    score,
                })
                .collect(),
            quality_sizes: Vec::new(),
        }
    }
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct QualityProfilePatch {
    name: Option<String>,
    upgrade_allowed: Option<bool>,
    cutoff: Option<i32>,
    items: Option<Vec<ProfileItem>>,
    language: Option<String>,
    min_format_score: Option<i32>,
    cutoff_format_score: Option<i32>,
    min_upgrade_format_score: Option<i32>,
    /// Protocol preference of this profile. Absent keeps the stored value;
    /// `null` clears it back to inheriting the global setting.
    #[serde(default, deserialize_with = "nullable_preference")]
    #[schema(value_type = Option<String>, nullable = true)]
    protocol_preference: Option<Option<String>>,
    /// Replaces all custom format scores on this profile when provided.
    format_scores: Option<Vec<FormatScoreInput>>,
    /// Size limits this profile sets. Absent keeps the stored sizes; `null`
    /// or an empty list clears them back to the shared limits.
    #[serde(default, deserialize_with = "nullable_quality_sizes")]
    #[schema(value_type = Option<Vec<ProfileQualitySize>>, nullable = true)]
    quality_sizes: Option<Option<Vec<ProfileQualitySize>>>,
}

/// Tells an absent field (`None`) from a `null` one (`Some(None)`).
fn nullable_preference<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(deserializer).map(Some)
}

/// Tells an absent size list from a `null` one.
fn nullable_quality_sizes<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Option<Vec<ProfileQualitySize>>>, D::Error> {
    Option::<Vec<ProfileQualitySize>>::deserialize(deserializer).map(Some)
}

fn failed(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "quality profiles");
    Problem::internal()
}

fn profile_error(error: ProfileError) -> Problem {
    match error {
        ProfileError::NotFound => Problem::not_found(),
        ProfileError::NameTaken => {
            Problem::conflict("name_taken", "A quality profile has this name")
        }
        ProfileError::InUse => Problem::conflict(
            "profile_in_use",
            "A movie or show uses this quality profile; change it first",
        ),
        ProfileError::FormatKindMismatch => Problem::validation(
            "formatScores",
            "must reference custom formats of the same media kind as the profile",
        ),
        ProfileError::UnknownCustomFormat => {
            Problem::validation("formatScores", "must reference existing custom formats")
        }
        ProfileError::Db(error) => failed(error),
    }
}

fn checked_quality_sizes(
    media_kind: &str,
    sizes: Vec<ProfileQualitySize>,
) -> Result<Option<serde_json::Value>, Problem> {
    let mut seen = BTreeSet::new();
    let mut normalized = Vec::with_capacity(sizes.len());
    for entry in sizes {
        let Some(quality) = Quality::from_id(entry.quality_id) else {
            return Err(Problem::validation(
                "qualitySizes",
                &format!("contains an unknown quality {}", entry.quality_id),
            ));
        };
        if media_kind == db::profiles::SHOW && !quality.is_tv() {
            return Err(Problem::validation(
                "qualitySizes",
                &format!(
                    "a show profile may not set sizes for the movie-only quality {}",
                    quality.name()
                ),
            ));
        }
        if !seen.insert(entry.quality_id) {
            return Err(Problem::validation(
                "qualitySizes",
                &format!("quality {} appears twice", quality.name()),
            ));
        }
        let limits = SizeLimits {
            min: entry.min_size,
            preferred: entry.preferred_size,
            max: entry.max_size,
        };
        if let Err(error) = limits.validate() {
            return Err(Problem::validation(
                "qualitySizes",
                &format!("{}: {}", quality.name(), error.message),
            ));
        }
        normalized.push(entry);
    }
    normalized.sort_by_key(|entry| Quality::from_id(entry.quality_id));
    if normalized.is_empty() {
        return Ok(None);
    }
    serde_json::to_value(normalized).map(Some).map_err(failed)
}

/// Size limits stored on a profile, or an empty list when the profile uses
/// the shared limits or the stored value is unreadable.
pub(crate) fn stored_quality_sizes(value: Option<&serde_json::Value>) -> Vec<ProfileQualitySize> {
    let Some(value) = value else {
        return Vec::new();
    };
    match serde_json::from_value::<Vec<ProfileQualitySize>>(value.clone()) {
        Ok(sizes) => sizes,
        Err(error) => {
            tracing::warn!(
                %error,
                "stored profile quality sizes are unreadable; using shared sizes"
            );
            Vec::new()
        }
    }
}

/// The shared limits with the profile's own sizes laid over them.
pub(crate) fn effective_size_limits(
    shared: Vec<db::entities::quality_definitions::Model>,
    overrides: &[ProfileQualitySize],
) -> HashMap<Quality, SizeLimits> {
    let mut limits: HashMap<Quality, SizeLimits> = shared
        .into_iter()
        .filter_map(|row| {
            let quality = Quality::from_id(row.quality_id)?;
            Some((
                quality,
                SizeLimits {
                    min: row.min_size,
                    preferred: row.preferred_size,
                    max: row.max_size,
                },
            ))
        })
        .collect();
    for entry in overrides {
        if let Some(quality) = Quality::from_id(entry.quality_id) {
            limits.insert(
                quality,
                SizeLimits {
                    min: entry.min_size,
                    preferred: entry.preferred_size,
                    max: entry.max_size,
                },
            );
        }
    }
    limits
}

/// Checks the rules and turns the profile into what the database stores.
pub(crate) fn checked(mut profile: NewQualityProfile) -> Result<Values, Problem> {
    profile.name = profile.name.trim().to_owned();
    if let Some(preference) = profile.protocol_preference.as_deref()
        && ProtocolPreference::parse(preference).is_none()
    {
        return Err(Problem::validation(
            "protocolPreference",
            "must be one of none, prefer_usenet, prefer_torrent, only_usenet, only_torrent",
        ));
    }
    if !matches!(
        profile.media_kind.as_str(),
        db::profiles::MOVIE | db::profiles::SHOW
    ) {
        return Err(Problem::validation(
            "mediaKind",
            "must be `movie` or `show`",
        ));
    }
    let quality_sizes = checked_quality_sizes(
        &profile.media_kind,
        std::mem::take(&mut profile.quality_sizes),
    )?;
    let items: Vec<Item> = profile.items.into_iter().map(Into::into).collect();
    if profile.media_kind == db::profiles::SHOW {
        let tv_only = items.iter().all(|item| match item {
            Item::Quality { quality_id, .. } => {
                unseenarr_core::quality::Quality::from_id(*quality_id)
                    .is_some_and(|quality| quality.is_tv())
            }
            Item::Group { quality_ids, .. } => quality_ids.iter().all(|id| {
                unseenarr_core::quality::Quality::from_id(*id)
                    .is_some_and(|quality| quality.is_tv())
            }),
        });
        if !tv_only {
            return Err(Problem::validation(
                "items",
                "a show profile may allow only TV qualities",
            ));
        }
    }
    profile::validate(&Profile {
        name: profile.name.clone(),
        items: items.clone(),
        cutoff_quality_id: profile.cutoff,
        language: profile.language.clone(),
        min_format_score: profile.min_format_score,
        cutoff_format_score: profile.cutoff_format_score,
        min_upgrade_format_score: profile.min_upgrade_format_score,
    })
    .map_err(|(field, message)| Problem::validation(field, &message))?;
    let mut seen = BTreeSet::new();
    let mut format_scores = Vec::new();
    for entry in profile.format_scores {
        if !seen.insert(entry.custom_format_id) {
            return Err(Problem::validation(
                "formatScores",
                "each custom format may appear at most once",
            ));
        }
        format_scores.push(FormatScore {
            custom_format_id: entry.custom_format_id,
            score: entry.score,
        });
    }
    Ok(Values {
        name: profile.name,
        media_kind: profile.media_kind,
        upgrade_allowed: profile.upgrade_allowed,
        cutoff_quality_id: profile.cutoff,
        items: serde_json::to_value(items).map_err(failed)?,
        language: profile.language,
        min_format_score: profile.min_format_score,
        cutoff_format_score: profile.cutoff_format_score,
        min_upgrade_format_score: profile.min_upgrade_format_score,
        protocol_preference: profile.protocol_preference,
        quality_sizes,
        format_scores,
    })
}

async fn load(db: &impl ConnectionTrait, id: i32) -> Result<quality_profiles::Model, Problem> {
    db::profiles::find(db, id)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)
}

async fn load_response(
    db: &impl ConnectionTrait,
    model: quality_profiles::Model,
) -> Result<QualityProfile, Problem> {
    let scores = db::profiles::format_scores(db, model.id)
        .await
        .map_err(failed)?;
    into_response(model, scores)
}

/// Every quality profile, ordered by name.
#[utoipa::path(
    get,
    path = "/api/v1/quality-profiles",
    tag = "profiles",
    responses(
        (status = 200, description = "The profiles", body = Vec<QualityProfile>),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn list_profiles(
    _: Require<ProfilesRead>,
    State(state): State<AppState>,
) -> Result<Json<Vec<QualityProfile>>, Problem> {
    let mut profiles = db::profiles::list_for_kind(&state.db, db::profiles::MOVIE)
        .await
        .map_err(failed)?;
    profiles.extend(
        db::profiles::list_for_kind(&state.db, db::profiles::SHOW)
            .await
            .map_err(failed)?,
    );
    profiles.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
    let ids: Vec<i32> = profiles.iter().map(|profile| profile.id).collect();
    let mut scores_map = db::profiles::format_scores_for_profiles(&state.db, &ids)
        .await
        .map_err(failed)?;
    profiles
        .into_iter()
        .map(|model| {
            let scores = scores_map.remove(&model.id).unwrap_or_default();
            into_response(model, scores)
        })
        .collect::<Result<_, _>>()
        .map(Json)
}

/// One quality profile.
#[utoipa::path(
    get,
    path = "/api/v1/quality-profiles/{id}",
    tag = "profiles",
    params(("id" = i32, Path, description = "Profile id")),
    responses(
        (status = 200, description = "The profile", body = QualityProfile),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such profile", body = Problem),
    )
)]
pub async fn get_profile(
    _: Require<ProfilesRead>,
    State(state): State<AppState>,
    Path(id): Path<i32>,
) -> Result<Json<QualityProfile>, Problem> {
    let model = load(&state.db, id).await?;
    load_response(&state.db, model).await.map(Json)
}

/// Creates a quality profile. The cutoff must be an allowed quality or group
/// of the profile.
#[utoipa::path(
    post,
    path = "/api/v1/quality-profiles",
    tag = "profiles",
    request_body = NewQualityProfile,
    responses(
        (status = 201, description = "The new profile", body = QualityProfile),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 409, description = "The name is taken", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn create_profile(
    caller: Require<ProfilesManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<NewQualityProfile>,
) -> Result<(StatusCode, Json<QualityProfile>), Problem> {
    let created = db::profiles::create(&state.db, checked(body)?)
        .await
        .map_err(profile_error)?;
    let event = Event::new("quality_profile.created")
        .target("quality_profile", created.id)
        .data(json!({ "name": created.name }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok((
        StatusCode::CREATED,
        Json(load_response(&state.db, created).await?),
    ))
}

/// Changes a quality profile. The result must satisfy the same rules as a
/// new profile.
#[utoipa::path(
    patch,
    path = "/api/v1/quality-profiles/{id}",
    tag = "profiles",
    params(("id" = i32, Path, description = "Profile id")),
    request_body = QualityProfilePatch,
    responses(
        (status = 200, description = "The changed profile", body = QualityProfile),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such profile", body = Problem),
        (status = 409, description = "The name is taken", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn update_profile(
    caller: Require<ProfilesManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path(id): Path<i32>,
    Json(body): Json<QualityProfilePatch>,
) -> Result<Json<QualityProfile>, Problem> {
    let txn = db::begin_immediate(&state.db).await.map_err(failed)?;
    let result: Result<(QualityProfile, QualityProfile), Problem> = async {
        let model = load(&txn, id).await?;
        let before = load_response(&txn, model).await?;
        let merged = NewQualityProfile {
            name: body.name.unwrap_or_else(|| before.name.clone()),
            media_kind: before.media_kind.clone(),
            upgrade_allowed: body.upgrade_allowed.unwrap_or(before.upgrade_allowed),
            cutoff: body.cutoff.unwrap_or(before.cutoff),
            items: body.items.unwrap_or_else(|| before.items.clone()),
            language: body.language.unwrap_or_else(|| before.language.clone()),
            min_format_score: body.min_format_score.unwrap_or(before.min_format_score),
            cutoff_format_score: body
                .cutoff_format_score
                .unwrap_or(before.cutoff_format_score),
            min_upgrade_format_score: body
                .min_upgrade_format_score
                .unwrap_or(before.min_upgrade_format_score),
            protocol_preference: match body.protocol_preference {
                Some(preference) => preference,
                None => before.protocol_preference.clone(),
            },
            quality_sizes: match body.quality_sizes {
                Some(Some(sizes)) => sizes,
                Some(None) => Vec::new(),
                None => before.quality_sizes.clone(),
            },
            format_scores: body.format_scores.unwrap_or_else(|| {
                before
                    .format_scores
                    .iter()
                    .filter(|entry| entry.score != 0)
                    .map(|entry| FormatScoreInput {
                        custom_format_id: entry.custom_format_id,
                        score: entry.score,
                    })
                    .collect()
            }),
        };
        let updated = db::profiles::update_in(&txn, id, checked(merged)?)
            .await
            .map_err(profile_error)?;
        let after = load_response(&txn, updated).await?;
        Ok((before, after))
    }
    .await;
    let (before, after) = match result {
        Ok(pair) => {
            txn.commit().await.map_err(failed)?;
            pair
        }
        Err(problem) => {
            if let Err(error) = txn.rollback().await {
                tracing::error!(%error, "rollback profile update");
            }
            return Err(problem);
        }
    };
    let changed = Changes::new()
        .field("name", &before.name, &after.name)
        .field(
            "upgradeAllowed",
            before.upgrade_allowed,
            after.upgrade_allowed,
        )
        .field("cutoff", before.cutoff, after.cutoff)
        .field("items", &before.items, &after.items)
        .field("language", &before.language, &after.language)
        .field(
            "minFormatScore",
            before.min_format_score,
            after.min_format_score,
        )
        .field(
            "cutoffFormatScore",
            before.cutoff_format_score,
            after.cutoff_format_score,
        )
        .field(
            "minUpgradeFormatScore",
            before.min_upgrade_format_score,
            after.min_upgrade_format_score,
        )
        .field(
            "protocolPreference",
            &before.protocol_preference,
            &after.protocol_preference,
        )
        .field("formatScores", &before.format_scores, &after.format_scores)
        .field("qualitySizes", &before.quality_sizes, &after.quality_sizes);
    let event = Event::new("quality_profile.updated")
        .target("quality_profile", id)
        .data(changed.into_data());
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(Json(after))
}

/// Deletes a quality profile that no movie or show uses.
#[utoipa::path(
    delete,
    path = "/api/v1/quality-profiles/{id}",
    tag = "profiles",
    params(("id" = i32, Path, description = "Profile id")),
    responses(
        (status = 204, description = "Deleted"),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such profile", body = Problem),
        (status = 409, description = "A movie or show uses the profile", body = Problem),
    )
)]
pub async fn delete_profile(
    caller: Require<ProfilesManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path(id): Path<i32>,
) -> Result<StatusCode, Problem> {
    let current = load(&state.db, id).await?;
    db::profiles::delete(&state.db, id)
        .await
        .map_err(profile_error)?;
    let event = Event::new("quality_profile.deleted")
        .target("quality_profile", id)
        .data(json!({ "name": current.name }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(StatusCode::NO_CONTENT)
}
