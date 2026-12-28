use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, Set};
use db::entities::{custom_formats, movie_profiles, movies, root_folders};
use db::entities::{role_permissions, roles, user_roles};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

const HOST: &str = "unseenarr.test";
const ORIGIN: &str = "http://unseenarr.test";
const PASSWORD: &str = "correct horse";

struct App {
    router: Router,
    state: AppState,
    owner: String,
    _dir: TempDir,
}

impl App {
    async fn new() -> Self {
        let (db, dir) = db::testing::temp_db().await;
        let state = AppState::new(db, "test secret", None).await.unwrap();
        let mut app = Self {
            router: router(state.clone()),
            state,
            owner: String::new(),
            _dir: dir,
        };
        let body = json!({ "name": "Owner", "email": "owner@example.com", "password": PASSWORD });
        let (status, cookie, reply) = app
            .send(Method::POST, "/api/v1/setup", None, Some(body))
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
        app.owner = cookie.unwrap();
        app
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        cookie: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Option<String>, Value) {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, HOST)
            .header(header::ORIGIN, ORIGIN);
        if let Some(cookie) = cookie {
            request = request.header(header::COOKIE, cookie);
        }
        let body = match body {
            Some(body) => {
                request = request.header(header::CONTENT_TYPE, "application/json");
                Body::from(body.to_string())
            }
            None => Body::empty(),
        };
        let response = self
            .router
            .clone()
            .oneshot(request.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let cookie = response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|value| value.to_str().unwrap())
            .find(|cookie| cookie.contains("session_token="))
            .map(|cookie| cookie.split(';').next().unwrap().to_owned());
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (
            status,
            cookie,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn owner(&self, method: Method, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        let (status, _, body) = self.send(method, path, Some(&self.owner), body).await;
        (status, body)
    }

    /// A user who holds a new role with `permissions`. Returns the user's
    /// cookie and the role id.
    async fn member(&self, email: &str, permissions: &[&str]) -> (String, String, i32) {
        self.state.policy.admit_next_signup(email);
        let body = json!({ "name": "Member", "email": email, "password": PASSWORD });
        let (status, cookie, reply) = self
            .send(Method::POST, "/api/auth/sign-up/email", None, Some(body))
            .await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        let user_id = reply["user"]["id"].as_str().unwrap().to_owned();
        let role = roles::ActiveModel {
            name: Set(format!("Role of {email}")),
            is_owner: Set(false),
            created_at: Set(db::now()),
            updated_at: Set(db::now()),
            ..Default::default()
        }
        .insert(&self.state.db)
        .await
        .unwrap();
        for permission in permissions {
            role_permissions::ActiveModel {
                role_id: Set(role.id),
                permission: Set((*permission).into()),
            }
            .insert(&self.state.db)
            .await
            .unwrap();
        }
        user_roles::ActiveModel {
            user_id: Set(user_id.clone()),
            role_id: Set(role.id),
            all_libraries: Set(true),
        }
        .insert(&self.state.db)
        .await
        .unwrap();
        (user_id, cookie.unwrap(), role.id)
    }
}

const PATH: &str = "/api/v1/quality-profiles";

fn body(name: &str) -> Value {
    json!({
        "name": name,
        "cutoff": 7,
        "items": [
            { "type": "quality", "qualityId": 4, "allowed": true },
            { "type": "quality", "qualityId": 7, "allowed": true },
            { "type": "quality", "qualityId": 30, "allowed": false },
        ],
    })
}

async fn create(app: &App, name: &str) -> i64 {
    let (status, reply) = app.owner(Method::POST, PATH, Some(body(name))).await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    reply["id"].as_i64().unwrap()
}

#[tokio::test]
async fn a_new_install_lists_the_seeded_profiles() {
    let app = App::new().await;
    let (status, reply) = app.owner(Method::GET, PATH, None).await;
    assert_eq!(status, StatusCode::OK);
    let names: Vec<_> = reply
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "Any",
            "Any",
            "HD - 720p/1080p",
            "HD-1080p",
            "HD-720p",
            "SD",
            "Ultra-HD"
        ]
    );
    // One `Any` per media kind; every other seeded profile is a movie profile.
    let mut any_kinds: Vec<_> = reply
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["name"] == "Any")
        .map(|p| p["mediaKind"].as_str().unwrap())
        .collect();
    any_kinds.sort_unstable();
    assert_eq!(any_kinds, ["movie", "show"]);
    assert_eq!(reply[2]["mediaKind"], "movie");
    let hd = &reply[2];
    assert_eq!(hd["language"], "any");
    assert_eq!(hd["upgradeAllowed"], true);
    assert_eq!(hd["cutoff"], 7);
}

#[tokio::test]
async fn create_get_update_and_delete() {
    let app = App::new().await;
    let id = create(&app, "Mine").await;
    let path = format!("{PATH}/{id}");

    let (status, reply) = app.owner(Method::GET, &path, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(reply["language"], "any");
    assert_eq!(reply["minUpgradeFormatScore"], 1);
    assert_eq!(
        reply["items"][1],
        json!({ "type": "quality", "qualityId": 7, "allowed": true })
    );

    let (status, reply) = app
        .owner(
            Method::PATCH,
            &path,
            Some(json!({ "language": "original", "upgradeAllowed": false, "cutoff": 4 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["language"], "original");
    assert_eq!(reply["cutoff"], 4);
    assert_eq!(reply["items"].as_array().unwrap().len(), 3);

    let (status, _) = app.owner(Method::DELETE, &path, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = app.owner(Method::GET, &path, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_cutoff_that_is_not_an_allowed_quality_is_rejected() {
    let app = App::new().await;
    for cutoff in [30, 12, 9999] {
        let mut profile = body("Bad");
        profile["cutoff"] = json!(cutoff);
        let (status, reply) = app.owner(Method::POST, PATH, Some(profile)).await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{cutoff}: {reply}"
        );
        assert_eq!(reply["errors"][0]["field"], "cutoff");
    }
    // The same rule holds when a patch makes the cutoff invalid.
    let id = create(&app, "Mine").await;
    let (status, _) = app
        .owner(
            Method::PATCH,
            &format!("{PATH}/{id}"),
            Some(json!({ "cutoff": 30 })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn names_languages_and_duplicate_names_are_checked() {
    let app = App::new().await;
    let (status, _) = app.owner(Method::POST, PATH, Some(body("  "))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let mut profile = body("Lang");
    profile["language"] = json!("Klingon");
    let (status, _) = app.owner(Method::POST, PATH, Some(profile)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    let (status, reply) = app.owner(Method::POST, PATH, Some(body("SD"))).await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "name_taken");
}

#[tokio::test]
async fn a_profile_used_by_a_movie_cannot_be_deleted() {
    let app = App::new().await;
    let id = create(&app, "Used").await;
    let root = root_folders::ActiveModel {
        path: Set("/movies".into()),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    let movie = movies::ActiveModel {
        tmdb_id: Set(1),
        title: Set("Movie".into()),
        sort_title: Set("movie".into()),
        year: Set(2020),
        status: Set("released".into()),
        root_folder_id: Set(root.id),
        folder_name: Set("Movie (2020)".into()),
        monitored: Set(true),
        minimum_availability: Set("released".into()),
        added_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    movie_profiles::ActiveModel {
        movie_id: Set(movie.id),
        quality_profile_id: Set(id as i32),
        is_primary: Set(true),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();

    let (status, reply) = app
        .owner(Method::DELETE, &format!("{PATH}/{id}"), None)
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "profile_in_use");
}

#[tokio::test]
async fn read_and_manage_are_separate_permissions() {
    let app = App::new().await;
    let (_, reader, _) = app.member("read@example.com", &["profiles:read"]).await;
    let (_, nobody, _) = app.member("none@example.com", &[]).await;

    let (status, _, _) = app.send(Method::GET, PATH, Some(&reader), None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = app
        .send(Method::POST, PATH, Some(&reader), Some(body("X")))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, _) = app
        .send(Method::DELETE, &format!("{PATH}/1"), Some(&reader), None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, _) = app.send(Method::GET, PATH, Some(&nobody), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn custom_format_scores_and_thresholds_round_trip_and_validate() {
    let app = App::new().await;
    let now = db::now();
    let hdr = custom_formats::ActiveModel {
        name: Set("HDR".into()),
        include_when_renaming: Set(false),
        specifications: Set(json!([])),
        trash_id: Set(None),
        trash_synced: Set(false),
        created_at: Set(now.clone()),
        updated_at: Set(now.clone()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    let x265 = custom_formats::ActiveModel {
        name: Set("x265".into()),
        include_when_renaming: Set(false),
        specifications: Set(json!([])),
        trash_id: Set(None),
        trash_synced: Set(false),
        created_at: Set(now.clone()),
        updated_at: Set(now),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();

    // Create with thresholds and custom format scores.
    let mut payload = body("Scored");
    payload["minFormatScore"] = json!(50);
    payload["cutoffFormatScore"] = json!(500);
    payload["minUpgradeFormatScore"] = json!(25);
    payload["formatScores"] = json!([
        { "customFormatId": hdr.id, "score": 300 },
        { "customFormatId": x265.id, "score": -100 }
    ]);
    let (status, created) = app.owner(Method::POST, PATH, Some(payload)).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["minFormatScore"], 50);
    assert_eq!(created["cutoffFormatScore"], 500);
    assert_eq!(created["minUpgradeFormatScore"], 25);
    assert_eq!(
        created["formatScores"],
        json!([
            { "customFormatId": hdr.id, "name": "HDR", "score": 300 },
            { "customFormatId": x265.id, "name": "x265", "score": -100 }
        ])
    );

    let id = created["id"].as_i64().unwrap();
    let path = format!("{PATH}/{id}");

    // Patching another field keeps existing format scores intact.
    let (status, patched) = app
        .owner(Method::PATCH, &path, Some(json!({ "minFormatScore": 100 })))
        .await;
    assert_eq!(status, StatusCode::OK, "{patched}");
    assert_eq!(patched["minFormatScore"], 100);
    assert_eq!(patched["formatScores"][0]["score"], 300);
    assert_eq!(patched["formatScores"][1]["score"], -100);

    // Patching formatScores replaces them; setting to 0 resets to default 0.
    let (status, patched) = app
        .owner(
            Method::PATCH,
            &path,
            Some(json!({ "formatScores": [{ "customFormatId": hdr.id, "score": 150 }] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{patched}");
    assert_eq!(
        patched["formatScores"],
        json!([
            { "customFormatId": hdr.id, "name": "HDR", "score": 150 },
            { "customFormatId": x265.id, "name": "x265", "score": 0 }
        ])
    );

    // Unknown custom format id and duplicate ids are rejected with 422.
    let (status, reply) = app
        .owner(
            Method::PATCH,
            &path,
            Some(json!({ "formatScores": [{ "customFormatId": 99999, "score": 10 }] })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["errors"][0]["field"], "formatScores");

    let (status, reply) = app
        .owner(
            Method::PATCH,
            &path,
            Some(json!({
                "formatScores": [
                    { "customFormatId": hdr.id, "score": 10 },
                    { "customFormatId": hdr.id, "score": 20 }
                ]
            })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["errors"][0]["field"], "formatScores");
}

#[tokio::test]
async fn a_show_profile_may_share_a_movie_profile_name_but_not_movie_only_qualities() {
    let app = App::new().await;
    let show_body = json!({
        "name": "HD-1080p",
        "mediaKind": "show",
        "cutoff": 7,
        "items": [
            { "type": "quality", "qualityId": 7, "allowed": true },
        ],
    });
    let (status, reply) = app.owner(Method::POST, PATH, Some(show_body.clone())).await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    assert_eq!(reply["mediaKind"], "show");

    // The name is taken within the show kind.
    let (status, reply) = app.owner(Method::POST, PATH, Some(show_body)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");

    // CAM (25) is a movie-only quality.
    let (status, reply) = app
        .owner(
            Method::POST,
            PATH,
            Some(json!({
                "name": "Bad TV",
                "mediaKind": "show",
                "cutoff": 25,
                "items": [
                    { "type": "quality", "qualityId": 25, "allowed": true },
                ],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["errors"][0]["field"], "items");

    let mut bad_kind = body("Bad Kind");
    bad_kind["mediaKind"] = json!("book");
    let (status, reply) = app.owner(Method::POST, PATH, Some(bad_kind)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["errors"][0]["field"], "mediaKind");
}

#[tokio::test]
async fn protocol_preference_round_trips_and_clears_to_inherit() {
    let app = App::new().await;

    // A seeded profile inherits the global setting.
    let (status, reply) = app.owner(Method::GET, PATH, None).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let seeded = reply
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "HD-1080p")
        .unwrap();
    assert!(seeded["protocolPreference"].is_null(), "{seeded}");

    // Create with a preference, then patch it away and back.
    let mut profile = body("Mine");
    profile["protocolPreference"] = json!("only_usenet");
    let (status, created) = app.owner(Method::POST, PATH, Some(profile)).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["protocolPreference"], "only_usenet");
    let id = created["id"].as_i64().unwrap();
    let path = format!("{PATH}/{id}");

    // A patch without the field keeps it.
    let (status, reply) = app
        .owner(Method::PATCH, &path, Some(json!({ "language": "any" })))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["protocolPreference"], "only_usenet");

    // Null clears it back to inheriting.
    let (status, reply) = app
        .owner(
            Method::PATCH,
            &path,
            Some(json!({ "protocolPreference": null })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert!(reply["protocolPreference"].is_null(), "{reply}");

    // A string sets it again.
    let (status, reply) = app
        .owner(
            Method::PATCH,
            &path,
            Some(json!({ "protocolPreference": "prefer_torrent" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["protocolPreference"], "prefer_torrent");
}

#[tokio::test]
async fn an_unknown_protocol_preference_is_rejected_on_create_and_patch() {
    let app = App::new().await;
    let mut profile = body("Bad");
    profile["protocolPreference"] = json!("usenet_first");
    let (status, reply) = app.owner(Method::POST, PATH, Some(profile)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["errors"][0]["field"], "protocolPreference");

    let id = create(&app, "Mine").await;
    let (status, reply) = app
        .owner(
            Method::PATCH,
            &format!("{PATH}/{id}"),
            Some(json!({ "protocolPreference": "usenet_first" })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["errors"][0]["field"], "protocolPreference");
}

#[tokio::test]
async fn scoring_settings_default_validate_and_round_trip() {
    let app = App::new().await;
    let (status, reply) = app
        .owner(Method::GET, "/api/v1/settings/scoring", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["protocolPreference"], "none");
    assert_eq!(reply["retentionDays"], 0);
    assert_eq!(reply["overridden"], json!([]));

    for (body, field) in [
        (
            json!({ "protocolPreference": "usenet_first" }),
            "protocolPreference",
        ),
        (json!({ "retentionDays": 3651 }), "retentionDays"),
        (json!({ "retentionDays": -1 }), "retentionDays"),
    ] {
        let (status, reply) = app
            .owner(Method::PUT, "/api/v1/settings/scoring", Some(body))
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
        assert_eq!(reply["errors"][0]["field"], field);
    }

    let (status, reply) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/scoring",
            Some(json!({ "protocolPreference": "prefer_usenet", "retentionDays": 90 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["protocolPreference"], "prefer_usenet");
    assert_eq!(reply["retentionDays"], 90);

    // A partial change keeps the other field.
    let (status, reply) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/scoring",
            Some(json!({ "retentionDays": 0 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["protocolPreference"], "prefer_usenet");
    assert_eq!(reply["retentionDays"], 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_patches_keep_both_changes() {
    let app = App::new().await;
    let id = create(&app, "Concurrent").await;
    let path = format!("{PATH}/{id}");
    let hold = db::begin_immediate(&app.state.db).await.unwrap();
    let release = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        hold.rollback().await.unwrap();
    });
    let ((first, _, first_reply), (second, _, second_reply)) = tokio::join!(
        app.send(
            Method::PATCH,
            &path,
            Some(&app.owner),
            Some(json!({ "minFormatScore": 10 })),
        ),
        app.send(
            Method::PATCH,
            &path,
            Some(&app.owner),
            Some(json!({ "cutoffFormatScore": 20 })),
        ),
    );
    release.await.unwrap();
    assert_eq!(first, StatusCode::OK, "{first_reply}");
    assert_eq!(second, StatusCode::OK, "{second_reply}");
    let stored = db::profiles::find(&app.state.db, id as i32)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.min_format_score, 10);
    assert_eq!(stored.cutoff_format_score, 20);
}

#[tokio::test]
async fn quality_sizes_round_trip_validate_and_clear_to_shared() {
    let app = App::new().await;
    let (_, seeded) = app.owner(Method::GET, PATH, None).await;
    assert_eq!(seeded[0]["qualitySizes"], json!([]));

    let mut payload = body("Sized");
    payload["qualitySizes"] = json!([
        { "qualityId": 7, "minSize": 5.0, "preferredSize": 20.0, "maxSize": 50.0 },
        { "qualityId": 3, "minSize": 2.0, "preferredSize": null, "maxSize": 10.0 }
    ]);
    let (status, created) = app.owner(Method::POST, PATH, Some(payload)).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(
        created["qualitySizes"],
        json!([
            { "qualityId": 3, "minSize": 2.0, "preferredSize": null, "maxSize": 10.0 },
            { "qualityId": 7, "minSize": 5.0, "preferredSize": 20.0, "maxSize": 50.0 }
        ])
    );
    let id = created["id"].as_i64().unwrap();
    let path = format!("{PATH}/{id}");

    // An absent field keeps the stored sizes; an empty list or null clears
    // them back to the shared sizes.
    let (status, kept) = app
        .owner(Method::PATCH, &path, Some(json!({ "language": "any" })))
        .await;
    assert_eq!(status, StatusCode::OK, "{kept}");
    assert_eq!(kept["qualitySizes"].as_array().unwrap().len(), 2);
    let (status, emptied) = app
        .owner(Method::PATCH, &path, Some(json!({ "qualitySizes": [] })))
        .await;
    assert_eq!(status, StatusCode::OK, "{emptied}");
    assert_eq!(emptied["qualitySizes"], json!([]));
    let (status, restored) = app
        .owner(
            Method::PATCH,
            &path,
            Some(json!({ "qualitySizes": [
                { "qualityId": 7, "minSize": 5.0, "preferredSize": 20.0, "maxSize": 50.0 }
            ] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{restored}");
    assert_eq!(restored["qualitySizes"].as_array().unwrap().len(), 1);
    let (status, cleared) = app
        .owner(Method::PATCH, &path, Some(json!({ "qualitySizes": null })))
        .await;
    assert_eq!(status, StatusCode::OK, "{cleared}");
    assert_eq!(cleared["qualitySizes"], json!([]));

    // Invalid quality sizes are refused and leave the profile without sizes.
    for sizes in [
        json!([{ "qualityId": 999, "minSize": 1.0 }]),
        json!([
            { "qualityId": 7, "minSize": 1.0 },
            { "qualityId": 7, "minSize": 2.0 }
        ]),
        json!([{ "qualityId": 7, "minSize": -1.0 }]),
        json!([{ "qualityId": 7, "minSize": 10.0, "maxSize": 5.0 }]),
        json!([{ "qualityId": 7, "minSize": 10.0, "preferredSize": 5.0 }]),
        json!([{ "qualityId": 7, "minSize": 1.0, "preferredSize": 20.0, "maxSize": 10.0 }]),
        json!([{ "qualityId": 7, "minSize": 0.0, "maxSize": 0.0 }]),
    ] {
        let (status, reply) = app
            .owner(Method::PATCH, &path, Some(json!({ "qualitySizes": sizes })))
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
        assert_eq!(reply["errors"][0]["field"], "qualitySizes", "{reply}");
    }
    let (_, stored) = app.owner(Method::GET, &path, None).await;
    assert_eq!(stored["qualitySizes"], json!([]));

    // A show profile may not set sizes for a movie-only quality even when its
    // items are valid TV qualities.
    let (status, reply) = app
        .owner(
            Method::POST,
            PATH,
            Some(json!({
                "name": "Bad TV sizes",
                "mediaKind": "show",
                "cutoff": 7,
                "items": [{ "type": "quality", "qualityId": 7, "allowed": true }],
                "qualitySizes": [{ "qualityId": 25, "minSize": 1.0 }]
            })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["errors"][0]["field"], "qualitySizes");
}

#[tokio::test]
async fn quality_sizes_changes_are_audited() {
    let app = App::new().await;
    let mut profile = body("Audited sizes");
    profile["qualitySizes"] = json!([
        { "qualityId": 7, "minSize": 5.0, "preferredSize": 20.0, "maxSize": 50.0 }
    ]);
    let (status, created) = app.owner(Method::POST, PATH, Some(profile)).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let id = created["id"].as_i64().unwrap();
    let path = format!("{PATH}/{id}");
    let (status, cleared) = app
        .owner(Method::PATCH, &path, Some(json!({ "qualitySizes": [] })))
        .await;
    assert_eq!(status, StatusCode::OK, "{cleared}");

    let (status, log) = app
        .owner(
            Method::GET,
            "/api/v1/audit-log?action=quality_profile.updated",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{log}");
    let row = &log["items"][0];
    assert_eq!(row["targetKind"], "quality_profile");
    assert_eq!(row["targetId"], id.to_string());
    assert_eq!(
        row["data"]["qualitySizes"],
        json!({
            "old": [{ "qualityId": 7, "minSize": 5.0, "preferredSize": 20.0, "maxSize": 50.0 }],
            "new": []
        })
    );
}
