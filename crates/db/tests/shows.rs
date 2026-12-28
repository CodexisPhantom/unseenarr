//! The TV metadata flow against a mocked TMDB: fetch, create and refresh.

use db::entities::{root_folders, shows};
use db::shows::{Metadata, NewShow};
use db::testing::temp_db;
use sea_orm::{ActiveModelTrait, ConnectionTrait, DatabaseConnection, Set, Statement};
use unseenarr_core::http::OutboundClient;
use unseenarr_core::tmdb::TmdbClient;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const SHOW: &str = include_str!("../../../fixtures/tmdb/tv_1001.json");
const SEASON_1: &str = include_str!("../../../fixtures/tmdb/tv_1001_season_1.json");
const SEASON_1_REFRESHED: &str =
    include_str!("../../../fixtures/tmdb/tv_1001_season_1_refreshed.json");
const SEASON_1_RENUMBERED: &str =
    include_str!("../../../fixtures/tmdb/tv_1001_season_1_renumbered.json");
const SEASON_2: &str = include_str!("../../../fixtures/tmdb/tv_1001_season_2.json");

fn json(body: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(body.as_bytes().to_vec(), "application/json")
}

async fn mount(server: &MockServer, route: &str, body: &str) {
    Mock::given(method("GET"))
        .and(path(route))
        .respond_with(json(body))
        .mount(server)
        .await;
}

async fn mount_show(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/3/tv/1001"))
        .and(query_param(
            "append_to_response",
            "external_ids,keywords,alternative_titles",
        ))
        .respond_with(json(SHOW))
        .mount(server)
        .await;
    mount(server, "/3/tv/1001/season/1", SEASON_1).await;
    mount(server, "/3/tv/1001/season/2", SEASON_2).await;
}

fn tmdb(server: &MockServer) -> TmdbClient {
    TmdbClient::new(
        OutboundClient::new().unwrap(),
        &server.uri(),
        "key",
        "en-US",
    )
}

async fn root_folder(db: &DatabaseConnection) -> i32 {
    root_folders::ActiveModel {
        path: Set("/shows".into()),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
    .id
}

async fn file_profile(db: &DatabaseConnection, show_id: i32, path: &str) -> Option<i32> {
    db::shows::files_of(db, show_id)
        .await
        .unwrap()
        .into_iter()
        .find(|row| row.relative_path == path)
        .unwrap_or_else(|| panic!("{path} was stored"))
        .show_profile_id
}

async fn create_show(db: &DatabaseConnection, client: &TmdbClient) -> shows::Model {
    let metadata = Metadata::fetch(client, 1001).await.unwrap();
    let root_folder_id = root_folder(db).await;
    db::shows::create(
        db,
        NewShow {
            metadata,
            metadata_provider: "tmdb".into(),
            root_folder_id,
            folder_name: "Test Show (2020)".into(),
            season_folder: true,
            series_type: "standard".into(),
            monitored: true,
            monitor_new_items: "all".into(),
            monitor_option: "all".into(),
            quality_profile_ids: Vec::new(),
            tag_ids: Vec::new(),
        },
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn fixture_creates_the_right_seasons_and_episodes() {
    let server = MockServer::start().await;
    mount_show(&server).await;
    let (db, _dir) = temp_db().await;

    let show = create_show(&db, &tmdb(&server)).await;
    assert_eq!(show.tvdb_id, Some(2001));
    assert_eq!(
        db::shows::aliases_of(&db, show.id).await.unwrap(),
        ["Test Show (Original)", "Test Show Romaji"]
    );
    assert_eq!(show.imdb_id.as_deref(), Some("tt1000001"));
    assert_eq!(show.original_language.as_deref(), Some("ja"));
    assert_eq!(show.status, "continuing");

    let seasons = db::shows::seasons_of(&db, show.id).await.unwrap();
    let numbers: Vec<i32> = seasons.iter().map(|season| season.season_number).collect();
    assert_eq!(numbers, [1, 2]);

    let episodes = db::shows::episodes_of(&db, show.id).await.unwrap();
    assert_eq!(episodes.len(), 3);
    assert_eq!(episodes[0].air_date.as_deref(), Some("2020-01-01"));
    assert_eq!(episodes[1].title, "Second");
    assert_eq!(episodes[1].air_date.as_deref(), Some("2020-01-08"));
    assert_eq!(episodes[2].season_number, 2);
    assert_eq!(episodes[2].title, "Return");
    assert!(episodes.iter().all(|episode| episode.monitored));
    // TMDB sends no absolute number, so the stored one is the running
    // count across seasons. The UTC moment is the air date at midnight.
    let absolute: Vec<Option<i32>> = episodes.iter().map(|e| e.absolute_number).collect();
    assert_eq!(absolute, [Some(1), Some(2), Some(3)]);
    assert_eq!(
        episodes[0].air_date_utc.as_deref(),
        Some("2020-01-01T00:00:00Z")
    );
    assert_eq!(
        episodes[2].air_date_utc.as_deref(),
        Some("2021-01-05T00:00:00Z")
    );
}

#[tokio::test]
async fn create_with_future_monitors_only_unaired_episodes() {
    let server = MockServer::start().await;
    mount_show(&server).await;
    let (db, _dir) = temp_db().await;
    let client = tmdb(&server);
    let metadata = Metadata::fetch(&client, 1001).await.unwrap();
    // Every fixture episode aired long ago, so `future` monitors the seasons
    // but none of their episodes.
    let show = db::shows::create(
        &db,
        NewShow {
            metadata,
            metadata_provider: "tmdb".into(),
            root_folder_id: root_folder(&db).await,
            folder_name: "Test Show (2020)".into(),
            season_folder: true,
            series_type: "standard".into(),
            monitored: true,
            monitor_new_items: "all".into(),
            monitor_option: "future".into(),
            quality_profile_ids: Vec::new(),
            tag_ids: Vec::new(),
        },
    )
    .await
    .unwrap();

    let seasons = db::shows::seasons_of(&db, show.id).await.unwrap();
    assert!(seasons.iter().all(|season| season.monitored));
    let episodes = db::shows::episodes_of(&db, show.id).await.unwrap();
    assert_eq!(episodes.len(), 3);
    assert!(episodes.iter().all(|episode| !episode.monitored));
}

#[tokio::test]
async fn refresh_fills_a_missing_original_language() {
    let server = MockServer::start().await;
    mount_show(&server).await;
    let (db, _dir) = temp_db().await;
    let client = tmdb(&server);
    let show = create_show(&db, &client).await;
    let mut row: shows::ActiveModel = show.clone().into();
    row.original_language = Set(None);
    row.update(&db).await.unwrap();

    let refreshed = db::shows::refresh(&db, &client, show.id).await.unwrap();

    assert_eq!(refreshed.original_language.as_deref(), Some("ja"));
}

#[tokio::test]
async fn refresh_keeps_user_aliases_and_replaces_metadata_aliases() {
    let server = MockServer::start().await;
    mount_show(&server).await;
    let (db, _dir) = temp_db().await;
    let client = tmdb(&server);
    let show = create_show(&db, &client).await;
    db::shows::add_alias(&db, show.id, "My Alias")
        .await
        .unwrap();
    db::shows::refresh(&db, &client, show.id).await.unwrap();
    let aliases = db::shows::aliases_of(&db, show.id).await.unwrap();
    assert!(aliases.contains(&"My Alias".to_owned()));
    assert!(aliases.contains(&"Test Show Romaji".to_owned()));
    db::shows::remove_alias(&db, show.id, "My Alias")
        .await
        .unwrap();
    let aliases = db::shows::aliases_of(&db, show.id).await.unwrap();
    assert!(!aliases.contains(&"My Alias".to_owned()));
}

#[tokio::test]
async fn refresh_drops_a_metadata_alias_and_keeps_a_promoted_one() {
    let server = MockServer::start().await;
    mount_show(&server).await;
    let (db, _dir) = temp_db().await;
    let client = tmdb(&server);
    let show = create_show(&db, &client).await;

    // Promoting a provider alias makes it a user alias. Adding it again with
    // different case is refused instead of storing a second row.
    db::shows::add_alias(&db, show.id, "test show romaji")
        .await
        .unwrap();
    assert!(matches!(
        db::shows::add_alias(&db, show.id, "TEST SHOW ROMAJI").await,
        Err(db::shows::ShowError::AliasTaken)
    ));

    let mut changed: serde_json::Value = serde_json::from_str(SHOW).unwrap();
    changed["alternative_titles"]["results"] =
        serde_json::json!([{ "iso_3166_1": "US", "title": "Test Show New", "type": "" }]);
    Mock::given(method("GET"))
        .and(path("/3/tv/1001"))
        .and(query_param(
            "append_to_response",
            "external_ids,keywords,alternative_titles",
        ))
        .respond_with(json(&changed.to_string()))
        .with_priority(1)
        .mount(&server)
        .await;

    db::shows::refresh(&db, &client, show.id).await.unwrap();
    let rows = db::shows::aliases_of_shows(&db, &[show.id]).await.unwrap();
    let mut aliases: Vec<(String, String)> = rows
        .into_iter()
        .map(|row| (row.title, row.source))
        .collect();
    aliases.sort();
    assert_eq!(
        aliases,
        [
            ("Test Show New".to_owned(), "metadata".to_owned()),
            ("Test Show Romaji".to_owned(), "user".to_owned()),
        ]
    );

    // Removing a promoted alias matches without regard to case.
    db::shows::remove_alias(&db, show.id, "TEST SHOW ROMAJI")
        .await
        .unwrap();
    assert_eq!(
        db::shows::aliases_of(&db, show.id).await.unwrap(),
        ["Test Show New"]
    );
}

#[tokio::test]
async fn refresh_adds_a_newly_aired_episode() {
    let server = MockServer::start().await;
    mount_show(&server).await;
    let (db, _dir) = temp_db().await;
    let client = tmdb(&server);
    let show = create_show(&db, &client).await;
    assert_eq!(show.refreshed_at, None);

    // The first matching mock answers, so this one needs a higher priority.
    Mock::given(method("GET"))
        .and(path("/3/tv/1001/season/1"))
        .respond_with(json(SEASON_1_REFRESHED))
        .with_priority(1)
        .mount(&server)
        .await;
    let refreshed = db::shows::refresh(&db, &client, show.id).await.unwrap();
    assert!(refreshed.refreshed_at.is_some());

    let episodes = db::shows::episodes_of(&db, show.id).await.unwrap();
    assert_eq!(episodes.len(), 4);
    let third = episodes
        .iter()
        .find(|episode| episode.season_number == 1 && episode.episode_number == 3)
        .unwrap();
    assert_eq!(third.title, "Third");
    assert_eq!(third.air_date.as_deref(), Some("2020-01-15"));
    assert_eq!(third.absolute_number, Some(3));
    assert_eq!(third.air_date_utc.as_deref(), Some("2020-01-15T00:00:00Z"));
    assert!(third.monitored);
    // The new episode pushes the season 2 count out by one on refresh.
    let returned = episodes
        .iter()
        .find(|episode| episode.season_number == 2)
        .unwrap();
    assert_eq!(returned.absolute_number, Some(4));
}

#[tokio::test]
async fn refresh_survives_renumbered_episode_ids() {
    let server = MockServer::start().await;
    mount_show(&server).await;
    let (db, _dir) = temp_db().await;
    let client = tmdb(&server);
    let show = create_show(&db, &client).await;

    Mock::given(method("GET"))
        .and(path("/3/tv/1001/season/1"))
        .respond_with(json(SEASON_1_RENUMBERED))
        .with_priority(1)
        .mount(&server)
        .await;
    db::shows::refresh(&db, &client, show.id).await.unwrap();

    let episodes = db::shows::episodes_of_season(&db, show.id, 1)
        .await
        .unwrap();
    assert_eq!(episodes.len(), 2);
    assert_eq!(episodes[0].title, "Second");
    assert_eq!(episodes[0].tmdb_id, Some(10012));
    assert_eq!(episodes[1].title, "Pilot");
    assert_eq!(episodes[1].tmdb_id, Some(10011));
}

const TVDB_LOGIN: &str = include_str!("../../../fixtures/tvdb/login.json");
const TVDB_EXTENDED: &str = include_str!("../../../fixtures/tvdb/series_extended.json");
const TVDB_EPISODES: &str = include_str!("../../../fixtures/tvdb/episodes_default.json");

#[tokio::test]
async fn create_show_from_tvdb_stores_both_ids() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/login"))
        .respond_with(json(TVDB_LOGIN))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/series/9001/extended"))
        .respond_with(json(TVDB_EXTENDED))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/series/9001/episodes/default"))
        .and(query_param("season", "1"))
        .respond_with(json(TVDB_EPISODES))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/series/9001/episodes/default"))
        .and(query_param("season", "2"))
        .respond_with(json(r#"{"status":"success","data":{"episodes":[]}}"#))
        .mount(&server)
        .await;
    let client = unseenarr_core::tvdb::TvdbClient::new(
        OutboundClient::new().unwrap(),
        &server.uri(),
        "test-key",
    );
    let (db, _dir) = temp_db().await;
    let metadata = Metadata::fetch_by_tvdb_id(&client, 9001).await.unwrap();
    assert_eq!(metadata.tvdb_id, Some(9001));
    assert_eq!(metadata.tmdb_id, 8001);
    let root_folder_id = root_folder(&db).await;
    let show = db::shows::create(
        &db,
        NewShow {
            metadata,
            metadata_provider: "tvdb".into(),
            root_folder_id,
            folder_name: "Harbour Lights".into(),
            season_folder: true,
            series_type: "standard".into(),
            monitored: true,
            monitor_new_items: "all".into(),
            monitor_option: "all".into(),
            quality_profile_ids: Vec::new(),
            tag_ids: Vec::new(),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        db::shows::aliases_of(&db, show.id).await.unwrap(),
        ["Harbour Lights", "Harbour Lights Romaji"]
    );
    let row = db::shows::find_by_tvdb_id(&db, 9001)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.tvdb_id, Some(9001));
    assert_eq!(row.tmdb_id, Some(8001));
    assert_eq!(row.metadata_provider, "tvdb");
    assert_eq!(row.id, show.id);
    let eps = db::shows::episodes_of(&db, row.id).await.unwrap();
    assert_eq!(eps[0].tvdb_id, Some(9101));
    // TVDB numbers here are 1 and 3 in the fixture. The stored values are
    // the provider ones, not the derived running count of 1 and 2.
    let absolute: Vec<Option<i32>> = eps.iter().map(|e| e.absolute_number).collect();
    assert_eq!(absolute, [Some(1), Some(3)]);
    assert_eq!(eps[1].air_date_utc.as_deref(), Some("2020-03-22T00:00:00Z"));
}

#[tokio::test]
async fn tvdb_japanese_animation_proposes_the_anime_series_type() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/login"))
        .respond_with(json(TVDB_LOGIN))
        .mount(&server)
        .await;
    let mut extended: serde_json::Value = serde_json::from_str(TVDB_EXTENDED).unwrap();
    extended["data"]["originalLanguage"] = serde_json::json!("jpn");
    extended["data"]["genres"] = serde_json::json!([{ "name": "Animation" }]);
    Mock::given(method("GET"))
        .and(path("/series/9001/extended"))
        .respond_with(json(&extended.to_string()))
        .mount(&server)
        .await;
    for season in ["1", "2"] {
        Mock::given(method("GET"))
            .and(path("/series/9001/episodes/default"))
            .and(query_param("season", season))
            .respond_with(json(r#"{"status":"success","data":{"episodes":[]}}"#))
            .mount(&server)
            .await;
    }
    let client = unseenarr_core::tvdb::TvdbClient::new(
        OutboundClient::new().unwrap(),
        &server.uri(),
        "test-key",
    );
    let metadata = Metadata::fetch_by_tvdb_id(&client, 9001).await.unwrap();
    assert_eq!(metadata.original_language.as_deref(), Some("ja"));
    assert_eq!(metadata.proposed_series_type, "anime");
}

#[tokio::test]
async fn tvdb_episodes_without_absolute_numbers_stay_unnumbered() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/login"))
        .respond_with(json(TVDB_LOGIN))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/series/9001/extended"))
        .respond_with(json(TVDB_EXTENDED))
        .mount(&server)
        .await;
    // No absoluteNumber field at all, as TVDB sends for some episodes.
    let episodes = r#"{"status":"success","data":{"episodes":[{"id":9101,"seriesId":9001,"seasonNumber":1,"number":1,"name":"Pilot","overview":"The pilot.","aired":"2020-03-15","runtime":45},{"id":9102,"seriesId":9001,"seasonNumber":1,"number":2,"name":"Tide Turn","overview":"The tide turns.","aired":"2020-03-22","runtime":44}]}}"#;
    Mock::given(method("GET"))
        .and(path("/series/9001/episodes/default"))
        .and(query_param("season", "1"))
        .respond_with(json(episodes))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/series/9001/episodes/default"))
        .and(query_param("season", "2"))
        .respond_with(json(r#"{"status":"success","data":{"episodes":[]}}"#))
        .mount(&server)
        .await;
    let client = unseenarr_core::tvdb::TvdbClient::new(
        OutboundClient::new().unwrap(),
        &server.uri(),
        "test-key",
    );
    let (db, _dir) = temp_db().await;
    let metadata = Metadata::fetch_by_tvdb_id(&client, 9001).await.unwrap();
    // TVDB is the numbering provider here, so a missing absolute number
    // stays missing. Deriving one could match the wrong episode.
    let fetched: Vec<Option<i32>> = metadata
        .seasons
        .iter()
        .flat_map(|season| &season.episodes)
        .map(|episode| episode.absolute_number)
        .collect();
    assert_eq!(fetched, [None, None]);
    let show = db::shows::create(
        &db,
        NewShow {
            metadata,
            metadata_provider: "tvdb".into(),
            root_folder_id: root_folder(&db).await,
            folder_name: "Harbour Lights".into(),
            season_folder: true,
            series_type: "standard".into(),
            monitored: true,
            monitor_new_items: "all".into(),
            monitor_option: "all".into(),
            quality_profile_ids: Vec::new(),
            tag_ids: Vec::new(),
        },
    )
    .await
    .unwrap();
    let eps = db::shows::episodes_of(&db, show.id).await.unwrap();
    let stored: Vec<Option<i32>> = eps.iter().map(|e| e.absolute_number).collect();
    assert_eq!(stored, [None, None]);
    // The UTC fill still runs for TVDB episodes.
    assert_eq!(eps[0].air_date_utc.as_deref(), Some("2020-03-15T00:00:00Z"));
}

#[tokio::test]
async fn update_with_seasons_rolls_back_everything_on_an_unknown_season() {
    let server = MockServer::start().await;
    mount_show(&server).await;
    let (db, _dir) = temp_db().await;
    let show = create_show(&db, &tmdb(&server)).await;
    assert!(show.monitored);
    assert_eq!(show.monitor_new_items, "all");

    // The valid first season and the show patch must not survive the
    // unknown season that follows them in the same transaction.
    let result = db::shows::update_with_seasons(
        &db,
        show.id,
        db::shows::Patch {
            monitored: Some(false),
            season_folder: None,
            series_type: None,
            monitor_new_items: Some("none".to_owned()),
            tags: None,
            primary_profile_id: None,
        },
        &[(1, false), (99, true)],
    )
    .await;
    assert!(matches!(result, Err(db::shows::ShowError::NotFound)));
    let stored = db::shows::find(&db, show.id).await.unwrap().unwrap();
    assert!(stored.monitored);
    assert_eq!(stored.monitor_new_items, "all");
    let seasons = db::shows::seasons_of(&db, show.id).await.unwrap();
    assert!(seasons.iter().all(|season| season.monitored));
    let episodes = db::shows::episodes_of(&db, show.id).await.unwrap();
    assert!(episodes.iter().all(|episode| episode.monitored));

    // Without the bad season the same changes apply together.
    let updated = db::shows::update_with_seasons(
        &db,
        show.id,
        db::shows::Patch {
            monitored: Some(false),
            season_folder: None,
            series_type: None,
            monitor_new_items: Some("none".to_owned()),
            tags: None,
            primary_profile_id: None,
        },
        &[(1, false)],
    )
    .await
    .unwrap();
    assert!(!updated.monitored);
    assert_eq!(updated.monitor_new_items, "none");
    let seasons = db::shows::seasons_of(&db, show.id).await.unwrap();
    assert_eq!(
        seasons
            .iter()
            .map(|season| (season.season_number, season.monitored))
            .collect::<Vec<_>>(),
        [(1, false), (2, true)]
    );
    let episodes = db::shows::episodes_of(&db, show.id).await.unwrap();
    assert!(
        episodes
            .iter()
            .filter(|episode| episode.season_number == 1)
            .all(|episode| !episode.monitored)
    );
    assert!(
        episodes
            .iter()
            .filter(|episode| episode.season_number == 2)
            .all(|episode| episode.monitored)
    );
}

#[tokio::test]
async fn create_with_episode_files_stores_the_show_and_its_files_together() {
    let server = MockServer::start().await;
    mount_show(&server).await;
    let (db, _dir) = temp_db().await;
    let metadata = Metadata::fetch(&tmdb(&server), 1001).await.unwrap();
    let file = |relative: &str, episodes: Vec<(i32, i32)>| db::shows::AdoptedEpisodeFile {
        relative_path: relative.to_owned(),
        size: 1000,
        quality_id: 3,
        release_group: None,
        scene_name: None,
        languages: Vec::new(),
        episodes,
        indexer_flags: None,
    };
    let show = db::shows::create_with_episode_files(
        &db,
        NewShow {
            metadata,
            metadata_provider: "tmdb".into(),
            root_folder_id: root_folder(&db).await,
            folder_name: "Test Show".into(),
            season_folder: false,
            series_type: "standard".into(),
            monitored: true,
            monitor_new_items: "all".into(),
            monitor_option: "all".into(),
            quality_profile_ids: Vec::new(),
            tag_ids: Vec::new(),
        },
        &[
            file("S01 double.mkv", vec![(1, 1), (1, 2)]),
            file("S02E01.mkv", vec![(2, 1)]),
        ],
    )
    .await
    .unwrap();
    assert!(!show.season_folder);
    let files = db::shows::files_of(&db, show.id).await.unwrap();
    assert_eq!(files.len(), 2);
    let covered = db::shows::episodes_of_file(&db, files[0].id).await.unwrap();
    assert_eq!(
        covered
            .iter()
            .map(|e| (e.season_number, e.episode_number))
            .collect::<Vec<_>>(),
        [(1, 1), (1, 2)]
    );
}

#[tokio::test]
async fn create_with_episode_files_gives_the_primary_profile_the_largest_file_per_episode() {
    let (db, _dir) = temp_db().await;
    let root = root_folder(&db).await;
    let mut metadata = metadata(2401, "Largest Show");
    metadata.seasons[0]
        .episodes
        .push(db::shows::EpisodeMetadata {
            tmdb_id: 240102,
            tvdb_id: None,
            episode_number: 2,
            absolute_number: None,
            title: "Second".into(),
            overview: None,
            air_date: Some("2020-01-08".into()),
            air_date_utc: None,
            runtime: Some(45),
        });
    let file =
        |relative: &str, size: i64, episodes: Vec<(i32, i32)>| db::shows::AdoptedEpisodeFile {
            relative_path: relative.to_owned(),
            size,
            quality_id: 3,
            release_group: None,
            scene_name: None,
            languages: Vec::new(),
            episodes,
            indexer_flags: None,
        };
    let show = db::shows::create_with_episode_files(
        &db,
        new_show(metadata, root),
        &[
            file("small.mkv", 100, vec![(1, 1)]),
            file("large.mkv", 300, vec![(1, 1)]),
            file("both.mkv", 200, vec![(1, 1), (1, 2)]),
            file("second.mkv", 250, vec![(1, 2)]),
        ],
    )
    .await
    .unwrap();
    let primary = db::shows::primary_profile(&db, show.id)
        .await
        .unwrap()
        .expect("primary show profile");
    let files = db::shows::files_of(&db, show.id).await.unwrap();
    let profile_of = |path: &str| {
        files
            .iter()
            .find(|row| row.relative_path == path)
            .unwrap_or_else(|| panic!("{path} was stored"))
            .show_profile_id
    };
    assert_eq!(profile_of("large.mkv"), Some(primary.id));
    assert_eq!(profile_of("second.mkv"), Some(primary.id));
    assert_eq!(profile_of("both.mkv"), None);
    assert_eq!(profile_of("small.mkv"), None);
}

#[tokio::test]
async fn create_with_episode_files_covers_every_episode_over_the_largest_single() {
    let (db, _dir) = temp_db().await;
    let root = root_folder(&db).await;
    let mut metadata = metadata(2403, "Coverage Show");
    metadata.seasons[0]
        .episodes
        .push(db::shows::EpisodeMetadata {
            tmdb_id: 240302,
            tvdb_id: None,
            episode_number: 2,
            absolute_number: None,
            title: "Second".into(),
            overview: None,
            air_date: Some("2020-01-08".into()),
            air_date_utc: None,
            runtime: Some(45),
        });
    let file =
        |relative: &str, size: i64, episodes: Vec<(i32, i32)>| db::shows::AdoptedEpisodeFile {
            relative_path: relative.to_owned(),
            size,
            quality_id: 3,
            release_group: None,
            scene_name: None,
            languages: Vec::new(),
            episodes,
            indexer_flags: None,
        };
    let show = db::shows::create_with_episode_files(
        &db,
        new_show(metadata, root),
        &[
            file("single.mkv", 1000, vec![(1, 1)]),
            file("multi.mkv", 500, vec![(1, 1), (1, 2)]),
        ],
    )
    .await
    .unwrap();
    let primary = db::shows::primary_profile(&db, show.id)
        .await
        .unwrap()
        .expect("primary show profile");
    assert_eq!(
        file_profile(&db, show.id, "multi.mkv").await,
        Some(primary.id)
    );
    assert_eq!(file_profile(&db, show.id, "single.mkv").await, None);
    for episode in db::shows::episodes_of(&db, show.id).await.unwrap() {
        let files = db::shows::files_of_episode(&db, episode.id).await.unwrap();
        assert!(
            files
                .iter()
                .any(|row| row.show_profile_id == Some(primary.id)),
            "episode {} has a managed file",
            episode.id
        );
    }
}

#[tokio::test]
async fn create_with_episode_files_rolls_back_for_an_unknown_episode() {
    let server = MockServer::start().await;
    mount_show(&server).await;
    let (db, _dir) = temp_db().await;
    let metadata = Metadata::fetch(&tmdb(&server), 1001).await.unwrap();
    let created = db::shows::create_with_episode_files(
        &db,
        NewShow {
            metadata,
            metadata_provider: "tmdb".into(),
            root_folder_id: root_folder(&db).await,
            folder_name: "Test Show".into(),
            season_folder: true,
            series_type: "standard".into(),
            monitored: true,
            monitor_new_items: "all".into(),
            monitor_option: "all".into(),
            quality_profile_ids: Vec::new(),
            tag_ids: Vec::new(),
        },
        &[db::shows::AdoptedEpisodeFile {
            relative_path: "nope.mkv".into(),
            size: 1,
            quality_id: 3,
            release_group: None,
            scene_name: None,
            languages: Vec::new(),
            episodes: vec![(9, 9)],
            indexer_flags: None,
        }],
    )
    .await;
    assert!(created.is_err());
    assert!(db::shows::list(&db).await.unwrap().is_empty());
}

#[tokio::test]
async fn create_with_episode_files_rolls_back_when_unmonitoring_covered_episodes_fails() {
    let server = MockServer::start().await;
    mount_show(&server).await;
    let (db, _dir) = temp_db().await;
    let metadata = Metadata::fetch(&tmdb(&server), 1001).await.unwrap();
    // Force the `missing` unmonitoring UPDATE to fail, after the show and
    // its files are already inside the transaction: the whole adoption
    // must roll back, not report success with the wrong monitoring.
    db.execute_raw(Statement::from_string(
        db.get_database_backend(),
        "CREATE TRIGGER fail_unmonitor BEFORE UPDATE OF monitored ON episodes \
         BEGIN SELECT RAISE(ABORT, 'forced failure'); END",
    ))
    .await
    .unwrap();
    let created = db::shows::create_with_episode_files(
        &db,
        NewShow {
            metadata,
            metadata_provider: "tmdb".into(),
            root_folder_id: root_folder(&db).await,
            folder_name: "Test Show".into(),
            season_folder: true,
            series_type: "standard".into(),
            monitored: true,
            monitor_new_items: "all".into(),
            monitor_option: "missing".into(),
            quality_profile_ids: Vec::new(),
            tag_ids: Vec::new(),
        },
        &[db::shows::AdoptedEpisodeFile {
            relative_path: "S01E01.mkv".into(),
            size: 1,
            quality_id: 3,
            release_group: None,
            scene_name: None,
            languages: Vec::new(),
            episodes: vec![(1, 1)],
            indexer_flags: None,
        }],
    )
    .await;
    assert!(created.is_err());
    assert!(db::shows::list(&db).await.unwrap().is_empty());
}

#[tokio::test]
async fn show_profiles_and_tags_follow_the_movie_rules() {
    let server = MockServer::start().await;
    mount_show(&server).await;
    let (db, _dir) = temp_db().await;
    let metadata = Metadata::fetch(&tmdb(&server), 1001).await.unwrap();

    // A second show-kind profile beside the seeded default.
    let second = db::profiles::create(
        &db,
        db::profiles::Values {
            name: "Mine".into(),
            media_kind: "show".into(),
            upgrade_allowed: true,
            cutoff_quality_id: 7,
            items: serde_json::json!([
                { "type": "quality", "qualityId": 7, "allowed": true }
            ]),
            language: "any".into(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_format_score: 1,
            protocol_preference: None,
            quality_sizes: None,
            format_scores: Vec::new(),
        },
    )
    .await
    .unwrap();

    let show = db::shows::create(
        &db,
        NewShow {
            metadata,
            metadata_provider: "tmdb".into(),
            root_folder_id: root_folder(&db).await,
            folder_name: "Test Show (2020)".into(),
            season_folder: true,
            series_type: "standard".into(),
            monitored: true,
            monitor_new_items: "all".into(),
            monitor_option: "all".into(),
            quality_profile_ids: vec![second.id, second.id],
            tag_ids: Vec::new(),
        },
    )
    .await
    .unwrap();

    // The first named profile is primary; repeats collapse to one link.
    let profiles = db::shows::profiles_of(&db, show.id).await.unwrap();
    assert_eq!(profiles.len(), 1);
    assert_eq!(profiles[0].quality_profile_id, second.id);
    assert!(profiles[0].is_primary);
    assert_eq!(
        db::shows::primary_profile(&db, show.id)
            .await
            .unwrap()
            .unwrap(),
        profiles[0]
    );

    // The last (here only) profile cannot be removed.
    assert!(matches!(
        db::shows::remove_profile(&db, show.id, profiles[0].id).await,
        Err(db::shows::ShowError::LastProfile)
    ));

    // Attaching the seeded default as a second, non-primary profile, then
    // making it primary, frees the first one for removal.
    let default_id = db::profiles::list_for_kind(&db, "show")
        .await
        .unwrap()
        .into_iter()
        .find(|profile| profile.name == "Any")
        .unwrap()
        .id;
    db::shows::add_profile(&db, show.id, default_id)
        .await
        .unwrap();
    assert!(matches!(
        db::shows::add_profile(&db, show.id, default_id).await,
        Err(db::shows::ShowError::ProfileTaken)
    ));
    assert!(matches!(
        db::shows::remove_profile(&db, show.id, profiles[0].id).await,
        Err(db::shows::ShowError::PrimaryProfile)
    ));
    let links = db::shows::profiles_of(&db, show.id).await.unwrap();
    let default_link = links
        .iter()
        .find(|link| link.quality_profile_id == default_id)
        .unwrap()
        .id;
    db::shows::update(
        &db,
        show.id,
        db::shows::Patch {
            monitored: None,
            season_folder: None,
            series_type: None,
            monitor_new_items: None,
            tags: None,
            primary_profile_id: Some(default_link),
        },
    )
    .await
    .unwrap();
    let primary = db::shows::primary_profile(&db, show.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(primary.id, default_link);
    db::shows::remove_profile(&db, show.id, profiles[0].id)
        .await
        .unwrap();
    assert_eq!(db::shows::profiles_of(&db, show.id).await.unwrap().len(), 1);

    // Tags replace as a set, and an unknown tag id stores nothing.
    let tag = db::entities::tags::ActiveModel {
        label: Set("kids".into()),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap();
    db::shows::update(
        &db,
        show.id,
        db::shows::Patch {
            monitored: None,
            season_folder: None,
            series_type: None,
            monitor_new_items: None,
            tags: Some(vec![tag.id]),
            primary_profile_id: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(db::shows::tag_ids_of(&db, show.id).await.unwrap(), [tag.id]);
    assert!(matches!(
        db::shows::update(
            &db,
            show.id,
            db::shows::Patch {
                monitored: None,
                season_folder: None,
                series_type: None,
                monitor_new_items: None,
                tags: Some(vec![999_999]),
                primary_profile_id: None,
            },
        )
        .await,
        Err(db::shows::ShowError::UnknownReference)
    ));
    assert_eq!(db::shows::tag_ids_of(&db, show.id).await.unwrap(), [tag.id]);
}

#[tokio::test]
async fn a_patch_changes_the_season_folder_choice_and_nothing_else() {
    let server = MockServer::start().await;
    mount_show(&server).await;
    let (db, _dir) = temp_db().await;
    let show = create_show(&db, &tmdb(&server)).await;
    assert!(show.season_folder);

    let updated = db::shows::update(
        &db,
        show.id,
        db::shows::Patch {
            monitored: None,
            season_folder: Some(false),
            series_type: None,
            monitor_new_items: None,
            tags: None,
            primary_profile_id: None,
        },
    )
    .await
    .unwrap();
    assert!(!updated.season_folder);
    assert!(updated.monitored);

    // A patch without the field keeps the stored value.
    let updated = db::shows::update(
        &db,
        show.id,
        db::shows::Patch {
            monitored: Some(false),
            season_folder: None,
            series_type: None,
            monitor_new_items: None,
            tags: None,
            primary_profile_id: None,
        },
    )
    .await
    .unwrap();
    assert!(!updated.season_folder);
    assert!(!updated.monitored);
}

fn metadata(tmdb_id: i32, title: &str) -> db::shows::Metadata {
    db::shows::Metadata {
        tmdb_id,
        tvdb_id: None,
        imdb_id: None,
        title: title.into(),
        original_title: None,
        original_language: None,
        sort_title: title.to_lowercase(),
        year: 2020,
        overview: None,
        runtime: Some(45),
        status: "continuing".into(),
        network: None,
        poster_path: None,
        proposed_series_type: "standard".into(),
        alternative_titles: Vec::new(),
        seasons: vec![db::shows::SeasonMetadata {
            season_number: 1,
            episodes: vec![db::shows::EpisodeMetadata {
                tmdb_id: tmdb_id * 100 + 1,
                tvdb_id: None,
                episode_number: 1,
                absolute_number: None,
                title: "Pilot".into(),
                overview: None,
                air_date: Some("2020-01-01".into()),
                air_date_utc: None,
                runtime: Some(45),
            }],
        }],
    }
}

fn new_show(metadata: db::shows::Metadata, root_folder_id: i32) -> NewShow {
    NewShow {
        metadata,
        metadata_provider: "tmdb".into(),
        root_folder_id,
        folder_name: "Show (2020)".into(),
        monitored: true,
        monitor_new_items: "all".into(),
        monitor_option: "all".into(),
        quality_profile_ids: Vec::new(),
        tag_ids: Vec::new(),
        series_type: "standard".into(),
        season_folder: true,
    }
}

#[test]
fn numbering_provider_follows_the_episodes_not_the_requested_id() {
    // TMDB episodes carry TMDB ids, whatever id kind was asked with: a
    // fetch by TVDB id answered through TMDB still numbers by TMDB.
    let tmdb = metadata(3001, "TMDB Show");
    assert_eq!(tmdb.numbering_provider("tvdb"), "tmdb");
    assert_eq!(tmdb.numbering_provider("tmdb"), "tmdb");

    // TVDB episodes carry no TMDB id.
    let mut tvdb = metadata(3002, "TVDB Show");
    tvdb.seasons[0].episodes[0].tmdb_id = 0;
    assert_eq!(tvdb.numbering_provider("tvdb"), "tvdb");
    assert_eq!(tvdb.numbering_provider("tmdb"), "tvdb");

    // With no episodes to tell, the requested provider stands.
    let mut empty = metadata(3003, "Empty Show");
    empty.seasons.clear();
    assert_eq!(empty.numbering_provider("tvdb"), "tvdb");
    assert_eq!(empty.numbering_provider("tmdb"), "tmdb");
}

#[tokio::test]
async fn create_stores_the_series_type_and_season_folder_it_is_given() {
    let (db, _dir) = temp_db().await;
    let root = root_folder(&db).await;

    let mut daily = new_show(metadata(2001, "Daily Show"), root);
    daily.series_type = "daily".into();
    daily.season_folder = false;
    daily.folder_name = "Daily Show".into();
    let daily = db::shows::create(&db, daily).await.unwrap();
    assert_eq!(daily.series_type, "daily");
    assert!(!daily.season_folder);

    let mut anime = new_show(metadata(2002, "Anime Show"), root);
    anime.series_type = "anime".into();
    anime.folder_name = "Anime Show".into();
    let anime = db::shows::create(&db, anime).await.unwrap();
    assert_eq!(anime.series_type, "anime");
    assert!(anime.season_folder);
    let stored = db::shows::find(&db, anime.id).await.unwrap().unwrap();
    assert_eq!(stored.series_type, "anime");
}

#[tokio::test]
async fn create_refuses_a_folder_name_taken_in_the_same_root_ignoring_case() {
    let (db, _dir) = temp_db().await;
    let root = root_folder(&db).await;
    let other_root = root_folders::ActiveModel {
        path: Set("/other".into()),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap()
    .id;

    let mut first = new_show(metadata(2101, "First Show"), root);
    first.folder_name = "Shared Show".into();
    let first = db::shows::create(&db, first).await.unwrap();

    let mut clash = new_show(metadata(2102, "Second Show"), root);
    clash.folder_name = "SHARED SHOW".into();
    assert!(matches!(
        db::shows::create(&db, clash).await,
        Err(db::shows::ShowError::FolderTaken)
    ));
    assert_eq!(db::shows::list(&db).await.unwrap().len(), 1);

    // Another root folder may use the name, and the helper ignores the show
    // itself when asked to.
    let mut other = new_show(metadata(2103, "Other Show"), other_root);
    other.folder_name = "Shared Show".into();
    db::shows::create(&db, other).await.unwrap();
    assert!(
        db::shows::folder_taken(&db, root, "shared show", None)
            .await
            .unwrap()
    );
    assert!(
        !db::shows::folder_taken(&db, root, "shared show", Some(first.id))
            .await
            .unwrap()
    );
    assert!(
        db::shows::folder_taken(&db, other_root, "shared show", None)
            .await
            .unwrap()
    );
    assert!(
        !db::shows::folder_taken(&db, root, "another show", None)
            .await
            .unwrap()
    );

    // A changed folder name frees the old name and takes the new one,
    // ignoring case.
    let mut row: shows::ActiveModel = first.into();
    row.folder_name = Set("Renamed Show".into());
    row.update(&db).await.unwrap();
    let mut old_name = new_show(metadata(2104, "Old Name Show"), root);
    old_name.folder_name = "Shared Show".into();
    db::shows::create(&db, old_name).await.unwrap();
    let mut renamed_clash = new_show(metadata(2105, "Renamed Clash Show"), root);
    renamed_clash.folder_name = "renamed show".into();
    assert!(matches!(
        db::shows::create(&db, renamed_clash).await,
        Err(db::shows::ShowError::FolderTaken)
    ));
}

#[tokio::test]
async fn create_refuses_a_folder_name_that_differs_only_by_separator() {
    let (db, _dir) = temp_db().await;
    let root = root_folder(&db).await;
    let mut first = new_show(metadata(2151, "First Show"), root);
    first.folder_name = r"Show\Sub".into();
    let first = db::shows::create(&db, first).await.unwrap();

    assert!(
        db::shows::folder_taken(&db, root, "show/sub", None)
            .await
            .unwrap()
    );
    assert!(
        !db::shows::folder_taken(&db, root, "show/sub", Some(first.id))
            .await
            .unwrap()
    );

    let mut clash = new_show(metadata(2152, "Second Show"), root);
    clash.folder_name = "Show/Sub".into();
    assert!(matches!(
        db::shows::create(&db, clash).await,
        Err(db::shows::ShowError::FolderTaken)
    ));
}

#[tokio::test]
async fn create_refuses_nested_folders_in_both_directions() {
    let (db, _dir) = temp_db().await;
    let root_a = root_folders::ActiveModel {
        path: Set("/shows-a".into()),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap()
    .id;
    let mut outer = new_show(metadata(2161, "Outer Show"), root_a);
    outer.folder_name = "Outer".into();
    db::shows::create(&db, outer).await.unwrap();
    let mut inner = new_show(metadata(2162, "Inner Show"), root_a);
    inner.folder_name = "outer/Inner".into();
    assert!(matches!(
        db::shows::create(&db, inner).await,
        Err(db::shows::ShowError::FolderTaken)
    ));
    assert!(
        db::shows::folder_holds_other(&db, root_a, "Outer", None)
            .await
            .unwrap()
    );
    assert!(
        !db::shows::folder_holds_other(&db, root_a, "Outer/Inner", None)
            .await
            .unwrap()
    );

    let root_b = root_folders::ActiveModel {
        path: Set("/shows-b".into()),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap()
    .id;
    let mut inner = new_show(metadata(2163, "Inner Show"), root_b);
    inner.folder_name = "Outer/Child".into();
    let inner = db::shows::create(&db, inner).await.unwrap();
    let mut outer = new_show(metadata(2164, "Outer Show"), root_b);
    outer.folder_name = "OUTER".into();
    assert!(matches!(
        db::shows::create(&db, outer).await,
        Err(db::shows::ShowError::FolderTaken)
    ));
    assert!(
        db::shows::folder_holds_other(&db, root_b, "Outer", None)
            .await
            .unwrap()
    );
    assert!(
        !db::shows::folder_holds_other(&db, root_b, "Outer/Child", Some(inner.id))
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn patch_and_bulk_patch_change_the_series_type_and_season_folder() {
    let (db, _dir) = temp_db().await;
    let root = root_folder(&db).await;
    let show = db::shows::create(&db, new_show(metadata(2003, "Patch Show"), root))
        .await
        .unwrap();
    assert_eq!(show.series_type, "standard");
    assert!(show.season_folder);

    // An empty patch keeps the stored values.
    let kept = db::shows::update(&db, show.id, db::shows::Patch::default())
        .await
        .unwrap();
    assert_eq!(kept.series_type, "standard");
    assert!(kept.season_folder);

    let patched = db::shows::update(
        &db,
        show.id,
        db::shows::Patch {
            series_type: Some("anime".into()),
            season_folder: Some(false),
            ..db::shows::Patch::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(patched.series_type, "anime");
    assert!(!patched.season_folder);

    let bulk = db::shows::bulk_update(
        &db,
        &[show.id],
        &db::shows::BulkPatch {
            series_type: Some("daily".into()),
            season_folder: Some(true),
            ..db::shows::BulkPatch::default()
        },
        &[],
    )
    .await
    .unwrap();
    assert_eq!(bulk[0].series_type, "daily");
    assert!(bulk[0].season_folder);
    let stored = db::shows::find(&db, show.id).await.unwrap().unwrap();
    assert_eq!(stored.series_type, "daily");
    assert!(stored.season_folder);
}

#[tokio::test]
async fn claiming_an_episode_file_that_already_has_a_profile_is_refused() {
    let server = MockServer::start().await;
    mount_show(&server).await;
    let (db, _dir) = temp_db().await;
    let show = create_show(&db, &tmdb(&server)).await;
    let episodes = db::shows::episodes_of(&db, show.id).await.unwrap();
    let file = db::shows::create_episode_file(
        &db,
        &db::shows::NewEpisodeFile {
            show_id: show.id,
            show_profile_id: None,
            relative_path: "Season 1/Test Show - S01E01.mkv".into(),
            size: 10,
            quality_id: 3,
            release_group: None,
            scene_name: None,
            episode_ids: vec![episodes[0].id],
            indexer_flags: None,
        },
    )
    .await
    .unwrap();
    let profile_id = db::shows::profiles_of(&db, show.id).await.unwrap()[0].id;
    db::shows::claim_episode_file(
        &db,
        file.id,
        profile_id,
        10,
        3,
        None,
        Some("Test.Show.S01E01"),
    )
    .await
    .unwrap();
    let refused = db::shows::claim_episode_file(
        &db,
        file.id,
        profile_id,
        20,
        7,
        Some("OTHER"),
        Some("Other.Show.S01E01"),
    )
    .await;
    assert!(matches!(refused, Err(db::shows::ShowError::ProfileTaken)));
    let stored = db::shows::files_of(&db, show.id).await.unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].size, 10);
    assert_eq!(stored[0].quality_id, 3);
    assert_eq!(stored[0].scene_name.as_deref(), Some("Test.Show.S01E01"));
}

#[tokio::test]
async fn claiming_an_episode_file_replaces_the_flags_of_the_earlier_release() {
    let server = MockServer::start().await;
    mount_show(&server).await;
    let (db, _dir) = temp_db().await;
    let show = create_show(&db, &tmdb(&server)).await;
    let episodes = db::shows::episodes_of(&db, show.id).await.unwrap();
    let file = db::shows::create_episode_file(
        &db,
        &db::shows::NewEpisodeFile {
            show_id: show.id,
            show_profile_id: None,
            relative_path: "Season 1/Test Show - S01E01.mkv".into(),
            size: 10,
            quality_id: 3,
            release_group: None,
            scene_name: None,
            episode_ids: vec![episodes[0].id],
            indexer_flags: Some(vec![1]),
        },
    )
    .await
    .unwrap();
    let profile_id = db::shows::profiles_of(&db, show.id).await.unwrap()[0].id;
    let claimed = db::shows::claim_episode_file_with_flags(
        &db,
        db::shows::ClaimEpisodeFile {
            file_id: file.id,
            show_profile_id: profile_id,
            size: 10,
            quality_id: 3,
            release_group: None,
            scene_name: Some("Test.Show.S01E01"),
            indexer_flags: Some(&[32]),
        },
    )
    .await
    .unwrap();
    assert_eq!(claimed.indexer_flags, Some(serde_json::json!([32])));
}

#[tokio::test]
async fn adopting_existing_episode_files_fills_only_missing_indexer_flags() {
    let server = MockServer::start().await;
    mount_show(&server).await;
    let (db, _dir) = temp_db().await;
    let show = create_show(&db, &tmdb(&server)).await;
    let episodes = db::shows::episodes_of(&db, show.id).await.unwrap();
    let kept = db::shows::create_episode_file(
        &db,
        &db::shows::NewEpisodeFile {
            show_id: show.id,
            show_profile_id: None,
            relative_path: "Season 1/Test Show - S01E01.mkv".into(),
            size: 10,
            quality_id: 3,
            release_group: None,
            scene_name: None,
            episode_ids: vec![episodes[0].id],
            indexer_flags: Some(vec![1]),
        },
    )
    .await
    .unwrap();
    let filled = db::shows::create_episode_file(
        &db,
        &db::shows::NewEpisodeFile {
            show_id: show.id,
            show_profile_id: None,
            relative_path: "Season 1/Test Show - S01E02.mkv".into(),
            size: 10,
            quality_id: 3,
            release_group: None,
            scene_name: None,
            episode_ids: vec![episodes[1].id],
            indexer_flags: None,
        },
    )
    .await
    .unwrap();
    let file = |relative: &str, episodes: Vec<(i32, i32)>, flags: Vec<i32>| {
        db::shows::AdoptedEpisodeFile {
            relative_path: relative.into(),
            size: 10,
            quality_id: 3,
            release_group: None,
            scene_name: None,
            languages: Vec::new(),
            episodes,
            indexer_flags: Some(flags),
        }
    };
    let profile_id = db::shows::primary_profile(&db, show.id)
        .await
        .unwrap()
        .expect("primary show profile")
        .id;
    let inserted = db::shows::adopt_episode_files(
        &db,
        show.id,
        profile_id,
        &[
            file("Season 1/Test Show - S01E01.mkv", vec![(1, 1)], vec![2]),
            file("Season 1/Test Show - S01E02.mkv", vec![(1, 2)], vec![32]),
        ],
    )
    .await
    .unwrap();
    assert!(inserted.is_empty());
    let files = db::shows::files_of(&db, show.id).await.unwrap();
    let kept = files.iter().find(|row| row.id == kept.id).unwrap();
    assert_eq!(kept.indexer_flags, Some(serde_json::json!([1])));
    let filled = files.iter().find(|row| row.id == filled.id).unwrap();
    assert_eq!(filled.indexer_flags, Some(serde_json::json!([32])));
}

#[tokio::test]
async fn adopt_episode_files_assigns_largest_files_to_the_given_profile_only() {
    let (db, _dir) = temp_db().await;
    let root = root_folder(&db).await;
    let show = db::shows::create(&db, new_show(metadata(2402, "Adopt Show"), root))
        .await
        .unwrap();
    let episodes = db::shows::episodes_of(&db, show.id).await.unwrap();
    let primary = db::shows::primary_profile(&db, show.id)
        .await
        .unwrap()
        .expect("primary show profile");
    let second = db::profiles::create(
        &db,
        db::profiles::Values {
            name: "Second".into(),
            media_kind: "show".into(),
            upgrade_allowed: true,
            cutoff_quality_id: 7,
            items: serde_json::json!([
                { "type": "quality", "qualityId": 7, "allowed": true }
            ]),
            language: "any".into(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_format_score: 1,
            protocol_preference: None,
            quality_sizes: None,
            format_scores: Vec::new(),
        },
    )
    .await
    .unwrap();
    db::shows::add_profile(&db, show.id, second.id)
        .await
        .unwrap();
    let second_link = db::shows::profile_link(&db, show.id, second.id)
        .await
        .unwrap()
        .expect("second show profile link");
    db::shows::create_episode_file(
        &db,
        &db::shows::NewEpisodeFile {
            show_id: show.id,
            show_profile_id: Some(primary.id),
            relative_path: "Season 1/old.mkv".into(),
            size: 1000,
            quality_id: 3,
            release_group: None,
            scene_name: None,
            episode_ids: vec![episodes[0].id],
            indexer_flags: None,
        },
    )
    .await
    .unwrap();
    let file = |relative: &str, size: i64| db::shows::AdoptedEpisodeFile {
        relative_path: relative.into(),
        size,
        quality_id: 3,
        release_group: None,
        scene_name: None,
        languages: Vec::new(),
        episodes: vec![(1, 1)],
        indexer_flags: None,
    };
    let inserted = db::shows::adopt_episode_files(
        &db,
        show.id,
        second_link.id,
        &[
            file("Season 1/second-small.mkv", 50),
            file("Season 1/second-large.mkv", 300),
        ],
    )
    .await
    .unwrap();
    assert_eq!(inserted.len(), 2);
    assert_eq!(
        file_profile(&db, show.id, "Season 1/old.mkv").await,
        Some(primary.id)
    );
    assert_eq!(
        file_profile(&db, show.id, "Season 1/second-large.mkv").await,
        Some(second_link.id)
    );
    assert_eq!(
        file_profile(&db, show.id, "Season 1/second-small.mkv").await,
        None
    );

    // Equal size keeps the file already managed; larger replaces it.
    db::shows::adopt_episode_files(
        &db,
        show.id,
        second_link.id,
        &[file("Season 1/tie.mkv", 300)],
    )
    .await
    .unwrap();
    assert_eq!(
        file_profile(&db, show.id, "Season 1/second-large.mkv").await,
        Some(second_link.id)
    );
    assert_eq!(file_profile(&db, show.id, "Season 1/tie.mkv").await, None);
    db::shows::adopt_episode_files(
        &db,
        show.id,
        second_link.id,
        &[file("Season 1/bigger.mkv", 400)],
    )
    .await
    .unwrap();
    assert_eq!(
        file_profile(&db, show.id, "Season 1/bigger.mkv").await,
        Some(second_link.id)
    );
    assert_eq!(
        file_profile(&db, show.id, "Season 1/second-large.mkv").await,
        None
    );
    assert_eq!(
        file_profile(&db, show.id, "Season 1/old.mkv").await,
        Some(primary.id)
    );
}

#[tokio::test]
async fn adopting_again_keeps_a_managed_multi_episode_file_over_a_larger_single() {
    let (db, _dir) = temp_db().await;
    let root = root_folder(&db).await;
    let mut metadata = metadata(2404, "Re-adopt Show");
    metadata.seasons[0]
        .episodes
        .push(db::shows::EpisodeMetadata {
            tmdb_id: 240402,
            tvdb_id: None,
            episode_number: 2,
            absolute_number: None,
            title: "Second".into(),
            overview: None,
            air_date: Some("2020-01-08".into()),
            air_date_utc: None,
            runtime: Some(45),
        });
    let show = db::shows::create(&db, new_show(metadata, root))
        .await
        .unwrap();
    let primary = db::shows::primary_profile(&db, show.id)
        .await
        .unwrap()
        .expect("primary show profile");
    let file =
        |relative: &str, size: i64, episodes: Vec<(i32, i32)>| db::shows::AdoptedEpisodeFile {
            relative_path: relative.into(),
            size,
            quality_id: 3,
            release_group: None,
            scene_name: None,
            languages: Vec::new(),
            episodes,
            indexer_flags: None,
        };
    db::shows::adopt_episode_files(
        &db,
        show.id,
        primary.id,
        &[file("multi.mkv", 500, vec![(1, 1), (1, 2)])],
    )
    .await
    .unwrap();
    assert_eq!(
        file_profile(&db, show.id, "multi.mkv").await,
        Some(primary.id)
    );

    db::shows::adopt_episode_files(
        &db,
        show.id,
        primary.id,
        &[
            file("multi.mkv", 500, vec![(1, 1), (1, 2)]),
            file("single.mkv", 1000, vec![(1, 1)]),
        ],
    )
    .await
    .unwrap();
    assert_eq!(
        file_profile(&db, show.id, "multi.mkv").await,
        Some(primary.id)
    );
    assert_eq!(file_profile(&db, show.id, "single.mkv").await, None);
}
