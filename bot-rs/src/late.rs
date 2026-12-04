//! Port of `late.ts`. Running late. Once a locked-in night has started (its room is open), every
//! minute, and the moment anyone joins the Lobby (live.ts), we check where each player is:
//!   in the room      → they're here (a late slip, if any, becomes "✅ made it, 12 min late 🐢")
//!   in the Lobby     → pulled into the room, once
//!   anywhere else    → 10 min after start they get one late slip: "Running late?" with 🏃 ETA
//!                      buttons and 😴 can't make it
//! "Can't make it" calls the whole night off: we play all together or not at all. Someone who said
//! they'd be late and still isn't here 10 min after their ETA gets a slip like everyone else.

use std::sync::Arc;

use laravel::db;
use serde_json::{Map, Value, json};

use crate::config::{allowed_mentions, players};
use crate::attendance::slip_for;
use crate::gamenight::ports::{Attendance, Changes};
use crate::gamenight::{GameNight, Result, reply_to};

/// A row as WP4's slip renders it.
fn wp4(a: Attendance) -> crate::attendance::Attendance {
    crate::attendance::Attendance { day: a.day, user_id: a.user_id, state: a.state, eta: a.eta, message_id: a.message_id, arrived_at: a.arrived_at, roast: a.roast }
}

/// Grace before a late slip.
const LATE_AFTER: i64 = 10 * 60;
/// Stop watching this long after the start.
const WATCH_FOR: i64 = 3 * 3600;

/// A started night, the fields the watch reads.
#[derive(Clone, Debug)]
struct Night {
    day: String,
    game: Option<String>,
    start_at: i64,
    message_id: Option<String>,
    stage_at: Option<i64>,
}

/// `LateSlips`.
#[derive(Clone)]
pub struct LateSlips {
    gn: GameNight,
}

/// What a watch did: `arrived`, `moved`, `slipped`, each with who (`done`).
type Done = Map<String, Value>;

fn note(done: &mut Done, k: &str, v: &str) {
    match done.get_mut(k).and_then(Value::as_array_mut) {
        Some(list) => list.push(json!(v)),
        None => {
            done.insert(k.to_owned(), json!([v]));
        }
    }
}

impl LateSlips {
    #[must_use]
    pub fn new(gn: GameNight) -> Self {
        Self { gn }
    }

    #[allow(clippy::too_many_lines)]
    async fn watch_player(&self, n: &Night, room_id: &str, p: &str, t: i64, done: &mut Done, grace_until: i64) -> Result<()> {
        let gn = &self.gn;
        let config = gn.config().clone();
        let att = gn.ports().attendances.clone();
        let game = n.game.clone().unwrap_or_default();
        // ⏳ inside the grace of a night that began on the spot: arriving isn't arriving late
        let in_grace = t < grace_until;
        let arrived_at = if in_grace { n.start_at } else { t };
        let channel = match gn.ports().rooms.voice_channel(p).await {
            Ok(c) => c,
            Err(e) => {
                gn.log_info(&format!("late: voice lookup failed {p} {}", e.text()));
                return Ok(()); // never act on a guess
            }
        };
        let row = att.get(&n.day, p).await?;
        let update_slip = |r: Attendance| {
            let (config, discord, day, p, game, start) = (config.clone(), gn.inner_discord(), n.day.clone(), p.to_owned(), game.clone(), n.start_at);
            async move {
                if let Some(m) = r.message_id.clone() {
                    let _ = discord.edit_message(&config.game_channel_id, &m, slip_for(&day, &p, &wp4(r), &game, Some(start), None)).await;
                }
            }
        };
        let arrive = Changes { state: Some("arrived".into()), arrived_at: Some(Some(arrived_at)), ..Changes::default() };
        let mins_late = (t - n.start_at).div_euclid(60);

        if channel.as_deref() == Some(room_id) {
            // here (even if they'd said they couldn't make it: plans change, nice surprise)
            if row.as_ref().is_some_and(|r| r.state == "arrived") {
                return Ok(());
            }
            update_slip(att.put(&n.day, p, arrive).await?).await;
            note(done, "arrived", p);
            // 🔊 a spoken welcome for the latecomer (queued; nothing here waits on it)
            if !in_grace {
                gn.ports().bot_voice.latecomer(room_id, p, mins_late).await?;
            }
            // their "🏃 ~20:45" comes off the card
            if row.as_ref().is_some_and(|r| r.state == "eta") {
                let _ = gn.refresh(&n.day, None).await;
            }
            return Ok(());
        }
        if row.as_ref().is_some_and(|r| r.state == "absent") {
            return Ok(());
        }
        if channel.as_deref() == Some(config.lobby_channel_id.as_str()) && !row.as_ref().is_some_and(|r| r.state == "arrived") {
            // late arrival waiting in the Lobby: bring them in (once; arrived means we never move again)
            gn.inner_discord().move_member(p, Some(room_id)).await?;
            update_slip(att.put(&n.day, p, arrive).await?).await;
            note(done, "moved", p);
            if !in_grace {
                gn.ports().bot_voice.latecomer(room_id, p, mins_late).await?;
            }
            if row.as_ref().is_some_and(|r| r.state == "eta") {
                let _ = gn.refresh(&n.day, None).await;
            }
            return Ok(());
        }
        // said ahead they'd be late, and 10 min past that ETA they're still not here
        let overdue = row.as_ref().is_some_and(|r| r.state == "eta" && r.message_id.is_none() && t - r.eta.unwrap_or(0).max(n.start_at) >= LATE_AFTER);
        if in_grace || !((row.is_none() && t - n.start_at >= LATE_AFTER) || overdue) {
            return Ok(());
        }
        // not here, not in the Lobby, no word from them: one late slip. Claim the row first so two
        // overlapping runs can't both post one; claim → slip → its id is never cut short
        let me = self.clone();
        let (n2, room, p2) = (n.clone(), room_id.to_owned(), p.to_owned());
        let slipped = crate::gamenight::flow::whole(async move { me.slip(&n2, &room, &p2, row).await }).await?;
        if slipped {
            note(done, "slipped", p);
        }
        Ok(())
    }

    async fn slip(&self, n: &Night, room_id: &str, p: &str, row: Option<Attendance>) -> Result<bool> {
        let gn = &self.gn;
        let day = n.day.clone();
        let claim = match &row {
            Some(_) => db::query!(
                "UPDATE night_attendance SET state = 'late', eta = NULL WHERE day = {day} AND user_id = {p} AND state = 'eta' AND message_id IS NULL RETURNING day"
            )
            .update_returning_all()
            .await?,
            None => db::query!("INSERT INTO night_attendance (day, user_id, state) VALUES ({day}, {p}, 'late') ON CONFLICT DO NOTHING RETURNING day")
                .update_returning_all()
                .await?,
        };
        if claim.is_empty() {
            return Ok(false);
        }
        let fresh = Attendance { day: day.clone(), user_id: p.to_owned(), state: "late".into(), ..Attendance::default() };
        let posted = async {
            let mut body = slip_for(&day, p, &wp4(fresh), n.game.as_deref().unwrap_or(""), Some(n.start_at), Some(room_id));
            body["allowed_mentions"] = allowed_mentions(&[p.to_owned()]);
            if let Some(r) = reply_to(n.message_id.as_deref()) {
                body["message_reference"] = r;
            }
            let msg = gn.inner_discord().create_message(&gn.config().game_channel_id, body).await?;
            let id = msg.id;
            db::query!("UPDATE night_attendance SET message_id = {id} WHERE day = {day} AND user_id = {p}").update().await?;
            Ok::<(), crate::gamenight::Fault>(())
        }
        .await;
        if let Err(e) = posted {
            // release the claim so the next minute can try again
            match &row {
                Some(r) => {
                    gn.ports().attendances.put(&day, p, Changes { state: Some("eta".into()), eta: Some(r.eta), ..Changes::default() }).await?;
                }
                None => {
                    db::query!("DELETE FROM night_attendance WHERE day = {day} AND user_id = {p} AND message_id IS NULL AND state = 'late'").delete().await?;
                }
            }
            return Err(e);
        }
        Ok(true)
    }

    /// Every minute (and on Lobby joins): handle everyone for every night that's under way
    /// (`watch`).
    pub async fn watch(&self) -> Result<Done> {
        let gn = &self.gn;
        let t = gn.now();
        let since = t - WATCH_FOR;
        let rows = db::query!(
            "SELECT day, game, start_at, message_id, stage_at FROM game_nights WHERE stage = 'set' AND reminded = true AND start_at <= {t} AND start_at > {since}"
        )
        .select()
        .await?;
        let mut done = Done::new();
        for r in &rows {
            let n = Night {
                day: r.try_get("day")?,
                game: r.try_get("game")?,
                start_at: r.try_get::<Option<i64>>("start_at")?.unwrap_or(0),
                message_id: r.try_get("message_id")?,
                stage_at: r.try_get("stage_at")?,
            };
            let day = n.day.clone();
            let room = db::query!("SELECT channel_id FROM rooms WHERE day = {day} AND archived_at IS NULL AND channel_id NOT LIKE 'pending:%'").select().await?;
            let Some(room) = room.first() else { continue };
            let room_id: String = room.try_get("channel_id")?;
            let key = format!("gn:grace:{day}");
            let saved = crate::settings::get(&key).await?;
            // no grace saved: the night's own times say it: locked and started within 10 min of each
            // other means it began on the spot
            let derived = match n.stage_at {
                Some(locked) if n.start_at - locked < 600 => n.start_at + 600,
                _ => 0,
            };
            let saved_until = saved.as_ref().and_then(|v| v.get("until")).and_then(Value::as_f64).unwrap_or(0.0) as i64;
            let grace_until = saved_until.max(derived);
            for p in players(gn.config()) {
                // one player's trouble (a failed move or post) must not hold up the others
                if let Err(e) = self.watch_player(&n, &room_id, &p, t, &mut done, grace_until).await {
                    gn.failed("latecomer upkeep", &e, &[&day, &p]);
                }
            }
        }
        Ok(done)
    }

    /// A late slip button: `late:<day>:<user>:<5|15|30|out>`. Only the late person can answer it
    /// (`act`); what to tell them.
    pub async fn act(&self, day: &str, owner: &str, clicker: &str, choice: &str) -> Result<Option<String>> {
        let gn = &self.gn;
        if clicker != owner {
            return Ok(Some("That's not your late slip 😄".into()));
        }
        let att = gn.ports().attendances.clone();
        let Some(row) = att.get(day, owner).await? else { return Ok(Some("That slip has expired 🫥".into())) };
        let night = db::query!("SELECT stage FROM game_nights WHERE day = {day}").select().await?;
        let stage: Option<String> = night.first().map(|r| r.try_get("stage")).transpose()?;
        if stage.as_deref() != Some("set") {
            return Ok(Some("Game night's off, no need to hurry 🫡".into()));
        }
        if row.state == "arrived" {
            return Ok(Some("You're already here 👋".into()));
        }
        if choice == "out" {
            // all of us or none of us: the night's off (this also retires every slip, this one included)
            att.put(day, owner, Changes { state: Some("absent".into()), ..Changes::default() }).await?;
            gn.bail_from_slip(day, owner).await?;
            return Ok(None);
        }
        // an ETA: 5, 15 or 30 minutes from now
        let mins = crate::gamenight::render::jsnum(choice);
        if ![5.0, 15.0, 30.0].contains(&mins) {
            return Ok(Some("🤷".into()));
        }
        let eta = gn.now() + mins as i64 * 60;
        att.put(day, owner, Changes { state: Some("eta".into()), eta: Some(Some(eta)), ..Changes::default() }).await?;
        Ok(None)
    }
}

impl From<Arc<GameNight>> for LateSlips {
    fn from(g: Arc<GameNight>) -> Self {
        Self::new((*g).clone())
    }
}
