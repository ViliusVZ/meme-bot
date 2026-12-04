//! Port of `activity.ts`: 📊 voice time and game stats: calls, hours together, games played, when
//! we play.
//!
//! Tracking: live.rs calls [`Activity::track`] on every join, leave and move, plus a heartbeat
//! every minute while anyone is in voice. Each player's stretch in one channel is a segment:
//! started_at → ended_at, to the second. A segment in a game room carries that room's game; the
//! Lobby and other channels count as hanging out. If the bot was away (a restart), a segment that
//! ended unseen counts until a minute past its last sighting.
//!
//! Stats: a call is a stretch where at least two of us are in the same channel (hopping from the
//! Lobby into a game room together doesn't end it). Game time is time together in that game's
//! room. Periods are local (Europe/Vilnius) weeks (Mon–Sun), months and years. 📊 Stats on the
//! panel or /gamestats shows any period; a recap is posted in #game-night after each week, month
//! and year.

use std::sync::Arc;

use laravel::db;
use serde_json::{Map, Value, json};

use crate::clock::Clock;
use crate::config::{AppConfig, players};
use crate::discord::{DiscordApi, EPHEMERAL, IS_COMPONENTS_V2};
use crate::games::Games;
use crate::live::Where;
use crate::localtime::{Local, calendar, local_at, wall_to_unix_in};
use crate::voice::{Result, uninterruptible};

/// Heartbeat while anyone's in voice; a segment that ended unseen counts this long past its last
/// sighting.
pub const POLL: i64 = 60;
/// Longer than this since the last sighting and we can't vouch for the time in between.
pub const GAP: i64 = 150;
/// Together again within this, in any channel → still the same call.
pub const CALL_GAP: i64 = 180;

fn mention(u: &str) -> String {
    format!("<@{u}>")
}

/// A row of `voice_segments` (`Segment`).
#[derive(Clone, Debug, PartialEq, Eq, db::FromRow)]
pub struct Segment {
    pub id: i32,
    pub user_id: String,
    pub channel_id: String,
    pub game: Option<String>,
    pub started_at: i64,
    pub last_seen: i64,
    pub ended_at: Option<i64>,
    pub open: bool,
}

/// The bot's time zone and the current unix second (`When`).
#[derive(Clone, Debug)]
pub struct When {
    pub zone: String,
    pub now: i64,
}

fn local_of(w: &When, sec: i64) -> Local {
    local_at(&w.zone, sec * 1000)
}

// ---------------------------------------------------------------- periods

/// A period's bounds (unix seconds).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Period {
    pub from: i64,
    pub to: i64,
}

/// Local period bounds; `offset` -1 is the one before the current one. `kind` is "week",
/// "month", "year", or anything else (all time: the admin route passes it unchecked).
#[must_use]
pub fn period_at(w: &When, kind: &str, offset: i64) -> Period {
    let l = local_of(w, w.now);
    let z = w.zone.as_str();
    match kind {
        "week" => {
            let dow = calendar(l.y, l.m, l.d, 0).monday_first; // Monday = 0
            let monday = l.d - dow + 7 * offset;
            Period { from: wall_to_unix_in(z, l.y, l.m, monday, 0, 0), to: wall_to_unix_in(z, l.y, l.m, monday + 7, 0, 0) }
        }
        "month" => Period { from: wall_to_unix_in(z, l.y, l.m + offset, 1, 0, 0), to: wall_to_unix_in(z, l.y, l.m + offset + 1, 1, 0, 0) },
        "year" => Period { from: wall_to_unix_in(z, l.y + offset, 1, 1, 0, 0), to: wall_to_unix_in(z, l.y + offset + 1, 1, 1, 0, 0) },
        _ => Period { from: 0, to: w.now + 1 },
    }
}

const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
/// en-GB's short months (CLDR: "Sept").
const SHORT_MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sept", "Oct", "Nov", "Dec"];

fn month_index(m: i64) -> usize {
    usize::try_from(m - 1).unwrap_or(0).min(11)
}

fn period_label(zone: &str, kind: &str, offset: i64, from: i64, to: i64, plain: bool) -> String {
    let offset = if plain { -99 } else { offset }; // no "This week ·" prefix
    let f = local_at(zone, from * 1000);
    match kind {
        "all" => "All time".into(),
        "year" => {
            if offset == 0 {
                format!("This year · {}", f.y)
            } else {
                f.y.to_string()
            }
        }
        "month" => {
            let prefix = match offset {
                0 => "This month · ",
                -1 => "Last month · ",
                _ => "",
            };
            format!("{prefix}{} {}", MONTHS[month_index(f.m)], f.y)
        }
        // a week (and a kind we don't know, as before)
        _ => {
            let t = local_at(zone, (to - 1) * 1000);
            let range = format!("{} {} – {} {}", f.d, SHORT_MONTHS[month_index(f.m)], t.d, SHORT_MONTHS[month_index(t.m)]);
            let prefix = match offset {
                0 => "This week · ",
                -1 => "Last week · ",
                _ => "",
            };
            format!("{prefix}{range}")
        }
    }
}

// ---------------------------------------------------------------- crunching

/// A segment cut to the period, with its end.
#[derive(Clone, Debug)]
struct Seg {
    user_id: String,
    channel_id: String,
    game: Option<String>,
    started_at: i64,
    end: i64,
}

#[derive(Clone, Debug)]
struct Interval {
    start: i64,
    end: i64,
    who: Vec<String>,
    channel: String,
    game: Option<String>,
}

/// A call (`Call`): who was in it in the order they showed up, and its game time by game.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Call {
    pub start: i64,
    pub end: i64,
    pub who: Vec<String>,
    pub first_in: String,
    pub games: Vec<(String, i64)>,
}

fn add_unique(set: &mut Vec<String>, v: &str) {
    if !set.iter().any(|x| x == v) {
        set.push(v.to_owned());
    }
}

/// Add to an insertion-ordered map.
fn bump(map: &mut Vec<(String, i64)>, k: &str, by: i64) {
    match map.iter_mut().find(|(x, _)| x == k) {
        Some((_, v)) => *v += by,
        None => map.push((k.to_owned(), by)),
    }
}

fn get(map: &[(String, i64)], k: &str) -> Option<i64> {
    map.iter().find(|(x, _)| x == k).map(|(_, v)| *v)
}

/// Stretches with two or more of us in the same channel.
fn together_intervals(segs: &[Seg]) -> Vec<Interval> {
    let mut out: Vec<Interval> = Vec::new();
    let mut by_channel: Vec<(String, Vec<&Seg>)> = Vec::new();
    for s in segs {
        match by_channel.iter_mut().find(|(c, _)| *c == s.channel_id) {
            Some((_, list)) => list.push(s),
            None => by_channel.push((s.channel_id.clone(), vec![s])),
        }
    }
    for (channel, list) in &by_channel {
        let mut cuts: Vec<i64> = Vec::new();
        for s in list {
            for c in [s.started_at, s.end] {
                if !cuts.contains(&c) {
                    cuts.push(c);
                }
            }
        }
        cuts.sort_unstable();
        for pair in cuts.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            let here: Vec<&&Seg> = list.iter().filter(|s| s.started_at <= a && s.end >= b).collect();
            let mut users: Vec<String> = Vec::new();
            for s in &here {
                add_unique(&mut users, &s.user_id);
            }
            if users.len() < 2 {
                continue;
            }
            let game = here.iter().find_map(|s| s.game.clone().filter(|g| !g.is_empty()));
            if let Some(prev) = out.last_mut()
                && prev.channel == *channel
                && prev.end == a
                && prev.game == game
            {
                prev.end = b;
                for s in &here {
                    add_unique(&mut prev.who, &s.user_id);
                }
            } else {
                out.push(Interval { start: a, end: b, who: users, channel: channel.clone(), game });
            }
        }
    }
    out.sort_by_key(|iv| iv.start);
    out
}

/// Together-stretches merged into calls (short gaps and channel hops don't end a call).
fn calls_of(intervals: &[Interval], segs: &[Seg]) -> Vec<Call> {
    let mut out: Vec<Call> = Vec::new();
    for iv in intervals {
        let join = out.last().is_some_and(|last| iv.start - last.end <= CALL_GAP);
        if !join {
            out.push(Call { start: iv.start, end: iv.end, who: Vec::new(), first_in: String::new(), games: Vec::new() });
        }
        let target = out.last_mut().expect("a call");
        target.end = target.end.max(iv.end);
        for u in &iv.who {
            add_unique(&mut target.who, u);
        }
        if let Some(g) = &iv.game {
            bump(&mut target.games, g, iv.end - iv.start);
        }
    }
    // who was in voice first, in the run-up to each call
    for c in &mut out {
        let mut before: Vec<&Seg> = segs.iter().filter(|s| c.who.contains(&s.user_id) && s.started_at <= c.start && s.end >= c.start - CALL_GAP).collect();
        before.sort_by_key(|s| s.started_at);
        c.first_in = before.first().map_or_else(|| c.who.first().cloned().unwrap_or_default(), |s| s.user_id.clone());
    }
    out
}

/// A period's numbers (`Crunched`). The maps keep the order they were filled in.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Crunched {
    pub total: i64,
    pub calls: Vec<Call>,
    pub per_user: Vec<(String, i64)>,
    pub by_game: Vec<(String, i64)>,
    pub hangout: i64,
    pub first_in: Vec<(String, i64)>,
    pub nights: NightCount,
}

/// Game nights in a period.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NightCount {
    pub played: i64,
    pub unplanned: i64,
    pub upcoming: i64,
    pub cancelled: i64,
    pub games: Vec<(String, i64)>,
}

impl Crunched {
    fn quiet(&self) -> bool {
        self.total == 0 && self.nights.played == 0 && self.nights.cancelled == 0 && self.nights.upcoming == 0
    }
}

/// When a segment ends: when we saw them leave; for a live one (seen within GAP), now; otherwise
/// (ended unseen, or from the old minute-by-minute checks) a minute past the last sighting.
#[must_use]
pub fn segment_end(ended_at: Option<i64>, last_seen: i64, open: bool, t: i64) -> i64 {
    if let Some(e) = ended_at {
        return e;
    }
    if open && t - last_seen <= GAP {
        return t;
    }
    last_seen + POLL
}

// ---------------------------------------------------------------- rendering

/// `Math.round`.
#[allow(clippy::cast_possible_truncation)]
fn js_round(x: f64) -> i64 {
    (x + 0.5).floor() as i64
}

/// 3725 → "1h 02m", 300 → "5m".
#[must_use]
pub fn dur(sec: f64) -> String {
    let m = js_round(sec / 60.0);
    if m < 60 {
        return format!("{m}m");
    }
    format!("{}h {:02}m", m.div_euclid(60), m.rem_euclid(60))
}

#[allow(clippy::cast_precision_loss)]
fn durs(sec: i64) -> String {
    dur(sec as f64)
}

const WEEKDAYS: [&str; 7] = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];

/// "When we play": busiest weekday, usual start, latest finish (after-midnight counts as late).
fn when_we_play(zone: &str, cs: &[Call]) -> Option<String> {
    let first = cs.first()?;
    let day_of = |sec: i64| {
        let l = local_at(zone, sec * 1000);
        usize::try_from(calendar(l.y, l.m, l.d, 0).monday_first).unwrap_or(0)
    };
    let mut per_day = [0_i64; 7];
    for c in cs {
        per_day[day_of(c.start)] += c.end - c.start;
    }
    let max = per_day.iter().copied().max().unwrap_or(0);
    let busiest = per_day.iter().position(|v| *v == max).unwrap_or(0);
    // minutes since 06:00, so 01:00 sorts after 23:00
    let mins = |sec: i64| {
        let l = local_at(zone, sec * 1000);
        (l.hour * 60 + l.minute - 360 + 1440).rem_euclid(1440)
    };
    let hm = |m: i64| {
        let x = (m + 360) % 1440;
        format!("{}{:02}:{:02}", if x < 360 { "🌙 " } else { "" }, x / 60, x % 60)
    };
    let mut starts: Vec<i64> = cs.iter().map(|c| mins(c.start)).collect();
    starts.sort_unstable();
    let mut latest = first;
    for c in &cs[1..] {
        if mins(c.end) > mins(latest.end) {
            latest = c;
        }
    }
    let mut parts = vec![format!("busiest day **{}**", WEEKDAYS[busiest]), format!("usually starting around **{}**", hm(starts[starts.len() / 2]))];
    if cs.len() > 1 || mins(latest.end) > 18 * 60 {
        parts.push(format!("latest finish **{}** ({})", hm(mins(latest.end)), &WEEKDAYS[day_of(latest.start)][..3]));
    }
    Some(parts.join(" · "))
}

fn sort_desc(m: &[(String, i64)]) -> Vec<(String, i64)> {
    let mut v: Vec<(String, i64)> = m.iter().filter(|(_, x)| *x > 0).cloned().collect();
    v.sort_by_key(|a| std::cmp::Reverse(a.1));
    v
}

const KINDS: [(&str, &str); 4] = [("week", "Week"), ("month", "Month"), ("year", "Year"), ("all", "All time")];

/// `memes.claimRecap` (WP3's; the same insert): the once-per-period claim in `recaps`.
///
/// # Errors
///
/// A database error.
pub async fn claim_recap(clock: &Clock, period: &str) -> laravel::Result<bool> {
    let at = clock.now_iso();
    let r = db::query!("INSERT INTO recaps (period, posted_at) VALUES ({period}, {at}) ON CONFLICT DO NOTHING RETURNING period").insert_returning().await?;
    Ok(r.is_some())
}

/// `memes.unclaimRecap`.
///
/// # Errors
///
/// A database error.
pub async fn unclaim_recap(period: &str) -> laravel::Result<()> {
    db::query!("DELETE FROM recaps WHERE period = {period}").delete().await?;
    Ok(())
}

/// `spontaneous.counted` (WP6's; the same select): unplanned nights that counted, by day.
async fn counted(from_day: &str, to_day: &str) -> laravel::Result<Vec<(String, String)>> {
    #[derive(db::FromRow)]
    struct Row {
        day: String,
        game: String,
    }
    let rows = db::query!("SELECT day, game::text AS game FROM sessions WHERE counted = true AND day BETWEEN {from_day} AND {to_day} ORDER BY day DESC")
        .select_as::<Row>()
        .await?;
    Ok(rows.into_iter().map(|r| (r.day, r.game)).collect())
}

/// The `Activity` service.
#[derive(Clone)]
pub struct Activity {
    config: AppConfig,
    discord: Arc<dyn DiscordApi>,
    games: Arc<Games>,
    clock: Clock,
}

impl Activity {
    #[must_use]
    pub fn new(config: AppConfig, discord: Arc<dyn DiscordApi>, games: Arc<Games>, clock: Clock) -> Self {
        Self { config, discord, games, clock }
    }

    fn when(&self) -> When {
        When { zone: self.config.timezone.clone(), now: self.clock.now_sec() }
    }

    /// Record where everyone is at `t`: extend the segments of people still where they were, close
    /// the rest, open new ones. A segment closed within GAP of its last sighting ended at `t` (we
    /// saw them go); one older than that ended unseen, somewhere after its last sighting.
    ///
    /// # Errors
    ///
    /// A database error (nothing of the check is kept).
    pub async fn track(&self, place: &Where, at: Option<i64>) -> laravel::Result<()> {
        let t = at.unwrap_or_else(|| self.clock.now_sec());
        let ps = players(&self.config);
        db::transaction(async |_tx| {
            let open = db::query!("SELECT id, user_id, channel_id, game::text AS game, started_at, last_seen, ended_at, open FROM voice_segments WHERE open = true")
                .select_as::<Segment>()
                .await?;
            #[derive(db::FromRow)]
            struct RoomGame {
                channel_id: String,
                game: String,
            }
            let room_list = db::query!("SELECT channel_id, game::text AS game FROM rooms").select_as::<RoomGame>().await?;
            for p in &ps {
                let ch = place.iter().find(|(u, _)| u == p).and_then(|(_, c)| c.clone());
                let seg = open.iter().find(|s| s.user_id == *p);
                if let Some(seg) = seg
                    && ch.as_deref() == Some(seg.channel_id.as_str())
                    && t - seg.last_seen <= GAP
                {
                    let (seen, id) = (t.max(seg.last_seen), seg.id);
                    db::query!("UPDATE voice_segments SET last_seen = {seen} WHERE id = {id}").update().await?;
                    continue;
                }
                if let Some(seg) = seg {
                    let id = seg.id;
                    if t - seg.last_seen <= GAP {
                        db::query!("UPDATE voice_segments SET open = false, last_seen = {t}, ended_at = {t} WHERE id = {id}").update().await?;
                    } else {
                        db::query!("UPDATE voice_segments SET open = false WHERE id = {id}").update().await?;
                    }
                }
                if let Some(ch) = ch.filter(|c| !c.is_empty()) {
                    // the last room of that id wins, as a Map built from the list
                    let game = room_list.iter().rev().find(|r| r.channel_id == ch).map(|r| r.game.clone());
                    // the unique open-segment index makes a racing second check a no-op
                    db::query!(
                        "INSERT INTO voice_segments (user_id, channel_id, game, started_at, last_seen, open) VALUES ({p}, {ch}, {game}, {t}, {t}, true) ON CONFLICT DO NOTHING"
                    )
                    .insert()
                    .await?;
                }
            }
            Ok(())
        })
        .await
    }

    /// A period's numbers.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn crunch(&self, from: i64, to: i64) -> laravel::Result<Crunched> {
        let t = self.clock.now_sec();
        let raw = db::query!(
            "SELECT id, user_id, channel_id, game, started_at, last_seen, ended_at, open FROM voice_segments
             WHERE COALESCE(ended_at, last_seen + 60) > {from} AND started_at < {to}"
        )
        .select_as::<Segment>()
        .await?;
        let ps = players(&self.config);
        let segs: Vec<Seg> = raw
            .into_iter()
            .filter(|s| ps.contains(&s.user_id))
            .map(|s| {
                let end = segment_end(s.ended_at, s.last_seen, s.open, t).min(to).min(t);
                Seg { user_id: s.user_id, channel_id: s.channel_id, game: s.game, started_at: s.started_at.max(from), end }
            })
            .filter(|s| s.end > s.started_at)
            .collect();
        let together = together_intervals(&segs);
        let cs = calls_of(&together, &segs);

        let mut per_user: Vec<(String, i64)> = Vec::new();
        for p in &ps {
            if get(&per_user, p).is_none() {
                per_user.push((p.clone(), 0));
            }
        }
        for s in &segs {
            bump(&mut per_user, &s.user_id, s.end - s.started_at);
        }
        let mut by_game: Vec<(String, i64)> = Vec::new();
        let mut hangout = 0;
        for iv in &together {
            match &iv.game {
                Some(g) => bump(&mut by_game, g, iv.end - iv.start),
                None => hangout += iv.end - iv.start,
            }
        }
        let mut first_in: Vec<(String, i64)> = Vec::new();
        for c in &cs {
            bump(&mut first_in, &c.first_in, 1);
        }

        // game nights in the period (by start time, or by day for nights that never got a time)
        let zone = &self.config.timezone;
        let from_day = local_at(zone, from * 1000).day;
        let to_day = local_at(zone, (to - 1) * 1000).day;
        #[derive(db::FromRow)]
        struct N {
            stage: String,
            game: Option<String>,
            reminded: bool,
        }
        let nights = db::query!("SELECT stage, game::text AS game, reminded FROM game_nights WHERE day >= {from_day} AND day <= {to_day}").select_as::<N>().await?;
        let played: Vec<&N> = nights.iter().filter(|n| n.stage == "set" && n.reminded).collect();
        // 🎮 plus the ones nobody planned: we just ended up playing (spontaneous.rs)
        let unplanned = counted(&from_day, &to_day).await?;
        let mut night_games: Vec<(String, i64)> = Vec::new();
        for g in played.iter().map(|n| n.game.clone().unwrap_or_else(|| "undefined".into())).chain(unplanned.iter().map(|(_, g)| g.clone())) {
            bump(&mut night_games, &g, 1);
        }
        let count = |f: &dyn Fn(&N) -> bool| i64::try_from(nights.iter().filter(|n| f(n)).count()).unwrap_or(0);
        let (n_played, n_unplanned) = (i64::try_from(played.len()).unwrap_or(0), i64::try_from(unplanned.len()).unwrap_or(0));
        Ok(Crunched {
            total: cs.iter().map(|c| c.end - c.start).sum(),
            calls: cs,
            per_user,
            by_game,
            hangout,
            first_in,
            nights: NightCount {
                played: n_played + n_unplanned,
                unplanned: n_unplanned,
                upcoming: count(&|n| n.stage == "set" && !n.reminded),
                cancelled: count(&|n| n.stage == "off"),
                games: night_games,
            },
        })
    }

    /// The stats body for a period (shared by the 📊 panel and the posted recaps).
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn stats_body(&self, title: &str, s: &Crunched, prev: Option<(&Crunched, &str)>) -> laravel::Result<Vec<String>> {
        let label = self.games.label().await?;
        let mut lines = vec![format!("## 📊 {title}")];
        if s.quiet() {
            let since = db::query!("SELECT min(started_at) AS t FROM voice_segments").select_as::<Option<i64>>().await?.into_iter().next().flatten();
            lines.push("*Nothing yet: no calls or game nights in this period.*".into());
            if let Some(t) = since.filter(|t| *t != 0) {
                lines.push(format!("-# Voice time is tracked since <t:{t}:D>."));
            }
            return Ok(lines);
        }

        let mut longest: Option<&Call> = None;
        for c in &s.calls {
            if longest.is_none_or(|a| c.end - c.start > a.end - a.start) {
                longest = Some(c);
            }
        }
        let mut together = if s.total != 0 { vec![format!("### 📞 Together · **{}**", durs(s.total))] } else { vec!["### 📞 Together".to_owned(), "No calls with two or more of you yet.".to_owned()] };
        if let Some(longest) = longest {
            let n = s.calls.len();
            #[allow(clippy::cast_precision_loss)]
            let average = if n > 1 { format!(" · average {}", dur(s.total as f64 / n as f64)) } else { String::new() };
            together.push(format!(
                "{n} call{} · longest **{}** (<t:{}:f>){average}",
                if n == 1 { "" } else { "s" },
                durs(longest.end - longest.start),
                longest.start
            ));
        }
        if let Some((prev, prev_name)) = prev {
            let d = s.total - prev.total;
            if prev.total != 0 || s.total != 0 {
                let what = match d.cmp(&0) {
                    std::cmp::Ordering::Greater => format!("⬆️ {} more", durs(d)),
                    std::cmp::Ordering::Less => format!("⬇️ {} less", durs(-d)),
                    std::cmp::Ordering::Equal => "Same".into(),
                };
                together.push(format!("-# {what} than {prev_name}"));
            }
        }
        lines.push(together.join("\n"));

        let mut game_lines: Vec<String> = sort_desc(&s.by_game)
            .into_iter()
            .map(|(g, sec)| {
                let n = get(&s.nights.games, &g).unwrap_or(0);
                let nights = if n != 0 { format!(" · {n} game night{}", if n == 1 { "" } else { "s" }) } else { String::new() };
                format!("{} **{}**{nights}", label.of(&g), durs(sec))
            })
            .collect();
        // game nights whose room time we didn't see (say, played in the Lobby)
        for (g, n) in sort_desc(&s.nights.games) {
            if get(&s.by_game, &g).is_none() {
                game_lines.push(format!("{} · {n} game night{}", label.of(&g), if n == 1 { "" } else { "s" }));
            }
        }
        if s.hangout >= 60 {
            game_lines.push(format!("🛋️ Hanging out **{}**", durs(s.hangout)));
        }
        let mut night_line: Vec<String> = Vec::new();
        if s.nights.played != 0 {
            let unplanned = if s.nights.unplanned != 0 { format!(" ({} unplanned)", s.nights.unplanned) } else { String::new() };
            night_line.push(format!("🎉 {} game night{} played{unplanned}", s.nights.played, if s.nights.played == 1 { "" } else { "s" }));
        }
        if s.nights.cancelled != 0 {
            night_line.push(format!("😴 {} called off", s.nights.cancelled));
        }
        if s.nights.upcoming != 0 {
            night_line.push(format!("📅 {} coming up", s.nights.upcoming));
        }
        if !game_lines.is_empty() || !night_line.is_empty() {
            let mut block = vec!["### 🎮 Games".to_owned()];
            block.extend(game_lines);
            if !night_line.is_empty() {
                block.push(format!("-# {}", night_line.join(" · ")));
            }
            lines.push(block.join("\n"));
        }

        let people = sort_desc(&s.per_user);
        if !people.is_empty() {
            let medals = ["🥇", "🥈", "🥉"];
            let list = people.iter().enumerate().map(|(i, (u, sec))| format!("{} {} **{}**", medals.get(i).copied().unwrap_or("•"), mention(u), durs(*sec))).collect::<Vec<_>>().join("\n");
            let mut block = vec!["### 👥 Voice time".to_owned(), list];
            if let Some((u, n)) = sort_desc(&s.first_in).first()
                && s.calls.len() > 1
            {
                block.push(format!("-# 🚪 First one in: {} ({n}×)", mention(u)));
            }
            lines.push(block.join("\n"));
        }
        if let Some(w) = when_we_play(&self.config.timezone, &s.calls) {
            lines.push(format!("### 🕐 When\n{w}"));
        }
        Ok(lines)
    }

    /// 📊 The interactive stats panel (private): pick week/month/year/all time, step back and
    /// forth, share.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn stats_panel(&self, kind: &str, offset: i64, shared_by: Option<&str>) -> laravel::Result<Value> {
        let w = self.when();
        let zone = self.config.timezone.clone();
        let Period { from, to } = period_at(&w, kind, offset);
        let s = self.crunch(from, to).await?;
        let prev_name = if offset == 0 { format!("last {kind}") } else { format!("the {kind} before") };
        let prev = if kind == "all" {
            None
        } else {
            let p = period_at(&w, kind, offset - 1);
            Some(self.crunch(p.from, p.to).await?)
        };
        let body = self.stats_body(&period_label(&zone, kind, offset, from, to, false), &s, prev.as_ref().map(|p| (p, prev_name.as_str()))).await?;
        let btn = |style: u64, label: &str, custom_id: String, disabled: bool, emoji: Option<&str>| {
            let mut b = json!({ "type": 2, "style": style, "label": label, "custom_id": custom_id, "disabled": disabled });
            if let Some(e) = emoji {
                b["emoji"] = json!({ "name": e });
            }
            b
        };
        let mut components: Vec<Value> = body.into_iter().map(|content| json!({ "type": 10, "content": content })).collect();
        match shared_by {
            Some(u) => components.push(json!({ "type": 10, "content": format!("-# 📣 Shared by {}", mention(u)) })),
            None => {
                components.push(json!({ "type": 1, "components": KINDS.iter().map(|(k, name)| btn(if *k == kind { 1 } else { 2 }, name, format!("st:{k}:0"), false, None)).collect::<Vec<_>>() }));
                components.push(json!({ "type": 1, "components": [
                    btn(2, "Earlier", format!("st:{kind}:{}", offset - 1), kind == "all", Some("◀️")),
                    btn(2, "Later", format!("st:{kind}:{}", offset + 1), kind == "all" || offset >= 0, Some("▶️")),
                    // nothing to show off in an empty period
                    btn(3, "Share in chat", format!("st:{kind}:{offset}:share"), s.quiet(), Some("📣")),
                ] }));
            }
        }
        Ok(json!({
            "flags": IS_COMPONENTS_V2 | if shared_by.is_some() { 0 } else { EPHEMERAL },
            "allowed_mentions": { "parse": [] },
            "components": [{ "type": 17, "accent_color": 0x3498db, "components": components }],
        }))
    }

    /// Every minute: after each week (Monday), month (the 1st) and year (1 January), from 10:00,
    /// post that period's stats in #game-night once. Quiet periods (no calls, no nights) are
    /// skipped.
    ///
    /// # Errors
    ///
    /// The database or Discord (the claim is given back).
    pub async fn recaps(&self) -> Result<Map<String, Value>> {
        let w = self.when();
        let l = local_of(&w, w.now);
        let mut done = Map::new();
        if l.hour < 10 {
            return Ok(done);
        }
        let mut due: Vec<&str> = Vec::new();
        if calendar(l.y, l.m, l.d, 0).monday_first == 0 {
            due.push("week");
        }
        if l.d == 1 {
            due.push("month");
        }
        if l.d == 1 && l.m == 1 {
            due.push("year");
        }
        for kind in due {
            let Period { from, to } = period_at(&w, kind, -1);
            let key = format!("games-{kind}:{}", local_of(&w, from).day);
            // claim → post is never cut short; a failed post gives the claim back
            let (me, w2, k) = (self.clone(), w.clone(), key.clone());
            let outcome = uninterruptible(async move {
                if !claim_recap(&me.clock, &k).await? {
                    return Ok(None);
                }
                let posted = me.post_recap(&w2, kind, from, to).await;
                if posted.is_err() {
                    unclaim_recap(&k).await?;
                }
                posted.map(Some)
            })
            .await?;
            if let Some(what) = outcome {
                done.insert(key, Value::String(what.into()));
            }
        }
        Ok(done)
    }

    async fn post_recap(&self, w: &When, kind: &str, from: i64, to: i64) -> Result<&'static str> {
        let s = self.crunch(from, to).await?;
        if s.total == 0 && s.nights.played == 0 {
            return Ok("quiet, skipped");
        }
        let p = period_at(w, kind, -2);
        let prev = self.crunch(p.from, p.to).await?;
        let name = match kind {
            "week" => "Weekly",
            "month" => "Monthly",
            _ => "Yearly",
        };
        let title = format!("{name} recap · {}", period_label(&w.zone, kind, -1, from, to, true));
        let before = format!("the {kind} before");
        let mut body: Vec<Value> = self.stats_body(&title, &s, Some((&prev, before.as_str()))).await?.into_iter().map(|content| json!({ "type": 10, "content": content })).collect();
        body.push(json!({ "type": 10, "content": "-# 📊 More on the panel: **Stats**, or **/gamestats**" }));
        self.discord
            .create_message(&self.config.game_channel_id, json!({ "flags": IS_COMPONENTS_V2, "allowed_mentions": { "parse": [] }, "components": [{ "type": 17, "accent_color": 0x3498db, "components": body }] }))
            .await?;
        Ok("posted")
    }
}
