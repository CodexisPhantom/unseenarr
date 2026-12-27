//! Renaming existing library files to the naming templates and moving a
//! movie or show to another root folder (issue #688).
//!
//! Preview and apply use the same plan: the preview reports every old and
//! new path without touching the disk, and apply performs the same moves,
//! updating each stored path right after its file moved. A failure partway
//! therefore leaves every stored path equal to the disk.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use axum::Json;
use axum::extract::{Path as UrlPath, State};
use db::DatabaseConnection;
use db::entities::{episodes, movie_files, movies, root_folders, shows};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use unseenarr_core::custom_format::{
    CustomFormat, MediaKind, Specification, code_language_ids, release_info_from_parsed,
    release_language_ids,
};
use unseenarr_core::naming::{
    CustomFormatFacts, EpisodeFacts, FileFacts, MovieFacts, NamingConfig, QualityFacts,
    SeriesFacts, episode_file_name, movie_folder_name,
};
use unseenarr_core::permission::Permission;
use unseenarr_core::quality::Quality;
use unseenarr_core::release;
use unseenarr_core::tv_release;
use utoipa::ToSchema;

use crate::AppState;
use crate::access::{Caller, LibraryEdit, Require, ensure_root_folder_access};
use crate::audit::{Actor, Changes, ClientIp, Event, record};
use crate::error::Problem;
use crate::movies::{movie_dir, movie_file_path, prune_empty_parents, relative_path_is_safe};
use crate::root_folders::check_kind;

/// One path a rename or move changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum PathChangeKind {
    Folder,
    Video,
    Subtitle,
    Sidecar,
}

/// One old and new path in the preview or the applied result.
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PathChange {
    kind: PathChangeKind,
    /// Absolute path before the action.
    old_path: String,
    /// Absolute path after the action.
    new_path: String,
}

/// The paths an action changes. With `dryRun: true` nothing was written.
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct FileChanges {
    dry_run: bool,
    changes: Vec<PathChange>,
}

/// Renames the title and its files to the stored naming templates when
/// `dryRun` is false. With `dryRun: true` it only lists the changes.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RenameRequest {
    #[serde(default)]
    dry_run: bool,
}

/// Moves the title folder to another root folder of the same kind when
/// `dryRun` is false. With `dryRun: true` it only lists the changes.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct MoveRequest {
    root_folder_id: i32,
    #[serde(default)]
    dry_run: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TitleKind {
    Movie,
    Show,
}

#[derive(Debug, Clone, Copy)]
enum SubtitleTarget {
    Movie,
    Show,
}

impl SubtitleTarget {
    fn target(self, file_id: i32) -> db::subtitles::Target {
        match self {
            Self::Movie => db::subtitles::Target::MovieFile(file_id),
            Self::Show => db::subtitles::Target::EpisodeFile(file_id),
        }
    }
}

#[derive(Debug, Clone)]
struct SidecarPlan {
    old_relative: String,
    new_relative: String,
    subtitle_ids: Vec<i32>,
    subtitle: bool,
}

#[derive(Debug, Clone)]
struct VideoPlan {
    file_id: i32,
    old_relative: String,
    new_relative: String,
    sidecars: Vec<SidecarPlan>,
}

#[derive(Debug, Clone)]
struct TitlePlan {
    old_root_id: i32,
    new_root_id: i32,
    old_folder: String,
    new_folder: String,
    old_dir: PathBuf,
    new_dir: PathBuf,
    folder_changed: bool,
    old_dir_exists: bool,
    videos: Vec<VideoPlan>,
    changes: Vec<PathChange>,
}

fn failed(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "organize");
    Problem::internal()
}

fn io_problem(context: &str, error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, context, "organize");
    let mut problem = Problem::internal();
    problem.detail = Some(format!("{context}: {error}"));
    problem
}

fn conflict(code: &str, title: &str, detail: impl Into<String>) -> Problem {
    let mut problem = Problem::conflict(code, title);
    problem.detail = Some(detail.into());
    problem
}

fn destination_exists(path: &Path) -> Problem {
    conflict(
        "path_exists",
        "The destination already exists",
        format!("{} already exists; nothing was overwritten", path.display()),
    )
}

fn folder_taken() -> Problem {
    conflict(
        "folder_taken",
        "Another title in this root folder has the same folder name",
        "The target folder name is already used in that root folder",
    )
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn slash_path(relative: &str) -> String {
    relative.replace('\\', "/")
}

fn path_key(relative: &str) -> String {
    slash_path(relative).to_lowercase()
}

fn join_relative(folder: &str, name: &str) -> String {
    let folder = slash_path(folder);
    let folder = folder.trim_matches('/');
    if folder.is_empty() {
        name.to_owned()
    } else {
        format!("{folder}/{name}")
    }
}

fn split_relative(relative: &str) -> (&str, &str) {
    relative
        .rsplit_once(['/', '\\'])
        .map_or(("", relative), |(folder, name)| (folder, name))
}

fn stem_and_extension(name: &str) -> (&str, &str) {
    match name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() && !extension.is_empty() => (stem, extension),
        _ => (name, ""),
    }
}

fn with_extension(rendered: &str, extension: &str) -> String {
    let rendered = rendered.trim();
    if extension.is_empty()
        || rendered
            .to_ascii_lowercase()
            .ends_with(&format!(".{}", extension.to_ascii_lowercase()))
    {
        rendered.to_owned()
    } else {
        format!("{rendered}.{extension}")
    }
}

/// The relative path of a sidecar of `old_video` moved next to `new_video`.
fn map_sidecar_relative(old_video: &str, new_video: &str, sidecar: &str) -> Option<String> {
    let (old_folder, old_name) = split_relative(old_video);
    let (new_folder, new_name) = split_relative(new_video);
    let (old_stem, _) = stem_and_extension(old_name);
    let (new_stem, _) = stem_and_extension(new_name);
    let (side_folder, side_name) = split_relative(sidecar);
    if slash_path(side_folder) != slash_path(old_folder) {
        return None;
    }
    let head = side_name.get(..old_stem.len())?;
    if !head.eq_ignore_ascii_case(old_stem) {
        return None;
    }
    let suffix = side_name.get(old_stem.len()..)?;
    if !suffix.starts_with('.') || suffix.len() <= 1 {
        return None;
    }
    let new_side = format!("{new_stem}{suffix}");
    Some(join_relative(new_folder, &new_side))
}

fn sidecar_suffix(old_name: &str, file_name: &str) -> Option<String> {
    if unseenarr_core::library::is_movie_video(file_name) {
        return None;
    }
    let (old_stem, _) = stem_and_extension(old_name);
    let head = file_name.get(..old_stem.len())?;
    if !head.eq_ignore_ascii_case(old_stem) {
        return None;
    }
    let suffix = file_name.get(old_stem.len()..)?;
    (suffix.starts_with('.') && suffix.len() > 1).then(|| suffix.to_owned())
}

/// Whether `a` and `b` name the same directory entry for a case-only
/// rename. Only the parents are resolved; the final component is compared by
/// name, ignoring case, so a hardlink or a symlink to the target is a
/// different entry and never treated as already in place.
fn same_entry(a: &Path, b: &Path) -> bool {
    let (Some(a_parent), Some(b_parent)) = (a.parent(), b.parent()) else {
        return false;
    };
    let (Some(a_name), Some(b_name)) = (a.file_name(), b.file_name()) else {
        return false;
    };
    let a_name = a_name.to_string_lossy();
    let b_name = b_name.to_string_lossy();
    if !a_name.eq_ignore_ascii_case(&b_name) {
        return false;
    }
    let (Ok(a_parent), Ok(b_parent)) = (a_parent.canonicalize(), b_parent.canonicalize()) else {
        return false;
    };
    if a_parent != b_parent {
        return false;
    }
    let entries = match std::fs::read_dir(&a_parent) {
        Ok(entries) => entries,
        Err(_) => return false,
    };
    let mut matching = 0usize;
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name.to_string_lossy().eq_ignore_ascii_case(&a_name) {
            matching += 1;
            if matching > 1 {
                // Two entries differing only in case are distinct on a
                // case-sensitive filesystem.
                return false;
            }
        }
    }
    matching == 1
}

fn check_old_dir(path: &Path) -> Result<bool, Problem> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(conflict(
            "unsafe_path",
            "The title folder is a symlink",
            format!(
                "{} is a symlink; move or rename the real folder instead",
                path.display()
            ),
        )),
        Ok(meta) if meta.is_dir() => Ok(true),
        Ok(_) => Err(conflict(
            "path_exists",
            "The title folder is not a directory",
            format!("{} exists and is not a directory", path.display()),
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(io_problem("could not read the title folder", error)),
    }
}

fn target_root_directory(root: &root_folders::Model) -> Result<(), Problem> {
    let path = Path::new(&root.path);
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_dir() => Ok(()),
        Ok(_) => Err(conflict(
            "root_folder_unavailable",
            "The target root folder is not a directory",
            format!("{} is not a directory", path.display()),
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Err(conflict(
            "root_folder_unavailable",
            "The target root folder does not exist",
            format!("{} does not exist", path.display()),
        )),
        Err(error) => Err(io_problem("could not read the target root folder", error)),
    }
}

/// Checks the parent parts of `folder` under `root` for a case-insensitive
/// conflict and returns the existing path of the deepest existing parent.
fn check_parent_parts(root: &Path, folder: &str) -> Result<PathBuf, Problem> {
    let normalized = slash_path(folder);
    let parts: Vec<&str> = normalized
        .split('/')
        .filter(|part| !part.is_empty())
        .collect();
    let mut current = root.to_path_buf();
    for part in parts.iter().take(parts.len().saturating_sub(1)) {
        let entries = match std::fs::read_dir(&current) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(current),
            Err(error) => return Err(io_problem("could not read a folder", error)),
        };
        let mut exact = None;
        let mut other_case = None;
        for entry in entries {
            let entry = entry.map_err(|error| io_problem("could not read a folder", error))?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if name == *part {
                exact = Some((name.to_owned(), entry.path()));
                break;
            }
            if other_case.is_none() && name.eq_ignore_ascii_case(part) {
                other_case = Some(entry.path());
            }
        }
        if let Some((_, path)) = exact {
            let meta = std::fs::metadata(&path)
                .map_err(|error| io_problem("could not read a folder", error))?;
            if !meta.is_dir() {
                return Err(destination_exists(&path));
            }
            current = path;
        } else if let Some(path) = other_case {
            return Err(destination_exists(&path));
        } else {
            return Ok(current);
        }
    }
    Ok(current)
}

/// Refuses a new folder whose path already exists, unless it is the folder
/// being renamed (a case-only rename on a case-insensitive filesystem).
fn check_folder_target(
    root: &root_folders::Model,
    folder: &str,
    old_dir: Option<&Path>,
) -> Result<PathBuf, Problem> {
    target_root_directory(root)?;
    let root_path = Path::new(&root.path);
    let new_dir = movie_dir(&root.path, folder).ok_or_else(|| {
        conflict(
            "unsafe_path",
            "The new folder is not a safe path",
            format!("{folder:?} would leave the root folder"),
        )
    })?;
    // Walk every component of the new folder, including the final one.
    let normalized = slash_path(folder);
    let parts: Vec<&str> = normalized
        .split('/')
        .filter(|part| !part.is_empty())
        .collect();
    if parts.is_empty() {
        return Err(conflict(
            "unsafe_path",
            "The new folder is not a safe path",
            "the naming template produced an empty folder name",
        ));
    }
    let mut current = root_path.to_path_buf();
    for (index, part) in parts.iter().enumerate() {
        let last = index + 1 == parts.len();
        let entries = match std::fs::read_dir(&current) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(new_dir),
            Err(error) => return Err(io_problem("could not read a folder", error)),
        };
        let mut exact = None;
        let mut other_case = None;
        for entry in entries {
            let entry = entry.map_err(|error| io_problem("could not read a folder", error))?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if name == *part {
                exact = Some((name.to_owned(), entry.path()));
                break;
            }
            if other_case.is_none() && name.eq_ignore_ascii_case(part) {
                other_case = Some(entry.path());
            }
        }
        let candidate = exact.as_ref().map(|(_, path)| path.clone()).or(other_case);
        if let Some(path) = candidate {
            if last {
                if old_dir.is_some_and(|old| same_entry(old, &path)) {
                    return Ok(new_dir);
                }
                return Err(destination_exists(&path));
            }
            let meta = std::fs::metadata(&path)
                .map_err(|error| io_problem("could not read a folder", error))?;
            if !meta.is_dir() {
                return Err(destination_exists(&path));
            }
            if exact.is_none() {
                return Err(destination_exists(&path));
            }
            current = path;
        } else {
            return Ok(new_dir);
        }
    }
    Ok(new_dir)
}

/// Refuses a file target that already exists, unless it is the file being
/// renamed. Parent folder parts compare case-insensitively too.
fn check_target_relative(
    base: &Path,
    old_relative: &str,
    new_relative: &str,
) -> Result<(), Problem> {
    if old_relative == new_relative {
        return Ok(());
    }
    if !relative_path_is_safe(new_relative) {
        return Err(conflict(
            "unsafe_path",
            "The new file path is not safe",
            format!("{new_relative:?} would leave its folder"),
        ));
    }
    let normalized = slash_path(new_relative);
    let parts: Vec<&str> = normalized
        .split('/')
        .filter(|part| !part.is_empty())
        .collect();
    let source = base.join(old_relative);
    let mut current = base.to_path_buf();
    for (index, part) in parts.iter().enumerate() {
        let last = index + 1 == parts.len();
        let entries = match std::fs::read_dir(&current) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(io_problem("could not read a folder", error)),
        };
        let mut matching: Option<(String, PathBuf)> = None;
        for entry in entries {
            let entry = entry.map_err(|error| io_problem("could not read a folder", error))?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if name.eq_ignore_ascii_case(part) {
                let exact = name == *part;
                if matching.is_none() || exact {
                    matching = Some((name.to_owned(), entry.path()));
                }
                if exact {
                    break;
                }
            }
        }
        let Some((name, path)) = matching else {
            return Ok(());
        };
        if last {
            if same_entry(&source, &path) {
                return Ok(());
            }
            return Err(destination_exists(&path));
        }
        let meta = std::fs::metadata(&path)
            .map_err(|error| io_problem("could not read a folder", error))?;
        if !meta.is_dir() || name != *part {
            return Err(destination_exists(&path));
        }
        current = path;
    }
    Ok(())
}

fn validate_plan_targets(old_dir: &Path, videos: &[VideoPlan]) -> Result<(), Problem> {
    let mut targets: HashSet<String> = HashSet::new();
    for video in videos {
        if video.old_relative != video.new_relative {
            check_target_relative(old_dir, &video.old_relative, &video.new_relative)?;
            if !targets.insert(path_key(&video.new_relative)) {
                return Err(conflict(
                    "path_exists",
                    "Two files would get the same path",
                    format!("{} is the target of more than one file", video.new_relative),
                ));
            }
        }
        for sidecar in &video.sidecars {
            if sidecar.old_relative == sidecar.new_relative {
                continue;
            }
            check_target_relative(old_dir, &sidecar.old_relative, &sidecar.new_relative)?;
            if !targets.insert(path_key(&sidecar.new_relative)) {
                return Err(conflict(
                    "path_exists",
                    "Two files would get the same path",
                    format!(
                        "{} is the target of more than one file",
                        sidecar.new_relative
                    ),
                ));
            }
        }
    }
    Ok(())
}

/// Finds the sidecar files of every video in `videos`, maps them to the new
/// video name and attaches the recorded subtitle rows.
async fn attach_sidecars(
    db: &DatabaseConnection,
    target: SubtitleTarget,
    old_dir: &Path,
    videos: &mut [VideoPlan],
) -> Result<(), Problem> {
    let stored_keys: HashSet<String> = videos
        .iter()
        .map(|video| path_key(&video.old_relative))
        .collect();
    let mut order: Vec<usize> = (0..videos.len()).collect();
    order.sort_by_key(|&index| {
        let (_, name) = split_relative(&videos[index].old_relative);
        let (stem, _) = stem_and_extension(name);
        std::cmp::Reverse(stem.len())
    });
    let mut claimed: HashSet<String> = HashSet::new();
    for index in order {
        let old_relative = videos[index].old_relative.clone();
        let new_relative = videos[index].new_relative.clone();
        let (old_folder, old_name) = split_relative(&old_relative);
        let (new_folder, new_name) = split_relative(&new_relative);
        let (new_stem, _) = stem_and_extension(new_name);
        let folder_path = old_dir.join(old_folder);
        let entries = blocking(move || -> Result<Vec<String>, Problem> {
            let entries = match std::fs::read_dir(&folder_path) {
                Ok(entries) => entries,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
                Err(error) => {
                    return Err(io_problem("could not read the video folder", error));
                }
            };
            let mut names = Vec::new();
            for entry in entries {
                let entry = entry
                    .map_err(|error| io_problem("could not read the video folder", error))?;
                let file_type = entry
                    .file_type()
                    .map_err(|error| io_problem("could not read a sidecar", error))?;
                if !file_type.is_file() {
                    continue;
                }
                if let Ok(name) = entry.file_name().into_string() {
                    names.push(name);
                }
            }
            Ok(names)
        })
        .await??;
        let mut found: Vec<SidecarPlan> = Vec::new();
        for file_name in entries {
            if crate::importer::is_temp_file_name(&file_name) {
                continue;
            }
            let candidate = join_relative(old_folder, &file_name);
            let key = path_key(&candidate);
            if stored_keys.contains(&key) || claimed.contains(&key) {
                continue;
            }
            let Some(suffix) = sidecar_suffix(old_name, &file_name) else {
                continue;
            };
            claimed.insert(key);
            let new_side = format!("{new_stem}{suffix}");
            let new_side_relative = join_relative(new_folder, &new_side);
            let subtitle =
                unseenarr_core::subtitle::parse_sidecar(old_name, &file_name).is_some();
            found.push(SidecarPlan {
                old_relative: candidate,
                new_relative: new_side_relative,
                subtitle_ids: Vec::new(),
                subtitle,
            });
        }
        let rows = db::subtitles::of_file(db, target.target(videos[index].file_id))
            .await
            .map_err(failed)?;
        let rows_dir = old_dir.to_path_buf();
        let rows = blocking(move || {
            rows.into_iter()
                .filter(|row| {
                    movie_file_path(&rows_dir, &row.relative_path)
                        .is_some_and(|old_path| old_path.is_file())
                })
                .collect::<Vec<_>>()
        })
        .await?;
        for row in rows {
            let Some(mapped) =
                map_sidecar_relative(&old_relative, &new_relative, &row.relative_path)
            else {
                continue;
            };
            let key = path_key(&row.relative_path);
            if let Some(existing) = found
                .iter_mut()
                .find(|sidecar| path_key(&sidecar.old_relative) == key)
            {
                if !existing.subtitle_ids.contains(&row.id) {
                    existing.subtitle_ids.push(row.id);
                }
                existing.subtitle = true;
            } else if claimed.insert(key) {
                found.push(SidecarPlan {
                    old_relative: row.relative_path,
                    new_relative: mapped,
                    subtitle_ids: vec![row.id],
                    subtitle: true,
                });
            }
        }
        found.sort_by(|a, b| a.old_relative.cmp(&b.old_relative));
        videos[index].sidecars = found;
    }
    Ok(())
}

fn build_changes(
    plan_folder_changed: bool,
    old_dir: &Path,
    new_dir: &Path,
    videos: &[VideoPlan],
) -> Vec<PathChange> {
    let mut changes = Vec::new();
    let mut push = |kind: PathChangeKind, old: PathBuf, new: PathBuf| {
        if path_text(&old) != path_text(&new) {
            changes.push(PathChange {
                kind,
                old_path: path_text(&old),
                new_path: path_text(&new),
            });
        }
    };
    if plan_folder_changed {
        push(
            PathChangeKind::Folder,
            old_dir.to_path_buf(),
            new_dir.to_path_buf(),
        );
    }
    let mut sorted: Vec<&VideoPlan> = videos.iter().collect();
    sorted.sort_by(|a, b| a.old_relative.cmp(&b.old_relative));
    for video in sorted {
        push(
            PathChangeKind::Video,
            old_dir.join(&video.old_relative),
            new_dir.join(&video.new_relative),
        );
        for sidecar in &video.sidecars {
            push(
                if sidecar.subtitle {
                    PathChangeKind::Subtitle
                } else {
                    PathChangeKind::Sidecar
                },
                old_dir.join(&sidecar.old_relative),
                new_dir.join(&sidecar.new_relative),
            );
        }
    }
    changes
}

fn movie_folder_name_for(config: &NamingConfig, facts: &MovieFacts) -> String {
    let rendered = config.movie_folder(facts);
    if rendered.is_empty() {
        movie_folder_name(&facts.title, facts.year)
    } else {
        rendered
    }
}

fn show_folder_name_for(config: &NamingConfig, facts: &SeriesFacts) -> String {
    let rendered = config.show_folder(facts);
    if rendered.is_empty() {
        NamingConfig::default().show_folder(facts)
    } else {
        rendered
    }
}

async fn movie_facts(
    db: &DatabaseConnection,
    movie: &movies::Model,
) -> Result<MovieFacts, Problem> {
    let collection = match movie.collection_id {
        Some(id) => db::collections::find(db, id)
            .await
            .map_err(failed)?
            .map(|collection| collection.title),
        None => None,
    };
    Ok(MovieFacts {
        title: movie.title.clone(),
        original_title: movie.original_title.clone(),
        year: movie.year,
        collection,
        imdb_id: movie.imdb_id.clone(),
        tmdb_id: movie.tmdb_id,
    })
}

fn show_series_facts(show: &shows::Model) -> SeriesFacts {
    SeriesFacts {
        title: show.title.clone(),
        imdb_id: show.imdb_id.clone(),
        tvdb_id: show.tvdb_id.unwrap_or(0),
        tmdb_id: show.tmdb_id.unwrap_or(0),
        year: show.year,
    }
}

async fn movie_file_custom_formats(
    db: &DatabaseConnection,
    movie: &movies::Model,
    file: &movie_files::Model,
) -> Result<Vec<CustomFormatFacts>, Problem> {
    let name = file
        .scene_name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| {
            let (_, file_name) = split_relative(&file.relative_path);
            file_name
        });
    let parsed = release::parse(name);
    let stored_languages: Vec<String> = file
        .languages
        .as_ref()
        .and_then(|value| serde_json::from_value::<Vec<String>>(value.clone()).ok())
        .unwrap_or_default();
    let language_ids = if stored_languages.is_empty() {
        release_language_ids(&parsed.languages, movie.original_language.as_deref())
    } else {
        code_language_ids(&stored_languages, movie.original_language.as_deref())
    };
    let stored_flags = crate::releases::stored_indexer_flags(file.indexer_flags.as_ref());
    let mut info = release_info_from_parsed(
        name,
        &parsed,
        &language_ids,
        file.size,
        &[],
        Some(movie.year),
    );
    info.indexer_flags = stored_flags.as_deref();
    if let Some(group) = file.release_group.as_deref() {
        info.release_group = Some(group);
    }
    if let Some(edition) = file.edition.as_deref() {
        info.edition = Some(edition);
    }
    let formats = db::custom_formats::list_for_kind(db, db::profiles::MOVIE)
        .await
        .map_err(failed)?;
    let mut matched = Vec::new();
    for row in formats {
        let specifications: Vec<Specification> = match serde_json::from_value(row.specifications) {
            Ok(specifications) => specifications,
            Err(error) => {
                tracing::warn!(
                    custom_format_id = row.id,
                    %error,
                    "skipping custom format with unreadable specifications"
                );
                continue;
            }
        };
        let format = CustomFormat {
            include_custom_format_when_renaming: row.include_when_renaming,
            name: row.name.clone(),
            kind: MediaKind::parse(&row.media_kind).unwrap_or_default(),
            specifications,
        };
        if format.matches(&info) {
            matched.push(CustomFormatFacts {
                name: row.name,
                include_when_renaming: row.include_when_renaming,
            });
        }
    }
    Ok(matched)
}

async fn movie_target_relative(
    db: &DatabaseConnection,
    config: &NamingConfig,
    movie: &movies::Model,
    facts: &MovieFacts,
    file: &movie_files::Model,
) -> Result<String, Problem> {
    let (_, current_name) = split_relative(&file.relative_path);
    let (stem, extension) = stem_and_extension(current_name);
    let scene_name = file
        .scene_name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty());
    let parsed = release::parse(scene_name.unwrap_or(stem));
    let custom_formats = movie_file_custom_formats(db, movie, file).await?;
    let file_facts = FileFacts {
        quality: Quality::from_id(file.quality_id).map(|quality| QualityFacts {
            title: quality.name().to_owned(),
            version: parsed.version.max(1),
        }),
        media: crate::importer::media_facts(&parsed),
        release_group: file
            .release_group
            .clone()
            .or_else(|| parsed.release_group.clone()),
        edition: file.edition.clone().or_else(|| parsed.edition.clone()),
        scene_name: file.scene_name.clone(),
        original_file_name: Some(stem.to_owned()),
        custom_formats,
    };
    let rendered = config.movie_file(facts, &file_facts).trim().to_owned();
    let base = if rendered.is_empty() {
        format!("{} ({})", facts.title, facts.year)
    } else {
        rendered
    };
    Ok(with_extension(&base, extension))
}

fn episode_facts(
    show: &shows::Model,
    file: &db::entities::episode_files::Model,
    covered: &[episodes::Model],
) -> EpisodeFacts {
    let (_, current_name) = split_relative(&file.relative_path);
    let (stem, _) = stem_and_extension(current_name);
    let scene_name = file
        .scene_name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty());
    let parsed = tv_release::parse(scene_name.unwrap_or(stem));
    let quality = Quality::from_id(file.quality_id);
    let quality_title = quality.map(|quality| quality.name().to_owned());
    EpisodeFacts {
        series_title: show.title.clone(),
        series_type: show.series_type.clone(),
        episodes: covered
            .iter()
            .map(|episode| (episode.season_number, episode.episode_number))
            .collect(),
        episode_titles: covered
            .iter()
            .map(|episode| episode.title.clone())
            .collect(),
        air_date: covered.first().and_then(|episode| episode.air_date.clone()),
        quality_title,
        series_year: show.year,
        imdb_id: show.imdb_id.clone(),
        tvdb_id: show.tvdb_id.unwrap_or(0),
        tmdb_id: show.tmdb_id.unwrap_or(0),
        absolute_numbers: covered
            .iter()
            .map(|episode| episode.absolute_number)
            .collect(),
        file: FileFacts {
            quality: quality.map(|quality| QualityFacts {
                title: quality.name().to_owned(),
                version: parsed.version.max(1),
            }),
            release_group: file
                .release_group
                .clone()
                .or_else(|| parsed.release_group.clone()),
            scene_name: file.scene_name.clone(),
            original_file_name: Some(stem.to_owned()),
            ..Default::default()
        },
    }
}

#[allow(clippy::too_many_arguments)]
async fn build_title_plan(
    db: &DatabaseConnection,
    kind: TitleKind,
    title_id: i32,
    old_root: &root_folders::Model,
    new_root: &root_folders::Model,
    old_folder: &str,
    new_folder: &str,
    movie: Option<(&movies::Model, &MovieFacts)>,
    show: Option<&shows::Model>,
    config: Option<&NamingConfig>,
) -> Result<TitlePlan, Problem> {
    let old_dir = movie_dir(&old_root.path, old_folder).ok_or_else(|| {
        conflict(
            "unsafe_path",
            "The stored folder name is not a safe path",
            format!("{old_folder:?} would leave its root folder"),
        )
    })?;
    let check_dir = old_dir.clone();
    let old_dir_exists = blocking(move || check_old_dir(&check_dir)).await??;
    let folder_changed = old_root.id != new_root.id || old_folder != new_folder;
    let new_dir = if folder_changed {
        let old_shared = if kind == TitleKind::Movie {
            db::movies::folder_taken(db, old_root.id, old_folder, Some(title_id))
                .await
                .map_err(failed)?
        } else {
            db::shows::folder_taken(db, old_root.id, old_folder, Some(title_id))
                .await
                .map_err(failed)?
        };
        if old_shared {
            return Err(conflict(
                "folder_taken",
                "The title's folder is shared with or nested with another title",
                format!(
                    "{} is shared with another title or nested with one; moving it would affect that title",
                    old_dir.display()
                ),
            ));
        }
        let target_root = new_root.clone();
        let target_folder = new_folder.to_owned();
        let old_target = old_dir_exists.then(|| old_dir.clone());
        let new_dir = blocking(move || {
            check_folder_target(
                &target_root,
                &target_folder,
                old_target.as_deref(),
            )
        })
        .await??;
        if kind == TitleKind::Movie {
            let taken = db::movies::folder_taken(db, new_root.id, new_folder, Some(title_id))
                .await
                .map_err(failed)?;
            if taken {
                return Err(folder_taken());
            }
        } else {
            let taken = db::shows::folder_taken(db, new_root.id, new_folder, Some(title_id))
                .await
                .map_err(failed)?;
            if taken {
                return Err(folder_taken());
            }
        }
        if old_dir_exists && new_dir != old_dir && new_dir.starts_with(&old_dir) {
            return Err(conflict(
                "path_inside_itself",
                "The new folder is inside the current folder",
                format!("{} lies inside {}", new_dir.display(), old_dir.display()),
            ));
        }
        let parent_root = new_root.path.clone();
        let parent_folder = new_folder.to_owned();
        blocking(move || check_parent_parts(Path::new(&parent_root), &parent_folder))
            .await??;
        new_dir
    } else {
        old_dir.clone()
    };

    let mut videos: Vec<VideoPlan> = Vec::new();
    let has_relative_files;
    match kind {
        TitleKind::Movie => {
            let Some(movie) = movie else {
                return Err(failed("missing movie metadata for the plan"));
            };
            let files = db::movies::files_of(db, title_id).await.map_err(failed)?;
            has_relative_files = files
                .iter()
                .any(|file| !crate::import_sources::absolute_file_path(&file.relative_path));
            if has_relative_files && !old_dir_exists {
                return Err(conflict(
                    "path_missing",
                    "The movie folder is missing",
                    format!("{} does not exist", old_dir.display()),
                ));
            }
            for file in &files {
                if !crate::import_sources::absolute_file_path(&file.relative_path)
                    && movie_file_path(&old_dir, &file.relative_path).is_none()
                {
                    return Err(conflict(
                        "unsafe_path",
                        "A stored movie file path is not safe",
                        format!("{:?} would leave the movie folder", file.relative_path),
                    ));
                }
            }
            if old_dir_exists {
                let check_dir = old_dir.clone();
                let relatives: Vec<String> = files
                    .iter()
                    .filter(|file| !crate::import_sources::absolute_file_path(&file.relative_path))
                    .map(|file| file.relative_path.clone())
                    .collect();
                let missing = blocking(move || {
                    relatives.into_iter().find(|relative| {
                        let old_path = check_dir.join(relative);
                        !std::fs::symlink_metadata(&old_path)
                            .map(|meta| !meta.is_dir())
                            .unwrap_or(false)
                    })
                })
                .await?;
                if let Some(relative) = missing {
                    return Err(conflict(
                        "path_missing",
                        "A stored movie file is missing",
                        format!("{} does not exist", old_dir.join(relative).display()),
                    ));
                }
            }
            for file in files {
                if crate::import_sources::absolute_file_path(&file.relative_path) {
                    continue;
                }
                let new_relative = match config {
                    Some(config) => {
                        movie_target_relative(db, config, movie.0, movie.1, &file).await?
                    }
                    None => file.relative_path.clone(),
                };
                if !relative_path_is_safe(&new_relative) {
                    return Err(conflict(
                        "unsafe_path",
                        "The new movie file path is not safe",
                        format!("{new_relative:?} would leave the movie folder"),
                    ));
                }
                videos.push(VideoPlan {
                    file_id: file.id,
                    old_relative: file.relative_path,
                    new_relative,
                    sidecars: Vec::new(),
                });
            }
        }
        TitleKind::Show => {
            let Some(show) = show else {
                return Err(failed("missing show metadata for the plan"));
            };
            let files = db::shows::files_of(db, title_id).await.map_err(failed)?;
            has_relative_files = files
                .iter()
                .any(|file| !crate::import_sources::absolute_file_path(&file.relative_path));
            if has_relative_files && !old_dir_exists {
                return Err(conflict(
                    "path_missing",
                    "The show folder is missing",
                    format!("{} does not exist", old_dir.display()),
                ));
            }
            for file in &files {
                if !crate::import_sources::absolute_file_path(&file.relative_path)
                    && movie_file_path(&old_dir, &file.relative_path).is_none()
                {
                    return Err(conflict(
                        "unsafe_path",
                        "A stored episode file path is not safe",
                        format!("{:?} would leave the show folder", file.relative_path),
                    ));
                }
            }
            if old_dir_exists {
                let check_dir = old_dir.clone();
                let relatives: Vec<String> = files
                    .iter()
                    .filter(|file| !crate::import_sources::absolute_file_path(&file.relative_path))
                    .map(|file| file.relative_path.clone())
                    .collect();
                let missing = blocking(move || {
                    relatives.into_iter().find(|relative| {
                        let old_path = check_dir.join(relative);
                        !std::fs::symlink_metadata(&old_path)
                            .map(|meta| !meta.is_dir())
                            .unwrap_or(false)
                    })
                })
                .await?;
                if let Some(relative) = missing {
                    return Err(conflict(
                        "path_missing",
                        "A stored episode file is missing",
                        format!("{} does not exist", old_dir.join(relative).display()),
                    ));
                }
            }
            let episode_rows = db::shows::episodes_of(db, show.id).await.map_err(failed)?;
            let rank: HashMap<i32, usize> = episode_rows
                .iter()
                .enumerate()
                .map(|(index, episode)| (episode.id, index))
                .collect();
            let episode_by_id: HashMap<i32, &episodes::Model> = episode_rows
                .iter()
                .map(|episode| (episode.id, episode))
                .collect();
            let links = db::shows::file_links_of(db, &[show.id])
                .await
                .map_err(failed)?;
            let mut covered_by_file: HashMap<i32, Vec<i32>> = HashMap::new();
            for link in links {
                covered_by_file
                    .entry(link.episode_file_id)
                    .or_default()
                    .push(link.episode_id);
            }
            for file in files {
                if crate::import_sources::absolute_file_path(&file.relative_path) {
                    continue;
                }
                let new_relative = match config {
                    Some(config) => {
                        let mut ids = covered_by_file.remove(&file.id).unwrap_or_default();
                        ids.sort_by_key(|id| rank.get(id).copied().unwrap_or(usize::MAX));
                        ids.dedup();
                        let covered: Vec<episodes::Model> = ids
                            .iter()
                            .filter_map(|id| episode_by_id.get(id).copied().cloned())
                            .collect();
                        if covered.is_empty() {
                            file.relative_path.clone()
                        } else {
                            let facts = episode_facts(show, &file, &covered);
                            let stem = episode_file_name(config, &facts);
                            let (_, current_name) = split_relative(&file.relative_path);
                            let (_, extension) = stem_and_extension(current_name);
                            let file_name = with_extension(&stem, extension);
                            let first_season = covered[0].season_number;
                            let season_folder = config.season_folder(
                                &facts.series_facts(),
                                show.season_folder,
                                first_season,
                            );
                            if season_folder.is_empty() {
                                file_name
                            } else {
                                join_relative(&season_folder, &file_name)
                            }
                        }
                    }
                    None => file.relative_path.clone(),
                };
                if !relative_path_is_safe(&new_relative) {
                    return Err(conflict(
                        "unsafe_path",
                        "The new episode file path is not safe",
                        format!("{new_relative:?} would leave the show folder"),
                    ));
                }
                videos.push(VideoPlan {
                    file_id: file.id,
                    old_relative: file.relative_path,
                    new_relative,
                    sidecars: Vec::new(),
                });
            }
        }
    }
    videos.sort_by(|a, b| a.old_relative.cmp(&b.old_relative));
    if old_dir_exists {
        let target = match kind {
            TitleKind::Movie => SubtitleTarget::Movie,
            TitleKind::Show => SubtitleTarget::Show,
        };
        attach_sidecars(db, target, &old_dir, &mut videos).await?;
        let check_dir = old_dir.clone();
        let check_videos = videos.clone();
        blocking(move || validate_plan_targets(&check_dir, &check_videos)).await??;
    }
    let changes = build_changes(folder_changed, &old_dir, &new_dir, &videos);
    Ok(TitlePlan {
        old_root_id: old_root.id,
        new_root_id: new_root.id,
        old_folder: old_folder.to_owned(),
        new_folder: new_folder.to_owned(),
        old_dir,
        new_dir,
        folder_changed,
        old_dir_exists,
        videos,
        changes,
    })
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_sibling(path: &Path) -> PathBuf {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let pid = std::process::id();
    loop {
        let number = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        // The marker must not match the cleanup pattern for temporary
        // files, or a rescan could delete the only copy before rollback.
        let candidate = parent.join(format!(".unseenarr-move-{pid}-{number}.unseenarr.part"));
        if std::fs::symlink_metadata(&candidate).is_err() {
            return candidate;
        }
    }
}

#[cfg(test)]
static FAIL_BEFORE: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);
#[cfg(test)]
static FORCE_CROSS_DEVICE: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

#[cfg(test)]
pub(crate) fn fail_before_move(source: &Path) {
    *FAIL_BEFORE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(source.to_path_buf());
}

#[cfg(test)]
pub(crate) fn force_cross_device_next(target: &Path) {
    *FORCE_CROSS_DEVICE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(target.to_path_buf());
}

fn fail_before(_source: &Path) -> Result<(), Problem> {
    #[cfg(test)]
    {
        let mut guard = FAIL_BEFORE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.as_deref() == Some(_source) {
            *guard = None;
            return Err(conflict(
                "injected_failure",
                "Injected failure",
                format!("injected failure before moving {}", _source.display()),
            ));
        }
    }
    Ok(())
}

fn take_force_cross_device(_target: &Path) -> bool {
    #[cfg(test)]
    {
        let mut guard = FORCE_CROSS_DEVICE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.as_deref() == Some(_target) {
            *guard = None;
            return true;
        }
    }
    false
}

enum MoveCommit {
    Renamed {
        old: PathBuf,
        new: PathBuf,
    },
    CopiedFile {
        old: PathBuf,
        tombstone: PathBuf,
        new: PathBuf,
    },
    CopiedDir {
        old: PathBuf,
        tombstone: PathBuf,
        new: PathBuf,
    },
}

impl MoveCommit {
    fn finish(self) -> Result<(), String> {
        let mut failures = Vec::new();
        match self {
            Self::Renamed { .. } => {}
            Self::CopiedFile { tombstone, .. } => {
                if let Err(error) = crate::importer::remove_file_clearing_readonly(&tombstone)
                    && error.kind() != io::ErrorKind::NotFound
                {
                    failures.push(format!(
                        "could not remove the moved file's old link {}: {error}",
                        tombstone.display()
                    ));
                }
            }
            Self::CopiedDir { tombstone, .. } => {
                if let Err(error) =
                    crate::importer::remove_dir_all_clearing_readonly(&tombstone)
                    && error.kind() != io::ErrorKind::NotFound
                {
                    failures.push(format!(
                        "could not remove the moved folder's old copy {}: {error}",
                        tombstone.display()
                    ));
                }
            }
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(failures.join("; "))
        }
    }

    fn rollback(self) -> Result<(), String> {
        let mut failures = Vec::new();
        match self {
            Self::Renamed { old, new } => {
                if let Err(error) = std::fs::rename(&new, &old) {
                    failures.push(format!(
                        "could not undo the move of {} to {}: {error}",
                        new.display(),
                        old.display()
                    ));
                }
            }
            Self::CopiedFile {
                old,
                tombstone,
                new,
            } => {
                if let Err(error) = crate::importer::remove_file_clearing_readonly(&new)
                    && error.kind() != io::ErrorKind::NotFound
                {
                    failures.push(format!(
                        "could not remove the copied file {}: {error}",
                        new.display()
                    ));
                }
                if let Err(error) = std::fs::rename(&tombstone, &old) {
                    failures.push(format!(
                        "could not restore {} to {}: {error}",
                        tombstone.display(),
                        old.display()
                    ));
                }
            }
            Self::CopiedDir {
                old,
                tombstone,
                new,
            } => {
                if let Err(error) = crate::importer::remove_dir_all_clearing_readonly(&new)
                    && error.kind() != io::ErrorKind::NotFound
                {
                    failures.push(format!(
                        "could not remove the copied folder {}: {error}",
                        new.display()
                    ));
                }
                if let Err(error) = std::fs::rename(&tombstone, &old) {
                    failures.push(format!(
                        "could not restore {} to {}: {error}",
                        tombstone.display(),
                        old.display()
                    ));
                }
            }
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(failures.join("; "))
        }
    }
}

fn with_cleanup_error(mut problem: Problem, cleanup: io::Result<()>, path: &Path) -> Problem {
    if let Err(error) = cleanup {
        let previous = problem.detail.take().unwrap_or_default();
        let extra = format!("also could not remove {}: {error}", path.display());
        problem.detail = Some(if previous.is_empty() {
            extra
        } else {
            format!("{previous}; {extra}")
        });
    }
    problem
}

fn create_target_parent(target: &Path) -> Result<(), Problem> {
    if let Some(parent) = target.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|error| io_problem("could not create the target folder", error))?;
    }
    Ok(())
}

fn begin_move_dir(old: &Path, new: &Path) -> Result<Option<MoveCommit>, Problem> {
    match std::fs::symlink_metadata(old) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(conflict(
                "unsafe_path",
                "The source folder is a symlink",
                format!("{} is a symlink", old.display()),
            ));
        }
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => {
            return Err(conflict(
                "path_exists",
                "The source folder is not a directory",
                format!("{} is not a directory", old.display()),
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io_problem("could not read the source folder", error)),
    }
    if let Ok(meta) = std::fs::symlink_metadata(new) {
        if meta.is_dir() && same_entry(old, new) {
            // A case-only rename target that already resolves to the source.
        } else {
            return Err(destination_exists(new));
        }
    }
    create_target_parent(new)?;
    fail_before(old)?;
    let mut cross = take_force_cross_device(new);
    if !cross {
        match std::fs::rename(old, new) {
            Ok(()) => {
                return Ok(Some(MoveCommit::Renamed {
                    old: old.to_path_buf(),
                    new: new.to_path_buf(),
                }));
            }
            Err(error) if crate::importer::is_cross_device(&error) => cross = true,
            Err(error) => return Err(io_problem("could not move the folder", error)),
        }
    }
    if cross {
        let temp = unique_sibling(new);
        if let Err(error) = crate::recycle_bin::copy_tree_for_move(old, &temp) {
            let cleanup = crate::importer::remove_dir_all_clearing_readonly(&temp);
            return Err(with_cleanup_error(
                io_problem("could not copy the folder", error),
                cleanup,
                &temp,
            ));
        }
        if let Err(error) = std::fs::rename(&temp, new) {
            let cleanup = crate::importer::remove_dir_all_clearing_readonly(&temp);
            return Err(with_cleanup_error(
                io_problem("could not place the copied folder", error),
                cleanup,
                &temp,
            ));
        }
        let tombstone = unique_sibling(old);
        if let Err(error) = std::fs::rename(old, &tombstone) {
            let cleanup = crate::importer::remove_dir_all_clearing_readonly(new);
            return Err(with_cleanup_error(
                io_problem("could not remove the moved folder", error),
                cleanup,
                new,
            ));
        }
        return Ok(Some(MoveCommit::CopiedDir {
            old: old.to_path_buf(),
            tombstone,
            new: new.to_path_buf(),
        }));
    }
    Ok(None)
}

fn begin_move_file(old: &Path, new: &Path) -> Result<MoveCommit, Problem> {
    match std::fs::symlink_metadata(old) {
        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {
            return Err(conflict(
                "path_exists",
                "The source file is a directory",
                format!("{} is a directory", old.display()),
            ));
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(conflict(
                "path_missing",
                "The source file is missing",
                format!("{} does not exist", old.display()),
            ));
        }
        Err(error) => return Err(io_problem("could not read the source file", error)),
    }
    if let Ok(meta) = std::fs::symlink_metadata(new)
        && (meta.is_dir() || !same_entry(old, new))
    {
        return Err(destination_exists(new));
    }
    create_target_parent(new)?;
    fail_before(old)?;
    let mut cross = take_force_cross_device(new);
    if !cross {
        match std::fs::rename(old, new) {
            Ok(()) => {
                return Ok(MoveCommit::Renamed {
                    old: old.to_path_buf(),
                    new: new.to_path_buf(),
                });
            }
            Err(error) if crate::importer::is_cross_device(&error) => cross = true,
            Err(error) => return Err(io_problem("could not move the file", error)),
        }
    }
    if cross {
        crate::importer::write_temp_file(new, |temp| crate::importer::copy_file(old, temp))
            .map_err(|error| io_problem("could not copy the file", error))?;
        let tombstone = unique_sibling(old);
        if let Err(error) = std::fs::rename(old, &tombstone) {
            let cleanup = crate::importer::remove_file_clearing_readonly(new);
            return Err(with_cleanup_error(
                io_problem("could not remove the moved file", error),
                cleanup,
                new,
            ));
        }
        return Ok(MoveCommit::CopiedFile {
            old: old.to_path_buf(),
            tombstone,
            new: new.to_path_buf(),
        });
    }
    Err(failed("the file move did not produce a commit"))
}

async fn blocking<T: Send + 'static>(
    job: impl FnOnce() -> T + Send + 'static,
) -> Result<T, Problem> {
    tokio::task::spawn_blocking(job)
        .await
        .map_err(|error| failed(error.to_string()))
}

async fn commit_move(commit: MoveCommit) -> Result<(), Problem> {
    let failures = blocking(move || commit.finish()).await?;
    match failures {
        Ok(()) => Ok(()),
        Err(detail) => Err(io_problem("the move finished but cleanup failed", detail)),
    }
}

async fn rollback_move(commit: MoveCommit) -> Result<(), Problem> {
    let failures = blocking(move || commit.rollback()).await?;
    match failures {
        Ok(()) => Ok(()),
        Err(detail) => Err(io_problem("could not undo the move", detail)),
    }
}

fn rollback_failure(mut problem: Problem, rollback: Result<(), Problem>) -> Problem {
    if let Err(rollback) = rollback {
        tracing::error!(
            detail = ?rollback.detail,
            "the move rollback failed after another error"
        );
        let previous = problem.detail.take().unwrap_or_default();
        let message = rollback
            .detail
            .unwrap_or_else(|| "the move could not be rolled back".to_owned());
        problem.detail = Some(if previous.is_empty() {
            message
        } else {
            format!("{previous}; rollback failed: {message}")
        });
    }
    problem
}

async fn set_location(
    db: &DatabaseConnection,
    kind: TitleKind,
    title_id: i32,
    plan: &TitlePlan,
) -> Result<(), Problem> {
    match kind {
        TitleKind::Movie => match db::movies::set_location(
            db,
            title_id,
            plan.new_root_id,
            &plan.new_folder,
        )
        .await
        {
            Ok(()) => Ok(()),
            Err(db::movies::MovieError::FolderTaken) => Err(folder_taken()),
            Err(db::movies::MovieError::NotFound) => Err(Problem::not_found()),
            Err(db::movies::MovieError::Db(error)) => Err(failed(error)),
            Err(error) => Err(failed(format!("{error:?}"))),
        },
        TitleKind::Show => match db::shows::set_location(db, title_id, plan.new_root_id, &plan.new_folder)
            .await
        {
            Ok(()) => Ok(()),
            Err(db::shows::ShowError::FolderTaken) => Err(folder_taken()),
            Err(db::shows::ShowError::NotFound) => Err(Problem::not_found()),
            Err(db::shows::ShowError::Db(error)) => Err(failed(error)),
            Err(error) => Err(failed(format!("{error:?}"))),
        },
    }
}

async fn update_subtitle_rows(
    db: &DatabaseConnection,
    sidecar: &SidecarPlan,
) -> Result<Vec<(i32, String)>, Problem> {
    let mut updated = Vec::new();
    for &id in &sidecar.subtitle_ids {
        match db::subtitles::set_relative_path(db, id, &sidecar.new_relative).await {
            Ok(()) => updated.push((id, sidecar.old_relative.clone())),
            Err(error) => {
                for (id, old_relative) in updated {
                    let _ = db::subtitles::set_relative_path(db, id, &old_relative).await;
                }
                return Err(failed(error));
            }
        }
    }
    Ok(updated)
}

async fn apply_plan(
    db: &DatabaseConnection,
    kind: TitleKind,
    title_id: i32,
    plan: &TitlePlan,
) -> Result<(), Problem> {
    if plan.folder_changed {
        if plan.old_dir_exists {
            let old_dir = plan.old_dir.clone();
            let new_dir = plan.new_dir.clone();
            let commit = blocking(move || begin_move_dir(&old_dir, &new_dir)).await??;
            let Some(commit) = commit else {
                return Err(conflict(
                    "path_missing",
                    "The title folder is missing",
                    format!("{} does not exist", plan.old_dir.display()),
                ));
            };
            if let Err(error) = set_location(db, kind, title_id, plan).await {
                let rollback = rollback_move(commit).await;
                return Err(rollback_failure(error, rollback));
            }
            commit_move(commit).await?;
        } else {
            set_location(db, kind, title_id, plan).await?;
        }
    }
    let base = plan.new_dir.clone();
    for video in &plan.videos {
        if video.old_relative != video.new_relative {
            let old_path = base.join(&video.old_relative);
            let new_path = base.join(&video.new_relative);
            let commit = blocking(move || begin_move_file(&old_path, &new_path)).await??;
            let updated = match kind {
                TitleKind::Movie => {
                    db::movies::set_file_relative_path(db, video.file_id, &video.new_relative).await
                }
                TitleKind::Show => {
                    db::shows::set_file_relative_path(db, video.file_id, &video.new_relative).await
                }
            };
            if let Err(error) = updated {
                let rollback = rollback_move(commit).await;
                return Err(rollback_failure(failed(error), rollback));
            }
            commit_move(commit).await?;
        }
        for sidecar in &video.sidecars {
            if sidecar.old_relative == sidecar.new_relative {
                continue;
            }
            let old_path = base.join(&sidecar.old_relative);
            let new_path = base.join(&sidecar.new_relative);
            let commit = blocking(move || begin_move_file(&old_path, &new_path)).await??;
            if let Err(problem) = update_subtitle_rows(db, sidecar).await {
                let rollback = rollback_move(commit).await;
                return Err(rollback_failure(problem, rollback));
            }
            commit_move(commit).await?;
        }
        if video.old_relative != video.new_relative {
            let old_path = base.join(&video.old_relative);
            let prune_base = base.clone();
            let _ = blocking(move || {
                prune_empty_parents(&old_path, &prune_base);
            })
            .await;
        }
    }
    Ok(())
}

fn change_json(change: &PathChange) -> Value {
    json!({
        "kind": change.kind,
        "oldPath": change.old_path,
        "newPath": change.new_path,
    })
}

fn audit_data(plan: &TitlePlan) -> Value {
    let changes = Changes::new()
        .field("folderName", &plan.old_folder, &plan.new_folder)
        .field("rootFolderId", plan.old_root_id, plan.new_root_id);
    let mut data = changes.into_data();
    if !plan.changes.is_empty() {
        data["paths"] = Value::Array(plan.changes.iter().map(change_json).collect());
    }
    data
}

fn publish_changed(
    state: &AppState,
    kind: TitleKind,
    title_id: i32,
    old_library_id: i32,
    new_library_id: i32,
) {
    match kind {
        TitleKind::Movie => {
            state.publish_movie_changed_in_library(title_id, old_library_id);
            if new_library_id != old_library_id {
                state.publish_movie_changed_in_library(title_id, new_library_id);
            }
        }
        TitleKind::Show => {
            state.publish_show_changed_in_library(title_id, old_library_id);
            if new_library_id != old_library_id {
                state.publish_show_changed_in_library(title_id, new_library_id);
            }
        }
    }
}

async fn load_movie(db: &DatabaseConnection, id: i32) -> Result<db::movies::Movie, Problem> {
    db::movies::find(db, id)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)
}

async fn load_show(db: &DatabaseConnection, id: i32) -> Result<shows::Model, Problem> {
    db::shows::find(db, id)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)
}

async fn root_folder(db: &DatabaseConnection, id: i32) -> Result<root_folders::Model, Problem> {
    db::root_folders::find(db, id)
        .await
        .map_err(failed)?
        .ok_or_else(|| {
            conflict(
                "path_missing",
                "The root folder is missing",
                format!("root folder {id} does not exist"),
            )
        })
}

struct AppliedTitle<'a> {
    kind: TitleKind,
    title_id: i32,
    old_library_id: i32,
    new_library_id: i32,
    plan: &'a TitlePlan,
}

async fn finish_apply(
    state: &AppState,
    caller: &Caller,
    ip: &ClientIp,
    title: AppliedTitle<'_>,
) -> Result<Json<FileChanges>, Problem> {
    let plan = title.plan;
    let had_changes = !plan.changes.is_empty();
    apply_plan(&state.db, title.kind, title.title_id, plan).await?;
    if had_changes {
        let (action, target) = match title.kind {
            TitleKind::Movie => ("movie.updated", "movie"),
            TitleKind::Show => ("show.updated", "show"),
        };
        let event = Event::new(action)
            .target(target, title.title_id)
            .data(audit_data(plan));
        record(state, &Actor::of(state, caller).await, ip, event).await;
        publish_changed(
            state,
            title.kind,
            title.title_id,
            title.old_library_id,
            title.new_library_id,
        );
    }
    Ok(Json(FileChanges {
        dry_run: false,
        changes: plan.changes.clone(),
    }))
}

/// Renames the movie folder and its files to the stored naming templates.
/// `dryRun: true` lists every old and new path without writing anything.
#[utoipa::path(
    post,
    path = "/api/v1/movies/{id}/rename",
    tag = "movies",
    params(("id" = i32, Path, description = "Movie id")),
    request_body = RenameRequest,
    responses(
        (status = 200, description = "The old and new paths", body = FileChanges),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such movie, or it is outside the caller's libraries", body = Problem),
        (status = 409, description = "A destination exists (`path_exists`), another movie uses the folder (`folder_taken`), or a stored path is unavailable", body = Problem),
    )
)]
pub async fn rename_movie(
    caller: Require<LibraryEdit>,
    State(state): State<AppState>,
    ip: ClientIp,
    UrlPath(id): UrlPath<i32>,
    Json(body): Json<RenameRequest>,
) -> Result<Json<FileChanges>, Problem> {
    let _title_guard = state
        .grabs
        .acquire(&crate::grab::movie_title_lock_key(id))
        .await;
    let movie = load_movie(&state.db, id).await?;
    let library_id = ensure_root_folder_access(
        &state,
        &caller,
        Permission::LibraryEdit,
        movie.model.root_folder_id,
    )
    .await?;
    let root = root_folder(&state.db, movie.model.root_folder_id).await?;
    let config = crate::naming_settings::config(&state).await?;
    let facts = movie_facts(&state.db, &movie.model).await?;
    let new_folder = movie_folder_name_for(&config, &facts);
    let _folder_guard = state
        .grabs
        .acquire_folders(&[
            (root.id, movie.model.folder_name.clone()),
            (root.id, new_folder.clone()),
        ])
        .await;
    let plan = build_title_plan(
        &state.db,
        TitleKind::Movie,
        id,
        &root,
        &root,
        &movie.model.folder_name,
        &new_folder,
        Some((&movie.model, &facts)),
        None,
        Some(&config),
    )
    .await?;
    if body.dry_run {
        return Ok(Json(FileChanges {
            dry_run: true,
            changes: plan.changes.clone(),
        }));
    }
    finish_apply(
        &state,
        &caller,
        &ip,
        AppliedTitle {
            kind: TitleKind::Movie,
            title_id: id,
            old_library_id: library_id,
            new_library_id: library_id,
            plan: &plan,
        },
    )
    .await
}

/// Moves a movie folder to another root folder of the same kind. Needs
/// `library:edit` in both libraries. `dryRun: true` lists the paths.
#[utoipa::path(
    post,
    path = "/api/v1/movies/{id}/move",
    tag = "movies",
    params(("id" = i32, Path, description = "Movie id")),
    request_body = MoveRequest,
    responses(
        (status = 200, description = "The old and new paths", body = FileChanges),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such movie, or it is outside the caller's libraries", body = Problem),
        (status = 409, description = "The destination exists (`path_exists`) or another movie uses the folder (`folder_taken`)", body = Problem),
        (status = 422, description = "The target root folder is not a movie root folder", body = Problem),
    )
)]
pub async fn move_movie(
    caller: Require<LibraryEdit>,
    State(state): State<AppState>,
    ip: ClientIp,
    UrlPath(id): UrlPath<i32>,
    Json(body): Json<MoveRequest>,
) -> Result<Json<FileChanges>, Problem> {
    let _title_guard = state
        .grabs
        .acquire(&crate::grab::movie_title_lock_key(id))
        .await;
    let movie = load_movie(&state.db, id).await?;
    let source_library_id = ensure_root_folder_access(
        &state,
        &caller,
        Permission::LibraryEdit,
        movie.model.root_folder_id,
    )
    .await?;
    let target = db::root_folders::find(&state.db, body.root_folder_id)
        .await
        .map_err(failed)?
        .ok_or_else(|| Problem::validation("rootFolderId", "must be the id of a root folder"))?;
    if !caller.allows_in_library(Permission::LibraryEdit, target.library_id) {
        return Err(Problem::not_found());
    }
    check_kind(&target, db::profiles::MOVIE, "rootFolderId")?;
    let source = root_folder(&state.db, movie.model.root_folder_id).await?;
    let facts = movie_facts(&state.db, &movie.model).await?;
    let _folder_guard = state
        .grabs
        .acquire_folders(&[
            (source.id, movie.model.folder_name.clone()),
            (target.id, movie.model.folder_name.clone()),
        ])
        .await;
    let plan = build_title_plan(
        &state.db,
        TitleKind::Movie,
        id,
        &source,
        &target,
        &movie.model.folder_name,
        &movie.model.folder_name,
        Some((&movie.model, &facts)),
        None,
        None,
    )
    .await?;
    if body.dry_run {
        return Ok(Json(FileChanges {
            dry_run: true,
            changes: plan.changes.clone(),
        }));
    }
    finish_apply(
        &state,
        &caller,
        &ip,
        AppliedTitle {
            kind: TitleKind::Movie,
            title_id: id,
            old_library_id: source_library_id,
            new_library_id: target.library_id,
            plan: &plan,
        },
    )
    .await
}

/// Renames the show folder, season folders and episode files to the stored
/// naming templates. `dryRun: true` lists every old and new path.
#[utoipa::path(
    post,
    path = "/api/v1/shows/{id}/rename",
    tag = "shows",
    params(("id" = i32, Path, description = "Show id")),
    request_body = RenameRequest,
    responses(
        (status = 200, description = "The old and new paths", body = FileChanges),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such show, or it is outside the caller's libraries", body = Problem),
        (status = 409, description = "A destination exists (`path_exists`), another show uses the folder (`folder_taken`), or a stored path is unavailable", body = Problem),
    )
)]
pub async fn rename_show(
    caller: Require<LibraryEdit>,
    State(state): State<AppState>,
    ip: ClientIp,
    UrlPath(id): UrlPath<i32>,
    Json(body): Json<RenameRequest>,
) -> Result<Json<FileChanges>, Problem> {
    let _title_guard = state
        .grabs
        .acquire(&crate::grab::show_title_lock_key(id))
        .await;
    let show = load_show(&state.db, id).await?;
    let library_id = ensure_root_folder_access(
        &state,
        &caller,
        Permission::LibraryEdit,
        show.root_folder_id,
    )
    .await?;
    let root = root_folder(&state.db, show.root_folder_id).await?;
    let config = crate::naming_settings::config(&state).await?;
    let series = show_series_facts(&show);
    let new_folder = show_folder_name_for(&config, &series);
    let _folder_guard = state
        .grabs
        .acquire_folders(&[
            (root.id, show.folder_name.clone()),
            (root.id, new_folder.clone()),
        ])
        .await;
    let plan = build_title_plan(
        &state.db,
        TitleKind::Show,
        id,
        &root,
        &root,
        &show.folder_name,
        &new_folder,
        None,
        Some(&show),
        Some(&config),
    )
    .await?;
    if body.dry_run {
        return Ok(Json(FileChanges {
            dry_run: true,
            changes: plan.changes.clone(),
        }));
    }
    finish_apply(
        &state,
        &caller,
        &ip,
        AppliedTitle {
            kind: TitleKind::Show,
            title_id: id,
            old_library_id: library_id,
            new_library_id: library_id,
            plan: &plan,
        },
    )
    .await
}

/// Moves a show folder to another root folder of the same kind. Needs
/// `library:edit` in both libraries. `dryRun: true` lists the paths.
#[utoipa::path(
    post,
    path = "/api/v1/shows/{id}/move",
    tag = "shows",
    params(("id" = i32, Path, description = "Show id")),
    request_body = MoveRequest,
    responses(
        (status = 200, description = "The old and new paths", body = FileChanges),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such show, or it is outside the caller's libraries", body = Problem),
        (status = 409, description = "The destination exists (`path_exists`) or another show uses the folder (`folder_taken`)", body = Problem),
        (status = 422, description = "The target root folder is not a show root folder", body = Problem),
    )
)]
pub async fn move_show(
    caller: Require<LibraryEdit>,
    State(state): State<AppState>,
    ip: ClientIp,
    UrlPath(id): UrlPath<i32>,
    Json(body): Json<MoveRequest>,
) -> Result<Json<FileChanges>, Problem> {
    let _title_guard = state
        .grabs
        .acquire(&crate::grab::show_title_lock_key(id))
        .await;
    let show = load_show(&state.db, id).await?;
    let source_library_id = ensure_root_folder_access(
        &state,
        &caller,
        Permission::LibraryEdit,
        show.root_folder_id,
    )
    .await?;
    let target = db::root_folders::find(&state.db, body.root_folder_id)
        .await
        .map_err(failed)?
        .ok_or_else(|| Problem::validation("rootFolderId", "must be the id of a root folder"))?;
    if !caller.allows_in_library(Permission::LibraryEdit, target.library_id) {
        return Err(Problem::not_found());
    }
    check_kind(&target, db::profiles::SHOW, "rootFolderId")?;
    let source = root_folder(&state.db, show.root_folder_id).await?;
    let _folder_guard = state
        .grabs
        .acquire_folders(&[
            (source.id, show.folder_name.clone()),
            (target.id, show.folder_name.clone()),
        ])
        .await;
    let plan = build_title_plan(
        &state.db,
        TitleKind::Show,
        id,
        &source,
        &target,
        &show.folder_name,
        &show.folder_name,
        None,
        Some(&show),
        None,
    )
    .await?;
    if body.dry_run {
        return Ok(Json(FileChanges {
            dry_run: true,
            changes: plan.changes.clone(),
        }));
    }
    finish_apply(
        &state,
        &caller,
        &ip,
        AppliedTitle {
            kind: TitleKind::Show,
            title_id: id,
            old_library_id: source_library_id,
            new_library_id: target.library_id,
            plan: &plan,
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use std::fs;

    use better_auth::seaorm::sea_orm::{
        ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set,
    };
    use db::entities::{movie_files, subtitles};
    use db::testing::temp_db;

    use super::*;

    const NOW: &str = "2026-12-27T10:00:00.000Z";

    async fn root(db: &DatabaseConnection, path: &Path) -> root_folders::Model {
        root_folders::ActiveModel {
            path: Set(path.to_string_lossy().into_owned()),
            media_kind: Set("movie".into()),
            library_id: Set(1),
            created_at: Set(NOW.into()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap()
    }

    async fn movie(db: &DatabaseConnection, root_id: i32, folder: &str) -> movies::Model {
        movies::ActiveModel {
            tmdb_id: Set(603),
            title: Set("The Matrix".into()),
            sort_title: Set("matrix".into()),
            year: Set(1999),
            status: Set("released".into()),
            root_folder_id: Set(root_id),
            folder_name: Set(folder.into()),
            monitored: Set(true),
            minimum_availability: Set("released".into()),
            added_at: Set(NOW.into()),
            updated_at: Set(NOW.into()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap()
    }

    async fn file(
        db: &DatabaseConnection,
        movie_id: i32,
        relative: &str,
        quality_id: i32,
    ) -> movie_files::Model {
        movie_files::ActiveModel {
            movie_id: Set(movie_id),
            relative_path: Set(relative.into()),
            size: Set(5),
            quality_id: Set(quality_id),
            added_at: Set(NOW.into()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap()
    }

    fn hardlink(source: &Path, target: &Path) {
        fs::write(source, b"movie").unwrap();
        fs::hard_link(source, target).unwrap();
    }

    #[cfg(unix)]
    fn same_inode(a: &Path, b: &Path) -> bool {
        use std::os::unix::fs::MetadataExt;
        let a = fs::metadata(a).unwrap();
        let b = fs::metadata(b).unwrap();
        a.dev() == b.dev() && a.ino() == b.ino()
    }

    #[cfg(windows)]
    fn same_inode(a: &Path, b: &Path) -> bool {
        same_file::is_same_file(a, b).unwrap_or(false)
    }

    async fn move_plan(
        db: &DatabaseConnection,
        movie: &movies::Model,
        source: &root_folders::Model,
        target: &root_folders::Model,
    ) -> TitlePlan {
        let facts = movie_facts(db, movie).await.unwrap();
        build_title_plan(
            db,
            TitleKind::Movie,
            movie.id,
            source,
            target,
            &movie.folder_name,
            &movie.folder_name,
            Some((movie, &facts)),
            None,
            None,
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn a_hardlinked_file_keeps_the_download_link_on_the_same_filesystem() {
        let (db, _db_dir) = temp_db().await;
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let source = root(&db, first.path()).await;
        let target = root(&db, second.path()).await;
        let movie = movie(&db, source.id, "The Matrix (1999)").await;
        let library_file = first.path().join("The Matrix (1999)/The Matrix.mkv");
        fs::create_dir_all(library_file.parent().unwrap()).unwrap();
        let download = tempfile::tempdir().unwrap();
        let download_file = download.path().join("The.Matrix.mkv");
        hardlink(&download_file, &library_file);
        file(&db, movie.id, "The Matrix.mkv", 7).await;

        let plan = move_plan(&db, &movie, &source, &target).await;
        // The preview changes nothing on disk.
        assert!(library_file.exists());
        assert!(!plan.changes.is_empty());
        assert_eq!(plan.changes[0].kind, PathChangeKind::Folder);

        apply_plan(&db, TitleKind::Movie, movie.id, &plan)
            .await
            .unwrap();
        let moved = second.path().join("The Matrix (1999)/The Matrix.mkv");
        assert!(moved.exists());
        assert!(!library_file.exists());
        assert_eq!(fs::read(&moved).unwrap(), b"movie");
        assert_eq!(fs::read(&download_file).unwrap(), b"movie");
        assert!(
            same_inode(&download_file, &moved),
            "a same-filesystem move keeps the hardlink"
        );
        let stored = db::movies::find(&db, movie.id).await.unwrap().unwrap();
        assert_eq!(stored.model.root_folder_id, target.id);
        assert_eq!(
            db::movies::files_of(&db, movie.id).await.unwrap()[0].relative_path,
            "The Matrix.mkv"
        );
    }

    #[tokio::test]
    async fn a_hardlinked_file_moved_across_filesystems_keeps_seeding() {
        let (db, _db_dir) = temp_db().await;
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let source = root(&db, first.path()).await;
        let target = root(&db, second.path()).await;
        let movie = movie(&db, source.id, "The Matrix (1999)").await;
        let library_file = first.path().join("The Matrix (1999)/The Matrix.mkv");
        fs::create_dir_all(library_file.parent().unwrap()).unwrap();
        let download = tempfile::tempdir().unwrap();
        let download_file = download.path().join("The.Matrix.mkv");
        hardlink(&download_file, &library_file);
        file(&db, movie.id, "The Matrix.mkv", 7).await;

        let plan = move_plan(&db, &movie, &source, &target).await;
        force_cross_device_next(&plan.new_dir);
        apply_plan(&db, TitleKind::Movie, movie.id, &plan)
            .await
            .unwrap();

        let moved = second.path().join("The Matrix (1999)/The Matrix.mkv");
        assert!(moved.exists());
        assert!(!library_file.exists());
        assert_eq!(fs::read(&moved).unwrap(), b"movie");
        assert_eq!(
            fs::read(&download_file).unwrap(),
            b"movie",
            "the download hardlink still exists and reads its bytes"
        );
        assert!(
            !same_inode(&download_file, &moved),
            "a cross-filesystem move copies the library file and leaves the download alone"
        );
        assert_eq!(
            fs::read_dir(first.path()).unwrap().count(),
            0,
            "no old folder or temporary copy stays behind"
        );
    }

    #[tokio::test]
    async fn a_failure_partway_leaves_every_stored_path_equal_to_the_disk() {
        let (db, _db_dir) = temp_db().await;
        let dir = tempfile::tempdir().unwrap();
        let root = root(&db, dir.path()).await;
        let movie = movie(&db, root.id, "The Matrix (1999)").await;
        let movie_dir = dir.path().join("The Matrix (1999)");
        fs::create_dir_all(&movie_dir).unwrap();
        fs::write(movie_dir.join("first.mkv"), b"one").unwrap();
        fs::write(movie_dir.join("second.mkv"), b"two").unwrap();
        fs::write(movie_dir.join("first.en.srt"), b"en").unwrap();
        fs::write(movie_dir.join("second.en.srt"), b"fr").unwrap();
        fs::write(movie_dir.join("first.nfo"), b"nfo").unwrap();
        let first = file(&db, movie.id, "first.mkv", 7).await;
        let second = file(&db, movie.id, "second.mkv", 6).await;
        for (file_id, relative) in [(first.id, "first.en.srt"), (second.id, "second.en.srt")] {
            subtitles::ActiveModel {
                movie_file_id: Set(Some(file_id)),
                language: Set("en".into()),
                kind: Set("normal".into()),
                relative_path: Set(relative.into()),
                added_at: Set(NOW.into()),
                ..Default::default()
            }
            .insert(&db)
            .await
            .unwrap();
        }
        let config = NamingConfig::default();
        let facts = movie_facts(&db, &movie).await.unwrap();
        let plan = build_title_plan(
            &db,
            TitleKind::Movie,
            movie.id,
            &root,
            &root,
            &movie.folder_name,
            &movie.folder_name,
            Some((&movie, &facts)),
            None,
            Some(&config),
        )
        .await
        .unwrap();
        assert_eq!(plan.videos.len(), 2);
        fail_before_move(&plan.new_dir.join("second.mkv"));
        let error = apply_plan(&db, TitleKind::Movie, movie.id, &plan)
            .await
            .unwrap_err();
        assert_eq!(error.code, "injected_failure", "{error:?}");

        // The first file and its sidecars moved and the rows follow.
        let first_new = movie_dir.join("The Matrix (1999) Bluray-1080p.mkv");
        assert!(first_new.exists());
        assert!(!movie_dir.join("first.mkv").exists());
        assert!(
            movie_dir
                .join("The Matrix (1999) Bluray-1080p.en.srt")
                .exists()
        );
        assert!(
            movie_dir
                .join("The Matrix (1999) Bluray-1080p.nfo")
                .exists()
        );
        assert!(!movie_dir.join("first.en.srt").exists());
        // The second file and its subtitle stay where they were.
        assert!(movie_dir.join("second.mkv").exists());
        assert!(!movie_dir.join("The Matrix (1999) Bluray-720p.mkv").exists());
        assert!(movie_dir.join("second.en.srt").exists());
        assert!(
            !movie_dir
                .join("The Matrix (1999) Bluray-720p.en.srt")
                .exists()
        );

        let stored_files = db::movies::files_of(&db, movie.id).await.unwrap();
        for stored in &stored_files {
            assert!(
                movie_dir.join(&stored.relative_path).is_file(),
                "stored path {} must exist on disk",
                stored.relative_path
            );
        }
        let first_row = stored_files.iter().find(|row| row.id == first.id).unwrap();
        let second_row = stored_files.iter().find(|row| row.id == second.id).unwrap();
        assert_eq!(
            first_row.relative_path,
            "The Matrix (1999) Bluray-1080p.mkv"
        );
        assert_eq!(second_row.relative_path, "second.mkv");
        let stored_subtitles = subtitles::Entity::find()
            .filter(subtitles::Column::MovieFileId.is_in([first.id, second.id]))
            .all(&db)
            .await
            .unwrap();
        for row in &stored_subtitles {
            assert!(
                movie_dir.join(&row.relative_path).is_file(),
                "stored subtitle path {} must exist on disk",
                row.relative_path
            );
        }
        assert_eq!(
            stored_subtitles
                .iter()
                .find(|row| row.movie_file_id == Some(first.id))
                .unwrap()
                .relative_path,
            "The Matrix (1999) Bluray-1080p.en.srt"
        );
        assert_eq!(
            stored_subtitles
                .iter()
                .find(|row| row.movie_file_id == Some(second.id))
                .unwrap()
                .relative_path,
            "second.en.srt"
        );
    }
    #[test]
    fn sidecar_suffix_ignores_other_video_files() {
        assert_eq!(
            sidecar_suffix("Old.mkv", "Old.en.srt"),
            Some(".en.srt".into())
        );
        assert_eq!(sidecar_suffix("Old.mkv", "Old.nfo"), Some(".nfo".into()));
        assert_eq!(sidecar_suffix("Old.mkv", "Old.mkv"), None);
        assert_eq!(sidecar_suffix("Old.mkv", "Old.Extended.mkv"), None);
        assert_eq!(sidecar_suffix("Old.mkv", "Old.other.mp4"), None);
    }

    #[test]
    fn same_entry_rejects_hardlinks_and_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("movie.mkv");
        fs::write(&source, b"movie").unwrap();
        let hardlink = dir.path().join("copy.mkv");
        fs::hard_link(&source, &hardlink).unwrap();
        assert!(same_entry(&source, &source));
        assert!(!same_entry(&source, &hardlink));
        #[cfg(unix)]
        {
            let link = dir.path().join("link.mkv");
            std::os::unix::fs::symlink(&source, &link).unwrap();
            assert!(!same_entry(&source, &link));
        }
    }

    #[test]
    fn move_tombstones_are_not_temporary_file_names() {
        let dir = tempfile::tempdir().unwrap();
        let candidate = unique_sibling(&dir.path().join("movie.mkv"));
        let name = candidate.file_name().unwrap().to_str().unwrap();
        assert!(!crate::importer::is_temp_file_name(name), "{name}");
    }

    #[test]
    fn a_failed_rollback_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let commit = MoveCommit::Renamed {
            old: dir.path().join("old.mkv"),
            new: dir.path().join("missing.mkv"),
        };
        let failure = commit.rollback().unwrap_err();
        assert!(failure.contains("could not undo"), "{failure}");
    }

    #[cfg(unix)]
    #[test]
    fn a_move_copy_refuses_a_relative_symlink_leaving_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("movie.mkv"), b"movie").unwrap();
        std::os::unix::fs::symlink("../outside.mkv", source.join("link")).unwrap();
        let target = dir.path().join("target");
        let error = crate::recycle_bin::copy_tree_for_move(&source, &target).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }

    #[tokio::test]
    async fn rename_refuses_a_folder_shared_with_a_nested_title() {
        let (db, _db_dir) = temp_db().await;
        let dir = tempfile::tempdir().unwrap();
        let root = root(&db, dir.path()).await;
        let outer = movie(&db, root.id, "Outer").await;
        movies::ActiveModel {
            tmdb_id: Set(604),
            title: Set("Inner".into()),
            sort_title: Set("inner".into()),
            year: Set(2020),
            status: Set("released".into()),
            root_folder_id: Set(root.id),
            folder_name: Set("Outer/Inner".into()),
            monitored: Set(true),
            minimum_availability: Set("released".into()),
            added_at: Set(NOW.into()),
            updated_at: Set(NOW.into()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();
        let facts = movie_facts(&db, &outer).await.unwrap();
        let config = NamingConfig {
            movie_folder: "Renamed".into(),
            ..Default::default()
        };
        let error = build_title_plan(
            &db,
            TitleKind::Movie,
            outer.id,
            &root,
            &root,
            "Outer",
            "Renamed",
            Some((&outer, &facts)),
            None,
            Some(&config),
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, "folder_taken", "{error:?}");
    }

    #[tokio::test]
    async fn apply_refuses_when_another_title_takes_the_target_folder() {
        let (db, _db_dir) = temp_db().await;
        let source_dir = tempfile::tempdir().unwrap();
        let target_dir = tempfile::tempdir().unwrap();
        let source = root(&db, source_dir.path()).await;
        let target = root(&db, target_dir.path()).await;
        let movie = movie(&db, source.id, "The Matrix (1999)").await;
        let folder = source_dir.path().join("The Matrix (1999)");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("The Matrix.mkv"), b"movie").unwrap();
        file(&db, movie.id, "The Matrix.mkv", 7).await;
        let plan = move_plan(&db, &movie, &source, &target).await;
        movies::ActiveModel {
            tmdb_id: Set(604),
            title: Set("Other".into()),
            sort_title: Set("other".into()),
            year: Set(2020),
            status: Set("released".into()),
            root_folder_id: Set(target.id),
            folder_name: Set("The Matrix (1999)".into()),
            monitored: Set(true),
            minimum_availability: Set("released".into()),
            added_at: Set(NOW.into()),
            updated_at: Set(NOW.into()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();

        let error = apply_plan(&db, TitleKind::Movie, movie.id, &plan)
            .await
            .unwrap_err();
        assert_eq!(error.code, "folder_taken", "{error:?}");
        assert!(folder.join("The Matrix.mkv").exists());
        assert!(!target_dir.path().join("The Matrix (1999)").exists());
        let stored = db::movies::find(&db, movie.id).await.unwrap().unwrap();
        assert_eq!(stored.model.root_folder_id, source.id);
    }
}
