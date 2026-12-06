//! Port of `bot/test/calls.test.ts` (WP6): 📞 calling a ghost (30 Nov). From the call-off with her
//! as a ghost, a round every 15 minutes in her DM (five rings 5 s apart, a voicemail as a real voice
//! message, the question with ✅ / ❌); it stops on a tap, on joining the other two in voice, or at
//! midnight. Her late yes puts the night back on only if the other two said yes. Closed DMs: one
//! call per round in #game-night. On the test clock: the rings' 5 s gaps are driven by the test.

mod gamenight_support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use app::clock::{iso, parse_ms};
use app::gamenight::calls::{CALL_LINES, RING_LINES, voicemail_line};
use app::interactions::Interactions;
use app::presence::Presence;
use app::testing::{Call, ClockMode, Harness, Options, Reply, Scenario, Stub, lobby_only, no_voice_state};
use app::tts::{Engine, Speech, SynthOptions, Tts, TtsUnavailable};
use async_trait::async_trait;
use base64::Engine as _;
use gamenight_support::{gn, night};
use laravel::db;
use serde_json::{Map, Value, json};

const DAY: &str = "2026-11-06";

/// Friday 20:00 in Vilnius.
fn t0() -> i64 {
    parse_ms("2026-11-06T18:00:00Z")
}

/// Edge, faked: the audio says what was said; the voicemail's samples are a second of a 440 Hz
/// tone, or refused.
#[derive(Default)]
struct FakeTts {
    pcm_fails: AtomicBool,
}

#[async_trait]
impl Tts for FakeTts {
    async fn synth(&self, text: &str, _voice: &str, _options: &SynthOptions) -> Result<Speech, TtsUnavailable> {
        Ok(Speech { audio: text.as_bytes().to_vec(), engine: Engine::Edge })
    }

    async fn pcm(&self, _: &str, _: &str) -> Result<Vec<i16>, TtsUnavailable> {
        if self.pcm_fails.load(Ordering::SeqCst) {
            return Err(TtsUnavailable { engine: "edge".into(), detail: "refused".into() });
        }
        #[allow(clippy::cast_possible_truncation)]
        Ok((0..24000).map(|i| (8000.0 * (2.0 * std::f64::consts::PI * 440.0 * f64::from(i) / 24000.0).sin()).round() as i16).collect())
    }
}

fn options() -> Options {
    Options {
        tables: vec![
            "game_nights",
            "game_night_votes",
            "games",
            "settings",
            "voice_segments",
            "lobby_prompts",
            "rooms",
            "sessions",
            "fleeting",
            "night_cards",
            "night_attendance",
            "ready_rooms",
            "game_aliases",
            "activity_guesses",
            "panels",
        ],
        seed: Some("INSERT INTO games (name, emoji, added_at, plays) VALUES ('World of Warcraft', '⚔️', 'x', 3)"),
        discord: Some(Stub { first_id: 91000, routes: vec![no_voice_state(), lobby_only()], ..Stub::default() }),
        clock: ClockMode::Test,
        env: vec![("GHOST_CALLS", "c")],
        ..Options::default()
    }
}

/// Wait on the real clock (the database and the stub answer).
async fn real(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

/// `runFor`: `secs` seconds of test clock, a real moment for each.
async fn run_for(s: &Scenario, secs: u32) {
    for _ in 0..secs {
        real(20).await;
        s.advance(Duration::from_secs(1)).await;
    }
    real(60).await;
}

/// The series' setting (`gn:calls:<day>:c`), if any.
async fn series() -> laravel::Result<Option<Value>> {
    let key = format!("gn:calls:{DAY}:c");
    let rows = db::query!("SELECT value::text FROM settings WHERE key = {key}").select_as::<String>().await?;
    Ok(rows.into_iter().next().map(|t| serde_json::from_str(&t).unwrap_or(Value::Null)))
}

fn field<'a>(v: &'a Value, k: &str) -> Option<&'a Value> {
    v.get(k).filter(|x| !x.is_null())
}

/// `finishRound`: drive the test clock until the round in flight has sent its question (or the
/// series ended, or there is none).
async fn finish_round(s: &Scenario) -> laravel::Result<()> {
    for _ in 0..1500 {
        let v = series().await?;
        let done = match &v {
            None => true,
            Some(v) => field(v, "done").is_some() || (v.get("step").and_then(Value::as_i64).unwrap_or(0) >= 7 && field(v, "q").is_some()),
        };
        if done {
            real(40).await;
            return Ok(());
        }
        real(25).await;
        s.advance(Duration::from_secs(1)).await;
    }
    Err(laravel::Error::msg("the round never finished"))
}

fn rings_of(v: &Option<Value>) -> Vec<String> {
    v.as_ref().and_then(|v| v.get("rings")).and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect()).unwrap_or_default()
}

/// `untilRings`: drive it until the round has sent `n` rings.
async fn until_rings(s: &Scenario, n: usize) -> laravel::Result<()> {
    for i in 0..1500 {
        if rings_of(&series().await?).len() >= n {
            return Ok(());
        }
        real(25).await;
        if i % 4 == 3 {
            s.advance(Duration::from_secs(1)).await;
        }
    }
    Err(laravel::Error::msg(format!("never got {n} rings")))
}

async fn at(s: &Scenario, min: i64) {
    s.set_time(&iso(t0() + min * 60_000)).await;
    real(30).await;
}

/// The `calls` job.
async fn tick(s: &Scenario) -> laravel::Result<()> {
    gn(s).await.calls().await.map_err(|e| laravel::Error::msg(e.text()))?;
    Ok(())
}

/// Tonight's first question, open since 15:00 local: a and b said yes (b: `b_says`), c never
/// answered. The deadline has passed: the minute job calls it off, then starts the first round.
async fn ghost_night(s: &Scenario, b_says: &str) -> laravel::Result<Arc<FakeTts>> {
    let tts = Arc::new(FakeTts::default());
    s.app.swap_as::<dyn Tts>(tts.clone() as Arc<dyn Tts>);
    s.set_time(&iso(t0())).await;
    let opened = t0() / 1000 - 5 * 3600;
    db::query!("INSERT INTO game_nights (day, stage, message_id, stage_at) VALUES ({DAY}, 'ask', 'card', {opened})").insert().await?;
    let then = iso(t0() - 3 * 3_600_000);
    db::query!("INSERT INTO game_night_votes (day, stage, user_id, choice, voted_at) VALUES ({DAY}, 'ask', 'a', 'yes', {then}), ({DAY}, 'ask', 'b', {b_says}, {then})").insert().await?;
    gn(s).await.maintain().await.map_err(|e| laravel::Error::msg(e.text()))?;
    tick(s).await?;
    Ok(tts)
}

fn posted(s: &Scenario) -> Vec<Call> {
    s.calls().into_iter().filter(|c| c.method == "POST").collect()
}

fn content_of(c: &Call) -> String {
    c.body.as_ref().and_then(|b| b.get("content")).and_then(Value::as_str).unwrap_or("").to_owned()
}

fn dm_opens(s: &Scenario) -> Vec<Call> {
    posted(s).into_iter().filter(|c| c.path == "/users/@me/channels").collect()
}

/// Everything posted in the DM (the channel of the first ring).
fn in_dm(s: &Scenario) -> Vec<Call> {
    let all = posted(s);
    let ch = all.iter().find(|c| c.path.starts_with("/channels/") && (content_of(c).contains("📞 Klodas is calling") || content_of(c).contains("ring"))).map(|c| c.path.clone()).unwrap_or_default();
    all.into_iter().filter(|c| c.path == ch).collect()
}

fn kind_of(c: &Call) -> &'static str {
    let body = c.body.clone().unwrap_or(Value::Null);
    if body.pointer("/payload_json/flags").and_then(Value::as_i64) == Some(8192) {
        "voicemail"
    } else if content_of(c).starts_with("📞 **Call") {
        "question"
    } else if content_of(c).starts_with("🎙️") {
        "voicemail-text"
    } else {
        "ring"
    }
}

fn questions(s: &Scenario) -> Vec<Call> {
    posted(s).into_iter().filter(|c| content_of(c).contains("📞 **Call")).collect()
}

fn deletes(s: &Scenario) -> Vec<String> {
    s.calls().into_iter().filter(|c| c.method == "DELETE").map(|c| c.path.rsplit('/').next().unwrap_or("").to_owned()).collect()
}

fn str_of(v: &Value, k: &str) -> Option<String> {
    field(v, k).and_then(Value::as_str).map(str::to_owned)
}

/// Her tap on the question still up (in the DM: no member, `user`).
async fn tap_call(s: &Scenario, yes: bool, user: &str) -> laravel::Result<Value> {
    let v = series().await?.unwrap_or(Value::Null);
    let ch = str_of(&v, "ch").unwrap_or_else(|| "dm".into());
    let q = str_of(&v, "q").or_else(|| str_of(&v, "oldQ")).unwrap_or_else(|| "m".into());
    let answer = if yes { "yes" } else { "no" };
    let i = json!({ "type": 3, "token": "tok", "channel_id": ch, "user": { "id": user, "username": user }, "message": { "id": q, "flags": 0 }, "data": { "custom_id": format!("gn:{DAY}:call:{answer}") } });
    let x: Arc<Interactions> = s.service::<Interactions>().await.into();
    x.handle(&i).await.map_err(|e| laravel::Error::msg(e.detail().to_owned()))
}

/// [`tap_call`], and the Discord calls made before its answer came back.
async fn tap_call_first(s: &Scenario, yes: bool, user: &str) -> laravel::Result<(Value, Vec<Call>)> {
    let v = series().await?.unwrap_or(Value::Null);
    let ch = str_of(&v, "ch").unwrap_or_else(|| "dm".into());
    let q = str_of(&v, "q").or_else(|| str_of(&v, "oldQ")).unwrap_or_else(|| "m".into());
    let answer = if yes { "yes" } else { "no" };
    let i = json!({ "type": 3, "token": "tok", "channel_id": ch, "user": { "id": user, "username": user }, "message": { "id": q, "flags": 0 }, "data": { "custom_id": format!("gn:{DAY}:call:{answer}") } });
    let x: Arc<Interactions> = s.service::<Interactions>().await.into();
    let before = s.calls().len();
    // the test runtime has one thread, and `handle` awaits nothing after the tap's handler: work
    // put in the background can't start before this returns, so these are the calls made first
    let r = x.handle(&i).await.map_err(|e| laravel::Error::msg(e.detail().to_owned()))?;
    let first = s.calls().into_iter().skip(before).collect();
    Ok((r, first))
}

fn data(r: &Value, k: &str) -> Value {
    r.pointer(&format!("/data/{k}")).cloned().unwrap_or(Value::Null)
}

#[test]
fn calls() {
    Harness::run("calls.test.json", options(), async |h| {
        h.scenario("a round: five rings 5 s apart, a voicemail as a real voice message, then the question with two buttons", async |s| {
            ghost_night(s, "yes").await?;
            assert_eq!(night(DAY).await?.stage, "off");
            finish_round(s).await?;
            assert_eq!(dm_opens(s).into_iter().map(|c| c.body.unwrap_or(Value::Null)).collect::<Vec<_>>(), [json!({ "recipient_id": "c" })]);
            let dm = in_dm(s);
            assert_eq!(dm.iter().map(kind_of).collect::<Vec<_>>(), ["ring", "ring", "ring", "ring", "ring", "voicemail", "question"]);
            assert_eq!(dm[..5].iter().map(content_of).collect::<Vec<_>>(), RING_LINES);
            // the voicemail: flag 8192, its length and waveform on the attachment, Ogg audio, no text
            let vm = dm[5].body.clone().unwrap_or(Value::Null);
            assert_eq!(vm["payload_json"]["flags"], 8192);
            assert!(vm["payload_json"].get("content").is_none());
            let att = &vm["payload_json"]["attachments"][0];
            assert_eq!((att["filename"].clone(), att["duration_secs"].clone()), (json!("voice-message.ogg"), json!(1)));
            let wave = base64::engine::general_purpose::STANDARD.decode(att["waveform"].as_str().unwrap_or("")).unwrap_or_default();
            assert!(wave.len() > 50);
            assert_eq!((vm["files[0]"]["file"].clone(), vm["files[0]"]["type"].clone()), (json!("voice-message.ogg"), json!("audio/ogg")));
            let q = dm[6].body.clone().unwrap_or(Value::Null);
            assert_eq!(q["content"], format!("📞 **Call 1** · {}\n-# A new call every 15 minutes until you answer, or midnight.", CALL_LINES[0].replace("{others}", "you there and you there")));
            let buttons: Vec<(Value, Value)> = q["components"][0]["components"].as_array().cloned().unwrap_or_default().into_iter().map(|b| (b["label"].clone(), b["custom_id"].clone())).collect();
            assert_eq!(buttons, [(json!("I'm in"), json!(format!("gn:{DAY}:call:yes"))), (json!("Not tonight"), json!(format!("gn:{DAY}:call:no")))]);
            Ok(())
        })
        .await;

        h.scenario("every 15 minutes a new round: the last rings go at once, its question when the new one comes, the voicemails stay", async |s| {
            ghost_night(s, "yes").await?;
            finish_round(s).await?;
            let first = series().await?.unwrap_or(Value::Null);
            for m in [1, 5, 14] {
                at(s, m).await;
                tick(s).await?;
            }
            assert_eq!(questions(s).len(), 1);
            at(s, 15).await;
            tick(s).await?;
            real(60).await;
            // the rings went at the start of round 2; the question stays up to tap while it rings
            let rings = rings_of(&Some(first.clone()));
            assert_eq!(deletes(s), rings);
            finish_round(s).await?;
            assert_eq!(questions(s).iter().map(|c| content_of(c).chars().take(12).collect::<String>()).collect::<Vec<_>>(), ["📞 **Call 1**", "📞 **Call 2**"]);
            let mut want = rings.clone();
            want.push(str_of(&first, "q").unwrap_or_default());
            assert_eq!(deletes(s), want);
            let vm0 = first["vm"][0].as_str().unwrap_or("").to_owned();
            assert!(!deletes(s).contains(&vm0));
            assert_eq!(series().await?.and_then(|v| v["vm"].as_array().map(Vec::len)), Some(2));
            Ok(())
        })
        .await;

        h.scenario("a tap while it rings stops the rest of the round at once; the rings go, the tapped call becomes the result", async |s| {
            ghost_night(s, "yes").await?;
            finish_round(s).await?;
            at(s, 15).await;
            tick(s).await?;
            until_rings(s, 2).await?; // two rings of round 2
            let before = in_dm(s).len();
            let r = tap_call(s, false, "c").await?;
            assert_eq!((r["type"].clone(), data(&r, "content"), data(&r, "components")), (json!(7), json!("😴 Noted: not tonight. The roast stands."), json!([])));
            run_for(s, 30).await;
            // nothing more this round (at most a ring already on its way, and that one is deleted too)
            let late: Vec<Call> = in_dm(s).into_iter().skip(before).collect();
            assert!(late.iter().all(|c| kind_of(c) == "ring"));
            assert!(late.len() <= 1);
            let v = series().await?;
            for id in rings_of(&v) {
                assert!(deletes(s).contains(&id));
            }
            assert_eq!(v.and_then(|v| str_of(&v, "done")).as_deref(), Some("no"));
            Ok(())
        })
        .await;

        h.scenario("a restart in the middle of a round: it goes on from the step it stopped at, no repeat, no gap", async |s| {
            ghost_night(s, "yes").await?;
            finish_round(s).await?;
            // round 2 claimed with two rings out, then the copy died (its runner is gone)
            let mut v: Map<String, Value> = series().await?.and_then(|v| v.as_object().cloned()).unwrap_or_default();
            let q = v.get("q").cloned().unwrap_or(Value::Null);
            v.insert("n".into(), json!(2));
            v.insert("next".into(), json!(t0() / 1000 + 30 * 60));
            v.insert("step".into(), json!(2));
            v.insert("stepAt".into(), json!(t0() / 1000 + 15 * 60));
            v.insert("rings".into(), json!(["r1", "r2"]));
            v.insert("oldQ".into(), q);
            v.remove("q");
            let value = Value::Object(v).to_string();
            let key = format!("gn:calls:{DAY}:c");
            db::query!("UPDATE settings SET value = {value}::jsonb WHERE key = {key}").update().await?;
            let sent_before = in_dm(s).len();
            at(s, 16).await;
            tick(s).await?;
            finish_round(s).await?;
            let now: Vec<Call> = in_dm(s).into_iter().skip(sent_before).collect();
            assert_eq!(now.iter().map(kind_of).collect::<Vec<_>>(), ["ring", "ring", "ring", "voicemail", "question"]);
            assert_eq!(now[..3].iter().map(content_of).collect::<Vec<_>>(), RING_LINES[2..]);
            assert!(content_of(&now[4]).starts_with("📞 **Call 2**"));
            Ok(())
        })
        .await;

        h.scenario("two copies of the minute job at once: one round", async |s| {
            ghost_night(s, "yes").await?;
            finish_round(s).await?;
            at(s, 15).await;
            let (a, b, c) = tokio::join!(tick(s), tick(s), tick(s));
            a?;
            b?;
            c?;
            finish_round(s).await?;
            assert_eq!(questions(s).len(), 2);
            assert_eq!(in_dm(s).iter().filter(|c| kind_of(c) == "ring").count(), 10);
            Ok(())
        })
        .await;

        h.scenario("no voicemail audio (or Discord refuses it): the line goes as text and the round carries on", async |s| {
            let tts = ghost_night(s, "yes").await?;
            tts.pcm_fails.store(true, Ordering::SeqCst);
            finish_round(s).await?;
            let dm = in_dm(s);
            assert_eq!(dm.iter().map(kind_of).collect::<Vec<_>>(), ["ring", "ring", "ring", "ring", "ring", "voicemail-text", "question"]);
            assert_eq!(content_of(&dm[5]), format!("🎙️ Voicemail from Klodas: “{}”", voicemail_line(1, "you there", "you there and you there")));
            Ok(())
        })
        .await;

        h.scenario("✅ I'm in with the other two at yes: the night is back on, #game-night says so (pinging the two), the calls stop", async |s| {
            ghost_night(s, "yes").await?;
            finish_round(s).await?;
            let (r, first) = tap_call_first(s, true, "c").await?;
            assert_eq!((r["type"].clone(), data(&r, "content"), data(&r, "components")), (json!(7), json!("✅ You're in! Game night is back on: see #game-night."), json!([])));
            // N2 (5 Dec): the answer goes out before the card, the roast, #game-night and the rings
            // (Node did those first: ~2.5 s on the test bot, against Discord's 3 s)
            assert!(first.is_empty(), "Discord calls before the answer: {:?}", first.iter().map(|c| format!("{} {}", c.method, c.path)).collect::<Vec<_>>());
            assert_ne!(night(DAY).await?.stage, "off");
            s.settle().await.map_err(laravel::Error::from)?;
            let back = posted(s).into_iter().find(|c| c.path == "/channels/gn/messages" && content_of(c).starts_with("📞 <@c> finally answered")).expect("the line in #game-night");
            assert_eq!(content_of(&back), "📞 <@c> finally answered: in! Game night is back on. <@a> <@b> ⬆️");
            assert_eq!(back.body.as_ref().map(|b| b["allowed_mentions"].clone()), Some(json!({ "users": ["a", "b"] })));
            assert_eq!(series().await?.and_then(|v| str_of(&v, "done")).as_deref(), Some("yes"));
            at(s, 45).await;
            tick(s).await?;
            finish_round(s).await?;
            assert_eq!(questions(s).len(), 1);
            Ok(())
        })
        .await;

        h.scenario("✅ I'm in when someone else said no: noted, the night stays off, she's told why", async |s| {
            ghost_night(s, "no").await?;
            finish_round(s).await?;
            let r = tap_call(s, true, "c").await?;
            assert_eq!(data(&r, "content"), json!("✅ Noted, you're in. But the night stays off: you there said no."));
            assert_eq!(night(DAY).await?.stage, "off");
            let ask = db::query!("SELECT choice FROM game_night_votes WHERE user_id = 'c' AND stage = 'ask'").select_as::<String>().await?;
            assert_eq!(ask, ["yes"]);
            assert_eq!(series().await?.and_then(|v| str_of(&v, "done")).as_deref(), Some("yes"));
            Ok(())
        })
        .await;

        h.scenario("❌ Not tonight: noted, the night and the roast stay", async |s| {
            ghost_night(s, "yes").await?;
            finish_round(s).await?;
            let roast = night(DAY).await?.roast;
            assert_eq!(data(&tap_call(s, false, "c").await?, "content"), json!("😴 Noted: not tonight. The roast stands."));
            let n = night(DAY).await?;
            assert_eq!(n.stage, "off");
            assert_eq!(n.roast, roast);
            Ok(())
        })
        .await;

        h.scenario("someone else can't answer her call", async |s| {
            ghost_night(s, "yes").await?;
            finish_round(s).await?;
            assert_eq!(data(&tap_call(s, true, "a").await?, "content"), json!("📞 This call has ended."));
            assert_eq!(night(DAY).await?.stage, "off");
            assert_eq!(series().await?.and_then(|v| str_of(&v, "done")), None);
            Ok(())
        })
        .await;

        h.scenario("she joins one of the other two in voice: counted as I'm in, the night is back on, the calls stop", async |s| {
            ghost_night(s, "yes").await?;
            finish_round(s).await?;
            s.service::<Presence>().await.snapshot(&[("a".into(), Some("room".into())), ("c".into(), Some("room".into()))]);
            at(s, 5).await;
            tick(s).await?;
            assert_ne!(night(DAY).await?.stage, "off");
            assert_eq!(series().await?.and_then(|v| str_of(&v, "done")).as_deref(), Some("voice"));
            let q = s.calls().into_iter().filter(|c| c.method == "PATCH").find(|c| content_of(c).starts_with("🎧 You joined them"));
            assert_eq!(q.and_then(|c| c.body).map(|b| b["components"].clone()), Some(json!([])));
            Ok(())
        })
        .await;

        h.scenario("in voice but not with them is not an answer", async |s| {
            ghost_night(s, "yes").await?;
            finish_round(s).await?;
            s.service::<Presence>().await.snapshot(&[("a".into(), Some("room".into())), ("c".into(), Some("lobby".into()))]);
            at(s, 15).await;
            tick(s).await?;
            finish_round(s).await?;
            assert_eq!(night(DAY).await?.stage, "off");
            assert_eq!(questions(s).len(), 2);
            Ok(())
        })
        .await;

        h.scenario("midnight: the series ends, the rings go, the question loses its buttons, nothing carries into the next day", async |s| {
            ghost_night(s, "yes").await?;
            finish_round(s).await?;
            // fix round 2: a test round's card (/admin/ghostcall) answers the test round, never the
            // real series, and at midnight its buttons come off
            let test_key = format!("gn:calls:test-{DAY}:c");
            let test_row = r#"{"n":1,"ch":"dmT","q":"qT","rings":[],"done":"test"}"#;
            db::query!("INSERT INTO settings (key, value) VALUES ({test_key}, {test_row}::jsonb)").insert().await?;
            let press = json!({ "type": 3, "token": "tok", "channel_id": "dmT", "user": { "id": "c", "username": "c" }, "message": { "id": "qT", "flags": 0 }, "data": { "custom_id": format!("gn:test-{DAY}:call:yes") } });
            let x: Arc<Interactions> = s.service::<Interactions>().await.into();
            let r = x.handle(&press).await.map_err(|e| laravel::Error::msg(e.detail().to_owned()))?;
            assert_eq!(data(&r, "content"), json!("📞 That was a test call."));
            assert_eq!(series().await?.and_then(|v| str_of(&v, "done")), None, "the real series goes on");
            s.set_time("2026-11-06T22:01:00Z").await; // 00:01 local, Saturday
            tick(s).await?;
            let retired = s.calls().into_iter().filter(|c| c.method == "PATCH" && c.path == "/channels/dmT/messages/qT").collect::<Vec<_>>();
            assert_eq!(retired.len(), 1);
            assert_eq!(retired[0].body, Some(json!({ "components": [] })));
            tick(s).await?;
            assert_eq!(s.calls().iter().filter(|c| c.method == "PATCH" && c.path == "/channels/dmT/messages/qT").count(), 1, "once");
            assert_eq!(series().await?.and_then(|v| str_of(&v, "done")).as_deref(), Some("midnight"));
            let edit = s.calls().into_iter().rfind(|c| c.method == "PATCH" && c.path != "/channels/dmT/messages/qT").expect("an edit");
            assert_eq!(edit.body, Some(json!({ "content": "📞 1 missed call. Game night is over for today.", "components": [], "allowed_mentions": { "parse": [] } })));
            s.set_time("2026-11-06T23:00:00Z").await;
            tick(s).await?;
            finish_round(s).await?;
            assert_eq!(questions(s).len(), 1);
            Ok(())
        })
        .await;

        h.scenario("her DMs are closed: one call per round in #game-night, mentioning only her, no rings, no voicemail", async |s| {
            s.answer_with(|c| {
                let dm = c.method == "POST"
                    && c.path != "/channels/gn/messages"
                    && c.path.strip_prefix("/channels/").and_then(|p| p.strip_suffix("/messages")).is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()));
                dm.then(|| Reply::status(403, json!({ "message": "Cannot send messages to this user", "code": 50007 })))
            });
            ghost_night(s, "yes").await?;
            finish_round(s).await?;
            let in_channel = |s: &Scenario| posted(s).into_iter().filter(|c| c.path == "/channels/gn/messages" && content_of(c).starts_with("📞 **Call")).collect::<Vec<_>>();
            let first = in_channel(s);
            assert_eq!(first.len(), 1);
            assert!(content_of(&first[0]).starts_with("📞 **Call 1** · <@c> Game night got called off"));
            assert_eq!(first[0].body.as_ref().map(|b| b["allowed_mentions"].clone()), Some(json!({ "users": ["c"] })));
            at(s, 15).await;
            tick(s).await?;
            finish_round(s).await?;
            assert_eq!(in_channel(s).len(), 2);
            assert_eq!(dm_opens(s).len(), 1); // the series stays in the channel
            Ok(())
        })
        .await;

        h.scenario("someone not on the list who ghosts gets no calls", async |s| {
            s.set_time(&iso(t0())).await;
            let opened = t0() / 1000 - 5 * 3600;
            db::query!("INSERT INTO game_nights (day, stage, message_id, stage_at) VALUES ({DAY}, 'ask', 'card', {opened})").insert().await?;
            let then = iso(t0());
            db::query!("INSERT INTO game_night_votes (day, stage, user_id, choice, voted_at) VALUES ({DAY}, 'ask', 'a', 'yes', {then}), ({DAY}, 'ask', 'c', 'yes', {then})").insert().await?;
            gn(s).await.maintain().await.map_err(|e| laravel::Error::msg(e.text()))?;
            tick(s).await?;
            finish_round(s).await?;
            assert_eq!(night(DAY).await?.stage, "off");
            assert_eq!(dm_opens(s).len(), 0);
            Ok(())
        })
        .await;
    });
}
