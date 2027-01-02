//! Read-only Prowlarr v1 API subset used by companion tools (issue #732,
//! `docs/14-compatibility.md`, section F). Mounted at `/prowlarr/api/v1`.

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::marker::PhantomData;
use std::task::{Context, Poll};

use arr_compat::prowlarr::dto::{
    Field, IndexerCapabilityResource, IndexerCategory, IndexerResource, IndexerStatusResource,
    ReleaseResource, SystemResource,
};
use arr_compat::prowlarr::{MASKED_VALUE, PROWLARR_VERSION, URL_BASE};
use axum::extract::{FromRequestParts, Path, Request, State};
use axum::http::request::Parts;
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use db::secret::decrypt;
use serde::Serialize;
use serde_json::{Value, json};
use tokio::task::JoinSet;
use tower::Service;
use unseenarr_core::indexer::{
    self, Caps, Category, FeedMode, IndexerError, IndexerRelease, MovieQuery, PageRequest,
    SearchMode, TvQuery,
};
use unseenarr_core::permission::Permission;
use unseenarr_core::scoring::{Protocol, normalize_release_title};

use crate::AppState;
use crate::access::{
    ApiKeyRejection, Caller, RequiredPermission, caller_from_api_key, presented_api_key,
};
use crate::indexer_backoff::{
    IndexerFailure, format_timestamp, record_failure, record_success, skipped_message,
};
use crate::indexer_factory::{BuildError, IndexerFactory};
use crate::indexer_history::recorded_client;
use crate::indexer_limits;
use crate::prowlarr_feed::{self, QueryParams};

/// Mount prefix of the read-only Prowlarr v1 API.
pub(crate) const API_BASE: &str = "/prowlarr/api/v1";

/// Every supported Prowlarr v1 route, relative to [`API_BASE`].
/// Unsupported paths and methods answer 404, never an empty success.
pub(crate) fn routes(state: &AppState) -> Router<AppState> {
    Router::new()
        .route("/system/status", get(system_status))
        .route("/indexer", get(list_indexers))
        .route("/indexer/{id}", get(get_indexer))
        .route("/indexerstatus", get(list_indexer_status))
        .route("/search", get(search))
        .fallback(not_found)
        .method_not_allowed_fallback(not_found)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            require_api_key,
        ))
}

/// Service mounted at [`API_BASE`]. Lowercases the remaining path before
/// routing, as Prowlarr's ASP.NET routes do, while keeping the query string.
#[derive(Clone)]
pub(crate) struct ProwlarrApiService {
    inner: Router,
}

pub(crate) fn service(state: &AppState) -> ProwlarrApiService {
    ProwlarrApiService {
        inner: routes(state).with_state(state.clone()),
    }
}

impl Service<Request> for ProwlarrApiService {
    type Response = Response;
    type Error = Infallible;
    type Future = <Router as Service<Request>>::Future;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        <Router as Service<Request>>::poll_ready(&mut self.inner, cx)
    }

    fn call(&mut self, mut req: Request) -> Self::Future {
        let normalized = crate::compat::lowercase_uri_path(req.uri());
        *req.uri_mut() = normalized;
        self.inner.call(req)
    }
}

#[derive(Debug)]
struct ProwlarrError {
    status: StatusCode,
    message: String,
    description: Option<String>,
}

impl ProwlarrError {
    fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
            description: None,
        }
    }

    fn unauthorized() -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "Unauthorized")
    }

    fn forbidden(permission: Permission) -> Self {
        Self {
            status: StatusCode::FORBIDDEN,
            message: "Forbidden".to_owned(),
            description: Some(format!("missing permission `{permission}`")),
        }
    }

    fn not_found() -> Self {
        Self::new(StatusCode::NOT_FOUND, "Not Found")
    }

    fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }

    fn internal() -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error")
    }
}

#[derive(Serialize)]
struct ErrorBody {
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
}

impl IntoResponse for ProwlarrError {
    fn into_response(self) -> Response {
        let body = ErrorBody {
            message: self.message,
            description: self.description,
        };
        (
            self.status,
            [(header::CONTENT_TYPE, "application/json")],
            Json(body),
        )
            .into_response()
    }
}

/// Authenticated caller with a Prowlarr `X-Api-Key` or `?apikey=` key.
struct ProwlarrCaller<P: RequiredPermission>(Caller, PhantomData<P>);

impl<P: RequiredPermission> FromRequestParts<AppState> for ProwlarrCaller<P> {
    type Rejection = ProwlarrError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let caller = match parts.extensions.get::<Caller>() {
            Some(caller) => caller.clone(),
            None => authenticate_key(state, parts).await?,
        };
        if !caller.has(P::PERMISSION) {
            return Err(ProwlarrError::forbidden(P::PERMISSION));
        }
        Ok(Self(caller, PhantomData))
    }
}

async fn authenticate_key(state: &AppState, parts: &Parts) -> Result<Caller, ProwlarrError> {
    let Some(key) = presented_api_key(parts) else {
        return Err(ProwlarrError::unauthorized());
    };
    if key.trim().is_empty() {
        return Err(ProwlarrError::unauthorized());
    }
    caller_from_api_key(state, &key)
        .await
        .map_err(|rejection| match rejection {
            ApiKeyRejection::Unauthorized => ProwlarrError::unauthorized(),
            ApiKeyRejection::Internal => ProwlarrError::internal(),
        })
}

async fn require_api_key(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let (mut parts, body) = request.into_parts();
    match authenticate_key(&state, &parts).await {
        Ok(caller) => {
            parts.extensions.insert(caller);
            next.run(Request::from_parts(parts, body)).await
        }
        Err(error) => error.into_response(),
    }
}

async fn not_found() -> ProwlarrError {
    ProwlarrError::not_found()
}

fn db_failed(error: impl std::fmt::Display) -> ProwlarrError {
    tracing::error!(%error, "prowlarr v1 api");
    ProwlarrError::internal()
}

async fn system_status(
    _: ProwlarrCaller<crate::access::IndexersRead>,
    State(state): State<AppState>,
) -> Result<Json<SystemResource>, ProwlarrError> {
    let sqlite_version = db::sqlite_version(&state.db).await.map_err(db_failed)?;
    let startup_path = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(|dir| dir.to_string_lossy().into_owned()))
        .unwrap_or_default();
    let app_data = state
        .logs_dir
        .parent()
        .map(|dir| dir.to_string_lossy().into_owned())
        .unwrap_or_default();
    Ok(Json(SystemResource {
        version: PROWLARR_VERSION.to_owned(),
        database_version: sqlite_version,
        startup_path,
        app_data,
        os_name: std::env::consts::OS.to_owned(),
        start_time: state.started_at.clone(),
        url_base: format!("{}{URL_BASE}", state.base_path),
        ..SystemResource::default()
    }))
}

fn stored_categories(value: &Value) -> Vec<i32> {
    serde_json::from_value::<Vec<i32>>(value.clone()).unwrap_or_default()
}

fn category_ids(model: &db::entities::indexers::Model) -> Vec<i32> {
    let mut ids = stored_categories(&model.categories);
    ids.extend(stored_categories(&model.tv_categories));
    ids.retain(|id| *id > 0);
    ids.sort_unstable();
    ids.dedup();
    ids
}

fn category_name(id: u32) -> String {
    definitions::categories::standard_category_by_id(id).map_or_else(
        || format!("Category {id}"),
        |category| category.name.to_owned(),
    )
}

fn category_node(id: i32) -> IndexerCategory {
    let name = u32::try_from(id)
        .ok()
        .map(category_name)
        .unwrap_or_else(|| format!("Category {id}"));
    IndexerCategory {
        id,
        name,
        ..IndexerCategory::default()
    }
}

fn category_tree_from_pairs<I: IntoIterator<Item = (i32, String)>>(
    entries: I,
) -> Vec<IndexerCategory> {
    let mut parents: HashMap<i32, IndexerCategory> = HashMap::new();
    for (id, name) in entries {
        if id <= 0 {
            continue;
        }
        let make_node = |id: i32, name: Option<&str>| {
            let mut node = category_node(id);
            if let Some(name) = name.filter(|name| !name.trim().is_empty()) {
                node.name = name.to_owned();
            }
            node
        };
        let parent = (id / 1000) * 1000;
        if matches!(
            parent,
            1000 | 2000 | 3000 | 4000 | 5000 | 6000 | 7000 | 8000
        ) && parent != id
        {
            let entry = parents.entry(parent).or_insert_with(|| {
                let mut node = make_node(parent, None);
                node.sub_categories = Some(Vec::new());
                node
            });
            let children = entry.sub_categories.get_or_insert_with(Vec::new);
            if !children.iter().any(|child| child.id == id) {
                children.push(make_node(id, Some(&name)));
            }
        } else {
            parents
                .entry(id)
                .or_insert_with(|| make_node(id, Some(&name)));
        }
    }
    let mut tree: Vec<IndexerCategory> = parents.into_values().collect();
    for node in &mut tree {
        if let Some(children) = &mut node.sub_categories {
            children.sort_by_key(|child| child.id);
        }
    }
    tree.sort_by_key(|node| node.id);
    tree
}

fn category_tree(ids: &[i32]) -> Vec<IndexerCategory> {
    let mut entries: Vec<(i32, String)> = ids
        .iter()
        .map(|&id| {
            let name = u32::try_from(id)
                .ok()
                .map(category_name)
                .unwrap_or_else(|| format!("Category {id}"));
            (id, name)
        })
        .collect();
    entries.sort_by_key(|(id, _)| *id);
    category_tree_from_pairs(entries)
}

fn category_tree_from_caps(categories: &[Category]) -> Vec<IndexerCategory> {
    let entries = categories.iter().filter_map(|category| {
        let id = i32::try_from(category.id).ok()?;
        Some((id, category.name.clone()))
    });
    category_tree_from_pairs(entries)
}

const SEARCH_PARAMS: &[&str] = &["q"];
const TV_SEARCH_PARAMS: &[&str] = &[
    "q", "season", "ep", "imdbId", "tvdbId", "rId", "tvMazeId", "traktId", "tmdbId", "doubanId",
    "genre", "year",
];
const MOVIE_SEARCH_PARAMS: &[&str] = &[
    "q",
    "imdbId",
    "tmdbId",
    "imdbTitle",
    "imdbYear",
    "traktId",
    "genre",
    "doubanId",
    "year",
];
const MUSIC_SEARCH_PARAMS: &[&str] = &["q", "album", "artist", "label", "year", "genre", "track"];
const BOOK_SEARCH_PARAMS: &[&str] = &["q", "title", "author", "publisher", "genre", "year"];

fn prowlarr_param(param: &str) -> Option<&'static str> {
    match param.to_ascii_lowercase().as_str() {
        "q" => Some("q"),
        "season" => Some("season"),
        "ep" => Some("ep"),
        "imdbid" => Some("imdbId"),
        "tvdbid" => Some("tvdbId"),
        "rid" => Some("rId"),
        "tvmazeid" => Some("tvMazeId"),
        "traktid" => Some("traktId"),
        "tmdbid" => Some("tmdbId"),
        "doubanid" => Some("doubanId"),
        "genre" => Some("genre"),
        "year" => Some("year"),
        "album" => Some("album"),
        "artist" => Some("artist"),
        "label" => Some("label"),
        "track" => Some("track"),
        "title" => Some("title"),
        "author" => Some("author"),
        "publisher" => Some("publisher"),
        "imdbtitle" => Some("imdbTitle"),
        "imdbyear" => Some("imdbYear"),
        _ => None,
    }
}

fn capability_params(mode: Option<&SearchMode>, allowed: &[&str]) -> Vec<String> {
    let Some(mode) = mode else {
        return Vec::new();
    };
    let mut params = Vec::new();
    for raw in &mode.params {
        let Some(mapped) = prowlarr_param(raw) else {
            continue;
        };
        if allowed.contains(&mapped) && !params.iter().any(|param| param == mapped) {
            params.push(mapped.to_owned());
        }
    }
    params
}

fn capabilities_from_caps(
    caps: &Caps,
    fallback_categories: Vec<IndexerCategory>,
) -> IndexerCapabilityResource {
    let categories = if caps.categories.is_empty() {
        fallback_categories
    } else {
        category_tree_from_caps(&caps.categories)
    };
    IndexerCapabilityResource {
        limits_max: caps.limits_max.and_then(|value| i32::try_from(value).ok()),
        limits_default: caps
            .limits_default
            .and_then(|value| i32::try_from(value).ok()),
        categories,
        supports_raw_search: caps.search.as_ref().is_some_and(|mode| mode.supports("q")),
        search_params: capability_params(caps.search.as_ref(), SEARCH_PARAMS),
        tv_search_params: capability_params(caps.tv_search.as_ref(), TV_SEARCH_PARAMS),
        movie_search_params: capability_params(caps.movie_search.as_ref(), MOVIE_SEARCH_PARAMS),
        music_search_params: capability_params(caps.music_search.as_ref(), MUSIC_SEARCH_PARAMS),
        book_search_params: capability_params(caps.book_search.as_ref(), BOOK_SEARCH_PARAMS),
        ..IndexerCapabilityResource::default()
    }
}

fn empty_capabilities(categories: Vec<IndexerCategory>) -> IndexerCapabilityResource {
    IndexerCapabilityResource {
        categories,
        supports_raw_search: false,
        search_params: Vec::new(),
        tv_search_params: Vec::new(),
        movie_search_params: Vec::new(),
        music_search_params: Vec::new(),
        book_search_params: Vec::new(),
        limits_max: None,
        limits_default: None,
        ..IndexerCapabilityResource::default()
    }
}

fn indexer_field(
    order: i32,
    name: &str,
    label: &str,
    kind: &str,
    privacy: &str,
    value: Value,
) -> Field {
    Field {
        order,
        name: name.to_owned(),
        label: label.to_owned(),
        value: Some(value),
        kind: kind.to_owned(),
        privacy: privacy.to_owned(),
        ..Field::default()
    }
}

fn indexer_fields(model: &db::entities::indexers::Model, cardigann: bool) -> Vec<Field> {
    let api_key = if model.api_key.is_empty() {
        String::new()
    } else {
        MASKED_VALUE.to_owned()
    };
    let mut fields = Vec::new();
    let mut order = 0;
    if cardigann {
        let definition = model.definition_id.clone().unwrap_or_default();
        fields.push(indexer_field(
            0,
            "definitionFile",
            "Prowlarr indexer",
            "select",
            "normal",
            json!(definition),
        ));
        order = 1;
    }
    fields.push(indexer_field(
        order,
        "baseUrl",
        "Base URL",
        "textbox",
        "normal",
        json!(model.url),
    ));
    fields.push(indexer_field(
        order + 1,
        "apiKey",
        "API Key",
        "textbox",
        "apiKey",
        json!(api_key),
    ));
    fields.push(indexer_field(
        order + 2,
        "categories",
        "Categories",
        "select",
        "normal",
        json!(category_ids(model)),
    ));
    if cardigann {
        let mut field = indexer_field(
            order + 3,
            "minimumSeeders",
            "Minimum Seeders",
            "number",
            "normal",
            json!(model.minimum_seeders.unwrap_or(0)),
        );
        field.advanced = true;
        fields.push(field);
    }
    fields
}

fn definition_privacy(definition: &definitions::Definition) -> &'static str {
    match definition.indexer_type {
        definitions::IndexerType::Public => "public",
        definitions::IndexerType::SemiPrivate => "semiPrivate",
        definitions::IndexerType::Private => "private",
    }
}

async fn indexer_resource(state: &AppState, stored: &db::indexers::Indexer) -> IndexerResource {
    let model = &stored.model;
    let usenet = model.kind == indexer::NEWZNAB;
    let cardigann = model.kind == indexer::CARDIGANN;
    let definition = if cardigann {
        match model.definition_id.as_deref() {
            Some(definition_id) => crate::indexer_factory::load_definition(state, definition_id)
                .await
                .ok(),
            None => None,
        }
    } else {
        None
    };
    let (implementation_name, config_contract) = match model.kind.as_str() {
        indexer::TORZNAB => ("Torznab", "TorznabSettings"),
        indexer::NEWZNAB => ("Newznab", "NewznabSettings"),
        indexer::CARDIGANN => ("Cardigann", "CardigannSettings"),
        _ => ("Indexer", "IndexerSettings"),
    };
    let definition_name = definition
        .as_ref()
        .map(|definition| definition.id.clone())
        .or_else(|| model.definition_id.clone())
        .unwrap_or_else(|| model.kind.to_ascii_lowercase());
    let privacy = definition
        .as_ref()
        .map_or("private", definition_privacy)
        .to_owned();
    let info_link = if cardigann {
        "https://wiki.servarr.com/prowlarr/supported-indexers".to_owned()
    } else {
        format!(
            "https://wiki.servarr.com/prowlarr/supported-indexers#{}",
            implementation_name.to_ascii_lowercase()
        )
    };
    let stored_tree = category_tree(&category_ids(model));
    let capabilities = match state
        .indexer_caps
        .cached(model.id, &model.url, &model.kind, &model.api_key)
        .or_else(|| definition.as_ref().map(definitions::build_caps))
    {
        Some(caps) => capabilities_from_caps(&caps, stored_tree),
        None => empty_capabilities(stored_tree),
    };
    IndexerResource {
        id: model.id,
        name: model.name.clone(),
        fields: indexer_fields(model, cardigann),
        implementation: implementation_name.to_owned(),
        implementation_name: implementation_name.to_owned(),
        config_contract: config_contract.to_owned(),
        info_link,
        tags: stored.tags.clone(),
        indexer_urls: vec![model.url.clone()],
        definition_name,
        description: definition
            .as_ref()
            .map(|definition| definition.description.clone())
            .unwrap_or_default(),
        language: definition
            .as_ref()
            .map(|definition| definition.language.as_str().to_owned())
            .unwrap_or_else(|| "en-US".to_owned()),
        encoding: definition
            .as_ref()
            .map(|definition| definition.encoding.clone())
            .unwrap_or_else(|| "UTF-8".to_owned()),
        enable: model.enabled,
        redirect: usenet,
        supports_rss: true,
        supports_search: true,
        supports_redirect: usenet,
        supports_pagination: true,
        app_profile_id: 1,
        protocol: if usenet { "usenet" } else { "torrent" }.to_owned(),
        privacy,
        capabilities,
        priority: model.priority,
        download_client_id: 0,
        added: model.created_at.clone(),
        sort_name: normalize_release_title(&model.name),
        ..IndexerResource::default()
    }
}

async fn list_indexers(
    _: ProwlarrCaller<crate::access::IndexersRead>,
    State(state): State<AppState>,
) -> Result<Json<Vec<IndexerResource>>, ProwlarrError> {
    let indexers = db::indexers::list(&state.db).await.map_err(db_failed)?;
    let mut resources = Vec::with_capacity(indexers.len());
    for indexer in &indexers {
        resources.push(indexer_resource(&state, indexer).await);
    }
    Ok(Json(resources))
}

async fn get_indexer(
    _: ProwlarrCaller<crate::access::IndexersRead>,
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
) -> Result<Json<IndexerResource>, ProwlarrError> {
    let id = raw_id
        .parse::<i32>()
        .ok()
        .filter(|id| *id > 0)
        .ok_or_else(ProwlarrError::not_found)?;
    let indexer = db::indexers::find(&state.db, id)
        .await
        .map_err(db_failed)?
        .ok_or_else(ProwlarrError::not_found)?;
    Ok(Json(indexer_resource(&state, &indexer).await))
}

async fn list_indexer_status(
    _: ProwlarrCaller<crate::access::IndexersRead>,
    State(state): State<AppState>,
) -> Result<Json<Vec<IndexerStatusResource>>, ProwlarrError> {
    let now = Utc::now();
    let indexers = db::indexers::list(&state.db).await.map_err(db_failed)?;
    let statuses = indexers
        .into_iter()
        .filter_map(|stored| {
            let until = db::indexers::backed_off_until(&stored.model, now)?;
            Some(IndexerStatusResource {
                id: stored.model.id,
                indexer_id: stored.model.id,
                disabled_till: Some(format_timestamp(until)),
                ..IndexerStatusResource::default()
            })
        })
        .collect();
    Ok(Json(statuses))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ApiSearchKind {
    Search,
    Movie,
    Tv,
    Music,
    Book,
}

struct SearchRequest {
    query: String,
    kind: ApiSearchKind,
    requested_indexers: Vec<i32>,
    categories: Vec<i32>,
    limit: Option<u32>,
    offset: u32,
}

fn parse_ints(
    query: &QueryParams,
    name: &str,
    positive_only: bool,
) -> Result<Vec<i32>, ProwlarrError> {
    let mut ids = Vec::new();
    for raw in query.all_non_empty(name) {
        for part in raw.split(',') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            let value = part
                .parse::<i32>()
                .map_err(|_| ProwlarrError::bad_request(format!("Incorrect parameter ({name})")))?;
            if positive_only && value <= 0 {
                return Err(ProwlarrError::bad_request(format!(
                    "Incorrect parameter ({name})"
                )));
            }
            if !ids.contains(&value) {
                ids.push(value);
            }
        }
    }
    Ok(ids)
}

fn parse_non_negative(query: &QueryParams, name: &str) -> Result<Option<u32>, ProwlarrError> {
    let Some(raw) = query.non_empty(name) else {
        return Ok(None);
    };
    raw.parse::<i32>()
        .ok()
        .and_then(|value| u32::try_from(value).ok())
        .map(Some)
        .ok_or_else(|| ProwlarrError::bad_request(format!("Incorrect parameter ({name})")))
}

fn parse_search_request(query: &QueryParams) -> Result<SearchRequest, ProwlarrError> {
    let kind = match query
        .non_empty("type")
        .unwrap_or("search")
        .to_ascii_lowercase()
        .as_str()
    {
        "movie" => ApiSearchKind::Movie,
        "tvsearch" => ApiSearchKind::Tv,
        "music" => ApiSearchKind::Music,
        "book" => ApiSearchKind::Book,
        _ => ApiSearchKind::Search,
    };
    Ok(SearchRequest {
        query: query.non_empty("query").unwrap_or_default().to_owned(),
        kind,
        requested_indexers: parse_ints(query, "indexerIds", false)?,
        categories: parse_ints(query, "categories", true)?,
        limit: parse_non_negative(query, "limit")?,
        offset: parse_non_negative(query, "offset")?.unwrap_or(0),
    })
}

fn selected_indexer(model: &db::entities::indexers::Model, requested: &[i32]) -> bool {
    requested.contains(&model.id)
        || (requested.contains(&-1) && model.kind == indexer::NEWZNAB)
        || (requested.contains(&-2) && model.kind == indexer::TORZNAB)
}

fn imdb_number(value: Option<&str>) -> i32 {
    let Some(raw) = value else {
        return 0;
    };
    raw.trim()
        .trim_start_matches(['t', 'T'])
        .parse::<i32>()
        .unwrap_or(0)
}

fn indexer_flag_name(value: i32) -> Option<&'static str> {
    match value {
        1 => Some("G_Freeleech"),
        2 => Some("G_Halfleech"),
        4 => Some("G_DoubleUpload"),
        8 => Some("PTP_Golden"),
        16 => Some("PTP_Approved"),
        32 => Some("G_Internal"),
        64 => Some("AHD_Internal"),
        128 => Some("G_Scene"),
        256 => Some("G_Freeleech75"),
        512 => Some("G_Freeleech25"),
        1024 => Some("AHD_UserRelease"),
        2048 => Some("Nuked"),
        _ => None,
    }
}

fn release_category(id: u32) -> IndexerCategory {
    let name = category_name(id);
    IndexerCategory {
        id: i32::try_from(id).unwrap_or(i32::MAX),
        name,
        ..IndexerCategory::default()
    }
}

fn release_age(release: &IndexerRelease, now: DateTime<Utc>) -> (i32, f64, f64, String) {
    let Some(published) = release.posted_at() else {
        return (0, 0.0, 0.0, "0001-01-01T00:00:00Z".to_owned());
    };
    let seconds = now.signed_duration_since(published).num_seconds().max(0);
    let days = i32::try_from(seconds / 86_400).unwrap_or(i32::MAX);
    let hours = seconds as f64 / 3600.0;
    let minutes = seconds as f64 / 60.0;
    (
        days,
        hours,
        minutes,
        published.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string(),
    )
}

struct ReleaseLinkContext<'a> {
    state: &'a AppState,
    base: &'a str,
    api_key: &'a str,
    key_id: i32,
    expires_at_ms: u64,
}

fn release_resource(
    release: &IndexerRelease,
    indexer_id: i32,
    indexer_name: &str,
    links: &ReleaseLinkContext<'_>,
    now: DateTime<Utc>,
) -> Option<ReleaseResource> {
    let title = release.title.trim();
    let file = if title.is_empty() { "release" } else { title };
    let link = |target: Option<&str>| {
        let target = target.map(str::trim).filter(|target| !target.is_empty())?;
        let ticket = prowlarr_feed::Ticket {
            indexer_id,
            key_id: links.key_id,
            target: target.to_owned(),
            file: file.to_owned(),
            expires_at_ms: links.expires_at_ms,
        };
        prowlarr_feed::proxy_download_link(links.state, links.base, links.api_key, &ticket)
    };
    let download_url = link(release.download_url.as_deref());
    let magnet_url = link(release.magnet_url.as_deref());
    if download_url.is_none() && magnet_url.is_none() {
        return None;
    }
    let info_url = download_url.clone().or_else(|| magnet_url.clone());
    let (age, age_hours, age_minutes, publish_date) = release_age(release, now);
    let extension = match release.protocol {
        Protocol::Torrent => ".torrent",
        Protocol::Usenet => ".nzb",
    };
    let file_name = format!("{file}{extension}");
    Some(ReleaseResource {
        guid: prowlarr_feed::feed_guid(indexer_id, release),
        age,
        age_hours,
        age_minutes,
        size: release
            .size
            .map(|value| i64::try_from(value).unwrap_or(i64::MAX))
            .unwrap_or(0),
        files: release
            .files
            .map(|value| i32::try_from(value).unwrap_or(i32::MAX)),
        grabs: release
            .grabs
            .map(|value| i32::try_from(value).unwrap_or(i32::MAX)),
        indexer_id,
        indexer: indexer_name.to_owned(),
        title: release.title.clone(),
        sort_title: normalize_release_title(&release.title),
        imdb_id: imdb_number(release.imdb_id.as_deref()),
        tmdb_id: release.tmdb_id.unwrap_or(0),
        publish_date,
        download_url,
        info_url,
        indexer_flags: release
            .indexer_flags
            .iter()
            .filter_map(|flag| indexer_flag_name(*flag).map(str::to_owned))
            .collect(),
        categories: release
            .categories
            .iter()
            .map(|id| release_category(*id))
            .collect(),
        magnet_url,
        info_hash: release
            .info_hash
            .as_ref()
            .map(|hash| hash.to_ascii_lowercase()),
        seeders: release
            .seeders
            .map(|value| i32::try_from(value).unwrap_or(i32::MAX)),
        leechers: release
            .leechers()
            .map(|value| i32::try_from(value).unwrap_or(i32::MAX)),
        protocol: release.protocol.as_str().to_owned(),
        file_name,
        ..ReleaseResource::default()
    })
}

struct IndexerSearchTask {
    state: AppState,
    model: db::entities::indexers::Model,
    client: Box<dyn unseenarr_core::indexer::Indexer>,
    caps_cache: crate::indexer_caps::IndexerCapsCache,
    plain_key: String,
    query: String,
    search_kind: ApiSearchKind,
    categories: Vec<i32>,
    page: PageRequest,
}

struct IndexerBatch {
    order: usize,
    indexer_id: i32,
    indexer_name: String,
    priority: i32,
    releases: Vec<IndexerRelease>,
}

struct RankedRelease {
    indexer_id: i32,
    indexer_name: String,
    priority: i32,
    release: IndexerRelease,
}

fn has_usable_link(release: &IndexerRelease) -> bool {
    let present = |target: &Option<String>| {
        target
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty())
    };
    present(&release.download_url) || present(&release.magnet_url)
}

async fn record_search_failure(
    state: &AppState,
    model: &db::entities::indexers::Model,
    plain_key: &str,
    error: &IndexerError,
) {
    let failure = IndexerFailure::from_indexer(error);
    let safe = prowlarr_feed::scrub_upstream_text(model, plain_key, &failure.message);
    tracing::warn!(
        indexer_id = model.id,
        indexer = %model.name,
        error = %safe,
        "prowlarr v1 search indexer failed"
    );
    let _ = record_failure(state, model.id, &failure).await;
}

fn log_limit_skip(model: &db::entities::indexers::Model, message: &str) {
    tracing::warn!(
        indexer_id = model.id,
        indexer = %model.name,
        message,
        "prowlarr v1 search skipped indexer"
    );
}

async fn search_indexer(task: IndexerSearchTask) -> Vec<IndexerRelease> {
    let IndexerSearchTask {
        state,
        model,
        client,
        caps_cache,
        plain_key,
        query,
        search_kind,
        categories,
        page,
    } = task;
    let indexer_id = model.id;
    let mut reserved = false;
    let caps = match caps_cache.cached(indexer_id, &model.url, &model.kind, &model.api_key) {
        Some(caps) => caps,
        None => {
            if let Some(limit) = indexer_limits::reserve_query(&state, &model) {
                log_limit_skip(&model, &limit.message);
                return Vec::new();
            }
            reserved = true;
            match caps_cache
                .caps(
                    indexer_id,
                    &model.url,
                    &model.kind,
                    &model.api_key,
                    client.as_ref(),
                )
                .await
            {
                Ok(caps) => caps,
                Err(error) => {
                    if prowlarr_feed::is_local_indexer_error(&error) {
                        indexer_limits::refund_query(&state, &model);
                    }
                    record_search_failure(&state, &model, &plain_key, &error).await;
                    return Vec::new();
                }
            }
        }
    };
    if let ApiSearchKind::Music | ApiSearchKind::Book = search_kind {
        let mode = if search_kind == ApiSearchKind::Music {
            FeedMode::Music
        } else {
            FeedMode::Book
        };
        if !prowlarr_feed::mode_available(&caps, mode) {
            if reserved {
                indexer_limits::refund_query(&state, &model);
            }
            return Vec::new();
        }
    }
    if !reserved && let Some(limit) = indexer_limits::reserve_query(&state, &model) {
        log_limit_skip(&model, &limit.message);
        return Vec::new();
    }
    let found = match search_kind {
        ApiSearchKind::Search => {
            if query.is_empty() {
                client
                    .latest_page(&caps, &categories, page, FeedMode::Search)
                    .await
                    .map(|page| page.releases)
            } else {
                client
                    .search_text_page(&caps, &query, &categories, page)
                    .await
            }
        }
        ApiSearchKind::Movie => {
            if query.is_empty() {
                client
                    .latest_page(&caps, &categories, page, FeedMode::Movie)
                    .await
                    .map(|page| page.releases)
            } else {
                let query = MovieQuery {
                    title: query,
                    categories,
                    ..MovieQuery::default()
                };
                client.search_movie_page(&caps, &query, page).await
            }
        }
        ApiSearchKind::Tv => {
            if query.is_empty() {
                client
                    .latest_page(&caps, &categories, page, FeedMode::Tv)
                    .await
                    .map(|page| page.releases)
            } else {
                let query = TvQuery {
                    title: query,
                    categories,
                    ..TvQuery::default()
                };
                client.search_tv_page(&caps, &query, page).await
            }
        }
        ApiSearchKind::Music | ApiSearchKind::Book => {
            let mode = if search_kind == ApiSearchKind::Music {
                FeedMode::Music
            } else {
                FeedMode::Book
            };
            if query.is_empty() {
                client
                    .latest_page(&caps, &categories, page, mode)
                    .await
                    .map(|page| page.releases)
            } else {
                client
                    .search_text_page(&caps, &query, &categories, page)
                    .await
            }
        }
    };
    match found {
        Ok(releases) => {
            record_success(&state, indexer_id).await;
            truncate_to_limit(releases, page.limit, &caps)
        }
        Err(error) => {
            if prowlarr_feed::is_local_indexer_error(&error) {
                indexer_limits::refund_query(&state, &model);
            }
            record_search_failure(&state, &model, &plain_key, &error).await;
            Vec::new()
        }
    }
}

fn truncate_to_limit(
    mut releases: Vec<IndexerRelease>,
    requested: Option<u32>,
    caps: &Caps,
) -> Vec<IndexerRelease> {
    if let Some(limit) = requested.filter(|limit| *limit > 0) {
        let max = caps.limits_max.filter(|limit| *limit > 0);
        let effective = max.map_or(limit, |max| limit.min(max));
        let take = usize::try_from(effective).unwrap_or(usize::MAX);
        releases.truncate(take);
    }
    releases
}

async fn search_inner(
    state: &AppState,
    request: Request,
) -> Result<Vec<ReleaseResource>, ProwlarrError> {
    let (mut parts, _) = request.into_parts();
    let ProwlarrCaller(caller, _) =
        ProwlarrCaller::<crate::access::SearchRun>::from_request_parts(&mut parts, state).await?;
    let api_key = presented_api_key(&parts).ok_or_else(ProwlarrError::unauthorized)?;
    let key_id = caller.api_key().ok_or_else(ProwlarrError::unauthorized)?;
    let base = prowlarr_feed::base_url(state, &parts);
    let expires_at_ms = prowlarr_feed::now_ms()
        .saturating_add(u64::try_from(prowlarr_feed::LINK_TTL.as_millis()).unwrap_or(u64::MAX));
    let source = prowlarr_feed::app_source(&parts.headers);
    let params = QueryParams::parse(&parts.uri);
    let search = parse_search_request(&params)?;

    let all = db::indexers::list(&state.db).await.map_err(db_failed)?;
    let enabled: Vec<_> = all
        .into_iter()
        .filter(|indexer| indexer.model.enabled)
        .collect();
    let selected: Vec<_> = if search.requested_indexers.is_empty() {
        enabled
    } else {
        enabled
            .into_iter()
            .filter(|indexer| selected_indexer(&indexer.model, &search.requested_indexers))
            .collect()
    };
    if !search.requested_indexers.is_empty() && selected.is_empty() {
        return Err(ProwlarrError::bad_request(
            "Search failed due to all selected indexers being unavailable",
        ));
    }
    if search.limit == Some(0) {
        return Ok(Vec::new());
    }

    let models: Vec<_> = selected.iter().map(|indexer| &indexer.model).collect();
    let factory = IndexerFactory::new(state, &models).await;
    let page = PageRequest {
        limit: search.limit,
        offset: search.offset,
    };
    let backoff_now = Utc::now();
    let mut join_set: JoinSet<IndexerBatch> = JoinSet::new();

    for (order, stored) in selected.into_iter().enumerate() {
        let model = stored.model;
        if let Err(error) = IndexerFactory::check_kind(&model.kind) {
            tracing::warn!(
                indexer_id = model.id,
                indexer = %model.name,
                error = %error.message(),
                "prowlarr v1 search skipped indexer"
            );
            continue;
        }
        if let Some(message) = skipped_message(&model, backoff_now) {
            tracing::warn!(
                indexer_id = model.id,
                indexer = %model.name,
                message = %message,
                "prowlarr v1 search skipped indexer"
            );
            continue;
        }
        let api_key_secret = match decrypt(&state.secrets, &model.api_key) {
            Ok(secret) => secret,
            Err(_) => {
                tracing::warn!(
                    indexer_id = model.id,
                    indexer = %model.name,
                    "prowlarr v1 search skipped indexer with an unreadable key"
                );
                continue;
            }
        };
        let client = match factory.build(state, &model, api_key_secret.expose()) {
            Ok(client) => client,
            Err(error) => {
                log_build_error(&model, &error);
                continue;
            }
        };
        let plain_key = api_key_secret.expose().to_owned();
        let indexer_id = model.id;
        let indexer_name = model.name.clone();
        let priority = model.priority;
        let client = recorded_client(
            state.indexer_history.clone(),
            client,
            indexer_id,
            indexer_name.clone(),
            source,
        );
        let caps_cache = state.indexer_caps.clone();
        let state_clone = state.clone();
        let query = search.query.clone();
        let categories = search.categories.clone();
        let search_kind = search.kind;
        join_set.spawn(async move {
            let releases = search_indexer(IndexerSearchTask {
                state: state_clone,
                model,
                client,
                caps_cache,
                plain_key,
                query,
                search_kind,
                categories,
                page,
            })
            .await;
            IndexerBatch {
                order,
                indexer_id,
                indexer_name,
                priority,
                releases,
            }
        });
    }

    let mut batches = Vec::new();
    while let Some(joined) = join_set.join_next().await {
        match joined {
            Ok(batch) => batches.push(batch),
            Err(error) => tracing::error!(%error, "prowlarr v1 search task failed"),
        }
    }
    batches.sort_by_key(|batch| batch.order);

    let mut flat = Vec::new();
    for batch in batches {
        for release in batch.releases {
            if !has_usable_link(&release) {
                continue;
            }
            flat.push(RankedRelease {
                indexer_id: batch.indexer_id,
                indexer_name: batch.indexer_name.clone(),
                priority: batch.priority,
                release,
            });
        }
    }
    let mut chosen: HashMap<String, usize> = HashMap::new();
    for (index, item) in flat.iter().enumerate() {
        let replace = chosen
            .get(&item.release.guid)
            .is_none_or(|&best| item.priority < flat[best].priority);
        if replace {
            chosen.insert(item.release.guid.clone(), index);
        }
    }
    let keep: HashSet<usize> = chosen.into_values().collect();
    let links = ReleaseLinkContext {
        state,
        base: &base,
        api_key: &api_key,
        key_id,
        expires_at_ms,
    };
    let now = Utc::now();
    let mut out = Vec::new();
    for (index, item) in flat.into_iter().enumerate() {
        if !keep.contains(&index) {
            continue;
        }
        if let Some(resource) = release_resource(
            &item.release,
            item.indexer_id,
            &item.indexer_name,
            &links,
            now,
        ) {
            out.push(resource);
        }
    }
    Ok(out)
}

fn log_build_error(model: &db::entities::indexers::Model, error: &BuildError) {
    tracing::warn!(
        indexer_id = model.id,
        indexer = %model.name,
        error = %error.message(),
        "prowlarr v1 search skipped indexer"
    );
}

async fn search(State(state): State<AppState>, request: Request) -> Response {
    match search_inner(&state, request).await {
        Ok(releases) => Json(releases).into_response(),
        Err(error) => error.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imdb_numbers_accept_the_tt_prefix_or_digits() {
        assert_eq!(imdb_number(Some("tt0133093")), 133_093);
        assert_eq!(imdb_number(Some("133093")), 133_093);
        assert_eq!(imdb_number(None), 0);
        assert_eq!(imdb_number(Some("bad")), 0);
    }

    #[test]
    fn indexer_flags_use_prowlarr_names() {
        assert_eq!(indexer_flag_name(1), Some("G_Freeleech"));
        assert_eq!(indexer_flag_name(32), Some("G_Internal"));
        assert_eq!(indexer_flag_name(2048), Some("Nuked"));
        assert_eq!(indexer_flag_name(999), None);
    }

    #[test]
    fn category_tree_groups_children_under_their_standard_parent() {
        let tree = category_tree(&[2040, 2000, 5000, 100_001]);
        let ids: Vec<i32> = tree.iter().map(|node| node.id).collect();
        assert_eq!(ids, vec![2000, 5000, 100_001]);
        let movies = &tree[0];
        assert_eq!(movies.name, "Movies");
        let children = movies.sub_categories.as_ref().unwrap();
        assert_eq!(children.len(), 1);
        assert_eq!(children[0].id, 2040);
    }
}
