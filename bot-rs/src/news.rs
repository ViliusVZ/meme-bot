//! Port of `news.ts`: WoW news, second version (plan 06). What blows up on the WoW subreddits and
//! what Blizzard posts for Forever, collected and filtered here, written up by an outside writer (a
//! scheduled Claude agent) through two routes: GET /news/queue and POST /news/article.
//!
//! Every hour, in the background, on the leader:
//! 1. collect: each subreddit's top of the day and hot (Reddit's feeds, one request a minute), and
//!    Blizzard's blue tracker, Forever's topics only (the forum's category), into `news_stories`;
//!    each dated section of a running post that no staff reply carries is a story of its own;
//! 2. filter, in code: at most 36 h old (Blizzard's posts 48), not pinned or removed or handled, and
//!    hot for its own subreddit (newscard.rs `not_hot`); crossposts (the same title) are one story;
//! 3. ripen: 40 comments in its thread's feed, or [`RIPE_AGE`] old; then what the writer is given is
//!    read once and kept on the row (`material`), so the queue answers at once.
//!
//! The writer takes up to three ready stories and sends back a write-up or a skip; code checks it
//! (newscard.rs `check`) and posts the card, at most NEWS_DAILY_POSTS a day, once per story. The
//! first run posts nothing. The owner hears after 24 h without one good collect, or 24 h of stories
//! waiting while the writer never asked. The backtest builds each past day's queue (up to 8) the
//! same way, for the test bot's sample sheet. No channel configured: none of this runs.
//!
//! Carried over from Node: the header of news.ts says stories ripen at 3 hours old; the code (and
//! so this port) uses [`RIPE_AGE`], 2 hours.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use laravel::db;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::alerts::{Alerts, Problem};
use crate::background::Background;
use crate::clock::Clock;
use crate::config::AppConfig;
use crate::discord::DiscordApi;
use crate::downtime::is_downtime_notice;
use crate::json::json_text;
use crate::localtime::{LocalTime, calendar};
use crate::newscard::{DEFAULT_BAR, Heat, MAX_AGE, OFFICIAL_AGE, Origin, Writeup, bar_from, card, card_text, check as check_writeup, clean, dates_in, js_round, not_hot, official_link, same_title, sections_in, title_for, up_to};
use crate::newsfeeds::{FeedFailure, Listed, Listing, RedditNews, Thread, js, plain, xml};
use crate::outbound::{Outbound, Request, Response};
use crate::settings;

pub const FORUM: &str = "https://eu.forums.blizzard.com/en/wow";
pub const FEED: &str = "https://eu.forums.blizzard.com/en/wow/groups/blizzard-tracker/posts.rss";
/// The forum's category of WoW: Forever's posts.
pub const FOREVER_CATEGORY: i64 = 360;
const UA: &str = "DiscordBot (https://github.com/ViliusVZ/meme-bot, 3.0)";
/// A run an hour; a failed one is tried again the next hour.
pub const EVERY: i64 = 3600;
/// …or [`RIPE_AGE`] old: then there's a mood to report.
pub const RIPE_COMMENTS: usize = 40;
pub const RIPE_AGE: i64 = 2 * 3600;
/// No good collect (or no word from the writer) for this long → tell the owner.
pub const STALE: i64 = 24 * 3600;
/// Stories the queue hands the writer at once…
pub const QUEUE_SIZE: usize = 3;
/// …and a backtest day's queue (the writer picks).
pub const BACKTEST_QUEUE: usize = 8;
const RUNNING_DAYS: i64 = 14;
const LEVEL_AGE: i64 = 24 * 3600;
const THREADS_PER_RUN: i64 = 6;
const COMMENTS_SHOWN: usize = 25;
const POSTED_SHOWN: usize = 10;
const DAY_SEC: i64 = 86_400;
const FEED_TIMEOUT: Duration = Duration::from_secs(20);
const ARTICLE_TIMEOUT: Duration = Duration::from_secs(15);
const ARTICLE_MAX: usize = 6000;
const FORUM_TEXT: usize = 4000;
const FORUM_COMMENT: usize = 600;
const RUN: &str = "news_run";
const LEVELS: &str = "news_levels";
const TOPICS: &str = "news_topics";
const WRITER: &str = "news_writer";
const SHEET: &str = "backtest:sheet";

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a valid regex")
}

// ---------------------------------------------------------------- the pure parts

/// A staff post of the blue tracker. Each link is …/t/<slug>/<topic>/<post number>.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Post {
    pub topic: i64,
    pub post: i64,
    pub title: String,
    pub link: String,
    pub excerpt: String,
    pub published: i64,
}

/// The blue tracker's staff posts (an unreadable date: 0; Node's NaN).
#[must_use]
pub fn parse_feed(xml_text: &str) -> Vec<Post> {
    static LINK: LazyLock<Regex> = LazyLock::new(|| re(r"/t/[^/]+/([0-9]+)/([0-9]+)"));
    static TAG: LazyLock<Regex> = LazyLock::new(|| re(r"<[^>]+>"));
    static SPACE: LazyLock<Regex> = LazyLock::new(|| re(r"\s+"));
    let doc = xml::parse(xml_text, xml::Options { attributes: false, numbers: true });
    let Some(channel) = doc.first("rss").and_then(|r| r.first("channel")) else { return Vec::new() };
    let mut out = Vec::new();
    for it in channel.all("item") {
        let link = xml::js_string_of(it, "link");
        let Some(m) = LINK.captures(&link) else { continue };
        let description = xml::js_string_of(it, "description");
        let text = SPACE.replace_all(&TAG.replace_all(&description, " "), " ").into_owned();
        let published = xml::value_of(it, "pubDate").unwrap_or_else(|| "undefined".into());
        out.push(Post {
            topic: m[1].parse().unwrap_or(0),
            post: m[2].parse().unwrap_or(0),
            title: js::trim(&xml::js_string_of(it, "title")).to_owned(),
            excerpt: js::cut(js::trim(&text), 600),
            published: js::unix(&published).unwrap_or(0),
            link,
        });
    }
    out
}

/// One post of a Blizzard forum topic, as plain text; `edited`: when it last changed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForumPost {
    pub n: i64,
    pub at: i64,
    pub staff: bool,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edited: Option<i64>,
}

/// A Blizzard forum topic: its category (`None`: not given), its title, its posts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Topic {
    pub category: Option<i64>,
    pub title: String,
    pub posts: Vec<ForumPost>,
}

/// The post number in a forum link (…/t/<slug>/<topic>/<n>); 1 when it has none.
#[must_use]
pub fn post_number(link: &str) -> i64 {
    static N: LazyLock<Regex> = LazyLock::new(|| re(r"/t/[^/]+/[0-9]+/([0-9]+)"));
    N.captures(link).and_then(|c| c[1].parse().ok()).unwrap_or(1)
}

/// A staff post's link, made the topic's opening post's.
fn opening_link(link: &str) -> String {
    static END: LazyLock<Regex> = LazyLock::new(|| re(r"(/t/[^/]+/[0-9]+)(?:/[0-9]+)?$"));
    END.replace(link, "${1}/1").into_owned()
}

/// A staff post's story id: the topic for the post that opened it, the topic and post for a reply.
#[must_use]
pub fn blizzard_id(topic: i64, post: i64) -> String {
    if post == 1 { format!("blizzard:{topic}") } else { format!("blizzard:{topic}/{post}") }
}

/// A running post's section's story id: the topic and the section's day.
#[must_use]
pub fn section_id(topic: &str, day: &str) -> String {
    format!("blizzard:{topic}#{day}")
}

fn section_of(id: &str) -> Option<String> {
    static DAY: LazyLock<Regex> = LazyLock::new(|| re(r"#([0-9]{4}-[0-9][0-9]-[0-9][0-9])$"));
    DAY.captures(id).map(|c| c[1].to_owned())
}

/// What a write-up is given from a forum post: its text and the players' replies.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Material {
    pub text: String,
    pub comments: Vec<String>,
}

/// What a write-up is given from a Blizzard forum topic for its post `n`, at `at`: that post's own
/// text (the opening post as it stood on `day`), and the players' replies after it posted by then.
#[must_use]
pub fn forum_material(posts: &[ForumPost], n: i64, at: i64, day: &str) -> Option<Material> {
    let own = posts.iter().find(|p| p.n == n)?;
    let mut later: Vec<String> = posts.iter().filter(|p| p.n > 1 && p.staff).filter_map(|p| dates_in(&p.text).into_iter().next()).collect();
    later.sort();
    let text = if n == 1 { up_to(&own.text, day, later.first().map(String::as_str)) } else { own.text.clone() };
    Some(Material {
        text: js::cut(&text, FORUM_TEXT),
        comments: posts.iter().filter(|p| p.n > n && !p.staff && p.at <= at && !p.text.is_empty()).map(|p| js::cut(&p.text, FORUM_COMMENT)).take(60).collect(),
    })
}

/// The dated sections of a running topic's opening post that are stories of their own.
#[must_use]
pub fn own_sections(posts: &[ForumPost], opened: &str, today: &str) -> Vec<crate::newscard::Section> {
    let Some(op) = posts.iter().find(|p| p.n == 1) else { return Vec::new() };
    let carried: HashSet<String> = posts.iter().filter(|p| p.n > 1 && p.staff).filter_map(|p| dates_in(&p.text).into_iter().next()).collect();
    sections_in(&op.text).into_iter().filter(|s| s.day.as_str() > opened && s.day.as_str() <= today && !carried.contains(&s.day)).collect()
}

/// A section story's material: its section, and the players' replies from `from` to `at`.
#[must_use]
pub fn section_material(posts: &[ForumPost], day: &str, from: i64, at: i64) -> Option<Material> {
    let op = posts.iter().find(|p| p.n == 1)?;
    let section = sections_in(&op.text).into_iter().find(|s| s.day == day)?;
    Some(Material {
        text: js::cut(&section.text, FORUM_TEXT),
        comments: posts.iter().filter(|p| p.n > 1 && !p.staff && p.at >= from && p.at <= at && !p.text.is_empty()).map(|p| js::cut(&p.text, FORUM_COMMENT)).take(60).collect(),
    })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Article {
    pub url: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfficialPost {
    pub url: String,
    pub title: String,
    pub text: String,
}

/// What the writer is given about a story, kept on its row once it ripened.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Prepared {
    pub text: String,
    pub article: Option<Article>,
    pub official_post: Option<OfficialPost>,
    pub comments: Vec<String>,
    pub comment_count: f64,
}

/// One story in the queue, as the writer gets it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QueuedStory {
    pub id: String,
    pub source: String,
    pub subreddit: String,
    pub title: String,
    pub link: String,
    pub points_to: String,
    pub posted_hours_ago: f64,
    pub text: String,
    pub article: Option<Article>,
    pub official_post: Option<OfficialPost>,
    pub comments: Vec<String>,
    pub comment_count: f64,
}

/// A backtest day's story: what the queue answers, and what its card is made from.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct BtStory {
    #[serde(flatten)]
    q: QueuedStory,
    sub: String,
    created_at: i64,
    official: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct BtDay {
    day: String,
    at: i64,
    posts: i64,
    over: i64,
    stories: Vec<BtStory>,
    missing: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Sheet {
    at: i64,
    today: String,
    levels: Map<String, Value>,
    days: Vec<BtDay>,
}

/// The writer's answer for one story: a write-up, or a skip with its reason; `day`: a backtest day's.
#[derive(Clone, Debug, PartialEq)]
pub struct ArticleInput {
    pub id: String,
    pub day: Option<String>,
    pub answer: Answer,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Answer {
    Skip(String),
    Write(Writeup),
}

impl ArticleInput {
    /// `Schema.decodeUnknown(ArticleInput)`: `{id, day?, skip}` or `{id, day?, headline, what, mood, why}`.
    ///
    /// # Errors
    ///
    /// Neither shape: what's wrong.
    pub fn decode(value: &Value) -> Result<Self, String> {
        let obj = value.as_object().ok_or_else(|| "Expected an object".to_owned())?;
        let id = obj.get("id").and_then(Value::as_str).ok_or_else(|| "id: Expected string".to_owned())?.to_owned();
        let day = match obj.get("day") {
            None => None,
            Some(Value::String(d)) => Some(d.clone()),
            Some(_) => return Err("day: Expected string".into()),
        };
        if let Some(Value::String(skip)) = obj.get("skip") {
            return Ok(Self { id, day, answer: Answer::Skip(skip.clone()) });
        }
        let w = Writeup::decode(value).ok_or_else(|| "Expected a skip or a write-up (headline, what, mood, why)".to_owned())?;
        Ok(Self { id, day, answer: Answer::Write(w) })
    }
}

/// The writer's request can't be done (the status it answers with, and why), or the database failed.
#[derive(Debug)]
pub enum NewsError {
    Refused { status: u16, reason: String },
    Db(laravel::Error),
}

impl From<laravel::Error> for NewsError {
    fn from(e: laravel::Error) -> Self {
        Self::Db(e)
    }
}

fn refuse<T>(status: u16, reason: impl Into<String>) -> Result<T, NewsError> {
    Err(NewsError::Refused { status, reason: reason.into() })
}

/// A `news_stories` row.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Story {
    pub id: String,
    pub source: String,
    pub sub: String,
    pub title: String,
    pub link: String,
    pub url: String,
    pub body: String,
    pub created_at: i64,
    pub first_seen: i64,
    pub last_seen: i64,
    pub top_rank: Option<i64>,
    pub best_rank: Option<i64>,
    pub hot_rank: Option<i64>,
    pub prev_hot_rank: Option<i64>,
    pub prev_at: Option<i64>,
    pub state: String,
    pub reason: Option<String>,
    pub official: Option<String>,
    pub writeup: Option<Value>,
    pub material: Option<Value>,
    pub posted_at: Option<i64>,
}

const STORY_COLUMNS: &str = "id, source, sub, title, link, url, body, created_at, first_seen, last_seen, top_rank, best_rank, hot_rank, prev_hot_rank, prev_at, state, reason, official, writeup::text AS writeup, material::text AS material, posted_at";

fn story_of(row: &laravel::db::AnyRow) -> laravel::Result<Story> {
    let rank = |c: &str| -> laravel::Result<Option<i64>> { Ok(row.try_get::<Option<i32>>(c)?.map(i64::from)) };
    let jsonb = |c: &str| -> laravel::Result<Option<Value>> { Ok(row.try_get::<Option<String>>(c)?.and_then(|t| serde_json::from_str(&t).ok())) };
    Ok(Story {
        id: row.try_get("id")?,
        source: row.try_get("source")?,
        sub: row.try_get("sub")?,
        title: row.try_get("title")?,
        link: row.try_get("link")?,
        url: row.try_get("url")?,
        body: row.try_get("body")?,
        created_at: row.try_get("created_at")?,
        first_seen: row.try_get("first_seen")?,
        last_seen: row.try_get("last_seen")?,
        top_rank: rank("top_rank")?,
        best_rank: rank("best_rank")?,
        hot_rank: rank("hot_rank")?,
        prev_hot_rank: rank("prev_hot_rank")?,
        prev_at: row.try_get("prev_at")?,
        state: row.try_get("state")?,
        reason: row.try_get("reason")?,
        official: row.try_get("official")?,
        writeup: jsonb("writeup")?,
        material: jsonb("material")?,
        posted_at: row.try_get("posted_at")?,
    })
}

async fn stories_where(condition: &str, binds: Vec<Value>) -> laravel::Result<Vec<Story>> {
    let sql = format!("SELECT {STORY_COLUMNS} FROM news_stories WHERE {condition}");
    let mut q = db::default_connection()?.query(sqlx::AssertSqlSafe(sql));
    for b in binds {
        q = match b {
            Value::String(s) => q.bind(s),
            Value::Number(n) => q.bind(n.as_i64().unwrap_or(0)),
            // a list goes as JSON text (laravel binds a Vec as jsonb, which `= ANY` won't take): the SQL unpacks it with `ids($n)`
            v @ Value::Array(_) => q.bind(crate::json::json_text(&v)),
            _ => q,
        };
    }
    q.select().await?.iter().map(story_of).collect()
}

/// A row's identity within one day (`===` on the objects).
fn addr(r: &BtRow) -> usize {
    std::ptr::from_ref(r) as usize
}

fn label(source: &str, sub: &str) -> String {
    if source == "blizzard" { "Blizzard's forums".into() } else { format!("r/{sub}") }
}

fn limit_of(source: &str) -> i64 {
    if source == "blizzard" { OFFICIAL_AGE } else { MAX_AGE }
}

fn external_id(id: &str) -> &str {
    id.strip_prefix("reddit:").unwrap_or(id)
}

/// What the ranking and the crossposts read of a story (a row of the table or of a backtest day).
trait Ranked {
    fn id(&self) -> &str;
    fn blizzard(&self) -> bool;
    /// `rank ?? best_rank ?? 99`.
    fn rank(&self) -> i64;
    fn created_at(&self) -> i64;
    /// `None`: no state (a backtest row).
    fn state(&self) -> Option<&str>;
}

impl Ranked for Story {
    fn id(&self) -> &str {
        &self.id
    }
    fn blizzard(&self) -> bool {
        self.source == "blizzard"
    }
    fn rank(&self) -> i64 {
        self.best_rank.unwrap_or(99)
    }
    fn created_at(&self) -> i64 {
        self.created_at
    }
    fn state(&self) -> Option<&str> {
        Some(&self.state)
    }
}

/// Best first: a Blizzard staff post as a top story, a thread by its best place; then the older.
fn by_rank<S: Ranked>(a: &S, b: &S) -> std::cmp::Ordering {
    let rank_of = |s: &S| if s.blizzard() { 1 } else { s.rank() };
    rank_of(a).cmp(&rank_of(b)).then(a.created_at().cmp(&b.created_at())).then_with(|| a.id().cmp(b.id()))
}

/// A story's card's official link: Blizzard's post about it, or the page the thread points at.
fn official_of(s: &Story) -> Option<String> {
    s.official.clone().or_else(|| (s.source == "reddit" && official_link(&s.url)).then(|| s.url.clone()))
}

struct Crossposts<'a, S> {
    kept: &'a S,
    official: Option<&'a S>,
    repeats: Vec<&'a S>,
}

/// One title's stories: the thread kept (the one already handled, else the best), the other
/// threads its repeats, and Blizzard's post of that title its official one when it's the only one.
fn crossposts<'a, S: Ranked>(group: &[&'a S]) -> Option<Crossposts<'a, S>> {
    let threads: Vec<&S> = group.iter().copied().filter(|s| !s.blizzard()).collect();
    if threads.is_empty() || group.len() < 2 {
        return None;
    }
    let kept = threads.iter().copied().find(|s| s.state().is_some_and(|x| x != "candidate")).unwrap_or_else(|| {
        let mut sorted = threads.clone();
        sorted.sort_by(|a, b| by_rank(*a, *b));
        sorted[0]
    });
    let blizzard: Vec<&S> = group.iter().copied().filter(|s| s.blizzard()).collect();
    let official = if blizzard.len() == 1 { Some(blizzard[0]) } else { None };
    let mut repeats: Vec<&S> = threads.into_iter().filter(|s| !std::ptr::eq(*s, kept)).collect();
    repeats.extend(official);
    Some(Crossposts { kept, official, repeats })
}

/// `Math.round(x)` of a story's age in tenths of hours.
fn hours_ago(t: i64, created_at: i64) -> f64 {
    (js_round((t - created_at) as f64 / 360.0) / 10.0).max(0.0)
}

#[allow(clippy::too_many_arguments)]
fn to_queued(id: &str, source: &str, sub: &str, title: &str, link: &str, url: &str, created_at: i64, p: Prepared, t: i64) -> QueuedStory {
    QueuedStory {
        id: id.to_owned(),
        source: source.to_owned(),
        subreddit: label(source, sub),
        title: title.to_owned(),
        link: link.to_owned(),
        points_to: url.to_owned(),
        posted_hours_ago: hours_ago(t, created_at),
        text: p.text,
        article: p.article,
        official_post: p.official_post,
        comments: p.comments,
        comment_count: p.comment_count,
    }
}

fn to_value<T: Serialize>(x: &T) -> Value {
    serde_json::to_value(x).unwrap_or(Value::Null)
}

fn decoded<T: for<'de> Deserialize<'de>>(value: Option<&Value>) -> Option<T> {
    serde_json::from_value(value?.clone()).ok()
}

/// The main part of a page (`<article>` or `<main>`, else `<body>`, else all of it).
fn main_part(html: &str) -> &str {
    static OPEN: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)<(article|main)(?-u:\b)"));
    static BODY: LazyLock<Regex> = LazyLock::new(|| re(r"(?is)<body(?-u:\b).*</body>"));
    for m in OPEN.captures_iter(html) {
        let whole = m.get(0).expect("the match");
        let close = format!("</{}>", m[1].to_ascii_lowercase());
        let rest = &html[whole.end()..];
        if let Some(end) = rest.to_ascii_lowercase().find(&close) {
            return &html[whole.start()..whole.end() + end + close.len()];
        }
    }
    BODY.find(html).map_or(html, |m| m.as_str())
}

/// One Discourse topic's JSON, read as news.ts's schema reads it (`None`: not that shape).
fn discourse(v: &Value) -> Option<Topic> {
    let obj = v.as_object()?;
    let title = match obj.get("title") {
        None => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(_) => return None,
    };
    let category = match obj.get("category_id") {
        None | Some(Value::Null) => None,
        Some(Value::Number(n)) => Some(n.as_f64()? as i64),
        Some(_) => return None,
    };
    let unix = |s: &str| js::unix(s).unwrap_or(0);
    let mut posts = Vec::new();
    for p in obj.get("post_stream")?.as_object()?.get("posts")?.as_array()? {
        let p = p.as_object()?;
        let n = p.get("post_number")?.as_f64()? as i64;
        let created = p.get("created_at")?.as_str()?;
        let updated = match p.get("updated_at") {
            None => None,
            Some(Value::String(s)) => Some(s.clone()),
            Some(_) => return None,
        };
        let cooked = p.get("cooked")?.as_str()?;
        let staff = match p.get("staff") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => return None,
        };
        posts.push(ForumPost { n, at: unix(created), staff, text: plain(cooked), edited: updated.filter(|u| !u.is_empty()).map(|u| unix(&u)) });
    }
    Some(Topic { category, title, posts })
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct RunTimes {
    ok: i64,
    tried: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    since: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    alerted: Option<i64>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct WriterTimes {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    heard: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    waiting: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    alerted: Option<i64>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Level {
    bar: i64,
    at: i64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct TopicInfo {
    forever: bool,
    running: bool,
    link: String,
    at: i64,
}

/// A Blizzard story found this hour.
#[derive(Clone, Debug)]
struct Blue {
    id: String,
    title: String,
    link: String,
    body: String,
    created_at: i64,
}

/// A backtest day's row (a thread of the week's top, or Blizzard's post).
#[derive(Clone, Debug)]
struct BtRow {
    id: String,
    blizzard: bool,
    sub: String,
    title: String,
    link: String,
    url: String,
    body: String,
    created_at: i64,
    rank: i64,
    removed: bool,
}

impl Ranked for BtRow {
    fn id(&self) -> &str {
        &self.id
    }
    fn blizzard(&self) -> bool {
        self.blizzard
    }
    fn rank(&self) -> i64 {
        self.rank
    }
    fn created_at(&self) -> i64 {
        self.created_at
    }
    fn state(&self) -> Option<&str> {
        None
    }
}

/// A backtest mark: a card posted, or a skip.
struct Mark {
    day: String,
    id: String,
    at: i64,
    posted: Option<BtPosted>,
    skipped: Option<BtSkipped>,
}

#[derive(Clone, Debug, Deserialize)]
struct BtPosted {
    message_id: String,
    headline: Option<String>,
    writeup: Option<Value>,
}

#[derive(Clone, Debug, Deserialize)]
struct BtSkipped {
    reason: String,
}

/// A subreddit's top of the day and hot (`None`: that feed failed).
type SubListings = (String, Option<Vec<Listed>>, Option<Vec<Listed>>);

/// What one run did (absent keys: nothing of that kind), in the order Node set them.
pub type RunResult = Map<String, Value>;

// ---------------------------------------------------------------- the service

pub struct News {
    config: AppConfig,
    clock: Clock,
    outbound: Arc<dyn Outbound>,
    discord: Arc<dyn DiscordApi>,
    reddit: Arc<RedditNews>,
    alerts: Arc<Alerts>,
    background: Arc<Background>,
    time: Arc<LocalTime>,
    running: Arc<AtomicBool>,
    testing: Arc<AtomicBool>,
}

enum Fetched<T> {
    Ok(T),
    Failed(String),
}

/// One thing a run couldn't fetch. `refused`: Reddit itself said 403 (it refuses every logged-out
/// request since 15 Dec): the run still isn't a good collect, but that alone never DMs (16 Dec).
struct Failure {
    text: String,
    refused: bool,
}

impl Failure {
    const fn new(text: String, refused: bool) -> Self {
        Self { text, refused }
    }
}

impl News {
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn new(
        config: AppConfig,
        clock: Clock,
        outbound: Arc<dyn Outbound>,
        discord: Arc<dyn DiscordApi>,
        reddit: Arc<RedditNews>,
        alerts: Arc<Alerts>,
        background: Arc<Background>,
        time: Arc<LocalTime>,
    ) -> Self {
        Self { config, clock, outbound, discord, reddit, alerts, background, time, running: Arc::new(AtomicBool::new(false)), testing: Arc::new(AtomicBool::new(false)) }
    }

    fn subs(&self) -> &[String] {
        &self.config.news_subreddits
    }

    /// news.ts's `save`: a new row gets the column default (the database's `now()`), a replaced one
    /// the bot's clock (`onConflictDoUpdate({ set: { value, updated_at: at } })`).
    async fn save(&self, key: &str, value: &Value) -> laravel::Result<()> {
        let text = crate::json::json_text(value);
        let at = self.clock.now_iso();
        db::query!(
            "INSERT INTO settings (key, value) VALUES ({key}, {text}::jsonb)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value, updated_at = {at}::timestamptz"
        )
        .insert()
        .await?;
        Ok(())
    }

    async fn read<T: for<'de> Deserialize<'de>>(key: &str) -> laravel::Result<Option<T>> {
        Ok(decoded(settings::get(key).await?.as_ref()))
    }

    async fn get(&self, url: &str, timeout: Duration) -> Result<Response, String> {
        match self.clock.timeout(timeout, self.outbound.send(Request::new("GET", url).header("User-Agent", UA))).await {
            Err(t) => Err(t.to_string()),
            Ok(Err(e)) => Err(e.to_string()),
            Ok(Ok(res)) => Ok(res),
        }
    }

    async fn fetch_feed(&self) -> Result<Vec<Post>, String> {
        let res = self.get(FEED, FEED_TIMEOUT).await?;
        if !(200..300).contains(&res.status) {
            return Err(format!("blue tracker -> {}", res.status));
        }
        Ok(parse_feed(&res.text()))
    }

    /// A Blizzard or Wowhead page as plain text (its main part), or `None` when it won't come.
    async fn article(&self, url: &str) -> Option<String> {
        if !official_link(url) {
            return None;
        }
        match self.get(url, ARTICLE_TIMEOUT).await {
            Err(e) => {
                tracing::info!("news: no article from {url} {e}");
                None
            }
            Ok(res) if res.status != 200 => None,
            Ok(res) => {
                let html = res.text();
                let text = js::cut(&plain(main_part(&html)), ARTICLE_MAX);
                (!text.is_empty()).then_some(text)
            }
        }
    }

    /// A Blizzard forum topic around post `n` of its link, from the forum's JSON.
    async fn forum_topic(&self, link: &str) -> Option<Topic> {
        static TOPIC: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)^(https://[^/?#]*forums\.blizzard\.com/[^?#]*?/t/[^/?#]+/[0-9]+)(?:/([0-9]+))?"));
        let m = TOPIC.captures(link)?;
        let url = format!("{}{}.json", &m[1], m.get(2).map(|n| format!("/{}", n.as_str())).unwrap_or_default());
        match self.get(&url, ARTICLE_TIMEOUT).await {
            Err(e) => {
                tracing::info!("news: no forum topic from {link} {e}");
                None
            }
            Ok(res) if res.status != 200 => None,
            Ok(res) => match res.json() {
                Ok(v) => discourse(&v),
                Err(e) => {
                    tracing::info!("news: no forum topic from {link} {e}");
                    None
                }
            },
        }
    }

    fn attempt<T>(what: &str, got: Result<T, String>) -> Fetched<T> {
        match got {
            Ok(x) => Fetched::Ok(x),
            Err(e) => {
                tracing::info!("news: {what} failed: {e}");
                Fetched::Failed(format!("{what}: {e}"))
            }
        }
    }

    fn day_start(&self, t: i64) -> i64 {
        let l = self.time.at(t);
        self.time.wall_to_unix(l.y, l.m, l.d, 0, 0)
    }

    /// A Vilnius day's first and last second.
    fn day_bounds(&self, day: &str) -> (i64, i64) {
        let parts: Vec<i64> = day.split('-').map(|x| x.parse().unwrap_or(0)).collect();
        let (y, m, d) = (parts[0], parts.get(1).copied().unwrap_or(1), parts.get(2).copied().unwrap_or(1));
        let next = calendar(y, m, d, 1);
        (self.time.wall_to_unix(y, m, d, 0, 0), self.time.wall_to_unix(next.y, next.m, next.d, 0, 0) - 1)
    }

    fn today_line(&self, t: i64) -> String {
        let l = self.time.at(t);
        format!("{}, {}, {} Vilnius", self.time.weekday(&l.day), l.day, l.hm)
    }

    /// The section stories of a running topic, made when they appeared, by `at`.
    fn sections_of(&self, topic: &str, tp: &Topic, link: &str, at: i64) -> Vec<Blue> {
        let Some(op) = tp.posts.iter().find(|p| p.n == 1) else { return Vec::new() };
        own_sections(&tp.posts, &self.time.at(op.at).day, &self.time.at(at).day)
            .into_iter()
            .map(|s| {
                let (_, end) = self.day_bounds(&s.day);
                let made = match op.edited {
                    Some(e) if self.time.at(e).day == s.day => e,
                    _ => end,
                };
                Blue { id: section_id(topic, &s.day), title: title_for(&tp.title, &s.day), link: link.to_owned(), body: js::cut(&s.text, 600), created_at: made.min(at) }
            })
            .collect()
    }

    /// Forever's topic, by the forum's category; while its JSON won't come, by a mention of Forever.
    fn forever_of(tp: Option<&Topic>, title: &str, excerpt: &str) -> bool {
        static FOREVER: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)(?-u:\b)forever(?-u:\b)"));
        match tp.and_then(|t| t.category) {
            Some(c) => c == FOREVER_CATEGORY,
            None => FOREVER.is_match(&format!("{title} {excerpt}")),
        }
    }

    // ---------------------------------------------------------------- 1. collect

    async fn levels_for(&self, t: i64, failures: &mut Vec<Failure>) -> laravel::Result<Map<String, Value>> {
        let mut levels: Map<String, Value> = settings::get(LEVELS).await?.and_then(|v| v.as_object().cloned()).filter(|m| m.values().all(|x| decoded::<Level>(Some(x)).is_some())).unwrap_or_default();
        let mut changed = false;
        for sub in self.subs() {
            if let Some(l) = decoded::<Level>(levels.get(sub))
                && t - l.at < LEVEL_AGE
            {
                continue;
            }
            // the embed widget has no month listing (fix round 2, 6 Dec): the last learned level
            // stays, with no request and no "r/… month failed … -> 501" line every hour. Node asked
            // anyway and logged its synthetic 501 each time. (Nothing under embed measures the same
            // thing: the week's top 100 is a lower bar than the month's.)
            if !self.reddit.has(Listing::Month) {
                continue;
            }
            let month = self.reddit.listing(sub, Listing::Month).await;
            let refused = month.as_ref().is_err_and(FeedFailure::refused_by_reddit);
            match Self::attempt(&format!("r/{sub} month"), month.map_err(|e| e.to_string())) {
                Fetched::Failed(f) => {
                    // 501: the source has no month: the last learned level stays
                    if !f.ends_with("-> 501") {
                        failures.push(Failure::new(f, refused));
                    }
                }
                Fetched::Ok(month) => {
                    let created: Vec<i64> = month.iter().map(|p| p.created).collect();
                    levels.insert(sub.clone(), json!({ "bar": bar_from(&created, t), "at": t }));
                    changed = true;
                }
            }
        }
        if changed {
            self.save(LEVELS, &Value::Object(levels.clone())).await?;
        }
        Ok(levels)
    }

    async fn blizzard_stories(&self, posts: &[Post], t: i64) -> laravel::Result<Vec<Blue>> {
        let mut topics: Map<String, Value> = settings::get(TOPICS).await?.and_then(|v| v.as_object().cloned()).filter(|m| m.values().all(|x| decoded::<TopicInfo>(Some(x)).is_some())).unwrap_or_default();
        let mut fetched: HashMap<String, Option<Topic>> = HashMap::new();
        let mut forever: HashMap<i64, bool> = HashMap::new();
        for p in posts {
            if forever.contains_key(&p.topic) {
                continue;
            }
            if let Some(known) = decoded::<TopicInfo>(topics.get(&p.topic.to_string())) {
                forever.insert(p.topic, known.forever);
                continue;
            }
            let link = opening_link(&p.link);
            let tp = self.forum_topic(&link).await;
            forever.insert(p.topic, Self::forever_of(tp.as_ref(), &p.title, &p.excerpt));
            if let Some(tp) = &tp
                && let Some(category) = tp.category
            {
                let running = tp.posts.iter().find(|x| x.n == 1).is_some_and(|op| !dates_in(&op.text).is_empty());
                topics.insert(p.topic.to_string(), json!({ "forever": category == FOREVER_CATEGORY, "running": running, "link": link, "at": t }));
            }
            fetched.insert(p.topic.to_string(), tp);
        }
        let mut out: Vec<Blue> = posts
            .iter()
            .filter(|p| !p.excerpt.is_empty() && forever.get(&p.topic).copied().unwrap_or(false))
            .map(|p| Blue { id: blizzard_id(p.topic, p.post), title: p.title.clone(), link: p.link.clone(), body: p.excerpt.clone(), created_at: p.published })
            .collect();
        // JS object keys: integer-like keys first, ascending; then the rest in insertion order
        let mut keys: Vec<String> = topics.keys().cloned().collect();
        keys.sort_by(|a, b| match (a.parse::<u32>(), b.parse::<u32>()) {
            (Ok(x), Ok(y)) => x.cmp(&y),
            (Ok(_), Err(_)) => std::cmp::Ordering::Less,
            (Err(_), Ok(_)) => std::cmp::Ordering::Greater,
            _ => std::cmp::Ordering::Equal,
        });
        let mut kept = Map::new();
        for topic in keys {
            let Some(info) = decoded::<TopicInfo>(topics.get(&topic)) else { continue };
            if t - info.at > RUNNING_DAYS * DAY_SEC {
                continue;
            }
            kept.insert(topic.clone(), topics[&topic].clone());
            if !info.forever || !info.running {
                continue;
            }
            let tp = match fetched.get(&topic) {
                Some(tp) => tp.clone(),
                None => self.forum_topic(&info.link).await,
            };
            if let Some(tp) = tp {
                out.extend(self.sections_of(&topic, &tp, &info.link, t));
            }
        }
        topics = kept;
        self.save(TOPICS, &Value::Object(topics)).await?;
        Ok(out)
    }

    /// Everything the feeds show, into news_stories; `(seen, removed)`.
    async fn collect(&self, t: i64, first: bool, failures: &mut Vec<Failure>) -> laravel::Result<(usize, HashSet<String>)> {
        let official = Self::attempt("blue tracker", self.fetch_feed().await);
        let mut listed: Vec<SubListings> = Vec::new();
        for sub in self.subs() {
            let mut got: [Option<Vec<Listed>>; 2] = [None, None];
            for (i, kind) in [Listing::Day, Listing::Hot].into_iter().enumerate() {
                let what = format!("r/{sub} {}", if kind == Listing::Day { "top of the day" } else { "hot" });
                let listing = self.reddit.listing(sub, kind).await;
                let refused = listing.as_ref().is_err_and(FeedFailure::refused_by_reddit);
                match Self::attempt(&what, listing.map_err(|e| e.to_string())) {
                    Fetched::Ok(x) => got[i] = Some(x),
                    Fetched::Failed(f) => failures.push(Failure::new(f, refused)),
                }
            }
            let [day, hot] = got;
            listed.push((sub.clone(), day, hot));
        }
        let blue = match official {
            Fetched::Failed(f) => {
                failures.push(Failure::new(f, false));
                Vec::new()
            }
            Fetched::Ok(posts) => self.blizzard_stories(&posts, t).await?,
        };
        let mut ids: Vec<String> = Vec::new();
        for (_, day, hot) in &listed {
            for p in day.iter().flatten().chain(hot.iter().flatten()) {
                ids.push(format!("reddit:{}", p.id));
            }
        }
        ids.extend(blue.iter().map(|b| b.id.clone()));
        if ids.is_empty() {
            return Ok((0, HashSet::new()));
        }
        let mut unique: Vec<String> = Vec::new();
        for id in ids {
            if !unique.contains(&id) {
                unique.push(id);
            }
        }
        let known: HashMap<String, Story> = stories_where("id = ANY(ARRAY(SELECT jsonb_array_elements_text($1::jsonb)))", vec![json!(unique)]).await?.into_iter().map(|s| (s.id.clone(), s)).collect();
        let mut removed = HashSet::new();
        let mut rows: Vec<Story> = Vec::new();
        let mut have: HashSet<String> = HashSet::new();
        for (sub, day, hot) in &listed {
            let top: HashMap<&str, i64> = day.iter().flatten().map(|p| (p.id.as_str(), p.rank)).collect();
            let hot_rank: HashMap<&str, i64> = hot.iter().flatten().map(|p| (p.id.as_str(), p.rank)).collect();
            for p in day.iter().flatten().chain(hot.iter().flatten()) {
                let id = format!("reddit:{}", p.id);
                if have.contains(&id) {
                    continue;
                }
                let was = known.get(&id);
                if p.removed {
                    removed.insert(id.clone());
                }
                let rank = if day.is_some() { top.get(p.id.as_str()).copied() } else { was.and_then(|w| w.top_rank) };
                rows.push(Story {
                    id: id.clone(),
                    source: "reddit".into(),
                    sub: sub.clone(),
                    title: p.title.clone(),
                    link: p.link.clone(),
                    url: p.url.clone(),
                    body: p.body.clone(),
                    created_at: p.created,
                    first_seen: was.map_or(t, |w| w.first_seen),
                    last_seen: t,
                    top_rank: rank,
                    best_rank: match rank {
                        None => was.and_then(|w| w.best_rank),
                        Some(r) => Some(r.min(was.and_then(|w| w.best_rank).unwrap_or(r))),
                    },
                    hot_rank: if hot.is_some() { hot_rank.get(p.id.as_str()).copied() } else { was.and_then(|w| w.hot_rank) },
                    prev_hot_rank: was.and_then(|w| w.hot_rank),
                    prev_at: was.map(|w| w.last_seen),
                    state: was.map_or_else(|| (if first { "old" } else { "watch" }).to_owned(), |w| w.state.clone()),
                    ..Story::default()
                });
                have.insert(id);
            }
        }
        // a maintenance or restart notice isn't news: downtime.rs reads it (never the writer's)
        for b in &blue {
            if have.contains(&b.id) {
                continue;
            }
            let was = known.get(&b.id);
            let downtime = is_downtime_notice(&b.title);
            rows.push(Story {
                id: b.id.clone(),
                source: "blizzard".into(),
                sub: "blizzard".into(),
                title: b.title.clone(),
                link: b.link.clone(),
                url: String::new(),
                body: b.body.clone(),
                created_at: was.map_or(b.created_at, |w| w.created_at),
                first_seen: was.map_or(t, |w| w.first_seen),
                last_seen: t,
                prev_at: was.map(|w| w.last_seen),
                state: was.map_or_else(|| (if downtime { "skip" } else if first { "old" } else { "watch" }).to_owned(), |w| w.state.clone()),
                reason: match was {
                    Some(w) => w.reason.clone(),
                    None => downtime.then(|| "downtime notice".to_owned()),
                },
                ..Story::default()
            });
            have.insert(b.id.clone());
        }
        for r in &rows {
            let (id, source, sub, title, link, url, body, state, reason) = (&r.id, &r.source, &r.sub, &r.title, &r.link, &r.url, &r.body, &r.state, &r.reason);
            let (created_at, first_seen, last_seen, prev_at) = (r.created_at, r.first_seen, r.last_seen, r.prev_at);
            let small = |x: Option<i64>| x.map(|v| v as i32);
            let (top_rank, best_rank, hot_rank, prev_hot_rank) = (small(r.top_rank), small(r.best_rank), small(r.hot_rank), small(r.prev_hot_rank));
            db::query!(
                "INSERT INTO news_stories (id, source, sub, title, link, url, body, created_at, first_seen, last_seen, top_rank, best_rank, hot_rank, prev_hot_rank, prev_at, state, reason)
                 VALUES ({id}, {source}, {sub}, {title}, {link}, {url}, {body}, {created_at}, {first_seen}, {last_seen}, {top_rank}, {best_rank}, {hot_rank}, {prev_hot_rank}, {prev_at}, {state}, {reason})
                 ON CONFLICT (id) DO UPDATE SET title = excluded.title, link = excluded.link, url = excluded.url, body = excluded.body, last_seen = excluded.last_seen,
                 top_rank = excluded.top_rank, best_rank = excluded.best_rank, hot_rank = excluded.hot_rank, prev_hot_rank = excluded.prev_hot_rank, prev_at = excluded.prev_at"
            )
            .insert()
            .await?;
        }
        Ok((rows.iter().filter(|r| !known.contains_key(&r.id)).count(), removed))
    }

    // ---------------------------------------------------------------- 2. filter, 3. ripen

    async fn set_state(ids: &[String], state: &str, reason: Option<&str>) -> laravel::Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let ids = crate::json::json_text(&json!(ids));
        db::query!("UPDATE news_stories SET state = {state}, reason = {reason} WHERE id = ANY(ARRAY(SELECT jsonb_array_elements_text({ids}::jsonb)))").update().await?;
        Ok(())
    }

    async fn filter(&self, t: i64, levels: &Map<String, Value>, removed: &HashSet<String>) -> laravel::Result<usize> {
        let watched = stories_where("state = 'watch' AND last_seen = $1", vec![json!(t)]).await?;
        let hot: Vec<String> = watched
            .iter()
            .filter(|s| {
                let bar = decoded::<Level>(levels.get(&s.sub)).map_or(DEFAULT_BAR, |l| l.bar);
                let heat = Heat { sub: &s.sub, blizzard: s.source == "blizzard", title: &s.title, created_at: s.created_at, top_rank: s.top_rank, hot_rank: s.hot_rank, prev_hot_rank: s.prev_hot_rank };
                not_hot(&heat, bar, t, removed.contains(&s.id)).is_none()
            })
            .map(|s| s.id.clone())
            .collect();
        Self::set_state(&hot, "candidate", None).await?;
        Ok(hot.len())
    }

    async fn merge(&self, t: i64) -> laravel::Result<usize> {
        let open = stories_where("state = ANY(ARRAY(SELECT jsonb_array_elements_text($1::jsonb))) AND created_at >= $2", vec![json!(["candidate", "ready", "posted"]), json!(t - 7 * DAY_SEC)]).await?;
        let mut order: Vec<String> = Vec::new();
        let mut groups: HashMap<String, Vec<&Story>> = HashMap::new();
        for s in &open {
            let k = same_title(&s.title);
            if !groups.contains_key(&k) {
                order.push(k.clone());
            }
            groups.entry(k).or_default().push(s);
        }
        let mut repeats = 0;
        for k in order {
            let Some(c) = crossposts(&groups[&k]) else { continue };
            for s in &c.repeats {
                if s.state != "candidate" {
                    continue;
                }
                let (id, kept) = (&s.id, &c.kept.id);
                db::query!("UPDATE news_stories SET state = 'skip', reason = 'a repeat', same_as = {kept} WHERE id = {id} AND state = 'candidate'").update().await?;
                repeats += 1;
            }
            if let Some(official) = c.official
                && c.kept.official.is_none()
                && c.kept.state != "posted"
            {
                let (link, kept) = (&official.link, &c.kept.id);
                db::query!("UPDATE news_stories SET official = {link} WHERE id = {kept}").update().await?;
            }
        }
        Ok(repeats)
    }

    /// What the writer is given about a story at `at` (its thread's comments come from the caller).
    #[allow(clippy::too_many_arguments)]
    async fn material_for<'a, F, Fut>(&self, id: &str, blizzard: bool, link: &str, url: &str, body: &str, at: i64, mut comments: Vec<String>, official: Option<OfficialPost>, read_article: F, forum: Option<&Topic>) -> laravel::Result<Prepared>
    where
        F: FnOnce(String) -> Fut,
        Fut: std::future::Future<Output = laravel::Result<Option<String>>> + 'a,
    {
        let mut own: Option<Material> = None;
        if blizzard && let Some(forum) = forum {
            let opened = forum.posts.iter().find(|p| p.n == 1);
            let day = self.time.at(at).day;
            own = match section_of(id) {
                Some(section) => {
                    let (start, _) = self.day_bounds(&section);
                    section_material(&forum.posts, &section, start, at.min(start + 2 * DAY_SEC))
                }
                None => {
                    let n = post_number(link);
                    let as_of = match opened {
                        Some(o) if n == 1 => {
                            let o = self.time.at(o.at).day;
                            if o < day { o } else { day }
                        }
                        _ => day,
                    };
                    forum_material(&forum.posts, n, at, &as_of)
                }
            };
        }
        if let Some(own) = &own {
            comments.clone_from(&own.comments);
        }
        let target = if blizzard { if own.is_some() { String::new() } else { link.to_owned() } } else { url.to_owned() };
        let text = if official_link(&target) { read_article(target.clone()).await? } else { None };
        let count = comments.len();
        comments.truncate(COMMENTS_SHOWN);
        Ok(Prepared {
            text: own.map_or_else(|| body.to_owned(), |o| o.text),
            article: text.map(|text| Article { url: target, text }),
            official_post: if blizzard { None } else { official },
            comments,
            comment_count: count as f64,
        })
    }

    async fn blizzard_post(link: Option<&str>) -> laravel::Result<Option<OfficialPost>> {
        let Some(link) = link.filter(|l| !l.is_empty()) else { return Ok(None) };
        let found = stories_where("source = 'blizzard' AND link = $1", vec![json!(link)]).await?;
        Ok(found.into_iter().next().map(|b| OfficialPost { url: b.link, title: b.title, text: b.body }))
    }

    /// One story: ripe yet? then what the writer is given. `Err(why)`: not this run.
    async fn prepare(&self, s: &Story, t: i64) -> laravel::Result<Result<Prepared, &'static str>> {
        let mut comments = Vec::new();
        if s.source == "reddit" {
            let thread = Self::attempt(&format!("the thread {}", s.id), self.reddit.thread(&s.sub, external_id(&s.id)).await.map_err(|e| e.to_string()));
            let thread = match thread {
                Fetched::Failed(_) => return Ok(Err("waiting")),
                Fetched::Ok(x) => x,
            };
            if thread.post.as_ref().is_some_and(|p| p.removed) {
                Self::set_state(std::slice::from_ref(&s.id), "skip", Some("removed")).await?;
                return Ok(Err("removed"));
            }
            comments = thread.comments;
            if comments.len() < RIPE_COMMENTS && t - s.created_at < RIPE_AGE {
                let (n, id) = (comments.len() as i32, &s.id);
                db::query!("UPDATE news_stories SET comments = {n} WHERE id = {id}").update().await?;
                return Ok(Err("ripening"));
            }
        }
        let forum = if s.source == "blizzard" { self.forum_topic(&s.link).await } else { None };
        let official = Self::blizzard_post(s.official.as_deref()).await?;
        let prepared = self.material_for(&s.id, s.source == "blizzard", &s.link, &s.url, &s.body, t, comments, official, |url| async move { Ok(self.article(&url).await) }, forum.as_ref()).await?;
        // Blizzard's own posts go to the writer at once
        if s.source == "reddit" && (prepared.comment_count as usize) < RIPE_COMMENTS && t - s.created_at < RIPE_AGE {
            return Ok(Err("ripening"));
        }
        Ok(Ok(prepared))
    }

    async fn ripen(&self, t: i64) -> laravel::Result<(Vec<String>, usize)> {
        let mut waiting = stories_where("state = 'candidate'", vec![]).await?;
        waiting.sort_by(by_rank);
        let aged: Vec<String> = waiting.iter().filter(|s| t - s.created_at > limit_of(&s.source)).map(|s| s.id.clone()).collect();
        Self::set_state(&aged, "dropped", Some("too old")).await?;
        let mut threads = THREADS_PER_RUN;
        let mut ready = Vec::new();
        for s in &waiting {
            if aged.contains(&s.id) || (s.source == "reddit" && threads <= 0) {
                continue;
            }
            let p = self.prepare(s, t).await?;
            if s.source == "reddit" {
                threads -= 1;
            }
            let Ok(p) = p else { continue };
            let (material, n, id) = (json_text(&to_value(&p)), p.comment_count as i32, &s.id);
            db::query!("UPDATE news_stories SET state = 'ready', material = {material}::jsonb, comments = {n} WHERE id = {id} AND state = 'candidate'").update().await?;
            ready.push(s.title.clone());
        }
        // a story the writer never got to ages out, never posted late
        let stale: Vec<String> = stories_where("state = 'ready'", vec![]).await?.into_iter().filter(|s| t - s.created_at > limit_of(&s.source)).map(|s| s.id).collect();
        Self::set_state(&stale, "dropped", Some("too old")).await?;
        Ok((ready, aged.len() + stale.len()))
    }

    // ---------------------------------------------------------------- the run

    async fn watch(&self, t: i64, failures: &[Failure]) -> laravel::Result<()> {
        let s: RunTimes = Self::read(RUN).await?.unwrap_or(RunTimes { ok: 0, tried: t, ..RunTimes::default() });
        if failures.is_empty() {
            self.save(RUN, &json!({ "ok": t, "tried": s.tried })).await?;
        } else {
            let since = if s.ok != 0 { s.ok } else { s.since.unwrap_or(t) };
            if t - since >= STALE && !s.alerted.is_some_and(|a| t - a < STALE) {
                let ever = if s.ok != 0 { format!("<t:{}:R>", s.ok) } else { "ever".into() };
                let text = |kept: &[&str]| Problem::text(format!("{}\nno good collect since {ever}", kept.join("\n")));
                let all: Vec<&str> = failures.iter().map(|f| f.text.as_str()).collect();
                Alerts::log_failed("collecting WoW news", &text(&all), &[]);
                // Reddit's 403 is logged, never DMed (the owner knows, 16 Dec): the DM is about the
                // rest, and a run that failed only that way isn't noted as alerted
                let loud: Vec<&str> = failures.iter().filter(|f| !f.refused).map(|f| f.text.as_str()).collect();
                if !loud.is_empty() {
                    self.alerts.report("collecting WoW news", &text(&loud), &[]);
                    self.save(RUN, &to_value(&RunTimes { alerted: Some(t), ..s })).await?;
                }
            }
        }
        let n: i64 = db::query!("SELECT count(*)::int8 AS n FROM news_stories WHERE state = 'ready'").select_one().await?.map_or(Ok(0), |r| r.try_get("n"))?;
        if n == 0 {
            return Ok(());
        }
        let w: WriterTimes = Self::read(WRITER).await?.unwrap_or_default();
        match w.heard.or(w.waiting) {
            None => self.save(WRITER, &to_value(&WriterTimes { waiting: Some(t), ..w })).await?,
            Some(since) if t - since >= STALE && w.alerted.is_none_or(|a| a < since) => {
                self.alerts.failed("writing up WoW news", &Problem::text(format!("stories are waiting, and the writer hasn't asked for them since <t:{since}:R> (GET /news/queue)")), &[]);
                self.save(WRITER, &to_value(&WriterTimes { alerted: Some(t), ..w })).await?;
            }
            Some(_) => {}
        }
        Ok(())
    }

    async fn once(&self, t: i64) -> laravel::Result<RunResult> {
        let before: Option<RunTimes> = Self::read(RUN).await?;
        let first = before.is_none_or(|b| b.ok == 0);
        let mut failures = Vec::new();
        let mut out = RunResult::new();
        let levels = self.levels_for(t, &mut failures).await?;
        let (seen, removed) = self.collect(t, first, &mut failures).await?;
        if seen != 0 {
            out.insert("seen".into(), json!(seen));
        }
        if first {
            out.insert("first".into(), json!(true));
        } else {
            let candidates = self.filter(t, &levels, &removed).await?;
            if candidates != 0 {
                out.insert("candidates".into(), json!(candidates));
            }
            let repeats = self.merge(t).await?;
            if repeats != 0 {
                out.insert("repeats".into(), json!(repeats));
            }
            let (ready, dropped) = self.ripen(t).await?;
            if !ready.is_empty() {
                out.insert("ready".into(), json!(ready));
            }
            if dropped != 0 {
                out.insert("dropped".into(), json!(dropped));
            }
        }
        // what's done with stays two weeks
        let old = t - 14 * DAY_SEC;
        db::query!("DELETE FROM news_stories WHERE last_seen < {old} AND state IN ('old', 'watch', 'skip', 'dropped')").delete().await?;
        if !failures.is_empty() {
            out.insert("failed".into(), json!(failures.iter().map(|f| &f.text).collect::<Vec<_>>()));
        }
        self.watch(t, &failures).await?;
        Ok(out)
    }

    /// The attempt's time first (so a restart, or the next minute, doesn't run it again).
    async fn begin(&self, t: i64) -> laravel::Result<()> {
        let s: RunTimes = Self::read(RUN).await?.unwrap_or_default();
        let since = if s.ok != 0 { s.since } else { Some(s.since.unwrap_or(t)) };
        self.save(RUN, &to_value(&RunTimes { tried: t, since, ..s })).await
    }

    /// A run is going.
    #[must_use]
    pub fn running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// One run now (the admin route). No channel: `{}`; one already running: `{running: true}`.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn run(&self, at: Option<i64>) -> laravel::Result<RunResult> {
        if self.config.news_channel_id.is_none() {
            return Ok(RunResult::new());
        }
        if self.running.swap(true, Ordering::SeqCst) {
            let mut r = RunResult::new();
            r.insert("running".into(), json!(true));
            return Ok(r);
        }
        let t = at.unwrap_or_else(|| self.clock.now_sec());
        let result = async {
            self.begin(t).await?;
            self.once(t).await
        }
        .await;
        self.running.store(false, Ordering::SeqCst);
        result
    }

    /// Minute job: every hour (the times are in the database), a run in the background.
    ///
    /// # Errors
    ///
    /// A database error before the run is under way.
    pub async fn check(self: &Arc<Self>) -> laravel::Result<Value> {
        if self.config.news_channel_id.is_none() || self.running() {
            return Ok(json!({}));
        }
        let t = self.clock.now_sec();
        let s: RunTimes = Self::read(RUN).await?.unwrap_or_default();
        if t - s.tried < EVERY {
            return Ok(json!({}));
        }
        self.running.store(true, Ordering::SeqCst);
        if let Err(e) = self.begin(t).await {
            self.running.store(false, Ordering::SeqCst);
            return Err(e);
        }
        let me = self.clone();
        self.background.run("the WoW news run", async move {
            match me.once(t).await {
                Ok(r) if !r.is_empty() => {
                    let text = json_text(&serde_json::Value::Object(r));
                    tracing::info!("wow news {text}");
                }
                Ok(_) => {}
                Err(e) => tracing::info!("wow news run failed, trying again in an hour: {e}"),
            }
            me.running.store(false, Ordering::SeqCst);
            Ok::<(), Problem>(())
        });
        Ok(json!({ "checking": true }))
    }

    // ---------------------------------------------------------------- the writer's routes

    async fn heard(&self, t: i64) -> laravel::Result<()> {
        self.save(WRITER, &json!({ "heard": t })).await
    }

    async fn posted_since(since: i64) -> laravel::Result<usize> {
        let n: i64 = db::query!("SELECT count(*)::int8 AS n FROM news_stories WHERE state = 'posted' AND posted_at >= {since}").select_one().await?.map_or(Ok(0), |r| r.try_get("n"))?;
        Ok(n as usize)
    }

    fn daily(&self) -> f64 {
        self.config.news_daily_posts
    }

    async fn live_queue(&self) -> Result<Value, NewsError> {
        let t = self.clock.now_sec();
        self.heard(t).await?;
        let left = (self.daily() - Self::posted_since(self.day_start(t)).await? as f64).max(0.0);
        let mut ready = if left != 0.0 { stories_where("state = 'ready'", vec![]).await?.into_iter().filter(|s| t - s.created_at <= limit_of(&s.source)).collect() } else { Vec::new() };
        ready.sort_by(by_rank);
        let stories: Vec<Value> = ready
            .iter()
            .filter_map(|s| decoded::<Prepared>(s.material.as_ref()).map(|p| to_value(&to_queued(&s.id, &s.source, &s.sub, &s.title, &s.link, &s.url, s.created_at, p, t))))
            .take(QUEUE_SIZE)
            .collect();
        let posted = stories_where(&format!("state = 'posted' ORDER BY posted_at DESC, id ASC LIMIT {POSTED_SHOWN}"), vec![]).await?;
        let posted: Vec<String> = posted.iter().map(|s| Writeup::decode(s.writeup.as_ref().unwrap_or(&Value::Null)).map_or_else(|| s.title.clone(), |w| w.headline)).collect();
        Ok(json!({ "audience": self.config.news_audience, "today": self.today_line(t), "posted": posted, "left_today": left, "stories": stories }))
    }

    fn discord_refused(e: &crate::discord::DiscordError) -> NewsError {
        NewsError::Refused { status: 502, reason: format!("Discord refused the post: {e}; send it again later") }
    }

    async fn live_article(&self, input: &ArticleInput) -> Result<Value, NewsError> {
        let t = self.clock.now_sec();
        self.heard(t).await?;
        let Some(s) = stories_where("id = $1", vec![json!(input.id)]).await?.into_iter().next() else {
            return refuse(404, format!("no story {}", input.id));
        };
        if s.state != "ready" {
            let status = if matches!(s.state.as_str(), "candidate" | "watch" | "old") { 404 } else { 409 };
            let why = s.reason.as_deref().map(|r| format!(": {r}")).unwrap_or_default();
            return refuse(status, format!("{} isn't waiting for a write-up ({}{why})", input.id, s.state));
        }
        let w = match &input.answer {
            Answer::Skip(skip) => {
                let cleaned = clean(skip, 200);
                let reason = format!("the writer: {}", if cleaned.is_empty() { "skipped" } else { &cleaned });
                let id = &s.id;
                let n = db::query!("UPDATE news_stories SET state = 'skip', reason = {reason} WHERE id = {id} AND state = 'ready'").update().await?;
                if n == 0 {
                    return refuse(409, format!("{} was just written or skipped", input.id));
                }
                return Ok(json!({ "skipped": true }));
            }
            Answer::Write(w) => w,
        };
        let comments = decoded::<Prepared>(s.material.as_ref()).map_or(0.0, |p| p.comment_count);
        let checked = match check_writeup(w, comments as i64) {
            Ok(c) => c,
            Err(bad) => return refuse(400, bad),
        };
        let Some(channel) = self.config.news_channel_id.clone() else { return refuse(404, "no news channel configured") };
        if Self::posted_since(self.day_start(t)).await? as f64 >= self.daily() {
            return refuse(409, format!("today's {} cards are out; it stays queued until it ages out", crate::json::js_number_text(self.daily())));
        }
        let origin = Origin { blizzard: s.source == "blizzard", sub: s.sub.clone(), link: s.link.clone(), created_at: s.created_at, official: official_of(&s) };
        // claim → post → its id is never cut short (architecture §15: it runs to the end in a task of
        // its own, as Node's Effect.uninterruptible); a refused post gives the claim back
        let (id, writeup) = (s.id.clone(), json_text(&checked.to_json()));
        let (discord, body) = (self.discord.clone(), card(&origin, &checked, None));
        let posted = crate::voice::uninterruptible(async move {
            let claim = db::query!("UPDATE news_stories SET state = 'posted', message_id = 'posting', posted_at = {t}, writeup = {writeup}::jsonb WHERE id = {id} AND state = 'ready'").update().await?;
            if claim == 0 {
                return Ok::<_, laravel::Error>(None);
            }
            match discord.create_message(&channel, body).await {
                Ok(msg) => {
                    let message_id = msg.id;
                    db::query!("UPDATE news_stories SET message_id = {message_id} WHERE id = {id}").update().await?;
                    Ok(Some(Ok(message_id)))
                }
                Err(e) => {
                    db::query!("UPDATE news_stories SET state = 'ready', message_id = NULL, posted_at = NULL, writeup = NULL WHERE id = {id}").update().await?;
                    Ok(Some(Err(e)))
                }
            }
        })
        .await?;
        match posted {
            None => refuse(409, format!("{} was just written or skipped", input.id)),
            Some(Err(e)) => Err(Self::discord_refused(&e)),
            Some(Ok(message_id)) => Ok(json!({ "posted": true, "message_id": message_id })),
        }
    }

    // ---------------------------------------------------------------- the backtest

    async fn cache_get(key: &str) -> laravel::Result<Option<Value>> {
        let row = db::query!("SELECT value::text AS value FROM news_cache WHERE key = {key}").select().await?;
        Ok(row.first().map(|r| r.try_get::<String>("value")).transpose()?.and_then(|t| serde_json::from_str(&t).ok()))
    }

    async fn cache_put(&self, key: &str, value: &Value) -> laravel::Result<()> {
        let (text, at) = (json_text(value), self.clock.now_sec());
        db::query!("INSERT INTO news_cache (key, value, at) VALUES ({key}, {text}::jsonb, {at}) ON CONFLICT (key) DO UPDATE SET value = excluded.value, at = excluded.at").insert().await?;
        Ok(())
    }

    /// A cached value, or the fetched one (stored when it's there).
    async fn cached<T, F, Fut>(&self, key: &str, make: F) -> laravel::Result<Option<T>>
    where
        T: Serialize + for<'de> Deserialize<'de>,
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Option<T>>,
    {
        if let Some(hit) = decoded::<T>(Self::cache_get(key).await?.as_ref()) {
            return Ok(Some(hit));
        }
        let made = make().await;
        if let Some(m) = &made {
            self.cache_put(key, &to_value(m)).await?;
        }
        Ok(made)
    }

    fn feed_or_none<T>(what: &str, got: Result<T, String>) -> Option<T> {
        match Self::attempt(what, got) {
            Fetched::Ok(x) => Some(x),
            Fetched::Failed(_) => None,
        }
    }

    async fn forum_cached(&self, link: &str) -> laravel::Result<Option<Topic>> {
        self.cached(&format!("bt:forum:v3:{link}"), || self.forum_topic(link)).await
    }

    async fn backtest_marks() -> laravel::Result<Vec<Mark>> {
        static KEY: LazyLock<Regex> = LazyLock::new(|| re(r"^bt:(posted|skipped):([0-9]{4}-[0-9][0-9]-[0-9][0-9]):(.+)$"));
        let rows = db::query!("SELECT key, value::text AS value, at FROM news_cache WHERE key LIKE 'bt:posted:%' OR key LIKE 'bt:skipped:%'").select().await?;
        let mut out = Vec::new();
        for r in rows {
            let key: String = r.try_get("key")?;
            let Some(m) = KEY.captures(&key) else { continue };
            let value: Option<Value> = serde_json::from_str(&r.try_get::<String>("value")?).ok();
            // a write-up that isn't one makes the whole mark unreadable (Schema.optional(Writeup))
            let posted = if &m[1] == "posted" { decoded::<BtPosted>(value.as_ref()).filter(|p| p.writeup.as_ref().is_none_or(|w| Writeup::decode(w).is_some())) } else { None };
            let skipped = if &m[1] == "skipped" { decoded::<BtSkipped>(value.as_ref()) } else { None };
            out.push(Mark { day: m[2].to_owned(), id: m[3].to_owned(), at: r.try_get("at")?, posted, skipped });
        }
        Ok(out)
    }

    async fn backtest_day(&self, day: &str) -> Result<BtDay, NewsError> {
        if !self.config.news_backtest_post {
            return refuse(404, "no backtest here (NEWS_BACKTEST_POST is the test bot's)");
        }
        let sheet: Option<Sheet> = decoded(Self::cache_get(SHEET).await?.as_ref());
        match sheet.and_then(|s| s.days.into_iter().find(|x| x.day == day)) {
            Some(d) => Ok(d),
            None => refuse(404, format!("no backtest queue for {day}: POST /admin/news {{\"backtest\": {{\"days\": 7}}}} first")),
        }
    }

    async fn backtest_queue(&self, day: &str) -> Result<Value, NewsError> {
        let d = self.backtest_day(day).await?;
        let marks = Self::backtest_marks().await?;
        let mine: Vec<&Mark> = marks.iter().filter(|m| m.day == day).collect();
        let left = (self.daily() - mine.iter().filter(|m| m.posted.is_some()).count() as f64).max(0.0);
        let mut before: Vec<&Mark> = marks.iter().filter(|m| m.day.as_str() < day && m.posted.as_ref().is_some_and(|p| p.headline.as_deref().is_some_and(|h| !h.is_empty()))).collect();
        before.sort_by(|a, b| {
            a.day.cmp(&b.day).then(a.at.cmp(&b.at)).then_with(|| {
                let n = |m: &Mark| m.posted.as_ref().map_or(f64::NAN, |p| p.message_id.parse::<f64>().unwrap_or(f64::NAN));
                n(a).partial_cmp(&n(b)).unwrap_or(std::cmp::Ordering::Equal)
            })
        });
        let mut posted: Vec<String> = before.iter().filter_map(|m| m.posted.as_ref().and_then(|p| p.headline.clone())).collect();
        let skip = posted.len().saturating_sub(POSTED_SHOWN);
        posted.drain(..skip);
        posted.reverse();
        let stories: Vec<Value> = if left != 0.0 { d.stories.iter().filter(|x| !mine.iter().any(|m| m.id == x.q.id)).take(BACKTEST_QUEUE).map(|x| to_value(&x.q)).collect() } else { Vec::new() };
        Ok(json!({ "audience": self.config.news_audience, "today": self.today_line(d.at), "posted": posted, "left_today": left, "stories": stories }))
    }

    async fn backtest_article(&self, day: &str, input: &ArticleInput) -> Result<Value, NewsError> {
        let d = self.backtest_day(day).await?;
        let Some(story) = d.stories.iter().find(|x| x.q.id == input.id) else {
            return refuse(404, format!("no story {} in {day}'s queue", input.id));
        };
        let marks: Vec<Mark> = Self::backtest_marks().await?.into_iter().filter(|m| m.day == day).collect();
        let again = || refuse::<Value>(409, format!("{} was already written or skipped for {day}", input.id));
        if marks.iter().any(|m| m.id == input.id) {
            return again();
        }
        let w = match &input.answer {
            Answer::Skip(skip) => {
                let t = self.clock.now_sec();
                let cleaned = clean(skip, 200);
                let value = json_text(&json!({ "reason": if cleaned.is_empty() { "skipped".to_owned() } else { cleaned }, "at": t }));
                let key = format!("bt:skipped:{day}:{}", input.id);
                let done = db::query!("INSERT INTO news_cache (key, value, at) VALUES ({key}, {value}::jsonb, {t}) ON CONFLICT DO NOTHING RETURNING key").insert_returning().await?;
                if done.is_none() {
                    return again();
                }
                return Ok(json!({ "skipped": true }));
            }
            Answer::Write(w) => w,
        };
        let checked = match check_writeup(w, story.q.comment_count as i64) {
            Ok(c) => c,
            Err(bad) => return refuse(400, bad),
        };
        let Some(channel) = self.config.news_channel_id.clone() else { return refuse(404, "no news channel configured") };
        if marks.iter().filter(|m| m.posted.is_some()).count() as f64 >= self.daily() {
            return refuse(409, format!("{day}'s {} cards are out", crate::json::js_number_text(self.daily())));
        }
        let key = format!("bt:posted:{day}:{}", input.id);
        let origin = Origin { blizzard: story.q.source == "blizzard", sub: story.sub.clone(), link: story.q.link.clone(), created_at: story.created_at, official: story.official.clone() };
        let at = self.clock.now_sec();
        let claim_value = json_text(&json!({ "message_id": "posting", "headline": checked.headline, "writeup": checked.to_json() }));
        let note = format!("backtest · {} {day}", self.time.weekday(day));
        let (discord, body) = (self.discord.clone(), card(&origin, &checked, Some(&note)));
        let (headline, writeup) = (checked.headline.clone(), checked.to_json());
        // claim → post → its id, never cut short (as above); a refused post gives the claim back
        let posted = crate::voice::uninterruptible(async move {
            let claim = db::query!("INSERT INTO news_cache (key, value, at) VALUES ({key}, {claim_value}::jsonb, {at}) ON CONFLICT DO NOTHING RETURNING key").insert_returning().await?;
            if claim.is_none() {
                return Ok::<_, laravel::Error>(None);
            }
            match discord.create_message(&channel, body).await {
                Ok(msg) => {
                    let value = json_text(&json!({ "message_id": msg.id, "headline": headline, "writeup": writeup }));
                    db::query!("UPDATE news_cache SET value = {value}::jsonb WHERE key = {key}").update().await?;
                    Ok(Some(Ok(msg.id)))
                }
                Err(e) => {
                    db::query!("DELETE FROM news_cache WHERE key = {key}").delete().await?;
                    Ok(Some(Err(e)))
                }
            }
        })
        .await?;
        match posted {
            None => again(),
            Some(Err(e)) => Err(Self::discord_refused(&e)),
            Some(Ok(message_id)) => Ok(json!({ "posted": true, "message_id": message_id })),
        }
    }

    /// GET /news/queue: the stories waiting for a write-up, best first; `day`: a backtest day's.
    ///
    /// # Errors
    ///
    /// Refused (its status and reason), or a database error.
    pub async fn queue(&self, day: Option<&str>) -> Result<Value, NewsError> {
        match day {
            None => self.live_queue().await,
            Some(day) => self.backtest_queue(day).await,
        }
    }

    /// POST /news/article: one story's write-up, posted as its card, or its skip.
    ///
    /// # Errors
    ///
    /// Refused (its status and reason), or a database error.
    pub async fn article_for(&self, input: &ArticleInput) -> Result<Value, NewsError> {
        match &input.day {
            None => self.live_article(input).await,
            Some(day) => self.backtest_article(day, input).await,
        }
    }

    /// Each of the last days' queues as they stood that day, for the writer (posting nothing).
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn backtest(&self, days: Option<f64>) -> laravel::Result<Value> {
        let t = self.clock.now_sec();
        let days = js_round(days.unwrap_or(7.0)).clamp(1.0, 7.0) as i64;
        let today = self.time.at(t);
        let mut levels = Map::new();
        let mut week: Vec<(String, Listed)> = Vec::new();
        for sub in self.subs() {
            let month: Option<Vec<Listed>> = self.cached(&format!("bt:month:{sub}:{}", today.day), || async { Self::feed_or_none(&format!("r/{sub} month"), self.reddit.listing(sub, Listing::Month).await.map_err(|e| e.to_string())) }).await?;
            levels.insert(sub.clone(), json!(month.map_or(DEFAULT_BAR, |m| bar_from(&m.iter().map(|p| p.created).collect::<Vec<_>>(), t))));
            let w: Option<Vec<Listed>> = self.cached(&format!("bt:week:{sub}:{}", today.day), || async { Self::feed_or_none(&format!("r/{sub} week"), self.reddit.listing(sub, Listing::Week).await.map_err(|e| e.to_string())) }).await?;
            week.extend(w.unwrap_or_default().into_iter().map(|p| (sub.clone(), p)));
        }
        let blue: Vec<Post> = self.cached(&format!("bt:blue:{}", today.day), || async { Self::feed_or_none("blue tracker", self.fetch_feed().await) }).await?.unwrap_or_default();
        // Forever's topics only, each read once: its running post's sections too
        let mut topics: Vec<(i64, String, Option<Topic>, bool)> = Vec::new();
        for p in &blue {
            if topics.iter().any(|x| x.0 == p.topic) {
                continue;
            }
            let link = opening_link(&p.link);
            let tp = self.forum_cached(&link).await?;
            let forever = Self::forever_of(tp.as_ref(), &p.title, &p.excerpt);
            topics.push((p.topic, link, tp, forever));
        }
        // JS Map iteration is insertion order (the Map is keyed by number)
        let mut out: Vec<BtDay> = Vec::new();
        let mut done = true;
        for i in (1..=days).rev() {
            let d = calendar(today.y, today.m, today.d, -i);
            let (start, end) = self.day_bounds(&d.iso);
            let at = t.min(end);
            let mut rows: Vec<BtRow> = Vec::new();
            for sub in self.subs() {
                for (j, (_, p)) in week.iter().filter(|(s, p)| s == sub && p.created >= start && p.created <= at).enumerate() {
                    rows.push(BtRow { id: format!("reddit:{}", p.id), blizzard: false, sub: sub.clone(), title: p.title.clone(), link: p.link.clone(), url: p.url.clone(), body: p.body.clone(), created_at: p.created, rank: j as i64 + 1, removed: p.removed });
                }
            }
            for p in &blue {
                let forever = topics.iter().find(|x| x.0 == p.topic).is_some_and(|x| x.3);
                if !p.excerpt.is_empty() && p.published >= start && p.published <= at && forever && !is_downtime_notice(&p.title) {
                    rows.push(BtRow { id: blizzard_id(p.topic, p.post), blizzard: true, sub: "blizzard".into(), title: p.title.clone(), link: p.link.clone(), url: String::new(), body: p.excerpt.clone(), created_at: p.published, rank: 0, removed: false });
                }
            }
            for (topic, link, tp, forever) in &topics {
                let (true, Some(tp)) = (*forever, tp) else { continue };
                for s in self.sections_of(&topic.to_string(), tp, link, at) {
                    if s.created_at >= start && !rows.iter().any(|r| r.id == s.id) {
                        rows.push(BtRow { id: s.id, blizzard: true, sub: "blizzard".into(), title: s.title, link: s.link, url: String::new(), body: s.body, created_at: s.created_at, rank: 0, removed: false });
                    }
                }
            }
            let over: Vec<&BtRow> = rows
                .iter()
                .filter(|r| {
                    let heat = Heat { sub: &r.sub, blizzard: r.blizzard, title: &r.title, created_at: r.created_at, top_rank: (!r.blizzard).then_some(r.rank), hot_rank: None, prev_hot_rank: None };
                    let bar = levels.get(&r.sub).and_then(Value::as_i64).unwrap_or(DEFAULT_BAR);
                    not_hot(&heat, bar, at, r.removed).is_none()
                })
                .collect();
            // crossposts are one story: a thread before Blizzard's own post, which becomes its official link
            let mut order: Vec<String> = Vec::new();
            let mut groups: HashMap<String, Vec<&BtRow>> = HashMap::new();
            for r in &over {
                let k = same_title(&r.title);
                if !groups.contains_key(&k) {
                    order.push(k.clone());
                }
                groups.entry(k).or_default().push(r);
            }
            let mut repeat: Vec<usize> = Vec::new();
            let mut officials: Vec<(usize, String)> = Vec::new();
            for k in &order {
                let Some(c) = crossposts(&groups[k]) else { continue };
                repeat.extend(c.repeats.iter().map(|r| addr(r)));
                if let Some(o) = c.official {
                    officials.push((addr(c.kept), o.link.clone()));
                }
            }
            let mut picked: Vec<&BtRow> = over.iter().copied().filter(|r| !repeat.contains(&addr(r))).collect();
            picked.sort_by(|a, b| by_rank(*a, *b));
            picked.truncate(BACKTEST_QUEUE);
            let mut stories: Vec<BtStory> = Vec::new();
            let mut missing: Vec<String> = Vec::new();
            for r in picked {
                let official = officials.iter().rev().find(|(p, _)| *p == addr(r)).map(|(_, l)| l.clone()).or_else(|| (!r.blizzard && official_link(&r.url)).then(|| r.url.clone()));
                // the thread (Reddit's minute, once), with only the comments posted by that day's end
                let thread: Option<Thread> = if r.blizzard {
                    Some(Thread { post: None, comments: Vec::new(), times: None })
                } else {
                    self.cached(&format!("bt:thread:v2:{}", r.id), || async { Self::feed_or_none(&format!("the thread {}", r.id), self.reddit.thread(&r.sub, external_id(&r.id)).await.map_err(|e| e.to_string())) }).await?
                };
                let Some(thread) = thread else {
                    missing.push(r.id.clone());
                    continue;
                };
                let by_then: Vec<String> = match &thread.times {
                    Some(times) => thread.comments.iter().enumerate().filter(|(j, _)| times.get(*j).copied().unwrap_or(0) <= at).map(|(_, c)| c.clone()).collect(),
                    None => thread.comments.clone(),
                };
                // Blizzard's post as it stood that day
                let b = match &official {
                    Some(o) if !r.blizzard => blue.iter().find(|p| &p.link == o),
                    _ => None,
                };
                let b_then = match b {
                    Some(b) => match self.forum_cached(&b.link).await? {
                        Some(f) => forum_material(&f.posts, post_number(&b.link), at, &d.iso).map(|m| m.text),
                        None => None,
                    },
                    None => None,
                };
                let forum = if r.blizzard { self.forum_cached(&r.link).await? } else { None };
                let official_post = b.map(|b| OfficialPost { url: b.link.clone(), title: b.title.clone(), text: b_then.unwrap_or_else(|| b.excerpt.clone()) });
                let p = self
                    .material_for(&r.id, r.blizzard, &r.link, &r.url, &r.body, at, by_then, official_post, |url| async move { self.cached(&format!("bt:article:{url}"), || self.article(&url)).await }, forum.as_ref())
                    .await?;
                let source = if r.blizzard { "blizzard" } else { "reddit" };
                stories.push(BtStory { q: to_queued(&r.id, source, &r.sub, &r.title, &r.link, &r.url, r.created_at, p, at), sub: r.sub.clone(), created_at: r.created_at, official });
            }
            if !missing.is_empty() {
                done = false;
            }
            out.push(BtDay { day: d.iso.clone(), at, posts: rows.len() as i64, over: over.len() as i64, stories, missing });
        }
        self.cache_put(SHEET, &to_value(&Sheet { at: t, today: today.day.clone(), levels, days: out })).await?;
        Ok(json!({ "sheet": self.sheet().await?.unwrap_or_default(), "done": done }))
    }

    /// The last backtest's sheet: each day's queue and what the writer made of it (`None`: none yet).
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn sheet(&self) -> laravel::Result<Option<String>> {
        static BRACKETS: LazyLock<Regex> = LazyLock::new(|| re(r"[\[\]]"));
        let Some(s) = decoded::<Sheet>(Self::cache_get(SHEET).await?.as_ref()) else { return Ok(None) };
        let marks = Self::backtest_marks().await?;
        let mut sections = Vec::new();
        for d in &s.days {
            let mine: Vec<&Mark> = marks.iter().filter(|m| m.day == d.day).collect();
            let mut with_writeup: Vec<&&Mark> = mine.iter().filter(|m| m.posted.as_ref().is_some_and(|p| p.writeup.is_some())).collect();
            with_writeup.sort_by_key(|m| m.at);
            let cards: Vec<String> = with_writeup
                .iter()
                .filter_map(|m| {
                    let x = d.stories.iter().find(|y| y.q.id == m.id)?;
                    let w = Writeup::decode(m.posted.as_ref()?.writeup.as_ref()?)?;
                    Some(card_text(&Origin { blizzard: x.q.source == "blizzard", sub: x.sub.clone(), link: x.q.link.clone(), created_at: x.created_at, official: x.official.clone() }, &w))
                })
                .collect();
            let skipped: Vec<String> = mine
                .iter()
                .filter_map(|m| {
                    let sk = m.skipped.as_ref()?;
                    let title = d.stories.iter().find(|x| x.q.id == m.id).map_or_else(|| m.id.clone(), |x| x.q.title.clone());
                    Some(format!("- {title} — {}", sk.reason))
                })
                .collect();
            let left: Vec<String> = d
                .stories
                .iter()
                .filter(|x| !mine.iter().any(|m| m.id == x.q.id))
                .enumerate()
                .map(|(j, x)| format!("{}. {} · [{}]({})", j + 1, x.q.subreddit, BRACKETS.replace_all(&x.q.title, ""), x.q.link))
                .collect();
            let mut lines = vec![
                format!("## {} {}", self.time.weekday(&d.day), d.day),
                format!(
                    "{} posts that day; {} over their subreddit's bar; {} in the queue; {} card{}.{}",
                    d.posts,
                    d.over,
                    d.stories.len(),
                    cards.len(),
                    if cards.len() == 1 { "" } else { "s" },
                    if d.missing.is_empty() { String::new() } else { format!(" Threads that didn't load: {}.", d.missing.join(", ")) }
                ),
            ];
            if cards.is_empty() {
                lines.extend([String::new(), "_No card that day._".into()]);
            } else {
                for c in cards {
                    lines.extend([String::new(), c, String::new(), "---".into()]);
                }
            }
            if !skipped.is_empty() {
                lines.extend([String::new(), "**Skipped by the writer**".into()]);
                lines.extend(skipped);
            }
            if !left.is_empty() {
                lines.extend([String::new(), "**Not written**".into()]);
                lines.extend(left);
            }
            sections.push(lines.join("\n"));
        }
        let bars: Vec<String> = self.subs().iter().map(|x| format!("r/{x} (bar: top {})", s.levels.get(x).map_or_else(|| DEFAULT_BAR.to_string(), json_text))).collect();
        let head = format!(
            "# WoW news backtest · the {} days before {}\n-# {} · each day's queue (up to {BACKTEST_QUEUE}) as it stood at the day's end (Vilnius): GET /news/queue?day=…",
            s.days.len(),
            s.today,
            bars.join(", ")
        );
        let mut all = vec![head];
        all.extend(sections);
        Ok(Some(all.join("\n\n")))
    }

    /// The admin route's: a backtest in the background, unless one is going.
    pub fn start_backtest(self: &Arc<Self>, days: Option<f64>) -> Value {
        if self.testing.swap(true, Ordering::SeqCst) {
            return json!({ "backtest": "running" });
        }
        let me = self.clone();
        self.background.run("the WoW news backtest", async move {
            let r = me.backtest(days).await;
            me.testing.store(false, Ordering::SeqCst);
            r.map(|_| ()).map_err(Problem::error)
        });
        json!({ "backtest": "started" })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(post_number("https://x/t/slug/12/3"), 3);
        assert_eq!(post_number("https://x/t/slug/12"), 1);
        assert_eq!(opening_link("https://x/t/slug/12/3"), "https://x/t/slug/12/1");
        assert_eq!(opening_link("https://x/t/slug/12"), "https://x/t/slug/12/1");
        assert_eq!(section_of("blizzard:5#2026-11-12").as_deref(), Some("2026-11-12"));
    }

    #[test]
    fn main_part_takes_the_first_closed_article_or_main() {
        assert_eq!(main_part("<body><main>a</main></body>"), "<main>a</main>");
        assert_eq!(main_part("<body x>b</body>"), "<body x>b</body>");
        assert_eq!(main_part("<ARTICLE>c</article>"), "<ARTICLE>c</article>");
    }
}
