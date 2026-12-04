//! Port of `ui.ts`: the meme, joke, leaderboard and stats messages, built with Discord's
//! Components V2 (containers, galleries, text displays). WP3.

use serde_json::{Value, json};

use crate::discord::{IS_COMPONENTS_V2, esc, message_link};
use crate::memes::{Ranked, Tally, VOTES, Voters, score};
use crate::models::{Joke, Meme};

pub const ORANGE: u32 = 0xff_4500;
pub const GOLD: u32 = 0xf1_c40f;
pub const PURPLE: u32 = 0x9b_59b6;
pub const SUNRISE: u32 = 0xff_a630;
const MEDALS: [&str; 10] = ["🥇", "🥈", "🥉", "4.", "5.", "6.", "7.", "8.", "9.", "10."];

/// `s.slice(0, n)`: the first `n` UTF-16 code units (as JavaScript counts them).
#[must_use]
pub fn js_slice(s: &str, n: usize) -> String {
    let mut used = 0;
    let mut out = String::new();
    for c in s.chars() {
        used += c.len_utf16();
        if used > n {
            break;
        }
        out.push(c);
    }
    out
}

/// A string's length as JavaScript counts it (UTF-16 code units).
#[must_use]
pub fn js_len(s: &str) -> usize {
    s.chars().map(char::len_utf16).sum()
}

/// JavaScript's `Math.round` (half rounds up, towards +∞).
#[must_use]
pub fn js_round(x: f64) -> i64 {
    (x + 0.5).floor() as i64
}

#[must_use]
pub fn text(content: &str) -> Value {
    json!({ "type": 10, "content": content })
}

fn gallery(url: &str, description: &str) -> Value {
    json!({ "type": 12, "items": [{ "media": { "url": url }, "description": js_slice(description, 1024) }] })
}

#[must_use]
pub fn divider() -> Value {
    json!({ "type": 14, "divider": true, "spacing": 1 })
}

#[must_use]
pub fn container(accent: u32, components: Vec<Value>) -> Value {
    json!({ "type": 17, "accent_color": accent, "components": components })
}

/// `<t:…:D>` renders in each viewer's own locale and timezone.
fn stamp(iso: &str, style: &str) -> String {
    format!("<t:{}:{style}>", crate::clock::parse_ms(iso).div_euclid(1000))
}

fn header(m: &Meme) -> String {
    if m.post_kind.as_deref() == Some("daily") {
        return format!("## 🗓️ Daily Meme · {}", stamp(&format!("{}T12:00:00Z", m.day.as_deref().unwrap_or_default()), "D"));
    }
    format!("## 🎲 Summoned by <@{}>", m.requested_by.as_deref().unwrap_or("null"))
}

/// The leading reaction (the first of the most voted, as `reduce` picks it).
fn lead_index(t: &Tally) -> usize {
    let mut a = 0;
    for b in 1..VOTES.len() {
        if t[b] > t[a] {
            a = b;
        }
    }
    a
}

/// Vote bar like `🔥 ▰▰▰▰▱▱▱▱ 50%` for the leading reaction.
fn bar(t: &Tally) -> String {
    let total: i64 = t.iter().sum();
    if total == 0 {
        return "-# No votes yet. Be the first 👇".into();
    }
    let lead = lead_index(t);
    let share = t[lead] as f64 / total as f64;
    let filled = js_round(share * 10.0).clamp(0, 10) as usize;
    let s = score(t);
    format!(
        "{} `{}{}` {}% · Score **{}{s}** · {total} vote{}",
        VOTES[lead].emoji,
        "▰".repeat(filled),
        "▱".repeat(10 - filled),
        js_round(share * 100.0),
        if s > 0 { "+" } else { "" },
        if total == 1 { "" } else { "s" }
    )
}

/// "😂 @a @b · 🔥 @c": who voted what (mentions render as names, nobody gets pinged).
fn who_voted(by: &Voters) -> String {
    let parts: Vec<String> = VOTES
        .iter()
        .zip(by)
        .filter(|(_, users)| !users.is_empty())
        .map(|(v, users)| format!("{} {}", v.emoji, users.iter().map(|u| format!("<@{u}>")).collect::<Vec<_>>().join(" ")))
        .collect();
    if parts.is_empty() { String::new() } else { format!("\n-# {}", parts.join(" · ")) }
}

/// The vote buttons, `prefix:<id>:<vote>`; the winning reaction lights up green.
fn vote_buttons(prefix: &str, id: &str, t: &Tally) -> Vec<Value> {
    let lead = t.iter().copied().max().unwrap_or(0).max(0);
    VOTES
        .iter()
        .zip(t)
        .map(|(v, n)| {
            json!({
                "type": 2,
                "style": if lead > 0 && *n == lead { 3 } else { 2 },
                "emoji": { "name": v.emoji },
                "label": n.to_string(),
                "custom_id": format!("{prefix}:{id}:{}", v.key),
            })
        })
        .collect()
}

/// A meme's card.
#[must_use]
pub fn meme_message(m: &Meme, t: &Tally, subreddit: &str, by: &Voters) -> Value {
    let rank = match m.rank {
        Some(r) if r != 0 => format!(" · #{r} on Reddit this week"),
        _ => String::new(),
    };
    let mut buttons = vote_buttons("v", &m.id, t);
    buttons.push(json!({ "type": 2, "style": 5, "label": "Reddit", "url": m.link }));
    json!({
        "flags": IS_COMPONENTS_V2,
        "allowed_mentions": { "parse": [] },
        "components": [container(ORANGE, vec![
            text(&format!("{}\n### [{}]({})", header(m), esc(&m.title), m.link)),
            gallery(&m.image, &m.title),
            text(&format!("-# {} · r/{subreddit}{rank}", esc(&m.author))),
            divider(),
            text(&format!("{}{}", bar(t), who_voted(by))),
            json!({ "type": 1, "components": buttons }),
        ])],
    })
}

/// 🌅 The morning joke: the joke, who reacted how, and the meme's vote buttons.
#[must_use]
pub fn joke_message(j: &Joke, t: &Tally, by: &Voters) -> Value {
    // one plain line, "😂 @a · 🔥 @b, @c"; nothing at all before the first vote
    let reacted: Vec<String> = VOTES
        .iter()
        .zip(by)
        .filter(|(_, users)| !users.is_empty())
        .map(|(v, users)| format!("{} {}", v.emoji, users.iter().map(|u| format!("<@{u}>")).collect::<Vec<_>>().join(", ")))
        .collect();
    let mut parts = vec![text("## 🌅 Morning joke"), text(&esc(&j.text))];
    if !reacted.is_empty() {
        parts.push(divider());
        parts.push(text(&reacted.join(" · ")));
    }
    parts.push(json!({ "type": 1, "components": vote_buttons("joke", &j.id.to_string(), t) }));
    json!({ "flags": IS_COMPONENTS_V2, "allowed_mentions": { "parse": [] }, "components": [container(SUNRISE, parts)] })
}

fn link(m: &Meme, guild_id: &str) -> String {
    match (&m.message_id, &m.channel_id) {
        (Some(msg), Some(ch)) if !msg.is_empty() && !ch.is_empty() => message_link(guild_id, ch, msg),
        _ => m.link.clone(),
    }
}

/// A leaderboard: the winner's picture and the top lines.
#[must_use]
pub fn leaderboard_message(title: &str, rows: &[Ranked], guild_id: &str, extras: &[String], accent: u32) -> Value {
    let Some(winner) = rows.first() else {
        return json!({
            "flags": IS_COMPONENTS_V2,
            "components": [container(accent, vec![text(&format!("{title}\n-# Nothing voted on yet. Smash those buttons 🔥"))])],
        });
    };
    let lines: Vec<String> = rows
        .iter()
        .enumerate()
        .map(|(i, r)| {
            format!(
                "{} [{}]({}) · **{}{}** · {} vote{}",
                MEDALS[i.min(9)],
                esc(&r.meme.title),
                link(&r.meme, guild_id),
                if r.score > 0 { "+" } else { "" },
                r.score,
                r.votes,
                if r.votes == 1 { "" } else { "s" }
            )
        })
        .collect();
    let mut parts = vec![text(title), gallery(&winner.meme.image, &winner.meme.title), text(&lines.join("\n"))];
    if !extras.is_empty() {
        parts.push(divider());
        parts.push(text(&extras.join(" · ")));
    }
    json!({ "flags": IS_COMPONENTS_V2, "allowed_mentions": { "parse": [] }, "components": [container(accent, parts)] })
}

/// What /stats shows about someone.
pub struct StatsView<'a> {
    pub kinds: &'a Tally,
    pub agree: (i64, Option<i64>),
    pub streak: i64,
    pub best: i64,
    pub summoned: i64,
}

/// /stats: someone's meme voting.
#[must_use]
pub fn stats_message(name: &str, avatar: &str, s: &StatsView<'_>) -> Value {
    let total: i64 = s.kinds.iter().sum();
    let fav = lead_index(s.kinds);
    let persona = if total > 0 { VOTES[fav].persona } else { "👻 Lurker" };
    let breakdown: Vec<String> = VOTES.iter().zip(s.kinds).map(|(v, n)| format!("{} {n}", v.emoji)).collect();
    let agree = if s.agree.0 > 0 { format!("{}%", js_round(s.agree.1.unwrap_or(0) as f64 / s.agree.0 as f64 * 100.0)) } else { "–".into() };
    let lines = [
        format!("**Votes cast** · {total}  {}", breakdown.join("  ")),
        format!("**Voting streak** · 🔥 {} day{} (best {})", s.streak, if s.streak == 1 { "" } else { "s" }, s.best),
        format!("**Agrees with the crowd** · {agree}"),
        format!("**Memes summoned** · {}", s.summoned),
    ];
    json!({
        "flags": IS_COMPONENTS_V2,
        "allowed_mentions": { "parse": [] },
        "components": [container(PURPLE, vec![
            json!({ "type": 9, "components": [text(&format!("## 📊 {}\n**{persona}**", esc(name)))], "accessory": { "type": 11, "media": { "url": avatar } } }),
            divider(),
            text(&lines.join("\n")),
        ])],
    })
}

/// The private note after a vote on the daily meme.
#[must_use]
pub fn streak_note(streak: i64) -> String {
    if streak == 1 {
        return "🗳️ Vote counted! Vote again tomorrow to start a 🔥 streak.".into();
    }
    let flair = if streak >= 100 {
        "👑"
    } else if streak >= 30 {
        "🏆"
    } else if streak >= 7 {
        "⚡"
    } else {
        "🔥"
    };
    format!("{flair} **{streak}-day voting streak!** See you tomorrow.")
}
