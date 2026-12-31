//! Reads a `.torrent` file: the info hash, name, piece size and file list.
//!
//! The info hash is the one qBittorrent reports in the `hash` field of
//! `torrents/info`, its TorrentID. A v1 torrent gives the SHA-1 of the
//! bencoded `info` dictionary. A v2 or hybrid torrent gives the first 20 bytes
//! of the SHA-256 of that dictionary, because libtorrent picks the truncated
//! v2 hash as the best hash when a v2 hash exists. The result is lower case
//! hex and always 40 characters long.
//!
//! Paths are relative to the torrent's root content folder and use `/`
//! between components. A path that could leave that folder, or a component
//! that is invalid on Windows, is refused on every platform. BEP 47 padding
//! files are skipped, a v2 torrent uses its file tree, and file count and
//! path size are capped.

use std::collections::HashSet;
use std::fmt;
use std::path::Component;

use sha1::Sha1;
use sha2::{Digest, Sha256};

use crate::root_folder::folder_key;

const MAX_DEPTH: usize = 64;
const MAX_FILES: usize = 10_000;
const MAX_PATH_BYTES: usize = 4096;
const MAX_TOTAL_PATH_BYTES: usize = 1_048_576;

/// Why a body is not a usable `.torrent` file.
#[derive(Debug, PartialEq, Eq)]
pub enum TorrentError {
    Empty,
    NotBencode,
    Truncated,
    TrailingData,
    TooDeep,
    NoInfo,
    InvalidInfo(&'static str),
    /// A file path could leave the folder the torrent is written to.
    UnsafePath(String),
    /// A file entry in the torrent is malformed.
    InvalidFile(String),
}

impl fmt::Display for TorrentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("the answer is empty"),
            Self::NotBencode => f.write_str("the answer is not a bencoded dictionary"),
            Self::Truncated => f.write_str("the bencoded data is truncated"),
            Self::TrailingData => f.write_str("the bencoded data has trailing bytes"),
            Self::TooDeep => f.write_str("the bencoded data is nested too deeply"),
            Self::NoInfo => f.write_str("the torrent has no info dictionary"),
            Self::InvalidInfo(reason) => write!(f, "invalid torrent info dictionary: {reason}"),
            Self::UnsafePath(path) => write!(f, "torrent path {path:?} leaves the target folder"),
            Self::InvalidFile(reason) => write!(f, "invalid torrent file entry: {reason}"),
        }
    }
}

impl std::error::Error for TorrentError {}

/// One file listed by a torrent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TorrentFile {
    /// Path relative to the torrent's root content folder, with `/` between
    /// components. A single-file torrent's path is its file name.
    pub path: String,
    pub size: u64,
}

/// What Unseenarr reads from a `.torrent` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TorrentMeta {
    /// qBittorrent's TorrentID, lower-case hex.
    pub info_hash: String,
    /// `info.name`: the file name of a single-file torrent or the root folder
    /// name of a multi-file torrent.
    pub name: String,
    /// `info.piece length` in bytes.
    pub piece_size: u64,
    /// Files in torrent order, relative to the torrent's root content folder.
    pub files: Vec<TorrentFile>,
    /// Sum of every file size in bytes.
    pub total_size: u64,
    /// True when the torrent describes a single file.
    pub single_file: bool,
}

/// Reads the name, piece size and file list from a `.torrent`.
///
/// # Errors
/// Returns an error when the bytes are not a usable torrent, have malformed
/// file entries or list a path that could leave the target folder.
pub fn parse(bytes: &[u8]) -> Result<TorrentMeta, TorrentError> {
    let (start, end) = locate_info(bytes)?;
    let info = &bytes[start..end];
    let version = inspect_info(info)?;
    let info_hash = hash_info(info, version);
    parse_info(info, info_hash, version)
}

/// The info hash qBittorrent reports for the torrent in `bytes`.
pub fn info_hash(bytes: &[u8]) -> Result<String, TorrentError> {
    let (start, end) = locate_info(bytes)?;
    let info = &bytes[start..end];
    let version = inspect_info(info)?;
    Ok(hash_info(info, version))
}

fn locate_info(bytes: &[u8]) -> Result<(usize, usize), TorrentError> {
    if bytes.is_empty() {
        return Err(TorrentError::Empty);
    }
    let mut cursor = Cursor { bytes, pos: 0 };
    if cursor.bump() != Some(b'd') {
        return Err(TorrentError::NotBencode);
    }
    let mut info = None;
    loop {
        match cursor.peek().ok_or(TorrentError::Truncated)? {
            b'e' => {
                cursor.pos += 1;
                break;
            }
            _ => {
                let key = cursor.byte_string()?;
                let range = cursor.skip_value(1)?;
                if key == b"info" {
                    if info.is_some() {
                        return Err(TorrentError::InvalidInfo("duplicate info dictionary"));
                    }
                    info = Some(range);
                }
            }
        }
    }
    if cursor.pos != bytes.len() {
        return Err(TorrentError::TrailingData);
    }
    info.ok_or(TorrentError::NoInfo)
}

fn hash_info(info: &[u8], version: InfoVersion) -> String {
    if version == InfoVersion::V2 {
        let digest = Sha256::digest(info);
        hex(&digest[..20])
    } else {
        let digest = Sha1::digest(info);
        hex(&digest)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InfoVersion {
    V1,
    V2,
}

/// True for one path component that stays inside its folder on every
/// platform. Refuses empty components, `.` and `..`, separators, NUL, control
/// characters, drive prefixes, characters Windows forbids, trailing dots or
/// spaces and Windows device names.
pub(crate) fn safe_component(text: &str) -> bool {
    if text.is_empty() || text == "." || text == ".." {
        return false;
    }
    if text.contains(['/', '\\', '\0']) {
        return false;
    }
    if text.ends_with(' ') || text.ends_with('.') {
        return false;
    }
    if text
        .chars()
        .any(|c| c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
    {
        return false;
    }
    if reserved_device_name(text) {
        return false;
    }
    let mut parts = std::path::Path::new(text).components();
    matches!(
        (parts.next(), parts.next()),
        (Some(Component::Normal(part)), None) if part.to_str() == Some(text)
    )
}

fn reserved_device_name(text: &str) -> bool {
    let stem = text.split_once('.').map_or(text, |(stem, _)| stem);
    let lower = stem.trim_end().to_ascii_lowercase();
    let numbered = |prefix: &str| {
        lower
            .strip_prefix(prefix)
            .is_some_and(|digit| matches!(digit.as_bytes(), [b'1'..=b'9']))
    };
    matches!(lower.as_str(), "aux" | "con" | "nul" | "prn") || numbered("com") || numbered("lpt")
}

fn parse_info(
    info: &[u8],
    info_hash: String,
    version: InfoVersion,
) -> Result<TorrentMeta, TorrentError> {
    let mut cursor = Cursor {
        bytes: info,
        pos: 0,
    };
    if cursor.bump() != Some(b'd') {
        return Err(TorrentError::InvalidInfo("not a dictionary"));
    }
    let mut seen = HashSet::new();
    let mut name = None;
    let mut piece_size = None;
    let mut single_length = None;
    let mut v1_files = None;
    let mut v2_files = None;
    loop {
        match cursor.peek().ok_or(TorrentError::Truncated)? {
            b'e' => {
                cursor.pos += 1;
                break;
            }
            _ => {
                let key = cursor.byte_string()?;
                if !seen.insert(key) {
                    return Err(TorrentError::InvalidInfo("duplicate key"));
                }
                match key {
                    b"name" => {
                        let raw = cursor.byte_string()?;
                        let text = std::str::from_utf8(raw)
                            .map_err(|_| TorrentError::InvalidInfo("name is not UTF-8"))?;
                        if !safe_component(text) {
                            return Err(TorrentError::UnsafePath(text.to_owned()));
                        }
                        name = Some(text.to_owned());
                    }
                    b"piece length" => {
                        let value = parse_integer(cursor.integer()?)?;
                        if value <= 0 {
                            return Err(TorrentError::InvalidInfo("piece length is not positive"));
                        }
                        piece_size = Some(value as u64);
                    }
                    b"length" => {
                        let value = parse_integer(cursor.integer()?)?;
                        if value < 0 {
                            return Err(TorrentError::InvalidInfo("negative length"));
                        }
                        single_length = Some(value as u64);
                    }
                    b"files" => {
                        v1_files = Some(parse_file_list(&mut cursor)?);
                    }
                    b"file tree" => {
                        v2_files = Some(parse_file_tree(&mut cursor)?);
                    }
                    _ => {
                        cursor.skip_value(1)?;
                    }
                }
            }
        }
    }
    if cursor.pos != info.len() {
        return Err(TorrentError::InvalidInfo(
            "trailing bytes after the info dictionary",
        ));
    }
    let name = name.ok_or(TorrentError::InvalidInfo("missing name"))?;
    let piece_size = piece_size.ok_or(TorrentError::InvalidInfo("missing piece length"))?;
    let (files, single_file) = if version == InfoVersion::V2 {
        let files = v2_files.ok_or(TorrentError::InvalidInfo(
            "version 2 torrent has no file tree",
        ))?;
        let single = files.len() == 1 && files[0].path == name;
        (files, single)
    } else if let Some(files) = v1_files {
        (files, false)
    } else if let Some(length) = single_length {
        let mut budget = FileBudget::new();
        budget.add_path_len(name.len())?;
        (
            vec![TorrentFile {
                path: name.clone(),
                size: length,
            }],
            true,
        )
    } else if let Some(files) = v2_files {
        let single = files.len() == 1 && files[0].path == name;
        (files, single)
    } else {
        return Err(TorrentError::InvalidInfo(
            "missing v1 pieces or content length",
        ));
    };
    if files.is_empty() {
        return Err(TorrentError::InvalidInfo("torrent has no files"));
    }
    check_unique_paths(&files)?;
    let total_size = files
        .iter()
        .try_fold(0u64, |sum, file| sum.checked_add(file.size))
        .ok_or(TorrentError::InvalidInfo("total file size overflows"))?;
    Ok(TorrentMeta {
        info_hash,
        name,
        piece_size,
        files,
        total_size,
        single_file,
    })
}

fn check_unique_paths(files: &[TorrentFile]) -> Result<(), TorrentError> {
    let mut file_keys = HashSet::new();
    let mut folder_keys = HashSet::new();
    for file in files {
        let key = folder_key(&file.path);
        if !file_keys.insert(key.clone()) {
            return Err(TorrentError::InvalidInfo("duplicate file path"));
        }
        let mut rest = key.as_str();
        while let Some((parent, _)) = rest.rsplit_once('/') {
            folder_keys.insert(parent.to_owned());
            rest = parent;
        }
    }
    if file_keys.iter().any(|key| folder_keys.contains(key)) {
        return Err(TorrentError::InvalidInfo(
            "file path is used as a file and a folder",
        ));
    }
    Ok(())
}

struct FileBudget {
    count: usize,
    total_path_bytes: usize,
}

impl FileBudget {
    fn new() -> Self {
        Self {
            count: 0,
            total_path_bytes: 0,
        }
    }

    fn add_path_len(&mut self, path_bytes: usize) -> Result<(), TorrentError> {
        if path_bytes > MAX_PATH_BYTES {
            return Err(TorrentError::InvalidFile(
                "file path is too long".to_owned(),
            ));
        }
        self.total_path_bytes = self
            .total_path_bytes
            .checked_add(path_bytes)
            .ok_or_else(|| TorrentError::InvalidFile("file paths are too large".to_owned()))?;
        if self.total_path_bytes > MAX_TOTAL_PATH_BYTES {
            return Err(TorrentError::InvalidFile(
                "the torrent has too many path bytes".to_owned(),
            ));
        }
        self.count += 1;
        if self.count > MAX_FILES {
            return Err(TorrentError::InvalidFile(
                "the torrent has too many files".to_owned(),
            ));
        }
        Ok(())
    }
}

fn parse_file_list(cursor: &mut Cursor<'_>) -> Result<Vec<TorrentFile>, TorrentError> {
    if cursor.bump() != Some(b'l') {
        return Err(TorrentError::InvalidInfo("files is not a list"));
    }
    let mut files = Vec::new();
    let mut budget = FileBudget::new();
    loop {
        match cursor.peek().ok_or(TorrentError::Truncated)? {
            b'e' => {
                cursor.pos += 1;
                break;
            }
            _ => {
                if let Some(file) = parse_file_entry(cursor)? {
                    budget.add_path_len(file.path.len())?;
                    files.push(file);
                }
            }
        }
    }
    Ok(files)
}

fn parse_file_entry(cursor: &mut Cursor<'_>) -> Result<Option<TorrentFile>, TorrentError> {
    if cursor.bump() != Some(b'd') {
        return Err(TorrentError::InvalidFile(
            "file entry is not a dictionary".to_owned(),
        ));
    }
    let mut seen = HashSet::new();
    let mut length = None;
    let mut path = None;
    let mut padding = false;
    loop {
        match cursor.peek().ok_or(TorrentError::Truncated)? {
            b'e' => {
                cursor.pos += 1;
                break;
            }
            _ => {
                let key = cursor.byte_string()?;
                if !seen.insert(key) {
                    return Err(TorrentError::InvalidFile(
                        "duplicate key in file entry".to_owned(),
                    ));
                }
                match key {
                    b"length" => {
                        let value = parse_integer(cursor.integer()?)?;
                        if value < 0 {
                            return Err(TorrentError::InvalidFile(
                                "negative file length".to_owned(),
                            ));
                        }
                        length = Some(value as u64);
                    }
                    b"path" => path = Some(parse_path_list(cursor)?),
                    b"attr" => {
                        if cursor.byte_string()?.contains(&b'p') {
                            padding = true;
                        }
                    }
                    _ => {
                        cursor.skip_value(1)?;
                    }
                }
            }
        }
    }
    let length =
        length.ok_or_else(|| TorrentError::InvalidFile("file entry has no length".to_owned()))?;
    let parts =
        path.ok_or_else(|| TorrentError::InvalidFile("file entry has no path".to_owned()))?;
    if padding {
        return Ok(None);
    }
    Ok(Some(TorrentFile {
        path: parts.join("/"),
        size: length,
    }))
}

fn parse_path_list(cursor: &mut Cursor<'_>) -> Result<Vec<String>, TorrentError> {
    if cursor.bump() != Some(b'l') {
        return Err(TorrentError::InvalidFile(
            "file path is not a list".to_owned(),
        ));
    }
    let mut parts = Vec::new();
    loop {
        match cursor.peek().ok_or(TorrentError::Truncated)? {
            b'e' => {
                cursor.pos += 1;
                break;
            }
            _ => {
                let raw = cursor.byte_string()?;
                parts.push(path_component(raw)?);
            }
        }
    }
    if parts.is_empty() {
        return Err(TorrentError::InvalidFile("file path is empty".to_owned()));
    }
    Ok(parts)
}

fn path_component(raw: &[u8]) -> Result<String, TorrentError> {
    let text = std::str::from_utf8(raw)
        .map_err(|_| TorrentError::InvalidFile("path component is not UTF-8".to_owned()))?;
    if !safe_component(text) {
        return Err(TorrentError::UnsafePath(text.to_owned()));
    }
    Ok(text.to_owned())
}

fn parse_file_tree(cursor: &mut Cursor<'_>) -> Result<Vec<TorrentFile>, TorrentError> {
    let mut files = Vec::new();
    let mut prefix = Vec::new();
    let mut budget = FileBudget::new();
    parse_tree_node(cursor, &mut prefix, &mut files, &mut budget, 1)?;
    if files.is_empty() {
        return Err(TorrentError::InvalidFile(
            "file tree has no files".to_owned(),
        ));
    }
    Ok(files)
}

fn parse_tree_node(
    cursor: &mut Cursor<'_>,
    prefix: &mut Vec<String>,
    files: &mut Vec<TorrentFile>,
    budget: &mut FileBudget,
    depth: usize,
) -> Result<(), TorrentError> {
    if depth > MAX_DEPTH {
        return Err(TorrentError::TooDeep);
    }
    if cursor.bump() != Some(b'd') {
        return Err(TorrentError::InvalidInfo("file tree is not a dictionary"));
    }
    let mut seen = HashSet::new();
    let mut leaf = false;
    let mut has_children = false;
    loop {
        match cursor.peek().ok_or(TorrentError::Truncated)? {
            b'e' => {
                cursor.pos += 1;
                break;
            }
            _ => {
                let raw_key = cursor.byte_string()?;
                if !seen.insert(raw_key) {
                    return Err(TorrentError::InvalidInfo("duplicate key"));
                }
                if raw_key.is_empty() {
                    if leaf || has_children {
                        return Err(TorrentError::InvalidInfo(
                            "file tree node mixes a file and folders",
                        ));
                    }
                    if prefix.is_empty() {
                        return Err(TorrentError::InvalidFile(
                            "file tree leaf has no name".to_owned(),
                        ));
                    }
                    leaf = true;
                    if let Some(size) = parse_tree_leaf(cursor)? {
                        let path_bytes = prefix
                            .iter()
                            .map(String::len)
                            .sum::<usize>()
                            .saturating_add(prefix.len().saturating_sub(1));
                        budget.add_path_len(path_bytes)?;
                        files.push(TorrentFile {
                            path: prefix.join("/"),
                            size,
                        });
                    }
                } else {
                    if leaf {
                        return Err(TorrentError::InvalidInfo(
                            "file tree node mixes a file and folders",
                        ));
                    }
                    has_children = true;
                    let component = path_component(raw_key)?;
                    prefix.push(component);
                    parse_tree_node(cursor, prefix, files, budget, depth + 1)?;
                    prefix.pop();
                }
            }
        }
    }
    Ok(())
}

fn parse_tree_leaf(cursor: &mut Cursor<'_>) -> Result<Option<u64>, TorrentError> {
    if cursor.bump() != Some(b'd') {
        return Err(TorrentError::InvalidFile(
            "file tree leaf is not a dictionary".to_owned(),
        ));
    }
    let mut seen = HashSet::new();
    let mut length = None;
    let mut padding = false;
    loop {
        match cursor.peek().ok_or(TorrentError::Truncated)? {
            b'e' => {
                cursor.pos += 1;
                break;
            }
            _ => {
                let key = cursor.byte_string()?;
                if !seen.insert(key) {
                    return Err(TorrentError::InvalidFile(
                        "duplicate key in file tree leaf".to_owned(),
                    ));
                }
                match key {
                    b"length" => {
                        let value = parse_integer(cursor.integer()?)?;
                        if value < 0 {
                            return Err(TorrentError::InvalidFile(
                                "negative file length".to_owned(),
                            ));
                        }
                        length = Some(value as u64);
                    }
                    b"attr" => {
                        if cursor.byte_string()?.contains(&b'p') {
                            padding = true;
                        }
                    }
                    _ => {
                        cursor.skip_value(1)?;
                    }
                }
            }
        }
    }
    let length = length
        .ok_or_else(|| TorrentError::InvalidFile("file tree leaf has no length".to_owned()))?;
    Ok((!padding).then_some(length))
}

fn inspect_info(bytes: &[u8]) -> Result<InfoVersion, TorrentError> {
    let mut cursor = Cursor { bytes, pos: 0 };
    if cursor.bump() != Some(b'd') {
        return Err(TorrentError::InvalidInfo("not a dictionary"));
    }
    let (mut has_name, mut has_piece_length) = (false, false);
    let (mut has_pieces, mut has_length, mut has_files) = (false, false, false);
    let (mut has_file_tree, mut meta_version) = (false, None);
    let mut seen_keys = HashSet::new();
    // Keys may arrive in any order: real-world writers do not always sort
    // them and qBittorrent accepts them. Unknown keys are skipped. Duplicate
    // keys are refused, because a viewer and qBittorrent could read
    // different entries.
    loop {
        match cursor.peek().ok_or(TorrentError::Truncated)? {
            b'e' => {
                cursor.pos += 1;
                break;
            }
            _ => {
                let key = cursor.byte_string()?;
                if !seen_keys.insert(key) {
                    return Err(TorrentError::InvalidInfo("duplicate key"));
                }
                match key {
                    b"name" => {
                        if cursor.byte_string()?.is_empty() {
                            return Err(TorrentError::InvalidInfo("empty name"));
                        }
                        has_name = true;
                    }
                    b"piece length" => {
                        if parse_integer(cursor.integer()?)? <= 0 {
                            return Err(TorrentError::InvalidInfo("piece length is not positive"));
                        }
                        has_piece_length = true;
                    }
                    b"pieces" => {
                        let pieces = cursor.byte_string()?;
                        if pieces.is_empty() {
                            return Err(TorrentError::InvalidInfo("empty pieces"));
                        }
                        if !pieces.len().is_multiple_of(20) {
                            return Err(TorrentError::InvalidInfo(
                                "pieces length is not a multiple of 20",
                            ));
                        }
                        has_pieces = true;
                    }
                    b"length" => {
                        if parse_integer(cursor.integer()?)? < 0 {
                            return Err(TorrentError::InvalidInfo("negative length"));
                        }
                        has_length = true;
                    }
                    b"files" => {
                        if cursor.peek() != Some(b'l') {
                            return Err(TorrentError::InvalidInfo("files is not a list"));
                        }
                        cursor.skip_value(2)?;
                        has_files = true;
                    }
                    b"meta version" => {
                        meta_version = Some(parse_integer(cursor.integer()?)?);
                    }
                    b"file tree" => {
                        if cursor.peek() != Some(b'd') {
                            return Err(TorrentError::InvalidInfo("file tree is not a dictionary"));
                        }
                        cursor.skip_value(2)?;
                        has_file_tree = true;
                    }
                    _ => {
                        cursor.skip_value(2)?;
                    }
                }
            }
        }
    }
    if cursor.pos != bytes.len() {
        return Err(TorrentError::InvalidInfo(
            "trailing bytes after the info dictionary",
        ));
    }
    if !has_name {
        return Err(TorrentError::InvalidInfo("missing name"));
    }
    if !has_piece_length {
        return Err(TorrentError::InvalidInfo("missing piece length"));
    }
    match meta_version {
        None => {
            if has_length && has_files {
                return Err(TorrentError::InvalidInfo("has both length and files"));
            }
            if !has_pieces || !(has_length || has_files) {
                return Err(TorrentError::InvalidInfo(
                    "missing v1 pieces or content length",
                ));
            }
            Ok(InfoVersion::V1)
        }
        Some(2) => {
            if !has_file_tree {
                return Err(TorrentError::InvalidInfo(
                    "version 2 torrent has no file tree",
                ));
            }
            Ok(InfoVersion::V2)
        }
        Some(_) => Err(TorrentError::InvalidInfo("unsupported meta version")),
    }
}

fn parse_integer(raw: &[u8]) -> Result<i64, TorrentError> {
    std::str::from_utf8(raw)
        .ok()
        .and_then(|text| text.parse().ok())
        .ok_or(TorrentError::NotBencode)
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(char::from(DIGITS[usize::from(byte >> 4)]));
        out.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    out
}

struct Cursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn bump(&mut self) -> Option<u8> {
        let byte = self.peek()?;
        self.pos += 1;
        Some(byte)
    }

    fn byte_string(&mut self) -> Result<&'a [u8], TorrentError> {
        let start = self.pos;
        while self.peek().is_some_and(|b| b.is_ascii_digit()) {
            self.pos += 1;
        }
        if self.pos == start {
            return Err(TorrentError::NotBencode);
        }
        if self.pos > start + 1 && self.bytes[start] == b'0' {
            return Err(TorrentError::NotBencode);
        }
        let len: usize = std::str::from_utf8(&self.bytes[start..self.pos])
            .ok()
            .and_then(|text| text.parse().ok())
            .ok_or(TorrentError::NotBencode)?;
        if self.bump() != Some(b':') {
            return Err(TorrentError::NotBencode);
        }
        let end = self
            .pos
            .checked_add(len)
            .filter(|end| *end <= self.bytes.len())
            .ok_or(TorrentError::Truncated)?;
        let slice = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn integer(&mut self) -> Result<&'a [u8], TorrentError> {
        if self.bump() != Some(b'i') {
            return Err(TorrentError::NotBencode);
        }
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let digits = self.pos;
        while self.peek().is_some_and(|b| b.is_ascii_digit()) {
            self.pos += 1;
        }
        if self.pos == digits {
            return Err(TorrentError::NotBencode);
        }
        let raw = &self.bytes[start..self.pos];
        let digits = raw.strip_prefix(b"-").unwrap_or(raw);
        if raw == b"-0" || (digits.len() > 1 && digits[0] == b'0') {
            return Err(TorrentError::NotBencode);
        }
        if self.bump() != Some(b'e') {
            return Err(TorrentError::Truncated);
        }
        Ok(raw)
    }

    fn skip_value(&mut self, depth: usize) -> Result<(usize, usize), TorrentError> {
        if depth > MAX_DEPTH {
            return Err(TorrentError::TooDeep);
        }
        let start = self.pos;
        match self.peek().ok_or(TorrentError::Truncated)? {
            b'i' => {
                self.integer()?;
            }
            b'l' => {
                self.pos += 1;
                loop {
                    match self.peek().ok_or(TorrentError::Truncated)? {
                        b'e' => {
                            self.pos += 1;
                            break;
                        }
                        _ => {
                            self.skip_value(depth + 1)?;
                        }
                    }
                }
            }
            b'd' => {
                self.pos += 1;
                loop {
                    match self.peek().ok_or(TorrentError::Truncated)? {
                        b'e' => {
                            self.pos += 1;
                            break;
                        }
                        _ => {
                            self.byte_string()?;
                            self.skip_value(depth + 1)?;
                        }
                    }
                }
            }
            b'0'..=b'9' => {
                self.byte_string()?;
            }
            _ => return Err(TorrentError::NotBencode),
        }
        Ok((start, self.pos))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const V1: &[u8] = include_bytes!("../../../fixtures/torrent/v1.torrent");
    const V2: &[u8] = include_bytes!("../../../fixtures/torrent/v2.torrent");
    const HYBRID: &[u8] = include_bytes!("../../../fixtures/torrent/hybrid.torrent");

    #[test]
    fn v1_v2_and_hybrid_torrents_give_the_qbittorrent_hash() {
        assert_eq!(
            info_hash(V1).unwrap(),
            "a805d0e7b651acc7a53443c25e96ca80e1c41e30"
        );
        assert_eq!(
            info_hash(V2).unwrap(),
            "253c54923f326448bacb450c7a25186ce9c61053"
        );
        // qBittorrent uses the truncated v2 hash as TorrentID for hybrid
        // torrents, not the v1 hash.
        assert_eq!(
            info_hash(HYBRID).unwrap(),
            "0267a6e3f54e7f5b82c9807d772a779fbbfab32a"
        );
        assert_ne!(
            info_hash(HYBRID).unwrap(),
            "25c92abec6fe38a12ed2e1d1c92b3f54b1333e1e"
        );
    }

    #[test]
    fn a_login_page_and_other_non_torrents_are_refused() {
        assert_eq!(
            info_hash(b"<html><body>Please sign in</body></html>").unwrap_err(),
            TorrentError::NotBencode
        );
        assert_eq!(info_hash(b"").unwrap_err(), TorrentError::Empty);
        assert_eq!(
            info_hash(b"d4:name4:teste").unwrap_err(),
            TorrentError::NoInfo
        );
        assert_eq!(
            info_hash(b"d4:infod4:name4:testee").unwrap_err(),
            TorrentError::InvalidInfo("missing piece length")
        );
        assert_eq!(
            info_hash(b"d4:infod4:name4:teste").unwrap_err(),
            TorrentError::Truncated
        );
        // A byte string longer than the body is refused without allocating.
        assert_eq!(
            info_hash(b"d4:info999999999:x").unwrap_err(),
            TorrentError::Truncated
        );
        // A dictionary nested past the depth limit is refused.
        let mut deep = vec![b'd'];
        for _ in 0..(MAX_DEPTH + 2) {
            deep.extend_from_slice(b"1:a");
            deep.push(b'd');
        }
        deep.extend(std::iter::repeat_n(b'e', MAX_DEPTH + 2));
        assert_eq!(info_hash(&deep).unwrap_err(), TorrentError::TooDeep);
    }

    fn torrent_with_info(info: &[u8]) -> Vec<u8> {
        let mut out = b"d4:info".to_vec();
        out.extend_from_slice(info);
        out.push(b'e');
        out
    }

    #[test]
    fn lenient_bencode_refuses_ambiguous_and_non_canonical_info() {
        let pieces = "01234567890123456789";
        let valid = format!("d6:lengthi1e4:name4:test12:piece lengthi16384e6:pieces20:{pieces}e");
        assert!(info_hash(&torrent_with_info(valid.as_bytes())).is_ok());

        let duplicate = format!(
            "d6:lengthi1e6:lengthi2e4:name4:test12:piece lengthi16384e6:pieces20:{pieces}e"
        );
        assert_eq!(
            info_hash(&torrent_with_info(duplicate.as_bytes())).unwrap_err(),
            TorrentError::InvalidInfo("duplicate key")
        );
        let duplicate_unknown = format!(
            "d3:foo1:a3:foo1:b6:lengthi1e4:name4:test12:piece lengthi16384e6:pieces20:{pieces}e"
        );
        assert_eq!(
            info_hash(&torrent_with_info(duplicate_unknown.as_bytes())).unwrap_err(),
            TorrentError::InvalidInfo("duplicate key")
        );
        let short_pieces =
            "d6:lengthi1e4:name4:test12:piece lengthi16384e6:pieces19:0123456789012345678e";
        assert_eq!(
            info_hash(&torrent_with_info(short_pieces.as_bytes())).unwrap_err(),
            TorrentError::InvalidInfo("pieces length is not a multiple of 20")
        );
        let both =
            format!("d6:lengthi1e5:filesle4:name4:test12:piece lengthi16384e6:pieces20:{pieces}e");
        assert_eq!(
            info_hash(&torrent_with_info(both.as_bytes())).unwrap_err(),
            TorrentError::InvalidInfo("has both length and files")
        );
        for bad_integer in ["-0", "00", "01", "-01"] {
            let info = format!(
                "d6:lengthi{bad_integer}e4:name4:test12:piece lengthi16384e6:pieces20:{pieces}e"
            );
            assert_eq!(
                info_hash(&torrent_with_info(info.as_bytes())).unwrap_err(),
                TorrentError::NotBencode,
                "{bad_integer}"
            );
        }
        // Unsorted keys stay accepted, as real-world writers emit them.
        let unsorted =
            format!("d6:pieces20:{pieces}4:name4:test6:lengthi1e12:piece lengthi16384ee");
        assert!(info_hash(&torrent_with_info(unsorted.as_bytes())).is_ok());
    }

    #[test]
    fn trailing_bytes_and_bad_lengths_are_refused() {
        let mut trailing = V1.to_vec();
        trailing.push(b'x');
        assert_eq!(
            info_hash(&trailing).unwrap_err(),
            TorrentError::TrailingData
        );
        assert_eq!(
            info_hash(b"d4:info03:abce").unwrap_err(),
            TorrentError::NotBencode
        );
        assert_eq!(
            info_hash(b"d4:infoi12x3:abce").unwrap_err(),
            TorrentError::Truncated
        );
    }

    fn bencode_int(value: i64) -> String {
        format!("i{value}e")
    }

    fn bencode_bytes(text: &str) -> String {
        format!("{}:{}", text.len(), text)
    }

    fn bencode_dict(entries: &[(&str, String)]) -> String {
        let mut sorted = entries.to_vec();
        sorted.sort_by_key(|(left, _)| *left);
        let mut out = String::from("d");
        for (key, value) in sorted {
            out.push_str(&bencode_bytes(key));
            out.push_str(&value);
        }
        out.push('e');
        out
    }

    fn bencode_list(values: &[String]) -> String {
        let mut out = String::from("l");
        for value in values {
            out.push_str(value);
        }
        out.push('e');
        out
    }

    const PIECES: &str = "01234567890123456789";

    fn v1_single_torrent(name: &str, length: i64) -> Vec<u8> {
        let info = bencode_dict(&[
            ("length", bencode_int(length)),
            ("name", bencode_bytes(name)),
            ("piece length", bencode_int(16384)),
            ("pieces", bencode_bytes(PIECES)),
        ]);
        torrent_with_info(info.as_bytes())
    }

    fn v1_multi_torrent(name: &str, files: &[(&[&str], i64)]) -> Vec<u8> {
        let entries = files
            .iter()
            .map(|(path, length)| {
                let path = bencode_list(
                    &path
                        .iter()
                        .map(|part| bencode_bytes(part))
                        .collect::<Vec<_>>(),
                );
                bencode_dict(&[("length", bencode_int(*length)), ("path", path)])
            })
            .collect::<Vec<_>>();
        let info = bencode_dict(&[
            ("files", bencode_list(&entries)),
            ("name", bencode_bytes(name)),
            ("piece length", bencode_int(16384)),
            ("pieces", bencode_bytes(PIECES)),
        ]);
        torrent_with_info(info.as_bytes())
    }

    fn v1_multi_torrent_with_attrs(name: &str, files: &[(&[&str], i64, Option<&str>)]) -> Vec<u8> {
        let entries = files
            .iter()
            .map(|(path, length, attr)| {
                let path = bencode_list(
                    &path
                        .iter()
                        .map(|part| bencode_bytes(part))
                        .collect::<Vec<_>>(),
                );
                let mut fields = vec![("length", bencode_int(*length)), ("path", path)];
                if let Some(attr) = attr {
                    fields.push(("attr", bencode_bytes(attr)));
                }
                bencode_dict(&fields)
            })
            .collect::<Vec<_>>();
        let info = bencode_dict(&[
            ("files", bencode_list(&entries)),
            ("name", bencode_bytes(name)),
            ("piece length", bencode_int(16384)),
            ("pieces", bencode_bytes(PIECES)),
        ]);
        torrent_with_info(info.as_bytes())
    }

    fn v2_tree_file(length: i64) -> String {
        bencode_dict(&[("", bencode_dict(&[("length", bencode_int(length))]))])
    }

    fn v2_multi_torrent(name: &str, files: &[(&[&str], i64)]) -> Vec<u8> {
        fn insert(tree: &mut std::collections::BTreeMap<String, Tree>, path: &[&str], length: i64) {
            match path {
                [part] => {
                    tree.insert((*part).to_owned(), Tree::File(length));
                }
                [head, rest @ ..] => {
                    let entry = tree
                        .entry((*head).to_owned())
                        .or_insert_with(|| Tree::Dir(Default::default()));
                    if let Tree::Dir(children) = entry {
                        insert(children, rest, length);
                    }
                }
                [] => {}
            }
        }
        enum Tree {
            File(i64),
            Dir(std::collections::BTreeMap<String, Tree>),
        }
        fn encode(tree: &std::collections::BTreeMap<String, Tree>) -> String {
            bencode_dict(
                &tree
                    .iter()
                    .map(|(key, value)| {
                        let value = match value {
                            Tree::File(length) => v2_tree_file(*length),
                            Tree::Dir(children) => encode(children),
                        };
                        (key.as_str(), value)
                    })
                    .collect::<Vec<_>>(),
            )
        }
        let mut tree = std::collections::BTreeMap::new();
        for (path, length) in files {
            insert(&mut tree, path, *length);
        }
        let info = bencode_dict(&[
            ("file tree", encode(&tree)),
            ("meta version", bencode_int(2)),
            ("name", bencode_bytes(name)),
            ("piece length", bencode_int(32768)),
        ]);
        torrent_with_info(info.as_bytes())
    }

    #[test]
    fn parses_the_name_piece_size_and_files_of_v1_v2_and_hybrid_fixtures() {
        for bytes in [V1, V2, HYBRID] {
            let parsed = parse(bytes).unwrap();
            assert_eq!(parsed.name, "Matrixtest");
            assert_eq!(parsed.piece_size, 16384);
            assert!(parsed.single_file);
            assert_eq!(
                parsed.files,
                [TorrentFile {
                    path: "Matrixtest".to_owned(),
                    size: 12345
                }]
            );
            assert_eq!(parsed.total_size, 12345);
            assert_eq!(parsed.info_hash, info_hash(bytes).unwrap());
        }
    }

    #[test]
    fn parses_multi_file_v1_and_v2_torrents() {
        let v1 = v1_multi_torrent(
            "Movie.Pack",
            &[
                (&["Movie.mkv"], 1000),
                (&["Sample", "sample.mkv"], 80),
                (&["Movie.nfo"], 12),
            ],
        );
        let parsed = parse(&v1).unwrap();
        assert_eq!(parsed.name, "Movie.Pack");
        assert_eq!(parsed.piece_size, 16384);
        assert!(!parsed.single_file);
        assert_eq!(
            parsed.files,
            [
                TorrentFile {
                    path: "Movie.mkv".to_owned(),
                    size: 1000
                },
                TorrentFile {
                    path: "Sample/sample.mkv".to_owned(),
                    size: 80
                },
                TorrentFile {
                    path: "Movie.nfo".to_owned(),
                    size: 12
                },
            ]
        );
        assert_eq!(parsed.total_size, 1092);
        assert_eq!(parsed.info_hash, info_hash(&v1).unwrap());

        let v2 = v2_multi_torrent(
            "Season Pack",
            &[
                (&["Season 1", "Show.S01E01.mkv"], 100),
                (&["Season 1", "Show.S01E02.mkv"], 120),
                (&["Show.nfo"], 10),
            ],
        );
        let parsed = parse(&v2).unwrap();
        assert_eq!(parsed.name, "Season Pack");
        assert_eq!(parsed.piece_size, 32768);
        assert!(!parsed.single_file);
        assert_eq!(
            parsed.files,
            [
                TorrentFile {
                    path: "Season 1/Show.S01E01.mkv".to_owned(),
                    size: 100
                },
                TorrentFile {
                    path: "Season 1/Show.S01E02.mkv".to_owned(),
                    size: 120
                },
                TorrentFile {
                    path: "Show.nfo".to_owned(),
                    size: 10
                },
            ]
        );
        assert_eq!(parsed.total_size, 230);
        assert_eq!(parsed.info_hash, info_hash(&v2).unwrap());
    }

    #[test]
    fn paths_that_could_leave_the_target_folder_are_refused() {
        assert_eq!(
            parse(&v1_single_torrent("../evil.mkv", 10)).unwrap_err(),
            TorrentError::UnsafePath("../evil.mkv".to_owned())
        );
        assert_eq!(
            parse(&v1_multi_torrent("Pack", &[(&["..", "evil.mkv"], 10)])).unwrap_err(),
            TorrentError::UnsafePath("..".to_owned())
        );
        assert_eq!(
            parse(&v1_multi_torrent("Pack", &[(&["sub/evil.mkv"], 10)])).unwrap_err(),
            TorrentError::UnsafePath("sub/evil.mkv".to_owned())
        );
        assert_eq!(
            parse(&v1_multi_torrent("Pack", &[(&["C:\\evil.mkv"], 10)])).unwrap_err(),
            TorrentError::UnsafePath("C:\\evil.mkv".to_owned())
        );
        assert_eq!(
            parse(&v1_multi_torrent("../Pack", &[(&["Movie.mkv"], 10)])).unwrap_err(),
            TorrentError::UnsafePath("../Pack".to_owned())
        );
        assert_eq!(
            parse(&v2_multi_torrent("Pack", &[(&["..", "evil.mkv"], 10)])).unwrap_err(),
            TorrentError::UnsafePath("..".to_owned())
        );
    }

    #[test]
    fn malformed_file_entries_are_refused() {
        let missing_length = bencode_dict(&[
            (
                "files",
                bencode_list(&[bencode_dict(&[(
                    "path",
                    bencode_list(&[bencode_bytes("Movie.mkv")]),
                )])]),
            ),
            ("name", bencode_bytes("Pack")),
            ("piece length", bencode_int(16384)),
            ("pieces", bencode_bytes(PIECES)),
        ]);
        assert_eq!(
            parse(&torrent_with_info(missing_length.as_bytes())).unwrap_err(),
            TorrentError::InvalidFile("file entry has no length".to_owned())
        );
        let missing_path = bencode_dict(&[
            (
                "files",
                bencode_list(&[bencode_dict(&[("length", bencode_int(1))])]),
            ),
            ("name", bencode_bytes("Pack")),
            ("piece length", bencode_int(16384)),
            ("pieces", bencode_bytes(PIECES)),
        ]);
        assert_eq!(
            parse(&torrent_with_info(missing_path.as_bytes())).unwrap_err(),
            TorrentError::InvalidFile("file entry has no path".to_owned())
        );
        let negative = bencode_dict(&[
            (
                "files",
                bencode_list(&[bencode_dict(&[
                    ("length", bencode_int(-1)),
                    ("path", bencode_list(&[bencode_bytes("Movie.mkv")])),
                ])]),
            ),
            ("name", bencode_bytes("Pack")),
            ("piece length", bencode_int(16384)),
            ("pieces", bencode_bytes(PIECES)),
        ]);
        assert_eq!(
            parse(&torrent_with_info(negative.as_bytes())).unwrap_err(),
            TorrentError::InvalidFile("negative file length".to_owned())
        );
        let empty_path = bencode_dict(&[
            (
                "files",
                bencode_list(&[bencode_dict(&[
                    ("length", bencode_int(1)),
                    ("path", bencode_list(&[])),
                ])]),
            ),
            ("name", bencode_bytes("Pack")),
            ("piece length", bencode_int(16384)),
            ("pieces", bencode_bytes(PIECES)),
        ]);
        assert_eq!(
            parse(&torrent_with_info(empty_path.as_bytes())).unwrap_err(),
            TorrentError::InvalidFile("file path is empty".to_owned())
        );
        let no_files = bencode_dict(&[
            ("files", bencode_list(&[])),
            ("name", bencode_bytes("Pack")),
            ("piece length", bencode_int(16384)),
            ("pieces", bencode_bytes(PIECES)),
        ]);
        assert_eq!(
            parse(&torrent_with_info(no_files.as_bytes())).unwrap_err(),
            TorrentError::InvalidInfo("torrent has no files")
        );
        let duplicate = v1_multi_torrent("Pack", &[(&["Movie.mkv"], 10), (&["Movie.mkv"], 20)]);
        assert_eq!(
            parse(&duplicate).unwrap_err(),
            TorrentError::InvalidInfo("duplicate file path")
        );
    }

    #[test]
    fn unsafe_components_are_refused_on_every_platform() {
        for bad in [
            "C:evil.mkv",
            "CON",
            "con.txt",
            "Nul",
            "PRN.mkv",
            "COM1.mkv",
            "com9",
            "LPT1",
            "lpt9.txt",
            "a<b.mkv",
            "a>b.mkv",
            "a\"b.mkv",
            "a|b.mkv",
            "a?b.mkv",
            "a*b.mkv",
            "trailing.",
            "trailing ",
            "control\u{1}.mkv",
            "delete\u{7f}",
        ] {
            assert_eq!(
                parse(&v1_single_torrent(bad, 10)).unwrap_err(),
                TorrentError::UnsafePath(bad.to_owned()),
                "{bad:?}"
            );
        }
        for good in ["Con_Game.mkv", "COM0.mkv", "LPT0.mkv", "normal.mkv"] {
            assert!(parse(&v1_single_torrent(good, 10)).is_ok(), "{good:?}");
        }
    }

    #[test]
    fn bep47_padding_files_are_skipped_in_both_file_lists() {
        let v1 = v1_multi_torrent_with_attrs(
            "Pack",
            &[
                (&["Movie.mkv"], 100, None),
                (&[".pad", "pad"], 4096, Some("p")),
            ],
        );
        let parsed = parse(&v1).unwrap();
        assert_eq!(
            parsed.files,
            [TorrentFile {
                path: "Movie.mkv".to_owned(),
                size: 100
            }]
        );
        assert_eq!(parsed.total_size, 100);

        let tree = bencode_dict(&[
            (
                ".pad",
                bencode_dict(&[(
                    "pad",
                    bencode_dict(&[(
                        "",
                        bencode_dict(&[
                            ("attr", bencode_bytes("p")),
                            ("length", bencode_int(4096)),
                        ]),
                    )]),
                )]),
            ),
            ("Movie.mkv", v2_tree_file(100)),
        ]);
        let info = bencode_dict(&[
            ("file tree", tree),
            ("meta version", bencode_int(2)),
            ("name", bencode_bytes("Pack")),
            ("piece length", bencode_int(16384)),
        ]);
        let parsed = parse(&torrent_with_info(info.as_bytes())).unwrap();
        assert_eq!(
            parsed.files,
            [TorrentFile {
                path: "Movie.mkv".to_owned(),
                size: 100
            }]
        );
        assert_eq!(parsed.total_size, 100);
    }

    #[test]
    fn a_hybrid_torrent_prefers_the_v2_file_tree() {
        let v1_entry = bencode_dict(&[
            ("length", bencode_int(10)),
            ("path", bencode_list(&[bencode_bytes("old.mkv")])),
        ]);
        let tree = bencode_dict(&[("new.mkv", v2_tree_file(20))]);
        let info = bencode_dict(&[
            ("file tree", tree),
            ("files", bencode_list(&[v1_entry])),
            ("meta version", bencode_int(2)),
            ("name", bencode_bytes("Pack")),
            ("piece length", bencode_int(16384)),
            ("pieces", bencode_bytes(PIECES)),
        ]);
        let parsed = parse(&torrent_with_info(info.as_bytes())).unwrap();
        assert_eq!(
            parsed.files,
            [TorrentFile {
                path: "new.mkv".to_owned(),
                size: 20
            }]
        );
        assert_eq!(parsed.total_size, 20);
    }

    #[test]
    fn v2_file_trees_are_capped_in_length_count_and_total_bytes() {
        let long_name = "a".repeat(MAX_PATH_BYTES + 1);
        let too_long = v2_multi_torrent("Pack", &[(&[long_name.as_str()], 10)]);
        assert_eq!(
            parse(&too_long).unwrap_err(),
            TorrentError::InvalidFile("file path is too long".to_owned())
        );

        let long_names: Vec<String> = (0..300)
            .map(|index| format!("{index:03}-{}", "b".repeat(MAX_PATH_BYTES - 10)))
            .collect();
        let long_slices: Vec<Vec<&str>> =
            long_names.iter().map(|name| vec![name.as_str()]).collect();
        let long_refs: Vec<(&[&str], i64)> = long_slices
            .iter()
            .map(|path| (path.as_slice(), 10))
            .collect();
        let too_many_bytes = v2_multi_torrent("Pack", &long_refs);
        assert_eq!(
            parse(&too_many_bytes).unwrap_err(),
            TorrentError::InvalidFile("the torrent has too many path bytes".to_owned())
        );

        let many_names: Vec<String> = (0..=MAX_FILES)
            .map(|index| format!("f{index}.mkv"))
            .collect();
        let many_slices: Vec<Vec<&str>> =
            many_names.iter().map(|name| vec![name.as_str()]).collect();
        let many_refs: Vec<(&[&str], i64)> = many_slices
            .iter()
            .map(|path| (path.as_slice(), 10))
            .collect();
        let too_many = v2_multi_torrent("Pack", &many_refs);
        assert_eq!(
            parse(&too_many).unwrap_err(),
            TorrentError::InvalidFile("the torrent has too many files".to_owned())
        );
    }

    #[test]
    fn duplicate_and_file_folder_collisions_ignore_case() {
        let duplicate = v1_multi_torrent("Pack", &[(&["Movie.mkv"], 10), (&["movie.mkv"], 20)]);
        assert_eq!(
            parse(&duplicate).unwrap_err(),
            TorrentError::InvalidInfo("duplicate file path")
        );
        let collision = v1_multi_torrent("Pack", &[(&["Pack"], 10), (&["pack", "ep.mkv"], 20)]);
        assert_eq!(
            parse(&collision).unwrap_err(),
            TorrentError::InvalidInfo("file path is used as a file and a folder")
        );
    }
}
