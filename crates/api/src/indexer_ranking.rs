//! Automatic search indexer ranking and grouping (issue #740,
//! docs/07-release-scoring.md, "Automatic indexer ranking").
//!
//! Automatic searches rank indexers by past results for the media kind and
//! quality, query them in groups, and stop once a release meets the profile
//! cutoff. A new indexer is always tried in its first searches, and an indexer
//! with no recent results gets a test search from time to time. Manual
//! searches never use this ranking.

use std::collections::HashMap;

use chrono::{DateTime, Duration, Utc};
use db::indexer_ranking::{MediaKind, Stats};
use unseenarr_core::profile::Profile;
use unseenarr_core::quality::Quality;
use unseenarr_core::scoring;

use crate::AppState;
use crate::error::Problem;

/// Setting key for the ranking option (docs/10-configuration.md).
pub const RANKING_KEY: &str = "search.rank_automatic_indexers";
/// Ranking is on unless the operator turns it off.
pub const DEFAULT_RANKING: bool = true;
/// A new indexer gets this many automatic searches before ranking can pass
/// it over, so it builds a record.
const TRIAL_SEARCHES: i64 = 3;
/// An indexer with no result for this many days gets a test search.
const NO_RECENT_RESULT_DAYS: i64 = 7;
/// Smallest gap between two test searches of an indexer with no recent
/// results.
const TEST_INTERVAL_HOURS: i64 = 24;
/// Most indexers queried together in one ranked group.
const MAX_GROUP_SIZE: usize = 4;

/// Parses the stored boolean setting. Values other than `false`, `0`, `no`
/// and `off` turn the option on, like other default-on switches.
pub(crate) fn parse_ranking(raw: &str) -> bool {
    !matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "false" | "0" | "no" | "off"
    )
}

/// The effective ranking setting: environment override, then stored value,
/// then the default. A database error is an internal error for settings
/// readers.
pub(crate) async fn setting(state: &AppState) -> Result<bool, Problem> {
    if let Some(raw) = state.settings_overrides.get(RANKING_KEY) {
        return Ok(parse_ranking(raw.expose()));
    }
    db::settings::get_bool(&state.db, RANKING_KEY)
        .await
        .map(|stored| stored.unwrap_or(DEFAULT_RANKING))
        .map_err(|error| {
            tracing::error!(%error, "search.rank_automatic_indexers setting");
            Problem::internal()
        })
}

/// The effective ranking setting for a search. A read failure logs and
/// keeps the old all-indexer behavior.
pub(crate) async fn enabled(state: &AppState) -> bool {
    match setting(state).await {
        Ok(enabled) => enabled,
        Err(_) => {
            tracing::warn!("indexer ranking setting could not be read; using all indexers");
            false
        }
    }
}

/// Logs why an automatic search did not query an indexer.
pub(crate) fn log_skip(indexer: &db::entities::indexers::Model, reason: &str) {
    tracing::info!(
        indexer_id = indexer.id,
        indexer = %indexer.name,
        reason,
        "automatic search skipped indexer"
    );
}

/// The fields ranking needs from one indexer.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Entry<'a> {
    pub id: i32,
    pub priority: i32,
    pub name: &'a str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Due {
    Trial,
    Test,
}

#[derive(Debug, Clone)]
struct Scored {
    index: usize,
    due: Option<Due>,
    grade: u8,
    score: i64,
    priority: i32,
    name: String,
}

fn parse_timestamp(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|value| value.with_timezone(&Utc))
}

fn quality_weight(profile: &Profile, quality_id: i32, cutoff_rank: Option<usize>) -> i64 {
    if quality_id <= 0 {
        return 0;
    }
    let Some(quality) = Quality::from_id(quality_id) else {
        return 1;
    };
    match scoring::quality_rank_in(profile, quality) {
        Some(rank) if cutoff_rank.is_some_and(|cutoff| rank >= cutoff) => 4,
        Some(_) => 2,
        None => 1,
    }
}

fn score_indexer(
    entry: Entry<'_>,
    index: usize,
    rows: &[Stats],
    profile: &Profile,
    now: DateTime<Utc>,
) -> Scored {
    let mut searches = 0i64;
    let mut result_searches = 0i64;
    let mut accepted_searches = 0i64;
    let mut cutoff_searches = 0i64;
    let mut last_searched: Option<DateTime<Utc>> = None;
    let mut last_result: Option<DateTime<Utc>> = None;
    let cutoff_rank = scoring::cutoff_rank_in(profile);
    let mut raw_score = 0i64;
    for row in rows {
        searches += row.searches;
        result_searches += row.result_searches;
        accepted_searches += row.accepted_searches;
        if let Some(time) = parse_timestamp(&row.last_searched_at) {
            last_searched = Some(last_searched.map_or(time, |current| current.max(time)));
        }
        if let Some(time) = row.last_result_at.as_deref().and_then(parse_timestamp) {
            last_result = Some(last_result.map_or(time, |current| current.max(time)));
        }
        let weight = quality_weight(profile, row.quality_id, cutoff_rank);
        if weight == 4 {
            // History stores no format score per row, so an accepted result at
            // or above the current quality cutoff counts as a cutoff hit.
            cutoff_searches += row.accepted_searches.max(row.cutoff_searches);
        }
        raw_score += row.cutoff_searches * 60 * weight
            + row.accepted_searches * 15 * weight
            + row.result_searches * 2;
    }
    let score = if searches > 0 {
        raw_score * 100 / (searches + 2)
    } else {
        0
    };
    let grade = if cutoff_searches > 0 && cutoff_searches * 4 >= searches {
        3
    } else if cutoff_searches > 0 || (accepted_searches > 0 && accepted_searches * 4 >= searches) {
        2
    } else if accepted_searches > 0 || result_searches > 0 {
        1
    } else {
        0
    };
    let trial = searches < TRIAL_SEARCHES;
    let no_recent_result = last_result
        .is_none_or(|time| now.signed_duration_since(time) > Duration::days(NO_RECENT_RESULT_DAYS));
    let test_due = !trial
        && no_recent_result
        && last_searched.is_none_or(|time| {
            now.signed_duration_since(time) >= Duration::hours(TEST_INTERVAL_HOURS)
        });
    Scored {
        index,
        due: if trial {
            Some(Due::Trial)
        } else if test_due {
            Some(Due::Test)
        } else {
            None
        },
        grade,
        score,
        priority: entry.priority,
        name: entry.name.to_owned(),
    }
}

/// Builds the ordered query groups from indexer entries and stored counters.
/// Indexers due a trial or test search form the first group together; the rest
/// are sorted by grade, score, priority and name and split into bounded groups.
pub(crate) fn plan_groups(
    indexers: &[Entry<'_>],
    stats: &HashMap<i32, Vec<Stats>>,
    profile: &Profile,
    now: DateTime<Utc>,
) -> Vec<Vec<usize>> {
    if indexers.is_empty() {
        return Vec::new();
    }
    let mut scored: Vec<Scored> = indexers
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let rows = stats.get(&entry.id).map(Vec::as_slice).unwrap_or(&[]);
            score_indexer(*entry, index, rows, profile, now)
        })
        .collect();
    let mut due: Vec<Scored> = scored
        .iter()
        .filter(|entry| entry.due.is_some())
        .cloned()
        .collect();
    due.sort_by(|a, b| {
        a.due
            .cmp(&b.due)
            .then(b.score.cmp(&a.score))
            .then(a.priority.cmp(&b.priority))
            .then_with(|| a.name.cmp(&b.name))
    });
    scored.retain(|entry| entry.due.is_none());
    scored.sort_by(|a, b| {
        b.grade
            .cmp(&a.grade)
            .then(b.score.cmp(&a.score))
            .then(a.priority.cmp(&b.priority))
            .then_with(|| a.name.cmp(&b.name))
    });
    let mut groups = Vec::new();
    if !due.is_empty() {
        groups.push(due.into_iter().map(|entry| entry.index).collect());
    }
    let mut current: Vec<usize> = Vec::new();
    let mut current_grade: Option<u8> = None;
    for entry in scored {
        if !current.is_empty()
            && (current_grade != Some(entry.grade) || current.len() >= MAX_GROUP_SIZE)
        {
            groups.push(std::mem::take(&mut current));
            current_grade = None;
        }
        if current.is_empty() {
            current_grade = Some(entry.grade);
        }
        current.push(entry.index);
    }
    if !current.is_empty() {
        groups.push(current);
    }
    groups
}

/// Queries the ranking counters and returns index positions per group. A
/// database error logs and keeps the old single group.
pub(crate) async fn plan(
    state: &AppState,
    indexers: &[db::indexers::Indexer],
    media_kind: MediaKind,
    profile: &Profile,
    now: DateTime<Utc>,
) -> Vec<Vec<usize>> {
    if indexers.is_empty() {
        return Vec::new();
    }
    let rows = match db::indexer_ranking::list_for_media(&state.db, media_kind).await {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(%error, "could not read indexer ranking; querying every indexer");
            return vec![(0..indexers.len()).collect()];
        }
    };
    let mut by_indexer: HashMap<i32, Vec<Stats>> = HashMap::new();
    for row in rows {
        by_indexer.entry(row.indexer_id).or_default().push(row);
    }
    let entries: Vec<Entry<'_>> = indexers
        .iter()
        .map(|indexer| Entry {
            id: indexer.model.id,
            priority: indexer.model.priority,
            name: indexer.model.name.as_str(),
        })
        .collect();
    plan_groups(&entries, &by_indexer, profile, now)
}

/// One indexer's outcome of an automatic search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SearchOutcome {
    pub indexer_id: i32,
    pub results: usize,
    pub accepted: usize,
    pub cutoff: bool,
    pub best_quality_id: i32,
}

/// The fields ranking reads from a movie or TV scoring decision.
pub(crate) trait RankedDecision {
    fn accepted(&self) -> bool;
    fn quality_rank(&self) -> Option<usize>;
    fn custom_format_score(&self) -> i32;
    fn quality_id(&self) -> i32;
}

impl RankedDecision for scoring::Decision<'_> {
    fn accepted(&self) -> bool {
        scoring::Decision::accepted(self)
    }

    fn quality_rank(&self) -> Option<usize> {
        scoring::Decision::quality_rank(self)
    }

    fn custom_format_score(&self) -> i32 {
        scoring::Decision::custom_format_score(self)
    }

    fn quality_id(&self) -> i32 {
        self.quality.id()
    }
}

impl RankedDecision for scoring::TvDecision<'_> {
    fn accepted(&self) -> bool {
        scoring::TvDecision::accepted(self)
    }

    fn quality_rank(&self) -> Option<usize> {
        scoring::TvDecision::quality_rank(self)
    }

    fn custom_format_score(&self) -> i32 {
        scoring::TvDecision::custom_format_score(self)
    }

    fn quality_id(&self) -> i32 {
        self.quality.id()
    }
}

/// Whether an accepted decision meets the profile cutoff.
pub(crate) fn decision_meets_cutoff<D: RankedDecision>(profile: &Profile, decision: &D) -> bool {
    decision.accepted()
        && scoring::meets_cutoff(
            profile,
            decision.quality_rank(),
            decision.custom_format_score(),
        )
}

/// Aggregates ranked decisions into one outcome per queried indexer.
pub(crate) fn search_outcomes<T, D>(
    attempted: &HashMap<i32, usize>,
    ranked: &[(T, D)],
    profile: &Profile,
    indexer_id_of: impl Fn(&T) -> i32,
) -> Vec<SearchOutcome>
where
    D: RankedDecision,
{
    let mut ids: Vec<i32> = attempted.keys().copied().collect();
    ids.sort_unstable();
    let mut outcomes = Vec::with_capacity(ids.len());
    for indexer_id in ids {
        let results = attempted[&indexer_id];
        let mut accepted = 0usize;
        let mut cutoff = false;
        let mut best: Option<(Option<usize>, i32, i32)> = None;
        for (item, decision) in ranked {
            if indexer_id_of(item) != indexer_id || !decision.accepted() {
                continue;
            }
            accepted += 1;
            let rank = decision.quality_rank();
            let score = decision.custom_format_score();
            if scoring::meets_cutoff(profile, rank, score) {
                cutoff = true;
            }
            if best.is_none_or(|(best_rank, best_score, _)| (rank, score) > (best_rank, best_score))
            {
                best = Some((rank, score, decision.quality_id()));
            }
        }
        outcomes.push(SearchOutcome {
            indexer_id,
            results,
            accepted,
            cutoff,
            best_quality_id: best.map_or(0, |(_, _, quality_id)| quality_id),
        });
    }
    outcomes
}

/// Stores the automatic search outcomes for ranking. An error is logged and
/// never fails the search.
pub(crate) async fn record_outcomes(
    state: &AppState,
    media_kind: MediaKind,
    now: DateTime<Utc>,
    outcomes: &[SearchOutcome],
) {
    let stamp = now.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
    for outcome in outcomes {
        let row = db::indexer_ranking::Outcome {
            indexer_id: outcome.indexer_id,
            media_kind,
            quality_id: outcome.best_quality_id,
            result_searches: outcome.results > 0,
            accepted_searches: outcome.accepted > 0,
            cutoff_searches: outcome.cutoff,
            searched_at: stamp.clone(),
            result_at: (outcome.results > 0).then(|| stamp.clone()),
        };
        if let Err(error) = db::indexer_ranking::record(&state.db, &row).await {
            tracing::warn!(indexer_id = outcome.indexer_id, %error, "could not store indexer ranking");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: i32, priority: i32) -> Entry<'static> {
        Entry {
            id,
            priority,
            name: match id {
                1 => "Alpha",
                2 => "Beta",
                3 => "Gamma",
                _ => "Delta",
            },
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "test helper builds one ranking row"
    )]
    fn row(
        indexer_id: i32,
        quality_id: i32,
        searches: i64,
        results: i64,
        accepted: i64,
        cutoff: i64,
        last_searched: &str,
        last_result: Option<&str>,
    ) -> Stats {
        Stats {
            indexer_id,
            quality_id,
            searches,
            result_searches: results,
            accepted_searches: accepted,
            cutoff_searches: cutoff,
            last_searched_at: last_searched.to_owned(),
            last_result_at: last_result.map(str::to_owned),
        }
    }

    #[test]
    fn parse_ranking_reads_boolean_values() {
        for value in ["true", "1", "yes", "on", "anything"] {
            assert!(parse_ranking(value), "{value}");
        }
        for value in ["false", "0", "no", "off", " FALSE "] {
            assert!(!parse_ranking(value), "{value}");
        }
    }

    #[test]
    fn a_new_indexer_leads_the_first_group() {
        let now = DateTime::parse_from_rfc3339("2026-01-10T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let profile = unseenarr_core::profile::default_tv_profile();
        let mut stats = HashMap::new();
        stats.insert(
            1,
            vec![row(
                1,
                7,
                10,
                10,
                10,
                10,
                "2026-01-09T00:00:00.000Z",
                Some("2026-01-09T00:00:00.000Z"),
            )],
        );
        let groups = plan_groups(&[entry(1, 25), entry(2, 25)], &stats, &profile, now);
        assert_eq!(groups, vec![vec![1], vec![0]]);
    }

    #[test]
    fn no_recent_results_gets_a_periodic_test_search_and_gap_on_quality() {
        let now = DateTime::parse_from_rfc3339("2026-01-10T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let profile = unseenarr_core::profile::default_tv_profile();
        let good_quality = Quality::Bluray1080p.id();
        let low_quality = Quality::Hdtv720p.id();
        let mut stats = HashMap::new();
        stats.insert(
            1,
            vec![row(
                1,
                good_quality,
                10,
                10,
                10,
                10,
                "2026-01-09T00:00:00.000Z",
                Some("2026-01-09T00:00:00.000Z"),
            )],
        );
        stats.insert(
            2,
            vec![row(
                2,
                low_quality,
                10,
                10,
                10,
                0,
                "2026-01-09T00:00:00.000Z",
                Some("2026-01-09T00:00:00.000Z"),
            )],
        );
        stats.insert(
            3,
            vec![row(3, 0, 10, 0, 0, 0, "2026-01-01T00:00:00.000Z", None)],
        );
        let groups = plan_groups(
            &[entry(1, 25), entry(2, 25), entry(3, 25)],
            &stats,
            &profile,
            now,
        );
        assert_eq!(groups, vec![vec![2], vec![0], vec![1]]);
        // Within the test interval the no-result indexer is not retried.
        let soon = DateTime::parse_from_rfc3339("2026-01-01T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let groups = plan_groups(
            &[entry(1, 25), entry(2, 25), entry(3, 25)],
            &stats,
            &profile,
            soon,
        );
        assert_eq!(groups, vec![vec![0], vec![1], vec![2]]);
    }

    #[test]
    fn equal_quality_history_groups_together_and_is_bounded() {
        let now = DateTime::parse_from_rfc3339("2026-01-10T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let profile = unseenarr_core::profile::default_tv_profile();
        let quality = Quality::Bluray1080p.id();
        let mut stats = HashMap::new();
        let entries = [
            entry(1, 25),
            entry(2, 25),
            entry(3, 25),
            entry(4, 25),
            entry(5, 25),
        ];
        for indexer in &entries {
            stats.insert(
                indexer.id,
                vec![row(
                    indexer.id,
                    quality,
                    10,
                    10,
                    10,
                    10,
                    "2026-01-09T00:00:00.000Z",
                    Some("2026-01-09T00:00:00.000Z"),
                )],
            );
        }
        let groups = plan_groups(&entries, &stats, &profile, now);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].len(), MAX_GROUP_SIZE);
        assert_eq!(groups[1].len(), 1);
    }

    #[test]
    fn cutoff_grade_follows_the_current_profile_quality_cutoff() {
        let now = DateTime::parse_from_rfc3339("2026-01-10T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let profile = unseenarr_core::profile::default_tv_profile();
        let mut stats = HashMap::new();
        // Old profile cutoff was 720p: all searches were cutoff hits, but the
        // current profile cutoff is 1080p.
        stats.insert(
            1,
            vec![row(
                1,
                Quality::Hdtv720p.id(),
                10,
                10,
                10,
                10,
                "2026-01-09T00:00:00.000Z",
                Some("2026-01-09T00:00:00.000Z"),
            )],
        );
        // Old profile cutoff was 4K: no cutoff hits, but every result met the
        // current 1080p cutoff.
        stats.insert(
            2,
            vec![row(
                2,
                Quality::Bluray1080p.id(),
                10,
                10,
                10,
                0,
                "2026-01-09T00:00:00.000Z",
                Some("2026-01-09T00:00:00.000Z"),
            )],
        );
        let groups = plan_groups(&[entry(1, 25), entry(2, 25)], &stats, &profile, now);
        assert_eq!(groups, vec![vec![1], vec![0]]);
    }
}
