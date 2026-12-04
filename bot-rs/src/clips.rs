//! Port of `clips.ts`: the clip cache (plan 03). Every span the bot has spoken, as audio, in
//! Postgres (`voice_clips`), keyed by a hash of the voice and the text. A line said once plays
//! forever after, even if the speech engine is gone. The filesystem is read-only, so not on disk.
//!
//! Also here, as a plain function for the voice package (WP8b): the `voice` job's work,
//! `botvoice.ts` `prewarm` (the Gemini lines made ahead, a few a minute, within Gemini's allowance).

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use laravel::db;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::clock::Clock;
use crate::lines::{self, START, Span, Values};
use crate::rng::Rng;
use crate::tts::{BUDGET, GEMINI_DAILY, SynthOptions, Tts, TtsUnavailable};
use crate::voices::{Cached, GEMINI_VOICES, gemini_cast_key};

/// Spans made per minute (the `voice` job), gently.
pub const PREWARM_BATCH: usize = 4;

/// The cache key: sha256 hex of `voice\ntext`, plus `\nrate|pitch|volume|style` when any is set.
#[must_use]
pub fn clip_key(s: &Span) -> String {
    let set = |x: Option<i64>| x.is_some_and(|v| v != 0);
    let how = if set(s.rate) || set(s.pitch) || set(s.volume) || s.style.as_deref().is_some_and(|x| !x.is_empty()) {
        format!("\n{}|{}|{}|{}", s.rate.unwrap_or(0), s.pitch.unwrap_or(0), s.volume.unwrap_or(0), s.style.as_deref().unwrap_or(""))
    } else {
        String::new()
    };
    hex::encode(Sha256::digest(format!("{}\n{}{how}", s.voice, s.text).as_bytes()))
}

/// Why a clip couldn't be had.
#[derive(Debug)]
pub enum ClipError {
    Db(laravel::Error),
    Tts(TtsUnavailable),
}

impl std::fmt::Display for ClipError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Db(e) => write!(f, "DbError: {e}"),
            Self::Tts(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for ClipError {}

impl From<laravel::Error> for ClipError {
    fn from(e: laravel::Error) -> Self {
        Self::Db(e)
    }
}

/// The clip cache.
#[derive(Clone)]
pub struct Clips {
    tts: Arc<dyn Tts>,
    clock: Clock,
}

impl Clips {
    #[must_use]
    pub fn new(tts: Arc<dyn Tts>, clock: Clock) -> Self {
        Self { tts, clock }
    }

    /// Only what's already made (`None`: not in the cache).
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn cached(&self, span: &Span) -> laravel::Result<Option<Vec<u8>>> {
        let key = clip_key(span);
        let row = db::query!("SELECT audio FROM voice_clips WHERE key = {key}").select_one().await?;
        match row {
            None => Ok(None),
            Some(row) => Ok(Some(row.try_get::<Vec<u8>>("audio")?)),
        }
    }

    /// The span's audio: from the cache, or made now (and kept). `spare: Some(false)`: Edge only
    /// (made ahead).
    ///
    /// # Errors
    ///
    /// A database error, or no speech engine gave audio.
    pub async fn get(&self, span: &Span, spare: Option<bool>) -> Result<Vec<u8>, ClipError> {
        if let Some(hit) = self.cached(span).await? {
            return Ok(hit);
        }
        let options = SynthOptions {
            spare,
            prosody: crate::tts::Prosody { rate: span.rate, pitch: span.pitch, volume: span.volume },
            style: span.style.clone(),
        };
        let speech = self.tts.synth(&span.text, &span.voice, &options).await.map_err(ClipError::Tts)?;
        let key = clip_key(span);
        let (voice, text, audio, engine, at) = (&span.voice, &span.text, &speech.audio, speech.engine.as_str(), self.clock.now_sec());
        db::query!(
            "INSERT INTO voice_clips (key, voice, text, audio, engine, created_at) VALUES ({key}, {voice}, {text}, {audio}, {engine}, {at})
             ON CONFLICT DO NOTHING"
        )
        .insert()
        .await?;
        Ok(speech.audio)
    }

    /// Made ahead (`botvoice.ts` `prewarm`, minus its 🔇 check, which is the caller's): the Gemini
    /// lines (night starts with a Gemini direction) for the nights locked in within 24 h either
    /// side of now, each in a Gemini voice chosen once (`settings.voice:gemini:*`), at most
    /// [`PREWARM_BATCH`] a call, and nothing once today's Gemini allowance is used up. `known`
    /// holds the keys already known to be cached (the caller keeps it between calls). Returns how
    /// many it tried to make.
    ///
    /// # Errors
    ///
    /// A database error (outside making a clip: those end the round quietly).
    pub async fn prewarm(&self, rng: &Rng, known: &Mutex<HashSet<String>>) -> laravel::Result<usize> {
        // today's Gemini allowance used up: don't ask again until tomorrow (UTC, as tts.rs counts it)
        if let Some(b) = crate::settings::get(BUDGET).await? {
            let today = &self.clock.now_iso()[..10];
            let used = b.get("used").and_then(Value::as_f64).unwrap_or(0.0);
            if b.get("day").and_then(Value::as_str) == Some(today) && used >= GEMINI_DAILY as f64 {
                return Ok(0);
            }
        }
        let t = self.clock.now_sec();
        let (from, to) = (t - 86400, t + 86400);
        let nights = db::query!("SELECT game FROM game_nights WHERE stage = 'set' AND start_at > {from} AND start_at <= {to}").select().await?;
        let mut games: Vec<String> = Vec::new();
        for row in nights {
            if let Some(g) = row.try_get::<Option<String>>("game")?.filter(|g| !g.is_empty())
                && !games.contains(&g)
            {
                games.push(g);
            }
        }
        let has = |k: &str| known.lock().unwrap_or_else(std::sync::PoisonError::into_inner).contains(k);
        let add = |k: String| known.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(k);
        let mut made = 0;
        for game in &games {
            for line in START {
                if made >= PREWARM_BATCH {
                    break;
                }
                let parsed = lines::parse(&lines::fill(line, &Values { game: Some(game), ..Values::default() }));
                let Some(style) = parsed.gemini.clone() else { continue };
                let text = lines::plain_text(&parsed);
                let key = gemini_cast_key(&text, &style);
                if has(&key) {
                    continue;
                }
                let voice = match crate::settings::get(&key).await? {
                    // Gemini read it too long once: Edge's line for good
                    Some(Value::String(v)) if v == "edge" => continue,
                    Some(Value::String(v)) if !v.is_empty() => v,
                    _ => {
                        let v = (*rng.pick(&GEMINI_VOICES)).to_owned();
                        crate::settings::claim(&key, &json!(v)).await?;
                        v
                    }
                };
                let span = Span { voice, text: text.clone(), style: Some(style), ..Span::default() };
                if self.cached(&span).await?.is_some() {
                    add(key);
                    continue;
                }
                made += 1;
                // Gemini's allowance used up (or Gemini down): the line is read by Edge until tomorrow
                match self.get(&span, None).await {
                    Ok(_) => {
                        add(key);
                    }
                    Err(e) => {
                        tracing::info!("voice: no Gemini clip for \"{text}\" {e}");
                        if let ClipError::Tts(t) = &e
                            && t.detail.starts_with("too long")
                        {
                            crate::settings::replace(&key, &json!("edge")).await?;
                            add(key);
                            continue;
                        }
                        return Ok(made);
                    }
                }
            }
        }
        if made > 0 {
            tracing::info!("voice: made {made} Gemini clip(s) ahead");
        }
        Ok(made)
    }
}

#[async_trait]
impl Cached for Clips {
    async fn cached(&self, span: &Span) -> laravel::Result<Option<Vec<u8>>> {
        Clips::cached(self, span).await
    }
}
