//! Port of `bot/test/shutdown.test.ts` (no recording): shutdown runs its steps in order: /health
//! says 503 first; the leader's term ends at once (given at most 15 s), with at least 3 s for the
//! proxy to move traffic; then the server stops; then background work gets its 20 s. Under
//! TestClock, with stand-ins for each part. And the complete app builds.

mod runtime_support;

use std::sync::Arc;
use std::time::Duration;

use app::background::Background;
use app::clock::{Clock, parse_ms};
use app::leadership::{Leadership, Part, Stop};
use app::lifecycle::Lifecycle;
use app::shutdown::{Running, shutdown};
use runtime_support::{Notes, app_at, flush};

const T0: &str = "2026-11-10T19:00:00Z";

/// Notes each step with the seconds since T0.
#[derive(Clone)]
struct Log {
    notes: Notes<String>,
    clock: Clock,
}

impl Log {
    fn note(&self, s: &str) {
        self.notes.push(format!("{}s {s}", (self.clock.now_ms() - parse_ms(T0)) / 1000));
    }
}

/// Advance the clock a second at a time until `task` is done (or `limit` seconds pass).
async fn run_out<T>(test: &app::clock::TestClock, task: &tokio::task::JoinHandle<T>, limit: u32) {
    for _ in 0..limit {
        if task.is_finished() {
            break;
        }
        flush().await;
        test.advance(Duration::from_secs(1)).await;
    }
    flush().await;
}

struct Parts {
    log: Log,
    lifecycle: Arc<Lifecycle>,
    background: Arc<Background>,
    clock: Clock,
}

async fn parts(app: &laravel::Application) -> Parts {
    let clock = (*app.resolve::<Clock>().await).clone();
    Parts {
        log: Log { notes: Notes::default(), clock: clock.clone() },
        lifecycle: app.resolve::<Lifecycle>().await.into(),
        background: app.resolve::<Background>().await.into(),
        clock,
    }
}

fn server(log: &Log) -> Part {
    let log = log.clone();
    Part::new(move || async move { log.note("server stopped") })
}

fn down(p: &Parts, signal: &'static str, running: &Arc<Running>) -> tokio::task::JoinHandle<()> {
    let (running, lifecycle, background, clock, log) = (running.clone(), p.lifecycle.clone(), p.background.clone(), p.clock.clone(), p.log.clone());
    laravel::task::spawn(async move {
        shutdown(signal, &running, &lifecycle, &background, &clock).await;
        log.note("shutdown done");
    })
}

/// "shutdown (TestClock) > 503 first; the term ends; 3 s for the proxy; the server stops; background gets 20 s"
#[tokio::test]
async fn shutdown_503_first_the_term_ends_3_s_for_the_proxy_the_server_stops_background_gets_20_s() {
    let (app, test) = app_at(T0);
    app.scope(async || {
        let p = parts(&app).await;
        // a term that takes a second to end; a server; a background task that needs 10 s more
        let stop = Stop::default();
        let leading = {
            let (stop, clock, log) = (stop.clone(), p.clock.clone(), p.log.clone());
            laravel::task::spawn(async move {
                stop.wait().await;
                clock.sleep(Duration::from_secs(1)).await;
                log.note("term ended");
            })
        };
        let running = Arc::new(Running::new(stop, leading, server(&p.log)));
        {
            let (clock, log) = (p.clock.clone(), p.log.clone());
            p.background.run("a test task", async move {
                clock.sleep(Duration::from_secs(10)).await;
                log.note("background done");
                Ok::<(), app::alerts::Problem>(())
            });
        }
        flush().await;
        let task = down(&p, "SIGTERM", &running);
        flush().await;
        assert!(p.lifecycle.shutting_down()); // /health says 503 before anything else
        run_out(&test, &task, 60).await;
        assert_eq!(p.log.notes.get(), ["1s term ended", "3s server stopped", "10s background done", "10s shutdown done"]);
    })
    .await;
}

/// "shutdown (TestClock) > a term that won't end is given 15 s; background work still unfinished at 20 s is interrupted"
#[tokio::test]
async fn shutdown_a_term_that_wont_end_is_given_15_s_background_work_still_unfinished_at_20_s_is_interrupted() {
    let (app, test) = app_at(T0);
    app.scope(async || {
        let p = parts(&app).await;
        let leading = laravel::task::spawn(std::future::pending::<()>());
        let running = Arc::new(Running::new(Stop::default(), leading, server(&p.log)));
        {
            let (clock, log) = (p.clock.clone(), p.log.clone());
            p.background.run("a stuck task", async move {
                clock.sleep(Duration::from_secs(3600)).await;
                log.note("background done");
                Ok::<(), app::alerts::Problem>(())
            });
        }
        flush().await;
        let task = down(&p, "SIGTERM", &running);
        run_out(&test, &task, 120).await;
        assert_eq!(p.log.notes.get(), ["15s server stopped", "35s shutdown done"]);
        assert_eq!(p.background.in_flight(), 0);
    })
    .await;
}

/// "shutdown (TestClock) > a second signal changes nothing"
#[tokio::test]
async fn shutdown_a_second_signal_changes_nothing() {
    let (app, test) = app_at(T0);
    app.scope(async || {
        let p = parts(&app).await;
        let stop = Stop::default();
        let leading = {
            let stop = stop.clone();
            laravel::task::spawn(async move { stop.wait().await })
        };
        let running = Arc::new(Running::new(stop, leading, server(&p.log)));
        let first = {
            let (running, lifecycle, background, clock) = (running.clone(), p.lifecycle.clone(), p.background.clone(), p.clock.clone());
            laravel::task::spawn(async move { shutdown("SIGTERM", &running, &lifecycle, &background, &clock).await })
        };
        flush().await;
        shutdown("SIGINT", &running, &p.lifecycle, &p.background, &p.clock).await;
        run_out(&test, &first, 60).await;
        assert_eq!(p.log.notes.get(), ["3s server stopped"]);
    })
    .await;
}

/// "the app's layer > builds complete with test config (no missing or circular dependency)"
#[tokio::test]
async fn the_apps_layer_builds_complete_with_test_config() {
    let app = app::testing::create();
    app.scope(async || {
        // every runtime-core service, and the leader's tick's arguments, resolve
        let _ = app.resolve::<Leadership>().await;
        let _ = app.resolve::<app::gateway::Gateway>().await;
        let _ = app.resolve::<app::scheduler::Ticker>().await;
        let _ = app.resolve::<app::live::Live>().await;
        let jobs = app.resolve::<app::jobs::Jobs>().await;
        // every package's jobs, each one known to the minute's order
        let names = jobs.names();
        assert!(names.contains(&"gateway") && names.contains(&"meme"), "{names:?}");
        assert!(names.iter().all(|n| app::jobs::ORDER.contains(n)), "{names:?}");
    })
    .await;
}

/// "shutdown run uninterruptibly (TestClock) > as main runs it on a stuck clock, a term that won't end still gets only 15 s"
#[tokio::test]
async fn shutdown_run_uninterruptibly_as_main_runs_it_on_a_stuck_clock_a_term_that_wont_end_still_gets_only_15_s() {
    let (app, test) = app_at(T0);
    app.scope(async || {
        let p = parts(&app).await;
        let leading = laravel::task::spawn(std::future::pending::<()>());
        let running = Arc::new(Running::new(Stop::default(), leading, server(&p.log)));
        let task = down(&p, "clock stuck", &running);
        run_out(&test, &task, 120).await;
        assert_eq!(p.log.notes.get(), ["15s server stopped", "15s shutdown done"]);
    })
    .await;
}
