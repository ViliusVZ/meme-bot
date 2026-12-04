//! Port of `metrics.ts`: the app's counters, timers and gauges, by name and attributes. They live
//! in one in-process registry per app ([`Metrics`], in the container); the OTLP export reads them
//! when OTLP_URL is set.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Duration;

/// Taps and commands handled, by outcome ("ok", "failed").
pub const TAPS: &str = "taps";
/// How long a tap took to answer.
pub const TAP_TIME: &str = "tap_duration";
/// Jobs run each minute, by job.
pub const JOBS_RUN: &str = "jobs_run";
/// Jobs that failed (or were cut off), by job.
pub const JOBS_FAILED: &str = "jobs_failed";
/// How long each job took, by job.
pub const JOB_TIME: &str = "job_duration";
/// Discord REST calls, by outcome: "ok", or the error's tag after the retries.
pub const DISCORD_CALLS: &str = "discord_calls";
/// Alerts DMed to the owner.
pub const ALERTS_SENT: &str = "alerts_sent";
/// Alerts not DMed, by why: "repeat" or "burst".
pub const ALERTS_HELD: &str = "alerts_held";
/// Background tasks running now.
pub const BACKGROUND_IN_FLIGHT: &str = "background_in_flight";

type Key = (&'static str, Vec<(String, String)>);

#[derive(Default)]
struct Registry {
    counters: BTreeMap<Key, u64>,
    timers: BTreeMap<Key, (u64, Duration)>,
    gauges: BTreeMap<Key, i64>,
}

/// The registry (one per app).
#[derive(Default)]
pub struct Metrics {
    registry: Mutex<Registry>,
}

fn key(name: &'static str, attributes: &[(&str, &str)]) -> Key {
    let mut attrs: Vec<(String, String)> = attributes.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
    attrs.sort();
    (name, attrs)
}

impl Metrics {
    fn registry(&self) -> std::sync::MutexGuard<'_, Registry> {
        self.registry.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `count`: one more under these attributes.
    pub fn count(&self, name: &'static str, attributes: &[(&str, &str)]) {
        *self.registry().counters.entry(key(name, attributes)).or_default() += 1;
    }

    /// `time`: record a duration under these attributes.
    pub fn time(&self, name: &'static str, took: Duration, attributes: &[(&str, &str)]) {
        let mut r = self.registry();
        let entry = r.timers.entry(key(name, attributes)).or_default();
        entry.0 += 1;
        entry.1 += took;
    }

    /// Set a gauge.
    pub fn gauge(&self, name: &'static str, value: i64) {
        self.registry().gauges.insert(key(name, &[]), value);
    }

    /// A counter's value (`Metric.value(...).count`).
    #[must_use]
    pub fn counted(&self, name: &'static str, attributes: &[(&str, &str)]) -> u64 {
        self.registry().counters.get(&key(name, attributes)).copied().unwrap_or(0)
    }

    /// How many durations a timer holds.
    #[must_use]
    pub fn timed(&self, name: &'static str, attributes: &[(&str, &str)]) -> u64 {
        self.registry().timers.get(&key(name, attributes)).map_or(0, |t| t.0)
    }

    /// A gauge's value.
    #[must_use]
    pub fn gauge_value(&self, name: &'static str) -> i64 {
        self.registry().gauges.get(&key(name, &[])).copied().unwrap_or(0)
    }
}
