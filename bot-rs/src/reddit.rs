//! Port of `reddit.ts`: the meme pool, refilled with this week's top image posts of the
//! subreddit: from its public Atom feed (`REDDIT_SOURCE=feeds`, the tests), or since Reddit closed
//! the feeds (Nov 2026) from the week's listing of the Devvit API or the embed widget
//! (`newsfeeds.rs`). Fetched every few hours by the minute job; storing is an upsert, so repeats
//! are harmless.
//!
//! The pool itself is memes.ts's (WP3): the refill hands what it found to [`MemePool`], which WP3
//! registers in the container. Until it does, [`Reddit::new`] gets `None` and a refill fails as a
//! database error would.

use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::alerts::{Alerts, Problem};
use crate::clock::Clock;
use crate::config::{AppConfig, RedditSource};
use crate::newsfeeds::{Listed, Listing, RedditNews, xml};
use crate::outbound::{Outbound, Request};
use crate::settings;

const USER_AGENT: &str = "discord-meme-bot/3.0 (daily top post)";
const EVERY: i64 = 6 * 3_600_000;
/// The pool holds a week of memes: only this long without a refill is worth a DM.
const STALE: i64 = 12 * 3_600_000;
/// After a failed refill.
const RETRY: i64 = 10 * 60_000;
const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(20);
/// Doubling: 1, 2, 4 s.
const BACKOFF_MS: f64 = 1000.0;
/// After a 429's reset.
const RATE_LIMIT_MARGIN_MS: f64 = 2000.0;
const RETRY_CAP_MS: f64 = 60_000.0;
const RETRYABLE: [u16; 4] = [429, 500, 502, 503];
/// `{ ok, tried }`: when the last refill worked, and the last attempt (unix ms).
pub const KEY: &str = "reddit_refill";

/// A meme for the pool (memes.ts `Incoming`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Incoming {
    pub id: String,
    pub title: String,
    pub image: String,
    pub link: String,
    pub author: String,
    /// ISO time.
    pub published: String,
    pub rank: i64,
}

/// Where found memes go (memes.ts `ingest`, WP3): how many were stored.
#[async_trait]
pub trait MemePool: Send + Sync {
    async fn ingest(&self, memes: Vec<Incoming>) -> laravel::Result<usize>;
}

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a valid regex")
}

/// reddit.ts's own `unescape` (no `&nbsp;`, unlike newsfeeds.ts's).
fn unescape(s: &str) -> String {
    static DEC: LazyLock<Regex> = LazyLock::new(|| re(r"&#([0-9]+);"));
    static HEX: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)&#x([0-9a-f]+);"));
    let code = |caps: &regex::Captures<'_>, radix: u32| {
        u64::from_str_radix(&caps[1], radix)
            .ok()
            .and_then(crate::newsfeeds::js::from_code_point)
            .map_or_else(|| caps[0].to_owned(), |c| c.to_string())
    };
    let s = DEC.replace_all(s, |c: &regex::Captures<'_>| code(c, 10));
    let s = HEX.replace_all(&s, |c: &regex::Captures<'_>| code(c, 16));
    s.replace("&quot;", "\"").replace("&#39;", "'").replace("&apos;", "'").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}

/// `text(n)` of reddit.ts: an object's `#text` (or the object itself, "[object Object]").
fn text_of(e: &xml::Element, name: &str) -> String {
    match e.first(name) {
        None => String::new(),
        Some(n) if n.is_object() => n.text().unwrap_or_else(|| "[object Object]".into()),
        Some(n) => n.text().unwrap_or_default(),
    }
}

/// The feed's image posts, ranked as Reddit ranks them (videos, galleries and text posts skipped).
#[must_use]
pub fn parse_feed(xml_text: &str) -> Vec<Incoming> {
    static IMAGE: LazyLock<Regex> = LazyLock::new(|| re(r#"href="(https://i\.redd\.it/[^"]+\.(?:png|jpe?g|gif|webp))""#));
    let doc = xml::parse(xml_text, xml::Options { attributes: true, numbers: true });
    let Some(feed) = doc.first("feed") else { return Vec::new() };
    let mut out = Vec::new();
    for (i, e) in feed.all("entry").enumerate() {
        let content = unescape(&text_of(e, "content"));
        let Some(image) = IMAGE.captures(&content).map(|c| c[1].to_owned()) else { continue };
        out.push(Incoming {
            id: if e.first("id").is_some() { xml::js_string_of(e, "id") } else { "undefined".into() },
            title: unescape(&text_of(e, "title")),
            image,
            link: e.all("link").find_map(|l| l.attr("href").filter(|h| !h.is_empty())).unwrap_or_default().to_owned(),
            author: e.first("author").and_then(|a| xml::value_of(a, "name")).unwrap_or_default(),
            published: xml::value_of(e, "published").unwrap_or_default(),
            rank: i as i64 + 1,
        });
    }
    out
}

/// A week's listing (Devvit API or embed widget) as the pool takes it: i.redd.it image posts
/// only, as the feed had them.
#[must_use]
pub fn from_listing(posts: &[Listed]) -> Vec<Incoming> {
    static IMAGE: LazyLock<Regex> = LazyLock::new(|| re(r"^https://i\.redd\.it/[^?#]+\.(?:png|jpe?g|gif|webp)$"));
    posts
        .iter()
        .filter(|p| !p.removed && IMAGE.is_match(&p.url))
        .map(|p| Incoming {
            id: p.id.clone(),
            title: p.title.clone(),
            image: p.url.clone(),
            link: p.link.clone(),
            author: p.author.as_deref().filter(|a| !a.is_empty()).map(|a| format!("/u/{a}")).unwrap_or_default(),
            published: crate::clock::iso(p.created * 1000),
            rank: p.rank,
        })
        .collect()
}

/// Why a refill failed, as the old error's text has it.
#[derive(Clone, Debug, PartialEq)]
enum RefillError {
    /// `RedditError`: "Error: reddit {status}".
    Reddit { status: u16, reset: f64 },
    /// Reddit itself said 403 (it refuses every logged-out request since 15 Dec): the same text,
    /// logged but never DMed (16 Dec; the Devvit API's 403 is a `Reddit` and still DMs).
    Refused,
    /// Anything else, as `String(e)`.
    Other(String),
}

/// A failure of the Devvit API, the mailbox or the embed widget as the refill reports it. One
/// without a status (the mailbox's timeout, a network error) or from the mailbox says what it was,
/// not a made-up "reddit 503" (19 Dec); Reddit's own 403 stays `Refused` (logged, never DMed).
fn from_source(e: &crate::newsfeeds::FeedFailure) -> RefillError {
    let text = e.to_string();
    match e.status() {
        _ if e.refused_by_reddit() => RefillError::Refused,
        Some(status) if !text.starts_with("mailbox") => RefillError::Reddit { status, reset: 0.0 },
        _ => RefillError::Other(text),
    }
}

impl RefillError {
    fn text(&self) -> String {
        match self {
            Self::Reddit { status, .. } => format!("Error: reddit {status}"),
            Self::Refused => "Error: reddit 403".into(),
            Self::Other(s) => s.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct State {
    last_ok: i64,
    last_try: i64,
    restored: bool,
}

/// The pool's refill (one per process).
pub struct Reddit {
    inner: Arc<Inner>,
}

struct Inner {
    config: AppConfig,
    clock: Clock,
    outbound: Arc<dyn Outbound>,
    news: Arc<RedditNews>,
    alerts: Arc<Alerts>,
    pool: Option<Arc<dyn MemePool>>,
    state: Mutex<State>,
    running: Mutex<bool>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// What the minute job did.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Refill {
    pub refilling: bool,
}

impl Refill {
    /// `{ refilling: true }` or `{}`.
    #[must_use]
    pub fn to_json(self) -> serde_json::Value {
        if self.refilling { json!({ "refilling": true }) } else { json!({}) }
    }
}

impl Reddit {
    #[must_use]
    pub fn new(config: AppConfig, clock: Clock, outbound: Arc<dyn Outbound>, news: Arc<RedditNews>, alerts: Arc<Alerts>, pool: Option<Arc<dyn MemePool>>) -> Self {
        Self {
            inner: Arc::new(Inner { config, clock, outbound, news, alerts, pool, state: Mutex::new(State::default()), running: Mutex::new(false) }),
        }
    }

    /// A refill is in flight (the daily post waits for it, so the pick sees fresh ranks).
    #[must_use]
    pub fn refilling(&self) -> bool {
        *lock(&self.inner.running)
    }

    /// Minute job: refill the pool every 6 hours, and once more at the daily post hour so
    /// yesterday's top posts are in before the daily meme is picked. Runs in the background so a
    /// slow Reddit never holds up the other jobs; a failure is retried after 10 min.
    ///
    /// # Errors
    ///
    /// Reading the stored times failed.
    pub async fn maybe_refill(&self) -> laravel::Result<Refill> {
        let inner = &self.inner;
        inner.restore().await?;
        let now = inner.clock.now_ms();
        let post_hour = now - now.rem_euclid(86_400_000) + (inner.config.post_hour_utc * 3_600_000.0) as i64;
        let s = *lock(&inner.state);
        let due = now - s.last_ok >= EVERY || (now >= post_hour && s.last_ok < post_hour);
        {
            let mut running = lock(&inner.running);
            if !due || *running || (s.last_try > s.last_ok && now - s.last_try < RETRY) {
                return Ok(Refill::default());
            }
            *running = true;
        }
        lock(&inner.state).last_try = now;
        let inner = inner.clone();
        laravel::task::spawn(async move {
            inner.in_background().await;
            *lock(&inner.running) = false;
        });
        Ok(Refill { refilling: true })
    }
}

impl Inner {
    async fn restore(&self) -> laravel::Result<()> {
        if lock(&self.state).restored {
            return Ok(());
        }
        let value = settings::get(KEY).await?;
        let number = |v: &serde_json::Value, k: &str| -> Result<Option<i64>, ()> {
            match v.get(k) {
                None => Ok(None),
                Some(x) => x.as_f64().map(|f| Some(f as i64)).ok_or(()),
            }
        };
        let (ok, tried) = match value.as_ref().filter(|v| v.is_object()) {
            Some(v) => match (number(v, "ok"), number(v, "tried")) {
                (Ok(ok), Ok(tried)) => (ok.unwrap_or(0), tried.unwrap_or(0)),
                _ => (0, 0),
            },
            None => (0, 0),
        };
        let mut s = lock(&self.state);
        s.last_ok = s.last_ok.max(ok);
        s.last_try = s.last_try.max(tried);
        s.restored = true;
        Ok(())
    }

    async fn remember(&self) -> laravel::Result<()> {
        let s = *lock(&self.state);
        settings::put(&self.clock, KEY, &json!({ "ok": s.last_ok, "tried": s.last_try })).await
    }

    /// Reddit's rule: 429 and 5xx (500, 502, 503) tried again, up to 4 attempts, 1, 2, 4 s apart,
    /// or for a 429 the reset plus 2 s; never more than a minute. A network error or a timeout
    /// is final.
    async fn fetch_feed(&self) -> Result<String, RefillError> {
        let url = format!("https://www.reddit.com/r/{}/top/.rss?t=week&limit=100", self.config.subreddit);
        let mut attempt = 0;
        loop {
            let request = Request::new("GET", url.clone()).header("User-Agent", USER_AGENT);
            let error = match self.clock.timeout(ATTEMPT_TIMEOUT, self.outbound.send(request)).await {
                Err(t) => return Err(RefillError::Other(t.to_string())),
                Ok(Err(e)) => return Err(RefillError::Other(e.to_string())),
                Ok(Ok(res)) if (200..300).contains(&res.status) => return Ok(res.text()),
                Ok(Ok(res)) if res.status == 403 => return Err(RefillError::Refused),
                Ok(Ok(res)) => {
                    let reset = res.header("x-ratelimit-reset").map_or(0.0, crate::config::js_number);
                    RefillError::Reddit { status: res.status, reset }
                }
            };
            attempt += 1;
            let RefillError::Reddit { status, reset } = &error else { return Err(error) };
            if attempt > 3 || !RETRYABLE.contains(status) {
                return Err(error);
            }
            let delay = if *status == 429 { reset * 1000.0 + RATE_LIMIT_MARGIN_MS } else { BACKOFF_MS * 2f64.powi(attempt - 1) };
            let delay = if delay.is_nan() { 0.0 } else { delay.clamp(0.0, RETRY_CAP_MS) };
            self.clock.sleep(Duration::from_millis(delay as u64)).await;
        }
    }

    /// 📮 since Reddit closed its feeds: the week from the Devvit API or the embed widget.
    async fn week_from_source(&self) -> Result<Vec<Incoming>, RefillError> {
        let posts = self
            .news
            .listing(&self.config.subreddit, Listing::Week)
            .await
            .map_err(|e| from_source(&e))?;
        Ok(from_listing(&posts))
    }

    async fn refill(&self) -> Result<(usize, usize), RefillError> {
        let found = if self.config.reddit_source == RedditSource::Feeds { parse_feed(&self.fetch_feed().await?) } else { self.week_from_source().await? };
        let fetched = found.len();
        let pool = self.pool.as_ref().ok_or_else(|| RefillError::Other("Error: the meme pool (memes.ts, WP3) isn't registered".into()))?;
        let stored = pool.ingest(found).await.map_err(|e| RefillError::Other(format!("{e}")))?;
        Ok((fetched, stored))
    }

    async fn in_background(&self) {
        let _ = self.remember().await; // best effort: the refill goes ahead regardless
        match self.refill().await {
            Ok((fetched, stored)) => {
                let ok = self.clock.now_ms();
                lock(&self.state).last_ok = ok;
                tracing::info!(fetched, stored, "memes refilled");
                if let Err(e) = self.remember().await {
                    tracing::info!("refill: couldn't note the time {e}");
                }
            }
            Err(e) => self.failed(&e),
        }
    }

    fn failed(&self, e: &RefillError) {
        let last_ok = lock(&self.state).last_ok;
        let text = e.text();
        // Reddit rate-limits the server's address now and then; the retry in 10 min usually works
        if self.clock.now_ms() - last_ok < STALE {
            tracing::info!("refill failed, retrying in 10 min: {text}");
            return;
        }
        let since = if last_ok != 0 { format!("<t:{}:R>", last_ok.div_euclid(1000)) } else { "ever".into() };
        let problem = Problem::text(format!("{text}\nno fresh memes since {since}: the daily meme may run dry"));
        if matches!(e, RefillError::Refused) {
            // the owner knows Reddit refuses us; the log keeps saying so, the DMs don't
            Alerts::log_failed("fetching memes from Reddit", &problem, &[]);
        } else {
            self.alerts.failed("fetching memes from Reddit", &problem, &[]);
        }
    }
}

#[cfg(test)]
mod source_failures {
    use super::*;
    use crate::newsfeeds::FeedFailure;

    #[test]
    fn a_failure_says_what_it_was() {
        let timeout = FeedFailure::Network("mailbox: no answer to 1a28ba51044-458 in 240 s".into());
        assert_eq!(from_source(&timeout).text(), "mailbox: no answer to 1a28ba51044-458 in 240 s");
        assert!(!matches!(from_source(&timeout), RefillError::Refused)); // it DMs
        assert_eq!(from_source(&FeedFailure::Timeout).text(), "Operation timed out");
        let gone = FeedFailure::Status { url: "mailbox request message is gone (deleted message, webhook or channel?)".into(), status: 404 };
        assert_eq!(from_source(&gone).text(), "mailbox request message is gone (deleted message, webhook or channel?) -> 404");
        let devvit = FeedFailure::Status { url: "https://devvit.test/external/read".into(), status: 503 };
        assert_eq!(from_source(&devvit).text(), "Error: reddit 503");
        let refused = FeedFailure::Refused { url: "https://www.reddit.com/r/x/top/.embed".into() };
        assert!(matches!(from_source(&refused), RefillError::Refused)); // logged, never DMed
    }
}
