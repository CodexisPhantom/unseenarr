//! Named compatibility addresses (`/radarr/<slug>/api/v3` and
//! `/sonarr/<slug>/api/v3`, issue #691): CRUD for the settings page and the
//! request extension the compatibility handlers read.

use std::convert::Infallible;

use axum::Json;
use axum::extract::{FromRequestParts, Path, Request, State};
use axum::http::StatusCode;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use db::compat_addresses::{Address, AddressError};
use db::entities::{episode_files, quality_profiles, show_profiles};
use db::movies::{Movie as StoredMovie, ProfileLink};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tower::ServiceExt;
use utoipa::ToSchema;

use crate::AppState;
use crate::access::{Require, SettingsManage};
use crate::audit::{Actor, ClientIp, Event, record};
use crate::compat::{CompatError, CompatService, dispatch_prefix};
use crate::error::Problem;

/// The address a compatibility request was mounted under. The default
/// (unnamed) `/radarr` and `/sonarr` mounts have `id == 0` and keep their
/// existing all-profiles behavior.
#[derive(Debug, Clone, Default)]
pub struct CompatAddress {
    pub id: i32,
    pub slug: String,
    pub profile_ids: Vec<i32>,
}

impl CompatAddress {
    #[must_use]
    pub fn named(&self) -> bool {
        self.id > 0
    }

    #[must_use]
    pub fn contains(&self, quality_profile_id: i32) -> bool {
        self.profile_ids.contains(&quality_profile_id)
    }

    #[must_use]
    pub fn position(&self, quality_profile_id: i32) -> Option<usize> {
        self.profile_ids
            .iter()
            .position(|id| *id == quality_profile_id)
    }

    #[must_use]
    pub fn profile_filter(&self) -> Option<&[i32]> {
        self.named().then_some(self.profile_ids.as_slice())
    }

    #[must_use]
    pub fn from_db(address: Address) -> Self {
        Self {
            id: address.id,
            slug: address.slug,
            profile_ids: address.profile_ids,
        }
    }
}

impl FromRequestParts<AppState> for CompatAddress {
    type Rejection = Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        _state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        Ok(parts.extensions.get::<Self>().cloned().unwrap_or_default())
    }
}

/// Matches `/radarr/<slug>/<section>/v3[/...]` or
/// `/sonarr/<slug>/<section>/v3[/...]` case-insensitively and returns the
/// lower-case slug with the original prefix to strip.
fn named_prefix(path: &str, app: &str, section: &str) -> Option<(String, String)> {
    let trimmed = path.strip_prefix('/')?;
    let segments: Vec<&str> = trimmed.split('/').collect();
    if segments.len() < 4
        || !segments[0].eq_ignore_ascii_case(app)
        || !segments[2].eq_ignore_ascii_case(section)
        || !segments[3].eq_ignore_ascii_case("v3")
    {
        return None;
    }
    let slug = segments[1].trim();
    if slug.is_empty() {
        return None;
    }
    let prefix_len = 1
        + segments[0].len()
        + 1
        + segments[1].len()
        + 1
        + segments[2].len()
        + 1
        + segments[3].len();
    path.get(..prefix_len)
        .map(|prefix| (slug.to_ascii_lowercase(), prefix.to_owned()))
}

/// Routes a request under a named address to the compatibility service with
/// the address context in request extensions. An unknown address answers the
/// Radarr-style `404`. Returns the request unchanged when the path is not a
/// named address path.
pub(crate) async fn route_named(
    req: Request,
    state: &AppState,
    app: &str,
    media_kind: &str,
    section: &str,
    service: CompatService,
) -> Result<Response, Request> {
    let Some((slug, prefix)) = named_prefix(req.uri().path(), app, section) else {
        return Err(req);
    };
    let (mut parts, body) = req.into_parts();
    if let Err(error) = crate::compat::authenticate_api_key(&mut parts, state).await {
        return Ok(error.into_response());
    }
    let req = Request::from_parts(parts, body);
    let address = match db::compat_addresses::find_by_kind_slug(&state.db, media_kind, &slug).await
    {
        Ok(Some(address)) => address,
        Ok(None) => return Ok(CompatError::not_found().into_response()),
        Err(error) => {
            tracing::error!(%error, %slug, "compat address lookup");
            return Ok(CompatError::internal().into_response());
        }
    };
    let context = CompatAddress::from_db(address);
    let mut req = match dispatch_prefix(req, &prefix) {
        Ok(req) => req,
        Err(req) => return Err(req),
    };
    req.extensions_mut().insert(context);
    Ok(service
        .oneshot(req)
        .await
        .unwrap_or_else(|never| match never {}))
}

/// The quality profiles visible through this address, in address order:
/// every profile of `media_kind` for the default mount.
pub(crate) async fn profiles_for_address(
    state: &AppState,
    address: &CompatAddress,
    media_kind: &str,
) -> Result<Vec<quality_profiles::Model>, sea_orm::DbErr> {
    let models = db::profiles::list_for_kind(&state.db, media_kind).await?;
    if !address.named() {
        return Ok(models);
    }
    let mut by_id: std::collections::HashMap<i32, quality_profiles::Model> =
        models.into_iter().map(|model| (model.id, model)).collect();
    Ok(address
        .profile_ids
        .iter()
        .filter_map(|id| by_id.remove(id))
        .collect())
}

/// Whether a stored movie has at least one profile of this address.
#[must_use]
pub(crate) fn movie_in_address(movie: &StoredMovie, address: &CompatAddress) -> bool {
    !address.named()
        || movie
            .profiles
            .iter()
            .any(|profile| address.contains(profile.quality_profile_id))
}

/// The profile of a movie shown through this address: the primary profile on
/// the default mount; on a named address the address profile attached to the
/// movie, preferring a profile with a file and then the address order.
#[must_use]
pub(crate) fn selected_movie_profile<'a>(
    movie: &'a StoredMovie,
    address: &CompatAddress,
) -> Option<&'a ProfileLink> {
    if !address.named() {
        return movie
            .profiles
            .iter()
            .find(|profile| profile.is_primary)
            .or_else(|| movie.profiles.first());
    }
    movie
        .profiles
        .iter()
        .filter(|profile| address.contains(profile.quality_profile_id))
        .min_by_key(|profile| {
            (
                profile.file_id.is_none(),
                address
                    .position(profile.quality_profile_id)
                    .unwrap_or(usize::MAX),
            )
        })
}

/// Whether a show has at least one profile of this address.
#[must_use]
pub(crate) fn series_in_address(links: &[show_profiles::Model], address: &CompatAddress) -> bool {
    !address.named()
        || links
            .iter()
            .any(|link| address.contains(link.quality_profile_id))
}

/// The show profile link shown through this address: the address profile
/// attached to the show, preferring a profile with a file and then the
/// address order. `None` on a named address when the show has no address
/// profile.
#[must_use]
pub(crate) fn selected_series_link<'a>(
    links: &'a [show_profiles::Model],
    files: &[episode_files::Model],
    show_id: i32,
    address: &CompatAddress,
) -> Option<&'a show_profiles::Model> {
    if !address.named() {
        return links
            .iter()
            .find(|link| link.is_primary)
            .or_else(|| links.first());
    }
    let with_file: std::collections::HashSet<i32> = files
        .iter()
        .filter(|file| file.show_id == show_id)
        .filter_map(|file| file.show_profile_id)
        .collect();
    selected_series_link_with(links, |link| with_file.contains(&link.id), address)
}

/// The address's chosen show profile link when the caller already knows which
/// links have a file.
pub(crate) fn selected_series_link_with<'a>(
    links: &'a [show_profiles::Model],
    has_file: impl Fn(&show_profiles::Model) -> bool,
    address: &CompatAddress,
) -> Option<&'a show_profiles::Model> {
    if !address.named() {
        return links
            .iter()
            .find(|link| link.is_primary)
            .or_else(|| links.first());
    }
    links
        .iter()
        .filter(|link| address.contains(link.quality_profile_id))
        .min_by_key(|link| {
            (
                !has_file(link),
                address
                    .position(link.quality_profile_id)
                    .unwrap_or(usize::MAX),
            )
        })
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AddressProfile {
    id: i32,
    name: String,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CompatAddressResource {
    id: i32,
    /// `movie` for a Radarr address, `show` for a Sonarr address.
    media_kind: String,
    slug: String,
    /// The address's quality profiles in shown order.
    profiles: Vec<AddressProfile>,
    created_at: String,
    updated_at: String,
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CompatAddressBody {
    /// `movie` or `show`.
    media_kind: String,
    /// The URL path segment. Lower case letters, digits and `-`.
    slug: String,
    /// Quality profile ids in shown order. A profile belongs to only one
    /// address.
    profile_ids: Vec<i32>,
}

fn failed(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "compat addresses");
    Problem::internal()
}

fn address_error(error: AddressError) -> Problem {
    match error {
        AddressError::NotFound => Problem::not_found(),
        AddressError::SlugTaken => {
            Problem::conflict("slug_taken", "A server address with this name exists")
        }
        AddressError::KindChange => Problem::validation(
            "mediaKind",
            "cannot be changed after the address is created",
        ),
        AddressError::InvalidKind => Problem::validation("mediaKind", "must be `movie` or `show`"),
        AddressError::InvalidSlug(message) => Problem::validation("slug", message),
        AddressError::EmptyProfiles => {
            Problem::validation("profileIds", "must hold at least one quality profile")
        }
        AddressError::DuplicateProfile => {
            Problem::validation("profileIds", "must not repeat a quality profile")
        }
        AddressError::ProfileNotFound => {
            Problem::validation("profileIds", "must be ids of existing quality profiles")
        }
        AddressError::ProfileWrongKind => Problem::validation(
            "profileIds",
            "must be quality profiles of the address's kind",
        ),
        AddressError::ProfileTaken => Problem::conflict(
            "profile_taken",
            "A quality profile belongs to only one address",
        ),
        AddressError::Db(error) => failed(error),
    }
}

async fn resources(
    state: &AppState,
    addresses: Vec<Address>,
) -> Result<Vec<CompatAddressResource>, Problem> {
    if addresses.is_empty() {
        return Ok(Vec::new());
    }
    let profile_ids: Vec<i32> = {
        let mut ids: std::collections::BTreeSet<i32> = std::collections::BTreeSet::new();
        for address in &addresses {
            ids.extend(address.profile_ids.iter().copied());
        }
        ids.into_iter().collect()
    };
    let profiles: std::collections::HashMap<i32, String> =
        db::profiles::find_by_ids(&state.db, &profile_ids)
            .await
            .map_err(failed)?
            .into_iter()
            .map(|profile| (profile.id, profile.name))
            .collect();
    Ok(addresses
        .into_iter()
        .map(|address| CompatAddressResource {
            id: address.id,
            media_kind: address.media_kind,
            slug: address.slug,
            profiles: address
                .profile_ids
                .iter()
                .filter_map(|id| {
                    profiles.get(id).map(|name| AddressProfile {
                        id: *id,
                        name: name.clone(),
                    })
                })
                .collect(),
            created_at: address.created_at,
            updated_at: address.updated_at,
        })
        .collect())
}

async fn resource(state: &AppState, address: Address) -> Result<CompatAddressResource, Problem> {
    resources(state, vec![address])
        .await?
        .into_iter()
        .next()
        .ok_or_else(Problem::internal)
}

/// Every named compatibility address, by kind then slug.
#[utoipa::path(
    get,
    path = "/api/v1/compat-addresses",
    tag = "compat-addresses",
    responses(
        (status = 200, description = "The addresses", body = Vec<CompatAddressResource>),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn list_addresses(
    _: Require<SettingsManage>,
    State(state): State<AppState>,
) -> Result<Json<Vec<CompatAddressResource>>, Problem> {
    let addresses = db::compat_addresses::list(&state.db)
        .await
        .map_err(failed)?;
    Ok(Json(resources(&state, addresses).await?))
}

/// Creates a named compatibility address.
#[utoipa::path(
    post,
    path = "/api/v1/compat-addresses",
    tag = "compat-addresses",
    request_body = CompatAddressBody,
    responses(
        (status = 201, description = "The new address", body = CompatAddressResource),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 409, description = "The name or a profile is taken", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn create_address(
    caller: Require<SettingsManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<CompatAddressBody>,
) -> Result<(StatusCode, Json<CompatAddressResource>), Problem> {
    let created =
        db::compat_addresses::create(&state.db, &body.media_kind, body.slug, &body.profile_ids)
            .await
            .map_err(address_error)?;
    let event = Event::new("compat_address.created")
        .target("compat_address", created.id)
        .data(json!({
            "mediaKind": created.media_kind,
            "slug": created.slug,
            "profileIds": created.profile_ids,
        }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    let resource = resource(&state, created).await?;
    Ok((StatusCode::CREATED, Json(resource)))
}

/// Replaces a named compatibility address's name and ordered profiles.
#[utoipa::path(
    put,
    path = "/api/v1/compat-addresses/{id}",
    tag = "compat-addresses",
    params(("id" = i32, Path, description = "Address id")),
    request_body = CompatAddressBody,
    responses(
        (status = 200, description = "The changed address", body = CompatAddressResource),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such address", body = Problem),
        (status = 409, description = "The name or a profile is taken", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn update_address(
    caller: Require<SettingsManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path(id): Path<i32>,
    Json(body): Json<CompatAddressBody>,
) -> Result<Json<CompatAddressResource>, Problem> {
    let updated = db::compat_addresses::update(
        &state.db,
        id,
        &body.media_kind,
        body.slug,
        &body.profile_ids,
    )
    .await
    .map_err(address_error)?;
    let event = Event::new("compat_address.updated")
        .target("compat_address", updated.id)
        .data(json!({
            "mediaKind": updated.media_kind,
            "slug": updated.slug,
            "profileIds": updated.profile_ids,
        }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(Json(resource(&state, updated).await?))
}

/// Deletes a named compatibility address. Titles and files stay.
#[utoipa::path(
    delete,
    path = "/api/v1/compat-addresses/{id}",
    tag = "compat-addresses",
    params(("id" = i32, Path, description = "Address id")),
    responses(
        (status = 204, description = "Deleted"),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 404, description = "No such address", body = Problem),
    )
)]
pub async fn delete_address(
    caller: Require<SettingsManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Path(id): Path<i32>,
) -> Result<StatusCode, Problem> {
    let before = db::compat_addresses::find(&state.db, id)
        .await
        .map_err(failed)?
        .ok_or_else(Problem::not_found)?;
    db::compat_addresses::delete(&state.db, id)
        .await
        .map_err(address_error)?;
    let event = Event::new("compat_address.deleted")
        .target("compat_address", id)
        .data(json!({ "mediaKind": before.media_kind, "slug": before.slug }));
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(StatusCode::NO_CONTENT)
}
