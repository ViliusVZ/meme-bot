//! Port of `discord.ts`: Discord's REST API behind one trait, [`DiscordApi`] (PLAN rule 5). The
//! real implementation is [`rest::Rest`]: Node's retry rules on the bot's clock, typed errors
//! ([`DiscordError`]), webhooks without the token, multipart voice messages, and our own channel
//! changes reported to the channel cache. Tests run that same client over the recording fake
//! transport (`testing::fake`), so feature code always talks to `dyn DiscordApi`.
//!
//! No twilight types here: ids are strings, bodies are JSON values, answers are the few fields the
//! bot reads.

pub mod errors;
pub mod rest;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use self::errors::DiscordError;
pub use crate::channels::Channel;

pub const API: &str = "https://discord.com/api/v10";
pub const USER_AGENT: &str = "DiscordBot (https://github.com/ViliusVZ/meme-bot, 3.0)";

/// Components v2.
pub const IS_COMPONENTS_V2: u64 = 1 << 15;
pub const EPHEMERAL: u64 = 1 << 6;
/// Suppress notifications.
pub const SILENT: u64 = 1 << 12;
/// A voice message.
pub const VOICE_MESSAGE: u64 = 8192;

/// Interaction response types.
pub mod response {
    pub const PONG: u64 = 1;
    pub const MESSAGE: u64 = 4;
    pub const DEFERRED_MESSAGE: u64 = 5;
    pub const DEFERRED_UPDATE: u64 = 6;
    pub const UPDATE_MESSAGE: u64 = 7;
    pub const AUTOCOMPLETE: u64 = 8;
    pub const MODAL: u64 = 9;
}

/// A message we made or edited.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_id: Option<String>,
}

/// Anything with an id (a channel, a thread, an event, a user).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WithId {
    pub id: String,
}

/// A message from a channel listing.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Listed {
    pub id: String,
    pub author: WithId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub components: Option<Vec<Value>>,
}

/// Someone's voice state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceState {
    #[serde(default)]
    pub channel_id: Option<String>,
}

/// What an interaction webhook answered: the edit landed (2xx) or it didn't. `None` from the
/// methods: no answer at all.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebhookResult {
    pub status: u16,
    pub ok: bool,
    pub text: String,
}

/// One channel move for [`DiscordApi::reorder_channels`].
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ChannelMove {
    pub id: String,
    pub position: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lock_permissions: Option<bool>,
}

pub type Result<T> = std::result::Result<T, DiscordError>;

/// Every REST call the bot makes (INVENTORY §3.2), one method per endpoint.
#[async_trait]
pub trait DiscordApi: Send + Sync {
    /// Any endpoint, answered as Discord sent it (the admin passthrough, the hub action). The
    /// method is upper-cased; anything but GET/POST/PATCH/PUT/DELETE is Rejected 405 "method?".
    async fn request(&self, method: &str, path: &str, body: Option<Value>) -> Result<Value>;
    async fn create_message(&self, channel_id: &str, body: Value) -> Result<Message>;
    /// A voice message (flag 8192): Ogg Opus audio, its length in seconds and its waveform.
    async fn create_voice_message(&self, channel_id: &str, ogg: Vec<u8>, duration_secs: f64, waveform: &str) -> Result<Message>;
    async fn edit_message(&self, channel_id: &str, message_id: &str, body: Value) -> Result<Message>;
    async fn delete_message(&self, channel_id: &str, message_id: &str) -> Result<()>;
    async fn bulk_delete(&self, channel_id: &str, messages: &[String]) -> Result<()>;
    /// `query` is appended as is ("?limit=100&before=…").
    async fn list_messages(&self, channel_id: &str, query: &str) -> Result<Vec<Listed>>;
    async fn create_thread(&self, channel_id: &str, message_id: &str, body: Value) -> Result<WithId>;
    /// An array, or `{items:[{message}]}`, as Discord answers.
    async fn pins(&self, channel_id: &str) -> Result<Value>;
    async fn pin(&self, channel_id: &str, message_id: &str) -> Result<()>;
    async fn get_channel(&self, channel_id: &str) -> Result<WithId>;
    /// A channel's name, or `None` if it has none.
    async fn channel_name(&self, channel_id: &str) -> Result<Option<String>>;
    async fn edit_channel(&self, channel_id: &str, body: Value) -> Result<()>;
    async fn delete_channel(&self, channel_id: &str) -> Result<()>;
    async fn create_channel(&self, body: Value) -> Result<WithId>;
    async fn reorder_channels(&self, moves: &[ChannelMove]) -> Result<()>;
    /// All channels: from the live cache, or over REST when we don't have one.
    async fn list_channels(&self) -> Result<Vec<Channel>>;
    /// `channel_id: None` disconnects.
    async fn move_member(&self, user_id: &str, channel_id: Option<&str>) -> Result<()>;
    async fn create_event(&self, body: Value) -> Result<WithId>;
    async fn edit_event(&self, event_id: &str, body: Value) -> Result<Value>;
    async fn delete_event(&self, event_id: &str) -> Result<()>;
    async fn voice_state(&self, user_id: &str) -> Result<VoiceState>;
    async fn register_commands(&self, commands: Value) -> Result<Value>;
    async fn create_dm(&self, user_id: &str) -> Result<WithId>;
    async fn current_user(&self) -> Result<WithId>;
    /// Interaction webhooks don't need the bot token; Discord may not have processed our reply yet.
    async fn followup(&self, token: &str, body: Value) -> Option<WebhookResult>;
    async fn edit_original(&self, token: &str, body: Value) -> Option<WebhookResult>;
    async fn original_message(&self, token: &str) -> Option<WebhookResult>;
}

/// `messageLink`.
#[must_use]
pub fn message_link(guild_id: &str, channel_id: &str, message_id: &str) -> String {
    format!("https://discord.com/channels/{guild_id}/{channel_id}/{message_id}")
}

/// `avatarUrl`: the user's avatar, or the default one their id picks.
#[must_use]
pub fn avatar_url(id: &str, avatar: Option<&str>) -> String {
    match avatar {
        Some(avatar) if !avatar.is_empty() => format!("https://cdn.discordapp.com/avatars/{id}/{avatar}.png?size=128"),
        _ => {
            let n = id.parse::<u64>().map_or(0, |v| (v >> 22) % 6);
            format!("https://cdn.discordapp.com/embed/avatars/{n}.png")
        }
    }
}

/// `esc`: escape markdown so meme titles like `*args` or `__init__` render literally.
#[must_use]
pub fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '\\' | '*' | '_' | '~' | '`' | '|' | '>' | '[' | ']' | '(' | ')' | '#' | '-') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}
