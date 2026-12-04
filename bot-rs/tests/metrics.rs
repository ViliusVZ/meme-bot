//! Port of `bot/test/metrics.test.ts`: jobs, Discord calls, alerts and background work are
//! counted, and OTLP_URL switches the export on.

use app::alerts::{Alerts, Problem};
use app::discord::DiscordApi;
use app::metrics::{ALERTS_HELD, ALERTS_SENT, DISCORD_CALLS, Metrics};
use app::testing::{ClockMode, Harness, Options, Reply, Stub};
use serde_json::json;

#[test]
fn metrics() {
    let options = Options {
        discord: Some(Stub { first_id: 70000, ..Stub::default() }),
        clock: ClockMode::At("2026-11-06T01:05:00Z"),
        ..Options::default()
    };
    Harness::run("metrics.test.json", options, async |h| {
        h.stand_in(
            "a minute counts each job run and how long it took; a failing job is counted as failed",
            "WP2: the minute's job runner",
            async |s| {
                // the minute's Reddit refill (reddit.ts) noted its time
                let at = 1_793_927_100_000_i64;
                let clock = s.service::<app::clock::Clock>().await;
                app::settings::put(&clock, "reddit_refill", &json!({ "ok": at, "tried": at })).await
            },
        )
        .await;

        h.scenario("Discord calls are counted by outcome: ok, or the error's name", async |s| {
            s.answer_with(|c| {
                (c.path == "/channels/gone/messages/1").then(|| Reply::status(404, json!({ "message": "Unknown Message", "code": 10008 })))
            });
            let metrics = s.service::<Metrics>().await;
            let ok = metrics.counted(DISCORD_CALLS, &[("outcome", "ok")]);
            let gone = metrics.counted(DISCORD_CALLS, &[("outcome", "DiscordNotFound")]);
            let discord = s.service::<dyn DiscordApi>().await;
            discord.request("GET", "/channels/here/messages/1", None).await.unwrap();
            let e = discord.request("GET", "/channels/gone/messages/1", None).await.unwrap_err();
            assert!(e.is_not_found());
            assert_eq!(metrics.counted(DISCORD_CALLS, &[("outcome", "ok")]), ok + 1);
            assert_eq!(metrics.counted(DISCORD_CALLS, &[("outcome", "DiscordNotFound")]), gone + 1);
            Ok(())
        })
        .await;

        h.scenario("alerts: one sent, the same problem again held back as a repeat", async |s| {
            let alerts = s.service::<Alerts>().await;
            alerts.set_owner(Some("owner".into()));
            let metrics = s.service::<Metrics>().await;
            let sent = metrics.counted(ALERTS_SENT, &[]);
            let held = metrics.counted(ALERTS_HELD, &[("why", "repeat")]);
            alerts.failed("posting the card", &Problem::error("boom"), &[]);
            alerts.failed("posting the card", &Problem::error("boom"), &[]);
            alerts.settle().await;
            assert_eq!(metrics.counted(ALERTS_SENT, &[]), sent + 1);
            assert_eq!(metrics.counted(ALERTS_HELD, &[("why", "repeat")]), held + 1);
            Ok(())
        })
        .await;

        h.not_ported("background work in flight: up while a task runs, back down when it's done", "WP1, next commit");
        h.not_ported("OTLP_URL set: spans go to the collector (sent on shutdown at the latest)", "WP1, next commit");
        h.not_ported("OTLP_URL unset: no exporter at all, and nothing is sent anywhere", "WP1, next commit");
    });
}
