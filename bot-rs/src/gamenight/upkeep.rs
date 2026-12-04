//! Every minute (gamenight.ts `maintainAll`, `maintainNight`, `settleCards`): finished cards become
//! records, open cards stay fresh, holds resume, deadlines call nights off (and roast), last calls
//! and reminders go out once, steps close on their own, and a start the timer missed is caught up.
//! Also `wipeNight` (testing and maintenance).

use laravel::db;
use serde_json::{Map, Value, json};

use super::store::{Bind, nights_where, settled_key};
use super::time::{deadline_of, local_of, today};
use super::{GameNight, Night, RENUDGE_AFTER, Result, STEP_WAIT, WARN_BEFORE};
use crate::localtime::weekday_of;

/// `Math.round` of minutes left, as JS.
fn mins_left(deadline: i64, t: i64) -> i64 {
    super::usual::js_round((deadline - t) as f64 / 60.0).max(1)
}

impl GameNight {
    /// Each card whose night is over is re-rendered once, into its finished record
    /// (`settleCards`).
    pub async fn settle_cards(&self) -> Result<Vec<String>> {
        let t = self.now();
        let cards = nights_where("stage IN ('set', 'off') AND message_id IS NOT NULL", Vec::new()).await?;
        let mut done = Vec::new();
        for n in cards {
            if self.get_setting(&settled_key(&n.day)).await?.is_some_and(|v| super::render::truthy(&v)) {
                continue;
            }
            if !self.night_over(&n, t).await? {
                continue;
            }
            self.refresh(&n.day, None).await?;
            self.put_setting(&settled_key(&n.day), &json!({ "at": t })).await?;
            done.push(n.day);
        }
        Ok(done)
    }

    /// The minute's game-night upkeep (`maintainAll`); what it did, by name.
    pub async fn maintain(&self) -> Result<Map<String, Value>> {
        use tracing::Instrument as _;
        self.maintain_all().instrument(tracing::info_span!("GameNight.maintain")).await
    }

    async fn maintain_all(&self) -> Result<Map<String, Value>> {
        let w = self.when();
        let t = w.now;
        let mut done = Map::new();
        let open = nights_where(
            "day >= $1 AND stage IN ('ask', 'game', 'time') AND message_id IS NOT NULL",
            vec![Bind::Text(today(&w))],
        )
        .await?;
        // 🗄️ a card must not outlive its night: settled once (an edit, so nobody is notified)
        match self.settle_cards().await {
            Ok(s) if !s.is_empty() => {
                done.insert("settled".into(), json!(s));
            }
            Ok(_) => {}
            Err(e) => self.failed("settling finished game-night cards", &e, &[]),
        }
        // reminders wait for daytime: nobody gets pinged about a poll between midnight and 09:00
        let awake = local_of(&w, w.now).hour >= 9;
        for n in open {
            // one night's trouble (say, a card deleted by hand) must not hold up the others
            if let Err(e) = self.maintain_night(&n, t, awake, &mut done).await {
                self.failed("game-night upkeep", &e, &[&n.day]);
                done.insert(format!("failed {}", n.day), json!(e.text().chars().take(120).collect::<String>()));
            }
        }
        // a start the timer missed (say, the bot was restarting at that moment): catch up within 30 min
        let due = nights_where("stage = 'set' AND reminded = false AND start_at <= $1", vec![Bind::Int(t)]).await?;
        for n in due {
            if n.start_at.unwrap_or(0) >= t - 1800 && self.claim_start(&n, None, None, super::starts::Quiet::Room, None, &[]).await? {
                done.insert("reminded".into(), json!(n.day));
            }
        }
        // ⚔️ everyone's here early: the minute sees it too (WP6's showing up; the claim makes it once)
        if let Some(started) = self.ports().hooks.early_birds(self).await? {
            done.insert("early".into(), json!(started));
        }
        Ok(done)
    }

    async fn maintain_night(&self, n: &Night, t: i64, awake: bool, done: &mut Map<String, Value>) -> Result<()> {
        let w = self.when();
        let day = n.day.clone();
        // drop start times that just passed (every 15 min is plenty; the tick runs every minute)
        if n.stage == "time" && local_of(&w, w.now).minute % 15 == 0 {
            self.refresh(&day, None).await?;
        }
        if n.stage == "ask" && n.paused_until.is_some() {
            // 🤔 on hold: no deadline meanwhile. When it's up, the unsure answer again
            if t >= n.paused_until.unwrap_or(0) && self.resume_night(n).await? {
                done.insert(format!("resumed {day}"), json!(true));
            }
            return Ok(());
        }
        let (who, missing) = self.culprits(n).await?;
        let deadline = deadline_of(&w, n);
        let ps = self.trio();
        // everyone voted for a game but it's split: the clock still runs, for all three
        let split = n.stage == "game" && missing.is_empty();
        if split && t >= deadline {
            if self.call_night_off(n, &Vec::new(), Some("🤷 We couldn't agree on a game in time. Maybe tomorrow 🫡")).await? {
                self.refresh(&day, None).await?;
                done.insert(format!("split ran out {day}"), json!(true));
            }
            return Ok(());
        }
        if split && awake && t >= deadline - WARN_BEFORE && n.warned.as_deref() != Some(n.stage.as_str()) {
            let me = self.clone();
            let (n2, ps2) = (n.clone(), ps.clone());
            let warned = super::flow::whole(async move {
                if me.claim_flag(&n2, "warned").await? {
                    let left = mins_left(deadline, t);
                    me.nudge(&n2.day, &ps2, &format!("⏳ Still split: {left} min for two of you to agree on a game, or the night's off ⬆️"), true).await?;
                    return Ok(true);
                }
                Ok(false)
            })
            .await?;
            if warned {
                done.insert(format!("warned {day}"), json!("split"));
            }
            return Ok(());
        }
        if !missing.is_empty() && t >= deadline {
            // 🔥 time's up: the votes come out, the night's off, and whoever sank it gets roasted
            if self.call_night_off(n, &who, None).await? {
                self.refresh(&day, None).await?;
                self.post_roast(&day).await?;
                done.insert(format!("called off {day}"), super::time::who_json(&who));
            }
            return Ok(());
        }
        // ✋ a game or time step closes on its own once it has had a fair while and someone has picked
        if (n.stage == "game" || n.stage == "time") && !missing.is_empty() && t - n.stage_at.unwrap_or(t) >= STEP_WAIT && self.close_step(n, &missing).await? {
            done.insert(format!("closed {} {day}", n.stage), json!(missing));
            return Ok(());
        }
        // the game and time steps send no reminders of their own (a yes is enough); only the first question does
        if n.stage == "ask" && awake && !missing.is_empty() && t >= deadline - WARN_BEFORE && n.warned.as_deref() != Some(n.stage.as_str()) {
            let me = self.clone();
            let (n2, m2) = (n.clone(), missing.clone());
            let warned = super::flow::whole(async move {
                if me.claim_flag(&n2, "warned").await? {
                    let left = mins_left(deadline, t);
                    me.chase(&n2.day, &m2, &format!("⏳ Last call: {left} min to vote, or game night's off and you get roasted 🔥 ⬆️")).await?;
                    return Ok(true);
                }
                Ok(false)
            })
            .await?;
            if warned {
                done.insert(format!("warned {day}"), json!(missing));
            }
            return Ok(());
        }
        if n.stage == "ask" && awake && !missing.is_empty() && n.renudged.as_deref() != Some(n.stage.as_str()) && t - n.stage_at.unwrap_or(t) >= RENUDGE_AFTER {
            let me = self.clone();
            let (n2, m2) = (n.clone(), missing.clone());
            let tonight = if day == today(&w) { "tonight".to_owned() } else { format!("on {}", weekday_of(&day)) };
            let renudged = super::flow::whole(async move {
                if me.claim_flag(&n2, "renudged").await? {
                    // (only the first question gets here; Node's table has the other two)
                    me.chase(&n2.day, &m2, &format!("⏳ still waiting on you: are you in {tonight}? ⬆️")).await?;
                    return Ok(true);
                }
                Ok(false)
            })
            .await?;
            if renudged {
                done.insert(format!("renudged {day}"), json!(missing));
            }
        }
        Ok(())
    }

    /// Claim `warned` or `renudged` for the night's stage (once a stage).
    async fn claim_flag(&self, n: &Night, column: &str) -> Result<bool> {
        let (day, stage) = (n.day.clone(), n.stage.clone());
        let rows = match column {
            "warned" => db::query!(
                "UPDATE game_nights SET warned = {stage} WHERE day = {day} AND stage = {stage} AND (warned IS NULL OR warned <> {stage}) RETURNING day"
            )
            .update_returning_all()
            .await?,
            _ => db::query!(
                "UPDATE game_nights SET renudged = {stage} WHERE day = {day} AND stage = {stage} AND (renudged IS NULL OR renudged <> {stage}) RETURNING day"
            )
            .update_returning_all()
            .await?,
        };
        Ok(!rows.is_empty())
    }

    /// Testing/maintenance: wipe a day's night (card, nudge, event, votes) (`wipeNight`).
    pub async fn wipe_night(&self, day: &str) -> Result<Value> {
        let Some(n) = super::store::night(day).await? else { return Ok(json!({ "reset": false })) };
        if let Some(m) = &n.message_id {
            let _ = self.discord().delete_message(&self.config().game_channel_id, m).await;
        }
        self.clear_nudge(&n).await?;
        if let Some(ev) = &n.event_id {
            let _ = self.discord().delete_event(ev).await;
        }
        let d = day.to_owned();
        db::transaction(async |tx| {
            db::query!(tx, "DELETE FROM game_night_votes WHERE day = {d}").delete().await?;
            db::query!(tx, "DELETE FROM night_attendance WHERE day = {d}").delete().await?;
            db::query!(tx, "DELETE FROM game_nights WHERE day = {d}").delete().await?;
            Ok(())
        })
        .await?;
        Ok(json!({ "reset": true }))
    }
}
