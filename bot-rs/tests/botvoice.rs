//! `bot/test/botvoice.test.ts`: 🔊 the bot speaks (plan 03), against a real Postgres, under the
//! test clock, with a fake voice connection and a fake speech engine: the plan's eleven edge cases,
//! the four moments (the lone early bird's rules one by one), the 🔇 toggle, and the clip cache.
//!
//! How the clock is driven (as in Node): everything up to the join (the toggle, the line's draw,
//! the clip cache) is real database work, so a test waits for the join on the real clock; from the
//! join on, a visit only sleeps and talks to the fake, so advancing the test clock replays it
//! exactly and the gaps are exact.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use app::alerts::Alerts;
use app::botvoice::{BotVoice, Jingle, Part};
use app::clips::Clips;
use app::clock::{Clock, parse_ms};
use app::gateway::VoiceLinkHooks;
use app::leadership::Speech;
use app::lines::{self, EARLY, EARLY_PERSONAL, LATE, LOBBY, START, Span, Values};
use app::gamenight::GameNight;
use app::late::LateSlips;
use app::live::Live;
use app::presence::Presence;
use app::testing::{ClockMode, Harness, Options, Scenario, Stub, lobby_only, no_voice_state};
use app::tts::{Engine, Speech as Spoken, SynthOptions, Tts, TtsUnavailable};
use app::voiceconn::{VoiceConnection, VoiceConnector, VoiceFailed};
use app::voicelink::VoiceLink;
use async_trait::async_trait;
use laravel::db;
use serde_json::{Value, json};

const T0: &str = "2026-11-13T15:00:00Z"; // Friday 17:00 in Vilnius
const DAY: &str = "2026-11-13";

fn t0() -> i64 {
    parse_ms(T0)
}

fn t0_sec() -> i64 {
    t0() / 1000
}

// ---------------------------------------------------------------- the fakes

#[derive(Clone, Debug, PartialEq, Eq)]
struct Ev {
    at: i64,
    what: &'static str,
    detail: String,
}

/// The fake voice connection's knobs and what it saw (`fake` in Node).
struct Knobs {
    events: Vec<Ev>,
    /// ms from join to ready; `None`: never ready.
    ready_after: Option<u64>,
    /// How long each clip plays; `None`: playback hangs.
    clip_ms: Option<u64>,
    join_fails: Option<String>,
}

#[derive(Clone)]
struct Fake {
    knobs: Arc<Mutex<Knobs>>,
    clock: Clock,
}

impl Fake {
    fn note(&self, what: &'static str, detail: &str) {
        let at = self.clock.now_ms() - t0();
        self.knobs.lock().unwrap().events.push(Ev { at, what, detail: detail.to_owned() });
    }

    fn set(&self, f: impl FnOnce(&mut Knobs)) {
        f(&mut self.knobs.lock().unwrap());
    }

    fn events(&self) -> Vec<Ev> {
        self.knobs.lock().unwrap().events.clone()
    }

    fn count(&self, what: &str) -> usize {
        self.events().iter().filter(|e| e.what == what).count()
    }

    fn timeline(&self) -> Vec<(i64, &'static str, String)> {
        self.events().into_iter().map(|e| (e.at, e.what, e.detail)).collect()
    }

    fn details(&self, what: &str) -> Vec<String> {
        self.events().into_iter().filter(|e| e.what == what).map(|e| e.detail).collect()
    }

    fn at(&self, what: &str) -> Vec<i64> {
        self.events().into_iter().filter(|e| e.what == what).map(|e| e.at).collect()
    }
}

fn label(clip: &[u8]) -> String {
    if clip == Jingle::Night.clip() {
        "♪night".into()
    } else if clip == Jingle::Beep.clip() {
        "♪beep".into()
    } else {
        String::from_utf8_lossy(clip).into_owned()
    }
}

#[async_trait]
impl VoiceConnector for Fake {
    async fn join(&self, channel: &str) -> Result<Box<dyn VoiceConnection>, VoiceFailed> {
        self.note("join", channel);
        let (fails, ready_after, clip_ms) = {
            let k = self.knobs.lock().unwrap();
            (k.join_fails.clone(), k.ready_after, k.clip_ms)
        };
        if let Some(detail) = fails {
            return Err(VoiceFailed(detail));
        }
        Ok(Box::new(FakeConn { fake: self.clone(), channel: channel.to_owned(), ready_after, clip_ms }))
    }
}

struct FakeConn {
    fake: Fake,
    channel: String,
    ready_after: Option<u64>,
    clip_ms: Option<u64>,
}

#[async_trait]
impl VoiceConnection for FakeConn {
    async fn ready(&self) -> Result<(), VoiceFailed> {
        let Some(ms) = self.ready_after else { return std::future::pending().await };
        self.fake.clock.sleep(Duration::from_millis(ms)).await;
        self.fake.note("ready", &self.channel);
        Ok(())
    }

    async fn play(&self, clip: &[u8]) -> Result<(), VoiceFailed> {
        let l = label(clip);
        self.fake.note("play", &l);
        let Some(ms) = self.clip_ms else { return std::future::pending().await };
        self.fake.clock.sleep(Duration::from_millis(ms)).await;
        self.fake.note("end", &l);
        Ok(())
    }

    async fn leave(&self) {
        self.fake.note("leave", &self.channel);
    }
}

/// The fake speech engine: the audio says only what was said.
#[derive(Default)]
struct FakeTts {
    fails: AtomicBool,
    synths: Mutex<Vec<String>>,
}

impl FakeTts {
    fn fail(&self, on: bool) {
        self.fails.store(on, Ordering::SeqCst);
    }
}

#[async_trait]
impl Tts for FakeTts {
    async fn synth(&self, text: &str, voice: &str, options: &SynthOptions) -> Result<Spoken, TtsUnavailable> {
        let mut synths = self.synths.lock().unwrap();
        if self.fails.load(Ordering::SeqCst) {
            synths.push("✗".into());
            let detail = ["refused", "timed out", "closed early", "no audio"][synths.len() % 4];
            return Err(TtsUnavailable { engine: "edge".into(), detail: detail.into() });
        }
        synths.push(if options.spare == Some(false) { format!("{text} (ahead)") } else { text.to_owned() });
        Ok(Spoken { audio: text.as_bytes().to_vec(), engine: if voice.starts_with("gemini:") { Engine::Gemini } else { Engine::Edge } })
    }

    async fn pcm(&self, _: &str, _: &str) -> Result<Vec<i16>, TtsUnavailable> {
        Ok(vec![0; 2400])
    }
}

/// One scenario's fakes, swapped in before anything is resolved (`start`: the clock at T0 too).
struct Fx {
    fake: Fake,
    tts: Arc<FakeTts>,
}

async fn start(s: &Scenario) -> Fx {
    s.set_time(T0).await;
    let clock = (*s.service::<Clock>().await).clone();
    let fake = Fake { knobs: Arc::new(Mutex::new(Knobs { events: Vec::new(), ready_after: Some(500), clip_ms: Some(1000), join_fails: None })), clock };
    let tts = Arc::new(FakeTts::default());
    s.app.swap_as::<dyn VoiceConnector>(Arc::new(fake.clone()) as Arc<dyn VoiceConnector>);
    s.app.swap_as::<dyn Tts>(tts.clone() as Arc<dyn Tts>);
    Fx { fake, tts }
}

// ---------------------------------------------------------------- helpers

/// Wait on the real clock (database work).
async fn real(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

/// Wait on the real clock until `cond` holds.
async fn until(cond: impl Fn() -> bool, what: &str) {
    for _ in 0..400 {
        if cond() {
            return;
        }
        real(15).await;
    }
    panic!("timed out waiting for {what}");
}

async fn joined(s: &Scenario, fx: &Fx, n: usize) {
    for _ in 0..400 {
        if fx.fake.count("join") >= n {
            return;
        }
        real(15).await;
    }
    panic!("timed out waiting for join #{n}; the log:
{}", s.logs().join("
"));
}

async fn voice(s: &Scenario) -> Arc<BotVoice> {
    s.service::<BotVoice>().await.into()
}

/// The queue worked for a leader's term around `body`.
async fn speaking<T>(s: &Scenario, body: impl AsyncFnOnce() -> T) -> T {
    let v = voice(s).await;
    let part = Speech::run(&*v).await;
    let out = body().await;
    part.close().await;
    out
}

async fn in_voice(s: &Scenario, states: &[(&str, &str)]) {
    let states: Vec<(String, Option<String>)> = states.iter().map(|(u, c)| ((*u).to_owned(), Some((*c).to_owned()))).collect();
    s.service::<Presence>().await.snapshot(&states);
}

fn spoken(text: &str) -> Vec<String> {
    lines::parse(text).pieces.into_iter().map(|p| p.text).collect()
}

fn game(g: &str) -> Values<'_> {
    Values { game: Some(g), ..Values::default() }
}

fn dms(s: &Scenario) -> Vec<Value> {
    s.calls()
        .into_iter()
        .filter(|c| c.method == "POST" && c.path.starts_with("/channels/") && c.path.ends_with("/messages") && c.path.matches('/').count() == 3)
        .filter_map(|c| c.body)
        .filter(|b| b.to_string().contains("🚨"))
        .collect()
}

fn logged(s: &Scenario, text: &str) -> bool {
    s.logs().iter().any(|l| l.contains(text))
}

async fn owner(s: &Scenario) {
    s.service::<Alerts>().await.set_owner(Some("owner".into()));
}

async fn settle_alerts(s: &Scenario) {
    s.service::<Alerts>().await.settle().await;
}

async fn count_rows(table: &str) -> laravel::Result<i64> {
    let row = match table {
        "roast_bags" => db::query!("SELECT count(*)::bigint AS n FROM roast_bags").select_one().await?,
        "lone_birds" => db::query!("SELECT count(*)::bigint AS n FROM lone_birds").select_one().await?,
        "sessions" => db::query!("SELECT count(*)::bigint AS n FROM sessions").select_one().await?,
        "lobby_prompts" => db::query!("SELECT count(*)::bigint AS n FROM lobby_prompts").select_one().await?,
        other => panic!("no count for {other}"),
    };
    row.expect("a count").try_get("n")
}

/// The HQ panel's 🔇, tapped by `user`.
async fn hub_tap(s: &Scenario, user: &str) -> serde_json::Value {
    let ix: Arc<app::interactions::Interactions> = s.service::<app::interactions::Interactions>().await.into();
    ix.handle(&json!({ "type": 3, "token": "tok", "member": { "user": { "id": user, "username": user } }, "message": { "id": "m1", "flags": 0 }, "data": { "custom_id": "hub:voice" } }))
        .await
        .expect("the tap's answer")
}

/// A night locked in for `starts_in` seconds after T0 (`night(startsIn)`).
async fn night(starts_in: i64) -> laravel::Result<()> {
    let start = t0_sec() + starts_in;
    db::query!("INSERT INTO game_nights (day, stage, game, start_at, message_id) VALUES ({DAY}, 'set', 'R.E.P.O.', {start}, 'card')").insert().await?;
    Ok(())
}

/// `segment(user, channel, since, ended?)`.
async fn segment(user: &str, channel: &str, since: i64, ended: Option<i64>) -> laravel::Result<()> {
    let last = ended.unwrap_or(t0_sec());
    let open = ended.is_none();
    db::query!(
        "INSERT INTO voice_segments (user_id, channel_id, started_at, last_seen, ended_at, open) VALUES ({user}, {channel}, {since}, {last}, {ended}, {open})"
    )
    .insert()
    .await?;
    Ok(())
}

fn place(states: &[(&str, Option<&str>)]) -> Vec<(String, Option<String>)> {
    states.iter().map(|(u, c)| ((*u).to_owned(), c.map(str::to_owned))).collect()
}

async fn bird(v: &BotVoice, states: &[(&str, Option<&str>)], t: i64) -> laravel::Result<Option<i64>> {
    v.early_bird(&place(states), t).await
}

#[test]
fn botvoice() {
    let options = Options {
        tables: vec![
            "voice_clips", "lone_birds", "roast_bags", "settings", "game_nights", "rooms", "voice_segments", "lobby_prompts", "sessions", "night_attendance",
            "fleeting", "ready_rooms", "game_aliases", "games",
        ],
        discord: Some(Stub { first_id: 70000, routes: vec![no_voice_state(), lobby_only()], ..Stub::default() }),
        clock: ClockMode::Test,
        env: vec![("BOT_VOICE", "true")],
        ..Options::default()
    };
    Harness::run("botvoice.test.json", options, async |h| {
        // ---------------------------------------------------------------- the eleven edge cases
        h.scenario("1. join → ready → 3 s → play → end → 3 s → leave, in that order with those gaps (a night's start: the jingle, then its line)", async |s| {
            let fx = start(s).await;
            in_voice(s, &[("a", "room"), ("b", "room")]).await; // two of us: a night start waits for two
            speaking(s, async || {
                voice(s).await.night_started(DAY, "room", "World of Warcraft").await;
                joined(s, &fx, 1).await;
                s.advance(Duration::from_secs(60)).await;
            })
            .await;
            let f = &fx.fake;
            assert_eq!(f.at("join"), [0]);
            assert_eq!(f.at("ready"), [500]);
            assert_eq!(f.at("play")[0] - f.at("ready")[0], 3000); // ready → 3 s → the first sound
            let plays = f.details("play");
            assert_eq!(plays[0], "♪night");
            // the rest is one of the start lines, about this game, span by span
            assert!(START.iter().any(|l| spoken(&lines::fill(l, &game("World of Warcraft"))) == plays[1..]));
            for i in 1..plays.len() {
                assert_eq!(f.at("play")[i], f.at("end")[i - 1]); // back to back
            }
            assert_eq!(f.at("leave")[0] - f.at("end").last().unwrap(), 3000); // the last sound → 3 s → leave
            let mut order = vec!["join", "ready"];
            for _ in &plays {
                order.extend(["play", "end"]);
            }
            order.push("leave");
            assert_eq!(f.events().iter().map(|e| e.what).collect::<Vec<_>>(), order);
            Ok(())
        })
        .await;

        h.scenario("2. a connection that never becomes ready is given up at 10 s, with one alert; the caller never waited", async |s| {
            let fx = start(s).await;
            owner(s).await;
            fx.fake.set(|k| k.ready_after = None);
            in_voice(s, &[("a", "room"), ("b", "room")]).await;
            speaking(s, async || {
                let v = voice(s).await;
                v.night_started(DAY, "room", "R.E.P.O.").await;
                assert_eq!(s.service::<Clock>().await.now_ms(), t0()); // queued, and back at once
                joined(s, &fx, 1).await;
                s.advance(Duration::from_secs(15)).await;
                // the next thing still gets its visit
                fx.fake.set(|k| k.ready_after = Some(500));
                v.say("room", vec![Part::line("Still here.")], "test").await.unwrap();
                joined(s, &fx, 2).await;
                s.advance(Duration::from_secs(30)).await;
            })
            .await;
            settle_alerts(s).await;
            assert_eq!(fx.fake.timeline()[..2], [(0, "join", "room".into()), (10_000, "leave", "room".into())]);
            assert_eq!(fx.fake.count("play"), 1);
            let dms = dms(s);
            assert_eq!(dms.len(), 1);
            assert!(dms[0].to_string().contains("speaking in voice"));
            Ok(())
        })
        .await;

        h.scenario("3. everyone leaves while it's speaking: it stops and leaves at once", async |s| {
            let fx = start(s).await;
            fx.fake.set(|k| k.clip_ms = Some(5000));
            in_voice(s, &[("a", "room")]).await;
            speaking(s, async || {
                voice(s).await.say("room", vec![Part::line("A long line.")], "test").await.unwrap();
                joined(s, &fx, 1).await;
                s.advance(Duration::from_millis(4500)).await; // a second into the clip
                s.service::<Presence>().await.update("a", None);
                real(50).await;
                s.advance(Duration::from_secs(30)).await;
            })
            .await;
            assert_eq!(
                fx.fake.timeline(),
                [(0, "join", "room".into()), (500, "ready", "room".into()), (3500, "play", "A long line.".into()), (4500, "leave", "room".into())]
            );
            Ok(())
        })
        .await;

        h.scenario("4. two things for two channels: one visit each, in order, never in two channels at once; two for one channel: one visit", async |s| {
            let fx = start(s).await;
            in_voice(s, &[("a", "room1"), ("b", "room2"), ("c", "room0")]).await;
            speaking(s, async || {
                let v = voice(s).await;
                v.say("room0", vec![Part::line("Busy.")], "zero").await.unwrap(); // under way while the rest comes in
                joined(s, &fx, 1).await;
                v.say("room1", vec![Part::line("First.")], "one").await.unwrap();
                v.say("room2", vec![Part::line("Second.")], "two").await.unwrap();
                v.say("room1", vec![Part::line("Also first.")], "three").await.unwrap();
                s.advance(Duration::from_secs(10)).await;
                joined(s, &fx, 2).await;
                s.advance(Duration::from_millis(8600)).await; // room1 done at 18.5 s: room2's line is 18.6 s old, still fresh
                joined(s, &fx, 3).await;
                s.advance(Duration::from_secs(20)).await;
            })
            .await;
            let f = &fx.fake;
            assert_eq!(f.details("join"), ["room0", "room1", "room2"]);
            assert_eq!(f.details("leave"), ["room0", "room1", "room2"]);
            let (joins, leaves) = (f.at("join"), f.at("leave"));
            for i in 1..joins.len() {
                assert!(joins[i] >= leaves[i - 1]);
            }
            assert_eq!(f.details("play"), ["Busy.", "First.", "Also first.", "Second."]);
            Ok(())
        })
        .await;

        h.scenario("5. something queued more than 20 s before its turn is dropped; younger is still said", async |s| {
            let fx = start(s).await;
            fx.fake.set(|k| k.clip_ms = Some(20_000));
            in_voice(s, &[("a", "room1"), ("b", "room2"), ("c", "room3")]).await;
            speaking(s, async || {
                let v = voice(s).await;
                v.say("room1", vec![Part::line("A very long line.")], "long").await.unwrap();
                joined(s, &fx, 1).await;
                v.say("room2", vec![Part::line("Too late.")], "stale").await.unwrap(); // its turn comes at 26.5 s
                s.advance(Duration::from_secs(10)).await;
                v.say("room3", vec![Part::line("In time.")], "fresh").await.unwrap(); // queued at 10 s: 16.5 s old at its turn
                s.advance(Duration::from_secs(17)).await;
                joined(s, &fx, 2).await;
                s.advance(Duration::from_secs(30)).await;
            })
            .await;
            assert_eq!(fx.fake.details("join"), ["room1", "room3"]);
            assert!(logged(s, "voice: dropped stale for room2, 27 s old"));
            Ok(())
        })
        .await;

        h.scenario("6. the 30-second cap fires even if playback hangs", async |s| {
            let fx = start(s).await;
            fx.fake.set(|k| k.clip_ms = None);
            in_voice(s, &[("a", "room")]).await;
            speaking(s, async || {
                voice(s).await.say("room", vec![Part::line("Stuck.")], "test").await.unwrap();
                joined(s, &fx, 1).await;
                s.advance(Duration::from_millis(29_999)).await;
                assert_eq!(fx.fake.count("leave"), 0);
                s.advance(Duration::from_millis(1)).await;
                until(|| fx.fake.count("leave") == 1, "the cap").await; // while the term still runs
            })
            .await;
            assert_eq!(
                fx.fake.timeline(),
                [(0, "join", "room".into()), (500, "ready", "room".into()), (3500, "play", "Stuck.".into()), (30_000, "leave", "room".into())]
            );
            assert!(logged(s, "the 30 s cap ended the visit"));
            Ok(())
        })
        .await;

        h.scenario("7. the term ends (shutdown, or leadership lost) while connected: it leaves first, and makes sure Discord has it out", async |s| {
            let fx = start(s).await;
            fx.fake.set(|k| k.clip_ms = None);
            let link: Arc<VoiceLink> = s.service::<VoiceLink>().await.into();
            let sent = Arc::new(Mutex::new(Vec::<Value>::new()));
            in_voice(s, &[("a", "room")]).await;
            let into = sent.clone();
            link.attach(Arc::new(move |p| {
                into.lock().unwrap().push(p);
                Box::pin(async {})
            }));
            speaking(s, async || {
                voice(s).await.say("room", vec![Part::line("Bye.")], "test").await.unwrap();
                joined(s, &fx, 1).await;
                link.self_state(&json!({ "guild_id": "guild", "user_id": "app", "channel_id": "room" })).await; // Discord shows us there
                s.advance(Duration::from_secs(5)).await;
            })
            .await; // the term ends here
            assert_eq!(fx.fake.timeline().last().unwrap(), &(5000, "leave", "room".into()));
            assert_eq!(*sent.lock().unwrap(), [json!({ "op": 4, "d": { "guild_id": "guild", "channel_id": null, "self_mute": false, "self_deaf": false } })]);
            link.detach();
            // and after the term, nothing more is queued
            assert!(!voice(s).await.say("room", vec![Part::line("Hello?")], "test").await?);
            Ok(())
        })
        .await;

        // 8. (startup while Discord still shows the bot in a channel) is in gateway.rs: it needs the gateway.

        // the HQ panel's 🔇 button is WP3's (interactions): its taps are v.toggle here, the stranger's tap left out
        h.scenario("9. the toggle is off: no joins at all, no lines drawn; the HQ panel's 🔇 flips it", async |s| {
            let fx = start(s).await;
            in_voice(s, &[("a", "room"), ("b", "lobby")]).await;
            speaking(s, async || -> laravel::Result<()> {
                let v = voice(s).await;
                assert!(v.enabled().await?); // BOT_VOICE=on (the test bot)
                let tap = hub_tap(s, "a").await;
                assert!(tap.to_string().contains("Bot voice: off"), "{tap}");
                assert!(!v.enabled().await?);
                v.night_started(DAY, "room", "R.E.P.O.").await;
                v.latecomer("room", "a", 12).await;
                v.lobby_asked().await;
                assert!(!v.say("room", vec![Part::line("Hi.")], "test").await?);
                real(100).await;
                s.advance(Duration::from_secs(60)).await;
                // someone taps it back on
                assert!(v.toggle("b").await?);
                assert!(hub_tap(s, "stranger").await.to_string().contains("for the trio"));
                assert!(v.enabled().await?);
                Ok(())
            })
            .await?;
            assert_eq!(fx.fake.count("join"), 0);
            assert_eq!(count_rows("roast_bags").await?, 0);
            assert_eq!(app::settings::get("bot_voice").await?, Some(json!({ "on": true, "by": "b" })));
            Ok(())
        })
        .await;

        h.scenario("9. BOT_VOICE: on means on until someone taps it; unset or off means off (production ships off)", async |_| {
            let base = [
                ("DATABASE_URL", "x"),
                ("DISCORD_TOKEN", "x"),
                ("DISCORD_PUBLIC_KEY", "x"),
                ("DISCORD_APP_ID", "x"),
                ("INGEST_SECRET", "x"),
                ("ADMIN_SECRET", "x"),
                ("GUILD_ID", "g"),
                ("CHANNEL_ID", "c"),
                ("GAME_CHANNEL_ID", "gn"),
                ("PLAYERS", "a"),
                ("LOBBY_CHANNEL_ID", "l"),
                ("VOICE_CATEGORY_ID", "v"),
            ];
            let read = |extra: Option<&str>| {
                app::config::AppConfig::load(|k| if k == "BOT_VOICE" { extra.map(str::to_owned) } else { base.iter().find(|(x, _)| *x == k).map(|(_, v)| (*v).to_owned()) })
                    .expect("config")
                    .bot_voice
            };
            assert!(read(Some("on")));
            assert!(!read(Some("off")));
            assert!(!read(None));
            Ok(())
        })
        .await;

        h.scenario("10. the bot alone in a room: the room still wraps up on its 15 minutes, and plan 01 sees no gathering or session", async |s| {
            let _fx = start(s).await;
            let presence = s.service::<Presence>().await;
            let t = t0_sec();
            let (created, seen) = (t - 600, t);
            db::query!("INSERT INTO rooms (channel_id, game, created_at, last_seen) VALUES ('r1', 'R.E.P.O.', {created}, {seen})").insert().await?;
            presence.snapshot(&[]);
            let w = s.service::<Live>().await.watch();
            // the bot ("app", the application's own user) in the room alone, and in the Lobby with one of us
            presence.snapshot(&place(&[("app", Some("r1")), ("a", Some("lobby"))]));
            real(300).await;
            presence.update("app", Some("lobby")); // the bot moves to the Lobby: two "people" there, for a minute
            real(300).await;
            s.advance(Duration::from_secs(60)).await;
            real(300).await;
            presence.update("a", None);
            presence.update("app", Some("r1")); // and back to the room, alone
            real(300).await;
            s.advance(Duration::from_millis(14 * 60_000 - 1000)).await;
            real(300).await;
            let archived = || async { db::query!("SELECT archived_at FROM rooms").select_one().await.map(|r| r.unwrap().try_get::<Option<i64>>("archived_at").unwrap()) };
            assert_eq!(archived().await?, None);
            s.advance(Duration::from_secs(2)).await;
            real(500).await;
            w.close().await;
            assert_eq!(archived().await?, Some(t + 15 * 60)); // last_seen + 15 min, as if the bot weren't there
            assert_eq!(count_rows("sessions").await?, 0);
            assert_eq!(count_rows("lobby_prompts").await?, 0);
            let users: Vec<String> = db::query!("SELECT user_id FROM voice_segments").select().await?.iter().map(|r| r.try_get("user_id").unwrap()).collect();
            assert_eq!(users, ["a"]); // not in voice stats
            Ok(())
        })
        .await;

        h.scenario("11. a clip that isn't cached and can't be made: no speech, no alert storm (one alert); a night's start plays its jingle alone", async |s| {
            let fx = start(s).await;
            owner(s).await;
            fx.tts.fail(true);
            in_voice(s, &[("a", "room"), ("b", "room")]).await;
            speaking(s, async || {
                let v = voice(s).await;
                for n in [1, 2, 3] {
                    v.say("room", vec![Part::line(&format!("Line number {n}."))], &format!("line {n}")).await.unwrap();
                }
                until(|| s.logs().iter().any(|l| l.contains("voice: nothing to say")), "the lines given up").await;
                real(200).await;
                assert_eq!(fx.fake.count("join"), 0);
                v.night_started(DAY, "room", "R.E.P.O.").await;
                joined(s, &fx, 1).await;
                s.advance(Duration::from_secs(30)).await;
            })
            .await;
            settle_alerts(s).await;
            let dms = dms(s);
            assert_eq!(dms.len(), 1);
            assert!(dms[0].to_string().contains("making the bot's speech"));
            assert_eq!(fx.fake.details("play"), ["♪night"]);
            Ok(())
        })
        .await;

        // ---------------------------------------------------------------- the moments, from where they happen
        // moments 1 and 2 through game night (WP5's port); moment 3 through spontaneous play (WP6)
        h.scenario("moment 1: a night's start with nobody in the room waits for two of us (after the ping)", async |s| {
            let fx = start(s).await;
            let t = t0_sec();
            let start_at = t - 5;
            db::query!("INSERT INTO games (name, emoji, added_at) VALUES ('R.E.P.O.', '📦', 'x')").insert().await?;
            db::query!("INSERT INTO game_nights (day, stage, game, start_at, message_id) VALUES ({DAY}, 'set', 'R.E.P.O.', {start_at}, 'card')").insert().await?;
            in_voice(s, &[("a", "elsewhere")]).await;
            speaking(s, async || {
                s.service::<GameNight>().await.maintain().await.expect("maintain"); // the start the timer missed
                until(|| logged(s, "waits for two of us"), "the wait").await;
            })
            .await;
            let room: String = db::query!("SELECT channel_id FROM rooms").select_one().await?.expect("the night's room").try_get("channel_id")?;
            let ping = s.calls().iter().any(|c| c.method == "POST" && c.path == "/channels/gn/messages" && c.body.as_ref().is_some_and(|b| b.to_string().contains("starts now")));
            assert!(ping);
            assert!(logged(s, &format!("voice: night start {DAY} waits for two of us in {room}")));
            assert!(!logged(s, &format!("voice: queued night start {DAY}"))); // nothing played to an empty room
            assert_eq!(fx.fake.count("join"), 0);
            Ok(())
        })
        .await;
        h.scenario("moment 2: a latecomer in the night's room hears how late they are", async |s| {
            let fx = start(s).await;
            let t = t0_sec();
            let (start_at, created) = (t - 12 * 60 - 30, t - 12 * 60);
            db::query!("INSERT INTO game_nights (day, stage, game, start_at, reminded, message_id) VALUES ({DAY}, 'set', 'R.E.P.O.', {start_at}, true, 'card')").insert().await?;
            db::query!("INSERT INTO rooms (channel_id, game, day, created_at) VALUES ('r1', 'R.E.P.O.', {DAY}, {created})").insert().await?;
            in_voice(s, &[("a", "r1")]).await;
            speaking(s, async || {
                let late = s.service::<LateSlips>().await;
                let done = late.watch().await.expect("the watch");
                assert_eq!(done.get("arrived"), Some(&json!(["a"])), "{done:?}");
                joined(s, &fx, 1).await;
                s.advance(Duration::from_secs(30)).await;
                assert!(late.watch().await.expect("the watch").is_empty()); // once
                real(100).await;
            })
            .await;
            assert_eq!(fx.fake.count("join"), 1);
            let said = fx.fake.details("play");
            let late = Values { who: Some("a"), mins: Some(12), ..Values::default() };
            assert!(LATE.iter().any(|l| spoken(&lines::fill(l, &late)) == said));
            Ok(())
        })
        .await;
        h.scenario("moment 3: the Lobby question is asked aloud; on auto-move the bot stays silent", async |s| {
            let fx = start(s).await;
            let t = t0_sec();
            db::query!("INSERT INTO games (name, emoji, added_at, plays) VALUES ('World of Warcraft', '🐉', 'x', 3)").insert().await?;
            let since = t - 60;
            db::query!("INSERT INTO voice_segments (user_id, channel_id, started_at, last_seen) VALUES ('a', 'lobby', {since}, {t}), ('b', 'lobby', {since}, {t})").insert().await?;
            let place: app::live::Where = vec![("a".into(), Some("lobby".into())), ("b".into(), Some("lobby".into()))];
            in_voice(s, &[("a", "lobby"), ("b", "lobby")]).await;
            let sp = s.service::<app::spontaneous::Spontaneous>().await;
            let err = |e: app::voice::Error| laravel::Error::msg(e.js());
            speaking(s, async || -> laravel::Result<()> {
                sp.react(&place, Some(t), None).await.map_err(err)?;
                joined(s, &fx, 1).await;
                s.advance(Duration::from_secs(30)).await;
                // the next gathering, all playing the same game: straight to its room, no voice
                db::query!("DELETE FROM lobby_prompts").delete().await?;
                let p = s.service::<Presence>().await;
                let wow = [app::presence::Activity { kind: 0, name: "World of Warcraft".into() }];
                p.set_activities("a", &wow);
                p.set_activities("b", &wow);
                sp.with_presences(true).react(&place, Some(t + 40), None).await.map_err(err)?;
                real(200).await;
                Ok(())
            })
            .await?;
            let state = db::query!("SELECT state FROM lobby_prompts").select_as::<String>().await?;
            assert_eq!(state.first().map(String::as_str), Some("moved"));
            assert_eq!(fx.fake.details("join"), ["lobby"]);
            assert!(LOBBY.iter().any(|l| spoken(l) == fx.fake.details("play")));
            Ok(())
        })
        .await;

        // ---------------------------------------------------------------- moment 4: the lone early bird
        h.scenario("moment 4: alone before a locked-in night, for a random 4 to 9 minutes: a beep, then one line, for them", async |s| {
            let fx = start(s).await;
            let t = t0_sec();
            night(2 * 3600).await?;
            segment("a", "lobby", t, None).await?;
            in_voice(s, &[("a", "lobby")]).await;
            speaking(s, async || -> laravel::Result<()> {
                let v = voice(s).await;
                let here = [("a", Some("lobby"))];
                let due = bird(&v, &here, t).await?.unwrap();
                assert!((4 * 60..=9 * 60).contains(&(due - t)));
                assert_eq!(bird(&v, &here, t + 60).await?, Some(due)); // the same wait, however often it looks
                assert_eq!(bird(&v, &here, due - 1).await?, Some(due));
                assert_eq!(fx.fake.count("join"), 0);
                assert_eq!(bird(&v, &here, due).await?, None);
                joined(s, &fx, 1).await;
                s.advance(Duration::from_secs(30)).await;
                Ok(())
            })
            .await?;
            let plays = fx.fake.details("play");
            assert_eq!(plays[0], "♪beep");
            let f = lines::family(EARLY, EARLY_PERSONAL, "a");
            assert!(f.fits.iter().any(|l| spoken(&lines::fill(l, &Values { who: Some("a"), ..Values::default() })) == plays[1..]));
            Ok(())
        })
        .await;

        h.scenario("moment 4: someone who sat alone before a restart is counted from when they got there; the night's room counts too", async |s| {
            let fx = start(s).await;
            let t = t0_sec();
            night(3600).await?;
            let created = t - 600;
            db::query!("INSERT INTO rooms (channel_id, game, created_at) VALUES ('r1', 'R.E.P.O.', {created})").insert().await?;
            db::query!("INSERT INTO rooms (channel_id, game, created_at) VALUES ('r2', 'Other', {created})").insert().await?;
            segment("b", "r1", t - 20 * 60, None).await?; // in the night's room for 20 minutes
            segment("c", "lobby", t - 30 * 60, Some(t - 15 * 60)).await?; // left 15 minutes ago
            in_voice(s, &[("b", "r1")]).await;
            speaking(s, async || -> laravel::Result<()> {
                let v = voice(s).await;
                assert_eq!(bird(&v, &[("b", Some("r2"))], t).await?, None); // another game's room isn't "here"
                assert_eq!(bird(&v, &[("b", Some("r1"))], t).await?, None); // alone 15 min already: due, said now
                joined(s, &fx, 1).await;
                s.advance(Duration::from_secs(30)).await;
                Ok(())
            })
            .await?;
            assert_eq!(fx.fake.details("join"), ["r1"]);
            Ok(())
        })
        .await;

        h.scenario("moment 4: not with the night more than 3 h away, not with no night, not once it has started", async |s| {
            let fx = start(s).await;
            let t = t0_sec();
            segment("a", "lobby", t, None).await?;
            speaking(s, async || -> laravel::Result<()> {
                let v = voice(s).await;
                let here = [("a", Some("lobby"))];
                assert_eq!(bird(&v, &here, t).await?, None); // no night
                night(3 * 3600 + 60).await?;
                assert_eq!(bird(&v, &here, t).await?, None); // 3 h 1 min away
                assert!(bird(&v, &here, t + 61).await?.is_some()); // now 3 h away: in the window
                db::query!("UPDATE game_nights SET reminded = true").update().await?;
                assert_eq!(bird(&v, &here, t + 61).await?, None); // started
                real(100).await;
                Ok(())
            })
            .await?;
            assert_eq!(fx.fake.count("join"), 0);
            assert_eq!(count_rows("lone_birds").await?, 0);
            Ok(())
        })
        .await;

        h.scenario("moment 4: once per person per night", async |s| {
            let fx = start(s).await;
            let t = t0_sec();
            night(2 * 3600).await?;
            segment("a", "lobby", t - 3600, None).await?;
            in_voice(s, &[("a", "lobby")]).await;
            speaking(s, async || -> laravel::Result<()> {
                let v = voice(s).await;
                let here = [("a", Some("lobby"))];
                assert_eq!(bird(&v, &here, t).await?, None);
                joined(s, &fx, 1).await;
                s.advance(Duration::from_secs(30)).await;
                // they leave and come back, alone again for an hour
                assert_eq!(bird(&v, &[], t + 60).await?, None);
                assert_eq!(bird(&v, &here, t + 3600).await?, None);
                assert_eq!(bird(&v, &here, t + 2 * 3600 - 60).await?, None);
                // someone else still gets theirs
                segment("b", "lobby", t + 3600, None).await?;
                s.service::<Presence>().await.update("b", Some("lobby"));
                assert_eq!(bird(&v, &[("b", Some("lobby"))], t + 3600 + 9 * 60).await?, None);
                joined(s, &fx, 2).await;
                s.advance(Duration::from_secs(30)).await;
                Ok(())
            })
            .await?;
            assert_eq!(fx.fake.count("join"), 2);
            assert_eq!(s.logs().iter().filter(|l| l.contains("voice: queued early bird")).count(), 2); // one each, never a second for a
            let mut users: Vec<String> = db::query!("SELECT user_id FROM lone_birds").select().await?.iter().map(|r| r.try_get("user_id").unwrap()).collect();
            users.sort();
            assert_eq!(users, ["a", "b"]);
            Ok(())
        })
        .await;

        h.scenario("moment 4: not if someone else joins first", async |s| {
            let fx = start(s).await;
            let t = t0_sec();
            night(2 * 3600).await?;
            segment("a", "lobby", t, None).await?;
            speaking(s, async || -> laravel::Result<()> {
                let v = voice(s).await;
                let due = bird(&v, &[("a", Some("lobby"))], t).await?.unwrap();
                assert_eq!(bird(&v, &[("a", Some("lobby")), ("b", Some("lobby"))], due - 10).await?, None); // b joined before the bot came
                assert_eq!(bird(&v, &[("a", Some("lobby")), ("b", Some("elsewhere"))], due).await?, None); // anyone in voice counts, anywhere
                real(100).await;
                Ok(())
            })
            .await?;
            assert_eq!(fx.fake.count("join"), 0);
            assert_eq!(count_rows("lone_birds").await?, 0);
            Ok(())
        })
        .await;

        h.scenario("moment 4: off with the toggle", async |s| {
            let fx = start(s).await;
            let t = t0_sec();
            night(2 * 3600).await?;
            segment("a", "lobby", t - 3600, None).await?;
            speaking(s, async || -> laravel::Result<()> {
                let v = voice(s).await;
                v.toggle("a").await?;
                assert_eq!(bird(&v, &[("a", Some("lobby"))], t).await?, None);
                real(100).await;
                Ok(())
            })
            .await?;
            assert_eq!(fx.fake.count("join"), 0);
            assert_eq!(count_rows("lone_birds").await?, 0);
            Ok(())
        })
        .await;

        h.scenario("moment 4: nothing at all while no term is running (another copy leads)", async |s| {
            let _fx = start(s).await;
            let t = t0_sec();
            night(2 * 3600).await?;
            segment("a", "lobby", t - 3600, None).await?;
            let v = voice(s).await;
            assert_eq!(bird(&v, &[("a", Some("lobby"))], t).await?, None);
            v.night_started(DAY, "room", "R.E.P.O.").await;
            assert_eq!(count_rows("roast_bags").await?, 0);
            assert_eq!(count_rows("lone_birds").await?, 0);
            Ok(())
        })
        .await;

        // ---------------------------------------------------------------- the clip cache, and making clips ahead
        h.scenario(
            "a span is made once and cached (its prosody is part of it); ahead of time, the Gemini lines are made a few a minute (none while off)",
            async |s| {
                let fx = start(s).await;
                let clips = s.service::<Clips>().await;
                let span = Span { voice: "lt-LT-LeonasNeural".into(), text: "Labas.".into(), ..Span::default() };
                assert_eq!(clips.cached(&span).await?, None);
                assert_eq!(clips.get(&span, None).await.unwrap(), b"Labas.");
                assert_eq!(clips.get(&span, None).await.unwrap(), b"Labas.");
                assert_eq!(*fx.tts.synths.lock().unwrap(), ["Labas."]);
                assert_eq!(clips.cached(&Span { rate: Some(50), ..span.clone() }).await?, None); // the same words, faster: another clip
                let row = db::query!("SELECT voice, text, engine FROM voice_clips").select_one().await?.unwrap();
                let col = |c: &str| row.try_get::<String>(c).unwrap();
                assert_eq!([col("voice"), col("text"), col("engine")], ["lt-LT-LeonasNeural", "Labas.", "edge"]);

                night(3600).await?;
                let v = voice(s).await;
                let gemini_lines = START.iter().filter(|l| l.starts_with("[gemini:")).count();
                assert_eq!(v.prewarm().await?, 4);
                assert_eq!(v.prewarm().await?, gemini_lines - 4);
                assert_eq!(v.prewarm().await?, 0); // all made
                let made = db::query!("SELECT engine, text FROM voice_clips WHERE voice LIKE 'gemini:%'").select().await?;
                assert_eq!(made.len(), gemini_lines);
                assert!(made.iter().all(|r| r.try_get::<String>("engine").unwrap() == "gemini" && r.try_get::<String>("text").unwrap().contains("R.E.P.O.")));
                v.toggle("a").await?;
                assert_eq!(v.prewarm().await?, 0);
                Ok(())
            },
        )
        .await;

        h.scenario("a line already in the cache plays even with the speech engine down", async |s| {
            let fx = start(s).await;
            in_voice(s, &[("a", "room"), ("b", "room")]).await; // two of us: a night start waits for two
            // a Gemini line made ahead: plays even with the engine down
            night(3600).await?;
            let gemini = *START.iter().find(|l| l.starts_with("[gemini:")).unwrap();
            voice(s).await.prewarm().await?;
            fx.tts.fail(true);
            let bag = app::json::json_text(&json!([gemini]));
            db::query!("INSERT INTO roast_bags (pool, queue, last_line) VALUES ('voice:start', {bag}::jsonb, NULL)").insert().await?;
            speaking(s, async || {
                voice(s).await.night_started(DAY, "room", "R.E.P.O.").await;
                joined(s, &fx, 1).await;
                s.advance(Duration::from_secs(30)).await;
            })
            .await;
            assert_eq!(fx.fake.details("play"), ["♪night".to_owned(), lines::plain_text(&lines::parse(&lines::fill(gemini, &game("R.E.P.O."))))]);
            Ok(())
        })
        .await;

        h.scenario("clips made ahead are Gemini's lines only; Gemini down (or its day used up) stops the round", async |s| {
            let fx = start(s).await;
            night(3600).await?;
            let v = voice(s).await;
            fx.tts.fail(true);
            assert_eq!(v.prewarm().await?, 1); // one try, then wait for the next minute
            real(50).await;
            Ok(())
        })
        .await;

        h.scenario("a night start with one of us (or nobody) in the room waits, no line drawn, and plays when the second arrives", async |s| {
            let fx = start(s).await;
            in_voice(s, &[("a", "room")]).await;
            speaking(s, async || -> laravel::Result<()> {
                let v = voice(s).await;
                v.night_started(DAY, "room", "R.E.P.O.").await;
                real(50).await;
                assert_eq!(fx.fake.count("join"), 0);
                assert_eq!(count_rows("roast_bags").await?, 0); // no line used up meanwhile
                in_voice(s, &[("a", "room"), ("b", "room")]).await;
                v.early_bird(&place(&[("a", Some("room")), ("b", Some("room")), ("c", None)]), t0_sec() + 60).await?;
                joined(s, &fx, 1).await;
                s.advance(Duration::from_secs(30)).await;
                Ok(())
            })
            .await?;
            assert_eq!(fx.fake.details("play")[0], "♪night");
            Ok(())
        })
        .await;

        h.scenario("a night begun on the spot (⚡ Now) with no grace saved: arriving 2 min in is no latecomer (27 Nov)", async |s| {
            let fx = start(s).await;
            let t = t0_sec() - 140;
            // locked and started the same second (as production's 19:00:39 night), no gn:grace row (started on an older copy)
            db::query!("INSERT INTO game_nights (day, stage, game, start_at, stage_at, reminded, message_id) VALUES ({DAY}, 'set', 'R.E.P.O.', {t}, {t}, true, 'card')").insert().await?;
            db::query!("INSERT INTO rooms (channel_id, game, day, created_at) VALUES ('r1', 'R.E.P.O.', {DAY}, {t})").insert().await?;
            in_voice(s, &[("a", "r1")]).await;
            let done = s.service::<LateSlips>().await.watch().await.expect("the watch");
            assert_eq!(done.get("arrived"), Some(&json!(["a"])), "{done:?}");
            real(100).await;
            assert_eq!(fx.fake.count("join"), 0); // nobody spoken to
            Ok(())
        })
        .await;

        h.scenario("🔊 every spoken line is written in #game-night as it starts (no mentions); a visit nobody hears writes nothing (29 Nov)", async |s| {
            let fx = start(s).await;
            in_voice(s, &[("a", "room"), ("b", "room")]).await;
            speaking(s, async || {
                let v = voice(s).await;
                let parts = vec![
                    Part::line("‹Labas,› Koral. ‖ ⟦de:Pünktlichkeit ist eine Tugend.⟧"),
                    Part::Line(lines::SpokenLine { line: "⟦it:Finalmente!⟧ Koral.".into(), translation: Some("Finally! Koral.".into()) }),
                ];
                v.say("room", parts, "test").await.unwrap();
                joined(s, &fx, 1).await;
                s.advance(Duration::from_millis(3600)).await;
                real(50).await;
                s.advance(Duration::from_secs(30)).await;
                // a connection that never gets ready: nothing said, nothing written
                fx.fake.set(|k| k.ready_after = None);
                v.say("room", vec![Part::line("Nobody hears this.")], "test 2").await.unwrap();
                joined(s, &fx, 2).await;
                s.advance(Duration::from_secs(15)).await;
                real(50).await;
            })
            .await;
            let posts: Vec<Value> = s
                .calls()
                .into_iter()
                .filter(|c| c.method == "POST" && c.path == "/channels/gn/messages")
                .filter_map(|c| c.body)
                .filter(|b| b["content"].as_str().is_some_and(|t| t.starts_with('🔊')))
                .collect();
            assert_eq!(
                posts.iter().map(|b| b["content"].as_str().unwrap()).collect::<Vec<_>>(),
                ["🔊 voice: “Labas, Koral. Pünktlichkeit ist eine Tugend.”", "🔊 voice: “Finalmente! Koral.”\n*Finally! Koral.*"]
            );
            for b in &posts {
                assert_eq!(b["allowed_mentions"], json!({ "parse": [] }));
                assert_eq!(b["flags"].as_i64().unwrap_or(0), 0); // an ordinary message: it makes a sound
            }
            Ok(())
        })
        .await;
    });
}
