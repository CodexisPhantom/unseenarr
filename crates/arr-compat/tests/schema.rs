//! Contract test: what the Radarr DTOs serialise to is checked against the
//! pinned upstream OpenAPI document (docs/12-testing.md, "Compat contract
//! tests", step 2).
//!
//! The check is stricter than JSON Schema: the upstream document has no
//! `required` list, but docs/14 promises that no field is omitted, so every
//! property of a schema must be present. Keys outside the schema are errors
//! (`additionalProperties: false` upstream). A `null` is accepted where the
//! schema says `nullable`, and for the few objects that Radarr itself leaves
//! out when there is nothing to show (`NULL_OBJECTS`).

use std::collections::BTreeSet;
use std::path::PathBuf;

use arr_compat::radarr::dto::*;
use arr_compat::radarr::map::{self, *};
use arr_compat::radarr::{COMPAT_ENDPOINTS, FEED_ENDPOINTS, RADARR_VERSION};
use serde::Serialize;
use serde_json::{Value, json};
use unseenarr_core::profile::Item;

/// `Schema.property` pairs that may be `null` although the schema says they
/// cannot: an object that stands for "nothing here" (docs/14).
const NULL_OBJECTS: [&str; 8] = [
    "MovieResource.movieFile",
    "MovieResource.collection",
    "QueueResource.movie",
    "HistoryResource.movie",
    "QualityProfileQualityItemResource.quality",
    "IndexerResource.message",
    "DownloadClientResource.message",
    "Field.value",
];

fn pinned_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/radarr")
        .join(format!("openapi-{RADARR_VERSION}.json"))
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
    // Without the presence check the same value passes.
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

    let mut movie = serde_json::to_value(MovieResource::default()).unwrap();
    movie["status"] = json!("coming");
    movie["added"] = json!("yesterday");
    movie["movieFile"] = Value::Null;
    movie["originalLanguage"] = Value::Null;
    assert_eq!(checker.problems("MovieResource", &movie).len(), 3);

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
    assert_eq!(name, format!("openapi-{RADARR_VERSION}.json"));
    assert_eq!(pinned()["info"]["title"], "Radarr");
    // Radarr's own recorded answer has no `maxSize` from Bluray-1080p up, so
    // only the types are checked.
    let recorded = include_str!("../../../fixtures/radarr/qualitydefinition.json");
    let recorded: Vec<Value> = serde_json::from_str(recorded).unwrap();
    let checker = Checker::new(false);
    for row in &recorded {
        let problems = checker.problems("QualityDefinitionResource", row);
        assert!(problems.is_empty(), "{problems:?}");
    }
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
        // The serde name is the wire name.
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
        MovieStatusType,
        MediaCoverTypes,
        AddMovieMethod,
        MonitorTypes,
        RatingType,
        SourceType,
        QualitySource,
        Modifier,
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
        PrivacyLevel,
        ProviderMessageType,
        HealthCheckResult,
        MovieHistoryEventType,
    );
}

#[test]
fn every_core_quality_maps_to_a_schema_quality() {
    for core in unseenarr_core::quality::Quality::ALL {
        let quality = Quality::from(core);
        assert_valid("Quality", &quality);
        assert_eq!(quality.id, core.id());
    }
}

// -------------------------------------------------------------- resources

fn view() -> MovieView {
    MovieView {
        id: 7,
        tmdb_id: 603,
        imdb_id: Some("tt0133093".to_owned()),
        title: "The Matrix".to_owned(),
        original_title: Some("The Matrix".to_owned()),
        original_language: Some("en".to_owned()),
        sort_title: "matrix".to_owned(),
        year: 1999,
        overview: Some("A hacker learns the truth.".to_owned()),
        runtime: Some(136),
        status: "released".to_owned(),
        in_cinemas: Some("1999-03-30".to_owned()),
        digital_release: Some("2004-09-21T00:00:00.000Z".to_owned()),
        physical_release: None,
        poster_path: Some("/poster.jpg".to_owned()),
        root_folder_path: "/media/movies".to_owned(),
        folder_name: "The Matrix (1999)".to_owned(),
        monitored: true,
        minimum_availability: "released".to_owned(),
        added_at: "2026-11-16T20:15:13.123Z".to_owned(),
        tags: vec![2, 5],
        quality_profile_id: 4,
        file: Some(FileView {
            id: 11,
            relative_path: "The Matrix (1999) Bluray-1080p.mkv".to_owned(),
            size: 8_000_000_000,
            quality_id: 7,
            release_group: Some("GRP".to_owned()),
            edition: Some("Director's Cut".to_owned()),
            scene_name: Some("The.Matrix.1999.1080p.BluRay.x264-GRP".to_owned()),
            languages: vec!["en".to_owned(), "fr".to_owned()],
            media_info: None,
            added_at: "2026-11-17T08:00:00.000Z".to_owned(),
            custom_formats: Vec::new(),
            custom_format_score: None,
        }),
        collection: Some(MovieCollectionResource {
            title: "The Matrix Collection".to_owned(),
            tmdb_id: 2344,
        }),
        genres: vec!["Action".to_owned()],
    }
}

/// A movie resource with every array and nested object filled, including
/// the fields Unseenarr has no source for, so the checker sees all of them.
fn full_movie() -> MovieResource {
    let mut movie = movie_resource(&view(), "2026-11-25");
    movie.alternate_titles = vec![AlternativeTitleResource {
        id: 1,
        source_type: SourceType::Tmdb,
        movie_metadata_id: 7,
        title: "Matrix".to_owned(),
        clean_title: "matrix".to_owned(),
    }];
    movie.genres = vec!["Action".to_owned()];
    movie.keywords = vec!["simulation".to_owned()];
    movie.collection = Some(MovieCollectionResource {
        title: "The Matrix Collection".to_owned(),
        tmdb_id: 2344,
    });
    let child = RatingChild {
        votes: 10,
        value: 8.7,
        kind: RatingType::User,
    };
    movie.ratings = Ratings {
        imdb: child.clone(),
        tmdb: child.clone(),
        metacritic: child.clone(),
        rotten_tomatoes: RatingChild {
            kind: RatingType::Critic,
            ..child.clone()
        },
        trakt: child,
    };
    movie.secondary_year = Some(2000);
    movie.last_search_time = Some(Timestamp::parse("2026-11-20"));
    movie.release_date = Some(Timestamp::parse("2004-09-21"));
    let file = movie.movie_file.as_mut().unwrap();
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
    file.media_info = MediaInfoResource {
        id: 1,
        audio_bitrate: 640_000,
        audio_channels: 5.1,
        audio_codec: "AC3".to_owned(),
        video_codec: "x264".to_owned(),
        resolution: "1920x1080".to_owned(),
        run_time: "02:16:00".to_owned(),
        ..MediaInfoResource::default()
    };
    movie
}

#[test]
fn a_movie_with_a_file_has_every_field() {
    let movie = full_movie();
    assert_valid("MovieResource", &movie);
    assert_valid("MovieFileResource", movie.movie_file.as_ref().unwrap());
    assert_valid(
        "MovieResourcePagingResource",
        &page(vec![movie], 1, 20, 1, "title", SortDirection::Ascending),
    );
}

#[test]
fn a_movie_without_a_file_or_a_collection_has_every_field() {
    let mut bare = view();
    bare.file = None;
    bare.collection = None;
    bare.imdb_id = None;
    bare.poster_path = None;
    assert_valid("MovieResource", &movie_resource(&bare, "2026-11-25"));
    assert_valid("MovieResource", &MovieResource::default());
    assert_valid("MovieFileResource", &MovieFileResource::default());
}

#[test]
fn lookup_movie_omits_id_only_when_outside_the_library() {
    let in_library = lookup_movie_resource(&view(), "2026-11-25");
    let in_library_json = serde_json::to_value(&in_library).unwrap();
    assert_eq!(in_library_json["id"], 7);
    assert_valid("MovieResource", &in_library);

    let external = lookup_movie_resource(
        &MovieView {
            tmdb_id: 603,
            title: "The Matrix".to_owned(),
            sort_title: "matrix".to_owned(),
            year: 1999,
            status: "released".to_owned(),
            minimum_availability: "released".to_owned(),
            ..MovieView::default()
        },
        "2026-11-25",
    );
    let external_json = serde_json::to_value(&external).unwrap();
    assert!(external_json.get("id").is_none());
    assert_eq!(external_json["path"], "");
    assert_eq!(external_json["folderName"], "");
    assert_eq!(external_json["added"], "0001-01-01T00:00:00Z");
    assert!(
        Checker::new(false)
            .problems("MovieResource", &external_json)
            .is_empty()
    );
    assert_eq!(
        Checker::new(true).problems("MovieResource", &external_json),
        ["MovieResource.id: missing"]
    );
}

#[test]
fn a_profile_with_a_group_has_every_field() {
    let profile = quality_profile(&ProfileView {
        id: 4,
        name: "HD-1080p".to_owned(),
        upgrade_allowed: true,
        cutoff_quality_id: 1000,
        items: vec![
            Item::Quality {
                quality_id: 7,
                allowed: false,
            },
            Item::Group {
                id: 1000,
                name: "WEB 1080p".to_owned(),
                quality_ids: vec![3, 15],
                allowed: true,
            },
        ],
        language: "en".to_owned(),
        min_format_score: 0,
        cutoff_format_score: 10,
        min_upgrade_format_score: 1,
        format_scores: Vec::new(),
    });
    assert_valid("QualityProfileResource", &profile);
    let mut with_format = profile;
    with_format.format_items = vec![ProfileFormatItemResource {
        id: 1,
        format: 2,
        name: "x265".to_owned(),
        score: 50,
    }];
    assert_valid("QualityProfileResource", &with_format);
    assert_valid("QualityProfileResource", &QualityProfileResource::default());
}

#[test]
fn root_folders_and_tags_have_every_field() {
    let folder = root_folder(&RootFolderView {
        id: 1,
        path: "/media/movies".to_owned(),
        accessible: true,
        free_space: Some(1_000_000),
        unmapped: vec!["Stray".to_owned()],
    });
    assert_valid("RootFolderResource", &folder);
    assert_valid("RootFolderResource", &RootFolderResource::default());
    assert_valid("TagResource", &map::tag(3, "4k"));
}

fn queue() -> QueueView {
    QueueView {
        id: 9,
        movie: Some(view()),
        quality_id: 7,
        title: "The.Matrix.1999.1080p.BluRay.x264-GRP".to_owned(),
        size: 8e9,
        size_left: 2e9,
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
        custom_formats: Vec::new(),
        custom_format_score: 0,
    }
}

#[test]
fn the_queue_has_every_field() {
    let item = queue_item(&queue(), "2026-11-25");
    assert_eq!(item.timeleft.as_deref(), Some("1.02:03:04"));
    assert_valid("QueueResource", &item);
    let mut nothing = queue();
    nothing.movie = None;
    nothing.time_left_seconds = None;
    nothing.estimated_completion = None;
    nothing.added = None;
    let nothing = queue_item(&nothing, "2026-11-25");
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
        message: Some("/movies is not accessible".to_owned()),
        wiki_url: None,
    });
    assert_valid("HealthResource", &health);
    assert_valid("HealthResource", &HealthResource::default());
    let disk = disk_space(&DiskSpaceView {
        id: 1,
        path: "/movies".to_owned(),
        label: "/movies".to_owned(),
        free_space: 1_000,
        total_space: 2_000,
    });
    assert_valid("DiskSpaceResource", &disk);
    assert_valid("DiskSpaceResource", &DiskSpaceResource::default());
    let row = history_item(
        &HistoryView {
            id: 5,
            movie_id: 7,
            source_title: Some("The.Matrix.1999-GRP".to_owned()),
            quality_id: 7,
            date: "2026-11-25T08:00:00Z".to_owned(),
            download_id: Some("ABCDEF".to_owned()),
            event_type: MovieHistoryEventType::Grabbed,
            data: Some(
                map::history_data(&json!({ "releaseTitle": "The.Matrix.1999-GRP" })).unwrap(),
            ),
            movie: Some(view()),
        },
        "2026-11-25",
    );
    assert_valid("HistoryResource", &row);
    let bare = history_item(&HistoryView::default(), "2026-11-25");
    assert_valid("HistoryResource", &bare);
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
        name: "MoviesSearch".to_owned(),
        status: CommandStatus::Completed,
        queued: "2026-11-25T10:00:00Z".to_owned(),
        started: Some("2026-11-25T10:00:01Z".to_owned()),
        ended: Some("2026-11-25T10:00:05Z".to_owned()),
    });
    assert_eq!(done.command_name, "Movies Search");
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
    });
    assert_eq!(status.version, RADARR_VERSION);
    assert_eq!(status.app_name, "Radarr");
    assert_eq!(status.url_base, "/radarr");
    assert_valid("SystemResource", &status);
    assert_valid("SystemResource", &SystemResource::default());
}

#[test]
fn import_resources_have_every_field() {
    let field = Field {
        order: 0,
        name: "baseUrl".to_owned(),
        label: "URL".to_owned(),
        value: Some(json!("http://prowlarr:9696")),
        kind: "textbox".to_owned(),
        select_options: vec![SelectOption {
            value: 0,
            name: "Default".to_owned(),
            order: 0,
            hint: "hint".to_owned(),
            divider_after: false,
        }],
        privacy: PrivacyLevel::Normal,
        ..Field::default()
    };
    assert_valid("Field", &field);
    assert_valid("Field", &Field::default());

    let message = ProviderMessage {
        message: "Connected".to_owned(),
        kind: ProviderMessageType::Info,
    };
    assert_valid("ProviderMessage", &message);

    let indexer = IndexerResource {
        id: 1,
        name: "Prowlarr".to_owned(),
        fields: vec![field.clone()],
        implementation: "Torznab".to_owned(),
        message: Some(message.clone()),
        protocol: DownloadProtocol::Torrent,
        ..IndexerResource::default()
    };
    assert_valid("IndexerResource", &indexer);
    assert_valid("IndexerResource", &IndexerResource::default());

    let client = DownloadClientResource {
        id: 1,
        name: "qBittorrent".to_owned(),
        fields: vec![field],
        implementation: "QBittorrent".to_owned(),
        message: Some(message),
        protocol: DownloadProtocol::Torrent,
        ..DownloadClientResource::default()
    };
    assert_valid("DownloadClientResource", &client);
    assert_valid("DownloadClientResource", &DownloadClientResource::default());

    assert_valid(
        "QualityDefinitionResource",
        &QualityDefinitionResource::default(),
    );
    let collection = CollectionResource {
        id: 1,
        title: "The Matrix Collection".to_owned(),
        tmdb_id: 2344,
        movies: vec![CollectionMovieResource::default()],
        ..CollectionResource::default()
    };
    assert_valid("CollectionResource", &collection);
    assert_valid("CollectionResource", &CollectionResource::default());
}

#[test]
fn recorded_fixtures_match_the_pinned_schema_and_deserialize() {
    let checker = Checker::new(false);

    let status_text = include_str!("../../../fixtures/radarr/system_status.json");
    let status_value: Value = serde_json::from_str(status_text).unwrap();
    let problems = checker.problems("SystemResource", &status_value);
    assert!(problems.is_empty(), "system_status: {problems:#?}");
    let _: SystemResource = serde_json::from_str(status_text).unwrap();

    let array_fixtures: [(&str, &str, &str); 9] = [
        (
            "movie.json",
            "MovieResource",
            include_str!("../../../fixtures/radarr/movie.json"),
        ),
        (
            "rootfolder.json",
            "RootFolderResource",
            include_str!("../../../fixtures/radarr/rootfolder.json"),
        ),
        (
            "qualityprofile.json",
            "QualityProfileResource",
            include_str!("../../../fixtures/radarr/qualityprofile.json"),
        ),
        (
            "tag.json",
            "TagResource",
            include_str!("../../../fixtures/radarr/tag.json"),
        ),
        (
            "indexer.json",
            "IndexerResource",
            include_str!("../../../fixtures/radarr/indexer.json"),
        ),
        (
            "downloadclient.json",
            "DownloadClientResource",
            include_str!("../../../fixtures/radarr/downloadclient.json"),
        ),
        (
            "customformat.json",
            "CustomFormatResource",
            include_str!("../../../fixtures/radarr/customformat.json"),
        ),
        (
            "qualitydefinition.json",
            "QualityDefinitionResource",
            include_str!("../../../fixtures/radarr/qualitydefinition.json"),
        ),
        (
            "collection.json",
            "CollectionResource",
            include_str!("../../../fixtures/radarr/collection.json"),
        ),
    ];

    for (file, schema, text) in array_fixtures {
        let rows: Vec<Value> = serde_json::from_str(text).unwrap();
        assert!(!rows.is_empty(), "{file} should not be empty");
        for (index, row) in rows.iter().enumerate() {
            let problems = checker.problems(schema, row);
            assert!(
                problems.is_empty(),
                "{file}[{index}] ({schema}): {problems:#?}"
            );
        }
    }
}

#[test]
fn custom_format_schema_matches_recorded_contract() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../fixtures/radarr/customformat-schema.json"
    ))
    .unwrap();
    let schema = serde_json::to_value(map::custom_format_schema()).unwrap();
    let release_title = schema
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["implementation"] == "ReleaseTitle")
        .unwrap();
    let language = schema
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["implementation"] == "Language")
        .unwrap();
    assert_eq!(release_title["implementationName"], "Release Title");
    assert_eq!(release_title["fields"][0]["type"], "textbox");
    assert_eq!(
        language["fields"][0]["selectOptions"]
            .as_array()
            .unwrap()
            .len(),
        map::language_resources().len()
    );
    for value in [
        "id",
        "name",
        "implementation",
        "implementationName",
        "infoLink",
        "negate",
        "required",
        "fields",
        "presets",
    ] {
        assert!(fixture[0].get(value).is_some(), "fixture missing {value}");
        assert!(release_title.get(value).is_some(), "schema missing {value}");
    }
}

// ------------------------------------------- recorded-fixture contract (#80)

/// Fixture file -> (schema, top-level shape). Every non-empty `fixture` in
/// `COMPAT_ENDPOINTS` appears here; `queue.json`, `command.json`,
/// `language.json` and `qualityprofile-schema.json` are shaped from the
/// pinned schema until `scripts/record_radarr.py` replaces them with a
/// recording from a real Radarr (docs/12-testing.md).
const FIXTURE_SHAPES: &[(&str, &str, bool)] = &[
    ("system_status.json", "SystemResource", false),
    ("movie.json", "MovieResource", true),
    ("qualityprofile.json", "QualityProfileResource", true),
    (
        "qualityprofile-schema.json",
        "QualityProfileResource",
        false,
    ),
    ("rootfolder.json", "RootFolderResource", true),
    ("tag.json", "TagResource", true),
    ("language.json", "LanguageResource", true),
    ("queue.json", "QueueResourcePagingResource", false),
    ("command.json", "CommandResource", false),
    ("customformat.json", "CustomFormatResource", true),
    (
        "customformat-schema.json",
        "CustomFormatSpecificationSchema",
        true,
    ),
    ("qualitydefinition.json", "QualityDefinitionResource", true),
    ("health.json", "HealthResource", true),
    ("diskspace.json", "DiskSpaceResource", true),
    ("calendar.json", "MovieResource", true),
    ("wanted-missing.json", "MovieResourcePagingResource", false),
    ("history.json", "HistoryResourcePagingResource", false),
    ("queue-status.json", "QueueStatusResource", false),
    ("queue-details.json", "QueueResource", true),
];

fn fixture_text(file: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/radarr")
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

/// A serialised resource of `schema` with nested objects populated, so the
/// key-set comparison sees every key our DTOs can emit.
fn sample_for(schema: &str) -> Value {
    let value: Value = match schema {
        "SystemResource" => serde_json::to_value(SystemResource::default()).unwrap(),
        "MovieResource" => serde_json::to_value(full_movie()).unwrap(),
        "QualityProfileResource" => {
            let mut profile = quality_profile(&ProfileView {
                id: 4,
                name: "HD-1080p".to_owned(),
                upgrade_allowed: true,
                cutoff_quality_id: 1000,
                items: vec![
                    Item::Quality {
                        quality_id: 7,
                        allowed: false,
                    },
                    Item::Group {
                        id: 1000,
                        name: "WEB 1080p".to_owned(),
                        quality_ids: vec![3, 15],
                        allowed: true,
                    },
                ],
                language: "en".to_owned(),
                min_format_score: 0,
                cutoff_format_score: 10,
                min_upgrade_format_score: 1,
                format_scores: vec![ProfileFormatScoreView {
                    custom_format_id: 1,
                    name: "x265".to_owned(),
                    score: 50,
                }],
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
            path: "/media/movies".to_owned(),
            accessible: true,
            free_space: Some(1_000_000),
            unmapped: vec!["Stray".to_owned()],
        }))
        .unwrap(),
        "TagResource" => serde_json::to_value(map::tag(1, "4k")).unwrap(),
        "LanguageResource" => serde_json::to_value(&map::language_resources()[0]).unwrap(),
        "QueueResourcePagingResource" => serde_json::to_value(page(
            vec![queue_item(&queue(), "2026-11-25")],
            1,
            10,
            1,
            "timeleft",
            SortDirection::Default,
        ))
        .unwrap(),
        "CommandResource" => serde_json::to_value(CommandResource::default()).unwrap(),
        "CustomFormatResource" => serde_json::to_value(map::custom_format(&CustomFormatView {
            id: 1,
            name: "x265".to_owned(),
            include_custom_format_when_renaming: false,
            specifications: json!([{
                "id": 1,
                "name": "x265",
                "implementation": "ReleaseTitleSpecification",
                "implementationName": "Release Title",
                "infoLink": "https://wiki.servarr.com/radarr/settings#custom-formats-2",
                "negate": false,
                "required": true,
                "fields": [{ "name": "value", "value": "x265" }],
                "presets": []
            }]),
        }))
        .unwrap(),
        "CustomFormatSpecificationSchema" => {
            serde_json::to_value(&map::custom_format_schema()[0]).unwrap()
        }
        "QualityDefinitionResource" => {
            serde_json::to_value(QualityDefinitionResource::default()).unwrap()
        }
        "HealthResource" => serde_json::to_value(health(&HealthView {
            id: 1,
            source: Some("RootFolder".to_owned()),
            kind: HealthCheckResult::Warning,
            message: Some("/movies is not accessible".to_owned()),
            wiki_url: None,
        }))
        .unwrap(),
        "DiskSpaceResource" => serde_json::to_value(disk_space(&DiskSpaceView {
            id: 1,
            path: "/movies".to_owned(),
            label: "/movies".to_owned(),
            free_space: 123_456_789,
            total_space: 987_654_321,
        }))
        .unwrap(),
        "MovieResourcePagingResource" => serde_json::to_value(page(
            vec![full_movie()],
            1,
            10,
            1,
            "title",
            SortDirection::Ascending,
        ))
        .unwrap(),
        "HistoryResourcePagingResource" => serde_json::to_value(page(
            vec![history_item(
                &HistoryView {
                    id: 11,
                    movie_id: 7,
                    source_title: Some("The.Matrix.1999.1080p.BluRay.x264-GRP".to_owned()),
                    quality_id: 7,
                    date: "2025-01-01T12:00:00Z".to_owned(),
                    download_id: Some("ABCDEF123".to_owned()),
                    event_type: MovieHistoryEventType::Grabbed,
                    data: Some(
                        map::history_data(&json!({
                            "downloadId": "ABCDEF123",
                            "releaseTitle": "The.Matrix.1999.1080p.BluRay.x264-GRP"
                        }))
                        .unwrap(),
                    ),
                    movie: Some(view()),
                },
                "2026-11-25",
            )],
            1,
            10,
            1,
            "date",
            SortDirection::Descending,
        ))
        .unwrap(),
        "QueueStatusResource" => serde_json::to_value(queue_status(&QueueStatusView {
            total_count: 1,
            count: 1,
            unknown_count: 0,
            errors: false,
            warnings: true,
            unknown_errors: false,
            unknown_warnings: false,
        }))
        .unwrap(),
        "QueueResource" => serde_json::to_value(queue_item(&queue(), "2026-11-25")).unwrap(),
        other => panic!("no sample for schema {other}"),
    };
    value
}

/// `path.key` pairs (arrays as `path[]`) that a recording may omit although
/// we always send the key: Radarr drops null-valued members (docs/14) and
/// the recorded rows predate a few schema additions. A key present in the
/// recording but missing from our output is never allowed.
const RECORDED_OMITS: &[&str] = &[
    "MovieResource.addOptions",
    "MovieResource.collection",
    "MovieResource.digitalRelease",
    "MovieResource.folder",
    "MovieResource.lastSearchTime",
    "MovieResource.movieFile",
    "MovieResource.physicalRelease",
    "MovieResource.physicalReleaseNote",
    "MovieResource.releaseDate",
    "MovieResource.remotePoster",
    "MovieResource.secondaryYear",
    "MovieResource.movieFile.mediaInfo.id",
    "MovieResource.ratings.imdb",
    "MovieResource.ratings.metacritic",
    "MovieResource.ratings.rottenTomatoes",
    "MovieResource.ratings.trakt",
    "QualityProfileResource.formatItems[].id",
    "QualityProfileResource.items[].id",
    "QualityProfileResource.items[].name",
    "QualityDefinitionResource.maxSize",
    "QualityDefinitionResource.preferredSize",
    "CustomFormatResource.specifications[].id",
    "CustomFormatResource.specifications[].presets",
];

/// Paths whose recorded members carry only a subset of our fields: field
/// definitions in schema/recorded specifications carry name/label/type
/// (and, in custom formats, order/helpText/value), not the full `Field`.
const RECORDED_OMITS_ANY: &[&str] = &[
    "CustomFormatSpecificationSchema.fields[]",
    "CustomFormatResource.specifications[].fields[]",
];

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

fn compare_keys(recorded: &Value, ours: &Value, path: &str, problems: &mut Vec<String>) {
    match (recorded, ours) {
        (Value::Object(recorded_map), Value::Object(our_map)) => {
            for key in recorded_map.keys() {
                if !our_map.contains_key(key) {
                    problems.push(format!("{path}.{key}: recorded but missing in ours"));
                }
            }
            for key in our_map.keys() {
                if recorded_map.contains_key(key) {
                    continue;
                }
                let dotted = format!("{path}.{key}");
                if RECORDED_OMITS.contains(&dotted.as_str()) || RECORDED_OMITS_ANY.contains(&path) {
                    continue;
                }
                problems.push(format!("{dotted}: in ours but not recorded"));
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
            let element_path = format!("{path}[]");
            if let (Some(recorded_first), Some(our_first)) =
                (recorded_items.first(), our_items.first())
            {
                compare_keys(recorded_first, our_first, &element_path, problems);
            }
            // Later recorded elements must not carry keys our first element
            // lacks; their own nested shapes are covered by the schema check.
            if let Some(our_first) = our_items.first().and_then(Value::as_object) {
                for (index, item) in recorded_items.iter().enumerate().skip(1) {
                    if let Value::Object(map) = item {
                        for key in map.keys() {
                            if !our_first.contains_key(key) {
                                problems.push(format!(
                                    "{element_path}[{index}].{key}: recorded but missing in ours"
                                ));
                            }
                        }
                    }
                }
            }
        }
        _ => {
            // Specification field values are untyped JSON upstream (a
            // number for one implementation, a string for another).
            let untyped_field_value = path.ends_with(".fields[].value");
            if !untyped_field_value
                && !recorded.is_null()
                && !ours.is_null()
                && kind_of(recorded) != kind_of(ours)
            {
                problems.push(format!(
                    "{path}: recorded {} but ours {}",
                    kind_of(recorded),
                    kind_of(ours)
                ));
            }
        }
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
        // The feed lives outside `/api/v3` upstream too.
        let upstream_path = if let Some(rest) = endpoint.path.strip_prefix("/radarr/feed") {
            format!("/feed{rest}")
        } else {
            let rest = endpoint
                .path
                .strip_prefix("/radarr/api/v3")
                .unwrap_or_else(|| panic!("{} is not under /radarr/api/v3", endpoint.path));
            // `PUT /movie` is Seerr's body-id form of upstream `PUT /movie/{id}`.
            if endpoint.method == "PUT" && rest == "/movie" {
                "/api/v3/movie/{id}".to_owned()
            } else {
                format!("/api/v3{rest}")
            }
        };
        let operation =
            &document["paths"][&upstream_path][endpoint.method.to_ascii_lowercase().as_str()];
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
        // The pinned document lists only `204` for the Radarr feed, but
        // upstream answers `200 text/calendar` (see FEED_ENDPOINTS).
        let is_feed = endpoint.path.starts_with("/radarr/feed/");
        assert!(
            statuses.contains(&endpoint.status.to_string().as_str())
                || (is_feed && endpoint.status == 200 && statuses.contains(&"204")),
            "{} {}: inventory status {} but the pinned document has {statuses:?}",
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
