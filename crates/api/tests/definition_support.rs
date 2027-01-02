//! Shared fixtures for cardigann definition search tests (issue #710).

use api::AppState;
use better_auth::seaorm::sea_orm::{ActiveModelTrait, Set};
use db::entities::indexers;
use serde_json::Value;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

pub const TORRENT: &[u8] = include_bytes!("../../../fixtures/torrent/v1.torrent");

/// A public tracker definition with one search path and HTML rows.
pub const DEFINITION: &str = r#"id: tracker
name: Tracker
description: A public tracker
language: en-US
type: public
encoding: UTF-8
links:
  - https://tracker.test/
caps:
  categorymappings:
    - {id: "1", cat: Movies, desc: Movies}
    - {id: "2", cat: TV, desc: TV}
  modes:
    search: [q]
    movie-search: [q, imdbid, tmdbid]
    tv-search: [q, season, ep, tvdbid, imdbid, tmdbid]
settings: []
search:
  path: search
  rows:
    selector: "table tr"
  fields:
    title:
      selector: td.title
    category:
      selector: td.category
    size:
      selector: td.size
    seeders:
      selector: td.seeders
    leechers:
      selector: td.leechers
    date:
      selector: td.date
    download:
      selector: a.download
      attribute: href
"#;

pub fn html_feed(title: &str, category: &str, size: &str, seeders: &str, date: &str) -> String {
    format!(
        r#"<table><tr>
<td class="title">{title}</td>
<td class="category">{category}</td>
<td class="size">{size}</td>
<td class="seeders">{seeders}</td>
<td class="leechers">2</td>
<td class="date">{date}</td>
<td><a class="download" href="/torrent/1.torrent">Download</a></td>
</tr></table>"#
    )
}

pub async fn mount_tracker(server: &MockServer, feed: String) {
    Mock::given(method("GET"))
        .and(path("/search"))
        .respond_with(ResponseTemplate::new(200).set_body_string(feed))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/torrent/1.torrent"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(TORRENT.to_vec()))
        .mount(server)
        .await;
}

pub async fn store_definition(state: &AppState, id: &str, yaml: &str) {
    db::definitions::sync(
        &state.db,
        Some(db::definitions::SourceInput {
            values: vec![db::definitions::Values {
                definition_id: id.to_owned(),
                name: "Tracker".to_owned(),
                description: "A public tracker".to_owned(),
                schema_version: 11,
                source: db::definitions::CUSTOM.to_owned(),
                content: yaml.to_owned(),
                content_hash: "hash".to_owned(),
                source_commit: None,
                replaces: Vec::new(),
            }],
            errors: Vec::new(),
        }),
        None,
    )
    .await
    .expect("definition stored");
}

pub async fn add_indexer(
    state: &AppState,
    name: &str,
    definition_id: &str,
    server: &MockServer,
    categories: Value,
    tv_categories: Value,
) -> i32 {
    let created = db::indexers::create(
        &state.db,
        db::indexers::Values {
            name: name.to_owned(),
            kind: "cardigann".to_owned(),
            url: server.uri(),
            api_key: db::secret::encrypt(&state.secrets, &db::secret::Secret::new("")),
            categories,
            tv_categories,
            priority: 25,
            proxy_id: None,
            enabled: true,
            enable_rss: true,
            enable_automatic_search: true,
            enable_interactive_search: true,
            enable_cross_seed: false,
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
            tags: Vec::new(),
        },
    )
    .await
    .expect("indexer created");
    let id = created.model.id;
    let mut active: indexers::ActiveModel = created.model.into();
    active.definition_id = Set(Some(definition_id.to_owned()));
    active.update(&state.db).await.expect("definition linked");
    id
}
