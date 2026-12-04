//! Port of `downtime.ts`: WoW Forever downtime alerts. When the EU servers go down (planned
//! maintenance, restarts, a crash), a card in the news channel within a minute or two, edited as
//! it changes, never a second card for the same downtime. Every minute, in the background, on the
//! leader:
//!
//! 1. Blizzard's launcher notice: any text is an alert; its start and end are read from it when
//!    they can be ([`notice_window`]);
//! 2. players on the EU Forever forum, every 2 minutes (backing off while it won't answer): 3
//!    threads about the servers being down within 15 minutes is a burst ([`burst_of`]);
//! 3. Blizzard's own forum posts about maintenance (news.rs keeps them out of the news);
//! 4. the realm status page, every 2 minutes: a realm offline makes or confirms a downtime, all
//!    of them back online ends it.
//!
//! One row per downtime (`downtimes`), claimed by its key before the card goes out. A planned one
//! gets a reminder an hour before, replying to the card. The card and the reminder are not silent
//! and mention the three of us (once each per downtime; edits notify nobody).
//!
//! The line said aloud when a card or a reminder goes out is the bot's voice's (botvoice.ts, WP8):
//! it goes through [`Aloud`] (botvoice.ts `say`), which WP8 registers; until then nothing is said.
//! The lines themselves ([`spoken_for`]) are lines.rs's.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use laravel::db;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::background::Background;
use crate::clock::Clock;
use crate::config::AppConfig;
use crate::discord::{DiscordApi, IS_COMPONENTS_V2};
use crate::localtime::LocalTime;
use crate::newscard::{SILENT, clean, js_round};
use crate::newsfeeds::{js, plain};
use crate::outbound::{Outbound, Request};
use crate::presence::Presence;
use crate::settings;

pub const LAUNCHER: &str = "https://breaking-news.support.blizzard.com/service/wow-forever/live/eu/en-gb";
pub const FORUM: &str = "https://eu.forums.blizzard.com/en/wow";
pub const FORUM_LATEST: &str = "https://eu.forums.blizzard.com/en/wow/c/wow-forever/359/l/latest.json";
pub const REALMS: &str = "https://worldofwarcraft.blizzard.com/en-gb/graphql";
pub const STATUS_PAGE: &str = "https://worldofwarcraft.blizzard.com/en-gb/game/status/eu";
const REALMS_HASH: &str = "e890f42a5375f136b9f9165408fb2bc372cc5f88be0b21e7dc681a70d9999c67";
const UA: &str = "DiscordBot (https://github.com/ViliusVZ/meme-bot, 3.0)";
const TIMEOUT: Duration = Duration::from_secs(15);
/// The forum's listing at most this often…
const FORUM_EVERY: i64 = 120;
/// …backing off (doubling) up to this while it won't answer.
const FORUM_MAX_WAIT: i64 = 30 * 60;
const REALMS_EVERY: i64 = 120;
/// The status page's query stopped working: try again this much later.
const REALMS_BROKEN_WAIT: i64 = 30 * 60;
/// Players' threads about the servers…
pub const BURST: usize = 3;
/// …created within this long of each other.
pub const BURST_WINDOW: i64 = 15 * 60;
/// A burst counts while its last thread is at most this old.
const BURST_FRESH: i64 = 60 * 60;
/// A downtime only players reported is over this long after the last burst.
const QUIET: i64 = 60 * 60;
/// Over this long after the end Blizzard gave, unless a realm still shows offline.
const OVER_AFTER_END: i64 = 15 * 60;
/// A forum post with no times: over after this long.
const UNTIMED_LIFE: i64 = 6 * 3600;
/// The reminder, this long before a planned start…
const REMIND_BEFORE: i64 = 60 * 60;
/// …but before this hour (Vilnius), with none of us in voice, it goes out silent with no mentions…
const QUIET_UNTIL: i64 = 8;
/// …when the card went out at least this long before it.
const REMIND_IF_POSTED: i64 = 75 * 60;
/// Downtimes looked at when matching a notice.
const RECENT: i64 = 14 * 86_400;
/// The test bot's stand-ins for the sources (POST /admin/news {"downtime": …}).
pub const REPLAY: &str = "downtime_replay";
const OPEN_ACCENT: i64 = 0x00e6_7e22;
const BACK_ACCENT: i64 = 0x002e_cc71;

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a valid regex")
}

// ---------------------------------------------------------------- the rules (plain text and arithmetic)

/// A Blizzard staff post's title that's a downtime notice, not news.
static DOWNTIME_TITLE: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)(?-u:\b)(maintenance|realm restarts?|rolling restarts?|emergency restarts?|downtime)(?-u:\b)"));

/// A player's thread title about the servers being down.
static BURST_TITLE: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)(?-u:\b)(maint(enance)?|restarts?|servers?\s+(?:(?:is|are|went|go(?:ing)?)\s+)?(?:down|offline|crash(?:ed|ing|es)?)|disconnect(?:ed|s)?|can[’']?t\s+log\s*-?in|cannot\s+log\s*-?in|log\s*-?in\s+issues?|downtime)(?-u:\b)")
});

/// For news.rs: is this Blizzard staff post's title a downtime notice?
#[must_use]
pub fn is_downtime_notice(title: &str) -> bool {
    DOWNTIME_TITLE.is_match(title)
}

const MONTHS: [&str; 12] = ["january", "february", "march", "april", "may", "june", "july", "august", "september", "october", "november", "december"];
const MONTH: &str = "(Jan(?:uary)?|Feb(?:ruary)?|Mar(?:ch)?|Apr(?:il)?|May|June?|July?|Aug(?:ust)?|Sep(?:t(?:ember)?)?|Oct(?:ober)?|Nov(?:ember)?|Dec(?:ember)?)";
/// Minutes east of UTC.
const ZONES: [(&str, i64); 13] = [
    ("CET", 60),
    ("CEST", 120),
    ("GMT", 0),
    ("UTC", 0),
    ("BST", 60),
    ("WET", 0),
    ("WEST", 60),
    ("EET", 120),
    ("EEST", 180),
    ("PST", -480),
    ("PDT", -420),
    ("EST", -300),
    ("EDT", -240),
];

fn zone_offset(zone: &str) -> i64 {
    ZONES.iter().find(|(z, _)| *z == zone).map_or(0, |(_, o)| *o)
}

fn month_of(name: &str) -> i64 {
    let key: String = name.to_lowercase().chars().take(3).collect();
    MONTHS.iter().position(|m| m.starts_with(&key)).map_or(-1, |i| i as i64)
}

/// `Date.UTC(y, month0, day, h, min)` in seconds (a month or day out of range rolls over).
fn date_utc(y: i64, month0: i64, day: i64, h: i64, min: i64) -> i64 {
    let y = y + month0.div_euclid(12);
    let m = month0.rem_euclid(12) + 1;
    days_from_civil(y, m, 1) * 86_400 + (day - 1) * 86_400 + h * 3600 + min * 60
}

/// Days since 1970-01-01 of a civil date (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The civil date of a day number (Howard Hinnant's algorithm).
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// A downtime's window as a notice gives it (unix s): its start, and its end when it says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub start: i64,
    pub end: Option<i64>,
}

struct DateMark {
    at: usize,
    month: i64,
    day: i64,
}

struct TimeMark {
    at: usize,
    h: i64,
    min: i64,
    ampm: Option<String>,
    zone: Option<String>,
}

/// The start and end a notice gives ("beginning on Friday, 13 November, 20:00 (CET) … at
/// approximately 21:00 (CET)", or "November 13th, 11:00 AM (PST)"): each time with the date
/// written before it, in the time zone it names, in the year around `now`. `None`: no time with
/// a zone in it.
#[must_use]
pub fn notice_window(text: &str, now: i64) -> Option<Window> {
    static DATES: LazyLock<Regex> = LazyLock::new(|| {
        re(&format!(
            r"(?i)(?-u:\b)([0-9]{{1,2}})(?:st|nd|rd|th)?\s+(?:of\s+)?{MONTH}(?-u:\b)|(?-u:\b){MONTH}\.?\s+([0-9]{{1,2}})(?:st|nd|rd|th)?(?-u:\b)"
        ))
    });
    static TIMES: LazyLock<Regex> = LazyLock::new(|| {
        let zones = ZONES.iter().map(|(z, _)| *z).collect::<Vec<_>>().join("|");
        re(&format!(r"(?i)(?-u:\b)([0-9]{{1,2}})(?:([:.])([0-9]{{2}}))?\s*(a\.?m\.?|p\.?m\.?)?(?:\s*\(?\s*({zones})(?-u:\b)\s*\)?)?"))
    });
    // the second form may not run into a ':' (`(?!:)`): such a match is no match at that place
    let mut dates = Vec::new();
    let mut pos = 0;
    while pos <= text.len() {
        let Some(m) = DATES.captures_at(text, pos) else { break };
        let whole = m.get(0).expect("the match");
        if m.get(4).is_some() && text[whole.end()..].starts_with(':') {
            pos = whole.start() + text[whole.start()..].chars().next().map_or(1, char::len_utf8);
            continue;
        }
        let name = m.get(2).or_else(|| m.get(3)).map_or("", |x| x.as_str());
        let day = m.get(1).or_else(|| m.get(4)).map_or("0", |x| x.as_str());
        dates.push(DateMark { at: whole.start(), month: month_of(name), day: day.parse().unwrap_or(0) });
        pos = if whole.end() > whole.start() { whole.end() } else { whole.end() + 1 };
    }
    let times: Vec<TimeMark> = TIMES
        .captures_iter(text)
        .filter_map(|m| {
            let sep = m.get(2).map(|x| x.as_str());
            let ampm = m.get(4).map(|x| x.as_str().to_lowercase().replace('.', ""));
            let zone = m.get(5).map(|x| x.as_str().to_uppercase());
            let h: i64 = m[1].parse().ok()?;
            let min: i64 = m.get(3).map_or(Some(0), |x| x.as_str().parse().ok())?;
            let ok = (sep == Some(":") || ampm.is_some() || (sep == Some(".") && zone.is_some())) && h <= (if ampm.is_some() { 12 } else { 23 }) && min <= 59;
            ok.then(|| TimeMark { at: m.get(0).expect("the match").start(), h, min, ampm, zone })
        })
        .collect();
    if times.is_empty() {
        return None;
    }
    let zone = times.iter().find_map(|x| x.zone.clone())?;
    let (today_y, today_m, today_d) = civil_from_days((now + zone_offset(&zone) * 60).div_euclid(86_400));
    let at = |i: usize| -> (i64, bool) {
        let x = &times[i];
        let h = match x.ampm.as_deref() {
            Some(ap) => (x.h % 12) + if ap == "pm" { 12 } else { 0 },
            None => x.h,
        };
        let off = zone_offset(x.zone.as_deref().unwrap_or(&zone));
        let d = dates.iter().rev().find(|y| y.at < x.at).or(if i == 0 { dates.first() } else { None });
        let own = d.is_some_and(|d| i == 0 || d.at > times[0].at);
        let month = d.map_or(today_m - 1, |d| d.month);
        let day = d.map_or(today_d, |d| d.day);
        let unix = |y: i64| date_utc(y, month, day, h, x.min) - off * 60;
        let mut year = today_y;
        if unix(year) < now - 200 * 86_400 {
            year += 1;
        } else if unix(year) > now + 165 * 86_400 {
            year -= 1;
        }
        (unix(year), own)
    };
    let start = at(0).0;
    if times.len() < 2 {
        return Some(Window { start, end: None });
    }
    let (e, own) = at(1);
    // an end without a date of its own that reads before the start is the next day's
    let end = if !own && e <= start { e + 86_400 } else { e };
    Some(Window { start, end: (end > start).then_some(end) })
}

/// One topic of the forum's listing (Discourse's latest.json).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForumTopic {
    pub id: i64,
    pub title: String,
    pub created_at: i64,
    pub posts_count: i64,
    pub slug: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// A burst: the players' threads that make it, and the busiest of them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Burst {
    pub first: i64,
    pub last: i64,
    pub count: usize,
    pub topics: Vec<ForumTopic>,
    pub busiest: ForumTopic,
}

/// Players reporting the servers down: at least [`BURST`] threads with such a title created
/// within [`BURST_WINDOW`] of each other, the last at most an hour before `now`. The latest such
/// run; `None` when there's none.
#[must_use]
pub fn burst_of(topics: &[ForumTopic], now: i64) -> Option<Burst> {
    let mut hits: Vec<&ForumTopic> = topics.iter().filter(|x| BURST_TITLE.is_match(&x.title) && x.created_at <= now + 60).collect();
    hits.sort_by(|a, b| a.created_at.cmp(&b.created_at).then(a.id.cmp(&b.id)));
    if hits.len() < BURST {
        return None;
    }
    for j in (BURST - 1..hits.len()).rev() {
        let last = hits[j].created_at;
        if now - last > BURST_FRESH {
            break;
        }
        let run: Vec<&ForumTopic> = hits.iter().copied().filter(|x| x.created_at <= last && last - x.created_at <= BURST_WINDOW).collect();
        if run.len() < BURST {
            continue;
        }
        let mut by_posts = run.clone();
        by_posts.sort_by(|a, b| b.posts_count.cmp(&a.posts_count).then(a.created_at.cmp(&b.created_at)));
        return Some(Burst {
            first: run[0].created_at,
            last: run[run.len() - 1].created_at,
            count: run.len(),
            topics: run.iter().map(|x| (*x).clone()).collect(),
            busiest: by_posts[0].clone(),
        });
    }
    None
}

/// `text.split(/(?<=[.!?:])\s+|["“”]/)`.
fn sentences(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut piece = String::new();
    let mut prev: Option<char> = None;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if matches!(c, '"' | '“' | '”') {
            out.push(std::mem::take(&mut piece));
            prev = Some(c);
            continue;
        }
        if c.is_whitespace() && matches!(prev, Some('.' | '!' | '?' | ':')) {
            while chars.peek().is_some_and(|n| n.is_whitespace()) {
                chars.next();
            }
            out.push(std::mem::take(&mut piece));
            prev = Some(c);
            continue;
        }
        piece.push(c);
        prev = Some(c);
    }
    out.push(piece);
    out
}

/// The in-game notice as a player quotes it: the sentence saying the realms or servers will come
/// down or restart, with the one before it when that one gives the reason. `None`: none.
#[must_use]
pub fn quoted_notice(text: &str) -> Option<String> {
    static SPACE: LazyLock<Regex> = LazyLock::new(|| re(r"\s+"));
    static WILL: LazyLock<Regex> = LazyLock::new(|| {
        re(r"(?i)(?-u:\b)(?:realms?|servers?)(?-u:\b)[^.!?]{0,40}(?-u:\b)will\s+(?:(?:be\s+)?(?:come|go|coming|going|brought|taken)\s+(?:down|offline)|(?:be\s+)?restart(?:ed|ing)?)(?-u:\b)")
    });
    static WHY: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)(?-u:\b)(restart|crash|maintenance|fix)"));
    let squeezed = SPACE.replace_all(text, " ");
    let list: Vec<String> = sentences(&squeezed).iter().map(|s| js::trim(s).to_owned()).filter(|s| !s.is_empty()).collect();
    let i = list.iter().position(|s| WILL.is_match(s))?;
    let before = if i > 0 && WHY.is_match(&list[i - 1]) { format!("{} ", list[i - 1]) } else { String::new() };
    let quote = clean(&format!("{before}{}", list[i]), 300);
    (!quote.is_empty()).then_some(quote)
}

/// How long, written out ("1 hour", "1 hour 30 minutes", "45 minutes").
#[must_use]
pub fn lasting(sec: i64) -> String {
    let m = (js_round(sec as f64 / 60.0) as i64).max(1);
    let (h, mins) = (m / 60, m % 60);
    let mut parts = Vec::new();
    if h != 0 {
        parts.push(format!("{h} hour{}", if h == 1 { "" } else { "s" }));
    }
    if mins != 0 {
        parts.push(format!("{mins} minute{}", if mins == 1 { "" } else { "s" }));
    }
    parts.join(" ")
}

/// How long until, as said aloud ("30 minutes", "1 hour", "1 and a half hours").
#[must_use]
pub fn spoken_in(sec: i64) -> String {
    let m = (js_round(sec as f64 / 60.0) as i64).max(1);
    if m < 60 {
        let r = if m > 10 { (js_round(m as f64 / 5.0) as i64) * 5 } else { m };
        return format!("{r} minute{}", if r == 1 { "" } else { "s" });
    }
    let half = js_round(m as f64 / 30.0) / 2.0;
    let whole = half.floor();
    if (half - whole).abs() > f64::EPSILON {
        return format!("{whole} and a half hours");
    }
    format!("{whole} hour{}", if whole as i64 == 1 { "" } else { "s" })
}

/// One downtime (a `downtimes` row).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Incident {
    pub key: String,
    /// launcher | blizzard | forum | realms
    pub source: String,
    /// open | back | cancelled
    pub state: String,
    /// notice | realms | time | quiet
    pub closed_by: Option<String>,
    pub notice: Option<String>,
    pub link: Option<String>,
    pub thread: Option<String>,
    pub reports: Option<i64>,
    pub quote: Option<String>,
    pub realms: Option<String>,
    pub realms_down: bool,
    pub start_at: Option<i64>,
    pub end_at: Option<i64>,
    pub back_at: Option<i64>,
    pub created_at: i64,
    pub last_seen: i64,
    pub message_id: Option<String>,
    pub posted_at: Option<i64>,
    pub rendered: Option<String>,
    pub reminder_id: Option<String>,
}

/// What a downtime is about: Blizzard's notice, the status page, or players.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Notice,
    Realms,
    Players,
}

impl Incident {
    #[must_use]
    pub fn kind(&self) -> Kind {
        if self.notice.is_some() {
            Kind::Notice
        } else if self.realms.is_some() {
            Kind::Realms
        } else {
            Kind::Players
        }
    }
}

/// The card's text at `now`: plain and factual, Discord timestamps.
#[must_use]
pub fn downtime_text(i: &Incident, now: i64) -> String {
    let status = format!("[server status]({STATUS_PAGE})");
    let (s, e) = (i.start_at, i.end_at);
    let back = i.state == "back";
    let mut lines: Vec<String> = Vec::new();
    let thread = i.thread.as_ref().map(|t| format!("[players' thread]({t})"));
    let quote_line = |lines: &mut Vec<String>| {
        if let Some(q) = i.quote.as_deref().filter(|q| !q.is_empty()) {
            lines.push(format!("**Players quote the in-game notice** \"{q}\""));
        }
    };
    let footer = |parts: Vec<Option<String>>| format!("-# {}", parts.into_iter().flatten().collect::<Vec<_>>().join(" · "));
    match i.kind() {
        Kind::Notice => {
            // over by Blizzard's own estimate, nothing said it
            let guessed = back && i.closed_by.as_deref() == Some("time") && s.is_some() && e.is_some();
            lines.push(
                if guessed {
                    "### ✅ WoW Forever: servers should be back"
                } else if back {
                    "### ✅ WoW Forever: servers are back"
                } else if i.state == "cancelled" {
                    "### 🛠️ WoW Forever: maintenance notice taken down"
                } else {
                    "### 🛠️ WoW Forever: servers down for maintenance"
                }
                .to_owned(),
            );
            if guessed {
                lines.push(format!("**Down** <t:{}:t>–about <t:{}:t> (Blizzard's estimate)", s.unwrap_or(0), e.unwrap_or(0)));
            } else if back {
                lines.push(match (s, i.back_at) {
                    (Some(s), Some(b)) => format!("**Down** <t:{s}:t>–<t:{b}:t>"),
                    (None, Some(b)) => format!("**Back** since <t:{b}:t>"),
                    _ => "**Back** up".into(),
                });
            } else if i.state == "cancelled" {
                lines.push("Blizzard took the notice down before it started.".into());
            } else if let Some(s) = s.filter(|s| *s <= now) {
                lines.push(format!("**Down now** (your time), since <t:{s}:t>{}", e.map(|e| format!(", back about <t:{e}:R>")).unwrap_or_default()));
            } else if let Some(s) = s {
                lines.push(format!("**When** (your time) <t:{s}:F> (<t:{s}:R>){}", e.map(|e| format!(" until about <t:{e}:t>, roughly {}", lasting(e - s))).unwrap_or_default()));
            }
            lines.push(format!("**Blizzard says** (their time zone) \"{}\"", clean(i.notice.as_deref().unwrap_or_default(), 500)));
            if i.realms_down
                && let Some(r) = i.realms.as_deref().filter(|r| !r.is_empty())
            {
                lines.push(format!("**Server status** {} offline", clean(r, 200)));
            }
            quote_line(&mut lines);
            let where_ = match i.link.as_deref() {
                Some(link) if i.source == "blizzard" && !link.is_empty() => format!("[Blizzard's forum post]({link})"),
                _ => "Blizzard's launcher notice".into(),
            };
            lines.push(footer(vec![Some(where_), thread, Some(status)]));
        }
        Kind::Realms => {
            lines.push(if back { "### ✅ WoW Forever: realms are back online" } else { "### ⚠️ WoW Forever: realms offline" }.into());
            lines.push(match (back, s, i.back_at) {
                (true, Some(s), Some(b)) => format!("**Down** <t:{s}:t>–<t:{b}:t>"),
                _ => format!("**Offline** {}{}", clean(i.realms.as_deref().unwrap_or_default(), 200), s.map(|s| format!(", since <t:{s}:t>")).unwrap_or_default()),
            });
            if !back {
                lines.push("Blizzard's server status page shows it; no maintenance notice from Blizzard.".into());
            }
            quote_line(&mut lines);
            lines.push(footer(vec![Some("Blizzard's server status".into()), thread, Some(status)]));
        }
        Kind::Players => {
            lines.push(if back { "### ✅ WoW Forever: player reports have stopped" } else { "### ⚠️ WoW Forever: players report the servers going down" }.into());
            let n = i.reports.unwrap_or(BURST as i64);
            let since = s.unwrap_or(i.last_seen);
            lines.push(if back {
                format!("Players reported trouble from <t:{since}:t>; nothing new for an hour.")
            } else {
                format!("From player reports, not from Blizzard: {n} threads on the EU forum since <t:{since}:t>.")
            });
            quote_line(&mut lines);
            lines.push(footer(vec![thread, Some(status)]));
        }
    }
    lines.join("\n")
}

/// The card: components v2, NOT silent, the three of us mentioned in its last line so the new card
/// reaches us; nobody else can be pinged. An edit sends the same text and notifies nobody.
#[must_use]
pub fn downtime_card(i: &Incident, now: i64, trio: &[String]) -> Value {
    let ping = trio.iter().map(|p| format!("<@{p}>")).collect::<Vec<_>>().join(" ");
    let text = if ping.is_empty() { downtime_text(i, now) } else { format!("{}\n{ping}", downtime_text(i, now)) };
    json!({
        "flags": IS_COMPONENTS_V2,
        "allowed_mentions": { "parse": [], "users": trio },
        "components": [{ "type": 17, "accent_color": if i.state == "open" { OPEN_ACCENT } else { BACK_ACCENT }, "components": [{ "type": 10, "content": text }] }],
    })
}

/// The reminder's text, replying to the card (the three of us mentioned: it pings, once).
#[must_use]
pub fn reminder_text(start: i64, end: Option<i64>, trio: &[String]) -> String {
    let lasting = end.map(|e| format!(" for about {}", lasting(e - start))).unwrap_or_default();
    let ping = if trio.is_empty() { String::new() } else { format!(" {}", trio.iter().map(|p| format!("<@{p}>")).collect::<Vec<_>>().join(" ")) };
    format!("⏰ WoW Forever goes down <t:{start}:R> (<t:{start}:t>){lasting}.{ping}")
}

/// What's said aloud when a card goes out (`spokenFor`): plain, no emoji or markdown.
#[must_use]
pub fn spoken_for(i: &Incident, now: i64) -> String {
    use crate::lines::downtime as line;
    match (i.kind(), i.start_at) {
        (Kind::Players, _) => line::PLAYERS.into(),
        (Kind::Realms, _) => line::REALMS.into(),
        (Kind::Notice, None) => line::LATER.into(),
        (Kind::Notice, Some(s)) if s <= now => line::NOW.into(),
        (Kind::Notice, Some(s)) if s - now <= 2 * 3600 => line::SOON.replacen("{when}", &spoken_in(s - now), 1),
        (Kind::Notice, Some(_)) => line::LATER.into(),
    }
}

/// The bot's voice (botvoice.ts `say`, WP8): one line in a voice channel, through its 🔇 toggle.
#[async_trait]
pub trait Aloud: Send + Sync {
    /// Say `line` in `channel`; true when it was queued (a failure is logged, and false).
    async fn say(&self, channel: &str, line: &str, what: &str) -> bool;
}

// ---------------------------------------------------------------- the service

/// What one poll did (absent keys: nothing of that kind), keys in the order they were set.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PollResult(pub Map<String, Value>);

impl PollResult {
    fn push(&mut self, field: &str, item: String) {
        let list = self.0.entry(field.to_owned()).or_insert_with(|| Value::Array(Vec::new()));
        if let Value::Array(items) = list {
            items.push(Value::String(item));
        }
    }

    #[must_use]
    pub fn list(&self, field: &str) -> Vec<String> {
        self.0.get(field).and_then(Value::as_array).map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect()).unwrap_or_default()
    }

    #[must_use]
    pub fn to_json(&self) -> Value {
        Value::Object(self.0.clone())
    }
}

/// The test bot's stand-ins for the sources (each one given replaces that source).
#[derive(Clone, Debug, Default, Deserialize)]
pub struct ReplayInput {
    pub notice: Option<String>,
    pub topics: Option<Vec<ReplayTopic>>,
    pub realms: Option<Vec<Realm>>,
    /// true: forget the stand-ins, back to the real sources.
    pub live: Option<bool>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ReplayTopic {
    pub id: i64,
    pub title: String,
    pub created_at: Option<String>,
    pub minutes_ago: Option<f64>,
    pub slug: Option<String>,
    pub posts_count: Option<i64>,
    /// The opening post (else it's fetched).
    pub text: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Realm {
    pub name: String,
    pub online: bool,
}

/// What the test bot keeps in `downtime_replay`.
#[derive(Clone, Debug, Default)]
struct Replay {
    notice: Option<String>,
    topics: Option<Vec<ForumTopic>>,
    realms: Option<Vec<Realm>>,
}

fn decode_replay(value: &Value) -> Option<Replay> {
    let obj = value.as_object()?;
    let notice = match obj.get("notice") {
        None => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => return None,
    };
    let topics = match obj.get("topics") {
        None => None,
        Some(v) => Some(serde_json::from_value::<Vec<ForumTopic>>(v.clone()).ok()?),
    };
    let realms = match obj.get("realms") {
        None => None,
        Some(v) => Some(serde_json::from_value::<Vec<Realm>>(v.clone()).ok()?),
    };
    Some(Replay { notice, topics, realms })
}

fn topic_link(x: &ForumTopic) -> String {
    format!("{FORUM}/t/{}/{}", if x.slug.is_empty() { "topic" } else { &x.slug }, x.id)
}

/// `textKey`: a 31-hash of the text in base 36.
fn text_key(text: &str) -> String {
    let mut x: i32 = 0;
    for unit in text.encode_utf16() {
        x = x.wrapping_mul(31).wrapping_add(i32::from(unit));
    }
    let mut n = x as u32;
    if n == 0 {
        return "0".into();
    }
    let mut digits = Vec::new();
    while n > 0 {
        digits.push(std::char::from_digit(n % 36, 36).expect("a digit"));
        n /= 36;
    }
    digits.iter().rev().collect()
}

/// The service (one per process: its waits and back-offs live in memory, as in Node).
pub struct Downtime {
    config: AppConfig,
    clock: Clock,
    outbound: Arc<dyn Outbound>,
    discord: Arc<dyn DiscordApi>,
    background: Arc<Background>,
    presence: Arc<Presence>,
    time: Arc<LocalTime>,
    aloud: Option<Arc<dyn Aloud>>,
    turn: tokio::sync::Mutex<()>,
    busy: Arc<AtomicBool>,
    memory: Mutex<Memory>,
}

/// When each slower source may be asked next (a restart asks again at once: harmless).
struct Memory {
    forum_next: i64,
    forum_wait: i64,
    realms_next: i64,
    realms_broken: bool,
    /// Threads whose opening post was read for a quote.
    quoted: HashSet<i64>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

const COLUMNS: &str = "key, source, state, closed_by, notice, link, thread, reports, quote, realms, realms_down, start_at, end_at, back_at, created_at, last_seen, message_id, posted_at, rendered, reminder_id";

fn incident_of(row: &laravel::db::AnyRow) -> laravel::Result<Incident> {
    Ok(Incident {
        key: row.try_get("key")?,
        source: row.try_get("source")?,
        state: row.try_get("state")?,
        closed_by: row.try_get("closed_by")?,
        notice: row.try_get("notice")?,
        link: row.try_get("link")?,
        thread: row.try_get("thread")?,
        reports: row.try_get::<Option<i32>>("reports")?.map(i64::from),
        quote: row.try_get("quote")?,
        realms: row.try_get("realms")?,
        realms_down: row.try_get("realms_down")?,
        start_at: row.try_get("start_at")?,
        end_at: row.try_get("end_at")?,
        back_at: row.try_get("back_at")?,
        created_at: row.try_get("created_at")?,
        last_seen: row.try_get("last_seen")?,
        message_id: row.try_get("message_id")?,
        posted_at: row.try_get("posted_at")?,
        rendered: row.try_get("rendered")?,
        reminder_id: row.try_get("reminder_id")?,
    })
}

/// The downtimes of the last two weeks, newest first.
async fn recent(t: i64) -> laravel::Result<Vec<Incident>> {
    let since = t - RECENT;
    let sql = format!("SELECT {COLUMNS} FROM downtimes WHERE created_at >= $1 ORDER BY created_at DESC, key DESC");
    let rows = db::default_connection()?.query(sqlx::AssertSqlSafe(sql)).bind(since).select().await?;
    rows.iter().map(incident_of).collect()
}

/// A new downtime; false when its key is taken (another copy, or before a restart).
async fn create(i: &Incident) -> laravel::Result<bool> {
    let (key, source, state, notice, link, thread, quote, realms) = (&i.key, &i.source, &i.state, &i.notice, &i.link, &i.thread, &i.quote, &i.realms);
    let reports = i.reports.map(|r| r as i32);
    let (realms_down, start_at, end_at, created_at, last_seen) = (i.realms_down, i.start_at, i.end_at, i.created_at, i.last_seen);
    let row = db::query!(
        "INSERT INTO downtimes (key, source, state, notice, link, thread, reports, quote, realms, realms_down, start_at, end_at, created_at, last_seen)
         VALUES ({key}, {source}, {state}, {notice}, {link}, {thread}, {reports}, {quote}, {realms}, {realms_down}, {start_at}, {end_at}, {created_at}, {last_seen})
         ON CONFLICT DO NOTHING RETURNING key"
    )
    .insert_returning()
    .await?;
    Ok(row.is_some())
}

/// Write back what a step changed (the columns the poll's steps change; the card's claims are
/// written on their own).
async fn save(i: &Incident) -> laravel::Result<()> {
    let (key, source, state, closed_by, notice, link, thread, quote, realms) = (&i.key, &i.source, &i.state, &i.closed_by, &i.notice, &i.link, &i.thread, &i.quote, &i.realms);
    let reports = i.reports.map(|r| r as i32);
    let (realms_down, start_at, end_at, back_at, last_seen) = (i.realms_down, i.start_at, i.end_at, i.back_at, i.last_seen);
    db::query!(
        "UPDATE downtimes SET source = {source}, state = {state}, closed_by = {closed_by}, notice = {notice}, link = {link}, thread = {thread},
         reports = {reports}, quote = {quote}, realms = {realms}, realms_down = {realms_down}, start_at = {start_at}, end_at = {end_at},
         back_at = {back_at}, last_seen = {last_seen} WHERE key = {key}"
    )
    .update()
    .await?;
    Ok(())
}

/// A downtime's own span for matching: its window, or from its start to an hour after it was
/// last seen.
fn span_of(i: &Incident) -> (i64, i64) {
    (i.start_at.unwrap_or(i.created_at), i.end_at.unwrap_or_else(|| i.last_seen.max(i.back_at.unwrap_or(0)) + 3600))
}

fn overlaps(i: &Incident, w: &Window) -> bool {
    let (start, end) = span_of(i);
    start <= w.end.unwrap_or(w.start + 3600) && w.start <= end
}

/// A downtime going on now, or starting within two hours.
fn current(i: &Incident, t: i64) -> bool {
    i.state == "open" && i.start_at.is_none_or(|s| s <= t + 2 * 3600)
}

impl Downtime {
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn new(
        config: AppConfig,
        clock: Clock,
        outbound: Arc<dyn Outbound>,
        discord: Arc<dyn DiscordApi>,
        background: Arc<Background>,
        presence: Arc<Presence>,
        time: Arc<LocalTime>,
        aloud: Option<Arc<dyn Aloud>>,
    ) -> Self {
        Self {
            config,
            clock,
            outbound,
            discord,
            background,
            presence,
            time,
            aloud,
            turn: tokio::sync::Mutex::new(()),
            busy: Arc::new(AtomicBool::new(false)),
            memory: Mutex::new(Memory { forum_next: 0, forum_wait: FORUM_EVERY, realms_next: 0, realms_broken: false, quoted: HashSet::new() }),
        }
    }

    async fn get(&self, request: Request) -> Result<crate::outbound::Response, String> {
        match self.clock.timeout(TIMEOUT, self.outbound.send(request.header("User-Agent", UA))).await {
            Err(t) => Err(t.to_string()),
            Ok(Err(e)) => Err(e.to_string()),
            Ok(Ok(res)) => Ok(res),
        }
    }

    /// The launcher's notice: `Some("")` none, `None` no answer.
    async fn launcher(&self) -> Option<String> {
        match self.get(Request::new("GET", LAUNCHER)).await {
            Err(e) => {
                tracing::info!("downtime: the launcher's notice failed {e}");
                None
            }
            Ok(res) if res.status != 200 => {
                tracing::info!("downtime: the launcher's notice answered {}", res.status);
                None
            }
            Ok(res) => Some(plain(&res.text())),
        }
    }

    async fn forum_listing(&self) -> Option<Vec<ForumTopic>> {
        let res = match self.get(Request::new("GET", FORUM_LATEST)).await {
            Err(e) => {
                tracing::info!("downtime: the forum's listing failed {e}");
                return None;
            }
            Ok(res) => res,
        };
        if res.status != 200 {
            tracing::info!("downtime: the forum's listing answered {}", res.status);
            return None;
        }
        let topics = res.json().ok().and_then(|v| v.get("topic_list")?.get("topics")?.as_array().cloned());
        let Some(topics) = topics else {
            tracing::info!("downtime: the forum's listing wasn't the listing");
            return None;
        };
        let mut out = Vec::new();
        for x in &topics {
            let (Some(id), Some(title), Some(created)) = (x.get("id").and_then(Value::as_f64), x.get("title").and_then(Value::as_str), x.get("created_at").and_then(Value::as_str)) else {
                tracing::info!("downtime: the forum's listing wasn't the listing");
                return None;
            };
            // a topic whose time can't be read is never part of a burst
            let Some(created_at) = js::unix(created) else { continue };
            out.push(ForumTopic {
                id: id as i64,
                title: title.to_owned(),
                created_at,
                posts_count: x.get("posts_count").and_then(Value::as_f64).map_or(1, |n| n as i64),
                slug: x.get("slug").and_then(Value::as_str).unwrap_or_default().to_owned(),
                text: None,
            });
        }
        Some(out)
    }

    async fn opening_post(&self, x: &ForumTopic) -> Option<String> {
        static QUOTE: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)</?(?:blockquote|aside)(?:\s[^>]*)?>"));
        if let Some(text) = &x.text {
            return Some(text.clone());
        }
        let res = match self.get(Request::new("GET", format!("{FORUM}/t/{}.json", x.id))).await {
            Err(e) => {
                tracing::info!("downtime: the thread {} failed {e}", x.id);
                return None;
            }
            Ok(res) => res,
        };
        if res.status != 200 {
            return None;
        }
        let cooked = res.json().ok()?.get("post_stream")?.get("posts")?.as_array()?.first()?.get("cooked")?.as_str()?.to_owned();
        // a quote block ends where the player's own words start again
        Some(plain(&QUOTE.replace_all(&cooked, " \" ")))
    }

    /// The realms the status page shows (`None`: no answer; that it stopped working is said once).
    async fn realm_status(&self) -> Option<Vec<Realm>> {
        let query = json!({
            "variables": { "input": { "compoundRegionGameVersionSlug": "forever-eu" } },
            "extensions": { "persistedQuery": { "version": 1, "sha256Hash": REALMS_HASH } },
        });
        let got = match self.get(Request::new("POST", REALMS).json(&query)).await {
            Ok(res) if res.status == 200 => res.json().ok().and_then(|v| serde_json::from_value::<Vec<Realm>>(v.get("data")?.get("Realms")?.clone()).ok()),
            _ => None,
        };
        let mut memory = lock(&self.memory);
        match got.filter(|r| !r.is_empty()) {
            None => {
                if !std::mem::replace(&mut memory.realms_broken, true) {
                    tracing::info!("downtime: the realm status page's query isn't answering; carrying on without it");
                }
                None
            }
            Some(realms) => {
                if std::mem::replace(&mut memory.realms_broken, false) {
                    tracing::info!("downtime: the realm status page answers again");
                }
                Some(realms)
            }
        }
    }

    async fn read_replay() -> laravel::Result<Option<Replay>> {
        Ok(settings::get(REPLAY).await?.as_ref().and_then(decode_replay))
    }

    // ---------------------------------------------------------------- the downtimes

    /// Blizzard's notice: the downtime it's about (the same text, a window that overlaps, or the
    /// one going on when it gives no times), updated; or a new one. The launcher's word is final
    /// on the times; a forum post only fills in what's missing.
    async fn notice_seen(&self, text: &str, source: &str, t: i64, link: Option<&str>) -> laravel::Result<()> {
        let w = notice_window(text, t);
        let rows = recent(t).await?;
        let matched = rows.iter().find(|i| i.notice.as_deref() == Some(text)).or_else(|| match &w {
            Some(w) => rows.iter().find(|i| overlaps(i, w)),
            None => rows.iter().find(|i| current(i, t)),
        });
        // a notice whose announced end has already passed never makes a new card or a ping
        if let Some(w) = &w
            && w.end.unwrap_or(w.start + 3600) <= t
            && matched.is_none()
        {
            return Ok(());
        }
        let Some(m) = matched else {
            let key = format!("notice:{}", w.map_or_else(|| text_key(text), |w| w.start.to_string()));
            create(&Incident {
                key,
                source: source.into(),
                state: "open".into(),
                notice: Some(text.into()),
                link: link.map(str::to_owned),
                start_at: w.map(|w| w.start),
                end_at: w.and_then(|w| w.end),
                created_at: t,
                last_seen: t,
                ..Incident::default()
            })
            .await?;
            return Ok(());
        };
        // the notice back after it went, or a new text with a later end after the old end passed
        // (extended): open again; the same text still up after its end changes nothing
        let extended = m.closed_by.as_deref() == Some("time")
            && w.and_then(|w| w.end).is_some_and(|we| m.end_at.is_some_and(|me| we > me) && t <= we + OVER_AFTER_END);
        let reopen = m.state != "open"
            && source == "launcher"
            && ((m.closed_by.as_deref() == Some("notice") && m.end_at.is_none_or(|e| t < e)) || extended);
        let launcher_wins = source == "launcher";
        let mut next = m.clone();
        next.last_seen = t;
        if launcher_wins || m.notice.is_none() {
            next.notice = Some(text.to_owned());
        }
        if launcher_wins {
            next.source = "launcher".into();
        } else if m.source == "forum" || m.source == "realms" {
            next.source = source.into();
            next.link = link.map(str::to_owned);
        }
        if let Some(w) = w
            && (launcher_wins || m.start_at.is_none() || m.source == "forum" || m.source == "realms")
        {
            next.start_at = Some(w.start);
            next.end_at = w.end;
        }
        if reopen {
            next.state = "open".into();
            next.closed_by = None;
            next.back_at = None;
        }
        save(&next).await
    }

    /// The launcher shows no notice: its downtime is over (or, before it started, called off).
    async fn notice_gone(&self, t: i64) -> laravel::Result<()> {
        for mut i in recent(t).await? {
            if i.state != "open" || i.source != "launcher" {
                continue;
            }
            let started = i.start_at.is_none_or(|s| t >= s);
            if started {
                i.state = "back".into();
                i.closed_by = Some("notice".into());
                i.back_at = Some(t);
            } else {
                i.state = "cancelled".into();
                i.closed_by = Some("notice".into());
            }
            save(&i).await?;
        }
        Ok(())
    }

    async fn realms_seen(&self, realms: &[Realm], t: i64) -> laravel::Result<Vec<String>> {
        let offline: Vec<String> = realms.iter().filter(|r| !r.online).map(|r| r.name.clone()).collect();
        let rows = recent(t).await?;
        if offline.is_empty() {
            // every realm back online: what they were down for is over
            for i in rows.iter().filter(|i| i.state == "open" && i.realms_down) {
                let mut i = i.clone();
                i.realms_down = false;
                i.state = "back".into();
                i.closed_by = Some("realms".into());
                i.back_at = Some(t);
                save(&i).await?;
            }
            return Ok(offline);
        }
        let names = offline.join(", ");
        match rows.iter().find(|x| current(x, t)) {
            Some(i) => {
                let mut i = i.clone();
                i.realms = Some(names);
                i.realms_down = true;
                i.last_seen = t;
                if i.start_at.is_none_or(|s| s > t) {
                    i.start_at = Some(t);
                }
                save(&i).await?;
            }
            None => {
                create(&Incident {
                    key: format!("realms:{}", t - t.rem_euclid(600)),
                    source: "realms".into(),
                    state: "open".into(),
                    realms: Some(names),
                    realms_down: true,
                    start_at: Some(t),
                    created_at: t,
                    last_seen: t,
                    ..Incident::default()
                })
                .await?;
            }
        }
        Ok(offline)
    }

    async fn burst_seen(&self, b: &Burst, t: i64) -> laravel::Result<()> {
        let rows = recent(t).await?;
        let open = rows.iter().find(|i| current(i, t));
        // a burst within an hour after a downtime ended is its aftermath, not a new one
        let after = rows.iter().find(|i| i.state == "back" && b.first <= i.back_at.or(i.end_at).unwrap_or(i.last_seen) + 3600);
        if open.is_none() && after.is_some() {
            return Ok(());
        }
        let link = topic_link(&b.busiest);
        let first_key = format!("forum:{}", b.topics[0].id);
        let known = open.or_else(|| rows.iter().find(|i| i.key == first_key)).and_then(|i| i.quote.clone());
        let quote = match known {
            Some(q) => Some(q),
            None => self.quote_from(b).await,
        };
        if let Some(open) = open {
            let mut i = open.clone();
            if i.thread.is_none() {
                i.thread = Some(link);
            }
            i.reports = Some(i.reports.unwrap_or(0).max(b.count as i64));
            if quote.is_some() && open.quote.as_deref().is_none_or(str::is_empty) {
                i.quote = quote;
            }
            if open.source == "forum" {
                i.last_seen = t;
            }
            return save(&i).await;
        }
        create(&Incident {
            key: first_key,
            source: "forum".into(),
            state: "open".into(),
            thread: Some(link),
            reports: Some(b.count as i64),
            quote,
            start_at: Some(b.first),
            created_at: t,
            last_seen: t,
            ..Incident::default()
        })
        .await?;
        Ok(())
    }

    /// The in-game notice quoted in the burst's busiest thread (its opening post read once at most).
    async fn quote_from(&self, b: &Burst) -> Option<String> {
        if !lock(&self.memory).quoted.insert(b.busiest.id) {
            return None;
        }
        let text = self.opening_post(&b.busiest).await?;
        quoted_notice(&text)
    }

    /// What time alone ends: a notice that went quiet after its end, Blizzard's post with no times,
    /// players who stopped reporting.
    async fn close_by_time(&self, t: i64) -> laravel::Result<()> {
        for mut i in recent(t).await? {
            if i.state != "open" || i.realms_down {
                continue;
            }
            if let Some(end) = i.end_at.filter(|e| t > e + OVER_AFTER_END) {
                (i.state, i.closed_by, i.back_at) = ("back".into(), Some("time".into()), Some(end));
            } else if i.end_at.is_none() && i.source == "blizzard" && t - i.created_at > UNTIMED_LIFE {
                (i.state, i.closed_by, i.back_at) = ("back".into(), Some("time".into()), Some(t));
            } else if i.source == "forum" && t - i.last_seen > QUIET {
                (i.state, i.closed_by, i.back_at) = ("back".into(), Some("quiet".into()), Some(i.last_seen));
            } else {
                continue;
            }
            save(&i).await?;
        }
        Ok(())
    }

    // ---------------------------------------------------------------- the card, the reminder, the voice

    /// Where most of us are in voice (`None`: nobody, or we can't see).
    fn our_channel(&self) -> Option<String> {
        if !self.presence.is_ready() {
            return None;
        }
        let mut counts: Vec<(String, usize)> = Vec::new();
        for p in crate::config::players(&self.config) {
            if let Some(ch) = self.presence.last_known(&p) {
                match counts.iter_mut().find(|(c, _)| *c == ch) {
                    Some(slot) => slot.1 += 1,
                    None => counts.push((ch, 1)),
                }
            }
        }
        counts.sort_by_key(|c| std::cmp::Reverse(c.1));
        counts.into_iter().next().map(|(c, _)| c)
    }

    /// The card's claim → post → its id (`None`: someone else has it).
    async fn post_card(&self, ch: &str, i: &Incident, t: i64, us: &[String], text: &str) -> Result<Option<String>, String> {
        let key = &i.key;
        let claim = db::query!("UPDATE downtimes SET message_id = 'posting' WHERE key = {key} AND message_id IS NULL").update().await.map_err(|e| e.to_string())?;
        if claim == 0 {
            return Ok(None);
        }
        let msg = match self.discord.create_message(ch, downtime_card(i, t, us)).await {
            Ok(msg) => msg,
            Err(e) => {
                db::query!("UPDATE downtimes SET message_id = NULL WHERE key = {key}").update().await.map_err(|e| e.to_string())?;
                return Err(e.to_string());
            }
        };
        let id = msg.id;
        db::query!("UPDATE downtimes SET message_id = {id}, posted_at = {t}, rendered = {text} WHERE key = {key}").update().await.map_err(|e| e.to_string())?;
        Ok(Some(id))
    }

    /// The reminder's claim → post → its id (`None`: someone else has it).
    async fn post_reminder(&self, ch: &str, i: &Incident, s: i64, t: i64, us: &[String], card: &str) -> Result<Option<String>, String> {
        let key = &i.key;
        let claim = db::query!("UPDATE downtimes SET reminder_id = 'posting' WHERE key = {key} AND reminder_id IS NULL").update().await.map_err(|e| e.to_string())?;
        if claim == 0 {
            return Ok(None);
        }
        // at night (00:00–08:00 here) the reminder wakes nobody, unless one of us is in voice right now
        let night = self.time.at(t).hour < QUIET_UNTIL && self.our_channel().is_none();
        let mentioned: Vec<String> = if night { Vec::new() } else { us.to_vec() };
        let mut body = Map::new();
        body.insert("content".into(), Value::String(reminder_text(s, i.end_at, &mentioned)));
        body.insert("allowed_mentions".into(), json!({ "parse": [], "users": mentioned }));
        if night {
            body.insert("flags".into(), json!(SILENT));
        }
        body.insert("message_reference".into(), json!({ "message_id": card, "fail_if_not_exists": false }));
        let msg = match self.discord.create_message(ch, Value::Object(body)).await {
            Ok(msg) => msg,
            Err(e) => {
                db::query!("UPDATE downtimes SET reminder_id = NULL WHERE key = {key}").update().await.map_err(|e| e.to_string())?;
                return Err(e.to_string());
            }
        };
        let id = msg.id;
        db::query!("UPDATE downtimes SET reminder_id = {id} WHERE key = {key}").update().await.map_err(|e| e.to_string())?;
        Ok(Some(id))
    }

    /// Each downtime's card: posted once (claimed), edited when its text changes; the reminder once.
    async fn publish(&self, ch: &str, t: i64, out: &mut PollResult) -> laravel::Result<()> {
        let us = crate::config::players(&self.config);
        for i in recent(t).await? {
            let text = downtime_text(&i, t);
            let key = i.key.clone();
            let Some(message_id) = i.message_id.clone() else {
                if i.state != "open" {
                    continue; // over before its card could go out
                }
                // claim → post → its id; a refused post gives the claim back (tried again next minute);
                // any failure in it (the database's too) is logged and tried again next minute
                let id = match self.post_card(ch, &i, t, &us, &text).await {
                    Ok(Some(id)) => id,
                    Ok(None) => continue,
                    Err(e) => {
                        tracing::info!("downtime: the card for {key} wasn't posted {e}");
                        continue;
                    }
                };
                out.push("posted", key.clone());
                tracing::info!("downtime: posted {key} {id}");
                if let (Some(aloud), Some(channel)) = (&self.aloud, self.our_channel())
                    && aloud.say(&channel, &spoken_for(&i, t), &format!("downtime {key}")).await
                {
                    out.push("spoken", key.clone());
                }
                continue;
            };
            if message_id == "posting" {
                continue;
            }
            if i.rendered.as_deref() != Some(text.as_str()) {
                let card = downtime_card(&i, t, &us);
                let body = json!({ "flags": IS_COMPONENTS_V2, "allowed_mentions": { "parse": [] }, "components": card["components"] });
                let done = match self.discord.edit_message(ch, &message_id, body).await {
                    Ok(_) => true,
                    // a card someone deleted stays deleted; anything else is tried again next minute
                    Err(e) if e.is_not_found() => {
                        tracing::info!("downtime: the card for {key} is gone");
                        true
                    }
                    Err(e) => {
                        tracing::info!("downtime: the card for {key} wasn't edited {e}");
                        false
                    }
                };
                if done {
                    db::query!("UPDATE downtimes SET rendered = {text} WHERE key = {key}").update().await?;
                    out.push("edited", key.clone());
                }
            }
            let Some(s) = i.start_at else { continue };
            let due = i.state == "open" && i.reminder_id.is_none() && i.posted_at.is_some_and(|p| s - p >= REMIND_IF_POSTED) && t >= s - REMIND_BEFORE && t < s;
            if !due {
                continue;
            }
            match self.post_reminder(ch, &i, s, t, &us, &message_id).await {
                Ok(Some(_)) => {}
                Ok(None) => continue,
                Err(e) => {
                    tracing::info!("downtime: the reminder for {key} wasn't posted {e}");
                    continue;
                }
            }
            out.push("reminded", key.clone());
            if let (Some(aloud), Some(channel)) = (&self.aloud, self.our_channel())
                && aloud.say(&channel, &crate::lines::downtime::SOON.replacen("{when}", &spoken_in(s - t), 1), &format!("downtime reminder {key}")).await
            {
                out.push("spoken", format!("{key} reminder"));
            }
        }
        Ok(())
    }

    // ---------------------------------------------------------------- the poll

    async fn once(&self, ch: &str, t: i64, force: bool) -> laravel::Result<PollResult> {
        let mut out = PollResult::default();
        let replay = if self.config.news_backtest_post { Self::read_replay().await? } else { None };
        // 1. the launcher, every minute
        let notice = match replay.as_ref().and_then(|r| r.notice.clone()) {
            Some(n) => Some(n),
            None => self.launcher().await,
        };
        if let Some(n) = &notice {
            out.0.insert("notice".into(), Value::String(n.clone()));
            if n.is_empty() {
                self.notice_gone(t).await?;
            } else {
                self.notice_seen(n, "launcher", t, None).await?;
            }
        }
        // 2. Blizzard's own forum posts about maintenance (news.rs collects them, hourly)
        let since = t - 86_400;
        let posts = db::query!(
            "SELECT title, body, link FROM news_stories WHERE source = 'blizzard' AND reason = 'downtime notice' AND created_at >= {since}"
        )
        .select()
        .await?;
        for p in posts {
            let (title, body, link): (String, String, String) = (p.try_get("title")?, p.try_get("body")?, p.try_get("link")?);
            self.notice_seen(js::trim(&format!("{title}. {body}")), "blizzard", t, Some(&link)).await?;
        }
        // 3. the status page, every 2 minutes
        let realms_given = replay.as_ref().and_then(|r| r.realms.clone());
        if realms_given.is_some() || force || t >= lock(&self.memory).realms_next {
            let realms = match realms_given {
                Some(r) => Some(r),
                None => self.realm_status().await,
            };
            lock(&self.memory).realms_next = t + if realms.is_none() { REALMS_BROKEN_WAIT } else { REALMS_EVERY };
            if let Some(realms) = realms {
                let offline = self.realms_seen(&realms, t).await?;
                out.0.insert("offline".into(), json!(offline));
            }
        }
        // 4. the players, every 2 minutes, backing off while the forum won't answer
        let topics_given = replay.as_ref().and_then(|r| r.topics.clone());
        if topics_given.is_some() || force || t >= lock(&self.memory).forum_next {
            let topics = match topics_given {
                Some(x) => Some(x),
                None => self.forum_listing().await,
            };
            {
                let mut memory = lock(&self.memory);
                let wait = if topics.is_none() { FORUM_MAX_WAIT.min(memory.forum_wait * 2) } else { FORUM_EVERY };
                memory.forum_wait = wait;
                memory.forum_next = t + wait;
            }
            if let Some(b) = topics.as_deref().and_then(|x| burst_of(x, t)) {
                out.0.insert("burst".into(), json!(b.count));
                self.burst_seen(&b, t).await?;
            }
        }
        self.close_by_time(t).await?;
        self.publish(ch, t, &mut out).await?;
        Ok(out)
    }

    /// One poll now; `force`: every source, whenever it was last asked. No channel: `{}`.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn poll(&self, at: Option<i64>, force: bool) -> laravel::Result<PollResult> {
        let Some(channel) = self.config.news_channel_id.clone() else { return Ok(PollResult::default()) };
        let t = at.unwrap_or_else(|| self.clock.now_sec());
        let _turn = self.turn.lock().await;
        self.once(&channel, t, force).await
    }

    /// Minute job: a poll in the background (one at a time). No channel configured: nothing.
    pub fn check(self: &Arc<Self>) -> Value {
        if self.config.news_channel_id.is_none() || self.busy.swap(true, Ordering::SeqCst) {
            return json!({});
        }
        let me = self.clone();
        let busy = self.busy.clone();
        self.background.run("the downtime poll", async move {
            match me.poll(None, false).await {
                Ok(r) => {
                    if r.0.keys().any(|k| k != "notice" && k != "offline") {
                        tracing::info!("downtime {}", crate::json::json_text(&r.to_json()));
                    }
                }
                Err(e) => tracing::info!("downtime: the poll failed, trying again next minute: {e}"),
            }
            busy.store(false, Ordering::SeqCst);
            Ok::<(), crate::alerts::Problem>(())
        });
        json!({ "checking": true })
    }

    /// POST /admin/news {"downtime": …} on the test bot: the sources' stand-ins, then a poll
    /// (`None`: not here).
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn replay(&self, input: &ReplayInput) -> laravel::Result<Option<PollResult>> {
        if !self.config.news_backtest_post {
            return Ok(None);
        }
        let t = self.clock.now_sec();
        if input.live == Some(true) {
            settings::delete(REPLAY).await?;
        } else {
            let mut value = match settings::get(REPLAY).await?.as_ref().and_then(decode_replay) {
                Some(_) => settings::get(REPLAY).await?.and_then(|v| v.as_object().cloned()).unwrap_or_default(),
                None => Map::new(),
            };
            if let Some(n) = &input.notice {
                value.insert("notice".into(), json!(n));
            }
            if let Some(topics) = &input.topics {
                let list: Vec<Value> = topics
                    .iter()
                    .map(|x| {
                        let created_at = match &x.created_at {
                            Some(iso) => js::unix(iso).map_or(Value::Null, |u| json!(u)),
                            None => json!(t - js_round(x.minutes_ago.unwrap_or(0.0) * 60.0) as i64),
                        };
                        let mut topic = Map::new();
                        topic.insert("id".into(), json!(x.id));
                        topic.insert("title".into(), json!(x.title));
                        topic.insert("created_at".into(), created_at);
                        topic.insert("posts_count".into(), json!(x.posts_count.unwrap_or(1)));
                        topic.insert("slug".into(), json!(x.slug.clone().unwrap_or_else(|| "topic".into())));
                        if let Some(text) = &x.text {
                            topic.insert("text".into(), json!(text));
                        }
                        Value::Object(topic)
                    })
                    .collect();
                value.insert("topics".into(), Value::Array(list));
            }
            if let Some(realms) = &input.realms {
                value.insert("realms".into(), json!(realms));
            }
            settings::put_db_now(REPLAY, &Value::Object(value)).await?;
        }
        self.poll(Some(t), true).await.map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_key_is_the_31_hash_in_base_36() {
        // (Math.imul(x, 31) + c) | 0, then >>> 0 in base 36
        assert_eq!(text_key("a"), "2p");
        assert_eq!(text_key(""), "0");
    }

    #[test]
    fn sentences_split_after_punctuation_and_at_quotes() {
        assert_eq!(sentences("a. b \"c\" d"), vec!["a.", "b ", "c", " d"]);
    }
}
