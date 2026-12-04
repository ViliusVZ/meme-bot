//! Port of `bot/test/discord-errors.test.ts`: Discord's real error answers (captured from the test
//! bot into `tests/fixtures/discord-errors/`, a copy of the Node bot's) fed through the real REST
//! client.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use app::discord::DiscordApi;
use app::discord::errors::DiscordError;
use app::testing::{Harness, Options, Reply, Scenario, Stub};
use serde_json::{Value, json};

fn dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/discord-errors")
}

fn fixture(name: &str) -> Value {
    serde_json::from_str(&std::fs::read_to_string(dir().join(format!("{name}.json"))).unwrap()).unwrap()
}

fn reply(f: &Value) -> Reply {
    Reply::status(u16::try_from(f["status"].as_u64().unwrap()).unwrap(), f["body"].clone())
}

/// Discord answers this call with the fixture; the error the REST client fails with.
async fn fail_with(s: &Scenario, name: &str, method: Option<&str>, path: &str) -> DiscordError {
    let f = fixture(name);
    let method = method.map_or_else(|| f["request"]["method"].as_str().unwrap().to_owned(), str::to_owned);
    s.answer_with(move |_| Some(reply(&f)));
    s.service::<dyn DiscordApi>().await.request(&method, path, None).await.unwrap_err()
}

/// Discord's 404 (the thing is gone), read from its text as callers once did.
fn is_not_found(e: &DiscordError) -> bool {
    e.to_string().contains(" -> 404 ")
}

#[test]
fn discord_errors() {
    let options = Options { db: false, discord: Some(Stub { first_id: 0, ..Stub::default() }), ..Options::default() };
    Harness::run("discord-errors.test.json", options, async |h| {
        h.scenario("every capture is a real Discord error body", async |_| {
            let mut names: Vec<String> = std::fs::read_dir(dir())
                .unwrap()
                .filter_map(|e| e.ok()?.file_name().to_str()?.strip_suffix(".json").map(str::to_owned))
                .collect();
            names.sort();
            assert_eq!(
                names,
                [
                    "deleted-event-extend", "ended-event-end", "ended-event-extend", "expired-interaction-token", "missing-access", "rate-limited",
                    "unknown-channel", "unknown-guild", "unknown-message", "unknown-message-patch", "unknown-voice-state",
                ]
            );
            for name in &names {
                let f = fixture(name);
                assert!(f["body"]["message"].is_string());
                assert!(f["status"].as_u64().unwrap() >= 400);
            }
            // and the copy is the Node bot's, byte for byte
            let node = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../bot/test/fixtures/discord-errors");
            if node.exists() {
                for name in &names {
                    let file = format!("{name}.json");
                    assert_eq!(std::fs::read(dir().join(&file)).unwrap(), std::fs::read(node.join(&file)).unwrap(), "{file}");
                }
            }
            Ok(())
        })
        .await;

        h.scenario("gone things are 404s, and isNotFound says so", async |s| {
            for name in ["unknown-voice-state", "unknown-channel", "unknown-message", "unknown-message-patch", "unknown-guild", "deleted-event-extend"] {
                assert!(is_not_found(&fail_with(s, name, None, "/x").await), "{name}");
            }
            for name in ["missing-access", "ended-event-end", "ended-event-extend"] {
                assert!(!is_not_found(&fail_with(s, name, None, "/x").await), "{name}");
            }
            Ok(())
        })
        .await;

        h.scenario("not in voice: Discord's Unknown Voice State reads as null", async |s| {
            // voice.ts's voiceChannel (WP4) reads this NotFound 10065 as "nobody": the call is the same
            let f = fixture("unknown-voice-state");
            s.answer_with(move |c| c.path.contains("/voice-states/").then(|| Reply::status(404, f["body"].clone())));
            let e = s.service::<dyn DiscordApi>().await.voice_state("someone").await.unwrap_err();
            assert!(e.is_not_found() && e.code() == Some(10065), "{e}");
            Ok(())
        })
        .await;

        h.scenario("today's text match can't tell a 403 whose path holds 10065 from 'not in voice'", async |s| {
            let e = fail_with(s, "missing-access", Some("GET"), "/guilds/guild/voice-states/10065").await;
            assert!(e.to_string().contains("10065") && e.to_string().contains(" 403 "), "{e}");
            Ok(())
        })
        .await;

        h.scenario("an ended event: Discord's answer to pushing its end back holds INVALID_END_BY_STATUS", async |s| {
            assert!(fail_with(s, "ended-event-extend", None, "/x").await.to_string().contains("INVALID_END_BY_STATUS"));
            assert!(fail_with(s, "ended-event-end", None, "/x").await.to_string().contains(" 403 "));
            assert!(!fail_with(s, "ended-event-end", None, "/x").await.to_string().contains("INVALID_END_BY_STATUS"));
            Ok(())
        })
        .await;

        h.scenario("a rate limit is waited out (retry_after) and retried, whatever the method", async |s| {
            let n = Arc::new(AtomicUsize::new(0));
            let (count, f) = (n.clone(), fixture("rate-limited"));
            s.answer_with(move |_| Some(if count.fetch_add(1, Ordering::SeqCst) == 0 { Reply::status(429, f["body"].clone()) } else { Reply::json(json!({ "id": "ok" })) }));
            let r = s.service::<dyn DiscordApi>().await.request("POST", "/x", Some(json!({}))).await?;
            assert_eq!(r, json!({ "id": "ok" }));
            assert_eq!(n.load(Ordering::SeqCst), 2);
            Ok(())
        })
        .await;

        h.scenario("an expired interaction token: one attempt, no retries, the caller gets the refusal", async |s| {
            let n = Arc::new(AtomicUsize::new(0));
            let (count, f) = (n.clone(), fixture("expired-interaction-token"));
            s.answer_with(move |c| {
                c.path.starts_with("/webhooks/").then(|| {
                    count.fetch_add(1, Ordering::SeqCst);
                    Reply::status(401, f["body"].clone())
                })
            });
            let r = s.service::<dyn DiscordApi>().await.edit_original("tok", json!({ "content": "x" })).await;
            assert_eq!(r.map(|r| r.status), Some(401));
            assert_eq!(n.load(Ordering::SeqCst), 1);
            Ok(())
        })
        .await;
    });
}
