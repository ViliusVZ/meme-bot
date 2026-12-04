//! Port of `jobs.ts`, the runner half: the minute's jobs, in the Node order, each cut off after a
//! minute; a failure is reported under the job's name and the next job still runs.
//!
//! The jobs themselves belong to their packages, which register them by name (`app.rs`, the
//! `Jobs` factory, one line each). The runner keeps [`ORDER`] whatever order they register in;
//! a job not ported yet is absent, not stubbed: the minute's result has no entry for it.
//! (`postDaily`, `weeklyRecap` and `monthlyRecap` are memes' jobs, WP3.)

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Map, Value};
use tracing::Instrument as _;

use crate::alerts::{Alerts, Problem};
use crate::clock::Clock;
use crate::metrics::{JOB_TIME, JOBS_FAILED, JOBS_RUN, Metrics};

/// The longest a job may take before it's cut off, reported and the next job run. The slowest
/// job production logged took 3.3 s (the 03:00 sweep); five times that is under the floor.
pub const JOB_LIMIT: Duration = Duration::from_secs(60);

/// Every minute job, in the order the Node bot runs them (`JOBS` in jobs.ts).
pub const ORDER: &[&str] = &[
    "refill",      // the meme pool, from Reddit every 6 h (in the background)
    "meme",        // posts once per day at or after POST_HOUR_UTC
    "joke",        // 🌅 the morning joke
    "meme-recaps", // 🏆 Meme of the Week (Sun 18:00 UTC), 👑 Hall of Fame (1st, 09:00 UTC)
    "close",       // midnight: close yesterday's unfinished poll
    "start",       // the daily poll (17:00, 14:00 on weekends)
    "retry",       // planned days whose card failed to post
    "maintain",    // refresh time options, re-nudges, starts the timer missed
    "calls",       // 📞 whoever sank tonight by not voting
    "roasts",      // 🔥 roasts held overnight go out in the morning
    "late",        // latecomers: pull from the Lobby, late slips, "made it"
    "rooms",       // empty game rooms → 🗄️ Recent games → deleted
    "spontaneous", // 🎮 unplanned sessions wrap up; stale Lobby questions and notes go
    "wow-news",    // ⚔️ WoW news, hourly (in the background)
    "downtime",    // 🛠️ WoW Forever going down (in the background)
    "recaps",      // 📊 last week / month / year in #game-night
    "cleanup",     // 🧹 03:00: yesterday's bot messages leave #game-night
    "meme-shame",  // 😐 19:00: whoever stopped voting on the daily memes
    "gateway",     // 🚨 a DM if the live connection to Discord stays down
    "voice",       // 🔊 the bot's likely lines made ahead
];

/// What one job gives back: what it did, for the minute's log line and the admin test route.
pub type JobFuture = Pin<Box<dyn Future<Output = Result<Value, Problem>> + Send>>;
/// A registered job: called once a minute.
pub type Job = Arc<dyn Fn() -> JobFuture + Send + Sync>;

/// The job runner (one per app).
pub struct Jobs {
    alerts: Arc<Alerts>,
    metrics: Arc<Metrics>,
    clock: Clock,
    jobs: Mutex<HashMap<&'static str, Job>>,
}

/// A job ran past [`JOB_LIMIT`] and was cut off: its text as `String(new JobTimedOut(…))`.
#[must_use]
pub fn timed_out(job: &str) -> Problem {
    Problem::text(format!("JobTimedOut: the “{job}” job took over 1m and was cut off"))
}

impl Jobs {
    #[must_use]
    pub fn new(alerts: Arc<Alerts>, metrics: Arc<Metrics>, clock: Clock) -> Self {
        Self { alerts, metrics, clock, jobs: Mutex::new(HashMap::new()) }
    }

    /// Register `name`'s job (a name from [`ORDER`]).
    ///
    /// # Panics
    ///
    /// The name isn't one of the Node jobs, or it's registered twice.
    pub fn register<F, Fut>(&self, name: &str, job: F) -> &Self
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Value, Problem>> + Send + 'static,
    {
        let key = ORDER.iter().copied().find(|n| *n == name).unwrap_or_else(|| panic!("no minute job is called “{name}” (jobs::ORDER)"));
        let job: Job = Arc::new(move || Box::pin(job()) as JobFuture);
        let mut jobs = self.jobs.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(jobs.insert(key, job).is_none(), "the “{name}” job is registered twice");
        self
    }

    /// The registered jobs' names, in the order they run.
    #[must_use]
    pub fn names(&self) -> Vec<&'static str> {
        let jobs = self.jobs.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        ORDER.iter().copied().filter(|n| jobs.contains_key(n)).collect()
    }

    /// Every minute: each job in turn. Returns what each did (`{error}` for one that failed).
    pub async fn minute(&self) -> Map<String, Value> {
        // one trace a minute, each job a span under it (architecture §14)
        self.each_job().instrument(tracing::info_span!("minute")).await
    }

    async fn each_job(&self) -> Map<String, Value> {
        let mut out = Map::new();
        for name in self.names() {
            let job = self.jobs.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(name).cloned();
            let Some(job) = job else { continue };
            let t0 = self.clock.now_ms();
            let result = self.run_one(name, &job).await;
            let value = match result {
                Ok(v) => v,
                Err(problem) => {
                    // the job runner is a boundary: whatever a job lets through is reported under its
                    // name and the next job runs
                    self.metrics.count(JOBS_FAILED, &[("job", name)]);
                    self.alerts.failed(&format!("the “{name}” job"), &problem, &[]);
                    serde_json::json!({ "error": problem.detail() })
                }
            };
            out.insert(name.to_owned(), value);
            self.metrics.count(JOBS_RUN, &[("job", name)]);
            let took = u64::try_from(self.clock.now_ms() - t0).unwrap_or(0);
            self.metrics.time(JOB_TIME, Duration::from_millis(took), &[("job", name)]);
        }
        out
    }

    /// One job, in a task of its own (so a panic is a failure, not the end of the clock), cut off
    /// at [`JOB_LIMIT`]. Dropping this (the term ends) stops the job too.
    async fn run_one(&self, name: &str, job: &Job) -> Result<Value, Problem> {
        // (the span is made here, under the minute's, and goes along into the job's task)
        let mut task = AbortOnDrop(crate::config::spawn(job().instrument(tracing::info_span!("job", job = name))));
        match self.clock.timeout(JOB_LIMIT, &mut task.0).await {
            Ok(Ok(result)) => result,
            Ok(Err(join)) => Err(Problem::error(panic_text(join))),
            Err(_) => Err(timed_out(name)),
        }
    }
}

/// A spawned task that's aborted when this is dropped.
pub struct AbortOnDrop<T>(pub tokio::task::JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// A panic's message, as `String(e)` printed a defect.
#[must_use]
pub fn panic_text(join: tokio::task::JoinError) -> String {
    match join.try_into_panic() {
        Ok(payload) => payload
            .downcast_ref::<&str>()
            .map(|s| (*s).to_owned())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "panic".into()),
        Err(e) => e.to_string(),
    }
}
