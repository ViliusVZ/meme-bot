//! Port of `bot/test/resilience.test.ts`: the leader's clock notices when it's stuck (and /health
//! shows how it's ticking), and the bot's database connections give up on a stuck query instead of
//! hanging the job behind it. The clock tests drive the ticker's time themselves (TestClock).

mod runtime_support;

use std::sync::Arc;
use std::time::Duration;

use app::clock::{Clock, parse_ms};
use app::lifecycle::Lifecycle;
use app::scheduler::{Minute, OnStall, Ticker, TickerOptions};
use app::testing::{ClockMode, Harness, Options};
use laravel::db;
use runtime_support::{Notes, flush};
use laravel::testing::prelude::*;
use serde_json::Map;

/// Check again every 50 ms on the real clock (the ticker's work is real database work), for up to a second.
async fn wait_for(check: impl Fn() -> bool) {
    for _ in 0..20 {
        if check() {
            return;
        }
        flush().await;
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(check());
}

#[test]
fn resilience() {
    let options = Options { clock: ClockMode::Test, ..Options::default() };
    Harness::run("resilience.test.json", options, async |h| {
        h.scenario("the clock says how long since its last minute, and nothing once it stops", async |s| {
            s.set_time("2026-11-09T17:00:30Z").await;
            let ticker = s.service::<Ticker>().await;
            let clock = (*s.service::<Clock>().await).clone();
            let minutes: Notes<i64> = Notes::default();
            let m = minutes.clone();
            let minute: Minute = Arc::new(move || {
                m.push(clock.now_ms());
                Box::pin(std::future::ready(Ok(Map::new())))
            });
            let running = ticker.run(TickerOptions { minute: Some(minute), on_stall: None });
            wait_for(|| minutes.len() == 1).await; // catches up at once
            assert_eq!(ticker.since_tick(), Some(0));
            s.advance(Duration::from_millis(20_000)).await;
            assert_eq!(ticker.since_tick(), Some(20));
            // exactly to the next minute's wake-up (17:01:00 + 50 ms) and no further
            s.advance(Duration::from_millis(10_050)).await;
            wait_for(|| minutes.len() == 2).await;
            assert!(minutes.get()[1] >= parse_ms("2026-11-09T17:01:00Z"));
            assert_eq!(ticker.since_tick(), Some(0));
            s.service::<Lifecycle>().await.set_leader(true);
            let health = s.app.get("/health").await;
            let body = health.json();
            assert_eq!((&body["ok"], &body["leader"], &body["version"]), (&serde_json::json!(true), &serde_json::json!(true), &serde_json::json!("dev")));
            assert!(body["clock"].is_number(), "{body}");
            running.close().await;
            assert_eq!(ticker.since_tick(), None); // a follower has no clock
            Ok(())
        })
        .await;

        h.scenario("a minute stuck for 5 minutes is reported once, so the bot can restart itself", async |s| {
            s.set_time("2026-11-09T17:00:30Z").await;
            let ticker = s.service::<Ticker>().await;
            let (release, released) = tokio::sync::watch::channel(false);
            let stalls: Notes<i64> = Notes::default();
            let st = stalls.clone();
            let on_stall: OnStall = Arc::new(move |mins| {
                st.push(mins);
                Box::pin(async {})
            });
            let minute: Minute = Arc::new(move || {
                let mut released = released.clone();
                Box::pin(async move {
                    let _ = released.wait_for(|r| *r).await;
                    Ok(Map::new())
                })
            });
            let running = ticker.run(TickerOptions { minute: Some(minute), on_stall: Some(on_stall) });
            flush().await;
            s.advance(Duration::from_secs(4 * 60)).await;
            assert_eq!(stalls.get(), Vec::<i64>::new());
            assert_eq!(ticker.since_tick(), Some(240)); // /health shows it falling behind
            s.advance(Duration::from_secs(90)).await;
            assert_eq!(stalls.get(), vec![5]);
            s.advance(Duration::from_secs(10 * 60)).await;
            assert_eq!(stalls.get(), vec![5]); // once
            let _ = release.send(true);
            running.close().await;
            Ok(())
        })
        .await;

        h.scenario("a query stuck on a lock gives up after 30 s instead of hanging its job", async |_| {
            // the app's own pool, as every job uses it
            let r = db::query!("SELECT current_setting('statement_timeout') AS st, current_setting('idle_in_transaction_session_timeout') AS idle").select_one().await?.unwrap();
            let got: (String, String) = (r.try_get("st")?, r.try_get("idle")?);
            assert_eq!(got, ("30s".into(), "1min".into()));
            Ok(())
        })
        .await;
    });
}
