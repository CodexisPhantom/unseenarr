use super::*;

#[test]
fn pinned_html_selectors_compile() {
    let selectors = [
        "table > tbody > tr.rowtorrentinfo",
        ":root a[href*='imdb.com/title/tt']",
        ":root td:contains('Categoria:') + td a[href*='filter_cat']",
        ":root:has(div.justify-content-center:contains(\"Включен фрилич до\"))",
        "div#content > div.poststuff:has(~ div.entry a.download), div#content > div.poststuff ~ div.entry:has(a.download)",
        "tr:has(a[href^=\"download.php?id=\"]):not(:has(a[href=\"browse.php?cat=0\"]))",
        "td:has(a[href^=\"comment.php\"]) ~ td > span[title]",
        "td:nth-child(2) a:contains(\"1080\"),a:contains(\"microhd\")",
        "td:nth-last-child(4) span:nth-of-type(1)",
        "table[id!=\"torrent_ajanlo\"] > tbody > tr[id]",
        "table[cellspacing!=\"1\"].lista > tbody > tr:has(a[href^=\"index.php?page=torrents&category=\"])",
        "td:contains(\\00a0GB), td:contains(\\00a0MB)",
        "free_button:contains(Only Upload)",
        "script:contains(\"stKey: \")",
        "dl.search-results > dt, dl.search-results > dd",
        "span, a, br",
        "tr.torrent, tr.group_torrent:not(.season_header)",
        "div.b-content > table > tbody > tr > td > table.lista > tbody > tr:has(a[href^=\"index.php?page=torrents&category=\"])",
        "table.torrents > tbody > tr:has(table.torrentname)",
        "td:nth-child(5):not(:contains(\"000-00-0000:00:00\"))",
        "#mcol .block-content-l table table.lista > tbody > tr:not(:first-child):not(.descripcion)",
        "a[href$=\"&search_area=4\"]",
        "a[href*=\"?p=torrents\"][href*=\"&action=details\"]",
    ];
    for selector in selectors {
        css_compiles(selector).unwrap_or_else(|error| panic!("{selector}: {error}"));
    }
}

#[test]
fn pinned_xml_selectors_compile() {
    let selectors = [
        "rss > channel > item",
        "channel > item",
        "[name=category]",
        "[name=category]:nth-of-type(2):not([value^=\"100\"]):not([value=\"5070\"])",
        "[name=category][value=\"5070\"]",
        "category:nth-of-type(2)",
        "category:nth-of-type(3)",
        "category:nth-of-type(4)",
        "free_button:contains(Only Upload)",
        "error[description]",
        "item",
        "title",
        "pubDate",
        "enclosure",
    ];
    for selector in selectors {
        xml_css_compiles(selector).unwrap_or_else(|error| panic!("{selector}: {error}"));
    }
}

#[test]
fn pinned_json_selectors_compile() {
    let selectors = [
        "$",
        "data.movies",
        "response.results",
        "response.docs",
        "torrentList",
        "files[0].name",
        "..year",
        "..title_long",
        "category.id",
        "category_tag.locale.en",
        "group.categoryId",
        "meta.genres",
        "meta.poster:has(:contains(https))",
        "name:contains(VOSE)",
        "ref_id:contains(tt)",
        "release:not(:contains(\"a\")):not(:contains(\"e\"))",
        "data.data:not(promotion_info.down_multiplier:contains(1)):not(promotion_info.down_multiplier:contains(.))",
        "$:has(username:contains(bob))",
        "$.numFound",
        "$[0].id",
    ];
    for selector in selectors {
        json_compiles(selector).unwrap_or_else(|error| panic!("{selector}: {error}"));
    }
}

#[test]
fn deeply_nested_selectors_fail_compilation_without_overflow() {
    let not = format!("{}a{}", ":not(".repeat(5000), ")".repeat(5000));
    assert!(css_compiles(&not).is_err());
    let has = format!("{}a{}", ":has(".repeat(2000), ")".repeat(2000));
    assert!(xml_css_compiles(&has).is_err());
    let json = format!("{}a{}", ":has(".repeat(2000), ")".repeat(2000));
    assert!(json_compiles(&json).is_err());
}
