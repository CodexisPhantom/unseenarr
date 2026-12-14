//! Shared graceful-shutdown signal (docs/02-architecture.md, "Shutdown order").
//!
//! One token is created at startup and shared by `AppState`, the scheduler
//! and every SSE stream. Cancelling it means shutdown has begun: scheduler
//! sleeps wake, a run in flight is interrupted and recorded as failed, and
//! SSE streams end so the HTTP server's graceful shutdown can finish.

/// The shutdown signal shared across the process. Clones observe the same
/// cancellation; cancelling one cancels them all.
pub use tokio_util::sync::CancellationToken as ShutdownToken;
