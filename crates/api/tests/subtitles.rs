use api::{AppState, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, EntityTrait, Set};
use db::downloads::NewDownload;
use db::entities::{
    episode_file_episodes, episode_files, episodes, role_permissions, roles, root_folders, seasons,
    shows, user_roles,
};
use serde_json::{Value, json};
use std::fs;
use std::time::Duration;
use tempfile::TempDir;
use tower::ServiceExt;
use wiremock::matchers::{body_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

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
    /// `tmdb` is the mock server that stands in for TMDB.
    async fn new(tmdb: &MockServer) -> Self {
        let (db, dir) = db::testing::temp_db().await;
        let mut state = AppState::new(db, "test secret", None).await.unwrap();
        state.tmdb_base_url = tmdb.uri();
        // The same mock server stands in for OpenSubtitles in these tests, so
        // the router (which holds this state clone) reaches it too.
        state.opensubtitles_base_url = tmdb.uri();
        state.subtitles_min_delay = Duration::ZERO;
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

const MOVIE: &str = include_str!("../../../fixtures/tmdb/movie_603.json");

const KEY: &str = "fixture-key-0123456789abcdef";

struct Library {
    app: App,
    root: i64,
    hd: i64,
    _dir: TempDir,
    movie_dir: std::path::PathBuf,
}

/// An app with a TMDB key, one root folder, and the folder `The Matrix
/// (1999)` with the given files (name and content).
async fn library(server: &MockServer, files: &[&str]) -> Library {
    Mock::given(method("GET"))
        .and(path("/3/movie/603"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(MOVIE.as_bytes().to_vec(), "application/json"),
        )
        .mount(server)
        .await;
    let app = App::new(server).await;
    db::settings::set_secret(
        &app.state.db,
        &app.state.secrets,
        "tmdb.api_key",
        &db::secret::Secret::new(KEY),
    )
    .await
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let movie_dir = dir.path().join("The Matrix (1999)");
    for file in files {
        let path = movie_dir.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "x").unwrap();
    }
    let (status, root) = app
        .owner(
            Method::POST,
            "/api/v1/root-folders",
            Some(json!({ "path": dir.path().to_str().unwrap() })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{root}");
    let (_, profiles) = app
        .owner(Method::GET, "/api/v1/quality-profiles", None)
        .await;
    let hd = profiles
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "HD-1080p")
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    Library {
        root: root["id"].as_i64().unwrap(),
        hd,
        app,
        _dir: dir,
        movie_dir,
    }
}

async fn adopt(lib: &Library) -> i64 {
    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/library/adopt",
            Some(json!({
                "rootFolderId": lib.root,
                "qualityProfileIds": [lib.hd],
                "movies": [{ "folderName": "The Matrix (1999)", "tmdbId": 603 }],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    reply["adopted"][0]["movieId"].as_i64().unwrap()
}

/// `language/kind/path` of each listed subtitle.
fn listed(reply: &Value) -> Vec<String> {
    reply["subtitles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            format!(
                "{}/{}/{}",
                s["language"].as_str().unwrap(),
                s["kind"].as_str().unwrap(),
                s["relativePath"].as_str().unwrap()
            )
        })
        .collect()
}

const VIDEO: &str = "The Matrix (1999) Bluray-1080p.mkv";

#[tokio::test]
async fn existing_srt_files_next_to_a_movie_are_listed_with_their_language() {
    let server = MockServer::start().await;
    let lib = library(
        &server,
        &[
            VIDEO,
            "The Matrix (1999) Bluray-1080p.en.srt",
            "The Matrix (1999) Bluray-1080p.fr.forced.srt",
            "The Matrix (1999) Bluray-1080p.eng.sdh.srt",
            "The Matrix (1999) Bluray-1080p.pt-BR.srt",
            "The Matrix (1999) Bluray-1080p.srt",
            // Not subtitles of this video.
            "Other.en.srt",
            "The Matrix (1999) Bluray-1080p.nfo",
            "Subs/The Matrix (1999) Bluray-1080p.de.srt",
        ],
    )
    .await;
    let id = adopt(&lib).await;

    let (status, reply) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/movies/{id}/subtitles"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["languageProfileId"], Value::Null);
    let base = "The Matrix (1999) Bluray-1080p";
    assert_eq!(
        listed(&reply),
        [
            format!("en/hi/{base}.eng.sdh.srt"),
            format!("en/normal/{base}.en.srt"),
            format!("fr/forced/{base}.fr.forced.srt"),
            format!("pt-BR/normal/{base}.pt-BR.srt"),
            format!("und/normal/{base}.srt"),
        ]
    );
    // Found next to the video, so no provider.
    assert_eq!(reply["subtitles"][0]["provider"], Value::Null);
}

#[tokio::test]
async fn a_scan_forgets_deleted_files_and_adds_new_ones_without_touching_the_disk() {
    let server = MockServer::start().await;
    let lib = library(
        &server,
        &[
            VIDEO,
            "The Matrix (1999) Bluray-1080p.en.srt",
            "The Matrix (1999) Bluray-1080p.fr.srt",
        ],
    )
    .await;
    let id = adopt(&lib).await;
    fs::remove_file(lib.movie_dir.join("The Matrix (1999) Bluray-1080p.fr.srt")).unwrap();
    fs::write(
        lib.movie_dir.join("The Matrix (1999) Bluray-1080p.es.ass"),
        "x",
    )
    .unwrap();

    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            &format!("/api/v1/movies/{id}/subtitles/scan"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(
        listed(&reply),
        [
            "en/normal/The Matrix (1999) Bluray-1080p.en.srt",
            "es/normal/The Matrix (1999) Bluray-1080p.es.ass",
        ]
    );
    let mut on_disk: Vec<_> = fs::read_dir(&lib.movie_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    on_disk.sort();
    assert_eq!(on_disk.len(), 3);

    let (status, _) = lib
        .app
        .owner(Method::POST, "/api/v1/movies/999/subtitles/scan", None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

fn profile(name: &str) -> Value {
    json!({
        "name": name,
        "items": [
            { "language": "en", "kind": "normal" },
            { "language": "fr", "kind": "forced" },
        ],
        "cutoff": 0,
    })
}

#[tokio::test]
async fn language_profiles_are_created_changed_and_deleted() {
    let server = MockServer::start().await;
    let lib = library(&server, &[VIDEO]).await;
    let app = &lib.app;
    let (status, created) = app
        .owner(
            Method::POST,
            "/api/v1/language-profiles",
            Some(profile("English")),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["items"][1]["kind"], "forced");
    assert_eq!(created["cutoff"], 0);
    let pid = created["id"].as_i64().unwrap();

    let (status, again) = app
        .owner(
            Method::POST,
            "/api/v1/language-profiles",
            Some(profile("English")),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{again}");
    assert_eq!(again["code"], "name_taken");

    for (field, mut bad) in [
        ("name", profile(" ")),
        ("items", json!({ "name": "x", "items": [] })),
        (
            "items",
            json!({ "name": "x", "items": [{ "language": "english", "kind": "normal" }] }),
        ),
        (
            "items",
            json!({ "name": "x", "items": [
                { "language": "en", "kind": "hi" }, { "language": "en", "kind": "hi" }] }),
        ),
        (
            "cutoff",
            json!({ "name": "x", "items": [{ "language": "en", "kind": "normal" }], "cutoff": 1 }),
        ),
        (
            "cutoff",
            json!({ "name": "x", "items": [{ "language": "en", "kind": "normal" }], "cutoff": -1 }),
        ),
    ] {
        let (status, reply) = app
            .owner(Method::POST, "/api/v1/language-profiles", Some(bad.take()))
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{field}: {reply}");
        assert_eq!(reply["errors"][0]["field"], field, "{reply}");
    }
    // An unknown kind never reaches the rules.
    let (status, _) = app
        .owner(
            Method::POST,
            "/api/v1/language-profiles",
            Some(json!({ "name": "x", "items": [{ "language": "en", "kind": "sdh" }] })),
        )
        .await;
    assert!(status.is_client_error());

    // Replace: the cutoff goes away.
    let mut changed = profile("English and French");
    changed["cutoff"] = Value::Null;
    let (status, updated) = app
        .owner(
            Method::PUT,
            &format!("/api/v1/language-profiles/{pid}"),
            Some(changed),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["name"], "English and French");
    assert_eq!(updated["cutoff"], Value::Null);
    let (status, _) = app
        .owner(
            Method::PUT,
            "/api/v1/language-profiles/999",
            Some(profile("Z")),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (_, list) = app
        .owner(Method::GET, "/api/v1/language-profiles", None)
        .await;
    assert_eq!(list.as_array().unwrap().len(), 1);

    // A profile that a movie uses cannot be deleted.
    let id = adopt(&lib).await;
    let (status, reply) = app
        .owner(
            Method::PUT,
            &format!("/api/v1/movies/{id}/language-profile"),
            Some(json!({ "languageProfileId": pid })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["languageProfileId"], pid);
    let (status, reply) = app
        .owner(
            Method::DELETE,
            &format!("/api/v1/language-profiles/{pid}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "profile_in_use");

    let (status, reply) = app
        .owner(
            Method::PUT,
            &format!("/api/v1/movies/{id}/language-profile"),
            Some(json!({ "languageProfileId": 999 })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    let (status, _) = app
        .owner(
            Method::PUT,
            "/api/v1/movies/999/language-profile",
            Some(json!({ "languageProfileId": null })),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (_, reply) = app
        .owner(
            Method::PUT,
            &format!("/api/v1/movies/{id}/language-profile"),
            Some(json!({ "languageProfileId": null })),
        )
        .await;
    assert_eq!(reply["languageProfileId"], Value::Null);
    let (status, _) = app
        .owner(
            Method::DELETE,
            &format!("/api/v1/language-profiles/{pid}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = app
        .owner(
            Method::DELETE,
            &format!("/api/v1/language-profiles/{pid}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_default_profile_setting_must_name_a_profile() {
    let server = MockServer::start().await;
    let lib = library(&server, &[VIDEO]).await;
    let app = &lib.app;
    let (status, reply) = app
        .owner(Method::GET, "/api/v1/settings/subtitles", None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(reply["defaultProfileId"], Value::Null);

    let (status, reply) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/subtitles",
            Some(json!({ "defaultProfileId": 7 })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");

    let (_, created) = app
        .owner(
            Method::POST,
            "/api/v1/language-profiles",
            Some(profile("English")),
        )
        .await;
    let pid = created["id"].as_i64().unwrap();
    let (status, reply) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/subtitles",
            Some(json!({ "defaultProfileId": pid })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let (_, reply) = app
        .owner(Method::GET, "/api/v1/settings/subtitles", None)
        .await;
    assert_eq!(reply["defaultProfileId"], pid);

    let (status, reply) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/subtitles",
            Some(json!({ "minimumScore": 70 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["defaultProfileId"], pid);

    let (status, reply) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/subtitles",
            Some(json!({ "defaultProfileId": null })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["defaultProfileId"], Value::Null);

    let (status, reply) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/subtitles",
            Some(json!({ "defaultProfileId": pid })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");

    // Deleting the default profile clears the default.
    app.owner(
        Method::DELETE,
        &format!("/api/v1/language-profiles/{pid}"),
        None,
    )
    .await;
    let (_, reply) = app
        .owner(Method::GET, "/api/v1/settings/subtitles", None)
        .await;
    assert_eq!(reply["defaultProfileId"], Value::Null);
}

#[tokio::test]
async fn environment_overrides_win_and_refuse_changes_to_subtitle_settings() {
    let server = MockServer::start().await;
    let mut app = App::new(&server).await;
    let (_, first) = app
        .owner(
            Method::POST,
            "/api/v1/language-profiles",
            Some(profile("English")),
        )
        .await;
    let stored_id = first["id"].as_i64().unwrap();
    let (_, second) = app
        .owner(
            Method::POST,
            "/api/v1/language-profiles",
            Some(profile("French")),
        )
        .await;
    let env_id = second["id"].as_i64().unwrap();

    // The stored values the environment will win over.
    let (status, reply) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/subtitles",
            Some(json!({ "defaultProfileId": stored_id, "minimumScore": 70 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["overridden"], json!([]));

    app.state.settings_overrides = db::settings::Overrides::from_vars([
        (
            "UNSEENARR_SETTING_SUBTITLES_DEFAULT_PROFILE_ID".to_owned(),
            env_id.to_string(),
        ),
        (
            "UNSEENARR_SETTING_SUBTITLES_MINIMUM_SCORE".to_owned(),
            "80".to_owned(),
        ),
        (
            "UNSEENARR_SETTING_SUBTITLES_EXCLUDE_MACHINE_TRANSLATED".to_owned(),
            "false".to_owned(),
        ),
        (
            "UNSEENARR_SETTING_SUBTITLES_OPENSUBTITLES_API_KEY".to_owned(),
            "env-key".to_owned(),
        ),
        (
            "UNSEENARR_SETTING_SUBTITLES_OPENSUBTITLES_USERNAME".to_owned(),
            "env-user".to_owned(),
        ),
        (
            "UNSEENARR_SETTING_SUBTITLES_OPENSUBTITLES_PASSWORD".to_owned(),
            "env-pass".to_owned(),
        ),
    ]);
    app.router = router(app.state.clone());

    let (status, reply) = app
        .owner(Method::GET, "/api/v1/settings/subtitles", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["defaultProfileId"], env_id);
    assert_eq!(reply["minimumScore"], 80);
    assert_eq!(reply["excludeMachineTranslated"], false);
    assert_eq!(reply["hasApiKey"], true);
    assert_eq!(reply["apiKeyMustBeReentered"], false);
    assert_eq!(reply["hasCredentials"], true);
    assert_eq!(
        reply["overridden"],
        json!([
            "defaultProfileId",
            "minimumScore",
            "excludeMachineTranslated",
            "apiKey",
            "username",
            "password"
        ])
    );
    assert!(!reply.to_string().contains("env-key"));
    assert!(!reply.to_string().contains("env-user"));
    assert!(!reply.to_string().contains("env-pass"));

    let (_, log_before) = app
        .owner(
            Method::GET,
            "/api/v1/audit-log?action=setting.updated",
            None,
        )
        .await;
    for (body, var) in [
        (
            json!({ "defaultProfileId": stored_id }),
            "UNSEENARR_SETTING_SUBTITLES_DEFAULT_PROFILE_ID",
        ),
        (
            json!({ "defaultProfileId": null }),
            "UNSEENARR_SETTING_SUBTITLES_DEFAULT_PROFILE_ID",
        ),
        (
            json!({ "minimumScore": 10 }),
            "UNSEENARR_SETTING_SUBTITLES_MINIMUM_SCORE",
        ),
        (
            json!({ "excludeMachineTranslated": true }),
            "UNSEENARR_SETTING_SUBTITLES_EXCLUDE_MACHINE_TRANSLATED",
        ),
        (
            json!({ "apiKey": "other-key" }),
            "UNSEENARR_SETTING_SUBTITLES_OPENSUBTITLES_API_KEY",
        ),
        (
            json!({ "apiKey": "" }),
            "UNSEENARR_SETTING_SUBTITLES_OPENSUBTITLES_API_KEY",
        ),
        (
            json!({ "username": "other" }),
            "UNSEENARR_SETTING_SUBTITLES_OPENSUBTITLES_USERNAME",
        ),
        (
            json!({ "password": "other" }),
            "UNSEENARR_SETTING_SUBTITLES_OPENSUBTITLES_PASSWORD",
        ),
        // A mixed patch is refused whole, naming the first overridden field.
        (
            json!({ "minimumScore": 10, "apiKey": "other-key" }),
            "UNSEENARR_SETTING_SUBTITLES_MINIMUM_SCORE",
        ),
    ] {
        let (status, reply) = app
            .owner(Method::PUT, "/api/v1/settings/subtitles", Some(body))
            .await;
        assert_eq!(status, StatusCode::CONFLICT, "{reply}");
        assert_eq!(reply["code"], "setting_overridden");
        assert!(reply["detail"].as_str().unwrap().contains(var), "{reply}");
    }
    let (_, log) = app
        .owner(
            Method::GET,
            "/api/v1/audit-log?action=setting.updated",
            None,
        )
        .await;
    assert_eq!(log["total"], log_before["total"]);

    // Without the overrides the stored values show, unchanged: the refused
    // changes wrote nothing, and the environment secrets were never stored.
    app.state.settings_overrides = db::settings::Overrides::default();
    app.router = router(app.state.clone());
    let (status, reply) = app
        .owner(Method::GET, "/api/v1/settings/subtitles", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["defaultProfileId"], stored_id);
    assert_eq!(reply["minimumScore"], 70);
    assert_eq!(reply["excludeMachineTranslated"], true);
    assert_eq!(reply["hasApiKey"], false);
    assert_eq!(reply["hasCredentials"], false);
    assert_eq!(reply["overridden"], json!([]));
}

#[tokio::test]
async fn an_overridden_minimum_score_leaves_the_other_subtitle_settings_writable() {
    let server = MockServer::start().await;
    let mut app = App::new(&server).await;
    app.state.settings_overrides = db::settings::Overrides::from_vars([(
        "UNSEENARR_SETTING_SUBTITLES_MINIMUM_SCORE".to_owned(),
        "80".to_owned(),
    )]);
    app.router = router(app.state.clone());

    let (status, reply) = app
        .owner(Method::GET, "/api/v1/settings/subtitles", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["minimumScore"], 80);
    assert_eq!(reply["overridden"], json!(["minimumScore"]));

    let (status, reply) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/subtitles",
            Some(json!({
                "excludeMachineTranslated": false,
                "apiKey": "key-123",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["minimumScore"], 80);
    assert_eq!(reply["excludeMachineTranslated"], false);
    assert_eq!(reply["hasApiKey"], true);
    assert_eq!(reply["overridden"], json!(["minimumScore"]));

    let (status, reply) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/subtitles",
            Some(json!({ "minimumScore": 10 })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "setting_overridden");
    assert!(
        reply["detail"]
            .as_str()
            .unwrap()
            .contains("UNSEENARR_SETTING_SUBTITLES_MINIMUM_SCORE")
    );

    // The refused change stored nothing: the default shows again.
    app.state.settings_overrides = db::settings::Overrides::default();
    app.router = router(app.state.clone());
    let (status, reply) = app
        .owner(Method::GET, "/api/v1/settings/subtitles", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["minimumScore"], 60);
}

#[tokio::test]
async fn an_overridden_default_profile_that_is_gone_or_invalid_reads_as_none() {
    let server = MockServer::start().await;
    let mut app = App::new(&server).await;
    for value in ["999", "not-a-number"] {
        app.state.settings_overrides = db::settings::Overrides::from_vars([(
            "UNSEENARR_SETTING_SUBTITLES_DEFAULT_PROFILE_ID".to_owned(),
            value.to_owned(),
        )]);
        app.router = router(app.state.clone());
        let (status, reply) = app
            .owner(Method::GET, "/api/v1/settings/subtitles", None)
            .await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        assert_eq!(reply["defaultProfileId"], Value::Null);
        assert_eq!(reply["overridden"], json!(["defaultProfileId"]));

        let (status, reply) = app
            .owner(
                Method::PUT,
                "/api/v1/settings/subtitles",
                Some(json!({ "defaultProfileId": null })),
            )
            .await;
        assert_eq!(status, StatusCode::CONFLICT, "{reply}");
        assert_eq!(reply["code"], "setting_overridden");
    }
}

#[tokio::test]
async fn an_invalid_subtitle_change_writes_nothing() {
    let server = MockServer::start().await;
    let app = App::new(&server).await;
    let (_, created) = app
        .owner(
            Method::POST,
            "/api/v1/language-profiles",
            Some(profile("English")),
        )
        .await;
    let pid = created["id"].as_i64().unwrap();

    // The score is invalid: the profile in the same patch is not written.
    let (status, reply) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/subtitles",
            Some(json!({ "defaultProfileId": pid, "minimumScore": 101 })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    let (status, reply) = app
        .owner(Method::GET, "/api/v1/settings/subtitles", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["defaultProfileId"], Value::Null);
    assert_eq!(reply["minimumScore"], 60);

    let (status, reply) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/subtitles",
            Some(json!({ "defaultProfileId": pid })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");

    // Clearing the profile with an invalid score keeps the profile.
    let (status, reply) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/subtitles",
            Some(json!({ "defaultProfileId": null, "minimumScore": -1 })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    let (status, reply) = app
        .owner(Method::GET, "/api/v1/settings/subtitles", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["defaultProfileId"], pid);
}

#[tokio::test]
async fn changed_subtitle_secrets_are_audited_without_their_values() {
    let server = MockServer::start().await;
    let app = App::new(&server).await;
    let old_key = "old-subtitle-key-0123456789";
    let new_key = "new-subtitle-key-0123456789";
    let old_user = "old-subtitle-user";
    let new_user = "new-subtitle-user";
    let old_pass = "old-subtitle-pass-0123456789";
    let new_pass = "new-subtitle-pass-0123456789";
    let (status, reply) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/subtitles",
            Some(json!({
                "apiKey": old_key,
                "username": old_user,
                "password": old_pass,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let (status, reply) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/subtitles",
            Some(json!({
                "apiKey": new_key,
                "username": new_user,
                "password": new_pass,
                "minimumScore": 75,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    for secret in [old_key, new_key, old_user, new_user, old_pass, new_pass] {
        assert!(
            !reply.to_string().contains(secret),
            "the reply holds a secret"
        );
    }

    let (status, audit) = app
        .owner(
            Method::GET,
            "/api/v1/audit-log?action=setting.updated&targetKind=setting",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{audit}");
    let latest = audit["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["targetId"] == "subtitles")
        .unwrap();
    assert_eq!(latest["data"]["apiKey"], "changed", "{latest}");
    assert_eq!(latest["data"]["username"], "changed", "{latest}");
    assert_eq!(latest["data"]["password"], "changed", "{latest}");
    assert_eq!(latest["data"]["minimumScore"]["old"], 60, "{latest}");
    assert_eq!(latest["data"]["minimumScore"]["new"], 75, "{latest}");
    let text = audit.to_string();
    for secret in [old_key, new_key, old_user, new_user, old_pass, new_pass] {
        assert!(!text.contains(secret), "the audit log holds a secret");
    }
}

#[tokio::test]
async fn subtitle_secrets_are_marked_changed_only_when_the_stored_value_changes() {
    let server = MockServer::start().await;
    let app = App::new(&server).await;
    let key = "subtitle-key-0123456789";
    let user = "subtitle-user";
    let pass = "subtitle-pass-0123456789";

    let (status, _) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/subtitles",
            Some(json!({ "apiKey": "", "username": "", "password": "" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "clearing unset secrets failed");

    let (status, _) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/subtitles",
            Some(json!({ "apiKey": key, "username": user, "password": pass })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "setting secrets failed");

    let (status, _) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/subtitles",
            Some(json!({ "apiKey": key, "username": user, "password": pass })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "re-sending the secrets failed");

    let (status, cleared) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/subtitles",
            Some(json!({ "apiKey": "", "username": "", "password": "" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "clearing set secrets failed");
    assert_eq!(cleared["hasApiKey"], false, "the API key was not cleared");
    assert_eq!(
        cleared["hasCredentials"], false,
        "the credentials were not cleared"
    );

    let (status, audit) = app
        .owner(
            Method::GET,
            "/api/v1/audit-log?action=setting.updated&targetKind=setting",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "the audit log was not readable");
    let items = audit["items"].as_array().unwrap();
    assert_eq!(
        items.len(),
        4,
        "every subtitle setting change must be audited"
    );
    // Newest first: clearing set secrets, re-sending the same values, setting
    // fresh values, clearing unset secrets.
    for index in [0, 2] {
        for field in ["apiKey", "username", "password"] {
            assert_eq!(
                items[index]["data"][field], "changed",
                "a real secret change was not marked changed"
            );
        }
    }
    for index in [1, 3] {
        assert_eq!(
            items[index]["data"],
            json!({}),
            "a no-op secret change was marked changed"
        );
    }
    let text = audit.to_string();
    for secret in [key, user, pass] {
        assert!(!text.contains(secret), "the audit log holds a secret");
    }
}

#[tokio::test]
async fn reading_needs_library_read_and_writing_needs_subtitles_manage() {
    let server = MockServer::start().await;
    let lib = library(&server, &[VIDEO]).await;
    let id = adopt(&lib).await;
    let (_, reader, _) = lib
        .app
        .member("reader@example.com", &["library:read"])
        .await;
    let (_, nobody, _) = lib.app.member("nobody@example.com", &["queue:read"]).await;
    let (_, manager, _) = lib
        .app
        .member("manager@example.com", &["subtitles:manage"])
        .await;

    for path in [
        "/api/v1/language-profiles".to_owned(),
        "/api/v1/settings/subtitles".to_owned(),
        format!("/api/v1/movies/{id}/subtitles"),
    ] {
        let (status, _, _) = lib.app.send(Method::GET, &path, Some(&reader), None).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        let (status, _, reply) = lib.app.send(Method::GET, &path, Some(&nobody), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
        assert_eq!(reply["requiredPermission"], "library:read");
    }
    let (status, _, reply) = lib
        .app
        .send(
            Method::POST,
            "/api/v1/language-profiles",
            Some(&reader),
            Some(profile("English")),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(reply["requiredPermission"], "subtitles:manage");
    let (status, _, _) = lib
        .app
        .send(
            Method::POST,
            "/api/v1/language-profiles",
            Some(&manager),
            Some(profile("English")),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
}

const SEARCH: &str = include_str!("../../../fixtures/opensubtitles/search.json");
/// A search answer for `pt-BR` whose candidate has a file: the shared
/// `search.json` has none for that language.
const SEARCH_PT_BR: &str = r#"{
  "total_pages": 1,
  "total_count": 1,
  "per_page": 50,
  "page": 1,
  "data": [{
    "id": "7100",
    "attributes": {
      "language": "pt-BR",
      "download_count": 500,
      "hearing_impaired": false,
      "ratings": 8.0,
      "from_trusted": true,
      "foreign_parts_only": false,
      "ai_translated": false,
      "machine_translated": false,
      "release": "The.Matrix.1999.1080p.BluRay.x264-GROUP",
      "moviehash_match": true,
      "files": [{ "file_id": 90004 }]
    }
  }]
}"#;
const LOGIN: &str = include_str!("../../../fixtures/opensubtitles/login.json");
const DOWNLOAD: &str = include_str!("../../../fixtures/opensubtitles/download.json");
const DOWNLOAD_LAST: &str = include_str!("../../../fixtures/opensubtitles/download_last.json");
const SUBTITLE_FILE: &[u8] = include_bytes!("../../../fixtures/opensubtitles/subtitle.srt");

/// Mounts the OpenSubtitles answers: a search per language, each download id
/// with `download_body`, and the linked file.
async fn mount_opensubtitles(server: &MockServer, download_body: &str, ids: &[u64]) {
    for (language, body) in [("en", SEARCH), ("pt-BR", SEARCH_PT_BR)] {
        Mock::given(method("GET"))
            .and(path("/subtitles"))
            .and(wiremock::matchers::query_param("languages", language))
            .respond_with(ResponseTemplate::new(200).set_body_raw(body, "application/json"))
            .mount(server)
            .await;
    }
    Mock::given(method("POST"))
        .and(path("/login"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(LOGIN.as_bytes().to_vec(), "application/json"),
        )
        .mount(server)
        .await;
    for id in ids {
        let body = download_body.replace("{{base}}", &server.uri());
        Mock::given(method("POST"))
            .and(path("/download"))
            .and(body_json(json!({ "file_id": id })))
            .respond_with(ResponseTemplate::new(200).set_body_raw(body, "application/json"))
            .mount(server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path(
            "/files/90001/The.Matrix.1999.1080p.BluRay.x264-GROUP.srt",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(SUBTITLE_FILE))
        .mount(server)
        .await;
}

/// The OpenSubtitles settings, with the default score lowered so the
/// fixtures' candidates qualify.
async fn opensubtitles_settings(lib: &Library) {
    let (status, reply) = lib
        .app
        .owner(
            Method::PUT,
            "/api/v1/settings/subtitles",
            Some(json!({
                "minimumScore": 40,
                "excludeMachineTranslated": false,
                "apiKey": "key-123",
                "username": "neo",
                "password": "pa&ss",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
}

/// An English and a Brazilian Portuguese profile on the movie, and the state
/// pointed at the mock server with no delay.
async fn want_two_languages(lib: &Library, movie: i64, server: &MockServer) -> AppState {
    let (status, created) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/language-profiles",
            Some(json!({
                "name": "English and Portuguese",
                "items": [
                    { "language": "en", "kind": "normal" },
                    { "language": "pt-BR", "kind": "normal" },
                ],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let profile = created["id"].as_i64().unwrap();
    let (status, reply) = lib
        .app
        .owner(
            Method::PUT,
            &format!("/api/v1/movies/{movie}/language-profile"),
            Some(json!({ "languageProfileId": profile })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    opensubtitles_settings(lib).await;

    let mut state = lib.app.state.clone();
    state.opensubtitles_base_url = server.uri();
    state.subtitles_min_delay = Duration::ZERO;
    state
}

async fn downloads_requested(server: &MockServer) -> usize {
    server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .filter(|request| request.method.as_str() == "POST" && request.url.path() == "/download")
        .count()
}

#[tokio::test]
async fn an_imported_movie_gets_a_subtitle_in_each_wanted_language() {
    let server = MockServer::start().await;
    let lib = library(&server, &[VIDEO]).await;
    let id = adopt(&lib).await;
    let state = want_two_languages(&lib, id, &server).await;
    mount_opensubtitles(&server, DOWNLOAD, &[90001, 90004]).await;

    // A completed download whose target is the file the movie has already:
    // the import records it as present and the subtitle fetch runs after.
    let movie = db::movies::find(&state.db, id as i32)
        .await
        .unwrap()
        .unwrap();
    let profile = movie
        .profiles
        .first()
        .expect("the adopted movie has a profile");
    let source = tempfile::tempdir().unwrap();
    let video = source
        .path()
        .join("The.Matrix.1999.1080p.BluRay.x264-GROUP.mkv");
    fs::write(&video, "x").unwrap();
    let download = db::downloads::create(
        &state.db,
        NewDownload {
            movie_id: id as i32,
            movie_profile_id: Some(profile.id),
            indexer_id: None,
            download_client_id: None,
            client_download_id: "subtitle-test".into(),
            release_title: "The.Matrix.1999.1080p.BluRay".into(),
            quality_id: lib.hd as i32,
            custom_format_score: 0,
            size: 1,
            state: "completed".into(),
        },
    )
    .await
    .unwrap();
    db::downloads::set_content_path(&state.db, download.id, video.to_str().unwrap())
        .await
        .unwrap();

    let summary = api::importer::run_pending(&state).await;
    assert_eq!(summary.imported, 1, "{summary:?}");
    tokio::time::timeout(Duration::from_secs(10), async {
        while downloads_requested(&server).await < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the post-import subtitle fetch completes");

    // The import replaced the adopted file: its name is the subtitle base.
    let files = db::movies::files_of(&state.db, id as i32).await.unwrap();
    assert_eq!(files.len(), 1, "{files:?}");
    let base = files[0]
        .relative_path
        .strip_suffix(".mkv")
        .expect("the video keeps its extension")
        .to_owned();
    // The download request arrives before its subtitle is recorded: wait for
    // both rows.
    let mut attempts = 0;
    let (status, reply) = loop {
        let (status, reply) = lib
            .app
            .owner(Method::GET, &format!("/api/v1/movies/{id}/subtitles"), None)
            .await;
        attempts += 1;
        if listed(&reply).len() >= 2 || attempts >= 500 {
            break (status, reply);
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(
        listed(&reply),
        [
            format!("en/normal/{base}.en.srt"),
            format!("pt-BR/normal/{base}.pt-BR.srt"),
        ]
    );
    for subtitle in reply["subtitles"].as_array().unwrap() {
        assert_eq!(subtitle["provider"], "opensubtitles");
    }
    for name in [format!("{base}.en.srt"), format!("{base}.pt-BR.srt")] {
        let path = lib.movie_dir.join(name);
        assert_eq!(fs::read(path).unwrap(), SUBTITLE_FILE);
    }
    let library_id = db::libraries::default_id(&lib.app.state.db)
        .await
        .unwrap()
        .unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let downloaded = loop {
        let events = db::events::list(&lib.app.state.db).await.unwrap();
        let downloaded: Vec<_> = events
            .into_iter()
            .filter(|event| event.kind == "subtitle.downloaded")
            .collect();
        if downloaded.len() >= 2 || tokio::time::Instant::now() >= deadline {
            break downloaded;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    assert_eq!(downloaded.len(), 2, "{downloaded:?}");
    assert!(
        downloaded.iter().all(|event| {
            event.payload["libraryId"] == json!(library_id) && event.payload["movieId"] == json!(id)
        }),
        "{downloaded:?}"
    );
}

#[tokio::test]
async fn the_scheduled_task_never_exceeds_the_download_quota() {
    let server = MockServer::start().await;
    let lib = library(&server, &[VIDEO]).await;
    let id = adopt(&lib).await;
    let state = want_two_languages(&lib, id, &server).await;
    // The last download answer says no unit is left until 2099.
    mount_opensubtitles(&server, DOWNLOAD_LAST, &[90001, 90004]).await;

    let first = api::subtitles::fetch_wanted(&state).await.unwrap();
    assert_eq!((first.downloaded, first.failed), (1, 0));
    assert_eq!(downloads_requested(&server).await, 1);

    // The quota is used up, so the next run downloads nothing at all.
    let second = api::subtitles::fetch_wanted(&state).await.unwrap();
    assert_eq!(second.downloaded, 0);
    assert_eq!(downloads_requested(&server).await, 1);
}

async fn movie_file_id(lib: &Library, movie: i64) -> i64 {
    db::movies::files_of(&lib.app.state.db, movie as i32)
        .await
        .unwrap()[0]
        .id as i64
}

/// The provider ids of a candidate list, in the order returned.
fn candidate_ids(reply: &Value) -> Vec<String> {
    reply
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["providerId"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn manual_search_lists_every_candidate_with_its_score_best_first() {
    let server = MockServer::start().await;
    let lib = library(&server, &[VIDEO]).await;
    let id = adopt(&lib).await;
    let fid = movie_file_id(&lib, id).await;
    opensubtitles_settings(&lib).await;
    // One search answer for every query; the handler filters it.
    Mock::given(method("GET"))
        .and(path("/subtitles"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(SEARCH.as_bytes().to_vec(), "application/json"),
        )
        .mount(&server)
        .await;
    let search = format!("/api/v1/movies/{id}/files/{fid}/subtitles/search");

    let (status, reply) = lib.app.owner(Method::GET, &search, None).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    // Hash match first; the fr forced low scorer before the en hi one.
    assert_eq!(candidate_ids(&reply), ["90001", "90003", "90002"]);
    let scores: Vec<i64> = reply
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["score"].as_i64().unwrap())
        .collect();
    assert!(
        scores.windows(2).all(|pair| pair[0] > pair[1]),
        "{scores:?}"
    );
    assert_eq!(reply[0]["hashMatch"], true);
    assert_eq!(reply[0]["trusted"], true);
    assert_eq!(reply[1]["language"], "fr");
    assert_eq!(reply[1]["kind"], "forced");
    assert_eq!(reply[1]["machineTranslated"], true);
    assert_eq!(reply[2]["kind"], "hi");
    // A search uses no download quota.
    assert_eq!(downloads_requested(&server).await, 0);

    let (status, reply) = lib
        .app
        .owner(Method::GET, &format!("{search}?language=en"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(candidate_ids(&reply), ["90001", "90002"]);

    let (status, reply) = lib
        .app
        .owner(Method::GET, &format!("{search}?language=en&kind=hi"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(candidate_ids(&reply), ["90002"]);

    let (status, reply) = lib
        .app
        .owner(Method::GET, &format!("{search}?language=english"), None)
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["errors"][0]["field"], "language");

    let (status, _) = lib
        .app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{id}/files/999/subtitles/search"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (_, reader, _) = lib
        .app
        .member("reader@example.com", &["library:read"])
        .await;
    let (status, _, reply) = lib
        .app
        .send(Method::GET, &search, Some(&reader), None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(reply["requiredPermission"], "subtitles:manage");
}

#[tokio::test]
async fn manual_search_without_provider_settings_is_a_conflict() {
    let server = MockServer::start().await;
    let lib = library(&server, &[VIDEO]).await;
    let id = adopt(&lib).await;
    let fid = movie_file_id(&lib, id).await;

    let (status, reply) = lib
        .app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{id}/files/{fid}/subtitles/search"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "subtitle_provider_not_configured");
}

#[tokio::test]
async fn a_chosen_candidate_is_downloaded_once_and_never_overwrites() {
    let server = MockServer::start().await;
    let lib = library(&server, &[VIDEO]).await;
    let id = adopt(&lib).await;
    let fid = movie_file_id(&lib, id).await;
    opensubtitles_settings(&lib).await;
    mount_opensubtitles(&server, DOWNLOAD, &[90001, 90004]).await;
    let download = format!("/api/v1/movies/{id}/files/{fid}/subtitles/download");

    // The score the search showed is the score the row keeps.
    let (_, found) = lib
        .app
        .owner(
            Method::GET,
            &format!("/api/v1/movies/{id}/files/{fid}/subtitles/search?language=en"),
            None,
        )
        .await;
    let searched_score = found[0]["score"].clone();
    assert_eq!(downloads_requested(&server).await, 0);

    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            &download,
            Some(json!({ "providerId": "90001", "language": "en", "kind": "normal" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    assert_eq!(reply["language"], "en");
    assert_eq!(reply["kind"], "normal");
    assert_eq!(reply["provider"], "opensubtitles");
    assert_eq!(reply["score"], searched_score);
    assert_eq!(
        reply["relativePath"],
        "The Matrix (1999) Bluray-1080p.en.srt"
    );
    assert_eq!(
        fs::read(lib.movie_dir.join("The Matrix (1999) Bluray-1080p.en.srt")).unwrap(),
        SUBTITLE_FILE
    );
    assert_eq!(downloads_requested(&server).await, 1);
    let events = db::events::list(&lib.app.state.db).await.unwrap();
    let downloaded = events
        .iter()
        .find(|event| event.kind == "subtitle.downloaded")
        .expect("subtitle.downloaded event");
    let library_id = db::libraries::default_id(&lib.app.state.db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(downloaded.payload["subtitleId"], reply["id"]);
    assert_eq!(downloaded.payload["libraryId"], json!(library_id));
    assert_eq!(downloaded.payload["movieId"], json!(id));
    assert_eq!(downloaded.payload["movieFileId"], json!(fid));
    assert_eq!(downloaded.payload["language"], "en");
    assert_eq!(downloaded.payload["kind"], "normal");
    assert_eq!(downloaded.payload["providerId"], "90001");
    assert_eq!(
        downloaded.dedupe_key,
        Some(format!("subtitle:{}", reply["id"]))
    );

    // The same language and kind again: refused before quota is spent.
    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            &download,
            Some(json!({ "providerId": "90001", "language": "en", "kind": "normal" })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "subtitle_exists");
    assert_eq!(downloads_requested(&server).await, 1);

    // The candidate is en/normal, not en/forced.
    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            &download,
            Some(json!({ "providerId": "90001", "language": "en", "kind": "forced" })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["errors"][0]["field"], "providerId");
    assert_eq!(downloads_requested(&server).await, 1);

    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            &download,
            Some(json!({ "providerId": "90001", "language": "english", "kind": "normal" })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["errors"][0]["field"], "language");

    // A manager may download; a reader may not.
    let (_, reader, _) = lib
        .app
        .member("reader@example.com", &["library:read"])
        .await;
    let (status, _, reply) = lib
        .app
        .send(
            Method::POST,
            &download,
            Some(&reader),
            Some(json!({ "providerId": "90004", "language": "pt-BR", "kind": "normal" })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(reply["requiredPermission"], "subtitles:manage");

    let (_, manager, _) = lib
        .app
        .member("manager@example.com", &["subtitles:manage"])
        .await;
    let (status, _, reply) = lib
        .app
        .send(
            Method::POST,
            &download,
            Some(&manager),
            Some(json!({ "providerId": "90004", "language": "pt-BR", "kind": "normal" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    assert_eq!(reply["language"], "pt-BR");
    assert_eq!(downloads_requested(&server).await, 2);

    let (status, reply) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/movies/{id}/subtitles"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(
        listed(&reply),
        [
            "en/normal/The Matrix (1999) Bluray-1080p.en.srt",
            "pt-BR/normal/The Matrix (1999) Bluray-1080p.pt-BR.srt",
        ]
    );
}

#[tokio::test]
async fn manual_download_stops_at_the_quota_and_says_when_it_resets() {
    let server = MockServer::start().await;
    let lib = library(&server, &[VIDEO]).await;
    let id = adopt(&lib).await;
    let fid = movie_file_id(&lib, id).await;
    opensubtitles_settings(&lib).await;
    // The download answer says no unit is left until 2099.
    mount_opensubtitles(&server, DOWNLOAD_LAST, &[90001]).await;
    let download = format!("/api/v1/movies/{id}/files/{fid}/subtitles/download");
    let body = json!({ "providerId": "90001", "language": "en", "kind": "normal" });

    // The last unit is spent by this download.
    let (status, reply) = lib.app.owner(Method::POST, &download, Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    assert_eq!(downloads_requested(&server).await, 1);

    // The stored quota stops the next download before the provider is called.
    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            &download,
            Some(json!({ "providerId": "90004", "language": "pt-BR", "kind": "normal" })),
        )
        .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{reply}");
    assert_eq!(reply["code"], "subtitle_quota_exhausted");
    assert!(
        reply["detail"].as_str().unwrap().contains("2099"),
        "{reply}"
    );
    assert_eq!(downloads_requested(&server).await, 1);
    assert!(
        !lib.movie_dir
            .join("The Matrix (1999) Bluray-1080p.pt-BR.srt")
            .exists()
    );

    let (_, reply) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/movies/{id}/subtitles"), None)
        .await;
    assert_eq!(
        listed(&reply),
        ["en/normal/The Matrix (1999) Bluray-1080p.en.srt"]
    );
}

#[tokio::test]
async fn a_subtitle_is_deleted_from_disk_and_forgotten() {
    let server = MockServer::start().await;
    let lib = library(
        &server,
        &[
            VIDEO,
            "The Matrix (1999) Bluray-1080p.en.srt",
            "The Matrix (1999) Bluray-1080p.fr.srt",
        ],
    )
    .await;
    let id = adopt(&lib).await;
    let (_, reply) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/movies/{id}/subtitles"), None)
        .await;
    let en = reply["subtitles"][0]["id"].as_i64().unwrap();
    let fr = reply["subtitles"][1]["id"].as_i64().unwrap();
    assert_eq!(reply["subtitles"][0]["language"], "en");

    let (_, reader, _) = lib
        .app
        .member("reader@example.com", &["library:read"])
        .await;
    let (status, _, reply) = lib
        .app
        .send(
            Method::DELETE,
            &format!("/api/v1/movies/{id}/subtitles/{en}"),
            Some(&reader),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(reply["requiredPermission"], "subtitles:manage");

    let (status, _) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("/api/v1/movies/{id}/subtitles/{en}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(
        !lib.movie_dir
            .join("The Matrix (1999) Bluray-1080p.en.srt")
            .exists()
    );

    // A subtitle whose file is already gone only loses its row.
    fs::remove_file(lib.movie_dir.join("The Matrix (1999) Bluray-1080p.fr.srt")).unwrap();
    let (status, _) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("/api/v1/movies/{id}/subtitles/{fr}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (_, reply) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/movies/{id}/subtitles"), None)
        .await;
    assert!(listed(&reply).is_empty(), "{reply}");

    let (status, _) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("/api/v1/movies/{id}/subtitles/{en}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

fn contains_file(dir: &std::path::Path, name: &str) -> bool {
    std::fs::read_dir(dir).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            let path = entry.path();
            if path.is_dir() {
                contains_file(&path, name)
            } else {
                path.file_name().and_then(|entry| entry.to_str()) == Some(name)
            }
        })
    })
}

#[tokio::test]
async fn deleting_a_movie_file_discards_its_subtitles_and_leaves_other_files() {
    let server = MockServer::start().await;
    let lib = library(
        &server,
        &[
            VIDEO,
            "The Matrix (1999) Bluray-1080p.en.srt",
            "The Matrix (1999) Bluray-1080p.pt-BR.srt",
            "Other.mkv",
            "Other.en.srt",
        ],
    )
    .await;
    let id = adopt(&lib).await;
    let bin = tempfile::tempdir().unwrap();
    db::settings::set_string(
        &lib.app.state.db,
        "recycle_bin.path",
        &bin.path().to_string_lossy(),
    )
    .await
    .unwrap();
    let (_, files) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/movies/{id}/files"), None)
        .await;
    let fid = files
        .as_array()
        .unwrap()
        .iter()
        .find(|file| file["relativePath"] == VIDEO)
        .unwrap()["id"]
        .as_i64()
        .unwrap();

    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("/api/v1/movies/{id}/files/{fid}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");

    for name in [
        VIDEO,
        "The Matrix (1999) Bluray-1080p.en.srt",
        "The Matrix (1999) Bluray-1080p.pt-BR.srt",
    ] {
        assert!(
            !lib.movie_dir.join(name).exists(),
            "{name} should leave the movie folder"
        );
        assert!(
            contains_file(bin.path(), name),
            "{name} should be in the recycle bin"
        );
    }
    assert!(lib.movie_dir.join("Other.mkv").exists());
    assert!(lib.movie_dir.join("Other.en.srt").exists());
    let (status, reply) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/movies/{id}/subtitles"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(listed(&reply), ["en/normal/Other.en.srt"]);
}

#[tokio::test]
async fn deleting_a_movie_file_discards_two_history_sidecars_of_the_same_language() {
    let server = MockServer::start().await;
    let lib = library(
        &server,
        &[
            VIDEO,
            "The Matrix (1999) Bluray-1080p.en.srt",
            "The Matrix (1999) Bluray-1080p.en.ass",
        ],
    )
    .await;
    let id = adopt(&lib).await;
    let bin = tempfile::tempdir().unwrap();
    db::settings::set_string(
        &lib.app.state.db,
        "recycle_bin.path",
        &bin.path().to_string_lossy(),
    )
    .await
    .unwrap();
    db::history::record_imported(
        &lib.app.state.db,
        id as i32,
        json!({
            "relativePath": VIDEO,
            "sidecars": [
                "The Matrix (1999) Bluray-1080p.en.srt",
                "The Matrix (1999) Bluray-1080p.en.ass"
            ]
        })
        .to_string(),
    )
    .await
    .unwrap();
    let (_, files) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/movies/{id}/files"), None)
        .await;
    let fid = files
        .as_array()
        .unwrap()
        .iter()
        .find(|file| file["relativePath"] == VIDEO)
        .unwrap()["id"]
        .as_i64()
        .unwrap();

    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("/api/v1/movies/{id}/files/{fid}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");

    for name in [
        "The Matrix (1999) Bluray-1080p.en.srt",
        "The Matrix (1999) Bluray-1080p.en.ass",
    ] {
        assert!(
            !lib.movie_dir.join(name).exists(),
            "{name} should leave the movie folder"
        );
        assert!(
            contains_file(bin.path(), name),
            "{name} should be in the recycle bin"
        );
    }
}

#[tokio::test]
async fn deleting_a_movie_file_keeps_a_subtitle_owned_by_another_file() {
    let server = MockServer::start().await;
    let lib = library(&server, &["Movie.avi", "Movie.mkv", "Movie.en.srt"]).await;
    let id = adopt(&lib).await;
    let (_, files) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/movies/{id}/files"), None)
        .await;
    let avi = files
        .as_array()
        .unwrap()
        .iter()
        .find(|file| file["relativePath"] == "Movie.avi")
        .unwrap()["id"]
        .as_i64()
        .unwrap();

    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("/api/v1/movies/{id}/files/{avi}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");

    assert!(!lib.movie_dir.join("Movie.avi").exists());
    assert!(lib.movie_dir.join("Movie.mkv").exists());
    assert!(lib.movie_dir.join("Movie.en.srt").exists());
    let (_, reply) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/movies/{id}/subtitles"), None)
        .await;
    assert_eq!(listed(&reply), ["en/normal/Movie.en.srt"]);
}

#[tokio::test]
async fn deleting_a_movie_file_ignores_older_history_for_a_reused_path() {
    let server = MockServer::start().await;
    let lib = library(&server, &[VIDEO]).await;
    let id = adopt(&lib).await;
    let old_fid = movie_file_id(&lib, id).await;
    let sidecar = "The Matrix (1999) Bluray-1080p.en.ass";
    db::history::record_imported(
        &lib.app.state.db,
        id as i32,
        json!({
            "relativePath": VIDEO,
            "sidecars": [sidecar]
        })
        .to_string(),
    )
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(2)).await;
    db::movies::delete_file(&lib.app.state.db, old_fid as i32)
        .await
        .unwrap();
    let new_fid = db::movies::adopt_files(
        &lib.app.state.db,
        id as i32,
        &[db::movies::NewFile {
            relative_path: VIDEO.into(),
            size: 1,
            quality_id: 4,
            languages: Vec::new(),
            scene_name: None,
            release_group: None,
            edition: None,
            indexer_flags: None,
        }],
    )
    .await
    .unwrap()[0];
    fs::write(lib.movie_dir.join(sidecar), "hand placed").unwrap();

    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("/api/v1/movies/{id}/files/{new_fid}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    assert!(!lib.movie_dir.join(VIDEO).exists());
    assert_eq!(
        fs::read_to_string(lib.movie_dir.join(sidecar)).unwrap(),
        "hand placed"
    );
}

#[tokio::test]
async fn deleting_a_movie_file_skips_bad_history_sidecar_names() {
    let server = MockServer::start().await;
    let lib = library(&server, &[VIDEO]).await;
    let id = adopt(&lib).await;
    let fid = movie_file_id(&lib, id).await;
    let valid = "The Matrix (1999) Bluray-1080p.en.ass";
    fs::write(lib.movie_dir.join(valid), "valid").unwrap();
    let escape = lib._dir.path().join("escape.srt");
    fs::write(&escape, "outside").unwrap();
    db::history::record_imported(
        &lib.app.state.db,
        id as i32,
        json!({
            "relativePath": VIDEO.to_uppercase(),
            "sidecars": ["../escape.srt", "sub/escape.srt", valid]
        })
        .to_string(),
    )
    .await
    .unwrap();

    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("/api/v1/movies/{id}/files/{fid}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    assert!(!lib.movie_dir.join(VIDEO).exists());
    assert!(!lib.movie_dir.join(valid).exists());
    assert!(escape.exists());
}

#[tokio::test]
async fn an_unsafe_subtitle_path_keeps_the_video_file() {
    let server = MockServer::start().await;
    let lib = library(&server, &[VIDEO]).await;
    let id = adopt(&lib).await;
    let fid = movie_file_id(&lib, id).await;
    db::subtitles::record_external(
        &lib.app.state.db,
        db::subtitles::Target::MovieFile(fid as i32),
        &[db::subtitles::Found {
            language: "en".into(),
            kind: unseenarr_core::subtitle::Kind::Normal,
            relative_path: "../outside.srt".into(),
        }],
    )
    .await
    .unwrap();

    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("/api/v1/movies/{id}/files/{fid}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{reply}");
    assert!(
        lib.movie_dir.join(VIDEO).exists(),
        "the video stays when its subtitles cannot be checked"
    );
    let (_, files) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/movies/{id}/files"), None)
        .await;
    assert_eq!(files.as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn deleting_a_movie_file_without_a_recycle_bin_removes_its_subtitles() {
    let server = MockServer::start().await;
    let lib = library(
        &server,
        &[
            VIDEO,
            "The Matrix (1999) Bluray-1080p.en.srt",
            "The Matrix (1999) Bluray-1080p.fr.srt",
        ],
    )
    .await;
    let id = adopt(&lib).await;
    let fid = movie_file_id(&lib, id).await;

    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("/api/v1/movies/{id}/files/{fid}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    for name in [
        VIDEO,
        "The Matrix (1999) Bluray-1080p.en.srt",
        "The Matrix (1999) Bluray-1080p.fr.srt",
    ] {
        assert!(!lib.movie_dir.join(name).exists(), "{name} should be gone");
    }
    let (_, reply) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/movies/{id}/subtitles"), None)
        .await;
    assert!(listed(&reply).is_empty(), "{reply}");
}

const EPISODE_VIDEO: &str = "Example Show - S01E01 - Episode 1.mkv";
const EPISODE_BASE: &str = "Example Show - S01E01 - Episode 1";

struct ShowSeed {
    show_id: i64,
    file_id: i64,
    season_dir: std::path::PathBuf,
    _dir: TempDir,
}

/// A show with one monitored episode and one episode file on disk, seeded
/// straight into the database (no adoption flow needed for subtitle rows).
async fn seed_show(app: &App) -> ShowSeed {
    seed_show_with_ids(app, 78804, 1399).await
}

async fn seed_show_with_ids(app: &App, tvdb_id: i32, tmdb_id: i32) -> ShowSeed {
    let dir = tempfile::tempdir().unwrap();
    let show_dir = dir.path().join("Example Show");
    let season_dir = show_dir.join("Season 1");
    fs::create_dir_all(&season_dir).unwrap();
    fs::write(season_dir.join(EPISODE_VIDEO), "x").unwrap();

    let folder = root_folders::ActiveModel {
        path: Set(dir.path().to_string_lossy().into_owned()),
        created_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    let show = shows::ActiveModel {
        tvdb_id: Set(Some(tvdb_id)),
        tmdb_id: Set(Some(tmdb_id)),
        imdb_id: Set(Some("tt0944947".into())),
        metadata_provider: Set("tvdb".into()),
        title: Set("Example Show".into()),
        sort_title: Set("example show".into()),
        year: Set(2026),
        status: Set("continuing".into()),
        series_type: Set("standard".into()),
        root_folder_id: Set(folder.id),
        folder_name: Set("Example Show".into()),
        monitored: Set(true),
        monitor_new_items: Set("all".into()),
        added_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    seasons::ActiveModel {
        show_id: Set(show.id),
        season_number: Set(1),
        monitored: Set(true),
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    let episode = episodes::ActiveModel {
        show_id: Set(show.id),
        season_number: Set(1),
        episode_number: Set(1),
        title: Set("Episode 1".into()),
        air_date: Set(Some("2026-01-01".into())),
        monitored: Set(true),
        added_at: Set(db::now()),
        updated_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    let file = episode_files::ActiveModel {
        show_id: Set(show.id),
        relative_path: Set(format!("Season 1/{EPISODE_VIDEO}")),
        size: Set(10),
        quality_id: Set(3),
        added_at: Set(db::now()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    episode_file_episodes::ActiveModel {
        episode_file_id: Set(file.id),
        episode_id: Set(episode.id),
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    ShowSeed {
        show_id: i64::from(show.id),
        file_id: i64::from(file.id),
        season_dir,
        _dir: dir,
    }
}

/// The OpenSubtitles settings on a bare app (the `Library` helper needs a
/// movie), with the minimum score lowered so fixture candidates qualify.
async fn provider_settings(app: &App) {
    let (status, reply) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/subtitles",
            Some(json!({
                "minimumScore": 40,
                "excludeMachineTranslated": false,
                "apiKey": "key-123",
                "username": "neo",
                "password": "pa&ss",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
}

#[tokio::test]
async fn episode_sidecars_are_recorded_by_scan_and_the_profile_guards_deletion() {
    let server = MockServer::start().await;
    let app = App::new(&server).await;
    let seed = seed_show(&app).await;
    fs::write(seed.season_dir.join(format!("{EPISODE_BASE}.en.srt")), "x").unwrap();
    fs::write(
        seed.season_dir
            .join(format!("{EPISODE_BASE}.fr.forced.srt")),
        "x",
    )
    .unwrap();

    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("/api/v1/shows/{}/subtitles/scan", seed.show_id),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["languageProfileId"], Value::Null);
    assert_eq!(
        listed(&reply),
        [
            format!("en/normal/Season 1/{EPISODE_BASE}.en.srt"),
            format!("fr/forced/Season 1/{EPISODE_BASE}.fr.forced.srt"),
        ]
    );
    assert_eq!(reply["subtitles"][0]["episodeFileId"], seed.file_id);
    assert!(reply["subtitles"][0]["movieFileId"].is_null(), "{reply}");

    // The show's language profile: set, validated, and it keeps the
    // profile from being deleted.
    let (status, created) = app
        .owner(
            Method::POST,
            "/api/v1/language-profiles",
            Some(profile("English")),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let pid = created["id"].as_i64().unwrap();
    let (status, reply) = app
        .owner(
            Method::PUT,
            &format!("/api/v1/shows/{}/language-profile", seed.show_id),
            Some(json!({ "languageProfileId": pid })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["languageProfileId"], pid);
    let (status, _) = app
        .owner(
            Method::DELETE,
            &format!("/api/v1/language-profiles/{pid}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, reply) = app
        .owner(
            Method::PUT,
            &format!("/api/v1/shows/{}/language-profile", seed.show_id),
            Some(json!({ "languageProfileId": 999 })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    let (status, _) = app
        .owner(
            Method::PUT,
            "/api/v1/shows/999/language-profile",
            Some(json!({ "languageProfileId": null })),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // A rescan forgets the deleted French file and records the new Spanish one.
    fs::remove_file(
        seed.season_dir
            .join(format!("{EPISODE_BASE}.fr.forced.srt")),
    )
    .unwrap();
    fs::write(seed.season_dir.join(format!("{EPISODE_BASE}.es.ass")), "x").unwrap();
    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("/api/v1/shows/{}/subtitles/scan", seed.show_id),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(
        listed(&reply),
        [
            format!("en/normal/Season 1/{EPISODE_BASE}.en.srt"),
            format!("es/normal/Season 1/{EPISODE_BASE}.es.ass"),
        ]
    );

    // Clearing the profile lets it be deleted.
    let (status, reply) = app
        .owner(
            Method::PUT,
            &format!("/api/v1/shows/{}/language-profile", seed.show_id),
            Some(json!({ "languageProfileId": null })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["languageProfileId"], Value::Null);
    let (status, _) = app
        .owner(
            Method::DELETE,
            &format!("/api/v1/language-profiles/{pid}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn a_chosen_episode_candidate_is_downloaded_once_and_deleted() {
    let server = MockServer::start().await;
    let app = App::new(&server).await;
    let seed = seed_show(&app).await;
    provider_settings(&app).await;
    mount_opensubtitles(&server, DOWNLOAD, &[90001]).await;
    let download = format!(
        "/api/v1/shows/{}/files/{}/subtitles/download",
        seed.show_id, seed.file_id
    );

    let (status, found) = app
        .owner(
            Method::GET,
            &format!(
                "/api/v1/shows/{}/files/{}/subtitles/search?language=en",
                seed.show_id, seed.file_id
            ),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{found}");
    assert!(!found.as_array().unwrap().is_empty(), "{found}");
    assert_eq!(downloads_requested(&server).await, 0);

    let (status, reply) = app
        .owner(
            Method::POST,
            &download,
            Some(json!({ "providerId": "90001", "language": "en", "kind": "normal" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    assert_eq!(reply["episodeFileId"], seed.file_id);
    assert!(reply["movieFileId"].is_null(), "{reply}");
    let sid = reply["id"].as_i64().unwrap();
    let relative = format!("Season 1/{EPISODE_BASE}.en.srt");
    assert_eq!(reply["relativePath"], relative);
    assert_eq!(
        fs::read(seed.season_dir.join(format!("{EPISODE_BASE}.en.srt"))).unwrap(),
        SUBTITLE_FILE
    );
    assert_eq!(downloads_requested(&server).await, 1);
    let library_id = db::libraries::default_id(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    let events = db::events::list(&app.state.db).await.unwrap();
    let downloaded = events
        .iter()
        .find(|event| event.kind == "subtitle.downloaded")
        .expect("subtitle.downloaded event");
    assert_eq!(downloaded.payload["subtitleId"], reply["id"]);
    assert_eq!(downloaded.payload["libraryId"], json!(library_id));
    assert_eq!(downloaded.payload["showId"], json!(seed.show_id));
    assert_eq!(downloaded.payload["episodeFileId"], json!(seed.file_id));
    assert_eq!(downloaded.payload["language"], "en");
    assert_eq!(downloaded.payload["kind"], "normal");
    assert_eq!(downloaded.payload["providerId"], "90001");

    // The same language and kind again: refused before quota is spent.
    let (status, reply) = app
        .owner(
            Method::POST,
            &download,
            Some(json!({ "providerId": "90001", "language": "en", "kind": "normal" })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "subtitle_exists");
    assert_eq!(downloads_requested(&server).await, 1);

    // Deleting takes the file off disk and forgets the row.
    let (status, _) = app
        .owner(
            Method::DELETE,
            &format!("/api/v1/shows/{}/subtitles/{sid}", seed.show_id),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(
        !seed
            .season_dir
            .join(format!("{EPISODE_BASE}.en.srt"))
            .exists()
    );
    let (status, reply) = app
        .owner(
            Method::GET,
            &format!("/api/v1/shows/{}/subtitles", seed.show_id),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert!(listed(&reply).is_empty(), "{reply}");
    let (status, _) = app
        .owner(
            Method::DELETE,
            &format!("/api/v1/shows/{}/subtitles/{sid}", seed.show_id),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn deleting_a_movie_subtitle_fails_when_the_root_folder_is_missing_or_empty() {
    let server = MockServer::start().await;
    let lib = library(&server, &[VIDEO, "The Matrix (1999) Bluray-1080p.en.srt"]).await;
    let id = adopt(&lib).await;
    let (_, reply) = lib
        .app
        .owner(Method::GET, &format!("/api/v1/movies/{id}/subtitles"), None)
        .await;
    let sid = reply["subtitles"][0]["id"].as_i64().unwrap();
    let bin = tempfile::tempdir().unwrap();

    for with_bin in [false, true] {
        if with_bin {
            db::settings::set_string(
                &lib.app.state.db,
                "recycle_bin.path",
                &bin.path().to_string_lossy(),
            )
            .await
            .unwrap();
        }
        let _ = fs::remove_dir_all(lib._dir.path());
        let (status, reply) = lib
            .app
            .owner(
                Method::DELETE,
                &format!("/api/v1/movies/{id}/subtitles/{sid}"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{reply}");
        assert_eq!(reply["code"], "library_root_unavailable", "{reply}");
        assert_eq!(reply["title"], "Library root folder is not available");
        let detail = reply["detail"].as_str().unwrap_or_default();
        assert!(detail.contains("root folder"), "{detail}");

        fs::create_dir_all(lib._dir.path()).unwrap();
        let (status, reply) = lib
            .app
            .owner(
                Method::DELETE,
                &format!("/api/v1/movies/{id}/subtitles/{sid}"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{reply}");
        assert_eq!(reply["code"], "library_root_unavailable", "{reply}");
        let detail = reply["detail"].as_str().unwrap_or_default();
        assert!(detail.contains("is empty"), "{detail}");

        let (_, reply) = lib
            .app
            .owner(Method::GET, &format!("/api/v1/movies/{id}/subtitles"), None)
            .await;
        assert_eq!(listed(&reply).len(), 1, "{reply}");
        if with_bin {
            assert!(std::fs::read_dir(bin.path()).unwrap().next().is_none());
        }
    }
}

#[tokio::test]
async fn deleting_an_episode_subtitle_fails_when_the_root_folder_is_missing_or_empty() {
    let server = MockServer::start().await;
    let app = App::new(&server).await;
    let seed = seed_show(&app).await;
    db::subtitles::insert_provider(
        &app.state.db,
        db::subtitles::Downloaded {
            target: db::subtitles::Target::EpisodeFile(seed.file_id as i32),
            language: "en".into(),
            kind: unseenarr_core::subtitle::Kind::Normal,
            relative_path: format!("Season 1/{EPISODE_BASE}.en.srt"),
            provider: "opensubtitles".into(),
            provider_id: "1".into(),
            score: 95,
        },
    )
    .await
    .unwrap();
    let sid = db::subtitles::find_for_episode_file(
        &app.state.db,
        seed.file_id as i32,
        "en",
        unseenarr_core::subtitle::Kind::Normal,
    )
    .await
    .unwrap()
    .unwrap()
    .id;
    let bin = tempfile::tempdir().unwrap();

    for with_bin in [false, true] {
        if with_bin {
            db::settings::set_string(
                &app.state.db,
                "recycle_bin.path",
                &bin.path().to_string_lossy(),
            )
            .await
            .unwrap();
        }
        let _ = fs::remove_dir_all(seed._dir.path());
        let (status, reply) = app
            .owner(
                Method::DELETE,
                &format!("/api/v1/shows/{}/subtitles/{sid}", seed.show_id),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{reply}");
        assert_eq!(reply["code"], "library_root_unavailable", "{reply}");
        assert_eq!(reply["title"], "Library root folder is not available");
        let detail = reply["detail"].as_str().unwrap_or_default();
        assert!(detail.contains("root folder"), "{detail}");

        fs::create_dir_all(seed._dir.path()).unwrap();
        let (status, reply) = app
            .owner(
                Method::DELETE,
                &format!("/api/v1/shows/{}/subtitles/{sid}", seed.show_id),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{reply}");
        assert_eq!(reply["code"], "library_root_unavailable", "{reply}");
        let detail = reply["detail"].as_str().unwrap_or_default();
        assert!(detail.contains("is empty"), "{detail}");

        let (_, reply) = app
            .owner(
                Method::GET,
                &format!("/api/v1/shows/{}/subtitles", seed.show_id),
                None,
            )
            .await;
        assert_eq!(listed(&reply).len(), 1, "{reply}");
        if with_bin {
            assert!(std::fs::read_dir(bin.path()).unwrap().next().is_none());
        }
    }
}

#[tokio::test]
async fn episode_subtitles_outside_the_show_folder_are_refused_with_a_clear_message() {
    let server = MockServer::start().await;
    let app = App::new(&server).await;
    let seed = seed_show(&app).await;
    let mut row: episode_files::ActiveModel =
        episode_files::Entity::find_by_id(seed.file_id as i32)
            .one(&app.state.db)
            .await
            .unwrap()
            .unwrap()
            .into();
    row.relative_path = Set("../outside.mkv".into());
    row.update(&app.state.db).await.unwrap();
    let phrase = "subtitles are not managed for files outside the show folder";

    let (status, reply) = app
        .owner(
            Method::GET,
            &format!(
                "/api/v1/shows/{}/files/{}/subtitles/search?language=en",
                seed.show_id, seed.file_id
            ),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "subtitles_outside_show_folder", "{reply}");
    assert!(reply.to_string().to_lowercase().contains(phrase), "{reply}");

    let (status, reply) = app
        .owner(
            Method::POST,
            &format!(
                "/api/v1/shows/{}/files/{}/subtitles/download",
                seed.show_id, seed.file_id
            ),
            Some(json!({ "providerId": "90001", "language": "en", "kind": "normal" })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "subtitles_outside_show_folder", "{reply}");
    assert!(reply.to_string().to_lowercase().contains(phrase), "{reply}");
}

#[tokio::test]
async fn movie_subtitles_outside_the_movie_folder_are_refused_and_deleted_safely() {
    let server = MockServer::start().await;
    let lib = library(&server, &[VIDEO]).await;
    let id = adopt(&lib).await;
    let fid = movie_file_id(&lib, id).await;
    let second_root = tempfile::tempdir().unwrap();
    let folder = second_root.path().join("The Matrix (1999)");
    fs::create_dir_all(&folder).unwrap();
    let video = folder.join("uhd.mkv");
    fs::write(&video, "video").unwrap();
    let subtitle = folder.join("uhd.en.srt");
    fs::write(&subtitle, "english").unwrap();
    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            "/api/v1/root-folders",
            Some(json!({ "path": second_root.path().to_str().unwrap() })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    let mut row: db::entities::movie_files::ActiveModel =
        db::entities::movie_files::Entity::find_by_id(fid as i32)
            .one(&lib.app.state.db)
            .await
            .unwrap()
            .unwrap()
            .into();
    row.relative_path = Set(video.to_string_lossy().to_string());
    row.update(&lib.app.state.db).await.unwrap();
    db::subtitles::record_external(
        &lib.app.state.db,
        db::subtitles::Target::MovieFile(fid as i32),
        &[db::subtitles::Found {
            language: "en".into(),
            kind: unseenarr_core::subtitle::Kind::Normal,
            relative_path: subtitle.to_string_lossy().to_string(),
        }],
    )
    .await
    .unwrap();
    opensubtitles_settings(&lib).await;

    let search = format!("/api/v1/movies/{id}/files/{fid}/subtitles/search?language=en");
    let (status, reply) = lib.app.owner(Method::GET, &search, None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "subtitles_outside_movie_folder", "{reply}");
    assert!(
        reply
            .to_string()
            .to_lowercase()
            .contains("outside the movie folder"),
        "{reply}"
    );

    let download = format!("/api/v1/movies/{id}/files/{fid}/subtitles/download");
    let (status, reply) = lib
        .app
        .owner(
            Method::POST,
            &download,
            Some(json!({ "providerId": "90001", "language": "en", "kind": "normal" })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "subtitles_outside_movie_folder", "{reply}");
    assert_eq!(downloads_requested(&server).await, 0);
    let requests = server.received_requests().await.unwrap_or_default();
    assert!(
        requests
            .iter()
            .all(|request| request.url.path() != "/subtitles"),
        "no provider search may run for a file outside the movie folder"
    );

    let rows = db::subtitles::of_movie(&lib.app.state.db, id as i32)
        .await
        .unwrap();
    let sid = rows[0].id;
    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("/api/v1/movies/{id}/subtitles/{sid}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    assert!(!subtitle.exists());
    assert!(
        db::subtitles::of_movie(&lib.app.state.db, id as i32)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn deleting_a_movie_subtitle_with_an_unsafe_path_is_a_conflict() {
    let server = MockServer::start().await;
    let lib = library(&server, &[VIDEO]).await;
    let id = adopt(&lib).await;
    let fid = movie_file_id(&lib, id).await;
    let outside = lib._dir.path().join("escape.srt");
    fs::write(&outside, "outside").unwrap();
    db::subtitles::record_external(
        &lib.app.state.db,
        db::subtitles::Target::MovieFile(fid as i32),
        &[db::subtitles::Found {
            language: "en".into(),
            kind: unseenarr_core::subtitle::Kind::Normal,
            relative_path: "../escape.srt".into(),
        }],
    )
    .await
    .unwrap();
    let rows = db::subtitles::of_movie(&lib.app.state.db, id as i32)
        .await
        .unwrap();
    let sid = rows[0].id;

    let (status, reply) = lib
        .app
        .owner(
            Method::DELETE,
            &format!("/api/v1/movies/{id}/subtitles/{sid}"),
            None,
        )
        .await;

    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "file_outside_library", "{reply}");
    assert!(outside.exists());
    assert_eq!(
        db::subtitles::of_movie(&lib.app.state.db, id as i32)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn an_episode_file_gets_its_wanted_subtitles_from_the_automatic_fetch() {
    let server = MockServer::start().await;
    let app = App::new(&server).await;
    let seed = seed_show(&app).await;

    let (status, created) = app
        .owner(
            Method::POST,
            "/api/v1/language-profiles",
            Some(json!({
                "name": "English and Portuguese",
                "items": [
                    { "language": "en", "kind": "normal" },
                    { "language": "pt-BR", "kind": "normal" },
                ],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let pid = created["id"].as_i64().unwrap();
    let (status, reply) = app
        .owner(
            Method::PUT,
            &format!("/api/v1/shows/{}/language-profile", seed.show_id),
            Some(json!({ "languageProfileId": pid })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    provider_settings(&app).await;
    mount_opensubtitles(&server, DOWNLOAD, &[90001, 90004]).await;

    let fetch = api::subtitles::fetch_show(&app.state, seed.show_id as i32)
        .await
        .unwrap();
    assert_eq!(fetch.downloaded, 2);
    assert_eq!(fetch.failed, 0);

    // The provider was asked for this episode, not just this show.
    let requests = server.received_requests().await.unwrap();
    let search = requests
        .iter()
        .find(|r| r.method == wiremock::http::Method::GET && r.url.path() == "/subtitles")
        .expect("a subtitle search");
    let pairs: Vec<(String, String)> = search
        .url
        .query_pairs()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    assert!(
        pairs.contains(&("type".into(), "episode".into())),
        "{pairs:?}"
    );
    assert!(
        pairs.contains(&("season_number".into(), "1".into())),
        "{pairs:?}"
    );
    assert!(
        pairs.contains(&("episode_number".into(), "1".into())),
        "{pairs:?}"
    );

    // Both files landed next to the episode file and are recorded on it.
    for name in [
        format!("{EPISODE_BASE}.en.srt"),
        format!("{EPISODE_BASE}.pt-BR.srt"),
    ] {
        assert!(seed.season_dir.join(&name).exists(), "{name}");
    }
    let rows = db::subtitles::of_show(&app.state.db, seed.show_id as i32)
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert!(
        rows.iter()
            .all(|r| r.provider.as_deref() == Some("opensubtitles"))
    );
    let library_id = db::libraries::default_id(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    let events = db::events::list(&app.state.db).await.unwrap();
    let downloaded: Vec<_> = events
        .iter()
        .filter(|event| event.kind == "subtitle.downloaded")
        .collect();
    assert_eq!(downloaded.len(), 2, "{downloaded:?}");
    assert!(
        downloaded.iter().all(|event| {
            event.payload["libraryId"] == json!(library_id)
                && event.payload["showId"] == json!(seed.show_id)
        }),
        "{downloaded:?}"
    );

    // Nothing is wanted any more.
    let fetch = api::subtitles::fetch_show(&app.state, seed.show_id as i32)
        .await
        .unwrap();
    assert_eq!(fetch.downloaded, 0);
}

#[tokio::test]
async fn the_episode_subtitle_fetch_skips_a_show_on_an_unavailable_root() {
    let server = MockServer::start().await;
    let app = App::new(&server).await;
    let good = seed_show_with_ids(&app, 78804, 1399).await;
    let bad = seed_show_with_ids(&app, 78805, 1400).await;

    let (status, created) = app
        .owner(
            Method::POST,
            "/api/v1/language-profiles",
            Some(json!({
                "name": "English and Portuguese",
                "items": [
                    { "language": "en", "kind": "normal" },
                    { "language": "pt-BR", "kind": "normal" },
                ],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let pid = created["id"].as_i64().unwrap();
    for show_id in [good.show_id, bad.show_id] {
        let (status, reply) = app
            .owner(
                Method::PUT,
                &format!("/api/v1/shows/{show_id}/language-profile"),
                Some(json!({ "languageProfileId": pid })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{reply}");
    }
    provider_settings(&app).await;
    mount_opensubtitles(&server, DOWNLOAD, &[90001, 90004]).await;
    fs::remove_dir_all(bad._dir.path()).unwrap();

    let fetch = api::subtitles::fetch_wanted(&app.state).await.unwrap();

    assert_eq!((fetch.downloaded, fetch.failed), (2, 0));
    let good_rows = db::subtitles::of_show(&app.state.db, good.show_id as i32)
        .await
        .unwrap();
    assert_eq!(good_rows.len(), 2);
    let bad_rows = db::subtitles::of_show(&app.state.db, bad.show_id as i32)
        .await
        .unwrap();
    assert!(bad_rows.is_empty());
}
