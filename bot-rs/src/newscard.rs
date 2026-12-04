//! Port of `newscard.ts`: the news's rules that are plain arithmetic and text, apart from the
//! service so the tests can hold each one: when a thread is hot for its own subreddit, how the
//! outside writer's write-up is checked and cleaned (it's written from Reddit's text, which is
//! untrusted: no mentions, no invites, no links at all), and the card itself.

use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::discord::IS_COMPONENTS_V2;
use crate::newsfeeds::js;

/// SUPPRESS_NOTIFICATIONS (exported by newscard.ts; the news card doesn't use it).
pub const SILENT: u64 = 1 << 12;
/// A thread older than this is never news.
pub const MAX_AGE: i64 = 36 * 3600;
/// A Blizzard post may be a little older.
pub const OFFICIAL_AGE: i64 = 48 * 3600;
pub const BAR_MIN: i64 = 2;
pub const BAR_MAX: i64 = 10;
/// A subreddit whose month we couldn't read.
pub const DEFAULT_BAR: i64 = 5;
/// Places gained in hot between two runs that make a thread "climbing".
pub const CLIMB: i64 = 3;
/// Fewer comments than this (by the card's time): no reaction to tell yet.
pub const QUIET: i64 = 5;
pub const MOODS: [&str; 5] = ["mostly for", "mostly against", "split", "joking about it", "no clear reaction yet"];

/// The longest each part of a write-up may be (characters, after cleaning).
pub mod limits {
    pub const HEADLINE: usize = 80;
    pub const WHAT: usize = 350;
    pub const WHY: usize = 250;
    pub const LINE: usize = 200;
    pub const TAKE: usize = 160;
}

/// The mood of a write-up.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mood {
    /// One of [`MOODS`] (checked where a write-up is read).
    pub label: String,
    pub line: String,
    pub takes: Vec<String>,
}

/// A write-up, as the outside writer sends it and the card shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Writeup {
    pub headline: String,
    pub what: String,
    pub mood: Mood,
    pub why: String,
}

impl Writeup {
    /// `Schema.decodeUnknownOption(Writeup)`: the four fields with their types, a known mood.
    #[must_use]
    pub fn decode(value: &Value) -> Option<Self> {
        let w: Self = serde_json::from_value(value.clone()).ok()?;
        MOODS.contains(&w.mood.label.as_str()).then_some(w)
    }

    /// As stored (`jsonb`): the key order of the Node object.
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "headline": self.headline,
            "what": self.what,
            "mood": { "label": self.mood.label, "line": self.mood.line, "takes": self.mood.takes },
            "why": self.why,
        })
    }
}

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a valid regex")
}

static PINNED: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)(?-u:\b)(mega ?thread|weekly .*thread|daily .*thread|discussion thread|q&a thread|questions thread)(?-u:\b)"));

/// A link a card may carry as "Blizzard's post": https, on Blizzard's or Wowhead's domains.
#[must_use]
pub fn official_link(url: &str) -> bool {
    static HOST: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)^https://([^/?#:]+)(?:[/?#]|$)"));
    static OFFICIAL: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)(^|\.)(blizzard\.com|wowhead\.com)$"));
    static BAD: LazyLock<Regex> = LazyLock::new(|| re(r"[\s()<>\[\]]"));
    HOST.captures(url).is_some_and(|m| OFFICIAL.is_match(&m[1])) && !BAD.is_match(url)
}

/// What a card calls an official link: by its domain (a Wowhead article is not Blizzard's post).
#[must_use]
pub fn link_label(url: &str) -> &'static str {
    static WOWHEAD: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)^https://([^/]+\.)?wowhead\.com/"));
    if WOWHEAD.is_match(url) { "Wowhead" } else { "Blizzard's post" }
}

const MONTHS: [&str; 12] = ["january", "february", "march", "april", "may", "june", "july", "august", "september", "october", "november", "december"];

static DATE_MARK: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?-u:\b)(January|February|March|April|May|June|July|August|September|October|November|December) ([0-9]{1,2}), ([0-9]{4})(?-u:\b)"));

struct Mark {
    at: usize,
    iso: String,
}

fn date_marks(text: &str) -> Vec<Mark> {
    DATE_MARK
        .captures_iter(text)
        .map(|m| {
            let month = MONTHS.iter().position(|x| *x == m[1].to_lowercase()).unwrap_or(0) + 1;
            Mark { at: m.get(0).expect("the match").start(), iso: format!("{}-{month:02}-{:0>2}", &m[3], &m[2]) }
        })
        .collect()
}

/// The dates ("November 11, 2026") a text's sections start with, as YYYY-MM-DD, in order.
#[must_use]
pub fn dates_in(text: &str) -> Vec<String> {
    date_marks(text).into_iter().map(|k| k.iso).collect()
}

fn squeeze(s: &str) -> String {
    static SPACE: LazyLock<Regex> = LazyLock::new(|| re(r"\s+"));
    js::trim(&SPACE.replace_all(s, " ")).to_owned()
}

/// A post that keeps growing by dated sections, as it stood on `day`: the text before the first
/// date, and every section dated on or before that day (and before `before`, when given). A
/// text without dates is kept whole.
#[must_use]
pub fn up_to(text: &str, day: &str, before: Option<&str>) -> String {
    let marks = date_marks(text);
    if marks.is_empty() {
        return text.to_owned();
    }
    let mut out = text[..marks[0].at].to_owned();
    for (i, k) in marks.iter().enumerate() {
        if k.iso.as_str() <= day && before.is_none_or(|b| k.iso.as_str() < b) {
            out.push_str(&text[k.at..marks.get(i + 1).map_or(text.len(), |n| n.at)]);
        }
    }
    squeeze(&out)
}

/// A running post's dated section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Section {
    pub day: String,
    pub text: String,
}

/// A running post's dated sections, by day, in order (two marks of the same day make one).
#[must_use]
pub fn sections_in(text: &str) -> Vec<Section> {
    let marks = date_marks(text);
    let mut out: Vec<Section> = Vec::new();
    for (i, k) in marks.iter().enumerate() {
        let piece = &text[k.at..marks.get(i + 1).map_or(text.len(), |n| n.at)];
        match out.iter_mut().find(|s| s.day == k.iso) {
            Some(s) => s.text = squeeze(&format!("{} {piece}", s.text)),
            None => out.push(Section { day: k.iso.clone(), text: squeeze(&format!(" {piece}")) }),
        }
    }
    out
}

/// A running topic's title for one of its days: its date swapped for that day's.
#[must_use]
pub fn title_for(title: &str, day: &str) -> String {
    let parts: Vec<usize> = day.split('-').map(|p| p.parse().unwrap_or(0)).collect();
    let (y, m, d) = (parts[0], parts[1], parts[2]);
    let month = MONTHS[m - 1];
    let label = format!("{}{} {d}, {y}", month[..1].to_uppercase(), &month[1..]);
    if date_marks(title).is_empty() {
        return format!("{title} ({label})");
    }
    DATE_MARK.replacen(title, 1, regex::NoExpand(&label)).into_owned()
}

/// A thread's own link: https on reddit.com, nothing that would break the markdown.
#[must_use]
pub fn thread_link(url: &str) -> bool {
    static REDDIT_THREAD: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)^https://(www\.)?reddit\.com/r/[A-Za-z0-9_-]+/comments/[A-Za-z0-9_/-]+$"));
    static FORUMS: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)forums\.blizzard\.com"));
    REDDIT_THREAD.is_match(url) || (official_link(url) && FORUMS.is_match(url))
}

/// How deep a subreddit's top of the day counts as "hot": how many of a day's posts usually
/// reach its month's top 100 (`created` of the month's posts).
#[must_use]
pub fn bar_from(month: &[i64], at: i64) -> i64 {
    let Some(oldest) = month.iter().min() else { return DEFAULT_BAR };
    let days = ((at - oldest) as f64 / 86_400.0).max(1.0);
    let bar = js_round(month.len() as f64 / days) as i64;
    bar.clamp(BAR_MIN, BAR_MAX)
}

/// `Math.round`: halves up.
#[must_use]
pub fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

/// What `notHot` reads of a story.
#[derive(Clone, Debug)]
pub struct Heat<'a> {
    pub sub: &'a str,
    pub blizzard: bool,
    pub title: &'a str,
    pub created_at: i64,
    pub top_rank: Option<i64>,
    pub hot_rank: Option<i64>,
    pub prev_hot_rank: Option<i64>,
}

/// Why a story isn't a candidate (`None`: it is). Freshness is the timestamps', never a model's.
#[must_use]
pub fn not_hot(s: &Heat<'_>, bar: i64, at: i64, removed: bool) -> Option<&'static str> {
    if at - s.created_at > (if s.blizzard { OFFICIAL_AGE } else { MAX_AGE }) {
        return Some("too old");
    }
    if removed {
        return Some("removed");
    }
    if s.blizzard {
        return None;
    }
    if PINNED.is_match(s.title) || (s.hot_rank.is_some_and(|h| h <= 2) && s.top_rank.is_none() && at - s.created_at > 24 * 3600) {
        return Some("pinned");
    }
    if s.top_rank.is_some_and(|t| t <= bar) {
        return None;
    }
    if let (Some(hot), Some(prev)) = (s.hot_rank, s.prev_hot_rank)
        && prev - hot >= CLIMB
        && hot <= 2 * bar
    {
        return None; // climbing
    }
    Some("under the bar")
}

/// Titles that are the same post (crossposts): case, punctuation and spacing aside.
#[must_use]
pub fn same_title(t: &str) -> String {
    static NOT_WORD: LazyLock<Regex> = LazyLock::new(|| re(r"[^\p{L}\p{N}]+"));
    js::trim(&NOT_WORD.replace_all(&t.to_lowercase(), " ")).to_owned()
}

// ---------------------------------------------------------------- the write-up, checked

/// Untrusted text made safe for a card, on one line: no mentions of anyone, no invites, no
/// links of any kind, no markdown that could change the card's shape; then cut to `max`
/// characters at a word.
#[must_use]
pub fn clean(text: &str, max: usize) -> String {
    static MD_LINK: LazyLock<Regex> = LazyLock::new(|| re(r"\[([^\]]*)\]\([^)]*\)"));
    static MENTION: LazyLock<Regex> = LazyLock::new(|| re(r"<(@[!&]?|#)[0-9]+>"));
    static HTML: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)</?[a-z][^>]*>"));
    static INVITE: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)(?:https?://)?(?:www\.)?(?:discord(?:app)?\.(?:gg|com/invite|io|me|li)|dsc\.gg)/\S*"));
    static LINK: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)(?-u:\b)(?:https?://|www\.)\S+"));
    static EVERYONE: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)@(everyone|here)(?-u:\b)"));
    static MARKUP: LazyLock<Regex> = LazyLock::new(|| re(r"[`*_~<>\[\]]"));
    static SPACE: LazyLock<Regex> = LazyLock::new(|| re(r"\s+"));
    static LEAD: LazyLock<Regex> = LazyLock::new(|| re(r"^[-#>\s]+"));
    static TAIL: LazyLock<Regex> = LazyLock::new(|| re(r"[\s,;:.–-]+$"));
    let s = MD_LINK.replace_all(text, "$1");
    let s = MENTION.replace_all(&s, "");
    let s = HTML.replace_all(&s, " ");
    let s = INVITE.replace_all(&s, "");
    let s = LINK.replace_all(&s, "");
    let s = EVERYONE.replace_all(&s, "$1");
    let s = s.replace('@', "＠").replace("||", "");
    let s = MARKUP.replace_all(&s, "");
    let s = SPACE.replace_all(&s, " ");
    let s = LEAD.replace(&s, "");
    let mut s = js::trim(&s).to_owned();
    if js::len(&s) > max {
        let cut = js::cut(&s, max - 1);
        let at = cut.rfind(' ').map(|i| js::len(&cut[..i]));
        let kept = match at {
            Some(at) if at as f64 > max as f64 * 0.5 => js::cut(&cut, at),
            _ => cut,
        };
        s = format!("{}…", TAIL.replace(&kept, ""));
    }
    s
}

/// A write-up fit for a card (cleaned), or what's wrong with it.
pub type Checked = Result<Writeup, String>;

/// Code's say over a write-up: every text cleaned, none empty, none longer than the limits; two or
/// three takes unless there's no clear reaction. With fewer than [`QUIET`] comments the mood
/// says there's no reaction yet, whatever the writer made of the few.
pub fn check(w: &Writeup, comments: i64) -> Checked {
    let c = |t: &str| clean(t, usize::MAX);
    let fits = |what: &str, text: &str, max: usize| -> Option<String> {
        let cleaned = c(text);
        if cleaned.is_empty() {
            Some(format!("{what} is empty"))
        } else if js::len(&cleaned) > max {
            Some(format!("{what} is {} characters, at most {max}", js::len(&cleaned)))
        } else {
            None
        }
    };
    let few = comments < QUIET;
    let mood = if few {
        Mood {
            label: "no clear reaction yet".into(),
            line: if comments != 0 { format!("Only {comments} comment{} so far.", if comments == 1 { "" } else { "s" }) } else { "No comments yet.".into() },
            takes: Vec::new(),
        }
    } else {
        w.mood.clone()
    };
    let quiet = mood.label == "no clear reaction yet";
    let takes: Vec<String> = mood.takes.iter().map(|t| c(t)).filter(|t| !t.is_empty()).collect();
    let bad = fits("headline", &w.headline, limits::HEADLINE)
        .or_else(|| fits("what", &w.what, limits::WHAT))
        .or_else(|| fits("why", &w.why, limits::WHY))
        .or_else(|| fits("mood.line", &mood.line, limits::LINE))
        .or_else(|| mood.takes.iter().enumerate().find_map(|(i, t)| fits(&format!("mood.takes[{i}]"), t, limits::TAKE)))
        .or_else(|| (!quiet && (takes.len() < 2 || takes.len() > 3)).then(|| format!("mood.takes: two or three ({} given)", takes.len())));
    if let Some(bad) = bad {
        return Err(bad);
    }
    Ok(Writeup {
        headline: c(&w.headline),
        what: c(&w.what),
        why: c(&w.why),
        mood: Mood { label: mood.label, line: c(&mood.line), takes: if quiet { takes.into_iter().take(3).collect() } else { takes } },
    })
}

fn mood_emoji(label: &str) -> &'static str {
    match label {
        "mostly for" => "👍",
        "mostly against" => "😡",
        "split" => "⚖️",
        "joking about it" => "😂",
        "no clear reaction yet" => "🤷",
        _ => "💬",
    }
}

/// Where a card's story came from, for its last line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Origin {
    pub blizzard: bool,
    pub sub: String,
    pub link: String,
    pub created_at: i64,
    pub official: Option<String>,
}

/// The card's text (also the backtest sheet's): no numbers, two links at most.
#[must_use]
pub fn card_text(o: &Origin, w: &Writeup) -> String {
    let official = o.official.as_deref().filter(|x| official_link(x) && *x != o.link);
    let where_ = if o.blizzard { "Blizzard".to_owned() } else { format!("r/{}", o.sub) };
    let mut tail = vec![where_, format!("<t:{}:R>", o.created_at)];
    if thread_link(&o.link) {
        tail.push(format!("[{}]({})", if o.blizzard { "Blizzard's post" } else { "thread" }, o.link));
    }
    if let Some(official) = official {
        tail.push(format!("[{}]({official})", link_label(official)));
    }
    let mut lines = vec![
        format!("### {}", w.headline),
        format!("**What happened** {}", w.what),
        format!("**What players think** {} {}", mood_emoji(&w.mood.label), w.mood.line),
    ];
    lines.extend(w.mood.takes.iter().map(|t| format!("- {t}")));
    lines.push(format!("**Why it matters to us** {}", w.why));
    lines.push(format!("-# {}", tail.join(" · ")));
    lines.join("\n")
}

/// The news card: components v2, with sound (the owner, 20 Nov), pinging nobody; `note`: a
/// small line under it (the backtest's mark).
#[must_use]
pub fn card(o: &Origin, w: &Writeup, note: Option<&str>) -> Value {
    let text = match note {
        Some(note) => format!("{}\n-# {note}", card_text(o, w)),
        None => card_text(o, w),
    };
    json!({
        "flags": IS_COMPONENTS_V2,
        "allowed_mentions": { "parse": [] },
        "components": [{ "type": 17, "accent_color": 0x0014_8eff, "components": [{ "type": 10, "content": text }] }],
    })
}
