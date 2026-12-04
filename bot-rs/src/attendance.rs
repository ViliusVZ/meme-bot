//! Port of `attendance.ts`: who is coming to a started night, and when: the attendance rows, ETAs
//! said ahead, and the late slip that shows them.

use std::collections::BTreeMap;
use std::sync::Arc;

use laravel::db;
use serde_json::{Value, json};

use crate::clock::Clock;
use crate::config::AppConfig;
use crate::discord::{DiscordApi, IS_COMPONENTS_V2};
use crate::voice::{Result, Voice, uninterruptible};

/// A row of `night_attendance` (`Attendance`).
#[derive(Clone, Debug, PartialEq, Eq, db::FromRow)]
pub struct Attendance {
    pub day: String,
    pub user_id: String,
    pub state: String,
    pub eta: Option<i64>,
    pub message_id: Option<String>,
    pub arrived_at: Option<i64>,
    pub roast: Option<String>,
}

/// `Changes`: the fields to set (`Some(None)` writes NULL).
#[derive(Clone, Debug, Default)]
pub struct Changes {
    pub state: Option<String>,
    pub eta: Option<Option<i64>>,
    pub message_id: Option<Option<String>>,
    pub arrived_at: Option<Option<i64>>,
    pub roast: Option<Option<String>>,
}

fn mention(id: &str) -> String {
    format!("<@{id}>")
}

/// The `Attendances` service.
#[derive(Clone)]
pub struct Attendances {
    config: AppConfig,
    discord: Arc<dyn DiscordApi>,
    voice: Arc<Voice>,
    clock: Clock,
}

impl Attendances {
    #[must_use]
    pub fn new(config: AppConfig, discord: Arc<dyn DiscordApi>, voice: Arc<Voice>, clock: Clock) -> Self {
        Self { config, discord, voice, clock }
    }

    /// # Errors
    ///
    /// A database error.
    pub async fn get(&self, day: &str, user: &str) -> laravel::Result<Option<Attendance>> {
        db::query!("SELECT day, user_id, state, eta, message_id, arrived_at, roast FROM night_attendance WHERE day = {day} AND user_id = {user}")
            .select_one_as::<Attendance>()
            .await
    }

    /// Their row with these changes, written and given back.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn put(&self, day: &str, user: &str, set: Changes) -> laravel::Result<Attendance> {
        let cur = self.get(day, user).await?;
        let mut row = cur.unwrap_or(Attendance { day: day.to_owned(), user_id: user.to_owned(), state: "arrived".into(), eta: None, message_id: None, arrived_at: None, roast: None });
        if let Some(v) = set.state {
            row.state = v;
        }
        if let Some(v) = set.eta {
            row.eta = v;
        }
        if let Some(v) = set.message_id {
            row.message_id = v;
        }
        if let Some(v) = set.arrived_at {
            row.arrived_at = v;
        }
        if let Some(v) = set.roast {
            row.roast = v;
        }
        let (state, eta, message_id, arrived_at, roast) = (&row.state, row.eta, &row.message_id, row.arrived_at, &row.roast);
        db::query!(
            "INSERT INTO night_attendance (day, user_id, state, eta, message_id, arrived_at, roast) VALUES ({day}, {user}, {state}, {eta}, {message_id}, {arrived_at}, {roast})
             ON CONFLICT (day, user_id) DO UPDATE SET state = {state}, eta = {eta}, message_id = {message_id}, arrived_at = {arrived_at}, roast = {roast}"
        )
        .insert()
        .await?;
        Ok(row)
    }

    /// ⏰ said ahead of the start: they'll be here at `eta` (`None` takes it back).
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn expect(&self, day: &str, user: &str, eta: Option<i64>) -> laravel::Result<()> {
        match eta {
            None => {
                db::query!("DELETE FROM night_attendance WHERE day = {day} AND user_id = {user} AND state = 'eta'").delete().await?;
            }
            Some(eta) => {
                self.put(day, user, Changes { state: Some("eta".into()), eta: Some(Some(eta)), ..Changes::default() }).await?;
            }
        }
        Ok(())
    }

    /// Who said they'd be late, and when they'll be here: `{ user: eta }`.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn etas(&self, day: &str) -> laravel::Result<BTreeMap<String, i64>> {
        #[derive(db::FromRow)]
        struct Row {
            user_id: String,
            eta: Option<i64>,
        }
        let rows = db::query!("SELECT user_id, eta FROM night_attendance WHERE day = {day} AND state = 'eta'").select_as::<Row>().await?;
        Ok(rows.into_iter().map(|r| (r.user_id, r.eta.unwrap_or(0))).collect())
    }

    async fn room_of(day: &str, open_only: bool) -> laravel::Result<Option<String>> {
        let rows = if open_only {
            db::query!("SELECT channel_id FROM rooms WHERE day = {day} AND archived_at IS NULL AND channel_id NOT LIKE 'pending:%'").select_as::<String>().await?
        } else {
            db::query!("SELECT channel_id FROM rooms WHERE day = {day} AND channel_id NOT LIKE 'pending:%'").select_as::<String>().await?
        };
        Ok(rows.into_iter().next())
    }

    /// Renders a late slip in its current state.
    ///
    /// # Errors
    ///
    /// A database error.
    ///
    /// # Panics
    ///
    /// No row, or no night (Node's `!` on a missing one is a defect too).
    pub async fn render(&self, day: &str, user: &str) -> laravel::Result<Value> {
        #[derive(db::FromRow)]
        struct N {
            game: Option<String>,
            start_at: Option<i64>,
        }
        let row = self.get(day, user).await?.expect("their attendance row");
        let n = db::query!("SELECT game::text AS game, start_at FROM game_nights WHERE day = {day}").select_one_as::<N>().await?.expect("the night");
        let room = Self::room_of(day, false).await?;
        Ok(slip_for(day, user, &row, n.game.as_deref().unwrap_or(""), n.start_at, room.as_deref()))
    }

    /// An ETA from now, on their slip: posted now if they had none, its id recorded.
    async fn eta_on_slip(&self, day: &str, user: &str, mins: i64) -> Result<String> {
        let r = self.put(day, user, Changes { state: Some("eta".into()), eta: Some(Some(self.clock.now_sec() + mins * 60)), ..Changes::default() }).await?;
        let body = self.render(day, user).await?;
        if let Some(id) = &r.message_id {
            let _ = self.discord.edit_message(&self.config.game_channel_id, id, body).await;
        } else {
            let card = db::query!("SELECT message_id FROM game_nights WHERE day = {day}").select_as::<Option<String>>().await?.into_iter().next().flatten();
            let mut body = body;
            body["allowed_mentions"] = json!({ "parse": [] });
            if let Some(card) = card {
                body["message_reference"] = json!({ "message_id": card, "fail_if_not_exists": false });
            }
            let msg = self.discord.create_message(&self.config.game_channel_id, body).await?;
            let id = msg.id;
            db::query!("UPDATE night_attendance SET message_id = {id} WHERE day = {day} AND user_id = {user}").update().await?;
        }
        Ok(format!("Got it 🏃 ETA <t:{}:t>. Everyone can see it on your slip.", r.eta.unwrap_or(0)))
    }

    /// ⏰ on the card after the start: an ETA from now, on their slip (posted now if they had none).
    ///
    /// # Errors
    ///
    /// The database or Discord.
    pub async fn declare(&self, day: &str, user: &str, mins: i64) -> Result<String> {
        let row = self.get(day, user).await?;
        let room = Self::room_of(day, true).await?;
        let in_room = match &room {
            Some(room) => self.voice.voice_channel(user).await.ok().flatten().as_deref() == Some(room.as_str()),
            None => false,
        };
        if row.is_some_and(|r| r.state == "arrived") || in_room {
            return Ok("You're already here 👋".into());
        }
        // the ETA → the slip → its id is never cut short
        let (me, day, user) = (self.clone(), day.to_owned(), user.to_owned());
        uninterruptible(async move { me.eta_on_slip(&day, &user, mins).await }).await
    }

    /// People the start-time reminder already moved count as here (and won't be moved again).
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn mark_arrived(&self, day: &str, users: &[String]) -> laravel::Result<()> {
        for u in users {
            let t = self.clock.now_sec();
            self.put(day, u, Changes { state: Some("arrived".into()), arrived_at: Some(Some(t)), ..Changes::default() }).await?;
        }
        Ok(())
    }

    /// The night was called off: every slip still asking "running late?" says so instead.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn retire_slips(&self, day: &str) -> laravel::Result<()> {
        let rows = db::query!("SELECT day, user_id, state, eta, message_id, arrived_at, roast FROM night_attendance WHERE day = {day} AND message_id IS NOT NULL")
            .select_as::<Attendance>()
            .await?;
        for r in rows {
            let Some(id) = r.message_id.as_deref().filter(|id| !id.is_empty()) else { continue };
            if r.state == "arrived" {
                continue;
            }
            let content = if r.state == "absent" {
                format!("🚪 {} bailed, so game night's off. Roast below 🔥", mention(&r.user_id))
            } else {
                format!("~~⏰ Running late?~~ Never mind {}, game night's off 🫡", mention(&r.user_id))
            };
            let body = json!({ "flags": IS_COMPONENTS_V2, "allowed_mentions": { "parse": [] }, "components": [{ "type": 10, "content": content }] });
            let _ = self.discord.edit_message(&self.config.game_channel_id, id, body).await;
        }
        Ok(())
    }
}

/// A late slip in its state (`slipFor`).
#[must_use]
pub fn slip_for(day: &str, user: &str, row: &Attendance, game: &str, start_at: Option<i64>, room_id: Option<&str>) -> Value {
    let place = room_id.map(|r| format!(" in <#{r}>")).unwrap_or_default();
    let buttons = |style_all: Option<u64>| -> Vec<Value> {
        [("5 min", "5", 1, "🏃"), ("15 min", "15", 1, "🏃"), ("30 min", "30", 1, "🏃"), ("Can't make it", "out", 2, "😴")]
            .into_iter()
            .map(|(label, v, style, emoji)| {
                json!({ "type": 2, "style": style_all.unwrap_or(style), "emoji": { "name": emoji }, "label": label, "custom_id": format!("late:{day}:{user}:{v}") })
            })
            .collect()
    };
    let mut accent = 0x00fe_e75c;
    let body: Vec<Value> = match row.state.as_str() {
        "arrived" => {
            let mins = match (start_at.filter(|s| *s != 0), row.arrived_at.filter(|a| *a != 0)) {
                #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
                (Some(s), Some(a)) => Some(js_round((a - s) as f64 / 60.0).max(0)),
                _ => None,
            };
            let on_time = matches!((row.eta.filter(|e| *e != 0), row.arrived_at.filter(|a| *a != 0)), (Some(e), Some(a)) if a <= e + 120);
            accent = 0x0057_f287;
            let late = match mins {
                Some(m) if m != 0 => format!(", {m} min late"),
                _ => String::new(),
            };
            let tail = if on_time {
                " (right on their ETA 👏)"
            } else if mins.is_some_and(|m| m != 0 && m >= 20) {
                " 🐢"
            } else {
                ""
            };
            vec![json!({ "type": 10, "content": format!("✅ {} made it{late}{tail}", mention(user)) })]
        }
        "absent" => {
            return json!({ "flags": IS_COMPONENTS_V2, "allowed_mentions": { "parse": [] }, "components": [{ "type": 10, "content": format!("🚪 {} bailed, so game night's off. Roast below 🔥", mention(user)) }] });
        }
        "eta" => {
            let eta = row.eta.map_or_else(|| "null".to_owned(), |e| e.to_string());
            vec![
                json!({ "type": 10, "content": format!("🏃 {} is on the way · ETA <t:{eta}:t> (<t:{eta}:R>)", mention(user)) }),
                // still changeable
                json!({ "type": 1, "components": buttons(Some(2)) }),
            ]
        }
        _ => {
            let g = if game.is_empty() { String::new() } else { format!("**{game}**") };
            vec![
                json!({ "type": 10, "content": format!("⏰ {} we've started {g}{place}. Running late?", mention(user)) }),
                json!({ "type": 1, "components": buttons(None) }),
            ]
        }
    };
    // edits never re-ping; the first post overrides this with a ping for the late person only
    json!({ "flags": IS_COMPONENTS_V2, "allowed_mentions": { "parse": [] }, "components": [{ "type": 17, "accent_color": accent, "components": body }] })
}

/// `Math.round`: halves go up.
#[must_use]
#[allow(clippy::cast_possible_truncation)]
pub fn js_round(x: f64) -> i64 {
    (x + 0.5).floor() as i64
}
