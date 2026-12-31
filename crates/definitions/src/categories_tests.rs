use sha1::{Digest, Sha1};
use unseenarr_core::indexer::Category;
use unseenarr_core::torznab;

use super::*;

fn definition_with(categories: &str, modes: &str, settings: &str) -> Definition {
    let settings = if settings.is_empty() {
        "settings: []".to_owned()
    } else {
        format!("settings:\n{settings}")
    };
    let yaml = format!(
        "id: test
name: Test Tracker
description: test
language: en-US
type: public
encoding: UTF-8
links:
  - https://example.test/
caps:
{categories}
  modes:
{modes}
{settings}
search:
  path: search
  rows:
    selector: tr
  fields:
    category:
      selector: a.cat
    title:
      selector: a.title
    size:
      selector: td.size
    seeders:
      selector: td.seeders
    download:
      selector: a.download
      attribute: href
"
    );
    parse_definition("test.yml", SchemaVersion::V11, &yaml).expect("definition should parse")
}

fn definition(categories: &str, modes: &str) -> Definition {
    definition_with(categories, modes, "")
}

const SEARCH_ONLY: &str = "    search: [q]";

#[test]
fn custom_category_ids_follow_prowlarr() {
    assert_eq!(custom_category_id("1"), 100_001);
    assert_eq!(custom_category_id("TV shows"), 112_972);
    assert_eq!(custom_category_id("E-books"), 121_527);
    assert_eq!(custom_category_id("Unknown"), 130_908);
}

#[test]
fn every_schema_category_name_has_a_standard_id() {
    for name in crate::schema::CATEGORIES {
        let category = standard_category(name).expect("schema name should have a standard id");
        assert!(category.id > 0, "{name}");
    }
    assert_eq!(standard_category("Movies").unwrap().id, 2000);
    assert_eq!(standard_category("Movies/UHD").unwrap().id, 2045);
    assert_eq!(standard_category("TV/Anime").unwrap().id, 5070);
    assert_eq!(standard_category("Other").unwrap().id, 8000);
    assert_eq!(standard_category("Other/Misc").unwrap().id, 8010);
    assert_eq!(standard_category("Other/Hashed").unwrap().id, 8020);
    assert_eq!(standard_category_by_id(10).unwrap().name, "Other/Misc");
}

#[test]
fn category_mappings_build_the_standard_tree_and_custom_categories() {
    let definition = definition(
        "  categorymappings:
    - {id: \"TV shows\", cat: TV, desc: \"TV shows\", default: true}
    - {id: 1, cat: Movies/HD, desc: \"Movies HD\"}
    - {id: 2, cat: TV/Anime}
    - {id: 3, cat: Other, desc: Other}",
        SEARCH_ONLY,
    );
    let map = CategoryMap::from_definition(&definition);
    assert_eq!(
        map.categories(),
        [
            Category {
                id: 2000,
                name: "Movies".to_owned()
            },
            Category {
                id: 2040,
                name: "Movies/HD".to_owned()
            },
            Category {
                id: 5000,
                name: "TV".to_owned()
            },
            Category {
                id: 5070,
                name: "TV/Anime".to_owned()
            },
            Category {
                id: 8000,
                name: "Other".to_owned()
            },
            Category {
                id: 100_001,
                name: "Movies HD".to_owned()
            },
            Category {
                id: 100_003,
                name: "Other".to_owned()
            },
            Category {
                id: 112_972,
                name: "TV shows".to_owned()
            },
        ]
    );
    assert_eq!(map.default_tracker_categories(), ["TV shows"]);
}

#[test]
fn categories_map_adds_only_standard_categories() {
    let definition = definition(
        "  categories:
    '1': Movies
    '2': TV/Anime
    Other: Other",
        SEARCH_ONLY,
    );
    let map = CategoryMap::from_definition(&definition);
    assert_eq!(
        map.categories(),
        [
            Category {
                id: 2000,
                name: "Movies".to_owned()
            },
            Category {
                id: 5000,
                name: "TV".to_owned()
            },
            Category {
                id: 5070,
                name: "TV/Anime".to_owned()
            },
            Category {
                id: 8000,
                name: "Other".to_owned()
            },
        ]
    );
    assert!(map.default_tracker_categories().is_empty());
    assert_eq!(
        map.map_tracker_category("2"),
        [Category {
            id: 5070,
            name: "TV/Anime".to_owned()
        }]
    );
}

#[test]
fn parent_category_selects_mapped_children_and_defaults_fill_gaps() {
    let definition = definition(
        "  categorymappings:
    - {id: movies-hd, cat: Movies/HD}
    - {id: movies-sd, cat: Movies/SD}
    - {id: shows, cat: TV/Anime, default: true}
    - {id: fallback, cat: Other, default: true}",
        SEARCH_ONLY,
    );
    let map = CategoryMap::from_definition(&definition);

    assert_eq!(
        map.map_caps_to_trackers(&[2000]),
        ["movies-hd", "movies-sd"]
    );
    assert_eq!(map.map_caps_to_trackers(&[5000]), ["shows"]);
    assert_eq!(map.map_caps_to_trackers(&[2040]), ["movies-hd"]);
    assert_eq!(map.map_caps_to_trackers(&[8000]), ["fallback"]);
    assert_eq!(map.map_caps_to_trackers(&[3000]), Vec::<String>::new());
    assert_eq!(map.expanded_categories(&[2000]), [2000, 2040, 2030]);
    assert_eq!(
        map.select_tracker_categories(&[3000]),
        ["shows", "fallback"]
    );
    assert_eq!(map.select_tracker_categories(&[]), ["shows", "fallback"]);
    assert_eq!(
        map.select_tracker_categories(&[2000]),
        ["movies-hd", "movies-sd"]
    );
}

#[test]
fn custom_category_queries_select_their_tracker_category() {
    let definition = definition(
        "  categorymappings:
    - {id: 1, cat: Movies/HD, desc: \"Movies HD\"}",
        SEARCH_ONLY,
    );
    let map = CategoryMap::from_definition(&definition);
    assert_eq!(map.map_caps_to_trackers(&[100_001]), ["1"]);
    assert_eq!(map.map_caps_to_trackers(&[2040]), ["1"]);
}

#[test]
fn release_categories_map_by_id_and_description() {
    let definition = definition(
        "  categorymappings:
    - {id: \"1\", cat: Movies/HD, desc: \"Movies HD\"}
    - {id: \"2\", cat: TV/Anime}
    - {id: \"tv\", cat: TV, desc: Television}",
        SEARCH_ONLY,
    );
    let map = CategoryMap::from_definition(&definition);

    assert_eq!(
        map.map_tracker_category("1"),
        [
            Category {
                id: 2040,
                name: "Movies/HD".to_owned()
            },
            Category {
                id: 100_001,
                name: "Movies HD".to_owned()
            },
        ]
    );
    assert_eq!(
        map.map_tracker_category("2"),
        [Category {
            id: 5070,
            name: "TV/Anime".to_owned()
        }]
    );
    assert_eq!(
        map.map_tracker_category("TV"),
        [
            Category {
                id: 5000,
                name: "TV".to_owned()
            },
            Category {
                id: custom_category_id("tv"),
                name: "Television".to_owned(),
            },
        ]
    );
    assert_eq!(
        map.map_tracker_category_desc("movies hd"),
        [
            Category {
                id: 2040,
                name: "Movies/HD".to_owned()
            },
            Category {
                id: 100_001,
                name: "Movies HD".to_owned()
            },
        ]
    );
    assert!(map.map_tracker_category("  ").is_empty());
    assert!(map.map_tracker_category_desc(" ").is_empty());
}

#[test]
fn unknown_tracker_categories_keep_the_raw_category() {
    let definition = definition(
        "  categorymappings:
    - {id: \"1\", cat: Movies/HD}",
        SEARCH_ONLY,
    );
    let map = CategoryMap::from_definition(&definition);
    assert_eq!(
        map.map_tracker_category("Mystery Section"),
        [Category {
            id: custom_category_id("Mystery Section"),
            name: "Mystery Section".to_owned(),
        }]
    );
    assert_eq!(
        map.map_tracker_category_desc("Mystery Section"),
        [Category {
            id: custom_category_id("Mystery Section"),
            name: "Mystery Section".to_owned(),
        }]
    );
    assert!(custom_category_id("Mystery Section") >= 100_000);
}

#[test]
fn definition_caps_match_a_torznab_feed_with_the_same_modes() {
    let definition = definition(
        "  categorymappings:
    - {id: \"1\", cat: Movies, desc: Movies}
    - {id: \"2\", cat: Movies/HD}
    - {id: \"3\", cat: TV, desc: TV}
    - {id: \"4\", cat: TV/Anime}",
        "    search: [q]
    tv-search: [q, season, ep, imdbid, tvdbid, tmdbid]
    movie-search: [q, imdbid, tmdbid, year]",
    );
    let caps = build_caps(&definition);
    let feed = torznab::parse_caps(
        r#"<caps>
  <searching>
    <search available="yes" supportedParams="q" />
    <tv-search available="yes" supportedParams="q,season,ep,imdbid,tvdbid,tmdbid" />
    <movie-search available="yes" supportedParams="q,imdbid,tmdbid,year" />
  </searching>
  <categories>
    <category id="2000" name="Movies">
      <subcat id="2040" name="Movies/HD" />
    </category>
    <category id="5000" name="TV">
      <subcat id="5070" name="TV/Anime" />
    </category>
    <category id="100001" name="Movies" />
    <category id="100003" name="TV" />
  </categories>
</caps>"#,
    )
    .expect("caps should parse");
    assert_eq!(caps, feed);
    let movie = caps.movie_search.as_ref().expect("movie mode");
    assert!(movie.supports("imdbid") && movie.supports("tmdbid"));
    let tv = caps.tv_search.as_ref().expect("tv mode");
    assert!(tv.supports("imdbid") && tv.supports("tvdbid") && tv.supports("tmdbid"));
    assert!(tv.supports("season") && tv.supports("ep"));
}

#[test]
fn missing_search_modes_are_absent_and_q_is_always_advertised() {
    let definition = definition(
        "  categorymappings:
    - {id: 1, cat: Movies}",
        "    search: [q]
    movie-search: [imdbid]",
    );
    let caps = build_caps(&definition);
    let feed = torznab::parse_caps(
        r#"<caps>
  <searching>
    <search available="yes" supportedParams="q" />
    <movie-search available="yes" supportedParams="q,imdbid" />
    <tv-search available="no" supportedParams="q,season,ep" />
  </searching>
  <categories>
    <category id="2000" name="Movies" />
  </categories>
</caps>"#,
    )
    .expect("caps should parse");
    assert_eq!(caps, feed);
}

#[test]
fn info_category_8000_has_prowlarr_generated_text() {
    let definition = definition_with(
        "  categorymappings:
    - {id: Other, cat: Other, desc: Other}",
        SEARCH_ONLY,
        "  - name: info_category_8000
    type: info_category_8000
  - name: plain
    type: info",
    );
    let notice = definition.settings[0]
        .category_8000_notice("Test Tracker")
        .expect("category notice");
    assert_eq!(notice.label, "About Test Tracker Categories");
    assert_eq!(
        notice.value,
        "Test Tracker does not return categories in its search results. To sync to your apps, include 8000(Other) in your Apps' Sync Categories."
    );
    assert_eq!(
        notice.help_link,
        "https://wiki.servarr.com/prowlarr/faq#prowlarr-will-not-sync-x-indexer-to-app"
    );
    assert!(
        definition.settings[1]
            .category_8000_notice("Test Tracker")
            .is_none()
    );
    assert!(build_caps(&definition).categories.contains(&Category {
        id: 8000,
        name: "Other".to_owned()
    }));
}

#[test]
fn custom_category_id_rejects_negative_wrapping_numbers() {
    let digest = Sha1::digest(b"-98000");
    let expected = 100_000 + u32::from(u16::from_le_bytes([digest[0], digest[1]]));
    assert_eq!(custom_category_id("-98000"), expected);
    assert_ne!(custom_category_id("-98000"), 2000);
    assert_eq!(custom_category_id("0"), 100_000);
    assert_eq!(custom_category_id(" 42 "), 100_042);
    assert_eq!(custom_category_id("98000"), 198_000);
}

#[test]
fn tracker_category_matching_trims_input_and_mappings() {
    let definition = definition(
        "  categorymappings:
    - {id: \" 1 \", cat: Movies/HD, desc: \" Movies HD \"}",
        SEARCH_ONLY,
    );
    let map = CategoryMap::from_definition(&definition);
    assert_eq!(
        map.map_tracker_category("1"),
        [
            Category {
                id: 2040,
                name: "Movies/HD".to_owned()
            },
            Category {
                id: 100_001,
                name: " Movies HD ".to_owned()
            },
        ]
    );
    assert_eq!(
        map.map_tracker_category(" 1 "),
        map.map_tracker_category("1")
    );
    assert_eq!(
        map.map_tracker_category_desc("movies hd"),
        map.map_tracker_category_desc(" Movies HD ")
    );
}

#[test]
fn blank_category_mapping_desc_skips_custom_category() {
    let definition = definition(
        "  categorymappings:
    - {id: 1, cat: Movies/HD, desc: \"\"}
    - {id: 2, cat: TV, desc: \"   \"}
    - {id: 3, cat: Books}",
        SEARCH_ONLY,
    );
    let map = CategoryMap::from_definition(&definition);
    assert!(
        !map.categories()
            .iter()
            .any(|category| category.id >= 100_000)
    );
    assert_eq!(
        map.map_tracker_category("1"),
        [Category {
            id: 2040,
            name: "Movies/HD".to_owned()
        }]
    );
    assert_eq!(
        map.map_tracker_category("2"),
        [Category {
            id: 5000,
            name: "TV".to_owned()
        }]
    );
}

#[test]
fn default_tracker_categories_are_deduplicated() {
    let definition = definition(
        "  categorymappings:
    - {id: dup, cat: Movies, desc: Movies, default: true}
    - {id: dup, cat: TV, desc: TV, default: true}
    - {id: other, cat: Books, default: true}",
        SEARCH_ONLY,
    );
    let map = CategoryMap::from_definition(&definition);
    assert_eq!(map.default_tracker_categories(), ["dup", "other"]);
}

#[test]
fn custom_categories_sort_by_name_after_standard_ids() {
    let definition = definition(
        "  categorymappings:
    - {id: 1, cat: Movies, desc: Zeta}
    - {id: 2, cat: TV, desc: Alpha}
    - {id: 3, cat: Books, desc: Beta}",
        SEARCH_ONLY,
    );
    let map = CategoryMap::from_definition(&definition);
    let ids: Vec<u32> = map
        .categories()
        .iter()
        .map(|category| category.id)
        .collect();
    assert_eq!(ids, [2000, 5000, 7000, 100_002, 100_003, 100_001]);
}

#[test]
fn other_parent_expands_to_misc_and_hashed_children() {
    let definition = definition(
        "  categorymappings:
    - {id: misc, cat: Other/Misc}
    - {id: hashed, cat: Other/Hashed}",
        SEARCH_ONLY,
    );
    let map = CategoryMap::from_definition(&definition);
    assert_eq!(map.expanded_categories(&[8000]), [8000, 8010, 8020]);
    assert_eq!(map.map_caps_to_trackers(&[8000]), ["misc", "hashed"]);
    let ids: Vec<u32> = map
        .categories()
        .iter()
        .map(|category| category.id)
        .collect();
    assert_eq!(ids, [8000, 8010, 8020]);
}

#[test]
fn build_caps_with_empty_search_mode_omits_free_text_search() {
    let definition = definition(
        "  categorymappings:
    - {id: 1, cat: Movies}",
        "    search: []
    tv-search: [q, season, ep]",
    );
    let caps = build_caps(&definition);
    assert!(caps.search.is_none());
    let tv = caps.tv_search.as_ref().expect("tv mode");
    assert!(tv.supports("q") && tv.supports("season") && tv.supports("ep"));
}
