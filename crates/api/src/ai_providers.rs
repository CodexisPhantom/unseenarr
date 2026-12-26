//! AI providers (docs/04-database.md, docs/05-api.md, ADR 0015). The API key
//! is write-only: no response and no audit entry carries it.

use ai::{Provider, ProviderError, client};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use db::ai_providers::{ProviderError as StoreError, Values};
use db::secret::{Secret, decrypt, encrypt};
use sea_orm::ConnectionTrait;
use serde::{Deserialize, Serialize};
use serde_json::json;
use unseenarr_core::http::check_url_text;
use url::Url;
use utoipa::ToSchema;

use crate::AppState;
use crate::access::{AiManage, Require};
use crate::audit::{Actor, Changes, ClientIp, Event, record};
use crate::error::Problem;

const DEFAULT_KIND: &str = ai::OPENAI_COMPATIBLE;

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AiProvider {
    id: i32,
    name: String,
    /// `openai_compatible` or `ollama`.
    kind: String,
    /// The API root URL, for example `https://api.openai.com/v1` or
    /// `http://ollama:11434`.
    url: String,
    /// The model name, for example `gpt-4o-mini` or `llama3.2`.
    model: String,
    /// The API key itself is never returned.
    has_api_key: bool,
    /// A key is stored but cannot be decrypted: enter it again.
    api_key_must_be_reentered: bool,
    enabled: bool,
    created_at: String,
}

fn default_kind() -> String {
    DEFAULT_KIND.to_owned()
}

fn default_true() -> bool {
    true
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NewAiProvider {
    name: String,
    /// `openai_compatible` or `ollama`. Defaults to `openai_compatible`.
    #[serde(default = "default_kind")]
    kind: String,
    /// The API root URL that passes the outbound URL check.
    url: String,
    /// Stored encrypted and never returned. Omit or send an empty string for
    /// a provider that needs no key.
    api_key: Option<String>,
    model: String,
    #[serde(default = "default_true")]
    enabled: bool,
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AiProviderPatch {
    name: Option<String>,
    url: Option<String>,
    /// Absent keeps the stored key; an empty string removes it.
    api_key: Option<String>,
    model: Option<String>,
    enabled: Option<bool>,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AiProviderTestResult {
    /// The provider answered, accepted the stored key and lists the model.
    ok: bool,
    /// A short status message; never a raw provider response.
    message: String,
}

fn failed(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "AI providers");
    Problem::internal()
}

fn store_error(error: StoreError) -> Problem {
    match error {
        StoreError::NotFound => Problem::not_found(),
        StoreError::NameTaken => Problem::conflict("name_taken", "An AI provider has this name"),
        StoreError::Db(error) => failed(error),
    }
}

fn provider_error(error: ProviderError) -> Problem {
    let (code, title) = match &error {
        ProviderError::Unauthorized => (
            "ai_provider_unauthorized",
            "The AI provider refused the API key",
        ),
        ProviderError::ModelMissing(_) => (
            "ai_provider_model_missing",
            "The AI provider does not offer the model",
        ),
        ProviderError::RateLimited => (
            "ai_provider_rate_limited",
            "The AI provider is rate limiting requests",
        ),
        ProviderError::Url(_) | ProviderError::Unavailable(_) | ProviderError::Timeout => (
            "ai_provider_unavailable",
            "The AI provider is not available",
        ),
    };
    tracing::warn!(%error, "AI provider test");
    let mut problem = Problem::new(StatusCode::BAD_GATEWAY, code, title);
    problem.detail = Some(error.to_string());
    problem
}

fn response(state: &AppState, model: db::entities::ai_providers::Model) -> AiProvider {
    let readable = model
        .api_key
        .as_deref()
        .map(|stored| decrypt(&state.secrets, stored).is_ok());
    AiProvider {
        id: model.id,
        name: model.name,
        kind: model.kind,
        url: model.url,
        model: model.model,
        has_api_key: readable == Some(true),
        api_key_must_be_reentered: readable == Some(false),
        enabled: model.enabled,
        created_at: model.created_at,
    }
}

async fn load(
    db: &impl ConnectionTrait,
    id: i32,
) -> Result<db::entities::ai_providers::Model, Problem> {
    db::ai_providers::find(db, id)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)
}

/// Encrypts a non-empty key; empty means no key.
fn encrypted(state: &AppState, key: Option<&str>) -> Option<String> {
    let key = key?.trim();
    (!key.is_empty()).then(|| encrypt(&state.secrets, &Secret::new(key)))
}

fn checked_kind(kind: &str) -> Result<String, Problem> {
    if matches!(kind, ai::OPENAI_COMPATIBLE | ai::OLLAMA) {
        Ok(kind.to_owned())
    } else {
        Err(Problem::validation(
            "kind",
            "must be `openai_compatible` or `ollama`",
        ))
    }
}

fn checked_name(name: &str) -> Result<String, Problem> {
    let name = name.trim().to_owned();
    if name.is_empty() {
        return Err(Problem::validation("name", "must not be empty"));
    }
    Ok(name)
}

fn checked_url(url: &str) -> Result<String, Problem> {
    let url = url.trim().to_owned();
    if let Err(error) = check_url_text(&url) {
        return Err(Problem::validation("url", &error.to_string()));
    }
    let parsed = Url::parse(&url).map_err(|_| Problem::validation("url", "not a valid URL"))?;
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(Problem::validation(
            "url",
            "must not include a query string or fragment",
        ));
    }
    Ok(url)
}

fn checked_model(model: &str) -> Result<String, Problem> {
    let model = model.trim().to_owned();
    if model.is_empty() {
        return Err(Problem::validation("model", "must not be empty"));
    }
    Ok(model)
}

fn checked(
    name: &str,
    kind: &str,
    url: &str,
    model: &str,
    enabled: bool,
    api_key: Option<String>,
) -> Result<Values, Problem> {
    Ok(Values {
        name: checked_name(name)?,
        kind: checked_kind(kind)?,
        url: checked_url(url)?,
        api_key,
        model: checked_model(model)?,
        enabled,
    })
}

/// Builds the provider client from a stored row, decrypting the key when one
/// is stored. Returns the decrypted key so the chat loop can redact it from
/// tool results sent back to the model.
pub(crate) fn build_provider(
    state: &AppState,
    model: &db::entities::ai_providers::Model,
) -> Result<(Box<dyn Provider>, Option<String>), Problem> {
    let key = match &model.api_key {
        Some(stored) => Some(
            decrypt(&state.secrets, stored)
                .map_err(|_| {
                    Problem::conflict(
                        "ai_provider_api_key_unreadable",
                        "The stored API key cannot be read; enter it again",
                    )
                })?
                .expose()
                .to_owned(),
        ),
        None => None,
    };
    let provider = client(
        &model.kind,
        state.http.clone(),
        &model.url,
        key.as_deref(),
        &model.model,
    )
    .ok_or_else(|| failed(format!("unknown AI provider kind `{}`", model.kind)))?;
    Ok((provider, key))
}

/// Every AI provider, ordered by name.
#[utoipa::path(
    get,
    path = "/api/v1/ai/providers",
    tag = "ai",
    responses(
        (status = 200, description = "The AI providers", body = Vec<AiProvider>),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn list_providers(
    _: Require<AiManage>,
    State(state): State<AppState>,
) -> Result<Json<Vec<AiProvider>>, Problem> {
    let stored = db::ai_providers::list(&state.db).await.map_err(failed)?;
    Ok(Json(
        stored
            .into_iter()
            .map(|model| response(&state, model))
            .collect(),
    ))
}

/// One AI provider.
#[utoipa::path(
    get,
    path = "/api/v1/ai/providers/{id}",
    tag = "ai",
    params(("id" = i32, Path, description = "AI provider id")),
    responses(
        (status = 200, description = "The AI provider", body = AiProvider),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such AI provider", body = Problem),
    )
)]
pub async fn get_provider(
    _: Require<AiManage>,
    State(state): State<AppState>,
    Path(id): Path<i32>,
) -> Result<Json<AiProvider>, Problem> {
    Ok(Json(response(&state, load(&state.db, id).await?)))
}

/// Adds an AI provider. The API key is stored encrypted.
#[utoipa::path(
    post,
    path = "/api/v1/ai/providers",
    tag = "ai",
    request_body = NewAiProvider,
    responses(
        (status = 201, description = "The new AI provider", body = AiProvider),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 409, description = "The name is taken", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn create_provider(
    caller: Require<AiManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<NewAiProvider>,
) -> Result<(StatusCode, Json<AiProvider>), Problem> {
    let key = encrypted(&state, body.api_key.as_deref());
    let values = checked(
        &body.name,
        &body.kind,
        &body.url,
        &body.model,
        body.enabled,
        key,
    )?;
    let created = db::ai_providers::create(&state.db, values)
        .await
        .map_err(store_error)?;
    let event = Event::new("ai.provider_created")
        .target("ai_provider", created.id)
        .data(json!({
            "name": created.name,
            "kind": created.kind,
            "model": created.model,
        }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok((StatusCode::CREATED, Json(response(&state, created))))
}

/// Changes an AI provider. An absent `apiKey` keeps the stored key; an empty
/// one removes it. The kind cannot change.
#[utoipa::path(
    patch,
    path = "/api/v1/ai/providers/{id}",
    tag = "ai",
    params(("id" = i32, Path, description = "AI provider id")),
    request_body = AiProviderPatch,
    responses(
        (status = 200, description = "The changed AI provider", body = AiProvider),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such AI provider", body = Problem),
        (status = 409, description = "The name is taken", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn update_provider(
    caller: Require<AiManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path(id): Path<i32>,
    Json(body): Json<AiProviderPatch>,
) -> Result<Json<AiProvider>, Problem> {
    let key_changed = body.api_key.is_some();
    let new_api_key = body
        .api_key
        .as_ref()
        .map(|key| encrypted(&state, Some(key)));
    let txn = db::begin_immediate(&state.db).await.map_err(failed)?;
    let result: Result<
        (
            db::entities::ai_providers::Model,
            db::entities::ai_providers::Model,
        ),
        Problem,
    > = async {
        let current = load(&txn, id).await?;
        let api_key = match new_api_key {
            Some(api_key) => api_key,
            None => current.api_key.clone(),
        };
        let name = body.name.as_deref().unwrap_or(&current.name);
        let url = body.url.as_deref().unwrap_or(&current.url);
        let model = body.model.as_deref().unwrap_or(&current.model);
        let enabled = body.enabled.unwrap_or(current.enabled);
        let values = checked(name, &current.kind, url, model, enabled, api_key)?;
        let updated = db::ai_providers::update_in(&txn, id, values)
            .await
            .map_err(store_error)?;
        Ok((current, updated))
    }
    .await;
    let (current, updated) = match result {
        Ok(pair) => {
            txn.commit().await.map_err(failed)?;
            pair
        }
        Err(problem) => {
            if let Err(error) = txn.rollback().await {
                tracing::error!(%error, "rollback AI provider update");
            }
            return Err(problem);
        }
    };
    let before = response(&state, current);
    let after = response(&state, updated);
    let mut changes = Changes::new()
        .field("name", &before.name, &after.name)
        .field("url", &before.url, &after.url)
        .field("model", &before.model, &after.model)
        .field("enabled", before.enabled, after.enabled);
    if key_changed {
        changes = changes.secret("apiKey");
    }
    let event = Event::new("ai.provider_updated")
        .target("ai_provider", id)
        .data(changes.into_data());
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(Json(after))
}

/// Deletes an AI provider.
#[utoipa::path(
    delete,
    path = "/api/v1/ai/providers/{id}",
    tag = "ai",
    params(("id" = i32, Path, description = "AI provider id")),
    responses(
        (status = 204, description = "Deleted"),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such AI provider", body = Problem),
    )
)]
pub async fn delete_provider(
    caller: Require<AiManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path(id): Path<i32>,
) -> Result<StatusCode, Problem> {
    let current = load(&state.db, id).await?;
    db::ai_providers::delete(&state.db, id)
        .await
        .map_err(store_error)?;
    let event = Event::new("ai.provider_deleted")
        .target("ai_provider", id)
        .data(json!({ "name": current.name }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(StatusCode::NO_CONTENT)
}

/// Checks the saved provider's endpoint, key and configured model.
#[utoipa::path(
    post,
    path = "/api/v1/ai/providers/{id}/test",
    tag = "ai",
    params(("id" = i32, Path, description = "AI provider id")),
    responses(
        (status = 200, description = "The provider answers and lists the model", body = AiProviderTestResult),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such AI provider", body = Problem),
        (status = 409, description = "The stored API key cannot be read", body = Problem),
        (status = 502, description = "The provider refused the key, lacks the model or did not answer", body = Problem),
    )
)]
pub async fn test_provider(
    _: Require<AiManage>,
    State(state): State<AppState>,
    Path(id): Path<i32>,
) -> Result<Json<AiProviderTestResult>, Problem> {
    let model = load(&state.db, id).await?;
    let (provider, _) = build_provider(&state, &model)?;
    let timeout = crate::ai_settings::provider_timeout(&state).await?;
    let found = match tokio::time::timeout(timeout, provider.test()).await {
        Ok(result) => result.map_err(provider_error)?,
        Err(_) => return Err(provider_error(ProviderError::Timeout)),
    };
    Ok(Json(AiProviderTestResult {
        ok: true,
        message: format!(
            "`{}` is available; the provider lists {} models",
            found.model, found.models
        ),
    }))
}
