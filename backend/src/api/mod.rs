pub mod devices;
pub mod managed_devices;
pub mod oui;
pub mod probes;
pub mod system;
pub mod topology;
pub mod traffic;
pub mod workspaces;

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::{Duration, Instant};
use tokio::sync::{watch, Semaphore};

use crate::error::AppError;

const QUERY_DEADLINE: Duration = Duration::from_secs(10);

struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// The HTTP future owns cancellation. The blocking task owns the permit until
/// SQLite actually stops, even if the client disconnects or the deadline wins.
async fn run_bounded_read<T: Send + 'static>(
    limit: &Arc<Semaphore>,
    shutdown: watch::Receiver<bool>,
    cancelled: fn() -> AppError,
    timed_out: fn() -> AppError,
    read: impl FnOnce(Arc<AtomicBool>, Instant) -> Result<T, AppError> + Send + 'static,
) -> Result<T, AppError> {
    let permit = limit
        .clone()
        .try_acquire_owned()
        .map_err(|_| AppError::RateLimited {
            retry_after_secs: 1,
        })?;
    let flag = Arc::new(AtomicBool::new(false));
    let _cancel = CancelOnDrop(flag.clone());
    let deadline = Instant::now() + QUERY_DEADLINE;
    let task = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        read(flag, deadline)
    });
    tokio::select! {
        result = task => result.map_err(|error| AppError::Internal(format!("database query task failed: {error}")))?,
        () = crate::wait_for_shutdown(shutdown) => Err(cancelled()),
        () = tokio::time::sleep_until(deadline.into()) => Err(timed_out()),
    }
}
