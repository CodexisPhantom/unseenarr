//! Builds indexer clients behind the core `Indexer` trait (issue #703).
//!
//! This module applies the proxy, the per-indexer minimum delay and the kind
//! factory in one place. Routes and RSS sync never match on the stored kind.

use std::collections::HashMap;
use std::time::Duration;

use db::secret::{Secret, Unreadable};
use unseenarr_core::http::OutboundClient;
use unseenarr_core::indexer::{self, Indexer};

use crate::AppState;
use crate::definition_indexers::{decrypt_settings, parse_definition_row};
use crate::error::Problem;
use crate::indexer_backoff::pace;
use crate::proxy::client_for;

/// The stored kinds with an implementation.
pub(crate) const SUPPORTED_KINDS: &[&str] =
    &[indexer::TORZNAB, indexer::NEWZNAB, indexer::CARDIGANN];

/// Whether a stored kind has an implementation.
pub(crate) fn is_supported_kind(kind: &str) -> bool {
    SUPPORTED_KINDS.contains(&kind)
}

#[derive(Debug)]
pub(crate) enum BuildError {
    Unsupported(String),
    Proxy(Problem),
    NotPrepared,
}

impl BuildError {
    /// The message shown per indexer in a search error or an RSS failure.
    pub(crate) fn message(&self) -> String {
        match self {
            Self::Unsupported(message) => message.clone(),
            Self::Proxy(problem) => problem
                .detail
                .clone()
                .unwrap_or_else(|| problem.title.clone()),
            Self::NotPrepared => {
                "the indexer client was not prepared for this traffic mode".to_owned()
            }
        }
    }
}

/// The request timeout of one indexer (issue #724), in seconds clamped to
/// the stored bounds.
pub(crate) fn request_timeout(model: &db::entities::indexers::Model) -> Duration {
    let seconds = model
        .request_timeout_seconds
        .clamp(1, db::indexers::MAX_REQUEST_TIMEOUT_SECONDS);
    Duration::from_secs(u64::try_from(seconds).unwrap_or(30))
}

pub(crate) async fn load_definition(
    state: &AppState,
    definition_id: &str,
) -> Result<definitions::Definition, String> {
    let row = match db::definitions::find(&state.db, definition_id).await {
        Ok(Some(row)) => row,
        Ok(None) => return Err(format!("the definition `{definition_id}` is not stored")),
        Err(error) => {
            tracing::error!(%error, "indexer definition lookup");
            return Err("the indexer definition could not be read".to_owned());
        }
    };
    parse_definition_row(&row)
}

/// The decrypted API key of an indexer. A definition indexer uses its
/// settings instead of an API key, so its value is always empty.
pub(crate) fn api_key(
    state: &AppState,
    model: &db::entities::indexers::Model,
) -> Result<Secret, Unreadable> {
    if model.kind == indexer::CARDIGANN {
        Ok(Secret::new(""))
    } else {
        db::secret::decrypt(&state.secrets, &model.api_key)
    }
}

/// The proxy clients shared by the indexers of one search or sync run.
pub(crate) struct IndexerFactory {
    clients: HashMap<i32, Result<OutboundClient, Problem>>,
    definitions: HashMap<String, Result<definitions::Definition, String>>,
    settings: HashMap<i32, Result<HashMap<String, String>, String>>,
}

impl IndexerFactory {
    /// Builds only the clients and definitions the run needs.
    pub(crate) async fn new(state: &AppState, models: &[&db::entities::indexers::Model]) -> Self {
        let mut clients = HashMap::new();
        let mut definitions = HashMap::new();
        let mut settings = HashMap::new();
        for &model in models {
            if let Some(proxy_id) = model.proxy_id
                && !clients.contains_key(&proxy_id)
            {
                let client = match db::proxies::find(&state.db, proxy_id).await {
                    Ok(Some(proxy)) => client_for(state, &proxy),
                    Ok(None) => Err(Problem::conflict(
                        "proxy_not_found",
                        "The proxy assigned to this indexer no longer exists",
                    )),
                    Err(error) => {
                        tracing::error!(%error, "indexer proxy lookup");
                        Err(Problem::internal())
                    }
                };
                clients.insert(proxy_id, client);
            }
            if model.kind == indexer::CARDIGANN {
                let loaded = match model.definition_id.as_deref() {
                    Some(definition_id) => {
                        if !definitions.contains_key(definition_id) {
                            let definition = load_definition(state, definition_id).await;
                            definitions.insert(definition_id.to_owned(), definition);
                        }
                        definitions
                            .get(definition_id)
                            .cloned()
                            .unwrap_or_else(|| Err("the definition was not loaded".to_owned()))
                    }
                    None => Err(format!("the indexer `{}` has no definition", model.name)),
                };
                let decrypted = match &loaded {
                    Ok(definition) => decrypt_settings(definition, &model.settings, &state.secrets),
                    Err(message) => Err(message.clone()),
                };
                settings.insert(model.id, decrypted);
            }
        }
        Self {
            clients,
            definitions,
            settings,
        }
    }

    pub(crate) fn check_kind(kind: &str) -> Result<(), BuildError> {
        if is_supported_kind(kind) {
            Ok(())
        } else {
            Err(BuildError::Unsupported(format!(
                "unsupported indexer kind `{kind}`"
            )))
        }
    }

    pub(crate) fn build(
        &self,
        state: &AppState,
        model: &db::entities::indexers::Model,
        api_key: &str,
    ) -> Result<Box<dyn Indexer>, BuildError> {
        // No proxy assigned means a direct connection. With one assigned, a
        // proxy that cannot be used is an error and never falls back.
        let http = match model.proxy_id {
            None => state.http.clone(),
            Some(proxy_id) => match self.clients.get(&proxy_id) {
                Some(Ok(client)) => client.clone(),
                Some(Err(problem)) => return Err(BuildError::Proxy(problem.clone())),
                None => return Err(BuildError::NotPrepared),
            },
        };
        let (min_delay, pacer) = pace(state, model.id, model.minimum_delay_seconds);
        let timeout = request_timeout(model);
        match model.kind.as_str() {
            indexer::TORZNAB => Ok(Box::new(
                indexer::TorznabIndexer::new(http, &model.url, api_key, min_delay, pacer)
                    .with_timeout(timeout),
            )),
            indexer::NEWZNAB => Ok(Box::new(
                indexer::NewznabIndexer::new(http, &model.url, api_key, min_delay, pacer)
                    .with_timeout(timeout),
            )),
            indexer::CARDIGANN => {
                let Some(definition_id) = model.definition_id.as_deref() else {
                    return Err(BuildError::Unsupported(format!(
                        "the indexer `{}` has no definition",
                        model.name
                    )));
                };
                let definition = match self.definitions.get(definition_id) {
                    Some(Ok(definition)) => definition.clone(),
                    Some(Err(message)) => return Err(BuildError::Unsupported(message.clone())),
                    None => {
                        return Err(BuildError::Unsupported(format!(
                            "the definition `{definition_id}` was not prepared for this run"
                        )));
                    }
                };
                let settings = match self.settings.get(&model.id) {
                    Some(Ok(settings)) => settings,
                    Some(Err(message)) => return Err(BuildError::Unsupported(message.clone())),
                    None => {
                        return Err(BuildError::Unsupported(format!(
                            "the settings of the indexer `{}` were not prepared for this run",
                            model.name
                        )));
                    }
                };
                let client = definitions::DefinitionIndexer::new(
                    definition, &model.url, settings, http, min_delay, pacer,
                )
                .map_err(|error| BuildError::Unsupported(error.to_string()))?
                .with_timeout(timeout)
                .with_name(model.name.clone());
                Ok(Box::new(client))
            }
            _ => Err(BuildError::Unsupported(format!(
                "unsupported indexer kind `{}`",
                model.kind
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use unseenarr_core::indexer::{NEWZNAB, TORZNAB};

    #[test]
    fn supported_kinds_are_torznab_newznab_and_cardigann() {
        assert!(is_supported_kind(TORZNAB));
        assert!(is_supported_kind(NEWZNAB));
        assert!(is_supported_kind(indexer::CARDIGANN));
        assert!(!is_supported_kind("other"));
        assert!(!is_supported_kind(""));
    }

    #[test]
    fn check_kind_accepts_supported_and_rejects_unknown_kinds() {
        assert!(IndexerFactory::check_kind(TORZNAB).is_ok());
        assert!(IndexerFactory::check_kind(NEWZNAB).is_ok());
        let error = IndexerFactory::check_kind("other").expect_err("an unknown kind is rejected");
        assert!(matches!(error, BuildError::Unsupported(_)));
        assert_eq!(error.message(), "unsupported indexer kind `other`");
    }

    #[test]
    fn unsupported_build_error_message_names_the_kind() {
        let error = BuildError::Unsupported("unsupported indexer kind `cardigann`".to_owned());
        assert!(matches!(error, BuildError::Unsupported(_)));
        assert_eq!(error.message(), "unsupported indexer kind `cardigann`");
        assert_eq!(
            BuildError::NotPrepared.message(),
            "the indexer client was not prepared for this traffic mode"
        );
    }
}
