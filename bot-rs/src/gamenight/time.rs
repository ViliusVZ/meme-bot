//! gamenight.ts "time": the pure rules about when. Every function takes a [`When`] (the zone and
//! the current unix second), so they replay under any clock.

use crate::localtime::{Local, calendar, local_at, wall_to_unix_in};

use super::{AFTER_HOLD, HALF_HOUR, HOLDS, LEAD, MORNING, Night, VOTE_WINDOW, mention, ts};

/// Where and when: the bot's time zone and the current unix second.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct When {
    pub zone: String,
    pub now: i64,
}

/// `localOf`.
#[must_use]
pub fn local_of(w: &When, sec: i64) -> Local {
    local_at(&w.zone, sec * 1000)
}

/// Today's local day.
#[must_use]
pub fn today(w: &When) -> String {
    local_of(w, w.now).day
}

/// `clock`: "18:30".
#[must_use]
pub fn clock(w: &When, sec: i64) -> String {
    local_of(w, sec).hm
}

/// A Discord timestamp: just the time if it's today, else the date too (`stamp`).
#[must_use]
pub fn stamp(w: &When, sec: i64) -> String {
    ts(sec, if local_of(w, sec).day == today(w) { "t" } else { "f" })
}

/// "18:30", or "🌙 00:30" for after midnight (`timeLabel`).
#[must_use]
pub fn time_label(w: &When, sec: i64, day: &str) -> String {
    let l = local_of(w, sec);
    if l.day == day { l.hm } else { format!("🌙 {}", l.hm) }
}

/// "YYYY-MM-DD" → (y, m, d).
#[must_use]
pub fn ymd(day: &str) -> (i64, i64, i64) {
    let mut it = day.split('-').map(|p| p.parse::<i64>().unwrap_or(0));
    (it.next().unwrap_or(0), it.next().unwrap_or(0), it.next().unwrap_or(0))
}

/// One user's choice in a vote (`Votes`): user → choice, in the order the database gave them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Votes(pub Vec<(String, String)>);

impl Votes {
    #[must_use]
    pub fn get(&self, user: &str) -> Option<&str> {
        self.0.iter().find(|(u, _)| u == user).map(|(_, c)| c.as_str())
    }

    /// A truthy choice (`v[p]`).
    #[must_use]
    pub fn has(&self, user: &str) -> bool {
        self.get(user).is_some_and(|c| !c.is_empty())
    }

    #[must_use]
    pub fn is(&self, user: &str, choice: &str) -> bool {
        self.get(user) == Some(choice)
    }

    pub fn values(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(|(_, c)| c.as_str())
    }

    #[must_use]
    pub fn users(&self) -> Vec<String> {
        self.0.iter().map(|(u, _)| u.clone()).collect()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// `Number(v[p])` for a time vote (`None`: no vote; a choice that isn't a number counts as none).
    #[must_use]
    pub fn time(&self, user: &str) -> Option<i64> {
        self.get(user).and_then(num)
    }

    #[must_use]
    pub fn from_pairs(pairs: &[(&str, &str)]) -> Self {
        Self(pairs.iter().map(|(u, c)| ((*u).to_owned(), (*c).to_owned())).collect())
    }
}

/// `Number(text)` for the integer texts the votes hold.
#[must_use]
pub fn num(text: &str) -> Option<i64> {
    let t = text.trim();
    if t.is_empty() {
        return Some(0);
    }
    t.parse::<i64>().ok().or_else(|| t.parse::<f64>().ok().filter(|f| f.is_finite()).map(|f| f as i64))
}

/// Start-time presets (`timeOptionsFor`): three half-hour steps from the earliest sensible start,
/// then two hourly ones; past times dropped (regenerated from now when fewer than 3 remain); a
/// planned day gets 16:00 … 21:00 on the hour. Every voted time keeps its button; at most 8.
#[must_use]
pub fn time_options_for(w: &When, n: &Night, v: &Votes) -> Vec<i64> {
    let t = w.now;
    let presets: Vec<i64> = if n.day > today(w) {
        let (y, m, d) = ymd(&n.day);
        [16, 17, 18, 19, 20, 21].iter().map(|h| wall_to_unix_in(&w.zone, y, m, d, *h, 0)).collect()
    } else {
        let build = |base: i64| {
            let first = ceil_div(base + LEAD, HALF_HOUR) * HALF_HOUR;
            [0, 1, 2, 4, 6].iter().map(|k| first + k * HALF_HOUR).collect::<Vec<i64>>()
        };
        let p: Vec<i64> = build(n.stage_at.unwrap_or(t)).into_iter().filter(|s| *s > t).collect();
        if p.len() < 3 { build(t) } else { p }
    };
    let mut voted: Vec<i64> = Vec::new();
    for s in v.values().filter_map(num) {
        if !voted.contains(&s) {
            voted.push(s);
        }
    }
    let room = 8usize.saturating_sub(voted.len());
    let mut out = voted.clone();
    for p in presets.into_iter().filter(|p| !voted.contains(p)).take(room) {
        if !out.contains(&p) {
            out.push(p);
        }
    }
    out.sort_unstable();
    out
}

/// `Math.ceil(a / b)` for positive `b`.
#[must_use]
pub fn ceil_div(a: i64, b: i64) -> i64 {
    a.div_euclid(b) + i64::from(a.rem_euclid(b) != 0)
}

/// Parses "20", "20:15", "2015", "20.15" or "20h15" typed into a time box, as a time on the
/// night's day (`parseTimeFor`). Hours before 06:00 mean after midnight that night. `Err` is what
/// to tell the person.
///
/// # Errors
///
/// The reply to send when the text isn't a usable time.
pub fn parse_time_for(w: &When, raw: &str, day: Option<&str>) -> Result<i64, String> {
    let today_is = today(w);
    let day = day.unwrap_or(&today_is);
    let re = regex::Regex::new(r"(?i)^([0-9]{1,2})(?:\s*[:.h]?\s*([0-9]{2}))?$").expect("the time pattern");
    let read = re.captures(raw.trim()).and_then(|m| {
        let h: i64 = m.get(1)?.as_str().parse().ok()?;
        let mi: i64 = m.get(2).map_or(Some(0), |x| x.as_str().parse().ok())?;
        (h <= 23 && mi <= 59).then_some((h, mi))
    });
    let Some((h, mi)) = read else {
        return Err("Couldn't read that time. Try something like **20:30**.".into());
    };
    let (y, mo, d) = ymd(day);
    let is_today = day == today_is;
    let mut t = wall_to_unix_in(&w.zone, y, mo, d, h, mi);
    if h < 6 && (!is_today || t < w.now) {
        // the small hours after the night: same wall time on the next calendar day (DST-safe)
        let next = calendar(y, mo, d, 1);
        t = wall_to_unix_in(&w.zone, next.y, next.m, next.d, h, mi);
    }
    if t < w.now + 120 {
        return Err(format!("**{}** has already passed ⏰", clock(w, t)));
    }
    if is_today && t > w.now + 18 * 3600 {
        return Err("That's a bit far out. Pick a time in the next 18 hours.".into());
    }
    Ok(t)
}

/// The least time we must all get together, or the night doesn't fit.
pub const MIN_TOGETHER: i64 = 3600;

/// A clash: who has to leave when, and who can't start before when.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflict {
    pub leaver: String,
    pub leave_by: i64,
    pub late: Vec<String>,
    pub late_from: i64,
    /// Even the latest pick has passed, so we start at `start`.
    pub bumped: bool,
}

/// Do the picks fit (`Fit`)?
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fit {
    /// Everyone has picked a start time.
    pub ready: bool,
    /// The latest start picked so far (bumped to `floor`, now, if that has passed).
    pub start: Option<i64>,
    /// The earliest leave-by, if anyone set one.
    pub end: Option<i64>,
    pub conflict: Option<Conflict>,
}

/// We start at the latest "earliest start" and must get at least [`MIN_TOGETHER`] before the first
/// person has to leave (`fit`).
#[must_use]
pub fn fit(ps: &[String], starts: &Votes, untils: &Votes, floor: i64) -> Fit {
    let picked: Vec<&String> = ps.iter().filter(|p| starts.has(p)).collect();
    let latest_pick = picked.iter().filter_map(|p| starts.time(p)).max();
    let start = latest_pick.map(|l| floor.max(l));
    let mut limits: Vec<(&String, i64)> = ps.iter().filter(|p| untils.has(p)).map(|p| (p, untils.time(p).unwrap_or(0))).collect();
    limits.sort_by_key(|(_, t)| *t);
    let first = limits.first();
    let conflict = match (start, first, latest_pick) {
        (Some(start), Some((leaver, t)), Some(latest)) if t - start < MIN_TOGETHER => Some(Conflict {
            leaver: (*leaver).clone(),
            leave_by: *t,
            late: picked.iter().filter(|p| starts.time(p) == Some(latest)).map(|p| (*p).clone()).collect(),
            late_from: latest,
            bumped: start > latest,
        }),
        _ => None,
    };
    Fit { ready: picked.len() == ps.len(), start, end: first.map(|(_, t)| *t), conflict }
}

/// ⚡ The quick row on today's time card: Now, in 15 min, in 30 min, in 1 h.
pub const QUICK: [i64; 4] = [0, 15, 30, 60];

/// Now, or that many minutes from the tap rounded up to the next 5 (`quickPick`).
#[must_use]
pub fn quick_pick(w: &When, mins: i64) -> i64 {
    if mins == 0 { w.now } else { ceil_div(w.now + mins * 60, 300) * 300 }
}

/// ⚡ Ready now on a locked-in night counts this long.
pub const READY_FOR: i64 = 30 * 60;

/// A time belongs to a night if it's on that day or in the small hours after it (`onNightDay`).
#[must_use]
pub fn on_night_day(w: &When, day: &str, t: i64) -> bool {
    let (y, mo, d) = ymd(day);
    let day_start = wall_to_unix_in(&w.zone, y, mo, d, 0, 0);
    t >= day_start && t <= day_start + 30 * 3600
}

/// Unix seconds for [`MORNING`] on the local day of `t`.
#[must_use]
pub fn morning_of(w: &When, t: i64) -> i64 {
    let l = local_of(w, t);
    wall_to_unix_in(&w.zone, l.y, l.m, l.d, MORNING.0, MORNING.1)
}

/// Moves a time out of the small hours (00:00 until 09:30) to 09:30 (`awakeTime`).
#[must_use]
pub fn awake_time(w: &When, t: i64) -> i64 {
    let m = morning_of(w, t);
    if t < m { m } else { t }
}

/// When the current stage's vote closes (`deadlineFor`): 3 h after it opened (an hour after a 🤔
/// hold), a planned day at least noon on the day, never in the small hours.
#[must_use]
pub fn deadline_for(w: &When, day: &str, stage_at: Option<i64>, stage: Option<&str>, maybes: i32) -> i64 {
    let opened = stage_at.unwrap_or(w.now);
    let mut t = opened + if stage == Some("ask") && maybes != 0 { AFTER_HOLD } else { VOTE_WINDOW };
    if day > local_of(w, opened).day.as_str() {
        let (y, m, d) = ymd(day);
        t = t.max(wall_to_unix_in(&w.zone, y, m, d, 12, 0));
    }
    awake_time(w, t)
}

/// [`deadline_for`] of a night.
#[must_use]
pub fn deadline_of(w: &When, n: &Night) -> i64 {
    deadline_for(w, &n.day, n.stage_at, Some(&n.stage), n.maybes)
}

/// After the last hold it's yes or no: no more maybes (`finalCall`).
#[must_use]
pub fn final_call(n: &Night) -> bool {
    n.stage == "ask" && n.maybes >= HOLDS.len() as i32 && n.paused_until.is_none()
}

/// `closeNote`.
#[must_use]
pub fn close_note(stage: &str) -> &'static str {
    if stage == "ask" { "Not everyone was in. Maybe tomorrow 🫡" } else { "The day ended before we agreed. Maybe tomorrow 🫡" }
}

/// `REASON`.
#[must_use]
pub fn reason_label(reason: &str) -> &'static str {
    match reason {
        "no" => "❌ said no",
        "ghost" => "👻 didn't vote in time",
        _ => "🚪 bailed",
    }
}

/// Who sank a night and why, in order (`Record<string, Reason>`).
pub type Who = Vec<(String, String)>;

/// "<@a> ❌ said no · <@b> 👻 didn't vote in time" (`blame`).
#[must_use]
pub fn blame(who: &Who) -> String {
    who.iter().map(|(u, r)| format!("{} {}", mention(u), reason_label(r))).collect::<Vec<_>>().join(" · ")
}

/// How many voted for each choice, in first-seen order (`tally`).
#[must_use]
pub fn tally(ps: &[String], v: &Votes) -> Vec<(String, usize)> {
    let mut counts: Vec<(String, usize)> = Vec::new();
    for p in ps {
        if let Some(c) = v.get(p).filter(|c| !c.is_empty()) {
            match counts.iter_mut().find(|(k, _)| k == c) {
                Some((_, n)) => *n += 1,
                None => counts.push((c.to_owned(), 1)),
            }
        }
    }
    counts
}

/// `who` as the `roast.who` JSON object (insertion order kept).
#[must_use]
pub fn who_json(who: &Who) -> serde_json::Value {
    let mut m = serde_json::Map::new();
    for (u, r) in who {
        m.insert(u.clone(), serde_json::Value::String(r.clone()));
    }
    serde_json::Value::Object(m)
}

/// `roast.who` read back.
#[must_use]
pub fn who_of(roast: Option<&serde_json::Value>) -> Who {
    roast
        .and_then(|r| r.get("who"))
        .and_then(serde_json::Value::as_object)
        .map(|m| m.iter().map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_owned())).collect())
        .unwrap_or_default()
}
