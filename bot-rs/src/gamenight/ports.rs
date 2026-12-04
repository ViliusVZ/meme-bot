//! What game night uses from other packages, as the smallest interfaces it needs (PLAN: "code
//! against the smallest interface"). Each trait names its Node service and owner. WP3's and WP4's
//! services are behind them in [`super::wired`]; WP6's and WP8's are still [`Silent`].

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;

use super::{Fault, Result};

/// A game on the list (`Game`, games.ts).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Game {
    pub name: String,
    pub emoji: Option<String>,
    pub plays: i32,
}

/// WP4 `Games` (games.ts).
#[async_trait]
pub trait Games: Send + Sync {
    /// Most played first (`list(limit = 25)`).
    async fn list(&self, limit: i64) -> Result<Vec<Game>>;
    /// Adds a game if it's new; its stored name, or `None` for a blank one.
    async fn add(&self, raw: &str, user: &str) -> Result<Option<String>>;
    /// Every game's emoji by lower-case name (`label`'s one read).
    async fn emojis(&self) -> Result<Vec<(String, Option<String>)>>;
    /// The game's emoji, or 🎮 (`emojiFor`).
    async fn emoji_for(&self, game: &str) -> Result<String>;
}

/// `label`: "👻 Phasmophobia", using each game's emoji.
pub struct Labeler(pub Vec<(String, Option<String>)>);

impl Labeler {
    #[must_use]
    pub fn label(&self, game: &str) -> String {
        let lower = game.to_lowercase();
        let emoji = self.0.iter().find(|(n, _)| n.to_lowercase() == lower).and_then(|(_, e)| e.clone());
        format!("{} {game}", emoji.unwrap_or_else(|| "🎮".into()))
    }
}

/// A `night_attendance` row.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Attendance {
    pub day: String,
    pub user_id: String,
    pub state: String,
    pub eta: Option<i64>,
    pub message_id: Option<String>,
    pub arrived_at: Option<i64>,
    pub roast: Option<String>,
}

/// Changes to an attendance row (`Changes`); `Some(None)` sets NULL.
#[derive(Clone, Debug, Default)]
pub struct Changes {
    pub state: Option<String>,
    pub eta: Option<Option<i64>>,
    pub message_id: Option<Option<String>>,
    pub arrived_at: Option<Option<i64>>,
}

/// WP4 `Attendances` (attendance.ts).
#[async_trait]
pub trait Attendances: Send + Sync {
    async fn get(&self, day: &str, user: &str) -> Result<Option<Attendance>>;
    async fn put(&self, day: &str, user: &str, set: Changes) -> Result<Attendance>;
    /// ⏰ said ahead of the start (`None` takes it back).
    async fn expect(&self, day: &str, user: &str, eta: Option<i64>) -> Result<()>;
    /// Who said they'd be late, and when they'll be here, in the database's order.
    async fn etas(&self, day: &str) -> Result<Vec<(String, i64)>>;
    /// ⏰ on the card after the start: an ETA on their slip; what to tell them.
    async fn declare(&self, day: &str, user: &str, mins: i64) -> Result<String>;
    async fn mark_arrived(&self, day: &str, users: &[String]) -> Result<()>;
    /// The night was called off: every slip still asking says so.
    async fn retire_slips(&self, day: &str) -> Result<()>;
}

/// A `rooms` row, the fields game night reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Room {
    pub channel_id: String,
    pub game: String,
    pub day: Option<String>,
}

/// A room opened (`Opened`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Opened {
    pub channel_id: String,
    pub moved: Vec<String>,
    pub reused: bool,
}

/// Why a room couldn't be opened: Discord or the database, or another opener still making it
/// (`RoomStillCreating`).
#[derive(Debug)]
pub enum RoomError {
    StillCreating(String),
    Fault(Fault),
}

impl From<Fault> for RoomError {
    fn from(f: Fault) -> Self {
        Self::Fault(f)
    }
}

impl From<laravel::Error> for RoomError {
    fn from(e: laravel::Error) -> Self {
        Self::Fault(e.into())
    }
}

impl From<crate::discord::DiscordError> for RoomError {
    fn from(e: crate::discord::DiscordError) -> Self {
        Self::Fault(e.into())
    }
}

impl From<RoomError> for Fault {
    fn from(e: RoomError) -> Self {
        match e {
            RoomError::Fault(f) => f,
            RoomError::StillCreating(game) => Fault::Other(crate::alerts::Problem::text(format!("RoomStillCreating: {game}"))),
        }
    }
}

/// WP4 `Voice` (voice.ts): game rooms.
#[async_trait]
pub trait Rooms: Send + Sync {
    /// Where someone is in voice: Presence first, then Discord (`voiceChannel`).
    async fn voice_channel(&self, user: &str) -> Result<Option<String>>;
    /// Rooms not archived (`openRooms`).
    async fn open_rooms(&self) -> Result<Vec<Room>>;
    /// Open (or reuse) the game's room; `move_` brings the Lobby in.
    async fn open_room(&self, game: &str, emoji: Option<&str>, day: Option<&str>, move_: bool) -> std::result::Result<Opened, RoomError>;
    /// Move the Lobby into the room: who moved, who was already there.
    async fn bring_in(&self, channel_id: &str) -> Result<(Vec<String>, Vec<String>)>;
}

/// The copy a tap just answered (`Mine`): the sync keeps its notice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mine {
    pub message_id: String,
    pub notice: Option<String>,
}

/// Someone's private copy of the card, as of now (`Render`).
pub type RenderCopy = Arc<dyn Fn(String, Option<String>) -> Pin<Box<dyn Future<Output = Result<Value>> + Send>> + Send + Sync>;

/// WP3 `Panels` (panels.ts): private copies.
#[async_trait]
pub trait Panels: Send + Sync {
    async fn sync(&self, card: &str, render: RenderCopy, mine: Option<Mine>) -> Result<()>;
}

/// WP3 `Roasts` (roasts.ts): the shared no-repeat bags.
#[async_trait]
pub trait Roasts: Send + Sync {
    /// The next line for these culprits.
    async fn next(&self, users: &[String]) -> Result<String>;
    /// The next line of `family` that fits (`draw`).
    async fn draw(&self, family: &str, all: &[String], fits: &[String]) -> Result<String>;
}

/// WP3 `Snoozes` (snooze.ts).
#[async_trait]
pub trait Snoozes: Send + Sync {
    async fn is_snoozed(&self, day: &str) -> Result<bool>;
}

/// WP6 `Spontaneous` (spontaneous.ts): what a night's changes tell spontaneous play.
#[async_trait]
pub trait Spontaneous: Send + Sync {
    /// An early-bird card for this night in the Lobby follows it (`nightChanged`).
    async fn night_changed(&self, _day: &str) -> Result<()> {
        Ok(())
    }
    /// Already playing it unplanned today: that session is this night now (`absorb`).
    async fn absorb(&self, _day: &str, _game: &str) -> Result<()> {
        Ok(())
    }
    /// 🛋️ Just hanging out: the room goes back, the people with it (`goBack`).
    async fn go_back(&self, _channel: &str, _users: &[String]) -> Result<()> {
        Ok(())
    }
    /// A note in the room's chat for the people moved (`note`).
    async fn note(&self, _channel: &str, _text: &str, _users: &[String]) -> Result<()> {
        Ok(())
    }
    /// 🛋️ "Just hanging out" on the Lobby's current gathering (`leftAlone`).
    async fn left_alone(&self) -> Result<bool> {
        Ok(false)
    }
    /// The one game `users` are shown playing, and who (`detect`).
    async fn detect(&self, _users: &[String]) -> Result<Option<(String, Vec<String>)>> {
        Ok(None)
    }
    /// Tonight's card's game, picked or leading (`cardGame`).
    async fn card_game(&self, _day: &str) -> Result<Option<String>> {
        Ok(None)
    }
    /// Up to `n` games, most recently played first (`recentGames`).
    async fn recent_games(&self, _n: usize) -> Result<Vec<String>> {
        Ok(Vec::new())
    }
}

/// WP8 `BotVoice` (botvoice.ts): the bot says it in voice (queued, never waited on).
#[async_trait]
pub trait BotVoice: Send + Sync {
    async fn night_started(&self, _day: &str, _room: &str, _game: &str) -> Result<()> {
        Ok(())
    }
    async fn latecomer(&self, _room: &str, _user: &str, _mins: i64) -> Result<()> {
        Ok(())
    }
}

/// Nothing yet: WP6 and WP8 fill these in.
pub struct Silent;

impl Spontaneous for Silent {}
impl BotVoice for Silent {}

/// Everything game night uses from other packages.
#[derive(Clone)]
pub struct Ports {
    pub games: Arc<dyn Games>,
    pub attendances: Arc<dyn Attendances>,
    pub rooms: Arc<dyn Rooms>,
    pub panels: Arc<dyn Panels>,
    pub roasts: Arc<dyn Roasts>,
    pub snoozes: Arc<dyn Snoozes>,
    pub spontaneous: Arc<dyn Spontaneous>,
    pub bot_voice: Arc<dyn BotVoice>,
    pub hooks: Arc<dyn super::seams::NightHooks>,
}
