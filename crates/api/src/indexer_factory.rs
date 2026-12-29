//! Builds indexer clients behind the core `Indexer` trait (issue #703).
//!
//! This module applies the proxy, the per-indexer minimum delay and the kind
//! factory in one place. Routes and RSS sync never match on the stored kind.

use std::collections::HashMap;

use unseenarr_core::http::OutboundClient;
use unseenarr_core::indexer::{self, Indexer};

use crate::AppState;
use crate::error::Problem;
use crate::indexer_backoff::pace;
use crate::proxy::client_for;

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

/// The proxy clients shared by the indexers of one search or sync run.
pub(crate) struct IndexerFactory {
    clients: HashMap<i32, Result<OutboundClient, Problem>>,
}

impl IndexerFactory {
    /// Builds only the clients the run needs.
    pub(crate) async fn new(
        state: &AppState,
        proxy_ids: impl IntoIterator<Item = Option<i32>>,
    ) -> Self {
        let mut clients = HashMap::new();
        for proxy_id in proxy_ids.into_iter().flatten() {
            if clients.contains_key(&proxy_id) {
                continue;
            }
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
        Self { clients }
    }

    pub(crate) fn check_kind(kind: &str) -> Result<(), BuildError> {
        if indexer::is_supported_kind(kind) {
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
        indexer::build(&model.kind, http, &model.url, api_key, min_delay, pacer).ok_or_else(|| {
            BuildError::Unsupported(format!("unsupported indexer kind `{}`", model.kind))
        })
    }
}
