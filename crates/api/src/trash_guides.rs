//! TRaSH guides: browse, apply and sync (docs/08-integrations.md, issue #130).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Debug;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use db::custom_formats::CustomFormatError;
use db::entities::{custom_formats, quality_profiles, trash_guide_items};
use db::profiles::{FormatScore, ProfileError};
use sea_orm::{ConnectionTrait, EntityTrait};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use unseenarr_core::custom_format::{CustomFormat, MediaKind, Specification};
use unseenarr_core::profile::{self as core_profile, GROUP_ID_MIN, Item};
use unseenarr_core::quality::{Quality, SizeLimits};
use unseenarr_core::trash::{self, GuideCustomFormat, GuideProfile, Kind, QualitySize};
use utoipa::ToSchema;

use crate::AppState;
use crate::access::{ProfilesManage, ProfilesRead, Require, SystemTasks};
use crate::audit::{Actor, ClientIp, Event, record};
use crate::error::Problem;
use crate::profiles::ProfileQualitySize;

pub const SYNC_TASK: &str = "trash.sync";
pub const SYNC_INTERVAL_KEY: &str = "trash.sync_interval_hours";
const LAST_SYNC_KEY: &str = "trash.last_sync_at";
const ETAG_KEY: &str = "trash.etag";
const COMMIT_KEY: &str = "trash.commit";
/// The largest guide archive downloaded.
const MAX_ARCHIVE_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct GuideItem {
    id: i32,
    kind: String,
    /// `movie` or `show`: which guide the item belongs to.
    media_kind: String,
    trash_id: String,
    name: String,
    description: Option<String>,
    /// The item's page in the TRaSH guides, when the guide JSON carries one.
    trash_url: Option<String>,
    /// `not_applied`, `applied`, `synced`, `update_available` or `changed_locally`.
    state: String,
    keep_in_sync: bool,
    guide_commit: String,
    updated_at: String,
    /// The guide content in the same shape as `currentLocal`, present only
    /// for `update_available` items so the browser can diff the change.
    #[schema(value_type = Object)]
    guide_data: Option<Value>,
    /// The snapshot taken when the item was last applied, when present.
    #[schema(value_type = Object)]
    applied_local: Option<Value>,
    /// The current local object, present only for `changed_locally` and
    /// `update_available` items so the browser can diff it.
    #[schema(value_type = Object)]
    current_local: Option<Value>,
}

/// The guide items plus when they were last synced successfully.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct GuideList {
    items: Vec<GuideItem>,
    /// The last completed sync (scheduled or manual), or `null` before the
    /// first one finishes.
    last_sync_at: Option<String>,
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ApplyItem {
    kind: String,
    trash_id: String,
    #[serde(default)]
    keep_in_sync: bool,
    /// For a `quality_profile` item: write the guide profile onto this
    /// existing local profile instead of creating the guide's profile.
    /// Ignored items still create or update by guide trash id linkage.
    #[serde(default)]
    target_profile_id: Option<i32>,
    /// `movie` (the default) or `show`.
    #[serde(default)]
    media_kind: Option<String>,
    /// Overwrite local edits instead of skipping a `changed_locally` item
    /// with the guide version. Only an explicit apply sets this; the sync
    /// re-apply never does, so a sync still never overwrites local edits.
    #[serde(default)]
    force: bool,
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ApplyRequest {
    items: Vec<ApplyItem>,
    #[serde(default)]
    dry_run: bool,
}

/// One quality size a quality-size change sets.
#[derive(Serialize, Clone, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SizeChange {
    quality_id: i32,
    name: String,
    old_min: f64,
    old_preferred: Option<f64>,
    old_max: Option<f64>,
    new_min: f64,
    new_preferred: Option<f64>,
    new_max: Option<f64>,
}

/// One custom format score a profile change sets.
#[derive(Serialize, Clone, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ScoreChange {
    trash_id: String,
    name: String,
    /// The score in the target profile before the change; `null` when the
    /// profile or the format did not exist yet.
    old_score: Option<i32>,
    new_score: i32,
}

#[derive(Serialize, Clone, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AppliedChange {
    kind: String,
    /// `movie` or `show`: which guide the item belongs to. The same trash
    /// id may exist once per kind, so a change is identified by all three.
    media_kind: String,
    trash_id: String,
    name: String,
    /// `create`, `update` or `skip`.
    action: String,
    reason: Option<String>,
    /// Every score this change sets that differs from the current one.
    score_changes: Vec<ScoreChange>,
    /// Every quality size this change sets that differs from the current
    /// one (only on quality-size changes).
    size_changes: Vec<SizeChange>,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ApplyResult {
    dry_run: bool,
    changes: Vec<AppliedChange>,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SyncResult {
    pub(crate) commit: String,
    changed: bool,
    added: usize,
    updated: usize,
    removed: usize,
    pub(crate) applied: Vec<AppliedChange>,
}

fn failed(error: impl Debug) -> Problem {
    tracing::error!(error = ?error, "trash guides");
    Problem::internal()
}

fn unavailable(detail: impl ToString) -> Problem {
    let mut problem = Problem::new(
        StatusCode::BAD_GATEWAY,
        "trash_guides_unavailable",
        "The TRaSH guide download failed",
    );
    problem.detail = Some(detail.to_string());
    problem
}

// ---------------------------------------------------------------------------
// Snapshots

#[derive(Serialize, Deserialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
struct ProfileSnapshot {
    name: String,
    upgrade_allowed: bool,
    cutoff: i32,
    items: Vec<Item>,
    language: String,
    min_format_score: i32,
    cutoff_format_score: i32,
    min_upgrade_format_score: i32,
    /// Custom format trash id to score.
    format_scores: BTreeMap<String, i32>,
    /// Size limits the profile sets, or absent to use the shared limits.
    #[serde(skip_serializing_if = "Option::is_none")]
    quality_sizes: Option<Vec<ProfileQualitySize>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SizeRow {
    quality_id: i32,
    min: f64,
    preferred: Option<f64>,
    max: Option<f64>,
}

/// The quality a guide item names, in the naming of its tree. The Sonarr
/// tree says `Bluray-1080p Remux` where the Radarr tree says `Remux-1080p`;
/// both resolve to the stored Radarr id, and the Sonarr compat layer maps
/// that id back to Sonarr's on output. An unknown name in the tree's own
/// naming is an error in the caller, never a guess at the other tree.
fn quality_by_name(name: &str, media_kind: &str) -> Option<Quality> {
    let wanted = name.trim();
    Quality::ALL.iter().copied().find(|quality| {
        if media_kind == db::profiles::SHOW {
            quality
                .sonarr_name()
                .is_some_and(|candidate| candidate.eq_ignore_ascii_case(wanted))
        } else {
            quality.name().eq_ignore_ascii_case(wanted)
        }
    })
}

fn cf_snapshot(row: &custom_formats::Model) -> Value {
    let Ok(specifications) =
        serde_json::from_value::<Vec<Specification>>(row.specifications.clone())
    else {
        return Value::Null;
    };
    serde_json::to_value(CustomFormat {
        include_custom_format_when_renaming: row.include_when_renaming,
        name: row.name.clone(),
        kind: MediaKind::parse(&row.media_kind).unwrap_or_default(),
        specifications,
    })
    .unwrap_or(Value::Null)
}

type SizeRows<'a> = HashMap<(String, String), &'a trash_guide_items::Model>;

fn size_rows(rows: &[trash_guide_items::Model]) -> SizeRows<'_> {
    rows.iter()
        .filter(|item| item.kind == trash::QUALITY_SIZE)
        .map(|item| ((item.media_kind.clone(), item.trash_id.clone()), item))
        .collect()
}

fn referenced_size<'a>(
    guide: &GuideProfile,
    size_rows: &SizeRows<'a>,
    media_kind: &str,
) -> Option<&'a trash_guide_items::Model> {
    guide
        .trash_quality_definition
        .values()
        .find_map(|trash_id| {
            size_rows
                .get(&(media_kind.to_owned(), trash_id.clone()))
                .copied()
        })
}

fn guide_quality_sizes(
    guide: &GuideProfile,
    size_rows: &SizeRows<'_>,
    media_kind: &str,
) -> Result<Option<Vec<ProfileQualitySize>>, String> {
    if guide.trash_quality_definition.is_empty() {
        return Ok(None);
    }
    let Some(row) = referenced_size(guide, size_rows, media_kind) else {
        return Ok(None);
    };
    let size = serde_json::from_value::<QualitySize>(row.data.clone())
        .map_err(|_| "invalid quality size guide item".to_owned())?;
    let mut seen = HashSet::new();
    let mut sizes = Vec::new();
    for entry in &size.qualities {
        let Some(quality) = quality_by_name(&entry.quality, media_kind) else {
            continue;
        };
        if !seen.insert(quality) {
            return Err(format!("duplicate quality size for {}", quality.name()));
        }
        let limits = SizeLimits {
            min: entry.min,
            preferred: entry.preferred,
            max: entry.max,
        };
        if limits.validate().is_err() {
            return Err("invalid quality size limits".to_owned());
        }
        sizes.push(ProfileQualitySize {
            quality_id: quality.id(),
            min_size: entry.min,
            preferred_size: entry.preferred,
            max_size: entry.max,
        });
    }
    sizes.sort_by_key(|entry| Quality::from_id(entry.quality_id));
    Ok((!sizes.is_empty()).then_some(sizes))
}

fn guide_profile(
    guide: &GuideProfile,
    formats: &HashMap<String, GuideCustomFormat>,
    media_kind: &str,
    size_rows: &SizeRows<'_>,
) -> Result<ProfileSnapshot, String> {
    let mut items = Vec::new();
    let mut next_group = GROUP_ID_MIN;
    let mut cutoff = None;
    for entry in &guide.items {
        match &entry.items {
            Some(members) => {
                let quality_ids = members
                    .iter()
                    .map(|name| {
                        quality_by_name(name, media_kind)
                            .map(|quality| quality.id())
                            .ok_or_else(|| format!("unknown quality {name}"))
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                let id = next_group;
                next_group += 1;
                if entry.name == guide.cutoff {
                    cutoff = Some(id);
                }
                items.push(Item::Group {
                    id,
                    name: entry.name.clone(),
                    quality_ids,
                    allowed: entry.allowed,
                });
            }
            None => {
                let quality = quality_by_name(&entry.name, media_kind)
                    .ok_or_else(|| format!("unknown quality {}", entry.name))?;
                if entry.name == guide.cutoff {
                    cutoff = Some(quality.id());
                }
                items.push(Item::Quality {
                    quality_id: quality.id(),
                    allowed: entry.allowed,
                });
            }
        }
    }
    let cutoff = cutoff.ok_or("cutoff is not an item of the profile")?;
    let language = if guide.language.eq_ignore_ascii_case("original") {
        core_profile::LANGUAGE_ORIGINAL
    } else {
        core_profile::LANGUAGE_ANY
    };
    let mut format_scores = BTreeMap::new();
    for trash_id in guide.format_items.values() {
        if let Some(format) = formats.get(trash_id) {
            format_scores.insert(trash_id.clone(), format.score_for(guide));
        }
    }
    Ok(ProfileSnapshot {
        name: guide.name.clone(),
        upgrade_allowed: guide.upgrade_allowed,
        cutoff,
        items,
        language: language.to_owned(),
        min_format_score: guide.min_format_score,
        cutoff_format_score: guide.cutoff_format_score,
        min_upgrade_format_score: guide.min_upgrade_format_score,
        format_scores,
        quality_sizes: guide_quality_sizes(guide, size_rows, media_kind)?,
    })
}

async fn local_profile(
    db_conn: &impl ConnectionTrait,
    row: &db::entities::quality_profiles::Model,
    keys: &[String],
) -> Result<ProfileSnapshot, Problem> {
    let items: Vec<Item> = serde_json::from_value(row.items.clone()).map_err(failed)?;
    let formats = db::custom_formats::list_for_kind(db_conn, &row.media_kind)
        .await
        .map_err(failed)?;
    let scores = db::profiles::format_scores(db_conn, row.id)
        .await
        .map_err(failed)?;
    let format_scores = keys
        .iter()
        .map(|key| {
            let score = formats
                .iter()
                .find(|format| format.trash_id.as_deref() == Some(key.as_str()))
                .and_then(|format| {
                    scores
                        .iter()
                        .find(|score| score.custom_format_id == format.id)
                })
                .map_or(0, |score| score.score);
            (key.clone(), score)
        })
        .collect();
    let quality_sizes = crate::profiles::stored_quality_sizes(row.quality_sizes.as_ref());
    Ok(ProfileSnapshot {
        name: row.name.clone(),
        upgrade_allowed: row.upgrade_allowed,
        cutoff: row.cutoff_quality_id,
        items,
        language: row.language.clone(),
        min_format_score: row.min_format_score,
        cutoff_format_score: row.cutoff_format_score,
        min_upgrade_format_score: row.min_upgrade_format_score,
        format_scores,
        quality_sizes: (!quality_sizes.is_empty()).then_some(quality_sizes),
    })
}

/// The score keys the stored snapshot was taken with; `fallback` when the row
/// has no snapshot.
fn applied_keys(row: &trash_guide_items::Model, fallback: &[String]) -> Vec<String> {
    row.applied_local
        .as_ref()
        .and_then(|value| value.get("formatScores"))
        .and_then(Value::as_object)
        .map_or_else(|| fallback.to_vec(), |map| map.keys().cloned().collect())
}

/// The quality ids the stored snapshot was taken with; `fallback` when the row
/// has no snapshot.
fn applied_size_ids(row: &trash_guide_items::Model, fallback: &[i32]) -> Vec<i32> {
    row.applied_local
        .as_ref()
        .and_then(Value::as_array)
        .map_or_else(
            || fallback.to_vec(),
            |rows| {
                rows.iter()
                    .filter_map(|r| r.get("qualityId").and_then(Value::as_i64))
                    .filter_map(|id| i32::try_from(id).ok())
                    .collect()
            },
        )
}

fn size_ids(guide: &QualitySize, media_kind: &str) -> Vec<i32> {
    guide
        .qualities
        .iter()
        .filter_map(|entry| quality_by_name(&entry.quality, media_kind))
        .map(|quality| quality.id())
        .collect()
}

fn local_sizes(defs: &[db::entities::quality_definitions::Model], ids: &[i32]) -> Value {
    let mut rows: Vec<SizeRow> = defs
        .iter()
        .filter(|def| ids.contains(&def.quality_id))
        .map(|def| SizeRow {
            quality_id: def.quality_id,
            min: def.min_size,
            preferred: def.preferred_size,
            max: def.max_size,
        })
        .collect();
    rows.sort_by_key(|row| row.quality_id);
    json!(rows)
}

/// The local object's snapshot, or `None` when the object is gone.
async fn current_local(
    state: &AppState,
    row: &trash_guide_items::Model,
) -> Result<Option<Value>, Problem> {
    current_local_in(&state.db, row).await
}

async fn current_local_in(
    db_conn: &impl ConnectionTrait,
    row: &trash_guide_items::Model,
) -> Result<Option<Value>, Problem> {
    match Kind::parse(&row.kind) {
        Some(Kind::CustomFormat) => Ok(db::custom_formats::find_by_trash_id_for_kind(
            db_conn,
            &row.media_kind,
            &row.trash_id,
        )
        .await
        .map_err(failed)?
        .map(|local| cf_snapshot(&local))),
        Some(Kind::QualityProfile) => {
            let Some(local) =
                db::profiles::find_by_trash_id_for_kind(db_conn, &row.media_kind, &row.trash_id)
                    .await
                    .map_err(failed)?
            else {
                return Ok(None);
            };
            let guide_keys = guide_score_keys(row);
            let snapshot = local_profile(db_conn, &local, &applied_keys(row, &guide_keys)).await?;
            Ok(Some(json!(snapshot)))
        }
        Some(Kind::QualitySize) => {
            let Ok(guide) = serde_json::from_value::<QualitySize>(row.data.clone()) else {
                return Ok(None);
            };
            let defs = db::quality_definitions::list_for_kind(db_conn, &row.media_kind)
                .await
                .map_err(failed)?;
            let ids = applied_size_ids(row, &size_ids(&guide, &row.media_kind));
            Ok(Some(local_sizes(&defs, &ids)))
        }
        _ => Ok(None),
    }
}

/// Custom format trash ids a guide profile scores (before availability checks).
fn guide_score_keys(row: &trash_guide_items::Model) -> Vec<String> {
    serde_json::from_value::<GuideProfile>(row.data.clone())
        .map(|guide| guide.format_items.into_values().collect())
        .unwrap_or_default()
}

/// Custom format guide items by (media_kind, trash_id): the same trash id
/// may exist once per kind, so a trash id alone is not a key.
type CfRows<'a> = HashMap<(String, String), &'a trash_guide_items::Model>;

fn format_map(
    guide: &GuideProfile,
    cf_rows: &CfRows<'_>,
    media_kind: &str,
) -> HashMap<String, GuideCustomFormat> {
    guide
        .format_items
        .values()
        .filter_map(|trash_id| {
            let item = cf_rows.get(&(media_kind.to_owned(), trash_id.clone()))?;
            let format = serde_json::from_value(item.data.clone()).ok()?;
            Some((trash_id.clone(), format))
        })
        .collect()
}

/// The hash that tells whether the guide changed for this item. A profile
/// hashes its full snapshot, so a score change in a referenced custom format
/// counts as a change of the profile.
fn guide_hash(
    row: &trash_guide_items::Model,
    cf_rows: &CfRows<'_>,
    size_rows: &SizeRows<'_>,
) -> String {
    if row.kind == trash::QUALITY_PROFILE
        && let Ok(guide) = serde_json::from_value::<GuideProfile>(row.data.clone())
        && let Ok(snapshot) = guide_profile(
            &guide,
            &format_map(&guide, cf_rows, &row.media_kind),
            &row.media_kind,
            size_rows,
        )
    {
        return trash::hash(&json!(snapshot));
    }
    trash::hash(&row.data)
}

/// The guide content of an item in the same JSON shape [`current_local`]
/// produces, so the browser can diff one against the other. A profile keeps
/// the name it was applied under, when it has one, so a targeted profile does
/// not show a spurious rename.
fn guide_snapshot(
    row: &trash_guide_items::Model,
    cf_rows: &CfRows<'_>,
    size_rows: &SizeRows<'_>,
) -> Option<Value> {
    match Kind::parse(&row.kind)? {
        Kind::CustomFormat => {
            let guide = serde_json::from_value::<GuideCustomFormat>(row.data.clone()).ok()?;
            serde_json::to_value(&guide.format).ok()
        }
        Kind::QualityProfile => {
            let guide = serde_json::from_value::<GuideProfile>(row.data.clone()).ok()?;
            let mut snapshot = guide_profile(
                &guide,
                &format_map(&guide, cf_rows, &row.media_kind),
                &row.media_kind,
                size_rows,
            )
            .ok()?;
            if let Some(name) = row
                .applied_local
                .as_ref()
                .and_then(|value| value.get("name"))
                .and_then(Value::as_str)
            {
                snapshot.name = name.to_owned();
            }
            if snapshot.quality_sizes.is_none()
                && let Some(sizes) = row
                    .applied_local
                    .as_ref()
                    .and_then(|value| value.get("qualitySizes"))
                && let Ok(sizes) = serde_json::from_value::<Vec<ProfileQualitySize>>(sizes.clone())
            {
                snapshot.quality_sizes = Some(sizes);
            }
            Some(json!(snapshot))
        }
        Kind::QualitySize => {
            let guide = serde_json::from_value::<QualitySize>(row.data.clone()).ok()?;
            let mut rows: Vec<SizeRow> = guide
                .qualities
                .iter()
                .filter_map(|entry| {
                    quality_by_name(&entry.quality, &row.media_kind).map(|quality| SizeRow {
                        quality_id: quality.id(),
                        min: entry.min,
                        preferred: entry.preferred,
                        max: entry.max,
                    })
                })
                .collect();
            rows.sort_by_key(|entry| entry.quality_id);
            Some(json!(rows))
        }
        Kind::CfGroup => None,
    }
}

async fn state_of(
    state: &AppState,
    row: &trash_guide_items::Model,
    cf_rows: &CfRows<'_>,
    size_rows: &SizeRows<'_>,
) -> Result<&'static str, Problem> {
    if row.applied_at.is_none() || row.kind == trash::CF_GROUP {
        return Ok("not_applied");
    }
    match current_local(state, row).await? {
        Some(current) if row.applied_local.as_ref() == Some(&current) => {}
        _ => return Ok("changed_locally"),
    }
    let hash = guide_hash(row, cf_rows, size_rows);
    if row.applied_data_hash.as_deref() != Some(hash.as_str()) {
        Ok("update_available")
    } else if row.keep_in_sync {
        Ok("synced")
    } else {
        Ok("applied")
    }
}

// ---------------------------------------------------------------------------
// Planning

enum Operation {
    None,
    CustomFormat {
        id: Option<i32>,
        values: db::custom_formats::Values,
    },
    Profile {
        id: Option<i32>,
        values: ProfileValues,
    },
    QualitySize {
        rows: Vec<(i32, db::quality_definitions::Values)>,
    },
}

struct ProfileValues {
    media_kind: String,
    name: String,
    upgrade_allowed: bool,
    cutoff: i32,
    items: Vec<Item>,
    language: String,
    min_format_score: i32,
    cutoff_format_score: i32,
    min_upgrade_format_score: i32,
    scores: BTreeMap<String, i32>,
    quality_sizes: Option<Value>,
}

struct Planned {
    change: AppliedChange,
    operation: Operation,
    media_kind: String,
    keep_in_sync: bool,
    /// The stored item row.
    item_id: i32,
    data_hash: String,
    /// Local snapshot the plan checked before preparing an update.
    local_snapshot: Option<Value>,
    force: bool,
    /// Set for an `unchanged` skip: the item is only marked applied with this
    /// snapshot of the local object.
    unchanged: Option<Value>,
}

fn plan(
    row: &trash_guide_items::Model,
    keep_in_sync: bool,
    action: &str,
    reason: Option<&str>,
    operation: Operation,
    unchanged: Option<Value>,
    score_changes: Vec<ScoreChange>,
) -> Planned {
    Planned {
        change: AppliedChange {
            kind: row.kind.clone(),
            media_kind: row.media_kind.clone(),
            trash_id: row.trash_id.clone(),
            name: row.name.clone(),
            action: action.to_owned(),
            reason: reason.map(str::to_owned),
            score_changes,
            // Only a quality-size plan fills this in (see `plan_quality_size`).
            size_changes: Vec::new(),
        },
        operation,
        media_kind: row.media_kind.clone(),
        keep_in_sync,
        item_id: row.id,
        data_hash: trash::hash(&row.data),
        local_snapshot: row
            .applied_local
            .clone()
            .filter(|_| row.applied_at.is_some()),
        force: false,
        unchanged,
    }
}

fn skip(row: &trash_guide_items::Model, keep: bool, reason: &str) -> Planned {
    plan(
        row,
        keep,
        "skip",
        Some(reason),
        Operation::None,
        None,
        Vec::new(),
    )
}

/// A stored item that was applied and whose local object no longer matches.
fn edited(row: &trash_guide_items::Model, current: &Value) -> bool {
    row.applied_at.is_some() && row.applied_local.as_ref() != Some(current)
}

async fn plan_custom_format(
    state: &AppState,
    row: &trash_guide_items::Model,
    keep: bool,
    force: bool,
) -> Result<Planned, Problem> {
    let Ok(mut guide) = serde_json::from_value::<GuideCustomFormat>(row.data.clone()) else {
        return Ok(skip(row, keep, "invalid_guide_item"));
    };
    guide.format.kind = MediaKind::parse(&row.media_kind).unwrap_or_default();
    if guide.format.validate().is_err() {
        return Ok(skip(row, keep, "invalid_guide_item"));
    }
    let local =
        db::custom_formats::find_by_trash_id_for_kind(&state.db, &row.media_kind, &row.trash_id)
            .await
            .map_err(failed)?;
    let Some(local) = local else {
        let taken = db::custom_formats::find_by_name_for_kind(
            &state.db,
            &row.media_kind,
            &guide.format.name,
        )
        .await
        .map_err(failed)?;
        if taken.is_some() {
            return Ok(skip(row, keep, "name_taken"));
        }
        return Ok(plan(
            row,
            keep,
            "create",
            None,
            Operation::CustomFormat {
                id: None,
                values: cf_values(row, &guide)?,
            },
            None,
            Vec::new(),
        ));
    };
    let current = cf_snapshot(&local);
    if !force && edited(row, &current) {
        return Ok(skip(row, keep, "changed_locally"));
    }
    if current == serde_json::to_value(&guide.format).map_err(failed)? {
        return Ok(plan(
            row,
            keep,
            "skip",
            Some("unchanged"),
            Operation::None,
            Some(current),
            Vec::new(),
        ));
    }
    Ok(plan(
        row,
        keep,
        "update",
        None,
        Operation::CustomFormat {
            id: Some(local.id),
            values: cf_values(row, &guide)?,
        },
        None,
        Vec::new(),
    ))
}

fn cf_values(
    row: &trash_guide_items::Model,
    guide: &GuideCustomFormat,
) -> Result<db::custom_formats::Values, Problem> {
    Ok(db::custom_formats::Values {
        name: guide.format.name.clone(),
        media_kind: row.media_kind.clone(),
        include_when_renaming: guide.format.include_custom_format_when_renaming,
        specifications: serde_json::to_value(&guide.format.specifications).map_err(failed)?,
        trash_id: Some(row.trash_id.clone()),
        trash_synced: true,
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "the planner needs the guide item, caller options, reference maps and the shared plan list"
)]
async fn plan_profile(
    state: &AppState,
    row: &trash_guide_items::Model,
    keep: bool,
    force: bool,
    target_profile_id: Option<i32>,
    cf_rows: &CfRows<'_>,
    size_rows: &SizeRows<'_>,
    planned: &mut Vec<Planned>,
) -> Result<(), Problem> {
    let invalid = |planned: &mut Vec<Planned>| planned.push(skip(row, keep, "invalid_guide_item"));
    let Ok(guide) = serde_json::from_value::<GuideProfile>(row.data.clone()) else {
        invalid(planned);
        return Ok(());
    };
    let formats = format_map(&guide, cf_rows, &row.media_kind);
    let Ok(mut snapshot) = guide_profile(&guide, &formats, &row.media_kind, size_rows) else {
        invalid(planned);
        return Ok(());
    };
    let valid = core_profile::validate(&core_profile::Profile {
        name: snapshot.name.clone(),
        items: snapshot.items.clone(),
        cutoff_quality_id: snapshot.cutoff,
        language: snapshot.language.clone(),
        min_format_score: snapshot.min_format_score,
        cutoff_format_score: snapshot.cutoff_format_score,
        min_upgrade_format_score: snapshot.min_upgrade_format_score,
    });
    if valid.is_err() {
        invalid(planned);
        return Ok(());
    }

    let by_trash_id =
        db::profiles::find_by_trash_id_for_kind(&state.db, &row.media_kind, &row.trash_id)
            .await
            .map_err(failed)?;
    // The profile this apply writes to: the chosen target when one is given,
    // else the profile already linked to this guide item. A linked profile
    // keeps its own name; only its settings and scores come from the guide.
    let mut existing = by_trash_id;
    if let Some(target_id) = target_profile_id {
        let target = db::profiles::find(&state.db, target_id)
            .await
            .map_err(failed)?
            .ok_or_else(Problem::not_found)?;
        if target.media_kind != row.media_kind {
            return Err(Problem::validation(
                "targetProfileId",
                "must be a profile of the same media kind as the guide item",
            ));
        }
        if existing
            .as_ref()
            .is_some_and(|linked| linked.id != target.id)
        {
            planned.push(skip(row, keep, "target_taken"));
            return Ok(());
        }
        existing = Some(target);
    }
    // A targeted profile was applied under its own name, and the sync
    // re-apply passes no target. Keeping the linked profile's name also stops
    // the update from colliding with another profile that uses the guide name.
    if let Some(local) = &existing {
        snapshot.name = local.name.clone();
    }
    if existing.is_none() {
        let taken = db::profiles::list_for_kind(&state.db, &row.media_kind)
            .await
            .map_err(failed)?
            .into_iter()
            .any(|profile| profile.name == snapshot.name);
        if taken {
            planned.push(skip(row, keep, "name_taken"));
            return Ok(());
        }
    }

    // Taken before the retain and before any target rename: it must equal
    // `guide_hash`, which is computed from the guide snapshot as published.
    let mut guide_named = snapshot.clone();
    guide_named.name = guide.name.clone();
    let full_hash = trash::hash(&json!(guide_named));

    // A guide profile without a named size set leaves the profile's own
    // sizes unchanged, as it does for the protocol preference.
    if snapshot.quality_sizes.is_none()
        && let Some(local) = &existing
    {
        let local_sizes = crate::profiles::stored_quality_sizes(local.quality_sizes.as_ref());
        snapshot.quality_sizes = (!local_sizes.is_empty()).then_some(local_sizes);
    }

    // Create the referenced custom formats that are missing. `present`
    // tracks formats that already exist locally before this apply, so the
    // preview can tell a changed score from a brand-new one.
    let mut exists = HashSet::new();
    let mut present = HashSet::new();
    for trash_id in snapshot.format_scores.keys() {
        let local =
            db::custom_formats::find_by_trash_id_for_kind(&state.db, &row.media_kind, trash_id)
                .await
                .map_err(failed)?;
        if local.is_some() {
            exists.insert(trash_id.clone());
            present.insert(trash_id.clone());
            continue;
        }
        let already = planned.iter().find(|p| {
            p.change.kind == trash::CUSTOM_FORMAT
                && &p.change.trash_id == trash_id
                && p.media_kind == row.media_kind
        });
        if already.is_none() {
            let Some(item) = cf_rows.get(&(row.media_kind.clone(), trash_id.clone())) else {
                continue;
            };
            planned.push(plan_custom_format(state, item, keep, force).await?);
        }
        let creates = planned.iter().any(|p| {
            p.change.kind == trash::CUSTOM_FORMAT
                && &p.change.trash_id == trash_id
                && p.media_kind == row.media_kind
                && matches!(p.operation, Operation::CustomFormat { .. })
        });
        if creates {
            exists.insert(trash_id.clone());
        }
    }
    snapshot.format_scores.retain(|key, _| exists.contains(key));
    let keys: Vec<String> = snapshot.format_scores.keys().cloned().collect();

    let score_changes = if let Some(local) = &existing {
        if row.applied_at.is_some() {
            let current = local_profile(&state.db, local, &applied_keys(row, &keys)).await?;
            if !force && edited(row, &json!(current)) {
                planned.push(skip(row, keep, "changed_locally"));
                return Ok(());
            }
        }
        let current = local_profile(&state.db, local, &keys).await?;
        if current == snapshot {
            let mut item = plan(
                row,
                keep,
                "skip",
                Some("unchanged"),
                Operation::None,
                Some(json!(current)),
                Vec::new(),
            );
            item.data_hash = full_hash;
            planned.push(item);
            return Ok(());
        }
        snapshot
            .format_scores
            .iter()
            .filter_map(|(trash_id, new_score)| {
                let old_score = present.contains(trash_id).then(|| {
                    current
                        .format_scores
                        .get(trash_id)
                        .copied()
                        .unwrap_or_default()
                });
                (old_score != Some(*new_score)).then(|| ScoreChange {
                    trash_id: trash_id.clone(),
                    name: formats
                        .get(trash_id)
                        .map_or_else(|| trash_id.clone(), |format| format.format.name.clone()),
                    old_score,
                    new_score: *new_score,
                })
            })
            .collect()
    } else {
        // A new profile has no scores yet: every score it will carry is new.
        snapshot
            .format_scores
            .iter()
            .map(|(trash_id, new_score)| ScoreChange {
                trash_id: trash_id.clone(),
                name: formats
                    .get(trash_id)
                    .map_or_else(|| trash_id.clone(), |format| format.format.name.clone()),
                old_score: None,
                new_score: *new_score,
            })
            .collect()
    };
    let quality_sizes = snapshot
        .quality_sizes
        .as_ref()
        .filter(|sizes| !sizes.is_empty())
        .map(serde_json::to_value)
        .transpose()
        .map_err(failed)?;
    let mut item = plan(
        row,
        keep,
        if existing.is_some() {
            "update"
        } else {
            "create"
        },
        None,
        Operation::Profile {
            id: existing.as_ref().map(|local| local.id),
            values: ProfileValues {
                media_kind: row.media_kind.clone(),
                name: snapshot.name,
                upgrade_allowed: snapshot.upgrade_allowed,
                cutoff: snapshot.cutoff,
                items: snapshot.items,
                language: snapshot.language,
                min_format_score: snapshot.min_format_score,
                cutoff_format_score: snapshot.cutoff_format_score,
                min_upgrade_format_score: snapshot.min_upgrade_format_score,
                scores: snapshot.format_scores,
                quality_sizes,
            },
        },
        None,
        score_changes,
    );
    item.data_hash = full_hash;
    planned.push(item);
    Ok(())
}

async fn plan_quality_size(
    state: &AppState,
    row: &trash_guide_items::Model,
    keep: bool,
    force: bool,
) -> Result<Planned, Problem> {
    let Ok(guide) = serde_json::from_value::<QualitySize>(row.data.clone()) else {
        return Ok(skip(row, keep, "invalid_guide_item"));
    };
    let defs = db::quality_definitions::list_for_kind(&state.db, &row.media_kind)
        .await
        .map_err(failed)?;
    let mut rows = Vec::new();
    let mut wanted = Vec::new();
    let mut size_changes = Vec::new();
    for entry in &guide.qualities {
        let Some(quality) = quality_by_name(&entry.quality, &row.media_kind) else {
            continue;
        };
        let limits = SizeLimits {
            min: entry.min,
            preferred: entry.preferred,
            max: entry.max,
        };
        if limits.validate().is_err() {
            return Ok(skip(row, keep, "invalid_guide_item"));
        }
        let Some(def) = defs.iter().find(|def| def.quality_id == quality.id()) else {
            continue;
        };
        wanted.push(SizeRow {
            quality_id: def.quality_id,
            min: entry.min,
            preferred: entry.preferred,
            max: entry.max,
        });
        if def.min_size != entry.min
            || def.preferred_size != entry.preferred
            || def.max_size != entry.max
        {
            size_changes.push(SizeChange {
                quality_id: def.quality_id,
                name: def.title.clone(),
                old_min: def.min_size,
                old_preferred: def.preferred_size,
                old_max: def.max_size,
                new_min: entry.min,
                new_preferred: entry.preferred,
                new_max: entry.max,
            });
        }
        rows.push((
            def.quality_id,
            db::quality_definitions::Values {
                title: def.title.clone(),
                min_size: entry.min,
                preferred_size: entry.preferred,
                max_size: entry.max,
            },
        ));
    }
    wanted.sort_by_key(|row| row.quality_id);
    let ids: Vec<i32> = wanted.iter().map(|row| row.quality_id).collect();
    if row.applied_at.is_some() {
        let applied_ids = applied_size_ids(row, &ids);
        if !force && edited(row, &local_sizes(&defs, &applied_ids)) {
            return Ok(skip(row, keep, "changed_locally"));
        }
    }
    let current = local_sizes(&defs, &ids);
    if current == json!(wanted) {
        return Ok(plan(
            row,
            keep,
            "skip",
            Some("unchanged"),
            Operation::None,
            Some(current),
            Vec::new(),
        ));
    }
    size_changes.sort_by_key(|change| change.quality_id);
    let mut update = plan(
        row,
        keep,
        "update",
        None,
        Operation::QualitySize { rows },
        None,
        Vec::new(),
    );
    update.change.size_changes = size_changes;
    Ok(update)
}

fn rank(kind: Kind) -> u8 {
    match kind {
        Kind::CustomFormat => 0,
        Kind::QualityProfile => 1,
        Kind::QualitySize => 2,
        Kind::CfGroup => 3,
    }
}

async fn plan_items(state: &AppState, items: &[ApplyItem]) -> Result<Vec<Planned>, Problem> {
    let rows = db::trash_guides::list(&state.db).await.map_err(failed)?;
    let cf_rows: CfRows<'_> = rows
        .iter()
        .filter(|row| row.kind == trash::CUSTOM_FORMAT)
        .map(|row| ((row.media_kind.clone(), row.trash_id.clone()), row))
        .collect();
    let size_rows = size_rows(&rows);
    plan_items_from_rows(state, &rows, &cf_rows, &size_rows, items).await
}

async fn plan_items_from_rows(
    state: &AppState,
    rows: &[trash_guide_items::Model],
    cf_rows: &CfRows<'_>,
    size_rows: &SizeRows<'_>,
    items: &[ApplyItem],
) -> Result<Vec<Planned>, Problem> {
    let mut requested = Vec::new();
    for item in items {
        let kind = Kind::parse(&item.kind)
            .ok_or_else(|| Problem::validation("kind", "is not a guide item kind"))?;
        if item.target_profile_id.is_some() && kind != Kind::QualityProfile {
            return Err(Problem::validation(
                "targetProfileId",
                "only quality profiles take a target profile",
            ));
        }
        let media_kind = item
            .media_kind
            .as_deref()
            .unwrap_or(db::trash_guides::MOVIE);
        if !matches!(media_kind, db::trash_guides::MOVIE | db::profiles::SHOW) {
            return Err(Problem::validation(
                "mediaKind",
                "must be `movie` or `show`",
            ));
        }
        let row = rows
            .iter()
            .find(|row| {
                row.kind == item.kind
                    && row.trash_id == item.trash_id
                    && row.media_kind == media_kind
            })
            .ok_or_else(Problem::not_found)?;
        requested.push((
            kind,
            row,
            item.keep_in_sync,
            item.target_profile_id,
            item.force,
        ));
    }
    requested.sort_by_key(|(kind, _, _, _, _)| rank(*kind));

    let mut planned: Vec<Planned> = Vec::new();
    for (kind, row, keep, target_profile_id, force) in requested {
        let planned_start = planned.len();
        match kind {
            Kind::CustomFormat => {
                let seen = planned.iter().any(|p| {
                    p.change.kind == trash::CUSTOM_FORMAT
                        && p.change.trash_id == row.trash_id
                        && p.media_kind == row.media_kind
                });
                if !seen {
                    planned.push(plan_custom_format(state, row, keep, force).await?);
                }
            }
            Kind::QualityProfile => {
                plan_profile(
                    state,
                    row,
                    keep,
                    force,
                    target_profile_id,
                    cf_rows,
                    size_rows,
                    &mut planned,
                )
                .await?
            }
            Kind::QualitySize => planned.push(plan_quality_size(state, row, keep, force).await?),
            Kind::CfGroup => planned.push(skip(row, keep, "browse_only")),
        }
        for item in &mut planned[planned_start..] {
            item.force = force;
        }
    }
    Ok(planned)
}

// ---------------------------------------------------------------------------
// Execution

fn cf_error(error: CustomFormatError) -> Problem {
    match error {
        CustomFormatError::NameTaken => {
            Problem::conflict("name_taken", "A custom format has this name")
        }
        other => failed(other),
    }
}

fn profile_error(error: ProfileError) -> Problem {
    match error {
        ProfileError::NameTaken => {
            Problem::conflict("name_taken", "A quality profile has this name")
        }
        ProfileError::FormatKindMismatch | ProfileError::UnknownCustomFormat => {
            Problem::validation(
                "formatScores",
                "must reference existing custom formats of the same media kind",
            )
        }
        other => failed(other),
    }
}

async fn execute(state: &AppState, planned: Vec<Planned>) -> Result<Vec<AppliedChange>, Problem> {
    execute_transaction(&state.db, planned).await
}

async fn execute_transaction(
    db_conn: &db::DatabaseConnection,
    planned: Vec<Planned>,
) -> Result<Vec<AppliedChange>, Problem> {
    let txn = db::begin_immediate(db_conn).await.map_err(failed)?;
    let changes = execute_in(&txn, planned).await?;
    txn.commit().await.map_err(failed)?;
    Ok(changes)
}

async fn execute_in(
    db_conn: &impl ConnectionTrait,
    planned: Vec<Planned>,
) -> Result<Vec<AppliedChange>, Problem> {
    let mut changes = Vec::with_capacity(planned.len());
    for mut item in planned {
        let media_kind = item.media_kind.clone();
        if !item.force
            && let Some(expected) = &item.local_snapshot
            && let Some(row) = trash_guide_items::Entity::find_by_id(item.item_id)
                .one(db_conn)
                .await
                .map_err(failed)?
        {
            let current = current_local_in(db_conn, &row).await?;
            if current.as_ref() != Some(expected) {
                item.change.action = "skip".to_owned();
                item.change.reason = Some("changed_locally".to_owned());
                changes.push(item.change);
                continue;
            }
        }
        let snapshot = match item.operation {
            Operation::None => match item.unchanged {
                Some(snapshot) => snapshot,
                None => {
                    changes.push(item.change);
                    continue;
                }
            },
            Operation::CustomFormat { id, values } => {
                let trash_id = item.change.trash_id.clone();
                match id {
                    None => db::custom_formats::create(db_conn, values).await.map(drop),
                    Some(id) => db::custom_formats::update_in(db_conn, id, values)
                        .await
                        .map(drop),
                }
                .map_err(cf_error)?;
                let local =
                    db::custom_formats::find_by_trash_id_for_kind(db_conn, &media_kind, &trash_id)
                        .await
                        .map_err(failed)?
                        .ok_or_else(Problem::internal)?;
                cf_snapshot(&local)
            }
            Operation::Profile { id, values } => {
                let mut format_scores = Vec::new();
                for (trash_id, score) in &values.scores {
                    if let Some(format) = db::custom_formats::find_by_trash_id_for_kind(
                        db_conn,
                        &values.media_kind,
                        trash_id,
                    )
                    .await
                    .map_err(failed)?
                    {
                        format_scores.push(FormatScore {
                            custom_format_id: format.id,
                            score: *score,
                        });
                    }
                }
                let keys: Vec<String> = values.scores.keys().cloned().collect();
                // The guide data has no protocol preference. Keep the one the
                // profile already has instead of resetting it to inherit.
                let protocol_preference = match id {
                    Some(existing_id) => quality_profiles::Entity::find_by_id(existing_id)
                        .one(db_conn)
                        .await
                        .map_err(failed)?
                        .and_then(|model| model.protocol_preference),
                    None => None,
                };
                let stored = db::profiles::Values {
                    name: values.name,
                    media_kind: values.media_kind,
                    upgrade_allowed: values.upgrade_allowed,
                    cutoff_quality_id: values.cutoff,
                    items: serde_json::to_value(&values.items).map_err(failed)?,
                    language: values.language,
                    min_format_score: values.min_format_score,
                    cutoff_format_score: values.cutoff_format_score,
                    min_upgrade_format_score: values.min_upgrade_format_score,
                    protocol_preference,
                    quality_sizes: values.quality_sizes,
                    format_scores,
                };
                let saved = match id {
                    None => db::profiles::create_in(db_conn, stored).await,
                    Some(id) => db::profiles::update_in(db_conn, id, stored).await,
                }
                .map_err(profile_error)?;
                db::profiles::set_trash_id(db_conn, saved.id, &item.change.trash_id)
                    .await
                    .map_err(failed)?;
                let local = db::profiles::find_by_trash_id_for_kind(
                    db_conn,
                    &media_kind,
                    &item.change.trash_id,
                )
                .await
                .map_err(failed)?
                .ok_or_else(Problem::internal)?;
                json!(local_profile(db_conn, &local, &keys).await?)
            }
            Operation::QualitySize { rows } => {
                let ids: Vec<i32> = rows.iter().map(|(id, _)| *id).collect();
                for (id, values) in rows {
                    db::quality_definitions::update_for_kind(db_conn, &media_kind, id, values)
                        .await
                        .map_err(failed)?;
                }
                let defs = db::quality_definitions::list_for_kind(db_conn, &media_kind)
                    .await
                    .map_err(failed)?;
                local_sizes(&defs, &ids)
            }
        };
        db::trash_guides::mark_applied(
            db_conn,
            item.item_id,
            item.keep_in_sync,
            &item.data_hash,
            snapshot,
        )
        .await
        .map_err(failed)?;
        changes.push(item.change);
    }
    Ok(changes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use db::testing::temp_db;

    #[tokio::test]
    async fn execution_skips_a_local_edit_made_after_planning() {
        let (db_conn, _dir) = temp_db().await;
        let local = db::custom_formats::create(
            &db_conn,
            db::custom_formats::Values {
                name: "Format".to_owned(),
                media_kind: db::profiles::MOVIE.to_owned(),
                include_when_renaming: false,
                specifications: json!([]),
                trash_id: Some("cf".to_owned()),
                trash_synced: true,
            },
        )
        .await
        .unwrap();
        db::trash_guides::sync(
            &db_conn,
            vec![db::trash_guides::Values {
                kind: Kind::CustomFormat,
                media_kind: db::profiles::MOVIE.to_owned(),
                trash_id: "cf".to_owned(),
                name: "Format".to_owned(),
                description: None,
                trash_url: None,
                data: json!({}),
                guide_commit: "c".to_owned(),
            }],
        )
        .await
        .unwrap();
        let row = db::trash_guides::find(&db_conn, "custom_format", "cf")
            .await
            .unwrap()
            .unwrap();
        db::trash_guides::mark_applied(
            &db_conn,
            row.id,
            true,
            &trash::hash(&row.data),
            cf_snapshot(&local),
        )
        .await
        .unwrap();
        let row = db::trash_guides::find(&db_conn, "custom_format", "cf")
            .await
            .unwrap()
            .unwrap();
        let planned = plan(
            &row,
            true,
            "update",
            None,
            Operation::CustomFormat {
                id: Some(local.id),
                values: db::custom_formats::Values {
                    name: "Guide version".to_owned(),
                    media_kind: db::profiles::MOVIE.to_owned(),
                    include_when_renaming: false,
                    specifications: json!([]),
                    trash_id: Some("cf".to_owned()),
                    trash_synced: true,
                },
            },
            None,
            Vec::new(),
        );

        db::custom_formats::update(
            &db_conn,
            local.id,
            db::custom_formats::Values {
                name: "My edit".to_owned(),
                media_kind: db::profiles::MOVIE.to_owned(),
                include_when_renaming: false,
                specifications: json!([]),
                trash_id: Some("cf".to_owned()),
                trash_synced: true,
            },
        )
        .await
        .unwrap();

        let changes = execute_transaction(&db_conn, vec![planned]).await.unwrap();
        assert_eq!(changes[0].action, "skip");
        assert_eq!(changes[0].reason.as_deref(), Some("changed_locally"));
        let saved = db::custom_formats::find_by_trash_id(&db_conn, "cf")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.name, "My edit");
    }

    #[tokio::test]
    async fn apply_rolls_back_earlier_changes_when_a_later_change_fails() {
        let (db_conn, _dir) = temp_db().await;
        let values = |name: &str| db::profiles::Values {
            name: name.to_owned(),
            media_kind: db::profiles::MOVIE.to_owned(),
            upgrade_allowed: false,
            cutoff_quality_id: 7,
            items: json!([]),
            language: "any".to_owned(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_format_score: 1,
            protocol_preference: None,
            quality_sizes: None,
            format_scores: Vec::new(),
        };
        db::profiles::create(&db_conn, values("Taken"))
            .await
            .unwrap();
        db::trash_guides::sync(
            &db_conn,
            vec![
                db::trash_guides::Values {
                    kind: Kind::CustomFormat,
                    media_kind: db::profiles::MOVIE.to_owned(),
                    trash_id: "cf".to_owned(),
                    name: "Format".to_owned(),
                    description: None,
                    trash_url: None,
                    data: json!({}),
                    guide_commit: "c".to_owned(),
                },
                db::trash_guides::Values {
                    kind: Kind::QualityProfile,
                    media_kind: db::profiles::MOVIE.to_owned(),
                    trash_id: "profile".to_owned(),
                    name: "Taken".to_owned(),
                    description: None,
                    trash_url: None,
                    data: json!({}),
                    guide_commit: "c".to_owned(),
                },
            ],
        )
        .await
        .unwrap();
        let rows = db::trash_guides::list(&db_conn).await.unwrap();
        let cf = rows.iter().find(|row| row.trash_id == "cf").unwrap();
        let profile = rows.iter().find(|row| row.trash_id == "profile").unwrap();
        let planned = vec![
            plan(
                cf,
                false,
                "create",
                None,
                Operation::CustomFormat {
                    id: None,
                    values: db::custom_formats::Values {
                        name: "Format".to_owned(),
                        media_kind: db::profiles::MOVIE.to_owned(),
                        include_when_renaming: false,
                        specifications: json!([]),
                        trash_id: Some("cf".to_owned()),
                        trash_synced: true,
                    },
                },
                None,
                Vec::new(),
            ),
            plan(
                profile,
                false,
                "create",
                None,
                Operation::Profile {
                    id: None,
                    values: ProfileValues {
                        media_kind: db::profiles::MOVIE.to_owned(),
                        name: "Taken".to_owned(),
                        upgrade_allowed: false,
                        cutoff: 7,
                        items: Vec::new(),
                        language: "any".to_owned(),
                        min_format_score: 0,
                        cutoff_format_score: 0,
                        min_upgrade_format_score: 1,
                        scores: BTreeMap::new(),
                        quality_sizes: None,
                    },
                },
                None,
                Vec::new(),
            ),
        ];

        assert!(execute_transaction(&db_conn, planned).await.is_err());
        assert!(
            db::custom_formats::find_by_trash_id(&db_conn, "cf")
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            db::trash_guides::find(&db_conn, "custom_format", "cf")
                .await
                .unwrap()
                .unwrap()
                .applied_at
                .is_none()
        );
    }
}

// ---------------------------------------------------------------------------
// Handlers

/// Lists the stored guide items with their apply state.
#[utoipa::path(
    get,
    path = "/api/v1/trash-guides",
    operation_id = "list_trash_guides",
    tag = "trash-guides",
    responses(
        (status = 200, description = "Guide items", body = GuideList),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn list(
    _: Require<ProfilesRead>,
    State(state): State<AppState>,
) -> Result<Json<GuideList>, Problem> {
    let rows = db::trash_guides::list(&state.db).await.map_err(failed)?;
    let cf_rows: CfRows<'_> = rows
        .iter()
        .filter(|row| row.kind == trash::CUSTOM_FORMAT)
        .map(|row| ((row.media_kind.clone(), row.trash_id.clone()), row))
        .collect();
    let size_rows = size_rows(&rows);
    let mut out = Vec::with_capacity(rows.len());
    for row in &rows {
        let item_state = state_of(&state, row, &cf_rows, &size_rows).await?;
        // Diff payloads are only worth their size for items the user must
        // choose about: locally edited or superseded by a guide update.
        let diffable = matches!(item_state, "changed_locally" | "update_available");
        let (guide_data, applied_local, current_local) = if diffable {
            (
                (item_state == "update_available")
                    .then(|| guide_snapshot(row, &cf_rows, &size_rows))
                    .flatten(),
                row.applied_local.clone(),
                current_local(&state, row).await?,
            )
        } else {
            (None, None, None)
        };
        out.push(GuideItem {
            id: row.id,
            kind: row.kind.clone(),
            media_kind: row.media_kind.clone(),
            trash_id: row.trash_id.clone(),
            name: row.name.clone(),
            description: row.description.clone(),
            trash_url: trash::valid_trash_url(row.trash_url.as_deref()),
            state: item_state.to_owned(),
            keep_in_sync: row.keep_in_sync,
            guide_commit: row.guide_commit.clone(),
            updated_at: row.updated_at.clone(),
            guide_data,
            applied_local,
            current_local,
        });
    }
    let last_sync_at = db::settings::get_string(&state.db, LAST_SYNC_KEY)
        .await
        .map_err(failed)?;
    Ok(Json(GuideList {
        items: out,
        last_sync_at,
    }))
}

/// Plans and applies guide items; `dryRun` returns the plan only.
#[utoipa::path(
    post,
    path = "/api/v1/trash-guides/apply",
    tag = "trash-guides",
    request_body = ApplyRequest,
    responses(
        (status = 200, description = "The changes", body = ApplyResult),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such guide item", body = Problem),
        (status = 409, description = "A name is taken", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn apply(
    caller: Require<ProfilesManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<ApplyRequest>,
) -> Result<Json<ApplyResult>, Problem> {
    if body.items.is_empty() {
        return Err(Problem::validation("items", "must not be empty"));
    }
    let planned = plan_items(&state, &body.items).await?;
    let mut changes: Vec<AppliedChange> = planned.iter().map(|p| p.change.clone()).collect();
    if !body.dry_run {
        match execute(&state, planned).await {
            Ok(executed) => changes = executed,
            Err(problem) => {
                let event = Event::new("trash_guide.apply_failed")
                    .data(json!({ "items": body.items, "changes": changes, "code": problem.code }));
                record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
                return Err(problem);
            }
        }
        let event = Event::new("trash_guide.applied")
            .data(json!({ "items": body.items, "changes": changes }));
        record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    }
    Ok(Json(ApplyResult {
        dry_run: body.dry_run,
        changes,
    }))
}

/// Downloads the guide when it changed and re-applies kept-in-sync items.
#[utoipa::path(
    post,
    path = "/api/v1/trash-guides/sync",
    tag = "trash-guides",
    responses(
        (status = 200, description = "The sync result", body = SyncResult),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 502, description = "The guide download failed", body = Problem),
    )
)]
pub async fn sync_now(
    _: Require<SystemTasks>,
    State(state): State<AppState>,
) -> Result<Json<SyncResult>, Problem> {
    run_sync(&state).await.map(Json)
}

// ---------------------------------------------------------------------------
// Sync

/// Records a completed sync in `trash.last_sync_at` (issue #131). A failed
/// download never reaches this, so the stamp only moves on success.
async fn mark_synced(state: &AppState) -> Result<(), Problem> {
    db::settings::set_string(&state.db, LAST_SYNC_KEY, &db::now())
        .await
        .map_err(failed)
}

pub(crate) async fn run_sync(state: &AppState) -> Result<SyncResult, Problem> {
    let _guard = state.trash_sync.lock().await;
    let etag = db::settings::get_string(&state.db, ETAG_KEY)
        .await
        .map_err(failed)?;
    let stored_commit = db::settings::get_string(&state.db, COMMIT_KEY)
        .await
        .map_err(failed)?;

    let mut request = state
        .http
        .get(&state.trash_source.commits)
        .map_err(unavailable)?
        .header("User-Agent", "unseenarr")
        .header("Accept", "application/vnd.github+json");
    if let Some(etag) = &etag {
        request = request.header("If-None-Match", etag.as_str());
    }
    let response = request.send().await.map_err(unavailable)?;
    if response.status().as_u16() == 304 {
        mark_synced(state).await?;
        let applied = reapply_kept_in_sync(state).await?;
        return Ok(sync_result(
            stored_commit.unwrap_or_default(),
            0,
            0,
            0,
            applied,
        ));
    }
    if !response.status().is_success() {
        return Err(unavailable(format!("commits: {}", response.status())));
    }
    let new_etag = response
        .headers()
        .get("etag")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let body = response.bytes().await.map_err(unavailable)?;
    let body: Value = serde_json::from_slice(&body).map_err(unavailable)?;
    let commit = body
        .get("sha")
        .and_then(Value::as_str)
        .ok_or_else(|| unavailable("the commit has no sha"))?
        .to_owned();
    if commit.len() != 40 || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(unavailable("the commit sha is invalid"));
    }

    let empty = db::trash_guides::list(&state.db)
        .await
        .map_err(failed)?
        .is_empty();
    if stored_commit.as_deref() == Some(commit.as_str()) && !empty {
        if let Some(etag) = &new_etag {
            db::settings::set_string(&state.db, ETAG_KEY, etag)
                .await
                .map_err(failed)?;
        }
        mark_synced(state).await?;
        let applied = reapply_kept_in_sync(state).await?;
        return Ok(sync_result(commit, 0, 0, 0, applied));
    }

    let url = format!(
        "{}/{commit}",
        state.trash_source.archive.trim_end_matches('/')
    );
    let mut response = state
        .http
        .get(&url)
        .map_err(unavailable)?
        .header("User-Agent", "unseenarr")
        .send()
        .await
        .map_err(unavailable)?;
    if !response.status().is_success() {
        return Err(unavailable(format!("archive: {}", response.status())));
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_ARCHIVE_BYTES)
    {
        return Err(unavailable("the guide archive is too large"));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(unavailable)? {
        if (bytes.len() + chunk.len()) as u64 > MAX_ARCHIVE_BYTES {
            return Err(unavailable("the guide archive is too large"));
        }
        bytes.extend_from_slice(&chunk);
    }
    let items = trash::parse_archive(&bytes).map_err(unavailable)?;
    if items.is_empty() {
        return Err(unavailable("the guide archive holds no items"));
    }
    let values = items
        .into_iter()
        .map(|item| db::trash_guides::Values {
            kind: item.kind,
            media_kind: item.media_kind.as_str().to_owned(),
            trash_id: item.trash_id,
            name: item.name,
            description: item.description,
            trash_url: item.trash_url,
            data: item.data,
            guide_commit: commit.clone(),
        })
        .collect();
    let counts = db::trash_guides::sync(&state.db, values)
        .await
        .map_err(failed)?;
    if let Some(etag) = &new_etag {
        db::settings::set_string(&state.db, ETAG_KEY, etag)
            .await
            .map_err(failed)?;
    }
    db::settings::set_string(&state.db, COMMIT_KEY, &commit)
        .await
        .map_err(failed)?;
    mark_synced(state).await?;

    let applied = reapply_kept_in_sync(state).await?;
    Ok(sync_result(
        commit,
        counts.added,
        counts.updated,
        counts.removed,
        applied,
    ))
}

fn sync_result(
    commit: String,
    added: usize,
    updated: usize,
    removed: usize,
    applied: Vec<AppliedChange>,
) -> SyncResult {
    SyncResult {
        commit,
        changed: added + updated + removed > 0 || !applied.is_empty(),
        added,
        updated,
        removed,
        applied,
    }
}

/// Re-applies the items kept in sync whose guide data changed since their last
/// apply. It also runs when the guide commit did not change, so a corrected
/// guide hash reaches profiles applied before the correction.
fn warn_reapply_failed(row: &trash_guide_items::Model, problem: &Problem) {
    tracing::warn!(
        kind = %row.kind,
        media_kind = %row.media_kind,
        trash_id = %row.trash_id,
        code = %problem.code,
        title = %problem.title,
        "trash guide re-apply failed"
    );
}

async fn reapply_kept_in_sync(state: &AppState) -> Result<Vec<AppliedChange>, Problem> {
    let mut applied = Vec::new();
    let rows = db::trash_guides::list(&state.db).await.map_err(failed)?;
    let cf_rows: CfRows<'_> = rows
        .iter()
        .filter(|row| row.kind == trash::CUSTOM_FORMAT)
        .map(|row| ((row.media_kind.clone(), row.trash_id.clone()), row))
        .collect();
    let size_rows = size_rows(&rows);
    for row in &rows {
        if !row.keep_in_sync || row.applied_at.is_none() {
            continue;
        }
        let item_state = match state_of(state, row, &cf_rows, &size_rows).await {
            Ok(item_state) => item_state,
            Err(problem) => {
                warn_reapply_failed(row, &problem);
                continue;
            }
        };
        if item_state != "update_available" {
            continue;
        }
        let item = ApplyItem {
            kind: row.kind.clone(),
            trash_id: row.trash_id.clone(),
            keep_in_sync: true,
            target_profile_id: None,
            media_kind: Some(row.media_kind.clone()),
            // A sync never overwrites local edits; only a manual apply may
            // resolve a `changed_locally` item with `force`.
            force: false,
        };
        let planned = match plan_items_from_rows(
            state,
            &rows,
            &cf_rows,
            &size_rows,
            std::slice::from_ref(&item),
        )
        .await
        {
            Ok(planned) => planned,
            Err(problem) => {
                warn_reapply_failed(row, &problem);
                continue;
            }
        };
        match execute(state, planned).await {
            Ok(changes) => {
                applied.extend(changes.into_iter().filter(|change| change.action != "skip"))
            }
            Err(problem) => warn_reapply_failed(row, &problem),
        }
    }
    Ok(applied)
}
