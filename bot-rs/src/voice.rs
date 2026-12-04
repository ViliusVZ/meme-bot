//! Port of `voice.ts`: dynamic game rooms. Hang out in the 🛋️ Lobby; when a game starts (a
//! locked-in game night, or 🔊 Game room on the panel) the bot opens a voice room for that game
//! and moves everyone in the Lobby into it. Once a room has sat empty for a while it moves to
//! 🗄️ Recent games, and after a few days it's deleted. Someone rejoining an archived room brings
//! it back.
//!
//! Who's where comes live from the gateway ([`Presence`]): the moment the last person leaves a
//! room, its 15-minute wrap-up clock starts (live.rs sets a timer for it). Without the gateway
//! (starting up, or a copy that isn't the leader) lookups fall back to REST, per player.

use std::collections::BTreeSet;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use laravel::db;
use serde_json::{Map, Value, json};

use crate::alerts::{Alerts, Problem};
use crate::channels::Channel;
use crate::clock::{Clock, iso};
use crate::config::{AppConfig, Overrides, players};
use crate::discord::{ChannelMove, DiscordApi, DiscordError, EPHEMERAL, IS_COMPONENTS_V2};
use crate::games::Games;
use crate::live::{RoomCheck, Where};
use crate::presence::Presence;

/// Empty this long after the last person leaves → archive + end the event.
pub const EMPTY_GRACE: i64 = 15 * 60;
/// Still playing this close to the event's end → push the end back.
pub const EVENT_MARGIN: i64 = 10 * 60;
pub const EVENT_EXTEND: i64 = 30 * 60;
/// Opened but nobody came → archive after this.
pub const NEVER_JOINED_GRACE: i64 = 60 * 60;
/// Archived rooms are deleted after this.
pub const ARCHIVE_TTL: i64 = 3 * 86400;
pub const ARCHIVE_NAME: &str = "🗄️ Recent games";

/// While a room's channel is being created, its row holds a placeholder id ("pending:<game>").
pub const PENDING: &str = "pending:";
/// A placeholder older than this is a crashed creation: drop it.
pub const PENDING_TTL: i64 = 5 * 60;
/// Creating a channel and slotting it under the Lobby can take a few seconds under rate limits.
pub const CLAIM_POLL: Duration = Duration::from_millis(700);
pub const CLAIM_POLLS: usize = 20;

/// What WP4's services fail with: the database, Discord, or a room another tap is still making.
#[derive(Debug)]
pub enum Error {
    Db(laravel::Error),
    Discord(DiscordError),
    /// `RoomStillCreating`: another tap is creating this game's room, and it didn't show up while
    /// we waited.
    StillCreating { game: String },
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Db(e) => write!(f, "{e}"),
            Self::Discord(e) => write!(f, "{e}"),
            Self::StillCreating { game } => write!(f, "room for {game} is still being created"),
        }
    }
}

impl std::error::Error for Error {}

impl Error {
    #[must_use]
    pub fn discord(&self) -> Option<&DiscordError> {
        match self {
            Self::Discord(e) => Some(e),
            _ => None,
        }
    }

    #[must_use]
    pub fn is_not_found(&self) -> bool {
        self.discord().is_some_and(DiscordError::is_not_found)
    }

    /// `String(e)` as the Node logs print it.
    #[must_use]
    pub fn js(&self) -> String {
        match self {
            Self::Discord(e) => e.to_js_string(),
            Self::StillCreating { .. } => format!("RoomStillCreating: {self}"),
            Self::Db(e) => format!("DbError: {e}"),
        }
    }
}

impl From<laravel::Error> for Error {
    fn from(e: laravel::Error) -> Self {
        Self::Db(e)
    }
}

impl From<DiscordError> for Error {
    fn from(e: DiscordError) -> Self {
        Self::Discord(e)
    }
}

impl From<&Error> for Problem {
    fn from(e: &Error) -> Self {
        Problem::error(e)
    }
}

impl From<Error> for Problem {
    fn from(e: Error) -> Self {
        Problem::error(&e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// Run `work` to the end even if the caller stops waiting (Effect's `uninterruptible`): it runs in
/// a task of its own, with the caller's overrides.
pub async fn uninterruptible<T: Send + 'static>(work: impl Future<Output = T> + Send + 'static) -> T {
    let overrides = Overrides::current();
    match laravel::task::spawn(overrides.scope(work)).await {
        Ok(v) => v,
        Err(e) => std::panic::resume_unwind(e.into_panic()),
    }
}

/// `Effect.forEach(…, { concurrency: "unbounded" })`: all started at once, in order, results in
/// order.
pub async fn all<T: Send + 'static, F: Future<Output = T> + Send + 'static>(work: Vec<F>) -> Vec<T> {
    let overrides = Overrides::current();
    let tasks: Vec<_> = work.into_iter().map(|f| laravel::task::spawn(overrides.clone().scope(f))).collect();
    let mut out = Vec::with_capacity(tasks.len());
    for t in tasks {
        match t.await {
            Ok(v) => out.push(v),
            Err(e) => std::panic::resume_unwind(e.into_panic()),
        }
    }
    out
}

/// A row of `rooms` (`Room`).
#[derive(Clone, Debug, PartialEq, db::FromRow)]
pub struct Room {
    pub channel_id: String,
    pub game: String,
    pub day: Option<String>,
    pub created_by: Option<String>,
    pub created_at: i64,
    pub last_seen: Option<i64>,
    pub archived_at: Option<i64>,
    #[db(json)]
    pub pulled: Value,
}

/// What opening a room did (`Opened`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Opened {
    pub channel_id: String,
    pub moved: Vec<String>,
    pub reused: bool,
}

/// `openRoom`'s options.
#[derive(Clone, Debug)]
pub struct OpenOptions {
    pub day: Option<String>,
    pub by: Option<String>,
    pub moved: bool,
}

impl Default for OpenOptions {
    fn default() -> Self {
        Self { day: None, by: None, moved: true }
    }
}

/// When an open room's wrap-up is due if it stays empty (unix seconds).
#[must_use]
pub fn wrap_up_at(r: &Room) -> i64 {
    match r.last_seen {
        Some(seen) if seen != 0 => seen + EMPTY_GRACE,
        _ => r.created_at + NEVER_JOINED_GRACE,
    }
}

/// The result line after opening a room.
#[must_use]
pub fn room_line(lobby_channel_id: &str, r: &Opened) -> String {
    let moved = if r.moved.is_empty() {
        format!(" Nobody was in <#{lobby_channel_id}> to move; hop in yourself.")
    } else {
        format!(" Moved {} from the Lobby.", r.moved.iter().map(|u| format!("<@{u}>")).collect::<Vec<_>>().join(" "))
    };
    format!("{} <#{}>.{moved}", if r.reused { "🔊 That room is already open:" } else { "🔊 Room's up:" }, r.channel_id)
}

#[must_use]
pub fn other_room_modal() -> Value {
    json!({
        "custom_id": "room:other",
        "title": "Open a game room",
        "components": [{ "type": 1, "components": [{ "type": 4, "custom_id": "value", "style": 1, "label": "Game or room name", "placeholder": "Lethal Company", "max_length": 60, "required": true }] }],
    })
}

/// Ignore an error, as `Effect.ignore` does.
fn ignore<T, E>(_: std::result::Result<T, E>) {}

/// The `Voice` service (game rooms).
#[derive(Clone)]
pub struct Voice {
    config: AppConfig,
    discord: Arc<dyn DiscordApi>,
    presence: Arc<Presence>,
    games: Arc<Games>,
    alerts: Arc<Alerts>,
    clock: Clock,
}

/// Whether a channel id is a real one (not a creation placeholder).
fn real(id: &str) -> bool {
    !id.starts_with(PENDING)
}

/// Each player's place in [`Voice::gather`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Went {
    Moved,
    Already,
    Not,
}

impl Voice {
    #[must_use]
    pub fn new(config: AppConfig, discord: Arc<dyn DiscordApi>, presence: Arc<Presence>, games: Arc<Games>, alerts: Arc<Alerts>, clock: Clock) -> Self {
        Self { config, discord, presence, games, alerts, clock }
    }

    /// The voice channel a user is in, or `None`. 404 ("Unknown Voice State") means not in voice.
    ///
    /// # Errors
    ///
    /// Discord failed (anything but a 404).
    pub async fn voice_channel(&self, user: &str) -> std::result::Result<Option<String>, DiscordError> {
        if let Some(live) = self.presence.channel_of(user) {
            return Ok(live);
        }
        match self.discord.voice_state(user).await {
            Ok(s) => Ok(s.channel_id),
            Err(e) if e.is_not_found() => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// The game's most recent room, open or archived (an archived one gets brought back).
    async fn latest_room(game: &str) -> Result<Option<Room>> {
        let r = db::query!(
            "SELECT channel_id, game::text AS game, day, created_by, created_at, last_seen, archived_at, pulled FROM rooms
             WHERE game = {game}::citext AND channel_id NOT LIKE 'pending:%'
             ORDER BY archived_at IS NOT NULL ASC, created_at DESC LIMIT 1"
        )
        .select_one_as::<Room>()
        .await?;
        Ok(r)
    }

    /// Rooms that are open (not archived, not mid-creation).
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn open_rooms(&self) -> laravel::Result<Vec<Room>> {
        db::query!(
            "SELECT channel_id, game::text AS game, day, created_by, created_at, last_seen, archived_at, pulled FROM rooms
             WHERE archived_at IS NULL AND channel_id NOT LIKE 'pending:%'"
        )
        .select_as::<Room>()
        .await
    }

    /// New rooms go right under the Lobby, newest first.
    async fn place_after_lobby(&self, channel_id: &str) -> Result<()> {
        let all = self.discord.list_channels().await?;
        let mut voice: Vec<Channel> = all.into_iter().filter(|c| c.parent_id.as_deref() == Some(self.config.voice_category_id.as_str()) && c.kind == 2.0).collect();
        voice.sort_by(|a, b| a.position.partial_cmp(&b.position).unwrap_or(std::cmp::Ordering::Equal));
        let lobby = self.config.lobby_channel_id.clone();
        let mut order = vec![lobby.clone(), channel_id.to_owned()];
        order.extend(voice.into_iter().filter(|c| c.id != lobby && c.id != channel_id).map(|c| c.id));
        #[allow(clippy::cast_precision_loss)]
        let moves: Vec<ChannelMove> = order.into_iter().enumerate().map(|(position, id)| ChannelMove { id, position: position as f64, parent_id: None, lock_permissions: None }).collect();
        self.discord.reorder_channels(&moves).await?;
        Ok(())
    }

    async fn archive_category(&self, create: bool) -> Result<Option<String>> {
        let all = self.discord.list_channels().await?;
        let found = all.into_iter().find(|c| c.kind == 4.0 && c.name.as_deref() == Some(ARCHIVE_NAME));
        if found.is_some() || !create {
            return Ok(found.map(|c| c.id));
        }
        Ok(Some(self.discord.create_channel(json!({ "name": ARCHIVE_NAME, "type": 4, "position": 99 })).await?.id))
    }

    /// Drop the 🗄️ Recent games category once nothing is left in it.
    async fn tidy_archive(&self, all: &[Channel]) {
        let cat = all.iter().find(|c| c.kind == 4.0 && c.name.as_deref() == Some(ARCHIVE_NAME));
        if let Some(cat) = cat
            && !all.iter().any(|c| c.parent_id.as_deref() == Some(cat.id.as_str()))
        {
            ignore(self.discord.delete_channel(&cat.id).await);
        }
    }

    /// An ended event can't come back: forget its end, so a revived room doesn't try to push it back.
    async fn event_over(day: &str) -> laravel::Result<()> {
        db::query!("UPDATE game_nights SET event_end = NULL WHERE day = {day}").update().await?;
        Ok(())
    }

    async fn night_event(day: &str, reminded: bool) -> laravel::Result<Option<(Option<String>, Option<i64>)>> {
        #[derive(db::FromRow)]
        struct Ev {
            event_id: Option<String>,
            event_end: Option<i64>,
        }
        let row = if reminded {
            db::query!("SELECT event_id, event_end FROM game_nights WHERE day = {day} AND stage = 'set' AND reminded = true").select_one_as::<Ev>().await?
        } else {
            db::query!("SELECT event_id, event_end FROM game_nights WHERE day = {day} AND stage = 'set'").select_one_as::<Ev>().await?
        };
        Ok(row.map(|r| (r.event_id, r.event_end)))
    }

    /// Empty past its grace? Then move the room to 🗄️ Recent games and end its night's event.
    async fn archive_if_idle(&self, r: &Room, t: i64) -> Result<bool> {
        let seen = r.last_seen.filter(|s| *s != 0);
        let idle_since = r.last_seen.unwrap_or(r.created_at);
        let grace = if seen.is_some() { EMPTY_GRACE } else { NEVER_JOINED_GRACE };
        if t - idle_since < grace {
            return Ok(false);
        }
        let cat = self.archive_category(true).await?;
        self.discord.edit_channel(&r.channel_id, json!({ "parent_id": cat })).await?;
        let id = &r.channel_id;
        db::query!("UPDATE rooms SET archived_at = {t} WHERE channel_id = {id} AND archived_at IS NULL").update().await?;
        // the session's over: end its Discord event if it went live
        if let Some(day) = &r.day
            && let Some((Some(event_id), Some(end))) = Self::night_event(day, false).await?
            && end != 0
            && !event_id.is_empty()
        {
            ignore(self.discord.edit_event(&event_id, json!({ "status": 3 })).await);
            Self::event_over(day).await?;
        }
        Ok(true)
    }

    /// Still playing near the event's planned end: push it back, so Discord doesn't end it under us.
    async fn keep_event_alive(&self, r: &Room, t: i64) -> Result<()> {
        let Some(day) = &r.day else { return Ok(()) };
        let Some((Some(event_id), Some(event_end))) = Self::night_event(day, true).await? else { return Ok(()) };
        if event_id.is_empty() || event_end == 0 || event_end - t > EVENT_MARGIN {
            return Ok(());
        }
        let end = t + EVENT_EXTEND;
        let done: Result<()> = async {
            self.discord.edit_event(&event_id, json!({ "scheduled_end_time": iso(end * 1000) })).await?;
            db::query!("UPDATE game_nights SET event_end = {end} WHERE day = {day}").update().await?;
            Ok(())
        }
        .await;
        if let Err(e) = done {
            if e.discord().is_some_and(DiscordError::is_finished) {
                Self::event_over(day).await?;
            } else {
                self.alerts.failed("extending the Discord event", &Problem::from(&e), &[]);
            }
        }
        Ok(())
    }

    async fn gather(&self, channel_id: &str) -> laravel::Result<(Vec<String>, Vec<String>)> {
        let ps = players(&self.config);
        let work: Vec<_> = ps
            .iter()
            .map(|p| {
                let (me, p, channel_id) = (self.clone(), p.clone(), channel_id.to_owned());
                async move {
                    let at = match me.voice_channel(&p).await {
                        Ok(at) => at,
                        Err(e) => {
                            tracing::info!("voice lookup failed {p} {}", e.to_js_string());
                            None
                        }
                    };
                    if at.as_deref() == Some(channel_id.as_str()) {
                        return Went::Already;
                    }
                    if at.as_deref() != Some(me.config.lobby_channel_id.as_str()) {
                        return Went::Not;
                    }
                    match me.discord.move_member(&p, Some(&channel_id)).await {
                        Ok(()) => Went::Moved,
                        Err(e) => {
                            me.alerts.failed("moving someone into the game room", &Problem::from(&e), std::slice::from_ref(&p));
                            Went::Not
                        }
                    }
                }
            })
            .collect();
        let went = all(work).await;
        // stable order for the ping
        let pick = |w: Went| ps.iter().zip(&went).filter(|(_, x)| **x == w).map(|(p, _)| p.clone()).collect::<Vec<_>>();
        let moved = pick(Went::Moved);
        if !moved.is_empty() {
            let t = self.clock.now_sec();
            db::query!("UPDATE rooms SET last_seen = {t} WHERE channel_id = {channel_id}").update().await?;
        }
        Ok((moved, pick(Went::Already)))
    }

    /// Moves every player currently in the Lobby into a room, all at once. Returns who was moved.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn move_from_lobby(&self, channel_id: &str) -> laravel::Result<Vec<String>> {
        Ok(self.gather(channel_id).await?.0)
    }

    /// The same move, also saying who was already in that room: `(moved, already)`.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn bring_in(&self, channel_id: &str) -> laravel::Result<(Vec<String>, Vec<String>)> {
        self.gather(channel_id).await
    }

    /// Each player's voice channel right now (`None`: couldn't tell, so don't act on it).
    pub async fn where_is(&self) -> Option<Where> {
        let ps = players(&self.config);
        let work: Vec<_> = ps
            .iter()
            .map(|p| {
                let (me, p) = (self.clone(), p.clone());
                async move { me.voice_channel(&p).await }
            })
            .collect();
        let mut out = Vec::with_capacity(ps.len());
        for (p, at) in ps.iter().zip(all(work).await) {
            match at {
                Ok(at) => out.push((p.clone(), at)),
                Err(e) => {
                    tracing::info!("voice lookup failed {}", e.to_js_string());
                    return None;
                }
            }
        }
        Some(out)
    }

    /// The voice channels with a player in them right now (`None`: couldn't tell).
    async fn occupancy(&self) -> Option<BTreeSet<String>> {
        let w = self.where_is().await?;
        Some(w.into_iter().filter_map(|(_, c)| c.filter(|c| !c.is_empty())).collect())
    }

    /// Opens (or reuses) the room for a game and moves everyone sitting in the Lobby into it.
    /// Creation is claimed with a placeholder row first, and whoever loses the claim waits for the
    /// winner's room instead of making its own.
    ///
    /// # Errors
    ///
    /// The database, Discord, or [`Error::StillCreating`].
    pub async fn open_room(&self, game: &str, emoji: Option<&str>, opts: OpenOptions) -> Result<Opened> {
        let mut room = Self::latest_room(game).await?;
        let mut reused = room.is_some();
        if let Some(r) = room.clone() {
            // make sure it still exists (someone may have deleted it by hand); only a real 404 means gone
            let exists = match self.discord.get_channel(&r.channel_id).await {
                Ok(_) => true,
                Err(e) if e.is_not_found() => false,
                Err(e) => return Err(e.into()),
            };
            let id = r.channel_id.clone();
            if !exists {
                db::query!("DELETE FROM rooms WHERE channel_id = {id}").delete().await?;
                room = None;
                reused = false;
            } else if r.archived_at.is_some() {
                // played this recently: bring the archived room back instead of making a twin
                self.discord.edit_channel(&id, json!({ "parent_id": self.config.voice_category_id })).await?;
                self.place_after_lobby(&id).await?;
                let t = self.clock.now_sec();
                match &opts.day {
                    Some(day) => {
                        db::query!("UPDATE rooms SET archived_at = NULL, last_seen = NULL, created_at = {t}, pulled = '[]'::jsonb, day = {day} WHERE channel_id = {id}")
                            .update()
                            .await?;
                    }
                    None => {
                        db::query!("UPDATE rooms SET archived_at = NULL, last_seen = NULL, created_at = {t}, pulled = '[]'::jsonb WHERE channel_id = {id}").update().await?;
                    }
                }
                room = Some(Room { archived_at: None, ..r });
            }
        }
        let room = match room {
            Some(r) => r,
            None => {
                let placeholder = format!("{PENDING}{}", game.to_lowercase());
                // claim → channel → real id is one piece that's never cut short: the claim is given
                // back only when Discord or the database said no
                let made = {
                    let (me, game, emoji, placeholder, day, by) =
                        (self.clone(), game.to_owned(), emoji.map(str::to_owned), placeholder.clone(), opts.day.clone(), opts.by.clone());
                    uninterruptible(async move { me.claim_and_create(&game, emoji.as_deref(), &placeholder, day.as_deref(), by.as_deref()).await }).await?
                };
                match made {
                    Made::Taken => {
                        // someone else is creating this game's room right now: use theirs
                        let mut found = None;
                        for _ in 0..CLAIM_POLLS {
                            self.clock.sleep(CLAIM_POLL).await;
                            found = Self::latest_room(game).await?;
                            if found.is_some() {
                                break;
                            }
                        }
                        let Some(r) = found else { return Err(Error::StillCreating { game: game.to_owned() }) };
                        reused = true;
                        r
                    }
                    Made::Raced(r) => {
                        reused = true;
                        r
                    }
                    Made::Created(channel_id) => {
                        self.place_after_lobby(&channel_id).await?;
                        db::query!(
                            "SELECT channel_id, game::text AS game, day, created_by, created_at, last_seen, archived_at, pulled FROM rooms WHERE channel_id = {channel_id}"
                        )
                        .select_one_as::<Room>()
                        .await?
                        .ok_or_else(|| Error::Db(laravel::abort_with(500, "the new room's row is gone")))?
                    }
                }
            }
        };
        // a room reused for a game night belongs to that night now (late handling looks it up by
        // day), and its idle clock restarts so it isn't archived out from under the night
        if reused && let Some(day) = &opts.day {
            let (t, id) = (self.clock.now_sec(), room.channel_id.clone());
            db::query!("UPDATE rooms SET day = {day}, last_seen = {t} WHERE channel_id = {id}").update().await?;
        }
        // a game night opens its room a few seconds early and moves people on the dot itself
        let moved = if opts.moved { self.move_from_lobby(&room.channel_id).await? } else { Vec::new() };
        Ok(Opened { channel_id: room.channel_id, moved, reused })
    }

    async fn claim_and_create(&self, game: &str, emoji: Option<&str>, placeholder: &str, day: Option<&str>, by: Option<&str>) -> Result<Made> {
        let t = self.clock.now_sec();
        let claim = db::query!(
            "INSERT INTO rooms (channel_id, game, day, created_by, created_at) VALUES ({placeholder}, {game}, {day}, {by}, {t}) ON CONFLICT DO NOTHING RETURNING channel_id"
        )
        .insert_returning()
        .await?;
        if claim.is_none() {
            return Ok(Made::Taken);
        }
        if let Some(raced) = Self::latest_room(game).await? {
            // another click finished creating this game's room between our first look and our claim
            db::query!("DELETE FROM rooms WHERE channel_id = {placeholder}").delete().await?;
            return Ok(Made::Raced(raced));
        }
        let created: Result<String> = async {
            let name = crate::games::js_slice(&format!("{} {game}", emoji.unwrap_or("🎮")), 100);
            let ch = self
                .discord
                .create_channel(json!({ "name": name, "type": 2, "parent_id": self.config.voice_category_id, "bitrate": 96000 }))
                .await?;
            let id = ch.id;
            db::query!("UPDATE rooms SET channel_id = {id} WHERE channel_id = {placeholder}").update().await?;
            Ok(id)
        }
        .await;
        match created {
            Ok(id) => Ok(Made::Created(id)),
            Err(e) => {
                db::query!("DELETE FROM rooms WHERE channel_id = {placeholder}").delete().await?;
                Err(e)
            }
        }
    }

    /// Re-check open rooms against who's where: busy rooms are marked seen (and their event kept
    /// alive), empty ones past their grace are wrapped up. Returns what was archived and when the
    /// next empty room falls due.
    ///
    /// # Errors
    ///
    /// A database error reading the rooms.
    pub async fn check_rooms(&self, occupied: &BTreeSet<String>, at: Option<i64>) -> laravel::Result<RoomCheck> {
        let t = at.unwrap_or_else(|| self.clock.now_sec());
        let mut archived = Vec::new();
        for r in self.open_rooms().await? {
            let one: Result<()> = async {
                if occupied.contains(&r.channel_id) {
                    let id = &r.channel_id;
                    db::query!("UPDATE rooms SET last_seen = {t} WHERE channel_id = {id}").update().await?;
                    self.keep_event_alive(&r, t).await?;
                } else if self.archive_if_idle(&r, t).await? {
                    archived.push(r.game.clone());
                }
                Ok(())
            }
            .await;
            // the next check tries again
            if let Err(e) = one {
                tracing::info!("room check failed {} {}", r.channel_id, e.js());
            }
        }
        let due: Vec<i64> = self.open_rooms().await?.iter().filter(|r| !occupied.contains(&r.channel_id)).map(wrap_up_at).collect();
        Ok(RoomCheck { archived, next_due: due.into_iter().min() })
    }

    /// Someone just left a room: its idle clock starts now, not at the last check.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn left_room(&self, channel_id: &str, at: Option<i64>) -> laravel::Result<()> {
        let t = at.unwrap_or_else(|| self.clock.now_sec());
        db::query!("UPDATE rooms SET last_seen = {t} WHERE channel_id = {channel_id} AND archived_at IS NULL").update().await?;
        Ok(())
    }

    /// Every minute: busy rooms stay (or come back from the archive), rooms empty past their grace
    /// move to 🗄️ Recent games, and archived rooms past their TTL are deleted. The archive category
    /// disappears when it's empty. Returns what it did, by kind.
    ///
    /// # Errors
    ///
    /// The database or Discord, outside the per-room upkeep.
    pub async fn maintain_rooms(&self) -> Result<Map<String, Value>> {
        let mut known = db::query!("SELECT channel_id, game::text AS game, day, created_by, created_at, last_seen, archived_at, pulled FROM rooms")
            .select_as::<Room>()
            .await?;
        let all = self.discord.list_channels().await?;
        let mut done = Map::new();
        let note = |done: &mut Map<String, Value>, k: &str, v: &str| {
            if let Value::Array(list) = done.entry(k.to_owned()).or_insert_with(|| Value::Array(Vec::new())) {
                list.push(Value::String(v.to_owned()));
            }
        };

        // placeholders belong to a creation in progress; a stale one is a crashed creation
        let t0 = self.clock.now_sec();
        for r in known.iter().filter(|r| !real(&r.channel_id) && t0 - r.created_at > PENDING_TTL) {
            let id = &r.channel_id;
            db::query!("DELETE FROM rooms WHERE channel_id = {id}").delete().await?;
        }
        known.retain(|r| real(&r.channel_id));

        // rooms someone deleted by hand: forget them
        let live: BTreeSet<&str> = all.iter().map(|c| c.id.as_str()).collect();
        for r in known.iter().filter(|r| !live.contains(r.channel_id.as_str())) {
            let id = &r.channel_id;
            db::query!("DELETE FROM rooms WHERE channel_id = {id}").delete().await?;
            note(&mut done, "forgotten", &r.game);
        }
        known.retain(|r| live.contains(r.channel_id.as_str()));

        self.tidy_archive(&all).await;
        if known.is_empty() {
            return Ok(done);
        }
        let t = self.clock.now_sec();
        // never archive on a guess: if we can't see who's in voice, try again next minute
        let Some(occupied) = self.occupancy().await else {
            done.insert("skipped".into(), json!(["voice lookup failed"]));
            return Ok(done);
        };

        for r in &known {
            let one: Result<()> = async {
                let id = &r.channel_id;
                if occupied.contains(id) {
                    if r.archived_at.is_some() {
                        db::query!("UPDATE rooms SET last_seen = {t}, archived_at = NULL, pulled = '[]'::jsonb WHERE channel_id = {id}").update().await?;
                        self.discord.edit_channel(id, json!({ "parent_id": self.config.voice_category_id })).await?;
                        self.place_after_lobby(id).await?;
                        note(&mut done, "revived", &r.game);
                    } else {
                        db::query!("UPDATE rooms SET last_seen = {t}, archived_at = NULL WHERE channel_id = {id}").update().await?;
                        self.keep_event_alive(r, t).await?;
                    }
                    return Ok(());
                }
                match r.archived_at {
                    None => {
                        if self.archive_if_idle(r, t).await? {
                            note(&mut done, "archived", &r.game);
                        }
                    }
                    Some(archived) if t - archived >= ARCHIVE_TTL => {
                        match self.discord.delete_channel(id).await {
                            Ok(()) => {}
                            Err(e) if e.is_not_found() => {} // already gone is fine
                            Err(e) => return Err(e.into()),
                        }
                        db::query!("DELETE FROM rooms WHERE channel_id = {id}").delete().await?;
                        note(&mut done, "deleted", &r.game);
                    }
                    Some(_) => {}
                }
                Ok(())
            }
            .await;
            if let Err(e) = one {
                if !e.is_not_found() {
                    self.alerts.failed("game room upkeep", &Problem::from(&e), std::slice::from_ref(&r.channel_id));
                    continue;
                }
                // deleted by hand: forget it
                let id = &r.channel_id;
                db::query!("DELETE FROM rooms WHERE channel_id = {id}").delete().await?;
                note(&mut done, "forgotten", &r.game);
            }
        }
        // rooms may have just been deleted: tidy against a fresh channel list (best effort)
        match self.discord.list_channels().await {
            Ok(all) => self.tidy_archive(&all).await,
            Err(e) => self.alerts.failed("tidying 🗄️ Recent games", &Problem::from(&e), &[]),
        }
        Ok(done)
    }

    /// 🔊 Game room: pick a game, get a room, and everyone in the Lobby comes with you.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn room_picker(&self) -> laravel::Result<Value> {
        let list = self.games.list(25).await?;
        let active = self.open_rooms().await?;
        let lobby = &self.config.lobby_channel_id;
        let mut inner = vec![json!({ "type": 10, "content": format!("## 🔊 Open a game room\nPick the game. I'll open its voice room and move everyone in <#{lobby}> into it.") })];
        if !active.is_empty() {
            let open = active.iter().map(|r| format!("<#{}>", r.channel_id)).collect::<Vec<_>>().join(" · ");
            inner.push(json!({ "type": 10, "content": format!("-# Open now: {open}") }));
        }
        // a dropdown needs at least one option
        if !list.is_empty() {
            let options: Vec<Value> = list.iter().take(25).map(|g| json!({ "label": g.name, "value": g.name, "emoji": { "name": g.emoji.as_deref().unwrap_or("🎮") } })).collect();
            inner.push(json!({ "type": 1, "components": [{ "type": 3, "custom_id": "room:open", "placeholder": "🎮 Which game?", "options": options }] }));
        }
        inner.push(json!({ "type": 1, "components": [{ "type": 2, "style": 2, "emoji": { "name": "✏️" }, "label": "Something else", "custom_id": "room:other" }] }));
        inner.push(json!({ "type": 10, "content": "-# Rooms tidy themselves: 15 min after the last person leaves → 🗄️ Recent games, deleted after 3 days." }));
        Ok(json!({
            "flags": IS_COMPONENTS_V2 | EPHEMERAL,
            "components": [{ "type": 17, "accent_color": 0x5865f2, "components": inner }],
        }))
    }
}

/// What the claimed creation came to.
enum Made {
    /// Another tap holds the claim.
    Taken,
    /// Another tap finished the room between our look and our claim.
    Raced(Room),
    Created(String),
}

/// WP4's services, built from the container (`app.rs`).
pub fn services(app: &mut laravel::container::Registrar) {
    use crate::activity::Activity;
    use crate::attendance::Attendances;
    use crate::cleanup::Cleanup;
    use crate::localtime::LocalTime;
    use crate::nights::Nights;

    app.singleton(async |app| Ok(Games::new((*app.resolve::<Clock>().await?).clone())));
    app.singleton(async |app| Ok(Nights::new((*app.resolve::<LocalTime>().await?).clone(), (*app.resolve::<Clock>().await?).clone())));
    app.singleton(async |app| {
        Ok(Voice::new(
            (*app.resolve::<AppConfig>().await?).clone(),
            app.resolve::<dyn DiscordApi>().await?,
            app.resolve::<Presence>().await?,
            app.resolve::<Games>().await?,
            app.resolve::<Alerts>().await?,
            (*app.resolve::<Clock>().await?).clone(),
        ))
    });
    app.singleton(async |app| {
        Ok(Attendances::new(
            (*app.resolve::<AppConfig>().await?).clone(),
            app.resolve::<dyn DiscordApi>().await?,
            app.resolve::<Voice>().await?,
            (*app.resolve::<Clock>().await?).clone(),
        ))
    });
    app.singleton(async |app| {
        Ok(Activity::new(
            (*app.resolve::<AppConfig>().await?).clone(),
            app.resolve::<dyn DiscordApi>().await?,
            app.resolve::<Games>().await?,
            (*app.resolve::<Clock>().await?).clone(),
        ))
    });
    app.singleton(async |app| {
        Ok(Cleanup::new(
            (*app.resolve::<AppConfig>().await?).clone(),
            app.resolve::<dyn DiscordApi>().await?,
            app.resolve::<Nights>().await?,
            (*app.resolve::<LocalTime>().await?).clone(),
            (*app.resolve::<Clock>().await?).clone(),
        ))
    });
}

/// WP4's minute jobs: `rooms`, `recaps`, `cleanup` (the runner keeps jobs.ts's order).
///
/// # Errors
///
/// A service couldn't be built.
pub async fn register_jobs(jobs: &crate::jobs::Jobs, app: &laravel::container::Container) -> laravel::Result<()> {
    let voice = app.resolve::<Voice>().await?;
    let activity = app.resolve::<crate::activity::Activity>().await?;
    let cleanup = app.resolve::<crate::cleanup::Cleanup>().await?;
    jobs.register("rooms", move || {
        let voice = voice.clone();
        async move { voice.maintain_rooms().await.map(Value::Object).map_err(Problem::from) }
    });
    jobs.register("recaps", move || {
        let activity = activity.clone();
        async move { activity.recaps().await.map(Value::Object).map_err(Problem::from) }
    });
    jobs.register("cleanup", move || {
        let cleanup = cleanup.clone();
        async move { cleanup.nightly().await.map(Value::Object).map_err(Problem::from) }
    });
    Ok(())
}

/// WP4's actions of `/admin/gamenight` (app.ts): `stats` (with stand-in players), `watch`,
/// `room` and `rooms`, answering what Node answered.
pub fn admin_actions(actions: &crate::routes::admin::AdminActions) {
    use crate::activity::Activity;
    use crate::routes::admin::{answer, number, quiet, stand_ins, truthy};

    async fn get<T: Send + Sync + 'static + ?Sized>() -> laravel::Result<Arc<T>> {
        Ok(laravel::resolve::<T>().await?.into())
    }
    /// `Number(x)` as a unix time or offset (NaN: Postgres refuses it, as it refused Node's).
    fn whole(n: f64) -> std::result::Result<i64, Problem> {
        if n.is_finite() {
            #[allow(clippy::cast_possible_truncation)]
            Ok(n.trunc() as i64)
        } else {
            Err(Problem::text(format!("DbError: invalid input syntax for type bigint: \"{}\"", if n.is_nan() { "NaN" } else { "Infinity" })))
        }
    }
    fn opened(o: &Opened) -> Value {
        json!({ "channelId": o.channel_id, "moved": o.moved, "reused": o.reused })
    }
    fn checked(r: &crate::live::RoomCheck) -> Value {
        json!({ "archived": r.archived, "nextDue": r.next_due })
    }

    actions
        .on("stats", async |input| {
            let activity = get::<Activity>().await?;
            stand_ins(input.players.as_deref(), async {
                if let Some(track) = &input.track {
                    activity.track(track, Some(whole(number(input.t.as_ref()))?)).await?;
                    return Ok(answer(Some(json!({ "tracked": true }))));
                }
                if truthy(input.recaps.as_ref()) {
                    return Ok(answer(Some(Value::Object(activity.recaps().await?))));
                }
                let offset = input.offset.as_ref().map_or(Ok(0), |o| whole(o.number()))?;
                Ok(answer(Some(activity.stats_panel(input.kind.as_deref().unwrap_or("week"), offset, None).await?)))
            })
            .await
        })
        .on("watch", async |_| {
            let voice = get::<Voice>().await?;
            quiet(async {
                // re-check open rooms against who's in voice right now
                let Some(place) = voice.where_is().await else {
                    return Ok(answer(Some(json!({ "error": "voice lookup failed" }))));
                };
                let occupied: BTreeSet<String> = place.into_iter().filter_map(|(_, c)| c.filter(|c| !c.is_empty())).collect();
                Ok(answer(Some(checked(&voice.check_rooms(&occupied, None).await?))))
            })
            .await
        })
        .on("room", async |input| {
            let voice = get::<Voice>().await?;
            let Some(game) = input.game.as_deref() else {
                return Err(Problem::text("TypeError: Cannot read properties of undefined (reading 'trim')").into());
            };
            let o = voice.open_room(game, input.emoji.as_deref(), OpenOptions { by: input.user.clone(), ..OpenOptions::default() }).await?;
            Ok(answer(Some(opened(&o))))
        })
        .on("rooms", async |_| {
            let voice = get::<Voice>().await?;
            Ok(answer(Some(Value::Object(voice.maintain_rooms().await?))))
        });
}
