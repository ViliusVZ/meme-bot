//! `bot/test/botvoice.test.ts`: the bot speaks (plan 03). WP8a ports the clip cache and the clips
//! made ahead (clips.rs); the visits, the moments and the 🔇 toggle are the voice package's (WP8b),
//! listed here as not ported for it to fill in.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use app::clips::Clips;
use app::clock::Clock;
use app::lines::{START, Span};
use app::rng::Rng;
use app::testing::{ClockMode, Harness, Options, Stub, no_voice_state};
use app::tts::{Engine, Speech, SynthOptions, Tts, TtsUnavailable};
use async_trait::async_trait;
use laravel::db;
use serde_json::json;

const WP8B: &str = "WP8b: the visit queue, voice connection and moments (botvoice.rs)";
const T0: &str = "2026-11-13T15:00:00Z"; // Friday 17:00 in Vilnius
const DAY: &str = "2026-11-13";
const T0_SEC: i64 = 1_763_046_000;

/// botvoice.test.ts's FakeTts: the audio says only what was said.
#[derive(Default)]
struct FakeTts {
    fails: bool,
    synths: Mutex<Vec<String>>,
}

#[async_trait]
impl Tts for FakeTts {
    async fn synth(&self, text: &str, voice: &str, options: &SynthOptions) -> Result<Speech, TtsUnavailable> {
        let mut synths = self.synths.lock().unwrap();
        if self.fails {
            synths.push("✗".into());
            let detail = ["refused", "timed out", "closed early", "no audio"][synths.len() % 4];
            return Err(TtsUnavailable { engine: "edge".into(), detail: detail.into() });
        }
        synths.push(if options.spare == Some(false) { format!("{text} (ahead)") } else { text.to_owned() });
        Ok(Speech { audio: text.as_bytes().to_vec(), engine: if voice.starts_with("gemini:") { Engine::Gemini } else { Engine::Edge } })
    }

    async fn pcm(&self, _: &str, _: &str) -> Result<Vec<i16>, TtsUnavailable> {
        Ok(vec![0; 2400])
    }
}

async fn clips(s: &app::testing::Scenario, tts: Arc<FakeTts>) -> Clips {
    Clips::new(tts, (*s.service::<Clock>().await).clone())
}

/// A night locked in for `starts_in` seconds after T0 (`night(startsIn)`).
async fn night(starts_in: i64) -> laravel::Result<()> {
    let start = T0_SEC + starts_in;
    db::query!("INSERT INTO game_nights (day, stage, game, start_at, message_id) VALUES ({DAY}, 'set', 'R.E.P.O.', {start}, 'card')").insert().await?;
    Ok(())
}

#[test]
fn botvoice() {
    let options = Options {
        tables: vec![
            "voice_clips", "lone_birds", "roast_bags", "settings", "game_nights", "rooms", "voice_segments", "lobby_prompts", "sessions", "night_attendance",
            "fleeting", "ready_rooms", "game_aliases", "games",
        ],
        // fx.ts routes.lobbyOnly too: nothing WP8a ports talks to Discord
        discord: Some(Stub { first_id: 70000, routes: vec![no_voice_state()], ..Stub::default() }),
        clock: ClockMode::Test,
        env: vec![("BOT_VOICE", "true")],
        ..Options::default()
    };
    Harness::run("botvoice.test.json", options, async |h| {
        h.not_ported("1. join → ready → 3 s → play → end → 3 s → leave, in that order with those gaps (a night's start: the jingle, then its line)", WP8B);
        h.not_ported("2. a connection that never becomes ready is given up at 10 s, with one alert; the caller never waited", WP8B);
        h.not_ported("3. everyone leaves while it's speaking: it stops and leaves at once", WP8B);
        h.not_ported("4. two things for two channels: one visit each, in order, never in two channels at once; two for one channel: one visit", WP8B);
        h.not_ported("5. something queued more than 20 s before its turn is dropped; younger is still said", WP8B);
        h.not_ported("6. the 30-second cap fires even if playback hangs", WP8B);
        h.not_ported("7. the term ends (shutdown, or leadership lost) while connected: it leaves first, and makes sure Discord has it out", WP8B);
        h.not_ported("9. the toggle is off: no joins at all, no lines drawn; the HQ panel's 🔇 flips it", WP8B);
        h.not_ported("9. BOT_VOICE: on means on until someone taps it; unset or off means off (production ships off)", WP8B);
        h.not_ported("10. the bot alone in a room: the room still wraps up on its 15 minutes, and plan 01 sees no gathering or session", WP8B);
        h.not_ported("11. a clip that isn't cached and can't be made: no speech, no alert storm (one alert); a night's start plays its jingle alone", WP8B);
        h.not_ported("moment 1: a night's start with nobody in the room waits for two of us (after the ping)", WP8B);
        h.not_ported("moment 2: a latecomer in the night's room hears how late they are", WP8B);
        h.not_ported("moment 3: the Lobby question is asked aloud; on auto-move the bot stays silent", WP8B);
        h.not_ported("moment 4: alone before a locked-in night, for a random 4 to 9 minutes: a beep, then one line, for them", WP8B);
        h.not_ported("moment 4: someone who sat alone before a restart is counted from when they got there; the night's room counts too", WP8B);
        h.not_ported("moment 4: not with the night more than 3 h away, not with no night, not once it has started", WP8B);
        h.not_ported("moment 4: once per person per night", WP8B);
        h.not_ported("moment 4: not if someone else joins first", WP8B);
        h.not_ported("moment 4: off with the toggle", WP8B);
        h.not_ported("moment 4: nothing at all while no term is running (another copy leads)", WP8B);
        h.scenario(
            "a span is made once and cached (its prosody is part of it); ahead of time, the Gemini lines are made a few a minute (none while off)",
            async |s| {
                s.set_time(T0).await;
                let tts = Arc::new(FakeTts::default());
                let clips = clips(s, tts.clone()).await;
                let span = Span { voice: "lt-LT-LeonasNeural".into(), text: "Labas.".into(), ..Span::default() };
                assert_eq!(clips.cached(&span).await?, None);
                assert_eq!(clips.get(&span, None).await.unwrap(), b"Labas.");
                assert_eq!(clips.get(&span, None).await.unwrap(), b"Labas.");
                assert_eq!(*tts.synths.lock().unwrap(), ["Labas."]);
                assert_eq!(clips.cached(&Span { rate: Some(50), ..span.clone() }).await?, None); // the same words, faster: another clip
                let row = db::query!("SELECT voice, text, engine FROM voice_clips").select_one().await?.unwrap();
                let col = |c: &str| row.try_get::<String>(c).unwrap();
                assert_eq!([col("voice"), col("text"), col("engine")], ["lt-LT-LeonasNeural", "Labas.", "edge"]);

                night(3600).await?;
                let rng = (*s.service::<Rng>().await).clone();
                let known = Mutex::new(HashSet::new());
                let gemini_lines = START.iter().filter(|l| l.starts_with("[gemini:")).count();
                assert_eq!(clips.prewarm(&rng, &known).await?, 4);
                assert_eq!(clips.prewarm(&rng, &known).await?, gemini_lines - 4);
                assert_eq!(clips.prewarm(&rng, &known).await?, 0); // all made
                let made = db::query!("SELECT engine, text FROM voice_clips WHERE voice LIKE 'gemini:%'").select().await?;
                assert_eq!(made.len(), gemini_lines);
                assert!(made.iter().all(|r| r.try_get::<String>("engine").unwrap() == "gemini" && r.try_get::<String>("text").unwrap().contains("R.E.P.O.")));
                // v.toggle("a") is botvoice's (WP8b): its write, and the caller's 🔇 check before prewarm
                app::settings::put_db_now("bot_voice", &json!({ "on": false, "by": "a" })).await?;
                assert_eq!(app::settings::get("bot_voice").await?, Some(json!({ "on": false, "by": "a" })));
                Ok(())
            },
        )
        .await;
        h.not_ported("a line already in the cache plays even with the speech engine down", WP8B);
        h.scenario("clips made ahead are Gemini's lines only; Gemini down (or its day used up) stops the round", async |s| {
            s.set_time(T0).await;
            night(3600).await?;
            let clips = clips(s, Arc::new(FakeTts { fails: true, ..FakeTts::default() })).await;
            let rng = (*s.service::<Rng>().await).clone();
            assert_eq!(clips.prewarm(&rng, &Mutex::new(HashSet::new())).await?, 1); // one try, then wait for the next minute
            tokio::time::sleep(Duration::from_millis(50)).await;
            Ok(())
        })
        .await;
        h.not_ported("a night start with one of us (or nobody) in the room waits, no line drawn, and plays when the second arrives", WP8B);
    });
}
