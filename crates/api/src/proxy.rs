//! Named proxies for indexer traffic (issue #719, docs/08-integrations.md).
//! The URL can hold credentials, so it is stored encrypted and never returned:
//! responses carry the address without them.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use db::entities::proxies::Model as ProxyModel;
use db::proxies::{
    LEGACY_BYPASS_LOCAL_KEY, LEGACY_URL_KEY, Proxy as StoredProxy, ProxyError, Values,
    overridden_fields,
};
use db::secret::{Secret, decrypt, encrypt};
use serde::{Deserialize, Deserializer, Serialize};
use unseenarr_core::http::{OutboundClient, Proxy as CoreProxy, check_url_text};
use utoipa::ToSchema;

use crate::AppState;
use crate::access::{Require, SettingsManage, SettingsRead};
use crate::audit::{Actor, Changes, ClientIp, Event, record};
use crate::error::Problem;

/// What the test button asks for when the request names no address.
const TEST_URL: &str = "https://www.example.com/";

fn failed(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "proxies");
    Problem::internal()
}

fn default_true() -> bool {
    true
}

fn proxy_error(error: ProxyError) -> Problem {
    match error {
        ProxyError::NotFound => Problem::not_found(),
        ProxyError::NameTaken => Problem::conflict("name_taken", "A proxy has this name"),
        ProxyError::InUse { indexer_count } => {
            let mut problem = Problem::conflict(
                "proxy_in_use",
                "The proxy is in use; choose a replacement for its indexers",
            );
            let noun = if indexer_count == 1 {
                "indexer uses"
            } else {
                "indexers use"
            };
            problem.detail = Some(format!(
                "{indexer_count} {noun} this proxy. Choose another proxy or no proxy to remove it."
            ));
            problem
        }
        ProxyError::ReplacementIsSelf => {
            Problem::validation("replacementProxyId", "must be another proxy")
        }
        ProxyError::ReplacementNotFound => {
            Problem::validation("replacementProxyId", "must be an existing proxy")
        }
        ProxyError::Db(error) => failed(error),
    }
}

/// The usable proxy of one stored row, or the problem the user must fix.
pub(crate) fn configured(
    secrets: &db::secret::SecretKey,
    model: &ProxyModel,
) -> Result<CoreProxy, Problem> {
    let url = decrypt(secrets, &model.url).map_err(|_| {
        Problem::conflict(
            "proxy_unreadable",
            "The stored proxy URL cannot be read; enter it again in settings",
        )
    })?;
    CoreProxy::parse(url.expose(), model.bypass_local).map_err(|error| {
        let mut problem = Problem::conflict("proxy_invalid", "The proxy URL is not valid");
        problem.detail = Some(error.to_string());
        problem
    })
}

/// The HTTP client for one stored proxy. A proxy that cannot be used is an
/// error and never a direct connection.
pub(crate) fn client_for(state: &AppState, model: &ProxyModel) -> Result<OutboundClient, Problem> {
    let proxy = configured(&state.secrets, model)?;
    OutboundClient::with_proxy(&proxy).map_err(failed)
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Proxy {
    id: i32,
    name: String,
    /// The proxy address without credentials, for example
    /// `socks5h://proxy.example:1080`. Null when the stored URL cannot be read
    /// or is not valid.
    address: Option<String>,
    /// The address carries a user name or a password. They are never returned.
    has_credentials: bool,
    /// A URL is stored but cannot be decrypted: enter it again.
    url_must_be_reentered: bool,
    /// A URL is stored and readable but is not a valid proxy address: enter it
    /// again.
    url_invalid: bool,
    /// Requests to local addresses skip the proxy.
    bypass_local: bool,
    /// Indexers assigned to this proxy.
    indexer_count: i64,
    /// Fields set by the legacy environment variables (`url` for
    /// `UNSEENARR_SETTING_PROXY_URL`, `bypassLocal` for
    /// `UNSEENARR_SETTING_PROXY_BYPASS_LOCAL`) on the `Default` proxy. They are
    /// read-only: a change is refused with 409 `setting_overridden`.
    overridden: Vec<&'static str>,
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NewProxy {
    name: String,
    /// `http://`, `https://`, `socks4://`, `socks5://` or `socks5h://`, with
    /// optional `user:password@`.
    url: String,
    /// Requests to local addresses skip the proxy. Defaults to true.
    #[serde(default = "default_true")]
    bypass_local: bool,
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProxyPatch {
    /// Absent keeps the stored name.
    name: Option<String>,
    /// Absent keeps the stored URL.
    url: Option<String>,
    /// Absent keeps the stored value.
    bypass_local: Option<bool>,
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProxyDelete {
    /// The proxy to assign to the indexers that use the deleted proxy, or
    /// `null` to clear their proxy. Absent: no replacement.
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<i32>, nullable = true)]
    replacement_proxy_id: Option<Option<i32>>,
}

/// Tells an absent field (`None`) from a `null` one (`Some(None)`).
fn nullable<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProxyTest {
    /// The address to request through the proxy. Absent: a public page.
    url: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct ProxyTestResult {
    /// The HTTP status the target answered with, through the proxy.
    status: u16,
}

fn view(state: &AppState, stored: StoredProxy) -> Proxy {
    let model = stored.model;
    let secret = decrypt(&state.secrets, &model.url);
    let proxy = secret
        .as_ref()
        .ok()
        .and_then(|url| CoreProxy::parse(url.expose(), model.bypass_local).ok());
    let overridden = overridden_fields(&state.settings_overrides, &model.name);
    Proxy {
        id: model.id,
        name: model.name,
        address: proxy.as_ref().map(CoreProxy::display),
        has_credentials: proxy.as_ref().is_some_and(CoreProxy::has_credentials),
        url_must_be_reentered: secret.is_err(),
        url_invalid: secret.is_ok() && proxy.is_none(),
        bypass_local: model.bypass_local,
        indexer_count: stored.indexer_count,
        overridden,
    }
}

fn view_of(state: &AppState, model: ProxyModel, indexer_count: i64) -> Proxy {
    view(
        state,
        StoredProxy {
            model,
            indexer_count,
        },
    )
}

fn checked_name(name: &str) -> Result<String, Problem> {
    let name = name.trim().to_owned();
    if name.is_empty() {
        return Err(Problem::validation("name", "must not be empty"));
    }
    Ok(name)
}

fn checked_url(state: &AppState, url: &str) -> Result<String, Problem> {
    let url = url.trim();
    if url.is_empty() {
        return Err(Problem::validation("url", "must not be empty"));
    }
    if let Err(error) = CoreProxy::parse(url, true) {
        return Err(Problem::validation("url", &error.to_string()));
    }
    Ok(encrypt(&state.secrets, &Secret::new(url)))
}

/// The legacy setting key named by the refusal of an environment-managed
/// `Default` proxy change.
fn overridden_key(overridden: &[&'static str]) -> &'static str {
    if overridden.contains(&"url") {
        LEGACY_URL_KEY
    } else {
        LEGACY_BYPASS_LOCAL_KEY
    }
}

/// Every proxy, ordered by name, without credentials.
#[utoipa::path(
    get,
    path = "/api/v1/proxies",
    tag = "proxies",
    responses(
        (status = 200, description = "The proxies", body = Vec<Proxy>),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn list_proxies(
    _: Require<SettingsRead>,
    State(state): State<AppState>,
) -> Result<Json<Vec<Proxy>>, Problem> {
    let proxies = db::proxies::list(&state.db).await.map_err(failed)?;
    Ok(Json(
        proxies
            .into_iter()
            .map(|proxy| view(&state, proxy))
            .collect(),
    ))
}

/// Adds a named proxy. Its URL is stored encrypted.
#[utoipa::path(
    post,
    path = "/api/v1/proxies",
    tag = "proxies",
    request_body = NewProxy,
    responses(
        (status = 201, description = "The new proxy", body = Proxy),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 409, description = "The name is taken", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn create_proxy(
    caller: Require<SettingsManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<NewProxy>,
) -> Result<(StatusCode, Json<Proxy>), Problem> {
    let values = Values {
        name: checked_name(&body.name)?,
        url: checked_url(&state, &body.url)?,
        bypass_local: body.bypass_local,
    };
    let name = values.name.clone();
    let created = db::proxies::create(&state.db, values)
        .await
        .map_err(proxy_error)?;
    let event = Event::new("proxy.created")
        .target("proxy", created.id)
        .data(serde_json::json!({ "name": name }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok((StatusCode::CREATED, Json(view_of(&state, created, 0))))
}

/// Changes a proxy. An absent URL keeps the stored one. A field set by the
/// legacy environment variables on the `Default` proxy, and renaming that
/// proxy, are refused with 409 `setting_overridden`.
#[utoipa::path(
    patch,
    path = "/api/v1/proxies/{id}",
    tag = "proxies",
    params(("id" = i32, Path, description = "Proxy id")),
    request_body = ProxyPatch,
    responses(
        (status = 200, description = "The changed proxy", body = Proxy),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such proxy", body = Problem),
        (status = 409, description = "The name is taken or the proxy is set by the environment", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn update_proxy(
    caller: Require<SettingsManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path(id): Path<i32>,
    Json(body): Json<ProxyPatch>,
) -> Result<Json<Proxy>, Problem> {
    let current = db::proxies::find(&state.db, id)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)?;
    let overridden = overridden_fields(&state.settings_overrides, &current.name);
    if body.url.is_some() && overridden.contains(&"url") {
        return Err(Problem::setting_overridden(LEGACY_URL_KEY));
    }
    if body.bypass_local.is_some() && overridden.contains(&"bypassLocal") {
        return Err(Problem::setting_overridden(LEGACY_BYPASS_LOCAL_KEY));
    }
    let name = match body.name {
        Some(name) => {
            let name = checked_name(&name)?;
            if !overridden.is_empty() && name != current.name {
                return Err(Problem::setting_overridden(overridden_key(&overridden)));
            }
            name
        }
        None => current.name.clone(),
    };
    let url_changed = body.url.is_some();
    let url = match body.url {
        Some(url) => checked_url(&state, &url)?,
        None => current.url.clone(),
    };
    let bypass_local = body.bypass_local.unwrap_or(current.bypass_local);
    let updated = db::proxies::update(
        &state.db,
        id,
        Values {
            name,
            url,
            bypass_local,
        },
    )
    .await
    .map_err(proxy_error)?;
    let mut changes = Changes::new()
        .field("name", &current.name, &updated.name)
        .field("bypassLocal", current.bypass_local, updated.bypass_local);
    if url_changed {
        changes = changes.secret("url");
    }
    let event = Event::new("proxy.updated")
        .target("proxy", id)
        .data(changes.into_data());
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    let count = db::proxies::usage_count(&state.db, id)
        .await
        .map_err(failed)?;
    Ok(Json(view_of(&state, updated, count)))
}

/// Deletes a proxy. A proxy that indexers use needs a replacement in the JSON
/// body, either another proxy id or `null` to clear the assignment; without a
/// body, or with `{}`, the delete is refused with 409 `proxy_in_use`. The
/// `Default` proxy set by the environment cannot be deleted.
#[utoipa::path(
    delete,
    path = "/api/v1/proxies/{id}",
    tag = "proxies",
    params(("id" = i32, Path, description = "Proxy id")),
    request_body = Option<ProxyDelete>,
    responses(
        (status = 204, description = "Deleted"),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such proxy", body = Problem),
        (status = 409, description = "The proxy is in use or set by the environment", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn delete_proxy(
    caller: Require<SettingsManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path(id): Path<i32>,
    body: Option<Json<ProxyDelete>>,
) -> Result<StatusCode, Problem> {
    let current = db::proxies::find(&state.db, id)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)?;
    let overridden = overridden_fields(&state.settings_overrides, &current.name);
    if !overridden.is_empty() {
        return Err(Problem::setting_overridden(overridden_key(&overridden)));
    }
    let replacement = body.and_then(|Json(body)| body.replacement_proxy_id);
    db::proxies::delete(&state.db, id, replacement)
        .await
        .map_err(proxy_error)?;
    let event = Event::new("proxy.deleted")
        .target("proxy", id)
        .data(serde_json::json!({
            "name": current.name,
            "replacementProxyId": replacement.flatten(),
        }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(StatusCode::NO_CONTENT)
}

/// Sends one request through the saved proxy, to check that it works.
#[utoipa::path(
    post,
    path = "/api/v1/proxies/{id}/test",
    tag = "proxies",
    params(("id" = i32, Path, description = "Proxy id")),
    request_body = ProxyTest,
    responses(
        (status = 200, description = "The proxy carried the request", body = ProxyTestResult),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such proxy", body = Problem),
        (status = 409, description = "The proxy cannot be used", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
        (status = 502, description = "The request through the proxy failed", body = Problem),
    )
)]
pub async fn test_proxy(
    _: Require<SettingsManage>,
    State(state): State<AppState>,
    Path(id): Path<i32>,
    Json(body): Json<ProxyTest>,
) -> Result<Json<ProxyTestResult>, Problem> {
    let target = body.url.as_deref().map_or(TEST_URL, str::trim);
    if let Err(error) = check_url_text(target) {
        return Err(Problem::validation("url", &error.to_string()));
    }
    let model = db::proxies::find(&state.db, id)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)?;
    let client = client_for(&state, &model)?;
    let request = client
        .get(target)
        .map_err(|error| Problem::validation("url", &error.to_string()))?;
    match request.send().await {
        Ok(response) => Ok(Json(ProxyTestResult {
            status: response.status().as_u16(),
        })),
        Err(error) => {
            let error = error.without_url();
            tracing::warn!(%error, "proxy test");
            let mut problem = Problem::new(
                StatusCode::BAD_GATEWAY,
                "proxy_unavailable",
                "The request through the proxy failed",
            );
            problem.detail = Some(error.to_string());
            Err(problem)
        }
    }
}
