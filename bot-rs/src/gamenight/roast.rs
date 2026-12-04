//! 🔥 Bails and roasts (gamenight.ts): after a bail (`afterBail`, `bailOn`), the roast posted once
//! (`postRoastOf`, `dueRoastsNow`), and a 🤔 hold that's up (`resumeNight`).

use laravel::db;
use serde_json::json;

use super::store::{roast_msg_key, was_maybe_key};
use super::time::{blame, deadline_of, final_call, stamp, today, who_of};
use super::{GameNight, Night, Result, reply_to};
use crate::config::allowed_mentions;
use crate::localtime::weekday_of;

impl GameNight {
    /// Someone bailed: ends the night's Discord event (deleted if it hadn't started, marked ended
    /// if it had), retires everyone's late slips, and posts the roast (`afterBail`).
    pub(crate) async fn after_bail(&self, n: &Night) -> Result<()> {
        if let Some(ev) = &n.event_id {
            let live = n.reminded || n.start_at.is_some_and(|s| s <= self.now());
            let _ = if live { self.discord().edit_event(ev, json!({ "status": 3 })).await.map(|_| ()) } else { self.discord().delete_event(ev).await };
        }
        if let Err(e) = self.ports().attendances.retire_slips(&n.day).await {
            self.failed("tidying the late slips", &e, &[&n.day]);
        }
        self.post_roast(&n.day).await?;
        Ok(())
    }

    /// A late slip's 😴: same as 🚪, the whole night is off (`bailOn`).
    pub async fn bail_from_slip(&self, day: &str, user: &str) -> Result<bool> {
        let Some(n) = super::store::night(day).await? else { return Ok(false) };
        if n.stage != "set" {
            return Ok(false);
        }
        if !self.call_night_off(&n, &vec![(user.to_owned(), "out".to_owned())], None).await? {
            return Ok(false);
        }
        self.refresh(day, None).await?;
        self.after_bail(&n).await?;
        Ok(true)
    }

    /// Post a night's roast if it's due, exactly once: claimed in the database first; a failed post
    /// gives the claim back (`postRoastOf`).
    pub async fn post_roast(&self, day: &str) -> Result<bool> {
        let me = self.clone();
        let d = day.to_owned();
        super::flow::whole(async move { me.post_roast_once(&d).await }).await
    }

    async fn post_roast_once(&self, day: &str) -> Result<bool> {
        let w = self.when();
        let now = w.now;
        let claimed = super::store::nights_returning(
            "UPDATE game_nights SET roasted_at = $1 WHERE day = $2 AND stage = 'off' AND roast IS NOT NULL AND roasted_at IS NULL AND roast_due <= $1",
            vec![super::store::Bind::Int(now), super::store::Bind::Text(day.to_owned())],
        )
        .await?;
        let Some(n) = claimed.into_iter().next() else { return Ok(false) };
        let Some(roast) = n.roast.clone() else { return Ok(false) };
        let ps = self.trio();
        let who = who_of(Some(&roast));
        let culprits: Vec<String> = who.iter().map(|(u, _)| u.clone()).collect();
        let is_today = n.day == today(&w);
        let whose = if is_today { "tonight's".to_owned() } else { format!("{}'s", weekday_of(&n.day)) };
        let posted = async {
            let what = match (roast.get("stage").and_then(|s| s.as_str()), &n.game) {
                (Some("set"), Some(game)) if !game.is_empty() => format!(
                    "{} {game} {}",
                    self.emoji_for(game).await?,
                    if is_today { "tonight".to_owned() } else { format!("on {}", weekday_of(&n.day)) }
                ),
                _ => format!("{whose} game night"),
            };
            let head = if culprits.len() >= ps.len() && ps.iter().all(|p| who.iter().any(|(u, _)| u == p)) {
                format!("🔥 **Nobody's in, so {what} is off**")
            } else {
                let mut cs = what.chars();
                let upper = cs.next().map(|c| c.to_uppercase().collect::<String>() + cs.as_str()).unwrap_or_default();
                format!("🔥 **{upper} is off** · {}", blame(&who))
            };
            let content = format!("{head}\n> {}", self.ports().roasts.next(&culprits).await?);
            let mut body = json!({
                "content": content,
                // everyone hears it's off; the culprits are named in it
                "allowed_mentions": allowed_mentions(&ps),
            });
            if let Some(r) = reply_to(n.message_id.as_deref()) {
                body["message_reference"] = r;
            }
            let m = self.discord().create_message(&self.config().game_channel_id, body).await?;
            self.put_setting(&roast_msg_key(day), &json!({ "id": m.id, "content": content })).await?;
            Ok::<(), super::Fault>(())
        }
        .await;
        if let Err(e) = posted {
            // the next minute retries
            db::query!("UPDATE game_nights SET roasted_at = NULL WHERE day = {day}").update().await?;
            return Err(e);
        }
        Ok(true)
    }

    /// Every minute: roasts that were held for the morning (`dueRoastsNow`).
    pub async fn due_roasts(&self) -> Result<Vec<String>> {
        let now = self.now();
        let due = db::query!("SELECT day FROM game_nights WHERE stage = 'off' AND roast IS NOT NULL AND roasted_at IS NULL AND roast_due <= {now}")
            .select()
            .await?;
        let mut posted = Vec::new();
        for r in due {
            let day: String = r.try_get("day")?;
            if self.post_roast(&day).await? {
                posted.push(day);
            }
        }
        Ok(posted)
    }

    /// A hold is up: the maybes are cleared and those players asked again, with an hour to answer
    /// (`resumeNight`; the claim → the card → the ping, whole).
    pub(crate) async fn resume_night(&self, n: &Night) -> Result<bool> {
        let me = self.clone();
        let n = n.clone();
        super::flow::whole(async move { me.resume_once(&n).await }).await
    }

    async fn resume_once(&self, n: &Night) -> Result<bool> {
        let ps = self.trio();
        let now = self.now();
        let day = n.day.clone();
        let paused = n.paused_until.unwrap_or(0);
        let gone: Option<Vec<String>> = db::transaction(async |tx| {
            let claimed = db::query!(
                tx,
                "UPDATE game_nights SET paused_until = NULL, stage_at = {now}, warned = NULL, renudged = NULL WHERE day = {day} AND stage = 'ask' AND paused_until = {paused} RETURNING day"
            )
            .update_returning_all()
            .await?;
            if claimed.is_empty() {
                return Ok(None);
            }
            let rows = db::query!(tx, "DELETE FROM game_night_votes WHERE day = {day} AND stage = 'ask' AND choice = 'maybe' RETURNING user_id")
                .update_returning_all()
                .await?;
            let mut users = Vec::new();
            for r in rows {
                users.push(r.try_get::<String>("user_id")?);
            }
            Ok(Some(users))
        })
        .await?;
        let Some(gone) = gone else { return Ok(false) };
        // in player order, like every other ping (the delete returns rows in any order)
        let unsure: Vec<String> = ps.iter().filter(|p| gone.contains(p)).cloned().collect();
        if unsure.is_empty() {
            // nobody left to ask (they answered meanwhile): no "decision time" to nobody
            self.refresh(&day, None).await?;
            return Ok(true);
        }
        let mut was = self.id_list(&was_maybe_key(&day)).await?;
        for u in &unsure {
            if !was.contains(u) {
                was.push(u.clone());
            }
        }
        self.put_setting(&was_maybe_key(&day), &json!(was)).await?;
        self.refresh(&day, None).await?;
        let w = self.when();
        let fresh = self.night_of(&day).await?;
        let by = stamp(&w, deadline_of(&w, &fresh));
        let tonight = if day == today(&w) { "tonight".to_owned() } else { format!("on {}", weekday_of(&day)) };
        let content = if final_call(&fresh) {
            format!("⏰ Final call: are you in {tonight}? It's ✅ or ✖️ now, no more maybes. Answer by {by} ⬆️")
        } else {
            format!("⏰ Decision time: are you in {tonight}? Still not sure? 🤔 Maybe once more gives you 1 more hour. Answer by {by} ⬆️")
        };
        self.nudge(&day, &unsure, &content, true).await?;
        Ok(true)
    }
}
