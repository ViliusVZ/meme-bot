//! Port of `background.ts`: work that continues after we've answered Discord (followups, panel
//! edits, pings). Tracked, so a deploy or restart waits for it before the process exits, and so a
//! test can wait for it (`settle`). A failure (an error or a panic) is reported to [`Alerts`]
//! under the task's label, never thrown. The task keeps the caller's [`Overrides`] and the
//! application's context.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::Notify;

use crate::alerts::{Alerts, Problem};
use crate::clock::Clock;
use crate::config::Overrides;
use crate::metrics::{BACKGROUND_IN_FLIGHT, Metrics};

/// The tracked tasks (one per app).
pub struct Background {
    inner: Arc<Inner>,
}

struct Inner {
    alerts: Arc<Alerts>,
    metrics: Arc<Metrics>,
    clock: Clock,
    next: AtomicU64,
    running: Mutex<HashMap<u64, tokio::task::AbortHandle>>,
    idle: Notify,
}

impl Background {
    #[must_use]
    pub fn new(alerts: Arc<Alerts>, metrics: Arc<Metrics>, clock: Clock) -> Self {
        Self {
            inner: Arc::new(Inner {
                alerts,
                metrics,
                clock,
                next: AtomicU64::new(0),
                running: Mutex::new(HashMap::new()),
                idle: Notify::new(),
            }),
        }
    }

    /// Run `work` in the background; a failure is reported under `label` ("background work" in
    /// Node when none is given), never thrown.
    pub fn run<F, E>(&self, label: &str, work: F)
    where
        F: Future<Output = Result<(), E>> + Send + 'static,
        E: Into<Problem> + Send + 'static,
    {
        let id = self.inner.next.fetch_add(1, Ordering::Relaxed);
        let overrides = Overrides::current();
        let inner = self.inner.clone();
        let label = label.to_owned();
        // the work runs in its own task, so a panic is caught by the watcher and reported
        let task = laravel::task::spawn(overrides.scope(work));
        let abort = task.abort_handle();
        {
            let mut running = lock(&inner.running);
            running.insert(id, abort);
            inner.metrics.gauge(BACKGROUND_IN_FLIGHT, running.len() as i64);
        }
        laravel::task::spawn(async move {
            let problem = match task.await {
                Ok(Ok(())) => None,
                Ok(Err(e)) => Some(e.into()),
                Err(join) if join.is_cancelled() => None,
                Err(join) => Some(Problem::error(panic_text(join))),
            };
            if let Some(problem) = problem {
                inner.alerts.failed(&label, &problem, &[]);
            }
            let mut running = lock(&inner.running);
            running.remove(&id);
            inner.metrics.gauge(BACKGROUND_IN_FLIGHT, running.len() as i64);
            if running.is_empty() {
                inner.idle.notify_waiters();
            }
        });
    }

    /// Wait for in-flight work, up to `timeout` on the bot's clock, then cancel what's left;
    /// returns how many were left.
    pub async fn drain(&self, timeout: Duration) -> usize {
        let waited = self
            .inner
            .clock
            .timeout(timeout, async {
                loop {
                    let notified = self.inner.idle.notified();
                    if lock(&self.inner.running).is_empty() {
                        return;
                    }
                    notified.await;
                }
            })
            .await;
        if waited.is_ok() {
            return 0;
        }
        let left: Vec<tokio::task::AbortHandle> = lock(&self.inner.running).values().cloned().collect();
        for task in &left {
            task.abort();
        }
        left.len()
    }

    /// How many are running now (/health).
    #[must_use]
    pub fn in_flight(&self) -> usize {
        lock(&self.inner.running).len()
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn panic_text(join: tokio::task::JoinError) -> String {
    match join.try_into_panic() {
        Ok(payload) => payload
            .downcast_ref::<&str>()
            .map(|s| (*s).to_owned())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "panic".into()),
        Err(e) => e.to_string(),
    }
}
