//! Port of `bot/test/time-driven.test.ts`: time-driven behaviour under the test clock, on the real
//! services and database. WP4's part is the 03:00 sweep's once-a-night claim (also across a
//! restart). The other scenarios belong to WP1 (alerts), WP2 (gateway, the minute's runner), WP3
//! (Reddit, meme-shame), WP5 (starts, private copies) and WP6 (the Lobby question); the first
//! one's play count (`games` isn't emptied here) is stood in.

use app::cleanup::Cleanup;
use app::clock::Clock;
use app::config::AppConfig;
use app::discord::DiscordApi;
use app::localtime::LocalTime;
use app::nights::Nights;
use app::testing::{ClockMode, Harness, Options, Reply, Stub, lobby_only, no_voice_state};
use laravel::db;
use serde_json::{Map, json};

async fn claims() -> laravel::Result<Vec<String>> {
    db::query!("SELECT period FROM recaps WHERE period LIKE 'cleanup%'").select_as::<String>().await
}

#[test]
fn time_driven() {
    let options = Options {
        // (every table these tests write but games, whose seeded list the services read)
        tables: vec!["lobby_prompts", "game_nights", "panels", "settings", "recaps", "rooms", "voice_segments", "votes", "memes"],
        discord: Some(Stub { first_id: 90000, routes: vec![no_voice_state(), lobby_only()], ..Stub::default() }),
        clock: ClockMode::Test,
        ..Options::default()
    };
    Harness::run("time-driven.test.json", options, async |h| {
        h.stand_in("a night starts on the exact second: its room 10 s early, the ping on the dot", "WP5: game night starts", async |_| {
            // the start counted a play
            db::query!("UPDATE games SET plays = plays + 1 WHERE name = 'R.E.P.O.'::citext").update().await?;
            Ok(())
        })
        .await;
        h.not_ported("two of us in the Lobby: the question comes after 30 s, not before", "WP6: spontaneous play");
        h.not_ported("a private copy follows its card for 14 minutes after the last tap, then it's let go", "WP5: private copies");
        h.not_ported("the same problem within 3 hours is counted, not re-sent; after 3 hours it's sent with the count", "WP1: alerts");
        h.not_ported("Reddit is fetched again 6 hours after the last good refill, and not before", "WP3: reddit");
        h.not_ported("the gateway down for 5 minutes is worth one DM, not before, and once", "WP2: gateway");

        h.scenario("the 03:00 sweep runs once a night: not at 02:59, once at 03:00, not again, not after a restart", async |s| {
            s.answer_with(|c| (c.method == "GET" && c.path.starts_with("/channels/gn/messages")).then(|| Reply::json(json!([]))));
            let cleanup = s.service::<Cleanup>().await;
            s.set_time("2026-11-11T00:59:00Z").await; // 02:59 in Vilnius
            assert_eq!(cleanup.nightly().await?, Map::new());
            s.set_time("2026-11-11T01:00:00Z").await; // 03:00
            let mut swept = Map::new();
            swept.insert("deleted".into(), json!(0));
            swept.insert("kept".into(), json!(0));
            assert_eq!(cleanup.nightly().await?, swept);
            assert_eq!(claims().await?.len(), 1);
            s.set_time("2026-11-11T01:01:00Z").await;
            assert_eq!(cleanup.nightly().await?, Map::new());
            // a restart: the service built again from scratch; the night's claim is in the database
            let fresh = Cleanup::new(
                (*s.service::<AppConfig>().await).clone(),
                s.service::<dyn DiscordApi>().await.into(),
                s.service::<Nights>().await.into(),
                (*s.service::<LocalTime>().await).clone(),
                (*s.service::<Clock>().await).clone(),
            );
            assert_eq!(fresh.nightly().await?, Map::new());
            assert_eq!(claims().await?.len(), 1);
            Ok(())
        })
        .await;

        h.not_ported("the 19:00 meme-shame call-out runs once a day: not at 18:59, once at 19:00, not again, not after a restart", "WP3: meme-shame");
        h.not_ported("a job that hangs is cut off after 60 s and reported once; the jobs after it still run", "WP2: the minute's runner (with WP3's jobs)");
        h.not_ported("alerts: the window is 3 hours, not 2: the same problem at 2 h is still only counted", "WP1: alerts");
        h.not_ported("the gateway down for 5 minutes: the DM itself goes out at 5 minutes, and only once", "WP2: gateway");
        h.not_ported("the 19:00 call-out with a real slacker: posted once at 19:00, not again, not after a restart", "WP3: meme-shame");
    });
}
