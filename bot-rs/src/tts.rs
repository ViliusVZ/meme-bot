//! Port of `tts.ts`: speech synthesis for the bot's voice (plan 03). Microsoft's neural voices
//! through the Edge read-aloud endpoint, the protocol the `edge-tts` Python package speaks: one
//! WebSocket per line, a config message and the SSML out, the audio back in binary frames until
//! `turn.end`. No account and no key, but unofficial: every failure is one typed error
//! ([`TtsUnavailable`]) and the clip cache (clips.rs) keeps every line already spoken.
//!
//! The audio is WebM Opus (`webm-24khz-16bit-mono-opus`, the only Opus format the endpoint serves).
//!
//! Gemini (`gemini-3.8-flash-tts`) on the GEMINI_API_KEY, at most 20 lines a day (its own budget in
//! `settings`): the spare engine when Edge doesn't answer (voice Charon), and the voice of lines
//! with a Gemini direction. It gives back PCM, encoded here to Ogg Opus (opusogg.rs).
//!
//! Every request goes through the outbound boundaries: HTTP through [`Outbound`], the socket
//! through [`WebSockets`]; time through the [`Clock`]. The connection and request ids are random
//! hex, as Node's `randomUUID` was: they come from a [`Rng`] of their own, so they never move the
//! app's seeded sequence (Node's `randomUUID` didn't touch Effect's `Random` either).

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use serde_json::{Value, json};

use crate::clock::Clock;
use crate::config::Secret;
use crate::edgetoken::{CHROMIUM_FULL_VERSION, SEC_MS_GEC_VERSION, TRUSTED_CLIENT_TOKEN, sec_ms_gec};
use crate::json::json_text;
use crate::opusogg::{encode_ogg_opus, pcm_of, webm_to_pcm};
use crate::outbound::{Outbound, Request, WebSockets, WsMessage};
use crate::rng::Rng;

pub const EN_VOICE: &str = "en-US-BrianMultilingualNeural";
pub const LT_VOICE: &str = "lt-LT-LeonasNeural";
pub const FORMAT: &str = "webm-24khz-16bit-mono-opus";
/// A voicemail's samples: Edge's WebM Opus decoded, mono 16-bit at this rate.
pub const PCM_RATE: u32 = 24000;
const WSS: &str = "wss://speech.platform.bing.com/consumer/speech/synthesize/readaloud/edge/v1";
/// A line takes 1-4 s; the caller's own deadline is usually shorter.
const SYNTH_TIMEOUT: Duration = Duration::from_secs(15);
const OPEN_TIMEOUT: Duration = Duration::from_secs(5);
pub const GEMINI_TTS: &str = "gemini-3.8-flash-tts";
pub const GEMINI_VOICE: &str = "Charon";
/// Lines a day through Gemini, at most (Edge is the engine; this is the spare).
pub const GEMINI_DAILY: i64 = 20;
const GEMINI_TIMEOUT: Duration = Duration::from_secs(15);
/// Longer than that, a Gemini reading isn't kept (Edge reads the line).
pub const GEMINI_MAX_SECONDS: f64 = 15.0;
/// The settings key of Gemini's daily budget, `{day, used}` (UTC day).
pub const BUDGET: &str = "gemini_tts_budget";

/// Which engine made a clip (`voice_clips.engine`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Engine {
    Edge,
    Gemini,
}

impl Engine {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Edge => "edge",
            Self::Gemini => "gemini",
        }
    }
}

/// A span's audio, and which engine made it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Speech {
    pub audio: Vec<u8>,
    pub engine: Engine,
}

/// The speech engine didn't give us audio (unreachable, refused, changed its protocol, timed out).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TtsUnavailable {
    pub engine: String,
    pub detail: String,
}

impl TtsUnavailable {
    fn edge(detail: impl Into<String>) -> Self {
        Self { engine: "edge".into(), detail: detail.into() }
    }
    fn gemini(detail: impl Into<String>) -> Self {
        Self { engine: "gemini".into(), detail: detail.into() }
    }
}

impl std::fmt::Display for TtsUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "TtsUnavailable: {}: {}", self.engine, self.detail)
    }
}

impl std::error::Error for TtsUnavailable {}

/// Edge's prosody: rate and volume in percent, pitch in Hz, all relative to the voice's own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Prosody {
    pub rate: Option<i64>,
    pub pitch: Option<i64>,
    pub volume: Option<i64>,
}

/// `synth`'s options.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SynthOptions {
    /// `Some(false)`: Edge only, no Gemini spare (clips made ahead).
    pub spare: Option<bool>,
    pub prosody: Prosody,
    /// A Gemini direction (for the `gemini:<Name>` voices).
    pub style: Option<String>,
}

/// The speech engine (`Tts` in tts.ts). A trait so tests can swap in a fake one.
#[async_trait]
pub trait Tts: Send + Sync {
    /// One span of a line in one voice: WebM Opus from Edge, or (Edge failing, `spare` not false)
    /// Ogg Opus from Gemini. `gemini:<Name>` voices always go to Gemini, with `style`, never a spare.
    async fn synth(&self, text: &str, voice: &str, options: &SynthOptions) -> Result<Speech, TtsUnavailable>;
    /// 📞 A line as plain 24 kHz samples from Edge (no cache, no spare engine): a voicemail's audio.
    async fn pcm(&self, text: &str, voice: &str) -> Result<Vec<i16>, TtsUnavailable>;
}

/// The text as SSML content: XML's five specials escaped, and the control characters the service
/// refuses blanked.
#[must_use]
pub fn escape_xml(text: &str) -> String {
    let blanked: String = text
        .chars()
        .map(|c| if matches!(c, '\u{0}'..='\u{8}' | '\u{b}' | '\u{c}' | '\u{e}'..='\u{1f}') { ' ' } else { c })
        .collect();
    blanked.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&apos;")
}

fn signed(n: Option<i64>, unit: &str) -> String {
    let n = n.unwrap_or(0);
    format!("{}{n}{unit}", if n >= 0 { "+" } else { "" })
}

/// The two messages a synthesis sends: the audio format, then the line.
#[must_use]
pub fn edge_request(text: &str, voice: &str, date: &str, request_id: &str, prosody: &Prosody, format: &str) -> [String; 2] {
    [
        format!(
            "X-Timestamp:{date}\r\nContent-Type:application/json; charset=utf-8\r\nPath:speech.config\r\n\r\n{{\"context\":{{\"synthesis\":{{\"audio\":{{\"metadataoptions\":{{\"sentenceBoundaryEnabled\":\"false\",\"wordBoundaryEnabled\":\"false\"}},\"outputFormat\":\"{format}\"}}}}}}}}\r\n"
        ),
        format!(
            "X-RequestId:{request_id}\r\nContent-Type:application/ssml+xml\r\nX-Timestamp:{date}Z\r\nPath:ssml\r\n\r\n<speak version='1.0' xmlns='http://www.w3.org/2001/10/synthesis' xml:lang='en-US'><voice name='{voice}'><prosody pitch='{}' rate='{}' volume='{}'>{}</prosody></voice></speak>",
            signed(prosody.pitch, "Hz"),
            signed(prosody.rate, "%"),
            signed(prosody.volume, "%"),
            escape_xml(text)
        ),
    ]
}

/// The endpoint's URL for a moment (unix ms): the token is the 5-minute window's.
#[must_use]
pub fn edge_url(ms: i64, connection_id: &str) -> String {
    format!(
        "{WSS}?TrustedClientToken={TRUSTED_CLIENT_TOKEN}&ConnectionId={connection_id}&Sec-MS-GEC={}&Sec-MS-GEC-Version={SEC_MS_GEC_VERSION}",
        sec_ms_gec(ms as f64 / 1000.0)
    )
}

/// The browser's headers (`EDGE_HEADERS`), in order.
#[must_use]
pub fn edge_headers() -> Vec<(String, String)> {
    let major = CHROMIUM_FULL_VERSION.split('.').next().unwrap_or_default();
    [
        ("Pragma", "no-cache".to_owned()),
        ("Cache-Control", "no-cache".to_owned()),
        ("Origin", "chrome-extension://jdiccldimpdaibmpdkjnbmckianbfold".to_owned()),
        (
            "User-Agent",
            format!("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{major}.0.0.0 Safari/537.36 Edg/{major}.0.0.0"),
        ),
        ("Accept-Encoding", "gzip, deflate, br, zstd".to_owned()),
        ("Accept-Language", "en-US,en;q=0.9".to_owned()),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect()
}

/// `headerOf`: the text between the first and second colon of the line whose name matches.
fn header_of(head: &str, name: &str) -> Option<String> {
    head.split("\r\n").map(|l| l.split(':').collect::<Vec<_>>()).find(|p| p[0] == name).and_then(|p| p.get(1).map(|s| (*s).to_owned()))
}

/// One frame of the answer: the `Path` it's on, and its audio if it carries some.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub path: Option<String>,
    pub audio: Option<Vec<u8>>,
}

/// A text frame.
#[must_use]
pub fn parse_text_frame(frame: &str) -> Frame {
    // `frame.slice(0, frame.indexOf("\r\n\r\n"))`: with no blank line, all but the last character
    let head = match frame.find("\r\n\r\n") {
        Some(i) => &frame[..i],
        None => frame.char_indices().last().map_or("", |(i, _)| &frame[..i]),
    };
    Frame { path: header_of(head, "Path"), audio: None }
}

/// A binary frame: two bytes of header length, the header, then the audio.
#[must_use]
pub fn parse_binary_frame(frame: &[u8]) -> Frame {
    if frame.len() < 2 {
        return Frame { path: None, audio: None };
    }
    let length = (usize::from(frame[0]) << 8) | usize::from(frame[1]);
    let end = (2 + length).min(frame.len());
    let head = String::from_utf8_lossy(&frame[2..end]);
    let path = header_of(&head, "Path");
    // the stream ends with an audio frame that has no Content-Type and no data
    let audio = (path.as_deref() == Some("audio") && header_of(&head, "Content-Type").is_some_and(|t| !t.is_empty())).then(|| frame[end..].to_vec());
    Frame { path, audio }
}

/// "Fri, 13 Nov 2026 07:00:00 GMT" (`Date.prototype.toUTCString`).
fn utc_string(ms: i64) -> String {
    let ts = laravel::time::Timestamp::from_millisecond(ms).unwrap_or(laravel::time::Timestamp::UNIX_EPOCH);
    ts.strftime("%a, %d %b %Y %H:%M:%S GMT").to_string()
}

/// The production engine: Edge, with Gemini as the spare.
pub struct LiveTts {
    clock: Clock,
    outbound: Arc<dyn Outbound>,
    sockets: Arc<dyn WebSockets>,
    gemini_key: Option<Secret>,
    ids: Rng,
}

impl LiveTts {
    #[must_use]
    pub fn new(clock: Clock, outbound: Arc<dyn Outbound>, sockets: Arc<dyn WebSockets>, gemini_key: Option<Secret>) -> Self {
        Self { clock, outbound, sockets, gemini_key, ids: Rng::live() }
    }

    /// `randomUUID().replaceAll("-", "")`: 32 hex digits.
    fn id(&self) -> String {
        (0..4).map(|_| format!("{:08x}", (self.ids.next() * 4_294_967_296.0) as u32)).collect()
    }

    async fn edge(&self, text: &str, voice: &str, prosody: &Prosody) -> Result<Vec<u8>, TtsUnavailable> {
        let ms = self.clock.now_ms();
        let date = utc_string(ms);
        let mut headers = edge_headers();
        headers.push(("Cookie".into(), format!("muid={};", self.id().to_uppercase())));
        let url = edge_url(ms, &self.id());
        let mut socket = match self.clock.timeout(OPEN_TIMEOUT, self.sockets.connect(&url, &headers)).await {
            Ok(Ok(s)) => s,
            Ok(Err(e)) => return Err(TtsUnavailable::edge(e.0)),
            Err(_) => return Err(TtsUnavailable::edge("the socket didn't open in time")),
        };
        for m in edge_request(text, voice, &date, &self.id(), prosody, FORMAT) {
            socket.send(WsMessage::Text(m)).await.map_err(|e| TtsUnavailable::edge(e.0))?;
        }
        let mut audio: Vec<u8> = Vec::new();
        let mut any = false;
        loop {
            let frame = match socket.next().await {
                None => return Err(TtsUnavailable::edge("the socket closed before the end")),
                Some(Err(e)) => return Err(TtsUnavailable::edge(e.0)),
                Some(Ok(WsMessage::Text(t))) => parse_text_frame(&t),
                Some(Ok(WsMessage::Binary(b))) => parse_binary_frame(&b),
            };
            if let Some(a) = frame.audio.filter(|a| !a.is_empty()) {
                audio.extend_from_slice(&a);
                any = true;
            }
            if frame.path.as_deref() == Some("turn.end") {
                return if any { Ok(audio) } else { Err(TtsUnavailable::edge("no audio in the answer")) };
            }
        }
    }

    async fn via_edge(&self, text: &str, voice: &str, prosody: &Prosody) -> Result<Speech, TtsUnavailable> {
        match self.clock.timeout(SYNTH_TIMEOUT, self.edge(text, voice, prosody)).await {
            Ok(r) => r.map(|audio| Speech { audio, engine: Engine::Edge }),
            Err(_) => Err(TtsUnavailable::edge("timed out")),
        }
    }

    /// One of today's Gemini lines (UTC day), from the database so restarts don't reset it; false
    /// when they're used up.
    async fn spend(&self) -> laravel::Result<bool> {
        let day = self.clock.now_iso()[..10].to_owned();
        let used = match crate::settings::get(BUDGET).await? {
            Some(v) => match (v.get("day").and_then(Value::as_str), v.get("used").and_then(Value::as_f64)) {
                (Some(d), Some(u)) if d == day => u,
                _ => 0.0,
            },
            None => 0.0,
        };
        if used >= GEMINI_DAILY as f64 {
            return Ok(false);
        }
        let value = json!({ "day": day, "used": number(used + 1.0) });
        let text = json_text(&value);
        let at = self.clock.now_iso();
        laravel::db::query!(
            "INSERT INTO settings (key, value) VALUES ({BUDGET}, {text}::jsonb)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value, updated_at = {at}::timestamptz"
        )
        .insert()
        .await?;
        Ok(true)
    }

    async fn via_gemini(&self, text: &str, voice: &str, style: Option<&str>) -> Result<Speech, TtsUnavailable> {
        let Some(key) = &self.gemini_key else { return Err(TtsUnavailable::gemini("no GEMINI_API_KEY")) };
        match self.spend().await {
            Err(e) => return Err(TtsUnavailable::gemini(format!("its budget: {e}"))),
            Ok(false) => return Err(TtsUnavailable::gemini(format!("today's {GEMINI_DAILY} lines are used up"))),
            Ok(true) => {}
        }
        // a style is said as Gemini expects it: "<direction>: <text>"
        let said = match style {
            Some(s) if !s.is_empty() => format!("{s}: {text}"),
            _ => text.to_owned(),
        };
        let body = json!({
            "contents": [{ "parts": [{ "text": said }] }],
            "generationConfig": { "responseModalities": ["AUDIO"], "speechConfig": { "voiceConfig": { "prebuiltVoiceConfig": { "voiceName": voice } } } },
        });
        let request = Request::new("POST", format!("https://generativelanguage.googleapis.com/v1beta/models/{GEMINI_TTS}:generateContent"))
            .header("x-goog-api-key", key.expose())
            .json(&body);
        let res = self.outbound.send(request).await.map_err(|e| TtsUnavailable::gemini(e.0))?;
        if res.status == 429 {
            // Google's own daily quota is smaller than ours: today's allowance is spent, ask again tomorrow
            let day = self.clock.now_iso()[..10].to_owned();
            let text = json_text(&json!({ "day": day, "used": GEMINI_DAILY }));
            let _ = laravel::db::query!(
                "INSERT INTO settings (key, value) VALUES ({BUDGET}, {text}::jsonb) ON CONFLICT (key) DO UPDATE SET value = excluded.value"
            )
            .insert()
            .await;
            return Err(TtsUnavailable::gemini("429: today's quota is used up"));
        }
        if !(200..300).contains(&res.status) {
            let units: Vec<u16> = res.text().encode_utf16().take(200).collect();
            let body = String::from_utf16_lossy(&units);
            return Err(TtsUnavailable::gemini(format!("{} {body}", res.status)));
        }
        let answer = res.json().map_err(|e| TtsUnavailable::gemini(format!("its answer: {e}")))?;
        let data = inline_data(&answer)?;
        let Some((mime, b64)) = data else { return Err(TtsUnavailable::gemini("no audio in the answer")) };
        let engine = base64::engine::GeneralPurpose::new(
            &base64::alphabet::STANDARD,
            base64::engine::GeneralPurposeConfig::new().with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent),
        );
        let Ok(bytes) = engine.decode(b64) else { return Err(TtsUnavailable::gemini("its audio isn't base64")) };
        let Some(pcm) = pcm_of(&bytes, &mime) else { return Err(TtsUnavailable::gemini(format!("audio it can't encode ({mime})"))) };
        // a visit is a jingle and about ten seconds: a reading that ran long is not kept
        let seconds = pcm.pcm.len() as f64 / f64::from(pcm.rate);
        if seconds > GEMINI_MAX_SECONDS {
            return Err(TtsUnavailable::gemini(format!("too long ({seconds:.1} s)")));
        }
        let audio = encode_ogg_opus(&pcm.pcm, pcm.rate).map_err(|e| TtsUnavailable::gemini(e.to_string()))?;
        Ok(Speech { audio, engine: Engine::Gemini })
    }

    async fn gemini(&self, text: &str, voice: &str, style: Option<&str>) -> Result<Speech, TtsUnavailable> {
        match self.clock.timeout(GEMINI_TIMEOUT, self.via_gemini(text, voice, style)).await {
            Ok(r) => r,
            Err(_) => Err(TtsUnavailable::gemini("timed out")),
        }
    }
}

/// A JS number as JSON: whole numbers without a fraction.
fn number(x: f64) -> Value {
    if x.fract() == 0.0 && x.abs() < 9e15 { json!(x as i64) } else { json!(x) }
}

/// The answer's first inline audio (`candidates[0].content.parts.find(p => p.inlineData)`), checked
/// as Node's schema checks it.
fn inline_data(answer: &Value) -> Result<Option<(String, String)>, TtsUnavailable> {
    let bad = |what: &str| TtsUnavailable::gemini(format!("its answer: {what}"));
    let Some(candidates) = answer.get("candidates") else { return Ok(None) };
    let candidates = candidates.as_array().ok_or_else(|| bad("candidates isn't an array"))?;
    let Some(first) = candidates.first() else { return Ok(None) };
    let Some(parts) = first.get("content").and_then(|c| c.get("parts")) else { return Ok(None) };
    let parts = parts.as_array().ok_or_else(|| bad("parts isn't an array"))?;
    for p in parts {
        if let Some(d) = p.get("inlineData") {
            let mime = d.get("mimeType").and_then(Value::as_str).ok_or_else(|| bad("mimeType isn't a string"))?;
            let data = d.get("data").and_then(Value::as_str).ok_or_else(|| bad("data isn't a string"))?;
            return Ok(Some((mime.to_owned(), data.to_owned())));
        }
    }
    Ok(None)
}

#[async_trait]
impl Tts for LiveTts {
    async fn synth(&self, text: &str, voice: &str, options: &SynthOptions) -> Result<Speech, TtsUnavailable> {
        // a Gemini voice: Gemini, with its direction (no spare: the caller falls back to Edge itself)
        if let Some(name) = voice.strip_prefix("gemini:") {
            return self.gemini(text, name, options.style.as_deref()).await;
        }
        match self.via_edge(text, voice, &options.prosody).await {
            Ok(s) => Ok(s),
            // Edge said no: the spare engine, if there's a key (both failures reach the caller as one)
            Err(edge) if self.gemini_key.is_some() && options.spare != Some(false) => self
                .gemini(text, GEMINI_VOICE, None)
                .await
                .map_err(|g| TtsUnavailable { engine: "edge, gemini".into(), detail: format!("{}; {}", edge.detail, g.detail) }),
            Err(edge) => Err(edge),
        }
    }

    async fn pcm(&self, text: &str, voice: &str) -> Result<Vec<i16>, TtsUnavailable> {
        let speech = self.via_edge(text, voice, &Prosody::default()).await?;
        let pcm = webm_to_pcm(&speech.audio, PCM_RATE).map_err(|e| TtsUnavailable::edge(e.to_string()))?;
        if pcm.is_empty() { Err(TtsUnavailable::edge("no samples in the audio")) } else { Ok(pcm) }
    }
}
