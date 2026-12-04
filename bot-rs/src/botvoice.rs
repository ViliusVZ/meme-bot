//! Port of `botvoice.ts`: 🔊 the bot speaks (plan 03). It joins a voice channel, says one thing,
//! and leaves.
//!   1. A planned night starts: once its room is open and people are in, a jingle and the game.
//!   2. A latecomer arrives in the night's room: a spoken roast with how late they are.
//!   3. The Lobby question (spontaneous): "Playing something?" aloud, as the card goes up.
//!   4. The lone early bird: one of us alone in voice (the Lobby or the night's room) before a
//!      locked-in night at most 3 h away, nobody else in voice, for a random 4 to 9 minutes: a
//!      beep and one line. Once per person per night; not if anyone joins first.
//!
//! The owner's timing rule: after the connection is ready, 3 s before the first sound; after the
//! last sound, 3 s before leaving. The rules: it never sits in a channel (30 s from join to leave
//! whatever happens, at once if the channel empties, out of voice on shutdown, on losing
//! leadership and on startup); one visit at a time, through a queue, and anything more than 20 s
//! old is dropped; two things for the same channel at once are one visit; the bot is not a person
//! (nothing that counts people looks at it: they all count `players`); voice never hurts the
//! planner (every moment only queues, and a failed visit is one alert); a 🔇 toggle on the HQ
//! panel (`settings`), its default from `BOT_VOICE`.
//!
//! Leader only: the queue is worked inside the leader's term ([`Speech::run`]), and the moments
//! do nothing when no term is running.
//!
//! The ghost-call voicemail (`gamenight.ts` `sendVoicemail`) is here too ([`send_voicemail`]):
//! it's the bot's voice, and WP5 (game night) isn't ported yet.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use laravel::db;
use serde_json::{Value, json};
use tokio::sync::{Notify, watch};

use crate::alerts::{Alerts, Problem};
use crate::clips::{ClipError, Clips};
use crate::clock::Clock;
use crate::config::{AppConfig, players};
use crate::discord::DiscordApi;
use crate::jingles;
use crate::leadership::{Part as TermPart, Speech};
use crate::lines::{self, EARLY, EARLY_PERSONAL, LATE, LATE_PERSONAL, LOBBY, START, SpokenLine, Values};
use crate::presence::Presence;
use crate::rng::Rng;
use crate::roasts::Roasts;
use crate::voiceconn::{VoiceConnection, VoiceConnector, VoiceFailed};
use crate::voicelink::VoiceLink;
use crate::voices::{self, CastSpan};

/// Connection ready → first sound.
pub const READY_GAP: Duration = Duration::from_secs(3);
/// Last sound over → leave.
pub const LEAVE_GAP: Duration = Duration::from_secs(3);
/// A connection not ready by then is given up.
pub const READY_WITHIN: Duration = Duration::from_secs(10);
/// Join → leave, whatever happens.
pub const VISIT_CAP: Duration = Duration::from_secs(30);
/// ms: older than this when its turn comes, it's dropped.
pub const FRESH_FOR: i64 = 20_000;
/// The lone early bird: alone this long at least…
pub const BIRD_MIN: i64 = 4 * 60;
/// …and at most (a random wait in between).
pub const BIRD_MAX: i64 = 9 * 60;
/// The night starts at most this far ahead.
pub const BIRD_WINDOW: i64 = 3 * 3600;
/// s: a night start not heard by then is let go.
pub const START_WAITS: i64 = 3 * 3600;
/// ms: the speech engine failing is one DM per 6 h at most.
const SYNTH_ALERT_EVERY: i64 = 6 * 3_600_000;

/// A jingle (`JINGLES`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Jingle {
    Night,
    Beep,
}

impl Jingle {
    /// Its audio (WebM Opus).
    #[must_use]
    pub fn clip(self) -> &'static [u8] {
        match self {
            Self::Night => &jingles::NIGHT,
            Self::Beep => &jingles::BEEP_CLIP,
        }
    }
}

/// What one visit plays: a jingle, or a line (marked up, placeholders filled, its English if it
/// has a foreign span).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Part {
    Jingle(Jingle),
    Line(SpokenLine),
}

impl Part {
    /// A line with no translation.
    #[must_use]
    pub fn line(text: &str) -> Self {
        Self::Line(SpokenLine { line: text.to_owned(), translation: None })
    }
}

/// A thing to say, queued at `at` (ms).
#[derive(Clone, Debug)]
struct Item {
    channel: String,
    parts: Vec<Part>,
    at: i64,
    what: String,
    drill: bool,
}

#[derive(Clone, Debug)]
struct Bird {
    user: String,
    due: i64,
}

#[derive(Clone, Debug)]
struct StartLater {
    day: String,
    room: String,
    game: String,
    until: i64,
}

#[derive(Default)]
struct State {
    /// A term is working the queue.
    active: bool,
    pending: Vec<Item>,
    last_synth_alert: Option<i64>,
    bird: Option<Bird>,
    /// A night start nobody was in the room for yet: said when the first two of us are there
    /// (until it's old).
    start_later: Option<StartLater>,
    /// Channel id → name, for the #game-night line.
    room_names: HashMap<String, String>,
}

/// What a drill says (`/admin/voicedrill`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DrillKind {
    Start,
    Late,
}

/// The bot's voice (one per app). Cheap to clone.
#[derive(Clone)]
pub struct BotVoice {
    inner: Arc<Inner>,
}

struct Inner {
    config: AppConfig,
    clock: Clock,
    rng: Rng,
    presence: Arc<Presence>,
    bags: Roasts,
    clips: Arc<Clips>,
    connector: Arc<dyn VoiceConnector>,
    link: Arc<VoiceLink>,
    alerts: Arc<Alerts>,
    discord: Arc<dyn DiscordApi>,
    state: Mutex<State>,
    wake: Notify,
    /// Clips known to be in the cache (prewarm stops asking the database about them).
    cached_keys: Mutex<HashSet<String>>,
}

/// Everything the bot's voice is built from.
pub struct Deps {
    pub config: AppConfig,
    pub clock: Clock,
    pub rng: Rng,
    pub presence: Arc<Presence>,
    pub clips: Arc<Clips>,
    pub connector: Arc<dyn VoiceConnector>,
    pub link: Arc<VoiceLink>,
    pub alerts: Arc<Alerts>,
    pub discord: Arc<dyn DiscordApi>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn owned(xs: &[&str]) -> Vec<String> {
    xs.iter().map(|s| (*s).to_owned()).collect()
}

/// A visit's outcome before the leave.
enum Ended {
    Done(Result<(), VoiceFailed>),
    Capped,
    Stopped,
}

impl BotVoice {
    #[must_use]
    pub fn new(d: Deps) -> Self {
        let bags = Roasts::new(d.rng.clone());
        Self {
            inner: Arc::new(Inner {
                config: d.config,
                clock: d.clock,
                rng: d.rng,
                presence: d.presence,
                bags,
                clips: d.clips,
                connector: d.connector,
                link: d.link,
                alerts: d.alerts,
                discord: d.discord,
                state: Mutex::new(State::default()),
                wake: Notify::new(),
                cached_keys: Mutex::new(HashSet::new()),
            }),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.inner.state)
    }

    fn active(&self) -> bool {
        self.state().active
    }

    fn players(&self) -> Vec<String> {
        players(&self.inner.config)
    }

    // ---------------------------------------------------------------- the 🔇 toggle

    /// 🔇 Is the bot's voice on? (the toggle, or `BOT_VOICE` until someone has tapped it)
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn enabled(&self) -> laravel::Result<bool> {
        // one copy of the setting's rules: the hub's (WP3 landed it first, with the 🔇 tap)
        crate::hub::voice_enabled(&self.inner.config).await
    }

    /// 🔇 Flip it; gives back the new state.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn toggle(&self, by: &str) -> laravel::Result<bool> {
        crate::hub::toggle_voice(&self.inner.config, by).await
    }

    // ---------------------------------------------------------------- the queue

    /// Queue something to say in a channel (nothing when off or not leading).
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn say(&self, channel: &str, parts: Vec<Part>, what: &str) -> laravel::Result<bool> {
        self.say_as(channel, parts, what, false).await
    }

    async fn say_as(&self, channel: &str, parts: Vec<Part>, what: &str, drill: bool) -> laravel::Result<bool> {
        if !self.active() {
            return Ok(false);
        }
        if !self.enabled().await? {
            return Ok(false);
        }
        let at = self.inner.clock.now_ms();
        self.state().pending.push(Item { channel: channel.to_owned(), parts, at, what: what.to_owned(), drill });
        self.inner.wake.notify_one();
        tracing::info!("voice: queued {what} for {channel}");
        Ok(true)
    }

    /// A moment: only while leading and on, and never a failure for whoever called it.
    async fn moment(&self, what: &str, run: impl Future<Output = laravel::Result<()>>) {
        if !self.active() {
            return;
        }
        if let Err(e) = run.await {
            tracing::warn!("voice: {what} not queued {e}");
        }
    }

    /// Take everything queued for the first channel in line, in order.
    fn take_next(&self) -> Vec<Item> {
        let mut s = self.state();
        let Some(ch) = s.pending.first().map(|i| i.channel.clone()) else { return Vec::new() };
        let (mine, rest) = std::mem::take(&mut s.pending).into_iter().partition(|i| i.channel == ch);
        s.pending = rest;
        mine
    }

    fn take_for(&self, channel: &str) -> Vec<Item> {
        let mut s = self.state();
        let (mine, rest) = std::mem::take(&mut s.pending).into_iter().partition(|i| i.channel == channel);
        s.pending = rest;
        mine
    }

    fn someone_in(&self, channel: &str) -> bool {
        self.players().iter().any(|p| self.inner.presence.last_known(p).as_deref() == Some(channel))
    }

    /// How many of us are in a channel (Presence's last known).
    fn in_room(&self, channel: &str) -> usize {
        self.players().iter().filter(|p| self.inner.presence.last_known(p).as_deref() == Some(channel)).count()
    }

    /// Done once none of us is left in the channel.
    async fn emptied(&self, channel: &str) {
        let mut changes = self.inner.presence.changes();
        while self.someone_in(channel) {
            if changes.recv().await.is_none() {
                std::future::pending::<()>().await;
            }
        }
        tracing::info!("voice: everyone left {channel}, leaving at once");
    }

    fn synth_failed(&self, span: &lines::Span, e: &ClipError) {
        tracing::warn!("voice: no clip for \"{}\" {e}", span.text);
        let now = self.inner.clock.now_ms();
        {
            let mut s = self.state();
            if s.last_synth_alert.is_some_and(|last| now - last < SYNTH_ALERT_EVERY) {
                return;
            }
            s.last_synth_alert = Some(now);
        }
        // as Node's alert shows a tagged error: "Error: <its message>"
        let problem = match e {
            ClipError::Tts(t) => Problem::error(format!("{}: {}", t.engine, t.detail)),
            ClipError::Db(e) => Problem::from(e),
        };
        self.inner.alerts.failed("making the bot's speech", &problem, &["lines already said still play; new ones are skipped".to_owned()]);
    }

    /// One span's clip: from the cache, or made in `left` ms (with the language's own voice when
    /// the cast one gives no audio); `None` (logged) if it can't be had.
    async fn span_clip(&self, cast: &CastSpan, left: i64) -> Option<Vec<u8>> {
        let clips = &self.inner.clips;
        let span = &cast.span;
        let got: Result<Option<Vec<u8>>, ClipError> = if left > 0 {
            // a cast voice that gives no audio (some won't read another language's text, now and
            // then): the span again in the language's own voice, same delivery
            let made = async {
                match clips.get(span, None).await {
                    Ok(clip) => Ok(clip),
                    Err(e) => match cast.fallback() {
                        Some(fallback) => {
                            tracing::info!("voice: {} gave no audio, {} instead", span.voice, fallback.voice);
                            clips.get(&fallback, None).await
                        }
                        None => Err(e),
                    },
                }
            };
            let wait = Duration::from_millis(u64::try_from(left).unwrap_or(0));
            match self.inner.clock.timeout(wait, made).await {
                Ok(Ok(clip)) => Ok(Some(clip)),
                Ok(Err(e)) => Err(e),
                Err(_) => Ok(None),
            }
        } else {
            clips.cached(span).await.map_err(ClipError::Db)
        };
        match got {
            Ok(Some(clip)) => Some(clip),
            Ok(None) => {
                tracing::warn!("voice: no clip in time for \"{}\"", span.text);
                None
            }
            Err(e) => {
                self.synth_failed(span, &e);
                None
            }
        }
    }

    /// One line's clips, from the cache or made in time for `deadline` (ms); `None` if any span
    /// can't be had.
    async fn line_clips(&self, line: &str, deadline: i64) -> laravel::Result<Option<Vec<Vec<u8>>>> {
        let left = deadline - self.inner.clock.now_ms();
        let cast = voices::cast(line, &self.inner.bags, &*self.inner.clips).await?;
        tracing::info!("voice: cast {}", cast.iter().map(CastSpan::describe).collect::<Vec<_>>().join(" | "));
        let out = futures_util::future::join_all(cast.iter().map(|span| self.span_clip(span, left))).await;
        if out.is_empty() || out.iter().any(Option::is_none) {
            return Ok(None);
        }
        Ok(Some(out.into_iter().flatten().collect()))
    }

    /// The audio for some parts, and the lines among them that will really be heard (for
    /// #game-night).
    async fn prepare(&self, parts: &[Part], deadline: i64) -> laravel::Result<(Vec<Vec<u8>>, Vec<SpokenLine>)> {
        let mut audio = Vec::new();
        let mut said = Vec::new();
        for p in parts {
            match p {
                Part::Jingle(j) => audio.push(j.clip().to_vec()),
                Part::Line(line) => {
                    let Some(clips) = self.line_clips(&line.line, deadline).await? else { continue };
                    audio.extend(clips);
                    said.push(line.clone());
                }
            }
        }
        Ok((audio, said))
    }

    /// A room's name as #game-night shows it.
    async fn room_name(&self, channel: &str) -> String {
        if let Some(known) = self.state().room_names.get(channel) {
            return known.clone();
        }
        let name = match self.inner.discord.channel_name(channel).await {
            Ok(Some(name)) => name,
            _ if channel == self.inner.config.lobby_channel_id => "Lobby".to_owned(),
            _ => "voice".to_owned(),
        };
        self.state().room_names.insert(channel.to_owned(), name.clone());
        name
    }

    /// 🔊 What the bot is saying, written in #game-night as it starts (an ordinary message, no
    /// mentions).
    async fn write_out(&self, channel: &str, said: &[SpokenLine]) {
        let room = self.room_name(channel).await;
        for s in said {
            let body = json!({ "content": lines::spoken_post(&room, s), "allowed_mentions": { "parse": [] } });
            if let Err(e) = self.inner.discord.create_message(&self.inner.config.game_channel_id, body).await {
                tracing::warn!("voice: couldn't write the line in game night {e}");
            }
        }
    }

    fn since(&self, t0: i64) -> String {
        format!("{:.1} s", (self.inner.clock.now_ms() - t0) as f64 / 1000.0)
    }

    /// Join, wait for ready, 3 s, the clips, 3 s, leave; capped, and cut short if the channel
    /// empties (or the term ends).
    async fn speak_in(&self, channel: &str, audio: &[Vec<u8>], what: &str, said: Vec<SpokenLine>, drill: bool, stop: &watch::Receiver<bool>) {
        let t0 = self.inner.clock.now_ms();
        let conn: Mutex<Option<Arc<dyn VoiceConnection>>> = Mutex::new(None);
        let visit = async {
            tracing::info!("voice: joining {channel} for {what}");
            let c: Arc<dyn VoiceConnection> = self.inner.connector.join(channel).await?.into();
            *lock(&conn) = Some(c.clone());
            match self.inner.clock.timeout(READY_WITHIN, c.ready()).await {
                Ok(ready) => ready?,
                Err(_) => return Err(VoiceFailed("the connection wasn't ready within 10 s".into())),
            }
            tracing::info!("voice: ready in {channel} {} after joining", self.since(t0));
            self.inner.clock.sleep(READY_GAP).await;
            // the words in #game-night as the sound starts (never holding the sound up)
            if !said.is_empty() {
                let me = self.clone();
                let ch = channel.to_owned();
                laravel::task::spawn(async move { me.write_out(&ch, &said).await });
            }
            for clip in audio {
                c.play(clip).await?;
            }
            tracing::info!("voice: done speaking in {channel} {} after joining", self.since(t0));
            self.inner.clock.sleep(LEAVE_GAP).await;
            Ok(())
        };
        let mut stop = stop.clone();
        let ended = tokio::select! {
            biased;
            r = visit => Ended::Done(r),
            () = self.emptied(channel), if !drill => Ended::Done(Ok(())),
            () = self.inner.clock.sleep(VISIT_CAP) => Ended::Capped,
            _ = stop.wait_for(|s| *s) => Ended::Stopped,
        };
        let joined = lock(&conn).take();
        if let Some(c) = joined {
            c.leave().await;
            tracing::info!("voice: left {channel} {} after joining", self.since(t0));
        }
        match ended {
            Ended::Done(Ok(())) | Ended::Stopped => {}
            Ended::Done(Err(e)) => self.inner.alerts.failed("speaking in voice", &Problem::error(&e), &[channel.to_owned(), what.to_owned()]),
            Ended::Capped => tracing::warn!("voice: the 30 s cap ended the visit to {channel}"),
        }
    }

    async fn visit(&self, items: Vec<Item>, stop: &watch::Receiver<bool>) -> laravel::Result<()> {
        let channel = items[0].channel.clone();
        let now = self.inner.clock.now_ms();
        let (fresh, stale): (Vec<Item>, Vec<Item>) = items.into_iter().partition(|i| now - i.at <= FRESH_FOR);
        for i in &stale {
            tracing::info!("voice: dropped {} for {channel}, {} s old", i.what, ((now - i.at) as f64 / 1000.0).round());
        }
        if fresh.is_empty() {
            return Ok(());
        }
        if !self.enabled().await? {
            tracing::info!("voice: off, not saying {}", fresh.iter().map(|i| i.what.as_str()).collect::<Vec<_>>().join(" + "));
            return Ok(());
        }
        let drill = fresh.iter().any(|i| i.drill);
        if !drill && !self.inner.presence.is_ready() {
            tracing::info!("voice: can't see who's in voice, not joining {channel}");
            return Ok(());
        }
        if !drill && !self.someone_in(&channel) {
            tracing::info!("voice: nobody in {channel}, not joining");
            return Ok(());
        }
        let deadline = fresh.iter().map(|i| i.at).min().unwrap_or(now) + FRESH_FOR;
        let parts: Vec<Part> = fresh.iter().flat_map(|i| i.parts.clone()).collect();
        let mut cut = stop.clone();
        // the term ends while the clips are made: nothing joined yet, nothing to leave
        let (mut audio, mut said) = tokio::select! {
            r = self.prepare(&parts, deadline) => r?,
            _ = cut.wait_for(|s| *s) => return Ok(()),
        };
        // anything more for this channel that came in meanwhile goes in the same visit
        let more = self.take_for(&channel);
        if !more.is_empty() {
            let parts: Vec<Part> = more.iter().flat_map(|i| i.parts.clone()).collect();
            let (a, s) = self.prepare(&parts, deadline).await?;
            audio.extend(a);
            said.extend(s);
        }
        let what = fresh.iter().chain(more.iter()).map(|i| i.what.as_str()).collect::<Vec<_>>().join(" + ");
        if audio.is_empty() {
            tracing::info!("voice: nothing to say for {what}");
            return Ok(());
        }
        self.speak_in(&channel, &audio, &what, said, drill, stop).await;
        Ok(())
    }

    /// Work the queue until `stop`: one visit at a time; a visit's bug is reported, and the next
    /// one still goes (the voice boundary, architecture §6).
    async fn work(&self, stop: watch::Receiver<bool>) {
        loop {
            if *stop.borrow() {
                return;
            }
            let items = self.take_next();
            if items.is_empty() {
                let mut stopped = stop.clone();
                tokio::select! {
                    () = self.inner.wake.notified() => {}
                    _ = stopped.wait_for(|s| *s) => return,
                }
                continue;
            }
            let channel = items[0].channel.clone();
            let me = self.clone();
            let st = stop.clone();
            // a visit sees the term's end itself (it leaves first), so it's waited for, never dropped
            let visit = laravel::task::spawn(async move { me.visit(items, &st).await });
            match visit.await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => self.inner.alerts.failed("speaking in voice", &Problem::error(&e), &[channel]),
                Err(join) if join.is_panic() => self.inner.alerts.failed("speaking in voice", &Problem::text(panic_text(join)), &[channel]),
                Err(_) => {}
            }
        }
    }

    /// The night start, said now: its line drawn from the bag at this moment.
    async fn start_now(&self, day: &str, room: &str, game: &str) -> laravel::Result<()> {
        let raw = self.inner.bags.draw("voice:start", &owned(START), &owned(START)).await?;
        let line = lines::spoken_line(&raw, &Values { game: Some(game), ..Values::default() });
        self.say(room, vec![Part::Jingle(Jingle::Night), Part::Line(line)], &format!("night start {day}")).await?;
        Ok(())
    }

    // ---------------------------------------------------------------- the moments

    /// Moment 1: the night's room is open and people are in. Never fails.
    pub async fn night_started(&self, day: &str, room: &str, game: &str) {
        self.moment("night start", async {
            if !self.enabled().await? {
                return Ok(());
            }
            // nobody (or one of us) in the room yet: kept for when two of us are, and no line used up meanwhile
            if self.in_room(room) < 2 {
                let until = self.inner.clock.now_sec() + START_WAITS;
                self.state().start_later = Some(StartLater { day: day.to_owned(), room: room.to_owned(), game: game.to_owned(), until });
                tracing::info!("voice: night start {day} waits for two of us in {room}");
                return Ok(());
            }
            self.start_now(day, room, game).await
        })
        .await;
    }

    /// Moment 2: a latecomer is in the night's room, `mins` late. Never fails.
    pub async fn latecomer(&self, channel: &str, user: &str, mins: i64) {
        self.moment("latecomer", async {
            if mins < 1 || !self.enabled().await? {
                return Ok(());
            }
            let f = lines::family(LATE, LATE_PERSONAL, user);
            let raw = self.inner.bags.draw("voice:late", &f.all, &f.fits).await?;
            let line = lines::spoken_line(&raw, &Values { who: Some(user), mins: Some(mins), ..Values::default() });
            self.say(channel, vec![Part::Line(line)], &format!("latecomer {user}")).await?;
            Ok(())
        })
        .await;
    }

    /// Moment 3: the Lobby question just went up. Never fails.
    pub async fn lobby_asked(&self) {
        self.moment("lobby question", async {
            if !self.enabled().await? {
                return Ok(());
            }
            let raw = self.inner.bags.draw("voice:lobby", &owned(LOBBY), &owned(LOBBY)).await?;
            let line = lines::spoken_line(&raw, &Values::default());
            self.say(&self.inner.config.lobby_channel_id, vec![Part::Line(line)], "lobby question").await?;
            Ok(())
        })
        .await;
    }

    // ---------------------------------------------------------------- 4. the lone early bird

    /// Today's locked-in night that hasn't started and starts within 3 h: `(day, game)`.
    async fn night_ahead(t: i64) -> laravel::Result<Option<(String, Option<String>)>> {
        let to = t + BIRD_WINDOW;
        let row = db::query!("SELECT day, game FROM game_nights WHERE stage = 'set' AND reminded = false AND start_at > {t} AND start_at <= {to} LIMIT 1").select_one().await?;
        row.map(|r| Ok((r.try_get::<String>("day")?, r.try_get::<Option<String>>("game")?))).transpose()
    }

    /// "Here": the Lobby, or an open room of the night's game.
    async fn is_here(&self, channel: &str, game: Option<&str>) -> laravel::Result<bool> {
        if channel == self.inner.config.lobby_channel_id {
            return Ok(true);
        }
        let Some(game) = game.filter(|g| !g.is_empty()) else { return Ok(false) };
        let room = db::query!("SELECT channel_id FROM rooms WHERE channel_id = {channel} AND game = {game} AND archived_at IS NULL LIMIT 1").select_one().await?;
        Ok(room.is_some())
    }

    /// Since when they've been alone: their time in this channel, or since the last of the others
    /// left.
    async fn alone_since(user: &str, others: &[String], t: i64) -> laravel::Result<i64> {
        let mine = db::query!("SELECT started_at FROM voice_segments WHERE user_id = {user} AND open = true LIMIT 1").select_one().await?;
        let mine: Option<i64> = mine.map(|r| r.try_get("started_at")).transpose()?;
        let left = if others.is_empty() {
            None
        } else {
            let ids = crate::json::json_text(&json!(others));
            let since = t - BIRD_WINDOW;
            let row = db::query!(
                "SELECT max(COALESCE(ended_at, last_seen)) AS at FROM voice_segments
                 WHERE user_id IN (SELECT jsonb_array_elements_text({ids}::jsonb)) AND last_seen > {since}"
            )
            .select_one()
            .await?;
            row.map(|r| r.try_get::<Option<i64>>("at")).transpose()?.flatten()
        };
        Ok(t.min(mine.unwrap_or(t).max(left.unwrap_or(0))))
    }

    /// Moment 4, where everyone is (live.rs, on every change): the lone early bird. Returns when to look
    /// again.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn early_bird(&self, at: &[(String, Option<String>)], t: i64) -> laravel::Result<Option<i64>> {
        if !self.active() {
            return Ok(None);
        }
        let where_ = |p: &str| at.iter().find(|(u, _)| u == p).and_then(|(_, c)| c.clone());
        let ps = self.players();
        // a night start that waited for people: two of us in its room now
        let waiting = self.state().start_later.clone();
        if let Some(w) = waiting {
            if t > w.until {
                self.state().start_later = None;
            } else if ps.iter().filter(|p| where_(p).as_deref() == Some(w.room.as_str())).count() >= 2 {
                self.state().start_later = None;
                if let Err(e) = self.start_now(&w.day, &w.room, &w.game).await {
                    tracing::warn!("voice: night start not queued {e}");
                }
            }
        }
        let in_voice: Vec<&String> = ps.iter().filter(|p| where_(p).is_some()).collect();
        let night = if in_voice.len() == 1 { Self::night_ahead(t).await? } else { None };
        let user = in_voice.first().map(|u| (*u).clone());
        let channel = user.as_deref().and_then(where_);
        let (Some((day, game)), Some(user), Some(channel)) = (night, user, channel) else {
            self.state().bird = None;
            return Ok(None);
        };
        if !self.is_here(&channel, game.as_deref()).await? || !self.enabled().await? {
            self.state().bird = None;
            return Ok(None);
        }
        let done = db::query!("SELECT at FROM lone_birds WHERE day = {day} AND user_id = {user} LIMIT 1").select_one().await?;
        if done.is_some() {
            return Ok(None);
        }
        let mut bird = self.state().bird.clone();
        if bird.as_ref().is_none_or(|b| b.user != user) {
            let others: Vec<String> = ps.iter().filter(|p| **p != user).cloned().collect();
            let since = Self::alone_since(&user, &others, t).await?;
            let wait = BIRD_MIN + (self.inner.rng.next() * (BIRD_MAX - BIRD_MIN + 1) as f64).floor() as i64;
            let b = Bird { user: user.clone(), due: since + wait };
            tracing::info!("voice: {user} alone in {channel} since {since}, early bird due at {}", b.due);
            self.state().bird = Some(b.clone());
            bird = Some(b);
        }
        let due = bird.map_or(t, |b| b.due);
        if t < due {
            return Ok(Some(due));
        }
        self.state().bird = None;
        // claim → queue, never cut short (architecture §15): in a task of its own, so the caller
        // going away can't stop it halfway. Queuing can't fail here (leading and on were checked
        // above), and a visit that goes wrong later still used the night's one go
        let me = self.clone();
        let claimed = laravel::task::spawn(async move {
            let claim = db::query!("INSERT INTO lone_birds (day, user_id, at) VALUES ({day}, {user}, {t}) ON CONFLICT DO NOTHING RETURNING day").select_one().await?;
            if claim.is_none() {
                return Ok::<(), laravel::Error>(());
            }
            let f = lines::family(EARLY, EARLY_PERSONAL, &user);
            let raw = me.inner.bags.draw("voice:early", &f.all, &f.fits).await?;
            let line = lines::spoken_line(&raw, &Values { who: Some(&user), ..Values::default() });
            me.say(&channel, vec![Part::Jingle(Jingle::Beep), Part::Line(line)], "early bird").await?;
            Ok(())
        });
        match claimed.await {
            Ok(r) => r?,
            Err(join) => return Err(laravel::abort_with(500, panic_text(join))),
        }
        Ok(None)
    }

    // ---------------------------------------------------------------- made ahead, drills

    /// A minute job: make the clips the bot will likely need, a few at a time (nothing while it's
    /// off).
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn prewarm(&self) -> laravel::Result<usize> {
        if !self.enabled().await? {
            return Ok(0);
        }
        self.inner.clips.prewarm(&self.inner.rng, &self.inner.cached_keys).await
    }

    /// 🧪 QA on the test bot only (the route refuses it elsewhere): a night start or a latecomer,
    /// built exactly as the real moment builds it, said in `channel` even with nobody there.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn drill(&self, kind: DrillKind, channel: &str, game: &str, user: &str, mins: i64) -> laravel::Result<bool> {
        match kind {
            DrillKind::Start => {
                let raw = self.inner.bags.draw("voice:start", &owned(START), &owned(START)).await?;
                let line = lines::spoken_line(&raw, &Values { game: Some(game), ..Values::default() });
                self.say_as(channel, vec![Part::Jingle(Jingle::Night), Part::Line(line)], "drill: night start", true).await
            }
            DrillKind::Late => {
                let f = lines::family(LATE, LATE_PERSONAL, user);
                let raw = self.inner.bags.draw("voice:late", &f.all, &f.fits).await?;
                let line = lines::spoken_line(&raw, &Values { who: Some(user), mins: Some(mins), ..Values::default() });
                self.say_as(channel, vec![Part::Line(line)], "drill: latecomer", true).await
            }
        }
    }
}

fn panic_text(join: tokio::task::JoinError) -> String {
    match join.try_into_panic() {
        Ok(p) => p.downcast_ref::<&str>().map(|s| (*s).to_owned()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_else(|| "a panic".to_owned()),
        Err(e) => e.to_string(),
    }
}

/// The leader's term works the queue; when it ends, the bot leaves voice first.
#[async_trait]
impl Speech for BotVoice {
    async fn run(&self) -> TermPart {
        // the term's end: nothing new is taken, the visit under way is cut short (it leaves), and
        // whatever Discord still shows us in is left too (a crash can leave a ghost)
        {
            let mut s = self.state();
            s.pending.clear();
            s.active = true;
        }
        let (stop_tx, stop_rx) = watch::channel(false);
        let me = self.clone();
        let worker = laravel::task::spawn(async move { me.work(stop_rx).await });
        let me = self.clone();
        TermPart::new(move || async move {
            stop_tx.send_replace(true);
            let _ = worker.await;
            me.state().active = false;
            me.inner.link.leave().await;
        })
    }
}

// ---------------------------------------------------------------- the ghost call's voicemail

/// A voice message's waveform (`waveformOf`): up to 256 loudness bytes (0-255) across the clip,
/// base64.
#[must_use]
pub fn waveform_of(pcm: &[i16]) -> String {
    use base64::Engine as _;
    let buckets = (pcm.len() / 240).clamp(1, 256);
    let size = (pcm.len() / buckets).max(1);
    let rms: Vec<f64> = (0..buckets)
        .map(|b| {
            let from = (b * size).min(pcm.len());
            let to = ((b + 1) * size).min(pcm.len());
            let sum: f64 = pcm[from..to].iter().map(|x| f64::from(*x) * f64::from(*x)).sum();
            (sum / size as f64).sqrt()
        })
        .collect();
    let top = rms.iter().copied().fold(1.0, f64::max);
    let bytes: Vec<u8> = rms.iter().map(|r| (r / top * 255.0).round() as u8).collect();
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// 🎙️ Round `n`'s voicemail in the DM channel `ch` (`gamenight.ts` `sendVoicemail`): `line` read
/// aloud as a voice message, or (no audio, or Discord refuses it) the line as text. Gives back the
/// message id. The line itself (`voicemailLine`, its pool and the others' names) is game night's
/// (WP5).
///
/// # Errors
///
/// The text message failed too.
pub async fn send_voicemail(discord: &dyn DiscordApi, tts: &dyn crate::tts::Tts, ch: &str, line: &str, n: i64) -> Result<String, crate::discord::DiscordError> {
    use crate::tts::{PCM_RATE, TtsUnavailable};
    let voices = voices::cast_pool(voices::Lang::En);
    let voice = &voices[usize::try_from((n - 1).rem_euclid(voices.len() as i64)).unwrap_or(0)];
    let sent: Result<String, String> = async {
        let pcm = tts.pcm(line, voice).await.map_err(|e| e.to_string())?;
        if pcm.len() < PCM_RATE as usize / 4 {
            return Err(TtsUnavailable { engine: "edge".into(), detail: "too short".into() }.to_string());
        }
        let ogg = crate::opusogg::encode_ogg_opus(&pcm, PCM_RATE).map_err(|e| e.to_string())?;
        let secs = (pcm.len() as f64 / f64::from(PCM_RATE) * 10.0).round() / 10.0;
        let message = discord.create_voice_message(ch, ogg, secs, &waveform_of(&pcm)).await.map_err(|e| format!("Error: {e}"))?;
        Ok(message.id)
    }
    .await;
    match sent {
        Ok(id) => Ok(id),
        Err(why) => {
            tracing::info!("📞 voicemail as text ({why})");
            let body = json!({ "content": format!("🎙️ Voicemail from Klodas: “{line}”"), "allowed_mentions": { "parse": [] } });
            Ok(discord.create_message(ch, body).await?.id)
        }
    }
}

// ---------------------------------------------------------------- the hooks it fills in

/// 5. WoW downtime (downtime.rs `Aloud`): one line aloud in the channel downtime picked.
#[async_trait]
impl crate::downtime::Aloud for BotVoice {
    async fn say(&self, channel: &str, line: &str, what: &str) -> bool {
        match BotVoice::say(self, channel, vec![Part::line(line)], what).await {
            Ok(said) => said,
            Err(e) => {
                tracing::warn!("downtime: not said {e}");
                false
            }
        }
    }
}

/// The moments game night (WP5) and the late watch and spontaneous play (WP6) set off: each
/// resolves `dyn Moments` (registered below, one line) and calls it where Node called
/// `botVoice.nightStarted` / `latecomer` / `lobbyAsked`. Never fails, never waits for a visit.
#[async_trait]
pub trait Moments: Send + Sync {
    /// 1. The night's room is open (`gamenight.ts`, after the room, the moves and the ping).
    async fn night_started(&self, day: &str, room: &str, game: &str);
    /// 2. A latecomer is in the night's room, `mins` late (`late.ts`).
    async fn latecomer(&self, channel: &str, user: &str, mins: i64);
    /// 3. The Lobby question just went up (`spontaneous.ts`).
    async fn lobby_asked(&self);
}

/// [`Moments`], looking the voice up when a moment comes.
struct LazyMoments;

#[async_trait]
impl Moments for LazyMoments {
    async fn night_started(&self, day: &str, room: &str, game: &str) {
        match laravel::resolve::<BotVoice>().await {
            Ok(v) => v.night_started(day, room, game).await,
            Err(e) => tracing::warn!("voice: night start not queued {e}"),
        }
    }
    async fn latecomer(&self, channel: &str, user: &str, mins: i64) {
        match laravel::resolve::<BotVoice>().await {
            Ok(v) => v.latecomer(channel, user, mins).await,
            Err(e) => tracing::warn!("voice: latecomer not queued {e}"),
        }
    }
    async fn lobby_asked(&self) {
        match laravel::resolve::<BotVoice>().await {
            Ok(v) => v.lobby_asked().await,
            Err(e) => tracing::warn!("voice: lobby question not queued {e}"),
        }
    }
}

/// Game night's voice port (`gamenight::ports::BotVoice`, WP5): moments 1 and 2, through
/// [`LazyMoments`] (game night is built with the job runner at startup).
#[async_trait]
impl crate::gamenight::ports::BotVoice for LazyMoments {
    async fn night_started(&self, day: &str, room: &str, game: &str) -> crate::gamenight::Result<()> {
        Moments::night_started(self, day, room, game).await;
        Ok(())
    }
    async fn latecomer(&self, room: &str, user: &str, mins: i64) -> crate::gamenight::Result<()> {
        Moments::latecomer(self, room, user, mins).await;
        Ok(())
    }
}

/// What game night's [`Ports`](crate::gamenight::ports::Ports) speak through (its one-line WP8 seam).
#[must_use]
pub fn night_port() -> Arc<dyn crate::gamenight::ports::BotVoice> {
    Arc::new(LazyMoments)
}

/// Downtime's [`Aloud`](crate::downtime::Aloud), looking the voice up when it speaks (downtime is
/// built with the job runner at startup; the voice isn't needed until then).
struct LazyAloud;

#[async_trait]
impl crate::downtime::Aloud for LazyAloud {
    async fn say(&self, channel: &str, line: &str, what: &str) -> bool {
        match laravel::resolve::<BotVoice>().await {
            Ok(voice) => crate::downtime::Aloud::say(&*voice, channel, line, what).await,
            Err(e) => {
                tracing::warn!("downtime: not said {e}");
                false
            }
        }
    }
}

/// The "voice" minute job: the bot's likely lines made ahead (the voice is looked up when the job
/// runs, so building the job runner doesn't build the voice).
///
/// # Errors
///
/// The voice can't be built, or a database error.
pub async fn prewarm_job() -> Result<Value, Problem> {
    let voice = laravel::resolve::<BotVoice>().await.map_err(Problem::error)?;
    voice.prewarm().await.map(|n| json!(n)).map_err(Problem::error)
}

/// The voice's services (app.rs, WP8): the link takes WP2's place for the gateway, the bot's
/// voice for the leader's term, and Live's early-bird hook.
pub fn services(app: &mut laravel::container::Registrar) {
    use crate::gateway::VoiceLinkHooks;
    use crate::voiceconn::SongbirdConnector;

    app.singleton(async |app| Ok(VoiceLink::new(&*app.resolve::<AppConfig>().await?, (*app.resolve::<Clock>().await?).clone())));
    app.singleton_as(async |app| Ok(app.resolve::<VoiceLink>().await? as Arc<dyn VoiceLinkHooks>));
    app.singleton_as(async |app| Ok(Arc::new(SongbirdConnector::new(app.resolve::<VoiceLink>().await?)) as Arc<dyn VoiceConnector>));
    app.singleton(async |app| {
        Ok(BotVoice::new(Deps {
            config: (*app.resolve::<AppConfig>().await?).clone(),
            clock: (*app.resolve::<Clock>().await?).clone(),
            rng: (*app.resolve::<Rng>().await?).clone(),
            presence: app.resolve::<Presence>().await?,
            clips: app.resolve::<Clips>().await?,
            connector: app.resolve::<dyn VoiceConnector>().await?,
            link: app.resolve::<VoiceLink>().await?,
            alerts: app.resolve::<Alerts>().await?,
            discord: app.resolve::<dyn DiscordApi>().await?,
        }))
    });
    app.singleton_as(async |app| Ok(app.resolve::<BotVoice>().await? as Arc<dyn Speech>));
    app.singleton_as(async |_| Ok(Arc::new(LazyAloud) as Arc<dyn crate::downtime::Aloud>));
    app.singleton_as(async |_| Ok(Arc::new(LazyMoments) as Arc<dyn Moments>));
}
