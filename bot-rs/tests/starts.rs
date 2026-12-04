//! Port of `bot/test/starts.test.ts` (WP5, on WP2's clock): a start timer interrupted while it
//! sleeps claims nothing (the next leader arms its own); interrupted once it has claimed the start,
//! it finishes: the ping goes out and the night is counted as played.

use std::sync::Arc;
use std::time::{Duration, Instant};

use app::scheduler::{Running, Ticker, TickerOptions};
use app::testing::{ClockMode, Harness, Options, Scenario, Stub, lobby_only, no_voice_state};
use laravel::db;
use serde_json::Map;

const DAY: &str = "2026-11-10";

async fn sql(text: &str) -> laravel::Result<()> {
    db::default_connection()?.query(sqlx::AssertSqlSafe(text.to_owned())).statement().await?;
    Ok(())
}

fn pings(s: &Scenario) -> usize {
    s.calls().iter().filter(|c| c.method == "POST" && c.path == "/channels/gn/messages").count()
}

async fn night(s: &Scenario, starts_in: i64) -> laravel::Result<()> {
    // (games isn't emptied between this file's tests: each sets its own row)
    db::query!("INSERT INTO games (name, emoji, added_at, plays) VALUES ('R.E.P.O.', '📦', '2026-11-03', 2) ON CONFLICT (name) DO UPDATE SET plays = 2").insert().await?;
    let start = s.service::<app::clock::Clock>().await.now_sec() + starts_in;
    db::query!("INSERT INTO game_nights (day, stage, game, start_at, message_id) VALUES ({DAY}, 'set', 'R.E.P.O.', {start}, 'card')").insert().await?;
    Ok(())
}

/// The leader's clock, in its own task; returned once its first minute has lined up the starts.
async fn clock(s: &Scenario) -> Running {
    let ticker = s.service::<Ticker>().await;
    let (armed, is_armed) = tokio::sync::oneshot::channel::<()>();
    let armed = Arc::new(std::sync::Mutex::new(Some(armed)));
    let minute: app::scheduler::Minute = Arc::new(move || {
        if let Some(tx) = armed.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
            let _ = tx.send(());
        }
        Box::pin(async { Ok(Map::new()) })
    });
    let running = ticker.run(TickerOptions { minute: Some(minute), on_stall: None });
    let _ = is_armed.await;
    running
}

async fn reminded() -> laravel::Result<bool> {
    Ok(db::query!("SELECT reminded FROM game_nights").select_as::<bool>().await?.into_iter().next().unwrap_or(false))
}

#[test]
fn starts() {
    let options = Options {
        tables: vec!["lobby_prompts", "sessions", "night_attendance", "voice_segments", "rooms", "game_nights"],
        discord: Some(Stub { first_id: 50000, routes: vec![no_voice_state(), lobby_only()], ..Stub::default() }),
        clock: ClockMode::At("2026-11-10T19:00:00Z"), // Tuesday 21:00 in Vilnius
        ..Options::default()
    };
    Harness::run("starts.test.json", options, async |h| {
        h.scenario("a start timer stopped while it sleeps claims nothing", async |s| {
            night(s, 11).await?; // the room opens in a second
            let c = clock(s).await;
            let t0 = Instant::now();
            c.close().await;
            assert!(t0.elapsed() < Duration::from_millis(500)); // it doesn't wait for the night
            tokio::time::sleep(Duration::from_secs(2)).await; // past the room's opening: no timer is left to open it
            assert!(!reminded().await?);
            assert_eq!(pings(s), 0);
            Ok(())
        })
        .await;

        h.scenario("a start timer stopped once it has claimed the start finishes it", async |s| {
            night(s, 1).await?; // the room opens now, the ping is in a second
            let schema = db::query!("SELECT current_schema()::text").select_as::<String>().await?.into_iter().next().unwrap_or_default();
            sql("CREATE OR REPLACE FUNCTION qa_hold() RETURNS trigger AS $$ BEGIN PERFORM set_config('application_name', 'qa_hold ' || current_schema(), true); PERFORM pg_sleep(0.3); RETURN NEW; END $$ LANGUAGE plpgsql").await?;
            sql("CREATE TRIGGER qa_hold BEFORE UPDATE ON game_nights FOR EACH ROW WHEN (NEW.reminded AND NOT OLD.reminded) EXECUTE FUNCTION qa_hold()").await?;
            let held = async {
                let c = clock(s).await;
                let app_name = format!("qa_hold {schema}");
                let mut i = 0;
                loop {
                    let n = db::query!("SELECT count(*)::int FROM pg_stat_activity WHERE wait_event = 'PgSleep' AND application_name = {app_name} AND query ILIKE '%game_nights%'").scalar::<i32>().await?;
                    if n.unwrap_or(0) > 0 {
                        break;
                    }
                    if i > 300 {
                        c.close().await;
                        return Err(laravel::Error::msg("the claim never ran"));
                    }
                    i += 1;
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                c.close().await; // while the claim is in the database
                Ok::<(), laravel::Error>(())
            }
            .await;
            sql("DROP TRIGGER IF EXISTS qa_hold ON game_nights").await?;
            sql("DROP FUNCTION IF EXISTS qa_hold() CASCADE").await?;
            held?;
            assert!(reminded().await?);
            assert_eq!(pings(s), 1);
            let plays = db::query!("SELECT plays FROM games WHERE name = 'R.E.P.O.'::citext").select_as::<i32>().await?;
            assert_eq!(plays, [3]);
            Ok(())
        })
        .await;
    });
}
