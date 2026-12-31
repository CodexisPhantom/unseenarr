//! Reading definitions from an update archive and from a user-supplied folder
//! (issue #712). Limits follow ADR 0016.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs::File;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::parse::{MAX_DEFINITION_BYTES, definition_id_hint, parse_definition_bytes};
use crate::schema::SchemaVersion;

/// Largest compressed update archive accepted.
pub const MAX_ARCHIVE_BYTES: u64 = 16 * 1024 * 1024;
/// Largest total uncompressed size of one update archive.
pub const MAX_ARCHIVE_UNPACKED_BYTES: u64 = 64 * 1024 * 1024;
/// Most entries one update archive may hold.
pub const MAX_ARCHIVE_ENTRIES: usize = 2_000;
/// Largest uncompressed size of one archive entry.
pub const MAX_ARCHIVE_ENTRY_BYTES: u64 = 1024 * 1024;
/// Largest total size of the stored definitions one source supplies.
pub const MAX_STORED_BYTES: usize = 32 * 1024 * 1024;
/// Most definition files one custom folder scan collects.
pub const MAX_FOLDER_FILES: usize = 2_000;
/// Deepest folder nesting one custom folder scan walks.
pub const MAX_FOLDER_DEPTH: usize = 8;

/// One valid definition a source supplied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// The `id` field of the YAML.
    pub id: String,
    /// The file name or path, for error reports.
    pub file: String,
    /// The schema version the file was parsed with.
    pub schema_version: SchemaVersion,
    /// The YAML text as stored.
    pub content: String,
    /// SHA-256 of the content bytes, lowercase hex.
    pub content_hash: String,
    /// Definition ids this definition replaces.
    pub replaces: Vec<String>,
    /// The display name.
    pub name: String,
    /// The description.
    pub description: String,
}

/// One file that could not be parsed or validated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileError {
    /// The file name or path.
    pub file: String,
    /// The definition id the file was expected to hold, when known.
    pub definition_id: Option<String>,
    /// What is wrong.
    pub message: String,
}

/// The valid candidates and the per-file errors of one source.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Parsed {
    pub candidates: Vec<Candidate>,
    pub errors: Vec<FileError>,
}

fn hash(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn stem_of(file: &str) -> Option<&str> {
    let name = file.rsplit('/').next().unwrap_or(file);
    name.strip_suffix(".yml")
        .or_else(|| name.strip_suffix(".yaml"))
}

/// Reads the definition files of a GitHub archive of the Prowlarr indexers
/// repository. The archive holds `definitions/v12` and `definitions/v11`;
/// an id present in both uses the v12 file, and v11 covers the ids with no
/// v12 file. Files below other folders are ignored after the entry limits
/// are checked.
///
/// The whole archive is refused when it is corrupt, holds a symlink, a
/// duplicate entry or an entry that leaves the archive directory, or
/// exceeds a size or entry limit. A file that fails to parse is reported in
/// [`Parsed::errors`] and skipped.
pub fn parse_archive(bytes: &[u8]) -> Result<Parsed, String> {
    if bytes.len() as u64 > MAX_ARCHIVE_BYTES {
        return Err(format!(
            "definition archive exceeds the {MAX_ARCHIVE_BYTES} byte limit"
        ));
    }
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|error| format!("invalid definition archive: {error}"))?;
    if archive.len() > MAX_ARCHIVE_ENTRIES {
        return Err(format!(
            "definition archive holds more than {MAX_ARCHIVE_ENTRIES} entries"
        ));
    }
    let mut names: HashSet<String> = HashSet::new();
    let mut unpacked: u64 = 0;
    let mut chosen: BTreeMap<String, (SchemaVersion, String, Vec<u8>)> = BTreeMap::new();
    for index in 0..archive.len() {
        let entry = archive
            .by_index(index)
            .map_err(|error| format!("invalid definition archive: {error}"))?;
        let name = entry
            .name()
            .map_err(|error| format!("invalid definition archive: {error}"))?
            .replace('\\', "/");
        if !names.insert(name.clone()) {
            return Err(format!("{name}: duplicate archive entry"));
        }
        let mode = entry.unix_mode();
        if mode.is_some_and(|mode| mode & 0o170_000 == 0o120_000) {
            return Err(format!("{name}: archive entry is a symlink"));
        }
        let checked = name.strip_suffix('/').unwrap_or(&name);
        check_archive_path(checked)?;
        if entry.is_dir() {
            continue;
        }
        if entry.size() > MAX_ARCHIVE_ENTRY_BYTES {
            return Err(format!("{name}: archive entry is too large"));
        }
        let mut data = Vec::new();
        let mut limited = entry.take(MAX_ARCHIVE_ENTRY_BYTES + 1);
        limited
            .read_to_end(&mut data)
            .map_err(|error| format!("{name}: cannot read archive entry: {error}"))?;
        if data.len() as u64 > MAX_ARCHIVE_ENTRY_BYTES {
            return Err(format!("{name}: archive entry is too large"));
        }
        unpacked += data.len() as u64;
        if unpacked > MAX_ARCHIVE_UNPACKED_BYTES {
            return Err(format!(
                "definition archive unpacks to more than {MAX_ARCHIVE_UNPACKED_BYTES} bytes"
            ));
        }
        let Some((stem, schema)) = definition_entry(&name) else {
            continue;
        };
        match chosen.get(&stem) {
            Some((current, _, _)) if current.number() >= schema.number() => {}
            _ => {
                chosen.insert(stem, (schema, name.clone(), data));
            }
        }
    }
    let mut parsed = Parsed::default();
    let mut stored: usize = 0;
    for (stem, (schema, file, bytes)) in chosen {
        match parse_definition_bytes(&file, schema, &bytes) {
            Ok(definition) => {
                let content = String::from_utf8(bytes).map_err(|error| {
                    format!("{file}: definition file is not valid UTF-8: {error}")
                })?;
                stored += content.len();
                if stored > MAX_STORED_BYTES {
                    return Err(format!(
                        "definitions exceed the {MAX_STORED_BYTES} byte stored limit"
                    ));
                }
                if parsed.candidates.iter().any(|c| c.id == definition.id) {
                    parsed.errors.push(FileError {
                        file,
                        message: format!("duplicate definition id `{}`", definition.id),
                        definition_id: Some(definition.id),
                    });
                    continue;
                }
                parsed.candidates.push(Candidate {
                    id: definition.id,
                    file,
                    schema_version: schema,
                    content_hash: hash(content.as_bytes()),
                    content,
                    replaces: definition.replaces,
                    name: definition.name,
                    description: definition.description,
                });
            }
            Err(error) => parsed.errors.push(FileError {
                file,
                definition_id: definition_id_hint(&bytes).or(Some(stem)),
                message: error.to_string(),
            }),
        }
    }
    parsed.candidates.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(parsed)
}

fn check_archive_path(name: &str) -> Result<(), String> {
    if name.starts_with('/') {
        return Err(format!(
            "{name}: archive entry leaves the archive directory"
        ));
    }
    if name.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && name.as_bytes().get(1) == Some(&b':')
    {
        return Err(format!(
            "{name}: archive entry leaves the archive directory"
        ));
    }
    if name
        .split('/')
        .any(|part| part == ".." || part == "." || part.is_empty())
    {
        return Err(format!(
            "{name}: archive entry leaves the archive directory"
        ));
    }
    Ok(())
}

/// The definition stem and schema version of an archive entry path, when the
/// path is `.../definitions/v11/<file>.yml` or `.../definitions/v12/<file>.yml`.
fn definition_entry(name: &str) -> Option<(String, SchemaVersion)> {
    let parts: Vec<&str> = name.split('/').collect();
    let index = parts.iter().position(|part| *part == "definitions")?;
    let schema = match *parts.get(index + 1)? {
        "v11" => SchemaVersion::V11,
        "v12" => SchemaVersion::V12,
        _ => return None,
    };
    if parts.len() != index + 3 {
        return None;
    }
    let stem = stem_of(parts[index + 2])?;
    Some((stem.to_owned(), schema))
}

/// Reads every definition file under a user-supplied folder. Files under a
/// `v12` folder are parsed with schema v12 and files under a `v11` folder
/// with v11; when both versions hold the same file name, v12 wins. A file
/// outside those folders is parsed as v11 and, when that fails, as v12, so a
/// flat folder of v11 definitions and a v12-only file both work.
///
/// The folder must exist and be readable; a read error fails the whole scan
/// so a missing mount never removes the stored custom definitions. A file
/// that fails to parse is reported in [`Parsed::errors`] and skipped.
pub fn parse_folder(root: &Path) -> Result<Parsed, String> {
    let metadata = std::fs::metadata(root)
        .map_err(|error| format!("cannot read the definitions folder: {error}"))?;
    if !metadata.is_dir() {
        return Err("the definitions folder path is not a folder".to_owned());
    }
    let mut files = Vec::new();
    collect_files(root, root, 0, &mut files)?;
    files.sort_by(|a, b| a.relative.cmp(&b.relative));
    let mut chosen: BTreeMap<String, (SchemaVersion, String, PathBuf)> = BTreeMap::new();
    let mut flat: Vec<(String, PathBuf)> = Vec::new();
    for file in files {
        match file.schema {
            Some(schema) => {
                let name = file.relative.rsplit('/').next().unwrap_or(&file.relative);
                let Some(stem) = stem_of(name) else {
                    continue;
                };
                // Group by stem, preferring the newer schema.
                let entry = chosen.entry(stem.to_owned());
                match entry {
                    std::collections::btree_map::Entry::Occupied(mut existing) => {
                        if schema.number() > existing.get().0.number() {
                            existing.insert((schema, file.relative, file.path));
                        }
                    }
                    std::collections::btree_map::Entry::Vacant(slot) => {
                        slot.insert((schema, file.relative, file.path));
                    }
                }
            }
            None => flat.push((file.relative, file.path)),
        }
    }
    let mut parsed = Parsed::default();
    let mut stored: usize = 0;
    let mut seen_ids: BTreeSet<String> = BTreeSet::new();
    for (stem, (schema, relative, path)) in chosen {
        let bytes = match read_limited(&path, &relative) {
            Ok(bytes) => bytes,
            Err(message) => {
                parsed.errors.push(FileError {
                    file: relative,
                    definition_id: Some(stem),
                    message,
                });
                continue;
            }
        };
        match parse_definition_bytes(&relative, schema, &bytes) {
            Ok(definition) => {
                push_candidate(
                    &mut parsed,
                    &mut stored,
                    &mut seen_ids,
                    relative,
                    schema,
                    definition,
                    bytes,
                )?;
            }
            Err(error) => parsed.errors.push(FileError {
                file: relative,
                definition_id: definition_id_hint(&bytes).or(Some(stem)),
                message: error.to_string(),
            }),
        }
    }
    for (relative, path) in flat {
        let bytes = match read_limited(&path, &relative) {
            Ok(bytes) => bytes,
            Err(message) => {
                parsed.errors.push(FileError {
                    definition_id: stem_of(&relative).map(str::to_owned),
                    message,
                    file: relative,
                });
                continue;
            }
        };
        // A flat folder holds v11 definitions mostly; a file with a v12-only
        // filter falls through to the newer schema.
        match parse_definition_bytes(&relative, SchemaVersion::V11, &bytes) {
            Ok(definition) => {
                push_candidate(
                    &mut parsed,
                    &mut stored,
                    &mut seen_ids,
                    relative,
                    SchemaVersion::V11,
                    definition,
                    bytes,
                )?;
            }
            Err(v11_error) => match parse_definition_bytes(&relative, SchemaVersion::V12, &bytes) {
                Ok(definition) => {
                    push_candidate(
                        &mut parsed,
                        &mut stored,
                        &mut seen_ids,
                        relative,
                        SchemaVersion::V12,
                        definition,
                        bytes,
                    )?;
                }
                Err(_) => {
                    let definition_id = definition_id_hint(&bytes)
                        .or_else(|| stem_of(&relative).map(str::to_owned));
                    parsed.errors.push(FileError {
                        definition_id,
                        message: v11_error.to_string(),
                        file: relative,
                    });
                }
            },
        }
    }
    parsed.candidates.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(parsed)
}

fn push_candidate(
    parsed: &mut Parsed,
    stored: &mut usize,
    seen_ids: &mut BTreeSet<String>,
    file: String,
    schema: SchemaVersion,
    definition: crate::model::Definition,
    bytes: Vec<u8>,
) -> Result<(), String> {
    let content = String::from_utf8(bytes)
        .map_err(|error| format!("{file}: definition file is not valid UTF-8: {error}"))?;
    if !seen_ids.insert(definition.id.clone()) {
        parsed.errors.push(FileError {
            definition_id: Some(definition.id),
            message: "duplicate definition id".to_owned(),
            file,
        });
        return Ok(());
    }
    *stored += content.len();
    if *stored > MAX_STORED_BYTES {
        return Err(format!(
            "definitions exceed the {MAX_STORED_BYTES} byte stored limit"
        ));
    }
    parsed.candidates.push(Candidate {
        id: definition.id,
        file,
        schema_version: schema,
        content_hash: hash(content.as_bytes()),
        content,
        replaces: definition.replaces,
        name: definition.name,
        description: definition.description,
    });
    Ok(())
}

fn read_limited(path: &Path, label: &str) -> Result<Vec<u8>, String> {
    let file = File::open(path).map_err(|error| format!("{label}: cannot open: {error}"))?;
    let mut bytes = Vec::new();
    file.take(MAX_DEFINITION_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("{label}: cannot read: {error}"))?;
    Ok(bytes)
}

struct FolderFile {
    path: PathBuf,
    relative: String,
    schema: Option<SchemaVersion>,
}

fn collect_files(
    root: &Path,
    dir: &Path,
    depth: usize,
    out: &mut Vec<FolderFile>,
) -> Result<(), String> {
    let entries = std::fs::read_dir(dir)
        .map_err(|error| format!("cannot read the definitions folder: {error}"))?;
    for entry in entries {
        let entry =
            entry.map_err(|error| format!("cannot read the definitions folder: {error}"))?;
        let file_type = entry
            .file_type()
            .map_err(|error| format!("cannot read the definitions folder: {error}"))?;
        if file_type.is_symlink() {
            continue;
        }
        let path = entry.path();
        if file_type.is_dir() {
            if depth >= MAX_FOLDER_DEPTH {
                return Err(format!(
                    "the definitions folder is nested deeper than {MAX_FOLDER_DEPTH} levels"
                ));
            }
            collect_files(root, &path, depth + 1, out)?;
            continue;
        }
        if !file_type.is_file() {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !(name.ends_with(".yml") || name.ends_with(".yaml")) {
            continue;
        }
        if out.len() >= MAX_FOLDER_FILES {
            return Err(format!(
                "the definitions folder holds more than {MAX_FOLDER_FILES} definition files"
            ));
        }
        let Ok(relative) = path.strip_prefix(root) else {
            continue;
        };
        let relative = relative
            .components()
            .map(|part| part.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        let schema = relative
            .split('/')
            .filter_map(|part| match part {
                "v11" => Some(SchemaVersion::V11),
                "v12" => Some(SchemaVersion::V12),
                _ => None,
            })
            .next();
        out.push(FolderFile {
            path,
            relative,
            schema,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    fn yaml(id: &str) -> String {
        format!(
            r#"id: {id}
name: {id}
description: A test definition
language: en-US
type: public
encoding: UTF-8
links:
  - https://example.test/
caps:
  categories:
    '1': Movies
  modes:
    search: [q]
settings: []
search:
  paths:
    - path: search
  rows:
    selector: "table tr"
  fields:
    category:
      selector: a.category
    title:
      selector: a.title
    size:
      selector: td.size
    seeders:
      selector: td.seeders
    download:
      selector: a.download
      attribute: href
"#
        )
    }

    fn archive(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (name, bytes) in entries {
            writer.start_file((*name).to_owned(), options).unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    #[test]
    fn parse_archive_prefers_v12_and_falls_back_to_v11() {
        let v11 = yaml("old");
        let v12 = yaml("new");
        let bytes = archive(&[
            ("Indexers-master/definitions/v11/old.yml", v11.as_bytes()),
            ("Indexers-master/definitions/v12/old.yml", v12.as_bytes()),
            (
                "Indexers-master/definitions/v11/only11.yml",
                yaml("only11").as_bytes(),
            ),
            (
                "Indexers-master/definitions/v12/only12.yml",
                yaml("only12").as_bytes(),
            ),
        ]);
        let parsed = parse_archive(&bytes).unwrap();
        assert!(parsed.errors.is_empty(), "{:?}", parsed.errors);
        let ids: Vec<&str> = parsed.candidates.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["new", "only11", "only12"]);
        let only11 = parsed.candidates.iter().find(|c| c.id == "only11").unwrap();
        assert_eq!(only11.schema_version, SchemaVersion::V11);
        let only12 = parsed.candidates.iter().find(|c| c.id == "only12").unwrap();
        assert_eq!(only12.schema_version, SchemaVersion::V12);
    }

    #[test]
    fn parse_archive_skips_a_broken_file_and_reports_it() {
        let bytes = archive(&[
            (
                "Indexers-master/definitions/v11/good.yml",
                yaml("good").as_bytes(),
            ),
            ("Indexers-master/definitions/v11/bad.yml", b"id: [unclosed"),
        ]);
        let parsed = parse_archive(&bytes).unwrap();
        assert_eq!(parsed.candidates.len(), 1);
        assert_eq!(parsed.candidates[0].id, "good");
        assert_eq!(parsed.errors.len(), 1);
        assert_eq!(parsed.errors[0].definition_id.as_deref(), Some("bad"));
    }

    #[test]
    fn parse_archive_refuses_bad_entries() {
        let bad_path = archive(&[("..\\evil.yml", b"x")]);
        assert!(parse_archive(&bad_path).unwrap_err().contains("leaves"));
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        writer
            .add_symlink(
                "Indexers-master/definitions/v11/link.yml",
                "/etc/passwd",
                options,
            )
            .unwrap();
        let link = writer.finish().unwrap().into_inner();
        assert!(parse_archive(&link).unwrap_err().contains("symlink"));
        let not_zip = b"not a zip";
        assert!(parse_archive(not_zip).unwrap_err().contains("invalid"));
    }

    #[test]
    fn parse_folder_prefers_a_versioned_file_and_falls_back() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("v11")).unwrap();
        std::fs::create_dir_all(root.join("v12")).unwrap();
        std::fs::write(root.join("v11/both.yml"), yaml("old")).unwrap();
        std::fs::write(root.join("v12/both.yml"), yaml("new")).unwrap();
        std::fs::write(root.join("v11/older.yml"), yaml("older")).unwrap();
        let parsed = parse_folder(root).unwrap();
        let ids: Vec<&str> = parsed.candidates.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["new", "older"]);
        assert_eq!(
            parsed
                .candidates
                .iter()
                .find(|c| c.id == "older")
                .unwrap()
                .schema_version,
            SchemaVersion::V11
        );
    }

    #[test]
    fn parse_folder_reads_flat_files_and_reports_parse_errors() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("flat.yml"), yaml("flat")).unwrap();
        std::fs::write(root.join("broken.yml"), b"id: [unclosed").unwrap();
        let parsed = parse_folder(root).unwrap();
        assert_eq!(parsed.candidates.len(), 1);
        assert_eq!(parsed.candidates[0].id, "flat");
        assert_eq!(parsed.errors.len(), 1);
        assert_eq!(parsed.errors[0].definition_id.as_deref(), Some("broken"));
    }

    #[test]
    fn a_missing_folder_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("nope");
        assert!(parse_folder(&missing).is_err());
    }

    #[test]
    fn parse_archive_refuses_duplicate_and_unsafe_entries() {
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        writer.start_file("definitions/v11/a.yml", options).unwrap();
        writer.write_all(&yaml("a").into_bytes()).unwrap();
        writer
            .start_file("definitions/v11\\a.yml", options)
            .unwrap();
        writer.write_all(&yaml("b").into_bytes()).unwrap();
        let duplicate = writer.finish().unwrap().into_inner();
        assert!(
            parse_archive(&duplicate)
                .unwrap_err()
                .contains("duplicate archive entry")
        );

        let dir_traversal = archive(&[("Indexers-master/../dir/", b"")]);
        assert!(
            parse_archive(&dir_traversal)
                .unwrap_err()
                .contains("leaves the archive directory")
        );
        let drive = archive(&[("C:/evil.yml", b"x")]);
        assert!(
            parse_archive(&drive)
                .unwrap_err()
                .contains("leaves the archive directory")
        );
        let nested = archive(&[(
            "Indexers-master/definitions/v11/ok.yml",
            yaml("ok").as_bytes(),
        )]);
        assert_eq!(parse_archive(&nested).unwrap().candidates.len(), 1);
    }

    #[test]
    fn parse_archive_refuses_oversize_files_and_too_many_entries() {
        let too_big = vec![0u8; MAX_ARCHIVE_BYTES as usize + 1];
        assert!(parse_archive(&too_big).unwrap_err().contains("byte limit"));

        let entry = vec![b'x'; MAX_ARCHIVE_ENTRY_BYTES as usize + 1];
        let big_entry = archive(&[("Indexers-master/definitions/v11/big.yml", &entry)]);
        assert!(parse_archive(&big_entry).unwrap_err().contains("too large"));

        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for index in 0..=MAX_ARCHIVE_ENTRIES {
            writer
                .start_file(
                    format!("Indexers-master/definitions/v11/f{index}.yml"),
                    options,
                )
                .unwrap();
        }
        let too_many = writer.finish().unwrap().into_inner();
        assert!(parse_archive(&too_many).unwrap_err().contains("more than"));
    }

    #[test]
    fn parse_errors_use_the_yaml_id_when_the_stem_differs() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let broken = "id: actual\nname: Broken\n";
        std::fs::write(root.join("stem.yml"), broken).unwrap();
        let parsed = parse_folder(root).unwrap();
        assert_eq!(parsed.candidates.len(), 0);
        assert_eq!(parsed.errors.len(), 1);
        assert_eq!(parsed.errors[0].definition_id.as_deref(), Some("actual"));

        let archive = archive(&[(
            "Indexers-master/definitions/v11/stem.yml",
            broken.as_bytes(),
        )]);
        let parsed = parse_archive(&archive).unwrap();
        assert_eq!(parsed.errors.len(), 1);
        assert_eq!(parsed.errors[0].definition_id.as_deref(), Some("actual"));
    }

    #[test]
    fn parse_archive_duplicate_id_error_reports_the_yaml_id() {
        let bytes = archive(&[
            (
                "Indexers-master/definitions/v11/one.yml",
                yaml("same").as_bytes(),
            ),
            (
                "Indexers-master/definitions/v11/two.yml",
                yaml("same").as_bytes(),
            ),
        ]);
        let parsed = parse_archive(&bytes).unwrap();
        assert_eq!(parsed.errors.len(), 1);
        assert_eq!(parsed.errors[0].definition_id.as_deref(), Some("same"));
    }

    #[test]
    fn parse_folder_refuses_deep_or_large_folders() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut deep = root.to_path_buf();
        for _ in 0..=MAX_FOLDER_DEPTH {
            deep.push("d");
        }
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("a.yml"), yaml("a")).unwrap();
        assert!(parse_folder(root).unwrap_err().contains("deeper"));

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for index in 0..=MAX_FOLDER_FILES {
            std::fs::write(root.join(format!("f{index}.yml")), b"id: x").unwrap();
        }
        assert!(parse_folder(root).unwrap_err().contains("more than"));
    }
}
