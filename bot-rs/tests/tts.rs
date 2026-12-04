//! `bot/test/tts.test.ts`: the speech engines and the spoken lines (plan 03). The Edge endpoint's
//! token against values the `edge-tts` Python package printed, the request it gets and the answer it
//! gives (on a fake WebSocket), every way it can fail as one typed error; Gemini's speech as the spare
//! (its PCM encoded to Ogg Opus, its own daily budget); and every spoken line checked as text.
//!
//! The Node recording predates three of the file's scenarios and one rename: those run as plain
//! tests at the end (`newer_*`), and the renamed one under the recording's old name.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use app::clips::clip_key;
use app::edgetoken::sec_ms_gec;
use app::lines::{self, EARLY, EARLY_PERSONAL, LATE, LATE_PERSONAL, LOBBY, START, Span, SpokenLine, Values};
use app::opusogg::{encode_ogg_opus, is_ogg, pcm_of};
use app::outbound::{NetworkError, Outbound, WebSocket, WebSockets, WsMessage};
use app::testing::{ClockMode, Harness, Options, Reply, Stub};
use app::tts::{EN_VOICE, Engine, GEMINI_DAILY, LT_VOICE, LiveTts, SynthOptions, Tts, edge_request, escape_xml, parse_binary_frame, parse_text_frame};
use app::voices::{self, Lang, cast_pool, contrasts, voice_info, voice_lang};
use async_trait::async_trait;
use base64::Engine as _;
use serde_json::{Value, json};

// ---------------------------------------------------------------- a fake endpoint

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Script {
    Answer,
    Silent,
    Close,
    NoAudio,
    Refuse,
}

#[derive(Default)]
struct Seen {
    urls: Vec<String>,
    headers: Vec<Vec<(String, String)>>,
    sent: Vec<String>,
}

fn text(path: &str) -> WsMessage {
    WsMessage::Text(format!("X-RequestId:r\r\nContent-Type:application/json; charset=utf-8\r\nPath:{path}\r\n\r\n{{}}"))
}

fn binary(path: &str, audio: &[u8], content_type: Option<&str>) -> Vec<u8> {
    let ct = content_type.map(|c| format!("Content-Type:{c}\r\n")).unwrap_or_default();
    let head = format!("X-RequestId:r\r\n{ct}Path:{path}\r\n").into_bytes();
    let mut out = vec![(head.len() >> 8) as u8, (head.len() & 0xff) as u8];
    out.extend_from_slice(&head);
    out.extend_from_slice(audio);
    out
}

const WEBM: Option<&str> = Some("audio/webm; codec=opus");

struct FakeSockets {
    script: Script,
    seen: Arc<Mutex<Seen>>,
}

struct FakeSocket {
    script: Script,
    seen: Arc<Mutex<Seen>>,
    replies: VecDeque<Result<WsMessage, NetworkError>>,
}

#[async_trait]
impl WebSockets for FakeSockets {
    async fn connect(&self, url: &str, headers: &[(String, String)]) -> Result<Box<dyn WebSocket>, NetworkError> {
        let mut seen = self.seen.lock().unwrap();
        seen.urls.push(url.to_owned());
        seen.headers.push(headers.to_vec());
        if self.script == Script::Refuse {
            return Err(NetworkError("An error occurred during Open".into()));
        }
        Ok(Box::new(FakeSocket { script: self.script, seen: self.seen.clone(), replies: VecDeque::new() }))
    }
}

#[async_trait]
impl WebSocket for FakeSocket {
    async fn send(&mut self, message: WsMessage) -> Result<(), NetworkError> {
        let n = {
            let mut seen = self.seen.lock().unwrap();
            seen.sent.push(match message {
                WsMessage::Text(t) => t,
                WsMessage::Binary(b) => String::from_utf8_lossy(&b).into_owned(),
            });
            seen.sent.len()
        };
        if n % 2 == 1 {
            return Ok(()); // the config message; the line comes next
        }
        let r = &mut self.replies;
        match self.script {
            Script::Answer => {
                for m in [
                    text("turn.start"),
                    text("response"),
                    WsMessage::Binary(binary("audio", &[1, 2, 3], WEBM)),
                    WsMessage::Binary(binary("audio", &[4, 5], WEBM)),
                    WsMessage::Binary(binary("audio", &[], None)),
                    text("turn.end"),
                ] {
                    r.push_back(Ok(m));
                }
            }
            Script::NoAudio => {
                r.push_back(Ok(text("turn.start")));
                r.push_back(Ok(text("turn.end")));
            }
            Script::Close => {
                r.push_back(Ok(text("turn.start")));
                r.push_back(Ok(WsMessage::Binary(binary("audio", &[1], WEBM))));
                r.push_back(Err(NetworkError("the socket closed with 1007".into())));
            }
            Script::Silent | Script::Refuse => {}
        }
        Ok(())
    }

    async fn next(&mut self) -> Option<Result<WsMessage, NetworkError>> {
        match self.replies.pop_front() {
            Some(m) => Some(m),
            None => std::future::pending().await,
        }
    }
}

/// The engine on a fake Edge (and, with a key, Gemini through the stub).
async fn engine(s: &app::testing::Scenario, script: Script, key: Option<&str>, seen: &Arc<Mutex<Seen>>) -> LiveTts {
    let clock = (*s.service::<app::clock::Clock>().await).clone();
    let outbound: Arc<dyn Outbound> = s.service::<dyn Outbound>().await.into();
    LiveTts::new(clock, outbound, Arc::new(FakeSockets { script, seen: seen.clone() }), key.map(|k| app::config::Secret::new(k.to_owned())))
}

const GEMINI: &str = "https://generativelanguage.googleapis.com/v1beta/models/gemini-3.8-flash-tts:generateContent";

/// A second (or more) of a 440 Hz tone, as Gemini's raw PCM.
fn tone(rate: u32, seconds: u32) -> Vec<i16> {
    (0..rate * seconds).map(|i| (8000.0 * (2.0 * std::f64::consts::PI * 440.0 * f64::from(i) / f64::from(rate)).sin()).round() as i16).collect()
}
fn bytes(pcm: &[i16]) -> Vec<u8> {
    pcm.iter().flat_map(|x| x.to_le_bytes()).collect()
}
fn b64(b: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(b)
}
fn wav(pcm: &[i16], rate: u32, channels: u16) -> Vec<u8> {
    let data = bytes(pcm);
    let mut h = Vec::new();
    h.extend_from_slice(b"RIFF");
    h.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    h.extend_from_slice(b"WAVEfmt ");
    h.extend_from_slice(&16u32.to_le_bytes());
    h.extend_from_slice(&1u16.to_le_bytes());
    h.extend_from_slice(&channels.to_le_bytes());
    h.extend_from_slice(&rate.to_le_bytes());
    h.extend_from_slice(&(rate * 2 * u32::from(channels)).to_le_bytes());
    h.extend_from_slice(&(2 * channels).to_le_bytes());
    h.extend_from_slice(&16u16.to_le_bytes());
    h.extend_from_slice(b"data");
    h.extend_from_slice(&(data.len() as u32).to_le_bytes());
    h.extend_from_slice(&data);
    h
}
fn answer(data: &str, mime: &str) -> Reply {
    Reply::json(json!({ "candidates": [{ "content": { "parts": [{ "inlineData": { "mimeType": mime, "data": data } }] } }] }))
}
const L16: &str = "audio/L16;codec=pcm;rate=24000";

/// The Opus packets of an Ogg file, its OpusHead, and each page's flags and granule.
struct Demuxed {
    head: Vec<u8>,
    packets: Vec<Vec<u8>>,
    pages: Vec<(u8, i64)>,
}

fn demux(ogg: &[u8]) -> Demuxed {
    let mut out = Demuxed { head: Vec::new(), packets: Vec::new(), pages: Vec::new() };
    let mut at = 0;
    let mut current = Vec::new();
    let mut all = Vec::new();
    while at < ogg.len() {
        assert_eq!(&ogg[at..at + 4], b"OggS");
        let segments = usize::from(ogg[at + 26]);
        let lacing = &ogg[at + 27..at + 27 + segments];
        out.pages.push((ogg[at + 5], i64::from_le_bytes(ogg[at + 6..at + 14].try_into().unwrap())));
        let mut body = at + 27 + segments;
        for &l in lacing {
            current.extend_from_slice(&ogg[body..body + usize::from(l)]);
            body += usize::from(l);
            if l < 255 {
                all.push(std::mem::take(&mut current));
            }
        }
        at = body;
    }
    out.head = all.remove(0);
    all.remove(0); // OpusTags
    out.packets = all;
    out
}

fn read_u32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

fn every() -> Vec<&'static str> {
    lines::every()
}

#[test]
fn tts() {
    let options = Options {
        tables: vec!["settings"],
        discord: Some(Stub { first_id: 80000, ..Stub::default() }),
        clock: ClockMode::Test,
        ..Options::default()
    };
    Harness::run("tts.test.json", options, async |h| {
        // ---------------------------------------------------------------- the endpoint's token
        h.scenario("the token matches the Python package's, for the same moments", async |_| {
            // edge_tts 7.3.1: generate_sec_ms_gec_v2(t)
            assert_eq!(sec_ms_gec(1_763_000_000.0), "3689BC1F78238B9A-DD2A2B71647FAA9B316154E46E5EEA92B85708C5C753EC77984ED8A78A848763");
            assert_eq!(sec_ms_gec(1_794_000_000.5), "6EA6AF6A0550F520-17E5A544A1EFE811EA5248AFBD9780637964201A6D3A15ADE53A30AB9D066A4F");
            assert_eq!(sec_ms_gec(1_800_000_123.0), "99E54519B490BE5C-E162DB0977FBDCB9B86DD8148BF1BCDC3C0303176CE39852A42B415935C20654");
            assert_eq!(sec_ms_gec(1_763_000_099.0), sec_ms_gec(1_763_000_000.0)); // one token per 5-minute window…
            assert_ne!(sec_ms_gec(1_763_000_100.0), sec_ms_gec(1_763_000_000.0)); // …and the next one starts on the dot
            Ok(())
        })
        .await;

        // ---------------------------------------------------------------- a fake endpoint
        h.scenario(
            "the Edge read-aloud endpoint (a fake one) > asks for WebM Opus in the given voice, the text escaped, with the browser's headers and this window's token; the audio comes back whole",
            async |s| {
                s.set_time("2026-11-13T07:00:00Z").await;
                let seen = Arc::new(Mutex::new(Seen::default()));
                let speech = engine(s, Script::Answer, None, &seen).await.synth("Tom & Jerry <3", LT_VOICE, &SynthOptions::default()).await.unwrap();
                assert_eq!(speech.audio, vec![1, 2, 3, 4, 5]);
                let seen = seen.lock().unwrap();
                assert!(seen.urls[0].contains("wss://speech.platform.bing.com/consumer/speech/synthesize/readaloud/edge/v1?TrustedClientToken=6A5AA1D4EAFF4E9FB37E23D68491D6F4&ConnectionId="));
                let at = app::clock::parse_ms("2026-11-13T07:00:00Z") as f64 / 1000.0;
                assert!(seen.urls[0].contains(&format!("&Sec-MS-GEC={}&Sec-MS-GEC-Version=2-143.0.3650.75", sec_ms_gec(at))));
                let header = |n: &str| seen.headers[0].iter().find(|(k, _)| k == n).map(|(_, v)| v.clone()).unwrap();
                assert_eq!(header("Origin"), "chrome-extension://jdiccldimpdaibmpdkjnbmckianbfold");
                assert!(header("User-Agent").contains("Edg/143.0.0.0"));
                assert!(regex::Regex::new("^muid=[0-9A-F]{32};$").unwrap().is_match(&header("Cookie")));
                assert!(seen.sent[0].contains("Path:speech.config"));
                assert!(seen.sent[0].contains(r#""outputFormat":"webm-24khz-16bit-mono-opus""#));
                assert!(seen.sent[1].contains("Path:ssml"));
                assert!(seen.sent[1].contains("<voice name='lt-LT-LeonasNeural'>"));
                assert!(seen.sent[1].contains("Tom &amp; Jerry &lt;3"));
                assert!(seen.sent[1].contains("X-Timestamp:Fri, 13 Nov 2026 07:00:00 GMTZ")); // the Z is Edge's own quirk
                Ok(())
            },
        )
        .await;

        h.scenario("the Edge read-aloud endpoint (a fake one) > closed before the end, no audio, refused, or no answer at all: each is TtsUnavailable", async |s| {
            let seen = Arc::new(Mutex::new(Seen::default()));
            for script in [Script::Close, Script::NoAudio, Script::Refuse] {
                let e = engine(s, script, None, &seen).await.synth("Tom & Jerry <3", LT_VOICE, &SynthOptions::default()).await.unwrap_err();
                assert_eq!(e.engine, "edge");
            }
            let e = engine(s, Script::NoAudio, None, &seen).await.synth("Tom & Jerry <3", LT_VOICE, &SynthOptions::default()).await.unwrap_err();
            assert_eq!(e.detail, "no audio in the answer");
            let silent = engine(s, Script::Silent, None, &seen).await;
            let opts = SynthOptions::default();
            let hung = silent.synth("Tom & Jerry <3", LT_VOICE, &opts);
            let (e, ()) = tokio::join!(hung, async {
                tokio::time::sleep(Duration::from_millis(50)).await; // open, asked, and no answer
                s.advance(Duration::from_secs(16)).await;
            });
            assert_eq!(e.unwrap_err().detail, "timed out");
            Ok(())
        })
        .await;

        // ---------------------------------------------------------------- Gemini, the spare engine
        h.scenario("Gemini's speech, the spare engine > Edge answers: Edge's WebM, and Gemini isn't asked", async |s| {
            let seen = Arc::new(Mutex::new(Seen::default()));
            let speech = engine(s, Script::Answer, Some("gemini-key"), &seen).await.synth("Hi", EN_VOICE, &SynthOptions::default()).await.unwrap();
            assert_eq!((speech.engine, is_ogg(&speech.audio)), (Engine::Edge, false));
            assert!(s.calls().iter().all(|c| c.path != GEMINI));
            Ok(())
        })
        .await;

        h.scenario("Gemini's speech, the spare engine > Edge down: the line comes from Gemini (Charon), as Ogg Opus in 20 ms mono packets", async |s| {
            let seen = Arc::new(Mutex::new(Seen::default()));
            let pcm = b64(&bytes(&tone(24000, 1)));
            s.answer_with(move |c| (c.path == GEMINI).then(|| answer(&pcm, L16)));
            let speech = engine(s, Script::Close, Some("gemini-key"), &seen).await.synth("Labas, Koral.", LT_VOICE, &SynthOptions::default()).await.unwrap();
            assert_eq!(speech.engine, Engine::Gemini);
            assert!(is_ogg(&speech.audio));
            let calls: Vec<_> = s.calls().into_iter().filter(|c| c.path == GEMINI).collect();
            assert_eq!(
                calls[0].body,
                Some(json!({ "contents": [{ "parts": [{ "text": "Labas, Koral." }] }], "generationConfig": { "responseModalities": ["AUDIO"], "speechConfig": { "voiceConfig": { "prebuiltVoiceConfig": { "voiceName": "Charon" } } } } }))
            );
            let d = demux(&speech.audio);
            assert_eq!((d.head[9], read_u32(&d.head, 12)), (1, 24000)); // mono, made from 24 kHz
            assert_eq!(d.packets.len(), 50); // a second, 20 ms each
            for p in &d.packets {
                let config = p[0] >> 3;
                let ms = if config < 12 {
                    [10.0, 20.0, 40.0, 60.0][usize::from(config % 4)]
                } else if config < 16 {
                    [10.0, 20.0][usize::from(config % 2)]
                } else {
                    [2.5, 5.0, 10.0, 20.0][usize::from(config % 4)]
                };
                assert_eq!((ms, p[0] & 4, p[0] & 3), (20.0, 0, 0));
            }
            Ok(())
        })
        .await;

        h.scenario(
            "Gemini's speech, the spare engine > Gemini's WAV is read for its rate; what can't be encoded, a refusal, no key or no budget left: TtsUnavailable, both reasons given",
            async |s| {
                let seen = Arc::new(Mutex::new(Seen::default()));
                let speak = async |script: Script, key: Option<&str>| engine(s, script, key, &seen).await.synth("Hi", EN_VOICE, &SynthOptions::default()).await;
                let budget = async || app::settings::get("gemini_tts_budget").await.unwrap().unwrap();
                s.set_time("2026-11-13T07:00:00Z").await;
                let w16 = b64(&wav(&tone(16000, 1), 16000, 1));
                s.answer_with(move |c| (c.path == GEMINI).then(|| answer(&w16, "audio/wav")));
                let speech = speak(Script::Close, Some("gemini-key")).await.unwrap();
                assert_eq!(read_u32(&demux(&speech.audio).head, 12), 16000);
                let w22 = b64(&wav(&tone(22050, 1), 22050, 1));
                s.answer_with(move |c| (c.path == GEMINI).then(|| answer(&w22, "audio/wav")));
                assert!(speak(Script::Close, Some("gemini-key")).await.unwrap_err().detail.contains("audio it can't encode (audio/wav)"));
                s.answer_with(|c| (c.path == GEMINI).then(|| Reply::status(429, json!({ "error": "quota" }))));
                let refused = speak(Script::Refuse, Some("gemini-key")).await.unwrap_err();
                assert_eq!(refused.engine, "edge, gemini");
                assert!(refused.detail.contains("429"));
                // a 429 is Google's own quota: the rest of the day is spent (no asking again every minute)
                assert_eq!(budget().await, json!({ "day": "2026-11-13", "used": GEMINI_DAILY }));
                app::settings::replace("gemini_tts_budget", &json!({ "day": "2026-11-13", "used": 3 })).await?;
                s.answer_with(|c| (c.path == GEMINI).then(|| Reply::json(json!({ "candidates": [] }))));
                assert!(speak(Script::Close, Some("gemini-key")).await.unwrap_err().detail.contains("no audio in the answer"));
                assert_eq!(speak(Script::Close, None).await.unwrap_err().engine, "edge"); // no key: Edge's failure as it was
                // the day's budget: GEMINI_DAILY lines, then no more until tomorrow
                assert_eq!(budget().await, json!({ "day": "2026-11-13", "used": 4 })); // every ask counted, refusals too
                app::settings::replace("gemini_tts_budget", &json!({ "day": "2026-11-13", "used": GEMINI_DAILY })).await?;
                let pcm = b64(&bytes(&tone(24000, 1)));
                s.answer_with(move |c| (c.path == GEMINI).then(|| answer(&pcm, L16)));
                let before = s.calls().len();
                assert!(speak(Script::Close, Some("gemini-key")).await.unwrap_err().detail.contains(&format!("today's {GEMINI_DAILY} lines are used up")));
                assert_eq!(s.calls().len(), before);
                s.set_time("2026-11-14T00:00:01Z").await;
                assert_eq!(speak(Script::Close, Some("gemini-key")).await.unwrap().engine, Engine::Gemini);
                Ok(())
            },
        )
        .await;

        h.scenario("PCM to Ogg Opus: whole pages, the first one a stream's start and the last one its end; raw PCM and WAV both read", async |_| {
            let ogg = encode_ogg_opus(&tone(48000, 3), 48000).unwrap();
            let d = demux(&ogg);
            assert_eq!(d.pages.iter().map(|p| p.0).collect::<Vec<_>>(), [2, 0, 0, 0, 4]); // head, tags, three seconds, the last one ending the stream
            assert_eq!(d.pages.last().unwrap().1, 312 + 150 * 960);
            assert_eq!(pcm_of(&[1, 0, 2], "audio/L16;codec=pcm;rate=24000").map(|p| (p.pcm, p.rate)), Some((vec![1], 24000)));
            assert_eq!(pcm_of(&[1, 0], "audio/L16;codec=pcm;rate=44100"), None);
            assert_eq!(pcm_of(&wav(&[5, 6], 24000, 2), "audio/wav"), None); // stereo
            assert_eq!(pcm_of(&wav(&[5, 6], 12000, 1), "audio/wav").map(|p| (p.pcm, p.rate)), Some((vec![5, 6], 12000)));
            Ok(())
        })
        .await;

        h.scenario("an answer's frames: text frames by their path; audio frames with their audio; the empty last one without", async |_| {
            let WsMessage::Text(end) = text("turn.end") else { unreachable!() };
            assert_eq!(parse_text_frame(&end).path.as_deref(), Some("turn.end"));
            assert_eq!(parse_text_frame(&end).audio, None);
            let f = parse_binary_frame(&binary("audio", &[9, 8], WEBM));
            assert_eq!((f.path.as_deref(), f.audio), (Some("audio"), Some(vec![9, 8])));
            let f = parse_binary_frame(&binary("audio", &[], None));
            assert_eq!((f.path.as_deref(), f.audio), (Some("audio"), None));
            let f = parse_binary_frame(&[1]);
            assert_eq!((f.path, f.audio), (None, None));
            assert_eq!(escape_xml("a<b>&\"c\"'\u{7}"), "a&lt;b&gt;&amp;&quot;c&quot;&apos; ");
            assert!(edge_request("Hi", EN_VOICE, "D", "id", &Default::default(), app::tts::FORMAT)[1].contains("X-RequestId:id\r\nContent-Type:application/ssml+xml\r\nX-Timestamp:DZ\r\nPath:ssml\r\n\r\n<speak"));
            Ok(())
        })
        .await;

        // ---------------------------------------------------------------- the spoken lines
        // (the recording's name: the test was renamed to "39 for a start (the Latin one went: no voice speaks Latin)" after it)
        h.scenario("the spoken lines > are as written: 40 for a start, 21 for latecomers, 8 for the Lobby, 30 for early birds", async |_| {
            let flat = |p: &[(&str, &[&str])]| p.iter().map(|(_, xs)| xs.len()).sum::<usize>();
            assert_eq!([START.len(), LATE.len() + flat(LATE_PERSONAL), LOBBY.len(), EARLY.len() + flat(EARLY_PERSONAL)], [39, 21, 8, 30]);
            assert!(START.iter().all(|l| l.contains("{game}"))); // every night start says the game
            let unique: std::collections::HashSet<_> = START.iter().collect();
            assert_eq!(unique.len(), START.len());
            assert_eq!(lines::SPOKEN_NAMES, [("306836805825593344", "Vithis"), ("212567787896307713", "Koral"), ("747902984003780651", "Ieva")]);
            Ok(())
        })
        .await;

        h.scenario("the spoken lines > never put a placeholder inside a Lithuanian span; {mins} always reads '{mins} minutes'; nothing that can't be read aloud", async |_| {
            let span = regex::Regex::new("‹[^›]*›|⟦[^⟧]*⟧").unwrap();
            let foreign = regex::Regex::new("⟦([a-z]{2}):").unwrap();
            for l in every() {
                for m in span.find_iter(l) {
                    assert!(!m.as_str().contains('{'), "{l}");
                }
                assert_eq!(l.matches('⟦').count(), l.matches('⟧').count());
                for c in foreign.captures_iter(l) {
                    assert!(["de", "es", "it", "pl", "ja", "fr"].contains(&&c[1]));
                }
                // a jingle and about ten seconds: short enough to say, slow ones shorter
                let p = lines::parse(&lines::fill(l, &Values { game: Some("World of Warcraft"), who: Some("212567787896307713"), mins: Some(12) }));
                let letters: usize = p.pieces.iter().map(|x| x.text.encode_utf16().count()).sum();
                assert!(letters <= if p.delivery == lines::Delivery::Slow { 105 } else { 150 }, "{l}");
                assert!(!p.pieces.is_empty());
                assert!(!l.replace("{mins} minutes", "").contains("{mins}"));
                assert_eq!(lines::clean(l), l); // no emoji, no markdown, no mentions
                assert_eq!(l.matches('‹').count(), l.matches('›').count());
            }
            Ok(())
        })
        .await;

        h.scenario("the spoken lines > fill in the person, the game and the minutes: 1 minute, 12 minutes", async |_| {
            let v = |who: Option<&'static str>, game: Option<&'static str>, mins: Option<i64>| Values { who, game, mins };
            assert_eq!(lines::fill("{who}, {mins} minutes late. We noticed.", &v(Some("212567787896307713"), None, Some(1))), "Koral, 1 minute late. We noticed.");
            assert_eq!(lines::fill("{L}, {mins} minutes late. ‹Vieną seriją, sakei.›", &v(None, None, Some(12))), "Ieva, 12 minutes late. ‹Vieną seriją, sakei.›");
            assert_eq!(lines::fill("{game}. ‹Pradedam.›", &v(None, Some("🐉 **World of Warcraft**"), None)), "World of Warcraft. ‹Pradedam.›");
            assert_eq!(lines::fill("Beep beep, {who}.", &v(Some("stranger"), None, None)), "Beep beep, you there.");
            Ok(())
        })
        .await;

        h.scenario("the spoken lines > split into what's said in which language, in order; an empty piece is dropped", async |_| {
            let piece = |lang, text: &str, handover| lines::Piece { lang, text: text.to_owned(), handover };
            assert_eq!(
                lines::parse("‹Labas,› Koral. Only 12 minutes late. ‹Rekordas.›"),
                lines::Parsed {
                    delivery: lines::Delivery::Plain,
                    gemini: None,
                    pieces: vec![piece(Lang::Lt, "Labas,", false), piece(Lang::En, "Koral. Only 12 minutes late.", false), piece(Lang::Lt, "Rekordas.", false)],
                }
            );
            assert_eq!(lines::parse("‹Tylu, ramu, jauku.› .").pieces, vec![piece(Lang::Lt, "Tylu, ramu, jauku.", false)]);
            Ok(())
        })
        .await;

        h.scenario("the spoken lines > a hand-over, a surprise language and a delivery tag", async |_| {
            let piece = |lang, text: &str, handover| lines::Piece { lang, text: text.to_owned(), handover };
            let p = lines::parse("[fast] We are gathered here ‖ to play WoW. ‖ ‹Amen.› ⟦de:Ordnung muss sein.⟧");
            assert_eq!(p.delivery, lines::Delivery::Fast);
            assert_eq!(
                p.pieces,
                vec![piece(Lang::En, "We are gathered here", false), piece(Lang::En, "to play WoW.", true), piece(Lang::Lt, "Amen.", true), piece(Lang::De, "Ordnung muss sein.", false)]
            );
            let g = lines::parse("[gemini: Say it like a herald] Hear ye! WoW begins!");
            assert_eq!((g.delivery, g.gemini.as_deref(), g.pieces.iter().map(|x| x.text.as_str()).collect::<Vec<_>>()), (lines::Delivery::Plain, Some("Say it like a herald"), vec!["Hear ye! WoW begins!"]));
            Ok(())
        })
        .await;

        // (the recording's name; the test is now "the cast (29 Nov): eight clear US/UK English voices; …")
        h.scenario("the spoken lines > the cast: every voice is known, every language has voices, a hand-over goes to the other gender and another language", async |_| {
            assert_eq!(
                cast_pool(Lang::En),
                ["en-US-ChristopherNeural", "en-US-BrianNeural", "en-US-GuyNeural", "en-US-AvaNeural", "en-US-EmmaNeural", "en-US-JennyNeural", "en-GB-RyanNeural", "en-GB-SoniaNeural"]
            );
            assert!(voices::english().iter().all(|v| v.locale == "en-US" || v.locale == "en-GB"));
            assert_eq!(cast_pool(Lang::Lt), ["lt-LT-LeonasNeural", "lt-LT-OnaNeural"]);
            for lang in Lang::ALL {
                let pool = cast_pool(lang);
                assert!(pool.len() >= 2);
                let unique: std::collections::HashSet<_> = pool.iter().collect();
                assert_eq!(unique.len(), pool.len());
                for v in &pool {
                    assert_eq!(voice_lang(v), Some(lang)); // never a voice reading a language not its own
                }
            }
            let mut codes: Vec<_> = voices::native().iter().map(|(l, _)| l.code()).collect();
            codes.sort_unstable();
            assert_eq!(codes, ["de", "es", "fr", "it", "ja", "lt", "pl"]);
            let brian = "en-US-BrianNeural";
            assert!(contrasts(brian, &cast_pool(Lang::En)).iter().all(|v| voice_info(v).unwrap().gender == voices::Gender::F && v != brian));
            assert_eq!(contrasts("lt-LT-LeonasNeural", &cast_pool(Lang::Lt)), ["lt-LT-OnaNeural"]);
            Ok(())
        })
        .await;

        h.scenario("the spoken lines > text read aloud is cleaned: no emoji, markdown, small print or mentions", async |_| {
            assert_eq!(lines::clean("🎮 **R.E.P.O.** with <@212567787896307713> in <#123> 🔥\n-# small print"), "R.E.P.O. with Koral in the channel");
            assert_eq!(lines::clean("~~Party~~ _Pooper_ `x` <:pog:123> 🇱🇹"), "Party Pooper x");
            Ok(())
        })
        .await;

        h.scenario("the spoken lines > '1 minute' is singular", async |_| {
            assert_eq!([lines::minutes_text(1), lines::minutes_text(2), lines::minutes_text(45)], ["1 minute", "2 minutes", "45 minutes"]);
            Ok(())
        })
        .await;
    });
}

// ---------------------------------------------------------------- newer than the Node recording

fn vals() -> Values<'static> {
    Values { game: Some("World of Warcraft"), who: Some("306836805825593344"), mins: Some(12) }
}

/// "the spoken lines > every piece of every line can only be cast to a voice of its own language, from the allowed list"
#[test]
fn newer_every_piece_can_only_be_cast_to_its_own_language() {
    let allowed: std::collections::HashSet<String> = voices::english().into_iter().chain(voices::native().into_iter().flat_map(|(_, v)| v)).map(|v| v.name).collect();
    for l in every() {
        for piece in lines::parse(&lines::fill(l, &Values { game: Some("World of Warcraft"), who: Some("212567787896307713"), mins: Some(12) })).pieces {
            let pool = cast_pool(piece.lang);
            assert!(!pool.is_empty());
            for v in pool {
                assert!(allowed.contains(&v));
                assert_eq!(voice_lang(&v), Some(piece.lang));
            }
        }
    }
}

/// "the spoken lines > every line with a span in another language carries its English; the facts stay outside the spans"
#[test]
fn newer_every_foreign_line_carries_its_english() {
    let markup = regex::Regex::new(r"[‹›⟦⟧‖\[]").unwrap();
    for l in every() {
        let foreign = l.contains('⟦');
        assert_eq!(lines::translation_of(l).is_some(), foreign, "{l}");
        let Some(en) = lines::translation_of(l) else { continue };
        assert!(!markup.is_match(en));
        for ph in ["{game}", "{who}", "{mins} minutes"] {
            assert_eq!(en.contains(ph), l.contains(ph)); // same facts as the line
        }
    }
}

/// "the spoken lines > the #game-night line: the words as spoken, no markup left, names plain; foreign lines get their English in italics"
#[test]
fn newer_the_game_night_line() {
    let bad = regex::Regex::new(r"[‹›⟦⟧‖]|\[(slow|fast|whisper|shout|gemini)|<@|\{").unwrap();
    for l in every() {
        let post = lines::spoken_post("⚔️ World of Warcraft", &lines::spoken_line(l, &vals()));
        assert!(post.starts_with("🔊 ⚔️ World of Warcraft: “"));
        assert!(!bad.is_match(&post), "{post}");
        assert_eq!(post.split('\n').count(), if l.contains('⟦') { 2 } else { 1 });
    }
    let post = |room: &str, raw: &str, v: &Values<'_>| lines::spoken_post(room, &lines::spoken_line(raw, v));
    assert_eq!(
        post("⚔️ World of Warcraft", "Attention please. Flight {game} is now boarding at gate three. ‖ ‹Keleiviai, prašome nesivėluoti.›", &vals()),
        "🔊 ⚔️ World of Warcraft: “Attention please. Flight World of Warcraft is now boarding at gate three. Keleiviai, prašome nesivėluoti.”"
    );
    assert_eq!(
        post("🛋️ Lobby", "⟦de:Was spielen wir?⟧ ‖ The buttons are in game night.", &Values::default()),
        "🔊 🛋️ Lobby: “Was spielen wir? The buttons are in game night.”\n*What are we playing? The buttons are in game night.*"
    );
    assert_eq!(post("⚔️ World of Warcraft", "[gemini: Say it like a herald] Hear ye! {game} begins!", &vals()), "🔊 ⚔️ World of Warcraft: “Hear ye! World of Warcraft begins!”");
    assert_eq!(
        post("⚔️ World of Warcraft", "⟦it:Finalmente!⟧ {who}, {mins} minutes late. ⟦it:Mamma mia.⟧", &vals()),
        "🔊 ⚔️ World of Warcraft: “Finalmente! Vithis, 12 minutes late. Mamma mia.”\n*Finally! Vithis, 12 minutes late. Mamma mia.*"
    );
}

// ---------------------------------------------------------------- parity with what Node makes (fixtures)

/// Every pool line through `fill`, `parse`, `spokenLine` and `spokenPost`, against what the Node
/// code made of it (`tests/fixtures/wp8a/lines.json`, printed by the Node source at port time).
#[test]
fn every_line_as_node_makes_it() {
    let fx: Value = serde_json::from_str(&std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/wp8a/lines.json")).unwrap()).unwrap();
    let lines_fx = fx["lines"].as_array().unwrap();
    assert_eq!(lines_fx.len(), every().len());
    let v = Values { game: Some("🐉 **World of Warcraft**"), who: Some("306836805825593344"), mins: Some(12) };
    for (f, l) in lines_fx.iter().zip(every()) {
        assert_eq!(f["raw"], l);
        assert_eq!(lines::fill(l, &v), f["filled"].as_str().unwrap());
        assert_eq!(lines::fill(l, &Values { who: Some("212567787896307713"), mins: Some(1), ..Values::default() }), f["one"].as_str().unwrap());
        let said = lines::spoken_line(l, &v);
        assert_eq!(said, SpokenLine { line: f["said"]["line"].as_str().unwrap().to_owned(), translation: f["said"]["translation"].as_str().map(str::to_owned) });
        assert_eq!(lines::translation_of(l), f["translation"].as_str());
        let p = lines::parse(&said.line);
        let delivery = match p.delivery {
            lines::Delivery::Plain => "plain",
            lines::Delivery::Slow => "slow",
            lines::Delivery::Fast => "fast",
            lines::Delivery::Whisper => "whisper",
            lines::Delivery::Shout => "shout",
        };
        let parsed = json!({
            "delivery": delivery,
            "gemini": p.gemini,
            "pieces": p.pieces.iter().map(|x| json!({ "lang": x.lang.code(), "text": x.text, "handover": x.handover })).collect::<Vec<_>>(),
        });
        assert_eq!(parsed, f["parsed"], "{l}");
        assert_eq!(lines::spoken_post("⚔️ World of Warcraft", &said), f["post"].as_str().unwrap());
    }
    for c in fx["cleans"].as_array().unwrap() {
        assert_eq!(lines::clean(c["text"].as_str().unwrap()), c["clean"].as_str().unwrap(), "{c}");
    }
    assert_eq!(lines::coming_line("c", &["306836805825593344", "x"], "123", " (for 🎮 **WoW**)"), fx["coming"].as_str().unwrap());
}

/// The token at more moments, against the Node port's output (itself checked against Python's).
#[test]
fn the_token_at_more_moments() {
    let fx: Vec<(f64, String)> = serde_json::from_str(&std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/wp8a/edgetoken.json")).unwrap()).unwrap();
    for (t, token) in fx {
        assert_eq!(sec_ms_gec(t), token, "at {t}");
    }
}

/// The jingles decode to WebM (EBML) and the clip key is sha256 of voice, text and how.
#[test]
fn jingles_and_clip_keys() {
    for clip in [&*app::jingles::NIGHT, &*app::jingles::BEEP_CLIP] {
        assert_eq!(&clip[..4], [0x1a, 0x45, 0xdf, 0xa3]);
        assert!(!is_ogg(clip));
        // Edge's WebM path: the jingles are WebM Opus too, so they decode to samples
        assert!(!app::opusogg::webm_to_pcm(clip, 48000).unwrap().is_empty());
    }
    let plain = Span { voice: "lt-LT-LeonasNeural".into(), text: "Labas.".into(), ..Span::default() };
    use sha2::Digest as _;
    assert_eq!(clip_key(&plain), hex::encode(sha2::Sha256::digest("lt-LT-LeonasNeural\nLabas.")));
    let faster = Span { rate: Some(50), ..plain.clone() };
    assert_eq!(clip_key(&faster), hex::encode(sha2::Sha256::digest("lt-LT-LeonasNeural\nLabas.\n50|0|0|")));
    assert_eq!(clip_key(&Span { rate: Some(0), ..plain.clone() }), clip_key(&plain));
}

// ---------------------------------------------------------------- casting (botvoice.ts `cast`), as a library

struct FirstFit(Mutex<Vec<(String, Vec<String>)>>);

#[async_trait]
impl voices::Draw for FirstFit {
    async fn draw(&self, family: &str, _all: &[String], fits: &[String]) -> laravel::Result<String> {
        self.0.lock().unwrap().push((family.to_owned(), fits.to_vec()));
        Ok(fits[0].clone())
    }
}

struct Nothing;

#[async_trait]
impl voices::Cached for Nothing {
    async fn cached(&self, _: &Span) -> laravel::Result<Option<Vec<u8>>> {
        Ok(None)
    }
}

#[tokio::test]
async fn a_line_is_cast_piece_by_piece_from_its_own_languages_bag() {
    let bags = FirstFit(Mutex::new(Vec::new()));
    let cast = voices::cast("[slow] We are gathered here ‖ to play WoW. ‹Amen.› ⟦de:Ordnung muss sein.⟧", &bags, &Nothing).await.unwrap();
    let got: Vec<_> = cast.iter().map(|c| (c.span.voice.as_str(), c.span.text.as_str(), c.span.rate, c.lang)).collect();
    assert_eq!(
        got,
        [
            ("en-US-ChristopherNeural", "We are gathered here", Some(-12), Some(Lang::En)),
            // a hand-over: the other gender
            ("en-US-AvaNeural", "to play WoW.", Some(-12), Some(Lang::En)),
            ("lt-LT-LeonasNeural", "Amen.", Some(-12), Some(Lang::Lt)),
            ("de-DE-ChristophNeural", "Ordnung muss sein.", Some(-12), Some(Lang::De)),
        ]
    );
    let asked = bags.0.lock().unwrap();
    assert_eq!(asked.iter().map(|(f, _)| f.as_str()).collect::<Vec<_>>(), ["voice:cast:en", "voice:cast:en", "voice:cast:lt", "voice:cast:de"]);
    // no hand-over: anyone but the last voice (another language's voice is never "the last" here)
    assert_eq!(asked[2].1, cast_pool(Lang::Lt));
    assert_eq!(cast[1].fallback().unwrap().voice, "en-US-BrianNeural");
    assert_eq!(cast[2].fallback(), None); // already the safe Lithuanian voice
    assert_eq!(cast[0].describe(), "en-US-ChristopherNeural (-12%/0Hz/0%): \"We are gathered here\"");
}

#[test]
fn a_long_line_is_read_faster_but_never_more_than_15_percent() {
    let words = |n: usize| "abcdefghij ".repeat(n);
    // 120 letters fit in 10 s; slow but too long reads at its own speed
    assert_eq!(voices::fitted_rate(&lines::parse(&format!("[slow] {}", words(11)))), 0);
    assert_eq!(voices::fitted_rate(&lines::parse(&words(10))), 0);
    assert_eq!(voices::fitted_rate(&lines::parse(&format!("{}abc", words(12)))), 13); // 135 letters: ceil(12.5)
    assert_eq!(voices::fitted_rate(&lines::parse(&words(30))), 15);
    assert_eq!(voices::fitted_rate(&lines::parse("[fast] short")), 12);
}
