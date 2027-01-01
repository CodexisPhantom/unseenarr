//! Standard Newznab categories, tracker category mapping and definition caps.
//!
//! Category ids, the category tree and custom category ids follow Prowlarr
//! (issue #709), so existing Sonarr and Radarr category choices keep working.

use std::collections::HashSet;

use sha1::{Digest, Sha1};
use unseenarr_core::indexer::{Caps as IndexerCaps, Category, SearchMode};

use crate::model::{
    BookSearchParam, Categories, Definition, MovieSearchParam, MusicSearchParam, SearchParam,
    SettingField, SettingType, TvSearchParam,
};

/// One standard Newznab category with its Prowlarr id and name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StandardCategory {
    /// The Newznab category id Prowlarr uses.
    pub id: u32,
    /// The category name as written in definitions.
    pub name: &'static str,
}

/// The standard Newznab categories in Prowlarr's order.
///
/// The legacy 0000 family repeats the 8000 names. Name lookups return the
/// first match, which is the 8000 family Prowlarr maps definitions to.
pub const STANDARD_CATEGORIES: &[StandardCategory] = &[
    StandardCategory {
        id: 1000,
        name: "Console",
    },
    StandardCategory {
        id: 1010,
        name: "Console/NDS",
    },
    StandardCategory {
        id: 1020,
        name: "Console/PSP",
    },
    StandardCategory {
        id: 1030,
        name: "Console/Wii",
    },
    StandardCategory {
        id: 1040,
        name: "Console/XBox",
    },
    StandardCategory {
        id: 1050,
        name: "Console/XBox 360",
    },
    StandardCategory {
        id: 1060,
        name: "Console/Wiiware",
    },
    StandardCategory {
        id: 1070,
        name: "Console/XBox 360 DLC",
    },
    StandardCategory {
        id: 1080,
        name: "Console/PS3",
    },
    StandardCategory {
        id: 1090,
        name: "Console/Other",
    },
    StandardCategory {
        id: 1110,
        name: "Console/3DS",
    },
    StandardCategory {
        id: 1120,
        name: "Console/PS Vita",
    },
    StandardCategory {
        id: 1130,
        name: "Console/WiiU",
    },
    StandardCategory {
        id: 1140,
        name: "Console/XBox One",
    },
    StandardCategory {
        id: 1180,
        name: "Console/PS4",
    },
    StandardCategory {
        id: 2000,
        name: "Movies",
    },
    StandardCategory {
        id: 2010,
        name: "Movies/Foreign",
    },
    StandardCategory {
        id: 2020,
        name: "Movies/Other",
    },
    StandardCategory {
        id: 2030,
        name: "Movies/SD",
    },
    StandardCategory {
        id: 2040,
        name: "Movies/HD",
    },
    StandardCategory {
        id: 2045,
        name: "Movies/UHD",
    },
    StandardCategory {
        id: 2050,
        name: "Movies/BluRay",
    },
    StandardCategory {
        id: 2060,
        name: "Movies/3D",
    },
    StandardCategory {
        id: 2070,
        name: "Movies/DVD",
    },
    StandardCategory {
        id: 2080,
        name: "Movies/WEB-DL",
    },
    StandardCategory {
        id: 2090,
        name: "Movies/x265",
    },
    StandardCategory {
        id: 3000,
        name: "Audio",
    },
    StandardCategory {
        id: 3010,
        name: "Audio/MP3",
    },
    StandardCategory {
        id: 3020,
        name: "Audio/Video",
    },
    StandardCategory {
        id: 3030,
        name: "Audio/Audiobook",
    },
    StandardCategory {
        id: 3040,
        name: "Audio/Lossless",
    },
    StandardCategory {
        id: 3050,
        name: "Audio/Other",
    },
    StandardCategory {
        id: 3060,
        name: "Audio/Foreign",
    },
    StandardCategory {
        id: 4000,
        name: "PC",
    },
    StandardCategory {
        id: 4010,
        name: "PC/0day",
    },
    StandardCategory {
        id: 4020,
        name: "PC/ISO",
    },
    StandardCategory {
        id: 4030,
        name: "PC/Mac",
    },
    StandardCategory {
        id: 4040,
        name: "PC/Mobile-Other",
    },
    StandardCategory {
        id: 4050,
        name: "PC/Games",
    },
    StandardCategory {
        id: 4060,
        name: "PC/Mobile-iOS",
    },
    StandardCategory {
        id: 4070,
        name: "PC/Mobile-Android",
    },
    StandardCategory {
        id: 5000,
        name: "TV",
    },
    StandardCategory {
        id: 5010,
        name: "TV/WEB-DL",
    },
    StandardCategory {
        id: 5020,
        name: "TV/Foreign",
    },
    StandardCategory {
        id: 5030,
        name: "TV/SD",
    },
    StandardCategory {
        id: 5040,
        name: "TV/HD",
    },
    StandardCategory {
        id: 5045,
        name: "TV/UHD",
    },
    StandardCategory {
        id: 5050,
        name: "TV/Other",
    },
    StandardCategory {
        id: 5060,
        name: "TV/Sport",
    },
    StandardCategory {
        id: 5070,
        name: "TV/Anime",
    },
    StandardCategory {
        id: 5080,
        name: "TV/Documentary",
    },
    StandardCategory {
        id: 5090,
        name: "TV/x265",
    },
    StandardCategory {
        id: 6000,
        name: "XXX",
    },
    StandardCategory {
        id: 6010,
        name: "XXX/DVD",
    },
    StandardCategory {
        id: 6020,
        name: "XXX/WMV",
    },
    StandardCategory {
        id: 6030,
        name: "XXX/XviD",
    },
    StandardCategory {
        id: 6040,
        name: "XXX/x264",
    },
    StandardCategory {
        id: 6045,
        name: "XXX/UHD",
    },
    StandardCategory {
        id: 6050,
        name: "XXX/Pack",
    },
    StandardCategory {
        id: 6060,
        name: "XXX/ImageSet",
    },
    StandardCategory {
        id: 6070,
        name: "XXX/Other",
    },
    StandardCategory {
        id: 6080,
        name: "XXX/SD",
    },
    StandardCategory {
        id: 6090,
        name: "XXX/WEB-DL",
    },
    StandardCategory {
        id: 7000,
        name: "Books",
    },
    StandardCategory {
        id: 7010,
        name: "Books/Mags",
    },
    StandardCategory {
        id: 7020,
        name: "Books/EBook",
    },
    StandardCategory {
        id: 7030,
        name: "Books/Comics",
    },
    StandardCategory {
        id: 7040,
        name: "Books/Technical",
    },
    StandardCategory {
        id: 7050,
        name: "Books/Other",
    },
    StandardCategory {
        id: 7060,
        name: "Books/Foreign",
    },
    StandardCategory {
        id: 8000,
        name: "Other",
    },
    StandardCategory {
        id: 8010,
        name: "Other/Misc",
    },
    StandardCategory {
        id: 8020,
        name: "Other/Hashed",
    },
    StandardCategory {
        id: 0,
        name: "Other",
    },
    StandardCategory {
        id: 20,
        name: "Other/Hashed",
    },
    StandardCategory {
        id: 10,
        name: "Other/Misc",
    },
];

/// Looks up a standard category by the name written in a definition.
#[must_use]
pub fn standard_category(name: &str) -> Option<&'static StandardCategory> {
    STANDARD_CATEGORIES
        .iter()
        .find(|category| category.name == name)
}

/// Looks up the first standard category with the given id.
#[must_use]
pub fn standard_category_by_id(id: u32) -> Option<&'static StandardCategory> {
    STANDARD_CATEGORIES
        .iter()
        .find(|category| category.id == id)
}

fn is_standard_parent(id: u32) -> bool {
    matches!(
        id,
        0 | 1000 | 2000 | 3000 | 4000 | 5000 | 6000 | 7000 | 8000
    )
}

fn standard_parent_id(id: u32) -> Option<u32> {
    let parent = (id / 1000) * 1000;
    (parent != id && is_standard_parent(parent)).then_some(parent)
}

fn tree_parent_id(id: u32) -> Option<u32> {
    if is_standard_parent(id) {
        return None;
    }
    if standard_category_by_id(id).is_some() {
        return standard_parent_id(id);
    }
    if id > 1000 && id < 10_000 {
        return standard_parent_id(id);
    }
    None
}

/// The Prowlarr custom category id for a tracker category id or name.
///
/// Numeric tracker categories keep their number with 100000 added. Other
/// names use the first two bytes of the SHA-1 digest of the UTF-8 name as a
/// little-endian number with 100000 added.
#[must_use]
pub fn custom_category_id(tracker_category: &str) -> u32 {
    if let Ok(number) = tracker_category.trim().parse::<i32>()
        && number >= 0
        && let Some(id) = number.checked_add(100_000)
    {
        return id as u32;
    }
    let digest = Sha1::digest(tracker_category.as_bytes());
    let value = u16::from_le_bytes([digest[0], digest[1]]);
    100_000 + u32::from(value)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CategoryNode {
    id: u32,
    name: String,
    subcategories: Vec<Category>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TrackerMapping {
    tracker: String,
    tracker_lower: String,
    desc_lower: Option<String>,
    category: Category,
}

/// The category tree and tracker mappings of one definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CategoryMap {
    mappings: Vec<TrackerMapping>,
    tree: Vec<CategoryNode>,
    categories: Vec<Category>,
    defaults: Vec<String>,
}

impl CategoryMap {
    /// Builds the map from the `caps.categories` or `caps.categorymappings`
    /// block of a definition.
    #[must_use]
    pub fn from_definition(definition: &Definition) -> Self {
        let mut map = Self {
            mappings: Vec::new(),
            tree: Vec::new(),
            categories: Vec::new(),
            defaults: Vec::new(),
        };
        match &definition.caps.categories {
            Categories::Map(categories) => {
                for (tracker, category) in categories {
                    let Some(standard) = standard_category(category.as_str()) else {
                        continue;
                    };
                    let mapped = standard.mapped();
                    map.push_mapping(tracker, None, mapped.clone());
                    map.add_tree_category(mapped);
                }
            }
            Categories::Mappings(mappings) => {
                for mapping in mappings {
                    let Some(standard) = standard_category(mapping.cat.as_str()) else {
                        continue;
                    };
                    let mapped = standard.mapped();
                    map.push_mapping(&mapping.id, mapping.desc.as_deref(), mapped.clone());
                    map.add_tree_category(mapped);
                    if let Some(desc) = &mapping.desc
                        && !desc.trim().is_empty()
                    {
                        let custom = Category {
                            id: custom_category_id(&mapping.id),
                            name: desc.clone(),
                        };
                        map.push_mapping(&mapping.id, Some(desc), custom.clone());
                        map.add_tree_category(custom);
                    }
                    if mapping.is_default && !map.defaults.contains(&mapping.id) {
                        map.defaults.push(mapping.id.clone());
                    }
                }
            }
        }
        map.categories = map.sorted_categories();
        map
    }

    /// The flat category list in the order a Torznab caps answer lists it:
    /// standard parents and children by id, then custom categories by name.
    #[must_use]
    pub fn categories(&self) -> &[Category] {
        &self.categories
    }

    /// The tracker categories used when a query selects none.
    #[must_use]
    pub fn default_tracker_categories(&self) -> &[String] {
        &self.defaults
    }

    /// Expands query categories with the children of a requested parent that
    /// the definition maps.
    #[must_use]
    pub fn expanded_categories(&self, query_categories: &[u32]) -> Vec<u32> {
        let mut expanded = Vec::new();
        for &category in query_categories {
            if !expanded.contains(&category) {
                expanded.push(category);
            }
            if category >= 100_000 {
                continue;
            }
            let Some(node) = self.tree.iter().find(|node| node.id == category) else {
                continue;
            };
            for child in &node.subcategories {
                if !expanded.contains(&child.id) {
                    expanded.push(child.id);
                }
            }
        }
        expanded
    }

    /// Maps standard Newznab query category ids to tracker category ids.
    ///
    /// A parent category includes the tracker categories of its mapped
    /// children. The result follows the mapping order in the definition.
    #[must_use]
    pub fn map_caps_to_trackers(&self, query_categories: &[u32]) -> Vec<String> {
        let expanded = self.expanded_categories(query_categories);
        let mut seen = HashSet::new();
        let mut trackers = Vec::new();
        for mapping in &self.mappings {
            if !expanded.contains(&mapping.category.id) {
                continue;
            }
            if seen.insert(mapping.tracker.as_str()) {
                trackers.push(mapping.tracker.clone());
            }
        }
        trackers
    }

    /// Maps query categories to tracker categories and falls back to the
    /// default categories when nothing matches.
    #[must_use]
    pub fn select_tracker_categories(&self, query_categories: &[u32]) -> Vec<String> {
        let mapped = self.map_caps_to_trackers(query_categories);
        if mapped.is_empty() {
            self.defaults.clone()
        } else {
            mapped
        }
    }

    /// Maps one tracker category value to its Newznab categories.
    ///
    /// The match ignores case. A tracker category with a description maps to
    /// its standard category and its custom category. An unknown category is
    /// kept as a custom category named after the raw value.
    #[must_use]
    pub fn map_tracker_category(&self, tracker_category: &str) -> Vec<Category> {
        if tracker_category.trim().is_empty() {
            return Vec::new();
        }
        let key = tracker_category.trim().to_lowercase();
        let categories = self.matching_categories(|mapping| mapping.tracker_lower == key);
        if categories.is_empty() {
            vec![unknown_category(tracker_category)]
        } else {
            categories
        }
    }

    /// Maps one tracker category description to its Newznab categories.
    ///
    /// The match ignores case. An unknown description is kept as a custom
    /// category named after the raw value.
    #[must_use]
    pub fn map_tracker_category_desc(&self, tracker_desc: &str) -> Vec<Category> {
        if tracker_desc.trim().is_empty() {
            return Vec::new();
        }
        let key = tracker_desc.trim().to_lowercase();
        let categories =
            self.matching_categories(|mapping| mapping.desc_lower.as_deref() == Some(key.as_str()));
        if categories.is_empty() {
            vec![unknown_category(tracker_desc)]
        } else {
            categories
        }
    }

    fn push_mapping(&mut self, tracker: &str, desc: Option<&str>, category: Category) {
        self.mappings.push(TrackerMapping {
            tracker: tracker.to_owned(),
            tracker_lower: tracker.trim().to_lowercase(),
            desc_lower: desc.map(|desc| desc.trim().to_lowercase()),
            category,
        });
    }

    fn matching_categories(&self, keep: impl Fn(&TrackerMapping) -> bool) -> Vec<Category> {
        let mut seen = HashSet::new();
        let mut categories = Vec::new();
        for mapping in self.mappings.iter().filter(|mapping| keep(mapping)) {
            if seen.insert(mapping.category.id) {
                categories.push(mapping.category.clone());
            }
        }
        categories
    }

    fn add_tree_category(&mut self, category: Category) {
        let Some(parent_id) = tree_parent_id(category.id) else {
            if !self.tree.iter().any(|node| node.id == category.id) {
                self.tree.push(CategoryNode {
                    id: category.id,
                    name: category.name,
                    subcategories: Vec::new(),
                });
            }
            return;
        };
        let parent_name = standard_category_by_id(parent_id).map_or_else(
            || category.name.clone(),
            |standard| standard.name.to_owned(),
        );
        if let Some(parent) = self.tree.iter_mut().find(|node| node.id == parent_id) {
            if !parent
                .subcategories
                .iter()
                .any(|child| child.id == category.id)
            {
                parent.subcategories.push(category);
            }
        } else {
            self.tree.push(CategoryNode {
                id: parent_id,
                name: parent_name,
                subcategories: vec![category],
            });
        }
    }

    fn sorted_categories(&self) -> Vec<Category> {
        let mut nodes: Vec<&CategoryNode> = self.tree.iter().collect();
        nodes.sort_by(|left, right| sort_key(left).cmp(&sort_key(right)));
        let mut categories = Vec::new();
        for node in nodes {
            categories.push(Category {
                id: node.id,
                name: node.name.clone(),
            });
            let mut subcategories = node.subcategories.clone();
            subcategories.sort_by_key(|category| category.id);
            categories.extend(subcategories);
        }
        categories
    }
}

impl StandardCategory {
    fn mapped(self) -> Category {
        Category {
            id: self.id,
            name: self.name.to_owned(),
        }
    }
}

fn sort_key(node: &CategoryNode) -> (bool, u32, &str) {
    if node.id >= 100_000 {
        (true, 0, node.name.as_str())
    } else {
        (false, node.id, "")
    }
}

fn unknown_category(raw: &str) -> Category {
    Category {
        id: custom_category_id(raw),
        name: raw.to_owned(),
    }
}

/// Builds the search modes and categories of a definition.
#[must_use]
pub fn build_caps(definition: &Definition) -> IndexerCaps {
    let modes = &definition.caps.modes;
    let category_map = CategoryMap::from_definition(definition);
    IndexerCaps {
        search: free_text_mode(&modes.search),
        movie_search: movie_mode(&modes.movie_search),
        tv_search: tv_mode(&modes.tv_search),
        music_search: music_mode(&modes.music_search),
        book_search: book_mode(&modes.book_search),
        limits_max: None,
        limits_default: None,
        retention_days: None,
        categories: category_map.categories,
    }
}

fn music_mode(params: &[MusicSearchParam]) -> Option<SearchMode> {
    if params.is_empty() {
        return None;
    }
    let mut output = vec!["q".to_owned()];
    let ordered = [
        ("album", MusicSearchParam::Album),
        ("artist", MusicSearchParam::Artist),
        ("label", MusicSearchParam::Label),
        ("track", MusicSearchParam::Track),
        ("year", MusicSearchParam::Year),
        ("genre", MusicSearchParam::Genre),
    ];
    for (name, param) in ordered {
        if params.contains(&param) {
            output.push(name.to_owned());
        }
    }
    Some(SearchMode { params: output })
}

fn book_mode(params: &[BookSearchParam]) -> Option<SearchMode> {
    if params.is_empty() {
        return None;
    }
    let mut output = vec!["q".to_owned()];
    let ordered = [
        ("title", BookSearchParam::Title),
        ("author", BookSearchParam::Author),
        ("publisher", BookSearchParam::Publisher),
        ("year", BookSearchParam::Year),
        ("genre", BookSearchParam::Genre),
    ];
    for (name, param) in ordered {
        if params.contains(&param) {
            output.push(name.to_owned());
        }
    }
    Some(SearchMode { params: output })
}

fn free_text_mode(params: &[SearchParam]) -> Option<SearchMode> {
    if params.is_empty() {
        return None;
    }
    Some(SearchMode {
        params: vec!["q".to_owned()],
    })
}

fn movie_mode(params: &[MovieSearchParam]) -> Option<SearchMode> {
    if params.is_empty() {
        return None;
    }
    let mut output = vec!["q".to_owned()];
    let ordered = [
        ("imdbid", MovieSearchParam::ImdbId),
        ("tmdbid", MovieSearchParam::TmdbId),
        ("traktid", MovieSearchParam::TraktId),
        ("genre", MovieSearchParam::Genre),
        ("doubanid", MovieSearchParam::DoubanId),
        ("year", MovieSearchParam::Year),
    ];
    for (name, param) in ordered {
        if params.contains(&param) {
            output.push(name.to_owned());
        }
    }
    Some(SearchMode { params: output })
}

fn tv_mode(params: &[TvSearchParam]) -> Option<SearchMode> {
    if params.is_empty() {
        return None;
    }
    let mut output = vec!["q".to_owned()];
    let ordered = [
        ("season", TvSearchParam::Season),
        ("ep", TvSearchParam::Ep),
        ("imdbid", TvSearchParam::ImdbId),
        ("tvdbid", TvSearchParam::TvdbId),
        ("tvmazeid", TvSearchParam::TvMazeId),
        ("traktid", TvSearchParam::TraktId),
        ("tmdbid", TvSearchParam::TmdbId),
        ("doubanid", TvSearchParam::DoubanId),
        ("genre", TvSearchParam::Genre),
        ("year", TvSearchParam::Year),
    ];
    for (name, param) in ordered {
        if params.contains(&param) {
            output.push(name.to_owned());
        }
    }
    Some(SearchMode { params: output })
}

/// The help page Prowlarr links to for the category 8000 notice.
pub const CATEGORY_8000_HELP_LINK: &str =
    "https://wiki.servarr.com/prowlarr/faq#prowlarr-will-not-sync-x-indexer-to-app";

/// The informational field Prowlarr generates for `type: info_category_8000`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Category8000Notice {
    /// The generated field label.
    pub label: String,
    /// The generated field text.
    pub value: String,
    /// The help page for the notice.
    pub help_link: &'static str,
}

impl SettingField {
    /// The label, text and help link Prowlarr shows for a setting with
    /// `type: info_category_8000`.
    ///
    /// Other setting types return `None`.
    #[must_use]
    pub fn category_8000_notice(&self, definition_name: &str) -> Option<Category8000Notice> {
        (self.setting_type == SettingType::InfoCategory8000).then(|| Category8000Notice {
            label: format!("About {definition_name} Categories"),
            value: format!(
                "{definition_name} does not return categories in its search results. To sync to your apps, include 8000(Other) in your Apps' Sync Categories."
            ),
            help_link: CATEGORY_8000_HELP_LINK,
        })
    }
}
