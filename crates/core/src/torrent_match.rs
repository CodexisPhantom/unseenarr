//! Matching a torrent to files that already exist and hardlinking renamed
//! files into a separate folder (docs/09-filesystem.md).
//!
//! A torrent is compared with a completed download or library folder by size
//! and relative path. An exact match needs no links. A renamed match finds
//! every file by size under another path and hardlinks the files into a
//! separate folder in the torrent's layout. Partial and empty matches are
//! refused. Hardlinks never cross filesystems and no file is copied.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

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
            Self::NoMatch => "none",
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
    let mut seen = HashSet::new();
    for file in &torrent.files {
        if !safe_relative(&file.path) {
            return Err(MatchError::UnsafePath(file.path.clone()));
        }
        if !seen.insert(file.path.as_str()) {
            return Err(MatchError::DuplicatePath(file.path.clone()));
        }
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
        by_path.insert(entry.relative.as_str(), index);
    }
    let mut matched: Vec<Option<MatchedFile>> = torrent.files.iter().map(|_| None).collect();
    let mut used = vec![false; entries.len()];
    for (index, file) in torrent.files.iter().enumerate() {
        if let Some(&source_index) = by_path.get(file.path.as_str()) {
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
    for (size, mut torrent_indices) in torrent_groups {
        let Some(mut source_indices) = source_groups.remove(&size) else {
            continue;
        };
        let mut position = 0;
        while position < torrent_indices.len() {
            let torrent_index = torrent_indices[position];
            let basename = base_name(&torrent.files[torrent_index].path);
            let candidates: Vec<usize> = source_indices
                .iter()
                .copied()
                .filter(|&source_index| base_name(&entries[source_index].relative) == basename)
                .collect();
            if candidates.len() == 1 {
                let source_index = candidates[0];
                matched[torrent_index] = Some(renamed_match(
                    &torrent.files[torrent_index],
                    &entries[source_index],
                ));
                source_indices.retain(|&index| index != source_index);
                torrent_indices.remove(position);
            } else {
                position += 1;
            }
        }
        torrent_indices
            .sort_by(|&left, &right| torrent.files[left].path.cmp(&torrent.files[right].path));
        source_indices
            .sort_by(|&left, &right| entries[left].relative.cmp(&entries[right].relative));
        for (torrent_index, source_index) in torrent_indices.into_iter().zip(source_indices) {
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

fn scan_source(source: &Path) -> Result<Vec<SourceEntry>, MatchError> {
    let metadata = match fs::metadata(source) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(MatchError::SourceNotFound(source.to_path_buf()));
        }
        Err(error) => {
            return Err(MatchError::Io {
                path: source.to_path_buf(),
                error,
            });
        }
    };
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
            path: source.to_path_buf(),
        }]);
    }
    if !metadata.is_dir() {
        return Err(MatchError::SourceUnsupported(source.to_path_buf()));
    }
    let mut entries = Vec::new();
    walk_source(source, &mut Vec::new(), &mut entries)?;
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
/// `target` must not exist or must be an empty folder. Existing files in the
/// source folder are never changed. A source file on another filesystem than
/// `target` fails before any link is made, and no file is copied.
///
/// # Errors
/// Returns an error when the match is not renamed, a path is unsafe, the
/// target is not empty or absent, a source and target are on different
/// filesystems, or a filesystem call fails. A failed call removes the links
/// it made.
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
    let mut paths = HashSet::new();
    for file in &matched.matched {
        if !safe_relative(&file.torrent_path) {
            return Err(LinkError::UnsafePath(file.torrent_path.clone()));
        }
        if !paths.insert(file.torrent_path.as_str()) {
            return Err(LinkError::DuplicatePath(file.torrent_path.clone()));
        }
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
    let target_device = device_of_nearest(target);
    for file in &matched.matched {
        let metadata = fs::metadata(&file.source).map_err(|error| LinkError::Io {
            source: Some(file.source.clone()),
            target: target.to_path_buf(),
            error,
        })?;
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
    if !target_existed {
        fs::create_dir_all(target).map_err(|error| LinkError::Io {
            source: None,
            target: target.to_path_buf(),
            error,
        })?;
    }
    let mut created = Vec::new();
    let result = (|| -> Result<(), LinkError> {
        for file in &matched.matched {
            let destination = target.join(relative_path(&file.torrent_path)?);
            if let Some(parent) = destination.parent()
                && parent != target
            {
                fs::create_dir_all(parent).map_err(|error| LinkError::Io {
                    source: None,
                    target: parent.to_path_buf(),
                    error,
                })?;
            }
            if fs::symlink_metadata(&destination).is_ok() {
                return Err(LinkError::DestinationExists(destination));
            }
            match link(&file.source, &destination) {
                Ok(()) => created.push(destination),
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
        cleanup_target(&created, target, target_existed);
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

fn cleanup_target(created: &[PathBuf], target: &Path, target_existed: bool) {
    for path in created {
        let _ = fs::remove_file(path);
    }
    if target_existed {
        if let Ok(entries) = fs::read_dir(target) {
            for entry in entries.flatten() {
                if entry.file_type().is_ok_and(|file_type| file_type.is_dir()) {
                    remove_empty_tree(&entry.path());
                }
            }
        }
    } else {
        remove_empty_tree(target);
    }
}

fn remove_empty_tree(dir: &Path) {
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|file_type| file_type.is_dir()) {
                remove_empty_tree(&entry.path());
            }
        }
    }
    let _ = fs::remove_dir(dir);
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
}
