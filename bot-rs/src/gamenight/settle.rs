//! Moving the night forward when the votes allow it (`settle`, `settleStep`), the 🤔 hold, locking
//! in (`lockIn`: the event, then one "it's on" ping), starting on the spot (`startNow`), the Discord
//! event (`createEvent`), and a step that closes on its own (`closeStep`).

use std::sync::Arc;

use laravel::db;
use serde_json::json;

use super::flow::whole;
use super::store::with_group_key;
use super::time::{Who, awake_time, fit, stamp, tally, today};
use super::{GameNight, HOLDS, Later, Night, Result, SILENT, mention, reply_to, ts};
use crate::config::allowed_mentions;

impl GameNight {
    /// Moves the night forward if the votes allow it; one tap can answer every step (`settle`).
    /// The claims and what they hand on run to the end.
    pub(crate) async fn settle(&self, day: &str, actor: &str, later: Arc<dyn Later>) -> Result<()> {
        let me = self.clone();
        let (d, a) = (day.to_owned(), actor.to_owned());
        whole(async move {
            for _ in 0..3 {
                let before = me.night_of(&d).await?.stage;
                me.settle_step(&d, &a, &later).await?;
                let after = me.night_of(&d).await?.stage;
                if after == before || after == "set" || after == "off" {
                    return Ok(());
                }
            }
            Ok(())
        })
        .await
    }

    async fn settle_step(&self, day: &str, actor: &str, later: &Arc<dyn Later>) -> Result<()> {
        let n = self.night_of(day).await?;
        let ps = self.trio();
        match n.stage.as_str() {
            "ask" => {
                let v = self.votes(day, "ask").await?;
                if ps.iter().all(|p| v.is(p, "yes")) && self.advance(day, "ask", "game", None, None, None).await? {
                    // only ask what nobody has answered yet
                    let g = self.votes(day, "game").await?;
                    if !ps.iter().all(|p| g.has(p)) {
                        let (me, d, ps) = (self.clone(), day.to_owned(), ps.clone());
                        later.defer(Box::pin(async move { me.nudge(&d, &ps, "✅ Everyone's in! What are we playing? ⬆️", true).await }));
                    }
                } else if ps.iter().all(|p| v.has(p)) && ps.iter().any(|p| v.is(p, "no")) {
                    // everyone answered and somebody said no (a maybe can't save it): the roasts
                    let who: Who = ps.iter().filter(|p| v.is(p, "no")).map(|p| (p.clone(), "no".to_owned())).collect();
                    if self.call_night_off(&n, &who, None).await? {
                        let (me, d) = (self.clone(), day.to_owned());
                        later.defer(Box::pin(async move { me.post_roast(&d).await.map(|_| ()) }));
                    }
                } else if ps.iter().all(|p| v.has(p)) && n.paused_until.is_none() && (n.maybes as usize) < HOLDS.len() {
                    let unsure: Vec<String> = ps.iter().filter(|p| v.is(p, "maybe")).cloned().collect();
                    self.hold(&n, &unsure, later).await?;
                }
            }
            "game" => {
                // nothing is decided until everyone's voted (or the deadline calls it off)
                let v = self.votes(day, "game").await?;
                if !ps.iter().all(|p| v.has(p)) {
                    return Ok(());
                }
                let counts = tally(&ps, &v);
                let top = counts.iter().map(|(_, c)| *c).max().unwrap_or(0);
                let tied: Vec<&String> = counts.iter().filter(|(_, c)| *c == top).map(|(g, _)| g).collect();
                if tied.len() == 1 {
                    let winner = tied[0].clone();
                    if self.advance(day, "game", "time", Some(&winner), None, None).await? {
                        let tv = self.votes(day, "time").await?;
                        let any = self.any_time(day).await?;
                        if !ps.iter().all(|p| tv.has(p) || any.contains(p)) {
                            let emoji = self.emoji_for(&winner).await?;
                            let content = format!("🗳️ Everyone's voted: {emoji} **{winner}** it is! When can you start? ⬆️");
                            let (me, d, ps) = (self.clone(), day.to_owned(), ps.clone());
                            later.defer(Box::pin(async move { me.nudge(&d, &ps, &content, true).await }));
                        }
                    }
                } else {
                    // a split: revealed (everyone's voted), open for a re-vote; one ping per night
                    let claimed = db::query!(
                        "UPDATE game_nights SET renudged = 'split' WHERE day = {day} AND stage = 'game' AND (renudged IS NULL OR renudged <> 'split') RETURNING day"
                    )
                    .update_returning_all()
                    .await?;
                    if !claimed.is_empty() {
                        let (me, d, ps) = (self.clone(), day.to_owned(), ps.clone());
                        later.defer(Box::pin(async move {
                            me.nudge(&d, &ps, "🔁 Split vote! Everyone picked something different. Talk it out and re-vote until two of you agree ⬆️", true).await
                        }));
                    }
                }
            }
            "time" => {
                // picks that have all passed (everyone on ⚡ Now, say) mean: start now
                let t = self.now();
                // ✅ "any time" goes with whatever the others pick
                let any = self.any_time(day).await?;
                let pickers: Vec<String> = ps.iter().filter(|p| !any.contains(p)).cloned().collect();
                if pickers.is_empty() {
                    return Ok(());
                }
                let f = fit(&pickers, &self.votes(day, "time").await?, &self.votes(day, "until").await?, t);
                if !f.ready {
                    return Ok(());
                }
                if let Some(c) = &f.conflict {
                    // ping the people involved once per distinct clash (not on every click)
                    let key = format!("{}@{}/{}", c.leaver, c.leave_by, c.late_from);
                    let claimed = db::query!(
                        "UPDATE game_nights SET conflict = {key} WHERE day = {day} AND (conflict IS NULL OR conflict <> {key}) RETURNING day"
                    )
                    .update_returning_all()
                    .await?;
                    let mut who: Vec<String> = Vec::new();
                    for p in std::iter::once(&c.leaver).chain(c.late.iter()) {
                        if !who.contains(p) {
                            who.push(p.clone());
                        }
                    }
                    who.retain(|p| p != actor);
                    if !claimed.is_empty() && !who.is_empty() {
                        let (me, d) = (self.clone(), day.to_owned());
                        later.defer(Box::pin(async move { me.nudge(&d, &who, "⚠️ The times don't fit together yet. Take a look ⬆️", true).await }));
                    }
                    return Ok(());
                }
                let start = f.start.unwrap_or(t);
                if self.advance(day, "time", "set", None, Some(start), None).await? {
                    let (me, d, a) = (self.clone(), day.to_owned(), actor.to_owned());
                    if start <= t {
                        later.defer(Box::pin(async move { me.start_now(&d, Some(&a)).await }));
                    } else {
                        later.defer(Box::pin(async move { me.lock_in(&d, Some(&a)).await }));
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Everyone's answered, nobody said no, someone isn't sure: on hold, once per round (`hold`).
    async fn hold(&self, n: &Night, unsure: &[String], later: &Arc<dyn Later>) -> Result<()> {
        let w = self.when();
        let until = awake_time(&w, w.now + HOLDS[n.maybes as usize]);
        let (day, maybes, next) = (n.day.clone(), n.maybes, n.maybes + 1);
        let claimed = db::query!(
            "UPDATE game_nights SET maybes = {next}, paused_until = {until} WHERE day = {day} AND stage = 'ask' AND paused_until IS NULL AND maybes = {maybes} RETURNING day"
        )
        .update_returning_all()
        .await?;
        if claimed.is_empty() {
            return Ok(());
        }
        // one line, led by whoever isn't sure; nobody is pinged (the unsure get theirs when it's up)
        let content = format!(
            "🤔 {} {} sure yet, so tonight is on hold until {} ({}). Then I'll ask again ⬆️",
            unsure.iter().map(|u| mention(u)).collect::<Vec<_>>().join(" & "),
            if unsure.len() > 1 { "aren't" } else { "isn't" },
            stamp(&w, until),
            ts(until, "R")
        );
        let me = self.clone();
        later.defer(Box::pin(async move { me.nudge(&day, &[], &content, true).await }));
        Ok(())
    }

    /// The night is set: the Discord event and one ping (`lockIn`; event → id → ping, whole).
    pub(crate) async fn lock_in(&self, day: &str, actor: Option<&str>) -> Result<()> {
        let me = self.clone();
        let (d, a) = (day.to_owned(), actor.map(str::to_owned));
        whole(async move { me.lock_in_once(&d, a.as_deref()).await }).await
    }

    async fn lock_in_once(&self, day: &str, actor: Option<&str>) -> Result<()> {
        let n = self.night_of(day).await?;
        let ps = self.trio();
        self.clear_nudge(&n).await?;
        self.create_event(&n).await?;
        let is_today = day == today(&self.when());
        // not whoever's tap locked it, nor anyone already sitting in voice (they're there)
        let here = self.in_voice_now();
        let ping: Vec<String> = ps.iter().filter(|p| Some(p.as_str()) != actor && !here.contains(p)).cloned().collect();
        let group = self.id_list(&with_group_key(day)).await?;
        let group_line = if group.is_empty() {
            String::new()
        } else {
            format!(
                "\n-# {} didn't pick, so {} with the group. Late? The 🏃 buttons on the card move the start.",
                names(&group),
                if group.len() > 1 { "they go" } else { "goes" }
            )
        };
        let game = n.game.clone().unwrap_or_default();
        let start = n.start_at.unwrap_or(0);
        let content = format!(
            "🎉 {}it's on! {} **{game}** {} {} ({}){group_line}",
            if ping.is_empty() { String::new() } else { format!("{} ", ping.iter().map(|p| mention(p)).collect::<Vec<_>>().join(" ")) },
            self.emoji_for(&game).await?,
            if is_today { "at" } else { "on" },
            ts(start, if is_today { "t" } else { "f" }),
            ts(start, "R")
        );
        let mut body = json!({ "content": content, "allowed_mentions": if ping.is_empty() { json!({ "parse": [] }) } else { allowed_mentions(&ping) } });
        if ping.is_empty() {
            body["flags"] = json!(SILENT);
        }
        if let Some(r) = reply_to(n.message_id.as_deref()) {
            body["message_reference"] = r;
        }
        self.discord().create_message(&self.config().game_channel_id, body).await?;
        Ok(())
    }

    /// ⚡ Locked in with a start that is now: no "it's on" ping, the night just starts (`startNow`).
    pub(crate) async fn start_now(&self, day: &str, actor: Option<&str>) -> Result<()> {
        let me = self.clone();
        let (d, a) = (day.to_owned(), actor.map(str::to_owned));
        whole(async move {
            me.clear_nudge(&me.night_of(&d).await?).await?;
            me.create_event(&me.night_of(&d).await?).await?;
            let skip: Vec<String> = a.into_iter().collect();
            me.claim_start(&me.night_of(&d).await?, None, None, super::starts::Quiet::Voice, None, &skip).await?;
            Ok(())
        })
        .await
    }

    /// The night's Discord event; a failure is reported and the night goes on without one
    /// (`createEvent`).
    pub(crate) async fn create_event(&self, n: &Night) -> Result<()> {
        let day = n.day.clone();
        let made = async {
            let start = n.start_at.unwrap_or(0) * 1000;
            let until: Vec<i64> = self.votes(&day, "until").await?.values().filter_map(super::time::num).collect();
            let end = until.iter().min().map_or(start + 3 * 3_600_000, |m| m * 1000);
            let ev_start = start.max(self.inner.clock.now_ms() + 60_000);
            let ev_end = end.max(ev_start + 15 * 60_000);
            let game = n.game.clone().unwrap_or_default();
            let ev = self
                .discord()
                .create_event(json!({
                    "name": format!("{} {game}", self.emoji_for(&game).await?),
                    "description": format!("Terrible Trio game night: {game}. Planned by Klodas Vandamas."),
                    "privacy_level": 2,
                    "entity_type": 3,
                    "entity_metadata": { "location": "Terrible Trio 🔊" },
                    "scheduled_start_time": crate::clock::iso(ev_start),
                    "scheduled_end_time": crate::clock::iso(ev_end),
                }))
                .await?;
            let (id, end_sec) = (ev.id, ev_end.div_euclid(1000));
            db::query!("UPDATE game_nights SET event_id = {id}, event_end = {end_sec} WHERE day = {day}").update().await?;
            self.refresh(&day, None).await?;
            Ok::<(), super::Fault>(())
        }
        .await;
        if let Err(e) = made {
            // the night still happens; the card just has no event link
            self.failed("creating the Discord event", &e, &[&n.day]);
        }
        Ok(())
    }

    /// ✋ A step that has had STEP_WAIT with someone's pick closes with the picks it has: the game
    /// with most votes (a tie: the first picked), or the latest start among those who picked
    /// (`closeStep`). Whoever didn't pick goes with the group. True when it closed.
    pub(crate) async fn close_step(&self, n: &Night, missing: &[String]) -> Result<bool> {
        let w = self.when();
        let day = n.day.clone();
        if n.stage == "game" {
            let rows = db::query!(
                "SELECT choice, count(*)::int AS n FROM game_night_votes WHERE day = {day} AND stage = 'game' GROUP BY choice ORDER BY n DESC, min(voted_at)"
            )
            .select()
            .await?;
            let Some(first) = rows.first() else { return Ok(false) };
            let choice: String = first.try_get("choice")?;
            if !self.advance(&day, "game", "time", Some(&choice), None, None).await? {
                return Ok(false);
            }
            self.put_setting(&with_group_key(&day), &json!(missing)).await?;
            self.refresh(&day, None).await?;
            return Ok(true);
        }
        if n.stage != "time" {
            return Ok(false);
        }
        let v = self.votes(&day, "time").await?;
        let pickers = v.users();
        if pickers.is_empty() {
            return Ok(false);
        }
        let f = fit(&pickers, &v, &self.votes(&day, "until").await?, w.now);
        let Some(start) = f.start.filter(|_| f.conflict.is_none()) else { return Ok(false) };
        if !self.advance(&day, "time", "set", None, Some(start), None).await? {
            return Ok(false);
        }
        self.put_setting(&with_group_key(&day), &json!(missing)).await?;
        self.refresh(&day, None).await?;
        if start <= w.now { self.start_now(&day, None).await? } else { self.lock_in(&day, None).await? }
        Ok(true)
    }
}

/// "<@a>, <@b> and <@c>" (`names`, spontaneous.ts: WP6's; a copy until it lands).
#[must_use]
pub fn names(users: &[String]) -> String {
    let m: Vec<String> = users.iter().map(|u| mention(u)).collect();
    match m.len() {
        0 => String::new(),
        1 => m[0].clone(),
        n => format!("{} and {}", m[..n - 1].join(", "), m[n - 1]),
    }
}
