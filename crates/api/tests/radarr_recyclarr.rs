//! Integration tests for the Radarr v3 `/customformat` compatibility routes
//! used by Recyclarr (issue #135, docs/14-compatibility.md section D).

use std::path::PathBuf;

use api::{AppState, router};
use arr_compat::radarr::RADARR_VERSION;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, Set};
use db::entities::{quality_profiles, role_permissions, roles, user_roles};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

const HOST: &str = "unseenarr.test";
const ORIGIN: &str = "http://unseenarr.test";
const PASSWORD: &str = "correct horse";
const BASE: &str = "/radarr/api/v3/customformat";

struct Reply {
    status: StatusCode,
    cookies: Vec<String>,
    body: Value,
}

impl Reply {
    fn session_pair(&self) -> String {
        self.cookies
            .iter()
            .find(|cookie| cookie.contains("session_token="))
            .expect("a session cookie")
            .split(';')
            .next()
            .unwrap()
            .to_owned()
    }
}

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
        let router = router(state.clone());
        let mut app = Self {
            router,
            state,
            owner: String::new(),
            _dir: dir,
        };
        let setup_path = format!("{}/api/v1/setup", app.state.base_path);
        let setup = json!({
            "name": "Owner",
            "email": "owner@example.com",
            "password": PASSWORD,
        });
        let reply = app
            .send(
                Request::post(&setup_path)
                    .header(header::HOST, HOST)
                    .header(header::ORIGIN, ORIGIN)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(setup.to_string()))
                    .unwrap(),
            )
            .await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
        app.owner = reply.session_pair();
        app
    }

    async fn send(&self, request: Request<Body>) -> Reply {
        let response = self.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let cookies = response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|value| value.to_str().unwrap().to_owned())
            .collect();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        Reply {
            status,
            cookies,
            body,
        }
    }

    async fn member(&self, email: &str, permissions: &[&str]) -> String {
        self.state.policy.admit_next_signup(email);
        let body = json!({ "name": "Member", "email": email, "password": PASSWORD });
        let reply = self
            .send(
                Request::post(format!("{}/api/auth/sign-up/email", self.state.base_path))
                    .header(header::HOST, HOST)
                    .header(header::ORIGIN, ORIGIN)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let user_id = reply.body["user"]["id"].as_str().unwrap().to_owned();
        let cookie = reply.session_pair();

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
            user_id: Set(user_id),
            role_id: Set(role.id),
            all_libraries: Set(true),
        }
        .insert(&self.state.db)
        .await
        .unwrap();

        cookie
    }

    async fn create_key(&self, cookie: &str, permissions: &[&str]) -> String {
        let body = json!({ "name": "Recyclarr", "permissions": permissions });
        let reply = self
            .send(
                Request::post(format!("{}/api/v1/me/api-keys", self.state.base_path))
                    .header(header::HOST, HOST)
                    .header(header::COOKIE, cookie)
                    .header(header::ORIGIN, ORIGIN)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
        reply.body["key"].as_str().unwrap().to_owned()
    }

    async fn call(
        &self,
        method: Method,
        uri: &str,
        key: Option<&str>,
        body: Option<Value>,
    ) -> Reply {
        let mut builder = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, HOST);
        if let Some(key) = key {
            builder = builder.header("X-Api-Key", key);
        }
        let request = match body {
            Some(body) => builder
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
            None => builder.body(Body::empty()).unwrap(),
        };
        self.send(request).await
    }
}

struct SchemaChecker {
    document: Value,
}

impl SchemaChecker {
    fn pinned() -> Self {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/radarr")
            .join(format!("openapi-{RADARR_VERSION}.json"));
        let text = std::fs::read_to_string(path).expect("pinned Radarr OpenAPI document");
        let document: Value = serde_json::from_str(&text).expect("valid JSON");
        Self { document }
    }

    fn schema(&self, name: &str) -> &Value {
        &self.document["components"]["schemas"][name]
    }

    fn assert_valid(&self, name: &str, value: &Value) {
        let mut problems = Vec::new();
        assert!(
            !self.schema(name).is_null(),
            "pinned schema missing component {name}"
        );
        self.check(self.schema(name), value, name, &mut problems);
        assert!(problems.is_empty(), "{name}: {problems:#?}");
    }

    fn check(&self, schema: &Value, value: &Value, path: &str, problems: &mut Vec<String>) {
        if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
            let name = reference.rsplit('/').next().expect("ref name");
            return self.check(self.schema(name), value, path, problems);
        }
        if value.is_null() {
            // Radarr sends `quality: null` on a group item.
            let group_quality = path.ends_with(".quality") && path.contains(".items[");
            if schema["nullable"] != true && !group_quality {
                problems.push(format!("{path}: null where schema is not nullable"));
            }
            return;
        }
        if let Some(allowed) = schema.get("enum").and_then(Value::as_array) {
            if !allowed.contains(value) {
                problems.push(format!("{path}: {value} is not one of {allowed:?}"));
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
            problems.push(format!(
                "{path}: {value} does not match {kind:?} {format:?}"
            ));
            return;
        }
        match (kind, value) {
            (Some("array"), Value::Array(items)) => {
                for (index, item) in items.iter().enumerate() {
                    self.check(
                        &schema["items"],
                        item,
                        &format!("{path}[{index}]"),
                        problems,
                    );
                }
            }
            (Some("object"), Value::Object(map)) => {
                let properties = schema["properties"]
                    .as_object()
                    .cloned()
                    .unwrap_or_default();
                for (key, sub) in &properties {
                    match map.get(key) {
                        None => problems.push(format!("{path}.{key}: missing")),
                        Some(inner) => self.check(sub, inner, &format!("{path}.{key}"), problems),
                    }
                }
                if schema["additionalProperties"] == false {
                    for key in map.keys().filter(|key| !properties.contains_key(*key)) {
                        problems.push(format!("{path}.{key}: not in schema"));
                    }
                }
            }
            _ => {}
        }
    }
}

fn recyclarr_format(name: &str, resolution: i64) -> Value {
    json!({
        "name": name,
        "includeCustomFormatWhenRenaming": false,
        "specifications": [
            {
                "name": "x265",
                "implementation": "ReleaseTitleSpecification",
                "negate": false,
                "required": true,
                "fields": [{ "name": "value", "value": "(?i)x265" }],
            },
            {
                "name": "1080p",
                "implementation": "ResolutionSpecification",
                "negate": false,
                "required": false,
                "fields": [{ "name": "value", "value": resolution }],
            },
        ],
    })
}

#[tokio::test]
async fn customformat_crud_round_trips_matches_schema_and_enforces_permission() {
    let app = App::new().await;
    let schema = SchemaChecker::pinned();
    let read_cookie = app.member("read@example.com", &["profiles:read"]).await;
    let read_key = app.create_key(&read_cookie, &["profiles:read"]).await;
    let settings_cookie = app.member("settings@example.com", &["settings:read"]).await;
    let settings_key = app.create_key(&settings_cookie, &["settings:read"]).await;
    let manage_cookie = app
        .member("manage@example.com", &["profiles:read", "profiles:manage"])
        .await;
    let manage_key = app
        .create_key(&manage_cookie, &["profiles:read", "profiles:manage"])
        .await;

    let anonymous = app.call(Method::GET, BASE, None, None).await;
    assert_eq!(anonymous.status, StatusCode::UNAUTHORIZED);

    let wrong = app.call(Method::GET, BASE, Some(&settings_key), None).await;
    assert_eq!(wrong.status, StatusCode::FORBIDDEN);
    assert_eq!(wrong.body["requiredPermission"], "profiles:read");

    let read_only = app
        .call(
            Method::POST,
            BASE,
            Some(&read_key),
            Some(recyclarr_format("x265", 1080)),
        )
        .await;
    assert_eq!(read_only.status, StatusCode::FORBIDDEN);
    assert_eq!(read_only.body["requiredPermission"], "profiles:manage");

    let created = app
        .call(
            Method::POST,
            BASE,
            Some(&manage_key),
            Some(recyclarr_format("x265", 1080)),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    schema.assert_valid("CustomFormatResource", &created.body);
    let id = created.body["id"].as_i64().unwrap();
    assert!(id > 0);
    assert_eq!(created.body["name"], "x265");

    let list = app.call(Method::GET, BASE, Some(&read_key), None).await;
    assert_eq!(list.status, StatusCode::OK);
    let entries = list.body.as_array().unwrap();
    for entry in entries {
        schema.assert_valid("CustomFormatResource", entry);
    }
    let found = entries.iter().find(|entry| entry["id"] == id).unwrap();
    assert_eq!(found["name"], "x265");
    let specs = found["specifications"].as_array().unwrap();
    assert_eq!(specs.len(), 2);
    assert_eq!(specs[0]["implementation"], "ReleaseTitleSpecification");
    assert_eq!(specs[0]["fields"][0]["value"], "(?i)x265");
    assert_eq!(specs[1]["fields"][0]["value"], 1080);

    let mut renamed = recyclarr_format("x265 HD", 2160);
    renamed["id"] = json!(id);
    let updated = app
        .call(
            Method::PUT,
            &format!("{BASE}/{id}"),
            Some(&manage_key),
            Some(renamed.clone()),
        )
        .await;
    assert_eq!(updated.status, StatusCode::ACCEPTED, "{}", updated.body);
    schema.assert_valid("CustomFormatResource", &updated.body);
    let list = app.call(Method::GET, BASE, Some(&read_key), None).await;
    let found = list
        .body
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == id)
        .unwrap()
        .clone();
    assert_eq!(found["name"], "x265 HD");
    assert_eq!(found["specifications"][1]["fields"][0]["value"], 2160);

    let missing = app
        .call(
            Method::PUT,
            &format!("{BASE}/999999"),
            Some(&manage_key),
            Some(renamed),
        )
        .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);

    let duplicate = app
        .call(
            Method::POST,
            BASE,
            Some(&manage_key),
            Some(recyclarr_format("x265 HD", 1080)),
        )
        .await;
    assert_eq!(
        duplicate.status,
        StatusCode::BAD_REQUEST,
        "{}",
        duplicate.body
    );
    let failures = duplicate.body.as_array().expect("validation array");
    assert!(!failures.is_empty());
    assert!(failures[0].get("severity").is_some());
    assert!(failures[0].get("errorCode").is_some());

    let deleted = app
        .call(
            Method::DELETE,
            &format!("{BASE}/{id}"),
            Some(&manage_key),
            None,
        )
        .await;
    assert_eq!(deleted.status, StatusCode::OK);
    let list = app.call(Method::GET, BASE, Some(&read_key), None).await;
    assert!(
        !list
            .body
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["id"] == id)
    );
    let again = app
        .call(
            Method::DELETE,
            &format!("{BASE}/{id}"),
            Some(&manage_key),
            None,
        )
        .await;
    assert_eq!(again.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn customformat_with_legacy_fields_map_is_read_back_as_radarr_fields() {
    let app = App::new().await;
    let cookie = app.member("read@example.com", &["profiles:read"]).await;
    let key = app.create_key(&cookie, &["profiles:read"]).await;
    db::custom_formats::create(
        &app.state.db,
        db::custom_formats::Values {
            media_kind: "movie".to_owned(),
            name: "legacy".to_owned(),
            include_when_renaming: false,
            specifications: json!([{
                "name": "res",
                "implementation": "ResolutionSpecification",
                "negate": false,
                "required": false,
                "fields": { "value": 1080 },
            }]),
            trash_id: None,
            trash_synced: false,
        },
    )
    .await
    .unwrap();

    let list = app.call(Method::GET, BASE, Some(&key), None).await;
    assert_eq!(list.status, StatusCode::OK);
    let fields = &list.body[0]["specifications"][0]["fields"];
    assert_eq!(fields[0]["name"], "value");
    assert_eq!(fields[0]["value"], 1080);
}

#[tokio::test]
async fn customformat_put_without_rename_flag_keeps_stored_value() {
    let app = App::new().await;
    let cookie = app
        .member("manage@example.com", &["profiles:read", "profiles:manage"])
        .await;
    let key = app
        .create_key(&cookie, &["profiles:read", "profiles:manage"])
        .await;
    let mut body = recyclarr_format("keep", 1080);
    body["includeCustomFormatWhenRenaming"] = json!(true);
    let created = app.call(Method::POST, BASE, Some(&key), Some(body)).await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let id = created.body["id"].as_i64().unwrap();

    let mut update = recyclarr_format("keep", 1080);
    update
        .as_object_mut()
        .unwrap()
        .remove("includeCustomFormatWhenRenaming");
    let path = format!("{BASE}/{id}");
    let put = app.call(Method::PUT, &path, Some(&key), Some(update)).await;
    assert_eq!(put.status, StatusCode::ACCEPTED, "{}", put.body);

    let list = app.call(Method::GET, BASE, Some(&key), None).await;
    assert_eq!(list.body[0]["includeCustomFormatWhenRenaming"], true);
}

#[tokio::test]
async fn customformat_post_with_invalid_specification_is_a_validation_error() {
    let app = App::new().await;
    let cookie = app
        .member("manage@example.com", &["profiles:read", "profiles:manage"])
        .await;
    let key = app
        .create_key(&cookie, &["profiles:read", "profiles:manage"])
        .await;
    let body = json!({
        "name": "broken",
        "includeCustomFormatWhenRenaming": false,
        "specifications": [{
            "name": "bad",
            "implementation": "ReleaseTitleSpecification",
            "negate": false,
            "required": false,
            "fields": [{ "name": "value", "value": "(" }],
        }],
    });
    let reply = app.call(Method::POST, BASE, Some(&key), Some(body)).await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.body);
    assert!(reply.body.is_array(), "{}", reply.body);
    assert!(reply.body[0]["errorMessage"].is_string());
}

const PROFILES: &str = "/radarr/api/v3/qualityprofile";

fn recyclarr_profile(name: &str, cutoff_format_score: i64, format: i64) -> Value {
    json!({
        "name": name,
        "upgradeAllowed": true,
        "cutoff": 1000,
        "items": [
            { "quality": { "id": 5, "name": "x", "source": "unknown", "resolution": 0, "modifier": "none" }, "items": [], "allowed": false },
            {
                "id": 1000,
                "name": "WEB 1080p",
                "quality": null,
                "items": [
                    { "quality": { "id": 15, "name": "x", "source": "unknown", "resolution": 0, "modifier": "none" }, "items": [], "allowed": true },
                    { "quality": { "id": 3, "name": "x", "source": "unknown", "resolution": 0, "modifier": "none" }, "items": [], "allowed": true },
                ],
                "allowed": true,
            },
            { "quality": { "id": 7, "name": "x", "source": "unknown", "resolution": 0, "modifier": "none" }, "items": [], "allowed": true },
        ],
        "language": { "id": 1, "name": "English" },
        "minFormatScore": 0,
        "cutoffFormatScore": cutoff_format_score,
        "minUpgradeFormatScore": 1,
        "formatItems": [{ "format": format, "name": "x265", "score": 100 }],
    })
}

#[tokio::test]
async fn qualityprofile_schema_contains_every_quality_and_custom_format() {
    let app = App::new().await;
    let schema = SchemaChecker::pinned();
    let manage_cookie = app
        .member("manage@example.com", &["profiles:read", "profiles:manage"])
        .await;
    let manage_key = app
        .create_key(&manage_cookie, &["profiles:read", "profiles:manage"])
        .await;
    let read_cookie = app.member("read@example.com", &["profiles:read"]).await;
    let read_key = app.create_key(&read_cookie, &["profiles:read"]).await;

    let format = app
        .call(
            Method::POST,
            BASE,
            Some(&manage_key),
            Some(recyclarr_format("x265", 1080)),
        )
        .await;
    assert_eq!(format.status, StatusCode::CREATED, "{}", format.body);
    let format_id = format.body["id"].as_i64().unwrap();

    let reply = app
        .call(
            Method::GET,
            &format!("{PROFILES}/schema"),
            Some(&read_key),
            None,
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    schema.assert_valid("QualityProfileResource", &reply.body);
    let items = reply.body["items"].as_array().unwrap();
    assert_eq!(items.len(), unseenarr_core::quality::Quality::ALL.len());
    for quality in unseenarr_core::quality::Quality::ALL {
        let id = i64::from(quality.id());
        let count = items
            .iter()
            .filter(|item| item["quality"]["id"] == id)
            .count();
        assert_eq!(count, 1, "quality {id}");
    }
    assert!(items.iter().any(|item| item["quality"]["id"] == 7));
    let format_items = reply.body["formatItems"].as_array().unwrap();
    assert!(format_items.iter().any(|item| item["format"] == format_id));
    assert_eq!(reply.body["language"]["id"], -1);
}

#[tokio::test]
async fn qualityprofile_post_put_round_trips_and_enforces_permission() {
    let app = App::new().await;
    let schema = SchemaChecker::pinned();
    let read_cookie = app.member("read@example.com", &["profiles:read"]).await;
    let read_key = app.create_key(&read_cookie, &["profiles:read"]).await;
    let manage_cookie = app
        .member("manage@example.com", &["profiles:read", "profiles:manage"])
        .await;
    let manage_key = app
        .create_key(&manage_cookie, &["profiles:read", "profiles:manage"])
        .await;

    let format = app
        .call(
            Method::POST,
            BASE,
            Some(&manage_key),
            Some(recyclarr_format("x265", 1080)),
        )
        .await;
    assert_eq!(format.status, StatusCode::CREATED, "{}", format.body);
    let format_id = format.body["id"].as_i64().unwrap();
    let body = recyclarr_profile("Recyclarr 1080p", 10000, format_id);

    let anonymous = app
        .call(Method::POST, PROFILES, None, Some(body.clone()))
        .await;
    assert_eq!(anonymous.status, StatusCode::UNAUTHORIZED);
    let read_only = app
        .call(Method::POST, PROFILES, Some(&read_key), Some(body.clone()))
        .await;
    assert_eq!(read_only.status, StatusCode::FORBIDDEN);
    assert_eq!(read_only.body["requiredPermission"], "profiles:manage");

    let created = app
        .call(
            Method::POST,
            PROFILES,
            Some(&manage_key),
            Some(body.clone()),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    schema.assert_valid("QualityProfileResource", &created.body);
    let id = created.body["id"].as_i64().unwrap();

    let list = app.call(Method::GET, PROFILES, Some(&read_key), None).await;
    assert_eq!(list.status, StatusCode::OK);
    let found = list
        .body
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == id)
        .expect("created profile listed")
        .clone();
    schema.assert_valid("QualityProfileResource", &found);
    assert_eq!(found["language"]["id"], 1);
    assert_eq!(found["cutoffFormatScore"], 10000);
    let scored = found["formatItems"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["format"] == format_id)
        .unwrap();
    assert_eq!(scored["score"], 100);

    let mut changed = recyclarr_profile("Recyclarr 1080p", 0, format_id);
    changed["id"] = json!(id);
    let updated = app
        .call(
            Method::PUT,
            &format!("{PROFILES}/{id}"),
            Some(&manage_key),
            Some(changed.clone()),
        )
        .await;
    assert_eq!(updated.status, StatusCode::ACCEPTED, "{}", updated.body);
    schema.assert_valid("QualityProfileResource", &updated.body);
    assert_eq!(updated.body["cutoffFormatScore"], 0);

    let missing = app
        .call(
            Method::PUT,
            &format!("{PROFILES}/999999"),
            Some(&manage_key),
            Some(changed),
        )
        .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);

    let duplicate = app
        .call(Method::POST, PROFILES, Some(&manage_key), Some(body))
        .await;
    assert_eq!(
        duplicate.status,
        StatusCode::BAD_REQUEST,
        "{}",
        duplicate.body
    );
    let failures = duplicate.body.as_array().expect("validation array");
    assert!(!failures.is_empty());
    assert!(failures[0].get("errorCode").is_some());
}

const DEFINITIONS: &str = "/radarr/api/v3/qualitydefinition";

fn sorted_keys(value: &Value) -> Vec<String> {
    let mut keys: Vec<String> = value.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    keys
}

#[tokio::test]
async fn qualitydefinition_lists_all_qualities_matches_schema_and_enforces_permission() {
    let app = App::new().await;
    let schema = SchemaChecker::pinned();
    let settings_cookie = app.member("settings@example.com", &["settings:read"]).await;
    let settings_key = app.create_key(&settings_cookie, &["settings:read"]).await;
    let read_cookie = app.member("read@example.com", &["profiles:read"]).await;
    let read_key = app.create_key(&read_cookie, &["profiles:read"]).await;

    let wrong = app
        .call(Method::GET, DEFINITIONS, Some(&settings_key), None)
        .await;
    assert_eq!(wrong.status, StatusCode::FORBIDDEN);
    assert_eq!(wrong.body["requiredPermission"], "profiles:read");

    let list = app
        .call(Method::GET, DEFINITIONS, Some(&read_key), None)
        .await;
    assert_eq!(list.status, StatusCode::OK, "{}", list.body);
    let entries = list.body.as_array().unwrap();
    assert_eq!(entries.len(), unseenarr_core::quality::Quality::ALL.len());
    for entry in entries {
        schema.assert_valid("QualityDefinitionResource", entry);
    }

    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/radarr/qualitydefinition.json");
    let recorded: Value =
        serde_json::from_str(&std::fs::read_to_string(path).expect("recorded fixture")).unwrap();
    assert_eq!(sorted_keys(&entries[0]), sorted_keys(&recorded[0]));

    assert_eq!(entries[0]["quality"]["id"], 0);
    assert_eq!(entries[0]["weight"], 1);
    for (index, entry) in entries.iter().enumerate() {
        assert_eq!(entry["id"], index + 1);
    }
}

#[tokio::test]
async fn qualitydefinition_update_applies_sizes_and_enforces_permission() {
    let app = App::new().await;
    let read_cookie = app.member("read@example.com", &["profiles:read"]).await;
    let read_key = app.create_key(&read_cookie, &["profiles:read"]).await;
    let manage_cookie = app
        .member("manage@example.com", &["profiles:read", "profiles:manage"])
        .await;
    let manage_key = app
        .create_key(&manage_cookie, &["profiles:read", "profiles:manage"])
        .await;
    let update = format!("{DEFINITIONS}/update");
    let body = json!([{
        "quality": { "id": 7 },
        "minSize": 10.5,
        "maxSize": 33.5,
        "preferredSize": 20.5,
    }]);

    let denied = app
        .call(Method::PUT, &update, Some(&read_key), Some(body.clone()))
        .await;
    assert_eq!(denied.status, StatusCode::FORBIDDEN);
    assert_eq!(denied.body["requiredPermission"], "profiles:manage");

    let check = |reply: &Reply| {
        let entry = reply
            .body
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["quality"]["id"] == 7)
            .expect("quality 7 listed")
            .clone();
        assert_eq!(entry["minSize"], 10.5);
        assert_eq!(entry["maxSize"], 33.5);
        assert_eq!(entry["preferredSize"], 20.5);
    };
    for _ in 0..2 {
        let put = app
            .call(Method::PUT, &update, Some(&manage_key), Some(body.clone()))
            .await;
        assert_eq!(put.status, StatusCode::OK, "{}", put.body);
        let list = app
            .call(Method::GET, DEFINITIONS, Some(&read_key), None)
            .await;
        assert_eq!(list.status, StatusCode::OK);
        check(&list);
    }

    let invalid = json!([{
        "quality": { "id": 7 },
        "minSize": 10.5,
        "maxSize": 5.0,
        "preferredSize": 7.0,
    }]);
    let reply = app
        .call(Method::PUT, &update, Some(&manage_key), Some(invalid))
        .await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.body);
    assert!(reply.body.is_array(), "{}", reply.body);
    assert!(reply.body[0]["errorMessage"].is_string());
}

#[tokio::test]
async fn qualitydefinition_update_validates_the_whole_request_before_writing() {
    let app = App::new().await;
    let manage_cookie = app
        .member("manage@example.com", &["profiles:read", "profiles:manage"])
        .await;
    let manage_key = app
        .create_key(&manage_cookie, &["profiles:read", "profiles:manage"])
        .await;
    let update = format!("{DEFINITIONS}/update");
    let before = app
        .call(Method::GET, DEFINITIONS, Some(&manage_key), None)
        .await;
    assert_eq!(before.status, StatusCode::OK);
    let entries = before.body.as_array().unwrap();
    let first_id = entries[0]["quality"]["id"].clone();
    let second_id = entries[1]["quality"]["id"].clone();

    let body = json!([{
        "quality": { "id": first_id },
        "minSize": 11.5,
        "maxSize": 44.5,
        "preferredSize": 22.5,
    }, {
        "quality": { "id": second_id },
        "minSize": 10.5,
        "maxSize": 5.0,
        "preferredSize": 7.0,
    }]);
    let reply = app
        .call(Method::PUT, &update, Some(&manage_key), Some(body))
        .await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.body);

    let after = app
        .call(Method::GET, DEFINITIONS, Some(&manage_key), None)
        .await;
    assert_eq!(after.status, StatusCode::OK);
    assert_eq!(
        after.body, before.body,
        "a rejected batch must write nothing"
    );
}

#[tokio::test]
async fn every_route_requires_its_permission() {
    let app = App::new().await;
    let cookie = app.member("none@example.com", &[]).await;
    let key = app.create_key(&cookie, &[]).await;
    let cases = [
        (Method::GET, "/customformat", "profiles:read"),
        (Method::GET, "/customformat/schema", "profiles:read"),
        (Method::GET, "/customformat/1", "profiles:read"),
        (Method::POST, "/customformat", "profiles:manage"),
        (Method::PUT, "/customformat/1", "profiles:manage"),
        (Method::DELETE, "/customformat/1", "profiles:manage"),
        (Method::GET, "/language", "profiles:read"),
        (Method::GET, "/qualityprofile/schema", "profiles:read"),
        (Method::GET, "/qualityprofile/1", "profiles:read"),
        (Method::POST, "/qualityprofile", "profiles:manage"),
        (Method::PUT, "/qualityprofile/1", "profiles:manage"),
        (Method::GET, "/qualitydefinition", "profiles:read"),
        (Method::PUT, "/qualitydefinition/update", "profiles:manage"),
    ];
    for (method, path, expected) in cases {
        let body = (method != Method::GET && method != Method::DELETE).then(|| json!({}));
        let reply = app
            .call(
                method.clone(),
                &format!("/radarr/api/v3{path}"),
                Some(&key),
                body,
            )
            .await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{method} {path}");
        assert_eq!(
            reply.body["requiredPermission"], expected,
            "{method} {path}"
        );
    }
}

#[tokio::test]
async fn customformat_schema_requires_profiles_read_and_returns_specifications() {
    let app = App::new().await;
    let unauthorized = app
        .call(
            Method::GET,
            "/radarr/api/v3/customformat/schema",
            None,
            None,
        )
        .await;
    assert_eq!(unauthorized.status, StatusCode::UNAUTHORIZED);
    let cookie = app.member("schema@example.com", &["profiles:read"]).await;
    let key = app.create_key(&cookie, &["profiles:read"]).await;
    let reply = app
        .call(
            Method::GET,
            "/radarr/api/v3/customformat/schema",
            Some(&key),
            None,
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK);
    assert!(reply.body.as_array().is_some_and(|specs| {
        specs
            .iter()
            .any(|spec| spec["implementation"] == "ReleaseTitle")
    }));
}

#[tokio::test]
async fn customformat_flags_survive_get_and_noop_put_and_bad_input_is_400() {
    let app = App::new().await;
    let cookie = app
        .member("manage@example.com", &["profiles:read", "profiles:manage"])
        .await;
    let key = app
        .create_key(&cookie, &["profiles:read", "profiles:manage"])
        .await;
    let body = json!({
        "name": "flags",
        "includeCustomFormatWhenRenaming": true,
        "specifications": [{
            "name": "x265",
            "implementation": "ReleaseTitleSpecification",
            "negate": true,
            "required": true,
            "fields": [{ "name": "value", "value": "(?i)x265" }],
        }],
    });
    let created = app.call(Method::POST, BASE, Some(&key), Some(body)).await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let id = created.body["id"].as_i64().unwrap();
    let path = format!("{BASE}/{id}");

    let check = |value: &Value| {
        assert_eq!(value["includeCustomFormatWhenRenaming"], true);
        assert_eq!(value["specifications"][0]["negate"], true);
        assert_eq!(value["specifications"][0]["required"], true);
    };
    let got = app.call(Method::GET, &path, Some(&key), None).await;
    assert_eq!(got.status, StatusCode::OK, "{}", got.body);
    check(&got.body);

    let put = app
        .call(Method::PUT, &path, Some(&key), Some(got.body.clone()))
        .await;
    assert_eq!(put.status, StatusCode::ACCEPTED, "{}", put.body);
    check(&put.body);
    let again = app.call(Method::GET, &path, Some(&key), None).await;
    check(&again.body);

    let missing = app
        .call(Method::GET, &format!("{BASE}/999999"), Some(&key), None)
        .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);

    let malformed = app
        .send(
            Request::post(BASE)
                .header(header::HOST, HOST)
                .header("X-Api-Key", key.as_str())
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("{not json"))
                .unwrap(),
        )
        .await;
    assert_eq!(malformed.status, StatusCode::BAD_REQUEST);

    let bad_id = app
        .call(
            Method::PUT,
            &format!("{BASE}/abc"),
            Some(&key),
            Some(recyclarr_format("x", 1)),
        )
        .await;
    assert_eq!(bad_id.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn qualityprofile_put_keeps_the_profiles_quality_sizes() {
    let app = App::new().await;
    let cookie = app
        .member("manage@example.com", &["profiles:read", "profiles:manage"])
        .await;
    let key = app
        .create_key(&cookie, &["profiles:read", "profiles:manage"])
        .await;
    let format = app
        .call(
            Method::POST,
            BASE,
            Some(&key),
            Some(recyclarr_format("x265", 1080)),
        )
        .await;
    assert_eq!(format.status, StatusCode::CREATED, "{}", format.body);
    let format_id = format.body["id"].as_i64().unwrap();
    let created = app
        .call(
            Method::POST,
            PROFILES,
            Some(&key),
            Some(recyclarr_profile("Sized", 10000, format_id)),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let id = created.body["id"].as_i64().unwrap();
    let sizes = json!([
        { "qualityId": 3, "minSize": 2.0, "preferredSize": 20.0, "maxSize": 50.0 }
    ]);
    let model = db::profiles::find(&app.state.db, id as i32)
        .await
        .unwrap()
        .expect("the created profile");
    let mut active: quality_profiles::ActiveModel = model.into();
    active.quality_sizes = Set(Some(sizes.clone()));
    active.update(&app.state.db).await.unwrap();

    let mut changed = recyclarr_profile("Sized", 0, format_id);
    changed["id"] = json!(id);
    let updated = app
        .call(
            Method::PUT,
            &format!("{PROFILES}/{id}"),
            Some(&key),
            Some(changed),
        )
        .await;
    assert_eq!(updated.status, StatusCode::ACCEPTED, "{}", updated.body);

    let stored = db::profiles::find(&app.state.db, id as i32)
        .await
        .unwrap()
        .expect("the profile still exists");
    assert_eq!(stored.quality_sizes, Some(sizes));
}

#[tokio::test]
async fn qualityprofile_get_by_id_returns_profile_or_404() {
    let app = App::new().await;
    let schema = SchemaChecker::pinned();
    let cookie = app
        .member("manage@example.com", &["profiles:read", "profiles:manage"])
        .await;
    let key = app
        .create_key(&cookie, &["profiles:read", "profiles:manage"])
        .await;
    let format = app
        .call(
            Method::POST,
            BASE,
            Some(&key),
            Some(recyclarr_format("x265", 1080)),
        )
        .await;
    let format_id = format.body["id"].as_i64().unwrap();
    let created = app
        .call(
            Method::POST,
            PROFILES,
            Some(&key),
            Some(recyclarr_profile("Single", 10000, format_id)),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let id = created.body["id"].as_i64().unwrap();

    let got = app
        .call(Method::GET, &format!("{PROFILES}/{id}"), Some(&key), None)
        .await;
    assert_eq!(got.status, StatusCode::OK, "{}", got.body);
    schema.assert_valid("QualityProfileResource", &got.body);
    assert_eq!(got.body["id"], id);
    assert_eq!(got.body["name"], "Single");

    let missing = app
        .call(Method::GET, &format!("{PROFILES}/999999"), Some(&key), None)
        .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn qualityprofile_by_id_hides_show_profiles_from_get_and_put() {
    let app = App::new().await;
    let cookie = app
        .member("manage@example.com", &["profiles:read", "profiles:manage"])
        .await;
    let key = app
        .create_key(&cookie, &["profiles:read", "profiles:manage"])
        .await;
    let show_format = db::custom_formats::create(
        &app.state.db,
        db::custom_formats::Values {
            media_kind: "show".to_owned(),
            name: "show format".to_owned(),
            include_when_renaming: false,
            specifications: json!([]),
            trash_id: None,
            trash_synced: false,
        },
    )
    .await
    .unwrap();
    let show_profile = db::profiles::create(
        &app.state.db,
        db::profiles::Values {
            name: "Show profile".to_owned(),
            media_kind: "show".to_owned(),
            upgrade_allowed: true,
            cutoff_quality_id: 7,
            items: json!([
                { "type": "quality", "qualityId": 7, "allowed": true }
            ]),
            language: "any".to_owned(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_format_score: 1,
            protocol_preference: None,
            quality_sizes: None,
            format_scores: vec![db::profiles::FormatScore {
                custom_format_id: show_format.id,
                score: 50,
            }],
        },
    )
    .await
    .unwrap();
    let movie_format = db::custom_formats::create(
        &app.state.db,
        db::custom_formats::Values {
            media_kind: "movie".to_owned(),
            name: "movie format".to_owned(),
            include_when_renaming: false,
            specifications: json!([]),
            trash_id: None,
            trash_synced: false,
        },
    )
    .await
    .unwrap();

    let got = app
        .call(
            Method::GET,
            &format!("{PROFILES}/{}", show_profile.id),
            Some(&key),
            None,
        )
        .await;
    assert_eq!(got.status, StatusCode::NOT_FOUND, "{}", got.body);

    let mut hijack = recyclarr_profile("Renamed", 0, i64::from(movie_format.id));
    hijack["id"] = json!(show_profile.id);
    let put = app
        .call(
            Method::PUT,
            &format!("{PROFILES}/{}", show_profile.id),
            Some(&key),
            Some(hijack),
        )
        .await;
    assert_eq!(put.status, StatusCode::NOT_FOUND, "{}", put.body);

    let stored = db::profiles::find(&app.state.db, show_profile.id)
        .await
        .unwrap()
        .expect("show profile kept");
    assert_eq!(stored.media_kind, db::profiles::SHOW);
    assert_eq!(stored.name, "Show profile");
    let scores = db::profiles::format_scores(&app.state.db, show_profile.id)
        .await
        .unwrap();
    let score = scores
        .iter()
        .find(|entry| entry.custom_format_id == show_format.id)
        .expect("show format score kept");
    assert_eq!(score.score, 50);
}

// The replay below emulates the decisions Recyclarr makes in one sync of
// custom formats, quality profiles and quality definitions. It is not a real
// Recyclarr run; it checks that a second pass finds nothing left to write.
const LANGUAGES: &str = "/radarr/api/v3/language";
const STATUS: &str = "/radarr/api/v3/system/status";
const REPLAY_FORMAT: &str = "Recyclarr Replay";
const REPLAY_PROFILE: &str = "Recyclarr Replay 1080p";
const UNLIMITED_MAX: f64 = 2000.0;
const UNLIMITED_PREFERRED: f64 = 1999.0;

fn replay_format() -> Value {
    json!({
        "name": REPLAY_FORMAT,
        "includeCustomFormatWhenRenaming": true,
        "specifications": [
            {
                "name": "Title",
                "implementation": "ReleaseTitleSpecification",
                "negate": false,
                "required": true,
                "fields": [{ "name": "value", "value": "replay" }],
            },
            {
                "name": "1080p",
                "implementation": "ResolutionSpecification",
                "negate": false,
                "required": true,
                "fields": [{ "name": "value", "value": 1080 }],
            },
        ],
    })
}

fn fields_by_name(spec: &Value) -> Vec<(String, Value)> {
    let mut fields: Vec<(String, Value)> = spec["fields"]
        .as_array()
        .map(|fields| {
            fields
                .iter()
                .map(|field| {
                    (
                        field["name"].as_str().unwrap_or("").to_owned(),
                        field["value"].clone(),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    fields.sort_by(|a, b| a.0.cmp(&b.0));
    fields
}

fn custom_format_equivalent(server: &Value, desired: &Value) -> bool {
    if server["name"] != desired["name"]
        || server["includeCustomFormatWhenRenaming"] != desired["includeCustomFormatWhenRenaming"]
    {
        return false;
    }
    let server_specs = server["specifications"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let desired_specs = desired["specifications"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    server_specs.len() == desired_specs.len()
        && desired_specs.iter().all(|want| {
            server_specs.iter().any(|have| {
                have["name"] == want["name"]
                    && have["implementation"] == want["implementation"]
                    && have["negate"] == want["negate"]
                    && have["required"] == want["required"]
                    && fields_by_name(have) == fields_by_name(want)
            })
        })
}

fn profile_equivalent(server: &Value, desired: &Value) -> bool {
    let scores = |profile: &Value| -> Vec<(i64, i64)> {
        let mut scores: Vec<(i64, i64)> = profile["formatItems"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .map(|item| {
                        (
                            item["format"].as_i64().unwrap(),
                            item["score"].as_i64().unwrap(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        scores.sort_unstable();
        scores
    };
    let allowed = |profile: &Value| -> Vec<(i64, bool)> {
        let mut allowed: Vec<(i64, bool)> = profile["items"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .map(|item| {
                        let id = item["quality"]["id"]
                            .as_i64()
                            .or_else(|| item["id"].as_i64())
                            .unwrap();
                        (id, item["allowed"].as_bool().unwrap())
                    })
                    .collect()
            })
            .unwrap_or_default();
        allowed.sort_unstable();
        allowed
    };
    [
        "name",
        "upgradeAllowed",
        "cutoff",
        "minFormatScore",
        "cutoffFormatScore",
        "minUpgradeFormatScore",
    ]
    .iter()
    .all(|key| server[*key] == desired[*key])
        && server["language"]["id"] == desired["language"]["id"]
        && scores(server) == scores(desired)
        && allowed(server) == allowed(desired)
}

fn size_differs(server: &Value, wanted: f64, limit: Option<f64>) -> bool {
    match (server.as_f64(), limit) {
        (None, Some(_)) => true,
        (Some(value), Some(limit)) if value >= limit => true,
        (Some(value), _) => (value - wanted).abs() > f64::EPSILON,
        (None, None) => true,
    }
}

fn definitions_changed(server: &[Value]) -> Vec<i64> {
    server
        .iter()
        .filter(|entry| entry["quality"]["id"] == 7)
        .filter(|entry| {
            size_differs(&entry["minSize"], 5.5, None)
                || size_differs(&entry["maxSize"], 30.5, Some(UNLIMITED_MAX))
                || size_differs(&entry["preferredSize"], 20.5, Some(UNLIMITED_PREFERRED))
        })
        .map(|entry| entry["quality"]["id"].as_i64().unwrap())
        .collect()
}

async fn get_ok(app: &App, uri: &str, key: &str) -> Value {
    let reply = app.call(Method::GET, uri, Some(key), None).await;
    assert_eq!(reply.status, StatusCode::OK, "GET {uri}: {}", reply.body);
    reply.body
}

async fn write_ok(app: &App, method: Method, uri: &str, key: &str, body: Value) -> Value {
    let reply = app.call(method.clone(), uri, Some(key), Some(body)).await;
    assert!(reply.status.is_success(), "{method} {uri}: {}", reply.body);
    reply.body
}

/// One emulated Recyclarr pass: returns the writes it made and the state read
/// back afterwards.
async fn sync_pass(app: &App, key: &str) -> (Vec<String>, Value) {
    let mut writes = Vec::new();

    get_ok(app, STATUS, key).await;
    let languages = get_ok(app, LANGUAGES, key).await;
    let english = languages
        .as_array()
        .unwrap()
        .iter()
        .find(|language| language["name"] == "English")
        .expect("English language")["id"]
        .clone();

    let custom_format_schema = get_ok(app, "/radarr/api/v3/customformat/schema", key).await;
    assert!(
        custom_format_schema
            .as_array()
            .is_some_and(|items| !items.is_empty())
    );
    let formats = get_ok(app, BASE, key).await;
    let desired_format = replay_format();
    match formats
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["name"] == REPLAY_FORMAT)
    {
        None => {
            write_ok(app, Method::POST, BASE, key, desired_format).await;
            writes.push("POST customformat".to_owned());
        }
        Some(server) if !custom_format_equivalent(server, &desired_format) => {
            let mut body = desired_format;
            body["id"] = server["id"].clone();
            let uri = format!("{BASE}/{}", server["id"]);
            write_ok(app, Method::PUT, &uri, key, body).await;
            writes.push("PUT customformat".to_owned());
        }
        Some(_) => {}
    }
    let formats = get_ok(app, BASE, key).await;
    let format_id = formats
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["name"] == REPLAY_FORMAT)
        .expect("replay format")["id"]
        .clone();

    let profiles = get_ok(app, PROFILES, key).await;
    let mut desired = get_ok(app, &format!("{PROFILES}/schema"), key).await;
    desired["name"] = json!(REPLAY_PROFILE);
    desired["upgradeAllowed"] = json!(true);
    desired["cutoff"] = json!(7);
    for item in desired["items"].as_array_mut().unwrap() {
        if item["quality"]["id"] == 7 {
            item["allowed"] = json!(true);
        }
    }
    desired["language"] = json!({ "id": english, "name": "English" });
    desired["minFormatScore"] = json!(0);
    desired["cutoffFormatScore"] = json!(100);
    desired["minUpgradeFormatScore"] = json!(1);
    for item in desired["formatItems"].as_array_mut().unwrap() {
        item["score"] = json!(if item["format"] == format_id { 50 } else { 0 });
    }
    match profiles
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == REPLAY_PROFILE)
    {
        None => {
            write_ok(app, Method::POST, PROFILES, key, desired).await;
            writes.push("POST qualityprofile".to_owned());
        }
        Some(server) if !profile_equivalent(server, &desired) => {
            desired["id"] = server["id"].clone();
            let uri = format!("{PROFILES}/{}", server["id"]);
            write_ok(app, Method::PUT, &uri, key, desired).await;
            writes.push("PUT qualityprofile".to_owned());
        }
        Some(_) => {}
    }

    let definitions = get_ok(app, DEFINITIONS, key).await;
    let server_items = definitions.as_array().unwrap().clone();
    let changed = definitions_changed(&server_items);
    if !changed.is_empty() {
        let body: Vec<Value> = server_items
            .into_iter()
            .map(|mut entry| {
                if changed.contains(&entry["quality"]["id"].as_i64().unwrap()) {
                    entry["minSize"] = json!(5.5);
                    entry["maxSize"] = json!(30.5);
                    entry["preferredSize"] = json!(20.5);
                }
                entry
            })
            .collect();
        write_ok(
            app,
            Method::PUT,
            &format!("{DEFINITIONS}/update"),
            key,
            json!(body),
        )
        .await;
        writes.push("PUT qualitydefinition/update".to_owned());
    }

    let snapshot = json!({
        "customFormats": get_ok(app, BASE, key).await,
        "profiles": get_ok(app, PROFILES, key).await,
        "definitions": get_ok(app, DEFINITIONS, key).await,
    });
    (writes, snapshot)
}

#[tokio::test]
async fn recyclarr_sync_sequence_is_idempotent() {
    let app = App::new().await;
    // `system/status` needs `settings:read`, so the key carries it as well.
    let permissions = ["profiles:read", "profiles:manage", "settings:read"];
    let cookie = app.member("sync@example.com", &permissions).await;
    let key = app.create_key(&cookie, &permissions).await;

    let (first_writes, first_snapshot) = sync_pass(&app, &key).await;
    assert_eq!(
        first_writes,
        [
            "POST customformat",
            "POST qualityprofile",
            "PUT qualitydefinition/update"
        ]
    );
    let (second_writes, second_snapshot) = sync_pass(&app, &key).await;
    assert!(
        second_writes.is_empty(),
        "second pass wrote {second_writes:?}"
    );
    assert_eq!(second_snapshot, first_snapshot);
}
