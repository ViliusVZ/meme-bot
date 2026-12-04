//! Port of `shutdown.ts`, and of `main.ts`'s process edge (the leader's loop, the signals, the
//! stuck clock's restart and the hard exit), which runs here as the server's `leadership` tick:
//! the framework starts the HTTP server and the tick; it has no shutdown signal for app code, so
//! the tick catches SIGTERM and Ctrl+C itself.
//!
//! Shutting down, in this order (blue/green handover depends on it):
//!   1. /health answers 503 from now on, so the proxy sends new requests to the other copy
//!   2. end the leader's term at once, so the other copy takes the gateway and the clock; at most
//!      15 s. Meanwhile wait 3 s, so the proxy's health check has moved traffic away
//!   3. stop the HTTP server: no new requests, finish those in flight (the framework, which does
//!      it on the signal itself; see [`Running::server`])
//!   4. drain background work, up to 20 s
//!   5. (the framework) close the pool, last

use std::sync::{Arc, Mutex};
use std::time::Duration;

use laravel::container::Inject;

use crate::alerts::{Alerts, Problem};
use crate::background::Background;
use crate::clock::Clock;
use crate::jobs::panic_text;
use crate::leadership::{LeadOptions, Leadership, Part, Stop};
use crate::lifecycle::Lifecycle;
use crate::scheduler::OnStall;

pub const TERM_CAP: Duration = Duration::from_secs(15);
pub const PROXY_MOVES: Duration = Duration::from_secs(3);
pub const DRAIN: Duration = Duration::from_secs(20);
/// Whatever hangs at shutdown, we're gone (Docker would kill us at 40 anyway; a self-restart has
/// no Docker to).
pub const HARD_EXIT: Duration = Duration::from_secs(35);

/// What shutdown stops.
pub struct Running {
    /// Ends the leadership loop (its current term, if any).
    pub stop: Stop,
    /// The leadership loop, done once its term has ended.
    pub leading: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Closing it stops taking requests and finishes those in flight. In the server the framework
    /// does that on the signal itself, so there's nothing here ([`Part::none`]).
    pub server: Mutex<Option<Part>>,
}

impl Running {
    #[must_use]
    pub fn new(stop: Stop, leading: tokio::task::JoinHandle<()>, server: Part) -> Self {
        Self { stop, leading: Mutex::new(Some(leading)), server: Mutex::new(Some(server)) }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Steps 1 to 4. A second call (say, SIGINT after SIGTERM) does nothing.
pub async fn shutdown(signal: &str, running: &Running, lifecycle: &Lifecycle, background: &Background, clock: &Clock) {
    if lifecycle.shutting_down() {
        return;
    }
    lifecycle.mark_shutting_down();
    tracing::info!("{signal}: shutting down");
    // the term's end runs on its own: the cap bounds how long we wait for it, not the term itself
    running.stop.request();
    let leading = lock(&running.leading).take();
    let term = async {
        if let Some(mut leading) = leading {
            let _ = clock.timeout(TERM_CAP, &mut leading).await;
        }
    };
    tokio::join!(term, clock.sleep(PROXY_MOVES));
    let server = lock(&running.server).take();
    if let Some(server) = server {
        server.close().await;
    }
    let left = background.drain(DRAIN).await;
    if left > 0 {
        tracing::info!("exiting with {left} background task(s) unfinished");
    }
}

/// Ctrl+C everywhere, SIGTERM on Unix: which one came.
pub async fn signal() -> &'static str {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let Ok(mut term) = signal(SignalKind::terminate()) else {
            let _ = tokio::signal::ctrl_c().await;
            return "SIGINT";
        };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => "SIGINT",
            _ = term.recv() => "SIGTERM",
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
        "SIGINT"
    }
}

/// The hard cap: a plain thread, so it fires even if the runtime is wedged (the process edge, as
/// Node's unref'd `setTimeout`).
fn hard_exit_after(after: Duration) {
    std::thread::spawn(move || {
        std::thread::sleep(after);
        std::process::exit(1);
    });
}

/// The `leadership` tick (server only): lead until a signal or a stuck clock, then shut down in
/// order. `main.ts` after the HTTP server started.
///
/// # Errors
///
/// Never: everything is reported where it happens.
pub async fn run(
    leadership: Inject<Leadership>,
    alerts: Inject<Alerts>,
    lifecycle: Inject<Lifecycle>,
    background: Inject<Background>,
    clock: Inject<Clock>,
) -> laravel::Result<()> {
    let clock: Clock = (*clock).clone();
    // a clock stuck for 5 minutes: say so, then restart ourselves (Docker starts us again)
    let (stuck_tx, mut stuck) = tokio::sync::mpsc::unbounded_channel::<&'static str>();
    let on_stall: OnStall = {
        let alerts = alerts.clone();
        let clock = clock.clone();
        Arc::new(move |mins: i64| {
            let alerts = alerts.clone();
            let clock = clock.clone();
            let stuck_tx = stuck_tx.clone();
            Box::pin(async move {
                alerts.failed(
                    "the clock (minute jobs)",
                    &Problem::text(format!(
                        "one minute's jobs have been stuck for {mins} min, and no game-night or meme job runs while they are. Restarting myself to unstick it."
                    )),
                    &[],
                );
                clock.sleep(Duration::from_secs(2)).await; // the DM goes out first
                let _ = stuck_tx.send("clock stuck");
            })
        })
    };
    // leadership runs until shutdown; should it ever die of a bug, that's reported
    let stop = Stop::default();
    let leading = {
        let leadership = leadership.clone();
        let stop = stop.clone();
        let alerts = alerts.clone();
        laravel::task::spawn(async move {
            let lead = laravel::task::spawn(async move { leadership.lead(LeadOptions { on_stall: Some(on_stall) }, stop).await });
            if let Err(join) = lead.await
                && join.is_panic()
            {
                alerts.failed("something in the background (unhandled)", &Problem::error(panic_text(join)), &[]);
            }
        })
    };
    let running = Running::new(stop, leading, Part::none());
    // run until a signal or a stuck clock; either way, shut down in order (a signal arriving during
    // the "clock stuck" shutdown doesn't cut it short: the steps run to the end)
    let why = tokio::select! {
        why = signal() => why,
        Some(why) = stuck.recv() => why,
    };
    hard_exit_after(HARD_EXIT);
    shutdown(why, &running, &lifecycle, &background, &clock).await;
    if why == "clock stuck" {
        // no signal will stop the server: exit, and Docker starts us again
        std::process::exit(0);
    }
    Ok(())
}
