//! A player clicked something (`actOn`): every `gn:<day>:<action>` tap and form, then the settle and
//! the private line about what the tap did (`whatHappened`); running late (`runningLate`,
//! `startMoved`); 🛋️ just hanging out (`hangOut`); 🔁 switching game (`switchGame`).

use std::sync::Arc;

use laravel::db;
use serde_json::json;

use super::store::{answered_key, game_row_key, hangout_key, not_tonight_key, out_lines_key, showed_key};
use super::time::{MIN_TOGETHER, QUICK, clock, close_note, final_call, on_night_day, parse_time_for, quick_pick, time_label, today};
use super::{GameNight, Later, Night, Outcome, Result, SILENT, is_open, mention, reply_to, ts};
use crate::config::allowed_mentions;
use crate::localtime::weekday_of;

/// `Number(value)` for a tap's value: `None` when it isn't a finite number.
fn finite(value: Option<&str>) -> Option<i64> {
    let x = super::render::jsnum(value.unwrap_or(""));
    x.is_finite().then_some(x as i64)
}

/// `spokenName` (lines.ts): how the bot says one of us (a copy until WP8's lines land here).
fn spoken_name(user: &str) -> &'static str {
    match user {
        "306836805825593344" => "Vithis",
        "212567787896307713" => "Koral",
        "747902984003780651" => "Ieva",
        _ => "you there",
    }
}

impl GameNight {
    /// A player clicked something. Slow side effects (events, pings) go through `later` so the
    /// interaction can be answered within Discord's 3 seconds (`actOn`).
    pub async fn act(&self, day: &str, user: &str, action: &str, value: Option<&str>, later: Arc<dyn Later>) -> Result<Outcome> {
        let Some(n) = super::store::night(day).await? else { return Ok(Outcome::say("This poll has vanished 🫥", false)) };
        let ps = self.trio();
        if !ps.iter().any(|p| p == user) {
            return Ok(Outcome::say("This one's for the trio 😅", false));
        }
        if is_open(&n.stage) && self.is_over(day, &n.stage) {
            // close in the background; the reply below already shows the closed card
            let (me, d) = (self.clone(), day.to_owned());
            later.defer(Box::pin(async move { me.close_card(&d, false).await.map(|_| ()) }));
            self.advance(day, &n.stage, "off", None, None, Some(close_note(&n.stage))).await?;
            return Ok(Outcome::say("That poll has closed. Start a new one with **/playtoday** 🎮", true));
        }
        // None: the tap changed something, so the night moves forward if the votes allow it
        let outcome = self.tap(&n, user, action, value, &later).await?;
        if let Some(o) = &outcome
            && !o.settle
        {
            return Ok(outcome.unwrap_or_default());
        }
        self.settle(day, user, later).await?;
        let after = self.night_of(day).await?;
        let notice = match outcome.as_ref().and_then(|o| o.notice.clone()) {
            Some(nt) => Some(nt),
            None => self.what_happened(&n, &after, user, action, value).await?,
        };
        Ok(match outcome {
            Some(o) => o,
            None => Outcome { notice, update: true, ..Outcome::default() },
        })
    }

    #[allow(clippy::too_many_lines)]
    async fn tap(&self, n: &Night, user: &str, action: &str, value: Option<&str>, later: &Arc<dyn Later>) -> Result<Option<Outcome>> {
        let w = self.when();
        let day = n.day.as_str();
        let ps = self.trio();
        let say = |s: &str, update: bool| Ok(Some(Outcome::say(s, update)));
        let off_or_past = || {
            if n.stage == "off" {
                "Game night's off 🫡 Changed your mind? Tap 🔄 Reopen on the card."
            } else {
                "Everyone's answered already, we're past that step 🙂"
            }
        };
        let start_label = || time_label(&w, n.start_at.unwrap_or(0), day);
        match action {
            "yes" | "no" | "maybe" => {
                // an out-of-date panel: say where things stand instead of silently jumping ahead
                if n.stage != "ask" {
                    return say(off_or_past(), true);
                }
                if action == "maybe" && final_call(n) {
                    return say("No more maybes: this is the final call. ✅ In or ✖️ out?", true);
                }
                if action == "yes" {
                    // ✅ a plain yes (a card in the older shape): the old three steps follow, as before
                    self.vote(day, "ask", user, "yes").await?;
                    return Ok(None);
                }
                // a maybe or a no takes back a start you'd picked
                self.vote(day, "ask", user, action).await?;
                self.unvote(day, "time", user).await?;
                self.set_any_time(day, user, false).await?;
                Ok(None)
            }
            "pick" => {
                // ⚡ the one-tap card: a time (or ⚡ Now, or ✅ any time) is a yes, the game shown, free from then
                if n.stage == "off" {
                    return say("Game night's off 🫡 Changed your mind? Tap 🔄 Reopen on the card.", true);
                }
                if n.stage == "set" {
                    return say(&format!("The time's already set: **{}** ⏰", start_label()), true);
                }
                if value == Some("any") {
                    self.commit_yes(n, user).await?;
                    self.unvote(day, "time", user).await?;
                    self.set_any_time(day, user, true).await?;
                    return Ok(None);
                }
                let t = if value == Some("now") { Some(w.now) } else { finite(value) };
                let Some(t) = t else { return Ok(Some(Outcome::ok())) };
                if value != Some("now") && t < w.now + 60 {
                    return say(&format!("**{}** has already passed ⏰ Tap ⚡ Now or a later time.", clock(&w, t)), true);
                }
                if let Some(until) = self.votes(day, "until").await?.get(user).filter(|u| !u.is_empty()).map(super::render::jsnum)
                    && until - (t as f64) < MIN_TOGETHER as f64
                {
                    return say(&format!("You have to leave by **{}**: that start leaves you under an hour.", time_label(&w, until as i64, day)), true);
                }
                self.commit_yes(n, user).await?;
                self.set_any_time(day, user, false).await?;
                self.vote(day, "time", user, &t.to_string()).await?;
                // ⚡ Now is ready now too: a later start can still begin early with everyone ready
                if value == Some("now") {
                    self.vote(day, "ready", user, "yes").await?;
                }
                Ok(None)
            }
            "diffgame" => {
                // 🎮 the game in question: the card shows the games, and the game step's rule settles it
                if n.stage != "ask" && n.stage != "game" {
                    return say(
                        &match n.game.as_deref().filter(|g| !g.is_empty()) {
                            Some(g) => format!("The game's already picked: **{g}** 🎮"),
                            None => "Game night's off 🫡".into(),
                        },
                        true,
                    );
                }
                self.put_setting(&game_row_key(day), &json!(true)).await?;
                say("🎮 Pick the game. Most votes wins.", true)
            }
            "game" => {
                if n.stage != "game" && n.stage != "ask" {
                    return say(
                        &if n.stage == "off" {
                            "Game night's off 🫡".to_owned()
                        } else if let Some(g) = n.game.as_deref().filter(|g| !g.is_empty()) {
                            format!("The game's already picked: **{g}** 🎮")
                        } else {
                            "We're not picking games yet 🙂".to_owned()
                        },
                        true,
                    );
                }
                let Some(value) = value.filter(|v| !v.is_empty()) else { return Ok(Some(Outcome::ok())) };
                // on the one-tap card a game is a yes too (your start stays as it was, or any time)
                if n.stage == "ask" {
                    if !self.votes(day, "ask").await?.is(user, "yes") {
                        self.vote(day, "ask", user, "yes").await?;
                    }
                    if !self.votes(day, "time").await?.get(user).is_some_and(|t| !t.is_empty()) {
                        self.set_any_time(day, user, true).await?;
                    }
                }
                self.vote(day, "game", user, value).await?;
                Ok(None)
            }
            "suggest" => {
                if n.stage != "game" {
                    return say("Game picking is already over for today.", true);
                }
                let Some(name) = self.ports().games.add(value.unwrap_or(""), user).await? else { return say("Give the game a name 🙃", false) };
                self.vote(day, "game", user, &name).await?;
                Ok(None)
            }
            "time" | "custom" | "soon" => self.time_tap(n, user, action, value).await,
            "until" => {
                // 🏁 optional "I have to leave by…"; an empty form clears it
                if n.stage != "time" {
                    return say("Time picking is already over for this night.", true);
                }
                if value.unwrap_or("").trim().is_empty() {
                    self.unvote(day, "until", user).await?;
                    return Ok(None);
                }
                let t = match parse_time_for(&w, value.unwrap_or(""), Some(day)) {
                    Ok(t) => t,
                    Err(e) => return say(&e, false),
                };
                if !on_night_day(&w, day, t) {
                    return say("That time isn't on this game night's day 🤔", false);
                }
                if t < w.now + MIN_TOGETHER {
                    return say(&format!("Leaving by **{}** doesn't leave time to play 😅 Pick a later time, or tap 🚪 I'm out.", clock(&w, t)), false);
                }
                if let Some(start) = self.votes(day, "time").await?.get(user).filter(|s| !s.is_empty()).map(super::render::jsnum)
                    && (t as f64) - start < MIN_TOGETHER as f64
                {
                    return say(
                        &format!(
                            "Your start is **{}**, so a leave-by of **{}** is under an hour of play. Pick an earlier start first, or a later leave-by.",
                            time_label(&w, start as i64, day),
                            time_label(&w, t, day)
                        ),
                        false,
                    );
                }
                self.vote(day, "until", user, &t.to_string()).await?;
                Ok(None)
            }
            "out" => {
                if n.stage == "set" && n.start_at.unwrap_or(0) < w.now - 4 * 3600 {
                    return say("That game night is already history 🕰️", false);
                }
                if n.stage == "off" || n.stage == "ask" {
                    return Ok(Some(Outcome::ok()));
                }
                // all of us or none of us: a bail calls it off for everyone, even after the start
                if self.call_night_off(n, &vec![(user.to_owned(), "out".to_owned())], None).await? {
                    let (me, n2) = (self.clone(), n.clone());
                    later.defer(Box::pin(async move { me.after_bail(&n2).await }));
                }
                Ok(Some(Outcome::ok()))
            }
            "late" => {
                // ⏰ "I'll be late by…" on the locked-in card
                if n.stage != "set" {
                    return say(
                        if n.stage == "off" {
                            "Game night's off, no need to hurry 🫡"
                        } else {
                            "Nothing's locked in yet, so you can't be late 😄 Pick a later time instead."
                        },
                        false,
                    );
                }
                let Some(mins) = finite(value).filter(|m| [5, 15, 30, 60].contains(m)) else { return Ok(Some(Outcome::ok())) };
                Ok(Some(self.running_late(n, user, mins, later).await?))
            }
            "readynow" => {
                // ⚡ on a locked-in night: all three ready and it starts now (a tap counts for READY_FOR)
                if n.stage != "set" {
                    return say(if n.stage == "off" { "Game night's off 🫡" } else { "Nothing's locked in yet: tap ⚡ Now on the card instead 🙂" }, true);
                }
                if n.reminded || n.start_at.unwrap_or(0) <= w.now {
                    return say("It's already on 🎮", true);
                }
                if day != today(&w) {
                    return say(&format!("That night is on {} 🙂", weekday_of(day)), true);
                }
                if self.ready_taps(day).await?.iter().any(|u| u == user) {
                    self.unvote(day, "ready", user).await?;
                    return say("✅ Taken back: you're not marked ready any more.", true);
                }
                self.vote(day, "ready", user, "yes").await?;
                // read again after our own tap, so two last taps at once can't both miss the third
                let ready = self.ready_now(day).await?;
                let waiting: Vec<String> = ps.iter().filter(|p| !ready.contains(p)).cloned().collect();
                if waiting.is_empty() {
                    let (me, n2, u, now) = (self.clone(), n.clone(), user.to_owned(), w.now);
                    later.defer(Box::pin(async move { me.claim_start(&n2, None, Some(now), super::starts::Quiet::Voice, None, &[u]).await.map(|_| ()) }));
                    return say("⚡ Everyone's ready: starting now!", true);
                }
                say(
                    &format!(
                        "⚡ You're ready. When {} {} it too, we start now (your tap counts for 30 min).",
                        waiting.iter().map(|p| mention(p)).collect::<Vec<_>>().join(" & "),
                        if waiting.len() > 1 { "tap" } else { "taps" }
                    ),
                    true,
                )
            }
            "hangout" => {
                self.hang_out(day).await?;
                say("🛋️ Just hanging out, then. The card is back where it was, and I won't start it again just because you're here today.", false)
            }
            "switch" => {
                let Some(game) = value.filter(|v| !v.is_empty() && n.stage == "set") else { return say("Nothing to switch 🙂", true) };
                match self.switch_game(n, game).await {
                    Ok(()) => say(&format!("🔁 Switched to **{game}**."), false),
                    Err(super::ports::RoomError::StillCreating(_)) => say("😵 The room is still being made. Try again in a moment.", true),
                    Err(super::ports::RoomError::Fault(f)) => Err(f),
                }
            }
            "coming" | "comingat" => self.coming(n, user, action, value, later).await,
            "nottonight" => {
                let asked = self.asked_on(day, value.filter(|v| !v.is_empty())).await?;
                if let Some(a) = asked.filter(|a| a != user) {
                    return say(&format!("That one's for {} 🙂", mention(&a)), false);
                }
                if !self.claim_setting(&answered_key(day, user), &json!({ "what": "nottonight" })).await? {
                    return Ok(Some(Outcome { clear: true, ..Outcome::say("You've already answered that one 🙂", false) }));
                }
                // a no without the roast: the two play, and nobody chases you tonight
                self.vote(day, "ask", user, "no").await?;
                let mut said = self.id_list(&not_tonight_key(day)).await?;
                if !said.iter().any(|s| s == user) {
                    said.push(user.to_owned());
                    self.put_setting(&not_tonight_key(day), &json!(said)).await?;
                }
                // the line, the call-off and the card go after the answer, so the tap stays quick (N2:
                // Node posted and called the night off first); a failure is logged by the background
                let (me, d, u, night) = (self.clone(), day.to_owned(), user.to_owned(), n.clone());
                later.defer(Box::pin(async move {
                    let line = me
                        .discord()
                        .create_message(
                            &me.config().game_channel_id,
                            json!({ "content": format!("😴 {} is out tonight.", mention(&u)), "flags": SILENT, "allowed_mentions": { "parse": [] } }),
                        )
                        .await?;
                    let mut lines = me.get_setting(&out_lines_key(&d)).await?.filter(serde_json::Value::is_object).unwrap_or_else(|| json!({}));
                    lines[&u] = json!(line.id);
                    me.put_setting(&out_lines_key(&d), &lines).await?;
                    // the question is closed: the night is off, without a roast
                    if is_open(&night.stage) {
                        me.call_night_off(&night, &Vec::new(), Some(&format!("😴 {} is out tonight.", mention(&u)))).await?;
                    }
                    // the card says it too ("😴 not tonight")
                    me.refresh(&d, None).await
                }));
                Ok(Some(Outcome { notice: Some("😴 Got it. Have a good night.".into()), update: false, clear: true, settle: false }))
            }
            "reopen" => {
                // changed your mind after a cancel? Start that day's poll over (same card, fresh votes)
                if n.stage != "off" {
                    return Ok(Some(Outcome::ok()));
                }
                if day < today(&w).as_str() {
                    return say("That day is over 🕰️ Start a new one with **/playtoday**.", false);
                }
                let now = w.now;
                let r = db::query!(
                    "UPDATE game_nights SET stage = 'ask', stage_at = {now}, game = NULL, start_at = NULL, event_id = NULL, event_end = NULL, reminded = false, note = NULL, conflict = NULL, renudged = NULL, warned = NULL, started_by = {user}, maybes = 0, paused_until = NULL, roast = NULL, roast_due = NULL, roasted_at = NULL, planned_start = NULL WHERE day = {day} AND stage = 'off' RETURNING day"
                )
                .update_returning_all()
                .await?;
                if r.is_empty() {
                    return Ok(Some(Outcome::ok())); // someone else reopened it a moment ago
                }
                self.clear_day(day).await?;
                self.vote(day, "ask", user, "yes").await?;
                let tonight = if day == today(&w) { "tonight".to_owned() } else { format!("on {}", weekday_of(day)) };
                let others: Vec<String> = ps.iter().filter(|p| *p != user).cloned().collect();
                let content = format!("🔄 {} reopened game night. Are you in {tonight}? ⬆️", mention(user));
                let (me, d) = (self.clone(), day.to_owned());
                later.defer(Box::pin(async move { me.nudge(&d, &others, &content, true).await }));
                Ok(None)
            }
            _ => say("That button is from an older version of me. Try **/playtoday** 🤖", false),
        }
    }

    async fn time_tap(&self, n: &Night, user: &str, action: &str, value: Option<&str>) -> Result<Option<Outcome>> {
        let w = self.when();
        let day = n.day.as_str();
        let say = |s: &str, update: bool| Ok(Some(Outcome::say(s, update)));
        // ⌨️ "Other time" on the one-tap card: a yes, the game shown, free from the time typed
        if n.stage == "ask" || n.stage == "game" {
            let t = match action {
                "custom" => match parse_time_for(&w, value.unwrap_or(""), Some(day)) {
                    Ok(t) => Some(t),
                    Err(e) => return say(&e, false),
                },
                "soon" => finite(value).map(|m| quick_pick(&w, m)),
                _ => finite(value),
            };
            let Some(t) = t else { return Ok(Some(Outcome::ok())) };
            if action == "custom" && t < w.now + 60 {
                return say(&format!("**{}** has already passed ⏰ Tap ⚡ Now or a later time.", clock(&w, t)), true);
            }
            self.commit_yes(n, user).await?;
            self.set_any_time(day, user, false).await?;
            self.vote(day, "time", user, &t.to_string()).await?;
            return Ok(None);
        }
        if n.stage != "time" {
            return say(
                &if n.stage == "set" {
                    format!("The time's already set: **{}** ⏰", time_label(&w, n.start_at.unwrap_or(0), day))
                } else if n.stage == "off" {
                    "Game night's off 🫡".to_owned()
                } else {
                    "We're not picking times yet 🙂".to_owned()
                },
                true,
            );
        }
        // ⚡ the quick row is today's only; a quick pick is worked out now and stored like any other
        if action == "soon" && day != today(&w) {
            return say("⚡ The quick picks are for tonight's card. Pick a time below 🙂", true);
        }
        let t = match action {
            "custom" => match parse_time_for(&w, value.unwrap_or(""), Some(day)) {
                Ok(t) => Some(t),
                Err(e) => return say(&e, false),
            },
            "soon" => finite(value).filter(|m| QUICK.contains(m)).map(|m| quick_pick(&w, m)),
            _ => finite(value),
        };
        let Some(t) = t else { return Ok(Some(Outcome::ok())) };
        let v = self.votes(day, "time").await?;
        // clicking your current pick again takes it back (also once it has passed)
        if action == "time" && v.get(user) == Some(t.to_string().as_str()) {
            self.unvote(day, "time", user).await?;
            return Ok(None);
        }
        // someone's pick that has passed can still be joined (it means "from now on"), as can ⚡ Now
        let joining = action == "time" && v.values().any(|c| c == t.to_string());
        if action != "soon" && !joining {
            if !on_night_day(&w, day, t) {
                return say("That time isn't on this game night's day 🤔", true);
            }
            if t < w.now + 60 {
                return say(&format!("**{}** has already passed ⏰ Pick a later time.", clock(&w, t)), true);
            }
        }
        if let Some(until) = self.votes(day, "until").await?.get(user).filter(|u| !u.is_empty()).map(super::render::jsnum)
            && until - (t as f64) < MIN_TOGETHER as f64
        {
            return say(
                &format!(
                    "You said you have to leave by **{}**, so starting at **{}** leaves you under an hour. Change your 🏁 leave-by first if that's moved.",
                    time_label(&w, until as i64, day),
                    time_label(&w, t, day)
                ),
                false,
            );
        }
        self.vote(day, "time", user, &t.to_string()).await?;
        self.set_any_time(day, user, false).await?;
        Ok(None)
    }

    /// "coming?" is for the one who was asked: anyone else's tap changes nothing.
    /// coming:<min>:<who> (0 = on my way), or comingat:<who> with "HH:MM|<who>" from its form.
    async fn coming(&self, n: &Night, user: &str, action: &str, value: Option<&str>, later: &Arc<dyn Later>) -> Result<Option<Outcome>> {
        let w = self.when();
        let day = n.day.as_str();
        let raw = value.unwrap_or(if action == "comingat" { "" } else { "0" });
        let (m, to): (String, Option<String>) = if action == "comingat" {
            (String::new(), raw.split('|').nth(1).map(str::to_owned))
        } else {
            let mut parts = raw.split(':');
            (parts.next().unwrap_or("").to_owned(), parts.next().map(str::to_owned))
        };
        let asked = self.asked_on(day, to.as_deref().filter(|t| !t.is_empty())).await?;
        if let Some(a) = asked.filter(|a| a != user) {
            return Ok(Some(Outcome::say(format!("That one's for {} 🙂", mention(&a)), false)));
        }
        // a full yes with a time, exactly as if picked on the card: now, now + N, or the time typed
        let t = if action == "comingat" {
            let typed = match parse_time_for(&w, raw.split('|').next().unwrap_or(""), Some(day)) {
                Ok(t) => t,
                Err(e) => return Ok(Some(Outcome::say(e, false))),
            };
            if typed < w.now + 60 {
                return Ok(Some(Outcome::say(format!("**{}** has already passed ⏰ Tap 🏃 On my way, or a later time.", clock(&w, typed)), false)));
            }
            typed
        } else {
            w.now + finite(Some(if m.is_empty() { "0" } else { &m })).unwrap_or(0) * 60
        };
        let what = if action == "comingat" { format!("at:{t}") } else { format!("coming:{m}") };
        if !self.claim_setting(&answered_key(day, user), &json!({ "what": what })).await? {
            return Ok(Some(Outcome { clear: true, ..Outcome::say("You've already answered that one 🙂", false) }));
        }
        let open = is_open(&n.stage);
        if open {
            self.commit_yes(n, user).await?;
            self.set_any_time(day, user, false).await?;
            self.vote(day, "time", user, &t.to_string()).await?;
            if t <= w.now {
                self.vote(day, "ready", user, "yes").await?;
            }
        } else if !self.votes(day, "ask").await?.is(user, "yes") {
            self.vote(day, "ask", user, "yes").await?;
        }
        let at = time_label(&w, t, day);
        // the line (and the card) after the answer, so the tap stays quick (N2: Node posted first)
        let line = if t <= w.now { format!("🏃 {} is on the way.", mention(user)) } else { format!("⏰ {}: there by {at}.", mention(user)) };
        let (me, d) = (self.clone(), day.to_owned());
        later.defer(Box::pin(async move {
            me.discord().create_message(&me.config().game_channel_id, json!({ "content": line, "flags": SILENT, "allowed_mentions": { "parse": [] } })).await?;
            if open {
                me.refresh(&d, None).await?;
            }
            Ok(())
        }));
        // a private answer on any stage (never the card); the night settles as from the card
        Ok(Some(Outcome {
            notice: Some(if t <= w.now { "🏃 Told them you're on the way.".into() } else { format!("⏰ Told them: there by {at}.") }),
            update: false,
            clear: true,
            settle: open,
        }))
    }

    /// Who a "coming?" message was for: from its button, or (an older message) the night's one
    /// call (`askedOn`).
    async fn asked_on(&self, day: &str, from_button: Option<&str>) -> Result<Option<String>> {
        if let Some(b) = from_button {
            return Ok(Some(b.to_owned()));
        }
        let like = format!("gn:called:{day}:%");
        let rows = db::query!("SELECT key FROM settings WHERE key LIKE {like}").select().await?;
        if rows.len() != 1 {
            return Ok(None);
        }
        let key: String = rows[0].try_get("key")?;
        Ok(key.rsplit(':').next().map(str::to_owned))
    }

    /// One private line about what a tap did, when the card alone doesn't say it (`whatHappened`).
    async fn what_happened(&self, before: &Night, after: &Night, user: &str, action: &str, value: Option<&str>) -> Result<Option<String>> {
        let w = self.when();
        let ps = self.trio();
        let start = after.start_at.unwrap_or(0);
        if after.stage == "set" && before.stage != "set" && action == "pick" && value == Some("now") && start > w.now + 60 {
            let v = self.votes(&after.day, "time").await?;
            let last: Vec<&String> = ps.iter().filter(|p| *p != user && v.get(p).map(super::render::jsnum) == Some(start as f64)).collect();
            let at = time_label(&w, start, &after.day);
            let who = if last.is_empty() {
                format!("the start is {at}")
            } else {
                format!("{} can from {at}", last.iter().map(|p| spoken_name(p)).collect::<Vec<_>>().join(" and "))
            };
            return Ok(Some(format!("⚡ You're ready now, but {who}, so it's on at {at}. Everyone in voice sooner and it starts on the spot.")));
        }
        if after.stage == "off" && before.stage != "off" {
            let ask = self.votes(&after.day, "ask").await?;
            let noes: Vec<&String> = ps.iter().filter(|p| *p != user && ask.is(p, "no")).collect();
            if noes.is_empty() || ask.is(user, "no") {
                return Ok(None);
            }
            let mine = self.votes(&after.day, "time").await?.get(user).filter(|t| !t.is_empty()).map(super::render::jsnum);
            let in_ = match mine {
                Some(t) => format!("in for {}", time_label(&w, t as i64, &after.day)),
                None => "in".into(),
            };
            return Ok(Some(format!(
                "You were {in_}, but {} said no, so tonight's off.",
                noes.iter().map(|p| spoken_name(p)).collect::<Vec<_>>().join(" and ")
            )));
        }
        Ok(None)
    }

    /// ⏰ Running late (`runningLate`). Before the start the start moves to whoever arrives last;
    /// tapping your delay again takes it back. Once the night has started it's an ETA on your slip.
    async fn running_late(&self, n: &Night, user: &str, mins: i64, later: &Arc<dyn Later>) -> Result<Outcome> {
        let w = self.when();
        let t = w.now;
        let day = n.day.clone();
        let start_at = n.start_at.unwrap_or(0);
        if start_at < t - 3 * 3600 {
            return Ok(Outcome::say("That game night is already history 🕰️", false));
        }
        let att = self.ports().attendances.clone();
        if n.reminded {
            let said = att.declare(&day, user, mins).await?;
            let (me, d) = (self.clone(), day.clone());
            later.defer(Box::pin(async move { me.refresh(&d, None).await })); // "🏃 @a ~17:08" on the card
            return Ok(Outcome::say(said, false));
        }
        let planned = n.planned_start.unwrap_or(start_at);
        let eta = planned + mins * 60;
        let mine = att.etas(&day).await?.into_iter().find(|(u, _)| u == user).map(|(_, e)| e);
        let undo = mine == Some(eta);
        att.expect(&day, user, if undo { None } else { Some(eta) }).await?;
        // one statement over every ETA on record, so two taps at once can't leave the start too early
        let floor = t + 60;
        let moved = db::query!(
            "UPDATE game_nights SET start_at = GREATEST({planned}::bigint, COALESCE((SELECT MAX(eta) FROM night_attendance WHERE day = {day} AND state = 'eta'), 0), {floor}::bigint), planned_start = {planned} WHERE day = {day} AND stage = 'set' AND reminded = false RETURNING start_at"
        )
        .update_returning_all()
        .await?;
        let Some(row) = moved.first() else {
            return Ok(Outcome::say(att.declare(&day, user, mins).await?, false)); // it started a moment ago
        };
        let start: i64 = row.try_get("start_at")?;
        let at = |x: i64| time_label(&w, x, &day);
        if Some(start) != n.start_at {
            let (me, n2, u) = (self.clone(), n.clone(), user.to_owned());
            let m = if undo { None } else { Some(mins) };
            later.defer(Box::pin(async move { me.start_moved(&n2, start, &u, m).await }));
        }
        if undo {
            return Ok(Outcome::say(
                format!("✅ Taken back: you'll be on time.{}", if Some(start) != n.start_at { format!(" Start's back to **{}**.", at(start)) } else { String::new() }),
                true,
            ));
        }
        Ok(Outcome::say(
            if Some(start) != n.start_at {
                format!("⏰ Got it. We wait for you: the start moved to **{}** and the others know.", at(start))
            } else {
                format!("⏰ Got it, you'll be there at **{}**. The start stays at **{}** (someone's even later).", at(eta), at(start))
            },
            true,
        ))
    }

    /// The start moved because someone's late (or isn't any more): the event follows, the others
    /// hear (`startMoved`).
    async fn start_moved(&self, n: &Night, start: i64, user: &str, mins: Option<i64>) -> Result<()> {
        let w = self.when();
        let day = n.day.clone();
        let at = |x: i64| time_label(&w, x, &day);
        if let (Some(ev), Some(end)) = (&n.event_id, n.event_end) {
            // (no end: the event's already over, nothing to move)
            let ev_start = start.max(w.now + 60);
            let ev_end = end.max(ev_start + 15 * 60);
            if let Err(e) = self
                .discord()
                .edit_event(ev, json!({ "scheduled_start_time": crate::clock::iso(ev_start * 1000), "scheduled_end_time": crate::clock::iso(ev_end * 1000) }))
                .await
            {
                self.failed("moving the Discord event", &e.into(), &[&day]);
            }
            db::query!("UPDATE game_nights SET event_end = {ev_end} WHERE day = {day}").update().await?;
        }
        // a leave-by that now leaves under an hour together is worth a heads-up
        let ps = self.trio();
        let until = self.votes(&day, "until").await?;
        let end = until.values().map(super::render::jsnum).fold(None, |m: Option<f64>, x| Some(m.map_or(x, |m| m.min(x))));
        let leavers: Vec<String> = match end {
            Some(e) => ps.iter().filter(|p| until.get(p).map(super::render::jsnum) == Some(e)).cloned().collect(),
            None => Vec::new(),
        };
        let tight = match end {
            Some(e) if e - (start as f64) < MIN_TOGETHER as f64 => format!(
                "\n-# ⚠️ That leaves {} min before {} {} to leave ({}).",
                super::usual::js_round((e - start as f64) / 60.0).max(0),
                leavers.iter().map(|p| mention(p)).collect::<Vec<_>>().join(" & "),
                if leavers.len() > 1 { "have" } else { "has" },
                at(e as i64)
            ),
            _ => String::new(),
        };
        let others: Vec<String> = ps.iter().filter(|p| *p != user).cloned().collect();
        let content = match mins {
            None => format!("✅ {} will be on time after all: we start at **{}** {}{tight}", mention(user), at(start), ts(start, "R")),
            Some(m) => format!(
                "⏰ {} is running {} late, so we start at **{}** {} instead of {}{tight}",
                mention(user),
                if m == 60 { "an hour".to_owned() } else { format!("{m} min") },
                at(start),
                ts(start, "R"),
                at(n.start_at.unwrap_or(0))
            ),
        };
        let mut body = json!({ "content": content, "allowed_mentions": allowed_mentions(&others) });
        if let Some(r) = reply_to(n.message_id.as_deref()) {
            body["message_reference"] = r;
        }
        self.discord().create_message(&self.config().game_channel_id, body).await?;
        // an early-bird card in the Lobby shows the new start
        if let Err(e) = self.ports().spontaneous.night_changed(&day).await {
            self.log_info(&format!("early-bird card after a moved start {}", e.text()));
        }
        Ok(())
    }

    /// 🛋️ "We're just hanging out": the night goes back to where the card was, the room goes, and
    /// showing up doesn't start it again today (`hangOut`).
    async fn hang_out(&self, day: &str) -> Result<()> {
        let record = self.get_setting(&showed_key(day)).await?;
        self.put_setting(&hangout_key(day), &json!(true)).await?;
        if let Some(record) = record {
            let prev = &record["prev"];
            let stage = prev["stage"].as_str().unwrap_or("ask").to_owned();
            let game = prev["game"].as_str().map(str::to_owned);
            let start_at = prev["start_at"].as_i64();
            let note = prev["note"].as_str().map(str::to_owned);
            let stage_at = prev["stage_at"].as_i64();
            db::query!(
                "UPDATE game_nights SET stage = {stage}, game = {game}, start_at = {start_at}, note = {note}, stage_at = {stage_at}, reminded = false WHERE day = {day}"
            )
            .update()
            .await?;
            let key = showed_key(day);
            db::query!("DELETE FROM settings WHERE key = {key}").delete().await?;
            // the "everyone's here, so it's on" line isn't true any more: it says what is
            if let Some(line) = record["line"].as_str()
                && let Err(e) = self
                    .discord()
                    .edit_message(&self.config().game_channel_id, line, json!({ "content": "🛋️ Just hanging out. The card is open again.", "components": [] }))
                    .await
            {
                self.log_info(&format!("hangout line edit {}", super::Fault::from(e).text()));
            }
        }
        let ps = self.trio();
        for r in self.ports().rooms.open_rooms().await?.into_iter().filter(|r| r.day.as_deref() == Some(day)) {
            self.ports().spontaneous.go_back(&r.channel_id, &ps).await?;
        }
        self.refresh(day, None).await
    }

    /// 🔁 The bot guessed the game wrong: switch the night to `game`, room and all (`switchGame`).
    async fn switch_game(&self, n: &Night, game: &str) -> std::result::Result<(), super::ports::RoomError> {
        let day = n.day.clone();
        let old: Vec<super::ports::Room> = self.ports().rooms.open_rooms().await?.into_iter().filter(|r| r.day.as_deref() == Some(day.as_str())).collect();
        db::query!("UPDATE game_nights SET game = {game} WHERE day = {day}").update().await?;
        if n.reminded {
            let emoji = self.emoji_for(game).await?;
            let room = self.ports().rooms.open_room(game, Some(&emoji), Some(&day), false).await?;
            for p in self.trio() {
                let at = self.ports().rooms.voice_channel(&p).await.unwrap_or(None);
                if at.is_some_and(|a| old.iter().any(|r| r.channel_id == a))
                    && let Err(e) = self.discord().move_member(&p, Some(&room.channel_id)).await
                {
                    self.log_info(&format!("switch move {p} {}", super::Fault::from(e).text()));
                }
            }
        }
        self.refresh(&day, None).await?;
        Ok(())
    }
}
