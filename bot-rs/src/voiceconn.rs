//! Port of `voiceconn.ts`: joining a voice channel and playing clips, through songbird (where Node
//! had @discordjs/voice; Discord's end-to-end encryption, DAVE, comes from davey in both). The
//! library signals over our own gateway (voicelink.rs). Tests replace the whole connector with a
//! fake.
//!
//! Clips are WebM Opus (Edge, the jingles) or Ogg Opus (Gemini, opusogg.rs), handed to the library
//! as they are; it demuxes them itself, no ffmpeg anywhere.
//!
//! Like Node's, the library is given no timeouts of its own: a join that never gets the gateway's
//! answer just never becomes ready, and the caller decides how long to wait (botvoice's 10 s).

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use songbird::error::{JoinError, JoinResult};
use songbird::events::{Event, EventContext, EventHandler, TrackEvent};
use songbird::id::{ChannelId, GuildId, UserId};
use tokio::sync::{Mutex, oneshot, watch};

use crate::voicelink::{Adapter, Library, VoiceLink};

/// A join, a connection or a playback that went wrong (Node's `VoiceFailed`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VoiceFailed(pub String);

impl std::fmt::Display for VoiceFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for VoiceFailed {}

/// One visit's connection.
#[async_trait]
pub trait VoiceConnection: Send + Sync {
    /// Done once the connection is ready to play (fails if it's torn down first).
    async fn ready(&self) -> Result<(), VoiceFailed>;
    /// Play one clip (WebM or Ogg Opus) to its end.
    async fn play(&self, clip: &[u8]) -> Result<(), VoiceFailed>;
    /// Stop and leave the channel. Never fails; safe to call twice.
    async fn leave(&self);
}

#[async_trait]
pub trait VoiceConnector: Send + Sync {
    async fn join(&self, channel_id: &str) -> Result<Box<dyn VoiceConnection>, VoiceFailed>;
}

/// The real connector: songbird over our gateway.
pub struct SongbirdConnector {
    link: Arc<VoiceLink>,
}

impl SongbirdConnector {
    #[must_use]
    pub fn new(link: Arc<VoiceLink>) -> Self {
        Self { link }
    }
}

fn id(s: &str, what: &str) -> Result<std::num::NonZeroU64, VoiceFailed> {
    s.parse::<u64>().ok().and_then(std::num::NonZeroU64::new).ok_or_else(|| VoiceFailed(format!("join: {what} {s:?} isn't an id")))
}

/// The library's connection as the link sees it: the bot's voice events go into the call, and
/// the gateway going away tears it down.
struct SongbirdLibrary {
    call: Arc<Mutex<songbird::Call>>,
    torn: watch::Sender<bool>,
}

#[async_trait]
impl Library for SongbirdLibrary {
    async fn on_voice_state(&self, d: &Value) {
        let session = d["session_id"].as_str().unwrap_or_default().to_owned();
        let channel = d["channel_id"].as_str().and_then(|c| c.parse::<u64>().ok()).and_then(std::num::NonZeroU64::new).map(ChannelId);
        self.call.lock().await.update_state(session, channel);
    }

    async fn on_voice_server(&self, d: &Value) {
        let Some(endpoint) = d["endpoint"].as_str() else { return };
        let token = d["token"].as_str().unwrap_or_default().to_owned();
        self.call.lock().await.update_server(endpoint.to_owned(), token);
    }

    fn destroy(&self) {
        self.torn.send_replace(true);
    }
}

/// The library's view of our gateway: its op 4s go out through the link's adapter.
struct LinkShard(Arc<std::sync::OnceLock<Adapter>>);

#[async_trait]
impl songbird::shards::VoiceUpdate for LinkShard {
    async fn update_voice_state(&self, guild_id: GuildId, channel_id: Option<ChannelId>, _self_deaf: bool, self_mute: bool) -> JoinResult<()> {
        // Node joined with selfDeaf: true (the bot never listens); a leave goes out undeafened
        let payload = json!({
            "op": 4,
            "d": { "guild_id": guild_id.0.to_string(), "channel_id": channel_id.map(|c| c.0.to_string()), "self_mute": self_mute, "self_deaf": channel_id.is_some() },
        });
        let Some(adapter) = self.0.get() else { return Err(JoinError::NoSender) };
        if adapter.send_payload(payload).await { Ok(()) } else { Err(JoinError::NoSender) }
    }
}

#[async_trait]
impl VoiceConnector for SongbirdConnector {
    async fn join(&self, channel_id: &str) -> Result<Box<dyn VoiceConnection>, VoiceFailed> {
        let guild = GuildId(id(self.link.guild_id(), "guild")?);
        let me = UserId(id(&self.link.self_id(), "user")?);
        let channel = ChannelId(id(channel_id, "channel")?);
        let config = songbird::Config::default().gateway_timeout(None).driver_timeout(None);
        let slot = Arc::new(std::sync::OnceLock::new());
        let shard = songbird::shards::Shard::Generic(Arc::new(LinkShard(slot.clone())));
        let call = Arc::new(Mutex::new(songbird::Call::from_config(guild, shard, me, config)));
        let (torn, _) = watch::channel(false);
        let library = Arc::new(SongbirdLibrary { call, torn });
        let adapter = self.link.adapter(library.clone());
        let _ = slot.set(Adapter::clone_of(&adapter));
        // the first stage sends the op 4; the second (awaited in `ready`, with the lock let go)
        // waits for the gateway's answer and the driver's connection
        let join = library.call.lock().await.join(channel).await;
        let (done_tx, done_rx) = watch::channel(None);
        match join {
            Ok(join) => {
                tokio::spawn(async move {
                    let result = join.await.map_err(|e| e.to_string());
                    done_tx.send_replace(Some(result));
                });
            }
            // no gateway to send on: the library never hears back, as Node's adapter answering
            // `false` left its connection signalling
            Err(JoinError::NoSender) => drop(done_tx),
            Err(e) => {
                adapter.destroy();
                return Err(VoiceFailed(format!("join: {e}")));
            }
        }
        Ok(Box::new(SongbirdConnection { adapter, library, done: done_rx, left: std::sync::atomic::AtomicBool::new(false) }))
    }
}

struct SongbirdConnection {
    adapter: Adapter,
    library: Arc<SongbirdLibrary>,
    /// The join's outcome, once it has one (the sender is gone when it never will).
    done: watch::Receiver<Option<Result<(), String>>>,
    left: std::sync::atomic::AtomicBool,
}

const TORN: &str = "the connection was torn down";

impl SongbirdConnection {
    fn torn(&self) -> bool {
        *self.library.torn.borrow() || self.left.load(std::sync::atomic::Ordering::SeqCst)
    }
}

struct Notify(std::sync::Mutex<Option<oneshot::Sender<Result<(), String>>>>);

#[async_trait]
impl EventHandler for Notify {
    async fn act(&self, ctx: &EventContext<'_>) -> Option<Event> {
        let outcome = match ctx {
            EventContext::Track(tracks) => match tracks.first().map(|(state, _)| &state.playing) {
                Some(songbird::tracks::PlayMode::Errored(e)) => Err(format!("playback: {e}")),
                _ => Ok(()),
            },
            _ => Ok(()),
        };
        if let Some(tx) = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
            let _ = tx.send(outcome);
        }
        Some(Event::Cancel)
    }
}

#[async_trait]
impl VoiceConnection for SongbirdConnection {
    async fn ready(&self) -> Result<(), VoiceFailed> {
        let mut done = self.done.clone();
        let mut torn = self.library.torn.subscribe();
        if self.torn() {
            return Err(VoiceFailed(TORN.into()));
        }
        let outcome = async {
            loop {
                if let Some(result) = done.borrow_and_update().clone() {
                    return result;
                }
                if done.changed().await.is_err() {
                    // no answer will ever come
                    std::future::pending::<()>().await;
                }
            }
        };
        tokio::select! {
            result = outcome => result.map_err(|e| VoiceFailed(format!("join: {e}"))),
            _ = torn.wait_for(|t| *t) => Err(VoiceFailed(TORN.into())),
        }
    }

    async fn play(&self, clip: &[u8]) -> Result<(), VoiceFailed> {
        if self.torn() {
            return Err(VoiceFailed(TORN.into()));
        }
        let (tx, rx) = oneshot::channel();
        let notify = Arc::new(Notify(std::sync::Mutex::new(Some(tx))));
        {
            let mut call = self.library.call.lock().await;
            let track = call.play_input(songbird::input::Input::from(clip.to_vec()));
            for event in [TrackEvent::End, TrackEvent::Error] {
                track.add_event(Event::Track(event), Forward(notify.clone())).map_err(|e| VoiceFailed(format!("playback: {e}")))?;
            }
        }
        let mut torn = self.library.torn.subscribe();
        tokio::select! {
            outcome = rx => match outcome {
                Ok(result) => result.map_err(VoiceFailed),
                Err(_) => Err(VoiceFailed("playback: the track went away".into())),
            },
            _ = torn.wait_for(|t| *t) => Err(VoiceFailed(TORN.into())),
        }
    }

    async fn leave(&self) {
        if self.left.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let mut call = self.library.call.lock().await;
        call.stop();
        if !*self.library.torn.borrow() {
            let _ = call.leave().await;
        }
        drop(call);
        self.library.torn.send_replace(true);
        self.adapter.destroy();
    }
}

/// One clip's end (or error), shared by both of its events.
struct Forward(Arc<Notify>);

#[async_trait]
impl EventHandler for Forward {
    async fn act(&self, ctx: &EventContext<'_>) -> Option<Event> {
        self.0.act(ctx).await
    }
}
