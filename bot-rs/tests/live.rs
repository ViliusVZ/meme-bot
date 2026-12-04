//! Port of `bot/test/live.test.ts`: live voice (live.rs), driven through presence as the gateway
//! feeds it, on the database: a room's wrap-up happens exactly at its grace period after the last
//! person leaves, and one voice change that fails is reported while the next is still handled.
//! The loop itself is tested in `live_clock.rs`; here the hooks are the app's (rooms and voice
//! stats, WP4).

use std::time::Duration;

use app::alerts::Alerts;
use app::clock::Clock;
use app::live::Live;
use app::presence::Presence;
use app::testing::{ClockMode, Harness, Options, Scenario, Stub, lobby_only, no_voice_state};
use laravel::db;

/// Tuesday 21:00 in Vilnius: no game night.
const START: &str = "2026-11-10T19:00:00Z";

/// Let the database work already started finish on the real clock, before time jumps again.
async fn settle() {
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
}

async fn tick(s: &Scenario, ms: u64) {
    s.advance(Duration::from_millis(ms)).await;
}

fn moves(s: &Scenario, channel: &str) -> usize {
    s.calls().iter().filter(|c| c.method == "PATCH" && c.path == format!("/channels/{channel}")).count()
}

async fn archived_at(id: &str) -> laravel::Result<Option<i64>> {
    Ok(db::query!("SELECT archived_at FROM rooms WHERE channel_id = {id}").select_as::<Option<i64>>().await?.into_iter().next().flatten())
}

fn states(list: &[(&str, &str)]) -> Vec<(String, Option<String>)> {
    list.iter().map(|(u, c)| ((*u).to_owned(), Some((*c).to_owned()))).collect()
}

#[test]
fn live() {
    let options = Options {
        tables: vec!["lobby_prompts", "ready_rooms", "sessions", "voice_segments", "rooms"],
        discord: Some(Stub { first_id: 60000, routes: vec![no_voice_state(), lobby_only()], ..Stub::default() }),
        clock: ClockMode::Test,
        ..Options::default()
    };
    Harness::run("live.test.json", options, async |h| {
        h.scenario("a room is wrapped up exactly 15 minutes after the last person leaves it", async |s| {
            let presence = s.service::<Presence>().await;
            s.set_time(START).await;
            let clock = s.service::<Clock>().await;
            let now = clock.now_sec();
            let (created, seen) = (now - 600, now - 60);
            db::query!("INSERT INTO rooms (channel_id, game, created_at, last_seen) VALUES ('r1', 'R.E.P.O.', {created}, {seen})").insert().await?;
            presence.snapshot(&[]);
            let w = s.service::<Live>().await.watch();
            presence.snapshot(&states(&[("a", "r1")]));
            settle().await;
            tick(s, 1000).await;
            let left = clock.now_sec();
            presence.update("a", None);
            settle().await;
            tick(s, 15 * 60_000 - 100).await; // 14:59.9 after the leave
            settle().await;
            assert_eq!(archived_at("r1").await?, None);
            assert_eq!(moves(s, "r1"), 0);
            tick(s, 700).await; // 15:00.6 (the timer aims half a second past the grace, so it's never early)
            settle().await;
            assert_eq!(archived_at("r1").await?, Some(left + 15 * 60));
            assert_eq!(moves(s, "r1"), 1);
            w.close().await;
            Ok(())
        })
        .await;

        h.scenario("a voice change that fails is reported, and the next one is still handled", async |s| {
            let presence = s.service::<Presence>().await;
            let alerts = s.service::<Alerts>().await;
            s.set_time(START).await;
            alerts.set_owner(Some("owner".into())); // ALERT_USER_ID
            // the first segment written fails once, as a database hiccup would
            db::query!("CREATE SEQUENCE IF NOT EXISTS qa_once").statement().await?;
            db::query!("CREATE OR REPLACE FUNCTION qa_fail_once() RETURNS trigger AS $$ BEGIN IF nextval('qa_once') = 1 THEN RAISE EXCEPTION 'boom'; END IF; RETURN NEW; END $$ LANGUAGE plpgsql").statement().await?;
            db::query!("CREATE TRIGGER qa_fail_once BEFORE INSERT ON voice_segments FOR EACH ROW EXECUTE FUNCTION qa_fail_once()").statement().await?;
            presence.snapshot(&[]);
            let w = s.service::<Live>().await.watch();
            presence.snapshot(&states(&[("b", "lobby")])); // fails
            presence.update("c", Some("lobby")); // still handled
            settle().await;
            tick(s, 1000).await;
            settle().await;
            w.close().await;
            alerts.settle().await;
            db::query!("DROP TRIGGER IF EXISTS qa_fail_once ON voice_segments").statement().await?;
            db::query!("DROP FUNCTION IF EXISTS qa_fail_once()").statement().await?;
            db::query!("DROP SEQUENCE IF EXISTS qa_once").statement().await?;
            let dms = s
                .calls()
                .iter()
                .filter(|c| c.method == "POST" && c.path.starts_with("/channels/") && c.path.ends_with("/messages") && c.path.matches('/').count() == 3)
                .filter(|c| app::json::json_text(c.body.as_ref().unwrap_or(&serde_json::Value::Null)).contains("live voice"))
                .count();
            assert_eq!(dms, 1);
            let mut seen = db::query!("SELECT user_id FROM voice_segments").select_as::<String>().await?;
            seen.sort();
            assert_eq!(seen, ["b", "c"]); // b's segment on the next change, c's on its own
            Ok(())
        })
        .await;
    });
}
