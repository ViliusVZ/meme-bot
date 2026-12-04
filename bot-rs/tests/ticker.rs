//! Port of `bot/test/ticker.test.ts` (no recording: stand-ins, no Discord, no database): the
//! leader's clock under TestClock. It never fires early, never overlaps a slow minute, catches up
//! once at start, and its watchdog reports once at 5 minutes. Scenario names are the Node `it()`s,
//! under `describe("the ticker (TestClock)")`.

mod runtime_support;

use std::sync::Arc;
use std::time::Duration;

use app::alerts::{Alerts, Problem};
use app::clock::{Clock, iso, parse_ms};
use app::jobs::Jobs;
use app::scheduler::{Minute, OnStall, StandDown, Starts, Ticker, TickerOptions, Upcoming};
use app::testing::logs::Logs;
use async_trait::async_trait;
use runtime_support::{Notes, app_at, failed, flush, messages};
use serde_json::Map;

const START: &str = "2026-11-09T17:00:30Z";

type StartFn = Arc<dyn Fn(Upcoming, StandDown) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<bool, Problem>> + Send>> + Send + Sync>;

/// Stand-in nights: `soon` are the nights about to start, `started` notes their timers.
struct Stand {
    soon: Vec<Upcoming>,
    start: Option<StartFn>,
    upcoming_dies: bool,
    started: Notes<String>,
}

#[async_trait]
impl Starts for Stand {
    async fn upcoming(&self, _until: i64) -> Result<Vec<Upcoming>, Problem> {
        assert!(!self.upcoming_dies, "a bug");
        Ok(self.soon.clone())
    }

    async fn start_on_time(&self, night: Upcoming, stand_down: StandDown) -> Result<bool, Problem> {
        match &self.start {
            Some(f) => f(night, stand_down).await,
            None => {
                self.started.push(night.day);
                Ok(true)
            }
        }
    }
}

fn stand(soon: Vec<Upcoming>) -> Stand {
    Stand { soon, start: None, upcoming_dies: false, started: Notes::default() }
}

async fn ticker(app: &laravel::Application, starts: Arc<Stand>) -> Ticker {
    let alerts: Arc<Alerts> = app.resolve::<Alerts>().await.into();
    let jobs: Arc<Jobs> = app.resolve::<Jobs>().await.into();
    let clock: Clock = (*app.resolve::<Clock>().await).clone();
    Ticker::new(jobs, starts, alerts, clock)
}

fn minute<F, Fut>(f: F) -> Option<Minute>
where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Result<Map<String, serde_json::Value>, Problem>> + Send + 'static,
{
    Some(Arc::new(move || Box::pin(f())))
}

fn night(day: &str, after: i64, game: &str) -> Upcoming {
    Upcoming { day: day.into(), start_at: parse_ms(START) / 1000 + after, game: game.into() }
}

/// "catches up once at start, then runs just past the top of every minute, never early"
#[tokio::test]
async fn catches_up_once_at_start_then_runs_just_past_the_top_of_every_minute_never_early() {
    let (app, test) = app_at(START);
    app.scope(async || {
        let t = ticker(&app, Arc::new(stand(vec![]))).await;
        let clock = (*app.resolve::<Clock>().await).clone();
        let runs: Notes<i64> = Notes::default();
        let r = runs.clone();
        let running = t.run(TickerOptions { minute: minute(move || { r.push(clock.now_ms()); std::future::ready(Ok(Map::new())) }), on_stall: None });
        flush().await;
        assert_eq!(runs.get(), vec![parse_ms(START)]); // the catch-up, at once
        assert_eq!(t.since_tick(), Some(0));
        test.set_iso("2026-11-09T17:01:00.049Z").await;
        assert_eq!(runs.len(), 1); // not before the minute has turned (and 50 ms more)
        assert_eq!(t.since_tick(), Some(30));
        test.set_iso("2026-11-09T17:01:00.050Z").await;
        test.set_iso("2026-11-09T17:03:30Z").await;
        assert_eq!(
            runs.get()[1..].iter().map(|t| iso(*t)).collect::<Vec<_>>(),
            ["2026-11-09T17:01:00.050Z", "2026-11-09T17:02:00.050Z", "2026-11-09T17:03:00.050Z"]
        );
        running.close().await;
        assert_eq!(t.since_tick(), None); // a follower has no clock
    })
    .await;
}

/// "a slow minute is never overlapped: the next one waits for it, then for the next top of the minute"
#[tokio::test]
async fn a_slow_minute_is_never_overlapped() {
    let (app, test) = app_at(START);
    app.scope(async || {
        let t = ticker(&app, Arc::new(stand(vec![]))).await;
        let clock = (*app.resolve::<Clock>().await).clone();
        let runs: Notes<i64> = Notes::default();
        let busy = Arc::new(std::sync::atomic::AtomicI64::new(0));
        let most = Arc::new(std::sync::atomic::AtomicI64::new(0));
        let (r, b, m) = (runs.clone(), busy.clone(), most.clone());
        let running = t.run(TickerOptions {
            minute: minute(move || {
                let (clock, r, b, m) = (clock.clone(), r.clone(), b.clone(), m.clone());
                async move {
                    r.push(clock.now_ms());
                    let n = b.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                    m.fetch_max(n, std::sync::atomic::Ordering::SeqCst);
                    if r.len() == 1 {
                        clock.sleep(Duration::from_secs(150)).await; // the first one takes 2½ minutes
                    }
                    b.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                    Ok(Map::new())
                }
            }),
            on_stall: None,
        });
        flush().await;
        test.set_iso("2026-11-09T17:02:59Z").await;
        assert_eq!(runs.len(), 1); // still the first
        assert_eq!(t.since_tick(), Some(149)); // falling behind, as /health shows
        test.set_iso("2026-11-09T17:04:30Z").await;
        assert_eq!(runs.get().iter().map(|t| iso(*t)).collect::<Vec<_>>(), ["2026-11-09T17:00:30.000Z", "2026-11-09T17:04:00.050Z"]);
        assert_eq!(most.load(std::sync::atomic::Ordering::SeqCst), 1);
        running.close().await;
    })
    .await;
}

/// "a minute stuck for 5 minutes is reported once"
#[tokio::test]
async fn a_minute_stuck_for_5_minutes_is_reported_once() {
    let (app, test) = app_at(START);
    app.scope(async || {
        let t = ticker(&app, Arc::new(stand(vec![]))).await;
        let stalls: Notes<i64> = Notes::default();
        let s = stalls.clone();
        let on_stall: OnStall = Arc::new(move |mins| {
            s.push(mins);
            Box::pin(async {})
        });
        let running = t.run(TickerOptions { minute: minute(|| std::future::pending()), on_stall: Some(on_stall) });
        flush().await;
        test.advance(Duration::from_secs(4 * 60)).await;
        assert_eq!(stalls.get(), Vec::<i64>::new());
        test.advance(Duration::from_secs(59)).await;
        assert_eq!(stalls.get(), Vec::<i64>::new()); // the watchdog looks every 30 s: 4:30 is its last look before 5 minutes
        test.advance(Duration::from_secs(31)).await;
        assert_eq!(stalls.get(), vec![5]);
        test.advance(Duration::from_secs(20 * 60)).await;
        assert_eq!(stalls.get(), vec![5]); // once
        running.close().await;
    })
    .await;
}

/// "a minute that dies is reported, and the next minute still runs"
#[tokio::test]
async fn a_minute_that_dies_is_reported_and_the_next_minute_still_runs() {
    let (app, test) = app_at(START);
    let logs = Logs::default();
    let _guard = logs.capture();
    app.scope(async || {
        let t = ticker(&app, Arc::new(stand(vec![]))).await;
        let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let r = runs.clone();
        let running = t.run(TickerOptions {
            minute: minute(move || {
                let n = r.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                async move {
                    assert!(n != 1, "a bug");
                    Ok(Map::new())
                }
            }),
            on_stall: None,
        });
        flush().await;
        test.advance(Duration::from_secs(60)).await;
        assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert_eq!(failed(&logs), ["the minute jobs"]);
        running.close().await;
    })
    .await;
}

/// "a night about to start gets one timer, however many minutes see it coming"
#[tokio::test]
async fn a_night_about_to_start_gets_one_timer_however_many_minutes_see_it_coming() {
    let (app, test) = app_at(START);
    app.scope(async || {
        let s = Arc::new(stand(vec![night("2026-11-09", 100, "R.E.P.O.")]));
        let t = ticker(&app, s.clone()).await;
        let running = t.run(TickerOptions { minute: minute(|| std::future::ready(Ok(Map::new()))), on_stall: None });
        flush().await;
        test.advance(Duration::from_secs(3 * 60)).await; // four minutes have seen it (the catch-up and three more)
        assert_eq!(s.started.get(), ["2026-11-09"]);
        running.close().await;
    })
    .await;
}

/// "a start already under way when the term ends finishes, and says so; a sleeping one stands down at once"
#[tokio::test]
async fn a_start_already_under_way_when_the_term_ends_finishes_and_says_so_a_sleeping_one_stands_down_at_once() {
    let (app, test) = app_at(START);
    let logs = Logs::default();
    let _guard = logs.capture();
    app.scope(async || {
        let clock = (*app.resolve::<Clock>().await).clone();
        let start: StartFn = Arc::new(move |n: Upcoming, stop: StandDown| {
            let clock = clock.clone();
            Box::pin(async move {
                if n.day == "2026-11-09" {
                    clock.sleep(Duration::from_secs(5)).await; // under way: its moves and ping take 5 s
                    Ok(true)
                } else {
                    stop.requested().await; // still sleeping
                    Ok(false)
                }
            })
        });
        let s = Arc::new(Stand {
            soon: vec![night("2026-11-09", 5, "R.E.P.O."), night("2026-11-10", 100, "Peak")],
            start: Some(start),
            upcoming_dies: false,
            started: Notes::default(),
        });
        let t = ticker(&app, s).await;
        let running = t.run(TickerOptions { minute: minute(|| std::future::ready(Ok(Map::new()))), on_stall: None });
        flush().await;
        test.advance(Duration::from_secs(1)).await;
        let ending = laravel::task::spawn(running.close());
        test.advance(Duration::from_secs(5)).await; // the one under way finishes; nothing waits for the sleeping one
        ending.await.unwrap();
        let said: Vec<String> = messages(&logs).into_iter().filter(|l| l.starts_with("started on time")).collect();
        assert_eq!(said, ["started on time 2026-11-09 R.E.P.O."]);
    })
    .await;
}

/// "lining up the starts dying (a bug) is reported, and the minute's jobs still run"
#[tokio::test]
async fn lining_up_the_starts_dying_is_reported_and_the_minutes_jobs_still_run() {
    let (app, _test) = app_at(START);
    let logs = Logs::default();
    let _guard = logs.capture();
    app.scope(async || {
        let s = Arc::new(Stand { soon: vec![], start: None, upcoming_dies: true, started: Notes::default() });
        let t = ticker(&app, s).await;
        let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let r = runs.clone();
        let running = t.run(TickerOptions {
            minute: minute(move || {
                r.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                std::future::ready(Ok(Map::new()))
            }),
            on_stall: None,
        });
        flush().await;
        assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(failed(&logs), ["lining up the exact start"]);
        running.close().await;
    })
    .await;
}
