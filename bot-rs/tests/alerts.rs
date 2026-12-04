//! Port of `bot/test/alerts.test.ts`: what the owner gets when something breaks, and how repeats
//! and bursts are held back.

use std::sync::Arc;
use std::time::Duration;

use app::alerts::{Alerts, Problem, TestOutcome};
use app::background::Background;
use app::testing::{Call, ClockMode, Harness, Options, Reply, Stub};
use serde_json::json;

fn dms(calls: &[Call]) -> Vec<String> {
    calls
        .iter()
        .filter(|c| c.method == "POST" && c.path == "/channels/dm-owner/messages")
        .map(|c| c.body_str("content").unwrap_or_default().to_owned())
        .collect()
}

fn options() -> Options {
    Options {
        db: false,
        env: vec![("ALERT_USER_ID", "owner")],
        discord: Some(Stub {
            first_id: 0,
            answer: Some(Arc::new(|c: &Call, _id: &mut dyn FnMut() -> String| {
                if c.path == "/users/@me/channels" {
                    Reply::json(json!({ "id": format!("dm-{}", c.body_str("recipient_id").unwrap_or_default()) }))
                } else {
                    Reply::json(json!({ "id": "m" }))
                }
            })),
            ..Stub::default()
        }),
        clock: ClockMode::At("2026-11-09T17:00:00Z"),
        ..Options::default()
    }
}

#[test]
fn alerts() {
    Harness::run("alerts.test.json", options(), async |h| {
        h.scenario("a failure DMs the owner: what broke, where, the error, and how to read the logs", async |s| {
            let alerts = s.service::<Alerts>().await;
            alerts.failed("posting the game-night card", &Problem::error("POST /channels/1/messages -> 403 Missing Access"), &["2026-11-09".into()]);
            alerts.settle().await;
            let calls = s.calls();
            assert_eq!(calls[0].method, "POST");
            assert_eq!(calls[0].path, "/users/@me/channels");
            assert_eq!(calls[0].body, Some(json!({ "recipient_id": "owner" })));
            let dm = &dms(&calls)[0];
            assert!(dm.contains("🚨 **posting the game-night card** failed · 2026-11-09"), "{dm}");
            assert!(dm.contains("403 Missing Access"));
            assert!(dm.contains("ssh vps app-logs meme-bot 1h"));
            let post = calls.iter().find(|c| c.path == "/channels/dm-owner/messages").unwrap();
            assert_eq!(post.body.as_ref().unwrap()["allowed_mentions"], json!({ "parse": [] }));
            Ok(())
        })
        .await;

        h.scenario("the same problem again within 3 hours is counted, not re-sent, then mentioned", async |s| {
            let alerts = s.service::<Alerts>().await;
            alerts.failed("the start ping", &Problem::error("timeout after 10000 ms"), &["2026-11-09".into()]);
            alerts.failed("the start ping", &Problem::error("timeout after 10001 ms"), &["2026-11-10".into()]);
            alerts.failed("the start ping", &Problem::error("timeout after 10002 ms"), &[]);
            alerts.settle().await;
            assert_eq!(dms(&s.calls()).len(), 1);
            assert_eq!(s.calls().iter().filter(|c| c.path == "/users/@me/channels").count(), 1);
            s.set_time("2026-11-09T20:01:00Z").await;
            alerts.failed("the start ping", &Problem::error("timeout after 10003 ms"), &[]);
            alerts.settle().await;
            let sent = dms(&s.calls());
            assert_eq!(sent.len(), 2);
            assert!(sent[1].contains("(2 more times since the last DM about it)"), "{}", sent[1]);
            alerts.failed("opening the game room", &Problem::error("timeout after 10003 ms"), &[]);
            alerts.settle().await;
            assert_eq!(dms(&s.calls()).len(), 3);
            Ok(())
        })
        .await;

        h.scenario("a burst is capped at 5 DMs per 10 minutes; the next one says how many were held back", async |s| {
            let alerts = s.service::<Alerts>().await;
            for c in "abcdefg".chars() {
                alerts.failed(&format!("job {c}"), &Problem::error("boom"), &[]);
            }
            alerts.settle().await;
            assert_eq!(dms(&s.calls()).len(), 5);
            s.set_time("2026-11-09T17:11:00Z").await;
            alerts.failed("job h", &Problem::error("boom"), &[]);
            alerts.settle().await;
            let sent = dms(&s.calls());
            assert_eq!(sent.len(), 6);
            assert!(sent[5].contains("2 other problems were held back"), "{}", sent[5]);
            Ok(())
        })
        .await;

        h.scenario("without an owner (the test bot) failures are only logged", async |s| {
            let alerts = s.service::<Alerts>().await;
            alerts.set_owner(None);
            alerts.failed("posting the game-night card", &Problem::error("boom"), &[]);
            alerts.settle().await;
            assert_eq!(s.calls(), vec![]);
            assert!(s.logs().iter().any(|l| l.contains("posting the game-night card failed")), "{:?}", s.logs());
            Ok(())
        })
        .await;

        h.scenario("background work that fails is reported", async |s| {
            let background = s.service::<Background>().await;
            background.run("card refresh", async { panic!("PATCH /channels/1/messages/2 -> 500") as Result<(), Problem> });
            background.drain(Duration::from_millis(5000)).await;
            s.service::<Alerts>().await.settle().await;
            assert!(dms(&s.calls())[0].contains("🚨 **card refresh** failed"));
            Ok(())
        })
        .await;

        h.scenario("the Discord gateway gets 5 minutes to reconnect before a DM, and one DM per outage", async |s| {
            let alerts = s.service::<Alerts>().await;
            assert_eq!(alerts.watch_gateway(false), None); // down since now
            s.set_time("2026-11-09T17:04:00Z").await;
            assert_eq!(alerts.watch_gateway(false), None);
            s.set_time("2026-11-09T17:05:00Z").await;
            assert_eq!(alerts.watch_gateway(false), Some(5));
            s.set_time("2026-11-09T17:30:00Z").await;
            assert_eq!(alerts.watch_gateway(false), None);
            alerts.settle().await;
            let sent = dms(&s.calls());
            assert_eq!(sent.len(), 1);
            assert!(sent[0].contains("staying connected to Discord"));
            // back up (Presence's snapshot, WP2: here, the readiness it reports), then down again
            assert_eq!(alerts.watch_gateway(true), None);
            Ok(())
        })
        .await;

        h.scenario("the admin test DM reaches whoever it's sent to", async |s| {
            let alerts = s.service::<Alerts>().await;
            assert_eq!(alerts.test(Some("someone")).await.unwrap(), TestOutcome::Sent("someone".into()));
            let calls = s.calls();
            assert_eq!(calls.iter().map(|c| c.path.as_str()).collect::<Vec<_>>(), ["/users/@me/channels", "/channels/dm-someone/messages"]);
            assert!(calls[1].body_str("content").unwrap().contains("🧪 Test alert"));
            assert_eq!(alerts.test(None).await.unwrap(), TestOutcome::Skipped("no ALERT_USER_ID and no user given".into()));
            Ok(())
        })
        .await;
    });
}
