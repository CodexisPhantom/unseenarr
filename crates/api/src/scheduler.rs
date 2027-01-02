//! Periodic background work (issue #67, docs/04-database.md and
//! docs/05-api.md).
//!
//! Each task has its own loop. A per-task mutex keeps the periodic run and a
//! run-now request from overlapping; a run is spawned so a panic is caught as
//! a [`tokio::task::JoinError`] and recorded as a failure instead of ending
//! the loop.
//!
//! A task definition and the settings table are the only source of a sleep
//! interval. The loop resolves the interval after each run, sleeps for it,
//! and writes that value to `scheduled_tasks.interval_seconds` (issue #343).
//! The column is a report for the tasks API. Nothing reads it to decide when
//! a task runs. A download poll handler may return the next sleep instead (5
//! seconds while downloads are active, 60 seconds when idle).
//!
//! Registration recovers rows a killed process left at `running`: startup
//! marks those runs `failed` before any new run starts.
//!
//! Shutdown (issue #374): one token from `AppState` is shared by every loop
//! and run-now execution. Cancelling it wakes a sleeping loop, interrupts a
//! run in flight and records that run as `failed` (`Interrupted by
//! shutdown.`) instead of leaving its row at `running`. Both kinds of spawn
//! are tracked in a `JoinSet`, and [`Scheduler::shutdown`] cancels the token
//! and awaits the set (with a grace period) before the process exits.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use better_auth::seaorm::sea_orm::DbErr;
use tokio::sync::{Mutex, OwnedMutexGuard, watch};
use tokio::task::JoinSet;

use crate::AppState;
use crate::downloads::Poller;
use crate::notifications::DELIVERY_INTERVAL_SECONDS;
use crate::shutdown::ShutdownToken;

/// Setting for the metadata refresh interval (`docs/10-configuration.md`).
pub const METADATA_REFRESH_KEY: &str = "tasks.metadata_refresh_interval_hours";
/// Default metadata refresh interval, in hours.
pub const DEFAULT_METADATA_REFRESH_HOURS: u64 = 24;
/// The RSS sync interval setting lives in `rss` (`tasks.rss_sync_interval_minutes`,
/// issue #68). The missing search interval setting lives in `missing_search`
/// (`tasks.missing_search_interval_hours`, issue #69). Each setting has one
/// definition so the key and the default cannot drift apart (issue #343).
/// Setting for the subtitle search interval (`docs/10-configuration.md`).
pub const SUBTITLE_SEARCH_KEY: &str = "tasks.subtitle_search_interval_hours";
/// Default subtitle search interval, in hours.
pub const DEFAULT_SUBTITLE_SEARCH_HOURS: u64 = 24;
/// Setting for the recycle bin cleanup interval (`docs/10-configuration.md`).
pub const RECYCLE_BIN_INTERVAL_KEY: &str = "tasks.recycle_bin_cleanup_interval_hours";
/// Default recycle bin cleanup interval, in hours.
pub const DEFAULT_RECYCLE_BIN_HOURS: u64 = 24;

const DOWNLOAD_ACTIVE_SECONDS: u64 = 5;
const DOWNLOAD_IDLE_SECONDS: u64 = 60;
/// How long [`Scheduler::shutdown`] waits for loops and runs to finish
/// recording their result after the token is cancelled, before aborting
/// what is left. Cancellation interrupts a run immediately, so this is a
/// bound on the final database writes, not on the work itself. The abort
/// cleanup and the final sweep of `running` rows in
/// [`Scheduler::shutdown_with_grace`] are bounded separately, by the same
/// grace (the sweep by at least a second), so shutdown always returns.
pub const SHUTDOWN_GRACE: Duration = Duration::from_secs(10);
/// The `last_error` of a run interrupted by shutdown.
const INTERRUPTED_BY_SHUTDOWN: &str = "Interrupted by shutdown.";
/// Retention prunes run once a day. The window they prune by is a setting
/// (`logs.retention_days`, `audit_log.retention_days`,
/// `history.retention_days`, `indexer_history.retention_days`,
/// `ai.chat_retention_days`, `events.retention_days`,
/// `ai.rule_run_retention_days`); the interval itself is fixed so a prune
/// setting never needs its own interval setting.
const RETENTION_PRUNE_SECONDS: u64 = 86_400;

/// What one run returns: `Ok(Some(seconds))` overrides the next interval,
/// `Ok(None)` keeps the configured one, `Err` records the failure.
pub type TaskFuture = Pin<Box<dyn Future<Output = Result<Option<u64>, String>> + Send + 'static>>;
/// A run of a task, built fresh each time.
pub type TaskHandler = Arc<dyn Fn() -> TaskFuture + Send + Sync>;

/// Where a task's interval comes from.
#[derive(Clone, Copy)]
pub enum Interval {
    /// A constant number of seconds.
    Fixed(u64),
    /// A whole-number setting, multiplied by `unit_seconds`.
    Setting {
        key: &'static str,
        unit_seconds: u64,
        default_seconds: u64,
        /// Optional cap on the resolved interval.
        max_seconds: Option<u64>,
    },
}

impl Interval {
    /// Reads the setting now, so a change applies from the next cycle.
    async fn resolve(self, state: &AppState) -> u64 {
        match self {
            Self::Fixed(seconds) => seconds.max(1),
            Self::Setting {
                key,
                unit_seconds,
                default_seconds,
                max_seconds,
            } => {
                let value = if let Some(raw) = state.settings_overrides.get(key) {
                    raw.expose().trim().parse::<i64>().ok()
                } else {
                    db::settings::get_i64(&state.db, key).await.ok().flatten()
                };
                let units = value.unwrap_or(default_seconds as i64).max(1) as u64;
                let seconds = units.saturating_mul(unit_seconds).max(1);
                max_seconds.map_or(seconds, |maximum| seconds.min(maximum.max(1)))
            }
        }
    }
}

/// One registered task.
#[derive(Clone)]
pub struct Task {
    name: String,
    interval: Interval,
    handler: TaskHandler,
    lock: Arc<Mutex<()>>,
    next_interval: Arc<AtomicU64>,
    /// A run is skipped while `automation.paused` is on.
    pausable: bool,
}

impl Task {
    #[must_use]
    pub fn new(name: impl Into<String>, interval: Interval, handler: TaskHandler) -> Self {
        Self {
            name: name.into(),
            interval,
            handler,
            lock: Arc::new(Mutex::new(())),
            next_interval: Arc::new(AtomicU64::new(0)),
            pausable: false,
        }
    }

    /// Skips this task's runs while `automation.paused` is on.
    #[must_use]
    pub fn pausable(mut self) -> Self {
        self.pausable = true;
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriggerError {
    Unknown,
    Running,
    Storage,
    /// Shutdown has begun, so no new run is started.
    ShuttingDown,
}

pub struct Scheduler {
    state: AppState,
    tasks: Vec<Task>,
    /// The shared shutdown token, cloned from the `AppState` this scheduler
    /// was built with, so it is the same token the SSE streams observe.
    shutdown: ShutdownToken,
    /// Every loop and run-now execution spawned so far, so shutdown can
    /// await them instead of dropping them with the runtime (issue #374).
    handles: std::sync::Mutex<JoinSet<()>>,
    /// Serializes concurrent `shutdown` calls: a second caller waits for
    /// the first caller's drain instead of finding an empty set (the
    /// first caller took it) and returning while work is still running.
    drain_lock: Mutex<()>,
    /// Bumped when a setting that controls a task interval changes, so a
    /// sleeping loop resolves its interval again instead of waiting out the
    /// old one.
    reschedule: watch::Sender<u64>,
}

impl Scheduler {
    /// Registers the built-in work: download polling, metadata refresh, RSS
    /// sync, subtitle search, backups, notification delivery, disk scan and
    /// request expiry and the daily retention prunes for log files, audit
    /// log, history, indexer history, AI chat, event and AI rule run rows.
    pub async fn new(state: AppState) -> Result<Arc<Self>, DbErr> {
        let recovered_runs = db::ai_rules::recover_stale_runs(&state.db, &db::now()).await?;
        if recovered_runs > 0 {
            tracing::warn!(
                recovered = recovered_runs,
                "marked AI rule runs interrupted by a restart as failed"
            );
        }
        let poller = Arc::new(Mutex::new(Poller::new()));
        let download_state = state.clone();
        let download: TaskHandler = Arc::new(move || {
            let state = download_state.clone();
            let poller = poller.clone();
            Box::pin(async move {
                let mut poller = poller.lock().await;
                let polled = poller.poll(&state, chrono::Utc::now().timestamp(), 2).await;
                // Import finished downloads even when this poll failed.
                crate::importer::run_pending(&state).await;
                let summary = polled.map_err(|error| error.to_string())?;
                Ok(Some(if summary.active {
                    DOWNLOAD_ACTIVE_SECONDS
                } else {
                    DOWNLOAD_IDLE_SECONDS
                }))
            })
        });

        let metadata_state = state.clone();
        let metadata: TaskHandler = Arc::new(move || {
            let state = metadata_state.clone();
            Box::pin(async move {
                let movies = db::movies::list(&state.db)
                    .await
                    .map_err(|error| error.to_string())?;
                let monitored: Vec<_> = db::collections::list(&state.db)
                    .await
                    .map_err(|error| error.to_string())?
                    .into_iter()
                    .filter(|row| row.monitored)
                    .collect();
                let shows = db::shows::list_continuing(&state.db)
                    .await
                    .map_err(|error| error.to_string())?;
                if movies.is_empty() && monitored.is_empty() && shows.is_empty() {
                    return Ok(None);
                }
                let mut failed = 0usize;
                let mut first_error = None;
                let mut collections: Result<(), String> = Ok(());
                if !movies.is_empty() || !monitored.is_empty() {
                    let provider = crate::tmdb::client(&state)
                        .await
                        .map_err(|problem| problem.title)?;
                    for movie in movies {
                        if let Err(error) =
                            db::movies::refresh(&state.db, provider.as_ref(), movie.model.id).await
                        {
                            failed += 1;
                            if first_error.is_none() {
                                first_error = Some(format!("{error:?}"));
                            }
                        }
                    }
                    collections = crate::collections::refresh_monitored(
                        &state,
                        provider.as_ref(),
                        &monitored,
                    )
                    .await;
                }
                if !shows.is_empty() {
                    // A refresh asks the show's numbering provider only, so
                    // each provider is built once, on first use, and a
                    // provider with no key fails only its own shows.
                    let mut numbering_providers: std::collections::HashMap<
                        String,
                        Result<Arc<dyn unseenarr_core::metadata::TvMetadataProvider>, String>,
                    > = std::collections::HashMap::new();
                    for show in &shows {
                        if !numbering_providers.contains_key(&show.metadata_provider) {
                            let built =
                                crate::tmdb::tv_numbering_client(&state, &show.metadata_provider)
                                    .await
                                    .map_err(|problem| problem.title);
                            numbering_providers.insert(show.metadata_provider.clone(), built);
                        }
                        let provider = match &numbering_providers[&show.metadata_provider] {
                            Ok(provider) => provider,
                            Err(title) => {
                                failed += 1;
                                if first_error.is_none() {
                                    first_error = Some(title.clone());
                                }
                                continue;
                            }
                        };
                        if let Err(error) =
                            db::shows::refresh(&state.db, &**provider, show.id).await
                        {
                            failed += 1;
                            if first_error.is_none() {
                                first_error = Some(format!("{error:?}"));
                            }
                        }
                    }
                }
                match (first_error, collections) {
                    (Some(error), Ok(())) => {
                        Err(format!("{failed} item(s) failed to refresh: {error}"))
                    }
                    (None, Err(error)) => Err(error),
                    (Some(error), Err(collections)) => Err(format!(
                        "{failed} item(s) failed to refresh: {error}; {collections}"
                    )),
                    (None, Ok(())) => Ok(None),
                }
            })
        });

        let rss_state = state.clone();
        let rss: TaskHandler = Arc::new(move || {
            let state = rss_state.clone();
            Box::pin(async move { crate::rss::run(&state).await.map(|()| None) })
        });

        let subtitles_state = state.clone();
        let subtitles: TaskHandler = Arc::new(move || {
            let state = subtitles_state.clone();
            Box::pin(async move {
                crate::subtitles::fetch_wanted(&state).await?;
                Ok(None)
            })
        });

        let backup_state = state.clone();
        let backup: TaskHandler = Arc::new(move || {
            let state = backup_state.clone();
            Box::pin(async move { crate::backups::run_scheduled(&state).await })
        });

        let deliver_state = state.clone();
        let deliver: TaskHandler = Arc::new(move || {
            let state = deliver_state.clone();
            Box::pin(async move {
                crate::notifications::deliver_pending(&state).await;
                Ok(None)
            })
        });

        let trash_state = state.clone();
        let trash: TaskHandler = Arc::new(move || {
            let state = trash_state.clone();
            Box::pin(async move {
                let result = crate::trash_guides::run_sync(&state)
                    .await
                    .map_err(|problem| problem.title)?;
                if !result.applied.is_empty() {
                    tracing::info!(
                        applied = result.applied.len(),
                        commit = %result.commit,
                        "trash guides applied"
                    );
                }
                Ok(None)
            })
        });

        let recycle_state = state.clone();
        let recycle: TaskHandler = Arc::new(move || {
            let state = recycle_state.clone();
            Box::pin(async move {
                crate::recycle_bin::cleanup(&state).await?;
                Ok(None)
            })
        });

        let disk_state = state.clone();
        let disk_scan: TaskHandler = Arc::new(move || {
            let state = disk_state.clone();
            Box::pin(async move {
                let summary = crate::library::run(&state, None).await?;
                if summary.changed() {
                    tracing::info!(
                        scanned = summary.movies_scanned,
                        skipped = summary.movies_skipped,
                        removed = summary.files_removed,
                        updated = summary.files_updated,
                        added = summary.files_added,
                        matched = summary.files_matched,
                        "disk scan"
                    );
                }
                Ok(None)
            })
        });

        let expire_state = state.clone();
        let expire: TaskHandler = Arc::new(move || {
            let state = expire_state.clone();
            Box::pin(async move { crate::requests::expire_requests(&state).await })
        });

        let logs_state = state.clone();
        let logs_prune: TaskHandler = Arc::new(move || {
            let state = logs_state.clone();
            Box::pin(async move {
                crate::logs::prune_expired(&state).await?;
                Ok(None)
            })
        });

        let audit_prune_state = state.clone();
        let audit_prune: TaskHandler = Arc::new(move || {
            let state = audit_prune_state.clone();
            Box::pin(async move {
                crate::retention::prune_audit(&state).await?;
                Ok(None)
            })
        });

        let history_prune_state = state.clone();
        let history_prune: TaskHandler = Arc::new(move || {
            let state = history_prune_state.clone();
            Box::pin(async move {
                crate::retention::prune_history(&state).await?;
                Ok(None)
            })
        });

        let indexer_history_prune_state = state.clone();
        let indexer_history_prune: TaskHandler = Arc::new(move || {
            let state = indexer_history_prune_state.clone();
            Box::pin(async move {
                crate::retention::prune_indexer_history(&state).await?;
                Ok(None)
            })
        });

        let chat_prune_state = state.clone();
        let chat_prune: TaskHandler = Arc::new(move || {
            let state = chat_prune_state.clone();
            Box::pin(async move {
                crate::retention::prune_chats(&state).await?;
                Ok(None)
            })
        });

        let events_prune_state = state.clone();
        let events_prune: TaskHandler = Arc::new(move || {
            let state = events_prune_state.clone();
            Box::pin(async move {
                crate::retention::prune_events(&state).await?;
                Ok(None)
            })
        });

        let rule_run_prune_state = state.clone();
        let rule_run_prune: TaskHandler = Arc::new(move || {
            let state = rule_run_prune_state.clone();
            Box::pin(async move {
                crate::retention::prune_rule_runs(&state).await?;
                Ok(None)
            })
        });

        let missing_state = state.clone();
        let missing: TaskHandler = Arc::new(move || {
            let state = missing_state.clone();
            Box::pin(async move {
                let summary = crate::missing_search::run(&state).await?;
                if summary.searched > 0 {
                    tracing::info!(
                        searched = summary.searched,
                        grabbed = summary.grabbed,
                        "missing search"
                    );
                }
                Ok(None)
            })
        });

        let rules_state = state.clone();
        let rules: TaskHandler = Arc::new(move || {
            let state = rules_state.clone();
            Box::pin(async move { crate::ai_rules::run(&state).await.map(|()| None) })
        });

        let definitions_state = state.clone();
        let definitions_update: TaskHandler = Arc::new(move || {
            let state = definitions_state.clone();
            Box::pin(async move {
                crate::definitions::run_scheduled(&state)
                    .await
                    .map(|()| None)
            })
        });

        let indexer_sync_state = state.clone();
        let indexer_sync_task: TaskHandler = Arc::new(move || {
            let state = indexer_sync_state.clone();
            Box::pin(async move {
                crate::indexer_sync::run_scheduled(&state)
                    .await
                    .map(|()| None)
            })
        });

        let cross_seed_state = state.clone();
        let cross_seed: TaskHandler = Arc::new(move || {
            let state = cross_seed_state.clone();
            Box::pin(async move { crate::cross_seed::run(&state).await.map(|()| None) })
        });

        Self::with_tasks(
            state,
            vec![
                Task::new(
                    "downloads.poll",
                    Interval::Fixed(DOWNLOAD_IDLE_SECONDS),
                    download,
                ),
                Task::new(
                    "metadata.refresh",
                    Interval::Setting {
                        key: METADATA_REFRESH_KEY,
                        unit_seconds: 3600,
                        default_seconds: DEFAULT_METADATA_REFRESH_HOURS,
                        max_seconds: None,
                    },
                    metadata,
                ),
                Task::new(
                    "rss.sync",
                    Interval::Setting {
                        key: crate::rss::RSS_SYNC_KEY,
                        unit_seconds: 60,
                        default_seconds: crate::rss::DEFAULT_RSS_SYNC_MINUTES,
                        max_seconds: None,
                    },
                    rss,
                )
                .pausable(),
                Task::new(
                    "subtitles.search",
                    Interval::Setting {
                        key: SUBTITLE_SEARCH_KEY,
                        unit_seconds: 3600,
                        default_seconds: DEFAULT_SUBTITLE_SEARCH_HOURS,
                        max_seconds: None,
                    },
                    subtitles,
                ),
                Task::new(
                    "backups.create",
                    Interval::Setting {
                        key: crate::backups::INTERVAL_KEY,
                        unit_seconds: 3600,
                        default_seconds: 24,
                        max_seconds: None,
                    },
                    backup,
                ),
                Task::new(
                    "notifications.deliver",
                    Interval::Setting {
                        key: crate::notifications::DELIVERY_INTERVAL_KEY,
                        unit_seconds: 1,
                        default_seconds: DELIVERY_INTERVAL_SECONDS,
                        max_seconds: Some(
                            crate::notifications::MAX_DELIVERY_INTERVAL_SECONDS as u64,
                        ),
                    },
                    deliver,
                ),
                Task::new(
                    crate::ai_rules::TASK_NAME,
                    Interval::Fixed(crate::ai_rules::INTERVAL_SECONDS),
                    rules,
                ),
                Task::new(
                    crate::trash_guides::SYNC_TASK,
                    Interval::Setting {
                        key: crate::trash_guides::SYNC_INTERVAL_KEY,
                        unit_seconds: 3600,
                        default_seconds: 24,
                        max_seconds: None,
                    },
                    trash,
                ),
                Task::new(
                    crate::definitions::SYNC_TASK,
                    Interval::Setting {
                        key: crate::definitions::SYNC_INTERVAL_KEY,
                        unit_seconds: 3600,
                        default_seconds: crate::definitions::DEFAULT_SYNC_INTERVAL_HOURS as u64,
                        max_seconds: None,
                    },
                    definitions_update,
                ),
                Task::new(
                    crate::indexer_sync::TASK_NAME,
                    Interval::Fixed(crate::indexer_sync::INTERVAL_SECONDS),
                    indexer_sync_task,
                ),
                Task::new(
                    crate::cross_seed::TASK_NAME,
                    Interval::Setting {
                        key: crate::cross_seed_settings::SCAN_INTERVAL_KEY,
                        unit_seconds: 3600,
                        default_seconds: crate::cross_seed_settings::DEFAULT_SCAN_INTERVAL_HOURS
                            as u64,
                        max_seconds: None,
                    },
                    cross_seed,
                ),
                Task::new(
                    crate::recycle_bin::CLEANUP_TASK,
                    Interval::Setting {
                        key: RECYCLE_BIN_INTERVAL_KEY,
                        unit_seconds: 3600,
                        default_seconds: DEFAULT_RECYCLE_BIN_HOURS,
                        max_seconds: None,
                    },
                    recycle,
                ),
                // The name predates episode search and stays for the tasks
                // API. The run covers wanted episodes as well as movies
                // (issues #91 and #343).
                Task::new(
                    "movies.missing_search",
                    Interval::Setting {
                        key: crate::missing_search::MISSING_SEARCH_KEY,
                        unit_seconds: 3600,
                        default_seconds: crate::missing_search::DEFAULT_MISSING_SEARCH_HOURS,
                        max_seconds: None,
                    },
                    missing,
                )
                .pausable(),
                Task::new(
                    crate::library::DISK_SCAN_TASK,
                    Interval::Setting {
                        key: crate::library::DISK_SCAN_INTERVAL_KEY,
                        unit_seconds: 3600,
                        default_seconds: crate::library::DEFAULT_DISK_SCAN_HOURS,
                        max_seconds: None,
                    },
                    disk_scan,
                ),
                Task::new(
                    crate::requests::EXPIRE_TASK,
                    Interval::Setting {
                        key: crate::requests::EXPIRE_INTERVAL_KEY,
                        unit_seconds: 3600,
                        default_seconds: crate::requests::DEFAULT_EXPIRE_HOURS,
                        max_seconds: None,
                    },
                    expire,
                ),
                Task::new(
                    crate::logs::PRUNE_TASK,
                    Interval::Fixed(RETENTION_PRUNE_SECONDS),
                    logs_prune,
                ),
                Task::new(
                    crate::retention::AUDIT_PRUNE_TASK,
                    Interval::Fixed(RETENTION_PRUNE_SECONDS),
                    audit_prune,
                ),
                Task::new(
                    crate::retention::HISTORY_PRUNE_TASK,
                    Interval::Fixed(RETENTION_PRUNE_SECONDS),
                    history_prune,
                ),
                Task::new(
                    crate::retention::INDEXER_HISTORY_PRUNE_TASK,
                    Interval::Fixed(RETENTION_PRUNE_SECONDS),
                    indexer_history_prune,
                ),
                Task::new(
                    crate::retention::CHAT_PRUNE_TASK,
                    Interval::Fixed(RETENTION_PRUNE_SECONDS),
                    chat_prune,
                ),
                Task::new(
                    crate::retention::RULE_RUN_PRUNE_TASK,
                    Interval::Fixed(RETENTION_PRUNE_SECONDS),
                    rule_run_prune,
                ),
                Task::new(
                    crate::retention::EVENTS_PRUNE_TASK,
                    Interval::Fixed(RETENTION_PRUNE_SECONDS),
                    events_prune,
                ),
            ],
        )
        .await
    }

    /// Registers an arbitrary task set. Tests use it to inject a task.
    /// Registration is startup, so it first marks runs a previous process
    /// left at `running` as failed. The loop then runs each task at once and
    /// overwrites that status with the new result.
    pub async fn with_tasks(state: AppState, tasks: Vec<Task>) -> Result<Arc<Self>, DbErr> {
        let recovered = db::tasks::recover_stale_running(&state.db).await?;
        if recovered > 0 {
            tracing::warn!(
                recovered,
                "marked scheduled task runs interrupted by a restart as failed"
            );
        }
        for task in &tasks {
            let interval = task.interval.resolve(&state).await;
            db::tasks::upsert(&state.db, &task.name, interval).await?;
        }
        let shutdown = state.shutdown.clone();
        Ok(Arc::new(Self {
            state,
            tasks,
            shutdown,
            handles: std::sync::Mutex::new(JoinSet::new()),
            drain_lock: Mutex::new(()),
            reschedule: watch::channel(0).0,
        }))
    }

    /// The registered task names, in registration order.
    #[must_use]
    pub fn names(&self) -> Vec<&str> {
        self.tasks.iter().map(|task| task.name.as_str()).collect()
    }

    /// Starts one loop per task. Each loop runs once immediately, then sleeps.
    /// The loops are tracked so [`Self::shutdown`] can await them.
    pub fn spawn(self: &Arc<Self>) {
        let mut handles = self.lock_handles();
        for task in &self.tasks {
            handles.spawn(task_loop(self.clone(), task.clone()));
        }
        handles.spawn(crate::cross_seed::worker(self.state.clone()));
    }

    /// The token whose cancellation begins shutdown for this scheduler.
    #[must_use]
    pub fn shutdown_token(&self) -> ShutdownToken {
        self.shutdown.clone()
    }

    /// Wakes setting-driven task loops so a changed interval applies now.
    pub fn reschedule(&self) {
        self.reschedule
            .send_modify(|version| *version = version.wrapping_add(1));
    }

    /// Begins shutdown and waits for the loops and any run-now execution to
    /// finish, up to [`SHUTDOWN_GRACE`].
    pub async fn shutdown(&self) {
        self.shutdown_with_grace(SHUTDOWN_GRACE).await;
    }

    /// Cancels the shared token, which wakes sleeping loops, ends SSE
    /// streams and interrupts a run in flight (recorded as `failed`), then
    /// awaits every tracked task. A task still alive after `grace` is
    /// aborted (the wait for it to unwind is bounded by `grace` again).
    /// Either way, any row still at `running` afterwards is marked
    /// `failed`: an aborted run may have been dropped before it could
    /// record its result, and a run that panicked or could not store its
    /// result leaves the same row behind on the clean path. The sweep
    /// itself is bounded (by `grace`, at least a second); if it times out
    /// the row stays `running` until the sweep startup runs. Concurrent
    /// calls are serialized, and a later call finds no tracked tasks.
    pub async fn shutdown_with_grace(&self, grace: Duration) {
        let _drain = self.drain_lock.lock().await;
        self.shutdown.cancel();
        let mut handles = std::mem::take(&mut *self.lock_handles());
        let drained = tokio::time::timeout(grace, async {
            while let Some(result) = handles.join_next().await {
                if let Err(error) = result
                    && !error.is_cancelled()
                {
                    tracing::warn!(%error, "scheduler task panicked during shutdown");
                }
            }
        })
        .await;
        if drained.is_err() {
            tracing::warn!(
                grace_secs = grace.as_secs_f64(),
                "scheduler tasks did not finish within the shutdown grace, aborting them"
            );
            handles.abort_all();
            // A task blocked in synchronous work cannot observe the abort
            // until it yields, so this wait is bounded too. Dropping
            // `handles` afterwards aborts whatever is left (a JoinSet
            // aborts its remaining tasks on drop).
            let unwound = tokio::time::timeout(grace, async {
                while handles.join_next().await.is_some() {}
            })
            .await;
            if unwound.is_err() {
                tracing::warn!(
                    grace_secs = grace.as_secs_f64(),
                    "scheduler tasks are still alive after abort; leaving them to the runtime"
                );
            }
        }
        // Runs on the clean path too: a tracked task that finished without
        // recording its result (a panic outside the handler it spawned,
        // or a failed `mark_finished` write) leaves its row at `running`.
        // No tracked run can still be recording here, and no new run can
        // start (the token is cancelled), so the sweep cannot fail a run
        // that is legitimately in flight.
        let sweep_bound = grace.max(Duration::from_secs(1));
        match tokio::time::timeout(
            sweep_bound,
            db::tasks::recover_stale_running_with_message(&self.state.db, INTERRUPTED_BY_SHUTDOWN),
        )
        .await
        {
            Ok(Ok(0)) => {}
            Ok(Ok(recovered)) => {
                tracing::warn!(
                    recovered,
                    "marked scheduled task runs interrupted by shutdown as failed"
                );
            }
            Ok(Err(error)) => {
                tracing::warn!(%error, "mark interrupted scheduled task runs failed");
            }
            Err(_) => {
                tracing::warn!(
                    grace_secs = sweep_bound.as_secs_f64(),
                    "timed out marking interrupted scheduled task runs failed"
                );
            }
        }
        match tokio::time::timeout(
            sweep_bound,
            db::ai_rules::cancel_running_runs(&self.state.db, &db::now()),
        )
        .await
        {
            Ok(Ok(0)) => {}
            Ok(Ok(cancelled)) => {
                tracing::warn!(
                    cancelled,
                    "marked in-flight AI rule runs interrupted by shutdown as cancelled"
                );
            }
            Ok(Err(error)) => {
                tracing::warn!(%error, "cancel interrupted AI rule runs failed");
            }
            Err(_) => {
                tracing::warn!(
                    grace_secs = sweep_bound.as_secs_f64(),
                    "timed out cancelling interrupted AI rule runs"
                );
            }
        }
    }

    /// Drops the handles of tracked tasks that already finished.
    /// `trigger` calls this after spawning: without it, every completed
    /// run-now execution stays in the set until shutdown, so the set
    /// grows without bound over the life of the process.
    fn reap_completed(handles: &mut JoinSet<()>) {
        while let Some(result) = handles.try_join_next() {
            if let Err(error) = result
                && !error.is_cancelled()
            {
                tracing::warn!(%error, "scheduler task panicked");
            }
        }
    }

    fn lock_handles(&self) -> std::sync::MutexGuard<'_, JoinSet<()>> {
        // The guard is only held for the synchronous spawn/take, never
        // across an await, so it cannot be poisoned by a panicking task.
        self.handles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Starts one run now without waiting for it. The task is marked running
    /// before this returns, so a status read straight after cannot show the
    /// previous result.
    pub async fn trigger(&self, name: &str) -> Result<(), TriggerError> {
        // Unknown first: a name that was never a task is a 404 even while
        // shutting down. The check under the handles lock below stays the
        // authority on shutdown.
        let Some(task) = self.tasks.iter().find(|task| task.name == name) else {
            return Err(TriggerError::Unknown);
        };
        if self.shutdown.is_cancelled() {
            return Err(TriggerError::ShuttingDown);
        }
        let Ok(guard) = task.lock.clone().try_lock_owned() else {
            return Err(TriggerError::Running);
        };
        if let Err(error) = db::tasks::mark_running(&self.state.db, &task.name, &db::now()).await {
            tracing::warn!(%error, task = %task.name, "mark task running failed");
            return Err(TriggerError::Storage);
        }
        self.state.publish_task_status(&task.name, "running");
        let state = self.state.clone();
        let task = task.clone();
        let shutdown = self.shutdown.clone();
        // Check and spawn under the handles lock: `shutdown` cancels the
        // token before taking that lock, so either this run lands in the
        // set shutdown drains, or the check sees the cancellation and the
        // run is never spawned untracked. A run already spawned records
        // `failed` in `run_task` when shutdown interrupts it.
        {
            let mut handles = self.lock_handles();
            if self.shutdown.is_cancelled() {
                drop(handles);
                if let Err(write_error) = db::tasks::mark_finished(
                    &self.state.db,
                    &task.name,
                    "failed",
                    Some(INTERRUPTED_BY_SHUTDOWN),
                )
                .await
                {
                    tracing::warn!(%write_error, task = %task.name, "store task result failed");
                }
                self.state.publish_task_status(&task.name, "failed");
                return Err(TriggerError::ShuttingDown);
            }
            handles.spawn(async move {
                run_task(state, task, guard, shutdown).await;
            });
            // Reap runs that already finished, so their handles do not
            // accumulate until shutdown. Reaping can only remove a task
            // whose `run_task` has already returned, i.e. after it
            // recorded its result, so it cannot disturb this run either.
            Self::reap_completed(&mut handles);
        }
        Ok(())
    }
}

async fn task_loop(scheduler: Arc<Scheduler>, task: Task) {
    let mut reschedule = scheduler.reschedule.subscribe();
    reschedule.mark_unchanged();
    let setting_driven = matches!(task.interval, Interval::Setting { .. });
    loop {
        if scheduler.shutdown.is_cancelled() {
            break;
        }
        if let Ok(guard) = task.lock.clone().try_lock_owned() {
            run_task(
                scheduler.state.clone(),
                task.clone(),
                guard,
                scheduler.shutdown.clone(),
            )
            .await;
        }
        if scheduler.shutdown.is_cancelled() {
            break;
        }
        let adaptive = task.next_interval.swap(0, Ordering::SeqCst);
        let mut interval = if adaptive > 0 {
            adaptive
        } else {
            // A change that woke this loop was already applied by resolving
            // here, so mark the watch seen before the read.
            reschedule.mark_unchanged();
            // Resolving a setting reads the database; race it against
            // shutdown so a slow read delays the wake by one query at
            // most, not by the loop noticing afterwards.
            tokio::select! {
                biased;
                _ = scheduler.shutdown.cancelled() => break,
                resolved = task.interval.resolve(&scheduler.state) => resolved,
            }
        };
        if scheduler.shutdown.is_cancelled() {
            break;
        }
        if let Err(error) = db::tasks::set_interval(&scheduler.state.db, &task.name, interval).await
        {
            tracing::warn!(%error, task = %task.name, "store task interval failed");
        }
        // Shutdown wakes the sleep instead of waiting out the interval. A
        // changed setting also wakes it to resolve the interval again. The
        // wait still counts from here, so saving one setting does not
        // postpone the other tasks.
        let waiting_since = tokio::time::Instant::now();
        loop {
            let remaining =
                Duration::from_secs(interval.max(1)).saturating_sub(waiting_since.elapsed());
            tokio::select! {
                biased;
                _ = scheduler.shutdown.cancelled() => return,
                _ = tokio::time::sleep(remaining) => break,
                _ = reschedule.changed(), if setting_driven => {
                    reschedule.mark_unchanged();
                    interval = tokio::select! {
                        biased;
                        _ = scheduler.shutdown.cancelled() => return,
                        resolved = task.interval.resolve(&scheduler.state) => resolved,
                    };
                    if let Err(error) =
                        db::tasks::set_interval(&scheduler.state.db, &task.name, interval).await
                    {
                        tracing::warn!(%error, task = %task.name, "store task interval failed");
                    }
                }
            }
        }
    }
}

/// Aborts the wrapped task when the guard is dropped. `run_task` holds
/// one for the handler it spawns: if `run_task` itself is aborted (the
/// shutdown grace expired), dropping its `JoinHandle` would otherwise
/// detach the handler and let it keep running past the drain. Dropping
/// the guard after a normal finish aborts an already-finished task,
/// which is a no-op.
struct AbortOnDrop(tokio::task::AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn run_task(
    state: AppState,
    task: Task,
    guard: OwnedMutexGuard<()>,
    shutdown: ShutdownToken,
) {
    let _guard = guard;
    if let Err(error) = db::tasks::mark_running(&state.db, &task.name, &db::now()).await {
        tracing::warn!(%error, task = %task.name, "mark task running failed");
    }
    state.publish_task_status(&task.name, "running");

    let started = std::time::Instant::now();
    if task.pausable && crate::automation::paused(&state).await {
        const PAUSED_DETAIL: &str = "Skipped because automation is paused.";
        tracing::info!(task = %task.name, "scheduled task skipped because automation is paused");
        state
            .metrics
            .record_task(&task.name, "ok", started.elapsed());
        if let Err(write_error) =
            db::tasks::mark_finished(&state.db, &task.name, "skipped", Some(PAUSED_DETAIL)).await
        {
            tracing::warn!(%write_error, task = %task.name, "store task result failed");
        }
        state.publish_task_status(&task.name, "skipped");
        return;
    }
    // Build the handler's future inside the spawned task, so a panic in
    // constructing it is caught as a `JoinError` like a panic in the run
    // itself, instead of ending the calling loop.
    let handler = task.handler.clone();
    let mut handle = tokio::spawn(async move { handler().await });
    let _abort_on_drop = AbortOnDrop(handle.abort_handle());
    // A handler has no cancellation point of its own, so shutdown aborts
    // it and the run is recorded as failed below, before this returns.
    // `biased` prefers a result that landed at the same moment.
    let (status, error, next, interrupted) = tokio::select! {
        biased;
        result = &mut handle => match result {
            Ok(Ok(next)) => ("ok", None, next, false),
            Ok(Err(message)) => ("failed", Some(message), None, false),
            Err(join) => ("failed", Some(format!("task panicked: {join}")), None, false),
        },
        _ = shutdown.cancelled() => {
            handle.abort();
            // Wait for the aborted handler to be dropped, so no part of
            // it is still running when the failure is recorded.
            let _ = (&mut handle).await;
            ("failed", Some(INTERRUPTED_BY_SHUTDOWN.to_owned()), None, true)
        }
    };
    state
        .metrics
        .record_task(&task.name, status, started.elapsed());
    if let Some(interval) = next {
        task.next_interval.store(interval.max(1), Ordering::SeqCst);
    }
    if let Some(message) = &error {
        tracing::warn!(task = %task.name, %message, "scheduled task failed");
    }
    if let Err(write_error) =
        db::tasks::mark_finished(&state.db, &task.name, status, error.as_deref()).await
    {
        tracing::warn!(%write_error, task = %task.name, "store task result failed");
    }
    state.publish_task_status(&task.name, status);
    if status == "failed" && !interrupted {
        crate::events::emit(
            &state,
            "task.failed",
            serde_json::json!({
                "name": task.name,
                "error": error.unwrap_or_default(),
            }),
            crate::events::SYSTEM_ACTOR,
            None,
        )
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

    #[tokio::test]
    async fn abort_on_drop_aborts_the_wrapped_task() {
        let finished = Arc::new(AtomicBool::new(false));
        let flag = finished.clone();
        let handle = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(60)).await;
            flag.store(true, AtomicOrdering::SeqCst);
        });
        let guard = AbortOnDrop(handle.abort_handle());
        drop(guard);
        let joined = tokio::time::timeout(Duration::from_secs(5), handle).await;
        let result = joined.expect("aborted task must unwind promptly");
        assert!(result.is_err(), "expected a cancelled join, got {result:?}");
        assert!(!finished.load(AtomicOrdering::SeqCst));
    }

    #[tokio::test]
    async fn reap_completed_removes_only_finished_tasks() {
        let mut handles: JoinSet<()> = JoinSet::new();
        handles.spawn(async {});
        handles.spawn(async {
            tokio::time::sleep(Duration::from_secs(60)).await;
        });
        // Let the finished task run to completion.
        tokio::time::sleep(Duration::from_millis(50)).await;
        Scheduler::reap_completed(&mut handles);
        assert_eq!(handles.len(), 1, "only the still-running task remains");
        handles.shutdown().await;
        assert_eq!(handles.len(), 0);
    }
}
