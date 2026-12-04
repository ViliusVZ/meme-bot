//! Port of `voicelink.ts`: the bot's own place in voice, between our gateway (gateway.rs, which
//! hands it raw payloads through [`VoiceLinkHooks`]) and the voice library (songbird, where Node
//! had @discordjs/voice). The library doesn't know our gateway connection, so it asks this link to
//! send its voice-state payloads (op 4: join, move, leave) and gets the bot's own
//! VOICE_STATE_UPDATE and VOICE_SERVER_UPDATE from it:
//!   • the gateway attaches its sender for as long as a connection is up (`attach` / `detach`)
//!   • with no gateway, a payload isn't sent and the library is told so at once (the join then
//!     never becomes ready, as Node's adapter answering `false` did)
//!   • on every fresh snapshot, a bot Discord still shows in a channel we aren't using (a crash can
//!     leave a ghost connection) is taken out of it

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};

use crate::clock::Clock;
use crate::config::AppConfig;
use crate::gateway::{SendPayload, VoiceLinkHooks};

/// How long a leave waits for the gateway to take the payload.
pub const LEAVE_WAIT: Duration = Duration::from_secs(2);

/// The op 4 that takes the bot out of voice.
#[must_use]
pub fn leave_payload(guild_id: &str) -> Value {
    json!({ "op": 4, "d": { "guild_id": guild_id, "channel_id": null, "self_mute": false, "self_deaf": false } })
}

/// What the library hears from the link (Node's `DiscordGatewayAdapterLibraryMethods`): the bot's
/// own voice events, and the gateway going away.
#[async_trait]
pub trait Library: Send + Sync {
    /// The bot's own VOICE_STATE_UPDATE.
    async fn on_voice_state(&self, d: &Value);
    /// A VOICE_SERVER_UPDATE.
    async fn on_voice_server(&self, d: &Value);
    /// The gateway's gone: the connection can't be signalled any more.
    fn destroy(&self);
}

/// The library's side of the link (Node's adapter): its payloads go out on our gateway.
pub struct Adapter {
    link: Arc<VoiceLink>,
    id: u64,
}

impl Adapter {
    /// Another handle on the same connection (the library's shard holds one).
    #[must_use]
    pub fn clone_of(other: &Self) -> Self {
        Self { link: other.link.clone(), id: other.id }
    }

    /// Send a voice-state payload; false at once with no gateway attached.
    pub async fn send_payload(&self, payload: Value) -> bool {
        self.link.send_payload(payload).await
    }

    /// The library's connection is done: the link stops feeding it (if it's still the current one).
    pub fn destroy(&self) {
        let mut s = lock(&self.link.state);
        if s.library.as_ref().is_some_and(|(id, _)| *id == self.id) {
            s.library = None;
        }
    }
}

#[derive(Default)]
struct State {
    send: Option<SendPayload>,
    self_id: String,
    channel: Option<String>,
    library: Option<(u64, Arc<dyn Library>)>,
    next: u64,
}

/// The voice link (one per app).
pub struct VoiceLink {
    guild_id: String,
    clock: Clock,
    state: Mutex<State>,
}

fn lock(m: &Mutex<State>) -> std::sync::MutexGuard<'_, State> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl VoiceLink {
    #[must_use]
    pub fn new(config: &AppConfig, clock: Clock) -> Self {
        Self { guild_id: config.guild_id.clone(), clock, state: Mutex::new(State { self_id: config.discord_app_id.clone(), ..State::default() }) }
    }

    /// Who the bot is (READY), for the library.
    #[must_use]
    pub fn self_id(&self) -> String {
        lock(&self.state).self_id.clone()
    }

    #[must_use]
    pub fn guild_id(&self) -> &str {
        &self.guild_id
    }

    /// The channel Discord last showed the bot in.
    #[must_use]
    pub fn self_channel(&self) -> Option<String> {
        lock(&self.state).channel.clone()
    }

    /// Is a gateway connection attached?
    #[must_use]
    pub fn attached(&self) -> bool {
        lock(&self.state).send.is_some()
    }

    /// For the library (`adapterCreator`): a connection starts, and it's the one the link feeds
    /// from now on.
    pub fn adapter(self: &Arc<Self>, library: Arc<dyn Library>) -> Adapter {
        let mut s = lock(&self.state);
        s.next += 1;
        let id = s.next;
        s.library = Some((id, library));
        Adapter { link: self.clone(), id }
    }

    fn library(&self) -> Option<Arc<dyn Library>> {
        lock(&self.state).library.as_ref().map(|(_, l)| l.clone())
    }

    /// Send one payload on the attached gateway; false with none (Node's `sendPayload`).
    pub async fn send_payload(&self, payload: Value) -> bool {
        let send = lock(&self.state).send.clone();
        match send {
            Some(send) => {
                send(payload).await;
                true
            }
            None => false,
        }
    }

    async fn send_now(&self, payload: Value) {
        let send = lock(&self.state).send.clone();
        if let Some(send) = send {
            let _ = self.clock.timeout(LEAVE_WAIT, send(payload)).await;
        }
    }

    /// Make sure the bot isn't in voice: if Discord shows it in a channel, leave (waits up to 2 s
    /// for the send).
    pub async fn leave(&self) {
        let Some(channel) = self.self_channel() else { return };
        tracing::info!("voice: making sure I'm out of {channel}");
        self.send_now(leave_payload(&self.guild_id)).await;
    }
}

#[async_trait]
impl VoiceLinkHooks for VoiceLink {
    async fn snapshot(&self, voice_states: &[Value]) {
        let me = self.self_id();
        let mine = voice_states.iter().find(|v| v["user_id"].as_str() == Some(me.as_str())).and_then(|v| v["channel_id"].as_str()).map(str::to_owned);
        lock(&self.state).channel.clone_from(&mine);
        let Some(mine) = mine else { return };
        if self.library().is_some() {
            return;
        }
        tracing::info!("voice: Discord shows me in {mine} with no visit under way, leaving");
        self.send_now(leave_payload(&self.guild_id)).await;
    }

    async fn self_state(&self, d: &Value) {
        if d["user_id"].as_str() != Some(self.self_id().as_str()) {
            return;
        }
        let channel = d["channel_id"].as_str().map(str::to_owned);
        lock(&self.state).channel.clone_from(&channel);
        if let Some(library) = self.library() {
            library.on_voice_state(d).await;
        }
    }

    async fn server_update(&self, d: &Value) {
        if let Some(library) = self.library() {
            library.on_voice_server(d).await;
        }
    }

    async fn set_self(&self, user_id: &str) {
        user_id.clone_into(&mut lock(&self.state).self_id);
    }

    fn attach(&self, send: SendPayload) {
        lock(&self.state).send = Some(send);
    }

    fn detach(&self) {
        let library = {
            let mut s = lock(&self.state);
            s.send = None;
            // the gateway's gone: the library's connection can't be signalled any more
            s.library.take()
        };
        if let Some((_, library)) = library {
            library.destroy();
        }
    }
}
