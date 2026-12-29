//! Builds indexer clients behind the core `Indexer` trait (issue #703).
//!
//! This module applies the proxy, the per-indexer minimum delay and the kind
//! factory in one place. Routes and RSS sync never match on the stored kind.

use unseenarr_core::http::OutboundClient;
use unseenarr_core::indexer::{self, Indexer};

use crate::AppState;
use crate::error::Problem;
use crate::indexer_backoff::pace;
use crate::proxy::indexer_client;

/// The stored kinds with an implementation.
pub(crate) const SUPPORTED_KINDS: &[&str] = &[indexer::TORZNAB, indexer::NEWZNAB];

/// Whether a stored kind has an implementation.
pub(crate) fn is_supported_kind(kind: &str) -> bool {
    SUPPORTED_KINDS.contains(&kind)
}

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
    proxied: Option<Result<OutboundClient, Problem>>,
    direct: Option<Result<OutboundClient, Problem>>,
}

impl IndexerFactory {
    /// Builds only the clients the run needs.
    pub(crate) async fn new(state: &AppState, use_proxy: impl IntoIterator<Item = bool>) -> Self {
        let mut needs_proxied = false;
        let mut needs_direct = false;
        for proxy in use_proxy {
            if proxy {
                needs_proxied = true;
            } else {
                needs_direct = true;
            }
        }
        let proxied = if needs_proxied {
            Some(indexer_client(state, true).await)
        } else {
            None
        };
        let direct = if needs_direct {
            Some(indexer_client(state, false).await)
        } else {
            None
        };
        Self { proxied, direct }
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
        let client = match model.use_proxy {
            true => self.proxied.as_ref(),
            false => self.direct.as_ref(),
        }
        .ok_or(BuildError::NotPrepared)?;
        let http = match client {
            Ok(http) => http.clone(),
            Err(problem) => return Err(BuildError::Proxy(problem.clone())),
        };
        let (min_delay, pacer) = pace(state, model.id, model.minimum_delay_seconds);
        match model.kind.as_str() {
            indexer::TORZNAB => Ok(Box::new(indexer::TorznabIndexer::new(
                http, &model.url, api_key, min_delay, pacer,
            ))),
            indexer::NEWZNAB => Ok(Box::new(indexer::NewznabIndexer::new(
                http, &model.url, api_key, min_delay, pacer,
            ))),
            _ => Err(BuildError::Unsupported(format!(
                "unsupported indexer kind `{}`",
                model.kind
            ))),
        }
    }
}
