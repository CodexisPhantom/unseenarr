//! RSS sync (issue #68, docs/08-integrations.md).
//!
//! Fetches the latest items of every enabled indexer, keeps only the items
//! newer than the last one seen for that indexer, matches them to monitored
//! movies by title and year, scores them against each wanted profile of the
//! movie or show, and grabs the best accepted release per wanted movie
//! profile and every accepted TV release whose episodes are not yet covered
//! in the run.

use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::{DateTime, Utc};
use db::entities::movies;
use db::secret::decrypt;
use unseenarr_core::availability::is_available;
use unseenarr_core::indexer::{IndexerRelease, latest_pages};
use unseenarr_core::naming::normalize_title;
use unseenarr_core::release;
use unseenarr_core::scoring::{
    self, Candidate as ScoringCandidate, ReleaseRef, TvContext, TvShow, TvTarget,
};
use unseenarr_core::search::{CachedRelease, CachedTarget};

use crate::AppState;
use crate::download_clients::connect;
use crate::error::Problem;
use crate::grab::{GrabAttempts, active_download, choose_client, download_link, send_to_client};
use crate::indexer_backoff::{IndexerFailure, record_failure, record_success, skipped_message};
use crate::indexer_factory::IndexerFactory;
use crate::releases::scoring_input;
use crate::tv_releases::{existing_episode_files, tv_episode_refs, tv_scoring_input};

/// Setting for the RSS sync interval (`docs/10-configuration.md`).
pub const RSS_SYNC_KEY: &str = "tasks.rss_sync_interval_minutes";
/// Default RSS sync interval, in minutes.
pub const DEFAULT_RSS_SYNC_MINUTES: u64 = 30;
/// The most pages of one indexer's feed an RSS sync reads (issue #726).
pub const RSS_MAX_PAGES: usize = 10;

/// One item of an indexer's latest-releases feed.
type Payload = IndexerRelease;

trait PayloadExt {
    fn release_ref(&self) -> ReleaseRef<'_>;
    fn guid(&self) -> &str;
    fn title(&self) -> &str;

    /// The cache entry a grab needs.
    fn cached(
        &self,
        movie_id: i32,
        movie_profile_id: i32,
        indexer_id: i32,
        indexer_name: &str,
        quality_id: i32,
        custom_format_score: i32,
    ) -> CachedRelease;

    /// The cache entry a show grab needs.
    fn cached_tv(
        &self,
        target: CachedTarget,
        indexer_id: i32,
        indexer_name: &str,
        quality_id: i32,
        custom_format_score: i32,
    ) -> CachedRelease;
}

impl PayloadExt for IndexerRelease {
    fn release_ref(&self) -> ReleaseRef<'_> {
        self.into()
    }

    fn guid(&self) -> &str {
        &self.guid
    }

    fn title(&self) -> &str {
        &self.title
    }

    fn cached(
        &self,
        movie_id: i32,
        movie_profile_id: i32,
        indexer_id: i32,
        indexer_name: &str,
        quality_id: i32,
        custom_format_score: i32,
    ) -> CachedRelease {
        CachedRelease {
            target: CachedTarget::Movie {
                movie_id,
                movie_profile_id,
            },
            indexer_id,
            indexer_name: indexer_name.to_owned(),
            guid: self.guid.clone(),
            title: self.title.clone(),
            indexer_flags: self.indexer_flags.clone(),
            minimum_ratio: self.minimum_ratio,
            minimum_seed_time_seconds: self.minimum_seed_time_seconds,
            download_url: self.download_url.clone(),
            magnet_url: self.magnet_url.clone(),
            info_hash: self.info_hash.clone(),
            size: self.size,
            quality_id,
            custom_format_score,
            protocol: self.protocol.as_str().to_owned(),
            accepted: true,
            group: Vec::new(),
        }
    }

    fn cached_tv(
        &self,
        target: CachedTarget,
        indexer_id: i32,
        indexer_name: &str,
        quality_id: i32,
        custom_format_score: i32,
    ) -> CachedRelease {
        CachedRelease {
            target,
            indexer_id,
            indexer_name: indexer_name.to_owned(),
            guid: self.guid.clone(),
            title: self.title.clone(),
            indexer_flags: self.indexer_flags.clone(),
            minimum_ratio: self.minimum_ratio,
            minimum_seed_time_seconds: self.minimum_seed_time_seconds,
            download_url: self.download_url.clone(),
            magnet_url: self.magnet_url.clone(),
            info_hash: self.info_hash.clone(),
            size: self.size,
            quality_id,
            custom_format_score,
            protocol: self.protocol.as_str().to_owned(),
            accepted: true,
            group: Vec::new(),
        }
    }
}

/// A feed item with the facts of the indexer that returned it.
#[derive(Debug, Clone)]
struct Candidate {
    indexer_id: i32,
    indexer_name: String,
    indexer_priority: i32,
    indexer_tags: Vec<i32>,
    /// Retention in days the indexer advertises in its Newznab caps.
    indexer_retention_days: Option<u32>,
    /// The indexer's minimum seeders (issue #725).
    indexer_minimum_seeders: Option<u32>,
    payload: Payload,
}

/// One indexer's new items and the marker to store after the run.
struct Fetched {
    indexer_id: i32,
    indexer_name: String,
    indexer_priority: i32,
    indexer_tags: Vec<i32>,
    /// Retention in days the indexer advertises in its Newznab caps.
    retention_days: Option<u32>,
    indexer_minimum_seeders: Option<u32>,
    payloads: Vec<Payload>,
    /// The newest item of the feed, when the feed was not empty.
    marker: Option<(String, Option<String>)>,
}

fn format_timestamp(value: DateTime<Utc>) -> String {
    value.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

fn parse_timestamp(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|value| value.with_timezone(&Utc))
}

/// The title and year a parsed release name says, against the movie.
fn matches_movie(movie: &movies::Model, parsed: &release::ParsedRelease) -> bool {
    let parsed_title = normalize_title(&parsed.title);
    !parsed_title.is_empty()
        && parsed_title == normalize_title(&movie.title)
        && parsed.year.is_none_or(|year| i32::from(year) == movie.year)
}

/// The items newer than the last one the indexer reported.
fn new_items(items: Vec<Payload>, last_guid: Option<&str>, last_at: Option<&str>) -> Vec<Payload> {
    let Some(last_guid) = last_guid else {
        return items;
    };
    if let Some(position) = items.iter().position(|item| item.guid() == last_guid) {
        return items.into_iter().take(position).collect();
    }
    // The last seen item rotated out of the feed: fall back to its timestamp.
    let Some(last_at) = last_at.and_then(parse_timestamp) else {
        return items;
    };
    items
        .into_iter()
        .filter(|item| item.posted_at().is_none_or(|published| published > last_at))
        .collect()
}

/// The item that becomes the new last seen marker: the newest by timestamp,
/// or the first one when the feed has no timestamps.
fn newest(items: &[Payload]) -> Option<&Payload> {
    if items.iter().all(|item| item.posted_at().is_none()) {
        return items.first();
    }
    items.iter().max_by_key(|item| item.posted_at())
}

async fn fetch_feed(
    state: &AppState,
    indexer: &db::indexers::Indexer,
) -> Result<(Vec<Payload>, Option<u32>), IndexerFailure> {
    let model = &indexer.model;
    if let Err(error) = IndexerFactory::check_kind(&model.kind) {
        return Err(IndexerFailure::not_retryable(error.message()));
    }
    let api_key = decrypt(&state.secrets, &model.api_key).map_err(|_| {
        IndexerFailure::not_retryable("The stored API key cannot be read; enter it again")
    })?;
    let movie_categories: Vec<i32> = serde_json::from_value(model.categories.clone())
        .map_err(|_| IndexerFailure::not_retryable("The stored categories could not be read"))?;
    let tv_categories: Vec<i32> = serde_json::from_value(model.tv_categories.clone())
        .map_err(|_| IndexerFailure::not_retryable("The stored categories could not be read"))?;
    // One feed serves movies and shows, so ask for both category sets. An
    // empty TV list adds nothing; the movie list already applies.
    let mut categories = movie_categories;
    for id in tv_categories {
        if !categories.contains(&id) {
            categories.push(id);
        }
    }
    let factory = IndexerFactory::new(state, [model.proxy_id]).await;
    let client = factory
        .build(state, model, api_key.expose())
        .map_err(|error| IndexerFailure::not_retryable(error.message()))?;
    let client = crate::indexer_history::recorded_client(
        state.indexer_history.clone(),
        client,
        model.id,
        model.name.clone(),
        db::indexer_history::Source::Rss,
    );
    let keep_for_manual = crate::indexer_ranking::enabled(state).await;
    if let Some(limit) =
        crate::indexer_limits::reserve_automatic_query(state, model, keep_for_manual)
    {
        return Err(IndexerFailure::not_retryable(limit.message));
    }
    let caps = state
        .indexer_caps
        .caps(
            model.id,
            &model.url,
            &model.kind,
            &model.api_key,
            client.as_ref(),
        )
        .await
        .map_err(|error| IndexerFailure::from_indexer(&error))?;
    let retention_days = caps.retention_days;
    let items = latest_pages(
        client.as_ref(),
        &caps,
        &categories,
        model.rss_last_seen_guid.as_deref(),
        RSS_MAX_PAGES,
    )
    .await
    .map_err(|error| IndexerFailure::from_indexer(&error))?;
    Ok((items, retention_days))
}

/// Fetches one indexer and keeps only the items newer than its last seen one.
/// A backed-off indexer is skipped without a request (issue #336); that
/// skip is not a failure, so `run` must not record it as one.
async fn fetch_indexer(
    state: &AppState,
    indexer: &db::indexers::Indexer,
) -> Result<Fetched, IndexerFailure> {
    if let Some(message) = skipped_message(&indexer.model, Utc::now()) {
        return Err(IndexerFailure::not_retryable(message));
    }
    let (items, retention_days) = fetch_feed(state, indexer).await?;
    let indexer_minimum_seeders = indexer
        .model
        .minimum_seeders
        .and_then(|value| u32::try_from(value).ok());
    let Some(newest) = newest(&items) else {
        return Ok(Fetched {
            indexer_id: indexer.model.id,
            indexer_name: indexer.model.name.clone(),
            indexer_priority: indexer.model.priority,
            indexer_tags: indexer.tags.clone(),
            retention_days,
            indexer_minimum_seeders,
            payloads: Vec::new(),
            marker: None,
        });
    };
    let marker = (
        newest.guid().to_owned(),
        newest.posted_at().map(format_timestamp),
    );
    let payloads = new_items(
        items,
        indexer.model.rss_last_seen_guid.as_deref(),
        indexer.model.rss_last_seen_at.as_deref(),
    );
    Ok(Fetched {
        indexer_id: indexer.model.id,
        indexer_name: indexer.model.name.clone(),
        indexer_priority: indexer.model.priority,
        indexer_tags: indexer.tags.clone(),
        retention_days,
        indexer_minimum_seeders,
        payloads,
        marker: Some(marker),
    })
}

/// True when a failed grab is about the download client, the release file
/// download or the absence of a usable client, not the release. The feed
/// marker stays then, so the next run offers the release again.
fn client_failure(problem: &Problem) -> bool {
    matches!(
        problem.code.as_str(),
        "internal"
            | "no_download_client"
            | "client_unavailable"
            | "client_credentials_rejected"
            | "client_api_key_rejected"
            | "client_banned"
            | "client_api_key_missing"
            | "client_api_key_unreadable"
            | "client_password_unreadable"
            | "client_download_id_missing"
            | "release_download_failed"
            | "release_file_invalid"
            | "indexer_grab_limit"
    )
}

/// True when the client refused to let us in, so one run makes at most one
/// login attempt against it. qBittorrent bans repeated failed logins. Other
/// client errors can be about one release, such as a torrent that qBittorrent
/// does not list, so they leave the client in use.
fn disables_client(problem: &Problem) -> bool {
    matches!(
        problem.code.as_str(),
        "client_credentials_rejected" | "client_api_key_rejected" | "client_banned"
    )
}

/// The download clients of one RSS run and the ones already found unusable.
/// A client whose stored secret cannot be read is skipped before any grab,
/// and a client that fails during the run is not asked again.
struct RunClients {
    clients: Vec<db::download_clients::Client>,
    unusable: HashSet<i32>,
}

impl RunClients {
    async fn load(state: &AppState) -> Result<Self, String> {
        let clients = db::download_clients::list(&state.db)
            .await
            .map_err(|error| error.to_string())?;
        let mut unusable = HashSet::new();
        for client in &clients {
            if !client.model.enabled {
                continue;
            }
            if let Err(problem) = connect(state, &client.model) {
                tracing::warn!(
                    client = %client.model.name,
                    error = %problem.title,
                    "RSS sync cannot use the download client"
                );
                unusable.insert(client.model.id);
            }
        }
        Ok(Self { clients, unusable })
    }

    /// True while at least one enabled client can be used this run.
    fn has_usable(&self) -> bool {
        self.clients
            .iter()
            .any(|client| client.model.enabled && !self.unusable.contains(&client.model.id))
    }

    /// The usable client a grab would send to for the protocol and tags.
    fn chosen(&self, usenet: bool, tags: &[i32]) -> Option<i32> {
        choose_client(&self.clients, usenet, tags)
            .filter(|client| !self.unusable.contains(&client.model.id))
            .map(|client| client.model.id)
    }

    fn mark_unusable(&mut self, client_id: i32) {
        self.unusable.insert(client_id);
    }
}

/// Scores the candidates of one movie against each of its wanted profiles
/// and grabs the best accepted release per wanted profile. A wanted profile
/// has no file, or a file below its cutoff while upgrades are allowed — the
/// same rule as the missing search (`scoring::wants_file`). Returns how many
/// profiles grabbed. Every indexer whose grab failed for a client reason is
/// added to `retry_indexers`, so the caller keeps that feed's marker for the
/// next run.
async fn grab_movie(
    state: &AppState,
    movie: &db::movies::Movie,
    candidates: &[Candidate],
    now: DateTime<Utc>,
    clients: &mut RunClients,
    retry_indexers: &mut HashSet<i32>,
) -> Result<usize, String> {
    let mut grabbed = 0usize;
    for profile in &movie.profiles {
        let input = scoring_input(state, movie, Some(profile.id))
            .await
            .map_err(|problem| problem.detail.unwrap_or(problem.title))?;
        if !scoring::wants_file(&input.profile, input.upgrade_allowed, input.existing) {
            continue;
        }
        let context = scoring::Context {
            movie: scoring::Movie {
                title: &movie.model.title,
                year: u16::try_from(movie.model.year).ok(),
                runtime_minutes: movie
                    .model
                    .runtime
                    .and_then(|minutes| u32::try_from(minutes).ok()),
                original_language: movie.model.original_language.as_deref(),
                tags: &movie.tags,
            },
            profile: &input.profile,
            upgrade_allowed: input.upgrade_allowed,
            size_limits: &input.size_limits,
            custom_formats: &input.scored_formats,
            existing: input.existing,
            blocklisted: &input.blocklisted,
            protocol_preference: input.protocol_preference,
            retention_days: input.retention_days,
            minimum_seeders: input.minimum_seeders,
            now: Some(now),
        };
        let ranked = scoring::rank_entries(
            &context,
            candidates.iter().map(|candidate| {
                let entry = scoring::Candidate {
                    release: candidate.payload.release_ref(),
                    indexer_priority: candidate.indexer_priority,
                    indexer_tags: &candidate.indexer_tags,
                    indexer_retention_days: candidate.indexer_retention_days,
                    indexer_minimum_seeders: candidate.indexer_minimum_seeders,
                };
                (candidate, entry)
            }),
        );
        let mut attempts = GrabAttempts::new();
        for (best, decision) in ranked {
            if !decision.accepted() {
                continue;
            }
            if attempts.exhausted() {
                break;
            }
            let cached = best.payload.cached(
                movie.model.id,
                input.movie_profile_id,
                best.indexer_id,
                &best.indexer_name,
                decision.quality.id(),
                decision.custom_format_score(),
            );
            if let Some(message) = active_download(state, &cached)
                .await
                .map_err(|problem| problem.detail.unwrap_or(problem.title))?
            {
                tracing::warn!(
                    movie_id = movie.model.id,
                    movie_profile_id = profile.id,
                    message,
                    "RSS sync skipped the grab because the profile already has an active download"
                );
                break;
            }
            if download_link(&cached).is_none() {
                tracing::warn!(
                    movie_id = movie.model.id,
                    movie_profile_id = profile.id,
                    "RSS sync skipped the grab because the release has no download link"
                );
                continue;
            }
            let Some(client_id) = clients.chosen(cached.protocol == "usenet", &movie.tags) else {
                tracing::warn!(
                    movie_id = movie.model.id,
                    movie_profile_id = profile.id,
                    "RSS sync skipped the grab because no usable download client serves the release"
                );
                retry_indexers.insert(best.indexer_id);
                continue;
            };
            match send_to_client(
                state,
                &cached,
                crate::events::SYSTEM_ACTOR,
                db::indexer_history::Source::Rss,
                &mut attempts,
            )
            .await
            {
                Ok(download) => {
                    tracing::info!(
                        movie_id = movie.model.id,
                        movie_profile_id = profile.id,
                        download_id = download.download_id,
                        "RSS sync grabbed a release"
                    );
                    grabbed += 1;
                    break;
                }
                Err(failure) => {
                    let problem = &failure.problem;
                    tracing::warn!(
                        movie_id = movie.model.id,
                        movie_profile_id = profile.id,
                        error = %problem.title,
                        "RSS sync could not grab the release"
                    );
                    if client_failure(problem) {
                        retry_indexers.insert(best.indexer_id);
                        if disables_client(problem) {
                            clients.mark_unusable(client_id);
                        }
                    }
                    if !failure.retry {
                        break;
                    }
                }
            }
        }
    }
    Ok(grabbed)
}

fn matches_show_titles(
    show: &db::entities::shows::Model,
    normalized_titles: &HashSet<String>,
    parsed: &unseenarr_core::tv_release::ParsedTvRelease,
) -> bool {
    let parsed_title = normalize_title(&parsed.title);
    !parsed_title.is_empty()
        && normalized_titles.contains(&parsed_title)
        && parsed.year.is_none_or(|year| i32::from(year) == show.year)
}

/// Scores the candidates of one show season against each show profile and
/// grabs each accepted release whose episodes are not yet covered for that
/// profile. Automatic rules apply, so a pack only wins when every episode it
/// covers is wanted or upgradeable. Returns how many releases grabbed and the
/// indexers whose grab failed for a client reason, so the caller keeps those
/// feeds' markers for the next run. A release blocked by a client failure also
/// blocks its episodes for that profile so a lower-ranked release does not
/// replace it in the same run.
#[allow(clippy::too_many_arguments)]
async fn grab_show_season(
    state: &AppState,
    show: &db::entities::shows::Model,
    episodes: &[db::entities::episodes::Model],
    season: i32,
    aliases: &[String],
    candidates: &[Candidate],
    now: DateTime<Utc>,
    clients: &mut RunClients,
) -> Result<(usize, HashSet<i32>), String> {
    let links = db::shows::profiles_of(&state.db, show.id)
        .await
        .map_err(|error| error.to_string())?;
    let profile_choices: Vec<Option<i32>> = if links.is_empty() {
        vec![None]
    } else {
        links
            .iter()
            .map(|profile| Some(profile.quality_profile_id))
            .collect()
    };
    let alias_refs: Vec<&str> = aliases.iter().map(String::as_str).collect();
    let show_tags = db::shows::tag_ids_of(&state.db, show.id)
        .await
        .map_err(|error| error.to_string())?;
    let refs = tv_episode_refs(episodes);
    let today = now.format("%Y-%m-%d").to_string();
    let blocklisted = db::downloads::blocklisted_titles_for_show(&state.db, show.id)
        .await
        .map_err(|error| error.to_string())?;
    let mut grabbed = 0usize;
    let mut retry_indexers = HashSet::new();
    for profile_choice in profile_choices {
        let input = match tv_scoring_input(state, show.id, profile_choice).await {
            Ok(input) => input,
            Err(problem) => {
                tracing::warn!(
                    show_id = show.id,
                    season,
                    profile_id = ?profile_choice,
                    detail = %problem.title,
                    "RSS sync cannot score the show profile"
                );
                continue;
            }
        };
        let existing =
            match existing_episode_files(state, show, input.show_profile_id, &input.scored_formats)
                .await
            {
                Ok(existing) => existing,
                Err(problem) => {
                    tracing::warn!(
                        show_id = show.id,
                        season,
                        profile_id = ?profile_choice,
                        detail = %problem.title,
                        "RSS sync cannot read the show profile's episode files"
                    );
                    continue;
                }
            };
        let active: Vec<i32> = match db::downloads::list_active(&state.db).await {
            Ok(rows) => rows
                .into_iter()
                .filter(|row| {
                    row.show_id == Some(show.id)
                        && input.show_profile_id.is_none_or(|link| {
                            row.download
                                .show_profile_id
                                .is_none_or(|row_link| row_link == link)
                        })
                })
                .flat_map(|row| row.episode_ids)
                .collect(),
            Err(error) => {
                tracing::warn!(
                    show_id = show.id,
                    season,
                    profile_id = ?profile_choice,
                    %error,
                    "RSS sync cannot check active show downloads"
                );
                continue;
            }
        };
        let context = TvContext {
            show: TvShow {
                title: &show.title,
                original_title: show.original_title.as_deref(),
                original_language: show.original_language.as_deref(),
                aliases: &alias_refs,
                year: u16::try_from(show.year).ok(),
                runtime_minutes: show.runtime.and_then(|minutes| u32::try_from(minutes).ok()),
                tags: &show_tags,
            },
            episodes: &refs,
            target: TvTarget::Season(season),
            profile: &input.profile,
            custom_formats: &input.scored_formats,
            upgrade_allowed: input.upgrade_allowed,
            size_limits: &input.size_limits,
            existing: &existing,
            active_episode_ids: &active,
            blocklisted: &blocklisted,
            manual_override: false,
            minimum_seeders: input.minimum_seeders,
            today: &today,
            protocol_preference: input.protocol_preference,
            retention_days: input.retention_days,
            now: Some(now),
        };
        let ranked = scoring::rank_tv_entries(
            &context,
            candidates.iter().map(|candidate| {
                let entry = ScoringCandidate {
                    release: candidate.payload.release_ref(),
                    indexer_priority: candidate.indexer_priority,
                    indexer_tags: &candidate.indexer_tags,
                    indexer_retention_days: candidate.indexer_retention_days,
                    indexer_minimum_seeders: candidate.indexer_minimum_seeders,
                };
                (candidate, entry)
            }),
        );
        let mut covered: HashSet<i32> = HashSet::new();
        let mut blocked: HashSet<i32> = HashSet::new();
        let mut episode_attempts: BTreeMap<Vec<i32>, GrabAttempts> = BTreeMap::new();
        for (candidate, decision) in ranked {
            if !decision.accepted() {
                continue;
            }
            if decision
                .covered_episode_ids
                .iter()
                .any(|episode_id| covered.contains(episode_id) || blocked.contains(episode_id))
            {
                continue;
            }
            let mut episode_set = decision.covered_episode_ids.clone();
            episode_set.sort_unstable();
            let attempts = episode_attempts
                .entry(episode_set)
                .or_insert_with(GrabAttempts::new);
            if attempts.exhausted() {
                continue;
            }
            let cached = candidate.payload.cached_tv(
                CachedTarget::Tv {
                    show_id: show.id,
                    episode_ids: decision.covered_episode_ids.clone(),
                    quality_profile_id: input.quality_profile_id,
                    show_profile_id: input.show_profile_id,
                },
                candidate.indexer_id,
                &candidate.indexer_name,
                decision.quality.id(),
                decision.custom_format_score(),
            );
            if download_link(&cached).is_none() {
                tracing::warn!(
                    show_id = show.id,
                    season,
                    "RSS sync skipped the grab because the release has no download link"
                );
                continue;
            }
            let active_message = match active_download(state, &cached).await {
                Ok(message) => message,
                Err(problem) => {
                    tracing::warn!(
                        show_id = show.id,
                        season,
                        profile_id = ?profile_choice,
                        detail = %problem.title,
                        "RSS sync cannot check whether an episode already has an active download"
                    );
                    retry_indexers.insert(candidate.indexer_id);
                    blocked.extend(decision.covered_episode_ids.iter().copied());
                    continue;
                }
            };
            if let Some(message) = active_message {
                tracing::warn!(
                    show_id = show.id,
                    season,
                    profile_id = ?profile_choice,
                    message,
                    "RSS sync skipped the grab because an episode in the release already has an active download"
                );
                continue;
            }
            let Some(client_id) = clients.chosen(cached.protocol == "usenet", &show_tags) else {
                tracing::warn!(
                    show_id = show.id,
                    season,
                    "RSS sync skipped the grab because no usable download client serves the release"
                );
                retry_indexers.insert(candidate.indexer_id);
                blocked.extend(decision.covered_episode_ids.iter().copied());
                continue;
            };
            match send_to_client(
                state,
                &cached,
                crate::events::SYSTEM_ACTOR,
                db::indexer_history::Source::Rss,
                attempts,
            )
            .await
            {
                Ok(download) => {
                    tracing::info!(
                        show_id = show.id,
                        season,
                        download_id = download.download_id,
                        "RSS sync grabbed a TV release"
                    );
                    grabbed += 1;
                    covered.extend(decision.covered_episode_ids.iter().copied());
                }
                Err(failure) => {
                    let problem = &failure.problem;
                    tracing::warn!(
                        show_id = show.id,
                        season,
                        error = %problem.title,
                        "RSS sync could not grab the TV release"
                    );
                    if client_failure(problem) {
                        retry_indexers.insert(candidate.indexer_id);
                        if disables_client(problem) {
                            clients.mark_unusable(client_id);
                        }
                    }
                    if !failure.retry {
                        break;
                    }
                }
            }
        }
    }
    Ok((grabbed, retry_indexers))
}

/// One RSS sync run: every enabled indexer against every wanted movie and
/// monitored show.
pub async fn run(state: &AppState) -> Result<(), String> {
    if crate::automation::paused(state).await {
        tracing::info!("RSS sync skipped because automation is paused");
        return Ok(());
    }
    let movies = db::movies::list(&state.db)
        .await
        .map_err(|error| error.to_string())?;
    let today = Utc::now().format("%Y-%m-%d").to_string();
    let wanted: Vec<&db::movies::Movie> = movies
        .iter()
        .filter(|movie| {
            movie.model.monitored
                && is_available(
                    &movie.model.minimum_availability,
                    movie.model.in_cinemas.as_deref(),
                    movie.model.digital_release.as_deref(),
                    movie.model.physical_release.as_deref(),
                    &today,
                )
        })
        .collect();
    let shows = db::shows::list(&state.db)
        .await
        .map_err(|error| error.to_string())?;
    let monitored_shows: Vec<&db::entities::shows::Model> =
        shows.iter().filter(|show| show.monitored).collect();
    if wanted.is_empty() && monitored_shows.is_empty() {
        return Ok(());
    }
    let indexers: Vec<_> = db::indexers::list(&state.db)
        .await
        .map_err(|error| error.to_string())?
        .into_iter()
        .filter(|indexer| db::indexers::SearchKind::Rss.allowed(&indexer.model))
        .collect();
    if indexers.is_empty() {
        return Ok(());
    }

    let mut fetched = Vec::with_capacity(indexers.len());
    let mut failures = Vec::new();
    for indexer in &indexers {
        match fetch_indexer(state, indexer).await {
            Ok(feed) => {
                record_success(state, indexer.model.id).await;
                fetched.push(feed);
            }
            Err(failure) => {
                // Records only retryable failures; a backed-off skip and
                // configuration errors leave the back-off untouched.
                record_failure(state, indexer.model.id, &failure).await;
                tracing::warn!(
                    indexer = %indexer.model.name,
                    message = %failure.message,
                    "RSS sync failed for the indexer"
                );
                failures.push(format!("{}: {}", indexer.model.name, failure.message));
            }
        }
    }

    let has_payloads = fetched.iter().any(|feed| !feed.payloads.is_empty());
    let mut clients = if has_payloads {
        RunClients::load(state).await?
    } else {
        RunClients {
            clients: Vec::new(),
            unusable: HashSet::new(),
        }
    };
    if has_payloads && !clients.has_usable() {
        tracing::warn!("RSS sync skipped the grabs because no usable download client exists");
    }

    // Every indexer's items compete together, so the best release of a movie
    // wins whatever indexer returned it.
    let mut by_movie: HashMap<i32, Vec<Candidate>> = HashMap::new();
    for feed in &fetched {
        for payload in &feed.payloads {
            let parsed = release::parse(payload.title());
            for movie in &wanted {
                if !matches_movie(&movie.model, &parsed) {
                    continue;
                }
                by_movie.entry(movie.model.id).or_default().push(Candidate {
                    indexer_id: feed.indexer_id,
                    indexer_name: feed.indexer_name.clone(),
                    indexer_priority: feed.indexer_priority,
                    indexer_tags: feed.indexer_tags.clone(),
                    indexer_retention_days: feed.retention_days,
                    indexer_minimum_seeders: feed.indexer_minimum_seeders,
                    payload: payload.clone(),
                });
            }
        }
    }

    let now = Utc::now();
    let mut grabbed = 0usize;
    let mut retry_indexers = HashSet::new();
    for (movie_id, candidates) in by_movie {
        if !clients.has_usable() {
            break;
        }
        let Some(movie) = wanted.iter().find(|movie| movie.model.id == movie_id) else {
            continue;
        };
        match grab_movie(
            state,
            movie,
            &candidates,
            now,
            &mut clients,
            &mut retry_indexers,
        )
        .await
        {
            Ok(count) => grabbed += count,
            Err(message) => {
                tracing::warn!(movie_id, %message, "RSS sync cannot score the movie");
            }
        }
    }

    // TV releases compete per show and season, so a pack can win over the
    // single episodes of the same season.
    if !monitored_shows.is_empty() {
        let monitored_ids: HashSet<i32> = monitored_shows.iter().map(|show| show.id).collect();
        let show_by_id: HashMap<i32, &db::entities::shows::Model> = monitored_shows
            .iter()
            .map(|show| (show.id, *show))
            .collect();
        let mut episodes_by_show: HashMap<i32, Vec<db::entities::episodes::Model>> = HashMap::new();
        for show in &monitored_shows {
            let episodes = db::shows::episodes_of(&state.db, show.id)
                .await
                .map_err(|error| error.to_string())?;
            episodes_by_show.insert(show.id, episodes);
        }
        let all_show_ids: Vec<i32> = shows.iter().map(|show| show.id).collect();
        let alias_rows = db::shows::aliases_of_shows(&state.db, &all_show_ids)
            .await
            .map_err(|error| error.to_string())?;
        let mut aliases_by_show = db::shows::matching_aliases_by_show(&shows, &alias_rows);
        aliases_by_show.retain(|show_id, _| monitored_ids.contains(show_id));
        let alias_refs_by_show: HashMap<i32, Vec<&str>> = aliases_by_show
            .iter()
            .map(|(show_id, aliases)| (*show_id, aliases.iter().map(String::as_str).collect()))
            .collect();
        let mut normalized_by_show: HashMap<i32, HashSet<String>> = HashMap::new();
        for show in &monitored_shows {
            let mut titles: HashSet<String> = HashSet::new();
            let mut add = |title: &str| {
                let key = normalize_title(title);
                if !key.is_empty() {
                    titles.insert(key);
                }
            };
            add(&show.title);
            if let Some(original) = &show.original_title {
                add(original);
            }
            if let Some(aliases) = aliases_by_show.get(&show.id) {
                for alias in aliases {
                    add(alias);
                }
            }
            normalized_by_show.insert(show.id, titles);
        }
        let mut by_season: HashMap<(i32, i32), Vec<Candidate>> = HashMap::new();
        for feed in &fetched {
            for payload in &feed.payloads {
                let base_parsed = unseenarr_core::tv_release::parse(payload.title());
                for show in &monitored_shows {
                    let Some(normalized) = normalized_by_show.get(&show.id) else {
                        continue;
                    };
                    let alias_refs = alias_refs_by_show
                        .get(&show.id)
                        .map_or(&[][..], Vec::as_slice);
                    let parsed = unseenarr_core::tv_release::resolve_title_season(
                        &base_parsed,
                        &show.title,
                        show.original_title.as_deref(),
                        alias_refs,
                    )
                    .unwrap_or_else(|| base_parsed.clone());
                    if !matches_show_titles(show, normalized, &parsed) {
                        continue;
                    }
                    let Some(episodes) = episodes_by_show.get(&show.id) else {
                        continue;
                    };
                    let refs = tv_episode_refs(episodes);
                    let covered = unseenarr_core::scoring::matched_episode_ids(&parsed, &refs);
                    let Some(first) = covered.first() else {
                        continue;
                    };
                    let Some(season) = episodes
                        .iter()
                        .find(|episode| episode.id == *first)
                        .map(|episode| episode.season_number)
                    else {
                        continue;
                    };
                    by_season
                        .entry((show.id, season))
                        .or_default()
                        .push(Candidate {
                            indexer_id: feed.indexer_id,
                            indexer_name: feed.indexer_name.clone(),
                            indexer_priority: feed.indexer_priority,
                            indexer_tags: feed.indexer_tags.clone(),
                            indexer_retention_days: feed.retention_days,
                            indexer_minimum_seeders: feed.indexer_minimum_seeders,
                            payload: payload.clone(),
                        });
                }
            }
        }
        for ((show_id, season), candidates) in by_season {
            if !clients.has_usable() {
                break;
            }
            let Some(show) = show_by_id.get(&show_id).copied() else {
                continue;
            };
            let Some(episodes) = episodes_by_show.get(&show_id) else {
                continue;
            };
            let aliases = aliases_by_show.get(&show_id).map_or(&[][..], Vec::as_slice);
            match grab_show_season(
                state,
                show,
                episodes,
                season,
                aliases,
                &candidates,
                now,
                &mut clients,
            )
            .await
            {
                Ok((count, retry)) => {
                    grabbed += count;
                    retry_indexers.extend(retry);
                }
                Err(message) => {
                    tracing::warn!(show_id, season, %message, "RSS sync cannot score the show");
                }
            }
        }
    }

    // RSS results also find matching releases for older completed downloads.
    // A cross-seed failure never fails the RSS run or moves its markers.
    let feeds: Vec<(i32, String, Vec<IndexerRelease>)> = fetched
        .iter()
        .map(|feed| {
            (
                feed.indexer_id,
                feed.indexer_name.clone(),
                feed.payloads.clone(),
            )
        })
        .collect();
    if let Err(error) = crate::cross_seed::on_rss(state, &feeds).await {
        tracing::warn!(%error, "cross-seed after RSS failed");
    }

    // A run that lost its last usable client must not mark any release seen.
    if has_payloads && !clients.has_usable() {
        for feed in &fetched {
            retry_indexers.insert(feed.indexer_id);
        }
    }

    for feed in &fetched {
        if let Some((guid, at)) = &feed.marker
            && !retry_indexers.contains(&feed.indexer_id)
        {
            db::indexers::set_rss_last_seen(&state.db, feed.indexer_id, guid, at.as_deref())
                .await
                .map_err(|error| error.to_string())?;
        }
    }

    if grabbed > 0 {
        tracing::info!(grabbed, "RSS sync finished");
    }
    // One failing indexer does not fail the run; every one failing does.
    if failures.len() == indexers.len() {
        return Err(failures.join("; "));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use db::entities::movies;

    fn movie_model(
        minimum_availability: &str,
        digital: Option<&str>,
        physical: Option<&str>,
        in_cinemas: Option<&str>,
    ) -> movies::Model {
        movies::Model {
            id: 1,
            tmdb_id: 1,
            imdb_id: None,
            title: "The Matrix".into(),
            original_title: None,
            original_language: Some("en".into()),
            sort_title: "matrix".into(),
            year: 1999,
            overview: None,
            runtime: Some(136),
            status: "released".into(),
            in_cinemas: in_cinemas.map(str::to_owned),
            digital_release: digital.map(str::to_owned),
            physical_release: physical.map(str::to_owned),
            poster_path: None,
            genres: serde_json::Value::Array(Vec::new()),
            collection_id: None,
            root_folder_id: 1,
            folder_name: "The Matrix (1999)".into(),
            monitored: true,
            minimum_availability: minimum_availability.into(),
            language_profile_id: None,
            added_at: "2020-01-01T00:00:00.000Z".into(),
            updated_at: "2020-01-01T00:00:00.000Z".into(),
        }
    }

    fn show_model(title: &str, year: i32) -> db::entities::shows::Model {
        db::entities::shows::Model {
            id: 1,
            tvdb_id: Some(1),
            tmdb_id: Some(1),
            imdb_id: None,
            metadata_provider: "tmdb".into(),
            title: title.into(),
            original_title: None,
            original_language: None,
            sort_title: title.to_lowercase(),
            year,
            overview: None,
            runtime: Some(30),
            status: "continuing".into(),
            series_type: "standard".into(),
            network: None,
            poster_path: None,
            season_folder: true,
            root_folder_id: 1,
            folder_name: format!("{title} ({year})"),
            monitored: true,
            monitor_new_items: "all".into(),
            refreshed_at: None,
            language_profile_id: None,
            added_at: "2020-01-01T00:00:00.000Z".into(),
            updated_at: "2020-01-01T00:00:00.000Z".into(),
        }
    }

    fn payload(guid: &str, title: &str, pub_date: Option<&str>) -> Payload {
        let date = pub_date
            .map(|date| format!("<pubDate>{date}</pubDate>"))
            .unwrap_or_default();
        let xml = format!(
            r#"<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
<channel><item>
<title>{title}</title>
<guid>{guid}</guid>
{date}
<torznab:attr name="magneturl" value="magnet:?xt=urn:btih:aabb"/>
</item></channel></rss>"#
        );
        unseenarr_core::torznab::parse_feed(&xml)
            .unwrap()
            .remove(0)
            .into()
    }

    fn guids(items: &[Payload]) -> Vec<&str> {
        items.iter().map(|item| item.guid()).collect()
    }

    #[test]
    fn matches_movie_compares_the_normalized_title_and_year() {
        let movie = movie_model("released", Some("2020-01-01"), None, None);
        assert!(matches_movie(
            &movie,
            &release::parse("The.Matrix.1999.1080p.BluRay.x264-GROUP")
        ));
        assert!(!matches_movie(
            &movie,
            &release::parse("The.Matrix.2003.1080p.BluRay.x264-GROUP")
        ));
        assert!(!matches_movie(
            &movie,
            &release::parse("The.Matrix.Reloaded.1999.1080p.BluRay.x264-GROUP")
        ));
        // Accents fold: the scene name has none, the movie title does.
        let mut movie = movie;
        movie.title = "Amélie Poulain".into();
        movie.year = 2001;
        assert!(matches_movie(
            &movie,
            &release::parse("Amelie.Poulain.2001.1080p.BluRay.x264-GROUP")
        ));
    }

    #[test]
    fn matches_movie_ignores_a_leading_the_in_both_directions() {
        let mut movie = movie_model("released", Some("2020-01-01"), None, None);
        movie.title = "The Example".into();
        movie.year = 2020;
        assert!(matches_movie(
            &movie,
            &release::parse("Example.2020.1080p.BluRay.x264-GROUP")
        ));
        movie.title = "Example".into();
        assert!(matches_movie(
            &movie,
            &release::parse("The.Example.2020.1080p.BluRay.x264-GROUP")
        ));
    }

    fn matches_with(
        show: &db::entities::shows::Model,
        aliases: &[String],
        parsed: &unseenarr_core::tv_release::ParsedTvRelease,
    ) -> bool {
        let mut titles = HashSet::new();
        for title in std::iter::once(&show.title)
            .chain(show.original_title.iter())
            .chain(aliases.iter())
        {
            let key = normalize_title(title);
            if !key.is_empty() {
                titles.insert(key);
            }
        }
        matches_show_titles(show, &titles, parsed)
    }

    #[test]
    fn matches_show_ignores_a_leading_the_in_both_directions() {
        let mut show = show_model("The Example", 2020);
        let parsed = unseenarr_core::tv_release::parse("Example.S01E01.1080p.WEBDL.x264-GRP");
        assert!(matches_with(&show, &[], &parsed));
        show.title = "Example".into();
        let parsed = unseenarr_core::tv_release::parse("The.Example.S01E01.1080p.WEBDL.x264-GRP");
        assert!(matches_with(&show, &[], &parsed));
    }

    #[test]
    fn matches_show_checks_the_original_title() {
        let mut show = show_model("Other Title", 2020);
        show.original_title = Some("The Example".into());
        let parsed = unseenarr_core::tv_release::parse("Example.S01E01.1080p.WEBDL.x264-GRP");
        assert!(matches_with(&show, &[], &parsed));
    }

    #[test]
    fn matches_show_checks_an_alias() {
        let show = show_model("Other Title", 2020);
        let aliases = vec!["The Example".to_owned()];
        let parsed = unseenarr_core::tv_release::parse("Example.S01E01.1080p.WEBDL.x264-GRP");
        assert!(matches_with(&show, &aliases, &parsed));
    }

    #[test]
    fn matches_movie_rejects_punctuation_only_titles() {
        let mut movie = movie_model("released", Some("2020-01-01"), None, None);
        movie.title = "...".into();
        assert!(!matches_movie(&movie, &release::parse("...")));
    }

    #[test]
    fn an_alias_shared_by_two_shows_or_another_title_is_not_used() {
        let mut first = show_model("First Show", 2020);
        first.id = 1;
        let mut second = show_model("Second Show", 2020);
        second.id = 2;
        second.original_title = Some("The Example".into());
        let rows = vec![
            db::entities::show_aliases::Model {
                id: 1,
                show_id: 1,
                title: "The Example".into(),
                source: "metadata".into(),
            },
            db::entities::show_aliases::Model {
                id: 2,
                show_id: 1,
                title: "Shared Alias".into(),
                source: "metadata".into(),
            },
            db::entities::show_aliases::Model {
                id: 3,
                show_id: 2,
                title: "Shared Alias".into(),
                source: "metadata".into(),
            },
            db::entities::show_aliases::Model {
                id: 4,
                show_id: 1,
                title: "Unique Alias".into(),
                source: "metadata".into(),
            },
        ];
        let by_show = db::shows::matching_aliases_by_show(&[first, second.clone()], &rows);
        let first_aliases = by_show.get(&1).cloned().unwrap_or_default();
        assert!(!first_aliases.contains(&"The Example".to_owned()));
        assert!(!first_aliases.contains(&"Shared Alias".to_owned()));
        assert!(first_aliases.contains(&"Unique Alias".to_owned()));
        assert!(
            !by_show
                .get(&2)
                .is_some_and(|a| a.contains(&"Shared Alias".to_owned()))
        );
    }

    #[test]
    fn matches_show_rejects_punctuation_only_titles() {
        let show = show_model("...", 2020);
        let parsed = unseenarr_core::tv_release::parse("...");
        assert!(!matches_with(&show, &[], &parsed));
    }

    #[test]
    fn new_items_stop_at_the_last_seen_guid() {
        let items = vec![
            payload(
                "new",
                "New.Movie.2020.1080p.BluRay",
                Some("Mon, 30 Nov 2026 10:00:00 +0000"),
            ),
            payload(
                "old",
                "Old.Movie.2020.1080p.BluRay",
                Some("Mon, 30 Nov 2026 09:00:00 +0000"),
            ),
            payload(
                "older",
                "Older.Movie.2020.1080p.BluRay",
                Some("Mon, 30 Nov 2026 08:00:00 +0000"),
            ),
        ];
        let fresh = new_items(items.clone(), Some("old"), Some("2026-11-30T09:00:00.000Z"));
        assert_eq!(guids(&fresh), ["new"]);
        assert_eq!(new_items(items, None, None).len(), 3);
    }

    #[test]
    fn new_items_fall_back_to_the_timestamp_when_the_marker_rotated_out() {
        let items = vec![
            payload(
                "new",
                "New.Movie.2020.1080p.BluRay",
                Some("Mon, 30 Nov 2026 10:00:00 +0000"),
            ),
            payload(
                "old",
                "Old.Movie.2020.1080p.BluRay",
                Some("Mon, 30 Nov 2026 09:00:00 +0000"),
            ),
            payload(
                "older",
                "Older.Movie.2020.1080p.BluRay",
                Some("Mon, 30 Nov 2026 08:00:00 +0000"),
            ),
        ];
        let fresh = new_items(items, Some("gone"), Some("2026-11-30T09:00:00.000Z"));
        assert_eq!(guids(&fresh), ["new"]);
    }

    #[test]
    fn newest_uses_the_timestamp_or_the_first_undated_item() {
        let dated = vec![
            payload(
                "later",
                "Later.Movie.2020.1080p.BluRay",
                Some("Mon, 30 Nov 2026 10:00:00 +0000"),
            ),
            payload(
                "earlier",
                "Earlier.Movie.2020.1080p.BluRay",
                Some("Mon, 30 Nov 2026 09:00:00 +0000"),
            ),
        ];
        assert_eq!(newest(&dated).unwrap().guid(), "later");

        let undated = vec![
            payload("first", "First.Movie.2020.1080p.BluRay", None),
            payload("second", "Second.Movie.2020.1080p.BluRay", None),
        ];
        assert_eq!(newest(&undated).unwrap().guid(), "first");
    }

    #[test]
    fn a_client_failure_keeps_the_marker_while_a_release_refusal_does_not() {
        use axum::http::StatusCode;
        for code in [
            "client_credentials_rejected",
            "client_api_key_rejected",
            "client_banned",
            "client_unavailable",
            "client_api_key_missing",
            "client_api_key_unreadable",
            "client_password_unreadable",
            "client_download_id_missing",
            "release_download_failed",
            "release_file_invalid",
        ] {
            assert!(client_failure(&Problem::new(
                StatusCode::BAD_GATEWAY,
                code,
                "The download client failed",
            )));
        }
        assert!(client_failure(&Problem::conflict(
            "no_download_client",
            "No enabled download client serves this movie",
        )));
        assert!(client_failure(&Problem::internal()));
        assert!(!client_failure(&Problem::new(
            StatusCode::BAD_GATEWAY,
            "release_file_malformed",
            "The indexer did not return a valid release file",
        )));
        assert!(!client_failure(&Problem::new(
            StatusCode::BAD_GATEWAY,
            "release_rejected",
            "The download client refused the release",
        )));
        assert!(!client_failure(&Problem::new(
            StatusCode::BAD_GATEWAY,
            "release_torrent_missing",
            "The client accepted the release but did not list it",
        )));
        assert!(!client_failure(&Problem::validation(
            "id",
            "the release is on the blocklist",
        )));
        assert!(!client_failure(&Problem::conflict(
            "download_exists",
            "The movie profile already has an active download",
        )));
        assert!(!client_failure(&Problem::not_found()));
    }

    #[test]
    fn a_rejected_credential_disables_the_client_for_the_rest_of_the_run() {
        use axum::http::StatusCode;
        for code in [
            "client_credentials_rejected",
            "client_api_key_rejected",
            "client_banned",
        ] {
            assert!(disables_client(&Problem::new(
                StatusCode::BAD_GATEWAY,
                code,
                "The download client refused the login",
            )));
        }
        for code in [
            "release_rejected",
            "release_torrent_missing",
            "client_unavailable",
        ] {
            assert!(!disables_client(&Problem::new(
                StatusCode::BAD_GATEWAY,
                code,
                "The download client failed for this release",
            )));
        }
        assert!(!disables_client(&Problem::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "Internal server error",
        )));
        assert!(!disables_client(&Problem::validation(
            "id",
            "the quality profile rejected this release",
        )));
    }
}
