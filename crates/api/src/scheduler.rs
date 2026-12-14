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

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use better_auth::seaorm::sea_orm::DbErr;
use tokio::sync::{Mutex, OwnedMutexGuard};

use crate::AppState;
use crate::downloads::Poller;
use crate::notifications::DELIVERY_INTERVAL_SECONDS;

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
/// Retention prunes run once a day. The window they prune by is a setting
/// (`logs.retention_days`, `audit_log.retention_days`,
/// `history.retention_days`); the interval itself is fixed so a prune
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
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriggerError {
    Unknown,
    Running,
    Storage,
}

pub struct Scheduler {
    state: AppState,
    tasks: Vec<Task>,
}

impl Scheduler {
    /// Registers the built-in work: download polling, metadata refresh, RSS
    /// sync, subtitle search, backups, notification delivery, disk scan and
    /// request expiry and the daily retention prunes for log files, audit
    /// log and history rows.
    pub async fn new(state: AppState) -> Result<Arc<Self>, DbErr> {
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
                ),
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
                ),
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
        Ok(Arc::new(Self { state, tasks }))
    }

    /// The registered task names, in registration order.
    #[must_use]
    pub fn names(&self) -> Vec<&str> {
        self.tasks.iter().map(|task| task.name.as_str()).collect()
    }

    /// Starts one loop per task. Each loop runs once immediately, then sleeps.
    pub fn spawn(self: &Arc<Self>) {
        for task in &self.tasks {
            tokio::spawn(task_loop(self.clone(), task.clone()));
        }
    }

    /// Starts one run now without waiting for it. The task is marked running
    /// before this returns, so a status read straight after cannot show the
    /// previous result.
    pub async fn trigger(&self, name: &str) -> Result<(), TriggerError> {
        let Some(task) = self.tasks.iter().find(|task| task.name == name) else {
            return Err(TriggerError::Unknown);
        };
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
        tokio::spawn(async move {
            run_task(state, task, guard).await;
        });
        Ok(())
    }
}

async fn task_loop(scheduler: Arc<Scheduler>, task: Task) {
    loop {
        if let Ok(guard) = task.lock.clone().try_lock_owned() {
            run_task(scheduler.state.clone(), task.clone(), guard).await;
        }
        let adaptive = task.next_interval.swap(0, Ordering::SeqCst);
        let interval = if adaptive > 0 {
            adaptive
        } else {
            task.interval.resolve(&scheduler.state).await
        };
        if let Err(error) = db::tasks::set_interval(&scheduler.state.db, &task.name, interval).await
        {
            tracing::warn!(%error, task = %task.name, "store task interval failed");
        }
        tokio::time::sleep(Duration::from_secs(interval.max(1))).await;
    }
}

async fn run_task(state: AppState, task: Task, guard: OwnedMutexGuard<()>) {
    let _guard = guard;
    if let Err(error) = db::tasks::mark_running(&state.db, &task.name, &db::now()).await {
        tracing::warn!(%error, task = %task.name, "mark task running failed");
    }
    state.publish_task_status(&task.name, "running");

    let future = (task.handler)();
    let started = std::time::Instant::now();
    let (status, error, next) = match tokio::spawn(future).await {
        Ok(Ok(next)) => ("ok", None, next),
        Ok(Err(message)) => ("failed", Some(message), None),
        Err(join) => ("failed", Some(format!("task panicked: {join}")), None),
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
}
