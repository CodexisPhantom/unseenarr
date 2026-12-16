//! Contract test: what the Sonarr DTOs serialise to is checked against the
//! pinned upstream OpenAPI document (docs/12-testing.md, "Compat contract
//! tests", step 2).
//!
//! The check is stricter than JSON Schema: the upstream document has no
//! `required` list, but docs/14 promises that no field is omitted, so every
//! property of a schema must be present. Keys outside the schema are errors
//! (`additionalProperties: false` upstream). A `null` is accepted where the
//! schema says `nullable`, and for the few objects that Sonarr itself leaves
//! out when there is nothing to show (`NULL_OBJECTS`).

use std::collections::BTreeSet;
use std::path::PathBuf;

use arr_compat::sonarr::dto::*;
use arr_compat::sonarr::map::{self, *};
use arr_compat::sonarr::{
    COMPAT_ENDPOINTS, FEED_ENDPOINTS, SONARR_VERSION, UNIMPLEMENTED_ENDPOINTS,
};
use serde::Serialize;
use serde_json::{Value, json};
use unseenarr_core::profile::Item;
use unseenarr_core::quality::Quality as CoreQuality;

/// `Schema.property` pairs that may be `null` although the schema says they
/// cannot: an object that stands for "nothing here" (docs/14).
const NULL_OBJECTS: [&str; 7] = [
    "EpisodeResource.episodeFile",
    "EpisodeResource.series",
    "QueueResource.series",
    "QueueResource.episode",
    "HistoryResource.episode",
    "HistoryResource.series",
    "QualityProfileQualityItemResource.quality",
];

fn pinned_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/sonarr")
        .join(format!("openapi-{SONARR_VERSION}.json"))
}

fn pinned() -> Value {
    let text = std::fs::read_to_string(pinned_path()).expect("the pinned OpenAPI document");
    serde_json::from_str(&text).expect("valid JSON")
}

struct Checker {
    document: Value,
    /// Also demand every property of every object.
    presence: bool,
}

impl Checker {
    fn new(presence: bool) -> Self {
        Self {
            document: pinned(),
            presence,
        }
    }

    fn schema(&self, name: &str) -> &Value {
        &self.document["components"]["schemas"][name]
    }

    /// The problems of `value` against the named schema; empty when valid.
    fn problems(&self, name: &str, value: &impl Serialize) -> Vec<String> {
        let value = serde_json::to_value(value).expect("serialisable");
        let mut found = Vec::new();
        assert!(
            !self.schema(name).is_null(),
            "the pinned document has no schema {name}"
        );
        self.check(self.schema(name), &value, name, name, &mut found);
        found
    }

    fn check(
        &self,
        schema: &Value,
        value: &Value,
        owner: &str,
        path: &str,
        found: &mut Vec<String>,
    ) {
        if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
            let name = reference.rsplit('/').next().expect("a name");
            return self.check(self.schema(name), value, name, path, found);
        }
        if value.is_null() {
            if schema["nullable"] != true {
                found.push(format!("{path}: null where the schema is not nullable"));
            }
            return;
        }
        if let Some(allowed) = schema.get("enum").and_then(Value::as_array) {
            if !allowed.contains(value) {
                found.push(format!("{path}: {value} is not one of {allowed:?}"));
            }
            return;
        }
        let kind = schema.get("type").and_then(Value::as_str);
        let format = schema.get("format").and_then(Value::as_str);
        let fits = match kind {
            None => true,
            Some("string") => value.is_string(),
            Some("boolean") => value.is_boolean(),
            Some("number") => value.is_number(),
            Some("integer") => match format {
                Some("int32") => value
                    .as_i64()
                    .is_some_and(|number| i32::try_from(number).is_ok()),
                _ => value.is_i64() || value.is_u64(),
            },
            Some("array") => value.is_array(),
            Some("object") => value.is_object(),
            Some(other) => panic!("{path}: unexpected schema type {other}"),
        };
        if !fits {
            found.push(format!(
                "{path}: {value} is not of type {kind:?} {format:?}"
            ));
            return;
        }
        match (kind, format, value) {
            (Some("string"), Some("date-time"), Value::String(text))
                if chrono::DateTime::parse_from_rfc3339(text).is_err() =>
            {
                found.push(format!("{path}: {text:?} is not an RFC 3339 date-time"));
            }
            (Some("string"), Some("date-span"), Value::String(text)) if !time_span(text) => {
                found.push(format!("{path}: {text:?} is not a .NET time span"));
            }
            (Some("array"), _, Value::Array(items)) => {
                for (index, item) in items.iter().enumerate() {
                    self.check(
                        &schema["items"],
                        item,
                        owner,
                        &format!("{path}[{index}]"),
                        found,
                    );
                }
            }
            (Some("object"), _, Value::Object(map)) => {
                let properties = schema["properties"]
                    .as_object()
                    .cloned()
                    .unwrap_or_default();
                for (key, sub) in &properties {
                    match map.get(key) {
                        None if self.presence => found.push(format!("{path}.{key}: missing")),
                        None => {}
                        Some(Value::Null)
                            if NULL_OBJECTS.contains(&format!("{owner}.{key}").as_str()) => {}
                        Some(inner) => {
                            self.check(sub, inner, owner, &format!("{path}.{key}"), found)
                        }
                    }
                }
                if schema["additionalProperties"] == false {
                    for key in map.keys().filter(|key| !properties.contains_key(*key)) {
                        found.push(format!("{path}.{key}: not in the schema"));
                    }
                }
            }
            _ => {}
        }
    }
}

/// `[d.]hh:mm:ss[.fraction]`
fn time_span(text: &str) -> bool {
    let clock = match text.split_once('.') {
        Some((days, rest)) if !days.is_empty() && days.bytes().all(|b| b.is_ascii_digit()) => rest,
        _ => text,
    };
    let clock = clock.split('.').next().unwrap_or("");
    let parts: Vec<_> = clock.split(':').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|part| part.len() == 2 && part.bytes().all(|b| b.is_ascii_digit()))
}

fn assert_valid(name: &str, value: &impl Serialize) {
    let problems = Checker::new(true).problems(name, value);
    assert!(problems.is_empty(), "{name}: {problems:#?}");
}

// ---------------------------------------------------------------- checker

#[test]
fn the_checker_finds_each_kind_of_problem() {
    let checker = Checker::new(true);
    let good = serde_json::to_value(TagResource::default()).unwrap();
    assert!(checker.problems("TagResource", &good).is_empty());

    let mut missing = good.clone();
    missing.as_object_mut().unwrap().remove("label");
    assert_eq!(
        checker.problems("TagResource", &missing),
        ["TagResource.label: missing"]
    );
    assert!(
        Checker::new(false)
            .problems("TagResource", &missing)
            .is_empty()
    );

    let extra = json!({"id": 1, "label": "x", "colour": "red"});
    assert_eq!(
        checker.problems("TagResource", &extra),
        ["TagResource.colour: not in the schema"]
    );
    let wrong = json!({"id": 1.0, "label": 5});
    assert_eq!(checker.problems("TagResource", &wrong).len(), 2);
    let big = json!({"id": 3_000_000_000_i64, "label": "x"});
    assert_eq!(checker.problems("TagResource", &big).len(), 1);

    let mut series = serde_json::to_value(SeriesResource::default()).unwrap();
    series["status"] = json!("cancelled");
    series["added"] = json!("yesterday");
    series["originalLanguage"] = Value::Null;
    assert_eq!(checker.problems("SeriesResource", &series).len(), 3);

    let mut queue = serde_json::to_value(QueueResource::default()).unwrap();
    queue["timeleft"] = json!("PT5M");
    assert_eq!(checker.problems("QueueResource", &queue).len(), 1);
    queue["timeleft"] = json!("1.02:03:04");
    assert!(checker.problems("QueueResource", &queue).is_empty());
}

#[test]
fn the_pinned_document_is_the_pinned_version() {
    let name = pinned_path();
    let name = name.file_name().unwrap().to_string_lossy();
    assert_eq!(name, format!("openapi-{SONARR_VERSION}.json"));
    assert_eq!(pinned()["info"]["title"], "Sonarr");
}

// ------------------------------------------------------------------ enums

fn wire_names<T: Copy>(all: &[T], wire: impl Fn(T) -> &'static str) -> BTreeSet<String> {
    all.iter()
        .map(|variant| wire(*variant).to_owned())
        .collect()
}

fn schema_names(name: &str) -> BTreeSet<String> {
    Checker::new(true).schema(name)["enum"]
        .as_array()
        .unwrap_or_else(|| panic!("{name} is not an enum"))
        .iter()
        .map(|value| value.as_str().unwrap().to_owned())
        .collect()
}

macro_rules! same_names {
    ($($name:ident),+ $(,)?) => {$(
        assert_eq!(
            wire_names($name::ALL, $name::wire),
            schema_names(stringify!($name)),
            stringify!($name)
        );
        for variant in $name::ALL {
            assert_eq!(serde_json::to_value(variant).unwrap(), variant.wire());
            let back: $name = serde_json::from_value(json!(variant.wire())).unwrap();
            assert_eq!(back, *variant);
        }
    )+};
}

#[test]
fn every_enum_has_the_names_of_the_schema() {
    same_names!(
        SeriesStatusType,
        SeriesTypes,
        NewItemMonitorTypes,
        MediaCoverTypes,
        MonitorTypes,
        QualitySource,
        ReleaseType,
        QueueStatus,
        TrackedDownloadStatus,
        TrackedDownloadState,
        DownloadProtocol,
        SortDirection,
        CommandPriority,
        CommandStatus,
        CommandResult,
        CommandTrigger,
        RuntimeMode,
        DatabaseType,
        AuthenticationType,
        UpdateMechanism,
        HealthCheckResult,
        EpisodeHistoryEventType,
    );
}

#[test]
fn every_tv_quality_maps_to_a_schema_quality_and_round_trips() {
    let mut tv_count = 0;
    for core in CoreQuality::ALL {
        if let Some(sonarr_id) = to_sonarr_quality_id(core.id()) {
            tv_count += 1;
            let dto = quality_from_core(core).expect("TV quality");
            assert_valid("Quality", &dto);
            assert_eq!(dto.id, sonarr_id);
            assert_eq!(from_sonarr_quality_id(sonarr_id), Some(core.id()));
        }
    }
    assert_eq!(tv_count, 22);
    assert_eq!(quality(CoreQuality::Bluray480p.id()).id, 13);
    assert_eq!(quality(CoreQuality::Bluray576p.id()).id, 22);
    assert_eq!(quality(CoreQuality::Remux1080p.id()).id, 20);
    assert_eq!(
        quality(CoreQuality::Remux1080p.id()).name,
        "Bluray-1080p Remux"
    );
    assert_eq!(quality(CoreQuality::Remux2160p.id()).id, 21);
    assert_eq!(
        quality(CoreQuality::Remux2160p.id()).name,
        "Bluray-2160p Remux"
    );
}

// -------------------------------------------------------------- resources

fn show_view() -> SeriesView {
    SeriesView {
        id: 7,
        tvdb_id: Some(280_619),
        tmdb_id: Some(63_639),
        imdb_id: Some("tt3230854".to_owned()),
        title: "The Expanse".to_owned(),
        original_title: Some("The Expanse".to_owned()),
        sort_title: "expanse".to_owned(),
        year: 2015,
        overview: Some("A detective and a rogue ship's crew.".to_owned()),
        runtime: Some(45),
        status: "ended".to_owned(),
        series_type: "standard".to_owned(),
        network: Some("Prime Video".to_owned()),
        poster_path: Some("/expanse.jpg".to_owned()),
        season_folder: true,
        root_folder_path: "/media/tv".to_owned(),
        folder_name: "The Expanse".to_owned(),
        monitored: true,
        monitor_new_items: "all".to_owned(),
        first_aired: Some("2015-12-14".to_owned()),
        last_aired: Some("2022-01-14T00:00:00Z".to_owned()),
        next_airing: None,
        previous_airing: Some("2022-01-14T00:00:00Z".to_owned()),
        original_language: Some("en".to_owned()),
        added_at: "2026-11-16T20:15:13.123Z".to_owned(),
        aliases: vec!["Expanse".to_owned()],
        tags: vec![2, 5],
        quality_profile_id: 4,
        seasons: vec![SeasonView {
            season_number: 1,
            monitored: true,
            title: Some("Season 1".to_owned()),
            next_airing: None,
            previous_airing: Some("2016-02-02T03:00:00Z".to_owned()),
            episode_file_count: 10,
            episode_count: 10,
            total_episode_count: 10,
            size_on_disk: 40_000_000_000,
            release_groups: vec!["GRP".to_owned()],
        }],
    }
}

fn episode_view() -> EpisodeView {
    EpisodeView {
        id: 101,
        series_id: 7,
        tvdb_id: Some(5_000_001),
        season_number: 1,
        episode_number: 1,
        absolute_number: Some(1),
        title: "Dulcinea".to_owned(),
        overview: Some("In the asteroid belt, Detective Miller searches for Julie Mao.".to_owned()),
        air_date: Some("2015-12-14".to_owned()),
        air_date_utc: Some("2015-12-15T03:00:00Z".to_owned()),
        runtime: Some(46),
        monitored: true,
        file: Some(EpisodeFileView {
            id: 201,
            series_id: 7,
            season_number: 1,
            relative_path: "Season 1/The Expanse - S01E01 - Dulcinea Bluray-1080p.mkv".to_owned(),
            size: 4_000_000_000,
            quality_id: CoreQuality::Remux1080p.id(),
            release_group: Some("GRP".to_owned()),
            scene_name: Some("The.Expanse.S01E01.1080p.BluRay.REMUX-GRP".to_owned()),
            languages: vec!["en".to_owned(), "fr".to_owned()],
            release_type: ReleaseType::SingleEpisode,
            custom_formats: Vec::new(),
            custom_format_score: 0,
            media_info: Some(MediaInfoResource {
                id: 1,
                audio_bitrate: 640_000,
                audio_channels: 5.1,
                audio_codec: "AC3".to_owned(),
                video_codec: "x264".to_owned(),
                resolution: "1920x1080".to_owned(),
                run_time: "00:46:00".to_owned(),
                ..MediaInfoResource::default()
            }),
            quality_cutoff_not_met: false,
            added_at: "2026-11-17T08:00:00.000Z".to_owned(),
        }),
    }
}

/// A series resource with every array and nested object filled, including
/// fields Unseenarr has no source for, so the checker validates all of them.
fn full_series() -> SeriesResource {
    let mut series = series_resource(&show_view());
    series.alternate_titles = vec![AlternateTitleResource {
        title: "Expanse".to_owned(),
        season_number: Some(1),
        scene_season_number: Some(1),
        scene_origin: "tvdb".to_owned(),
        comment: "short".to_owned(),
    }];
    series.season_types = vec![SeasonTypeResource {
        name: "Aired Order".to_owned(),
        kind: "official".to_owned(),
        season_numbers: vec![1, 2],
        episode_count: 23,
    }];
    series.translations = vec![SeriesTranslationResource {
        language: language("fr"),
        title: "The Expanse".to_owned(),
        overview: "Synopsis".to_owned(),
    }];
    series.folders = vec![SeriesFolderResource {
        language: language("en"),
        folder: "The Expanse".to_owned(),
    }];
    series.genres = vec!["Science Fiction".to_owned(), "Drama".to_owned()];
    series.ratings = Ratings {
        votes: 120_000,
        value: 8.5,
    };
    series.episodes_changed = Some(false);
    series.seasons[0].images = vec![MediaCover {
        cover_type: MediaCoverTypes::Poster,
        url: "https://image.tmdb.org/t/p/original/s1.jpg".to_owned(),
        remote_url: "https://image.tmdb.org/t/p/original/s1.jpg".to_owned(),
    }];
    series
}

#[test]
fn series_and_seasons_have_every_field() {
    let series = full_series();
    assert_valid("SeriesResource", &series);
    assert_valid("SeasonResource", &series.seasons[0]);
    assert_valid("SeriesResource", &SeriesResource::default());
    assert_valid("SeasonResource", &SeasonResource::default());
}

#[test]
fn episodes_and_episode_files_have_every_field() {
    let mut episode = episode_resource(&episode_view(), "/media/tv/The Expanse");
    episode.last_search_time = Some(Timestamp::parse("2026-11-20"));
    episode.series = Some(full_series());
    episode.images = vec![MediaCover {
        cover_type: MediaCoverTypes::Screenshot,
        url: "https://image.tmdb.org/t/p/original/ep1.jpg".to_owned(),
        remote_url: "https://image.tmdb.org/t/p/original/ep1.jpg".to_owned(),
    }];
    let file = episode.episode_file.as_mut().unwrap();
    file.custom_formats = vec![CustomFormatResource {
        id: 1,
        name: "x265".to_owned(),
        include_custom_format_when_renaming: Some(false),
        specifications: vec![CustomFormatSpecificationSchema {
            id: 1,
            name: "x265".to_owned(),
            implementation: "ReleaseTitleSpecification".to_owned(),
            presets: vec![CustomFormatSpecificationSchema::default()],
            ..CustomFormatSpecificationSchema::default()
        }],
    }];
    file.indexer_flags = Some(0);
    assert_valid("EpisodeResource", &episode);
    assert_valid(
        "EpisodeFileResource",
        episode.episode_file.as_ref().unwrap(),
    );
    assert_valid(
        "EpisodeResourcePagingResource",
        &page(
            vec![episode],
            1,
            20,
            1,
            "airDateUtc",
            SortDirection::Descending,
        ),
    );

    let mut bare = episode_view();
    bare.file = None;
    bare.air_date = None;
    bare.air_date_utc = None;
    bare.absolute_number = None;
    assert_valid(
        "EpisodeResource",
        &episode_resource(&bare, "/media/tv/The Expanse"),
    );
    assert_valid("EpisodeResource", &EpisodeResource::default());
    assert_valid("EpisodeFileResource", &EpisodeFileResource::default());
    assert_valid(
        "EpisodesMonitoredResource",
        &EpisodesMonitoredResource {
            episode_ids: vec![101, 102],
            monitored: true,
        },
    );
}

#[test]
fn quality_and_language_profiles_have_every_field() {
    let mut profile = quality_profile(&ProfileView {
        id: 4,
        name: "HD-1080p".to_owned(),
        upgrade_allowed: true,
        cutoff_quality_id: CoreQuality::Remux1080p.id(),
        items: vec![
            Item::Quality {
                quality_id: CoreQuality::Bluray480p.id(),
                allowed: false,
            },
            Item::Group {
                id: 1000,
                name: "WEB 1080p".to_owned(),
                quality_ids: vec![CoreQuality::WebDl1080p.id(), CoreQuality::WebRip1080p.id()],
                allowed: true,
            },
            Item::Quality {
                quality_id: CoreQuality::Remux1080p.id(),
                allowed: true,
            },
        ],
        min_format_score: 0,
        cutoff_format_score: 10,
        min_upgrade_format_score: 1,
        format_scores: Vec::new(),
    });
    assert_valid("QualityProfileResource", &profile);
    profile.format_items = vec![ProfileFormatItemResource {
        id: 1,
        format: 2,
        name: "x265".to_owned(),
        score: 50,
    }];
    assert_valid("QualityProfileResource", &profile);
    assert_valid("QualityProfileResource", &QualityProfileResource::default());

    let lang_profile = language_profile(&LanguageProfileView {
        id: 1,
        name: "English".to_owned(),
        upgrade_allowed: true,
        cutoff: "en".to_owned(),
        languages: vec![("en".to_owned(), true), ("ja".to_owned(), false)],
    });
    assert_valid("LanguageProfileResource", &lang_profile);
    assert_valid(
        "LanguageProfileResource",
        &LanguageProfileResource::default(),
    );
}

#[test]
fn root_folders_and_tags_have_every_field() {
    let folder = root_folder(&RootFolderView {
        id: 1,
        path: "/media/tv".to_owned(),
        accessible: true,
        free_space: Some(1_000_000),
        total_space: Some(2_000_000),
        unmapped: vec!["Stray".to_owned()],
    });
    assert_valid("RootFolderResource", &folder);
    assert_valid("RootFolderResource", &RootFolderResource::default());
    assert_valid("TagResource", &map::tag(3, "anime"));
}

fn queue_view() -> QueueView {
    QueueView {
        id: 9,
        series: Some(show_view()),
        episode: Some(episode_view()),
        season_number: Some(1),
        quality_id: CoreQuality::Remux1080p.id(),
        languages: vec!["en".to_owned()],
        title: "The.Expanse.S01E01.1080p.BluRay.REMUX-GRP".to_owned(),
        size: 4e9,
        size_left: 1e9,
        time_left_seconds: Some(93_784),
        estimated_completion: Some("2026-11-26T10:00:00Z".to_owned()),
        added: Some("2026-11-25T08:00:00Z".to_owned()),
        status: QueueStatus::Downloading,
        tracked_status: TrackedDownloadStatus::Warning,
        tracked_state: TrackedDownloadState::Downloading,
        status_messages: vec![("Stalled".to_owned(), vec!["No seeds".to_owned()])],
        error_message: Some("none".to_owned()),
        download_id: Some("ABCDEF".to_owned()),
        protocol: DownloadProtocol::Torrent,
        download_client: Some("qBittorrent".to_owned()),
        indexer: Some("Indexer".to_owned()),
        output_path: Some("/downloads/x".to_owned()),
    }
}

#[test]
fn the_queue_has_every_field() {
    let item = queue_item(&queue_view());
    assert_eq!(item.timeleft.as_deref(), Some("1.02:03:04"));
    assert_eq!(item.quality.quality.id, 20);
    assert!(item.episode_has_file);
    assert_valid("QueueResource", &item);

    let mut nothing = queue_view();
    nothing.series = None;
    nothing.episode = None;
    nothing.season_number = None;
    nothing.time_left_seconds = None;
    nothing.estimated_completion = None;
    nothing.added = None;
    let nothing = queue_item(&nothing);
    assert!(!nothing.episode_has_file);
    assert_valid("QueueResource", &nothing);
    assert_valid("QueueResource", &QueueResource::default());
    assert_valid(
        "QueueResourcePagingResource",
        &page(
            vec![item, nothing],
            1,
            20,
            2,
            "timeleft",
            SortDirection::Default,
        ),
    );
    assert_valid(
        "QueueResourcePagingResource",
        &QueueResourcePagingResource::default(),
    );
}

#[test]
fn dashboard_and_history_resources_have_every_field() {
    let health = health(&HealthView {
        id: 1,
        source: Some("RootFolder".to_owned()),
        kind: HealthCheckResult::Warning,
        message: Some("/tv is not accessible".to_owned()),
        wiki_url: None,
    });
    assert_valid("HealthResource", &health);
    assert_valid("HealthResource", &HealthResource::default());
    let disk = disk_space(&DiskSpaceView {
        id: 1,
        path: "/tv".to_owned(),
        label: "/tv".to_owned(),
        free_space: 1_000,
        total_space: 2_000,
    });
    assert_valid("DiskSpaceResource", &disk);
    assert_valid("DiskSpaceResource", &DiskSpaceResource::default());
    let row = history_item(&HistoryView {
        id: 5,
        episode_id: 101,
        series_id: 7,
        source_title: Some("The.Expanse.S01E01-GRP".to_owned()),
        quality_id: CoreQuality::Remux1080p.id(),
        date: "2026-11-25T08:00:00Z".to_owned(),
        download_id: Some("ABCDEF".to_owned()),
        event_type: EpisodeHistoryEventType::Grabbed,
        data: Some(
            map::history_data(&json!({ "releaseTitle": "The.Expanse.S01E01-GRP" })).unwrap(),
        ),
        episode: Some(episode_view()),
        series: Some(show_view()),
    });
    assert_valid("HistoryResource", &row);
    assert_valid(
        "HistoryResource",
        &history_item(&HistoryView {
            date: "2026-11-25T08:00:00Z".to_owned(),
            ..HistoryView::default()
        }),
    );
    assert_valid(
        "HistoryResourcePagingResource",
        &page(vec![row], 1, 10, 1, "date", SortDirection::Descending),
    );
    assert_valid(
        "HistoryResourcePagingResource",
        &HistoryResourcePagingResource::default(),
    );
    let status = queue_status(&QueueStatusView {
        total_count: 3,
        count: 2,
        unknown_count: 1,
        errors: true,
        warnings: false,
        unknown_errors: false,
        unknown_warnings: true,
    });
    assert_valid("QueueStatusResource", &status);
    assert_valid("QueueStatusResource", &QueueStatusResource::default());
}

#[test]
fn commands_and_system_have_every_field() {
    let done = command(&CommandView {
        id: 3,
        name: "MissingEpisodeSearch".to_owned(),
        status: CommandStatus::Completed,
        queued: "2026-11-25T10:00:00Z".to_owned(),
        started: Some("2026-11-25T10:00:01Z".to_owned()),
        ended: Some("2026-11-25T10:00:05Z".to_owned()),
    });
    assert_eq!(done.command_name, "Missing Episode Search");
    assert_eq!(done.result, CommandResult::Successful);
    assert_valid("CommandResource", &done);
    let mut with_duration = done;
    with_duration.duration = Some("00:00:04".to_owned());
    assert_valid("CommandResource", &with_duration);
    assert_valid("CommandResource", &CommandResource::default());

    let status = system(&SystemView {
        start_time: "2026-11-25T09:00:00Z".to_owned(),
        startup_path: "/app".to_owned(),
        app_data: "/data".to_owned(),
        os_name: "debian".to_owned(),
        os_version: "13".to_owned(),
        sqlite_version: "3.46.0".to_owned(),
    });
    assert_eq!(status.version, SONARR_VERSION);
    assert_eq!(status.app_name, "Sonarr");
    assert_eq!(status.url_base, "/sonarr");
    assert_valid("SystemResource", &status);
    assert_valid("SystemResource", &SystemResource::default());
}

// ------------------------------------------- recorded-fixture contract (#96)

/// Fixture file -> (schema, top-level shape). Every non-empty `fixture` in
/// `COMPAT_ENDPOINTS` appears here. No real Sonarr was available to record
/// from, so each fixture is shaped from the pinned schema (the same
/// fallback `fixtures/prowlarr` and the Radarr `queue.json` use) until
/// `scripts/record_sonarr.py` replaces it with a recording from a real
/// Sonarr of the pinned version (docs/12-testing.md). Values are plausible
/// (`/tv`, The Expanse) but carry no operator's paths or secrets.
const FIXTURE_SHAPES: &[(&str, &str, bool)] = &[
    ("system_status.json", "SystemResource", false),
    ("qualityprofile.json", "QualityProfileResource", true),
    ("rootfolder.json", "RootFolderResource", true),
    ("languageprofile.json", "LanguageProfileResource", true),
    ("series.json", "SeriesResource", true),
    ("episode.json", "EpisodeResource", true),
    ("command.json", "CommandResource", false),
    ("tag.json", "TagResource", true),
    ("health.json", "HealthResource", true),
    ("diskspace.json", "DiskSpaceResource", true),
    ("calendar.json", "EpisodeResource", true),
    (
        "wanted-missing.json",
        "EpisodeResourcePagingResource",
        false,
    ),
    ("history.json", "HistoryResourcePagingResource", false),
    ("queue.json", "QueueResourcePagingResource", false),
    ("queue-status.json", "QueueStatusResource", false),
    ("queue-details.json", "QueueResource", true),
];

fn fixture_text(file: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/sonarr")
        .join(file);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("fixture {file} at {path:?}: {error}"))
}

fn fixture_rows(file: &str, is_array: bool) -> Vec<Value> {
    let value: Value = serde_json::from_str(&fixture_text(file)).unwrap();
    if is_array {
        value
            .as_array()
            .unwrap_or_else(|| panic!("{file} should be a JSON array"))
            .clone()
    } else {
        vec![value]
    }
}

/// An episode resource with nested objects populated (series, images and
/// a file with custom formats), so the key-set comparison sees every key
/// our DTOs can emit.
fn full_episode() -> EpisodeResource {
    let mut episode = episode_resource(&episode_view(), "/tv/The Expanse");
    episode.last_search_time = Some(Timestamp::parse("2026-11-20"));
    episode.series = Some(full_series());
    episode.images = vec![MediaCover {
        cover_type: MediaCoverTypes::Screenshot,
        url: "https://image.tmdb.org/t/p/original/ep1.jpg".to_owned(),
        remote_url: "https://image.tmdb.org/t/p/original/ep1.jpg".to_owned(),
    }];
    let file = episode.episode_file.as_mut().unwrap();
    file.custom_formats = vec![CustomFormatResource {
        id: 1,
        name: "x265".to_owned(),
        include_custom_format_when_renaming: Some(false),
        specifications: vec![CustomFormatSpecificationSchema {
            id: 1,
            name: "x265".to_owned(),
            implementation: "ReleaseTitleSpecification".to_owned(),
            presets: vec![CustomFormatSpecificationSchema::default()],
            ..CustomFormatSpecificationSchema::default()
        }],
    }];
    file.indexer_flags = Some(0);
    episode
}

/// A serialised resource of `schema` with nested objects populated, so the
/// key-set comparison sees every key our DTOs can emit.
fn sample_for(schema: &str) -> Value {
    let value: Value = match schema {
        "SystemResource" => serde_json::to_value(system(&SystemView {
            start_time: "2026-11-25T09:00:00Z".to_owned(),
            startup_path: "/app".to_owned(),
            app_data: "/data".to_owned(),
            os_name: "debian".to_owned(),
            os_version: "13".to_owned(),
            sqlite_version: "3.46.0".to_owned(),
        }))
        .unwrap(),
        "QualityProfileResource" => {
            let mut profile = quality_profile(&ProfileView {
                id: 4,
                name: "HD-1080p".to_owned(),
                upgrade_allowed: true,
                cutoff_quality_id: CoreQuality::Remux1080p.id(),
                items: vec![
                    Item::Quality {
                        quality_id: CoreQuality::Bluray480p.id(),
                        allowed: false,
                    },
                    Item::Group {
                        id: 1000,
                        name: "WEB 1080p".to_owned(),
                        quality_ids: vec![
                            CoreQuality::WebDl1080p.id(),
                            CoreQuality::WebRip1080p.id(),
                        ],
                        allowed: true,
                    },
                    Item::Quality {
                        quality_id: CoreQuality::Remux1080p.id(),
                        allowed: true,
                    },
                ],
                min_format_score: 0,
                cutoff_format_score: 10,
                min_upgrade_format_score: 1,
                format_scores: Vec::new(),
            });
            profile.format_items = vec![ProfileFormatItemResource {
                id: 1,
                format: 2,
                name: "x265".to_owned(),
                score: 50,
            }];
            serde_json::to_value(profile).unwrap()
        }
        "RootFolderResource" => serde_json::to_value(root_folder(&RootFolderView {
            id: 1,
            path: "/tv".to_owned(),
            accessible: true,
            free_space: Some(1_000_000),
            total_space: Some(2_000_000),
            unmapped: vec!["Stray".to_owned()],
        }))
        .unwrap(),
        "LanguageProfileResource" => serde_json::to_value(language_profile(&LanguageProfileView {
            id: 1,
            name: "English".to_owned(),
            upgrade_allowed: true,
            cutoff: "en".to_owned(),
            languages: vec![("en".to_owned(), true), ("ja".to_owned(), false)],
        }))
        .unwrap(),
        "SeriesResource" => serde_json::to_value(full_series()).unwrap(),
        "EpisodeResource" => serde_json::to_value(full_episode()).unwrap(),
        "EpisodeResourcePagingResource" => serde_json::to_value(page(
            vec![full_episode()],
            1,
            10,
            1,
            "airDateUtc",
            SortDirection::Descending,
        ))
        .unwrap(),
        "TagResource" => serde_json::to_value(map::tag(1, "seerr")).unwrap(),
        "CommandResource" => serde_json::to_value(command(&CommandView {
            id: 0,
            name: "MissingEpisodeSearch".to_owned(),
            status: CommandStatus::Queued,
            queued: "2026-11-25T10:00:00Z".to_owned(),
            started: None,
            ended: None,
        }))
        .unwrap(),
        "HealthResource" => serde_json::to_value(health(&HealthView {
            id: 1,
            source: Some("RootFolder".to_owned()),
            kind: HealthCheckResult::Warning,
            message: Some("/tv is not accessible".to_owned()),
            wiki_url: None,
        }))
        .unwrap(),
        "DiskSpaceResource" => serde_json::to_value(disk_space(&DiskSpaceView {
            id: 1,
            path: "/tv".to_owned(),
            label: "/tv".to_owned(),
            free_space: 123_456_789,
            total_space: 987_654_321,
        }))
        .unwrap(),
        "HistoryResourcePagingResource" => serde_json::to_value(page(
            vec![history_item(&HistoryView {
                id: 5,
                episode_id: 101,
                series_id: 7,
                source_title: Some("The.Expanse.S01E01-GRP".to_owned()),
                quality_id: CoreQuality::Remux1080p.id(),
                date: "2026-11-25T08:00:00Z".to_owned(),
                download_id: Some("ABCDEF".to_owned()),
                event_type: EpisodeHistoryEventType::Grabbed,
                data: Some(
                    map::history_data(&json!({ "releaseTitle": "The.Expanse.S01E01-GRP" }))
                        .unwrap(),
                ),
                episode: Some(episode_view()),
                series: Some(show_view()),
            })],
            1,
            10,
            1,
            "date",
            SortDirection::Descending,
        ))
        .unwrap(),
        "QueueResourcePagingResource" => serde_json::to_value(page(
            vec![queue_item(&queue_view())],
            1,
            10,
            1,
            "timeleft",
            SortDirection::Default,
        ))
        .unwrap(),
        "QueueStatusResource" => serde_json::to_value(queue_status(&QueueStatusView {
            total_count: 3,
            count: 2,
            unknown_count: 1,
            errors: true,
            warnings: false,
            unknown_errors: false,
            unknown_warnings: true,
        }))
        .unwrap(),
        "QueueResource" => serde_json::to_value(queue_item(&queue_view())).unwrap(),
        other => panic!("no sample for schema {other}"),
    };
    value
}

fn kind_of(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// One representative sample merging every value in `samples`.
///
/// Objects take the union of their keys, arrays pool every sample's
/// items, and `null` never wins over a real value: a sample array can
/// hold variants (a quality-profile quality item with a `quality`
/// object next to a group with `quality: null` and nested `items`),
/// and every recorded item must be checked against the fullest shape
/// those variants collectively show, rather than against whichever
/// variant happens to be first.
fn merged_sample(samples: &[Value]) -> Value {
    let samples: Vec<&Value> = samples.iter().filter(|value| !value.is_null()).collect();
    let Some(first) = samples.first() else {
        return Value::Null;
    };
    if samples.iter().all(|value| value.is_object()) {
        let keys: BTreeSet<&String> = samples
            .iter()
            .filter_map(|value| value.as_object())
            .flat_map(|map| map.keys())
            .collect();
        let mut merged = serde_json::Map::new();
        for key in keys {
            let values: Vec<Value> = samples
                .iter()
                .filter_map(|value| value.as_object().and_then(|map| map.get(key)))
                .cloned()
                .collect();
            merged.insert(key.clone(), merged_sample(&values));
        }
        Value::Object(merged)
    } else if samples.iter().all(|value| value.is_array()) {
        let mut items = Vec::new();
        for sample in samples {
            if let Value::Array(inner) = sample {
                items.extend(inner.iter().cloned());
            }
        }
        Value::Array(items)
    } else {
        (*first).clone()
    }
}

fn compare_keys(recorded: &Value, ours: &Value, path: &str, problems: &mut Vec<String>) {
    match (recorded, ours) {
        (Value::Object(recorded_map), Value::Object(our_map)) => {
            for key in recorded_map.keys() {
                if !our_map.contains_key(key) {
                    problems.push(format!("{path}.{key}: recorded but missing in ours"));
                }
            }
            for key in our_map.keys() {
                if !recorded_map.contains_key(key) {
                    problems.push(format!("{path}.{key}: in ours but not recorded"));
                }
            }
            for (key, recorded_inner) in recorded_map {
                if let Some(our_inner) = our_map.get(key) {
                    compare_keys(
                        recorded_inner,
                        our_inner,
                        &format!("{path}.{key}"),
                        problems,
                    );
                }
            }
        }
        (Value::Array(recorded_items), Value::Array(our_items)) => {
            if our_items.is_empty() {
                for index in 0..recorded_items.len() {
                    problems.push(format!(
                        "{path}[{index}]: recorded item but ours has no sample item"
                    ));
                }
            } else {
                // Every recorded item is compared recursively, not just
                // the first. The sample is the merged shape of all our
                // items (see `merged_sample`), so a later item cannot
                // hide a missing key or a wrong type behind an earlier
                // item, and a group item's nested items are checked
                // even though a quality item's are empty.
                let sample = merged_sample(our_items);
                for (index, recorded_item) in recorded_items.iter().enumerate() {
                    compare_keys(
                        recorded_item,
                        &sample,
                        &format!("{path}[{index}]"),
                        problems,
                    );
                }
            }
        }
        _ => {
            if !recorded.is_null() && !ours.is_null() && kind_of(recorded) != kind_of(ours) {
                problems.push(format!(
                    "{path}: recorded {} but ours {}",
                    kind_of(recorded),
                    kind_of(ours)
                ));
            }
        }
    }
}

/// The success statuses our handlers return that the pinned document does
/// not list: it documents `200` for every write, while a create answers
/// `201` (as Radarr's does) and a delete with no body answers `204`.
const STATUS_DEVIATIONS: &[(&str, &str, u16)] = &[
    ("POST", "/sonarr/api/v3/series", 201),
    ("POST", "/sonarr/api/v3/command", 201),
    ("POST", "/sonarr/api/v3/tag", 201),
    ("DELETE", "/sonarr/api/v3/series/{id}", 204),
];

/// The upstream path for an inventory path: `PUT /series` is Seerr's
/// body-id form of upstream `PUT /series/{id}`, and the feed lives
/// outside `/api/v3` upstream too.
fn upstream_path(method: &str, path: &str) -> String {
    if let Some(rest) = path.strip_prefix("/sonarr/feed") {
        return format!("/feed{rest}");
    }
    let rest = path
        .strip_prefix("/sonarr/api/v3")
        .unwrap_or_else(|| panic!("{path} is not under /sonarr/api/v3 or /sonarr/feed"));
    if method == "PUT" && rest == "/series" {
        "/api/v3/series/{id}".to_owned()
    } else {
        format!("/api/v3{rest}")
    }
}

#[test]
fn every_implemented_endpoint_has_a_fixture_and_the_pinned_status() {
    let document = pinned();
    let mut seen = BTreeSet::new();
    for endpoint in COMPAT_ENDPOINTS.iter().chain(FEED_ENDPOINTS) {
        assert!(
            seen.insert((endpoint.method, endpoint.path)),
            "duplicate inventory entry {} {}",
            endpoint.method,
            endpoint.path
        );
        let upstream = upstream_path(endpoint.method, endpoint.path);
        let operation =
            &document["paths"][&upstream][endpoint.method.to_ascii_lowercase().as_str()];
        assert!(
            !operation.is_null(),
            "{} {}: no such path in the pinned document",
            endpoint.method,
            endpoint.path
        );
        let statuses: Vec<&str> = operation["responses"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .filter(|code| code.starts_with('2'))
            .collect();
        let deviation =
            STATUS_DEVIATIONS.contains(&(endpoint.method, endpoint.path, endpoint.status));
        assert!(
            statuses.contains(&endpoint.status.to_string().as_str()) || deviation,
            "{} {}: inventory status {} but the pinned document has {statuses:?} \
             (not a listed deviation)",
            endpoint.method,
            endpoint.path,
            endpoint.status
        );
        if !endpoint.fixture.is_empty() {
            assert!(
                FIXTURE_SHAPES
                    .iter()
                    .any(|(file, _, _)| *file == endpoint.fixture),
                "{} {}: fixture {} has no shape entry",
                endpoint.method,
                endpoint.path,
                endpoint.fixture
            );
            let _ = fixture_text(endpoint.fixture);
        }
    }
    // Every fixture shape is named by an inventory row, so no fixture can
    // drift unreferenced.
    for (file, _, _) in FIXTURE_SHAPES {
        assert!(
            COMPAT_ENDPOINTS.iter().any(|e| e.fixture == *file),
            "fixture {file} has no inventory row"
        );
    }
    // Every `STATUS_DEVIATIONS` row still names a registered deviation.
    for (method, path, status) in STATUS_DEVIATIONS {
        assert!(
            COMPAT_ENDPOINTS
                .iter()
                .any(|e| e.method == *method && e.path == *path && e.status == *status),
            "stale status deviation {method} {path} {status}"
        );
    }
}

#[test]
fn every_unimplemented_docs14_row_exists_upstream_and_is_not_registered() {
    let document = pinned();
    for endpoint in UNIMPLEMENTED_ENDPOINTS {
        assert!(
            !COMPAT_ENDPOINTS
                .iter()
                .any(|e| e.method == endpoint.method && e.path == endpoint.path),
            "{} {} is both implemented and unimplemented",
            endpoint.method,
            endpoint.path
        );
        let upstream = upstream_path(endpoint.method, endpoint.path);
        let operation =
            &document["paths"][&upstream][endpoint.method.to_ascii_lowercase().as_str()];
        assert!(
            !operation.is_null(),
            "{} {}: no such path in the pinned document",
            endpoint.method,
            endpoint.path
        );
    }
}

#[test]
fn recorded_fixtures_validate_and_match_our_key_sets() {
    let checker = Checker::new(false);
    for (file, schema, is_array) in FIXTURE_SHAPES {
        let rows = fixture_rows(file, *is_array);
        assert!(!rows.is_empty(), "{file} should not be empty");
        let ours = sample_for(schema);
        for (index, row) in rows.iter().enumerate() {
            let problems = checker.problems(schema, row);
            assert!(
                problems.is_empty(),
                "{file}[{index}] ({schema}) vs pinned schema: {problems:#?}"
            );
            let mut key_problems = Vec::new();
            compare_keys(row, &ours, schema, &mut key_problems);
            assert!(
                key_problems.is_empty(),
                "{file}[{index}] ({schema}) vs our DTO keys: {key_problems:#?}"
            );
        }
    }
}

#[test]
fn compare_keys_rejects_a_later_array_item_missing_a_key() {
    let recorded = json!({
        "languages": [{"id": 1, "name": "English"}, {"id": 2}]
    });
    let ours = json!({"languages": [{"id": 1, "name": "English"}]});
    let mut problems = Vec::new();
    compare_keys(&recorded, &ours, "LanguageProfileResource", &mut problems);
    assert_eq!(
        problems,
        ["LanguageProfileResource.languages[1].name: in ours but not recorded"]
    );
}

#[test]
fn compare_keys_rejects_a_later_array_item_with_the_wrong_type() {
    let recorded = json!({
        "languages": [{"id": 1, "name": "English"}, {"id": 2, "name": 2}]
    });
    let ours = json!({"languages": [{"id": 1, "name": "English"}]});
    let mut problems = Vec::new();
    compare_keys(&recorded, &ours, "LanguageProfileResource", &mut problems);
    assert_eq!(
        problems,
        ["LanguageProfileResource.languages[1].name: recorded number but ours string"]
    );
}

#[test]
fn compare_keys_rejects_a_missing_key_in_a_later_items_nested_array() {
    // The second top-level item is a group: its nested items only appear
    // in the second sample item, so checking later items against the
    // first sample item alone would never reach them.
    let recorded = json!({
        "items": [
            {"id": 3, "quality": {"id": 3}, "items": []},
            {
                "id": 1000,
                "quality": null,
                "items": [
                    {"id": 3, "quality": {"id": 3}, "items": []},
                    {"id": 15, "items": []}
                ]
            }
        ]
    });
    let ours = json!({
        "items": [
            {"id": 0, "quality": {"id": 0}, "items": []},
            {
                "id": 1000,
                "quality": null,
                "items": [{"id": 3, "quality": {"id": 3}, "items": []}]
            }
        ]
    });
    let mut problems = Vec::new();
    compare_keys(&recorded, &ours, "QualityProfileResource", &mut problems);
    assert_eq!(
        problems,
        ["QualityProfileResource.items[1].items[1].quality: in ours but not recorded"]
    );
}
