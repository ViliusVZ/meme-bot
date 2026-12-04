//! Port of `clock.ts`, and the one clock of PLAN rule 3: every "now", every sleep and every timeout
//! in the bot goes through [`Clock`]. Nothing else may read the system time, call `tokio::time` or
//! `laravel::now()`.
//!
//! Three kinds, matching the Node harness (`bot/test/fx.ts` `clock` option):
//!
//! - [`Clock::live`]: the system time, real sleeps (production).
//! - [`Clock::frozen`]: "now" stands still at a set time and moves only when the test calls
//!   [`TestClock::set`] or [`TestClock::advance`]; sleeps still take real time (Node's frozen
//!   clock, the old fake `Date`).
//! - [`Clock::manual`]: Effect's `TestClock`. Sleeps wait for the test to move the time;
//!   [`TestClock::advance`] wakes every sleeper whose deadline it passes, in deadline order, setting
//!   "now" to each deadline as it goes, and lets the woken tasks run before moving on.
//!
//! Why our own clock and not tokio's paused time: paused time needs a current-thread runtime for
//! the whole process (the gateway and the HTTP server run on the multi-thread one), it advances by
//! itself whenever every task is idle (so "the DM goes out at 5 minutes and not before" can't be
//! tested), and it can't do the frozen mode, where "now" stands still but sleeps are real, which
//! most Node recordings were made with.

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use laravel::time::Timestamp;
use tokio::sync::oneshot;

/// A timeout ran out (Effect's `TimeoutError`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimedOut;

impl std::fmt::Display for TimedOut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TimeoutError: Operation timed out")
    }
}

impl std::error::Error for TimedOut {}

/// The bot's clock. Cheap to clone; every clone shares the same time.
#[derive(Clone)]
pub struct Clock {
    kind: Kind,
}

#[derive(Clone)]
enum Kind {
    Live,
    Frozen(Arc<Mutex<Manual>>),
    Manual(Arc<Mutex<Manual>>),
}

#[derive(Default)]
struct Manual {
    now_ms: i64,
    next: u64,
    sleepers: BTreeMap<(i64, u64), oneshot::Sender<()>>,
}

impl std::fmt::Debug for Clock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.kind {
            Kind::Live => f.write_str("Clock::live"),
            Kind::Frozen(_) => write!(f, "Clock::frozen({})", self.now_ms()),
            Kind::Manual(_) => write!(f, "Clock::manual({})", self.now_ms()),
        }
    }
}

impl Clock {
    /// The system's time and real sleeps.
    #[must_use]
    pub fn live() -> Self {
        Self { kind: Kind::Live }
    }

    /// "Now" stands still at `at_ms` (moved by the returned handle); sleeps take real time.
    #[must_use]
    pub fn frozen(at_ms: i64) -> (Self, TestClock) {
        let state = Arc::new(Mutex::new(Manual { now_ms: at_ms, ..Manual::default() }));
        (Self { kind: Kind::Frozen(state.clone()) }, TestClock { state })
    }

    /// Effect's TestClock: time moves only when the test advances it, and sleeps wait for that.
    #[must_use]
    pub fn manual(at_ms: i64) -> (Self, TestClock) {
        let state = Arc::new(Mutex::new(Manual { now_ms: at_ms, ..Manual::default() }));
        (Self { kind: Kind::Manual(state.clone()) }, TestClock { state })
    }

    /// Milliseconds since the epoch (`Date.now()`, `Clock.currentTimeMillis`).
    #[must_use]
    pub fn now_ms(&self) -> i64 {
        match &self.kind {
            Kind::Live => {
                let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
                i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
            }
            Kind::Frozen(state) | Kind::Manual(state) => lock(state).now_ms,
        }
    }

    /// Whole seconds since the epoch (`nowSec`): what the `unix` columns hold.
    #[must_use]
    pub fn now_sec(&self) -> i64 {
        self.now_ms().div_euclid(1000)
    }

    /// `nowIso`: `new Date().toISOString()`, "YYYY-MM-DDTHH:MM:SS.mmmZ".
    #[must_use]
    pub fn now_iso(&self) -> String {
        iso(self.now_ms())
    }

    /// Now as a timestamp (for `timestamptz` columns the bot writes itself).
    #[must_use]
    pub fn now(&self) -> Timestamp {
        Timestamp::from_millisecond(self.now_ms()).unwrap_or(Timestamp::UNIX_EPOCH)
    }

    /// Wait `duration` on this clock.
    pub async fn sleep(&self, duration: Duration) {
        match &self.kind {
            Kind::Live | Kind::Frozen(_) => tokio::time::sleep(duration).await,
            Kind::Manual(state) => {
                let waiting = {
                    let mut s = lock(state);
                    if duration.is_zero() {
                        None
                    } else {
                        let deadline = s.now_ms.saturating_add(millis(duration));
                        let (tx, rx) = oneshot::channel();
                        let seq = s.next;
                        s.next += 1;
                        s.sleepers.insert((deadline, seq), tx);
                        Some(rx)
                    }
                };
                match waiting {
                    Some(rx) => {
                        let _ = rx.await;
                    }
                    None => tokio::task::yield_now().await,
                }
            }
        }
    }

    /// Run `work`, giving up after `duration` on this clock (`Effect.timeout`).
    pub async fn timeout<F: Future>(&self, duration: Duration, work: F) -> Result<F::Output, TimedOut> {
        tokio::select! {
            biased;
            out = work => Ok(out),
            () = self.sleep(duration) => Err(TimedOut),
        }
    }
}

/// The test's handle on a frozen or manual clock.
#[derive(Clone)]
pub struct TestClock {
    state: Arc<Mutex<Manual>>,
}

impl TestClock {
    /// Set "now" (`h.setTime`, `TestClock.setTime`). Moving forward wakes the sleepers passed.
    pub async fn set(&self, at_ms: i64) {
        let now = lock(&self.state).now_ms;
        if at_ms >= now {
            self.advance(Duration::from_millis(u64::try_from(at_ms - now).unwrap_or(0))).await;
        } else {
            lock(&self.state).now_ms = at_ms;
        }
    }

    /// Set "now" from an ISO time ("2026-11-06T01:05:00Z").
    pub async fn set_iso(&self, at: &str) {
        self.set(parse_ms(at)).await;
    }

    /// Move the time forward (`TestClock.adjust`), waking each sleeper whose deadline it passes, in
    /// deadline order, with "now" at that deadline, and letting the woken work run before going on.
    pub async fn advance(&self, by: Duration) {
        let target = lock(&self.state).now_ms.saturating_add(millis(by));
        loop {
            let woken = {
                let mut s = lock(&self.state);
                match s.sleepers.first_key_value() {
                    Some((&(deadline, _), _)) if deadline <= target => {
                        let (key, tx) = s.sleepers.pop_first().expect("a sleeper");
                        s.now_ms = s.now_ms.max(key.0);
                        Some(tx)
                    }
                    _ => None,
                }
            };
            match woken {
                Some(tx) => {
                    let _ = tx.send(());
                    settle_tasks().await;
                }
                None => break,
            }
        }
        lock(&self.state).now_ms = target;
        settle_tasks().await;
    }

    /// The clock's time in milliseconds.
    #[must_use]
    pub fn now_ms(&self) -> i64 {
        lock(&self.state).now_ms
    }

    /// How many sleeps are waiting for the time to move.
    #[must_use]
    pub fn sleepers(&self) -> usize {
        lock(&self.state).sleepers.len()
    }
}

/// Let the tasks a wake-up started run until they wait on something again.
async fn settle_tasks() {
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
}

fn lock(state: &Mutex<Manual>) -> std::sync::MutexGuard<'_, Manual> {
    state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn millis(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

/// `new Date(ms).toISOString()`.
#[must_use]
pub fn iso(ms: i64) -> String {
    let ts = Timestamp::from_millisecond(ms).unwrap_or(Timestamp::UNIX_EPOCH);
    ts.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// `Date.parse` for the ISO forms the bot and its tests use; panics on anything else.
#[must_use]
pub fn parse_ms(at: &str) -> i64 {
    let ts: Timestamp = at.parse().unwrap_or_else(|e| panic!("not an ISO time: {at} ({e})"));
    ts.as_millisecond()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_matches_to_iso_string() {
        assert_eq!(iso(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso(1_762_391_100_123), "2025-11-06T01:05:00.123Z");
        assert_eq!(parse_ms("2026-11-06T01:05:00Z"), 1_793_927_100_000);
    }

    #[tokio::test]
    async fn advancing_wakes_sleepers_in_order_at_their_deadline() {
        let (clock, test) = Clock::manual(1_000);
        let seen = Arc::new(Mutex::new(Vec::new()));
        for (name, ms) in [("b", 200), ("a", 100)] {
            let (clock, seen) = (clock.clone(), seen.clone());
            tokio::spawn(async move {
                clock.sleep(Duration::from_millis(ms)).await;
                seen.lock().unwrap().push((name, clock.now_ms()));
            });
        }
        tokio::task::yield_now().await;
        assert_eq!(test.sleepers(), 2);
        test.advance(Duration::from_millis(150)).await;
        assert_eq!(*seen.lock().unwrap(), vec![("a", 1_100)]);
        test.advance(Duration::from_millis(100)).await;
        assert_eq!(*seen.lock().unwrap(), vec![("a", 1_100), ("b", 1_200)]);
        assert_eq!(clock.now_ms(), 1_250);
    }

    #[tokio::test]
    async fn a_timeout_fires_when_the_time_passes_it() {
        let (clock, test) = Clock::manual(0);
        let waiting = tokio::spawn({
            let clock = clock.clone();
            async move { clock.timeout(Duration::from_secs(10), std::future::pending::<()>()).await }
        });
        tokio::task::yield_now().await;
        test.advance(Duration::from_secs(9)).await;
        assert!(!waiting.is_finished());
        test.advance(Duration::from_secs(1)).await;
        assert_eq!(waiting.await.unwrap(), Err(TimedOut));
    }

    #[test]
    fn frozen_time_stands_still() {
        let (clock, _test) = Clock::frozen(5_000);
        assert_eq!(clock.now_ms(), 5_000);
        assert_eq!(clock.now_sec(), 5);
    }
}
