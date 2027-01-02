//! Indexer sync to Sonarr, Radarr, Lidarr, Readarr and Whisparr (issue #733).

use std::collections::{BTreeMap, HashSet};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use api::{AppState, audit, router};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode, header};
use better_auth::seaorm::sea_orm::{ActiveModelTrait, Set};
use db::entities::indexers;
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;
use wiremock::matchers::{any, method, path, query_param};
use wiremock::{Mock, MockServer, Request as WireRequest, ResponseTemplate};

const HOST: &str = "unseenarr.test";
const ORIGIN: &str = "http://unseenarr.test";
const PASSWORD: &str = "correct horse";
const APP_KEY: &str = "app-api-key-secret";
const PROWLARR_CAPS: &str = include_str!("../../../fixtures/torznab/prowlarr_caps_no_imdb.xml");
const PROWLARR_INDEXERS: &str = include_str!("../../../fixtures/prowlarr/indexer.json");

fn fixture(kind: &str) -> Value {
    let text = match kind {
        "radarr" => include_str!("../../../fixtures/indexer_sync/radarr.json"),
        "sonarr" => include_str!("../../../fixtures/indexer_sync/sonarr.json"),
        "lidarr" => include_str!("../../../fixtures/indexer_sync/lidarr.json"),
        "readarr" => include_str!("../../../fixtures/indexer_sync/readarr.json"),
        "whisparr" => include_str!("../../../fixtures/indexer_sync/whisparr.json"),
        "mylar3" => include_str!("../../../fixtures/indexer_sync/mylar3.json"),
        "lazylibrarian" => include_str!("../../../fixtures/indexer_sync/lazylibrarian.json"),
        _ => panic!("unknown fixture {kind}"),
    };
    serde_json::from_str(text).unwrap()
}

/// A fake companion app backed by its recorded indexer list. It masks API
/// keys and drops fields the app kind does not know, as the real apps do.
struct FakeApp {
    kind: String,
    items: Vec<Value>,
    next_id: i32,
    requests: Vec<(String, String, Option<Value>)>,
    urls: Vec<String>,
    offline: Option<u16>,
    name_taken: HashSet<String>,
    fail_test_once: HashSet<String>,
    delete_404: HashSet<i32>,
}

fn allowed_fields(kind: &str, implementation: &str) -> &'static [&'static str] {
    let newznab = implementation.eq_ignore_ascii_case("Newznab");
    match (kind, newznab) {
        ("sonarr", false) => &[
            "baseUrl",
            "apiPath",
            "apiKey",
            "categories",
            "animeCategories",
            "minimumSeeders",
        ],
        ("sonarr", true) => &[
            "baseUrl",
            "apiPath",
            "apiKey",
            "categories",
            "animeCategories",
        ],
        (_, false) => &[
            "baseUrl",
            "apiPath",
            "apiKey",
            "categories",
            "minimumSeeders",
        ],
        (_, true) => &["baseUrl", "apiPath", "apiKey", "categories"],
    }
}

fn sanitize_resource(kind: &str, mut resource: Value) -> Value {
    let implementation = resource["implementation"]
        .as_str()
        .unwrap_or("Torznab")
        .to_owned();
    let allowed = allowed_fields(kind, &implementation);
    if let Some(fields) = resource["fields"].as_array_mut() {
        fields.retain(|field| {
            field["name"]
                .as_str()
                .is_some_and(|name| allowed.contains(&name))
        });
        for field in fields.iter_mut() {
            if field["name"] == json!("apiKey")
                && field["value"]
                    .as_str()
                    .is_some_and(|value| !value.is_empty())
            {
                field["value"] = json!("********");
            }
        }
    }
    const TOP_LEVEL: &[&str] = &[
        "id",
        "name",
        "fields",
        "implementationName",
        "implementation",
        "configContract",
        "infoLink",
        "message",
        "tags",
        "presets",
        "enableRss",
        "enableAutomaticSearch",
        "enableInteractiveSearch",
        "supportsRss",
        "supportsSearch",
        "protocol",
        "priority",
        "seasonSearchMaximumSingleEpisodeAge",
        "downloadClientId",
    ];
    if let Some(object) = resource.as_object_mut() {
        object.retain(|key, _| TOP_LEVEL.contains(&key.as_str()));
    }
    resource
}

fn validation_400(field: &str, message: &str, code: &str) -> ResponseTemplate {
    ResponseTemplate::new(400).set_body_json(json!([{
        "propertyName": field,
        "errorMessage": message,
        "attemptedValue": "x",
        "severity": "error",
        "errorCode": code,
    }]))
}

impl FakeApp {
    fn new(kind: &str, items: Vec<Value>) -> Arc<Mutex<Self>> {
        let kind = kind.to_owned();
        let items = items
            .into_iter()
            .map(|item| sanitize_resource(&kind, item))
            .collect();
        Arc::new(Mutex::new(Self {
            kind,
            next_id: 100,
            items,
            requests: Vec::new(),
            urls: Vec::new(),
            offline: None,
            name_taken: HashSet::new(),
            fail_test_once: HashSet::new(),
            delete_404: HashSet::new(),
        }))
    }

    fn set_offline(&mut self, status: u16) {
        self.offline = Some(status);
    }

    fn name_taken(&mut self, name: &str) {
        self.name_taken.insert(name.to_owned());
    }

    fn fail_test_once(&mut self, name: &str) {
        self.fail_test_once.insert(name.to_owned());
    }

    fn delete_404(&mut self, id: i32) {
        self.delete_404.insert(id);
    }

    fn respond(&mut self, request: &WireRequest) -> ResponseTemplate {
        let method = request.method.as_str().to_owned();
        let path = request.url.path().to_owned();
        let query = request.url.query().unwrap_or_default().to_owned();
        let body = serde_json::from_slice::<Value>(&request.body).ok();
        self.requests
            .push((method.clone(), path.clone(), body.clone()));
        self.urls.push(if query.is_empty() {
            path.clone()
        } else {
            format!("{path}?{query}")
        });
        if let Some(status) = self.offline {
            return ResponseTemplate::new(status).set_body_string("offline");
        }
        let version = match self.kind.as_str() {
            "lidarr" | "readarr" => "v1",
            _ => "v3",
        };
        let base = format!("/api/{version}/indexer");
        if path != base && !path.starts_with(&format!("{base}/")) {
            return ResponseTemplate::new(404).set_body_string("not found");
        }
        match method.as_str() {
            "GET" if path == base => {
                ResponseTemplate::new(200).set_body_json(Value::Array(self.items.clone()))
            }
            "POST" if path == base => {
                let resource = body.unwrap_or_else(|| json!({}));
                let name = resource["name"].as_str().unwrap_or("").to_owned();
                if self.name_taken.contains(&name) {
                    return validation_400("name", "Must be unique.", "UniqueValidator");
                }
                let force = request
                    .url
                    .query_pairs()
                    .any(|(key, value)| key == "forceSave" && value == "true");
                if self.fail_test_once.contains(&name) && !force {
                    return validation_400(
                        "fields",
                        "Unable to connect to indexer",
                        "ProviderValidation",
                    );
                }
                let mut stored = sanitize_resource(&self.kind, resource);
                let id = self.next_id;
                self.next_id += 1;
                stored["id"] = json!(id);
                self.items.push(stored.clone());
                ResponseTemplate::new(201).set_body_json(stored)
            }
            "PUT" | "DELETE" => {
                let id: i32 = path
                    .strip_prefix(&format!("{base}/"))
                    .and_then(|rest| rest.parse().ok())
                    .unwrap_or(0);
                let Some(position) = self.items.iter().position(|item| item["id"] == json!(id))
                else {
                    return ResponseTemplate::new(404).set_body_string("not found");
                };
                if method == "DELETE" {
                    self.items.remove(position);
                    if self.delete_404.contains(&id) {
                        return ResponseTemplate::new(404).set_body_string("not found");
                    }
                    return ResponseTemplate::new(200).set_body_json(json!({}));
                }
                let resource = body.unwrap_or_else(|| json!({}));
                let name = resource["name"].as_str().unwrap_or("").to_owned();
                if self.name_taken.contains(&name) {
                    return validation_400("name", "Must be unique.", "UniqueValidator");
                }
                let force = request
                    .url
                    .query_pairs()
                    .any(|(key, value)| key == "forceSave" && value == "true");
                if self.fail_test_once.contains(&name) && !force {
                    return validation_400(
                        "fields",
                        "Unable to connect to indexer",
                        "ProviderValidation",
                    );
                }
                let mut stored = sanitize_resource(&self.kind, resource);
                stored["id"] = json!(id);
                self.items[position] = stored.clone();
                ResponseTemplate::new(202).set_body_json(stored)
            }
            _ => ResponseTemplate::new(404).set_body_string("not found"),
        }
    }

    fn writes(&self) -> Vec<(String, String, Option<Value>)> {
        self.requests
            .iter()
            .filter(|(method, _, _)| method != "GET")
            .cloned()
            .collect()
    }
}

async fn mount_fake(server: &MockServer, fake: Arc<Mutex<FakeApp>>) {
    let state = fake;
    Mock::given(any())
        .respond_with(move |request: &WireRequest| state.lock().unwrap().respond(request))
        .mount(server)
        .await;
}

struct BookRequest {
    cmd: String,
    params: BTreeMap<String, String>,
}

struct FakeBookApp {
    kind: String,
    newznabs: Vec<Value>,
    torznabs: Vec<Value>,
    requests: Vec<BookRequest>,
    offline: Option<u16>,
    missing_delete: bool,
}

fn book_item(
    kind: &str,
    provider_type: &str,
    name: &str,
    host: &str,
    apikey: &str,
    categories: &str,
    enabled: bool,
) -> Value {
    match kind {
        "mylar3" => {
            let categories = if provider_type == "torznab" {
                categories.replace(',', "#")
            } else {
                categories.to_owned()
            };
            let mut item = json!({
                "name": name,
                "host": host,
                "apikey": apikey,
                "categories": categories,
                "enabled": enabled,
                "id": 7
            });
            if provider_type == "newznab" {
                item["uid"] = json!("");
            }
            item
        }
        "lazylibrarian" => json!({
            "Name": name,
            "Dispname": name,
            "Host": host,
            "Apikey": apikey,
            "Enabled": if enabled { 1 } else { 0 },
            "Categories": categories
        }),
        _ => panic!("unknown book kind {kind}"),
    }
}

impl FakeBookApp {
    fn new(kind: &str, fixture: &Value) -> Arc<Mutex<Self>> {
        let (newznabs, torznabs) = match kind {
            "mylar3" => (
                fixture["data"]["newznabs"].as_array().unwrap().clone(),
                fixture["data"]["torznabs"].as_array().unwrap().clone(),
            ),
            "lazylibrarian" => (
                fixture["Data"]["Newznabs"].as_array().unwrap().clone(),
                fixture["Data"]["Torznabs"].as_array().unwrap().clone(),
            ),
            _ => panic!("unknown book kind {kind}"),
        };
        Arc::new(Mutex::new(Self {
            kind: kind.to_owned(),
            newznabs,
            torznabs,
            requests: Vec::new(),
            offline: None,
            missing_delete: false,
        }))
    }

    fn item_name(&self, item: &Value) -> String {
        if self.kind == "mylar3" {
            item["name"].as_str().unwrap_or_default().to_owned()
        } else {
            item["Name"].as_str().unwrap_or_default().to_owned()
        }
    }

    fn items(&self, provider_type: &str) -> &Vec<Value> {
        if provider_type == "newznab" {
            &self.newznabs
        } else {
            &self.torznabs
        }
    }

    fn items_mut(&mut self, provider_type: &str) -> &mut Vec<Value> {
        if provider_type == "newznab" {
            &mut self.newznabs
        } else {
            &mut self.torznabs
        }
    }

    fn find_name(&self, provider_type: &str, name: &str) -> Option<usize> {
        self.items(provider_type)
            .iter()
            .position(|item| self.item_name(item) == name)
    }

    fn find_name_ci(&self, provider_type: &str, name: &str) -> Option<usize> {
        self.items(provider_type)
            .iter()
            .position(|item| self.item_name(item).eq_ignore_ascii_case(name))
    }

    fn find_id(&self, provider_type: &str, id: i32) -> Option<usize> {
        self.items(provider_type)
            .iter()
            .position(|item| item["id"].as_i64() == Some(i64::from(id)))
    }

    fn next_id(&self) -> i32 {
        self.newznabs
            .iter()
            .chain(self.torznabs.iter())
            .filter_map(|item| item["id"].as_i64())
            .max()
            .map_or(1, |max| i32::try_from(max + 1).unwrap_or(i32::MAX))
    }

    fn ok_response(&self) -> ResponseTemplate {
        if self.kind == "mylar3" {
            ResponseTemplate::new(200).set_body_json(json!({"success": true, "data": "ok"}))
        } else {
            ResponseTemplate::new(200).set_body_json(json!({
                "Success": true,
                "Data": "ok",
                "Error": {"Code": 200, "Message": "OK"}
            }))
        }
    }

    fn error_response(&self, code: i32, message: &str) -> ResponseTemplate {
        if self.kind == "mylar3" {
            ResponseTemplate::new(200).set_body_json(json!({
                "success": false,
                "error": {"code": code, "message": message}
            }))
        } else {
            ResponseTemplate::new(200).set_body_json(json!({
                "Success": false,
                "Data": "",
                "Error": {"Code": code, "Message": message}
            }))
        }
    }

    fn list_response(&self) -> ResponseTemplate {
        if self.kind == "mylar3" {
            ResponseTemplate::new(200).set_body_json(json!({
                "success": true,
                "data": {
                    "newznabs": self.newznabs,
                    "torznabs": self.torznabs
                }
            }))
        } else {
            ResponseTemplate::new(200).set_body_json(json!({
                "Success": true,
                "Data": {
                    "Newznabs": self.newznabs,
                    "Torznabs": self.torznabs
                },
                "Error": {"Code": 200, "Message": "OK"}
            }))
        }
    }

    fn lazy_categories(raw: &str) -> String {
        raw.split(|c: char| c == ',' || c == '#' || c.is_whitespace())
            .filter_map(|part| part.trim().parse::<i32>().ok())
            .filter(|id| (3000..4000).contains(id) || (7000..8000).contains(id))
            .map(|id| id.to_string())
            .collect::<Vec<_>>()
            .join(",")
    }

    fn add_provider(&mut self, params: &BTreeMap<String, String>) -> ResponseTemplate {
        let provider_type = params.get("providertype").cloned().unwrap_or_default();
        if !matches!(provider_type.as_str(), "newznab" | "torznab") {
            return self.error_response(400, "Invalid parameter: providertype");
        }
        let name = params.get("name").cloned().unwrap_or_default();
        let duplicate = if self.kind == "mylar3" {
            self.find_name_ci(&provider_type, &name).is_some()
        } else {
            self.find_name(&provider_type, &name).is_some()
        };
        if duplicate {
            let message = format!("{name} already exists as a provider.");
            return self.error_response(if self.kind == "mylar3" { 460 } else { 409 }, &message);
        }
        let host = params.get("host").cloned().unwrap_or_default();
        let apikey = params.get("prov_apikey").cloned().unwrap_or_default();
        let mut categories = params.get("categories").cloned().unwrap_or_default();
        if self.kind == "lazylibrarian" {
            categories = Self::lazy_categories(&categories);
        }
        let enabled = params.get("enabled").is_some_and(|value| value == "true");
        let mut item = book_item(
            &self.kind,
            &provider_type,
            &name,
            &host,
            &apikey,
            &categories,
            enabled,
        );
        if self.kind == "mylar3" {
            let id = self.next_id();
            item["id"] = json!(id);
        }
        self.items_mut(&provider_type).push(item);
        self.ok_response()
    }

    fn change_provider(&mut self, params: &BTreeMap<String, String>) -> ResponseTemplate {
        if self.kind == "mylar3" {
            self.change_provider_mylar(params)
        } else {
            self.change_provider_lazy(params)
        }
    }

    fn change_provider_mylar(&mut self, params: &BTreeMap<String, String>) -> ResponseTemplate {
        let provider_type = params.get("providertype").cloned().unwrap_or_default();
        if !matches!(provider_type.as_str(), "newznab" | "torznab") {
            return self.error_response(400, "Invalid parameter: providertype");
        }
        let name = params.get("name").cloned();
        let prov_id = params
            .get("prov_id")
            .and_then(|value| value.parse::<i32>().ok());
        let altername = params.get("altername").cloned();
        let position = if let Some(id) = prov_id {
            self.find_id(&provider_type, id)
        } else {
            name.as_deref()
                .and_then(|name| self.find_name_ci(&provider_type, name))
        };
        let Some(position) = position else {
            let providername = name
                .clone()
                .or_else(|| altername.clone())
                .unwrap_or_default();
            return self.error_response(
                460,
                &format!(
                    "Nothing to change for {provider_type} provider {providername}. It does not exist as a {provider_type} provider or nothing to change"
                ),
            );
        };
        let (
            stored_name,
            stored_host,
            stored_apikey,
            stored_categories,
            stored_enabled,
            stored_uid,
        ) = {
            let item = &self.items(&provider_type)[position];
            (
                self.item_name(item),
                item["host"].as_str().unwrap_or_default().to_owned(),
                item["apikey"].as_str().unwrap_or_default().to_owned(),
                item["categories"].as_str().unwrap_or_default().to_owned(),
                item["enabled"].as_bool().unwrap_or(false),
                item["uid"].as_str().unwrap_or_default().to_owned(),
            )
        };
        let mut changed = false;
        let mut new_name = stored_name.clone();
        if let Some(altername) = altername.as_deref() {
            if name.is_none()
                || !name
                    .as_deref()
                    .unwrap_or_default()
                    .eq_ignore_ascii_case(altername)
            {
                new_name = altername.to_owned();
                changed = true;
            }
        } else if let Some(name) = name.as_deref() {
            new_name = name.to_owned();
            changed = true;
        }
        let mut new_host = stored_host.clone();
        if let Some(host) = params.get("host")
            && !stored_host.eq_ignore_ascii_case(host)
        {
            new_host = host.clone();
            changed = true;
        }
        let mut new_apikey = stored_apikey.clone();
        if let Some(apikey) = params.get("prov_apikey")
            && stored_apikey != *apikey
        {
            new_apikey = apikey.clone();
            changed = true;
        }
        let mut new_enabled = stored_enabled;
        if let Some(enabled) = params.get("enabled") {
            let value = enabled == "true";
            if stored_enabled != value {
                new_enabled = value;
                changed = true;
            }
        }
        let mut new_categories = stored_categories.clone();
        let mut new_uid = stored_uid.clone();
        if provider_type == "torznab" {
            if let Some(categories) = params.get("categories") {
                let converted = categories.replace(',', "#");
                if stored_categories != converted {
                    new_categories = converted;
                    changed = true;
                }
            }
        } else if let Some(categories) = params.get("categories") {
            let uid_base = params.get("uid").cloned().unwrap_or_default();
            let old_combined = format!("{}#{}", stored_uid, stored_categories.replace(',', "#"));
            let new_combined = format!("{uid_base}#{}", categories.replace(',', "#"));
            if old_combined != new_combined {
                new_uid = uid_base;
                new_categories = categories.clone();
                changed = true;
            }
        }
        if !changed {
            let providername = name.or(altername).unwrap_or_else(|| stored_name.clone());
            return self.error_response(
                460,
                &format!(
                    "Nothing to change for {provider_type} provider {providername}. It does not exist as a {provider_type} provider or nothing to change"
                ),
            );
        }
        let item = &mut self.items_mut(&provider_type)[position];
        item["name"] = json!(new_name);
        item["host"] = json!(new_host);
        item["apikey"] = json!(new_apikey);
        item["categories"] = json!(new_categories);
        item["enabled"] = json!(new_enabled);
        if provider_type == "newznab" {
            item["uid"] = json!(new_uid);
        }
        self.ok_response()
    }

    fn change_provider_lazy(&mut self, params: &BTreeMap<String, String>) -> ResponseTemplate {
        let provider_type = params.get("providertype").cloned().unwrap_or_default();
        let current = params.get("name").cloned().unwrap_or_default();
        let Some(position) = self.find_name(&provider_type, &current) else {
            return self.error_response(404, &format!("Provider {current} not found"));
        };
        let name = params
            .get("altername")
            .filter(|value| !value.is_empty())
            .cloned()
            .unwrap_or_else(|| current.clone());
        let host = params.get("host").cloned();
        let apikey = params.get("prov_apikey").cloned();
        let categories = params
            .get("categories")
            .map(|categories| Self::lazy_categories(categories));
        let enabled = params.get("enabled").map(|value| value == "true");
        let item = &mut self.items_mut(&provider_type)[position];
        item["Name"] = json!(name);
        item["Dispname"] = json!(name);
        if let Some(host) = host {
            item["Host"] = json!(host);
        }
        if let Some(apikey) = apikey {
            item["Apikey"] = json!(apikey);
        }
        if let Some(categories) = categories {
            item["Categories"] = json!(categories);
        }
        if let Some(enabled) = enabled {
            item["Enabled"] = json!(if enabled { 1 } else { 0 });
        }
        self.ok_response()
    }

    fn del_provider(&mut self, params: &BTreeMap<String, String>) -> ResponseTemplate {
        if self.kind == "mylar3" {
            self.del_provider_mylar(params)
        } else {
            self.del_provider_lazy(params)
        }
    }

    fn del_provider_mylar(&mut self, params: &BTreeMap<String, String>) -> ResponseTemplate {
        let provider_type = params.get("providertype").cloned().unwrap_or_default();
        if !matches!(provider_type.as_str(), "newznab" | "torznab") {
            return self.error_response(400, "Invalid parameter: providertype");
        }
        let name = params.get("name").cloned().unwrap_or_default();
        if self.missing_delete {
            return self.error_response(
                460,
                &format!(
                    "Cannot remove {name} as a provider, as it does not exist as a {provider_type} provider"
                ),
            );
        }
        let prov_id = params
            .get("prov_id")
            .and_then(|value| value.parse::<i32>().ok());
        let position = if let Some(id) = prov_id {
            self.find_id(&provider_type, id)
        } else {
            let lower = name.to_ascii_lowercase();
            self.items(&provider_type)
                .iter()
                .position(|item| self.item_name(item) == lower)
        };
        let Some(position) = position else {
            return self.error_response(
                460,
                &format!(
                    "Cannot remove {name} as a provider, as it does not exist as a {provider_type} provider"
                ),
            );
        };
        self.items_mut(&provider_type).remove(position);
        self.ok_response()
    }

    fn del_provider_lazy(&mut self, params: &BTreeMap<String, String>) -> ResponseTemplate {
        let provider_type = params.get("providertype").cloned().unwrap_or_default();
        let name = params.get("name").cloned().unwrap_or_default();
        if self.missing_delete {
            return self.error_response(
                404,
                &format!("Cannot remove {name} as a provider, as it does not exist"),
            );
        }
        let Some(position) = self.find_name(&provider_type, &name) else {
            return self.error_response(
                404,
                &format!("Cannot remove {name} as a provider, as it does not exist"),
            );
        };
        self.items_mut(&provider_type).remove(position);
        self.ok_response()
    }

    fn respond(&mut self, request: &WireRequest) -> ResponseTemplate {
        let params: BTreeMap<String, String> = request
            .url
            .query_pairs()
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect();
        let cmd = params.get("cmd").cloned().unwrap_or_default();
        self.requests.push(BookRequest {
            cmd: cmd.clone(),
            params: params.clone(),
        });
        if let Some(status) = self.offline {
            return ResponseTemplate::new(status).set_body_string("offline");
        }
        if request.url.path() != "/api" {
            return ResponseTemplate::new(404).set_body_string("not found");
        }
        if params.get("apikey").map(String::as_str) != Some(APP_KEY) {
            return self.error_response(401, "Incorrect API key");
        }
        match (self.kind.as_str(), cmd.as_str()) {
            ("mylar3", "listProviders") | ("lazylibrarian", "listNabProviders") => {
                self.list_response()
            }
            (_, "addProvider") => self.add_provider(&params),
            (_, "changeProvider") => self.change_provider(&params),
            (_, "delProvider") => self.del_provider(&params),
            _ => self.error_response(400, "Unknown command"),
        }
    }

    fn writes(&self) -> Vec<(String, BTreeMap<String, String>)> {
        self.requests
            .iter()
            .filter(|request| request.cmd != "listProviders" && request.cmd != "listNabProviders")
            .map(|request| (request.cmd.clone(), request.params.clone()))
            .collect()
    }

    fn provider_names(&self) -> BTreeMap<String, String> {
        let mut names = BTreeMap::new();
        for (provider_type, items) in [("newznab", &self.newznabs), ("torznab", &self.torznabs)] {
            for item in items {
                names.insert(self.item_name(item), provider_type.to_owned());
            }
        }
        names
    }
}

async fn mount_fake_book(server: &MockServer, fake: Arc<Mutex<FakeBookApp>>) {
    let state = fake;
    Mock::given(any())
        .respond_with(move |request: &WireRequest| state.lock().unwrap().respond(request))
        .mount(server)
        .await;
}

struct App {
    router: Router,
    state: AppState,
    owner: String,
    _dir: TempDir,
}

impl App {
    async fn new() -> Self {
        Self::with_trusted_proxies(None).await
    }

    async fn with_trusted_proxies(trusted_proxies: Option<&str>) -> Self {
        let (db, dir) = db::testing::temp_db().await;
        let state = AppState::new(db, "test secret", None)
            .await
            .unwrap()
            .with_trusted_proxies(audit::parse_trusted_proxies(trusted_proxies).unwrap());
        let mut app = Self {
            router: router(state.clone()),
            state,
            owner: String::new(),
            _dir: dir,
        };
        let body = json!({ "name": "Owner", "email": "owner@example.com", "password": PASSWORD });
        let (status, cookie, reply) = app
            .send_session(Method::POST, "/api/v1/setup", None, Some(body))
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
        app.owner = cookie.unwrap();
        app
    }

    async fn post_with_peer(
        &self,
        path: &str,
        peer: SocketAddr,
        extra: &[(&str, &str)],
    ) -> (StatusCode, Value) {
        let mut request = Request::builder()
            .method(Method::POST)
            .uri(path)
            .header(header::HOST, HOST)
            .header(header::ORIGIN, ORIGIN)
            .header(header::COOKIE, &self.owner);
        for (name, value) in extra {
            request = request.header(*name, *value);
        }
        let mut request = request.body(Body::empty()).unwrap();
        request.extensions_mut().insert(ConnectInfo(peer));
        let response = self.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn with_overrides(vars: &[(&str, &str)]) -> Self {
        let (db, dir) = db::testing::temp_db().await;
        let mut state = AppState::new(db, "test secret", None).await.unwrap();
        state.settings_overrides = db::settings::Overrides::from_vars(
            vars.iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned())),
        );
        let mut app = Self {
            router: router(state.clone()),
            state,
            owner: String::new(),
            _dir: dir,
        };
        let body = json!({ "name": "Owner", "email": "owner@example.com", "password": PASSWORD });
        let (status, cookie, reply) = app
            .send_session(Method::POST, "/api/v1/setup", None, Some(body))
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
        app.owner = cookie.unwrap();
        app
    }

    async fn send_session(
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
        let (status, _, reply) = self
            .send_session(method, path, Some(&self.owner), body)
            .await;
        (status, reply)
    }

    async fn member(&self, email: &str, permissions: &[&str]) -> String {
        let (status, reply) = self
            .owner(
                Method::POST,
                "/api/v1/users",
                Some(json!({
                    "name": "Member",
                    "email": email,
                    "password": PASSWORD,
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
        let id = reply["id"].as_str().unwrap().to_owned();
        let (status, reply) = self
            .owner(
                Method::PUT,
                &format!("/api/v1/users/{id}/permissions"),
                Some(json!({ "permissions": permissions })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        let (status, cookie, reply) = self
            .send_session(
                Method::POST,
                "/api/auth/sign-in/email",
                None,
                Some(json!({ "email": email, "password": PASSWORD })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        cookie.unwrap()
    }

    async fn add_indexer(&self, name: &str, kind: &str, url: &str, categories: Value) -> i32 {
        self.add_indexer_with(name, kind, url, categories, json!([]), json!([]))
            .await
    }

    async fn add_cardigann_indexer(&self, name: &str, url: &str, categories: Value) -> i32 {
        let created = db::indexers::create(
            &self.state.db,
            db::indexers::Values {
                name: name.to_owned(),
                kind: "cardigann".to_owned(),
                url: url.to_owned(),
                api_key: db::secret::encrypt(&self.state.secrets, &db::secret::Secret::new("")),
                categories,
                tv_categories: json!([]),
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
        .unwrap();
        let id = created.model.id;
        let mut active: indexers::ActiveModel = created.model.into();
        active.definition_id = Set(Some("tracker".to_owned()));
        active.update(&self.state.db).await.unwrap();
        id
    }

    async fn add_indexer_with(
        &self,
        name: &str,
        kind: &str,
        url: &str,
        categories: Value,
        tv_categories: Value,
        tags: Value,
    ) -> i32 {
        let (status, reply) = self
            .owner(
                Method::POST,
                "/api/v1/indexers",
                Some(json!({
                    "name": name,
                    "kind": kind,
                    "url": url,
                    "apiKey": "upstream-key",
                    "categories": categories,
                    "tvCategories": tv_categories,
                    "tags": tags,
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
        i32::try_from(reply["id"].as_i64().unwrap()).unwrap()
    }

    async fn create_app(&self, body: Value) -> Value {
        let (status, reply) = self
            .owner(Method::POST, "/api/v1/indexer-apps", Some(body))
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
        reply
    }

    async fn get(
        &self,
        path: &str,
        header_key: Option<&str>,
        ua: Option<&str>,
    ) -> (StatusCode, String) {
        let mut request = Request::builder()
            .method(Method::GET)
            .uri(path)
            .header(header::HOST, HOST)
            .header(header::ORIGIN, ORIGIN);
        if let Some(key) = header_key {
            request = request.header("X-Api-Key", key);
        }
        if let Some(ua) = ua {
            request = request.header(header::USER_AGENT, ua);
        }
        let response = self
            .router
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let _ = headers;
        (status, text)
    }
}

fn app_body(kind: &str, name: &str, url: &str, sync_level: &str) -> Value {
    json!({
        "kind": kind,
        "name": name,
        "url": url,
        "apiKey": APP_KEY,
        "categories": kind_categories(kind),
        "syncLevel": sync_level,
    })
}

fn kind_categories(kind: &str) -> Value {
    match kind {
        "sonarr" => json!([5000, 5010, 5020, 5030, 5040, 5045, 5050, 5070, 5090]),
        "radarr" => json!([
            2000, 2010, 2020, 2030, 2040, 2045, 2050, 2060, 2070, 2080, 2090
        ]),
        "lidarr" => json!([3000, 3010, 3030, 3040, 3050, 3060]),
        "readarr" => json!([3030, 7000, 7010, 7020, 7030, 7040, 7050, 7060]),
        "whisparr" => json!([6000, 6010, 6020, 6030, 6040, 6045, 6050, 6070, 6080, 6090]),
        "mylar3" => json!([7030]),
        "lazylibrarian" => json!([3030, 7000, 7010, 7020, 7030, 7040, 7050, 7060]),
        _ => panic!("unknown kind"),
    }
}

#[tokio::test]
async fn app_entries_need_indexers_manage_and_never_return_a_key() {
    let app = App::new().await;
    let cookie = app.member("reader@example.com", &["indexers:read"]).await;
    let (status, _, reply) = app
        .send_session(Method::GET, "/api/v1/indexer-apps", Some(&cookie), None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{reply}");
    assert_eq!(reply["requiredPermission"], "indexers:manage");
    let (status, _, reply) = app
        .send_session(
            Method::GET,
            "/api/v1/settings/indexer-sync",
            Some(&cookie),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{reply}");

    let manager = app
        .member("manager@example.com", &["indexers:manage"])
        .await;
    let body = app_body("radarr", "Radarr", "http://radarr.example:7878", "off");
    let (status, _, reply) = app
        .send_session(
            Method::POST,
            "/api/v1/indexer-apps",
            Some(&manager),
            Some(body),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    assert_eq!(reply["hasApiKey"], true);
    assert_eq!(reply["apiKeyMustBeReentered"], false);
    assert_eq!(reply["feedKeyMustBeReentered"], false);
    let text = reply.to_string();
    assert!(!text.contains(APP_KEY), "{text}");
    assert!(reply.get("apiKey").is_none(), "{text}");
    assert!(reply.get("feedApiKey").is_none(), "{text}");

    let (status, listed) = app
        .send_session(Method::GET, "/api/v1/indexer-apps", Some(&manager), None)
        .await
        .into_status_reply();
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(listed.as_array().unwrap().len(), 1);
}

trait IntoStatusReply {
    fn into_status_reply(self) -> (StatusCode, Value);
}

impl IntoStatusReply for (StatusCode, Option<String>, Value) {
    fn into_status_reply(self) -> (StatusCode, Value) {
        (self.0, self.2)
    }
}

#[tokio::test]
async fn app_entry_validation_update_and_delete_revoke_the_feed_key() {
    let app = App::new().await;
    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/indexer-apps",
            Some(json!({
                "kind": "nope",
                "name": "Bad",
                "url": "http://radarr.example:7878",
                "apiKey": APP_KEY,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["errors"][0]["field"], "kind");

    let first = app
        .create_app(app_body(
            "radarr",
            "Radarr",
            "http://radarr.example:7878",
            "off",
        ))
        .await;
    let id = first["id"].as_i64().unwrap();
    let (status, reply) = app
        .owner(
            Method::POST,
            "/api/v1/indexer-apps",
            Some(app_body(
                "radarr",
                "Radarr",
                "http://other.example:7878",
                "off",
            )),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");

    let (status, reply) = app
        .owner(
            Method::PATCH,
            &format!("/api/v1/indexer-apps/{id}"),
            Some(json!({ "url": "http://radarr.example:7879" })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["errors"][0]["field"], "apiKey");

    let (status, updated) = app
        .owner(
            Method::PATCH,
            &format!("/api/v1/indexer-apps/{id}"),
            Some(json!({
                "name": "Radarr 4K",
                "url": "http://radarr.example:7879",
                "apiKey": "new-app-key",
                "categories": [2000],
                "syncLevel": "full",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["name"], "Radarr 4K");
    assert_eq!(updated["url"], "http://radarr.example:7879");
    assert_eq!(updated["syncLevel"], "full");
    assert_eq!(updated["categories"], json!([2000]));

    let (status, _) = app
        .owner(Method::DELETE, &format!("/api/v1/indexer-apps/{id}"), None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, reply) = app.owner(Method::GET, "/api/v1/indexer-apps", None).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply.as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn sync_profile_settings_round_trip_and_clear_minimum_seeders() {
    let app = App::new().await;
    let (status, reply) = app
        .owner(Method::GET, "/api/v1/settings/indexer-sync", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["enableRss"], true);
    assert_eq!(reply["enableAutomaticSearch"], true);
    assert_eq!(reply["enableInteractiveSearch"], true);
    assert_eq!(reply["minimumSeeders"], Value::Null);

    let (status, reply) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/indexer-sync",
            Some(json!({
                "enableRss": false,
                "enableAutomaticSearch": false,
                "enableInteractiveSearch": true,
                "minimumSeeders": 7,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["enableRss"], false);
    assert_eq!(reply["enableAutomaticSearch"], false);
    assert_eq!(reply["minimumSeeders"], 7);

    let (status, reply) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/indexer-sync",
            Some(json!({ "minimumSeeders": null })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["minimumSeeders"], Value::Null);

    let (status, reply) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/indexer-sync",
            Some(json!({ "minimumSeeders": -1 })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
}

#[tokio::test]
async fn sync_adds_an_idempotent_feed_preserves_unmanaged_settings_and_removes_it() {
    let app = App::new().await;
    let server = MockServer::start().await;
    let fake = FakeApp::new("radarr", vec![]);
    mount_fake(&server, fake.clone()).await;

    let local_id = app
        .add_indexer(
            "Tracker",
            "torznab",
            "http://tracker.example/api",
            json!([2000]),
        )
        .await;
    let app_entry = app
        .create_app(app_body("radarr", "Radarr", &server.uri(), "full"))
        .await;
    let app_id = app_entry["id"].as_i64().unwrap();

    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["created"], 1, "{report}");
    assert_eq!(report["updated"], 0);
    assert_eq!(report["removed"], 0);

    let writes = fake.lock().unwrap().writes();
    assert_eq!(writes.len(), 1, "{writes:?}");
    assert_eq!(writes[0].0, "POST");
    assert_eq!(writes[0].1, "/api/v3/indexer");
    let created = writes[0].2.clone().unwrap();
    assert_eq!(created["implementation"], "Torznab");
    assert_eq!(created["protocol"], "torrent");
    assert_eq!(created["enableRss"], true);
    assert_eq!(created["enableAutomaticSearch"], true);
    assert_eq!(created["enableInteractiveSearch"], true);
    assert_eq!(created["priority"], 25);
    let fields = created["fields"].as_array().unwrap();
    let field = |name: &str| {
        fields
            .iter()
            .find(|field| field["name"] == json!(name))
            .unwrap_or_else(|| panic!("missing field {name}: {fields:?}"))
    };
    assert_eq!(
        field("baseUrl")["value"],
        json!(format!("http://{HOST}/prowlarr/{local_id}/"))
    );
    assert_eq!(field("apiPath")["value"], json!("/api"));
    assert_eq!(field("categories")["value"], json!([2000]));
    assert_eq!(field("minimumSeeders")["value"], json!(0));
    let feed_key = field("apiKey")["value"].as_str().unwrap().to_owned();
    assert!(!feed_key.is_empty());
    assert_ne!(feed_key, APP_KEY);

    // The generated feed key really opens the local feed.
    let upstream = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(PROWLARR_CAPS.as_bytes().to_vec(), "application/xml"),
        )
        .mount(&upstream)
        .await;
    app.owner(
        Method::PATCH,
        &format!("/api/v1/indexers/{local_id}"),
        Some(json!({ "url": upstream.uri() })),
    )
    .await;
    let (status, text) = app
        .get(
            &format!("/prowlarr/{local_id}/api?t=caps&apikey={feed_key}"),
            None,
            Some("Radarr/5.0"),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("<caps>"), "{text}");

    // The second run changes nothing: only the GET happens.
    let writes_before = fake.lock().unwrap().writes().len();
    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["created"], 0, "{report}");
    assert_eq!(report["updated"], 0, "{report}");
    assert_eq!(report["unchanged"], 1, "{report}");
    assert_eq!(fake.lock().unwrap().writes().len(), writes_before);

    // A user changes unmanaged settings in the app. Full sync keeps them and
    // updates only the fields Unseenarr manages.
    {
        let mut fake_app = fake.lock().unwrap();
        let item = &mut fake_app.items[0];
        item["priority"] = json!(45);
        item["downloadClientId"] = json!(3);
        item["tags"] = json!([9]);
        for field in item["fields"].as_array_mut().unwrap() {
            if field["name"] == json!("minimumSeeders") {
                field["value"] = json!(99);
            }
        }
    }
    let (status, reply) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/indexer-sync",
            Some(json!({ "enableInteractiveSearch": false })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");

    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["updated"], 1, "{report}");
    let writes = fake.lock().unwrap().writes();
    let put = writes.last().unwrap();
    assert_eq!(put.0, "PUT");
    assert_eq!(put.1, "/api/v3/indexer/100");
    let body = put.2.clone().unwrap();
    assert_eq!(body["priority"], 45);
    assert_eq!(body["downloadClientId"], 3);
    assert_eq!(body["tags"], json!([9]));
    assert_eq!(body["enableInteractiveSearch"], false);
    assert_eq!(body["enableRss"], true);
    let fields = body["fields"].as_array().unwrap();
    let field = |name: &str| {
        fields
            .iter()
            .find(|field| field["name"] == json!(name))
            .unwrap_or_else(|| panic!("missing field {name}: {fields:?}"))
    };
    // A blank profile value leaves the user's minimumSeeders alone.
    assert_eq!(field("minimumSeeders")["value"], json!(99));
    assert_ne!(field("apiKey")["value"], json!("********"));

    let (status, reply) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/indexer-sync",
            Some(json!({ "minimumSeeders": 12 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["updated"], 1, "{report}");
    let writes = fake.lock().unwrap().writes();
    let body = writes.last().unwrap().2.clone().unwrap();
    let fields = body["fields"].as_array().unwrap();
    let field = |name: &str| {
        fields
            .iter()
            .find(|field| field["name"] == json!(name))
            .unwrap_or_else(|| panic!("missing field {name}: {fields:?}"))
    };
    assert_eq!(field("minimumSeeders")["value"], json!(12));

    // A second run with the updated answer changes nothing.
    let writes_before = fake.lock().unwrap().writes().len();
    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["unchanged"], 1, "{report}");
    assert_eq!(fake.lock().unwrap().writes().len(), writes_before);

    // Deleting the local indexer removes the linked feed, and only that feed.
    app.owner(
        Method::POST,
        "/api/v1/indexers/bulk-delete",
        Some(json!({ "ids": [local_id] })),
    )
    .await;
    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["removed"], 1, "{report}");
    let writes = fake.lock().unwrap().writes();
    let last = writes.last().unwrap();
    assert_eq!(last.0, "DELETE");
    assert_eq!(last.1, "/api/v3/indexer/100");

    // A further sync has no stale link left to remove.
    let writes_before = fake.lock().unwrap().writes().len();
    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["removed"], 0, "{report}");
    assert_eq!(fake.lock().unwrap().writes().len(), writes_before);

    // Deleting the app revokes the generated feed key.
    let (status, _) = app
        .owner(
            Method::DELETE,
            &format!("/api/v1/indexer-apps/{app_id}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = app
        .get(
            &format!("/prowlarr/{local_id}/api?t=caps&apikey={feed_key}"),
            None,
            Some("Radarr/5.0"),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn the_app_never_changes_an_indexer_it_did_not_create() {
    let app = App::new().await;
    let server = MockServer::start().await;
    let fake = FakeApp::new("radarr", fixture("radarr").as_array().unwrap().clone());
    mount_fake(&server, fake.clone()).await;

    let local_id = app
        .add_indexer(
            "Tracker",
            "torznab",
            "http://tracker.example/api",
            json!([2000]),
        )
        .await;
    let entry = app
        .create_app(app_body("radarr", "Radarr", &server.uri(), "full"))
        .await;
    let app_id = entry["id"].as_i64().unwrap();
    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["created"], 1, "{report}");
    let writes = fake.lock().unwrap().writes();
    assert!(
        writes
            .iter()
            .all(|(_, path, _)| path != "/api/v3/indexer/4"),
        "{writes:?}"
    );
    let remote = fake.lock().unwrap().items.clone();
    assert_eq!(
        remote.iter().filter(|item| item["id"] == json!(4)).count(),
        1
    );
    assert_eq!(
        remote.iter().find(|item| item["id"] == json!(4)).unwrap()["name"],
        "Existing Tracker"
    );

    app.owner(
        Method::POST,
        "/api/v1/indexers/bulk-delete",
        Some(json!({ "ids": [local_id] })),
    )
    .await;
    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["removed"], 1, "{report}");
    let remote = fake.lock().unwrap().items.clone();
    assert!(remote.iter().any(|item| item["id"] == json!(4)));
    assert!(!remote.iter().any(|item| item["id"] == json!(100)));
}

#[tokio::test]
async fn add_remove_adds_and_removes_but_never_updates() {
    let app = App::new().await;
    let server = MockServer::start().await;
    let fake = FakeApp::new("radarr", vec![]);
    mount_fake(&server, fake.clone()).await;

    let local_id = app
        .add_indexer(
            "Tracker",
            "torznab",
            "http://tracker.example/api",
            json!([2000]),
        )
        .await;
    let entry = app
        .create_app(app_body("radarr", "Radarr", &server.uri(), "add_remove"))
        .await;
    let app_id = entry["id"].as_i64().unwrap();
    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["created"], 1, "{report}");

    app.owner(
        Method::PATCH,
        &format!("/api/v1/indexers/{local_id}"),
        Some(json!({ "name": "Renamed Tracker" })),
    )
    .await;
    app.owner(
        Method::PUT,
        "/api/v1/settings/indexer-sync",
        Some(json!({ "enableRss": false })),
    )
    .await;
    let writes_before = fake.lock().unwrap().writes().len();
    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["updated"], 0, "{report}");
    assert_eq!(report["unchanged"], 1, "{report}");
    assert_eq!(fake.lock().unwrap().writes().len(), writes_before);

    app.owner(
        Method::POST,
        "/api/v1/indexers/bulk-delete",
        Some(json!({ "ids": [local_id] })),
    )
    .await;
    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["removed"], 1, "{report}");
}

#[tokio::test]
async fn off_level_never_contacts_the_app() {
    let app = App::new().await;
    let server = MockServer::start().await;
    let fake = FakeApp::new("radarr", vec![]);
    mount_fake(&server, fake.clone()).await;
    app.add_indexer(
        "Tracker",
        "torznab",
        "http://tracker.example/api",
        json!([2000]),
    )
    .await;
    let entry = app
        .create_app(app_body("radarr", "Radarr", &server.uri(), "off"))
        .await;
    let app_id = entry["id"].as_i64().unwrap();
    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["created"], 0);
    assert!(fake.lock().unwrap().requests.is_empty());
}

#[tokio::test]
async fn an_offline_app_does_not_stop_the_others() {
    let app = App::new().await;
    let working = MockServer::start().await;
    let fake_working = FakeApp::new("radarr", vec![]);
    mount_fake(&working, fake_working.clone()).await;
    let offline = MockServer::start().await;
    let fake_offline = FakeApp::new("sonarr", vec![]);
    fake_offline.lock().unwrap().set_offline(503);
    mount_fake(&offline, fake_offline.clone()).await;

    let _first = app
        .add_indexer(
            "Tracker",
            "torznab",
            "http://tracker.example/api",
            json!([2000, 5000]),
        )
        .await;
    let offline_entry = app
        .create_app(app_body("sonarr", "Sonarr", &offline.uri(), "full"))
        .await;
    let working_entry = app
        .create_app(app_body("radarr", "Radarr", &working.uri(), "full"))
        .await;
    let (status, report) = app
        .owner(Method::POST, "/api/v1/indexer-apps/sync", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    let apps = report["apps"].as_array().unwrap();
    let sonarr = apps
        .iter()
        .find(|row| row["appId"] == offline_entry["id"])
        .unwrap();
    assert_eq!(sonarr["ok"], false, "{sonarr}");
    assert!(
        sonarr["error"].as_str().unwrap().contains("HTTP 503"),
        "{sonarr}"
    );
    let radarr = apps
        .iter()
        .find(|row| row["appId"] == working_entry["id"])
        .unwrap();
    assert_eq!(radarr["ok"], true, "{radarr}");
    assert_eq!(radarr["report"]["created"], 1, "{radarr}");
    assert_eq!(fake_working.lock().unwrap().writes().len(), 1);

    let (status, listed) = app.owner(Method::GET, "/api/v1/indexer-apps", None).await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    let failed = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == offline_entry["id"])
        .unwrap();
    assert_eq!(failed["lastSyncStatus"], "failed");
    assert!(
        failed["lastSyncError"]
            .as_str()
            .unwrap()
            .contains("HTTP 503")
    );
}

#[tokio::test]
async fn every_app_kind_uses_its_indexer_endpoint_and_recorded_list() {
    for (kind, expected_version, implementation, protocol) in [
        ("radarr", "v3", "Torznab", "torrent"),
        ("sonarr", "v3", "Torznab", "torrent"),
        ("lidarr", "v1", "Torznab", "torrent"),
        ("readarr", "v1", "Torznab", "torrent"),
        ("whisparr", "v3", "Torznab", "torrent"),
    ] {
        let app = App::new().await;
        let server = MockServer::start().await;
        let fake = FakeApp::new(kind, fixture(kind).as_array().unwrap().clone());
        mount_fake(&server, fake.clone()).await;
        let categories = if kind == "sonarr" {
            json!([5000, 5040])
        } else {
            kind_categories(kind)
        };
        let categories_id = categories.as_array().unwrap()[0].as_i64().unwrap() as i32;
        app.add_indexer_with(
            &format!("{kind} tracker"),
            "torznab",
            "http://tracker.example/api",
            json!([categories_id]),
            json!([]),
            json!([]),
        )
        .await;
        let entry = app
            .create_app(app_body(kind, kind, &server.uri(), "full"))
            .await;
        let app_id = entry["id"].as_i64().unwrap();
        let (status, report) = app
            .owner(
                Method::POST,
                &format!("/api/v1/indexer-apps/{app_id}/sync"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{kind}: {report}");
        assert_eq!(report["created"], 1, "{kind}: {report}");
        let requests = fake.lock().unwrap().requests.clone();
        assert_eq!(
            requests[0].1,
            format!("/api/{expected_version}/indexer"),
            "{kind}: {requests:?}"
        );
        let writes = fake.lock().unwrap().writes();
        let post = writes
            .iter()
            .find(|(method, _, _)| method == "POST")
            .unwrap();
        assert_eq!(post.1, format!("/api/{expected_version}/indexer"));
        let body = post.2.clone().unwrap();
        assert_eq!(body["implementation"], implementation, "{kind}");
        assert_eq!(body["protocol"], protocol, "{kind}");
        assert!(
            !writes
                .iter()
                .any(|(_, lead, _)| lead.contains("/indexer/4")),
            "{kind}: {writes:?}"
        );
    }
}

#[tokio::test]
async fn newznab_indexer_becomes_a_newznab_feed_and_tags_filter_indexers() {
    let app = App::new().await;
    let server = MockServer::start().await;
    let fake = FakeApp::new("sonarr", vec![]);
    mount_fake(&server, fake.clone()).await;

    let (status, tag) = app
        .owner(
            Method::POST,
            "/api/v1/tags",
            Some(json!({ "label": "Synced" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{tag}");
    let tag_id = tag["id"].as_i64().unwrap();
    let matched = app
        .add_indexer_with(
            "Usenet TV",
            "newznab",
            "http://usenet.example/api",
            json!([5000]),
            json!([]),
            json!([tag_id]),
        )
        .await;
    let _unmatched = app
        .add_indexer(
            "Other",
            "torznab",
            "http://other.example/api",
            json!([5000]),
        )
        .await;
    let mut body = app_body("sonarr", "Sonarr", &server.uri(), "full");
    body["tags"] = json!([tag_id]);
    let entry = app.create_app(body).await;
    let app_id = entry["id"].as_i64().unwrap();
    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["created"], 1, "{report}");
    let body = fake.lock().unwrap().writes()[0].2.clone().unwrap();
    assert_eq!(body["implementation"], "Newznab");
    assert_eq!(body["protocol"], "usenet");
    let fields = body["fields"].as_array().unwrap();
    let field = |name: &str| {
        fields
            .iter()
            .find(|field| field["name"] == json!(name))
            .unwrap_or_else(|| panic!("missing field {name}: {fields:?}"))
    };
    assert_eq!(
        field("baseUrl")["value"],
        json!(format!("http://{HOST}/prowlarr/{matched}/"))
    );
    assert_eq!(field("categories")["value"], json!([5000]));
    assert_eq!(field("animeCategories")["value"], json!([]));
    assert_eq!(field("apiPath")["value"], json!("/api"));
    assert!(
        fields
            .iter()
            .all(|field| field["name"] != json!("tvCategories"))
    );
    // minimumSeeders exists only on Torznab, not on this Newznab feed.
    assert!(
        fields
            .iter()
            .all(|field| field["name"] != json!("minimumSeeders"))
    );
}

#[tokio::test]
async fn a_cardigann_indexer_becomes_a_torznab_feed() {
    let app = App::new().await;
    let server = MockServer::start().await;
    let fake = FakeApp::new("radarr", vec![]);
    mount_fake(&server, fake.clone()).await;
    let local_id = app
        .add_cardigann_indexer(
            "Definition Tracker",
            "http://tracker.example/",
            json!([2000]),
        )
        .await;
    let entry = app
        .create_app(app_body("radarr", "Radarr", &server.uri(), "full"))
        .await;
    let app_id = entry["id"].as_i64().unwrap();
    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["created"], 1, "{report}");
    let body = fake.lock().unwrap().writes()[0].2.clone().unwrap();
    assert_eq!(body["implementation"], "Torznab");
    assert_eq!(body["implementationName"], "Torznab");
    assert_eq!(body["configContract"], "TorznabSettings");
    assert_eq!(body["protocol"], "torrent");
    let fields = body["fields"].as_array().unwrap();
    let field = |name: &str| {
        fields
            .iter()
            .find(|field| field["name"] == json!(name))
            .unwrap_or_else(|| panic!("missing field {name}: {fields:?}"))
    };
    assert_eq!(
        field("baseUrl")["value"],
        json!(format!("http://{HOST}/prowlarr/{local_id}/"))
    );
    assert_eq!(field("categories")["value"], json!([2000]));
    assert_eq!(field("minimumSeeders")["value"], json!(0));
}

#[tokio::test]
async fn second_sync_sends_no_write_for_all_kinds_and_newznab() {
    let app = App::new().await;
    for kind in ["radarr", "sonarr", "lidarr", "readarr", "whisparr"] {
        for local_kind in ["torznab", "newznab"] {
            let server = MockServer::start().await;
            let fake = FakeApp::new(kind, fixture(kind).as_array().unwrap().clone());
            mount_fake(&server, fake.clone()).await;
            let category = kind_categories(kind).as_array().unwrap()[0]
                .as_i64()
                .unwrap() as i32;
            let name = format!("{kind}-{local_kind}");
            let local_id = app
                .add_indexer(
                    &format!("{name} local"),
                    local_kind,
                    "http://tracker.example/api",
                    json!([category]),
                )
                .await;
            let entry = app
                .create_app(app_body(kind, &name, &server.uri(), "full"))
                .await;
            let app_id = entry["id"].as_i64().unwrap();
            let (status, first) = app
                .owner(
                    Method::POST,
                    &format!("/api/v1/indexer-apps/{app_id}/sync"),
                    None,
                )
                .await;
            assert_eq!(status, StatusCode::OK, "{name}: {first}");
            assert_eq!(first["created"], 1, "{name}: {first}");
            let writes_after_first = fake.lock().unwrap().writes().len();
            assert_eq!(writes_after_first, 1, "{name}: {writes_after_first}");
            let (status, second) = app
                .owner(
                    Method::POST,
                    &format!("/api/v1/indexer-apps/{app_id}/sync"),
                    None,
                )
                .await;
            assert_eq!(status, StatusCode::OK, "{name}: {second}");
            assert_eq!(second["created"], 0, "{name}: {second}");
            assert_eq!(second["updated"], 0, "{name}: {second}");
            assert_eq!(second["unchanged"], 1, "{name}: {second}");
            let writes_after_second = fake.lock().unwrap().writes().len();
            assert_eq!(
                writes_after_second,
                writes_after_first,
                "{name}: {}",
                fake.lock().unwrap().urls.join(", ")
            );
            app.owner(
                Method::POST,
                "/api/v1/indexers/bulk-delete",
                Some(json!({ "ids": [local_id] })),
            )
            .await;
        }
    }
}

#[tokio::test]
async fn sonarr_sends_tv_and_anime_categories_and_api_path() {
    let app = App::new().await;
    let server = MockServer::start().await;
    let fake = FakeApp::new("sonarr", vec![]);
    mount_fake(&server, fake.clone()).await;
    let local_id = app
        .add_indexer_with(
            "TV Tracker",
            "torznab",
            "http://tracker.example/api",
            json!([2000]),
            json!([5000, 5070]),
            json!([]),
        )
        .await;
    let entry = app
        .create_app(app_body("sonarr", "Sonarr", &server.uri(), "full"))
        .await;
    let app_id = entry["id"].as_i64().unwrap();
    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    let body = fake.lock().unwrap().writes()[0].2.clone().unwrap();
    let fields = body["fields"].as_array().unwrap();
    let field = |name: &str| {
        fields
            .iter()
            .find(|field| field["name"] == json!(name))
            .unwrap_or_else(|| panic!("missing field {name}: {fields:?}"))
    };
    assert_eq!(
        field("baseUrl")["value"],
        json!(format!("http://{HOST}/prowlarr/{local_id}/"))
    );
    assert_eq!(field("apiPath")["value"], json!("/api"));
    assert_eq!(field("categories")["value"], json!([5000]));
    assert_eq!(field("animeCategories")["value"], json!([5070]));
    assert!(
        !field("categories")["value"]
            .as_array()
            .unwrap()
            .contains(&json!(2000))
    );
    assert!(
        fields
            .iter()
            .all(|field| field["name"] != json!("tvCategories"))
    );

    let writes_before = fake.lock().unwrap().writes().len();
    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["unchanged"], 1, "{report}");
    assert_eq!(fake.lock().unwrap().writes().len(), writes_before);
}

#[tokio::test]
async fn a_changed_app_url_drops_links_before_syncing_the_new_instance() {
    let app = App::new().await;
    let first = MockServer::start().await;
    let fake_first = FakeApp::new("radarr", vec![]);
    mount_fake(&first, fake_first.clone()).await;
    let second = MockServer::start().await;
    let mut user_item = fixture("radarr").as_array().unwrap()[0].clone();
    user_item["id"] = json!(100);
    user_item["name"] = json!("User Indexer");
    user_item["fields"][0]["value"] = json!("https://user.example/api");
    let fake_second = FakeApp::new("radarr", vec![user_item]);
    fake_second.lock().unwrap().next_id = 101;
    mount_fake(&second, fake_second.clone()).await;

    let local_id = app
        .add_indexer(
            "Tracker",
            "torznab",
            "http://tracker.example/api",
            json!([2000]),
        )
        .await;
    let entry = app
        .create_app(app_body("radarr", "Radarr", &first.uri(), "full"))
        .await;
    let app_id = entry["id"].as_i64().unwrap();
    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["created"], 1, "{report}");
    assert_eq!(
        fake_first.lock().unwrap().writes()[0].2.clone().unwrap()["fields"]
            .as_array()
            .unwrap()
            .iter()
            .find(|field| field["name"] == json!("baseUrl"))
            .unwrap()["value"],
        json!(format!("http://{HOST}/prowlarr/{local_id}/"))
    );

    let (status, reply) = app
        .owner(
            Method::PATCH,
            &format!("/api/v1/indexer-apps/{app_id}"),
            Some(json!({
                "url": second.uri(),
                "apiKey": "second-app-key",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["created"], 1, "{report}");
    let writes = fake_second.lock().unwrap().writes();
    assert!(
        writes
            .iter()
            .all(|(_, path, _)| path != "/api/v3/indexer/100"),
        "{writes:?}"
    );
    assert!(writes.iter().any(|(method, _, _)| method == "POST"));
    let items = fake_second.lock().unwrap().items.clone();
    let user = items.iter().find(|item| item["id"] == json!(100)).unwrap();
    assert_eq!(user["name"], "User Indexer");
    assert_eq!(
        user["fields"][0]["value"],
        json!("https://user.example/api")
    );
}

#[tokio::test]
async fn a_link_pointing_at_a_user_indexer_is_dropped_before_update() {
    let app = App::new().await;
    let server = MockServer::start().await;
    let fake = FakeApp::new("radarr", vec![]);
    mount_fake(&server, fake.clone()).await;
    let local_id = app
        .add_indexer(
            "Tracker",
            "torznab",
            "http://tracker.example/api",
            json!([2000]),
        )
        .await;
    let entry = app
        .create_app(app_body("radarr", "Radarr", &server.uri(), "full"))
        .await;
    let app_id = entry["id"].as_i64().unwrap();
    app.owner(
        Method::POST,
        &format!("/api/v1/indexer-apps/{app_id}/sync"),
        None,
    )
    .await;

    {
        let mut fake_app = fake.lock().unwrap();
        let item = &mut fake_app.items[0];
        item["name"] = json!("User Indexer");
        for field in item["fields"].as_array_mut().unwrap() {
            if field["name"] == json!("baseUrl") {
                field["value"] = json!("https://user.example/api");
            }
        }
    }
    app.owner(
        Method::PATCH,
        &format!("/api/v1/indexers/{local_id}"),
        Some(json!({ "name": "Renamed Tracker" })),
    )
    .await;
    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    let notes = report["notes"].as_array().unwrap();
    assert!(
        notes.iter().any(|note| note
            .as_str()
            .unwrap()
            .contains("no longer this server's feed")),
        "{report}"
    );
    let writes = fake.lock().unwrap().writes();
    assert_eq!(writes.len(), 1, "{writes:?}");
    let items = fake.lock().unwrap().items.clone();
    assert_eq!(items[0]["name"], "User Indexer");
}

#[tokio::test]
async fn a_link_pointing_at_a_user_indexer_is_dropped_before_delete() {
    let app = App::new().await;
    let server = MockServer::start().await;
    let fake = FakeApp::new("radarr", vec![]);
    mount_fake(&server, fake.clone()).await;
    let local_id = app
        .add_indexer(
            "Tracker",
            "torznab",
            "http://tracker.example/api",
            json!([2000]),
        )
        .await;
    let entry = app
        .create_app(app_body("radarr", "Radarr", &server.uri(), "full"))
        .await;
    let app_id = entry["id"].as_i64().unwrap();
    app.owner(
        Method::POST,
        &format!("/api/v1/indexer-apps/{app_id}/sync"),
        None,
    )
    .await;

    app.owner(
        Method::POST,
        "/api/v1/indexers/bulk-delete",
        Some(json!({ "ids": [local_id] })),
    )
    .await;
    {
        let mut fake_app = fake.lock().unwrap();
        let item = &mut fake_app.items[0];
        item["name"] = json!("User Indexer");
        for field in item["fields"].as_array_mut().unwrap() {
            if field["name"] == json!("baseUrl") {
                field["value"] = json!("https://user.example/api");
            }
        }
    }
    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    let notes = report["notes"].as_array().unwrap();
    assert!(
        notes.iter().any(|note| note
            .as_str()
            .unwrap()
            .contains("no longer this server's feed")),
        "{report}"
    );
    let writes = fake.lock().unwrap().writes();
    assert_eq!(writes.len(), 1, "{writes:?}");
    assert!(
        fake.lock()
            .unwrap()
            .items
            .iter()
            .any(|item| item["name"] == json!("User Indexer"))
    );
    let (status, _) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fake.lock().unwrap().writes().len(), 1);
}

#[tokio::test]
async fn a_refused_feed_does_not_stop_the_other_feeds() {
    let app = App::new().await;
    let server = MockServer::start().await;
    let fake = FakeApp::new("radarr", vec![]);
    fake.lock().unwrap().name_taken("Bad");
    mount_fake(&server, fake.clone()).await;
    app.add_indexer("Bad", "torznab", "http://bad.example/api", json!([2000]))
        .await;
    app.add_indexer("Good", "torznab", "http://good.example/api", json!([2000]))
        .await;
    let entry = app
        .create_app(app_body("radarr", "Radarr", &server.uri(), "full"))
        .await;
    let app_id = entry["id"].as_i64().unwrap();
    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{reply}");
    let detail = reply["detail"].as_str().unwrap_or_default();
    assert!(detail.contains("Bad"), "{reply}");
    assert!(
        detail.contains("already has an indexer with this name"),
        "{reply}"
    );
    let writes = fake.lock().unwrap().writes();
    let bad_writes = writes
        .iter()
        .filter(|(_, _, body)| {
            body.as_ref()
                .is_some_and(|body| body["name"] == json!("Bad"))
        })
        .count();
    assert_eq!(
        bad_writes, 1,
        "a name validation is not retried: {writes:?}"
    );
    assert!(writes.iter().any(|(_, _, body)| {
        body.as_ref()
            .is_some_and(|body| body["name"] == json!("Good"))
    }));
    let items = fake.lock().unwrap().items.clone();
    assert!(items.iter().any(|item| item["name"] == json!("Good")));
    let (status, listed) = app.owner(Method::GET, "/api/v1/indexer-apps", None).await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    let failed = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == json!(app_id))
        .unwrap();
    assert_eq!(failed["lastSyncStatus"], "failed");
    assert!(failed["lastSyncError"].as_str().unwrap().contains("Bad"));
}

#[tokio::test]
async fn a_failed_app_test_retries_once_with_force_save() {
    let app = App::new().await;
    let server = MockServer::start().await;
    let fake = FakeApp::new("radarr", vec![]);
    fake.lock().unwrap().fail_test_once("Flaky");
    mount_fake(&server, fake.clone()).await;
    app.add_indexer(
        "Flaky",
        "torznab",
        "http://flaky.example/api",
        json!([2000]),
    )
    .await;
    let entry = app
        .create_app(app_body("radarr", "Radarr", &server.uri(), "full"))
        .await;
    let app_id = entry["id"].as_i64().unwrap();
    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["created"], 1, "{report}");
    let fake_app = fake.lock().unwrap();
    let writes = fake_app.writes();
    assert_eq!(writes.len(), 2, "{writes:?}");
    assert!(
        fake_app
            .urls
            .iter()
            .any(|url| url.contains("forceSave=true")),
        "{:?}",
        fake_app.urls
    );
}

#[tokio::test]
async fn deleting_a_feed_already_gone_is_not_an_error() {
    let app = App::new().await;
    let server = MockServer::start().await;
    let fake = FakeApp::new("radarr", vec![]);
    mount_fake(&server, fake.clone()).await;
    let local_id = app
        .add_indexer(
            "Tracker",
            "torznab",
            "http://tracker.example/api",
            json!([2000]),
        )
        .await;
    let entry = app
        .create_app(app_body("radarr", "Radarr", &server.uri(), "full"))
        .await;
    let app_id = entry["id"].as_i64().unwrap();
    app.owner(
        Method::POST,
        &format!("/api/v1/indexer-apps/{app_id}/sync"),
        None,
    )
    .await;
    fake.lock().unwrap().delete_404(100);
    app.owner(
        Method::POST,
        "/api/v1/indexers/bulk-delete",
        Some(json!({ "ids": [local_id] })),
    )
    .await;
    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert!(
        report["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|note| note.as_str().unwrap().contains("already gone"))
    );
    let writes_before = fake.lock().unwrap().writes().len();
    let (status, _) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fake.lock().unwrap().writes().len(), writes_before);
}

#[tokio::test]
async fn overridden_profile_field_is_only_refused_when_sent() {
    let app = App::with_overrides(&[("UNSEENARR_SETTING_INDEXER_SYNC_ENABLE_RSS", "false")]).await;
    let (status, reply) = app
        .owner(Method::GET, "/api/v1/settings/indexer-sync", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["enableRss"], false);
    assert_eq!(reply["overridden"], json!(["enableRss"]));

    let (status, reply) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/indexer-sync",
            Some(json!({ "enableAutomaticSearch": false })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["enableAutomaticSearch"], false);
    assert_eq!(reply["enableRss"], false);

    let (status, reply) = app
        .owner(
            Method::PUT,
            "/api/v1/settings/indexer-sync",
            Some(json!({ "enableRss": true })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["code"], "setting_overridden");
}

#[tokio::test]
async fn takeover_reports_partial_results_and_audits_them() {
    let app = App::new().await;
    let prowlarr = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/indexer"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(PROWLARR_INDEXERS.as_bytes(), "application/json"),
        )
        .mount(&prowlarr)
        .await;
    let (status, source) = app
        .owner(
            Method::POST,
            "/api/v1/import-sources",
            Some(json!({
                "kind": "prowlarr",
                "name": "Prowlarr",
                "url": prowlarr.uri(),
                "apiKey": "prowlarr-key",
                "resources": ["indexers"],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{source}");
    let source_id = source["id"].as_i64().unwrap();
    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/import-sources/{source_id}/run"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");

    let raw_base_1 = format!("{}/1/", prowlarr.uri());
    let raw_base_3 = format!("{}/3/", prowlarr.uri());
    let feed = |id: i32, name: &str, base: &str, categories: Value| {
        json!({
            "id": id,
            "name": name,
            "fields": [
                { "order": 0, "name": "baseUrl", "label": "URL", "value": base, "type": "textbox", "advanced": false, "privacy": "normal", "isFloat": false },
                { "order": 1, "name": "apiPath", "label": "API Path", "value": "/api", "type": "textbox", "advanced": true, "privacy": "normal", "isFloat": false },
                { "order": 2, "name": "apiKey", "label": "API Key", "value": "********", "type": "textbox", "advanced": false, "privacy": "apiKey", "isFloat": false },
                { "order": 3, "name": "categories", "label": "Categories", "value": categories, "type": "select", "advanced": false, "privacy": "normal", "isFloat": false },
                { "order": 4, "name": "minimumSeeders", "label": "Minimum Seeders", "value": 5, "type": "number", "advanced": true, "privacy": "normal", "isFloat": false }
            ],
            "implementationName": "Torznab",
            "implementation": "Torznab",
            "configContract": "TorznabSettings",
            "infoLink": "https://wiki.servarr.com/radarr/supported#torznab",
            "tags": [],
            "enableRss": true,
            "enableAutomaticSearch": true,
            "enableInteractiveSearch": true,
            "supportsRss": true,
            "supportsSearch": true,
            "protocol": "torrent",
            "priority": 25,
            "downloadClientId": 0
        })
    };
    let server = MockServer::start().await;
    let fake = FakeApp::new(
        "radarr",
        vec![
            feed(7, "Example Tracker", &raw_base_1, json!([2000, 5000])),
            feed(8, "Torrent RSS", &raw_base_3, json!([2000, 2040])),
        ],
    );
    fake.lock().unwrap().name_taken("Torrent RSS");
    mount_fake(&server, fake.clone()).await;
    let entry = app
        .create_app(app_body("radarr", "Radarr", &server.uri(), "full"))
        .await;
    let app_id = entry["id"].as_i64().unwrap();
    let (status, taken) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/takeover"),
            Some(json!({ "appIndexerIds": [7, 8] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{taken}");
    assert_eq!(taken["takenOver"], 1, "{taken}");
    assert_eq!(taken["names"], json!(["Example Tracker"]));
    assert!(
        taken["errors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|error| error.as_str().unwrap().contains("Torrent RSS")),
        "{taken}"
    );
    let items = fake.lock().unwrap().items.clone();
    let first = items.iter().find(|item| item["id"] == json!(7)).unwrap();
    assert!(
        first["fields"]
            .as_array()
            .unwrap()
            .iter()
            .any(|field| field["name"] == json!("baseUrl")
                && field["value"].as_str().unwrap().contains("/prowlarr/"))
    );
    let second = items.iter().find(|item| item["id"] == json!(8)).unwrap();
    assert_eq!(second["fields"][0]["value"], json!(raw_base_3));

    let (status, audit) = app
        .owner(
            Method::GET,
            "/api/v1/audit-log?action=indexer_app.takeover",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{audit}");
    let items = audit["items"].as_array().unwrap();
    assert!(!items.is_empty(), "{audit}");
    let text = audit.to_string();
    assert!(text.contains("Example Tracker"), "{audit}");
}

#[tokio::test]
async fn takeover_preview_lists_prowlarr_feeds_and_takeover_links_them() {
    let app = App::new().await;
    // A Prowlarr import source, imported from its recorded answer.
    let prowlarr = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/indexer"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(PROWLARR_INDEXERS.as_bytes().to_vec(), "application/json"),
        )
        .mount(&prowlarr)
        .await;
    let (status, source) = app
        .owner(
            Method::POST,
            "/api/v1/import-sources",
            Some(json!({
                "kind": "prowlarr",
                "name": "Prowlarr",
                "url": prowlarr.uri(),
                "apiKey": "prowlarr-key",
                "resources": ["indexers"],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{source}");
    let source_id = source["id"].as_i64().unwrap();
    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/import-sources/{source_id}/run"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["indexers"]["created"], 3, "{report}");
    let local = app.owner(Method::GET, "/api/v1/indexers", None).await.1;
    let local_id = local
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "Example Tracker")
        .unwrap()["id"]
        .as_i64()
        .unwrap();

    // The app has a Prowlarr-created feed and a user feed that must not be
    // listed or changed.
    let raw_base = format!("{}/1/", prowlarr.uri());
    let prowlarr_feed = json!({
        "id": 7,
        "name": "Example Tracker",
        "fields": [
            { "order": 0, "name": "baseUrl", "label": "URL", "value": raw_base, "type": "textbox", "advanced": false, "privacy": "normal", "isFloat": false },
            { "order": 1, "name": "apiPath", "label": "API Path", "value": "/api", "type": "textbox", "advanced": true, "privacy": "normal", "isFloat": false },
            { "order": 2, "name": "apiKey", "label": "API Key", "value": "********", "type": "textbox", "advanced": false, "privacy": "apiKey", "isFloat": false },
            { "order": 3, "name": "categories", "label": "Categories", "value": [2000, 5000], "type": "select", "advanced": false, "privacy": "normal", "isFloat": false },
            { "order": 4, "name": "minimumSeeders", "label": "Minimum Seeders", "value": 5, "type": "number", "advanced": true, "privacy": "normal", "isFloat": false }
        ],
        "implementationName": "Torznab",
        "implementation": "Torznab",
        "configContract": "TorznabSettings",
        "infoLink": "https://wiki.servarr.com/radarr/supported#torznab",
        "tags": [1],
        "enableRss": true,
        "enableAutomaticSearch": true,
        "enableInteractiveSearch": true,
        "supportsRss": true,
        "supportsSearch": true,
        "protocol": "torrent",
        "priority": 30,
        "downloadClientId": 0
    });
    let user_feed = json!({
        "id": 8,
        "name": "User Feed",
        "fields": [
            { "order": 0, "name": "baseUrl", "label": "URL", "value": "https://user.example/api", "type": "textbox", "advanced": false, "privacy": "normal", "isFloat": false },
            { "order": 1, "name": "apiKey", "label": "API Key", "value": "********", "type": "textbox", "advanced": false, "privacy": "apiKey", "isFloat": false }
        ],
        "implementationName": "Torznab",
        "implementation": "Torznab",
        "configContract": "TorznabSettings",
        "infoLink": "https://wiki.servarr.com/radarr/supported#torznab",
        "tags": [],
        "enableRss": true,
        "enableAutomaticSearch": true,
        "enableInteractiveSearch": true,
        "supportsRss": true,
        "supportsSearch": true,
        "protocol": "torrent",
        "priority": 25,
        "downloadClientId": 0
    });
    let server = MockServer::start().await;
    let fake = FakeApp::new("radarr", vec![prowlarr_feed, user_feed]);
    mount_fake(&server, fake.clone()).await;
    let entry = app
        .create_app(app_body("radarr", "Radarr", &server.uri(), "full"))
        .await;
    let app_id = entry["id"].as_i64().unwrap();

    let (status, preview) = app
        .owner(
            Method::GET,
            &format!("/api/v1/indexer-apps/{app_id}/takeover-preview"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert!(fake.lock().unwrap().writes().is_empty());
    let candidates = preview["candidates"].as_array().unwrap();
    assert_eq!(candidates.len(), 1, "{preview}");
    assert_eq!(candidates[0]["appIndexerId"], 7);
    assert_eq!(candidates[0]["localIndexerId"], local_id);
    assert_eq!(candidates[0]["localIndexerName"], "Example Tracker");
    assert_eq!(candidates[0]["canTakeOver"], true);

    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/takeover"),
            Some(json!({ "appIndexerIds": [8] })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert!(fake.lock().unwrap().writes().is_empty());

    let (status, taken) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/takeover"),
            Some(json!({ "appIndexerIds": [7] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{taken}");
    assert_eq!(taken["takenOver"], 1, "{taken}");
    assert_eq!(taken["names"], json!(["Example Tracker"]));
    let writes = fake.lock().unwrap().writes();
    assert_eq!(writes.len(), 1, "{writes:?}");
    assert_eq!(writes[0].0, "PUT");
    assert_eq!(writes[0].1, "/api/v3/indexer/7");
    let body = writes[0].2.clone().unwrap();
    assert_eq!(body["priority"], 30);
    assert_eq!(body["tags"], json!([1]));
    let fields = body["fields"].as_array().unwrap();
    let field = |name: &str| {
        fields
            .iter()
            .find(|field| field["name"] == json!(name))
            .unwrap_or_else(|| panic!("missing field {name}: {fields:?}"))
    };
    assert_eq!(
        field("baseUrl")["value"],
        json!(format!("http://{HOST}/prowlarr/{local_id}/"))
    );
    assert_eq!(field("categories")["value"], json!([2000]));
    assert_ne!(field("apiKey")["value"], json!("********"));
    // The unlinked user feed was never touched.
    assert!(
        fake.lock()
            .unwrap()
            .items
            .iter()
            .any(|item| item["id"] == json!(8) && item["name"] == "User Feed")
    );

    // A following sync manages the taken-over feed and adds the remaining
    // matching local indexer (Torrent RSS from the Prowlarr fixture).
    let writes_before = fake.lock().unwrap().writes().len();
    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["unchanged"], 1, "{report}");
    assert_eq!(report["created"], 1, "{report}");
    assert_eq!(report["updated"], 0, "{report}");
    assert_eq!(fake.lock().unwrap().writes().len(), writes_before + 1);

    let writes_before = fake.lock().unwrap().writes().len();
    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["unchanged"], 2, "{report}");
    assert_eq!(report["created"], 0, "{report}");
    assert_eq!(report["updated"], 0, "{report}");
    let writes_after = fake.lock().unwrap().writes();
    assert_eq!(writes_after.len(), writes_before, "{writes_after:?}");
}

fn prowlarr_feed_fixture(id: i32, name: &str, base: &str, categories: Value) -> Value {
    json!({
        "id": id,
        "name": name,
        "fields": [
            { "order": 0, "name": "baseUrl", "label": "URL", "value": base, "type": "textbox", "advanced": false, "privacy": "normal", "isFloat": false },
            { "order": 1, "name": "apiPath", "label": "API Path", "value": "/api", "type": "textbox", "advanced": true, "privacy": "normal", "isFloat": false },
            { "order": 2, "name": "apiKey", "label": "API Key", "value": "********", "type": "textbox", "advanced": false, "privacy": "apiKey", "isFloat": false },
            { "order": 3, "name": "categories", "label": "Categories", "value": categories, "type": "select", "advanced": false, "privacy": "normal", "isFloat": false }
        ],
        "implementationName": "Torznab",
        "implementation": "Torznab",
        "configContract": "TorznabSettings",
        "infoLink": "https://wiki.servarr.com/radarr/supported#torznab",
        "tags": [],
        "enableRss": true,
        "enableAutomaticSearch": true,
        "enableInteractiveSearch": true,
        "supportsRss": true,
        "supportsSearch": true,
        "protocol": "torrent",
        "priority": 25,
        "downloadClientId": 0
    })
}

#[tokio::test]
async fn takeover_preview_marks_unavailable_feeds_and_rejects_duplicate_local_ids() {
    let app = App::new().await;
    let prowlarr_url = "http://prowlarr.example:9696";
    let (status, source) = app
        .owner(
            Method::POST,
            "/api/v1/import-sources",
            Some(json!({
                "kind": "prowlarr",
                "name": "Prowlarr",
                "url": prowlarr_url,
                "apiKey": "prowlarr-key",
                "resources": ["indexers"],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{source}");
    let local_id = app
        .add_indexer(
            "Example Tracker",
            "torznab",
            "http://tracker.example/api",
            json!([2000]),
        )
        .await;
    let base = format!("{prowlarr_url}/1/");
    let server = MockServer::start().await;
    let fake = FakeApp::new(
        "radarr",
        vec![
            prowlarr_feed_fixture(7, "Example Tracker", &base, json!([2000])),
            prowlarr_feed_fixture(9, "Example Tracker", &base, json!([2000])),
        ],
    );
    mount_fake(&server, fake.clone()).await;
    let entry = app
        .create_app(app_body("radarr", "Radarr", &server.uri(), "full"))
        .await;
    let app_id = entry["id"].as_i64().unwrap();

    let (status, preview) = app
        .owner(
            Method::GET,
            &format!("/api/v1/indexer-apps/{app_id}/takeover-preview"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    let candidates = preview["candidates"].as_array().unwrap();
    assert_eq!(candidates.len(), 2, "{preview}");
    for candidate in candidates {
        assert_eq!(candidate["localIndexerId"], json!(local_id));
        assert_eq!(candidate["canTakeOver"], json!(true));
    }
    assert!(
        preview["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|note| note.as_str().unwrap().contains("Choose one of them")),
        "{preview}"
    );

    let (status, reply) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/takeover"),
            Some(json!({ "appIndexerIds": [7, 9] })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert!(fake.lock().unwrap().writes().is_empty());

    let (status, taken) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/takeover"),
            Some(json!({ "appIndexerIds": [7] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{taken}");
    assert_eq!(taken["takenOver"], 1);

    let (status, preview) = app
        .owner(
            Method::GET,
            &format!("/api/v1/indexer-apps/{app_id}/takeover-preview"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    let candidates = preview["candidates"].as_array().unwrap();
    assert_eq!(candidates.len(), 1, "{preview}");
    assert_eq!(candidates[0]["appIndexerId"], json!(9));
    assert_eq!(candidates[0]["canTakeOver"], json!(false));
    assert!(
        preview["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|note| note.as_str().unwrap().contains("already synced")),
        "{preview}"
    );
}

#[tokio::test]
async fn takeover_preview_marks_a_feed_not_selected_for_the_app() {
    let app = App::new().await;
    let prowlarr_url = "http://prowlarr.example:9696";
    let (status, source) = app
        .owner(
            Method::POST,
            "/api/v1/import-sources",
            Some(json!({
                "kind": "prowlarr",
                "name": "Prowlarr",
                "url": prowlarr_url,
                "apiKey": "prowlarr-key",
                "resources": ["indexers"],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{source}");
    app.add_indexer(
        "Example Tracker",
        "torznab",
        "http://tracker.example/api",
        json!([2000]),
    )
    .await;
    let server = MockServer::start().await;
    let fake = FakeApp::new(
        "radarr",
        vec![prowlarr_feed_fixture(
            7,
            "Example Tracker",
            &format!("{prowlarr_url}/1/"),
            json!([2000]),
        )],
    );
    mount_fake(&server, fake.clone()).await;
    let mut body = app_body("radarr", "Radarr", &server.uri(), "full");
    body["categories"] = json!([6000]);
    let entry = app.create_app(body).await;
    let app_id = entry["id"].as_i64().unwrap();

    let (status, preview) = app
        .owner(
            Method::GET,
            &format!("/api/v1/indexer-apps/{app_id}/takeover-preview"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    let candidates = preview["candidates"].as_array().unwrap();
    assert_eq!(candidates.len(), 1, "{preview}");
    assert_eq!(candidates[0]["canTakeOver"], json!(false));
    assert!(
        preview["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|note| note.as_str().unwrap().contains("not selected")),
        "{preview}"
    );
}

#[tokio::test]
async fn sync_base_url_uses_forwarded_proto_only_from_a_trusted_proxy() {
    async fn run(app: App) -> String {
        let server = MockServer::start().await;
        let fake = FakeApp::new("radarr", vec![]);
        mount_fake(&server, fake.clone()).await;
        let local_id = app
            .add_indexer(
                "Tracker",
                "torznab",
                "http://tracker.example/api",
                json!([2000]),
            )
            .await;
        let entry = app
            .create_app(app_body("radarr", "Radarr", &server.uri(), "full"))
            .await;
        let app_id = entry["id"].as_i64().unwrap();
        let (status, report) = app
            .post_with_peer(
                &format!("/api/v1/indexer-apps/{app_id}/sync"),
                SocketAddr::from(([127, 0, 0, 1], 1234)),
                &[("x-forwarded-proto", "https")],
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{report}");
        let body = fake.lock().unwrap().writes()[0].2.clone().unwrap();
        let base_url = body["fields"]
            .as_array()
            .unwrap()
            .iter()
            .find(|field| field["name"] == json!("baseUrl"))
            .unwrap()["value"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(
            base_url.contains(&format!("/prowlarr/{local_id}/")),
            "{base_url}"
        );
        base_url
    }

    let trusted = App::with_trusted_proxies(Some("127.0.0.1/32")).await;
    let base = run(trusted).await;
    assert!(base.starts_with(&format!("https://{HOST}/")), "{base}");

    let untrusted = App::with_trusted_proxies(None).await;
    let base = run(untrusted).await;
    assert!(base.starts_with(&format!("http://{HOST}/")), "{base}");
}

#[tokio::test]
async fn book_apps_sync_feeds_with_their_provider_commands_and_answers() {
    for kind in ["mylar3", "lazylibrarian"] {
        let app = App::new().await;
        let server = MockServer::start().await;
        let fake = FakeBookApp::new(kind, &fixture(kind));
        mount_fake_book(&server, fake.clone()).await;
        let torznab_id = app
            .add_indexer(
                "Book Torznab",
                "torznab",
                "http://torznab.example/api",
                json!([7000, 7030]),
            )
            .await;
        let newznab_id = app
            .add_indexer(
                "Book Newznab",
                "newznab",
                "http://newznab.example/api",
                json!([7000]),
            )
            .await;
        let mut body = app_body(kind, kind, &server.uri(), "full");
        body["categories"] = json!([7000, 7030]);
        let entry = app.create_app(body).await;
        let app_id = entry["id"].as_i64().unwrap();
        let (status, report) = app
            .owner(
                Method::POST,
                &format!("/api/v1/indexer-apps/{app_id}/sync"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{kind}: {report}");
        assert_eq!(report["created"], 2, "{kind}: {report}");
        {
            let state = fake.lock().unwrap();
            let list_cmd = if kind == "mylar3" {
                "listProviders"
            } else {
                "listNabProviders"
            };
            assert_eq!(state.requests[0].cmd, list_cmd, "{kind}");
            assert_eq!(
                state.requests[0].params.get("apikey").map(String::as_str),
                Some(APP_KEY),
                "{kind}"
            );
            let writes = state.writes();
            assert_eq!(writes.len(), 2, "{kind}: {writes:?}");
            let torznab = writes
                .iter()
                .find(|(_, params)| params.get("name").map(String::as_str) == Some("Book Torznab"))
                .unwrap();
            assert_eq!(torznab.0, "addProvider");
            assert_eq!(
                torznab.1.get("providertype").map(String::as_str),
                Some("torznab")
            );
            assert_eq!(
                torznab.1.get("host").map(String::as_str),
                Some(format!("http://{HOST}/prowlarr/{torznab_id}/api").as_str())
            );
            assert_eq!(
                torznab.1.get("categories").map(String::as_str),
                Some("7000,7030")
            );
            assert_eq!(torznab.1.get("enabled").map(String::as_str), Some("true"));
            let feed_key = torznab.1.get("prov_apikey").unwrap();
            assert!(!feed_key.is_empty());
            assert_ne!(feed_key, APP_KEY);
            let newznab = writes
                .iter()
                .find(|(_, params)| params.get("name").map(String::as_str) == Some("Book Newznab"))
                .unwrap();
            assert_eq!(
                newznab.1.get("providertype").map(String::as_str),
                Some("newznab")
            );
            assert_eq!(
                newznab.1.get("host").map(String::as_str),
                Some(format!("http://{HOST}/prowlarr/{newznab_id}/api").as_str())
            );
            assert_eq!(
                newznab.1.get("categories").map(String::as_str),
                Some("7000")
            );
            let names = state.provider_names();
            assert_eq!(names.len(), 4, "{kind}: {names:?}");
            assert_eq!(
                names.get("Existing Torznab").map(String::as_str),
                Some("torznab")
            );
            assert_eq!(
                names.get("Existing Newznab").map(String::as_str),
                Some("newznab")
            );
        }
        let writes_before = fake.lock().unwrap().writes().len();
        let (status, second) = app
            .owner(
                Method::POST,
                &format!("/api/v1/indexer-apps/{app_id}/sync"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{kind}: {second}");
        assert_eq!(second["created"], 0, "{kind}: {second}");
        assert_eq!(second["updated"], 0, "{kind}: {second}");
        assert_eq!(second["unchanged"], 2, "{kind}: {second}");
        assert_eq!(
            fake.lock().unwrap().writes().len(),
            writes_before,
            "{kind}: second sync wrote"
        );
    }
}

#[tokio::test]
async fn book_full_sync_updates_renamed_feed_and_keeps_unmanaged_fields() {
    for kind in ["mylar3", "lazylibrarian"] {
        let app = App::new().await;
        let server = MockServer::start().await;
        let fake = FakeBookApp::new(kind, &fixture(kind));
        mount_fake_book(&server, fake.clone()).await;
        let local_id = app
            .add_indexer(
                "Book Tracker",
                "torznab",
                "http://tracker.example/api",
                json!([7030]),
            )
            .await;
        let mut body = app_body(kind, kind, &server.uri(), "full");
        body["categories"] = json!([7030]);
        let entry = app.create_app(body).await;
        let app_id = entry["id"].as_i64().unwrap();
        let (status, report) = app
            .owner(
                Method::POST,
                &format!("/api/v1/indexer-apps/{app_id}/sync"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{kind}: {report}");
        assert_eq!(report["created"], 1, "{kind}: {report}");
        let feed_key = fake
            .lock()
            .unwrap()
            .writes()
            .remove(0)
            .1
            .get("prov_apikey")
            .cloned()
            .unwrap();
        {
            let mut state = fake.lock().unwrap();
            let index = state
                .torznabs
                .iter()
                .position(|item| state.item_name(item) == "Book Tracker")
                .unwrap();
            state.torznabs[index]["Priority"] = json!(42);
            state.torznabs[index]["SeedExtra"] = json!("keep");
        }
        let (status, reply) = app
            .owner(
                Method::PATCH,
                &format!("/api/v1/indexers/{local_id}"),
                Some(json!({ "name": "Renamed Tracker" })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{kind}: {reply}");
        let (status, report) = app
            .owner(
                Method::POST,
                &format!("/api/v1/indexer-apps/{app_id}/sync"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{kind}: {report}");
        assert_eq!(report["updated"], 1, "{kind}: {report}");
        {
            let state = fake.lock().unwrap();
            let writes = state.writes();
            let (cmd, params) = writes.last().unwrap();
            assert_eq!(cmd, "changeProvider", "{kind}");
            if kind == "mylar3" {
                assert!(params.get("name").is_none(), "{kind}: {params:?}");
                assert_eq!(
                    params.get("prov_id").map(String::as_str),
                    Some("6"),
                    "{kind}: {params:?}"
                );
            } else {
                assert_eq!(
                    params.get("name").map(String::as_str),
                    Some("Book Tracker"),
                    "{kind}"
                );
                assert!(params.get("prov_id").is_none(), "{kind}: {params:?}");
            }
            assert_eq!(
                params.get("altername").map(String::as_str),
                Some("Renamed Tracker"),
                "{kind}"
            );
            assert_eq!(
                params.get("providertype").map(String::as_str),
                Some("torznab"),
                "{kind}"
            );
            assert_eq!(
                params.get("host").map(String::as_str),
                Some(format!("http://{HOST}/prowlarr/{local_id}/api").as_str()),
                "{kind}"
            );
            assert_eq!(
                params.get("prov_apikey").map(String::as_str),
                Some(feed_key.as_str()),
                "{kind}"
            );
            assert_eq!(
                params.get("categories").map(String::as_str),
                Some("7030"),
                "{kind}"
            );
            assert!(params.get("Priority").is_none(), "{kind}");
            assert!(params.get("SeedExtra").is_none(), "{kind}");
            let item = state
                .torznabs
                .iter()
                .find(|item| state.item_name(item) == "Renamed Tracker")
                .unwrap();
            assert_eq!(item["Priority"], json!(42), "{kind}");
            assert_eq!(item["SeedExtra"], json!("keep"), "{kind}");
        }
        let writes_before = fake.lock().unwrap().writes().len();
        let (status, second) = app
            .owner(
                Method::POST,
                &format!("/api/v1/indexer-apps/{app_id}/sync"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{kind}: {second}");
        assert_eq!(second["updated"], 0, "{kind}: {second}");
        assert_eq!(second["unchanged"], 1, "{kind}: {second}");
        assert_eq!(fake.lock().unwrap().writes().len(), writes_before, "{kind}");
    }
}

#[tokio::test]
async fn book_add_remove_level_skips_updates_and_removes_only_created_feeds() {
    for kind in ["mylar3", "lazylibrarian"] {
        let app = App::new().await;
        let server = MockServer::start().await;
        let fake = FakeBookApp::new(kind, &fixture(kind));
        mount_fake_book(&server, fake.clone()).await;
        let local_id = app
            .add_indexer(
                "Book Tracker",
                "torznab",
                "http://tracker.example/api",
                json!([7030]),
            )
            .await;
        let mut body = app_body(kind, kind, &server.uri(), "add_remove");
        body["categories"] = json!([7030]);
        let entry = app.create_app(body).await;
        let app_id = entry["id"].as_i64().unwrap();
        let (status, report) = app
            .owner(
                Method::POST,
                &format!("/api/v1/indexer-apps/{app_id}/sync"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{kind}: {report}");
        assert_eq!(report["created"], 1, "{kind}: {report}");
        let (status, reply) = app
            .owner(
                Method::PATCH,
                &format!("/api/v1/indexers/{local_id}"),
                Some(json!({ "name": "Renamed Tracker" })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{kind}: {reply}");
        let writes_before = fake.lock().unwrap().writes().len();
        let (status, report) = app
            .owner(
                Method::POST,
                &format!("/api/v1/indexer-apps/{app_id}/sync"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{kind}: {report}");
        assert_eq!(report["unchanged"], 1, "{kind}: {report}");
        assert_eq!(report["updated"], 0, "{kind}: {report}");
        assert_eq!(fake.lock().unwrap().writes().len(), writes_before, "{kind}");
        app.owner(
            Method::POST,
            "/api/v1/indexers/bulk-delete",
            Some(json!({ "ids": [local_id] })),
        )
        .await;
        let (status, report) = app
            .owner(
                Method::POST,
                &format!("/api/v1/indexer-apps/{app_id}/sync"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{kind}: {report}");
        assert_eq!(report["removed"], 1, "{kind}: {report}");
        {
            let state = fake.lock().unwrap();
            let writes = state.writes();
            let (cmd, params) = writes.last().unwrap();
            assert_eq!(cmd, "delProvider", "{kind}");
            assert_eq!(
                params.get("name").map(String::as_str),
                Some("Book Tracker"),
                "{kind}"
            );
            if kind == "mylar3" {
                assert_eq!(
                    params.get("prov_id").map(String::as_str),
                    Some("6"),
                    "{kind}: {params:?}"
                );
            } else {
                assert!(params.get("prov_id").is_none(), "{kind}: {params:?}");
            }
            let names = state.provider_names();
            assert!(!names.contains_key("Book Tracker"), "{kind}: {names:?}");
            assert!(names.contains_key("Existing Torznab"), "{kind}: {names:?}");
            assert!(names.contains_key("Existing Newznab"), "{kind}: {names:?}");
            assert_eq!(names.len(), 2, "{kind}: {names:?}");
        }
    }
}

#[tokio::test]
async fn book_link_pointing_at_a_user_feed_is_dropped_without_a_delete() {
    for kind in ["mylar3", "lazylibrarian"] {
        let app = App::new().await;
        let server = MockServer::start().await;
        let fake = FakeBookApp::new(kind, &fixture(kind));
        mount_fake_book(&server, fake.clone()).await;
        let local_id = app
            .add_indexer(
                "Book Tracker",
                "torznab",
                "http://tracker.example/api",
                json!([7030]),
            )
            .await;
        let mut body = app_body(kind, kind, &server.uri(), "full");
        body["categories"] = json!([7030]);
        let entry = app.create_app(body).await;
        let app_id = entry["id"].as_i64().unwrap();
        app.owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
        {
            let mut state = fake.lock().unwrap();
            let index = state
                .torznabs
                .iter()
                .position(|item| state.item_name(item) == "Book Tracker")
                .unwrap();
            let key = if kind == "mylar3" { "host" } else { "Host" };
            state.torznabs[index][key] = json!("https://user.example/api");
        }
        app.owner(
            Method::POST,
            "/api/v1/indexers/bulk-delete",
            Some(json!({ "ids": [local_id] })),
        )
        .await;
        let writes_before = fake.lock().unwrap().writes().len();
        let (status, report) = app
            .owner(
                Method::POST,
                &format!("/api/v1/indexer-apps/{app_id}/sync"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{kind}: {report}");
        assert_eq!(report["removed"], 0, "{kind}: {report}");
        assert!(
            report["notes"].as_array().unwrap().iter().any(|note| note
                .as_str()
                .unwrap()
                .contains("no longer this server's feed")),
            "{kind}: {report}"
        );
        assert_eq!(fake.lock().unwrap().writes().len(), writes_before, "{kind}");
        assert!(
            fake.lock()
                .unwrap()
                .provider_names()
                .contains_key("Book Tracker"),
            "{kind}"
        );
    }
}

#[tokio::test]
async fn book_takeover_previews_and_links_prowlarr_feeds_by_provider_key() {
    for kind in ["mylar3", "lazylibrarian"] {
        let app = App::new().await;
        let prowlarr = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/indexer"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_raw(PROWLARR_INDEXERS.as_bytes(), "application/json"),
            )
            .mount(&prowlarr)
            .await;
        let (status, source) = app
            .owner(
                Method::POST,
                "/api/v1/import-sources",
                Some(json!({
                    "kind": "prowlarr",
                    "name": "Prowlarr",
                    "url": prowlarr.uri(),
                    "apiKey": "prowlarr-key",
                    "resources": ["indexers"],
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{kind}: {source}");
        let source_id = source["id"].as_i64().unwrap() as i32;
        let (status, report) = app
            .owner(
                Method::POST,
                &format!("/api/v1/import-sources/{source_id}/run"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{kind}: {report}");
        let local_id =
            db::import_sources::map_for(&app.state.db, source_id, db::import_sources::INDEXER)
                .await
                .unwrap()
                .get(&1)
                .copied()
                .expect("the imported Example Tracker indexer");
        let server = MockServer::start().await;
        let fake = FakeBookApp::new(kind, &fixture(kind));
        {
            let mut state = fake.lock().unwrap();
            state.torznabs.push(book_item(
                kind,
                "torznab",
                "Example Tracker (Prowlarr)",
                &format!("{}/1/api", prowlarr.uri()),
                "prowlarr-key",
                "5000",
                true,
            ));
        }
        mount_fake_book(&server, fake.clone()).await;
        let mut body = app_body(kind, kind, &server.uri(), "full");
        body["categories"] = json!([5000]);
        let entry = app.create_app(body).await;
        let app_id = entry["id"].as_i64().unwrap();
        let (status, preview) = app
            .owner(
                Method::GET,
                &format!("/api/v1/indexer-apps/{app_id}/takeover-preview"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{kind}: {preview}");
        assert!(fake.lock().unwrap().writes().is_empty(), "{kind}");
        let candidates = preview["candidates"].as_array().unwrap();
        assert_eq!(candidates.len(), 1, "{kind}: {preview}");
        let candidate = &candidates[0];
        assert_eq!(
            candidate["appIndexerKey"],
            json!("torznab:Example Tracker (Prowlarr)"),
            "{kind}: {preview}"
        );
        assert_eq!(
            candidate["localIndexerId"],
            json!(local_id),
            "{kind}: {preview}"
        );
        assert_eq!(candidate["canTakeOver"], json!(true), "{kind}: {preview}");
        let key = candidate["appIndexerKey"].as_str().unwrap().to_owned();
        let (status, taken) = app
            .owner(
                Method::POST,
                &format!("/api/v1/indexer-apps/{app_id}/takeover"),
                Some(json!({ "appIndexerKeys": [key] })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{kind}: {taken}");
        assert_eq!(taken["takenOver"], 1, "{kind}: {taken}");
        assert_eq!(
            taken["names"],
            json!(["Example Tracker"]),
            "{kind}: {taken}"
        );
        {
            let state = fake.lock().unwrap();
            let writes = state.writes();
            let (cmd, params) = writes.last().unwrap();
            assert_eq!(cmd, "changeProvider", "{kind}");
            if kind == "mylar3" {
                assert!(params.get("name").is_none(), "{kind}: {params:?}");
                assert_eq!(
                    params.get("prov_id").map(String::as_str),
                    Some("7"),
                    "{kind}: {params:?}"
                );
            } else {
                assert_eq!(
                    params.get("name").map(String::as_str),
                    Some("Example Tracker (Prowlarr)"),
                    "{kind}"
                );
                assert!(params.get("prov_id").is_none(), "{kind}: {params:?}");
            }
            assert_eq!(
                params.get("altername").map(String::as_str),
                Some("Example Tracker"),
                "{kind}"
            );
            assert_eq!(
                params.get("host").map(String::as_str),
                Some(format!("http://{HOST}/prowlarr/{local_id}/api").as_str()),
                "{kind}"
            );
        }
        let writes_before = fake.lock().unwrap().writes().len();
        let (status, report) = app
            .owner(
                Method::POST,
                &format!("/api/v1/indexer-apps/{app_id}/sync"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{kind}: {report}");
        assert_eq!(report["unchanged"], 1, "{kind}: {report}");
        assert_eq!(report["created"], 0, "{kind}: {report}");
        assert_eq!(fake.lock().unwrap().writes().len(), writes_before, "{kind}");
    }
}

#[tokio::test]
async fn book_off_level_never_contacts_the_app() {
    for kind in ["mylar3", "lazylibrarian"] {
        let app = App::new().await;
        let server = MockServer::start().await;
        let fake = FakeBookApp::new(kind, &fixture(kind));
        mount_fake_book(&server, fake.clone()).await;
        app.add_indexer(
            "Book Tracker",
            "torznab",
            "http://tracker.example/api",
            json!([7030]),
        )
        .await;
        let mut body = app_body(kind, kind, &server.uri(), "off");
        body["categories"] = json!([7030]);
        let entry = app.create_app(body).await;
        let app_id = entry["id"].as_i64().unwrap();
        let (status, report) = app
            .owner(
                Method::POST,
                &format!("/api/v1/indexer-apps/{app_id}/sync"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{kind}: {report}");
        assert_eq!(report["created"], 0, "{kind}: {report}");
        assert!(fake.lock().unwrap().requests.is_empty(), "{kind}");
    }
}

#[tokio::test]
async fn an_offline_or_refused_book_app_does_not_stop_the_others() {
    let app = App::new().await;
    let working = MockServer::start().await;
    let fake_working = FakeBookApp::new("mylar3", &fixture("mylar3"));
    mount_fake_book(&working, fake_working.clone()).await;
    let offline = MockServer::start().await;
    let fake_offline = FakeBookApp::new("lazylibrarian", &fixture("lazylibrarian"));
    fake_offline.lock().unwrap().offline = Some(503);
    mount_fake_book(&offline, fake_offline.clone()).await;
    let refused = MockServer::start().await;
    let fake_refused = FakeBookApp::new("mylar3", &fixture("mylar3"));
    mount_fake_book(&refused, fake_refused.clone()).await;
    app.add_indexer(
        "Book Tracker",
        "torznab",
        "http://tracker.example/api",
        json!([7030]),
    )
    .await;
    let mut working_body = app_body("mylar3", "Working", &working.uri(), "full");
    working_body["categories"] = json!([7030]);
    let working_entry = app.create_app(working_body).await;
    let mut offline_body = app_body("lazylibrarian", "Offline", &offline.uri(), "full");
    offline_body["categories"] = json!([7030]);
    let offline_entry = app.create_app(offline_body).await;
    let mut refused_body = app_body("mylar3", "Refused", &refused.uri(), "full");
    refused_body["categories"] = json!([7030]);
    refused_body["apiKey"] = json!("wrong-key");
    let refused_entry = app.create_app(refused_body).await;
    let (status, report) = app
        .owner(Method::POST, "/api/v1/indexer-apps/sync", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    let apps = report["apps"].as_array().unwrap();
    let outcome = |id: &Value| {
        apps.iter()
            .find(|row| row["appId"] == id["id"])
            .unwrap()
            .clone()
    };
    let working = outcome(&working_entry);
    assert_eq!(working["ok"], true, "{working}");
    assert_eq!(working["report"]["created"], 1, "{working}");
    let offline = outcome(&offline_entry);
    assert_eq!(offline["ok"], false, "{offline}");
    assert!(
        offline["error"].as_str().unwrap().contains("HTTP 503"),
        "{offline}"
    );
    let refused = outcome(&refused_entry);
    assert_eq!(refused["ok"], false, "{refused}");
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("refused the API key"),
        "{refused}"
    );
    assert_eq!(fake_working.lock().unwrap().writes().len(), 1);
}

#[tokio::test]
async fn book_protocol_change_replaces_the_provider_and_link() {
    for kind in ["mylar3", "lazylibrarian"] {
        let app = App::new().await;
        let server = MockServer::start().await;
        let fake = FakeBookApp::new(kind, &fixture(kind));
        mount_fake_book(&server, fake.clone()).await;
        let local_id = app
            .add_indexer(
                "Book Tracker",
                "torznab",
                "http://tracker.example/api",
                json!([7030]),
            )
            .await;
        let mut body = app_body(kind, kind, &server.uri(), "full");
        body["categories"] = json!([7030]);
        let entry = app.create_app(body).await;
        let app_id = entry["id"].as_i64().unwrap();
        let (status, report) = app
            .owner(
                Method::POST,
                &format!("/api/v1/indexer-apps/{app_id}/sync"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{kind}: {report}");
        assert_eq!(report["created"], 1, "{kind}: {report}");

        let stored = db::indexers::find(&app.state.db, local_id as i32)
            .await
            .unwrap()
            .unwrap()
            .model;
        let mut active: indexers::ActiveModel = stored.into();
        active.kind = Set("newznab".into());
        active.update(&app.state.db).await.unwrap();
        let (status, report) = app
            .owner(
                Method::POST,
                &format!("/api/v1/indexer-apps/{app_id}/sync"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{kind}: {report}");
        assert_eq!(report["updated"], 1, "{kind}: {report}");
        assert_eq!(report["created"], 0, "{kind}: {report}");
        {
            let state = fake.lock().unwrap();
            let names = state.provider_names();
            assert_eq!(
                names.get("Book Tracker").map(String::as_str),
                Some("newznab"),
                "{kind}: {names:?}"
            );
            assert_eq!(names.len(), 3, "{kind}: {names:?}");
        }
        let writes_before = fake.lock().unwrap().writes().len();
        let (status, second) = app
            .owner(
                Method::POST,
                &format!("/api/v1/indexer-apps/{app_id}/sync"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{kind}: {second}");
        assert_eq!(second["unchanged"], 1, "{kind}: {second}");
        assert_eq!(second["updated"], 0, "{kind}: {second}");
        assert_eq!(fake.lock().unwrap().writes().len(), writes_before, "{kind}");
    }
}

#[tokio::test]
async fn book_delete_of_an_already_removed_provider_is_not_an_error() {
    for kind in ["mylar3", "lazylibrarian"] {
        let app = App::new().await;
        let server = MockServer::start().await;
        let fake = FakeBookApp::new(kind, &fixture(kind));
        mount_fake_book(&server, fake.clone()).await;
        let local_id = app
            .add_indexer(
                "Book Tracker",
                "torznab",
                "http://tracker.example/api",
                json!([7030]),
            )
            .await;
        let mut body = app_body(kind, kind, &server.uri(), "full");
        body["categories"] = json!([7030]);
        let entry = app.create_app(body).await;
        let app_id = entry["id"].as_i64().unwrap();
        app.owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
        fake.lock().unwrap().missing_delete = true;
        app.owner(
            Method::POST,
            "/api/v1/indexers/bulk-delete",
            Some(json!({ "ids": [local_id] })),
        )
        .await;
        let (status, report) = app
            .owner(
                Method::POST,
                &format!("/api/v1/indexer-apps/{app_id}/sync"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{kind}: {report}");
        assert_eq!(report["removed"], 0, "{kind}: {report}");
        assert!(
            report["notes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|note| note.as_str().unwrap().contains("already gone")),
            "{kind}: {report}"
        );
        let links = db::indexer_apps::links_for(&app.state.db, app_id as i32)
            .await
            .unwrap();
        assert!(links.is_empty(), "{kind}: {links:?}");
    }
}

#[tokio::test]
async fn book_mylar_case_only_rename_and_newznab_uid_survive_full_sync() {
    for kind in ["mylar3", "lazylibrarian"] {
        let app = App::new().await;
        let server = MockServer::start().await;
        let fake = FakeBookApp::new(kind, &fixture(kind));
        mount_fake_book(&server, fake.clone()).await;
        let local_id = app
            .add_indexer(
                "Book Tracker",
                "torznab",
                "http://tracker.example/api",
                json!([7030]),
            )
            .await;
        let mut body = app_body(kind, kind, &server.uri(), "full");
        body["categories"] = json!([7030]);
        let entry = app.create_app(body).await;
        let app_id = entry["id"].as_i64().unwrap();
        app.owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
        let (status, reply) = app
            .owner(
                Method::PATCH,
                &format!("/api/v1/indexers/{local_id}"),
                Some(json!({ "name": "book tracker" })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{kind}: {reply}");
        let (status, report) = app
            .owner(
                Method::POST,
                &format!("/api/v1/indexer-apps/{app_id}/sync"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{kind}: {report}");
        assert_eq!(report["updated"], 1, "{kind}: {report}");
        assert!(
            fake.lock()
                .unwrap()
                .provider_names()
                .contains_key("book tracker"),
            "{kind}: {:?}",
            fake.lock().unwrap().provider_names()
        );
        let writes_before = fake.lock().unwrap().writes().len();
        let (status, second) = app
            .owner(
                Method::POST,
                &format!("/api/v1/indexer-apps/{app_id}/sync"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{kind}: {second}");
        assert_eq!(second["unchanged"], 1, "{kind}: {second}");
        assert_eq!(fake.lock().unwrap().writes().len(), writes_before, "{kind}");
    }

    let app = App::new().await;
    let server = MockServer::start().await;
    let fake = FakeBookApp::new("mylar3", &fixture("mylar3"));
    mount_fake_book(&server, fake.clone()).await;
    let local_id = app
        .add_indexer(
            "Book Newznab",
            "newznab",
            "http://newznab.example/api",
            json!([7030]),
        )
        .await;
    let mut body = app_body("mylar3", "Mylar", &server.uri(), "full");
    body["categories"] = json!([7030]);
    let entry = app.create_app(body).await;
    let app_id = entry["id"].as_i64().unwrap();
    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["created"], 1, "{report}");
    {
        let mut state = fake.lock().unwrap();
        let position = state
            .newznabs
            .iter()
            .position(|item| state.item_name(item) == "Book Newznab")
            .unwrap();
        state.newznabs[position]["uid"] = json!("existing-uid");
    }
    let (status, reply) = app
        .owner(
            Method::PATCH,
            &format!("/api/v1/indexers/{local_id}"),
            Some(json!({ "name": "Book Newznab Renamed" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["updated"], 1, "{report}");
    {
        let state = fake.lock().unwrap();
        let item = state
            .newznabs
            .iter()
            .find(|item| state.item_name(item) == "Book Newznab Renamed")
            .unwrap();
        assert_eq!(item["uid"], json!("existing-uid"));
        let writes = state.writes();
        let (cmd, params) = writes.last().unwrap();
        assert_eq!(cmd, "changeProvider");
        assert_eq!(params.get("uid").map(String::as_str), Some("existing-uid"));
        assert_eq!(params.get("prov_id").map(String::as_str), Some("6"));
        assert!(params.get("name").is_none());
    }
    let writes_before = fake.lock().unwrap().writes().len();
    let (status, second) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(second["unchanged"], 1, "{second}");
    assert_eq!(fake.lock().unwrap().writes().len(), writes_before);
}

#[tokio::test]
async fn lazylibrarian_categories_are_restricted_and_stable_across_syncs() {
    let app = App::new().await;
    let server = MockServer::start().await;
    let fake = FakeBookApp::new("lazylibrarian", &fixture("lazylibrarian"));
    mount_fake_book(&server, fake.clone()).await;
    app.add_indexer(
        "Book Tracker",
        "torznab",
        "http://tracker.example/api",
        json!([2000, 7030]),
    )
    .await;
    let mut body = app_body("lazylibrarian", "Lazy", &server.uri(), "full");
    body["categories"] = json!([2000, 7030]);
    let entry = app.create_app(body).await;
    let app_id = entry["id"].as_i64().unwrap();
    let (status, report) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["created"], 1, "{report}");
    {
        let state = fake.lock().unwrap();
        let (_, params) = state.writes().last().unwrap().clone();
        assert_eq!(params.get("categories").map(String::as_str), Some("7030"));
    }
    let writes_before = fake.lock().unwrap().writes().len();
    let (status, second) = app
        .owner(
            Method::POST,
            &format!("/api/v1/indexer-apps/{app_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(second["unchanged"], 1, "{second}");
    assert_eq!(second["updated"], 0, "{second}");
    assert_eq!(fake.lock().unwrap().writes().len(), writes_before);
}

#[tokio::test]
async fn book_takeover_preview_rejects_a_provider_type_mismatch() {
    for kind in ["mylar3", "lazylibrarian"] {
        let app = App::new().await;
        let (status, source) = app
            .owner(
                Method::POST,
                "/api/v1/import-sources",
                Some(json!({
                    "kind": "prowlarr",
                    "name": "Prowlarr",
                    "url": "http://prowlarr.example:9696",
                    "apiKey": "prowlarr-key",
                    "resources": ["indexers"],
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{kind}: {source}");
        app.add_indexer(
            "Example Tracker",
            "newznab",
            "http://tracker.example/api",
            json!([5000]),
        )
        .await;
        let server = MockServer::start().await;
        let fake = FakeBookApp::new(kind, &fixture(kind));
        {
            let mut state = fake.lock().unwrap();
            state.torznabs.push(book_item(
                kind,
                "torznab",
                "Example Tracker",
                "http://prowlarr.example:9696/1/api",
                "prowlarr-key",
                "5000",
                true,
            ));
        }
        mount_fake_book(&server, fake.clone()).await;
        let mut body = app_body(kind, kind, &server.uri(), "full");
        body["categories"] = json!([5000]);
        let entry = app.create_app(body).await;
        let app_id = entry["id"].as_i64().unwrap();
        let (status, preview) = app
            .owner(
                Method::GET,
                &format!("/api/v1/indexer-apps/{app_id}/takeover-preview"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{kind}: {preview}");
        let candidates = preview["candidates"].as_array().unwrap();
        assert_eq!(candidates.len(), 1, "{kind}: {preview}");
        assert_eq!(
            candidates[0]["canTakeOver"],
            json!(false),
            "{kind}: {preview}"
        );
        assert!(
            preview["notes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|note| note.as_str().unwrap().contains("provider")),
            "{kind}: {preview}"
        );
    }
}

#[tokio::test]
async fn book_takeover_handles_missing_and_duplicate_app_indexer_keys() {
    for kind in ["mylar3", "lazylibrarian"] {
        let app = App::new().await;
        let (status, source) = app
            .owner(
                Method::POST,
                "/api/v1/import-sources",
                Some(json!({
                    "kind": "prowlarr",
                    "name": "Prowlarr",
                    "url": "http://prowlarr.example:9696",
                    "apiKey": "prowlarr-key",
                    "resources": ["indexers"],
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{kind}: {source}");
        app.add_indexer(
            "Example Tracker",
            "torznab",
            "http://tracker.example/api",
            json!([5000]),
        )
        .await;
        let server = MockServer::start().await;
        let fake = FakeBookApp::new(kind, &fixture(kind));
        {
            let mut state = fake.lock().unwrap();
            state.torznabs.push(book_item(
                kind,
                "torznab",
                "Example Tracker",
                "http://prowlarr.example:9696/1/api",
                "prowlarr-key",
                "5000",
                true,
            ));
        }
        mount_fake_book(&server, fake.clone()).await;
        let mut body = app_body(kind, kind, &server.uri(), "full");
        body["categories"] = json!([5000]);
        let entry = app.create_app(body).await;
        let app_id = entry["id"].as_i64().unwrap();
        for request in [
            json!({}),
            json!({ "appIndexerKeys": [] }),
            json!({ "appIndexerKeys": ["torznab:Missing"] }),
        ] {
            let (status, reply) = app
                .owner(
                    Method::POST,
                    &format!("/api/v1/indexer-apps/{app_id}/takeover"),
                    Some(request),
                )
                .await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{kind}: {reply}");
            assert_eq!(
                reply["errors"][0]["field"], "appIndexerKeys",
                "{kind}: {reply}"
            );
        }
        assert!(fake.lock().unwrap().writes().is_empty(), "{kind}");
        let key = "torznab:Example Tracker".to_owned();
        let (status, taken) = app
            .owner(
                Method::POST,
                &format!("/api/v1/indexer-apps/{app_id}/takeover"),
                Some(json!({ "appIndexerKeys": [key, key] })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{kind}: {taken}");
        assert_eq!(taken["takenOver"], 1, "{kind}: {taken}");
        assert_eq!(fake.lock().unwrap().writes().len(), 1, "{kind}");
    }
}

#[tokio::test]
async fn book_uppercase_delete_and_categories_round_trip() {
    for kind in ["mylar3", "lazylibrarian"] {
        let app = App::new().await;
        let server = MockServer::start().await;
        let fake = FakeBookApp::new(kind, &fixture(kind));
        mount_fake_book(&server, fake.clone()).await;
        let local_id = app
            .add_indexer(
                "UPPER Case Tracker",
                "torznab",
                "http://tracker.example/api",
                json!([7000, 7030]),
            )
            .await;
        let mut body = app_body(kind, kind, &server.uri(), "full");
        body["categories"] = json!([7000, 7030]);
        let entry = app.create_app(body).await;
        let app_id = entry["id"].as_i64().unwrap();
        let (status, report) = app
            .owner(
                Method::POST,
                &format!("/api/v1/indexer-apps/{app_id}/sync"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{kind}: {report}");
        assert_eq!(report["created"], 1, "{kind}: {report}");
        let writes_before = fake.lock().unwrap().writes().len();
        let (status, second) = app
            .owner(
                Method::POST,
                &format!("/api/v1/indexer-apps/{app_id}/sync"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{kind}: {second}");
        assert_eq!(second["unchanged"], 1, "{kind}: {second}");
        assert_eq!(fake.lock().unwrap().writes().len(), writes_before, "{kind}");
        app.owner(
            Method::POST,
            "/api/v1/indexers/bulk-delete",
            Some(json!({ "ids": [local_id] })),
        )
        .await;
        let (status, report) = app
            .owner(
                Method::POST,
                &format!("/api/v1/indexer-apps/{app_id}/sync"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{kind}: {report}");
        assert_eq!(report["removed"], 1, "{kind}: {report}");
        assert!(
            !fake
                .lock()
                .unwrap()
                .provider_names()
                .contains_key("UPPER Case Tracker"),
            "{kind}"
        );
    }
}
