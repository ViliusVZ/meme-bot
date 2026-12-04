//! Port of `live.ts`: reacting to voice as it happens (leader only; [`Presence`] is fed by the
//! gateway):
//!
//! - every join, leave and move is recorded for 📊 stats right away, plus a heartbeat every minute
//!   while anyone's in voice
//! - someone joining the Lobby during a game night is pulled into the game's room at once
//! - when a room empties, its 15-minute wrap-up timer starts; it fires exactly on time
//! - 🎮 spontaneous play: the Lobby question, unplanned sessions, pulling people in
//! - ⚔️ early birds: all three of us here before a locked-in night starts it now
//! - 🐦 the lone early bird: one of us waiting alone before a night gets a visit
//!
//! This is the loop: one queue, events handled one at a time, in order, timers and the heartbeat.
//! What each event does belongs to the feature packages, through [`LiveHooks`]: rooms and stats
//! (WP4), early birds (WP5), the Lobby, late slips and spontaneous play (WP6), the bot's visits
//! (WP8). Until a package lands, its hooks do nothing ([`FeatureHooks`]).

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Map, Value};
use tokio::sync::mpsc;

use crate::alerts::{Alerts, Problem};
use crate::background::Background;
use crate::clock::Clock;
use crate::config::{AppConfig, players};
use crate::jobs::{AbortOnDrop, panic_text};
use crate::json::json_text;
use crate::presence::{Presence, PresenceEvent};

pub const HEARTBEAT: Duration = Duration::from_secs(60);
/// ms: a wrap-up already due means it just failed (Discord trouble): look again in a minute.
pub const RETRY: i64 = 60_000;
/// ms: setTimeout's limit, which the old timers kept to.
pub const MAX_TIMER: i64 = 2_147_483_647;

/// Where each player is: `(player, channel)`, in the players' order (`Where`).
pub type Where = Vec<(String, Option<String>)>;

/// One voice change, as spontaneous play hears it (`Change`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub user: String,
    pub from: Option<String>,
    pub to: Option<String>,
}

/// What a room check did (`voice.checkRooms`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RoomCheck {
    pub archived: Vec<String>,
    /// The next empty room's wrap-up (unix seconds).
    pub next_due: Option<i64>,
}

/// What Live calls; each package fills in its own. Every method's default is "nothing to do".
#[async_trait]
pub trait LiveHooks: Send + Sync {
    /// WP4 `voice.leftRoom`: someone left `room` at `at`.
    async fn left_room(&self, _room: &str, _at: i64) -> Result<(), Problem> {
        Ok(())
    }
    /// WP6 `late.watch`: someone joined the Lobby. What it did (logged when not empty).
    async fn late_watch(&self) -> Result<Map<String, Value>, Problem> {
        Ok(Map::new())
    }
    /// WP4 `activity.track`: who's where, for 📊 stats.
    async fn track(&self, _where: &Where, _at: i64) -> Result<(), Problem> {
        Ok(())
    }
    /// WP4 `voice.checkRooms`: wrap up rooms that have stood empty long enough.
    async fn check_rooms(&self, _occupied: &BTreeSet<String>) -> Result<RoomCheck, Problem> {
        Ok(RoomCheck::default())
    }
    /// WP5 `gameNight.early(w, t).due`: ⚔️ early birds; when to look again.
    async fn early(&self, _where: &Where, _t: i64) -> Result<Option<i64>, Problem> {
        Ok(None)
    }
    /// WP6 `spontaneous.react`: 🎮 the Lobby; when to look again.
    async fn react(&self, _where: &Where, _t: i64, _change: Option<&Change>) -> Result<Option<i64>, Problem> {
        Ok(None)
    }
    /// WP8 `botVoice.earlyBird`: 🐦 when the bot drops in.
    async fn early_bird(&self, _where: &Where, _t: i64) -> Result<Option<i64>, Problem> {
        Ok(None)
    }
    /// WP6 `spontaneous.learn`: game names we don't know yet; the ones now waiting for the writer.
    async fn learn(&self, _names: &[String]) -> Result<Vec<String>, Problem> {
        Ok(Vec::new())
    }
}

/// The app's hooks. Each package replaces its methods' bodies here (see the trait for whose is
/// whose) and adds the services they need as fields, resolved in [`FeatureHooks::resolve`];
/// until then, nothing happens. `FeatureHooks::default()` does nothing at all.
#[derive(Default)]
pub struct FeatureHooks {
    /// WP4: the game rooms.
    pub rooms: Option<Arc<crate::voice::Voice>>,
    /// WP4: voice time for 📊 stats.
    pub activity: Option<Arc<crate::activity::Activity>>,
    /// WP8: the bot's voice (the lone early bird).
    pub voice: Option<Arc<crate::botvoice::BotVoice>>,
    /// WP6: early birds (game night), the late watch, spontaneous play.
    pub game_night: Option<Arc<crate::gamenight::GameNight>>,
    pub late: Option<Arc<crate::late::LateSlips>>,
    pub spontaneous: Option<Arc<crate::spontaneous::Spontaneous>>,
}

impl FeatureHooks {
    /// Every package's services from the container (one line per field).
    ///
    /// # Errors
    ///
    /// A service couldn't be built.
    pub async fn resolve(app: &laravel::container::Container) -> laravel::Result<Self> {
        Ok(Self {
            rooms: Some(app.resolve::<crate::voice::Voice>().await?),
            activity: Some(app.resolve::<crate::activity::Activity>().await?),
            voice: Some(app.resolve::<crate::botvoice::BotVoice>().await?),
            game_night: Some(app.resolve::<crate::gamenight::GameNight>().await?),
            late: Some(app.resolve::<crate::late::LateSlips>().await?),
            spontaneous: Some(app.resolve::<crate::spontaneous::Spontaneous>().await?),
        })
    }
}

#[async_trait]
impl LiveHooks for FeatureHooks {
    async fn left_room(&self, room: &str, at: i64) -> Result<(), Problem> {
        match &self.rooms {
            Some(v) => Ok(v.left_room(room, Some(at)).await?),
            None => Ok(()),
        }
    }

    async fn track(&self, place: &Where, at: i64) -> Result<(), Problem> {
        match &self.activity {
            Some(a) => Ok(a.track(place, Some(at)).await?),
            None => Ok(()),
        }
    }

    async fn check_rooms(&self, occupied: &BTreeSet<String>) -> Result<RoomCheck, Problem> {
        match &self.rooms {
            Some(v) => Ok(v.check_rooms(occupied, None).await?),
            None => Ok(RoomCheck::default()),
        }
    }

    async fn early_bird(&self, place: &Where, t: i64) -> Result<Option<i64>, Problem> {
        match &self.voice {
            Some(v) => Ok(v.early_bird(place, t).await?),
            None => Ok(None),
        }
    }

    async fn late_watch(&self) -> Result<Map<String, Value>, Problem> {
        match &self.late {
            Some(l) => Ok(l.watch().await?),
            None => Ok(Map::new()),
        }
    }

    async fn early(&self, place: &Where, t: i64) -> Result<Option<i64>, Problem> {
        match &self.game_night {
            Some(g) => Ok(g.early_birds(Some(place), Some(t)).await?.due),
            None => Ok(None),
        }
    }

    async fn react(&self, place: &Where, t: i64, change: Option<&Change>) -> Result<Option<i64>, Problem> {
        match &self.spontaneous {
            Some(s) => Ok(s.react(place, Some(t), change).await?),
            None => Ok(None),
        }
    }

    async fn learn(&self, names: &[String]) -> Result<Vec<String>, Problem> {
        match &self.spontaneous {
            Some(s) => Ok(s.learn(names, None).await?),
            None => Ok(Vec::new()),
        }
    }
}

/// One thing to handle, in order: Live's queue holds these.
#[derive(Clone, Debug)]
enum LiveEvent {
    Moved { user: String, from: Option<String>, to: Option<String>, at: i64 },
    Playing,
    Heartbeat,
    WrapUpDue,
    LobbyDue,
    BirdDue,
    Resync,
    Stop,
}

impl LiveEvent {
    fn label(&self) -> &'static str {
        match self {
            Self::Moved { .. } => "voice change",
            Self::Playing => "playing",
            Self::Heartbeat => "heartbeat",
            Self::WrapUpDue => "wrap-up",
            Self::LobbyDue => "lobby",
            Self::BirdDue => "early bird",
            Self::Resync => "resync",
            Self::Stop => "stop",
        }
    }
}

/// The gateway (re)connected with a fresh snapshot: look at everything again.
pub type Resync = Arc<dyn Fn() + Send + Sync>;

/// Live voice (one per app).
pub struct Live {
    config: AppConfig,
    presence: Arc<Presence>,
    hooks: Arc<dyn LiveHooks>,
    alerts: Arc<Alerts>,
    background: Arc<Background>,
    clock: Clock,
}

/// Live watching for a term; [`Watching::close`] ends it.
pub struct Watching {
    pub resync: Resync,
    queue: mpsc::UnboundedSender<LiveEvent>,
    consumer: tokio::task::JoinHandle<()>,
    forwarder: AbortOnDrop<()>,
    inner: Arc<Inner>,
}

impl Watching {
    /// The term's end: nothing new is taken, and what's queued is still handled; then the timers stop.
    pub async fn close(self) {
        let _ = self.queue.send(LiveEvent::Stop);
        let _ = self.consumer.await;
        drop(self.forwarder);
        self.inner.clear_all();
    }
}

impl Live {
    #[must_use]
    pub fn new(config: AppConfig, presence: Arc<Presence>, hooks: Arc<dyn LiveHooks>, alerts: Arc<Alerts>, background: Arc<Background>, clock: Clock) -> Self {
        Self { config, presence, hooks, alerts, background, clock }
    }

    /// Watch voice for a leader's term: changes are handled one at a time, in order, so a quick
    /// leave-and-rejoin can't race itself; one change's failure is reported and the next is still
    /// handled.
    #[must_use]
    pub fn watch(&self) -> Watching {
        // the stand-ins of an admin call, or the trio
        let ps: Vec<String> = players(&self.config);
        let (queue, mut events) = mpsc::unbounded_channel::<LiveEvent>();
        let inner = Arc::new(Inner {
            lobby: self.config.lobby_channel_id.clone(),
            players: ps.clone(),
            presence: self.presence.clone(),
            hooks: self.hooks.clone(),
            clock: self.clock.clone(),
            queue: queue.clone(),
            heartbeat: Mutex::new(None),
            wrap_up: Mutex::new(None),
            lobby_timer: Mutex::new(None),
            bird_timer: Mutex::new(None),
        });

        // the voice event loop: one event at a time; a failure is reported and the loop goes on
        let consumer = {
            let inner = inner.clone();
            let alerts = self.alerts.clone();
            laravel::task::spawn(async move {
                while let Some(e) = events.recv().await {
                    if matches!(e, LiveEvent::Stop) {
                        return;
                    }
                    let label = e.label();
                    let one = inner.clone();
                    let mut task = AbortOnDrop(laravel::task::spawn(async move { one.handle(e).await }));
                    let result = match (&mut task.0).await {
                        Ok(r) => r,
                        Err(join) => Err(Problem::error(panic_text(join))),
                    };
                    if let Err(problem) = result {
                        alerts.failed(&format!("live voice ({label})"), &problem, &[]);
                    }
                }
            })
        };

        // presence's changes, as events for the players
        let forwarder = {
            let mut changes = self.presence.changes();
            let queue = queue.clone();
            let hooks = self.hooks.clone();
            let background = self.background.clone();
            AbortOnDrop(laravel::task::spawn(async move {
                while let Some(c) = changes.recv().await {
                    if !ps.iter().any(|p| p == c.user()) {
                        continue;
                    }
                    match c {
                        PresenceEvent::Moved { user, from, to, at } => {
                            let _ = queue.send(LiveEvent::Moved { user, from, to, at });
                        }
                        PresenceEvent::Playing { user, names } => {
                            // what Discord calls each game
                            let shown = if names.is_empty() { "(nothing)".to_owned() } else { names.join(" | ") };
                            tracing::info!("playing {user} {shown}");
                            // what someone's playing changed: it may be time to get a room ready
                            let _ = queue.send(LiveEvent::Playing);
                            // a name we don't know: it waits for the news writer's word, in the
                            // background (not cut short when the term ends: background work drains
                            // at shutdown)
                            let hooks = hooks.clone();
                            background.run("learning a game name", async move {
                                match hooks.learn(&names).await {
                                    Ok(waiting) if !waiting.is_empty() => {
                                        tracing::info!("name waiting for the writer {}", json_text(&serde_json::json!(waiting)));
                                    }
                                    Ok(_) => {}
                                    Err(e) => tracing::info!("learning a game name failed {}", e.detail()),
                                }
                                Ok::<(), Problem>(())
                            });
                        }
                    }
                }
            }))
        };

        let resync: Resync = {
            let queue = queue.clone();
            Arc::new(move || {
                let _ = queue.send(LiveEvent::Resync);
            })
        };
        Watching { resync, queue, consumer, forwarder, inner }
    }
}

struct Inner {
    lobby: String,
    players: Vec<String>,
    presence: Arc<Presence>,
    hooks: Arc<dyn LiveHooks>,
    clock: Clock,
    queue: mpsc::UnboundedSender<LiveEvent>,
    heartbeat: Mutex<Option<AbortOnDrop<()>>>,
    wrap_up: Mutex<Option<AbortOnDrop<()>>>,
    lobby_timer: Mutex<Option<AbortOnDrop<()>>>,
    bird_timer: Mutex<Option<AbortOnDrop<()>>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Inner {
    fn clear_all(&self) {
        for slot in [&self.heartbeat, &self.wrap_up, &self.lobby_timer, &self.bird_timer] {
            lock(slot).take();
        }
    }

    /// A timer that queues `e` in `ms`; setting one replaces the one before.
    fn timer(&self, slot: &Mutex<Option<AbortOnDrop<()>>>, ms: i64, e: LiveEvent) {
        let clock = self.clock.clone();
        let queue = self.queue.clone();
        let wait = Duration::from_millis(u64::try_from(ms.min(MAX_TIMER)).unwrap_or(0));
        let task = AbortOnDrop(laravel::task::spawn(async move {
            clock.sleep(wait).await;
            let _ = queue.send(e);
        }));
        *lock(slot) = Some(task);
    }

    fn where_(&self) -> Where {
        self.players.iter().map(|p| (p.clone(), self.presence.last_known(p))).collect()
    }

    fn occupied(&self) -> BTreeSet<String> {
        self.where_().into_iter().filter_map(|(_, c)| c.filter(|c| !c.is_empty())).collect()
    }

    /// Re-check rooms now, and set a timer for the next empty room's wrap-up.
    async fn check_rooms(&self) -> Result<(), Problem> {
        if !self.presence.is_ready() {
            return Ok(());
        }
        let RoomCheck { archived, next_due } = self.hooks.check_rooms(&self.occupied()).await?;
        if !archived.is_empty() {
            tracing::info!("rooms wrapped up {}", archived.join(", "));
        }
        lock(&self.wrap_up).take();
        let Some(due) = next_due else { return Ok(()) };
        let now = self.clock.now_ms();
        let ms = if due * 1000 <= now { RETRY } else { due * 1000 - now + 500 };
        self.timer(&self.wrap_up, ms, LiveEvent::WrapUpDue);
        Ok(())
    }

    /// ⚔️ Early birds, then 🎮 spontaneous play, and a timer for whatever they say is due next.
    async fn lobby(&self, change: Option<&Change>) -> Result<(), Problem> {
        if !self.presence.is_ready() {
            return Ok(());
        }
        let w = self.where_();
        let t = self.clock.now_sec();
        let early = self.hooks.early(&w, t).await?;
        let next = self.hooks.react(&w, t, change).await?;
        let due = match (early, next) {
            (None, n) => n,
            (e, None) => e,
            (Some(e), Some(n)) => Some(e.min(n)),
        };
        lock(&self.lobby_timer).take();
        let Some(due) = due else { return Ok(()) };
        let ms = (due * 1000 - self.clock.now_ms() + 500).max(1000);
        self.timer(&self.lobby_timer, ms, LiveEvent::LobbyDue);
        Ok(())
    }

    /// 🐦 One of us alone before a night: a timer for when the bot drops in.
    async fn early_bird(&self) -> Result<(), Problem> {
        if !self.presence.is_ready() {
            return Ok(());
        }
        let due = self.hooks.early_bird(&self.where_(), self.clock.now_sec()).await?;
        lock(&self.bird_timer).take();
        let Some(due) = due else { return Ok(()) };
        let ms = (due * 1000 - self.clock.now_ms() + 500).max(1000);
        self.timer(&self.bird_timer, ms, LiveEvent::BirdDue);
        Ok(())
    }

    async fn beat(&self) -> Result<(), Problem> {
        // never record "nobody's here" just because we can't see
        if !self.presence.is_ready() {
            return Ok(());
        }
        let w = self.where_();
        self.hooks.track(&w, self.clock.now_sec()).await?;
        let anyone = w.iter().any(|(_, c)| c.as_deref().is_some_and(|c| !c.is_empty()));
        if anyone {
            let mut slot = lock(&self.heartbeat);
            if slot.is_none() {
                let clock = self.clock.clone();
                let queue = self.queue.clone();
                *slot = Some(AbortOnDrop(laravel::task::spawn(async move {
                    loop {
                        clock.sleep(HEARTBEAT).await;
                        let _ = queue.send(LiveEvent::Heartbeat);
                    }
                })));
            }
        } else {
            lock(&self.heartbeat).take();
        }
        // busy rooms: keep their last_seen fresh (and their night's event alive)
        if anyone {
            self.check_rooms().await?;
            self.lobby(None).await?;
        }
        self.early_bird().await
    }

    async fn handle(&self, e: LiveEvent) -> Result<(), Problem> {
        match e {
            LiveEvent::Moved { user, from, to, at } => {
                if !self.presence.has_snapshot() {
                    return Ok(());
                }
                if let Some(from) = &from {
                    self.hooks.left_room(from, at).await?;
                }
                if to.as_deref() == Some(self.lobby.as_str()) {
                    let r = self.hooks.late_watch().await?;
                    if !r.is_empty() {
                        let text = json_text(&Value::Object(r));
                        tracing::info!("late {text}");
                    }
                }
                self.hooks.track(&self.where_(), at).await?;
                self.beat().await?;
                self.check_rooms().await?;
                self.lobby(Some(&Change { user, from, to })).await
            }
            LiveEvent::Playing | LiveEvent::LobbyDue => self.lobby(None).await,
            LiveEvent::BirdDue => self.early_bird().await,
            LiveEvent::Heartbeat => self.beat().await,
            LiveEvent::WrapUpDue => self.check_rooms().await,
            LiveEvent::Resync => {
                self.beat().await?;
                self.check_rooms().await?;
                self.lobby(None).await
            }
            LiveEvent::Stop => Ok(()),
        }
    }
}
