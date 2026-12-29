//! The TRaSH guide data: parsing of the published JSON files (issue #130).

use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const CUSTOM_FORMAT: &str = "custom_format";
pub const CF_GROUP: &str = "cf_group";
pub const QUALITY_PROFILE: &str = "quality_profile";
pub const QUALITY_SIZE: &str = "quality_size";

/// The largest guide file read from an archive.
const MAX_ENTRY_BYTES: u64 = 16 * 1024 * 1024;
const MAX_ARCHIVE_ENTRIES_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    CustomFormat,
    CfGroup,
    QualityProfile,
    QualitySize,
}

impl Kind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CustomFormat => CUSTOM_FORMAT,
            Self::CfGroup => CF_GROUP,
            Self::QualityProfile => QUALITY_PROFILE,
            Self::QualitySize => QUALITY_SIZE,
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            CUSTOM_FORMAT => Some(Self::CustomFormat),
            CF_GROUP => Some(Self::CfGroup),
            QUALITY_PROFILE => Some(Self::QualityProfile),
            QUALITY_SIZE => Some(Self::QualitySize),
            _ => None,
        }
    }

    /// The folder under a guide tree that holds this kind.
    const fn folder(self) -> &'static str {
        match self {
            Self::CustomFormat => "cf",
            Self::CfGroup => "cf-groups",
            Self::QualityProfile => "quality-profiles",
            Self::QualitySize => "quality-size",
        }
    }

    const ALL: [Self; 4] = [
        Self::CustomFormat,
        Self::CfGroup,
        Self::QualityProfile,
        Self::QualitySize,
    ];
}

/// Which guide tree an item came from: the Radarr tree (`movie`) or the
/// Sonarr tree (`show`). The two trees publish separate files, so the same
/// trash id may exist once per tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaKind {
    Movie,
    Show,
}

impl MediaKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Movie => "movie",
            Self::Show => "show",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "movie" => Some(Self::Movie),
            "show" => Some(Self::Show),
            _ => None,
        }
    }

    /// The guide tree root, relative to the guide repository root.
    const fn base(self) -> &'static str {
        match self {
            Self::Movie => "docs/json/radarr/",
            Self::Show => "docs/json/sonarr/",
        }
    }

    const ALL: [Self; 2] = [Self::Movie, Self::Show];
}

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub media_kind: MediaKind,
    pub kind: Kind,
    pub trash_id: String,
    pub name: String,
    pub description: Option<String>,
    /// The guide page for this item, when the guide JSON carries a valid one.
    pub trash_url: Option<String>,
    pub data: serde_json::Value,
}

/// A `trash_url` is kept only when it points at the TRaSH guides site over
/// HTTPS. Anything else (another host, plain HTTP, whitespace) is dropped so
/// a guide file cannot turn the browser's guide link into an arbitrary URL.
pub fn valid_trash_url(value: Option<&str>) -> Option<String> {
    let url = value?.trim();
    if url.len() > 512
        || url.bytes().any(|b| b <= b' ' || b == 0x7f)
        || !url.starts_with("https://trash-guides.info/")
    {
        return None;
    }
    Some(url.to_owned())
}

/// Where the guide is downloaded from. `archive` is the base URL; `{archive}/{sha}`
/// is one commit's zip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    pub commits: String,
    pub archive: String,
}

impl Default for Source {
    fn default() -> Self {
        Self {
            commits: "https://api.github.com/repos/TRaSH-Guides/Guides/commits/master".to_owned(),
            archive: "https://codeload.github.com/TRaSH-Guides/Guides/zip".to_owned(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct GuideCustomFormat {
    pub trash_id: String,
    /// Scores keyed by score set name (`trash_score_set`) or `default`.
    #[serde(default)]
    pub trash_scores: BTreeMap<String, i32>,
    #[serde(flatten)]
    pub format: crate::custom_format::CustomFormat,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GroupFormat {
    pub name: String,
    pub trash_id: String,
    #[serde(default)]
    pub required: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct GroupProfiles {
    #[serde(default)]
    pub include: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CustomFormatGroup {
    pub trash_id: String,
    pub name: String,
    #[serde(default)]
    pub trash_description: Option<String>,
    #[serde(default)]
    pub custom_formats: Vec<GroupFormat>,
    #[serde(default)]
    pub quality_profiles: Option<GroupProfiles>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GuideProfile {
    pub trash_id: String,
    pub name: String,
    #[serde(default)]
    pub trash_description: Option<String>,
    #[serde(default, rename = "upgradeAllowed")]
    pub upgrade_allowed: bool,
    pub cutoff: String,
    #[serde(default, rename = "minFormatScore")]
    pub min_format_score: i32,
    #[serde(default, rename = "cutoffFormatScore")]
    pub cutoff_format_score: i32,
    #[serde(default = "default_min_upgrade", rename = "minUpgradeFormatScore")]
    pub min_upgrade_format_score: i32,
    #[serde(default)]
    pub language: String,
    /// The score set this profile reads from each custom format's
    /// `trash_scores`; absent when it uses `default`.
    #[serde(default)]
    pub trash_score_set: Option<String>,
    #[serde(default)]
    pub items: Vec<GuideProfileItem>,
    #[serde(default, rename = "formatItems")]
    pub format_items: BTreeMap<String, String>,
    /// Quality size sets the guide names, by set type (`series` in the
    /// Sonarr tree), with each set's quality size trash id.
    #[serde(default, rename = "trash_quality_definition")]
    pub trash_quality_definition: BTreeMap<String, String>,
}

impl GuideCustomFormat {
    /// The score this format gives a profile: its `trash_score_set` entry,
    /// then `default`, then 0.
    pub fn score_for(&self, profile: &GuideProfile) -> i32 {
        profile
            .trash_score_set
            .as_deref()
            .and_then(|set| self.trash_scores.get(set))
            .or_else(|| self.trash_scores.get("default"))
            .copied()
            .unwrap_or(0)
    }
}

fn default_min_upgrade() -> i32 {
    1
}

#[derive(Debug, Clone, Deserialize)]
pub struct GuideProfileItem {
    pub name: String,
    #[serde(default)]
    pub allowed: bool,
    #[serde(default)]
    pub items: Option<Vec<String>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct QualitySize {
    pub trash_id: String,
    #[serde(default, rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub qualities: Vec<QualitySizeEntry>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct QualitySizeEntry {
    pub quality: String,
    pub min: f64,
    #[serde(default)]
    pub preferred: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
}

/// SHA-256 of the canonical JSON bytes of `value`, lowercase hex.
pub fn hash(value: &serde_json::Value) -> String {
    let bytes = serde_json::to_vec(&canonical(value)).unwrap_or_default();
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Copy of `value` with object keys sorted, whatever the map implementation.
fn canonical(value: &serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Object(map) => {
            let sorted: BTreeMap<&String, serde_json::Value> =
                map.iter().map(|(k, v)| (k, canonical(v))).collect();
            serde_json::Value::Object(sorted.into_iter().map(|(k, v)| (k.clone(), v)).collect())
        }
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.iter().map(canonical).collect())
        }
        other => other.clone(),
    }
}

/// Maps a path relative to the guide root to its media kind and kind.
/// Subfolders are ignored.
fn classify(path: &str) -> Option<(MediaKind, Kind)> {
    for media_kind in MediaKind::ALL {
        let Some(rest) = path.strip_prefix(media_kind.base()) else {
            continue;
        };
        let (folder, file) = rest.split_once('/')?;
        if file.contains('/') || !file.ends_with(".json") {
            return None;
        }
        return Kind::ALL
            .into_iter()
            .find(|k| k.folder() == folder)
            .map(|kind| (media_kind, kind));
    }
    None
}

fn build(media_kind: MediaKind, kind: Kind, file: &str, bytes: &[u8]) -> Result<Item, String> {
    let data: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|e| format!("{file}: {e}"))?;
    let text = |key: &str| data.get(key).and_then(|v| v.as_str()).map(str::to_owned);
    let trash_id = text("trash_id").ok_or_else(|| format!("{file}: missing trash_id"))?;
    let stem = Path::new(file)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_owned();
    let (name, description) = match kind {
        Kind::QualitySize => (stem, None),
        Kind::CustomFormat => (
            text("name").ok_or_else(|| format!("{file}: missing name"))?,
            None,
        ),
        Kind::CfGroup | Kind::QualityProfile => (
            text("name").ok_or_else(|| format!("{file}: missing name"))?,
            text("trash_description"),
        ),
    };
    Ok(Item {
        media_kind,
        kind,
        trash_id,
        name,
        description,
        trash_url: valid_trash_url(text("trash_url").as_deref()),
        data,
    })
}

fn sorted(mut items: Vec<Item>) -> Result<Vec<Item>, String> {
    items.sort_by(|a, b| {
        (a.media_kind.as_str(), a.kind.as_str(), &a.name, &a.trash_id).cmp(&(
            b.media_kind.as_str(),
            b.kind.as_str(),
            &b.name,
            &b.trash_id,
        ))
    });
    let mut seen = std::collections::HashSet::new();
    for item in &items {
        if !seen.insert((
            item.media_kind.as_str(),
            item.kind.as_str(),
            item.trash_id.as_str(),
        )) {
            return Err(format!("duplicate trash_id {}", item.trash_id));
        }
    }
    Ok(items)
}

/// Parses a GitHub archive of the TRaSH-Guides repository (zip).
pub fn parse_archive(bytes: &[u8]) -> Result<Vec<Item>, String> {
    parse_archive_with_budget(bytes, MAX_ARCHIVE_ENTRIES_BYTES)
}

fn parse_archive_with_budget(bytes: &[u8], budget: u64) -> Result<Vec<Item>, String> {
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes))
        .map_err(|e| format!("invalid guide archive: {e}"))?;
    let mut items = Vec::new();
    let mut total = 0u64;
    for i in 0..zip.len() {
        let mut entry = zip
            .by_index(i)
            .map_err(|e| format!("invalid guide archive: {e}"))?;
        if entry.is_dir() {
            continue;
        }
        let name = entry
            .name()
            .map_err(|e| format!("invalid guide archive: {e}"))?
            .replace('\\', "/");
        // The first path component is the archive root.
        let Some((_, relative)) = name.split_once('/') else {
            continue;
        };
        let Some((media_kind, kind)) = classify(relative) else {
            continue;
        };
        if entry.size() > MAX_ENTRY_BYTES {
            return Err(format!("{name}: file is too large"));
        }
        let remaining = budget.saturating_sub(total);
        if remaining == 0 {
            return Err(format!("{name}: archive contents are too large"));
        }
        let mut buf = Vec::new();
        (&mut entry)
            .take(MAX_ENTRY_BYTES.min(remaining) + 1)
            .read_to_end(&mut buf)
            .map_err(|e| format!("{name}: {e}"))?;
        if buf.len() as u64 > MAX_ENTRY_BYTES || buf.len() as u64 > remaining {
            return Err(format!("{name}: file is too large"));
        }
        total += buf.len() as u64;
        items.push(build(media_kind, kind, &name, &buf)?);
    }
    sorted(items)
}

/// Parses a local copy of the guide folder. The root contains
/// `docs/json/radarr/...` and `docs/json/sonarr/...`.
pub fn parse_dir(root: &Path) -> Result<Vec<Item>, String> {
    let mut items = Vec::new();
    for media_kind in MediaKind::ALL {
        for kind in Kind::ALL {
            let dir = root.join(media_kind.base()).join(kind.folder());
            let entries = std::fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            for entry in entries {
                let path = entry.map_err(|e| format!("{}: {e}", dir.display()))?.path();
                if !path.is_file() || path.extension().and_then(|e| e.to_str()) != Some("json") {
                    continue;
                }
                let file = path.display().to_string();
                let bytes = std::fs::read(&path).map_err(|e| format!("{file}: {e}"))?;
                items.push(build(media_kind, kind, &file, &bytes)?);
            }
        }
    }
    sorted(items)
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/trash_guides");

    fn count(items: &[Item], media_kind: MediaKind, kind: Kind) -> usize {
        items
            .iter()
            .filter(|i| i.kind == kind && i.media_kind == media_kind)
            .count()
    }

    #[test]
    fn parses_fixture_dir() {
        let items = parse_dir(Path::new(FIXTURES)).unwrap();
        assert_eq!(items.len(), 16);
        for media_kind in MediaKind::ALL {
            assert_eq!(
                count(&items, media_kind, Kind::CfGroup),
                1,
                "{media_kind:?}"
            );
            assert_eq!(
                count(&items, media_kind, Kind::QualitySize),
                1,
                "{media_kind:?}"
            );
        }
        assert_eq!(count(&items, MediaKind::Movie, Kind::QualityProfile), 1);
        assert_eq!(count(&items, MediaKind::Show, Kind::QualityProfile), 3);
        assert_eq!(count(&items, MediaKind::Movie, Kind::CustomFormat), 3);
        assert_eq!(count(&items, MediaKind::Show, Kind::CustomFormat), 5);
        assert!(items.iter().all(|i| !i.trash_id.is_empty()));
        let find = |media_kind: MediaKind, name: &str| {
            items
                .iter()
                .find(|i| i.media_kind == media_kind && i.name == name)
                .unwrap()
        };
        let hdr = find(MediaKind::Movie, "HDR");
        let parsed: GuideCustomFormat = serde_json::from_value(hdr.data.clone()).unwrap();
        assert_eq!(parsed.format.specifications.len(), 7);
        // Items whose guide JSON has no trash_url keep none.
        assert!(hdr.trash_url.is_none());
        let sonarr_hdr = find(MediaKind::Show, "HDR");
        assert_ne!(sonarr_hdr.trash_id, hdr.trash_id);
        let parsed: GuideCustomFormat = serde_json::from_value(sonarr_hdr.data.clone()).unwrap();
        assert_eq!(parsed.format.specifications.len(), 2);
        let find_size = |media_kind: MediaKind| {
            items
                .iter()
                .find(|i| i.media_kind == media_kind && i.kind == Kind::QualitySize)
                .unwrap()
        };
        assert_eq!(find_size(MediaKind::Movie).name, "movie");
        assert!(find_size(MediaKind::Movie).description.is_none());
        assert_eq!(find_size(MediaKind::Show).name, "series");
        let profile = find(MediaKind::Movie, "HD Bluray + WEB");
        assert_eq!(
            profile.trash_url.as_deref(),
            Some("https://trash-guides.info/Radarr/radarr-setup-quality-profiles/#hd-bluray-web")
        );
        let sonarr_profile = find(MediaKind::Show, "Remux + WEB 2160p");
        assert_eq!(
            sonarr_profile.trash_url.as_deref(),
            Some("https://trash-guides.info/Sonarr/sonarr-setup-quality-profiles/#remux-web-2160p")
        );
    }

    #[test]
    fn only_https_trash_guide_urls_are_kept() {
        assert_eq!(
            valid_trash_url(Some("https://trash-guides.info/Radarr/#x")).as_deref(),
            Some("https://trash-guides.info/Radarr/#x")
        );
        assert!(valid_trash_url(Some("http://trash-guides.info/x")).is_none());
        assert!(valid_trash_url(Some("https://example.com/x")).is_none());
        assert!(valid_trash_url(Some("https://trash-guides.info.evil.com/x")).is_none());
        assert!(valid_trash_url(Some("https://trash-guides.info/x y")).is_none());
        assert!(valid_trash_url(None).is_none());
    }

    #[test]
    fn missing_dir_is_error() {
        assert!(parse_dir(Path::new(FIXTURES).join("nope").as_path()).is_err());
    }

    fn zip_of(entries: &[(&str, &str)]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (name, body) in entries {
            writer.start_file(*name, options).unwrap();
            writer.write_all(body.as_bytes()).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    #[test]
    fn parses_archive() {
        let hdr =
            std::fs::read_to_string(format!("{FIXTURES}/docs/json/radarr/cf/hdr.json")).unwrap();
        let sonarr_hdr =
            std::fs::read_to_string(format!("{FIXTURES}/docs/json/sonarr/cf/hdr.json")).unwrap();
        let bytes = zip_of(&[
            ("Guides-master/docs/json/radarr/cf/hdr.json", &hdr),
            ("Guides-master/docs/json/sonarr/cf/hdr.json", &sonarr_hdr),
            ("Guides-master/docs/json/radarr/cf/sub/x.json", "{}"),
            ("Guides-master/docs/json/sonarr/naming/a.json", "{}"),
            ("Guides-master/docs/json/radarr/naming/a.json", "{}"),
        ]);
        let items = parse_archive(&bytes).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].media_kind, MediaKind::Movie);
        assert_eq!(items[0].kind, Kind::CustomFormat);
        assert_eq!(items[1].media_kind, MediaKind::Show);
        assert_eq!(items[1].kind, Kind::CustomFormat);
        let empty = zip_of(&[("Guides-master/README.md", "x")]);
        assert!(parse_archive(&empty).unwrap().is_empty());
    }

    #[test]
    fn same_trash_id_in_both_trees_is_not_a_duplicate() {
        let cf = r#"{"trash_id":"a","name":"A","specifications":[]}"#;
        let bytes = zip_of(&[
            ("Guides-master/docs/json/radarr/cf/a.json", cf),
            ("Guides-master/docs/json/sonarr/cf/b.json", cf),
        ]);
        let items = parse_archive(&bytes).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].media_kind, MediaKind::Movie);
        assert_eq!(items[1].media_kind, MediaKind::Show);
    }

    #[test]
    fn archive_respects_cumulative_decompressed_budget() {
        let item = r#"{"trash_id":"a","name":"A","specifications":[]}"#;
        let bytes = zip_of(&[
            ("Guides-master/docs/json/radarr/cf/a.json", item),
            ("Guides-master/docs/json/radarr/cf/b.json", item),
        ]);
        assert!(parse_archive_with_budget(&bytes, item.len() as u64 + 1).is_err());
    }

    #[test]
    fn duplicate_trash_id_is_error() {
        let cf = r#"{"trash_id":"a","name":"A","specifications":[]}"#;
        let bytes = zip_of(&[
            ("Guides-master/docs/json/radarr/cf/a.json", cf),
            ("Guides-master/docs/json/radarr/cf/b.json", cf),
        ]);
        let error = parse_archive(&bytes).unwrap_err();
        assert!(error.contains("duplicate trash_id a"));
        let bytes = zip_of(&[
            ("Guides-master/docs/json/sonarr/cf/a.json", cf),
            ("Guides-master/docs/json/sonarr/cf/b.json", cf),
        ]);
        let error = parse_archive(&bytes).unwrap_err();
        assert!(error.contains("duplicate trash_id a"));
    }

    #[test]
    fn media_kind_parses_its_stored_names() {
        assert_eq!(MediaKind::parse("movie"), Some(MediaKind::Movie));
        assert_eq!(MediaKind::parse("show"), Some(MediaKind::Show));
        assert_eq!(MediaKind::parse("series"), None);
        assert_eq!(MediaKind::Movie.as_str(), "movie");
        assert_eq!(MediaKind::Show.as_str(), "show");
    }

    #[test]
    fn hash_is_stable() {
        let a = serde_json::json!({"a": 1, "b": [1, 2]});
        let b = serde_json::json!({"b": [1, 2], "a": 1});
        assert_eq!(hash(&a), hash(&b));
        assert_ne!(hash(&a), hash(&serde_json::json!({"a": 2})));
        assert_eq!(hash(&a).len(), 64);
    }

    #[test]
    fn parses_profile() {
        let text = std::fs::read_to_string(format!(
            "{FIXTURES}/docs/json/radarr/quality-profiles/hd-bluray-web.json"
        ))
        .unwrap();
        let profile: GuideProfile = serde_json::from_str(&text).unwrap();
        assert_eq!(profile.format_items.len(), 3);
        assert_eq!(profile.min_upgrade_format_score, 1);
        assert_eq!(profile.trash_score_set, None);
        let text = std::fs::read_to_string(format!(
            "{FIXTURES}/docs/json/sonarr/quality-profiles/anime-remux-1080p.json"
        ))
        .unwrap();
        let profile: GuideProfile = serde_json::from_str(&text).unwrap();
        assert_eq!(profile.trash_score_set.as_deref(), Some("anime-sonarr"));
    }

    #[test]
    fn profile_score_uses_the_score_set_then_default() {
        let profile = |score_set: Option<&str>| -> GuideProfile {
            let mut value = serde_json::json!({
                "trash_id": "p",
                "name": "P",
                "cutoff": "Bluray-1080p"
            });
            if let Some(score_set) = score_set {
                value["trash_score_set"] = serde_json::json!(score_set);
            }
            serde_json::from_value(value).unwrap()
        };
        let format = |scores: serde_json::Value| -> GuideCustomFormat {
            serde_json::from_value(serde_json::json!({
                "trash_id": "f",
                "name": "F",
                "trash_scores": scores
            }))
            .unwrap()
        };
        let anime = format(serde_json::json!({
            "default": 1900,
            "anime-sonarr": 975,
            "french-multi-vf": 0
        }));
        assert_eq!(anime.score_for(&profile(Some("anime-sonarr"))), 975);
        // A zero in the named set wins over the default.
        assert_eq!(anime.score_for(&profile(Some("french-multi-vf"))), 0);
        assert_eq!(anime.score_for(&profile(None)), 1900);
        assert_eq!(anime.score_for(&profile(Some("german-anime"))), 1900);
        let not_french = format(serde_json::json!({
            "french-multi-vf": -10000,
            "french-vostfr": 0
        }));
        assert_eq!(
            not_french.score_for(&profile(Some("french-multi-vf"))),
            -10000
        );
        assert_eq!(not_french.score_for(&profile(None)), 0);
    }
}
