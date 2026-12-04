//! Rendering (gamenight.ts "rendering"): the card in each stage, the finished record, the private
//! copy (`yourVote` on top, the card's buttons below), the plan picker and the modals. Every text,
//! emoji, space and button (order, style, custom id) is Node's.

use laravel::db;
use serde_json::{Value, json};

use super::store::{game_row_key, in_voice_key, showed_key};
use super::time::{
    MIN_TOGETHER, QUICK, Votes, When, clock, deadline_of, final_call, fit, stamp, time_label, time_options_for, today,
};
use super::{GameNight, HOLDS, Night, Result, color, mention, ts};
use crate::discord::{EPHEMERAL, IS_COMPONENTS_V2};
use crate::localtime::{calendar, weekday_of};

/// A text display (`text`).
#[must_use]
pub fn text(content: &str) -> Value {
    json!({ "type": 10, "content": content })
}

/// An action row (`row`).
#[must_use]
pub fn row(components: Vec<Value>) -> Value {
    json!({ "type": 1, "components": components })
}

/// A button (`button`): the emoji only when there is one.
#[must_use]
pub fn button(style: u8, emoji: Option<&str>, label: &str, custom_id: &str) -> Value {
    let mut b = json!({ "type": 2, "style": style, "label": label, "custom_id": custom_id });
    if let Some(e) = emoji {
        b["emoji"] = json!({ "name": e });
    }
    b
}

/// Buttons in rows of five (`rows`).
#[must_use]
pub fn rows(buttons: Vec<Value>) -> Vec<Value> {
    buttons.chunks(5).map(|c| row(c.to_vec())).collect()
}

fn joined(users: &[String], sep: &str) -> String {
    users.iter().map(|u| mention(u)).collect::<Vec<_>>().join(sep)
}

/// `Math.round` of a seconds-to-minutes division, halves up as JS.
fn round_div(a: i64, b: i64) -> i64 {
    super::usual::js_round(a as f64 / b as f64)
}

/// The day's date as Discord shows it (`ts(Date.parse(day + "T12:00:00Z"), "D")`).
fn date_of(day: &str) -> String {
    ts(crate::clock::parse_ms(&format!("{day}T12:00:00Z")).div_euclid(1000), "D")
}

impl GameNight {
    /// The card. With a `viewer` it's their private copy: their picks highlighted, plus `notice`
    /// (what just happened) on top. Without one it's the public card everyone sees (`renderCard`).
    pub async fn render_card(&self, day: &str, viewer: Option<&str>, notice: Option<&str>) -> Result<Value> {
        let w = self.when();
        let n = self.night_of(day).await?;
        let ps = self.trio();
        let me: Option<String> = viewer.filter(|v| ps.iter().any(|p| p == v)).map(str::to_owned);
        let date = date_of(day);
        let id = |action: &str| format!("gn:{day}:{action}");
        let out = button(2, Some("🚪"), "I'm out", &id("out"));
        let starter = match &n.started_by {
            Some(by) => format!(" · {} by {}", if day > today(&w).as_str() { "planned" } else { "started" }, mention(by)),
            None => String::new(),
        };
        let deadline = deadline_of(&w, &n);
        let is_today = day == today(&w);
        let closes = format!(
            "-# ⏳ Vote by {} ({}). No vote by then = night's off and you get roasted 🔥",
            ts(deadline, if is_today { "t" } else { "f" }),
            ts(deadline, "R")
        );
        let mut body: Vec<Value> = match n.stage.as_str() {
            "ask" => self.ask_body(&w, &n, &ps, me.as_deref(), &date, &starter, deadline, &closes).await?,
            "game" => {
                let v = self.votes(day, "game").await?;
                let list = self.ports().games.list(25).await?;
                // everyone's voted and we're still here: it's split, so the picks are out and you re-vote
                let split = ps.iter().all(|p| v.has(p));
                let picks = if split { self.game_votes_line(day).await? } else { None };
                let mut b = vec![
                    text(&format!(
                        "## 🕹️ What are we playing? · {date}\n{}",
                        if split { "### 🔁 Split vote! Re-vote until two of you agree".to_owned() } else { format!("✅ All {} are in!", ps.len()) }
                    )),
                    text(&if split {
                        format!("🗳️ {}", picks.unwrap_or_else(|| "null".into()))
                    } else {
                        ps.iter().map(|p| format!("{} {}", if v.has(p) { "🗳️" } else { "⏳" }, mention(p))).collect::<Vec<_>>().join("　")
                    }),
                    text(&if split {
                        format!(
                            "-# Everyone picked something different. Talk it out, then pick again: two of you on the same game and it's settled.\n{}",
                            closes.replacen("No vote by then = night's off and you get roasted 🔥", "Still split by then = night's off", 1)
                        )
                    } else {
                        format!("-# 🤫 Votes stay secret until everyone's voted · then most votes wins · a split means a re-vote\n{closes}")
                    }),
                ];
                // a dropdown needs at least one option; with an empty game list, suggesting is the way in
                if list.is_empty() {
                    b.push(text("*The game list is empty. ➕ Suggest one!*"));
                } else {
                    let mine = me.as_deref().and_then(|m| v.get(m)).map(str::to_lowercase);
                    let options: Vec<Value> = list
                        .iter()
                        .map(|g| {
                            let mut o = json!({
                                "label": g.name,
                                "value": g.name,
                                "emoji": { "name": g.emoji.clone().unwrap_or_else(|| "🎮".into()) },
                            });
                            if g.plays != 0 {
                                o["description"] = json!(format!("Played {}×", g.plays));
                            }
                            // your vote shows as picked
                            o["default"] = json!(mine.as_deref() == Some(g.name.to_lowercase().as_str()));
                            o
                        })
                        .collect();
                    b.push(row(vec![json!({
                        "type": 3,
                        "custom_id": id("game"),
                        "placeholder": if split { "🔁 Change your pick…" } else { "🎯 Pick a game…" },
                        "options": options,
                    })]));
                }
                b.push(row(vec![button(1, Some("➕"), "Suggest a game", &id("suggest")), out.clone()]));
                b
            }
            "time" => self.time_body(&w, &n, &ps, me.as_deref(), &date, &closes, &out).await?,
            "set" => self.set_body(&w, &n, &ps, me.as_deref(), &date).await?,
            _ => {
                let mut b = vec![text(&format!("## 😴 No game night · {date}")), text(n.note.as_deref().unwrap_or("Maybe tomorrow 🫡"))];
                b.extend(self.reveal_off(day).await?);
                // still today (or a planned day ahead): let anyone who changed their mind start it over
                if day >= today(&w).as_str() {
                    b.push(row(vec![button(2, Some("🔄"), "Changed our minds? Reopen", &id("reopen"))]));
                }
                b
            }
        };
        // 🎧 who's in voice right now, so whoever looks at the card knows someone's waiting
        if me.is_none() && is_today && !(n.stage == "set" && n.reminded) {
            // (as the showing-up check last saw it, on every voice change: the same picture it acts on)
            let here = self.id_list(&in_voice_key(day)).await?;
            if !here.is_empty() {
                body.push(text(&format!("-# 🎧 In voice now: {}", joined(&here, " "))));
            }
        }
        if let Some(me) = &me {
            // your private panel: just your answer and the buttons to change it
            let controls: Vec<Value> = body.into_iter().filter(|c| c["type"] == 1).collect();
            let mut b = Vec::new();
            if let Some(nt) = notice.filter(|s| !s.is_empty()) {
                b.push(text(nt));
            }
            b.push(text(&self.your_vote(&n, me).await?));
            b.extend(controls);
            b.push(text("-# Tap to change your answer."));
            body = b;
        }
        Ok(json!({
            "flags": IS_COMPONENTS_V2 | if me.is_some() { EPHEMERAL } else { 0 },
            "allowed_mentions": { "parse": [] },
            "components": [{ "type": 17, "accent_color": color(&n.stage), "components": body }],
        }))
    }

    #[allow(clippy::too_many_arguments)]
    async fn ask_body(
        &self,
        w: &When,
        n: &Night,
        ps: &[String],
        me: Option<&str>,
        date: &str,
        starter: &str,
        deadline: i64,
        closes: &str,
    ) -> Result<Vec<Value>> {
        let day = n.day.as_str();
        let id = |action: &str| format!("gn:{day}:{action}");
        let v = self.votes(day, "ask").await?;
        let is_today = day == today(w);
        let hidden = self.secret(n).await?;
        let last = final_call(n);
        let unsure: Vec<String> = ps.iter().filter(|p| v.is(p, "maybe")).cloned().collect();
        let waiting: Vec<String> = ps.iter().filter(|p| !v.has(p) || (last && v.is(p, "maybe"))).cloned().collect();
        let whom = if waiting.is_empty() { String::new() } else { format!(" for {}", joined(&waiting, " ")) };
        let all = if ps.len() == 3 { "all three".to_owned() } else { format!("all {}", ps.len()) };
        let status = if hidden {
            format!(
                "🤫 Secret until {all} answer · ⏳ vote by {} ({}) or it's off and you get roasted 🔥",
                ts(deadline, if is_today { "t" } else { "f" }),
                ts(deadline, "R")
            )
        } else if n.paused_until.is_some() {
            format!(
                "Sure already? Change your answer any time: all ✅ and we're on. {}",
                if (n.maybes as usize) < HOLDS.len() {
                    "Still unsure after this? One more 🤔 holds it 1 more hour, then it's yes or no."
                } else {
                    "This is the last hold: after it, it's ✅ or ✖️."
                }
            )
        } else if last {
            format!("⏰ Final call{whom}: it's ✅ or ✖️ now, no more maybes.")
        } else if n.maybes != 0 {
            format!("⏰ Decision time{whom}: in or out? Still not sure? 🤔 Maybe once more holds it 1 more hour (the last one).")
        } else {
            format!(
                "😴 Not {}… unless someone changes their mind (answers can change until the end of {}).",
                if is_today { "tonight" } else { "that day" },
                if is_today { "today" } else { weekday_of(day) }
            )
        };
        let mark = |p: &str| -> String {
            match v.get(p) {
                None => "⏳".into(),
                Some(_) if hidden => "🗳️".into(),
                Some(c) => super::secrecy::answer_mark(c).unwrap_or("undefined").into(),
            }
        };
        let broke = self.streaks().breaks_on(day).await?;
        // ⚡ one tap: a time (or ⚡ Now, or ✅ any time) is a yes, for the game shown, free from then
        let assumed = self.assumed_game().await?;
        let show_games = assumed.is_none() || self.get_setting(&game_row_key(day)).await?.is_some_and(|v| truthy(&v));
        let times = self.usual_times(w, day).await?;
        let tv = self.votes(day, "time").await?;
        let gv = self.votes(day, "game").await?;
        let any = self.any_time(day).await?;
        // on your own copy your answer stays coloured
        let mine_time: Option<String> = me.and_then(|m| tv.get(m)).map(str::to_owned);
        let mine_any = me.is_some_and(|m| any.iter().any(|a| a == m));
        let mine_ask = me.and_then(|m| v.get(m));
        let style = |on: bool, base: u8| if me.is_some() { if on { 3 } else { 2 } } else { base };
        let game_line = match &assumed {
            Some(a) => format!(
                "{} **{a}**, as usual. Tap when you can start.{}",
                self.emoji_for(a).await?,
                if show_games { " Or pick another game below." } else { "" }
            ),
            None => "🎮 Pick a game below, and tap when you can start.".into(),
        };
        let game_list = if show_games { self.ports().games.list(25).await?.into_iter().take(5).collect() } else { Vec::new() };
        // revealed: what each person picked ("✅ @a 21:00 · ✅ @b any time · 🤔 @c")
        let picked = |p: &str| -> String {
            if !v.is(p, "yes") {
                String::new()
            } else if let Some(t) = tv.get(p).filter(|t| !t.is_empty()) {
                let t = jsnum(t);
                format!(" {}", if t <= w.now as f64 { "now".into() } else { time_label(w, t as i64, day) })
            } else if any.iter().any(|a| a == p) {
                " any time".into()
            } else {
                String::new()
            }
        };
        let people = if hidden {
            ps.iter().map(|p| format!("{} {}", mark(p), mention(p))).collect::<Vec<_>>().join("　")
        } else {
            ps.iter().map(|p| format!("{} {}{}", mark(p), mention(p), picked(p))).collect::<Vec<_>>().join(" · ")
        };
        // a time you typed isn't one of the buttons: ⌨️ shows it, lit
        let shown_times: Vec<i64> = times.iter().take(3).copied().collect();
        let typed = mine_time
            .as_deref()
            .map(jsnum)
            .filter(|t| *t > w.now as f64 && !shown_times.iter().any(|s| Some(s.to_string()) == mine_time))
            .map(|t| t as i64);
        let mut b = vec![
            text(&format!("## {} · {date}\n{game_line}", if last { "⏰ Final call! Game night?" } else { "🎮 Game night?" })),
            text(&people),
        ];
        if !broke.is_empty() {
            b.push(text(&broke.iter().map(|l| format!("-# 🏅 {l}")).collect::<Vec<_>>().join("\n")));
        }
        if let Some(until) = n.paused_until.filter(|_| !unsure.is_empty()) {
            b.push(text(&format!(
                "⏸️ **On hold** until {} ({}): {} {} sure yet. Then I'll ask again.",
                stamp(w, until),
                ts(until, "R"),
                joined(&unsure, " & "),
                if unsure.len() > 1 { "aren't" } else { "isn't" }
            )));
        }
        b.push(text(&format!(
            "-# {status}{starter}{}",
            if !hidden && n.maybes != 0 && n.paused_until.is_none() { format!("\n{closes}") } else { String::new() }
        )));
        if !game_list.is_empty() {
            let mine_game = me.and_then(|m| gv.get(m));
            b.push(row(game_list
                .iter()
                .map(|g: &super::ports::Game| {
                    button(
                        if me.is_some() && mine_game == Some(g.name.as_str()) { 3 } else { 2 },
                        Some(g.emoji.as_deref().unwrap_or("🎮")),
                        &g.name,
                        &id(&format!("game:{}", g.name)),
                    )
                })
                .collect()));
        }
        let mut picks = Vec::new();
        if is_today {
            picks.push(button(style(mine_time.as_deref().is_some_and(|t| jsnum(t) <= w.now as f64), 1), Some("⚡"), "Now", &id("pick:now")));
        }
        for t in &shown_times {
            picks.push(button(style(mine_time.as_deref() == Some(t.to_string().as_str()), 2), None, &time_label(w, *t, day), &id(&format!("pick:{t}"))));
        }
        b.push(row(picks));
        // your own answer, lit: green for a yes, blurple for maybe, red for no
        let mut answers = vec![button(style(mine_any, 3), Some("✅"), "Yes, any time", &id("pick:any"))];
        if !last {
            answers.push(button(if me.is_some() && mine_ask == Some("maybe") { 1 } else { 2 }, Some("🤔"), "Maybe", &id("maybe")));
        }
        answers.push(button(if me.is_some() && mine_ask == Some("no") { 4 } else { 2 }, Some("❌"), if is_today { "No" } else { "Can't" }, &id("no")));
        b.push(row(answers));
        let mut more = Vec::new();
        if !show_games {
            more.push(button(2, Some("🎮"), "Different game", &id("diffgame")));
        }
        more.push(button(
            if typed.is_some() { 3 } else { 2 },
            Some("⌨️"),
            &match typed {
                Some(t) => format!("Other time: {}", time_label(w, t, day)),
                None => "Other time".into(),
            },
            &id("custom"),
        ));
        b.push(row(more));
        Ok(b)
    }

    #[allow(clippy::too_many_arguments)]
    async fn time_body(&self, w: &When, n: &Night, ps: &[String], me: Option<&str>, date: &str, closes: &str, out: &Value) -> Result<Vec<Value>> {
        let day = n.day.as_str();
        let id = |action: &str| format!("gn:{day}:{action}");
        let v = self.votes(day, "time").await?;
        let until = self.votes(day, "until").await?;
        let f = fit(ps, &v, &until, w.now);
        let at = |t: i64| format!("**{}**", time_label(w, t, day));
        let hidden = self.secret(n).await?;
        let lead: Option<i64> = if f.start.is_none() || hidden { None } else { ps.iter().filter_map(|p| v.time(p)).max() };
        let lines: Vec<String> = if hidden {
            vec![ps.iter().map(|p| format!("{} {}", if v.has(p) { "🗳️" } else { "⏳" }, mention(p))).collect::<Vec<_>>().join("　")]
        } else {
            ps.iter()
                .map(|p| {
                    let leave = until.time(p).filter(|_| until.has(p)).map_or(String::new(), |u| format!(" · 🏁 leaves {}", at(u)));
                    match v.time(p).filter(|_| v.has(p)) {
                        Some(t) => format!("🕐 {} from {}{leave}", mention(p), at(t)),
                        None => format!("⏳ {}{leave}", mention(p)),
                    }
                })
                .collect()
        };
        let waiting: Vec<String> = ps.iter().filter(|p| !v.has(p)).cloned().collect();
        let leaver = f.end.and_then(|e| ps.iter().find(|p| until.time(p) == Some(e)).cloned());
        let deadline = match (f.end, &leaver) {
            (Some(e), Some(l)) => format!(" · start by {} so we get an hour before {} leaves", at(e - MIN_TOGETHER), mention(l)),
            _ => String::new(),
        };
        let status = if hidden {
            // a leave-by is shown without its owner, so nobody picks a start that's too late
            let who = if me.is_some_and(|m| until.time(m).is_some() && until.time(m) == f.end) { "You have" } else { "Someone has" };
            let limit = f.end.map_or(String::new(), |e| format!("\n-# 🏁 {who} to leave by {}, so start by {} to get an hour together.", at(e), at(e - MIN_TOGETHER)));
            format!("-# 🤫 Picks stay secret until everyone's chosen · tap the earliest time you can start (tap again to take it back) · have to leave early? Tap 🏁 Leave by{limit}")
        } else if let Some(c) = &f.conflict {
            [
                "### ⚠️ Doesn't fit yet".to_owned(),
                if c.bumped {
                    format!(
                        "{} has to leave by {}, but the earliest we can still start is {}. That's under an hour together.",
                        mention(&c.leaver),
                        at(c.leave_by),
                        at(f.start.unwrap_or(0))
                    )
                } else {
                    format!(
                        "{} has to leave by {}, but {} can't start before {}. That's under an hour together.",
                        mention(&c.leaver),
                        at(c.leave_by),
                        joined(&c.late, " & "),
                        at(c.late_from)
                    )
                },
                "-# Fix it: pick an earlier start, push your 🏁 leave-by, or tap 🚪 I'm out.".to_owned(),
            ]
            .join("\n")
        } else if let Some(start) = f.start {
            if f.ready {
                format!("-# Starting at {}", at(start))
            } else {
                format!(
                    "-# So far we'd start at {}{} · waiting on {}{deadline}",
                    at(start),
                    f.end.map_or(String::new(), |e| format!(" and play until {}", at(e))),
                    joined(&waiting, " ")
                )
            }
        } else {
            format!("-# Tap the earliest time you can start (tap again to take it back). Have to leave early? Tap 🏁 Leave by.{deadline}")
        };
        // while secret, custom picks get no button of their own (that would give them away), except
        // your own on your private copy
        let shown = if hidden {
            match me.and_then(|m| v.get(m).map(|c| (m, c))) {
                Some((m, c)) => Votes(vec![(m.to_owned(), c.to_owned())]),
                None => Votes::default(),
            }
        } else {
            v.clone()
        };
        let mine: Option<i64> = me.and_then(|m| v.time(m));
        let my_until = me.and_then(|m| until.time(m).filter(|_| until.has(m)));
        let times: Vec<Value> = time_options_for(w, n, &shown)
            .into_iter()
            .map(|t| {
                let count = if hidden { 0 } else { ps.iter().filter(|p| v.get(p) == Some(t.to_string().as_str())).count() };
                let style = if me.is_some() {
                    if Some(t) == mine { 3 } else { 2 }
                } else if Some(t) == lead {
                    3
                } else {
                    2
                };
                let mut b = button(
                    style,
                    None,
                    &format!("{}{}", time_label(w, t, day), if count > 0 { format!(" · {count}") } else { String::new() }),
                    &id(&format!("time:{t}")),
                );
                // on your copy, starts that leave you under an hour before your own 🏁 leave-by are greyed out
                if my_until.is_some_and(|u| u - t < MIN_TOGETHER) && Some(t) != mine {
                    b["disabled"] = json!(true);
                }
                b
            })
            .collect();
        let my_leave = match my_until {
            Some(u) => format!("Leave by {}", time_label(w, u, day)),
            None => "Leave by".into(),
        };
        // the game vote is decided, so it's revealed
        let game_votes = if n.note.is_some() { None } else { self.game_votes_line(day).await? };
        let mut notes: Vec<String> = Vec::new();
        if let Some(g) = game_votes {
            notes.push(format!("🗳️ {g}"));
        }
        if let Some(note) = &n.note {
            notes.extend(note.split('\n').map(str::to_owned));
        }
        let is_today = day == today(w);
        let game = n.game.clone().unwrap_or_default();
        let mut b = vec![
            text(&format!(
                "## ⏰ What time? · {date}\n{}### {} {game} it is!",
                notes.iter().map(|l| format!("-# {l}\n")).collect::<String>(),
                self.emoji_for(&game).await?
            )),
            text(&format!(
                "Pick the **earliest** time you can start. We kick off when everyone's ready.{}\n{}",
                if is_today { " Free already? Tap ⚡ **Now**: all three on it and we start on the spot." } else { "" },
                lines.join("\n")
            )),
            text(&format!("{status}{}", if f.ready { String::new() } else { format!("\n{closes}") })),
        ];
        // ⚡ tonight's card: a quick row of its own, worked out at the tap (so its labels never go stale)
        if is_today {
            b.push(row(QUICK
                .iter()
                .map(|&m| {
                    if m == 0 {
                        button(1, Some("⚡"), "Now", &id("soon:0"))
                    } else {
                        button(2, None, &if m == 60 { "In 1 h".to_owned() } else { format!("In {m} min") }, &id(&format!("soon:{m}")))
                    }
                })
                .collect()));
        }
        let mut all = times;
        all.push(button(1, Some("✏️"), "Other time", &id("custom")));
        all.push(button(if my_until.is_some() { 1 } else { 2 }, Some("🏁"), &my_leave, &id("leaveby")));
        all.push(out.clone());
        b.extend(rows(all));
        Ok(b)
    }

    async fn set_body(&self, w: &When, n: &Night, ps: &[String], me: Option<&str>, date: &str) -> Result<Vec<Value>> {
        let day = n.day.as_str();
        let id = |action: &str| format!("gn:{day}:{action}");
        let game = n.game.clone().unwrap_or_default();
        let start_at = n.start_at.unwrap_or(0);
        // 🗄️ the night is over: a finished record of what happened (no buttons, no picks, no slowpokes)
        if self.night_over(n, w.now).await? {
            // who was actually in the night's room, and when the last of them left
            let since = start_at - 3600;
            let rooms = db::query!("SELECT channel_id FROM rooms WHERE day = {day}").select().await?;
            let room_ids: Vec<String> = rooms.iter().map(|r| r.try_get::<String>("channel_id")).collect::<laravel::Result<_>>()?;
            let mut segs: Vec<(String, i64, i64, Option<i64>, bool)> = Vec::new();
            if !room_ids.is_empty() {
                let ids = json!(room_ids).to_string();
                let us = json!(ps).to_string();
                let found = db::query!(
                    "SELECT user_id, started_at, last_seen, ended_at, open FROM voice_segments WHERE channel_id IN (SELECT jsonb_array_elements_text({ids}::jsonb)) AND user_id IN (SELECT jsonb_array_elements_text({us}::jsonb)) AND last_seen >= {since}"
                )
                .select()
                .await?;
                for r in found {
                    segs.push((r.try_get("user_id")?, r.try_get("started_at")?, r.try_get("last_seen")?, r.try_get("ended_at")?, r.try_get("open")?));
                }
            }
            let mut first: Vec<(String, i64)> = Vec::new();
            for (u, s, ..) in &segs {
                match first.iter_mut().find(|(k, _)| k == u) {
                    Some((_, f)) => *f = (*f).min(*s),
                    None => first.push((u.clone(), *s)),
                }
            }
            first.sort_by_key(|(_, s)| *s);
            let played: Vec<String> = first.into_iter().map(|(u, _)| u).collect();
            let end = if !segs.is_empty() && segs.iter().all(|s| !s.4) {
                segs.iter().map(|s| s.3.unwrap_or(s.2 + 60)).max()
            } else {
                None
            };
            let mins = end.map_or(0, |e| round_div(e - start_at, 60));
            let span = if mins >= 60 {
                format!("{} h{}", mins.div_euclid(60), if mins % 60 != 0 { format!(" {} min", mins % 60) } else { String::new() })
            } else {
                format!("{mins} min")
            };
            let length = match end {
                Some(e) if e > start_at => format!(" · ended **{}** ({span})", time_label(w, e, day)),
                _ => String::new(),
            };
            return Ok(vec![
                text(&format!("## ✅ Game night · {date}")),
                text(&format!(
                    "### {} {game}\n🕐 Started **{}**{length}{}",
                    self.emoji_for(&game).await?,
                    time_label(w, start_at, day),
                    if played.is_empty() { String::new() } else { format!("\n👥 {}", joined(&played, " ")) }
                )),
            ]);
        }
        // different times aren't a tie: we start when the last person is free. Credit them.
        let v = self.votes(day, "time").await?;
        let picks: Vec<f64> = ps.iter().filter(|p| v.has(p)).map(|p| jsnum(v.get(p).unwrap_or(""))).collect();
        let latest = picks.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let slowpokes: Vec<String> = ps.iter().filter(|p| v.get(p).map(jsnum) == Some(latest)).cloned().collect();
        // 🎧 a night the bot started because everyone showed up: the card says what happened
        let record = self.get_setting(&showed_key(day)).await?;
        let showed: Vec<String> = record
            .as_ref()
            .and_then(|r| r.get("showed"))
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect())
            .unwrap_or_default();
        let early = !picks.is_empty() && n.reminded && latest > (start_at + 60) as f64;
        let readied: Vec<String> = if early { self.votes(day, "ready").await?.users() } else { Vec::new() };
        // ⚡ an early start says how it happened: all three tapped Ready, or all three were here
        let all_ready = early && ps.iter().all(|p| readied.contains(p));
        // ⚡ the night began on someone's Now (locked and started the same minute, at their pick)
        let said_now: Vec<String> =
            if n.reminded && !early && (latest - start_at as f64).abs() <= 60.0 && start_at - n.stage_at.unwrap_or(0) < 120 { slowpokes.clone() } else { Vec::new() };
        let lt = |t: f64| time_label(w, t as i64, day);
        let flavour = if !showed.is_empty() {
            format!("\n-# 🎧 Showed up: {}. Being there counts as a yes.", joined(&showed, " "))
        } else if all_ready {
            format!("\n-# ⚡ Everyone tapped Ready, so it started at {} (was {}).", time_label(w, start_at, day), lt(latest))
        } else if early {
            format!("\n-# 🕐 The picks said {}, but everyone was already here, so it started at {}.", lt(latest), time_label(w, start_at, day))
        } else if !said_now.is_empty() {
            format!("\n-# ⚡ {} said now.", joined(&said_now, " & "))
        } else if picks.len() == ps.len() && (picks.iter().copied().fold(f64::INFINITY, f64::min) / 60.0).floor() < (latest / 60.0).floor() {
            // (by the minute: three ⚡ Now taps seconds apart have no slowpoke)
            format!("\n-# 🐢 Slowpoke of the night: {} (free from {}). Everyone else, warm up!", joined(&slowpokes, " & "), lt(latest))
        } else {
            String::new()
        };
        let until = self.votes(day, "until").await?;
        let end = until.values().map(jsnum).fold(None, |m: Option<f64>, x| Some(m.map_or(x, |m| m.min(x))));
        let leavers: Vec<String> = match end {
            Some(e) => ps.iter().filter(|p| until.get(p).map(jsnum) == Some(e)).cloned().collect(),
            None => Vec::new(),
        };
        let time_votes = self.time_votes_line(day).await?;
        let game_votes = self.game_votes_line(day).await?;
        let end_line = match end {
            Some(e) => format!(
                "\n🏁 until **{}** ({} {} to leave)",
                lt(e),
                joined(&leavers, " & "),
                if leavers.len() > 1 { "have" } else { "has" }
            ),
            None => String::new(),
        };
        // ⏰ who said they'd be late (before the start; after it, their slips say it)
        let late_by = if n.reminded { Vec::new() } else { self.ports().attendances.etas(day).await? };
        let planned = n.planned_start.unwrap_or(start_at);
        let eta_of = |list: &[(String, i64)], p: &str| list.iter().find(|(u, _)| u == p).map(|(_, e)| *e).filter(|e| *e != 0);
        let late_line = if late_by.is_empty() {
            String::new()
        } else {
            format!(
                "\n⏰ Running late: {}{}",
                ps.iter()
                    .filter_map(|p| eta_of(&late_by, p).map(|e| format!("{} +{} min", mention(p), round_div(e - planned, 60))))
                    .collect::<Vec<_>>()
                    .join(" · "),
                if Some(planned) != n.start_at { format!(" · start moved from {}", time_label(w, planned, day)) } else { String::new() }
            )
        };
        let history = start_at < w.now - 3 * 3600;
        // started: who's in (no earlier picks), the time as now
        let started = n.reminded && start_at <= w.now + 60;
        let ask_votes = self.votes(day, "ask").await?;
        // started means all three (showing up needs everyone; a "not tonight" who turns up is in)
        let in_tonight: Vec<String> = if started { ps.to_vec() } else { ps.iter().filter(|p| !ask_votes.is(p, "no")).cloned().collect() };
        let arrived: Vec<String> = if started {
            let rows = db::query!("SELECT user_id FROM night_attendance WHERE day = {day} AND state = 'arrived'").select().await?;
            rows.iter().map(|r| r.try_get::<String>("user_id")).collect::<laravel::Result<_>>()?
        } else {
            Vec::new()
        };
        let all_here = started && in_tonight.iter().all(|p| arrived.contains(p));
        let when_ = if started {
            format!("🟢 On now · started **{}**", time_label(w, start_at, day))
        } else {
            format!("🕐 **{}** · {}", time_label(w, start_at, day), ts(start_at, "R"))
        };
        let who = if started { joined(&in_tonight, " ") } else { time_votes.unwrap_or_else(|| joined(ps, " ")) };
        // after the start: who's on the way, by when ("🏃 @a ~17:08")
        let etas_now = if started { self.ports().attendances.etas(day).await? } else { Vec::new() };
        let on_the_way: Vec<(String, i64)> = ps.iter().filter_map(|p| eta_of(&etas_now, p).filter(|_| !arrived.contains(p)).map(|e| (p.clone(), e))).collect();
        let eta_line = if on_the_way.is_empty() {
            String::new()
        } else {
            format!("\n{}", on_the_way.iter().map(|(p, e)| format!("🏃 {} ~{}", mention(p), time_label(w, *e, day))).collect::<Vec<_>>().join(" · "))
        };
        // ⚡ tonight, before the start: all three ready and it starts now
        let can_ready = !n.reminded && start_at > w.now && day == today(w);
        let ready = if can_ready { self.ready_now(day).await? } else { Vec::new() };
        let ready_line = if ready.is_empty() {
            String::new()
        } else {
            format!(
                "\n⚡ Ready now: {}{}",
                joined(&ready, " "),
                if ready.len() < ps.len() { format!(" · all {} and we start on the spot", ps.len()) } else { String::new() }
            )
        };
        let mut b = vec![
            text(&format!("## 🎉 Game night is ON · {date}")),
            text(&format!("### {} {game}\n{when_}{end_line}{late_line}{eta_line}{ready_line}\n👥 {who}{flavour}", self.emoji_for(&game).await?)),
        ];
        if let Some(g) = game_votes {
            b.push(text(&format!("-# 🗳️ {g}")));
        }
        if !(history || all_here) {
            b.push(text(if n.reminded {
                "-# ⏰ Running late? Tap your ETA:"
            } else {
                "-# ⏰ Running late? Tap how late: we wait for you, so the start moves for everyone (tap again to undo)"
            }));
            b.push(row([5, 15, 30, 60]
                .iter()
                .map(|m| button(2, Some("🏃"), &if *m == 60 { "+1 h".to_owned() } else { format!("+{m} min") }, &id(&format!("late:{m}"))))
                .collect()));
        }
        let mut last = Vec::new();
        if can_ready {
            last.push(button(if me.is_some_and(|m| ready.iter().any(|r| r == m)) { 3 } else { 1 }, Some("⚡"), "Ready now", &id("readynow")));
        }
        if let Some(ev) = n.event_id.as_deref().filter(|e| !e.is_empty()) {
            last.push(json!({
                "type": 2, "style": 5, "emoji": { "name": "📅" }, "label": "Event",
                "url": format!("https://discord.com/events/{}/{ev}", self.config().guild_id),
            }));
        }
        last.push(button(2, Some("🚪"), "Can't make it", &id("out")));
        b.push(row(last));
        Ok(b)
    }

    /// The top of your private panel: what you've answered for the night's current step
    /// (`yourVote`).
    async fn your_vote(&self, n: &Night, me: &str) -> Result<String> {
        let w = self.when();
        let day = n.day.as_str();
        let is_today = day == today(&w);
        let tonight = if is_today { "tonight".to_owned() } else { format!("on {}", weekday_of(day)) };
        let title = format!("### 🔒 Your vote · {}", if is_today { "today" } else { weekday_of(day) });
        let line = match n.stage.as_str() {
            "ask" => {
                let v = self.votes(day, "ask").await?;
                let v = v.get(me).map(str::to_owned);
                let later = match n.paused_until {
                    Some(p) => format!("I'll ask you again at {}.", stamp(&w, p)),
                    None => format!(
                        "Once everyone's answered (and nobody said no), it goes on hold for {} h and I'll ask you again.",
                        HOLDS[(n.maybes.max(0) as usize).min(HOLDS.len() - 1)] / 3600
                    ),
                };
                // say exactly what you answered: the time (or any time) and the game
                let t = self.votes(day, "time").await?.get(me).map(str::to_owned).filter(|t| !t.is_empty());
                let any = self.any_time(day).await?.iter().any(|a| a == me);
                let g = match self.votes(day, "game").await?.get(me).map(str::to_owned) {
                    Some(g) => Some(g),
                    None => self.assumed_game().await?,
                };
                let game = match g.filter(|g| !g.is_empty()) {
                    Some(g) => format!(" · {} {g}", self.emoji_for(&g).await?),
                    None => String::new(),
                };
                match (v.as_deref(), t) {
                    (Some("yes"), Some(t)) if jsnum(&t) <= w.now as f64 => format!("✅ You're in, **now**{game}"),
                    (Some("yes"), Some(t)) => format!("✅ You're in from **{}**{game}", time_label(&w, jsnum(&t) as i64, day)),
                    (Some("yes"), None) if any => format!("✅ You're in, **any time**{game}"),
                    (Some("yes"), None) => format!("✅ You're **in** {tonight}."),
                    (Some("no"), _) => format!("✖️ You said **{}**.", if is_today { "not today" } else { "you can't" }),
                    (Some("maybe"), _) if !final_call(n) => format!("🤔 You said **maybe**. {later}"),
                    _ if final_call(n) => format!("⏰ Final call: are you in {tonight}? No more maybes."),
                    _ if n.maybes != 0 => format!("⏰ Decision time: are you in {tonight}?"),
                    _ => format!("Are you in {tonight}?"),
                }
            }
            "game" => match self.votes(day, "game").await?.get(me).map(str::to_owned).filter(|g| !g.is_empty()) {
                Some(g) => format!("🗳️ You picked {} **{g}**", self.emoji_for(&g).await?),
                None => "🎯 Pick a game:".into(),
            },
            "time" => {
                let v = self.votes(day, "time").await?.get(me).map(str::to_owned).filter(|t| !t.is_empty());
                let leaves = self.votes(day, "until").await?;
                let until = leaves.get(me).map(str::to_owned).filter(|t| !t.is_empty());
                let start = match &v {
                    Some(t) => format!("🕐 You can start from **{}**.", time_label(&w, jsnum(t) as i64, day)),
                    None => "🕐 When can you start? Tap the earliest time:".into(),
                };
                // someone else's leave-by limits your start too (who it is stays secret)
                let end = leaves.values().map(jsnum).fold(None, |m: Option<f64>, x| Some(m.map_or(x, |m| m.min(x))));
                let mine = until.as_deref().map_or(f64::NAN, jsnum);
                let theirs = match end {
                    Some(e) if mine != e => format!(
                        "\n-# 🏁 Someone has to leave by {}, so start by {} to get an hour together.",
                        time_label(&w, e as i64, day),
                        time_label(&w, e as i64 - MIN_TOGETHER, day)
                    ),
                    _ => String::new(),
                };
                format!(
                    "{start}{}{theirs}",
                    until.map_or(String::new(), |u| format!("\n🏁 You have to leave by **{}**.", time_label(&w, jsnum(&u) as i64, day)))
                )
            }
            "set" => {
                let game = n.game.clone().unwrap_or_default();
                format!(
                    "🎉 It's on: {} **{game}** at **{}**.{}",
                    self.emoji_for(&game).await?,
                    time_label(&w, n.start_at.unwrap_or(0), day),
                    if n.reminded { "" } else { "\n-# ⏰ Running late? Tap how late:" }
                )
            }
            _ => "😴 Game night's off.".into(),
        };
        Ok(format!("{title}\n{line}"))
    }

    /// Ephemeral "which day?" picker for planning ahead: today plus the next 6 days
    /// (`planPickerCard`).
    pub async fn plan_picker_card(&self) -> Result<Value> {
        let first = today(&self.when());
        let (fy, fm, fd) = super::time::ymd(&first);
        let days: Vec<String> = (0..7).map(|i| calendar(fy, fm, fd, i).iso).collect();
        let (lo, hi) = (days[0].clone(), days[6].clone());
        let existing = db::query!("SELECT day, stage FROM game_nights WHERE day >= {lo} AND day <= {hi}").select().await?;
        let mut has: Vec<(String, String)> = Vec::new();
        for r in existing {
            has.push((r.try_get("day")?, r.try_get("stage")?));
        }
        let mark = |stage: &str| match stage {
            "ask" => "🗳️",
            "game" => "🕹️",
            "time" => "⏰",
            "set" => "🎉",
            _ => "😴",
        };
        let buttons: Vec<Value> = days
            .iter()
            .enumerate()
            .map(|(i, d)| {
                let label = match i {
                    0 => "Today".to_owned(),
                    1 => "Tomorrow".to_owned(),
                    _ => format!("{} {}", &weekday_of(d)[..3], d[8..].parse::<i64>().unwrap_or(0)),
                };
                let stage = has.iter().find(|(k, _)| k == d).map(|(_, s)| s.as_str());
                button(if stage.is_some() { 2 } else { 1 }, stage.map(mark), &label, &format!("plan:{d}"))
            })
            .collect();
        let mut inner = vec![
            text("## 📅 Plan a game night\nPick a day and I'll post its poll in the game-night channel, with your ✅ already in."),
            text("-# Days with an icon already have a poll, so tapping them just links to it. One poll per day, always."),
        ];
        inner.extend(rows(buttons));
        Ok(json!({
            "flags": IS_COMPONENTS_V2 | EPHEMERAL,
            "components": [{ "type": 17, "accent_color": color("ask"), "components": inner }],
        }))
    }

    /// 🏁 "I have to leave by…", prefilled with your current one; submitting it empty clears it
    /// (`leaveBy`).
    pub async fn leave_by_modal(&self, day: &str, user: &str) -> Result<Value> {
        let w = self.when();
        let current = self.votes(day, "until").await?.get(user).map(str::to_owned).filter(|c| !c.is_empty());
        let mut input = json!({ "label": "Leave by (HH:MM). Leave empty for no limit", "placeholder": "22:30", "max_length": 5, "required": false });
        if let Some(c) = current {
            input["value"] = json!(clock(&w, jsnum(&c) as i64));
        }
        Ok(modal(&format!("gn:{day}:until"), "When do you have to leave?", input))
    }

    /// 🗄️ Is this night over (`nightOver`)? A started night is over once its rooms have wrapped up
    /// and it's been 30 min since the start, or once its day is past. A called-off night is settled
    /// the morning after.
    pub(crate) async fn night_over(&self, n: &Night, t: i64) -> Result<bool> {
        let w = self.when();
        let td = today(&w);
        if n.stage == "off" {
            return Ok(n.day < td);
        }
        if n.stage != "set" || !n.reminded {
            return Ok(false);
        }
        if n.day < td {
            return Ok(true);
        }
        if n.start_at.unwrap_or(t) > t - 1800 {
            return Ok(false);
        }
        let day = n.day.clone();
        let open = db::query!("SELECT channel_id FROM rooms WHERE day = {day} AND archived_at IS NULL").select().await?;
        Ok(open.is_empty())
    }
}

/// `modal`.
#[must_use]
pub fn modal(custom_id: &str, title: &str, input: Value) -> Value {
    let mut field = json!({ "type": 4, "custom_id": "value", "style": 1, "required": true });
    if let (Some(f), Some(i)) = (field.as_object_mut(), input.as_object()) {
        for (k, v) in i {
            f.insert(k.clone(), v.clone());
        }
    }
    json!({ "custom_id": custom_id, "title": title, "components": [{ "type": 1, "components": [field] }] })
}

/// `suggestModal`.
#[must_use]
pub fn suggest_modal(day: &str) -> Value {
    modal(&format!("gn:{day}:suggest"), "Suggest a game", json!({ "label": "Game name", "placeholder": "Lethal Company", "max_length": 60 }))
}

/// `customTimeModal`.
#[must_use]
pub fn custom_time_modal(day: &str) -> Value {
    modal(
        &format!("gn:{day}:custom"),
        "Pick your own start time",
        json!({ "label": "Earliest time you can start (HH:MM)", "placeholder": "20:15", "max_length": 5 }),
    )
}

/// ⌨️ "Other time" on a "coming?" message: when you'll be there (`comingTimeModal`).
#[must_use]
pub fn coming_time_modal(day: &str, who: &str) -> Value {
    modal(&format!("gn:{day}:comingat:{who}"), "When can you be there?", json!({ "label": "There by (HH:MM)", "placeholder": "20:45", "max_length": 5 }))
}

/// `Number(text)` as JS reads a vote: "" is 0, junk is NaN.
#[must_use]
pub fn jsnum(t: &str) -> f64 {
    let s = t.trim();
    if s.is_empty() {
        return 0.0;
    }
    s.parse::<f64>().unwrap_or(f64::NAN)
}

/// JS truthiness of a stored setting.
#[must_use]
pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}
