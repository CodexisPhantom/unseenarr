//! The TVDB implementation of [`TvMetadataProvider`](crate::metadata::TvMetadataProvider).

use std::fmt;

use async_trait::async_trait;
use reqwest::{Method, StatusCode};
use serde_json::Value;

use crate::http::OutboundClient;
use crate::metadata::{
    EpisodeDetails, MetadataError, SeasonDetails, SeasonSummary, ShowDetails, ShowSummary,
    TvMetadataProvider,
};

pub const DEFAULT_BASE_URL: &str = "https://api4.thetvdb.com/v4";

/// Retries after a 429, so a request is sent at most `MAX_RETRIES + 1` times.
/// Mirrors the TMDB client (including its `retry_wait`).
const MAX_RETRIES: u32 = 3;

/// Clones share one login-token cache, so a client kept between requests
/// (the API caches one in `AppState`, docs/08-integrations.md) logs in once
/// instead of once per call. A 401 answer makes the next call log in again.
#[derive(Clone)]
pub struct TvdbClient {
    http: OutboundClient,
    base_url: String,
    api_key: String,
    token: std::sync::Arc<std::sync::Mutex<Option<String>>>,
}

impl fmt::Debug for TvdbClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TvdbClient")
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

impl TvdbClient {
    pub fn new(http: OutboundClient, base_url: &str, api_key: &str) -> Self {
        Self {
            http,
            base_url: base_url.trim_end_matches('/').to_owned(),
            api_key: api_key.to_owned(),
            token: std::sync::Arc::new(std::sync::Mutex::new(None)),
        }
    }

    async fn login(&self, force: bool) -> Result<String, MetadataError> {
        if !force && let Some(token) = self.token.lock().unwrap().clone() {
            return Ok(token);
        }
        let url = format!("{}/login", self.base_url);
        let payload = serde_json::to_string(&serde_json::json!({ "apikey": self.api_key }))
            .map_err(|error| {
                MetadataError::Unavailable(format!("unexpected TVDB answer: {error}"))
            })?;
        let mut retries = 0;
        loop {
            let response = self
                .http
                .request(Method::POST, &url)
                .map_err(|error| MetadataError::Unavailable(error.to_string()))?
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(payload.clone())
                .send()
                .await
                .map_err(|error| MetadataError::Unavailable(error.without_url().to_string()))?;
            match response.status() {
                StatusCode::TOO_MANY_REQUESTS if retries < MAX_RETRIES => {
                    let retry_after = response
                        .headers()
                        .get(reqwest::header::RETRY_AFTER)
                        .and_then(|value| value.to_str().ok());
                    tokio::time::sleep(crate::tmdb::retry_wait(retry_after, retries)).await;
                    retries += 1;
                    continue;
                }
                StatusCode::UNAUTHORIZED => return Err(MetadataError::Unauthorized),
                StatusCode::TOO_MANY_REQUESTS => return Err(MetadataError::RateLimited),
                StatusCode::NOT_FOUND => return Err(MetadataError::NotFound),
                status if !status.is_success() => {
                    return Err(MetadataError::Unavailable(format!(
                        "TVDB answered {status}"
                    )));
                }
                _ => {}
            }
            let bytes = response
                .bytes()
                .await
                .map_err(|error| MetadataError::Unavailable(error.without_url().to_string()))?;
            let body: Value = serde_json::from_slice(&bytes).map_err(|error| {
                MetadataError::Unavailable(format!("unexpected TVDB answer: {error}"))
            })?;
            let token = body
                .get("data")
                .and_then(|data| data.get("token"))
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    MetadataError::Unavailable("unexpected TVDB answer: missing token".into())
                })?
                .to_owned();
            *self.token.lock().unwrap() = Some(token.clone());
            return Ok(token);
        }
    }

    async fn get(&self, path: &str, query: &[(&str, String)]) -> Result<Value, MetadataError> {
        let url = format!("{}{path}", self.base_url);
        let mut token = self.login(false).await?;
        let build = |token: &str| {
            self.http
                .request(Method::GET, &url)
                .map(|builder| builder.query(query).bearer_auth(token))
        };
        let mut retries = 0;
        let mut relogged = false;
        let response = loop {
            let request =
                build(&token).map_err(|error| MetadataError::Unavailable(error.to_string()))?;
            let response = request
                .send()
                .await
                .map_err(|error| MetadataError::Unavailable(error.without_url().to_string()))?;
            match response.status() {
                StatusCode::TOO_MANY_REQUESTS if retries < MAX_RETRIES => {
                    let retry_after = response
                        .headers()
                        .get(reqwest::header::RETRY_AFTER)
                        .and_then(|value| value.to_str().ok());
                    tokio::time::sleep(crate::tmdb::retry_wait(retry_after, retries)).await;
                    retries += 1;
                }
                StatusCode::UNAUTHORIZED if !relogged => {
                    token = self.login(true).await?;
                    relogged = true;
                }
                _ => break response,
            }
        };
        match response.status() {
            StatusCode::NOT_FOUND => return Err(MetadataError::NotFound),
            StatusCode::TOO_MANY_REQUESTS => return Err(MetadataError::RateLimited),
            StatusCode::UNAUTHORIZED => return Err(MetadataError::Unauthorized),
            status if !status.is_success() => {
                return Err(MetadataError::Unavailable(format!(
                    "TVDB answered {status}"
                )));
            }
            _ => {}
        }
        let bytes = response
            .bytes()
            .await
            .map_err(|error| MetadataError::Unavailable(error.without_url().to_string()))?;
        serde_json::from_slice(&bytes)
            .map_err(|error| MetadataError::Unavailable(format!("unexpected TVDB answer: {error}")))
    }
}

fn s(v: &Value, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(value) = v.get(*key) {
            match value {
                Value::String(text) if !text.is_empty() => return Some(text.clone()),
                Value::Number(_) => return Some(value.to_string()),
                _ => {}
            }
        }
    }
    None
}

fn i32_from(v: &Value) -> Option<i32> {
    match v {
        Value::Number(n) => n.as_i64().and_then(|n| i32::try_from(n).ok()),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

fn remote_ids(v: &Value) -> (Option<i32>, Option<String>) {
    let mut tmdb = None;
    let mut imdb = None;
    let list = v
        .get("remoteIds")
        .or_else(|| v.get("remote_ids"))
        .and_then(Value::as_array);
    if let Some(items) = list {
        for item in items {
            let source = item
                .get("sourceName")
                .or_else(|| item.get("source_name"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_ascii_lowercase();
            if source.contains("imdb") {
                if let Some(id) = s(item, &["id"]) {
                    imdb = Some(id);
                }
            } else if source.contains("moviedb") && tmdb.is_none() {
                tmdb = item.get("id").and_then(i32_from);
            }
        }
    }
    (tmdb, imdb)
}

fn original_language_from(v: &Value) -> Option<String> {
    let raw = s(
        v,
        &["originalLanguage", "original_language", "primary_language"],
    )?;
    crate::subtitle::two_letter(&raw)
}

fn summary_from(v: &Value) -> ShowSummary {
    let (tmdb, _) = remote_ids(v);
    let first_air_date = s(v, &["firstAired", "first_air_date", "first_air_time"]).or_else(|| {
        v.get("year").and_then(|year| match year {
            Value::Number(_) | Value::String(_) => {
                let text = if year.is_string() {
                    year.as_str().unwrap_or_default().trim().to_owned()
                } else {
                    year.to_string()
                };
                let parsed: i32 = text.parse().ok()?;
                (1900..=2100).contains(&parsed).then(|| parsed.to_string())
            }
            _ => None,
        })
    });
    ShowSummary {
        tmdb_id: tmdb.unwrap_or(0),
        tvdb_id: v.get("id").or_else(|| v.get("tvdb_id")).and_then(i32_from),
        title: s(v, &["name", "title"]).unwrap_or_default(),
        original_title: s(v, &["originalTitle", "original_title", "name", "title"])
            .unwrap_or_default(),
        original_language: original_language_from(v),
        overview: s(v, &["overview"]).unwrap_or_default(),
        first_air_date,
        poster_path: s(v, &["image_url", "image", "poster", "poster_path"]),
        genres: genres_from(v),
    }
}

fn status_str(v: &Value) -> String {
    let raw = v
        .get("status")
        .and_then(|status| match status {
            Value::String(text) => Some(text.clone()),
            Value::Object(_) => status
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_owned),
            _ => None,
        })
        .unwrap_or_default()
        .to_ascii_lowercase();
    if raw.contains("continu") {
        "continuing".to_owned()
    } else if raw.contains("end") {
        "ended".to_owned()
    } else {
        "upcoming".to_owned()
    }
}

fn runtime_from(v: &Value) -> Option<u32> {
    for key in ["averageRuntime", "runtime"] {
        if let Some(value) = v.get(key) {
            let parsed: Option<i64> = match value {
                Value::Number(n) => n.as_i64(),
                Value::String(text) => text.trim().parse().ok(),
                _ => None,
            };
            if let Some(minutes) = parsed
                && minutes > 0
            {
                return u32::try_from(minutes).ok();
            }
        }
    }
    None
}

fn network_str(v: &Value) -> Option<String> {
    match v.get("network") {
        Some(Value::String(text)) if !text.is_empty() => Some(text.clone()),
        Some(Value::Object(_)) => v
            .get("network")
            .and_then(|network| network.get("name"))
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
            .map(str::to_owned),
        Some(Value::Array(items)) => items.iter().find_map(|item| match item {
            Value::String(text) if !text.is_empty() => Some(text.clone()),
            Value::Object(_) => item
                .get("name")
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty())
                .map(str::to_owned),
            _ => None,
        }),
        _ => None,
    }
}

fn aliases_from(v: &Value) -> Vec<String> {
    let mut titles: Vec<String> = Vec::new();
    if let Some(items) = v.get("aliases").and_then(Value::as_array) {
        for item in items {
            let text = match item {
                Value::String(text) => Some(text.as_str()),
                Value::Object(_) => item
                    .get("name")
                    .or_else(|| item.get("title"))
                    .or_else(|| item.get("alias"))
                    .and_then(Value::as_str),
                _ => None,
            };
            let Some(text) = text.map(str::trim).filter(|text| !text.is_empty()) else {
                continue;
            };
            if crate::metadata::usable_alias(text)
                && !titles
                    .iter()
                    .any(|existing| existing.to_lowercase() == text.to_lowercase())
            {
                titles.push(text.to_owned());
            }
        }
    }
    titles
}

fn genres_from(v: &Value) -> Vec<String> {
    v.get("genres")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| match item {
                    Value::String(text) if !text.is_empty() => Some(text.clone()),
                    _ => item
                        .get("name")
                        .and_then(Value::as_str)
                        .filter(|name| !name.is_empty())
                        .map(str::to_owned),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn seasons_from(v: &Value) -> Vec<SeasonSummary> {
    v.get("seasons")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let n = item
                        .get("number")
                        .or_else(|| item.get("seasonNumber"))
                        .or_else(|| item.get("season_number"))
                        .and_then(i32_from)?;
                    Some(SeasonSummary {
                        season_number: n,
                        title: s(item, &["name"]).unwrap_or_else(|| format!("Season {n}")),
                        overview: String::new(),
                        air_date: None,
                        poster_path: None,
                        episode_count: 0,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

#[async_trait]
impl TvMetadataProvider for TvdbClient {
    async fn search_shows(&self, term: &str) -> Result<Vec<ShowSummary>, MetadataError> {
        let body = self
            .get(
                "/search",
                &[("query", term.to_owned()), ("type", "series".to_owned())],
            )
            .await?;
        let data = body.get("data").and_then(Value::as_array).ok_or_else(|| {
            MetadataError::Unavailable("unexpected TVDB answer: search data".into())
        })?;
        Ok(data.iter().map(summary_from).collect())
    }

    async fn find_shows_by_imdb_id(
        &self,
        imdb_id: &str,
    ) -> Result<Vec<ShowSummary>, MetadataError> {
        let body = self
            .get(&format!("/search/remoteid/{imdb_id}"), &[])
            .await?;
        let data = body.get("data").and_then(Value::as_array).ok_or_else(|| {
            MetadataError::Unavailable("unexpected TVDB answer: search data".into())
        })?;
        Ok(data
            .iter()
            .filter_map(|entry| entry.get("series"))
            .map(|series| {
                let mut summary = summary_from(series);
                if summary.tmdb_id == 0 {
                    summary.tmdb_id = remote_ids(series).0.unwrap_or(0);
                }
                summary
            })
            .collect())
    }

    async fn find_shows_by_tvdb_id(&self, tvdb_id: i32) -> Result<Vec<ShowSummary>, MetadataError> {
        let body = self
            .get(&format!("/series/{tvdb_id}/extended"), &[])
            .await?;
        let data = body.get("data").ok_or_else(|| {
            MetadataError::Unavailable("unexpected TVDB answer: series data".into())
        })?;
        let mut summary = summary_from(data);
        if summary.tvdb_id.is_none() {
            summary.tvdb_id = Some(tvdb_id);
        }
        Ok(vec![summary])
    }

    async fn show_details(&self, _tmdb_id: i32) -> Result<ShowDetails, MetadataError> {
        Err(MetadataError::Unavailable(
            "TVDB provider cannot resolve TMDB ids".into(),
        ))
    }

    async fn show_details_by_tvdb_id(&self, tvdb_id: i32) -> Result<ShowDetails, MetadataError> {
        let body = self
            .get(&format!("/series/{tvdb_id}/extended"), &[])
            .await?;
        let data = body.get("data").ok_or_else(|| {
            MetadataError::Unavailable("unexpected TVDB answer: series data".into())
        })?;
        let (_, imdb_id) = remote_ids(data);
        let (tmdb, _) = remote_ids(data);
        let mut summary = summary_from(data);
        summary.tmdb_id = tmdb.unwrap_or(0);
        summary.tvdb_id = Some(tvdb_id);
        let genres = genres_from(data);
        summary.genres.clone_from(&genres);
        Ok(ShowDetails {
            summary,
            tvdb_id: Some(tvdb_id),
            imdb_id,
            status: status_str(data),
            runtime_minutes: runtime_from(data),
            network: network_str(data),
            genres,
            keywords: Vec::new(),
            alternative_titles: aliases_from(data),
            seasons: seasons_from(data),
        })
    }

    async fn season(
        &self,
        _tmdb_id: i32,
        _season_number: i32,
    ) -> Result<SeasonDetails, MetadataError> {
        Err(MetadataError::Unavailable(
            "TVDB provider cannot resolve TMDB ids".into(),
        ))
    }

    async fn season_by_tvdb_id(
        &self,
        tvdb_id: i32,
        season_number: i32,
    ) -> Result<SeasonDetails, MetadataError> {
        let mut episodes = Vec::new();
        let mut page = 0;
        loop {
            let body = self
                .get(
                    &format!("/series/{tvdb_id}/episodes/default"),
                    &[
                        ("season", season_number.to_string()),
                        ("page", page.to_string()),
                    ],
                )
                .await?;
            let data = body.get("data").ok_or_else(|| {
                MetadataError::Unavailable("unexpected TVDB answer: episodes data".into())
            })?;
            let list = data
                .get("episodes")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    MetadataError::Unavailable("unexpected TVDB answer: episodes data".into())
                })?;
            for episode in list {
                let episode_season = episode
                    .get("seasonNumber")
                    .or_else(|| episode.get("season_number"))
                    .and_then(i32_from);
                if let Some(present) = episode_season
                    && present != season_number
                {
                    continue;
                }
                episodes.push(EpisodeDetails {
                    tvdb_id: episode.get("id").and_then(i32_from),
                    tmdb_id: 0,
                    episode_number: episode
                        .get("number")
                        .or_else(|| episode.get("episodeNumber"))
                        .and_then(i32_from)
                        .unwrap_or(0),
                    absolute_number: episode
                        .get("absoluteNumber")
                        .or_else(|| episode.get("absolute_number"))
                        .and_then(i32_from)
                        .filter(|number| *number > 0),
                    title: s(episode, &["name", "title"]).unwrap_or_default(),
                    overview: s(episode, &["overview"]).unwrap_or_default(),
                    air_date: s(episode, &["aired", "airDate"]).filter(|d| !d.is_empty()),
                    runtime_minutes: episode
                        .get("runtime")
                        .and_then(|runtime| match runtime {
                            Value::Number(n) => n.as_i64(),
                            Value::String(text) => text.trim().parse().ok(),
                            _ => None,
                        })
                        .filter(|minutes| *minutes > 0)
                        .and_then(|minutes| u32::try_from(minutes).ok()),
                });
            }
            let next = data.get("links").and_then(|links| links.get("next"));
            let has_next = matches!(next, Some(Value::Number(_)) | Some(Value::String(_)))
                && !matches!(next, Some(Value::String(text)) if text.is_empty());
            if !has_next || page >= 20 {
                break;
            }
            page += 1;
        }
        Ok(SeasonDetails {
            season_number,
            episodes,
        })
    }
}
