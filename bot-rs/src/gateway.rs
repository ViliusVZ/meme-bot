//! Port of `gateway.ts`: the live connection to Discord (leader only). We only need voice: which
//! channel each person is in, the moment it changes. The library (twilight, as @discordjs/ws was)
//! handles heartbeats, reconnects and session resumes (a resume replays the events we missed, so
//! the picture stays exact across short drops). Interactions still arrive over HTTP, so clicks
//! keep working even while this reconnects. It also carries the bot's own voice (WP8's voice link,
//! [`VoiceLinkHooks`]): its voice-state payloads out, its voice events in.
//!
//! The library sits behind [`GatewayClient`] and [`Socket`] (twilight in production, a fake in
//! tests), and hands over raw payloads: `{t, d}` as Discord sent them. Its events only go on a
//! queue; one task handles them, in order. Twilight's types stay in this file.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
use tokio::sync::{mpsc, watch};

use crate::alerts::{Alerts, Problem};
use crate::channels::{Channel, Channels};
use crate::clock::Clock;
use crate::config::AppConfig;
use crate::jobs::{AbortOnDrop, panic_text};
use crate::presence::{Activity, Presence};

pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
pub const DISALLOWED_INTENTS: u16 = 4014;
/// ms, doubling each failed connect…
pub const FIRST_RETRY: u64 = 2000;
/// …up to a minute.
pub const LAST_RETRY: u64 = 60_000;

/// `GatewayIntentBits`.
pub const GUILDS: u64 = 1;
pub const GUILD_VOICE_STATES: u64 = 1 << 7;
pub const GUILD_PRESENCES: u64 = 1 << 8;

/// What the gateway told us, in the order it told us.
#[derive(Clone, Debug, PartialEq)]
pub enum GatewayEvent {
    /// A dispatch: its type (`t`) and data (`d`), as Discord sent them.
    Dispatch { t: String, d: Value },
    Ready,
    Resumed,
    Closed(u16),
    Error(String),
}

impl GatewayEvent {
    #[must_use]
    pub fn dispatch(t: &str, d: Value) -> Self {
        Self::Dispatch { t: t.to_owned(), d }
    }

    fn label(&self) -> String {
        match self {
            Self::Dispatch { t, .. } => t.clone(),
            Self::Ready => "Ready".into(),
            Self::Resumed => "Resumed".into(),
            Self::Closed(_) => "Closed".into(),
            Self::Error(_) => "Error".into(),
        }
    }
}

/// A connect that failed, timed out, or was refused: its detail.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GatewayUnavailable(pub String);

impl std::fmt::Display for GatewayUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "GatewayUnavailable: {}", self.0)
    }
}

impl std::error::Error for GatewayUnavailable {}

/// Where a connection's events go.
pub type Emit = mpsc::UnboundedSender<GatewayEvent>;

/// One connection to Discord's gateway, as the library gives it.
#[async_trait]
pub trait Socket: Send + Sync {
    /// Connect; done once the session is ready.
    async fn connect(&self) -> Result<(), GatewayUnavailable>;
    /// A voice-state payload (op 4) for the bot itself.
    async fn send(&self, payload: Value) -> Result<(), GatewayUnavailable>;
    async fn destroy(&self);
}

/// Makes connections (twilight in production; a fake in tests).
#[async_trait]
pub trait GatewayClient: Send + Sync {
    async fn open(&self, intents: u64, emit: Emit) -> Result<Arc<dyn Socket>, GatewayUnavailable>;
}

/// Sends the bot's own voice payloads on the connection.
pub type SendPayload = Arc<dyn Fn(Value) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// The bot's own voice (WP8 `voicelink.ts`): what the gateway hands it. Until WP8, nothing.
#[async_trait]
pub trait VoiceLinkHooks: Send + Sync {
    /// GUILD_CREATE's voice states (a bot left in a channel by a crash leaves it).
    async fn snapshot(&self, _voice_states: &[Value]) {}
    /// One of ours' VOICE_STATE_UPDATE.
    async fn self_state(&self, _d: &Value) {}
    async fn server_update(&self, _d: &Value) {}
    /// READY: who the bot is.
    async fn set_self(&self, _user_id: &str) {}
    /// A connection is up: payloads go out on it…
    fn attach(&self, _send: SendPayload) {}
    /// …until it goes.
    fn detach(&self) {}
}

/// No voice link yet (WP8).
pub struct NoVoiceLink;

impl VoiceLinkHooks for NoVoiceLink {}

/// After each fresh snapshot of who's in voice (Live's resync).
pub type OnSnapshot = Arc<dyn Fn() + Send + Sync>;

/// The gateway (one per app).
pub struct Gateway {
    inner: Arc<Inner>,
}

struct Inner {
    guild_id: String,
    presences: bool,
    client: Arc<dyn GatewayClient>,
    presence: Arc<Presence>,
    channels: Arc<Channels>,
    alerts: Arc<Alerts>,
    link: Arc<dyn VoiceLinkHooks>,
    clock: Clock,
    /// Discord refused the presence intent (it's off in the Developer Portal): from then on, connect without it.
    presences_refused: AtomicBool,
}

/// The connection of the moment: its socket and its event loop.
struct Session {
    socket: Option<Arc<dyn Socket>>,
    events: AbortOnDrop<()>,
    attached: bool,
}

/// The gateway held for a term; [`Held::close`] disconnects.
pub struct Held {
    task: AbortOnDrop<()>,
    session: Arc<Mutex<Option<Session>>>,
    inner: Arc<Inner>,
}

impl Held {
    /// The term's end: disconnect, and stop trusting what we had.
    pub async fn close(self) {
        drop(self.task);
        self.inner.teardown(&self.session).await;
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Gateway {
    #[must_use]
    pub fn new(
        config: &AppConfig,
        client: Arc<dyn GatewayClient>,
        presence: Arc<Presence>,
        channels: Arc<Channels>,
        alerts: Arc<Alerts>,
        link: Arc<dyn VoiceLinkHooks>,
        clock: Clock,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                guild_id: config.guild_id.clone(),
                presences: config.presences,
                client,
                presence,
                channels,
                alerts,
                link,
                clock,
                presences_refused: AtomicBool::new(false),
            }),
        }
    }

    /// Hold the gateway for a leader's term: connect in the background, retrying with back-off
    /// (say, Discord is down); until it's up, voice lookups fall back to REST and everything else
    /// carries on. `on_snapshot` runs after each fresh snapshot of who's in voice.
    #[must_use]
    pub fn hold(&self, on_snapshot: OnSnapshot) -> Held {
        let session: Arc<Mutex<Option<Session>>> = Arc::new(Mutex::new(None));
        let inner = self.inner.clone();
        let slot = session.clone();
        let task = AbortOnDrop(laravel::task::spawn(async move {
            let mut attempt: u32 = 0;
            loop {
                let wait = LAST_RETRY.min(FIRST_RETRY.saturating_mul(2u64.saturating_pow(attempt)));
                // each attempt on its own: a failed one is torn down at once; a good one is held
                // until the term ends
                match inner.session(&on_snapshot, &slot).await {
                    Ok(()) => std::future::pending::<()>().await,
                    Err(e) => {
                        inner.teardown(&slot).await;
                        tracing::info!("gateway: connect failed, retrying in {} s {}", wait / 1000, e.0);
                    }
                }
                inner.clock.sleep(Duration::from_millis(wait)).await;
                attempt = attempt.saturating_add(1);
            }
        }));
        Held { task, session, inner: self.inner.clone() }
    }
}

impl Inner {
    fn ours(&self, d: &Value) -> bool {
        d["guild_id"].as_str() == Some(self.guild_id.as_str())
    }

    /// One connection: connected within 30 s, or failed (the caller tears it down).
    async fn session(self: &Arc<Self>, on_snapshot: &OnSnapshot, slot: &Arc<Mutex<Option<Session>>>) -> Result<(), GatewayUnavailable> {
        let refused = self.presences_refused.load(Ordering::SeqCst);
        let intents = GUILDS | GUILD_VOICE_STATES | if self.presences && !refused { GUILD_PRESENCES } else { 0 };
        let (emit, mut events) = mpsc::unbounded_channel::<GatewayEvent>();
        // the gateway's event loop: one event's failure is reported and the next is still handled;
        // without it one bad payload would leave voice frozen for the rest of the term
        let looping = {
            let me = self.clone();
            let on_snapshot = on_snapshot.clone();
            AbortOnDrop(laravel::task::spawn(async move {
                while let Some(e) = events.recv().await {
                    let label = e.label();
                    let one = me.clone();
                    let snap = on_snapshot.clone();
                    let mut task = AbortOnDrop(laravel::task::spawn(async move { one.handle(e, &snap).await }));
                    let result = match (&mut task.0).await {
                        Ok(r) => r,
                        Err(join) => Err(Problem::error(panic_text(join))),
                    };
                    if let Err(problem) = result {
                        me.alerts.failed(&format!("a gateway event ({label})"), &problem, &[]);
                    }
                }
            }))
        };
        *lock(slot) = Some(Session { socket: None, events: looping, attached: false });
        let socket = self.client.open(intents, emit).await?;
        if let Some(s) = lock(slot).as_mut() {
            s.socket = Some(socket.clone());
        }
        // the library waits for READY with no limit of its own (it keeps retrying inside), so bound it
        match self.clock.timeout(CONNECT_TIMEOUT, socket.connect()).await {
            Ok(r) => r?,
            Err(_) => return Err(GatewayUnavailable("Error: gateway connect timed out".into())),
        }
        // the bot's own voice goes out on this connection while it lasts
        let out = socket.clone();
        self.link.attach(Arc::new(move |payload: Value| {
            let out = out.clone();
            Box::pin(async move {
                if let Err(e) = out.send(payload).await {
                    tracing::info!("gateway: voice payload not sent {}", e.0);
                }
            })
        }));
        if let Some(s) = lock(slot).as_mut() {
            s.attached = true;
        }
        Ok(())
    }

    /// The connection goes: the voice link lets go of it, what we had is no longer trusted, the
    /// socket is destroyed, the event loop stops.
    async fn teardown(&self, slot: &Mutex<Option<Session>>) {
        let Some(session) = lock(slot).take() else { return };
        if session.attached {
            self.link.detach();
        }
        if let Some(socket) = session.socket {
            self.presence.invalidate();
            self.channels.invalidate();
            socket.destroy().await;
        }
        drop(session.events);
    }

    async fn handle(&self, e: GatewayEvent, on_snapshot: &OnSnapshot) -> Result<(), Problem> {
        match e {
            GatewayEvent::Dispatch { t, d } => self.dispatch(&t, &d, on_snapshot).await,
            GatewayEvent::Ready => {
                tracing::info!("gateway: ready");
                Ok(())
            }
            GatewayEvent::Resumed => {
                // the missed events were replayed in order, so what we had is still right
                self.presence.revalidate();
                tracing::info!("gateway: resumed");
                Ok(())
            }
            GatewayEvent::Closed(code) => {
                // until we resume (or get a new snapshot), fall back to asking Discord over REST
                self.presence.invalidate();
                tracing::info!("gateway: closed {code}");
                if code == DISALLOWED_INTENTS && self.presences && !self.presences_refused.swap(true, Ordering::SeqCst) {
                    // the next connect goes without it: voice (and everything else) must not depend on it
                    self.alerts.failed(
                        "connecting with the presence intent",
                        &Problem::text("Discord refused it (4014): turn on Presence Intent in the Developer Portal. Carrying on without game detection."),
                        &[],
                    );
                }
                Ok(())
            }
            GatewayEvent::Error(message) => {
                tracing::info!("gateway: error {message}");
                Ok(())
            }
        }
    }

    async fn dispatch(&self, t: &str, d: &Value, on_snapshot: &OnSnapshot) -> Result<(), Problem> {
        let guild = self.guild_id.as_str();
        match t {
            "GUILD_CREATE" if d["id"].as_str() == Some(guild) => {
                // during a Discord outage the guild arrives "unavailable", without voice states:
                // that's not "everyone left", so keep waiting for the real thing (lookups fall back to REST)
                if d["unavailable"].as_bool() == Some(true) {
                    self.presence.invalidate();
                    self.channels.invalidate();
                    tracing::info!("gateway: guild unavailable (Discord outage)");
                    return Ok(());
                }
                // a fresh connection: the full picture of who's in voice right now, and of the channels
                let channels: Vec<Channel> = d["channels"]
                    .as_array()
                    .map(|list| list.iter().map(|c| serde_json::from_value::<Channel>(c.clone())).collect::<Result<_, _>>())
                    .transpose()
                    .map_err(|e| Problem::text(format!("TypeError: {e}")))?
                    .unwrap_or_default();
                self.channels.snapshot(channels);
                let voice_states: Vec<Value> = d["voice_states"].as_array().cloned().unwrap_or_default();
                let states: Vec<(String, Option<String>)> = voice_states
                    .iter()
                    .map(|v| (v["user_id"].as_str().unwrap_or_default().to_owned(), v["channel_id"].as_str().map(str::to_owned)))
                    .collect();
                self.presence.snapshot(&states);
                self.link.snapshot(&voice_states).await;
                for p in d["presences"].as_array().cloned().unwrap_or_default() {
                    let Some(user) = p["user"]["id"].as_str() else {
                        return Err(Problem::text("TypeError: Cannot read properties of null (reading 'id')"));
                    };
                    self.presence.set_activities(user, &Activity::list(p.get("activities")));
                }
                tracing::info!("gateway: voice snapshot {} in voice", voice_states.len());
                on_snapshot();
            }
            "CHANNEL_CREATE" | "CHANNEL_UPDATE" if self.ours(d) => self.channels.upsert(d),
            "CHANNEL_DELETE" if self.ours(d) => self.channels.remove(d["id"].as_str().unwrap_or_default()),
            "GUILD_DELETE" if d["id"].as_str() == Some(guild) => {
                // outage (or we were removed): stop trusting what we had
                self.presence.invalidate();
                self.channels.invalidate();
                let why = if d["unavailable"].as_bool() == Some(true) { " (outage)" } else { "" };
                tracing::info!("gateway: guild gone{why}");
            }
            "VOICE_STATE_UPDATE" if self.ours(d) => {
                let user = d["user_id"].as_str().unwrap_or_default();
                self.presence.update(user, d["channel_id"].as_str());
                self.link.self_state(d).await;
            }
            "VOICE_SERVER_UPDATE" if self.ours(d) => self.link.server_update(d).await,
            "READY" => {
                let Some(user) = d["user"]["id"].as_str() else {
                    return Err(Problem::text("TypeError: Cannot read properties of undefined (reading 'id')"));
                };
                self.link.set_self(user).await;
            }
            "PRESENCE_UPDATE" if self.ours(d) => {
                let Some(user) = d["user"]["id"].as_str() else {
                    return Err(Problem::text("TypeError: Cannot read properties of null (reading 'id')"));
                };
                self.presence.set_activities(user, &Activity::list(d.get("activities")));
            }
            _ => {}
        }
        Ok(())
    }
}

// ---------------------------------------------------------------- twilight

/// The production client: one twilight shard per connection.
pub struct Twilight {
    token: crate::config::Secret,
    clock: Clock,
}

impl Twilight {
    #[must_use]
    pub fn new(config: &AppConfig, clock: Clock) -> Self {
        Self { token: config.discord_token.clone(), clock }
    }
}

#[async_trait]
impl GatewayClient for Twilight {
    async fn open(&self, intents: u64, emit: Emit) -> Result<Arc<dyn Socket>, GatewayUnavailable> {
        use twilight_gateway::{Intents, Shard, ShardId};
        let shard = Shard::new(ShardId::ONE, self.token.expose().to_owned(), Intents::from_bits_truncate(intents));
        let sender = shard.sender();
        let (ready_tx, ready) = watch::channel(false);
        let closing = Arc::new(AtomicBool::new(false));
        let pump = laravel::task::spawn(pump(shard, emit, ready_tx, closing.clone()));
        Ok(Arc::new(TwilightSocket { sender, ready, closing, pump: Mutex::new(Some(pump)), clock: self.clock.clone() }))
    }
}

struct TwilightSocket {
    sender: twilight_gateway::MessageSender,
    ready: watch::Receiver<bool>,
    closing: Arc<AtomicBool>,
    pump: Mutex<Option<tokio::task::JoinHandle<()>>>,
    clock: Clock,
}

#[async_trait]
impl Socket for TwilightSocket {
    async fn connect(&self) -> Result<(), GatewayUnavailable> {
        let mut ready = self.ready.clone();
        ready.wait_for(|r| *r).await.map(|_| ()).map_err(|_| GatewayUnavailable("Error: the gateway connection ended".into()))
    }

    async fn send(&self, payload: Value) -> Result<(), GatewayUnavailable> {
        self.sender.send(payload.to_string()).map_err(|e| GatewayUnavailable(format!("Error: {e}")))
    }

    async fn destroy(&self) {
        self.closing.store(true, Ordering::SeqCst);
        if let Err(e) = self.sender.close(twilight_gateway::CloseFrame::NORMAL) {
            tracing::info!("gateway close Error: {e}");
        }
        let pump = lock(&self.pump).take();
        if let Some(mut pump) = pump {
            // until Discord acknowledges the close, at most 3 s
            if self.clock.timeout(Duration::from_secs(3), &mut pump).await.is_err() {
                pump.abort();
            }
        }
    }
}

/// Polls the shard and puts what it says on the queue, until it closes for good.
async fn pump(mut shard: twilight_gateway::Shard, emit: Emit, ready: watch::Sender<bool>, closing: Arc<AtomicBool>) {
    use futures_core::Stream;
    use twilight_gateway::Message;
    loop {
        let next = std::future::poll_fn(|cx| Pin::new(&mut shard).poll_next(cx)).await;
        match next {
            None => return,
            Some(Err(e)) => {
                let _ = emit.send(GatewayEvent::Error(e.to_string()));
            }
            Some(Ok(Message::Close(frame))) => {
                let _ = emit.send(GatewayEvent::Closed(frame.map_or(1005, |f| f.code)));
                if closing.load(Ordering::SeqCst) {
                    return;
                }
            }
            Some(Ok(Message::Text(text))) => {
                let Ok(payload) = serde_json::from_str::<Value>(&text) else { continue };
                if payload["op"].as_i64() != Some(0) {
                    continue;
                }
                let t = payload["t"].as_str().unwrap_or_default().to_owned();
                let d = payload.get("d").cloned().unwrap_or(Value::Null);
                let _ = emit.send(GatewayEvent::Dispatch { t: t.clone(), d });
                match t.as_str() {
                    "READY" => {
                        let _ = emit.send(GatewayEvent::Ready);
                        let _ = ready.send(true);
                    }
                    "RESUMED" => {
                        let _ = emit.send(GatewayEvent::Resumed);
                        let _ = ready.send(true);
                    }
                    _ => {}
                }
            }
        }
    }
}
