//! Stand-ins for what game night uses from packages that haven't landed on the trunk yet (WP3's
//! panels, roast bags and snooze; WP4's games, attendance and rooms). Each is a faithful copy of the
//! Node service's parts game night calls, behind the [`super::ports`] traits, so game night's
//! recordings match today; the owners' services replace these in `app.rs` when they land.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use laravel::db;
use serde_json::{Value, json};

use super::ports::{Attendance, Attendances, Changes, Game, Games, Mine, Opened, Panels, RenderCopy, Room, RoomError, Rooms, Roasts, Snoozes};
use super::{Fault, Result, mention};
use crate::alerts::Alerts;
use crate::channels::Channel;
use crate::clock::Clock;
use crate::config::{AppConfig, players};
use crate::discord::{ChannelMove, DiscordApi, EPHEMERAL, IS_COMPONENTS_V2};
use crate::presence::Presence;
use crate::rng::Rng;

// ---------------------------------------------------------------- games (games.ts, WP4)

/// `Games` (games.ts).
pub struct InterimGames {
    pub clock: Clock,
}

#[async_trait]
impl Games for InterimGames {
    async fn list(&self, limit: i64) -> Result<Vec<Game>> {
        let rows = db::query!("SELECT name::text AS name, emoji, plays FROM games ORDER BY plays DESC, seq ASC LIMIT {limit}").select().await?;
        rows.iter()
            .map(|r| Ok(Game { name: r.try_get("name")?, emoji: r.try_get("emoji")?, plays: r.try_get("plays")? }))
            .collect()
    }

    async fn add(&self, raw: &str, user: &str) -> Result<Option<String>> {
        // whitespace runs become one space, trimmed, cut at 60 (UTF-16 units, as JS)
        let joined = raw.split_whitespace().collect::<Vec<_>>().join(" ");
        let name = String::from_utf16_lossy(&joined.encode_utf16().take(60).collect::<Vec<u16>>());
        if name.is_empty() {
            return Ok(None);
        }
        let at = self.clock.now_iso();
        db::query!("INSERT INTO games (name, emoji, added_by, added_at) VALUES ({name}::citext, NULL, {user}, {at}) ON CONFLICT DO NOTHING").insert().await?;
        let row = db::query!("SELECT name::text AS name FROM games WHERE name = {name}::citext").select_one().await?.ok_or_else(|| Fault::Other(crate::alerts::Problem::text("game not stored")))?;
        Ok(Some(row.try_get("name")?))
    }

    async fn emojis(&self) -> Result<Vec<(String, Option<String>)>> {
        let rows = db::query!("SELECT name::text AS name, emoji FROM games").select().await?;
        rows.iter().map(|r| Ok((r.try_get("name")?, r.try_get("emoji")?))).collect()
    }

    async fn emoji_for(&self, game: &str) -> Result<String> {
        let rows = db::query!("SELECT emoji FROM games WHERE name = {game}::citext").select().await?;
        Ok(rows.first().map(|r| r.try_get::<Option<String>>("emoji")).transpose()?.flatten().unwrap_or_else(|| "🎮".into()))
    }
}

// ---------------------------------------------------------------- attendance (attendance.ts, WP4)

/// `Attendances` (attendance.ts).
#[derive(Clone)]
pub struct InterimAttendances {
    pub config: AppConfig,
    pub clock: Clock,
    pub discord: Arc<dyn DiscordApi>,
    pub rooms: Arc<dyn Rooms>,
}

fn attendance_from(r: &db::AnyRow) -> laravel::Result<Attendance> {
    Ok(Attendance {
        day: r.try_get("day")?,
        user_id: r.try_get("user_id")?,
        state: r.try_get("state")?,
        eta: r.try_get("eta")?,
        message_id: r.try_get("message_id")?,
        arrived_at: r.try_get("arrived_at")?,
        roast: r.try_get("roast")?,
    })
}

impl InterimAttendances {
    async fn render(&self, day: &str, user: &str) -> Result<Value> {
        let row = self.get(day, user).await?.unwrap_or_default();
        let n = db::query!("SELECT game, start_at FROM game_nights WHERE day = {day}").select_one().await?.ok_or_else(|| Fault::Gone(day.to_owned()))?;
        let room = db::query!("SELECT channel_id FROM rooms WHERE day = {day} AND channel_id NOT LIKE 'pending:%'").select().await?;
        let room: Option<String> = room.first().map(|r| r.try_get("channel_id")).transpose()?;
        let game: Option<String> = n.try_get("game")?;
        Ok(slip_for(day, user, &row, game.as_deref().unwrap_or(""), n.try_get("start_at")?, room.as_deref()))
    }

    /// An ETA from now, on their slip: posted now if they had none, its id recorded (`etaOnSlip`).
    async fn eta_on_slip(&self, day: &str, user: &str, mins: i64) -> Result<String> {
        let eta = self.clock.now_sec() + mins * 60;
        let r = self.put(day, user, Changes { state: Some("eta".into()), eta: Some(Some(eta)), ..Changes::default() }).await?;
        let body = self.render(day, user).await?;
        if let Some(m) = &r.message_id {
            let _ = self.discord.edit_message(&self.config.game_channel_id, m, body).await;
        } else {
            let n = db::query!("SELECT message_id FROM game_nights WHERE day = {day}").select().await?;
            let card: Option<String> = n.first().map(|r| r.try_get::<Option<String>>("message_id")).transpose()?.flatten();
            let mut b = body;
            b["allowed_mentions"] = json!({ "parse": [] });
            if let Some(r) = super::reply_to(card.as_deref()) {
                b["message_reference"] = r;
            }
            let msg = self.discord.create_message(&self.config.game_channel_id, b).await?;
            let id = msg.id;
            db::query!("UPDATE night_attendance SET message_id = {id} WHERE day = {day} AND user_id = {user}").update().await?;
        }
        Ok(format!("Got it 🏃 ETA <t:{}:t>. Everyone can see it on your slip.", r.eta.unwrap_or(0)))
    }
}

#[async_trait]
impl Attendances for InterimAttendances {
    async fn get(&self, day: &str, user: &str) -> Result<Option<Attendance>> {
        let rows = db::query!("SELECT day, user_id, state, eta, message_id, arrived_at, roast FROM night_attendance WHERE day = {day} AND user_id = {user}")
            .select()
            .await?;
        Ok(rows.first().map(attendance_from).transpose()?)
    }

    async fn put(&self, day: &str, user: &str, set: Changes) -> Result<Attendance> {
        let cur = self.get(day, user).await?;
        let mut row = cur.unwrap_or(Attendance { day: day.into(), user_id: user.into(), state: "arrived".into(), ..Attendance::default() });
        if let Some(s) = set.state {
            row.state = s;
        }
        if let Some(e) = set.eta {
            row.eta = e;
        }
        if let Some(m) = set.message_id {
            row.message_id = m;
        }
        if let Some(a) = set.arrived_at {
            row.arrived_at = a;
        }
        let (state, eta, message_id, arrived_at, roast) = (row.state.clone(), row.eta, row.message_id.clone(), row.arrived_at, row.roast.clone());
        db::query!(
            "INSERT INTO night_attendance (day, user_id, state, eta, message_id, arrived_at, roast) VALUES ({day}, {user}, {state}, {eta}, {message_id}, {arrived_at}, {roast}) ON CONFLICT (day, user_id) DO UPDATE SET state = EXCLUDED.state, eta = EXCLUDED.eta, message_id = EXCLUDED.message_id, arrived_at = EXCLUDED.arrived_at, roast = EXCLUDED.roast"
        )
        .insert()
        .await?;
        Ok(row)
    }

    async fn expect(&self, day: &str, user: &str, eta: Option<i64>) -> Result<()> {
        match eta {
            None => {
                db::query!("DELETE FROM night_attendance WHERE day = {day} AND user_id = {user} AND state = 'eta'").delete().await?;
            }
            Some(e) => {
                self.put(day, user, Changes { state: Some("eta".into()), eta: Some(Some(e)), ..Changes::default() }).await?;
            }
        }
        Ok(())
    }

    async fn etas(&self, day: &str) -> Result<Vec<(String, i64)>> {
        let rows = db::query!("SELECT user_id, eta FROM night_attendance WHERE day = {day} AND state = 'eta'").select().await?;
        rows.iter().map(|r| Ok((r.try_get("user_id")?, r.try_get::<Option<i64>>("eta")?.unwrap_or(0)))).collect()
    }

    async fn declare(&self, day: &str, user: &str, mins: i64) -> Result<String> {
        let row = self.get(day, user).await?;
        let room = db::query!("SELECT channel_id FROM rooms WHERE day = {day} AND archived_at IS NULL AND channel_id NOT LIKE 'pending:%'").select().await?;
        let room: Option<String> = room.first().map(|r| r.try_get("channel_id")).transpose()?;
        let in_room = match &room {
            Some(r) => self.rooms.voice_channel(user).await.unwrap_or(None).as_deref() == Some(r.as_str()),
            None => false,
        };
        if row.is_some_and(|r| r.state == "arrived") || in_room {
            return Ok("You're already here 👋".into());
        }
        // the ETA → the slip → its id is never cut short
        let me = self.clone();
        let (d, u) = (day.to_owned(), user.to_owned());
        super::flow::whole(async move { me.eta_on_slip(&d, &u, mins).await }).await
    }

    async fn mark_arrived(&self, day: &str, users: &[String]) -> Result<()> {
        for u in users {
            let at = self.clock.now_sec();
            self.put(day, u, Changes { state: Some("arrived".into()), arrived_at: Some(Some(at)), ..Changes::default() }).await?;
        }
        Ok(())
    }

    async fn retire_slips(&self, day: &str) -> Result<()> {
        let rows = db::query!("SELECT day, user_id, state, eta, message_id, arrived_at, roast FROM night_attendance WHERE day = {day} AND message_id IS NOT NULL")
            .select()
            .await?;
        for r in &rows {
            let r = attendance_from(r)?;
            let Some(m) = r.message_id.as_deref().filter(|_| r.state != "arrived") else { continue };
            let content = if r.state == "absent" {
                format!("🚪 {} bailed, so game night's off. Roast below 🔥", mention(&r.user_id))
            } else {
                format!("~~⏰ Running late?~~ Never mind {}, game night's off 🫡", mention(&r.user_id))
            };
            let _ = self
                .discord
                .edit_message(
                    &self.config.game_channel_id,
                    m,
                    json!({ "flags": IS_COMPONENTS_V2, "allowed_mentions": { "parse": [] }, "components": [{ "type": 10, "content": content }] }),
                )
                .await;
        }
        Ok(())
    }
}

/// A late slip in its current state (`slipFor`, attendance.ts).
#[must_use]
pub fn slip_for(day: &str, user: &str, row: &Attendance, game: &str, start_at: Option<i64>, room: Option<&str>) -> Value {
    let place = room.map_or(String::new(), |r| format!(" in <#{r}>"));
    let buttons: Vec<Value> = [(1, "🏃", "5 min", "5"), (1, "🏃", "15 min", "15"), (1, "🏃", "30 min", "30"), (2, "😴", "Can't make it", "out")]
        .iter()
        .map(|(style, emoji, label, what)| json!({ "type": 2, "style": style, "emoji": { "name": emoji }, "label": label, "custom_id": format!("late:{day}:{user}:{what}") }))
        .collect();
    let mut accent = 0x00fe_e75c;
    let body: Vec<Value> = match row.state.as_str() {
        "arrived" => {
            let mins = match (start_at.filter(|s| *s != 0), row.arrived_at.filter(|a| *a != 0)) {
                (Some(s), Some(a)) => Some(super::usual::js_round((a - s) as f64 / 60.0).max(0)),
                _ => None,
            };
            let on_time = matches!((row.eta.filter(|e| *e != 0), row.arrived_at.filter(|a| *a != 0)), (Some(e), Some(a)) if a <= e + 120);
            accent = 0x0057_f287;
            let late = mins.filter(|m| *m != 0).map_or(String::new(), |m| format!(", {m} min late"));
            let tail = if on_time {
                " (right on their ETA 👏)"
            } else if mins.is_some_and(|m| m >= 20) {
                " 🐢"
            } else {
                ""
            };
            vec![json!({ "type": 10, "content": format!("✅ {} made it{late}{tail}", mention(user)) })]
        }
        "absent" => {
            return json!({
                "flags": IS_COMPONENTS_V2,
                "allowed_mentions": { "parse": [] },
                "components": [{ "type": 10, "content": format!("🚪 {} bailed, so game night's off. Roast below 🔥", mention(user)) }],
            });
        }
        "eta" => {
            let eta = row.eta.map_or_else(|| "null".to_owned(), |e| e.to_string());
            let still: Vec<Value> = buttons
                .iter()
                .map(|b| {
                    let mut b = b.clone();
                    b["style"] = json!(2);
                    b
                })
                .collect();
            vec![
                json!({ "type": 10, "content": format!("🏃 {} is on the way · ETA <t:{eta}:t> (<t:{eta}:R>)", mention(user)) }),
                // still changeable
                json!({ "type": 1, "components": still }),
            ]
        }
        _ => vec![
            json!({ "type": 10, "content": format!("⏰ {} we've started {}{place}. Running late?", mention(user), if game.is_empty() { String::new() } else { format!("**{game}**") }) }),
            json!({ "type": 1, "components": buttons }),
        ],
    };
    // edits never re-ping; the first post overrides this with a ping for the late person only
    json!({ "flags": IS_COMPONENTS_V2, "allowed_mentions": { "parse": [] }, "components": [{ "type": 17, "accent_color": accent, "components": body }] })
}

// ---------------------------------------------------------------- rooms (voice.ts, WP4)

const PENDING: &str = "pending:";
const CLAIM_POLL: Duration = Duration::from_millis(700);
const CLAIM_POLLS: usize = 20;

/// `Voice`'s room half (voice.ts).
#[derive(Clone)]
pub struct InterimRooms {
    pub config: AppConfig,
    pub clock: Clock,
    pub discord: Arc<dyn DiscordApi>,
    pub presence: Arc<Presence>,
    pub alerts: Arc<Alerts>,
}

struct RoomRow {
    channel_id: String,
    game: String,
    day: Option<String>,
    archived_at: Option<i64>,
}

fn room_from(r: &db::AnyRow) -> laravel::Result<RoomRow> {
    Ok(RoomRow { channel_id: r.try_get("channel_id")?, game: r.try_get("game")?, day: r.try_get("day")?, archived_at: r.try_get("archived_at")? })
}

enum Made {
    Taken,
    Raced(String),
    Created(String),
}

impl InterimRooms {
    /// The game's most recent room, open or archived (`latestRoom`).
    async fn latest_room(&self, game: &str) -> Result<Option<RoomRow>> {
        let rows = db::query!(
            "SELECT channel_id, game::text AS game, day, archived_at FROM rooms WHERE game = {game}::citext AND channel_id NOT LIKE 'pending:%' ORDER BY (archived_at IS NOT NULL) ASC, created_at DESC LIMIT 1"
        )
        .select()
        .await?;
        Ok(rows.first().map(room_from).transpose()?)
    }

    /// New rooms go right under the Lobby, newest first (`placeAfterLobby`).
    async fn place_after_lobby(&self, channel_id: &str) -> Result<()> {
        let all: Vec<Channel> = self.discord.list_channels().await?;
        let mut voice: Vec<&Channel> = all.iter().filter(|c| c.parent_id.as_deref() == Some(self.config.voice_category_id.as_str()) && c.kind == 2.0).collect();
        voice.sort_by(|a, b| a.position.partial_cmp(&b.position).unwrap_or(std::cmp::Ordering::Equal));
        let mut order = vec![self.config.lobby_channel_id.clone(), channel_id.to_owned()];
        order.extend(voice.iter().filter(|c| c.id != self.config.lobby_channel_id && c.id != channel_id).map(|c| c.id.clone()));
        let moves: Vec<ChannelMove> = order.into_iter().enumerate().map(|(i, id)| ChannelMove { id, position: i as f64, parent_id: None, lock_permissions: None }).collect();
        self.discord.reorder_channels(&moves).await?;
        Ok(())
    }

    /// `gather`: the trio in the Lobby come into the room; who moved, who was already there.
    async fn gather(&self, channel_id: &str) -> Result<(Vec<String>, Vec<String>)> {
        let ps = players(&self.config);
        let went = super::join_all(ps.iter().map(|p| async move {
            let at = match self.voice_channel(p).await {
                Ok(at) => at,
                Err(e) => {
                    tracing::info!("voice lookup failed {p} {}", e.text());
                    None
                }
            };
            if at.as_deref() == Some(channel_id) {
                return Some("already");
            }
            if at.as_deref() != Some(self.config.lobby_channel_id.as_str()) {
                return None;
            }
            match self.discord.move_member(p, Some(channel_id)).await {
                Ok(()) => Some("moved"),
                Err(e) => {
                    self.alerts.failed("moving someone into the game room", &Fault::from(e).into(), std::slice::from_ref(p));
                    None
                }
            }
        }).collect())
        .await;
        // stable order for the ping
        let moved: Vec<String> = ps.iter().zip(&went).filter(|(_, w)| **w == Some("moved")).map(|(p, _)| p.clone()).collect();
        if !moved.is_empty() {
            let t = self.clock.now_sec();
            db::query!("UPDATE rooms SET last_seen = {t} WHERE channel_id = {channel_id}").update().await?;
        }
        let already = ps.iter().zip(&went).filter(|(_, w)| **w == Some("already")).map(|(p, _)| p.clone()).collect();
        Ok((moved, already))
    }

    /// claim → channel → real id, never cut short; the claim is given back only when Discord or the
    /// database said no.
    async fn claim_room(&self, placeholder: &str, game: &str, day: Option<&str>, emoji: Option<&str>) -> Result<Made> {
        let t = self.clock.now_sec();
        let claim = db::query!(
            "INSERT INTO rooms (channel_id, game, day, created_by, created_at) VALUES ({placeholder}, {game}::citext, {day}, NULL, {t}) ON CONFLICT DO NOTHING RETURNING channel_id"
        )
        .update_returning_all()
        .await?;
        if claim.is_empty() {
            return Ok(Made::Taken);
        }
        if let Some(raced) = self.latest_room(game).await? {
            // another click finished creating this game's room between our first look and our claim
            db::query!("DELETE FROM rooms WHERE channel_id = {placeholder}").delete().await?;
            return Ok(Made::Raced(raced.channel_id));
        }
        let made = async {
            let full = format!("{} {game}", emoji.unwrap_or("🎮"));
            let name = String::from_utf16_lossy(&full.encode_utf16().take(100).collect::<Vec<u16>>());
            let ch = self
                .discord
                .create_channel(json!({ "name": name, "type": 2, "parent_id": self.config.voice_category_id, "bitrate": 96000 }))
                .await?;
            let id = ch.id;
            db::query!("UPDATE rooms SET channel_id = {id} WHERE channel_id = {placeholder}").update().await?;
            Ok::<String, Fault>(id)
        }
        .await;
        match made {
            Ok(id) => Ok(Made::Created(id)),
            Err(e) => {
                db::query!("DELETE FROM rooms WHERE channel_id = {placeholder}").delete().await?;
                Err(e)
            }
        }
    }
}

#[async_trait]
impl Rooms for InterimRooms {
    async fn voice_channel(&self, user: &str) -> Result<Option<String>> {
        if let Some(live) = self.presence.channel_of(user) {
            return Ok(live);
        }
        match self.discord.voice_state(user).await {
            Ok(s) => Ok(s.channel_id),
            Err(e) if e.is_not_found() => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    async fn open_rooms(&self) -> Result<Vec<Room>> {
        let rows = db::query!("SELECT channel_id, game::text AS game, day, archived_at FROM rooms WHERE archived_at IS NULL AND channel_id NOT LIKE 'pending:%'")
            .select()
            .await?;
        rows.iter()
            .map(|r| {
                let r = room_from(r)?;
                Ok(Room { channel_id: r.channel_id, game: r.game, day: r.day })
            })
            .collect()
    }

    async fn open_room(&self, game: &str, emoji: Option<&str>, day: Option<&str>, move_: bool) -> std::result::Result<Opened, RoomError> {
        let mut room = self.latest_room(game).await?;
        let mut reused = room.is_some();
        if let Some(r) = &room {
            // make sure it still exists (someone may have deleted it by hand); only a real 404 means gone
            match self.discord.get_channel(&r.channel_id).await {
                Err(e) if e.is_not_found() => {
                    let id = r.channel_id.clone();
                    db::query!("DELETE FROM rooms WHERE channel_id = {id}").delete().await?;
                    room = None;
                    reused = false;
                }
                Err(e) => return Err(RoomError::Fault(e.into())),
                Ok(_) if r.archived_at.is_some() => {
                    // played this recently: bring the archived room back instead of making a twin
                    let id = r.channel_id.clone();
                    self.discord.edit_channel(&id, json!({ "parent_id": self.config.voice_category_id })).await?;
                    self.place_after_lobby(&id).await?;
                    let t = self.clock.now_sec();
                    match day {
                        Some(d) => {
                            db::query!("UPDATE rooms SET archived_at = NULL, last_seen = NULL, created_at = {t}, pulled = '[]'::jsonb, day = {d} WHERE channel_id = {id}")
                                .update()
                                .await?;
                        }
                        None => {
                            db::query!("UPDATE rooms SET archived_at = NULL, last_seen = NULL, created_at = {t}, pulled = '[]'::jsonb WHERE channel_id = {id}").update().await?;
                        }
                    }
                }
                Ok(_) => {}
            }
        }
        let room_id = match room {
            Some(r) => r.channel_id,
            None => {
                let placeholder = format!("{PENDING}{}", game.to_lowercase());
                let me = self.clone();
                let (ph, g, d, e) = (placeholder, game.to_owned(), day.map(str::to_owned), emoji.map(str::to_owned));
                let made = super::flow::whole(async move { me.claim_room(&ph, &g, d.as_deref(), e.as_deref()).await }).await?;
                match made {
                    Made::Taken => {
                        // someone else is creating this game's room right now: use theirs
                        let mut found = None;
                        for _ in 0..CLAIM_POLLS {
                            self.clock.sleep(CLAIM_POLL).await;
                            found = self.latest_room(game).await?;
                            if found.is_some() {
                                break;
                            }
                        }
                        let Some(r) = found else { return Err(RoomError::StillCreating(game.to_owned())) };
                        reused = true;
                        r.channel_id
                    }
                    Made::Raced(id) => {
                        reused = true;
                        id
                    }
                    Made::Created(id) => {
                        self.place_after_lobby(&id).await?;
                        id
                    }
                }
            }
        };
        // a room reused for a game night belongs to that night now, and its idle clock restarts
        if reused && let Some(d) = day {
            let t = self.clock.now_sec();
            db::query!("UPDATE rooms SET day = {d}, last_seen = {t} WHERE channel_id = {room_id}").update().await?;
        }
        // a game night opens its room a few seconds early and moves people on the dot itself
        let moved = if move_ { self.gather(&room_id).await?.0 } else { Vec::new() };
        Ok(Opened { channel_id: room_id, moved, reused })
    }

    async fn bring_in(&self, channel_id: &str) -> Result<(Vec<String>, Vec<String>)> {
        self.gather(channel_id).await
    }
}

// ---------------------------------------------------------------- panels (panels.ts, WP3)

/// Discord takes edits to a tap's reply for 15 minutes; stop a little before that.
const LIFE: i64 = 14 * 60;

/// `Panels.sync` (panels.ts): syncs for one card run one after another.
pub struct InterimPanels {
    pub clock: Clock,
    pub discord: Arc<dyn DiscordApi>,
    locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl InterimPanels {
    #[must_use]
    pub fn new(clock: Clock, discord: Arc<dyn DiscordApi>) -> Self {
        Self { clock, discord, locks: Mutex::new(HashMap::new()) }
    }

    async fn push(&self, card: &str, render: &RenderCopy, mine: Option<&Mine>) -> Result<()> {
        let old = self.clock.now_sec() - LIFE;
        db::query!("DELETE FROM panels WHERE tapped_at < {old}").delete().await?;
        let live = db::query!("SELECT message_id, user_id, token FROM panels WHERE card = {card}").select().await?;
        let mut work = Vec::new();
        for p in &live {
            let (message_id, user_id, token): (String, String, String) = (p.try_get("message_id")?, p.try_get("user_id")?, p.try_get("token")?);
            let notice = mine.filter(|m| m.message_id == message_id).and_then(|m| m.notice.clone());
            let render = render.clone();
            work.push(async move {
                let mut copy = render(user_id, notice).await?;
                // an edit can't set "ephemeral" again (and needn't: it stays only theirs)
                let flags = copy.get("flags").and_then(Value::as_u64).unwrap_or(0);
                copy["flags"] = json!(flags & !EPHEMERAL);
                let r = self.discord.edit_original(&token, copy).await;
                // dismissed, or the token ran out: let it go (unless a newer tap renewed it meanwhile)
                if !r.is_some_and(|r| r.ok) {
                    db::query!("DELETE FROM panels WHERE message_id = {message_id} AND token = {token}").delete().await?;
                }
                Ok::<(), Fault>(())
            });
        }
        // every copy at once; one copy's failure doesn't stop the others' edits
        let results = super::join_all(work).await;
        results.into_iter().find(std::result::Result::is_err).unwrap_or(Ok(()))
    }
}

#[async_trait]
impl Panels for InterimPanels {
    async fn sync(&self, card: &str, render: RenderCopy, mine: Option<Mine>) -> Result<()> {
        let lock = {
            let mut locks = self.locks.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            locks.entry(card.to_owned()).or_default().clone()
        };
        let _held = lock.lock().await;
        self.push(card, &render, mine.as_ref()).await
    }
}

// ---------------------------------------------------------------- roast bags (roasts.ts, WP3)

const V: &str = "306836805825593344";
const K: &str = "212567787896307713";
const L: &str = "747902984003780651";

// (Generated from roasts.ts: the lines are Node's, byte for byte.)

const SOLO: &[&str] = &[
    "{who} picked violence: no game night. Ačiū, labai ačiū.",
    "Breaking news: {who} has left the chat. Spiritually.",
    "{who}, tavo balsas užregistruotas ir išmestas į šiukšlinę 🗑️",
    "We had a plan. {who} had other plans. Gaila, bet ne labai.",
    "Moment of silence for tonight's game night, killed by {who} 🕯️",
    "{who} really woke up and chose disappointment.",
    "Achievement unlocked 🏆 *Party Pooper*: {who}",
    "{who} out here acting like we have other friends. We don't. That's the whole problem.",
    "Jei kas klaus, kodėl šiandien nežaidžiam: {who}. Tiek.",
    "{who} logged out of the friendship for today. Rytoj gal priimsim atgal. Gal.",
    "Error 418: {who} is a teapot and refuses to play ☕",
    "{who}, net mano cron'as patikimesnis už tave. O aš jo net nebeturiu.",
    "The council has spoken: {who} is sus 🔪",
    "{who}, tavo vardas įrašytas į juodą sąrašą. Pieštuku, bet vis tiek.",
    "Imagine having two friends and choosing neither. {who} didn't have to imagine.",
    "{who} pasirinko lovą vietoj mūsų. Lova, matyt, geriau žaidžia.",
    "GG no re. Thanks, {who}.",
    "{who} rage-quit before the game even started. Honestly impressive.",
    "Šiandienos MVP (Most Vanished Player): {who} 👻",
    "Tonight's game night story is a short one: {who}. The end.",
    "{who} went AFK irl. Report for griefing?",
    "Pranešimas: {who} šiandien veikia offline režimu. Palaikymo nėra.",
    "Kas yra žaidimų vakaras be {who}? Pasirodo, jokio žaidimų vakaro.",
    "{who} dodged the queue. -25 LP, -100 draugystės taškų.",
    "Pažadėjo, nepadarė. Klasika. {who}, tu klasika.",
    "{who} has been placed on the naughty list. Kalėdų senelis jau informuotas 🎅",
    "Lag spike detected: {who} disconnected from reality.",
    "{who} skipped game night like it's an ad. Skip in 5… 4… gone.",
    "Nu ir ką, {who}? Ir ką mums dabar daryt? Kalbėtis vieni su kitais??",
    "Respawn timer for {who}: 24 hours. Use it wisely.",
];

const PERSONAL: &[(&str, &[&str])] = &[
    (V, &[
        "{V} has a merge conflict with fun tonight. Resolved: fun deleted.",
        "{V} is too busy writing a bot that plans game nights to come to game night. Ironija.",
        "{V}: \"works on my machine\". Neveikia ant draugystės.",
        "Programuotojas {V} vėl deployina į prod vietoj žaidimo 🔥",
        "{V} pushed straight to main and broke game night. No rollback.",
        "{V} is fixing something that'll take \"5 minutes\". See you next week.",
        "Fun fact: {V} built this bot, and now the bot roasts him. Character development.",
        "{V} paskaitė Stack Overflow ir nusprendė, kad žaidimų vakaras: deprecated.",
        "{V} is stuck in an infinite loop of \"dar vienas commit'as\".",
        "{V} returned 404: Gamer Not Found.",
        "Senior Excuse Engineer {V} strikes again.",
        "{V} chose Jira over us. Jira, bro.",
        "{V} marked game night as \"won't fix\".",
    ]),
    (L, &[
        "{L} has a nail appointment. Nagai > draugai, aišku 💅",
        "{L} picked pole dance gym over us. Fair, at least the pole is reliable.",
        "{L} is on episode 7 of a Netflix show she was \"only watching one episode of\". Iki pirmadienio.",
        "Pūkis asked {L} to stay home, and Pūkis outranks us. Nėra ką ginčytis 🐈",
        "{L} can't play: fresh nails, can't press WASD. Logiška.",
        "{L} is busy explaining to Pūkis why we're not worth it. Pūkis agrees.",
        "{L} pasirinko Netflix. \"Are you still watching?\" Taip, bet ne su mumis.",
        "{L} is a programmer too, so she knows: tonight's game night is a won't-fix.",
        "{L} išėjo į pole gym kilti aukštyn. Mes liekam apačioj, kaip visada.",
        "Pūkis 1 : 0 Terrible Trio. Gerai sužaista, {L}.",
        "{L}: \"Vieną seriją ir ateinu.\" Narrator: she did not come.",
        "{L} is touching grass. Tiksliau, Pūkio kailį. Same thing.",
        "Nails done, Netflix on, Pūkis on lap. {L} is living her best life. Without us.",
    ]),
    (K, &[
        "{K} chose to fap and nap today. Respect the grind 😴",
        "{K} vėl su savo kurjeriais. Matyt, Venipak'o draugai geresni už mus 📦",
        "Your game night was delivered to the wrong address. Kurjeris: {K}.",
        "{K} left game night at the pickup point. Laikoma 3 dienas, po to grąžinama siuntėjui.",
        "{K} has better friends: the Venipak crew. We're the \"paliko prie durų\" friends.",
        "Siuntos statusas: {K}: nepavyko pristatyti. Gavėjas (mes) nerastas.",
        "{K} drove 300 km today and still had the energy to say no to us.",
        "{K}: \"Siunta vėluoja dėl fap and nap\". Classic.",
        "Venipak tracking: {K} is out for delivery… to literally anyone but us.",
        "{K} is hanging out with the kurjeriai. They have a van, we have Discord. Suprantam.",
        "{K} šiandien pristatė tik vieną dalyką: nusivylimą 📦",
        "Plot twist: {K}'s courier friends are playing the game we wanted to play. Be mūsų.",
        "{K} said \"netrukus būsiu\" like a real courier. That was 4 hours ago.",
    ]),
];

const DUO: &[&str] = &[
    "{a} ir {b} susitarė be mūsų. Wait, we ARE the \"mūsų\". Anyway, no game night.",
    "Two out of three bailed: {a} and {b}. Democracy has failed.",
    "{a} + {b} = 0 game nights. Matematika paprasta.",
    "{a} and {b} formed an alliance against fun.",
    "Duo queue of disappointment: {a} & {b} 💔",
    "{a} ir {b}: šiandien geriausia komanda. Komanda \"ne\".",
    "Some friendships get tested. {a} and {b} failed the test.",
    "{a} and {b} ghosted harder than anything in Phasmophobia 👻",
    "Rytoj {a} ir {b} vėl apsimes, kad nieko nebuvo. Mes atsiminsim.",
    "The last one standing is now playing solitaire. Thanks, {a} and {b}.",
    "{a} and {b}: 2 vs 1 and you still lost.",
    "Coordinated attack on game night by {a} and {b}. FBI notified 🚨",
    "{a} ir {b}, jūs abu dabar skolingi po alų. Ne man, tam vargšui, kuris laukė.",
];

const PAIRS: &[(&str, &[&str])] = &[
    ("212567787896307713+306836805825593344", &[
        "{V} is debugging, {K} is delivering. Nobody's gaming. Ekonomika stipri, draugystė silpna. Sorry {L}, it's you and Pūkis again.",
        "{V} chose code, {K} chose fap and nap. {L}, Pūkis is your duo tonight 🐈",
        "{K}'s courier friends invited {V} instead of us. Traitors, both of them.",
    ]),
    ("306836805825593344+747902984003780651", &[
        "Two programmers, zero game nights. {V} & {L} are probably in a standup about why they can't play.",
        "{V} has a bug, {L} has a nail appointment. {K} delivered himself to the couch, alone.",
        "{V} and {L} both \"will join after this one thing\". Classic programmer estimates.",
    ]),
    ("212567787896307713+747902984003780651", &[
        "{K} is out with the kurjeriai, {L} is in with Pūkis. {V} built a whole bot for this 🫠",
        "{K} chose fap and nap, {L} chose Netflix and Pūkis. {V} cries in TypeScript.",
        "{K} 📦 + {L} 💅 = no game night. {V}, sorry bro.",
    ]),
];

const TRIO: &[&str] = &[
    "Cool, so Imma chill on my own. Fuck you guys 🖕",
    "Nobody? Nobody. Puiku. Einu žaisti su savim.",
    "All three of you bailed. I'm a bot, I don't even have hands, and I was still more ready than you.",
    "Šiandienos žaidimų vakaras: aš, vienas, tamsoje. Ačiū, Terrible Trio.",
    "Terrible Trio living up to the name. Fuck it, I'm playing Minesweeper.",
    "0 out of 3. I'm telling Pūkis.",
    "Spent all day getting ready for nothing. Eisiu į Venipak dirbti, ten bent kažkas laukia.",
    "Fine. I'll ping myself. Am I in? Yes. At least ONE of us is.",
    "You lot are the reason bots will take over. Pradedu nuo jūsų.",
    "Game night cancelled by unanimous cowardice 🐔",
    "Wow, unanimous. Pirmą kartą visi sutinkat, ir tai dėl to, kad nežaidžiam.",
    "I'll be in the Lobby. Alone. Like a Windows XP screensaver.",
    "Trio? More like no-io. Eikit nx. Myliu jus, bet eikit nx.",
    "Three humans, zero gamers. I'm uninstalling myself. (Jokes, I can't, Vithis won't let me.)",
    "Visi trys? Rimtai? Gerai. Aš įsižeidžiau ir einu miegot 😤",
];


fn solo_all() -> Vec<&'static str> {
    SOLO.iter().copied().chain(PERSONAL.iter().flat_map(|(_, ls)| ls.iter().copied())).collect()
}

fn duo_all() -> Vec<&'static str> {
    DUO.iter().copied().chain(PAIRS.iter().flat_map(|(_, ls)| ls.iter().copied())).collect()
}

fn distinct(users: &[String]) -> Vec<&str> {
    let mut ids: Vec<&str> = Vec::new();
    for u in users {
        if !ids.contains(&u.as_str()) {
            ids.push(u);
        }
    }
    ids
}

/// Which family a set of culprits draws from (`poolFor`): its key, its whole bag, the lines that
/// fit them.
#[must_use]
pub fn pool_for(users: &[String]) -> (&'static str, Vec<&'static str>, Vec<&'static str>) {
    let mut ids = distinct(users);
    ids.sort_unstable();
    if ids.len() >= 3 {
        return ("trio", TRIO.to_vec(), TRIO.to_vec());
    }
    if ids.len() == 2 {
        let key = ids.join("+");
        let lines = DUO.iter().copied().chain(PAIRS.iter().filter(|(k, _)| *k == key).flat_map(|(_, ls)| ls.iter().copied())).collect();
        return ("duo", duo_all(), lines);
    }
    let lines = SOLO.iter().copied().chain(PERSONAL.iter().filter(|(k, _)| ids.first() == Some(k)).flat_map(|(_, ls)| ls.iter().copied())).collect();
    ("solo", solo_all(), lines)
}

/// Fill in the mentions (`fill`).
#[must_use]
pub fn fill(line: &str, users: &[String]) -> String {
    let ids = distinct(users);
    let a = ids.first().copied().unwrap_or("undefined");
    let b = ids.get(1).copied().unwrap_or(a);
    line.replace("{who}", &mention(a))
        .replace("{a}", &mention(a))
        .replace("{b}", &mention(b))
        .replace("{V}", &mention(V))
        .replace("{K}", &mention(K))
        .replace("{L}", &mention(L))
}

/// `Roasts` (roasts.ts): the shared no-repeat bags.
pub struct InterimRoasts {
    pub rng: Rng,
}

#[async_trait]
impl Roasts for InterimRoasts {
    async fn next(&self, users: &[String]) -> Result<String> {
        let (key, all, lines) = pool_for(users);
        let all: Vec<String> = all.into_iter().map(str::to_owned).collect();
        let lines: Vec<String> = lines.into_iter().map(str::to_owned).collect();
        Ok(fill(&self.draw(key, &all, &lines).await?, users))
    }

    async fn draw(&self, family: &str, all: &[String], fits: &[String]) -> Result<String> {
        if fits.is_empty() {
            // a pool with nothing for them: a bug
            return Err(Fault::Other(crate::alerts::Problem::text(format!("no lines fit in {family}"))));
        }
        let rng = self.rng.clone();
        let (family, all, fits) = (family.to_owned(), all.to_vec(), fits.to_vec());
        let line = db::transaction(async |tx| {
            // the row lock keeps two draws at once from taking the same line
            db::query!(tx, "INSERT INTO roast_bags (pool, queue, last_line) VALUES ({family}, '[]'::jsonb, NULL) ON CONFLICT DO NOTHING").insert().await?;
            let bags = db::query!(tx, "SELECT queue::text AS queue, last_line FROM roast_bags WHERE pool = {family} FOR UPDATE").select().await?;
            // (the insert above makes sure it's there)
            let Some(bag) = bags.first() else { return Ok(String::new()) };
            let queue_text: String = bag.try_get("queue")?;
            let last: Option<String> = bag.try_get("last_line")?;
            let stored: Vec<Value> = serde_json::from_str(&queue_text).unwrap_or_default();
            let mut queue: Vec<String> = stored.into_iter().filter_map(|l| l.as_str().map(str::to_owned)).filter(|l| all.contains(l)).collect();
            let mut at = queue.iter().position(|l| fits.contains(l));
            if at.is_none() {
                // cycle done (for this culprit): refill, and don't open with the line the chat saw last
                queue = rng.shuffled(&all);
                at = queue.iter().position(|l| fits.contains(l) && Some(l) != last.as_ref());
                if at.is_none() {
                    at = queue.iter().position(|l| fits.contains(l));
                }
            }
            let line = queue.remove(at.unwrap_or(0));
            let q = crate::json::json_text(&json!(queue));
            db::query!(tx, "UPDATE roast_bags SET queue = {q}::jsonb, last_line = {line}, updated_at = now() WHERE pool = {family}").update().await?;
            Ok(line)
        })
        .await?;
        Ok(line)
    }
}

// ---------------------------------------------------------------- snooze (snooze.ts, WP3)

/// `Snoozes.isSnoozed` (snooze.ts).
pub struct InterimSnoozes {
    pub config: AppConfig,
    pub clock: Clock,
}

#[async_trait]
impl Snoozes for InterimSnoozes {
    async fn is_snoozed(&self, day: &str) -> Result<bool> {
        let row = crate::settings::get("snooze").await?;
        let until = row.as_ref().and_then(|v| v.get("until")).and_then(Value::as_str);
        let by_ok = row.as_ref().and_then(|v| v.get("by")).is_some_and(Value::is_string);
        let Some(until) = until.filter(|_| by_ok) else { return Ok(false) };
        let today = crate::localtime::local_at(&self.config.timezone, self.clock.now_ms()).day;
        Ok(until > today.as_str() && day < until)
    }
}
