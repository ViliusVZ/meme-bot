//! Port of `scheduler.ts`: the leader's clock. The minute jobs at the top of every minute, and an
//! exact timer for each game night about to start (room opens 10 s early, moves and ping on the
//! second).
//!
//! It runs inside the leader's term (`leadership`), as tasks of its own on the bot's [`Clock`]:
//! no cron, no queue. The nights about to start and their start come from game night (WP5)
//! through [`Starts`]; until WP5 lands there are none ([`NoStarts`]).

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Map, Value};
use tokio::sync::watch;

use crate::alerts::{Alerts, Problem};
use crate::clock::Clock;
use crate::jobs::{AbortOnDrop, Jobs, panic_text};
use crate::json::json_text;

/// Seconds: nights starting this soon get their own timer.
pub const LOOKAHEAD: i64 = 120;
/// One minute's jobs running this long are stuck (every call has a timeout, so it's a bug).
pub const STALL_MS: i64 = 5 * 60_000;
pub const WATCH_EVERY: Duration = Duration::from_secs(30);
/// A start's key stays taken this long after it, so it isn't armed twice.
pub const HOLD_KEY: Duration = Duration::from_secs(5 * 60);
/// Wake just past the top of the minute.
pub const PAST_THE_MINUTE: i64 = 50;

/// A night about to start (`Night`, the fields the clock reads).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Upcoming {
    pub day: String,
    pub start_at: i64,
    pub game: String,
}

/// Told when the term ends: a start timer still sleeping stands down (the next leader arms its
/// own). `startOnTime`'s `stop`.
#[derive(Clone)]
pub struct StandDown(watch::Receiver<bool>);

impl StandDown {
    /// Resolves once the term is ending.
    pub async fn requested(mut self) {
        let _ = self.0.wait_for(|ending| *ending).await;
    }

    /// One that never comes (a start run outside a term).
    #[must_use]
    pub fn never() -> Self {
        let (tx, rx) = watch::channel(false);
        std::mem::forget(tx);
        Self(rx)
    }
}

/// Game night's half of the exact starts (WP5: `upcomingStarts`, `startOnTime`).
#[async_trait]
pub trait Starts: Send + Sync {
    /// Nights whose start is at or before `until` (unix seconds) and not yet started.
    async fn upcoming(&self, until: i64) -> Result<Vec<Upcoming>, Problem>;
    /// Sleep until the start, then start it; `false` when it stood down or didn't start.
    async fn start_on_time(&self, night: Upcoming, stand_down: StandDown) -> Result<bool, Problem>;
}

/// No game night yet: nothing to start.
pub struct NoStarts;

#[async_trait]
impl Starts for NoStarts {
    async fn upcoming(&self, _until: i64) -> Result<Vec<Upcoming>, Problem> {
        Ok(Vec::new())
    }

    async fn start_on_time(&self, _night: Upcoming, _stand_down: StandDown) -> Result<bool, Problem> {
        Ok(false)
    }
}

/// What one minute runs: the job runner's `minute`, or a test's stand-in.
pub type Minute = Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Result<Map<String, Value>, Problem>> + Send>> + Send + Sync>;
/// One minute's jobs have been stuck this many minutes (main restarts the bot).
pub type OnStall = Arc<dyn Fn(i64) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

#[derive(Default, Clone)]
pub struct TickerOptions {
    pub on_stall: Option<OnStall>,
    pub minute: Option<Minute>,
}

/// The leader's clock (one per app).
pub struct Ticker {
    jobs: Arc<Jobs>,
    starts: Arc<dyn Starts>,
    alerts: Arc<Alerts>,
    clock: Clock,
    /// When the clock last finished a minute (`None`: it has none, a follower).
    last_tick: Arc<Mutex<Option<i64>>>,
}

/// A clock running for a term; [`Running::close`] ends it.
pub struct Running {
    main: AbortOnDrop<()>,
    watchdog: AbortOnDrop<()>,
    ending: watch::Sender<bool>,
    starts: Arc<Mutex<HashMap<String, Arming>>>,
    last_tick: Arc<Mutex<Option<i64>>>,
}

/// One start timer: its task, and whether its start is still to finish.
struct Arming {
    task: tokio::task::AbortHandle,
    started: watch::Receiver<bool>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A job result worth a log line: it did something or failed (not skipped, not "already posted").
#[must_use]
pub fn is_busy(v: &Value) -> bool {
    let Some(o) = v.as_object() else { return false };
    if o.is_empty() {
        return false;
    }
    !o.contains_key("skipped") && o.get("started") != Some(&Value::Bool(false))
}

impl Ticker {
    #[must_use]
    pub fn new(jobs: Arc<Jobs>, starts: Arc<dyn Starts>, alerts: Arc<Alerts>, clock: Clock) -> Self {
        Self { jobs, starts, alerts, clock, last_tick: Arc::new(Mutex::new(None)) }
    }

    /// Seconds since this copy's clock last finished a minute; `None` when it isn't running one.
    #[must_use]
    pub fn since_tick(&self) -> Option<i64> {
        let last = (*lock(&self.last_tick))?;
        Some(js_round((self.clock.now_ms() - last) as f64 / 1000.0))
    }

    /// The clock for a leader's term: catch up at once (a restart may have skipped a minute), then
    /// every minute, never early and never overlapping; start timers for nights about to start.
    /// Runs until [`Running::close`]: start timers still sleeping stand down; a start already under
    /// way finishes first.
    pub fn run(&self, opts: TickerOptions) -> Running {
        *lock(&self.last_tick) = Some(self.clock.now_ms());
        let tick_started: Arc<Mutex<Option<i64>>> = Arc::new(Mutex::new(None));
        let starts: Arc<Mutex<HashMap<String, Arming>>> = Arc::new(Mutex::new(HashMap::new()));
        let (ending, stand_down) = watch::channel(false);

        // a stuck minute holds up every minute after it, silently: say so once, and let the owner act
        let watchdog = {
            let clock = self.clock.clone();
            let tick_started = tick_started.clone();
            let on_stall = opts.on_stall.clone();
            AbortOnDrop(laravel::task::spawn(async move {
                let mut stalled = false;
                loop {
                    clock.sleep(WATCH_EVERY).await;
                    let started = *lock(&tick_started);
                    let now = clock.now_ms();
                    let Some(started) = started else { continue };
                    if stalled || now - started < STALL_MS {
                        continue;
                    }
                    stalled = true;
                    if let Some(f) = &on_stall {
                        f(js_round((now - started) as f64 / 60_000.0)).await;
                    }
                }
            }))
        };

        let main = {
            let me = Loop {
                jobs: self.jobs.clone(),
                starts_hook: self.starts.clone(),
                alerts: self.alerts.clone(),
                clock: self.clock.clone(),
                last_tick: self.last_tick.clone(),
                tick_started,
                starts: starts.clone(),
                stand_down: StandDown(stand_down),
                minute: opts.minute,
            };
            AbortOnDrop(laravel::task::spawn(async move {
                loop {
                    me.tick().await;
                    let now = me.clock.now_ms();
                    // just past the top of the next minute
                    let wait = 60_000 - now.rem_euclid(60_000) + PAST_THE_MINUTE;
                    me.clock.sleep(Duration::from_millis(u64::try_from(wait).unwrap_or(0))).await;
                }
            }))
        };

        Running { main, watchdog, ending, starts, last_tick: self.last_tick.clone() }
    }
}

impl Running {
    /// The term's end: the minutes stop; start timers still sleeping stand down at once; a start
    /// already under way runs to the end, its log line and report included.
    pub async fn close(self) {
        drop(self.main);
        drop(self.watchdog);
        let _ = self.ending.send(true);
        let arming: Vec<(tokio::task::AbortHandle, watch::Receiver<bool>)> =
            lock(&self.starts).drain().map(|(_, a)| (a.task, a.started)).collect();
        for (task, mut started) in arming {
            // its start (and its report) first; then its 5-minute hold on the key goes with the term
            let _ = started.wait_for(|done| *done).await;
            task.abort();
        }
        *lock(&self.last_tick) = None;
    }
}

struct Loop {
    jobs: Arc<Jobs>,
    starts_hook: Arc<dyn Starts>,
    alerts: Arc<Alerts>,
    clock: Clock,
    last_tick: Arc<Mutex<Option<i64>>>,
    tick_started: Arc<Mutex<Option<i64>>>,
    starts: Arc<Mutex<HashMap<String, Arming>>>,
    stand_down: StandDown,
    minute: Option<Minute>,
}

impl Loop {
    /// One minute; a failure is reported ("the minute jobs") and the clock goes on.
    async fn tick(&self) {
        let t0 = self.clock.now_ms();
        *lock(&self.tick_started) = Some(t0);
        // as today, a failure here never costs the minute its jobs
        if let Err(problem) = self.arm_starts().await {
            self.alerts.failed("lining up the exact start", &problem, &[]);
        }
        let out = match &self.minute {
            Some(minute) => {
                let mut task = AbortOnDrop(laravel::task::spawn(minute()));
                match (&mut task.0).await {
                    Ok(out) => out,
                    Err(join) => Err(Problem::error(panic_text(join))),
                }
            }
            None => {
                let jobs = self.jobs.clone();
                let mut task = AbortOnDrop(laravel::task::spawn(async move { jobs.minute().await }));
                match (&mut task.0).await {
                    Ok(out) => Ok(out),
                    Err(join) => Err(Problem::error(panic_text(join))),
                }
            }
        };
        match out {
            Ok(out) => {
                let ms = self.clock.now_ms() - t0;
                // quiet minutes aren't worth a log line; anything that did something (or failed) is
                let busy: Map<String, Value> = out.into_iter().filter(|(_, v)| is_busy(v)).collect();
                if !busy.is_empty() || ms > 5000 {
                    let text = json_text(&Value::Object(busy));
                    tracing::info!("minute {ms} ms {text}");
                }
            }
            Err(problem) => self.alerts.failed("the minute jobs", &problem, &[]),
        }
        *lock(&self.tick_started) = None;
        *lock(&self.last_tick) = Some(self.clock.now_ms());
    }

    /// A timer for each night starting within [`LOOKAHEAD`], one per `{day}@{start_at}`.
    async fn arm_starts(&self) -> Result<(), Problem> {
        let now = self.clock.now_ms().div_euclid(1000);
        let hook = self.starts_hook.clone();
        // in a task of its own, so a panic is a failure like any other
        let mut task = AbortOnDrop(laravel::task::spawn(async move { hook.upcoming(now + LOOKAHEAD).await }));
        let soon = match (&mut task.0).await {
            Ok(r) => r?,
            Err(join) => return Err(Problem::error(panic_text(join))),
        };
        for n in soon {
            let key = format!("{}@{}", n.day, n.start_at);
            let mut starts = lock(&self.starts);
            if starts.contains_key(&key) {
                continue;
            }
            let (done, started) = watch::channel(false);
            let hook = self.starts_hook.clone();
            let alerts = self.alerts.clone();
            let clock = self.clock.clone();
            let stand_down = self.stand_down.clone();
            let map = self.starts.clone();
            let mine = key.clone();
            let night = n.clone();
            let task = laravel::task::spawn(async move {
                // the start itself is never cut short: the term's end waits for it
                let day = night.day.clone();
                let game = night.game.clone();
                let started = laravel::task::spawn(async move { hook.start_on_time(night, stand_down).await }).await;
                match started {
                    Ok(Ok(true)) => tracing::info!("started on time {day} {game}"),
                    Ok(Ok(false)) => {}
                    Ok(Err(problem)) => alerts.failed("starting the game night on time", &problem, std::slice::from_ref(&day)),
                    Err(join) => alerts.failed("starting the game night on time", &Problem::error(panic_text(join)), std::slice::from_ref(&day)),
                }
                let _ = done.send(true);
                clock.sleep(HOLD_KEY).await;
                lock(&map).remove(&mine);
            });
            starts.insert(key, Arming { task: task.abort_handle(), started });
        }
        Ok(())
    }
}

/// `Math.round`: halves go up.
#[must_use]
pub fn js_round(x: f64) -> i64 {
    (x + 0.5).floor() as i64
}
