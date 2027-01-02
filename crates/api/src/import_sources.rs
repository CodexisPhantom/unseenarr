//! The instance import engine (docs/14-compatibility.md, section C). It reads
//! a running Radarr or Sonarr and merges what it finds into this library.
//! `apply == false` walks the same path without writing, so the preview
//! counts match a run.

use std::collections::{HashMap, HashSet};
use std::path::{Component, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use arr_compat::prowlarr::{ProwlarrClient, ProwlarrError, feed_url};
use arr_compat::radarr::client::{MovieStream, RadarrClient};
use arr_compat::radarr::dto::{
    Field, MovieFileResource, MovieResource, MovieStatusType, QualityDefinitionResource, Timestamp,
};
use arr_compat::radarr::{RadarrError, map};
use arr_compat::sonarr::client::{SeriesStream, SonarrClient, SonarrError};
use arr_compat::sonarr::dto::{EpisodeFileResource, SeriesResource, SeriesStatusType};
use arr_compat::sonarr::map as sonarr_map;
use axum::Json;
use axum::extract::{Path as UrlPath, State};
use axum::http::StatusCode;
use db::entities::import_sources::Model as Source;
use db::import_sources as store;
use db::movies::{Metadata, MovieError, NewFile, NewMovie, Patch};
use db::{
    collections, custom_formats, download_clients, indexers, movies, profiles, quality_definitions,
    root_folders, shows, tags,
};
use sea_orm::ConnectionTrait;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use unseenarr_core::custom_format::{
    CustomFormat as CoreCustomFormat, MediaKind, Specification as CoreSpecification,
};
use unseenarr_core::metadata::{CollectionRef, MetadataProvider};
use unseenarr_core::permission::Permission;
use unseenarr_core::profile::{self, Item};
use unseenarr_core::quality::SizeLimits;
use unseenarr_core::root_folder;
use utoipa::ToSchema;

use crate::AppState;
use crate::access::{Caller, ImportRun, Require};
use crate::audit::{Actor, Changes, ClientIp, Event, record};
use crate::error::Problem;
use crate::tmdb;

/// Setting for the total timeout of each request to an import source, in seconds.
pub(crate) const IMPORT_TIMEOUT_KEY: &str = "import.request_timeout_seconds";
/// Smallest accepted import source request timeout, in seconds.
pub(crate) const MIN_IMPORT_TIMEOUT_SECONDS: i64 = 1;
/// Default import source request timeout, in seconds.
pub(crate) const DEFAULT_IMPORT_TIMEOUT_SECONDS: i64 = 300;
/// Largest accepted import source request timeout, in seconds.
pub(crate) const MAX_IMPORT_TIMEOUT_SECONDS: i64 = 86_400;

async fn import_timeout(state: &AppState) -> Duration {
    let seconds = crate::bounded_i64_setting(
        state,
        IMPORT_TIMEOUT_KEY,
        MIN_IMPORT_TIMEOUT_SECONDS,
        MAX_IMPORT_TIMEOUT_SECONDS,
        DEFAULT_IMPORT_TIMEOUT_SECONDS,
    )
    .await;
    Duration::from_secs(seconds as u64)
}

/// How many source resources of one kind were created, found or left out.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, ToSchema)]
pub struct Counts {
    pub created: u32,
    pub matched: u32,
    pub skipped: u32,
}

/// What an import run did, or would do when it is a preview.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub root_folders: Counts,
    pub quality_profiles: Counts,
    pub custom_formats: Counts,
    pub tags: Counts,
    pub collections: Counts,
    pub movies: Counts,
    pub series: Counts,
    pub indexers: Counts,
    pub download_clients: Counts,
    pub quality_definitions: Counts,
    /// Titles of movies that already existed and were merged into. Empty when
    /// the run created every movie.
    pub merged_movies: Vec<String>,
    /// Titles of shows that already existed and were merged into. Empty when
    /// the run created every show.
    pub merged_shows: Vec<String>,
    /// Short lines about what was renamed, left out or needs the user.
    pub notes: Vec<String>,
}

fn failed(error: impl std::fmt::Debug) -> Problem {
    tracing::error!(?error, "radarr import");
    Problem::internal()
}

fn key_unreadable() -> Problem {
    Problem::conflict(
        "import_source_api_key_unreadable",
        "The stored API key cannot be read; enter it again",
    )
}

fn sonarr_failed(error: SonarrError) -> Problem {
    let mut problem = Problem::new(
        StatusCode::BAD_GATEWAY,
        "import_source_failed",
        "The source did not answer",
    );
    problem.detail = Some(error.to_string());
    problem
}

fn radarr_failed(error: RadarrError) -> Problem {
    let mut problem = Problem::new(
        StatusCode::BAD_GATEWAY,
        "import_source_failed",
        "The source did not answer",
    );
    problem.detail = Some(error.to_string());
    problem
}

fn prowlarr_failed(error: ProwlarrError) -> Problem {
    let mut problem = Problem::new(
        StatusCode::BAD_GATEWAY,
        "import_source_failed",
        "The source did not answer",
    );
    problem.detail = Some(error.to_string());
    problem
}

/// The local indexer kind for a Prowlarr protocol, or `None` when the
/// protocol has no local kind.
fn prowlarr_kind(protocol: &str) -> Option<&'static str> {
    if protocol.eq_ignore_ascii_case("torrent") {
        Some("torznab")
    } else if protocol.eq_ignore_ascii_case("usenet") {
        Some("newznab")
    } else {
        None
    }
}

fn trim_separators(path: &str) -> &str {
    path.trim_end_matches(['/', '\\'])
}

fn is_drive_path(path: &str) -> bool {
    let mut bytes = path.bytes();
    bytes.next().is_some_and(|byte| byte.is_ascii_alphabetic()) && bytes.next() == Some(b':')
}

fn is_unc_path(path: &str) -> bool {
    path.starts_with("\\\\") || path.starts_with("//")
}

fn is_windows_path(path: &str) -> bool {
    is_drive_path(path) || is_unc_path(path)
}

fn remote_separator(path: &str) -> char {
    if is_windows_path(path) && path.contains('\\') {
        '\\'
    } else {
        '/'
    }
}

/// The parent of a path reported by a download client, keeping the
/// separator style of that server. Windows paths accept both separators;
/// POSIX paths only `/`. None for a root or a path without a parent.
pub(crate) fn remote_parent(path: &str) -> Option<String> {
    let normalized = if is_windows_path(path) {
        path.replace('\\', "/")
    } else {
        path.to_owned()
    };
    let trimmed = normalized.trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    if is_unc_path(path)
        && trimmed
            .trim_start_matches('/')
            .split('/')
            .filter(|part| !part.is_empty())
            .count()
            <= 2
    {
        return None;
    }
    let index = trimmed.rfind('/')?;
    let mut parent = if index == 0 {
        "/".to_owned()
    } else {
        trimmed[..index].to_owned()
    };
    if is_windows_path(path) && is_drive_path(&parent) && parent.len() == 2 {
        parent.push('/');
    }
    if remote_separator(path) == '\\' {
        parent = parent.replace('/', "\\");
    }
    Some(parent)
}

/// Joins child path parts onto a remote base with the base's separator style.
pub(crate) fn remote_join(base: &str, parts: &[&str]) -> String {
    let separator = remote_separator(base);
    let trimmed = base.trim_end_matches(['/', '\\']);
    let root = trimmed.is_empty()
        || (is_windows_path(base) && is_drive_path(trimmed) && trimmed.len() == 2);
    let mut out = if root {
        format!("{trimmed}{separator}")
    } else {
        trimmed.to_owned()
    };
    for part in parts {
        if !out.ends_with(['/', '\\']) {
            out.push(separator);
        }
        out.push_str(part);
    }
    out
}

fn strip_prefix_ignore_ascii_case<'a>(path: &'a str, prefix: &str) -> Option<&'a str> {
    let head = path.get(..prefix.len())?;
    if head.eq_ignore_ascii_case(prefix) {
        Some(&path[prefix.len()..])
    } else {
        None
    }
}

/// The path on this machine for a path the source reports. The prefixes are
/// the source's and the local one; a path outside the source prefix is kept.
/// A remote `/` root maps POSIX absolute paths and leaves UNC paths unchanged.
/// A backslash separates path parts only in Windows paths and mappings, which
/// have a drive letter or UNC prefix. Windows drive and UNC prefixes match
/// case-insensitively; POSIX paths stay case-sensitive.
pub(crate) fn local_path(
    remote_path: Option<&str>,
    local_path: Option<&str>,
    path: &str,
) -> String {
    let (Some(remote), Some(local)) = (remote_path, local_path) else {
        return path.to_owned();
    };
    let mapping_windows = is_windows_path(remote) || is_windows_path(local);
    let windows = mapping_windows || is_windows_path(path);
    let local_windows = is_windows_path(local);
    let separator = if local_windows && local.contains('\\') {
        '\\'
    } else {
        '/'
    };
    let local_norm = if local_windows {
        local.replace('\\', "/")
    } else {
        local.to_owned()
    };
    let local_trimmed = local_norm.trim_end_matches('/');
    let local_out = if separator == '\\' {
        local_trimmed.replace('/', "\\")
    } else {
        local_trimmed.to_owned()
    };
    let local_is_root = local_trimmed.is_empty()
        || (is_drive_path(local_trimmed)
            && local_trimmed.len() == 2
            && local_norm.len() > local_trimmed.len());
    let remote_norm = if windows {
        remote.replace('\\', "/")
    } else {
        remote.to_owned()
    };
    let remote_trimmed = remote_norm.trim_end_matches('/');
    let path_norm = if windows {
        path.replace('\\', "/")
    } else {
        path.to_owned()
    };
    let rest = if remote == "/" {
        if is_windows_path(path) || path_norm.starts_with("//") {
            return path.to_owned();
        }
        let Some(rest) = path_norm.strip_prefix('/') else {
            return path.to_owned();
        };
        rest
    } else {
        if remote_trimmed.is_empty() {
            return path.to_owned();
        }
        let rest = if is_drive_path(remote) || is_unc_path(remote) {
            strip_prefix_ignore_ascii_case(&path_norm, remote_trimmed)
        } else {
            path_norm.strip_prefix(remote_trimmed)
        };
        let Some(rest) = rest else {
            return path.to_owned();
        };
        if !rest.is_empty() && !rest.starts_with('/') {
            return path.to_owned();
        }
        rest
    };
    let rest = rest.trim_start_matches('/');
    if rest.is_empty() {
        return if local_is_root {
            format!("{local_out}{separator}")
        } else {
            local_out
        };
    }
    let rest = if separator == '\\' {
        rest.replace('/', "\\")
    } else {
        rest.to_owned()
    };
    if local_out.is_empty() {
        format!("{separator}{rest}")
    } else {
        format!("{local_out}{separator}{rest}")
    }
}

/// `path` below `folder`, with `/` between the parts. Separators are
/// normalized only for Windows paths, and a Windows drive or UNC folder
/// prefix matches without regard to case.
pub(crate) fn relative_to(folder: &str, path: &str) -> Option<String> {
    let windows = is_windows_path(folder) || is_windows_path(path);
    let normalize = |value: &str| {
        if windows {
            value.replace('\\', "/")
        } else {
            value.to_owned()
        }
    };
    let folder = normalize(folder);
    let folder = if windows {
        trim_separators(&folder)
    } else {
        folder.trim_end_matches('/')
    };
    let path = normalize(path);
    let rest = if windows {
        strip_prefix_ignore_ascii_case(&path, &format!("{folder}/"))?
    } else {
        path.strip_prefix(&format!("{folder}/"))?
    };
    stays_inside(rest).then(|| rest.to_owned())
}

/// Whether a mapped file path outside the show or movie folder can be stored
/// as it is: an absolute POSIX or Windows file path that is not a bare root
/// and has no `..` component.
pub(crate) fn absolute_file_path(path: &str) -> bool {
    if path.is_empty() || path.ends_with(['/', '\\']) {
        return false;
    }
    let normalized = if is_windows_path(path) {
        path.replace('\\', "/")
    } else {
        path.to_owned()
    };
    if normalized.split('/').any(|part| part == "..") {
        return false;
    }
    if is_unc_path(path) {
        let rest = normalized.trim_start_matches('/');
        let mut parts = rest.split('/').filter(|part| !part.is_empty());
        return parts.next().is_some() && parts.next().is_some() && parts.next().is_some();
    }
    if is_drive_path(path) {
        let bytes = normalized.as_bytes();
        return bytes.len() > 3 && bytes[2] == b'/' && bytes[3..].iter().any(|byte| *byte != b'/');
    }
    normalized
        .strip_prefix('/')
        .is_some_and(|rest| !rest.trim_matches('/').is_empty())
}

/// Whether a path the source names stays below the folder it is joined to.
/// The source is another server, so its paths are not trusted.
fn stays_inside(relative: &str) -> bool {
    crate::movies::relative_path_is_safe(relative)
}

/// A root folder known to an import run: its local id, path without trailing
/// separators and media kind.
#[derive(Clone)]
struct RootEntry {
    id: i32,
    path: String,
    media_kind: String,
}

/// Why `path` cannot become a new root folder, or `None` when it can. An
/// import may run before the disk is mounted here, so a folder that does not
/// exist yet is accepted, unlike on the root folder page.
fn root_path_refusal(path: &str, may_add_roots: bool) -> Option<&'static str> {
    if !may_add_roots {
        return Some("adding a root folder needs `settings:manage`");
    }
    let new = PathBuf::from(path);
    if !new.has_root() {
        return Some("it is not an absolute path on this machine");
    }
    if new.components().any(|part| part == Component::ParentDir) {
        return Some("it contains `..`");
    }
    if new.parent().is_none() {
        return Some("it is the top of a filesystem");
    }
    None
}

/// Whether `path` overlaps any root folder known to the run, as a preview
/// counts it. A run decides with [`root_folders::create_checked`] inside its
/// write transaction.
async fn roots_overlap(path: &str, roots: &[RootEntry]) -> Result<bool, Problem> {
    let new = PathBuf::from(path);
    let roots: Vec<PathBuf> = roots.iter().map(|root| PathBuf::from(&root.path)).collect();
    // Links are resolved, as on the root folder page. A folder that is not
    // there is compared as written.
    tokio::task::spawn_blocking(move || {
        let resolve = |path: PathBuf| std::fs::canonicalize(&path).unwrap_or(path);
        let roots: Vec<PathBuf> = roots.into_iter().map(resolve).collect();
        root_folder::overlap(&resolve(new), roots.iter().map(PathBuf::as_path)).is_some()
    })
    .await
    .map_err(failed)
}

/// Resolves the new path and existing roots off the async runtime, before
/// [`root_folders::create_checked`] starts its write transaction.
async fn prepare_root_check(
    path: &str,
    existing: &[db::entities::root_folders::Model],
) -> Result<root_folders::RootFolderCheck, Problem> {
    let path = PathBuf::from(path);
    let existing = existing.to_vec();
    tokio::task::spawn_blocking(move || root_folders::RootFolderCheck::prepare(&path, &existing))
        .await
        .map_err(failed)
}

fn availability_rank(value: &str) -> Option<u8> {
    match value {
        "announced" => Some(0),
        "inCinemas" => Some(1),
        "released" => Some(2),
        _ => None,
    }
}

/// The earlier of two minimum availabilities; an unknown value keeps `a`.
fn earlier_availability<'a>(a: &'a str, b: &'a str) -> &'a str {
    match (availability_rank(a), availability_rank(b)) {
        (Some(x), Some(y)) if y < x => b,
        _ => a,
    }
}

/// Both tag sets, sorted, once each.
fn tag_union(a: &[i32], b: &[i32]) -> Vec<i32> {
    let mut all: Vec<i32> = a.iter().chain(b).copied().collect();
    all.sort_unstable();
    all.dedup();
    all
}

fn non_empty(text: &str) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// A date, or `None` for an absent one or the .NET minimum.
fn date(value: Option<&Timestamp>) -> Option<String> {
    value
        .and_then(|stamp| non_empty(&stamp.0))
        .filter(|text| !text.starts_with("0001-"))
}

/// The status Unseenarr stores: it has no `tba` or `deleted`.
fn status_wire(status: MovieStatusType) -> &'static str {
    match status {
        MovieStatusType::InCinemas => "inCinemas",
        MovieStatusType::Released => "released",
        _ => "announced",
    }
}

fn last_segment(path: &str) -> String {
    trim_separators(path)
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .to_owned()
}

/// The text of a Sonarr indexer or client field, as [`field_text`] for Radarr.
fn sonarr_field_text(fields: &[arr_compat::sonarr::dto::Field], name: &str) -> Option<String> {
    let value = fields
        .iter()
        .find(|field| field.name == name)?
        .value
        .as_ref()?;
    match value {
        Value::String(text) => non_empty(text),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

fn field_text(fields: &[Field], name: &str) -> Option<String> {
    let value = fields
        .iter()
        .find(|field| field.name == name)?
        .value
        .as_ref()?;
    match value {
        Value::String(text) => non_empty(text),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

/// A resource already in the library: its id and what makes two of them equal.
struct Known {
    id: i32,
    name: String,
    signature: Value,
}

enum Pick {
    Matched(i32),
    Create { name: String, renamed: bool },
    Skip,
}

/// Decides what a source resource named `name` becomes: the same stored one,
/// a new one, or (when `name` is taken by a different one) the same under
/// `alt`.
fn pick(known: &[Known], name: &str, alt: &str, signature: &Value) -> Pick {
    let find = |wanted: &str| known.iter().find(|item| item.name == wanted);
    match find(name) {
        None => Pick::Create {
            name: name.to_owned(),
            renamed: false,
        },
        Some(item) if item.signature == *signature => Pick::Matched(item.id),
        Some(_) => match find(alt) {
            None => Pick::Create {
                name: alt.to_owned(),
                renamed: true,
            },
            Some(item) if item.signature == *signature => Pick::Matched(item.id),
            Some(_) => Pick::Skip,
        },
    }
}

/// Why a remote custom format cannot be stored, if it cannot. Core
/// validation rejects specification types the matcher cannot handle, so a
/// format from a newer Radarr is left out instead of scoring nothing.
fn custom_format_problem(name: &str, signature: &Value) -> Option<String> {
    let specifications: Vec<CoreSpecification> = match serde_json::from_value(signature.clone()) {
        Ok(specifications) => specifications,
        Err(error) => return Some(format!("its specifications cannot be read: {error}")),
    };
    let format = CoreCustomFormat {
        include_custom_format_when_renaming: false,
        name: name.to_owned(),
        kind: MediaKind::Movie,
        specifications,
    };
    format
        .validate()
        .err()
        .map(|error| format!("{}: {}", error.field, error.message))
}

/// What makes two quality profiles equal. Zero scores are left out: a profile
/// stores none for them.
struct ProfileRules<'a> {
    items: &'a Value,
    cutoff: i32,
    language: &'a str,
    upgrade_allowed: bool,
    min_format_score: i32,
    cutoff_format_score: i32,
    min_upgrade_format_score: i32,
    /// Local custom format id and score.
    scores: Vec<(i32, i32)>,
}

impl ProfileRules<'_> {
    fn signature(mut self) -> Value {
        self.scores.retain(|(_, score)| *score != 0);
        self.scores.sort_unstable();
        json!({
            "items": self.items,
            "cutoff": self.cutoff,
            "language": self.language,
            "upgradeAllowed": self.upgrade_allowed,
            "minFormatScore": self.min_format_score,
            "cutoffFormatScore": self.cutoff_format_score,
            "minUpgradeFormatScore": self.min_upgrade_format_score,
            "scores": self.scores,
        })
    }
}

/// Ids of the source ids whose import is running. The server is one process.
// An in-process guard is enough because Unseenarr is a single process; a database
// lock is not used on purpose.
/// It lives in `AppState`, so each app has its own set.
#[derive(Clone, Default)]
pub struct RunSet(Arc<Mutex<HashSet<i32>>>);

/// Holds a source id in its [`RunSet`] until dropped, panic included.
struct RunGuard {
    set: RunSet,
    id: i32,
}

impl RunGuard {
    /// `None` when `id` is already running.
    fn acquire(set: &RunSet, id: i32) -> Option<Self> {
        let mut running = set.0.lock().unwrap_or_else(PoisonError::into_inner);
        // Lazy on purpose: an eagerly built `Self` would be dropped while
        // `running` is locked when `id` is taken, and its `Drop` would deadlock.
        running.insert(id).then(|| Self {
            set: set.clone(),
            id,
        })
    }
}

impl Drop for RunGuard {
    fn drop(&mut self) {
        self.set
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.id);
    }
}

struct Run<'a> {
    state: &'a AppState,
    source: &'a Source,
    apply: bool,
    may_add_roots: bool,
    report: Report,
    synthetic: i32,
    groups: Option<HashSet<String>>,
    /// Local root folders, with their kind.
    roots: Vec<RootEntry>,
    tag_ids: HashMap<i32, i32>,
    format_ids: HashMap<i32, i32>,
    profile_ids: HashMap<i32, i32>,
    /// Local collection id by TMDB id.
    collection_ids: HashMap<i32, i32>,
}

impl Run<'_> {
    fn path(&self, path: &str) -> String {
        local_path(
            self.source.remote_path.as_deref(),
            self.source.local_path.as_deref(),
            path,
        )
    }

    /// Whether the source asked for this group. No list means all of them.
    fn wants(&self, group: &str) -> bool {
        self.groups
            .as_ref()
            .is_none_or(|groups| groups.contains(group))
    }

    /// An id for something a preview would create.
    fn placeholder(&mut self) -> i32 {
        self.synthetic -= 1;
        self.synthetic
    }

    async fn mapped(&self, resource: &str, id: i32) -> Result<Option<i32>, Problem> {
        store::map_get(&self.state.db, self.source.id, resource, id)
            .await
            .map_err(failed)
    }

    async fn remember(&self, resource: &str, id: i32, local: i32) -> Result<(), Problem> {
        if !self.apply {
            return Ok(());
        }
        store::map_put(&self.state.db, self.source.id, resource, id, local)
            .await
            .map_err(failed)
    }

    fn renamed_name(&self, name: &str) -> String {
        format!("{name} ({})", self.source.name)
    }

    async fn root_folders(
        &mut self,
        remote: &[arr_compat::radarr::dto::RootFolderResource],
    ) -> Result<(), Problem> {
        let db = &self.state.db;
        let media_kind = profiles::MOVIE;
        let mut known_rows = root_folders::list(db).await.map_err(failed)?;
        self.roots = known_rows
            .iter()
            .map(|row| RootEntry {
                id: row.id,
                path: trim_separators(&row.path).to_owned(),
                media_kind: row.media_kind.clone(),
            })
            .collect();
        for folder in remote {
            let path = self.path(&folder.path);
            let key = trim_separators(&path).to_owned();
            let mapped = self.mapped(store::ROOT_FOLDER, folder.id).await?;
            if let Some(root) = mapped.and_then(|id| self.roots.iter().find(|root| root.id == id)) {
                if root.media_kind == media_kind {
                    self.report.root_folders.matched += 1;
                } else {
                    self.report.root_folders.skipped += 1;
                    self.report.notes.push(format!(
                        "Root folder {path} skipped: it is a {} root folder.",
                        root.media_kind
                    ));
                }
                continue;
            }
            if let Some(root) = self.roots.iter().find(|root| root.path == key) {
                let id = root.id;
                if root.media_kind == media_kind {
                    self.report.root_folders.matched += 1;
                    self.remember(store::ROOT_FOLDER, folder.id, id).await?;
                } else {
                    self.report.root_folders.skipped += 1;
                    self.report.notes.push(format!(
                        "Root folder {path} skipped: it is a {} root folder.",
                        root.media_kind
                    ));
                }
                continue;
            }
            if let Some(why) = root_path_refusal(&path, self.may_add_roots) {
                self.report.root_folders.skipped += 1;
                self.report
                    .notes
                    .push(format!("Root folder {path} skipped: {why}."));
                continue;
            }
            let id = if self.apply {
                let check = prepare_root_check(&path, &known_rows).await?;
                match root_folders::create_checked(db, path.clone(), media_kind, None, check).await
                {
                    Ok(root_folders::CheckedRoot::Created(created)) => {
                        known_rows.push(created.clone());
                        created.id
                    }
                    Ok(root_folders::CheckedRoot::Existing(existing)) => {
                        if !self.roots.iter().any(|root| root.id == existing.id) {
                            self.roots.push(RootEntry {
                                id: existing.id,
                                path: key,
                                media_kind: existing.media_kind.clone(),
                            });
                        }
                        if existing.media_kind == media_kind {
                            self.report.root_folders.matched += 1;
                            self.remember(store::ROOT_FOLDER, folder.id, existing.id)
                                .await?;
                        } else {
                            self.report.root_folders.skipped += 1;
                            self.report.notes.push(format!(
                                "Root folder {path} skipped: it is a {} root folder.",
                                existing.media_kind
                            ));
                        }
                        continue;
                    }
                    Err(
                        root_folders::CreateRootError::Inside(_)
                        | root_folders::CreateRootError::Contains(_),
                    ) => {
                        self.report.root_folders.skipped += 1;
                        self.report.notes.push(format!(
                            "Root folder {path} skipped: it overlaps another root folder."
                        ));
                        continue;
                    }
                    Err(
                        root_folders::CreateRootError::LibraryNotFound
                        | root_folders::CreateRootError::NoLibrary,
                    ) => {
                        self.report.root_folders.skipped += 1;
                        self.report
                            .notes
                            .push(format!("Root folder {path} skipped: no library exists."));
                        continue;
                    }
                    Err(root_folders::CreateRootError::InvalidKind) => {
                        return Err(failed("invalid root folder kind"));
                    }
                    Err(root_folders::CreateRootError::Db(error)) => {
                        return Err(failed(error));
                    }
                }
            } else {
                if roots_overlap(&path, &self.roots).await? {
                    self.report.root_folders.skipped += 1;
                    self.report.notes.push(format!(
                        "Root folder {path} skipped: it overlaps another root folder."
                    ));
                    continue;
                }
                self.placeholder()
            };
            self.roots.push(RootEntry {
                id,
                path: key,
                media_kind: media_kind.to_owned(),
            });
            self.report.root_folders.created += 1;
            self.remember(store::ROOT_FOLDER, folder.id, id).await?;
        }
        Ok(())
    }

    async fn tags(
        &mut self,
        remote: &[arr_compat::radarr::dto::TagResource],
    ) -> Result<(), Problem> {
        let mut known: Vec<(i32, String)> = tags::list(&self.state.db)
            .await
            .map_err(failed)?
            .into_iter()
            .map(|row| (row.id, row.label))
            .collect();
        for tag in remote {
            let Ok(label) = crate::tags::validate_label(&tag.label) else {
                self.report.tags.skipped += 1;
                self.report.notes.push(format!(
                    "Tag \"{}\" has a label Unseenarr does not accept.",
                    tag.label
                ));
                continue;
            };
            let mapped = self.mapped(store::TAG, tag.id).await?;
            if let Some(id) = mapped.filter(|id| known.iter().any(|(k, _)| k == id)) {
                self.tag_ids.insert(tag.id, id);
                self.report.tags.matched += 1;
                continue;
            }
            if let Some(id) = known.iter().find(|(_, l)| *l == label).map(|(id, _)| *id) {
                self.tag_ids.insert(tag.id, id);
                self.report.tags.matched += 1;
                self.remember(store::TAG, tag.id, id).await?;
                continue;
            }
            let id = if self.apply {
                match tags::create(&self.state.db, label.clone()).await {
                    Ok(row) => row.id,
                    Err(tags::TagError::Db(error)) => return Err(failed(error)),
                    Err(_) => {
                        self.report.tags.skipped += 1;
                        self.report.notes.push(format!(
                            "Tag \"{}\" has a label Unseenarr does not accept.",
                            tag.label
                        ));
                        continue;
                    }
                }
            } else {
                self.placeholder()
            };
            known.push((id, label));
            self.tag_ids.insert(tag.id, id);
            self.report.tags.created += 1;
            self.remember(store::TAG, tag.id, id).await?;
        }
        Ok(())
    }

    async fn custom_formats(
        &mut self,
        remote: &[arr_compat::radarr::dto::CustomFormatResource],
    ) -> Result<(), Problem> {
        let mut known: Vec<Known> = custom_formats::list(&self.state.db)
            .await
            .map_err(failed)?
            .into_iter()
            .map(|row| Known {
                id: row.id,
                name: row.name,
                signature: row.specifications,
            })
            .collect();
        for format in remote {
            let signature = serde_json::to_value(&format.specifications).map_err(failed)?;
            let mapped = self.mapped(store::CUSTOM_FORMAT, format.id).await?;
            if let Some(id) = mapped.filter(|id| known.iter().any(|k| k.id == *id)) {
                self.format_ids.insert(format.id, id);
                self.report.custom_formats.matched += 1;
                continue;
            }
            let alt = self.renamed_name(&format.name);
            match pick(&known, &format.name, &alt, &signature) {
                Pick::Matched(id) => {
                    self.format_ids.insert(format.id, id);
                    self.report.custom_formats.matched += 1;
                    self.remember(store::CUSTOM_FORMAT, format.id, id).await?;
                }
                Pick::Skip => {
                    self.report.custom_formats.skipped += 1;
                    self.report.notes.push(format!(
                        "Custom format \"{}\" differs from the stored one and \"{alt}\" is taken too; skipped.",
                        format.name
                    ));
                }
                Pick::Create { name, renamed } => {
                    if let Some(problem) = custom_format_problem(&name, &signature) {
                        self.report.custom_formats.skipped += 1;
                        self.report.notes.push(format!(
                            "Custom format \"{}\" was left out: {problem}.",
                            format.name
                        ));
                        continue;
                    }
                    if renamed {
                        self.report.notes.push(format!(
                            "Custom format \"{}\" differs from the stored one; imported as \"{name}\".",
                            format.name
                        ));
                    }
                    let id = if self.apply {
                        custom_formats::create(
                            &self.state.db,
                            custom_formats::Values {
                                name: name.clone(),
                                media_kind: db::custom_formats::MOVIE.to_owned(),
                                include_when_renaming: format
                                    .include_custom_format_when_renaming
                                    .unwrap_or(false),
                                specifications: signature.clone(),
                                trash_id: None,
                                trash_synced: false,
                            },
                        )
                        .await
                        .map_err(failed)?
                        .id
                    } else {
                        self.placeholder()
                    };
                    known.push(Known {
                        id,
                        name,
                        signature,
                    });
                    self.format_ids.insert(format.id, id);
                    self.report.custom_formats.created += 1;
                    self.remember(store::CUSTOM_FORMAT, format.id, id).await?;
                }
            }
        }
        Ok(())
    }

    async fn quality_profiles(
        &mut self,
        remote: &[arr_compat::radarr::dto::QualityProfileResource],
    ) -> Result<(), Problem> {
        if self.source.target_quality_profile_id.is_some() {
            if !remote.is_empty() {
                self.report.quality_profiles.skipped += count(remote.len());
                self.report.notes.push(
                    "Quality profiles are not imported: every movie gets the target profile."
                        .to_owned(),
                );
            }
            return Ok(());
        }
        let mut known: Vec<Known> = Vec::new();
        for row in profiles::list(&self.state.db).await.map_err(failed)? {
            let scores = profiles::format_scores(&self.state.db, row.id)
                .await
                .map_err(failed)?
                .into_iter()
                .map(|entry| (entry.custom_format_id, entry.score))
                .collect();
            known.push(Known {
                id: row.id,
                name: row.name,
                signature: ProfileRules {
                    items: &row.items,
                    cutoff: row.cutoff_quality_id,
                    language: &row.language,
                    upgrade_allowed: row.upgrade_allowed,
                    min_format_score: row.min_format_score,
                    cutoff_format_score: row.cutoff_format_score,
                    min_upgrade_format_score: row.min_upgrade_format_score,
                    scores,
                }
                .signature(),
            });
        }
        for item in remote {
            let mapped = self.mapped(store::QUALITY_PROFILE, item.id).await?;
            if let Some(id) = mapped.filter(|id| known.iter().any(|k| k.id == *id)) {
                self.profile_ids.insert(item.id, id);
                self.report.quality_profiles.matched += 1;
                continue;
            }
            let items: Vec<Item> = map::profile_items(item);
            let language = map::language_code(&item.language)
                .unwrap_or_else(|| profile::LANGUAGE_ANY.to_owned());
            let min_upgrade = item.min_upgrade_format_score.max(1);
            let rules = profile::Profile {
                name: item.name.clone(),
                items: items.clone(),
                cutoff_quality_id: item.cutoff,
                language: language.clone(),
                min_format_score: item.min_format_score,
                cutoff_format_score: item.cutoff_format_score,
                min_upgrade_format_score: min_upgrade,
            };
            if let Err((field, message)) = profile::validate(&rules) {
                self.report.quality_profiles.skipped += 1;
                self.report.notes.push(format!(
                    "Quality profile \"{}\" is invalid ({field} {message}); skipped.",
                    item.name
                ));
                continue;
            }
            let items = serde_json::to_value(&items).map_err(failed)?;
            let scores: Vec<(i32, i32)> = item
                .format_items
                .iter()
                .filter_map(|entry| {
                    self.format_ids
                        .get(&entry.format)
                        .map(|id| (*id, entry.score))
                })
                .collect();
            let signature = ProfileRules {
                items: &items,
                cutoff: item.cutoff,
                language: &language,
                upgrade_allowed: item.upgrade_allowed,
                min_format_score: item.min_format_score,
                cutoff_format_score: item.cutoff_format_score,
                min_upgrade_format_score: min_upgrade,
                scores,
            }
            .signature();
            let alt = self.renamed_name(&item.name);
            match pick(&known, &item.name, &alt, &signature) {
                Pick::Matched(id) => {
                    self.profile_ids.insert(item.id, id);
                    self.report.quality_profiles.matched += 1;
                    self.remember(store::QUALITY_PROFILE, item.id, id).await?;
                }
                Pick::Skip => {
                    self.report.quality_profiles.skipped += 1;
                    self.report.notes.push(format!(
                        "Quality profile \"{}\" differs from the stored one and \"{alt}\" is taken too; skipped.",
                        item.name
                    ));
                }
                Pick::Create { name, renamed } => {
                    if renamed {
                        self.report.notes.push(format!(
                            "Quality profile \"{}\" differs from the stored one; imported as \"{name}\".",
                            item.name
                        ));
                    }
                    let id = if self.apply {
                        let scores = item
                            .format_items
                            .iter()
                            .filter_map(|entry| {
                                self.format_ids
                                    .get(&entry.format)
                                    .map(|id| profiles::FormatScore {
                                        custom_format_id: *id,
                                        score: entry.score,
                                    })
                            })
                            .collect();
                        profiles::create(
                            &self.state.db,
                            profiles::Values {
                                name: name.clone(),
                                media_kind: db::profiles::MOVIE.to_owned(),
                                upgrade_allowed: item.upgrade_allowed,
                                cutoff_quality_id: item.cutoff,
                                items: items.clone(),
                                language,
                                min_format_score: item.min_format_score,
                                cutoff_format_score: item.cutoff_format_score,
                                min_upgrade_format_score: min_upgrade,
                                protocol_preference: None,
                                quality_sizes: None,
                                format_scores: scores,
                            },
                        )
                        .await
                        .map_err(failed)?
                        .id
                    } else {
                        self.placeholder()
                    };
                    known.push(Known {
                        id,
                        name,
                        signature,
                    });
                    self.profile_ids.insert(item.id, id);
                    self.report.quality_profiles.created += 1;
                    self.remember(store::QUALITY_PROFILE, item.id, id).await?;
                }
            }
        }
        Ok(())
    }

    async fn collections(
        &mut self,
        remote: &[arr_compat::radarr::dto::CollectionResource],
    ) -> Result<(), Problem> {
        let mut provider: Option<Box<dyn MetadataProvider>> = None;
        for item in remote {
            if let Some(found) = collections::find_by_tmdb_id(&self.state.db, item.tmdb_id)
                .await
                .map_err(failed)?
            {
                self.collection_ids.insert(item.tmdb_id, found.id);
                self.report.collections.matched += 1;
                self.remember(store::COLLECTION, item.id, found.id).await?;
                continue;
            }
            let id = if self.apply {
                if provider.is_none() {
                    provider = Some(tmdb::client(self.state).await?);
                }
                let Some(provider) = provider.as_deref() else {
                    return Err(Problem::internal());
                };
                let id = collections::ensure(
                    &self.state.db,
                    provider,
                    &CollectionRef {
                        tmdb_id: item.tmdb_id,
                        name: item.title.clone(),
                    },
                )
                .await
                .map_err(failed)?;
                collections::update(
                    &self.state.db,
                    id,
                    collections::Patch {
                        monitored: Some(item.monitored),
                        ..collections::Patch::default()
                    },
                )
                .await
                .map_err(failed)?;
                id
            } else {
                self.placeholder()
            };
            self.collection_ids.insert(item.tmdb_id, id);
            self.report.collections.created += 1;
            self.remember(store::COLLECTION, item.id, id).await?;
        }
        Ok(())
    }

    /// Local tag ids for remote ones, sorted. Unmapped remote ids are dropped.
    fn local_tags(&self, remote: &[i32]) -> Vec<i32> {
        let mut tags: Vec<i32> = remote
            .iter()
            .filter_map(|id| self.tag_ids.get(id).copied())
            .collect();
        tags.sort_unstable();
        tags
    }

    fn skip_movie(&mut self, movie: &MovieResource, why: &str) {
        self.report.movies.skipped += 1;
        self.report
            .notes
            .push(format!("Movie \"{}\" skipped: {why}.", movie.title));
    }

    async fn movies(&mut self, stream: &mut MovieStream) -> Result<(), Problem> {
        while let Some(movie) = stream.next().await.map_err(radarr_failed)? {
            self.movie(&movie).await?;
        }
        Ok(())
    }

    async fn movie(&mut self, movie: &MovieResource) -> Result<(), Problem> {
        let profile_id = match self.source.target_quality_profile_id {
            Some(id) => Some(id),
            None => self.profile_ids.get(&movie.quality_profile_id).copied(),
        };
        let Some(profile_id) = profile_id else {
            self.skip_movie(movie, "its quality profile was not imported");
            return Ok(());
        };
        let incoming_tags: Vec<i32> = movie
            .tags
            .iter()
            .filter_map(|id| self.tag_ids.get(id).copied())
            .collect();
        let availability = status_wire(movie.minimum_availability);
        match movies::find_movie_by_tmdb_id(&self.state.db, movie.tmdb_id)
            .await
            .map_err(failed)?
        {
            Some(existing) => {
                if self.mapped(store::MOVIE, movie.id).await?.is_some() {
                    self.report.movies.matched += 1;
                    return Ok(());
                }
                self.report.movies.matched += 1;
                if !movie.title.trim().is_empty() {
                    self.report.merged_movies.push(movie.title.clone());
                }
                if self.apply {
                    self.merge(movie, &existing, profile_id, &incoming_tags, availability)
                        .await?;
                    self.remember(store::MOVIE, movie.id, existing.model.id)
                        .await?;
                } else if let Some(file) = &movie.movie_file {
                    let _ = self.source_movie_file(movie, &existing, file);
                }
            }
            None => {
                // Checked here as well as in the create itself, so a preview
                // counts an excluded movie as skipped, not as one a run would
                // create.
                if db::import_exclusions::is_movie_excluded(&self.state.db, movie.tmdb_id)
                    .await
                    .map_err(failed)?
                {
                    self.skip_movie(movie, "it is on the import exclusion list");
                    return Ok(());
                }
                self.create_movie(movie, profile_id, &incoming_tags, availability)
                    .await?;
            }
        }
        Ok(())
    }

    async fn create_movie(
        &mut self,
        movie: &MovieResource,
        profile_id: i32,
        tag_ids: &[i32],
        availability: &str,
    ) -> Result<(), Problem> {
        let root = self.path(&movie.root_folder_path);
        let Some(root_id) = self
            .roots
            .iter()
            .find(|entry| {
                entry.path == trim_separators(&root) && entry.media_kind == profiles::MOVIE
            })
            .map(|entry| entry.id)
        else {
            self.skip_movie(movie, "its root folder was not imported");
            return Ok(());
        };
        let folder_name = non_empty(&movie.folder_name)
            .map(|name| last_segment(&name))
            .unwrap_or_else(|| last_segment(&movie.path));
        if !stays_inside(&folder_name) {
            self.skip_movie(movie, "it has no usable folder name");
            return Ok(());
        }
        let _folder_guard = self.state.grabs.acquire_folder(root_id, &folder_name).await;
        if movies::folder_taken(&self.state.db, root_id, &folder_name, None)
            .await
            .map_err(failed)?
        {
            self.skip_movie(
                movie,
                "its folder name is already used in the root folder or nested with another title",
            );
            return Ok(());
        }
        if !self.apply {
            self.report.movies.created += 1;
            return Ok(());
        }
        let files: Vec<NewFile> = movie
            .movie_file
            .iter()
            .map(new_file)
            .filter(|file| !file.relative_path.is_empty())
            .collect();
        let new = NewMovie {
            metadata: metadata(movie),
            root_folder_id: root_id,
            folder_name,
            monitored: movie.monitored,
            minimum_availability: availability.to_owned(),
            collection_id: movie
                .collection
                .as_ref()
                .and_then(|c| self.collection_ids.get(&c.tmdb_id).copied()),
        };
        match movies::create_with_files(&self.state.db, new, &[profile_id], tag_ids, &files).await {
            Ok(created) => {
                self.report.movies.created += 1;
                self.remember(store::MOVIE, movie.id, created.model.id)
                    .await?;
                if let Some(file) = &movie.movie_file {
                    let stored = movies::files_of(&self.state.db, created.model.id)
                        .await
                        .map_err(failed)?;
                    if let Some(row) = stored.iter().find(|row| row.movie_profile_id.is_some()) {
                        self.remember(store::MOVIE_FILE, file.id, row.id).await?;
                    }
                }
            }
            Err(MovieError::Excluded) => {
                self.skip_movie(movie, "it is on the import exclusion list");
            }
            Err(MovieError::TmdbTaken | MovieError::FolderTaken) => {
                self.skip_movie(movie, "its folder name is already used in the root folder or nested with another title");
            }
            Err(error) => return Err(failed(error)),
        }
        Ok(())
    }

    /// Merges a movie the library has into the source's view of it. The first
    /// source keeps monitoring, root folder, folder name and primary profile.
    async fn merge(
        &mut self,
        movie: &MovieResource,
        existing: &movies::Movie,
        profile_id: i32,
        incoming_tags: &[i32],
        availability: &str,
    ) -> Result<(), Problem> {
        let db = &self.state.db;
        let id = existing.model.id;
        let mut link = existing
            .profiles
            .iter()
            .find(|link| link.quality_profile_id == profile_id)
            .cloned();
        let added = link.is_none();
        if added {
            let updated = movies::add_profile(db, id, profile_id)
                .await
                .map_err(failed)?;
            link = updated
                .profiles
                .into_iter()
                .find(|link| link.quality_profile_id == profile_id);
        }
        if let (Some(file), Some(link)) = (&movie.movie_file, link) {
            let file_id = self.adopt(movie, existing, file).await?;
            if let Some((file_id, size)) = file_id {
                let swap = match (added, link.file_id) {
                    (false, Some(current)) => movies::files_by_ids(&self.state.db, &[current])
                        .await
                        .map_err(failed)?
                        .get(&current)
                        .is_none_or(|row| size > row.size),
                    _ => true,
                };
                if swap {
                    movies::set_managed_file(&self.state.db, link.id, Some(file_id))
                        .await
                        .map_err(failed)?;
                }
            }
        }
        let tags = tag_union(&existing.tags, incoming_tags);
        let stored = existing.model.minimum_availability.as_str();
        let earlier = earlier_availability(stored, availability);
        let patch = Patch {
            tags: (tags != existing.tags).then_some(tags),
            minimum_availability: (earlier != stored).then(|| earlier.to_owned()),
            ..Patch::default()
        };
        if patch.tags.is_some() || patch.minimum_availability.is_some() {
            movies::update(&self.state.db, id, patch)
                .await
                .map_err(failed)?;
        }
        Ok(())
    }

    /// Whether the source movie's root folder was imported as a movie root.
    fn source_movie_root_imported(&self, movie: &MovieResource) -> bool {
        let root = self.path(&movie.root_folder_path);
        let key = trim_separators(&root);
        self.roots
            .iter()
            .any(|entry| entry.media_kind == profiles::MOVIE && entry.path == key)
    }

    /// Whether `path` lies inside a registered movie root folder.
    fn inside_movie_root(&self, path: &str) -> bool {
        self.roots.iter().any(|entry| {
            entry.media_kind == profiles::MOVIE && relative_to(&entry.path, path).is_some()
        })
    }

    /// The source file resolved against the existing movie's folder. A file
    /// outside the folder is kept at its mapped absolute path when its root
    /// folder was imported and the path lies in a movie root folder, and is
    /// named in the report; a file with no full path or an invalid outside
    /// path is left out.
    fn source_movie_file(
        &mut self,
        movie: &MovieResource,
        existing: &movies::Movie,
        file: &MovieFileResource,
    ) -> Option<NewFile> {
        let Some(mapped) = non_empty(&file.path)
            .map(|path| self.path(&path))
            .filter(|path| !path.is_empty())
        else {
            self.report.notes.push(format!(
                "Movie \"{}\": the file has no full path, so it was not adopted.",
                movie.title
            ));
            return None;
        };
        let mut new = new_file(file);
        let root = self
            .roots
            .iter()
            .find(|entry| entry.id == existing.model.root_folder_id)
            .map(|entry| entry.path.clone())
            .unwrap_or_default();
        let folder = format!("{root}/{}", existing.model.folder_name);
        if let Some(relative) = relative_to(&folder, &mapped) {
            new.relative_path = relative;
        } else if absolute_file_path(&mapped) {
            if !self.source_movie_root_imported(movie) {
                self.report.notes.push(format!(
                    "Movie \"{}\": the file at {mapped} is outside the movie folder and its root folder was not imported, so it was not adopted.",
                    movie.title
                ));
                return None;
            }
            if !self.inside_movie_root(&mapped) {
                self.report.notes.push(format!(
                    "Movie \"{}\": the file at {mapped} is outside the library movie root folders, so it was not adopted.",
                    movie.title
                ));
                return None;
            }
            self.report.notes.push(format!(
                "Movie \"{}\": the file stays at {mapped}, outside the movie folder.",
                movie.title
            ));
            new.relative_path = mapped;
        } else {
            self.report.notes.push(format!(
                "Movie \"{}\": the file at {mapped} is outside the movie folder and is not an absolute file path, so it was not adopted.",
                movie.title
            ));
            return None;
        }
        Some(new)
    }

    /// Stores the source's file as a file of the existing movie. Returns its
    /// id and size, whether it was new or already stored.
    async fn adopt(
        &mut self,
        movie: &MovieResource,
        existing: &movies::Movie,
        file: &MovieFileResource,
    ) -> Result<Option<(i32, i64)>, Problem> {
        let Some(new) = self.source_movie_file(movie, existing, file) else {
            return Ok(None);
        };
        let db = &self.state.db;
        movies::adopt_files(db, existing.model.id, std::slice::from_ref(&new))
            .await
            .map_err(failed)?;
        let stored = movies::files_of(db, existing.model.id)
            .await
            .map_err(failed)?;
        Ok(stored
            .iter()
            .find(|row| row.relative_path == new.relative_path)
            .map(|row| (row.id, row.size)))
    }

    /// Applies the source's global size limits to the rows it lists. A quality
    /// the library does not have is skipped: the qualities are ours, not its.
    /// A definition whose limits fail validation is skipped too, as with a
    /// change through the API (docs/07-release-scoring.md).
    async fn quality_definitions(
        &mut self,
        remote: &[QualityDefinitionResource],
    ) -> Result<(), Problem> {
        for definition in remote {
            let id = definition.quality.id;
            let Some(current) = quality_definitions::find(&self.state.db, id)
                .await
                .map_err(failed)?
            else {
                self.report.quality_definitions.skipped += 1;
                continue;
            };
            let values = quality_definitions::Values {
                title: non_empty(&definition.title).unwrap_or_else(|| current.title.clone()),
                min_size: definition.min_size.unwrap_or(current.min_size),
                preferred_size: definition.preferred_size,
                max_size: definition.max_size,
            };
            let limits = SizeLimits {
                min: values.min_size,
                preferred: values.preferred_size,
                max: values.max_size,
            };
            if limits.validate().is_err() {
                self.report.quality_definitions.skipped += 1;
                continue;
            }
            if values.title == current.title
                && values.min_size == current.min_size
                && values.preferred_size == current.preferred_size
                && values.max_size == current.max_size
            {
                self.report.quality_definitions.matched += 1;
                continue;
            }
            if self.apply {
                quality_definitions::update(&self.state.db, id, values)
                    .await
                    .map_err(failed)?;
            }
            self.report.quality_definitions.created += 1;
        }
        Ok(())
    }

    async fn indexers(
        &mut self,
        remote: &[arr_compat::radarr::dto::IndexerResource],
    ) -> Result<(), Problem> {
        let mut known: Vec<(i32, String)> = indexers::list(&self.state.db)
            .await
            .map_err(failed)?
            .into_iter()
            .map(|row| (row.model.id, row.model.name))
            .collect();
        let mut arrived = false;
        for item in remote {
            let url = field_text(&item.fields, "baseUrl");
            let (true, Some(url)) = (item.implementation.eq_ignore_ascii_case("torznab"), url)
            else {
                self.report.indexers.skipped += 1;
                continue;
            };
            let mapped = self.mapped(store::INDEXER, item.id).await?;
            if mapped.is_some_and(|id| known.iter().any(|(k, _)| *k == id)) {
                self.report.indexers.matched += 1;
                continue;
            }
            if let Some(id) = known
                .iter()
                .find(|(_, n)| *n == item.name)
                .map(|(id, _)| *id)
            {
                self.report.indexers.matched += 1;
                self.remember(store::INDEXER, item.id, id).await?;
                continue;
            }
            let id = if self.apply {
                indexers::create(
                    &self.state.db,
                    indexers::Values {
                        name: item.name.clone(),
                        kind: "torznab".to_owned(),
                        url,
                        api_key: String::new(),
                        categories: json!([]),
                        tv_categories: json!([]),
                        priority: item.priority,
                        proxy_id: None,
                        minimum_delay_seconds: 0,
                        query_limit: 0,
                        query_limit_period: "day".to_owned(),
                        grab_limit: 0,
                        grab_limit_period: "day".to_owned(),
                        request_timeout_seconds: db::indexers::DEFAULT_REQUEST_TIMEOUT_SECONDS,
                        minimum_seeders: None,
                        seed_ratio: None,
                        seed_time_minutes: None,
                        season_pack_seed_time_minutes: None,
                        seed_rule: "both".into(),
                        prefer_magnet: true,
                        definition_id: None,
                        settings: serde_json::json!({}),
                        enabled: false,
                        enable_rss: item.enable_rss,
                        enable_automatic_search: item.enable_automatic_search,
                        enable_interactive_search: item.enable_interactive_search,
                        enable_cross_seed: false,
                        tags: self.local_tags(&item.tags),
                    },
                )
                .await
                .map_err(failed)?
                .model
                .id
            } else {
                self.placeholder()
            };
            known.push((id, item.name.clone()));
            arrived = true;
            self.report.indexers.created += 1;
            self.remember(store::INDEXER, item.id, id).await?;
        }
        if arrived {
            self.report.notes.push(
                "Indexers arrive disabled without an API key: enter the keys, then enable them."
                    .to_owned(),
            );
        }
        Ok(())
    }

    async fn prowlarr_indexers(
        &mut self,
        remote: &[arr_compat::prowlarr::dto::IndexerResource],
        base_url: &str,
    ) -> Result<(), Problem> {
        let mut known: Vec<Known> = indexers::list(&self.state.db)
            .await
            .map_err(failed)?
            .into_iter()
            .map(|row| Known {
                id: row.model.id,
                name: row.model.name.clone(),
                signature: json!({"kind": row.model.kind, "url": row.model.url}),
            })
            .collect();
        let mut arrived = false;
        for item in remote {
            let Some(kind) = prowlarr_kind(&item.protocol) else {
                self.report.indexers.skipped += 1;
                continue;
            };
            let url = feed_url(base_url, item.id)
                .map_err(|error| prowlarr_failed(ProwlarrError::Url(error)))?;
            let signature = json!({"kind": kind, "url": url});
            let mapped = self.mapped(store::INDEXER, item.id).await?;
            if mapped.is_some_and(|id| known.iter().any(|k| k.id == id)) {
                self.report.indexers.matched += 1;
                continue;
            }
            let alt = self.renamed_name(&item.name);
            match pick(&known, &item.name, &alt, &signature) {
                Pick::Matched(id) => {
                    self.report.indexers.matched += 1;
                    self.remember(store::INDEXER, item.id, id).await?;
                }
                Pick::Skip => {
                    self.report.indexers.skipped += 1;
                    self.report.notes.push(format!(
                        "Indexer \"{}\" differs from the stored one and \"{alt}\" is taken too; skipped.",
                        item.name
                    ));
                }
                Pick::Create { name, renamed } => {
                    if renamed {
                        self.report.notes.push(format!(
                            "Indexer \"{}\" differs from the stored one; imported as \"{name}\".",
                            item.name
                        ));
                    }
                    // Prowlarr reports one category list. Split the TV range
                    // (5000 to 5999) out so TV search gets its own categories
                    // and movie search stays on the rest.
                    let (tv_categories, categories): (Vec<i32>, Vec<i32>) = item
                        .categories()
                        .into_iter()
                        .partition(|id| (5000..6000).contains(id));
                    let id = if self.apply {
                        indexers::create(
                            &self.state.db,
                            indexers::Values {
                                name: name.clone(),
                                kind: kind.to_owned(),
                                url,
                                api_key: self.source.api_key.clone(),
                                categories: json!(categories),
                                tv_categories: json!(tv_categories),
                                priority: item.priority.clamp(1, 50),
                                proxy_id: None,
                                minimum_delay_seconds: 0,
                                query_limit: 0,
                                query_limit_period: "day".to_owned(),
                                grab_limit: 0,
                                grab_limit_period: "day".to_owned(),
                                request_timeout_seconds:
                                    db::indexers::DEFAULT_REQUEST_TIMEOUT_SECONDS,
                                minimum_seeders: None,
                                seed_ratio: None,
                                seed_time_minutes: None,
                                season_pack_seed_time_minutes: None,
                                seed_rule: "both".into(),
                                prefer_magnet: true,
                                definition_id: None,
                                settings: serde_json::json!({}),
                                enabled: true,
                                enable_rss: item.enable_rss,
                                enable_automatic_search: item.enable_automatic_search,
                                enable_interactive_search: item.enable_interactive_search,
                                enable_cross_seed: false,
                                tags: Vec::new(),
                            },
                        )
                        .await
                        .map_err(failed)?
                        .model
                        .id
                    } else {
                        self.placeholder()
                    };
                    known.push(Known {
                        id,
                        name,
                        signature,
                    });
                    arrived = true;
                    self.report.indexers.created += 1;
                    self.remember(store::INDEXER, item.id, id).await?;
                }
            }
        }
        if arrived {
            self.report.notes.push(
                "Indexers point at Prowlarr's per-indexer feed and use its API key.".to_owned(),
            );
        }
        Ok(())
    }

    async fn download_clients(
        &mut self,
        remote: &[arr_compat::radarr::dto::DownloadClientResource],
    ) -> Result<(), Problem> {
        let mut known: Vec<(i32, String)> = download_clients::list(&self.state.db)
            .await
            .map_err(failed)?
            .into_iter()
            .map(|row| (row.model.id, row.model.name))
            .collect();
        let mut arrived = false;
        for item in remote {
            let host = field_text(&item.fields, "host");
            let (true, Some(host)) = (
                item.implementation.eq_ignore_ascii_case("qbittorrent"),
                host,
            ) else {
                self.report.download_clients.skipped += 1;
                continue;
            };
            let mapped = self.mapped(store::DOWNLOAD_CLIENT, item.id).await?;
            if mapped.is_some_and(|id| known.iter().any(|(k, _)| *k == id)) {
                self.report.download_clients.matched += 1;
                continue;
            }
            if let Some(id) = known
                .iter()
                .find(|(_, n)| *n == item.name)
                .map(|(id, _)| *id)
            {
                self.report.download_clients.matched += 1;
                self.remember(store::DOWNLOAD_CLIENT, item.id, id).await?;
                continue;
            }
            let scheme = if matches!(
                item.fields
                    .iter()
                    .find(|field| field.name == "useSsl")
                    .and_then(|field| field.value.as_ref()),
                Some(Value::Bool(true))
            ) {
                "https"
            } else {
                "http"
            };
            let port = field_text(&item.fields, "port")
                .map(|port| format!(":{port}"))
                .unwrap_or_default();
            let base = field_text(&item.fields, "urlBase")
                .map(|base| format!("/{}", base.trim_matches('/')))
                .filter(|base| base != "/")
                .unwrap_or_default();
            let url = format!("{scheme}://{host}{port}{base}");
            let id = if self.apply {
                download_clients::create(
                    &self.state.db,
                    download_clients::Values {
                        name: item.name.clone(),
                        kind: "qbittorrent".to_owned(),
                        url,
                        username: field_text(&item.fields, "username"),
                        password: None,
                        api_key: None,
                        category: field_text(&item.fields, "movieCategory").unwrap_or_default(),
                        remote_path: None,
                        local_path: None,
                        enabled: false,
                        remove_completed: false,
                        priority: item.priority.clamp(1, 50),
                        tags: self.local_tags(&item.tags),
                    },
                )
                .await
                .map_err(failed)?
                .model
                .id
            } else {
                self.placeholder()
            };
            known.push((id, item.name.clone()));
            arrived = true;
            self.report.download_clients.created += 1;
            self.remember(store::DOWNLOAD_CLIENT, item.id, id).await?;
        }
        if arrived {
            self.report.notes.push(
                "Download clients arrive disabled without a password: enter it, then enable them."
                    .to_owned(),
            );
        }
        Ok(())
    }
}

/// The status Unseenarr stores for a Sonarr series. `deleted` has no stored
/// equivalent read back by the compat API, so it reads as ended.
fn series_status_wire(status: SeriesStatusType) -> &'static str {
    match status {
        SeriesStatusType::Continuing => "continuing",
        SeriesStatusType::Upcoming => "upcoming",
        _ => "ended",
    }
}

/// The year of a series: its year, or the year of its first airing.
fn series_year(series: &SeriesResource) -> Option<i32> {
    if series.year > 0 {
        return Some(series.year);
    }
    let aired = series.first_aired.as_ref()?.0.clone();
    aired.get(..4)?.parse().ok()
}

/// The stored poster path of a series: the TMDB path when the source gives
/// a TMDB image URL, else the URL itself.
fn series_poster(series: &SeriesResource) -> Option<String> {
    let cover = series
        .images
        .iter()
        .find(|cover| cover.cover_type == arr_compat::sonarr::dto::MediaCoverTypes::Poster)?;
    let url = non_empty(&cover.remote_url).or_else(|| non_empty(&cover.url))?;
    const TMDB: &str = "https://image.tmdb.org/t/p/original";
    Some(url.strip_prefix(TMDB).unwrap_or(&url).to_owned())
}

/// The integer list of a Sonarr indexer field (`tvCategories`), if it holds one.
fn field_ints(fields: &[arr_compat::sonarr::dto::Field], name: &str) -> Vec<i32> {
    let Some(value) = fields
        .iter()
        .find(|field| field.name == name)
        .and_then(|field| field.value.as_ref())
    else {
        return Vec::new();
    };
    match value {
        Value::Array(items) => items
            .iter()
            .filter_map(|item| item.as_i64().and_then(|number| i32::try_from(number).ok()))
            .collect(),
        _ => Vec::new(),
    }
}

/// One import run against a Sonarr source. Mirrors [`Run`] for Radarr; the
/// two DTO sets differ enough (show profiles, episodes) to keep them apart.
struct SonarrRun<'a> {
    state: &'a AppState,
    source: &'a Source,
    apply: bool,
    may_add_roots: bool,
    report: Report,
    synthetic: i32,
    groups: Option<HashSet<String>>,
    roots: Vec<RootEntry>,
    tag_ids: HashMap<i32, i32>,
    profile_ids: HashMap<i32, i32>,
    taken_show_folders: HashSet<(i32, String)>,
    /// Shows this run creates that are numbered by TVDB.
    tvdb_numbered_created: u32,
}

impl SonarrRun<'_> {
    fn path(&self, path: &str) -> String {
        local_path(
            self.source.remote_path.as_deref(),
            self.source.local_path.as_deref(),
            path,
        )
    }

    fn wants(&self, group: &str) -> bool {
        self.groups
            .as_ref()
            .is_none_or(|groups| groups.contains(group))
    }

    fn placeholder(&mut self) -> i32 {
        self.synthetic -= 1;
        self.synthetic
    }

    async fn mapped(&self, resource: &str, id: i32) -> Result<Option<i32>, Problem> {
        store::map_get(&self.state.db, self.source.id, resource, id)
            .await
            .map_err(failed)
    }

    async fn remember(&self, resource: &str, id: i32, local: i32) -> Result<(), Problem> {
        if !self.apply {
            return Ok(());
        }
        store::map_put(&self.state.db, self.source.id, resource, id, local)
            .await
            .map_err(failed)
    }

    fn renamed_name(&self, name: &str) -> String {
        format!("{name} ({})", self.source.name)
    }

    fn local_tags(&self, remote: &[i32]) -> Vec<i32> {
        let mut tags: Vec<i32> = remote
            .iter()
            .filter_map(|id| self.tag_ids.get(id).copied())
            .collect();
        tags.sort_unstable();
        tags
    }

    async fn root_folders(
        &mut self,
        remote: &[arr_compat::sonarr::dto::RootFolderResource],
    ) -> Result<(), Problem> {
        let db = &self.state.db;
        let media_kind = profiles::SHOW;
        let mut known_rows = root_folders::list(db).await.map_err(failed)?;
        self.roots = known_rows
            .iter()
            .map(|row| RootEntry {
                id: row.id,
                path: trim_separators(&row.path).to_owned(),
                media_kind: row.media_kind.clone(),
            })
            .collect();
        for folder in remote {
            let path = self.path(&folder.path);
            let key = trim_separators(&path).to_owned();
            let mapped = self.mapped(store::ROOT_FOLDER, folder.id).await?;
            if let Some(index) =
                mapped.and_then(|id| self.roots.iter().position(|root| root.id == id))
            {
                if self.root_usable(index, &path).await? {
                    self.report.root_folders.matched += 1;
                } else {
                    self.report.root_folders.skipped += 1;
                }
                continue;
            }
            if let Some(index) = self.roots.iter().position(|root| root.path == key) {
                if self.root_usable(index, &path).await? {
                    let id = self.roots[index].id;
                    self.report.root_folders.matched += 1;
                    self.remember(store::ROOT_FOLDER, folder.id, id).await?;
                } else {
                    self.report.root_folders.skipped += 1;
                }
                continue;
            }
            if let Some(why) = root_path_refusal(&path, self.may_add_roots) {
                self.report.root_folders.skipped += 1;
                self.report
                    .notes
                    .push(format!("Root folder {path} skipped: {why}."));
                continue;
            }
            let id = if self.apply {
                let check = prepare_root_check(&path, &known_rows).await?;
                match root_folders::create_checked(db, path.clone(), media_kind, None, check).await
                {
                    Ok(root_folders::CheckedRoot::Created(created)) => {
                        known_rows.push(created.clone());
                        created.id
                    }
                    Ok(root_folders::CheckedRoot::Existing(existing)) => {
                        let index = if let Some(index) =
                            self.roots.iter().position(|root| root.id == existing.id)
                        {
                            index
                        } else {
                            self.roots.push(RootEntry {
                                id: existing.id,
                                path: key,
                                media_kind: existing.media_kind,
                            });
                            self.roots.len() - 1
                        };
                        if self.root_usable(index, &path).await? {
                            let id = self.roots[index].id;
                            self.report.root_folders.matched += 1;
                            self.remember(store::ROOT_FOLDER, folder.id, id).await?;
                        } else {
                            self.report.root_folders.skipped += 1;
                        }
                        continue;
                    }
                    Err(
                        root_folders::CreateRootError::Inside(_)
                        | root_folders::CreateRootError::Contains(_),
                    ) => {
                        self.report.root_folders.skipped += 1;
                        self.report.notes.push(format!(
                            "Root folder {path} skipped: it overlaps another root folder."
                        ));
                        continue;
                    }
                    Err(
                        root_folders::CreateRootError::LibraryNotFound
                        | root_folders::CreateRootError::NoLibrary,
                    ) => {
                        self.report.root_folders.skipped += 1;
                        self.report
                            .notes
                            .push(format!("Root folder {path} skipped: no library exists."));
                        continue;
                    }
                    Err(root_folders::CreateRootError::InvalidKind) => {
                        return Err(failed("invalid root folder kind"));
                    }
                    Err(root_folders::CreateRootError::Db(error)) => {
                        return Err(failed(error));
                    }
                }
            } else {
                if roots_overlap(&path, &self.roots).await? {
                    self.report.root_folders.skipped += 1;
                    self.report.notes.push(format!(
                        "Root folder {path} skipped: it overlaps another root folder."
                    ));
                    continue;
                }
                self.placeholder()
            };
            self.roots.push(RootEntry {
                id,
                path: key,
                media_kind: media_kind.to_owned(),
            });
            self.report.root_folders.created += 1;
            self.remember(store::ROOT_FOLDER, folder.id, id).await?;
        }
        // Seed the folder names in the library once, so each series checks
        // an in-memory set; the create transaction still checks the database
        // for concurrent adds.
        let root_ids: Vec<i32> = self
            .roots
            .iter()
            .map(|root| root.id)
            .filter(|id| *id > 0)
            .collect();
        for root_id in root_ids {
            for name in root_folders::show_folder_names(&self.state.db, root_id)
                .await
                .map_err(failed)?
            {
                self.taken_show_folders
                    .insert((root_id, root_folder::folder_key(&name)));
            }
            for name in root_folders::movie_folder_names(&self.state.db, root_id)
                .await
                .map_err(failed)?
            {
                self.taken_show_folders
                    .insert((root_id, root_folder::folder_key(&name)));
            }
        }
        Ok(())
    }

    /// Whether the root folder at `index` can hold imported shows. A folder
    /// stored as a movie root folder is repaired to `show` only when it holds
    /// shows and no movies, matching the repair migration; a folder holding
    /// movies or no shows is refused and reported.
    async fn root_usable(&mut self, index: usize, path: &str) -> Result<bool, Problem> {
        let kind = self.roots[index].media_kind.clone();
        if kind == profiles::SHOW {
            return Ok(true);
        }
        if kind != profiles::MOVIE {
            self.report.notes.push(format!(
                "Root folder {path} skipped: it is a {kind} root folder."
            ));
            return Ok(false);
        }
        let id = self.roots[index].id;
        let repairable = if self.apply {
            match root_folders::set_kind(&self.state.db, id, profiles::SHOW).await {
                Ok(_) => true,
                Err(root_folders::RootFolderError::InUse) => false,
                Err(error) => return Err(failed(error)),
            }
        } else {
            root_folders::can_set_kind(&self.state.db, id, profiles::SHOW)
                .await
                .map_err(failed)?
        };
        if !repairable {
            self.report.notes.push(format!(
                "Root folder {path} skipped: it is a {kind} root folder."
            ));
            return Ok(false);
        }
        // A preview records the repair in memory too, so its series resolve
        // to this folder as they will in the run.
        self.roots[index].media_kind = profiles::SHOW.to_owned();
        let note = if self.apply {
            format!("Root folder {path} was a movie root folder and now holds shows.")
        } else {
            format!("Root folder {path} is a movie root folder and would be changed to show.")
        };
        self.report.notes.push(note);
        Ok(true)
    }

    async fn tags(
        &mut self,
        remote: &[arr_compat::sonarr::dto::TagResource],
    ) -> Result<(), Problem> {
        let mut known: Vec<(i32, String)> = tags::list(&self.state.db)
            .await
            .map_err(failed)?
            .into_iter()
            .map(|row| (row.id, row.label))
            .collect();
        for tag in remote {
            let Ok(label) = crate::tags::validate_label(&tag.label) else {
                self.report.tags.skipped += 1;
                self.report.notes.push(format!(
                    "Tag \"{}\" has a label Unseenarr does not accept.",
                    tag.label
                ));
                continue;
            };
            let mapped = self.mapped(store::TAG, tag.id).await?;
            if let Some(id) = mapped.filter(|id| known.iter().any(|(k, _)| k == id)) {
                self.tag_ids.insert(tag.id, id);
                self.report.tags.matched += 1;
                continue;
            }
            if let Some(id) = known.iter().find(|(_, l)| *l == label).map(|(id, _)| *id) {
                self.tag_ids.insert(tag.id, id);
                self.report.tags.matched += 1;
                self.remember(store::TAG, tag.id, id).await?;
                continue;
            }
            let id = if self.apply {
                match tags::create(&self.state.db, label.clone()).await {
                    Ok(row) => row.id,
                    Err(tags::TagError::Db(error)) => return Err(failed(error)),
                    Err(_) => {
                        self.report.tags.skipped += 1;
                        self.report.notes.push(format!(
                            "Tag \"{}\" has a label Unseenarr does not accept.",
                            tag.label
                        ));
                        continue;
                    }
                }
            } else {
                self.placeholder()
            };
            known.push((id, label));
            self.tag_ids.insert(tag.id, id);
            self.report.tags.created += 1;
            self.remember(store::TAG, tag.id, id).await?;
        }
        Ok(())
    }

    async fn quality_profiles(
        &mut self,
        remote: &[arr_compat::sonarr::dto::QualityProfileResource],
    ) -> Result<(), Problem> {
        if self.source.target_quality_profile_id.is_some() {
            if !remote.is_empty() {
                self.report.quality_profiles.skipped += count(remote.len());
                self.report.notes.push(
                    "Quality profiles are not imported: every show gets the target profile."
                        .to_owned(),
                );
            }
            return Ok(());
        }
        if remote
            .iter()
            .any(|profile| profile.format_items.iter().any(|item| item.score != 0))
        {
            self.report.notes.push(
                "Custom format scores are not imported from Sonarr; quality profiles carry no format scores."
                    .to_owned(),
            );
        }
        let mut known: Vec<Known> = Vec::new();
        for row in profiles::list_for_kind(&self.state.db, profiles::SHOW)
            .await
            .map_err(failed)?
        {
            let scores = profiles::format_scores(&self.state.db, row.id)
                .await
                .map_err(failed)?
                .into_iter()
                .map(|entry| (entry.custom_format_id, entry.score))
                .collect();
            known.push(Known {
                id: row.id,
                name: row.name,
                signature: ProfileRules {
                    items: &row.items,
                    cutoff: row.cutoff_quality_id,
                    language: &row.language,
                    upgrade_allowed: row.upgrade_allowed,
                    min_format_score: row.min_format_score,
                    cutoff_format_score: row.cutoff_format_score,
                    min_upgrade_format_score: row.min_upgrade_format_score,
                    scores,
                }
                .signature(),
            });
        }
        for item in remote {
            let mapped = self.mapped(store::QUALITY_PROFILE, item.id).await?;
            if let Some(id) = mapped.filter(|id| known.iter().any(|k| k.id == *id)) {
                self.profile_ids.insert(item.id, id);
                self.report.quality_profiles.matched += 1;
                continue;
            }
            let Some(cutoff) = sonarr_map::profile_cutoff(item) else {
                self.report.quality_profiles.skipped += 1;
                self.report.notes.push(format!(
                    "Quality profile \"{}\" has a cutoff quality Unseenarr does not know; skipped.",
                    item.name
                ));
                continue;
            };
            let items = sonarr_map::profile_items(item);
            let language = profile::LANGUAGE_ANY.to_owned();
            let min_upgrade = item.min_upgrade_format_score.max(1);
            let rules = profile::Profile {
                name: item.name.clone(),
                items: items.clone(),
                cutoff_quality_id: cutoff,
                language: language.clone(),
                min_format_score: item.min_format_score,
                cutoff_format_score: item.cutoff_format_score,
                min_upgrade_format_score: min_upgrade,
            };
            if let Err((field, message)) = profile::validate(&rules) {
                self.report.quality_profiles.skipped += 1;
                self.report.notes.push(format!(
                    "Quality profile \"{}\" is invalid ({field} {message}); skipped.",
                    item.name
                ));
                continue;
            }
            let items_value = serde_json::to_value(&items).map_err(failed)?;
            let signature = ProfileRules {
                items: &items_value,
                cutoff,
                language: &language,
                upgrade_allowed: item.upgrade_allowed,
                min_format_score: item.min_format_score,
                cutoff_format_score: item.cutoff_format_score,
                min_upgrade_format_score: min_upgrade,
                scores: Vec::new(),
            }
            .signature();
            let alt = self.renamed_name(&item.name);
            match pick(&known, &item.name, &alt, &signature) {
                Pick::Matched(id) => {
                    self.profile_ids.insert(item.id, id);
                    self.report.quality_profiles.matched += 1;
                    self.remember(store::QUALITY_PROFILE, item.id, id).await?;
                }
                Pick::Skip => {
                    self.report.quality_profiles.skipped += 1;
                    self.report.notes.push(format!(
                        "Quality profile \"{}\" differs from the stored one and \"{alt}\" is taken too; skipped.",
                        item.name
                    ));
                }
                Pick::Create { name, renamed } => {
                    if renamed {
                        self.report.notes.push(format!(
                            "Quality profile \"{}\" differs from the stored one; imported as \"{name}\".",
                            item.name
                        ));
                    }
                    let id = if self.apply {
                        profiles::create(
                            &self.state.db,
                            profiles::Values {
                                name: name.clone(),
                                media_kind: profiles::SHOW.to_owned(),
                                upgrade_allowed: item.upgrade_allowed,
                                cutoff_quality_id: cutoff,
                                items: items_value.clone(),
                                language,
                                min_format_score: item.min_format_score,
                                cutoff_format_score: item.cutoff_format_score,
                                min_upgrade_format_score: min_upgrade,
                                protocol_preference: None,
                                quality_sizes: None,
                                format_scores: Vec::new(),
                            },
                        )
                        .await
                        .map_err(failed)?
                        .id
                    } else {
                        self.placeholder()
                    };
                    known.push(Known {
                        id,
                        name,
                        signature,
                    });
                    self.profile_ids.insert(item.id, id);
                    self.report.quality_profiles.created += 1;
                    self.remember(store::QUALITY_PROFILE, item.id, id).await?;
                }
            }
        }
        Ok(())
    }

    fn skip_series(&mut self, series: &SeriesResource, why: &str) {
        self.report.series.skipped += 1;
        self.report
            .notes
            .push(format!("Show \"{}\" skipped: {why}.", series.title));
    }

    /// The files of a series' episodes, deduplicated by source file id, as
    /// `(source file id, file to store)` pairs.
    fn episode_files(
        &mut self,
        series: &SeriesResource,
        episodes: &[arr_compat::sonarr::dto::EpisodeResource],
        folder: &str,
    ) -> Vec<(i32, shows::AdoptedEpisodeFile)> {
        let mut files: Vec<(i32, shows::AdoptedEpisodeFile)> = Vec::new();
        for episode in episodes {
            let Some(file) = &episode.episode_file else {
                continue;
            };
            let key = (episode.season_number, episode.episode_number);
            if let Some((_, known)) = files.iter_mut().find(|(id, _)| *id == file.id) {
                if !known.episodes.contains(&key) {
                    known.episodes.push(key);
                }
                continue;
            }
            let Some(mut adopted) = self.adopted_file(series, file, folder, key) else {
                continue;
            };
            adopted.episodes.push(key);
            files.push((file.id, adopted));
        }
        files
    }

    fn adopted_file(
        &mut self,
        series: &SeriesResource,
        file: &EpisodeFileResource,
        folder: &str,
        (season, episode): (i32, i32),
    ) -> Option<shows::AdoptedEpisodeFile> {
        let label = format!("episode file {} (S{season:02}E{episode:02})", file.id);
        let Some(mapped) = non_empty(&file.path)
            .map(|path| self.path(&path))
            .filter(|path| !path.is_empty())
        else {
            self.report.notes.push(format!(
                "Show \"{}\": {label} has no full path, so it was not adopted.",
                series.title
            ));
            return None;
        };
        let relative_path = match relative_to(folder, &mapped) {
            Some(relative) => relative,
            None if absolute_file_path(&mapped) => {
                self.report.notes.push(format!(
                    "Show \"{}\": the file stays at {mapped}, outside the show folder.",
                    series.title
                ));
                mapped
            }
            None => {
                self.report.notes.push(format!(
                    "Show \"{}\": {label} at {mapped} is outside the show folder and is not an absolute file path, so it was not adopted.",
                    series.title
                ));
                return None;
            }
        };
        Some(shows::AdoptedEpisodeFile {
            relative_path,
            size: file.size,
            quality_id: sonarr_map::episode_quality_id(file),
            release_group: non_empty(&file.release_group),
            scene_name: non_empty(&file.scene_name),
            indexer_flags: sonarr_indexer_flags(file.indexer_flags),
            languages: file
                .languages
                .iter()
                .filter_map(sonarr_map::language_code)
                .collect(),
            episodes: Vec::new(),
        })
    }

    /// Records the local id of each stored episode file in the import map.
    async fn remember_episode_files(
        &self,
        show_id: i32,
        files: &[(i32, shows::AdoptedEpisodeFile)],
    ) -> Result<(), Problem> {
        if !self.apply {
            return Ok(());
        }
        let stored = shows::files_of(&self.state.db, show_id)
            .await
            .map_err(failed)?;
        for (source_id, file) in files {
            if let Some(row) = stored
                .iter()
                .find(|row| row.relative_path == file.relative_path)
            {
                self.remember(store::EPISODE_FILE, *source_id, row.id)
                    .await?;
            }
        }
        Ok(())
    }

    /// Sets the stored episodes' monitored flags to the source's.
    async fn fix_episode_monitored(
        &self,
        show_id: i32,
        episodes: &[arr_compat::sonarr::dto::EpisodeResource],
    ) -> Result<(), Problem> {
        if !self.apply {
            return Ok(());
        }
        let stored = shows::episodes_of(&self.state.db, show_id)
            .await
            .map_err(failed)?;
        let mut on: Vec<i32> = Vec::new();
        let mut off: Vec<i32> = Vec::new();
        for episode in episodes {
            if let Some(row) = stored.iter().find(|row| {
                row.season_number == episode.season_number
                    && row.episode_number == episode.episode_number
            }) && row.monitored != episode.monitored
            {
                if episode.monitored {
                    on.push(row.id);
                } else {
                    off.push(row.id);
                }
            }
        }
        shows::set_episodes_monitored(&self.state.db, &on, true)
            .await
            .map_err(failed)?;
        shows::set_episodes_monitored(&self.state.db, &off, false)
            .await
            .map_err(failed)?;
        Ok(())
    }

    async fn series(
        &mut self,
        client: &SonarrClient,
        stream: &mut SeriesStream,
    ) -> Result<(), Problem> {
        while let Some(series) = stream.next().await.map_err(sonarr_failed)? {
            let episodes = client.episodes(series.id).await.map_err(sonarr_failed)?;
            self.import_series(&series, &episodes).await?;
        }
        Ok(())
    }

    async fn import_series(
        &mut self,
        series: &SeriesResource,
        episodes: &[arr_compat::sonarr::dto::EpisodeResource],
    ) -> Result<(), Problem> {
        let profile_id = match self.source.target_quality_profile_id {
            Some(id) => Some(id),
            None => self.profile_ids.get(&series.quality_profile_id).copied(),
        };
        let Some(profile_id) = profile_id else {
            self.skip_series(series, "its quality profile was not imported");
            return Ok(());
        };
        let incoming_tags = self.local_tags(&series.tags);
        let tvdb = (series.tvdb_id != 0).then_some(series.tvdb_id);
        let existing = if series.tmdb_id != 0 {
            shows::find_by_tmdb_id(&self.state.db, series.tmdb_id)
                .await
                .map_err(failed)?
        } else {
            None
        };
        let existing = match existing {
            Some(found) => Some(found),
            None => match tvdb {
                Some(id) => shows::find_by_tvdb_id(&self.state.db, id)
                    .await
                    .map_err(failed)?,
                None => None,
            },
        };
        match existing {
            Some(model) => {
                self.report.series.matched += 1;
                let mapped = self.mapped(store::SHOW, series.id).await?.is_some();
                if !mapped && !series.title.trim().is_empty() {
                    self.report.merged_shows.push(series.title.clone());
                }
                if self.apply {
                    self.merge_show(
                        series,
                        episodes,
                        &model,
                        profile_id,
                        &incoming_tags,
                        !mapped,
                    )
                    .await?;
                    if !mapped {
                        self.remember(store::SHOW, series.id, model.id).await?;
                    }
                } else {
                    let folder = self.show_folder(&model);
                    let _ = self.episode_files(series, episodes, &folder);
                }
            }
            None => {
                // The exclusion list stops an add. A series already in the
                // library merged above, exclusion or not, as with movies.
                let excluded = db::import_exclusions::is_show_excluded(
                    &self.state.db,
                    (series.tmdb_id != 0).then_some(series.tmdb_id),
                    tvdb,
                )
                .await
                .map_err(failed)?;
                if excluded {
                    self.skip_series(series, "it is on the import exclusion list");
                    return Ok(());
                }
                self.create_show(series, episodes, profile_id, &incoming_tags)
                    .await?;
            }
        }
        Ok(())
    }

    /// The seasons and episodes a created show starts with: the source's
    /// seasons (including empty ones) with their episodes.
    fn season_metadata(
        series: &SeriesResource,
        episodes: &[arr_compat::sonarr::dto::EpisodeResource],
    ) -> Vec<shows::SeasonMetadata> {
        let mut numbers: Vec<i32> = series
            .seasons
            .iter()
            .map(|season| season.season_number)
            .collect();
        for episode in episodes {
            if !numbers.contains(&episode.season_number) {
                numbers.push(episode.season_number);
            }
        }
        numbers.sort_unstable();
        numbers.dedup();
        numbers
            .into_iter()
            .map(|number| {
                let mut season_episodes: Vec<shows::EpisodeMetadata> = episodes
                    .iter()
                    .filter(|episode| episode.season_number == number)
                    .map(|episode| shows::EpisodeMetadata {
                        tmdb_id: 0,
                        tvdb_id: (episode.tvdb_id != 0).then_some(episode.tvdb_id),
                        episode_number: episode.episode_number,
                        absolute_number: episode.absolute_episode_number.filter(|n| *n > 0),
                        title: episode.title.clone(),
                        overview: non_empty(&episode.overview),
                        air_date: episode.air_date.clone().and_then(|date| non_empty(&date)),
                        air_date_utc: episode
                            .air_date_utc
                            .as_ref()
                            .map(|stamp| stamp.0.clone())
                            .and_then(|utc| non_empty(&utc))
                            .filter(|utc| !utc.starts_with("0001-")),
                        runtime: (episode.runtime > 0).then_some(episode.runtime),
                    })
                    .collect();
                season_episodes.sort_by_key(|episode| episode.episode_number);
                season_episodes.dedup_by_key(|episode| episode.episode_number);
                shows::SeasonMetadata {
                    season_number: number,
                    episodes: season_episodes,
                }
            })
            .collect()
    }

    async fn create_show(
        &mut self,
        series: &SeriesResource,
        episodes: &[arr_compat::sonarr::dto::EpisodeResource],
        profile_id: i32,
        tag_ids: &[i32],
    ) -> Result<(), Problem> {
        let root_path = non_empty(&series.root_folder_path).unwrap_or_else(|| {
            let path = trim_separators(&series.path);
            path.rsplit_once(['/', '\\'])
                .map(|(parent, _)| parent.to_owned())
                .unwrap_or_default()
        });
        let root = self.path(&root_path);
        let Some(root_id) = self
            .roots
            .iter()
            .find(|entry| {
                entry.path == trim_separators(&root) && entry.media_kind == profiles::SHOW
            })
            .map(|entry| entry.id)
        else {
            self.skip_series(series, "its root folder was not imported");
            return Ok(());
        };
        let folder_name = non_empty(&series.folder)
            .map(|name| last_segment(&name))
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| last_segment(&series.path));
        if !stays_inside(&folder_name) {
            self.skip_series(series, "it has no usable folder name");
            return Ok(());
        }
        let Some(year) = series_year(series) else {
            self.skip_series(series, "it has no year");
            return Ok(());
        };
        let folder_key = root_folder::folder_key(&folder_name);
        if self.taken_show_folders.iter().any(|(taken_root, taken)| {
            *taken_root == root_id && root_folder::folders_nested(taken, &folder_key)
        }) {
            self.skip_series(
                series,
                "its folder name is already used in the root folder or nested with another title",
            );
            return Ok(());
        }
        // Sonarr numbers seasons and episodes by TVDB. A show with no TVDB id
        // cannot refresh from TVDB, so it uses the TMDB id Sonarr gave.
        let metadata_provider = if series.tvdb_id != 0 { "tvdb" } else { "tmdb" };
        let root_stored = self
            .roots
            .iter()
            .find(|entry| entry.id == root_id)
            .map(|entry| entry.path.clone())
            .unwrap_or_default();
        let folder = format!("{root_stored}/{folder_name}");
        let files = self.episode_files(series, episodes, &folder);
        if !self.apply {
            self.taken_show_folders.insert((root_id, folder_key));
            self.report.series.created += 1;
            if metadata_provider == "tvdb" {
                self.tvdb_numbered_created += 1;
            }
            return Ok(());
        }
        let stored_files: Vec<shows::AdoptedEpisodeFile> =
            files.iter().map(|(_, file)| file.clone()).collect();
        let flags: Vec<(i32, bool)> = if series.seasons.is_empty() {
            let mut derived: Vec<(i32, bool)> = Vec::new();
            for episode in episodes {
                match derived
                    .iter_mut()
                    .find(|(number, _)| *number == episode.season_number)
                {
                    Some((_, monitored)) => *monitored = *monitored || episode.monitored,
                    None => derived.push((episode.season_number, episode.monitored)),
                }
            }
            derived
        } else {
            series
                .seasons
                .iter()
                .map(|season| (season.season_number, season.monitored))
                .collect()
        };
        let new_show = shows::NewShow {
            metadata: shows::Metadata {
                tmdb_id: series.tmdb_id,
                tvdb_id: (series.tvdb_id != 0).then_some(series.tvdb_id),
                imdb_id: non_empty(&series.imdb_id),
                title: series.title.clone(),
                original_title: non_empty(&series.original_title),
                original_language: sonarr_map::language_code(&series.original_language).filter(
                    |code| code != profile::LANGUAGE_ANY && code != profile::LANGUAGE_ORIGINAL,
                ),
                sort_title: unseenarr_core::naming::sort_title(&series.title),
                year,
                overview: non_empty(&series.overview),
                runtime: (series.runtime > 0).then_some(series.runtime),
                status: series_status_wire(series.status).to_owned(),
                network: non_empty(&series.network),
                poster_path: series_poster(series),
                proposed_series_type: series.series_type.wire().to_owned(),
                alternative_titles: series
                    .alternate_titles
                    .iter()
                    .map(|title| title.title.clone())
                    .collect(),
                seasons: Self::season_metadata(series, episodes),
            },
            metadata_provider: metadata_provider.to_owned(),
            root_folder_id: root_id,
            folder_name: folder_name.clone(),
            season_folder: series.season_folder,
            series_type: series.series_type.wire().to_owned(),
            monitored: series.monitored,
            monitor_new_items: match series.monitor_new_items {
                arr_compat::sonarr::dto::NewItemMonitorTypes::All => "all",
                arr_compat::sonarr::dto::NewItemMonitorTypes::None => "none",
            }
            .to_owned(),
            monitor_option: "none".to_owned(),
            quality_profile_ids: vec![profile_id],
            tag_ids: tag_ids.to_vec(),
        };
        let created = {
            let _folder_guard = self.state.grabs.acquire_folder(root_id, &folder_name).await;
            shows::create_with_episode_files_and_flags(
                &self.state.db,
                new_show,
                &flags,
                &stored_files,
            )
            .await
        };
        match created {
            Ok(show) => {
                self.taken_show_folders.insert((root_id, folder_key));
                self.report.series.created += 1;
                if metadata_provider == "tvdb" {
                    self.tvdb_numbered_created += 1;
                }
                self.remember(store::SHOW, series.id, show.id).await?;
                self.remember_episode_files(show.id, &files).await?;
                self.fix_episode_monitored(show.id, episodes).await?;
            }
            Err(shows::ShowError::Excluded) => {
                self.skip_series(series, "it is on the import exclusion list");
            }
            Err(shows::ShowError::TmdbTaken | shows::ShowError::TvdbTaken) => {
                self.skip_series(series, "it is already in the library");
            }
            Err(shows::ShowError::FolderTaken) => {
                self.skip_series(series, "its folder name is already used in the root folder or nested with another title");
            }
            Err(error) => return Err(failed(error)),
        }
        Ok(())
    }

    fn show_folder(&self, model: &db::entities::shows::Model) -> String {
        let root = self
            .roots
            .iter()
            .find(|entry| entry.id == model.root_folder_id)
            .map(|entry| entry.path.clone())
            .unwrap_or_default();
        format!("{root}/{}", model.folder_name)
    }

    /// Merges a show the library has into the source's view of it. The first
    /// source keeps monitoring, root folder and folder name. A re-run of an
    /// already mapped show still adopts its files, so files stored before
    /// the fix gain their profile.
    async fn merge_show(
        &mut self,
        series: &SeriesResource,
        episodes: &[arr_compat::sonarr::dto::EpisodeResource],
        model: &db::entities::shows::Model,
        profile_id: i32,
        incoming_tags: &[i32],
        first_merge: bool,
    ) -> Result<(), Problem> {
        let db = &self.state.db;
        let id = model.id;
        let links = shows::profiles_of(db, id).await.map_err(failed)?;
        let show_profile_id = match links
            .iter()
            .find(|link| link.quality_profile_id == profile_id)
        {
            Some(link) => link.id,
            None => {
                shows::add_profile_link(db, id, profile_id)
                    .await
                    .map_err(failed)?
                    .id
            }
        };
        let folder = self.show_folder(model);
        let files = self.episode_files(series, episodes, &folder);
        let stored_files: Vec<shows::AdoptedEpisodeFile> =
            files.iter().map(|(_, file)| file.clone()).collect();
        if !stored_files.is_empty() {
            if first_merge {
                let stored = shows::files_of(db, id).await.map_err(failed)?;
                let mut noted = HashSet::new();
                for file in &stored_files {
                    let taken = stored.iter().any(|row| {
                        row.relative_path == file.relative_path
                            && row
                                .show_profile_id
                                .is_some_and(|owner| owner != show_profile_id)
                    });
                    if taken && noted.insert(file.relative_path.clone()) {
                        self.report.notes.push(format!(
                            "Show \"{}\": the file {} already belongs to another show profile, so this profile gets no file for it.",
                            series.title, file.relative_path
                        ));
                    }
                }
            }
            shows::adopt_episode_files(db, id, show_profile_id, &stored_files)
                .await
                .map_err(failed)?;
            self.remember_episode_files(id, &files).await?;
        }
        let existing_tags = shows::tag_ids_of(db, id).await.map_err(failed)?;
        let tags = tag_union(&existing_tags, incoming_tags);
        if tags != existing_tags {
            shows::update(
                db,
                id,
                shows::Patch {
                    tags: Some(tags),
                    ..shows::Patch::default()
                },
            )
            .await
            .map_err(failed)?;
        }
        Ok(())
    }

    async fn indexers(
        &mut self,
        remote: &[arr_compat::sonarr::dto::IndexerResource],
    ) -> Result<(), Problem> {
        let mut known: Vec<(i32, String)> = indexers::list(&self.state.db)
            .await
            .map_err(failed)?
            .into_iter()
            .map(|row| (row.model.id, row.model.name))
            .collect();
        let mut arrived = false;
        for item in remote {
            let url = sonarr_field_text(&item.fields, "baseUrl");
            let (true, Some(url)) = (item.implementation.eq_ignore_ascii_case("torznab"), url)
            else {
                self.report.indexers.skipped += 1;
                continue;
            };
            let mapped = self.mapped(store::INDEXER, item.id).await?;
            if mapped.is_some_and(|id| known.iter().any(|(k, _)| *k == id)) {
                self.report.indexers.matched += 1;
                continue;
            }
            if let Some(id) = known
                .iter()
                .find(|(_, n)| *n == item.name)
                .map(|(id, _)| *id)
            {
                self.report.indexers.matched += 1;
                self.remember(store::INDEXER, item.id, id).await?;
                continue;
            }
            let categories = field_ints(&item.fields, "categories");
            let mut tv_categories = field_ints(&item.fields, "tvCategories");
            if tv_categories.is_empty() {
                tv_categories = categories.clone();
            }
            let id = if self.apply {
                indexers::create(
                    &self.state.db,
                    indexers::Values {
                        name: item.name.clone(),
                        kind: "torznab".to_owned(),
                        url,
                        api_key: String::new(),
                        categories: json!(categories),
                        tv_categories: json!(tv_categories),
                        priority: item.priority.clamp(1, 50),
                        proxy_id: None,
                        minimum_delay_seconds: 0,
                        query_limit: 0,
                        query_limit_period: "day".to_owned(),
                        grab_limit: 0,
                        grab_limit_period: "day".to_owned(),
                        request_timeout_seconds: db::indexers::DEFAULT_REQUEST_TIMEOUT_SECONDS,
                        minimum_seeders: None,
                        seed_ratio: None,
                        seed_time_minutes: None,
                        season_pack_seed_time_minutes: None,
                        seed_rule: "both".into(),
                        prefer_magnet: true,
                        definition_id: None,
                        settings: serde_json::json!({}),
                        enabled: false,
                        enable_rss: item.enable_rss,
                        enable_automatic_search: item.enable_automatic_search,
                        enable_interactive_search: item.enable_interactive_search,
                        enable_cross_seed: false,
                        tags: self.local_tags(&item.tags),
                    },
                )
                .await
                .map_err(failed)?
                .model
                .id
            } else {
                self.placeholder()
            };
            known.push((id, item.name.clone()));
            arrived = true;
            self.report.indexers.created += 1;
            self.remember(store::INDEXER, item.id, id).await?;
        }
        if arrived {
            self.report.notes.push(
                "Indexers arrive disabled without an API key: enter the keys, then enable them."
                    .to_owned(),
            );
        }
        Ok(())
    }

    async fn download_clients(
        &mut self,
        remote: &[arr_compat::sonarr::dto::DownloadClientResource],
    ) -> Result<(), Problem> {
        let mut known: Vec<(i32, String)> = download_clients::list(&self.state.db)
            .await
            .map_err(failed)?
            .into_iter()
            .map(|row| (row.model.id, row.model.name))
            .collect();
        let mut arrived = false;
        for item in remote {
            let host = sonarr_field_text(&item.fields, "host");
            let (true, Some(host)) = (
                item.implementation.eq_ignore_ascii_case("qbittorrent"),
                host,
            ) else {
                self.report.download_clients.skipped += 1;
                continue;
            };
            let mapped = self.mapped(store::DOWNLOAD_CLIENT, item.id).await?;
            if mapped.is_some_and(|id| known.iter().any(|(k, _)| *k == id)) {
                self.report.download_clients.matched += 1;
                continue;
            }
            if let Some(id) = known
                .iter()
                .find(|(_, n)| *n == item.name)
                .map(|(id, _)| *id)
            {
                self.report.download_clients.matched += 1;
                self.remember(store::DOWNLOAD_CLIENT, item.id, id).await?;
                continue;
            }
            let scheme = if matches!(
                item.fields
                    .iter()
                    .find(|field| field.name == "useSsl")
                    .and_then(|field| field.value.as_ref()),
                Some(Value::Bool(true))
            ) {
                "https"
            } else {
                "http"
            };
            let port = sonarr_field_text(&item.fields, "port")
                .map(|port| format!(":{port}"))
                .unwrap_or_default();
            let base = sonarr_field_text(&item.fields, "urlBase")
                .map(|base| format!("/{}", base.trim_matches('/')))
                .filter(|base| base != "/")
                .unwrap_or_default();
            let category = sonarr_field_text(&item.fields, "tvCategory")
                .or_else(|| sonarr_field_text(&item.fields, "movieCategory"))
                .unwrap_or_default();
            let url = format!("{scheme}://{host}{port}{base}");
            let id = if self.apply {
                download_clients::create(
                    &self.state.db,
                    download_clients::Values {
                        name: item.name.clone(),
                        kind: "qbittorrent".to_owned(),
                        url,
                        username: sonarr_field_text(&item.fields, "username"),
                        password: None,
                        api_key: None,
                        category,
                        remote_path: None,
                        local_path: None,
                        enabled: false,
                        remove_completed: false,
                        priority: item.priority.clamp(1, 50),
                        tags: self.local_tags(&item.tags),
                    },
                )
                .await
                .map_err(failed)?
                .model
                .id
            } else {
                self.placeholder()
            };
            known.push((id, item.name.clone()));
            arrived = true;
            self.report.download_clients.created += 1;
            self.remember(store::DOWNLOAD_CLIENT, item.id, id).await?;
        }
        if arrived {
            self.report.notes.push(
                "Download clients arrive disabled without a password: enter it, then enable them."
                    .to_owned(),
            );
        }
        Ok(())
    }
}

fn count(len: usize) -> u32 {
    u32::try_from(len).unwrap_or(u32::MAX)
}

/// The file of a source movie as Unseenarr stores it, relative to the movie
/// folder as the source reports it.
/// The path is empty when the source names no usable one.
fn new_file(file: &MovieFileResource) -> NewFile {
    NewFile {
        relative_path: non_empty(&file.relative_path)
            .filter(|relative| stays_inside(relative))
            .or_else(|| Some(last_segment(&file.path)).filter(|name| stays_inside(name)))
            .unwrap_or_default(),
        size: file.size,
        quality_id: map::movie_quality_id(file),
        languages: file
            .languages
            .iter()
            .filter_map(map::language_code)
            .collect(),
        scene_name: non_empty(&file.scene_name),
        release_group: non_empty(&file.release_group),
        edition: non_empty(&file.edition),
        indexer_flags: indexer_flags(file.indexer_flags),
    }
}

/// Decodes Radarr's `indexerFlags` bit mask into the individual flag values
/// custom format conditions use. `Some(0)` is known empty;
/// `None` or an unreadable mask is unknown.
fn indexer_flags(mask: Option<i32>) -> Option<Vec<i32>> {
    let bits = u32::try_from(mask?).ok()?;
    Some(
        (0..31)
            .filter(|bit| bits & (1u32 << bit) != 0)
            .map(|bit| 1i32 << bit)
            .collect(),
    )
}

/// [`indexer_flags`] for Sonarr, whose `IndexerFlags` enum numbers the same
/// flags differently. Sonarr's `Subtitles` flag has no Radarr value and is
/// dropped.
fn sonarr_indexer_flags(mask: Option<i32>) -> Option<Vec<i32>> {
    let flags = indexer_flags(mask)?;
    Some(
        flags
            .into_iter()
            .filter_map(|flag| match flag {
                1 | 2 | 4 => Some(flag),
                8 => Some(32),     // Internal
                16 => Some(128),   // Scene
                32 => Some(256),   // Freeleech75
                64 => Some(512),   // Freeleech25
                128 => Some(2048), // Nuked
                _ => None,
            })
            .collect(),
    )
}

fn metadata(movie: &MovieResource) -> Metadata {
    Metadata {
        tmdb_id: movie.tmdb_id,
        imdb_id: non_empty(&movie.imdb_id),
        title: movie.title.clone(),
        original_title: non_empty(&movie.original_title),
        original_language: map::language_code(&movie.original_language)
            .filter(|code| code != profile::LANGUAGE_ANY && code != profile::LANGUAGE_ORIGINAL),
        sort_title: unseenarr_core::naming::sort_title(&movie.title),
        year: movie.year,
        overview: non_empty(&movie.overview),
        runtime: (movie.runtime > 0).then_some(movie.runtime),
        status: status_wire(movie.status).to_owned(),
        in_cinemas: date(movie.in_cinemas.as_ref()),
        digital_release: date(movie.digital_release.as_ref()),
        physical_release: date(movie.physical_release.as_ref()),
        poster_path: None,
        genres: movie.genres.clone(),
    }
}

/// The resource groups a Sonarr source can be told to import, in report
/// order. Sonarr has no collections and its custom formats and quality
/// sizes are not imported (issue #97 scope).
const SONARR_GROUPS: [&str; 6] = [
    "rootFolders",
    "qualityProfiles",
    "tags",
    "series",
    "indexers",
    "downloadClients",
];

/// The resource groups a source can be told to import, in report order.
const GROUPS: [&str; 8] = [
    "rootFolders",
    "qualityProfiles",
    "customFormats",
    "tags",
    "collections",
    "movies",
    "indexers",
    "downloadClients",
];

/// The only group a Prowlarr source has.
const PROWLARR_GROUPS: [&str; 1] = ["indexers"];

/// The groups a source asked for, or `None` for all of them.
fn groups_of(source: &Source) -> Option<HashSet<String>> {
    let groups: HashSet<String> = serde_json::from_str(source.resources.as_deref()?).ok()?;
    (!groups.is_empty()).then_some(groups)
}

fn default_groups(kind: &str) -> Vec<String> {
    let all: &[&str] = if kind == "prowlarr" {
        &PROWLARR_GROUPS
    } else if kind == "sonarr" {
        &SONARR_GROUPS
    } else {
        &GROUPS
    };
    all.iter().map(|group| (*group).to_owned()).collect()
}

fn resources_of(row: &Source) -> Vec<String> {
    row.resources
        .as_deref()
        .and_then(|text| serde_json::from_str(text).ok())
        .unwrap_or_else(|| default_groups(&row.kind))
}

/// Reads the source and merges it into the library. With `apply == false`
/// nothing is written and the source is not marked as imported.
///
/// `may_add_roots` is whether the caller may add root folders: a source could
/// otherwise open any folder of this machine to the library.
pub async fn import(
    state: &AppState,
    source: &Source,
    apply: bool,
    may_add_roots: bool,
) -> Result<Report, Problem> {
    if source.kind == "prowlarr" {
        return import_prowlarr(state, source, apply).await;
    }
    if source.kind == "sonarr" {
        return import_sonarr(state, source, apply, may_add_roots).await;
    }
    import_radarr(state, source, apply, may_add_roots).await
}

async fn import_sonarr(
    state: &AppState,
    source: &Source,
    apply: bool,
    may_add_roots: bool,
) -> Result<Report, Problem> {
    let key = db::secret::decrypt(&state.secrets, &source.api_key).map_err(|_| key_unreadable())?;
    let timeout = import_timeout(state).await;
    let client =
        SonarrClient::new(state.http.clone(), &source.url, key.expose()).with_timeout(timeout);
    let mut run = SonarrRun {
        state,
        source,
        apply,
        may_add_roots,
        report: Report::default(),
        synthetic: 0,
        groups: groups_of(source),
        roots: Vec::new(),
        tag_ids: HashMap::new(),
        profile_ids: HashMap::new(),
        taken_show_folders: HashSet::new(),
        tvdb_numbered_created: 0,
    };
    // Read the TVDB key before any group writes, so a settings read error
    // cannot abort the run with rows already written.
    let tvdb_configured = if run.wants("series") {
        crate::tvdb::is_configured(state).await?
    } else {
        true
    };
    if run.wants("rootFolders") {
        let remote = client.root_folders().await.map_err(sonarr_failed)?;
        run.root_folders(&remote).await?;
    }
    if run.wants("tags") {
        let remote = client.tags().await.map_err(sonarr_failed)?;
        run.tags(&remote).await?;
    }
    if run.wants("qualityProfiles") {
        let remote = client.quality_profiles().await.map_err(sonarr_failed)?;
        run.quality_profiles(&remote).await?;
    }
    if run.wants("series") {
        let mut stream = client.series_stream().await.map_err(sonarr_failed)?;
        run.series(&client, &mut stream).await?;
        if run.tvdb_numbered_created > 0 && !tvdb_configured {
            run.report.notes.push(
                "Shows imported from Sonarr with a TVDB id use TVDB numbering. No usable TVDB API key is configured. Set tvdb.api_key in Settings or UNSEENARR_SETTING_TVDB_API_KEY. A metadata refresh reports a failure and leaves those shows unchanged until a key is set. It does not renumber them from TMDB."
                    .to_owned(),
            );
        }
    }
    if run.wants("indexers") {
        let remote = client.indexers().await.map_err(sonarr_failed)?;
        run.indexers(&remote).await?;
    }
    if run.wants("downloadClients") {
        let remote = client.download_clients().await.map_err(sonarr_failed)?;
        run.download_clients(&remote).await?;
    }
    if apply {
        store::mark_imported(&state.db, source.id)
            .await
            .map_err(failed)?;
    }
    Ok(run.report)
}

async fn import_prowlarr(
    state: &AppState,
    source: &Source,
    apply: bool,
) -> Result<Report, Problem> {
    let key = db::secret::decrypt(&state.secrets, &source.api_key).map_err(|_| key_unreadable())?;
    let timeout = import_timeout(state).await;
    let client =
        ProwlarrClient::new(state.http.clone(), &source.url, key.expose()).with_timeout(timeout);
    let indexers = client.indexers().await.map_err(prowlarr_failed)?;
    let mut run = Run {
        state,
        source,
        apply,
        // Prowlarr has no root folders.
        may_add_roots: false,
        report: Report::default(),
        synthetic: 0,
        groups: None,
        roots: Vec::new(),
        tag_ids: HashMap::new(),
        format_ids: HashMap::new(),
        profile_ids: HashMap::new(),
        collection_ids: HashMap::new(),
    };
    run.prowlarr_indexers(&indexers, &source.url).await?;
    if apply {
        store::mark_imported(&state.db, source.id)
            .await
            .map_err(failed)?;
    }
    Ok(run.report)
}

async fn import_radarr(
    state: &AppState,
    source: &Source,
    apply: bool,
    may_add_roots: bool,
) -> Result<Report, Problem> {
    let key = db::secret::decrypt(&state.secrets, &source.api_key).map_err(|_| key_unreadable())?;
    let timeout = import_timeout(state).await;
    let client =
        RadarrClient::new(state.http.clone(), &source.url, key.expose()).with_timeout(timeout);
    let mut run = Run {
        state,
        source,
        apply,
        may_add_roots,
        report: Report::default(),
        synthetic: 0,
        groups: groups_of(source),
        roots: Vec::new(),
        tag_ids: HashMap::new(),
        format_ids: HashMap::new(),
        profile_ids: HashMap::new(),
        collection_ids: HashMap::new(),
    };
    if run.wants("rootFolders") {
        let remote = client.root_folders().await.map_err(radarr_failed)?;
        run.root_folders(&remote).await?;
    }
    if run.wants("tags") {
        let remote = client.tags().await.map_err(radarr_failed)?;
        run.tags(&remote).await?;
    }
    if run.wants("customFormats") {
        let remote = client.custom_formats().await.map_err(radarr_failed)?;
        run.custom_formats(&remote).await?;
    }
    if run.wants("qualityProfiles") {
        let remote = client.quality_profiles().await.map_err(radarr_failed)?;
        run.quality_profiles(&remote).await?;
    }
    if run.wants("collections") {
        let remote = client.collections().await.map_err(radarr_failed)?;
        run.collections(&remote).await?;
    }
    if run.wants("movies") {
        let mut stream = client.movies_stream().await.map_err(radarr_failed)?;
        run.movies(&mut stream).await?;
    }
    if run.wants("indexers") {
        let remote = client.indexers().await.map_err(radarr_failed)?;
        run.indexers(&remote).await?;
    }
    if run.wants("downloadClients") {
        let remote = client.download_clients().await.map_err(radarr_failed)?;
        run.download_clients(&remote).await?;
    }
    match client.quality_definitions().await {
        Ok(list) if source.import_quality_definitions && !list.is_empty() => {
            run.quality_definitions(&list).await?;
        }
        Ok(list) if !list.is_empty() => {
            run.report.quality_definitions.skipped = count(list.len());
            run.report
                .notes
                .push("Quality definitions are global and were not changed.".to_owned());
        }
        Ok(_) => {}
        Err(_) => run
            .report
            .notes
            .push("The source did not list quality definitions; nothing to skip.".to_owned()),
    }
    if apply {
        store::mark_imported(&state.db, source.id)
            .await
            .map_err(failed)?;
    }
    Ok(run.report)
}

/// A configured import source. The API key is never returned.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ImportSource {
    id: i32,
    kind: String,
    name: String,
    url: String,
    /// The stored key is readable. The key itself is never returned.
    has_api_key: bool,
    /// A key is stored but cannot be decrypted: enter it again.
    api_key_must_be_reentered: bool,
    target_quality_profile_id: Option<i32>,
    remote_path: Option<String>,
    local_path: Option<String>,
    /// The order the source is listed and run in; lower comes first.
    position: i32,
    /// The groups it imports. Every group when it imports all of them.
    resources: Vec<String>,
    /// The source's global size limits are applied by a run.
    import_quality_definitions: bool,
    last_import_at: Option<String>,
    created_at: String,
}

fn response(state: &AppState, row: Source) -> ImportSource {
    let readable = db::secret::decrypt(&state.secrets, &row.api_key).is_ok();
    let resources = resources_of(&row);
    ImportSource {
        id: row.id,
        kind: row.kind,
        name: row.name,
        url: row.url,
        has_api_key: readable,
        api_key_must_be_reentered: !readable,
        target_quality_profile_id: row.target_quality_profile_id,
        remote_path: row.remote_path,
        local_path: row.local_path,
        position: row.position,
        resources,
        import_quality_definitions: row.import_quality_definitions,
        last_import_at: row.last_import_at,
        created_at: row.created_at,
    }
}

/// What a caller sends to add an import source. No `Debug`: it holds a key.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NewSource {
    /// The kind of source: `radarr`, `prowlarr` or `sonarr`.
    kind: String,
    name: String,
    /// Base URL of the source, such as `http://radarr:7878`.
    url: String,
    /// The source's API key. It is stored encrypted and never returned.
    #[schema(format = Password)]
    api_key: String,
    /// Quality profile given to every movie imported from this source. When
    /// set, the source's own quality profiles are not imported.
    target_quality_profile_id: Option<i32>,
    /// A path prefix as the source sees it. Needs `localPath`.
    remote_path: Option<String>,
    /// The same prefix on this machine. Needs `remotePath`.
    local_path: Option<String>,
    /// The resource groups to import. Empty means all of them.
    #[serde(default)]
    resources: Vec<String>,
    /// Apply the source's quality definitions to the global size limits.
    #[serde(default)]
    import_quality_definitions: bool,
}

/// Changes an import source. An absent field keeps its stored value; `null`
/// clears `targetQualityProfileId`, `remotePath` and `localPath`. The other
/// fields reject `null`. The kind, position and import map stay.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SourcePatch {
    /// Absent keeps the stored name.
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<String>, nullable = false)]
    name: Option<Option<String>>,
    /// Absent keeps the stored URL. A different URL needs `apiKey`.
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<String>, nullable = false)]
    url: Option<Option<String>>,
    /// A new key. Absent keeps the stored key; needed when `url` changes.
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<String>, format = Password, nullable = false)]
    api_key: Option<Option<String>>,
    /// `null` clears the target quality profile.
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<i32>, nullable = true)]
    target_quality_profile_id: Option<Option<i32>>,
    /// `null` clears the remote path with `localPath`.
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<String>, nullable = true)]
    remote_path: Option<Option<String>>,
    /// `null` clears the local path with `remotePath`.
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<String>, nullable = true)]
    local_path: Option<Option<String>>,
    /// Replaces the resource groups. An empty list imports every group.
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<Vec<String>>, nullable = false)]
    resources: Option<Option<Vec<String>>>,
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<bool>, nullable = false)]
    import_quality_definitions: Option<Option<bool>>,
}

/// Rejects an explicit `null` for a field that cannot be cleared.
fn patch_value<T>(field: &str, value: Option<Option<T>>) -> Result<Option<T>, Problem> {
    match value {
        None => Ok(None),
        Some(None) => Err(Problem::validation(field, "must not be null")),
        Some(Some(value)) => Ok(Some(value)),
    }
}

/// Tells an absent field (`None`) from a `null` one (`Some(None)`).
fn nullable<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

fn encrypt_key(state: &AppState, key: &str) -> Result<String, Problem> {
    let key = key.trim();
    if key.is_empty() {
        return Err(Problem::validation("apiKey", "must not be empty"));
    }
    Ok(db::secret::encrypt(
        &state.secrets,
        &db::secret::Secret::new(key),
    ))
}

/// Checks a request before it reaches the database.
fn validate(body: &NewSource) -> Result<(), Problem> {
    if body.kind != "radarr" && body.kind != "prowlarr" && body.kind != "sonarr" {
        return Err(Problem::validation(
            "kind",
            "must be `radarr`, `prowlarr` or `sonarr`",
        ));
    }
    if body.kind == "sonarr" {
        if body.import_quality_definitions {
            return Err(Problem::validation(
                "importQualityDefinitions",
                "is only used by a Radarr source",
            ));
        }
        if body
            .resources
            .iter()
            .any(|group| !SONARR_GROUPS.contains(&group.as_str()))
        {
            return Err(Problem::validation(
                "resources",
                "a Sonarr source only imports root folders, quality profiles, tags, series, indexers and download clients",
            ));
        }
    }
    if body.kind == "prowlarr" {
        if body.target_quality_profile_id.is_some() {
            return Err(Problem::validation(
                "targetQualityProfileId",
                "is only used by a Radarr source",
            ));
        }
        if body.remote_path.is_some() {
            return Err(Problem::validation(
                "remotePath",
                "is only used by a Radarr source",
            ));
        }
        if body.local_path.is_some() {
            return Err(Problem::validation(
                "remotePath",
                "is only used by a Radarr source",
            ));
        }
        if body.import_quality_definitions {
            return Err(Problem::validation(
                "importQualityDefinitions",
                "is only used by a Radarr source",
            ));
        }
        if body
            .resources
            .iter()
            .any(|group| !PROWLARR_GROUPS.contains(&group.as_str()))
        {
            return Err(Problem::validation(
                "resources",
                "a Prowlarr source only imports `indexers`",
            ));
        }
    }
    if body.name.trim().is_empty() {
        return Err(Problem::validation("name", "must not be blank"));
    }
    if body.url.trim().is_empty() {
        return Err(Problem::validation("url", "must not be blank"));
    }
    if body.remote_path.is_some() != body.local_path.is_some() {
        return Err(Problem::validation(
            "remotePath",
            "and localPath must be given together",
        ));
    }
    if body.kind == "radarr"
        && let Some(unknown) = body
            .resources
            .iter()
            .find(|group| !GROUPS.contains(&group.as_str()))
    {
        return Err(Problem::validation(
            "resources",
            &format!("`{unknown}` is not an import resource"),
        ));
    }
    if body.kind == "sonarr" && body.resources.iter().any(|group| group == "series") {
        if !body.resources.iter().any(|group| group == "rootFolders") {
            return Err(Problem::validation(
                "resources",
                "series require root folders",
            ));
        }
        if body.target_quality_profile_id.is_none()
            && !body
                .resources
                .iter()
                .any(|group| group == "qualityProfiles")
        {
            return Err(Problem::validation(
                "resources",
                "series require quality profiles or a target quality profile",
            ));
        }
    }
    if body.resources.iter().any(|group| group == "movies") {
        if !body.resources.iter().any(|group| group == "rootFolders") {
            return Err(Problem::validation(
                "resources",
                "movies require root folders",
            ));
        }
        if body.target_quality_profile_id.is_none()
            && !body
                .resources
                .iter()
                .any(|group| group == "qualityProfiles")
        {
            return Err(Problem::validation(
                "resources",
                "movies require quality profiles or a target quality profile",
            ));
        }
    }
    Ok(())
}

async fn check_target_profile(
    db: &impl ConnectionTrait,
    kind: &str,
    target: Option<i32>,
) -> Result<(), Problem> {
    let Some(target) = target else {
        return Ok(());
    };
    if kind == "prowlarr" {
        return Ok(());
    }
    let wanted = if kind == "sonarr" {
        profiles::SHOW
    } else {
        profiles::MOVIE
    };
    let profile = profiles::find(db, target)
        .await
        .map_err(failed)?
        .ok_or_else(|| {
            Problem::validation(
                "targetQualityProfileId",
                "must be the id of a quality profile",
            )
        })?;
    if profile.media_kind != wanted {
        return Err(Problem::validation(
            "targetQualityProfileId",
            if wanted == profiles::SHOW {
                "must be the id of a show quality profile"
            } else {
                "must be the id of a movie quality profile"
            },
        ));
    }
    Ok(())
}

fn source_error(error: store::SourceError) -> Problem {
    match error {
        store::SourceError::NotFound => Problem::not_found(),
        store::SourceError::UrlTaken => Problem::conflict(
            "import_source_url_taken",
            "Another import source has this URL",
        ),
        store::SourceError::UnknownProfile => Problem::validation(
            "targetQualityProfileId",
            "must be the id of a quality profile",
        ),
        store::SourceError::Db(error) => failed(error),
    }
}

async fn load(state: &AppState, id: i32) -> Result<Source, Problem> {
    store::find(&state.db, id)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)
}

/// Lists the import sources in the order they run in.
#[utoipa::path(
    get,
    path = "/api/v1/import-sources",
    tag = "import-sources",
    responses(
        (status = 200, description = "The import sources", body = Vec<ImportSource>),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn list_sources(
    _caller: Require<ImportRun>,
    State(state): State<AppState>,
) -> Result<Json<Vec<ImportSource>>, Problem> {
    let rows = store::list(&state.db).await.map_err(failed)?;
    Ok(Json(
        rows.into_iter().map(|row| response(&state, row)).collect(),
    ))
}

/// Adds an import source. The key is stored encrypted.
#[utoipa::path(
    post,
    path = "/api/v1/import-sources",
    tag = "import-sources",
    request_body = NewSource,
    responses(
        (status = 201, description = "The new import source", body = ImportSource),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 409, description = "Another source has this URL", body = Problem),
        (status = 422, description = "The request is not valid", body = Problem),
    )
)]
pub async fn create_source(
    caller: Require<ImportRun>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<NewSource>,
) -> Result<(StatusCode, Json<ImportSource>), Problem> {
    validate(&body)?;
    check_target_profile(&state.db, &body.kind, body.target_quality_profile_id).await?;
    let values = store::Values {
        kind: body.kind,
        name: body.name.trim().to_owned(),
        url: body.url.trim().to_owned(),
        api_key: db::secret::encrypt(&state.secrets, &db::secret::Secret::new(body.api_key)),
        target_quality_profile_id: body.target_quality_profile_id,
        remote_path: body.remote_path,
        local_path: body.local_path,
        resources: (!body.resources.is_empty())
            .then(|| serde_json::to_string(&body.resources).expect("a list of strings")),
        import_quality_definitions: body.import_quality_definitions,
    };
    let row = store::create(&state.db, values)
        .await
        .map_err(source_error)?;
    let event = Event::new("import_source.created")
        .target("import_source", row.id)
        .data(json!({ "name": &row.name, "kind": &row.kind }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok((StatusCode::CREATED, Json(response(&state, row))))
}

/// Changes an import source. It keeps its id, position and import map.
#[utoipa::path(
    patch,
    path = "/api/v1/import-sources/{id}",
    tag = "import-sources",
    params(("id" = i32, Path, description = "Import source id")),
    request_body = SourcePatch,
    responses(
        (status = 200, description = "The changed import source", body = ImportSource),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such import source", body = Problem),
        (status = 409, description = "An import of this source is running, or another source has this URL", body = Problem),
        (status = 422, description = "The request is not valid", body = Problem),
    )
)]
pub async fn update_source(
    caller: Require<ImportRun>,
    State(state): State<AppState>,
    ip: ClientIp,
    UrlPath(id): UrlPath<i32>,
    Json(body): Json<SourcePatch>,
) -> Result<Json<ImportSource>, Problem> {
    let name = patch_value("name", body.name)?;
    let url = patch_value("url", body.url)?;
    let api_key = patch_value("apiKey", body.api_key)?;
    let resources = patch_value("resources", body.resources)?;
    let import_quality_definitions =
        patch_value("importQualityDefinitions", body.import_quality_definitions)?;
    let _running = RunGuard::acquire(&state.import_runs, id).ok_or_else(|| {
        Problem::conflict(
            "import_running",
            "An import of this source is already running",
        )
    })?;
    let new_api_key = match &api_key {
        Some(key) => Some(encrypt_key(&state, key)?),
        None => None,
    };
    let txn = db::begin_immediate(&state.db).await.map_err(failed)?;
    let result: Result<(Source, Source), Problem> = async {
        let current = store::find(&txn, id)
            .await
            .map_err(failed)?
            .ok_or_else(Problem::not_found)?;
        let url_changed = url
            .as_deref()
            .is_some_and(|url| url.trim() != current.url.trim());
        let (validation_resources, stored_resources) = match resources {
            Some(groups) => {
                let stored = (!groups.is_empty())
                    .then(|| serde_json::to_string(&groups).expect("a list of strings"));
                (groups, stored)
            }
            None => (resources_of(&current), current.resources.clone()),
        };
        let merged = NewSource {
            kind: current.kind.clone(),
            name: name.unwrap_or_else(|| current.name.clone()),
            url: url.unwrap_or_else(|| current.url.clone()),
            api_key: String::new(),
            target_quality_profile_id: match body.target_quality_profile_id {
                Some(target) => target,
                None => current.target_quality_profile_id,
            },
            remote_path: match body.remote_path {
                Some(path) => path,
                None => current.remote_path.clone(),
            },
            local_path: match body.local_path {
                Some(path) => path,
                None => current.local_path.clone(),
            },
            resources: validation_resources,
            import_quality_definitions: import_quality_definitions
                .unwrap_or(current.import_quality_definitions),
        };
        validate(&merged)?;
        if url_changed && api_key.is_none() {
            return Err(Problem::validation(
                "apiKey",
                "must be given when the URL changes",
            ));
        }
        check_target_profile(&txn, &merged.kind, merged.target_quality_profile_id).await?;
        let api_key = match new_api_key {
            Some(key) => key,
            None => current.api_key.clone(),
        };
        let values = store::Values {
            kind: merged.kind,
            name: merged.name.trim().to_owned(),
            url: merged.url.trim().to_owned(),
            api_key,
            target_quality_profile_id: merged.target_quality_profile_id,
            remote_path: merged.remote_path,
            local_path: merged.local_path,
            resources: stored_resources,
            import_quality_definitions: merged.import_quality_definitions,
        };
        let updated = store::update_in(&txn, id, values)
            .await
            .map_err(source_error)?;
        Ok((current, updated))
    }
    .await;
    let (current, updated) = match result {
        Ok(pair) => {
            txn.commit().await.map_err(failed)?;
            pair
        }
        Err(problem) => {
            if let Err(error) = txn.rollback().await {
                tracing::error!(%error, "rollback import source update");
            }
            return Err(problem);
        }
    };
    let before = response(&state, current);
    let after = response(&state, updated);
    let url_changed = before.url != after.url;
    let mut changes = Changes::new()
        .field("name", &before.name, &after.name)
        .field(
            "targetQualityProfileId",
            before.target_quality_profile_id,
            after.target_quality_profile_id,
        )
        .field("remotePath", &before.remote_path, &after.remote_path)
        .field("localPath", &before.local_path, &after.local_path)
        .field("resources", &before.resources, &after.resources)
        .field(
            "importQualityDefinitions",
            before.import_quality_definitions,
            after.import_quality_definitions,
        );
    if url_changed {
        changes = changes.secret("url");
    }
    if api_key.is_some() {
        changes = changes.secret("apiKey");
    }
    let event = Event::new("import_source.updated")
        .target("import_source", id)
        .data(changes.into_data());
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(Json(after))
}

/// What a source's URL and key reach. Nothing is stored.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Connection {
    /// `Radarr` for a Radarr, `Prowlarr` for a Prowlarr, `Sonarr` for a Sonarr.
    pub app_name: String,
    /// The instance name set in the source's settings.
    pub instance_name: String,
    pub version: String,
}

/// A source to try before it is saved. No `Debug`: it holds a key.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct TestSource {
    /// The kind of source: `radarr` (the default), `prowlarr` or `sonarr`.
    #[serde(default)]
    pub kind: Option<String>,
    pub url: String,
    /// The source's API key. It is not stored.
    #[schema(format = Password)]
    pub api_key: String,
}

/// Tries a URL and key, so the page can say what they reach before saving.
#[utoipa::path(
    post,
    path = "/api/v1/import-sources/test",
    tag = "import-sources",
    request_body = TestSource,
    responses(
        (status = 200, description = "What the URL and key reach", body = Connection),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 422, description = "The request is not valid", body = Problem),
        (status = 502, description = "The source did not answer", body = Problem),
    )
)]
pub async fn test_source(
    _caller: Require<ImportRun>,
    State(state): State<AppState>,
    Json(body): Json<TestSource>,
) -> Result<Json<Connection>, Problem> {
    if body.url.trim().is_empty() {
        return Err(Problem::validation("url", "must not be blank"));
    }
    if body.api_key.trim().is_empty() {
        return Err(Problem::validation("apiKey", "must not be blank"));
    }
    let timeout = import_timeout(&state).await;
    let (app_name, instance_name, version) = match body.kind.as_deref() {
        None | Some("radarr") => {
            let status =
                RadarrClient::new(state.http.clone(), body.url.trim(), body.api_key.trim())
                    .with_timeout(timeout)
                    .system_status()
                    .await
                    .map_err(radarr_failed)?;
            (status.app_name, status.instance_name, status.version)
        }
        Some("sonarr") => {
            let status =
                SonarrClient::new(state.http.clone(), body.url.trim(), body.api_key.trim())
                    .with_timeout(timeout)
                    .system_status()
                    .await
                    .map_err(sonarr_failed)?;
            (status.app_name, status.instance_name, status.version)
        }
        Some("prowlarr") => {
            let status =
                ProwlarrClient::new(state.http.clone(), body.url.trim(), body.api_key.trim())
                    .with_timeout(timeout)
                    .system_status()
                    .await
                    .map_err(prowlarr_failed)?;
            (status.app_name, status.instance_name, status.version)
        }
        Some(_) => {
            return Err(Problem::validation(
                "kind",
                "must be `radarr`, `prowlarr` or `sonarr`",
            ));
        }
    };
    Ok(Json(Connection {
        app_name,
        instance_name,
        version,
    }))
}

/// The order the sources are listed and run in, first to last.
#[derive(Deserialize, ToSchema)]
pub struct SourceOrder {
    /// Every source id, once.
    pub ids: Vec<i32>,
}

/// Sets the order the sources are listed in. The first one's profile is the
/// primary profile of a movie both sources have.
#[utoipa::path(
    patch,
    path = "/api/v1/import-sources/order",
    tag = "import-sources",
    request_body = SourceOrder,
    responses(
        (status = 204, description = "Reordered"),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 422, description = "The request is not valid", body = Problem),
    )
)]
pub async fn order_sources(
    caller: Require<ImportRun>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<SourceOrder>,
) -> Result<StatusCode, Problem> {
    let known = store::list(&state.db).await.map_err(failed)?;
    let mut wanted = body.ids.clone();
    wanted.sort_unstable();
    wanted.dedup();
    let mut existing: Vec<i32> = known.iter().map(|row| row.id).collect();
    existing.sort_unstable();
    if wanted != existing {
        return Err(Problem::validation(
            "ids",
            "must list every import source once",
        ));
    }
    store::reorder(&state.db, &body.ids)
        .await
        .map_err(source_error)?;
    let sources: Vec<Value> = body
        .ids
        .iter()
        .filter_map(|id| known.iter().find(|row| row.id == *id))
        .map(|row| {
            json!({
                "id": row.id,
                "name": &row.name,
                "kind": &row.kind,
            })
        })
        .collect();
    let event = Event::new("import_source.reordered")
        .target("import_source", "order")
        .data(json!({ "sources": sources }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(StatusCode::NO_CONTENT)
}

/// Deletes an import source and its resource map. Imported data stays.
#[utoipa::path(
    delete,
    path = "/api/v1/import-sources/{id}",
    tag = "import-sources",
    params(("id" = i32, Path, description = "Import source id")),
    responses(
        (status = 204, description = "Deleted"),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such import source", body = Problem),
    )
)]
pub async fn delete_source(
    caller: Require<ImportRun>,
    State(state): State<AppState>,
    ip: ClientIp,
    UrlPath(id): UrlPath<i32>,
) -> Result<StatusCode, Problem> {
    let source = load(&state, id).await?;
    store::delete(&state.db, id).await.map_err(source_error)?;
    let event = Event::new("import_source.deleted")
        .target("import_source", id)
        .data(json!({ "name": &source.name, "kind": &source.kind }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(StatusCode::NO_CONTENT)
}

/// Whether the caller may add the root folders an import finds. They go into
/// the default library, under the permission of the root folder page.
async fn may_add_roots(state: &AppState, caller: &Caller) -> Result<bool, Problem> {
    let library_id = db::libraries::default_id(&state.db).await.map_err(failed)?;
    Ok(library_id.is_some_and(|id| caller.allows_in_library(Permission::SettingsManage, id)))
}

/// Counts what a run would do, without writing anything.
#[utoipa::path(
    post,
    path = "/api/v1/import-sources/{id}/preview",
    tag = "import-sources",
    params(("id" = i32, Path, description = "Import source id")),
    responses(
        (status = 200, description = "What a run would do", body = Report),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such import source", body = Problem),
        (status = 409, description = "The stored API key cannot be read", body = Problem),
        (status = 502, description = "The source did not answer", body = Problem),
    )
)]
pub async fn preview_source(
    caller: Require<ImportRun>,
    State(state): State<AppState>,
    UrlPath(id): UrlPath<i32>,
) -> Result<Json<Report>, Problem> {
    let source = load(&state, id).await?;
    let may_add_roots = may_add_roots(&state, &caller).await?;
    Ok(Json(import(&state, &source, false, may_add_roots).await?))
}

/// Imports from the source and records the time of the run.
#[utoipa::path(
    post,
    path = "/api/v1/import-sources/{id}/run",
    tag = "import-sources",
    params(("id" = i32, Path, description = "Import source id")),
    responses(
        (status = 200, description = "What the run did", body = Report),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such import source", body = Problem),
        (status = 409, description = "An import of this source is already running, or the stored API key cannot be read", body = Problem),
        (status = 502, description = "The source did not answer", body = Problem),
    )
)]
pub async fn run_source(
    caller: Require<ImportRun>,
    State(state): State<AppState>,
    ip: ClientIp,
    UrlPath(id): UrlPath<i32>,
) -> Result<Json<Report>, Problem> {
    let source = load(&state, id).await?;
    let _running = RunGuard::acquire(&state.import_runs, id).ok_or_else(|| {
        Problem::conflict(
            "import_running",
            "An import of this source is already running",
        )
    })?;
    let may_add_roots = may_add_roots(&state, &caller).await?;
    let report = match import(&state, &source, true, may_add_roots).await {
        Ok(report) => report,
        Err(problem) => {
            let event = Event::new("import_source.run_failed")
                .target("import_source", id)
                .data(json!({
                    "name": &source.name,
                    "kind": &source.kind,
                    "code": &problem.code,
                }));
            record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
            return Err(problem);
        }
    };
    let event = Event::new("import_source.run")
        .target("import_source", id)
        .data(json!({ "name": &source.name, "kind": &source.kind }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(Json(report))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body() -> NewSource {
        NewSource {
            kind: "radarr".to_owned(),
            name: "Radarr".to_owned(),
            url: "http://radarr:7878".to_owned(),
            api_key: "key".to_owned(),
            target_quality_profile_id: None,
            remote_path: None,
            local_path: None,
            resources: Vec::new(),
            import_quality_definitions: false,
        }
    }

    fn field(body: &NewSource) -> Option<String> {
        validate(body)
            .err()
            .and_then(|problem| problem.errors.first().map(|e| e.field.clone()))
    }

    #[test]
    fn a_source_runs_once_at_a_time() {
        let id = 987_654;
        let set = RunSet::default();
        let guard = RunGuard::acquire(&set, id).expect("first acquire");
        assert!(RunGuard::acquire(&set, id).is_none());
        drop(guard);
        assert!(RunGuard::acquire(&set, id).is_some());
    }

    #[test]
    fn profiles_differ_by_scores_and_limits() {
        let items = json!([]);
        let rules = |scores: Vec<(i32, i32)>, min: i32| {
            ProfileRules {
                items: &items,
                cutoff: 1,
                language: "any",
                upgrade_allowed: true,
                min_format_score: min,
                cutoff_format_score: 0,
                min_upgrade_format_score: 1,
                scores,
            }
            .signature()
        };
        assert_eq!(
            rules(vec![(2, 5), (1, 3), (4, 0)], 0),
            rules(vec![(1, 3), (2, 5)], 0)
        );
        assert_ne!(rules(vec![(1, 3)], 0), rules(vec![(1, 4)], 0));
        assert_ne!(rules(vec![], 0), rules(vec![], 1));
    }

    #[test]
    fn valid_request_passes() {
        assert!(validate(&body()).is_ok());
        let mut paired = body();
        paired.remote_path = Some("/movies".to_owned());
        paired.local_path = Some("/data".to_owned());
        assert!(validate(&paired).is_ok());
    }

    #[test]
    fn rejects_unknown_kind_and_blank_fields() {
        let mut b = body();
        b.kind = "lidarr".to_owned();
        assert_eq!(field(&b).as_deref(), Some("kind"));
        let mut b = body();
        b.name = "  ".to_owned();
        assert_eq!(field(&b).as_deref(), Some("name"));
        let mut b = body();
        b.url = String::new();
        assert_eq!(field(&b).as_deref(), Some("url"));
    }

    #[test]
    fn prowlarr_protocols_map_to_indexer_kinds() {
        assert_eq!(prowlarr_kind("torrent"), Some("torznab"));
        assert_eq!(prowlarr_kind("Torrent"), Some("torznab"));
        assert_eq!(prowlarr_kind("usenet"), Some("newznab"));
        assert_eq!(prowlarr_kind("other"), None);
    }

    fn sonarr_body() -> NewSource {
        NewSource {
            kind: "sonarr".to_owned(),
            name: "Sonarr".to_owned(),
            url: "http://sonarr:8989".to_owned(),
            api_key: "key".to_owned(),
            target_quality_profile_id: None,
            remote_path: None,
            local_path: None,
            resources: Vec::new(),
            import_quality_definitions: false,
        }
    }

    #[test]
    fn a_sonarr_source_imports_its_groups_only() {
        assert!(validate(&sonarr_body()).is_ok());
        let mut b = sonarr_body();
        b.resources = vec!["series".to_owned(), "movies".to_owned()];
        assert_eq!(field(&b).as_deref(), Some("resources"));
        let mut b = sonarr_body();
        b.import_quality_definitions = true;
        assert_eq!(field(&b).as_deref(), Some("importQualityDefinitions"));
    }

    #[test]
    fn sonarr_series_imports_require_their_dependencies() {
        let mut b = sonarr_body();
        b.resources = vec!["series".to_owned()];
        assert_eq!(field(&b).as_deref(), Some("resources"));
        b.resources = vec!["series".to_owned(), "rootFolders".to_owned()];
        assert_eq!(field(&b).as_deref(), Some("resources"));
        b.target_quality_profile_id = Some(1);
        assert!(validate(&b).is_ok());
        b.resources.push("qualityProfiles".to_owned());
        b.target_quality_profile_id = None;
        assert!(validate(&b).is_ok());
    }

    fn prowlarr_body() -> NewSource {
        NewSource {
            kind: "prowlarr".to_owned(),
            name: "Prowlarr".to_owned(),
            url: "http://prowlarr:9696".to_owned(),
            api_key: "key".to_owned(),
            target_quality_profile_id: None,
            remote_path: None,
            local_path: None,
            resources: Vec::new(),
            import_quality_definitions: false,
        }
    }

    #[test]
    fn a_prowlarr_source_takes_no_radarr_fields() {
        assert!(validate(&prowlarr_body()).is_ok());
        let mut b = prowlarr_body();
        b.target_quality_profile_id = Some(1);
        assert_eq!(field(&b).as_deref(), Some("targetQualityProfileId"));
        let mut b = prowlarr_body();
        b.remote_path = Some("/movies".to_owned());
        b.local_path = Some("/data".to_owned());
        assert_eq!(field(&b).as_deref(), Some("remotePath"));
        let mut b = prowlarr_body();
        b.remote_path = Some("/movies".to_owned());
        assert_eq!(field(&b).as_deref(), Some("remotePath"));
    }

    #[test]
    fn a_prowlarr_source_imports_indexers_only() {
        let mut b = prowlarr_body();
        b.resources = vec!["indexers".to_owned()];
        assert!(validate(&b).is_ok());
        b.resources = vec!["indexers".to_owned(), "tags".to_owned()];
        assert_eq!(field(&b).as_deref(), Some("resources"));
        let mut b = prowlarr_body();
        b.import_quality_definitions = true;
        assert_eq!(field(&b).as_deref(), Some("importQualityDefinitions"));
    }

    #[test]
    fn rejects_an_unknown_resource_group() {
        let mut b = body();
        b.resources = vec!["movies".to_owned(), "subtitles".to_owned()];
        assert_eq!(field(&b).as_deref(), Some("resources"));
        let mut b = body();
        b.resources = vec!["rootFolders".to_owned(), "qualityProfiles".to_owned()];
        assert!(validate(&b).is_ok());
    }

    #[test]
    fn movie_imports_require_their_selected_dependencies() {
        let mut b = body();
        b.resources = vec!["movies".to_owned()];
        assert_eq!(field(&b).as_deref(), Some("resources"));
        b.resources = vec!["movies".to_owned(), "rootFolders".to_owned()];
        assert_eq!(field(&b).as_deref(), Some("resources"));
        b.target_quality_profile_id = Some(1);
        assert!(validate(&b).is_ok());
        b.resources.push("qualityProfiles".to_owned());
        b.target_quality_profile_id = None;
        assert!(validate(&b).is_ok());
    }

    #[test]
    fn rejects_a_lone_path() {
        let mut b = body();
        b.remote_path = Some("/movies".to_owned());
        assert_eq!(field(&b).as_deref(), Some("remotePath"));
        let mut b = body();
        b.local_path = Some("/data".to_owned());
        assert_eq!(field(&b).as_deref(), Some("remotePath"));
    }

    fn mapped(path: &str) -> String {
        local_path(Some("/movies"), Some("/data/films"), path)
    }

    #[test]
    fn local_path_without_mapping_is_unchanged() {
        assert_eq!(local_path(None, None, "/movies/a"), "/movies/a");
        assert_eq!(local_path(Some("/movies"), None, "/movies/a"), "/movies/a");
        assert_eq!(local_path(None, Some("/data"), "/movies/a"), "/movies/a");
    }

    #[test]
    fn local_path_replaces_the_prefix() {
        assert_eq!(mapped("/movies"), "/data/films");
        assert_eq!(mapped("/movies/Dune (2021)"), "/data/films/Dune (2021)");
        assert_eq!(mapped("/movies/a/b/c.mkv"), "/data/films/a/b/c.mkv");
    }

    #[test]
    fn local_path_ignores_a_near_miss() {
        assert_eq!(mapped("/movies2/a"), "/movies2/a");
        assert_eq!(mapped("/other/movies/a"), "/other/movies/a");
    }

    #[test]
    fn local_path_trims_trailing_separators() {
        assert_eq!(
            local_path(Some("/movies/"), Some("/data/films/"), "/movies/a"),
            "/data/films/a"
        );
        assert_eq!(
            local_path(Some("D:\\Movies\\"), Some("E:\\Films\\"), "D:\\Movies"),
            "E:\\Films"
        );
    }

    #[test]
    fn local_path_handles_backslashes() {
        assert_eq!(
            local_path(Some("D:\\Movies"), Some("/data"), "D:\\Movies\\Dune\\a.mkv"),
            "/data/Dune/a.mkv"
        );
        assert_eq!(
            local_path(Some("/movies"), Some("E:\\Films"), "/movies/Dune/a.mkv"),
            "E:\\Films\\Dune\\a.mkv"
        );
    }

    #[test]
    fn local_path_matches_across_windows_separator_styles() {
        assert_eq!(
            local_path(Some("D:\\Movies"), Some("/data"), "D:/Movies/Dune/a.mkv"),
            "/data/Dune/a.mkv"
        );
        assert_eq!(
            local_path(Some("D:/Movies"), Some("/data"), "D:\\Movies\\Dune\\a.mkv"),
            "/data/Dune/a.mkv"
        );
        assert_eq!(
            local_path(Some("/movies"), Some("E:\\Films"), "/movies\\Dune\\a.mkv"),
            "E:\\Films\\Dune\\a.mkv"
        );
    }

    #[test]
    fn local_path_keeps_backslashes_in_posix_paths() {
        assert_eq!(
            local_path(Some("/movies"), Some("/data"), "/movies\\Dune\\a.mkv"),
            "/movies\\Dune\\a.mkv"
        );
        assert_eq!(
            local_path(Some("/movies"), Some("/data"), "/movies/Dune\\a.mkv"),
            "/data/Dune\\a.mkv"
        );
        assert_eq!(
            local_path(Some("/movies"), Some("/data/we\\ird"), "/movies/a"),
            "/data/we\\ird/a"
        );
    }

    #[test]
    fn remote_parent_and_join_keep_the_server_separators() {
        assert_eq!(
            remote_parent("/downloads/movie.mkv").as_deref(),
            Some("/downloads")
        );
        assert_eq!(
            remote_parent(r"D:\downloads\movie.mkv").as_deref(),
            Some(r"D:\downloads")
        );
        assert_eq!(remote_parent(r"D:\movie.mkv").as_deref(), Some(r"D:\"));
        assert_eq!(
            remote_parent(r"\\server\share\movie.mkv").as_deref(),
            Some(r"\\server\share")
        );
        assert_eq!(remote_parent(r"\\server\share"), None);
        assert_eq!(remote_parent(r"\\server\share\"), None);
        assert_eq!(remote_parent("//server/share"), None);
        assert_eq!(remote_parent("/"), None);
        assert_eq!(
            remote_parent("/downloads/we\\ird/movie.mkv").as_deref(),
            Some("/downloads/we\\ird")
        );

        assert_eq!(
            remote_join("/downloads", &[".cross-seed", "abc"]),
            "/downloads/.cross-seed/abc"
        );
        assert_eq!(
            remote_join("/", &[".cross-seed", "abc"]),
            "/.cross-seed/abc"
        );
        assert_eq!(
            remote_join(r"D:\downloads", &[".cross-seed", "abc"]),
            r"D:\downloads\.cross-seed\abc"
        );
        assert_eq!(
            remote_join(r"D:\", &[".cross-seed", "abc"]),
            r"D:\.cross-seed\abc"
        );
        assert_eq!(
            remote_join(r"\\server\share", &[".cross-seed", "abc"]),
            r"\\server\share\.cross-seed\abc"
        );
    }

    #[test]
    fn local_path_handles_a_remote_root() {
        assert_eq!(
            local_path(Some("/"), Some("/data"), "/movies/a"),
            "/data/movies/a"
        );
        assert_eq!(local_path(Some("/"), Some("/data"), "/"), "/data");
        assert_eq!(
            local_path(Some("/"), Some("E:\\Films"), "/movies/a"),
            "E:\\Films\\movies\\a"
        );
        assert_eq!(
            local_path(Some("/"), Some("/data"), "\\\\server\\share\\a"),
            "\\\\server\\share\\a"
        );
        assert_eq!(
            local_path(Some("/"), Some("/data"), "//server/share/a"),
            "//server/share/a"
        );
        assert_eq!(
            local_path(Some("/"), Some("E:\\Films"), "\\\\server\\share\\a"),
            "\\\\server\\share\\a"
        );
    }

    #[test]
    fn local_path_keeps_a_root_local_path() {
        assert_eq!(local_path(Some("/"), Some("/"), "/"), "/");
        assert_eq!(local_path(Some("/movies"), Some("/"), "/movies"), "/");
        assert_eq!(local_path(Some("/movies"), Some("/"), "/movies/a"), "/a");
        assert_eq!(local_path(Some("D:\\"), Some("D:\\"), "D:\\"), "D:\\");
        assert_eq!(
            local_path(Some("D:\\Movies"), Some("D:\\"), "D:\\Movies"),
            "D:\\"
        );
        assert_eq!(
            local_path(Some("D:\\Movies"), Some("D:\\"), "d:/movies/a"),
            "D:\\a"
        );
        assert_eq!(local_path(Some("D:\\Movies"), Some("/"), "D:\\Movies"), "/");
    }

    #[test]
    fn local_path_matches_drive_letters_case_insensitively_but_not_posix_paths() {
        assert_eq!(
            local_path(Some("D:\\Movies"), Some("/data"), "d:\\movies\\Dune\\a.mkv"),
            "/data/Dune/a.mkv"
        );
        assert_eq!(
            local_path(Some("/movies"), Some("/data"), "/Movies/Dune/a.mkv"),
            "/Movies/Dune/a.mkv"
        );
        assert_eq!(
            local_path(Some("D:\\Movies"), Some("/data"), "D:\\Movies2\\a.mkv"),
            "D:\\Movies2\\a.mkv"
        );
    }

    #[test]
    fn local_path_matches_unc_prefixes_case_insensitively() {
        assert_eq!(
            local_path(
                Some("\\\\Server\\Share"),
                Some("/data"),
                "\\\\server\\share\\Dune\\a.mkv"
            ),
            "/data/Dune/a.mkv"
        );
        assert_eq!(
            local_path(Some("\\\\server\\share"), Some("/data"), "//SERVER/share"),
            "/data"
        );
        assert_eq!(
            local_path(
                Some("\\\\server\\share"),
                Some("E:\\Films"),
                "\\\\SERVER\\share\\Dune"
            ),
            "E:\\Films\\Dune"
        );
        assert_eq!(
            local_path(
                Some("\\\\server\\share"),
                Some("/data"),
                "\\\\server\\share2\\a.mkv"
            ),
            "\\\\server\\share2\\a.mkv"
        );
        assert_eq!(
            local_path(Some("/movies"), Some("/data"), "\\\\server\\share\\a"),
            "\\\\server\\share\\a"
        );
    }

    #[test]
    fn earlier_availability_picks_the_earlier_one() {
        assert_eq!(earlier_availability("released", "announced"), "announced");
        assert_eq!(earlier_availability("announced", "released"), "announced");
        assert_eq!(earlier_availability("inCinemas", "inCinemas"), "inCinemas");
        assert_eq!(earlier_availability("released", "inCinemas"), "inCinemas");
        assert_eq!(earlier_availability("released", "odd"), "released");
    }

    #[test]
    fn tag_union_is_sorted_and_unique() {
        assert_eq!(tag_union(&[3, 1], &[2, 3]), vec![1, 2, 3]);
        assert_eq!(tag_union(&[], &[]), Vec::<i32>::new());
    }

    #[test]
    fn relative_to_requires_the_folder() {
        assert_eq!(
            relative_to("/data/Dune (2021)/", "/data/Dune (2021)/a.mkv"),
            Some("a.mkv".to_owned())
        );
        assert_eq!(relative_to("/data/Dune", "/data/Dune2/a.mkv"), None);
        assert_eq!(relative_to("/data/Dune", "/data/Dune"), None);
    }

    #[test]
    fn relative_to_normalizes_only_windows_paths() {
        assert_eq!(
            relative_to(r"C:\TV\Show", r"c:\tv\show\Season 1\a.mkv"),
            Some("Season 1/a.mkv".to_owned())
        );
        assert_eq!(
            relative_to(r"\\Server\Share\Show", "//server/share/show/Season 1/a.mkv"),
            Some("Season 1/a.mkv".to_owned())
        );
        assert_eq!(relative_to("/data/Show", "/data/show/a.mkv"), None);
        assert_eq!(
            relative_to("/data/Show", r"/data/Show/Season 1\a.mkv"),
            Some(r"Season 1\a.mkv".to_owned())
        );
    }

    #[test]
    fn absolute_file_path_accepts_absolute_files_only() {
        for good in [
            "/tv-4k/The Expanse/Season 1/uhd.mkv",
            "C:/tv/The Expanse/Season 1/uhd.mkv",
            r"C:\tv\The Expanse\Season 1\uhd.mkv",
            r"\\server\share\Show\Season 1\uhd.mkv",
            "//server/share/Show/Season 1/uhd.mkv",
        ] {
            assert!(absolute_file_path(good), "{good}");
        }
        for bad in [
            "",
            "/",
            "//",
            "C:/",
            r"C:\",
            "C:relative.mkv",
            "relative.mkv",
            "/tv/../etc/passwd",
            r"C:\tv\..\etc\passwd",
            r"\\server\share",
            r"\\server\share\",
            "/tv-4k/The Expanse/Season 1/",
        ] {
            assert!(!absolute_file_path(bad), "{bad}");
        }
    }

    #[tokio::test]
    async fn import_timeout_uses_the_setting_and_falls_back_to_the_default() {
        let (db, _dir) = db::testing::temp_db().await;
        let mut state = AppState::new(db, "test secret", None).await.unwrap();
        assert_eq!(import_timeout(&state).await, Duration::from_secs(300));
        for (value, expected) in [(1, 1), (86_400, 86_400), (0, 300), (-5, 300), (86_401, 300)] {
            db::settings::set_i64(&state.db, IMPORT_TIMEOUT_KEY, value)
                .await
                .unwrap();
            assert_eq!(
                import_timeout(&state).await,
                Duration::from_secs(expected),
                "{value}"
            );
        }
        state.settings_overrides = db::settings::Overrides::from_vars([(
            db::settings::Overrides::var_name(IMPORT_TIMEOUT_KEY),
            "45".to_owned(),
        )]);
        assert_eq!(import_timeout(&state).await, Duration::from_secs(45));
    }

    #[test]
    fn status_and_dates_are_normalised() {
        assert_eq!(status_wire(MovieStatusType::Tba), "announced");
        assert_eq!(status_wire(MovieStatusType::Released), "released");
        assert_eq!(date(Some(&Timestamp::default())), None);
        assert_eq!(
            date(Some(&Timestamp("2021-09-15T00:00:00Z".into()))),
            Some("2021-09-15T00:00:00Z".to_owned())
        );
        assert_eq!(last_segment("/movies/Dune (2021)/"), "Dune (2021)");
    }

    #[test]
    fn pick_matches_renames_or_skips() {
        let known = |name: &str, sig: Value| Known {
            id: 1,
            name: name.to_owned(),
            signature: sig,
        };
        let same = json!([1]);
        let other = json!([2]);
        assert!(matches!(
            pick(&[], "a", "a (s)", &same),
            Pick::Create { renamed: false, .. }
        ));
        assert!(matches!(
            pick(&[known("a", same.clone())], "a", "a (s)", &same),
            Pick::Matched(1)
        ));
        assert!(matches!(
            pick(&[known("a", other.clone())], "a", "a (s)", &same),
            Pick::Create { renamed: true, .. }
        ));
        assert!(matches!(
            pick(
                &[known("a", other.clone()), known("a (s)", other)],
                "a",
                "a (s)",
                &same
            ),
            Pick::Skip
        ));
    }
}
