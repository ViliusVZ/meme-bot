//! The start (gamenight.ts "the start"): the nights due soon (`upcoming`), the exact timer
//! (`startAt`, through WP2's [`Starts`] hook), the once-only claim (`claimStart`) and the start
//! itself (`startReminder`: the room, the moves, the event going live, the ping).

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use laravel::db;
use serde_json::{Value, json};

use super::settle::names;
use super::store::{Bind, grace_key, nights_where, showed_key};
use super::time::time_label;
use super::{GameNight, Night, ROOM_EARLY, Result, SILENT, mention, reply_to};
use crate::alerts::Problem;
use crate::config::allowed_mentions;
use crate::scheduler::{StandDown, Starts, Upcoming};

/// Who a start leaves out of its ping (`Quiet`): `Room`, whoever is in the night's room already;
/// `Voice`, whoever is in voice at all (the ⚡ starts).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quiet {
    Room,
    Voice,
}

/// 🎧 A start of our own making (showing up, WP6): its silent line, and its buttons (`StartLine`).
#[derive(Clone, Debug)]
pub struct StartLine {
    pub head: String,
    pub components: Value,
}

impl GameNight {
    /// Locked-in nights starting after now and by `until` that haven't started yet (`upcoming`).
    pub async fn upcoming(&self, until: i64) -> Result<Vec<Night>> {
        let now = self.now();
        Ok(nights_where("stage = 'set' AND reminded = false AND start_at > $1 AND start_at <= $2", vec![Bind::Int(now), Bind::Int(until)]).await?)
    }

    /// Sleep until the moment on the clock (epoch ms) (`sleepUntil`).
    async fn sleep_until(&self, ms: i64) {
        let now = self.inner.clock.now_ms();
        self.inner.clock.sleep(Duration::from_millis(u64::try_from((ms - now).max(0)).unwrap_or(0))).await;
    }

    /// Wait until just before the night's start, then run it on the dot, unless it was cancelled or
    /// moved meanwhile (`startAt`). `stop` ends the wait early.
    pub async fn start_at(&self, n: &Night, stop: StandDown) -> Result<bool> {
        use tracing::Instrument as _;
        let span = tracing::info_span!("GameNight.startOnTime", day = n.day.as_str(), game = n.game.as_deref().unwrap_or(""));
        self.start_at_untraced(n, stop).instrument(span).await
    }

    async fn start_at_untraced(&self, n: &Night, stop: StandDown) -> Result<bool> {
        let at = (n.start_at.unwrap_or(0) - ROOM_EARLY) * 1000;
        tokio::select! {
            () = self.sleep_until(at) => {}
            () = stop.requested() => return Ok(false),
        }
        let Some(fresh) = super::store::night(&n.day).await? else { return Ok(false) };
        if fresh.stage != "set" || fresh.start_at != n.start_at {
            return Ok(false);
        }
        let at = fresh.start_at.map(|s| s * 1000);
        self.claim_start(&fresh, at, None, Quiet::Room, None, &[]).await
    }

    /// Claim the start (once, whoever gets there first), then run it; a failure releases the claim
    /// (`claimStart`). From the claim on it isn't cut short. `early`: everyone's here early, so the
    /// start moves to then in the same statement as the claim.
    pub(crate) async fn claim_start(&self, n: &Night, at: Option<i64>, early: Option<i64>, quiet: Quiet, line: Option<StartLine>, skip: &[String]) -> Result<bool> {
        let me = self.clone();
        let (n, skip) = (n.clone(), skip.to_vec());
        super::flow::whole(async move { me.claim_start_once(&n, at, early, quiet, line, &skip).await }).await
    }

    async fn claim_start_once(&self, n: &Night, at: Option<i64>, early: Option<i64>, quiet: Quiet, line: Option<StartLine>, skip: &[String]) -> Result<bool> {
        let day = n.day.clone();
        let planned = n.start_at.unwrap_or(0);
        let claimed = match early {
            None => db::query!("UPDATE game_nights SET reminded = true WHERE day = {day} AND stage = 'set' AND reminded = false AND start_at = {planned} RETURNING day")
                .update_returning_all()
                .await?,
            Some(e) => db::query!(
                "UPDATE game_nights SET reminded = true, start_at = {e} WHERE day = {day} AND stage = 'set' AND reminded = false AND start_at = {planned} RETURNING day"
            )
            .update_returning_all()
            .await?,
        };
        if claimed.is_empty() {
            return Ok(false);
        }
        // ⏳ a night that began on the spot (early, or within 10 min of being locked): nobody is late for 10 min
        let started_at = early.unwrap_or(planned);
        if early.is_some() || started_at - n.stage_at.unwrap_or(0) < 600 {
            self.put_setting(&grace_key(&day), &json!({ "until": started_at + 600 })).await?;
        }
        let mut shown = n.clone();
        if let Some(e) = early {
            shown.start_at = Some(e);
        }
        let was = early.map(|_| planned);
        if let Err(e) = self.start_reminder(&shown, at, was, quiet, line, skip).await {
            // the ping didn't go out: release the claim so the next minute tries again
            self.failed(if early.is_none() { "the start ping" } else { "the early start" }, &e, &[&day]);
            match early {
                None => db::query!("UPDATE game_nights SET reminded = false WHERE day = {day}").update().await?,
                Some(_) => db::query!("UPDATE game_nights SET reminded = false, start_at = {planned} WHERE day = {day}").update().await?,
            };
            return Ok(false);
        }
        // the ping is out: from here on a failure is reported and the claim stays
        if let Err(e) = self.refresh(&day, None).await {
            self.log_info(&format!("card refresh at start {}", e.text()));
        }
        // a night counts as played once it actually starts
        let game = n.game.clone().unwrap_or_default();
        if let Err(e) = db::query!("UPDATE games SET plays = plays + 1 WHERE name = {game}::citext").update().await {
            self.failed("counting the night as played", &e.into(), &[&day]);
        }
        // already playing it unplanned today? Then that session is this night now, counted once
        if let Err(e) = self.ports().spontaneous.absorb(&day, &game).await {
            self.failed("merging the unplanned session into the night", &e, &[&day]);
        }
        // an early-bird card still up in the Lobby goes
        if let Err(e) = self.ports().spontaneous.night_changed(&day).await {
            self.log_info(&format!("early-bird card at start {}", e.text()));
        }
        Ok(true)
    }

    /// It's time: open the room, then (at `at`, epoch ms) move the Lobby in, make the event live and
    /// ping whoever isn't in the room yet (`startReminder`).
    async fn start_reminder(&self, n: &Night, at: Option<i64>, was: Option<i64>, quiet: Quiet, line: Option<StartLine>, skip: &[String]) -> Result<()> {
        let channel = self.config().game_channel_id.clone();
        let ps = self.trio();
        let game = n.game.clone().unwrap_or_default();
        let emoji = self.emoji_for(&game).await?;
        // open the game's voice room and bring the Lobby along; the ping still goes out if this fails
        let mut place = "Hop in 🔊".to_owned();
        let mut already: Vec<String> = Vec::new();
        let room = match self.ports().rooms.open_room(&game, Some(&emoji), Some(&n.day), false).await {
            Ok(r) => Some(r),
            Err(e) => {
                self.failed("opening the game room", &e.into(), &[&n.day]);
                None
            }
        };
        if let Some(ms) = at {
            self.sleep_until(ms).await;
        }
        // external events don't go live on their own (made live alongside the moves; forked
        // "immediately" in Node, so its PATCH goes out first: polled first here)
        let live = async {
            if let Some(ev) = &n.event_id
                && let Err(e) = self.discord().edit_event(ev, json!({ "status": 2 })).await
            {
                self.log_info(&format!("event start {}", super::Fault::from(e).text()));
            }
        };
        let gathered = async {
            match &room {
                Some(r) => Some(self.ports().rooms.bring_in(&r.channel_id).await),
                None => None,
            }
        };
        let ((), gathered) = tokio::join!(live, gathered);
        let mut moved: Vec<String> = Vec::new();
        if let Some(r) = &room {
            match gathered {
                Some(Ok((m, a))) => {
                    moved = m;
                    already = a;
                }
                Some(Err(e)) => self.failed("moving people from the Lobby", &e, &[&n.day]),
                None => {}
            }
            // everyone in the room counts as arrived, on the second
            let here: Vec<String> = ps.iter().filter(|p| moved.contains(p) || already.contains(p)).cloned().collect();
            self.ports().attendances.mark_arrived(&n.day, &here).await?;
            place = format!(
                "Room: <#{}>{}",
                r.channel_id,
                if moved.is_empty() { String::new() } else { format!(" (moved {} from the Lobby)", moved.iter().map(|m| mention(m)).collect::<Vec<_>>().join(" ")) }
            );
        }
        let reference = reply_to(n.message_id.as_deref());
        let to_room = room.as_ref().map_or(String::new(), |r| format!(" → <#{}>", r.channel_id));
        let w = self.when();
        let ready = quiet == Quiet::Voice && was.is_some(); // ⚡ all three tapped Ready now
        // in voice: in the room, or in the Lobby and just moved in
        let there: Vec<String> = if quiet == Quiet::Voice { ps.iter().filter(|p| already.contains(p) || moved.contains(p)).cloned().collect() } else { already.clone() };
        // who isn't there yet is named; pinged, unless their own tap just started it
        let missing: Vec<String> = ps.iter().filter(|p| !there.contains(p)).cloned().collect();
        let pinged: Vec<String> = missing.iter().filter(|p| !skip.contains(p)).cloned().collect();
        let with_ref = |mut body: Value| {
            if let Some(r) = &reference {
                body["message_reference"] = r.clone();
            }
            body
        };
        let started = |me: &GameNight| {
            let (me, room, day, game) = (me.clone(), room.clone(), n.day.clone(), game.clone());
            async move {
                // 🔊 the room is open, people are in, the line is out: now the bot may say it
                if let Some(r) = room {
                    me.ports().bot_voice.night_started(&day, &r.channel_id, &game).await?;
                }
                Ok::<(), super::Fault>(())
            }
        };
        if let Some(line) = line {
            // 🎧 they showed up: one silent line, pinging nobody, with the undo
            let m = self
                .discord()
                .create_message(
                    &channel,
                    with_ref(json!({ "content": format!("{}{to_room}", line.head), "flags": SILENT, "allowed_mentions": { "parse": [] }, "components": line.components })),
                )
                .await?;
            // remembered, so "just hanging out" can take the line back
            if let Some(mut record) = self.get_setting(&showed_key(&n.day)).await? {
                record["line"] = json!(m.id);
                self.put_setting(&showed_key(&n.day), &record).await?;
            }
            if let Some(r) = room.as_ref().filter(|_| !moved.is_empty()) {
                self.ports().spontaneous.note(&r.channel_id, "🎧 Everyone's here, so I brought you over.", &moved).await?;
            }
            return started(self).await;
        }
        if (was.is_some() && !ready) || missing.is_empty() {
            // ⚔️ everyone's here: one silent line, pinging nobody
            let content = if ready {
                format!("{emoji} Everyone's ready, so **{game}** is on now (was {}){to_room}", time_label(&w, was.unwrap_or(0), &n.day))
            } else if let Some(was) = was {
                format!("{emoji} Everyone's here early, so **{game}** is on now (was {}){to_room}", time_label(&w, was, &n.day))
            } else {
                format!("{emoji} Everyone's here, so **{game}** is on{to_room}")
            };
            self.discord()
                .create_message(&channel, with_ref(json!({ "content": content, "flags": SILENT, "allowed_mentions": { "parse": [] } })))
                .await?;
            let note = if ready {
                "Everyone's ready".to_owned()
            } else if was.is_some() {
                "Everyone's here early".to_owned()
            } else {
                format!("**{game}** is on")
            };
            if let Some(r) = room.as_ref().filter(|_| !moved.is_empty()) {
                self.ports().spontaneous.note(&r.channel_id, &format!("{emoji} {note}, so I brought you over."), &moved).await?;
            }
            return started(self).await;
        }
        let missing_line = missing.iter().map(|m| mention(m)).collect::<Vec<_>>().join(" ");
        let head = if ready {
            format!("⏰ {missing_line} {emoji} Everyone's ready, so **{game}** is on now (was {})!", time_label(&w, was.unwrap_or(0), &n.day))
        } else {
            format!("⏰ {missing_line} {emoji} **{game}** starts now!")
        };
        let content = if there.is_empty() {
            format!("{head} {place}")
        } else {
            format!(
                "{head} {} {} already in{to_room}{}",
                names(&there),
                if there.len() == 1 { "is" } else { "are" },
                if quiet == Quiet::Room && !moved.is_empty() {
                    format!(" (moved {} from the Lobby)", moved.iter().map(|m| mention(m)).collect::<Vec<_>>().join(" "))
                } else {
                    String::new()
                }
            )
        };
        let mut body = json!({ "content": content, "allowed_mentions": if pinged.is_empty() { json!({ "parse": [] }) } else { allowed_mentions(&pinged) } });
        if pinged.is_empty() {
            body["flags"] = json!(SILENT);
        }
        self.discord().create_message(&channel, with_ref(body)).await?;
        started(self).await
    }

    /// Starts due by `until`: each waits for its own second, and one start's failure doesn't cut
    /// the others short (`startsDue`).
    pub async fn starts_due(&self, until: i64) -> Result<Vec<String>> {
        let due = self.upcoming(until).await?;
        let mut handles = Vec::new();
        for n in due {
            let me = self.clone();
            handles.push(laravel::task::spawn(crate::config::Overrides::current().scope(async move {
                let ok = me.start_at(&n, StandDown::never()).await;
                (n.day, ok)
            })));
        }
        let mut started = Vec::new();
        let mut failed = None;
        for h in handles {
            match h.await {
                Ok((day, Ok(true))) => started.push(day),
                Ok((_, Ok(false))) => {}
                Ok((_, Err(e))) => {
                    failed.get_or_insert(e);
                }
                Err(e) => {
                    failed.get_or_insert(super::Fault::Other(Problem::text(format!("start panicked: {e}"))));
                }
            }
        }
        match failed {
            Some(e) => Err(e),
            None => Ok(started),
        }
    }
}

/// Game night's half of the exact starts, for WP2's clock.
pub struct NightStarts(pub GameNight);

#[async_trait]
impl Starts for NightStarts {
    async fn upcoming(&self, until: i64) -> std::result::Result<Vec<Upcoming>, Problem> {
        let nights = self.0.upcoming(until).await.map_err(Problem::from)?;
        Ok(nights
            .into_iter()
            .map(|n| Upcoming { day: n.day, start_at: n.start_at.unwrap_or(0), game: n.game.unwrap_or_default() })
            .collect())
    }

    async fn start_on_time(&self, night: Upcoming, stand_down: StandDown) -> std::result::Result<bool, Problem> {
        // the clock hands over what it read; the claim compares against the database's row
        let Some(n) = super::store::night(&night.day).await.map_err(|e| Problem::from(super::Fault::from(e)))? else { return Ok(false) };
        if n.start_at != Some(night.start_at) {
            return Ok(false);
        }
        self.0.start_at(&n, stand_down).await.map_err(Problem::from)
    }
}

impl From<Arc<GameNight>> for NightStarts {
    fn from(g: Arc<GameNight>) -> Self {
        Self((*g).clone())
    }
}
