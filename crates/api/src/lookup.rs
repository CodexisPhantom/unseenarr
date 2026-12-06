//! Movie and show lookup against the metadata provider (docs/05-api.md).

use axum::Json;
use axum::extract::{Query, State};
use serde::{Deserialize, Serialize};
use unseenarr_core::metadata::{
    LookupTerm, MetadataError, MovieSummary, ShowDetails, ShowSummary, parse_term,
};
use utoipa::{IntoParams, ToSchema};

use crate::AppState;
use crate::access::{LibraryAdd, Require};
use crate::error::Problem;
use crate::tmdb::{client, provider_error, tv_client, tv_provider_error};

/// Query of `GET /api/v1/movies/lookup`.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct LookupParams {
    /// Text to search for, `tmdb:123`, `tvdb:123` or `imdb:tt0133093`.
    term: Option<String>,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct MovieLookup {
    tmdb_id: i32,
    /// Known for `tmdb:` and `imdb:` lookups, not for a text search.
    imdb_id: Option<String>,
    title: String,
    original_title: String,
    year: Option<i32>,
    /// `YYYY-MM-DD`.
    release_date: Option<String>,
    overview: String,
    /// Path on TMDB's image host; the browser loads the image.
    poster_path: Option<String>,
}

impl MovieLookup {
    fn new(movie: MovieSummary, imdb_id: Option<String>) -> Self {
        Self {
            tmdb_id: movie.tmdb_id,
            imdb_id,
            year: movie.year(),
            title: movie.title,
            original_title: movie.original_title,
            release_date: movie.release_date,
            overview: movie.overview,
            poster_path: movie.poster_path,
        }
    }
}

/// Finds movies on TMDB by title, TMDB id (`tmdb:603`) or IMDb id
/// (`imdb:tt0133093`). An id that matches nothing gives an empty list.
#[utoipa::path(
    get,
    path = "/api/v1/movies/lookup",
    tag = "movies",
    params(LookupParams),
    responses(
        (status = 200, description = "The matches", body = Vec<MovieLookup>),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 409, description = "The TMDB key is not set (`tmdb_not_configured`)", body = Problem),
        (status = 422, description = "The term is empty or malformed", body = Problem),
        (status = 502, description = "TMDB failed or refused the key", body = Problem),
    )
)]
pub async fn lookup(
    _: Require<LibraryAdd>,
    State(state): State<AppState>,
    Query(params): Query<LookupParams>,
) -> Result<Json<Vec<MovieLookup>>, Problem> {
    let term = parse_term(params.term.as_deref().unwrap_or_default())
        .map_err(|error| Problem::validation("term", &error.to_string()))?;
    let tmdb = client(&state).await?;
    let found = match term {
        LookupTerm::Text(text) => tmdb.search(&text).await.map(|movies| {
            movies
                .into_iter()
                .map(|m| MovieLookup::new(m, None))
                .collect()
        }),
        LookupTerm::Imdb(id) => tmdb.find_by_imdb_id(&id).await.map(|movies| {
            movies
                .into_iter()
                .map(|m| MovieLookup::new(m, Some(id.clone())))
                .collect()
        }),
        LookupTerm::Tmdb(id) => tmdb
            .details(id)
            .await
            .map(|d| vec![MovieLookup::new(d.summary, d.imdb_id)]),
        // Movies have no TVDB ids.
        LookupTerm::Tvdb(_) => Ok(Vec::new()),
    };
    match found {
        Ok(found) => Ok(Json(found)),
        Err(MetadataError::NotFound) => Ok(Json(Vec::new())),
        Err(error) => Err(provider_error(error)),
    }
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ShowLookup {
    tmdb_id: i32,
    /// Known for `tmdb:` details and `tvdb:` lookups, not for a text search.
    tvdb_id: Option<i32>,
    /// Known for `tmdb:` details and `imdb:` lookups, not for a text search.
    imdb_id: Option<String>,
    title: String,
    original_title: String,
    year: Option<i32>,
    /// `YYYY-MM-DD`.
    first_air_date: Option<String>,
    overview: String,
    /// Path on TMDB's image host; the browser loads the image.
    poster_path: Option<String>,
    /// `continuing`, `ended` or `upcoming`, for a `tmdb:` lookup.
    status: Option<String>,
}

impl ShowLookup {
    fn new(show: ShowSummary, tvdb_id: Option<i32>, imdb_id: Option<String>) -> Self {
        Self {
            tmdb_id: show.tmdb_id,
            tvdb_id,
            imdb_id,
            year: show.year(),
            title: show.title,
            original_title: show.original_title,
            first_air_date: show.first_air_date,
            overview: show.overview,
            poster_path: show.poster_path,
            status: None,
        }
    }

    fn from_details(details: ShowDetails) -> Self {
        let status = details.show_status().to_owned();
        Self {
            status: Some(status),
            ..Self::new(details.summary, details.tvdb_id, details.imdb_id)
        }
    }
}

/// Finds shows on the configured metadata providers (TMDB and TVDB, in the
/// order set in settings) by title, TMDB id (`tmdb:1396`), IMDb id
/// (`imdb:tt0903747`) or TVDB id (`tvdb:81189`). An id that matches nothing
/// gives an empty list.
#[utoipa::path(
    get,
    path = "/api/v1/shows/lookup",
    tag = "shows",
    params(LookupParams),
    responses(
        (status = 200, description = "The matches", body = Vec<ShowLookup>),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 409, description = "No metadata provider is configured (`provider_not_configured`)", body = Problem),
        (status = 422, description = "The term is empty or malformed", body = Problem),
        (status = 502, description = "Every configured metadata provider failed (`provider_unavailable`, `provider_rate_limited` or `provider_key_rejected`)", body = Problem),
    )
)]
pub async fn lookup_shows(
    _: Require<LibraryAdd>,
    State(state): State<AppState>,
    Query(params): Query<LookupParams>,
) -> Result<Json<Vec<ShowLookup>>, Problem> {
    let term = parse_term(params.term.as_deref().unwrap_or_default())
        .map_err(|error| Problem::validation("term", &error.to_string()))?;
    let tv = tv_client(&state).await?;
    let found = match term {
        LookupTerm::Text(text) => tv.search_shows(&text).await.map(|shows| {
            shows
                .into_iter()
                .map(|s| {
                    let tvdb = s.tvdb_id;
                    ShowLookup::new(s, tvdb, None)
                })
                .collect()
        }),
        LookupTerm::Imdb(id) => tv.find_shows_by_imdb_id(&id).await.map(|shows| {
            shows
                .into_iter()
                .map(|s| {
                    let tvdb = s.tvdb_id;
                    ShowLookup::new(s, tvdb, Some(id.clone()))
                })
                .collect()
        }),
        LookupTerm::Tvdb(id) => tv.find_shows_by_tvdb_id(id).await.map(|shows| {
            shows
                .into_iter()
                .map(|s| ShowLookup::new(s, Some(id), None))
                .collect()
        }),
        LookupTerm::Tmdb(id) => tv
            .show_details(id)
            .await
            .map(|d| vec![ShowLookup::from_details(d)]),
    };
    match found {
        Ok(found) => Ok(Json(found)),
        Err(MetadataError::NotFound) => Ok(Json(Vec::new())),
        Err(error) => Err(tv_provider_error(error)),
    }
}
