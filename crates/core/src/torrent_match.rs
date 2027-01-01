//! Matching a torrent to files that already exist and hardlinking renamed
//! files into a separate folder (docs/09-filesystem.md).
//!
//! A torrent is compared with a completed download or library folder by size
//! and relative path. An exact match needs no links. A renamed match finds
//! every file by size under another path when the pairing is unambiguous and
//! hardlinks the files into a separate folder in the torrent's layout.
//! Partial, ambiguous and empty matches are refused. Hardlinks never cross
//! filesystems and no file is copied.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::root_folder::folder_key;
use crate::torrent::{TorrentFile, TorrentMeta, safe_component};

/// How a torrent's file list lines up with the files of a download.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchKind {
    /// Every torrent file exists at the same relative path with the same size.
    Exact,
    /// Every torrent file exists with the same size, but at least one has
    /// another relative path.
    Renamed,
    /// Some torrent files match and at least one is missing or has another
    /// size.
    Partial,
    /// No torrent file matches.
    NoMatch,
}

impl MatchKind {
    /// True for [`MatchKind::Exact`] and [`MatchKind::Renamed`]. Only these
    /// matches can continue.
    pub fn can_continue(self) -> bool {
        matches!(self, Self::Exact | Self::Renamed)
    }
}

impl fmt::Display for MatchKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Exact => "exact",
            Self::Renamed => "renamed",
            Self::Partial => "partial",
            Self::NoMatch => "no match",
        })
    }
}

/// One torrent file and the existing file it matched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchedFile {
    /// Path relative to the torrent's root folder, with `/` separators.
    pub torrent_path: String,
    /// Existing file on disk.
    pub source: PathBuf,
    /// Existing file's path relative to the source folder, with `/`
    /// separators.
    pub source_path: String,
    pub size: u64,
    /// True when the existing file already sits at the torrent path.
    pub exact: bool,
}

/// A torrent file that no existing file matched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnmatchedFile {
    /// Path relative to the torrent's root folder, with `/` separators.
    pub path: String,
    pub size: u64,
}

/// The result of comparing a torrent with files on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TorrentMatch {
    pub kind: MatchKind,
    /// Matched files in torrent order.
    pub matched: Vec<MatchedFile>,
    /// Unmatched torrent files in torrent order.
    pub unmatched: Vec<UnmatchedFile>,
}

impl TorrentMatch {
    /// True when the match is exact or renamed.
    pub fn can_continue(&self) -> bool {
        self.kind.can_continue()
    }
}

/// Why a torrent could not be compared with the files on disk.
#[derive(Debug)]
pub enum MatchError {
    /// The torrent lists no files.
    EmptyTorrent,
    /// A torrent path could leave the folder it is written to.
    UnsafePath(String),
    /// Two torrent files share one relative path.
    DuplicatePath(String),
    /// The source folder or file does not exist.
    SourceNotFound(PathBuf),
    /// The source path is neither a regular file nor a directory.
    SourceUnsupported(PathBuf),
    /// The source path is a symbolic link.
    SourceSymlink(PathBuf),
    /// One torrent path is both a file and a folder.
    PathCollision(String),
    /// Reading the source failed.
    Io { path: PathBuf, error: io::Error },
}

impl fmt::Display for MatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyTorrent => f.write_str("the torrent lists no files"),
            Self::UnsafePath(path) => write!(f, "torrent path {path:?} leaves the target folder"),
            Self::DuplicatePath(path) => write!(f, "the torrent lists {path:?} twice"),
            Self::SourceNotFound(path) => write!(f, "the source {} does not exist", path.display()),
            Self::SourceUnsupported(path) => write!(
                f,
                "the source {} is neither a file nor a directory",
                path.display()
            ),
            Self::SourceSymlink(path) => {
                write!(f, "the source {} is a symbolic link", path.display())
            }
            Self::PathCollision(path) => {
                write!(f, "the torrent path {path:?} is both a file and a folder")
            }
            Self::Io { path, error } => write!(f, "{}: {error}", path.display()),
        }
    }
}

impl std::error::Error for MatchError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { error, .. } => Some(error),
            _ => None,
        }
    }
}

/// Why renamed files could not be hardlinked into the target folder.
#[derive(Debug)]
pub enum LinkError {
    /// Only a renamed match is hardlinked into a separate folder.
    NotRenamed(MatchKind),
    /// A torrent path could leave the target folder.
    UnsafePath(String),
    /// Two torrent files would be linked to one path.
    DuplicatePath(String),
    /// The target exists but is not an empty folder.
    InvalidTarget(PathBuf),
    /// A destination file already exists in the target folder.
    DestinationExists(PathBuf),
    /// The target lies inside the source folder.
    TargetInsideSource(PathBuf),
    /// The source and target are on different filesystems. Nothing was
    /// copied.
    CrossDevice { source: PathBuf, target: PathBuf },
    /// A filesystem call failed.
    Io {
        source: Option<PathBuf>,
        target: PathBuf,
        error: io::Error,
    },
}

impl fmt::Display for LinkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotRenamed(kind) => write!(
                f,
                "only a renamed match can be hardlinked into a separate folder, not {kind}"
            ),
            Self::UnsafePath(path) => write!(f, "torrent path {path:?} leaves the target folder"),
            Self::DuplicatePath(path) => write!(f, "the torrent lists {path:?} twice"),
            Self::InvalidTarget(path) => write!(
                f,
                "the target {} must not exist or must be an empty folder",
                path.display()
            ),
            Self::DestinationExists(path) => {
                write!(f, "the target file {} already exists", path.display())
            }
            Self::TargetInsideSource(path) => write!(
                f,
                "the target {} is inside the source folder",
                path.display()
            ),
            Self::CrossDevice { source, target } => write!(
                f,
                "{} and {} are on different filesystems; hardlinks cannot cross filesystems and nothing was copied",
                source.display(),
                target.display()
            ),
            Self::Io {
                source,
                target,
                error,
            } => match source {
                Some(source) => write!(
                    f,
                    "cannot hardlink {} to {}: {error}",
                    source.display(),
                    target.display()
                ),
                None => write!(f, "the target {} failed: {error}", target.display()),
            },
        }
    }
}

impl std::error::Error for LinkError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { error, .. } => Some(error),
            _ => None,
        }
    }
}

fn safe_relative(path: &str) -> bool {
    !path.is_empty() && path.split('/').all(safe_component)
}

fn validate_torrent(torrent: &TorrentMeta) -> Result<(), MatchError> {
    if !safe_component(&torrent.name) {
        return Err(MatchError::UnsafePath(torrent.name.clone()));
    }
    if torrent.files.is_empty() {
        return Err(MatchError::EmptyTorrent);
    }
    let mut files = HashSet::new();
    let mut folders = HashSet::new();
    for file in &torrent.files {
        if !safe_relative(&file.path) {
            return Err(MatchError::UnsafePath(file.path.clone()));
        }
        let key = folder_key(&file.path);
        if !files.insert(key.clone()) {
            return Err(MatchError::DuplicatePath(file.path.clone()));
        }
        let mut rest = key.as_str();
        while let Some((parent, _)) = rest.rsplit_once('/') {
            folders.insert(parent.to_owned());
            rest = parent;
        }
    }
    if let Some(key) = files.iter().find(|key| folders.contains(*key)) {
        return Err(MatchError::PathCollision(key.clone()));
    }
    Ok(())
}

/// Compares a torrent's file list with the files in `source`.
///
/// `source` is a completed download's content root, which is a folder for a
/// multi-file torrent and either a file or its folder for a single-file
/// torrent. Every torrent file is matched by size. A file at the same relative
/// path gives an exact match; another path with the same size gives a renamed
/// match. Files in `source` that the torrent does not list are ignored.
///
/// # Errors
/// Returns an error when the torrent has an unsafe path or no files, when
/// `source` does not exist, or when reading `source` fails.
pub fn match_torrent(torrent: &TorrentMeta, source: &Path) -> Result<TorrentMatch, MatchError> {
    validate_torrent(torrent)?;
    let entries = scan_source(source)?;
    let mut by_path = HashMap::new();
    for (index, entry) in entries.iter().enumerate() {
        by_path.entry(folder_key(&entry.relative)).or_insert(index);
    }
    let mut matched: Vec<Option<MatchedFile>> = torrent.files.iter().map(|_| None).collect();
    let mut used = vec![false; entries.len()];
    for (index, file) in torrent.files.iter().enumerate() {
        if let Some(&source_index) = by_path.get(&folder_key(&file.path)) {
            let entry = &entries[source_index];
            if entry.size == file.size {
                used[source_index] = true;
                matched[index] = Some(MatchedFile {
                    torrent_path: file.path.clone(),
                    source: entry.path.clone(),
                    source_path: entry.relative.clone(),
                    size: file.size,
                    exact: true,
                });
            }
        }
    }
    let mut torrent_groups: BTreeMap<u64, Vec<usize>> = BTreeMap::new();
    for (index, file) in torrent.files.iter().enumerate() {
        if matched[index].is_none() {
            torrent_groups.entry(file.size).or_default().push(index);
        }
    }
    let mut source_groups: BTreeMap<u64, Vec<usize>> = BTreeMap::new();
    for (index, entry) in entries.iter().enumerate() {
        if !used[index] {
            source_groups.entry(entry.size).or_default().push(index);
        }
    }
    for (size, torrent_indices) in torrent_groups {
        let Some(source_indices) = source_groups.remove(&size) else {
            continue;
        };
        for (torrent_index, source_index) in
            pair_renamed(&torrent.files, &entries, torrent_indices, source_indices)
        {
            matched[torrent_index] = Some(renamed_match(
                &torrent.files[torrent_index],
                &entries[source_index],
            ));
        }
    }
    let mut matched_files = Vec::new();
    let mut unmatched = Vec::new();
    for (index, file) in torrent.files.iter().enumerate() {
        match matched[index].take() {
            Some(entry) => matched_files.push(entry),
            None => unmatched.push(UnmatchedFile {
                path: file.path.clone(),
                size: file.size,
            }),
        }
    }
    let kind = if unmatched.is_empty() {
        if matched_files.iter().all(|file| file.exact) {
            MatchKind::Exact
        } else {
            MatchKind::Renamed
        }
    } else if matched_files.is_empty() {
        MatchKind::NoMatch
    } else {
        MatchKind::Partial
    };
    Ok(TorrentMatch {
        kind,
        matched: matched_files,
        unmatched,
    })
}

/// Pairs files of one size when the pairing is unambiguous. A unique basename
/// on both sides wins; a lone remaining pair is accepted. Everything else is
/// left unmatched, so an ambiguous set never continues as renamed. Runs in
/// linear time in the number of files of that size.
fn pair_renamed(
    torrent_files: &[TorrentFile],
    entries: &[SourceEntry],
    mut torrent_indices: Vec<usize>,
    mut source_indices: Vec<usize>,
) -> Vec<(usize, usize)> {
    let mut pairs = Vec::new();
    let mut torrent_by_name: HashMap<String, Vec<usize>> = HashMap::new();
    for &index in &torrent_indices {
        torrent_by_name
            .entry(folder_key(base_name(&torrent_files[index].path)))
            .or_default()
            .push(index);
    }
    let mut source_by_name: HashMap<String, Vec<usize>> = HashMap::new();
    for &index in &source_indices {
        source_by_name
            .entry(folder_key(base_name(&entries[index].relative)))
            .or_default()
            .push(index);
    }
    let mut paired_torrents = HashSet::new();
    let mut paired_sources = HashSet::new();
    for (name, torrents) in &torrent_by_name {
        if torrents.len() != 1 {
            continue;
        }
        if let Some(sources) = source_by_name.get(name)
            && sources.len() == 1
        {
            let torrent_index = torrents[0];
            let source_index = sources[0];
            pairs.push((torrent_index, source_index));
            paired_torrents.insert(torrent_index);
            paired_sources.insert(source_index);
        }
    }
    torrent_indices.retain(|index| !paired_torrents.contains(index));
    source_indices.retain(|index| !paired_sources.contains(index));
    if torrent_indices.len() == 1 && source_indices.len() == 1 {
        pairs.push((torrent_indices[0], source_indices[0]));
    }
    pairs
}

fn base_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn renamed_match(torrent_file: &TorrentFile, entry: &SourceEntry) -> MatchedFile {
    MatchedFile {
        torrent_path: torrent_file.path.clone(),
        source: entry.path.clone(),
        source_path: entry.relative.clone(),
        size: torrent_file.size,
        exact: false,
    }
}

struct SourceEntry {
    relative: String,
    size: u64,
    path: PathBuf,
}

fn normalized_path(path: &Path) -> PathBuf {
    path.components().collect()
}

fn scan_source(source: &Path) -> Result<Vec<SourceEntry>, MatchError> {
    let source = normalized_path(source);
    let metadata = match fs::symlink_metadata(&source) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(MatchError::SourceNotFound(source));
        }
        Err(error) => {
            return Err(MatchError::Io {
                path: source,
                error,
            });
        }
    };
    if metadata.file_type().is_symlink() {
        return Err(MatchError::SourceSymlink(source));
    }
    if metadata.is_file() {
        let Some(name) = source.file_name().and_then(|name| name.to_str()) else {
            return Ok(Vec::new());
        };
        if is_temp_file_name(name) {
            return Ok(Vec::new());
        }
        return Ok(vec![SourceEntry {
            relative: name.to_owned(),
            size: metadata.len(),
            path: source,
        }]);
    }
    if !metadata.is_dir() {
        return Err(MatchError::SourceUnsupported(source));
    }
    let mut entries = Vec::new();
    walk_source(&source, &mut Vec::new(), &mut entries)?;
    entries.sort_by(|left, right| left.relative.cmp(&right.relative));
    Ok(entries)
}

fn walk_source(
    dir: &Path,
    prefix: &mut Vec<String>,
    out: &mut Vec<SourceEntry>,
) -> Result<(), MatchError> {
    let read = fs::read_dir(dir).map_err(|error| MatchError::Io {
        path: dir.to_path_buf(),
        error,
    })?;
    for entry in read {
        let entry = entry.map_err(|error| MatchError::Io {
            path: dir.to_path_buf(),
            error,
        })?;
        let path = entry.path();
        let file_type = entry.file_type().map_err(|error| MatchError::Io {
            path: path.clone(),
            error,
        })?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if is_temp_file_name(name) {
            continue;
        }
        if file_type.is_dir() {
            prefix.push(name.to_owned());
            walk_source(&path, prefix, out)?;
            prefix.pop();
        } else if file_type.is_file() {
            let metadata = entry.metadata().map_err(|error| MatchError::Io {
                path: path.clone(),
                error,
            })?;
            let mut relative = prefix.join("/");
            if !relative.is_empty() {
                relative.push('/');
            }
            relative.push_str(name);
            out.push(SourceEntry {
                relative,
                size: metadata.len(),
                path,
            });
        }
    }
    Ok(())
}

fn is_temp_file_name(name: &str) -> bool {
    name.strip_prefix('.')
        .and_then(|rest| rest.strip_suffix(".unseenarr.tmp"))
        .is_some_and(|inner| !inner.is_empty() && inner != "." && inner != "..")
}

/// Creates hardlinks in `target` for a renamed match.
///
/// The links follow the torrent's relative paths, including sub-folders.
/// `target` must not exist or must be an empty folder and must not lie inside
/// the source folder. Existing files in the source folder and symbolic links
/// are refused. On Unix, a source file on another filesystem than `target`
/// fails before any link is made. On Windows, the check compares volume
/// prefixes, so a volume mounted inside a folder is caught by the hardlink
/// call itself. No file is copied.
///
/// # Errors
/// Returns an error when the match is not renamed, a path is unsafe, the
/// target is not empty or absent or lies inside the source folder, a source
/// is a symbolic link or on another filesystem, or a filesystem call fails.
/// A failed call removes the links and folders it created.
pub fn hardlink_renamed(matched: &TorrentMatch, target: &Path) -> Result<(), LinkError> {
    hardlink_renamed_with(matched, target, |source, destination| {
        fs::hard_link(source, destination)
    })
}

fn hardlink_renamed_with(
    matched: &TorrentMatch,
    target: &Path,
    mut link: impl FnMut(&Path, &Path) -> io::Result<()>,
) -> Result<(), LinkError> {
    if matched.kind != MatchKind::Renamed || matched.matched.is_empty() {
        return Err(LinkError::NotRenamed(matched.kind));
    }
    let target = normalized_path(target);
    let target = target.as_path();
    let mut paths = HashSet::new();
    let mut folders = HashSet::new();
    for file in &matched.matched {
        if !safe_relative(&file.torrent_path) {
            return Err(LinkError::UnsafePath(file.torrent_path.clone()));
        }
        let key = folder_key(&file.torrent_path);
        if !paths.insert(key.clone()) {
            return Err(LinkError::DuplicatePath(file.torrent_path.clone()));
        }
        let mut rest = key.as_str();
        while let Some((parent, _)) = rest.rsplit_once('/') {
            folders.insert(parent.to_owned());
            rest = parent;
        }
    }
    if let Some(key) = paths.iter().find(|key| folders.contains(*key)) {
        return Err(LinkError::UnsafePath(key.clone()));
    }
    let target_existed = match fs::symlink_metadata(target) {
        Ok(metadata) => {
            if !metadata.is_dir() || metadata.file_type().is_symlink() {
                return Err(LinkError::InvalidTarget(target.to_path_buf()));
            }
            let mut entries = fs::read_dir(target).map_err(|error| LinkError::Io {
                source: None,
                target: target.to_path_buf(),
                error,
            })?;
            if entries.next().is_some() {
                return Err(LinkError::InvalidTarget(target.to_path_buf()));
            }
            true
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => {
            return Err(LinkError::Io {
                source: None,
                target: target.to_path_buf(),
                error,
            });
        }
    };
    let canonical_sources: Vec<PathBuf> = matched
        .matched
        .iter()
        .filter_map(|file| {
            file.source
                .parent()
                .and_then(|parent| fs::canonicalize(parent).ok())
        })
        .collect();
    if canonical_sources.len() == matched.matched.len()
        && let Some(source_root) = common_ancestor(&canonical_sources)
    {
        let resolved_target = path_through_existing_ancestor(target);
        if is_inside(&resolved_target, &source_root)
            && !is_under_cross_seed_folder(&resolved_target, &source_root)
        {
            return Err(LinkError::TargetInsideSource(target.to_path_buf()));
        }
    }
    let target_device = device_of_nearest(target);
    for file in &matched.matched {
        let metadata = fs::symlink_metadata(&file.source).map_err(|error| LinkError::Io {
            source: Some(file.source.clone()),
            target: target.to_path_buf(),
            error,
        })?;
        if metadata.file_type().is_symlink() {
            return Err(LinkError::Io {
                source: Some(file.source.clone()),
                target: target.to_path_buf(),
                error: io::Error::new(io::ErrorKind::InvalidInput, "the source is a symbolic link"),
            });
        }
        if !metadata.is_file() {
            return Err(LinkError::Io {
                source: Some(file.source.clone()),
                target: target.to_path_buf(),
                error: io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "the source is not a regular file",
                ),
            });
        }
        if let (Some(target_device), Some(source_device)) =
            (&target_device, device_of(&file.source))
            && target_device != &source_device
        {
            return Err(LinkError::CrossDevice {
                source: file.source.clone(),
                target: target.to_path_buf(),
            });
        }
    }
    let mut created_dirs = Vec::new();
    if !target_existed {
        create_dir_all_tracked(target, &mut created_dirs).map_err(|error| LinkError::Io {
            source: None,
            target: target.to_path_buf(),
            error,
        })?;
    }
    let mut created_files = Vec::new();
    let result = (|| -> Result<(), LinkError> {
        for file in &matched.matched {
            let destination = target.join(relative_path(&file.torrent_path)?);
            if let Some(parent) = destination.parent()
                && parent != target
            {
                create_dir_all_tracked(parent, &mut created_dirs).map_err(|error| {
                    LinkError::Io {
                        source: None,
                        target: parent.to_path_buf(),
                        error,
                    }
                })?;
            }
            if fs::symlink_metadata(&destination).is_ok() {
                return Err(LinkError::DestinationExists(destination));
            }
            match link(&file.source, &destination) {
                Ok(()) => created_files.push(destination),
                Err(error) if is_cross_device(&error) => {
                    return Err(LinkError::CrossDevice {
                        source: file.source.clone(),
                        target: destination,
                    });
                }
                Err(error) => {
                    return Err(LinkError::Io {
                        source: Some(file.source.clone()),
                        target: destination,
                        error,
                    });
                }
            }
        }
        Ok(())
    })();
    if let Err(error) = result {
        cleanup_target(&created_files, &created_dirs);
        return Err(error);
    }
    Ok(())
}

fn relative_path(path: &str) -> Result<PathBuf, LinkError> {
    if !safe_relative(path) {
        return Err(LinkError::UnsafePath(path.to_owned()));
    }
    let mut out = PathBuf::new();
    for part in path.split('/') {
        out.push(part);
    }
    Ok(out)
}

fn path_through_existing_ancestor(path: &Path) -> PathBuf {
    let mut probe = path.to_path_buf();
    let mut missing = Vec::new();
    loop {
        if let Ok(canonical) = fs::canonicalize(&probe) {
            let mut resolved = canonical;
            for part in missing.iter().rev() {
                resolved.push(part);
            }
            return resolved;
        }
        let Some(name) = probe.file_name().map(std::ffi::OsStr::to_os_string) else {
            return path.to_path_buf();
        };
        missing.push(name);
        if !probe.pop() {
            return path.to_path_buf();
        }
    }
}

fn common_ancestor(paths: &[PathBuf]) -> Option<PathBuf> {
    let first = paths.first()?;
    let mut common: Vec<std::path::Component<'_>> = first.components().collect();
    for path in &paths[1..] {
        let components: Vec<_> = path.components().collect();
        let shared = common
            .iter()
            .zip(&components)
            .take_while(|(left, right)| left == right)
            .count();
        common.truncate(shared);
    }
    Some(common.iter().collect())
}

fn is_inside(path: &Path, ancestor: &Path) -> bool {
    path.starts_with(ancestor)
}

/// A `.cross-seed` folder below a source folder holds cross-seed links for a
/// single-file source and is allowed there; other subfolders of the source
/// are refused.
fn is_under_cross_seed_folder(target: &Path, source_root: &Path) -> bool {
    target
        .strip_prefix(source_root)
        .ok()
        .and_then(|relative| relative.components().next())
        .is_some_and(|component| component.as_os_str() == ".cross-seed")
}

fn create_dir_all_tracked(path: &Path, created: &mut Vec<PathBuf>) -> io::Result<()> {
    let mut missing = Vec::new();
    let mut probe = path.to_path_buf();
    loop {
        match fs::symlink_metadata(&probe) {
            Ok(metadata) => {
                if metadata.is_dir() {
                    break;
                }
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("{} is not a folder", probe.display()),
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                missing.push(probe.clone());
                if !probe.pop() {
                    break;
                }
            }
            Err(error) => return Err(error),
        }
    }
    for dir in missing.iter().rev() {
        fs::create_dir(dir)?;
        created.push(dir.clone());
    }
    Ok(())
}

fn cleanup_target(created_files: &[PathBuf], created_dirs: &[PathBuf]) {
    for path in created_files.iter().rev() {
        let _ = fs::remove_file(path);
    }
    for dir in created_dirs.iter().rev() {
        let _ = fs::remove_dir(dir);
    }
}

#[cfg(unix)]
const CROSS_DEVICE_ERROR: i32 = 18;
#[cfg(windows)]
const CROSS_DEVICE_ERROR: i32 = 17;

fn is_cross_device(error: &io::Error) -> bool {
    error.raw_os_error() == Some(CROSS_DEVICE_ERROR)
}

#[cfg(unix)]
type DeviceKey = u64;
#[cfg(windows)]
type DeviceKey = String;

#[cfg(unix)]
fn device_of(path: &Path) -> Option<DeviceKey> {
    use std::os::unix::fs::MetadataExt;
    fs::metadata(path).ok().map(|metadata| metadata.dev())
}

#[cfg(windows)]
fn device_of(path: &Path) -> Option<DeviceKey> {
    use std::path::Component;
    let canonical = fs::canonicalize(path).ok()?;
    match canonical.components().next()? {
        Component::Prefix(prefix) => Some(prefix.as_os_str().to_string_lossy().to_lowercase()),
        _ => None,
    }
}

fn device_of_nearest(path: &Path) -> Option<DeviceKey> {
    let mut probe = path.to_path_buf();
    loop {
        if let Some(device) = device_of(&probe) {
            return Some(device);
        }
        if !probe.pop() {
            return None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::torrent::TorrentFile;

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new() -> Self {
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "unseenarr-torrent-match-{}-{id}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn write_file(root: &Path, relative: &str, bytes: &[u8]) {
        let path = root.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, bytes).unwrap();
    }

    fn file(path: &str, size: u64) -> TorrentFile {
        TorrentFile {
            path: path.to_owned(),
            size,
        }
    }

    fn meta(files: Vec<TorrentFile>) -> TorrentMeta {
        let total_size = files.iter().map(|file| file.size).sum();
        TorrentMeta {
            info_hash: "0".repeat(40),
            name: "Pack".to_owned(),
            piece_size: 16384,
            single_file: files.len() == 1,
            total_size,
            files,
        }
    }

    #[test]
    fn single_file_matches_exactly_or_by_renamed_path() {
        let exact_dir = TempDir::new();
        write_file(exact_dir.path(), "Movie.mkv", &[7u8; 1000]);
        let torrent = meta(vec![file("Movie.mkv", 1000)]);
        let exact = match_torrent(&torrent, exact_dir.path()).unwrap();
        assert_eq!(exact.kind, MatchKind::Exact);
        assert!(exact.can_continue());
        assert!(exact.unmatched.is_empty());
        assert_eq!(exact.matched.len(), 1);
        assert!(exact.matched[0].exact);
        assert_eq!(exact.matched[0].torrent_path, "Movie.mkv");
        assert_eq!(exact.matched[0].source_path, "Movie.mkv");

        let renamed_dir = TempDir::new();
        write_file(renamed_dir.path(), "other.name.mkv", &[7u8; 1000]);
        let renamed = match_torrent(&torrent, renamed_dir.path()).unwrap();
        assert_eq!(renamed.kind, MatchKind::Renamed);
        assert!(renamed.can_continue());
        assert!(renamed.unmatched.is_empty());
        assert_eq!(renamed.matched.len(), 1);
        assert!(!renamed.matched[0].exact);
        assert_eq!(renamed.matched[0].torrent_path, "Movie.mkv");
        assert_eq!(renamed.matched[0].source_path, "other.name.mkv");

        let as_file = match_torrent(&torrent, &renamed_dir.path().join("other.name.mkv")).unwrap();
        assert_eq!(as_file.kind, MatchKind::Renamed);
        assert_eq!(as_file.matched[0].source_path, "other.name.mkv");
    }

    #[test]
    fn single_file_that_is_missing_or_has_another_size_is_no_match() {
        let empty_dir = TempDir::new();
        let torrent = meta(vec![file("Movie.mkv", 1000)]);
        let missing = match_torrent(&torrent, empty_dir.path()).unwrap();
        assert_eq!(missing.kind, MatchKind::NoMatch);
        assert!(!missing.can_continue());
        assert!(missing.matched.is_empty());
        assert_eq!(
            missing.unmatched,
            [UnmatchedFile {
                path: "Movie.mkv".to_owned(),
                size: 1000
            }]
        );

        let wrong_size_dir = TempDir::new();
        write_file(wrong_size_dir.path(), "Movie.mkv", &[7u8; 999]);
        let wrong_size = match_torrent(&torrent, wrong_size_dir.path()).unwrap();
        assert_eq!(wrong_size.kind, MatchKind::NoMatch);
        assert!(wrong_size.matched.is_empty());
    }

    #[test]
    fn multi_file_movie_matches_exactly_or_renamed_and_ignores_extra_files() {
        let torrent = meta(vec![
            file("Movie.mkv", 1000),
            file("Sample/sample.mkv", 100),
            file("Movie.nfo", 50),
            file("Movie.en.srt", 30),
        ]);
        let exact_dir = TempDir::new();
        write_file(exact_dir.path(), "Movie.mkv", &[1u8; 1000]);
        write_file(exact_dir.path(), "Sample/sample.mkv", &[2u8; 100]);
        write_file(exact_dir.path(), "Movie.nfo", &[3u8; 50]);
        write_file(exact_dir.path(), "Movie.en.srt", &[4u8; 30]);
        write_file(exact_dir.path(), "extra.txt", b"ignored");
        let exact = match_torrent(&torrent, exact_dir.path()).unwrap();
        assert_eq!(exact.kind, MatchKind::Exact);
        assert_eq!(exact.matched.len(), 4);
        assert!(exact.matched.iter().all(|file| file.exact));
        assert!(exact.unmatched.is_empty());

        let renamed_dir = TempDir::new();
        write_file(renamed_dir.path(), "Release/Movie.1080p.mkv", &[1u8; 1000]);
        write_file(renamed_dir.path(), "Release/Sample/sample.mkv", &[2u8; 100]);
        write_file(renamed_dir.path(), "Release/Movie.1080p.nfo", &[3u8; 50]);
        write_file(renamed_dir.path(), "Release/Movie.1080p.en.srt", &[4u8; 30]);
        let renamed = match_torrent(&torrent, renamed_dir.path()).unwrap();
        assert_eq!(renamed.kind, MatchKind::Renamed);
        assert_eq!(renamed.matched.len(), 4);
        assert!(renamed.unmatched.is_empty());
        let source_of = |torrent_path: &str| {
            renamed
                .matched
                .iter()
                .find(|file| file.torrent_path == torrent_path)
                .unwrap()
                .source_path
                .as_str()
        };
        assert_eq!(source_of("Movie.mkv"), "Release/Movie.1080p.mkv");
        assert_eq!(source_of("Sample/sample.mkv"), "Release/Sample/sample.mkv");
        assert_eq!(source_of("Movie.nfo"), "Release/Movie.1080p.nfo");
        assert_eq!(source_of("Movie.en.srt"), "Release/Movie.1080p.en.srt");
    }

    #[test]
    fn a_missing_sample_or_nfo_or_subtitle_gives_a_partial_match() {
        let torrent = meta(vec![
            file("Movie.mkv", 1000),
            file("Sample/sample.mkv", 100),
            file("Movie.nfo", 50),
            file("Movie.en.srt", 30),
        ]);
        let all = [
            ("Movie.mkv", 1u8, 1000usize),
            ("Sample/sample.mkv", 2, 100),
            ("Movie.nfo", 3, 50),
            ("Movie.en.srt", 4, 30),
        ];
        for missing in ["Sample/sample.mkv", "Movie.nfo", "Movie.en.srt"] {
            let dir = TempDir::new();
            for (path, fill, size) in all {
                if path != missing {
                    write_file(dir.path(), path, &vec![fill; size]);
                }
            }
            let found = match_torrent(&torrent, dir.path()).unwrap();
            assert_eq!(found.kind, MatchKind::Partial, "{missing}");
            assert!(!found.can_continue(), "{missing}");
            assert_eq!(found.matched.len(), 3, "{missing}");
            assert_eq!(found.unmatched.len(), 1, "{missing}");
            assert_eq!(found.unmatched[0].path, missing);
        }
    }

    #[test]
    fn season_pack_matches_exactly_by_renamed_names_and_partially_when_an_episode_is_missing() {
        let torrent = meta(vec![
            file("Season 1/Show.S01E01.mkv", 1000),
            file("Season 1/Show.S01E02.mkv", 1200),
            file("Season 1/Show.S01E03.mkv", 1400),
            file("Show.S01.nfo", 100),
        ]);
        let exact_dir = TempDir::new();
        write_file(exact_dir.path(), "Season 1/Show.S01E01.mkv", &[1u8; 1000]);
        write_file(exact_dir.path(), "Season 1/Show.S01E02.mkv", &[2u8; 1200]);
        write_file(exact_dir.path(), "Season 1/Show.S01E03.mkv", &[3u8; 1400]);
        write_file(exact_dir.path(), "Show.S01.nfo", &[4u8; 100]);
        let exact = match_torrent(&torrent, exact_dir.path()).unwrap();
        assert_eq!(exact.kind, MatchKind::Exact);
        assert_eq!(exact.matched.len(), 4);

        let renamed_dir = TempDir::new();
        write_file(
            renamed_dir.path(),
            "Season 1/Show - S01E01 - Pilot WEBDL-1080p.mkv",
            &[1u8; 1000],
        );
        write_file(
            renamed_dir.path(),
            "Season 1/Show - S01E02 - Second WEBDL-1080p.mkv",
            &[2u8; 1200],
        );
        write_file(
            renamed_dir.path(),
            "Season 01/Show - S01E03 - Third WEBDL-1080p.mkv",
            &[3u8; 1400],
        );
        write_file(renamed_dir.path(), "Show - S01.nfo", &[4u8; 100]);
        let renamed = match_torrent(&torrent, renamed_dir.path()).unwrap();
        assert_eq!(renamed.kind, MatchKind::Renamed);
        assert_eq!(renamed.matched.len(), 4);
        assert!(renamed.unmatched.is_empty());
        let source_of = |torrent_path: &str| {
            renamed
                .matched
                .iter()
                .find(|file| file.torrent_path == torrent_path)
                .unwrap()
                .source_path
                .as_str()
        };
        assert_eq!(
            source_of("Season 1/Show.S01E01.mkv"),
            "Season 1/Show - S01E01 - Pilot WEBDL-1080p.mkv"
        );
        assert_eq!(source_of("Show.S01.nfo"), "Show - S01.nfo");

        let partial_dir = TempDir::new();
        write_file(partial_dir.path(), "Season 1/Show.S01E01.mkv", &[1u8; 1000]);
        write_file(partial_dir.path(), "Season 1/Show.S01E03.mkv", &[3u8; 1400]);
        write_file(partial_dir.path(), "Show.S01.nfo", &[4u8; 100]);
        let partial = match_torrent(&torrent, partial_dir.path()).unwrap();
        assert_eq!(partial.kind, MatchKind::Partial);
        assert!(!partial.can_continue());
        assert_eq!(partial.unmatched.len(), 1);
        assert_eq!(partial.unmatched[0].path, "Season 1/Show.S01E02.mkv");
    }

    #[test]
    fn equal_size_files_pair_by_their_file_name_first() {
        let torrent = meta(vec![file("a/one.mkv", 100), file("b/two.mkv", 100)]);
        let dir = TempDir::new();
        write_file(dir.path(), "x/two.mkv", &[1u8; 100]);
        write_file(dir.path(), "y/one.mkv", &[2u8; 100]);
        let found = match_torrent(&torrent, dir.path()).unwrap();
        assert_eq!(found.kind, MatchKind::Renamed);
        let source_of = |torrent_path: &str| {
            found
                .matched
                .iter()
                .find(|file| file.torrent_path == torrent_path)
                .unwrap()
                .source_path
                .as_str()
        };
        assert_eq!(source_of("a/one.mkv"), "y/one.mkv");
        assert_eq!(source_of("b/two.mkv"), "x/two.mkv");
    }

    #[test]
    fn unsafe_or_invalid_torrents_are_refused() {
        let dir = TempDir::new();
        let unsafe_path = meta(vec![file("../evil.mkv", 10)]);
        assert!(matches!(
            match_torrent(&unsafe_path, dir.path()),
            Err(MatchError::UnsafePath(path)) if path == "../evil.mkv"
        ));
        let unsafe_name = TorrentMeta {
            name: "../Pack".to_owned(),
            ..meta(vec![file("Movie.mkv", 10)])
        };
        assert!(matches!(
            match_torrent(&unsafe_name, dir.path()),
            Err(MatchError::UnsafePath(path)) if path == "../Pack"
        ));
        let empty = meta(Vec::new());
        assert!(matches!(
            match_torrent(&empty, dir.path()),
            Err(MatchError::EmptyTorrent)
        ));
        let duplicate = meta(vec![file("Movie.mkv", 10), file("Movie.mkv", 20)]);
        assert!(matches!(
            match_torrent(&duplicate, dir.path()),
            Err(MatchError::DuplicatePath(path)) if path == "Movie.mkv"
        ));
        let torrent = meta(vec![file("Movie.mkv", 10)]);
        assert!(matches!(
            match_torrent(&torrent, &dir.path().join("missing")),
            Err(MatchError::SourceNotFound(_))
        ));
    }

    #[test]
    fn renamed_files_are_hardlinked_into_a_separate_folder() {
        let root = TempDir::new();
        let source = root.path().join("source");
        fs::create_dir_all(&source).unwrap();
        write_file(&source, "old.mkv", &[1u8; 1000]);
        write_file(&source, "Sample/old.sample.mkv", &[2u8; 100]);
        let torrent = meta(vec![
            file("Movie.mkv", 1000),
            file("Sample/sample.mkv", 100),
        ]);
        let found = match_torrent(&torrent, &source).unwrap();
        assert_eq!(found.kind, MatchKind::Renamed);
        let target = root.path().join("links");
        hardlink_renamed(&found, &target).unwrap();

        assert_eq!(fs::read(target.join("Movie.mkv")).unwrap(), vec![1u8; 1000]);
        assert_eq!(
            fs::read(target.join("Sample/sample.mkv")).unwrap(),
            vec![2u8; 100]
        );
        assert_eq!(fs::read(source.join("old.mkv")).unwrap(), vec![1u8; 1000]);
        assert_eq!(
            fs::read(source.join("Sample/old.sample.mkv")).unwrap(),
            vec![2u8; 100]
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let source_meta = fs::metadata(source.join("old.mkv")).unwrap();
            let target_meta = fs::metadata(target.join("Movie.mkv")).unwrap();
            assert_eq!(source_meta.dev(), target_meta.dev());
            assert_eq!(source_meta.ino(), target_meta.ino());
        }
    }

    #[test]
    fn an_existing_empty_target_folder_is_allowed() {
        let root = TempDir::new();
        let source = root.path().join("source");
        write_file(&source, "old.mkv", &[1u8; 100]);
        let found = match_torrent(&meta(vec![file("Movie.mkv", 100)]), &source).unwrap();
        let target = root.path().join("links");
        fs::create_dir_all(&target).unwrap();
        hardlink_renamed(&found, &target).unwrap();
        assert_eq!(fs::read(target.join("Movie.mkv")).unwrap(), vec![1u8; 100]);
    }

    #[test]
    fn exact_partial_and_no_match_are_not_hardlinked() {
        let root = TempDir::new();
        let source = root.path().join("source");
        write_file(&source, "Movie.mkv", &[1u8; 100]);
        let exact = match_torrent(&meta(vec![file("Movie.mkv", 100)]), &source).unwrap();
        assert_eq!(exact.kind, MatchKind::Exact);
        let target = root.path().join("links-exact");
        assert!(matches!(
            hardlink_renamed(&exact, &target),
            Err(LinkError::NotRenamed(MatchKind::Exact))
        ));
        assert!(!target.exists());

        let partial = match_torrent(
            &meta(vec![file("Movie.mkv", 100), file("Movie.nfo", 10)]),
            &source,
        )
        .unwrap();
        assert_eq!(partial.kind, MatchKind::Partial);
        let target = root.path().join("links-partial");
        assert!(matches!(
            hardlink_renamed(&partial, &target),
            Err(LinkError::NotRenamed(MatchKind::Partial))
        ));
        assert!(!target.exists());

        let none = match_torrent(&meta(vec![file("Movie.mkv", 999)]), &source).unwrap();
        assert_eq!(none.kind, MatchKind::NoMatch);
        let target = root.path().join("links-none");
        assert!(matches!(
            hardlink_renamed(&none, &target),
            Err(LinkError::NotRenamed(MatchKind::NoMatch))
        ));
        assert!(!target.exists());
    }

    #[test]
    fn a_target_that_is_not_empty_or_not_a_folder_is_refused() {
        let root = TempDir::new();
        let source = root.path().join("source");
        write_file(&source, "old.mkv", &[1u8; 100]);
        let found = match_torrent(&meta(vec![file("Movie.mkv", 100)]), &source).unwrap();

        let not_empty = root.path().join("not-empty");
        write_file(&not_empty, "existing.txt", b"keep");
        assert!(matches!(
            hardlink_renamed(&found, &not_empty),
            Err(LinkError::InvalidTarget(_))
        ));
        assert_eq!(fs::read(not_empty.join("existing.txt")).unwrap(), b"keep");
        assert!(!not_empty.join("Movie.mkv").exists());

        let is_file = root.path().join("file-target");
        fs::write(&is_file, b"keep").unwrap();
        assert!(matches!(
            hardlink_renamed(&found, &is_file),
            Err(LinkError::InvalidTarget(_))
        ));
        assert_eq!(fs::read(&is_file).unwrap(), b"keep");
    }

    #[test]
    fn an_unsafe_path_is_refused_and_nothing_is_linked() {
        let root = TempDir::new();
        let source = root.path().join("source");
        write_file(&source, "old.mkv", &[1u8; 100]);
        let found = TorrentMatch {
            kind: MatchKind::Renamed,
            matched: vec![MatchedFile {
                torrent_path: "../evil.mkv".to_owned(),
                source: source.join("old.mkv"),
                source_path: "old.mkv".to_owned(),
                size: 100,
                exact: false,
            }],
            unmatched: Vec::new(),
        };
        let target = root.path().join("links");
        assert!(matches!(
            hardlink_renamed(&found, &target),
            Err(LinkError::UnsafePath(path)) if path == "../evil.mkv"
        ));
        assert!(!target.exists());
        assert!(!root.path().join("evil.mkv").exists());
    }

    #[test]
    fn a_cross_device_link_fails_clearly_and_leaves_nothing_behind() {
        let root = TempDir::new();
        let source = root.path().join("source");
        write_file(&source, "old-a.mkv", &[1u8; 100]);
        write_file(&source, "old-b.mkv", &[2u8; 200]);
        let found =
            match_torrent(&meta(vec![file("a.mkv", 100), file("b.mkv", 200)]), &source).unwrap();
        assert_eq!(found.kind, MatchKind::Renamed);
        let target = root.path().join("links");
        let mut calls = 0;
        let result = hardlink_renamed_with(&found, &target, |source, destination| {
            calls += 1;
            if calls == 2 {
                return Err(io::Error::from_raw_os_error(CROSS_DEVICE_ERROR));
            }
            fs::hard_link(source, destination)
        });
        let error = match result {
            Err(error) => error,
            Ok(()) => panic!("expected a cross-device failure"),
        };
        assert!(matches!(error, LinkError::CrossDevice { .. }));
        assert!(error.to_string().contains("different filesystems"));
        assert!(!target.exists(), "the created folder must be removed");
        assert_eq!(fs::read(source.join("old-a.mkv")).unwrap(), vec![1u8; 100]);
        assert_eq!(fs::read(source.join("old-b.mkv")).unwrap(), vec![2u8; 200]);

        let existing_target = root.path().join("existing-empty");
        fs::create_dir_all(&existing_target).unwrap();
        let error = hardlink_renamed_with(&found, &existing_target, |_, _| {
            Err(io::Error::from_raw_os_error(CROSS_DEVICE_ERROR))
        })
        .unwrap_err();
        assert!(matches!(error, LinkError::CrossDevice { .. }));
        assert!(existing_target.exists());
        assert_eq!(fs::read_dir(&existing_target).unwrap().count(), 0);
    }

    #[test]
    fn ambiguous_same_size_files_are_not_paired_or_reported_renamed() {
        let torrent = meta(vec![file("a/one.mkv", 100), file("b/two.mkv", 100)]);
        let dir = TempDir::new();
        write_file(dir.path(), "x/other.mkv", &[1u8; 100]);
        write_file(dir.path(), "y/another.mkv", &[2u8; 100]);
        let found = match_torrent(&torrent, dir.path()).unwrap();
        assert_eq!(found.kind, MatchKind::NoMatch);
        assert!(!found.can_continue());
        assert!(found.matched.is_empty());
        assert_eq!(found.unmatched.len(), 2);

        let dir = TempDir::new();
        write_file(dir.path(), "other.mkv", &[1u8; 100]);
        write_file(dir.path(), "another.mkv", &[2u8; 100]);
        let single = meta(vec![file("Movie.mkv", 100)]);
        let found = match_torrent(&single, dir.path()).unwrap();
        assert_eq!(found.kind, MatchKind::NoMatch);
        assert!(found.matched.is_empty());
    }

    #[test]
    fn duplicate_prefix_and_exact_checks_ignore_case() {
        let duplicate = meta(vec![file("Movie.mkv", 10), file("movie.mkv", 20)]);
        let dir = TempDir::new();
        assert!(matches!(
            match_torrent(&duplicate, dir.path()),
            Err(MatchError::DuplicatePath(path)) if path == "movie.mkv"
        ));
        let collision = meta(vec![file("Pack", 10), file("pack/ep.mkv", 20)]);
        assert!(matches!(
            match_torrent(&collision, dir.path()),
            Err(MatchError::PathCollision(_))
        ));

        write_file(dir.path(), "movie.mkv", &[1u8; 100]);
        let found = match_torrent(&meta(vec![file("Movie.mkv", 100)]), dir.path()).unwrap();
        assert_eq!(found.kind, MatchKind::Exact);
        assert!(found.matched[0].exact);
        assert_eq!(found.matched[0].source_path, "movie.mkv");
    }

    #[test]
    fn no_match_displays_as_no_match() {
        assert_eq!(MatchKind::Exact.to_string(), "exact");
        assert_eq!(MatchKind::Renamed.to_string(), "renamed");
        assert_eq!(MatchKind::Partial.to_string(), "partial");
        assert_eq!(MatchKind::NoMatch.to_string(), "no match");
    }

    #[test]
    fn a_target_inside_the_source_folder_is_refused() {
        let root = TempDir::new();
        let source = root.path().join("source");
        write_file(&source, "old.mkv", &[1u8; 100]);
        let found = match_torrent(&meta(vec![file("Movie.mkv", 100)]), &source).unwrap();
        let target = source.join("links");
        assert!(matches!(
            hardlink_renamed(&found, &target),
            Err(LinkError::TargetInsideSource(_))
        ));
        assert!(!target.exists());
    }

    #[test]
    fn a_cross_seed_folder_below_a_single_file_source_is_allowed() {
        let root = TempDir::new();
        let source = root.path().join("downloads");
        write_file(&source, "old.mkv", &[1u8; 100]);
        let found =
            match_torrent(&meta(vec![file("Movie.mkv", 100)]), &source.join("old.mkv")).unwrap();
        let target = source.join(".cross-seed").join("hash");
        assert!(hardlink_renamed(&found, &target).is_ok());
        assert!(target.join("Movie.mkv").is_file());
    }

    #[test]
    fn rollback_removes_only_folders_it_created() {
        let root = TempDir::new();
        let source = root.path().join("source");
        write_file(&source, "old-a.mkv", &[1u8; 100]);
        write_file(&source, "old-b.mkv", &[2u8; 200]);
        let found =
            match_torrent(&meta(vec![file("a.mkv", 100), file("b.mkv", 200)]), &source).unwrap();
        let target = root.path().join("new-parent").join("links");
        let mut calls = 0;
        let result = hardlink_renamed_with(&found, &target, |source, destination| {
            calls += 1;
            if calls == 2 {
                return Err(io::Error::from_raw_os_error(CROSS_DEVICE_ERROR));
            }
            fs::hard_link(source, destination)
        });
        assert!(matches!(result, Err(LinkError::CrossDevice { .. })));
        assert!(!root.path().join("new-parent").exists());

        let parent = root.path().join("existing-parent");
        fs::create_dir_all(&parent).unwrap();
        let keep = parent.join("keep-empty");
        fs::create_dir_all(&keep).unwrap();
        let target = parent.join("links");
        let result = hardlink_renamed_with(&found, &target, |_, _| {
            Err(io::Error::from_raw_os_error(CROSS_DEVICE_ERROR))
        });
        assert!(matches!(result, Err(LinkError::CrossDevice { .. })));
        assert!(!target.exists());
        assert!(keep.exists());
        assert!(parent.exists());
    }

    #[test]
    fn a_failed_link_removes_created_subfolders() {
        let root = TempDir::new();
        let source = root.path().join("source");
        write_file(&source, "old.mkv", &[1u8; 100]);
        write_file(&source, "sub/old.sample.mkv", &[2u8; 200]);
        let found = match_torrent(
            &meta(vec![file("Movie.mkv", 100), file("Sample/sample.mkv", 200)]),
            &source,
        )
        .unwrap();
        let target = root.path().join("links");
        let mut calls = 0;
        let result = hardlink_renamed_with(&found, &target, |source, destination| {
            calls += 1;
            if calls == 2 {
                return Err(io::Error::from_raw_os_error(CROSS_DEVICE_ERROR));
            }
            fs::hard_link(source, destination)
        });
        assert!(matches!(result, Err(LinkError::CrossDevice { .. })));
        assert!(!target.exists());
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_sources_and_a_trailing_slash_target_are_refused() {
        use std::os::unix::fs::symlink;

        let root = TempDir::new();
        let outside = root.path().join("outside.mkv");
        fs::write(&outside, [1u8; 100]).unwrap();
        let torrent = meta(vec![file("Movie.mkv", 100)]);

        let source_link = root.path().join("source-link.mkv");
        symlink(&outside, &source_link).unwrap();
        assert!(matches!(
            match_torrent(&torrent, &source_link),
            Err(MatchError::SourceSymlink(_))
        ));

        let source_dir = root.path().join("source");
        fs::create_dir_all(&source_dir).unwrap();
        symlink(&outside, source_dir.join("Movie.mkv")).unwrap();
        let found = match_torrent(&torrent, &source_dir).unwrap();
        assert_eq!(found.kind, MatchKind::NoMatch);

        let link_source_dir = root.path().join("link-source");
        fs::create_dir_all(&link_source_dir).unwrap();
        let linked_file = link_source_dir.join("old.mkv");
        symlink(&outside, &linked_file).unwrap();
        let manual = TorrentMatch {
            kind: MatchKind::Renamed,
            matched: vec![MatchedFile {
                torrent_path: "Movie.mkv".to_owned(),
                source: linked_file,
                source_path: "old.mkv".to_owned(),
                size: 100,
                exact: false,
            }],
            unmatched: Vec::new(),
        };
        let target = root.path().join("links");
        assert!(matches!(
            hardlink_renamed(&manual, &target),
            Err(LinkError::Io { .. })
        ));
        assert!(!target.exists());

        let real_source = root.path().join("real-source");
        write_file(&real_source, "old.mkv", &[1u8; 100]);
        let found = match_torrent(&torrent, &real_source).unwrap();
        let real_target = root.path().join("real-target");
        fs::create_dir_all(&real_target).unwrap();
        let symlinked_target = root.path().join("target-link");
        symlink(&real_target, &symlinked_target).unwrap();
        let trailing = PathBuf::from(format!("{}/", symlinked_target.display()));
        assert!(matches!(
            hardlink_renamed(&found, &trailing),
            Err(LinkError::InvalidTarget(_))
        ));
        assert_eq!(fs::read_dir(&real_target).unwrap().count(), 0);
    }
}
