use std::path::PathBuf;

/// `routes()` registers every endpoint in one function. A debug build gives it
/// a stack frame bigger than the 1 MiB main thread of Windows, so the app runs
/// on a thread with more room.
const STACK_SIZE: usize = 16 * 1024 * 1024;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    std::thread::Builder::new()
        .stack_size(STACK_SIZE)
        .spawn(|| -> Result<(), String> {
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .map_err(|error| error.to_string())?
                .block_on(run())
                .map_err(|error| error.to_string())
        })?
        .join()
        .map_err(|_| "main thread panicked")??;
    Ok(())
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    // `api openapi <file>` writes the OpenAPI document and exits (`just gen`).
    let args: Vec<String> = std::env::args().collect();
    if let [_, command, file] = args.as_slice()
        && command == "openapi"
    {
        std::fs::write(file, api::openapi().to_pretty_json()? + "\n")?;
        return Ok(());
    }

    let data_dir = PathBuf::from(std::env::var("UNSEENARR_DATA_DIR").unwrap_or("/config".into()));
    std::fs::create_dir_all(&data_dir)?;
    let logs_dir = data_dir.join("logs");
    std::fs::create_dir_all(&logs_dir)?;

    let log_level =
        api::logs::parse_level_filter(std::env::var("UNSEENARR_LOG_LEVEL").ok().as_deref());
    let log_format =
        api::logs::parse_log_format(std::env::var("UNSEENARR_LOG_FORMAT").ok().as_deref());
    api::logs::init_tracing(logs_dir.clone(), log_level, log_format);
    tracing::info!(version = env!("CARGO_PKG_VERSION"), "unseenarr starting");

    // Reject a bad base URL before the database is touched, including a
    // set value that is not valid UTF-8. `AppState::new` checks again for
    // other callers.
    let base_url = api::base_path::from_env_value(std::env::var_os("UNSEENARR_BASE_URL"))?;

    let backups_dir = data_dir.join("backups");
    std::fs::create_dir_all(&backups_dir)?;
    api::backups::apply_pending_restore(&data_dir).await?;

    let db = db::connect(&data_dir).await?;
    tracing::info!(data_dir = %data_dir.display(), "database ready");

    let orphaned = db::ai_chat::close_orphaned_turns(&db).await?;
    if orphaned > 0 {
        tracing::warn!(orphaned, "closed interrupted AI chat turns");
    }

    // Files adopted before the parser existed have quality `Unknown`.
    let backfill = db::backfill::run(&db).await?;
    if backfill.updated > 0 {
        tracing::info!(files = backfill.updated, "quality set on adopted files");
    }
    for path in &backfill.unparsed {
        tracing::warn!(%path, "quality of adopted file not parsed, stays Unknown");
    }

    let secret = api::auth::load_secret(std::env::var("UNSEENARR_SECRET").ok(), &data_dir)?;
    // One shutdown token for the signal handler, the scheduler and the SSE
    // streams (issue #374, docs/02-architecture.md "Shutdown order").
    let shutdown = api::shutdown::ShutdownToken::new();
    let state = api::AppState::new(db, &secret, base_url.as_deref())
        .await?
        .with_shutdown(shutdown.clone())
        .with_logs_dir(logs_dir)
        .with_backups_dir(backups_dir);
    api::logs::prune_expired_on_startup(&state).await;
    if let Err(error) = api::retention::prune_chats(&state).await {
        tracing::warn!(%error, "prune AI chat threads on startup failed");
    }
    api::downloads::reconcile_on_startup(&state).await;
    let scheduler = api::scheduler::Scheduler::new(state.clone()).await?;
    let state = state.with_scheduler(scheduler.clone());
    scheduler.spawn();
    if let Some(warning) = api::importer::filesystem_warning(&state).await {
        tracing::warn!(warning = %warning, "downloads and library are on different filesystems");
    }

    let bind = std::env::var("UNSEENARR_BIND").unwrap_or("0.0.0.0:7979".into());
    let listener = match tokio::net::TcpListener::bind(&bind).await {
        Ok(listener) => listener,
        Err(error) => {
            // The loops are already running; drain them instead of
            // dropping them with the runtime.
            scheduler.shutdown().await;
            return Err(error.into());
        }
    };
    tracing::info!(%bind, "listening");
    let served = axum::serve(
        listener,
        api::router(state.clone()).into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(wait_for_shutdown_signal(shutdown))
    .await;
    // The signal already cancelled the token, so SSE streams have ended
    // and an in-flight run has recorded `failed`. Await the loops here so
    // those writes land before the runtime is dropped. Draining also
    // covers a serve error, where no signal cancelled the token.
    tracing::info!("draining background tasks");
    scheduler.shutdown().await;
    state.drain_ai_turns().await;
    state.flush_indexer_limits().await;
    served?;
    tracing::info!("stopped");
    Ok(())
}

/// Waits for Ctrl+C, and for SIGTERM (what `docker stop` sends), then
/// cancels `token`. The process is PID 1 in the container, where SIGTERM
/// does nothing without a handler. Cancelling here, as graceful shutdown
/// begins, wakes the scheduler loops and ends the SSE streams that would
/// otherwise hold the HTTP server open (issue #374).
async fn wait_for_shutdown_signal(token: api::shutdown::ShutdownToken) {
    let ctrl_c = tokio::signal::ctrl_c();
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut terminate = signal(SignalKind::terminate()).expect("install SIGTERM handler");
        tokio::select! {
            _ = ctrl_c => {}
            _ = terminate.recv() => {}
        }
    }
    #[cfg(not(unix))]
    let _ = ctrl_c.await;
    token.cancel();
}
