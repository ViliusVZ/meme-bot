//! Port of `bot/test/discord.test.ts` (no recording: it doesn't run on the harness): Discord's
//! real error answers become the right typed errors, and the retry rules hold to the millisecond
//! on the manual clock.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use app::channels::Channels;
use app::clock::{Clock, TestClock};
use app::discord::errors::DiscordError;
use app::discord::rest::Rest;
use app::discord::{DiscordApi, WithId};
use app::metrics::Metrics;
use app::outbound::Outbound;
use app::testing::{Call, Reply};
use app::testing::fake::Fake;
use serde_json::{Value, json};

fn fixture(name: &str) -> Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/fixtures/discord-errors/{name}.json"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// A Discord that answers from `answer(call, n)`, and the times the calls came in.
struct Setup {
    api: Arc<Rest>,
    clock: TestClock,
    seen: Arc<Mutex<Vec<i64>>>,
}

fn fake(answer: impl Fn(&Call, usize) -> Reply + Send + Sync + 'static) -> Setup {
    let (clock, test) = Clock::manual(app::clock::parse_ms("2026-11-06T15:00:00Z"));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let n = Arc::new(AtomicUsize::new(0));
    let fake = Fake::new(true, 0, Vec::new(), None);
    let (at, keep) = (clock.clone(), seen.clone());
    fake.answer_with(move |c| {
        keep.lock().unwrap().push(at.now_ms());
        Some(answer(c, n.fetch_add(1, Ordering::SeqCst)))
    });
    let config = app::testing::config_from_env(&app::testing::test_env(None, &[]));
    let api = Rest::new(&config, Arc::new(fake) as Arc<dyn Outbound>, clock, Arc::new(Channels::default()), Arc::new(Metrics::default()));
    Setup { api: Arc::new(api), clock: test, seen }
}

fn run<T>(f: impl AsyncFnOnce() -> T) -> T {
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(f())
}

/// Start the call, then move the clock in 100 ms steps until it's done (at most 60 s).
async fn settle<T: Send + 'static>(clock: &TestClock, work: impl Future<Output = T> + Send + 'static) -> T {
    let task = tokio::spawn(work);
    for _ in 0..=600 {
        if task.is_finished() {
            break;
        }
        clock.advance(Duration::from_millis(100)).await;
    }
    task.await.unwrap()
}

fn gaps(seen: &Mutex<Vec<i64>>) -> Vec<i64> {
    let s = seen.lock().unwrap();
    s.windows(2).map(|w| w[1] - w[0]).collect()
}

fn reply(f: &Value) -> Reply {
    Reply::status(u16::try_from(f["status"].as_u64().unwrap()).unwrap(), f["body"].clone())
}

// ---------------------------------------------------------------- Discord's errors, typed

#[test]
fn errors_are_typed_from_the_captures() {
    let cases: [(&str, &str, Option<u16>, i64, bool); 8] = [
        ("unknown-voice-state", "DiscordNotFound", None, 10065, true),
        ("unknown-channel", "DiscordNotFound", None, 10003, true),
        ("unknown-message", "DiscordNotFound", None, 10008, true),
        ("unknown-guild", "DiscordNotFound", None, 10004, true),
        ("deleted-event-extend", "DiscordNotFound", None, 10070, true),
        ("missing-access", "DiscordRejected", Some(403), 50001, false),
        ("ended-event-end", "DiscordRejected", Some(403), 180_000, false),
        ("ended-event-extend", "DiscordRejected", Some(400), 50035, true),
    ];
    run(async || {
        for (name, tag, status, code, finished) in cases {
            let f = fixture(name);
            let s = fake({
                let f = f.clone();
                move |_, _| reply(&f)
            });
            let e = s.api.request(f["request"]["method"].as_str().unwrap(), "/x", None).await.unwrap_err();
            assert_eq!(e.tag(), tag, "{name}");
            assert_eq!(e.code(), Some(code), "{name}");
            if let Some(status) = status {
                assert_eq!(e.status(), Some(status), "{name}");
            }
            let message = match &e {
                DiscordError::NotFound { discord_message, .. } | DiscordError::Rejected { discord_message, .. } => discord_message.clone(),
                _ => panic!("{name}: {e}"),
            };
            assert_eq!(message, f["body"]["message"].as_str().unwrap(), "{name}");
            assert_eq!(e.is_finished(), finished, "{name}");
        }
    });
}

#[test]
fn a_403_whose_path_holds_10065_is_a_refusal_not_not_in_voice() {
    run(async || {
        let f = fixture("missing-access");
        let s = fake(move |_, _| reply(&f));
        let e = s.api.voice_state("10065").await.unwrap_err();
        assert_eq!(e.tag(), "DiscordRejected");
    });
}

#[test]
fn an_expired_interaction_token_says_it_did_not_land_after_one_attempt() {
    run(async || {
        let f = fixture("expired-interaction-token");
        let s = fake(move |_, _| reply(&f));
        let r = s.api.edit_original("tok", json!({ "content": "x" })).await.unwrap();
        assert_eq!((r.ok, r.status), (false, 401));
        assert_eq!(s.seen.lock().unwrap().len(), 1);
    });
}

#[test]
fn todays_error_text_survives_for_the_old_callers() {
    run(async || {
        let f = fixture("unknown-voice-state");
        let s = fake(move |_, _| reply(&f));
        let e = s.api.request("GET", "/guilds/g/voice-states/u", None).await.unwrap_err();
        assert_eq!(e.to_string(), r#"GET /guilds/g/voice-states/u -> 404 {"message":"Unknown Voice State","code":10065}"#);
    });
}

// ---------------------------------------------------------------- the retry rules

#[test]
fn a_post_that_gets_a_5xx_is_sent_once_and_the_caller_hears_it_gave_up() {
    run(async || {
        let s = fake(|_, _| Reply::status(502, Value::Null));
        let api = s.api.clone();
        let r = settle(&s.clock, async move { api.create_message("c", json!({ "content": "x" })).await }).await;
        assert_eq!(s.seen.lock().unwrap().len(), 1);
        assert!(r.unwrap_err().to_string().contains("POST /channels/c/messages -> gave up: 502"));
    });
}

#[test]
fn a_post_whose_connection_fails_is_sent_once_too() {
    run(async || {
        let s = fake(|_, _| Reply::Network("connection reset".into()));
        let api = s.api.clone();
        let _ = settle(&s.clock, async move { api.create_message("c", json!({ "content": "x" })).await }).await;
        assert_eq!(s.seen.lock().unwrap().len(), 1);
    });
}

#[test]
fn a_get_is_tried_4_times_300_600_1200_ms_apart_then_gives_up() {
    run(async || {
        let s = fake(|_, _| Reply::status(503, Value::Null));
        let api = s.api.clone();
        let r = settle(&s.clock, async move { api.request("GET", "/channels/c", None).await }).await;
        assert_eq!(gaps(&s.seen), [300, 600, 1200]);
        assert!(r.unwrap_err().to_string().contains("GET /channels/c -> gave up: 503"));
    });
}

#[test]
fn a_get_recovers_when_a_later_attempt_works() {
    run(async || {
        let s = fake(|_, n| if n < 2 { Reply::Network("connection reset".into()) } else { Reply::json(json!({ "id": "c" })) });
        let api = s.api.clone();
        let r = settle(&s.clock, async move { api.get_channel("c").await }).await;
        assert_eq!(s.seen.lock().unwrap().len(), 3);
        assert_eq!(r.unwrap(), WithId { id: "c".into() });
    });
}

#[test]
fn a_429_waits_retry_after_plus_100_ms_capped_at_10_s_also_for_a_post() {
    run(async || {
        let s = fake(|_, n| match n {
            0 => Reply::status(429, json!({ "retry_after": 2.5 })),
            1 => Reply::status(429, json!({ "retry_after": 60 })),
            _ => Reply::json(json!({ "id": "m" })),
        });
        let api = s.api.clone();
        let r = settle(&s.clock, async move { api.create_message("c", json!({ "content": "x" })).await }).await;
        assert_eq!(gaps(&s.seen), [2600, 10_100]);
        assert!(r.is_ok());
    });
}

#[test]
fn a_hung_call_times_out_at_10_s_and_counts_as_a_failed_attempt() {
    run(async || {
        let s = fake(|_, n| if n == 0 { Reply::Hang } else { Reply::json(json!({ "id": "c" })) });
        let api = s.api.clone();
        let r = settle(&s.clock, async move { api.get_channel("c").await }).await;
        assert_eq!(gaps(&s.seen), [10_000 + 300]);
        assert!(r.is_ok());
    });
}

// "an answer that stalls after its headers times out at 10 s too": the Outbound boundary hands
// over whole answers, so a stalled body is a hung call to the client (the test above); the live
// transport's read is inside the same 10 s timeout.

#[test]
fn a_2xx_we_cant_read_fails_at_once_with_no_retry() {
    run(async || {
        let s = fake(|_, _| Reply::text(200, "<html>not json</html>"));
        let api = s.api.clone();
        let r = settle(&s.clock, async move { api.request("PATCH", "/channels/c", Some(json!({ "name": "x" }))).await }).await;
        assert_eq!(s.seen.lock().unwrap().len(), 1);
        assert!(r.unwrap_err().to_string().contains("unexpected answer"));
    });
}

#[test]
fn a_4xx_is_final_no_retry() {
    run(async || {
        let s = fake(|_, _| Reply::status(404, json!({ "message": "Unknown Channel", "code": 10003 })));
        let api = s.api.clone();
        let _ = settle(&s.clock, async move { api.get_channel("c").await }).await;
        assert_eq!(s.seen.lock().unwrap().len(), 1);
    });
}

#[test]
fn interaction_webhooks_a_404_is_tried_again_400_800_1200_ms_later() {
    run(async || {
        let s = fake(|_, _| Reply::status(404, json!({ "message": "Unknown Webhook" })));
        let api = s.api.clone();
        let r = settle(&s.clock, async move { api.edit_original("tok", json!({ "content": "x" })).await }).await;
        assert_eq!(gaps(&s.seen), [400, 800, 1200]);
        let r = r.unwrap();
        assert_eq!((r.status, r.ok), (404, false));
    });
}
