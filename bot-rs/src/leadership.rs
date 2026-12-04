//! Port of `leadership.ts`: exactly one running copy owns the Discord gateway, the clock and live
//! voice (blue and green overlap for a few seconds during a deploy; both serve clicks, only the
//! leader runs timers). The lock is a session advisory lock ([`LEADER_LOCK`]) on a connection of
//! its own, so it's released the moment that copy stops or loses its connection.
//!
//! The framework has no leader election: [`Leadership::lead`] runs inside the server's
//! `leadership` tick (`main`), on the bot's [`Clock`].

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use sqlx::Connection as _;
use tokio::sync::watch;

use crate::clock::Clock;
use crate::config::AppConfig;
use crate::db::LEADER_LOCK;
use crate::gateway::Gateway;
use crate::lifecycle::Lifecycle;
use crate::live::{Live, Resync};
use crate::scheduler::{OnStall, Ticker, TickerOptions};

/// Someone else leads: ask again in a second.
pub const TRY_AGAIN: Duration = Duration::from_secs(1);
/// A killed connection fails the next statement at once; nothing reports it without one.
pub const PING: Duration = Duration::from_secs(1);
/// A hung socket: a ping that doesn't come back is a lost lock too.
pub const PING_TIMEOUT: Duration = Duration::from_secs(2);
/// TCP keepalive on the lock's connection, so a dead peer is noticed (server side here: sqlx has
/// no client keepalive setting).
pub const KEEPALIVE_SECS: u32 = 10;
pub const BETWEEN_TERMS: Duration = Duration::from_secs(2);

/// Asks a running loop to stop (shutdown): the term ends in order, then [`Leadership::lead`]
/// returns. Cheap to clone.
#[derive(Clone)]
pub struct Stop {
    tx: Arc<watch::Sender<bool>>,
    rx: watch::Receiver<bool>,
}

impl Default for Stop {
    fn default() -> Self {
        let (tx, rx) = watch::channel(false);
        Self { tx: Arc::new(tx), rx }
    }
}

impl Stop {
    pub fn request(&self) {
        self.tx.send_replace(true);
    }

    #[must_use]
    pub fn requested(&self) -> bool {
        *self.rx.borrow()
    }

    /// Resolves once a stop is requested.
    pub async fn wait(&self) {
        let mut rx = self.rx.clone();
        let _ = rx.wait_for(|s| *s).await;
    }
}

/// One part of a term, running until it's closed.
pub struct Part(Option<Closer>);

type Closer = Box<dyn FnOnce() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send>;

impl Part {
    pub fn new<F, Fut>(close: F) -> Self
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        Self(Some(Box::new(move || Box::pin(close()))))
    }

    /// A part with nothing to stop.
    #[must_use]
    pub fn none() -> Self {
        Self(None)
    }

    pub async fn close(mut self) {
        if let Some(close) = self.0.take() {
            close().await;
        }
    }
}

/// What a leader's term runs. Each part runs until it's closed.
#[async_trait]
pub trait TermParts: Send + Sync {
    /// Live voice; gives back its resync, for the gateway.
    async fn live(&self) -> (Part, Resync);
    /// The bot's own voice (WP8 `botVoice.run`).
    async fn speech(&self) -> Part;
    /// The clock.
    async fn clock(&self, on_stall: Option<OnStall>) -> Part;
    /// The gateway, connecting in the background.
    async fn gateway(&self, resync: Resync) -> Part;
}

/// The bot's own voice for a term (WP8: `botVoice.run`). Until WP8, nothing runs.
#[async_trait]
pub trait Speech: Send + Sync {
    async fn run(&self) -> Part {
        Part::none()
    }
}

/// No bot voice yet (WP8).
pub struct NoSpeech;

impl Speech for NoSpeech {}

/// The app's term: Live, the bot's voice, the ticker and the gateway.
pub struct AppTerm {
    pub live: Arc<Live>,
    pub speech: Arc<dyn Speech>,
    pub ticker: Arc<Ticker>,
    pub gateway: Arc<Gateway>,
}

#[async_trait]
impl TermParts for AppTerm {
    async fn live(&self) -> (Part, Resync) {
        let watching = self.live.watch();
        let resync = watching.resync.clone();
        (Part::new(move || watching.close()), resync)
    }

    async fn speech(&self) -> Part {
        self.speech.run().await
    }

    async fn clock(&self, on_stall: Option<OnStall>) -> Part {
        let running = self.ticker.run(TickerOptions { on_stall, minute: None });
        Part::new(move || running.close())
    }

    async fn gateway(&self, resync: Resync) -> Part {
        let held = self.gateway.hold(resync);
        Part::new(move || held.close())
    }
}

#[derive(Clone, Default)]
pub struct LeadOptions {
    /// One minute's jobs have been stuck this many minutes (main restarts the bot).
    pub on_stall: Option<OnStall>,
}

/// Leadership (one per app).
pub struct Leadership {
    database_url: String,
    app_name: String,
    lifecycle: Arc<Lifecycle>,
    parts: Arc<dyn TermParts>,
    clock: Clock,
}

impl Leadership {
    #[must_use]
    pub fn new(config: &AppConfig, lifecycle: Arc<Lifecycle>, parts: Arc<dyn TermParts>, clock: Clock) -> Self {
        Self { database_url: config.database_url.expose().to_owned(), app_name: config.app_name.clone(), lifecycle, parts, clock }
    }

    /// Lead whenever this copy can, until `stop`. A term: take the lock on a connection of its own;
    /// inside it Live, the clock and the gateway (connecting in the background). The term ends when
    /// the lock's connection is lost or a stop is requested; everything in it stops, then the
    /// connection closes, which frees the lock. Then wait 2 s and try again.
    pub async fn lead(&self, opts: LeadOptions, stop: Stop) {
        loop {
            self.term(&opts, &stop).await;
            if stop.requested() {
                return;
            }
            tokio::select! {
                () = self.clock.sleep(BETWEEN_TERMS) => {}
                () = stop.wait() => return,
            }
        }
    }

    async fn connect(&self) -> Result<sqlx::PgConnection, String> {
        let options: sqlx::postgres::PgConnectOptions = self.database_url.parse().map_err(|e: sqlx::Error| format!("SqlError: {e}"))?;
        let options = options.application_name(&self.app_name).options([
            ("statement_timeout", "30s".to_owned()),
            ("idle_in_transaction_session_timeout", "60s".to_owned()),
            ("tcp_keepalives_idle", KEEPALIVE_SECS.to_string()),
        ]);
        sqlx::PgConnection::connect_with(&options).await.map_err(|e| format!("SqlError: {e}"))
    }

    async fn term(&self, opts: &LeadOptions, stop: &Stop) {
        let mut led = false;
        let result: Result<(), String> = async {
            let mut conn = self.connect().await?;
            loop {
                let ok: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
                    .bind(LEADER_LOCK)
                    .fetch_one(&mut conn)
                    .await
                    .map_err(|e| format!("SqlError: {e}"))?;
                if ok {
                    break;
                }
                tokio::select! {
                    () = self.clock.sleep(TRY_AGAIN) => {}
                    () = stop.wait() => {
                        let _ = conn.close().await;
                        return Ok(());
                    }
                }
            }
            led = true;
            // lead until the lock's connection is lost (a failing ping), or a stop
            let parts = self.start_term(opts).await;
            let outcome = loop {
                tokio::select! {
                    () = self.clock.sleep(PING) => {}
                    () = stop.wait() => break Ok(()),
                }
                let ping = self.clock.timeout(PING_TIMEOUT, sqlx::query("SELECT 1").execute(&mut conn));
                let failed = tokio::select! {
                    r = ping => match r {
                        Ok(Ok(_)) => None,
                        Ok(Err(e)) => Some(format!("SqlError: {e}")),
                        Err(_) => Some("LockLost: the ping didn't come back in 2 s".to_owned()),
                    },
                    () = stop.wait() => break Ok(()),
                };
                if let Some(e) = failed {
                    break Err(e);
                }
            };
            self.end_term(parts).await;
            // closing the session frees the lock (a lost one is gone already)
            drop(conn);
            outcome
        }
        .await;
        if let Err(e) = result {
            tracing::info!("leader lock: {} {e}", if led { "lost" } else { "retrying" });
        }
        if led {
            tracing::info!("leader: stepped down");
        }
    }

    /// The term's start, in today's order: /health says we lead, Live, the bot's voice, the clock,
    /// then the gateway (it connects in the background, retrying with back-off; until it's up,
    /// voice lookups fall back to REST and everything else carries on as normal).
    async fn start_term(&self, opts: &LeadOptions) -> [Part; 4] {
        self.lifecycle.set_leader(true);
        tracing::info!("leader: took over");
        let (voice, resync) = self.parts.live().await;
        let speech = self.parts.speech().await;
        let clock = self.parts.clock(opts.on_stall.clone()).await;
        let gateway = self.parts.gateway(resync).await;
        [voice, speech, clock, gateway]
    }

    /// The term's end, in today's order: /health stops saying we lead, the bot leaves voice if it's
    /// speaking (it needs the gateway for that), then the gateway closes (the other copy can
    /// connect), then the clock and live voice stop together (a start under way finishes, what's
    /// queued is handled).
    async fn end_term(&self, parts: [Part; 4]) {
        let [voice, speech, clock, gateway] = parts;
        self.lifecycle.set_leader(false);
        speech.close().await;
        gateway.close().await;
        tokio::join!(clock.close(), voice.close());
    }
}

/// The runtime core's services (`app.rs`, WP2). Each hook starts empty and is replaced by its
/// package: game night's starts (WP5), Live's hooks (WP4, WP5, WP6, WP8), the voice link and the
/// bot's voice (WP8).
pub fn services(app: &mut laravel::container::Registrar) {
    use crate::alerts::Alerts;
    use crate::background::Background;
    use crate::channels::Channels;
    use crate::gateway::{GatewayClient, NoVoiceLink, Twilight, VoiceLinkHooks};
    use crate::jobs::Jobs;
    use crate::live::{FeatureHooks, LiveHooks};
    use crate::presence::Presence;
    use crate::scheduler::{NoStarts, Starts};

    app.singleton(async |app| Ok(Presence::new((*app.resolve::<Clock>().await?).clone())));
    app.singleton_as(async |_| Ok(Arc::new(NoStarts) as Arc<dyn Starts>));
    app.singleton(async |app| {
        Ok(Ticker::new(
            app.resolve::<Jobs>().await?,
            app.resolve::<dyn Starts>().await?,
            app.resolve::<Alerts>().await?,
            (*app.resolve::<Clock>().await?).clone(),
        ))
    });
    app.singleton_as(async |app| Ok(Arc::new(FeatureHooks::resolve(&app).await?) as Arc<dyn LiveHooks>));
    app.singleton(async |app| {
        Ok(Live::new(
            (*app.resolve::<AppConfig>().await?).clone(),
            app.resolve::<Presence>().await?,
            app.resolve::<dyn LiveHooks>().await?,
            app.resolve::<Alerts>().await?,
            app.resolve::<Background>().await?,
            (*app.resolve::<Clock>().await?).clone(),
        ))
    });
    app.singleton_as(async |app| {
        let config = app.resolve::<AppConfig>().await?;
        Ok(Arc::new(Twilight::new(&config, (*app.resolve::<Clock>().await?).clone())) as Arc<dyn GatewayClient>)
    });
    app.singleton_as(async |_| Ok(Arc::new(NoVoiceLink) as Arc<dyn VoiceLinkHooks>));
    app.singleton(async |app| {
        Ok(Gateway::new(
            &*app.resolve::<AppConfig>().await?,
            app.resolve::<dyn GatewayClient>().await?,
            app.resolve::<Presence>().await?,
            app.resolve::<Channels>().await?,
            app.resolve::<Alerts>().await?,
            app.resolve::<dyn VoiceLinkHooks>().await?,
            (*app.resolve::<Clock>().await?).clone(),
        ))
    });
    app.singleton_as(async |_| Ok(Arc::new(NoSpeech) as Arc<dyn Speech>));
    app.singleton_as(async |app| {
        Ok(Arc::new(AppTerm {
            live: app.resolve::<Live>().await?,
            speech: app.resolve::<dyn Speech>().await?,
            ticker: app.resolve::<Ticker>().await?,
            gateway: app.resolve::<Gateway>().await?,
        }) as Arc<dyn TermParts>)
    });
    app.singleton(async |app| {
        Ok(Leadership::new(
            &*app.resolve::<AppConfig>().await?,
            app.resolve::<Lifecycle>().await?,
            app.resolve::<dyn TermParts>().await?,
            (*app.resolve::<Clock>().await?).clone(),
        ))
    });
}

/// What /health reads from the runtime core: the gateway, who's in voice, the clock.
pub struct Status {
    pub presence: Arc<crate::presence::Presence>,
    pub ticker: Arc<Ticker>,
}

impl crate::lifecycle::RuntimeStatus for Status {
    fn gateway_ready(&self) -> bool {
        self.presence.is_ready()
    }

    fn last_known(&self, user: &str) -> Option<String> {
        self.presence.last_known(user)
    }

    fn since_tick(&self) -> Option<i64> {
        self.ticker.since_tick()
    }
}

/// Hand /health the runtime core (`app.rs`, `booted`).
pub fn report_to_health(lifecycle: &Lifecycle, presence: Arc<crate::presence::Presence>, ticker: Arc<Ticker>) {
    lifecycle.set_runtime(Arc::new(Status { presence, ticker }));
}
