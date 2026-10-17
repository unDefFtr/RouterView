use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use tokio::sync::Notify;

/// Per-device result-application and publication gate.
///
/// A worker acquires [`DeviceLifecycle::apply`] before it enqueues a blocking
/// observation job and again before it publishes the result, so a lifecycle
/// command that holds the gate observes either no result or a completed one,
/// never a half-applied publication. The gate is never acquired while the
/// database mutex is held.
pub(crate) struct DeviceLifecycle {
    pub(crate) apply: Arc<tokio::sync::Mutex<()>>,
    #[cfg(test)]
    before_publish: std::sync::Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl DeviceLifecycle {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            apply: Arc::new(tokio::sync::Mutex::new(())),
            #[cfg(test)]
            before_publish: std::sync::Mutex::new(None),
        })
    }

    /// Deterministic interleaving seam: the hook runs while the worker holds the
    /// apply gate immediately before its publication recheck.
    #[cfg(test)]
    pub(crate) fn set_before_publish_hook(&self, hook: Option<Arc<dyn Fn() + Send + Sync>>) {
        *self
            .before_publish
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = hook;
    }

    #[cfg(test)]
    pub(crate) fn run_before_publish_hook(&self) {
        let hook = self
            .before_publish
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(hook) = hook {
            hook();
        }
    }
}

/// Counts in-flight blocking database jobs so a lifecycle command can report
/// success only after every observation it fenced has finished.
pub(crate) struct BlockingJobTracker {
    outstanding: AtomicUsize,
    idle: Notify,
}

/// Held for the lifetime of one tracked blocking job.
pub(crate) struct BlockingJobPermit {
    tracker: Arc<BlockingJobTracker>,
}

impl BlockingJobTracker {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            outstanding: AtomicUsize::new(0),
            idle: Notify::new(),
        })
    }

    /// Count the job before it is enqueued so a concurrent drain cannot observe
    /// an idle tracker while the job is about to start.
    pub(crate) fn track(self: &Arc<Self>) -> BlockingJobPermit {
        self.outstanding.fetch_add(1, Ordering::SeqCst);
        BlockingJobPermit {
            tracker: self.clone(),
        }
    }

    pub(crate) async fn wait_idle(&self) {
        loop {
            let notified = self.idle.notified();
            tokio::pin!(notified);
            // Registering before the recheck closes the window where the last
            // permit drops between the load and the await.
            notified.as_mut().enable();
            if self.outstanding.load(Ordering::SeqCst) == 0 {
                return;
            }
            notified.await;
        }
    }

    pub(crate) fn outstanding(&self) -> usize {
        self.outstanding.load(Ordering::SeqCst)
    }
}

impl Drop for BlockingJobPermit {
    fn drop(&mut self) {
        if self.tracker.outstanding.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.tracker.idle.notify_waiters();
            // Also store a permit for a waiter that has not polled yet.
            self.tracker.idle.notify_one();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn idle_without_jobs_returns_immediately() {
        let tracker = BlockingJobTracker::new();
        tokio::time::timeout(Duration::from_secs(1), tracker.wait_idle())
            .await
            .expect("empty tracker must be idle");
        assert_eq!(tracker.outstanding(), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn drain_waits_for_every_tracked_job() {
        let tracker = BlockingJobTracker::new();
        let first = tracker.track();
        let second = tracker.track();
        assert_eq!(tracker.outstanding(), 2);

        let waiter = {
            let tracker = tracker.clone();
            tokio::spawn(async move { tracker.wait_idle().await })
        };
        tokio::task::yield_now().await;
        assert!(!waiter.is_finished());

        drop(first);
        tokio::task::yield_now().await;
        assert!(!waiter.is_finished(), "one job is still outstanding");

        drop(second);
        tokio::time::timeout(Duration::from_secs(1), waiter)
            .await
            .expect("drain must observe the last completion")
            .expect("waiter must not panic");
        assert_eq!(tracker.outstanding(), 0);
    }

    #[test]
    fn permits_are_released_exactly_once() {
        let tracker = BlockingJobTracker::new();
        {
            let _permit = tracker.track();
            assert_eq!(tracker.outstanding(), 1);
        }
        assert_eq!(tracker.outstanding(), 0);
        let _permit = tracker.track();
        assert_eq!(tracker.outstanding(), 1);
    }
}
