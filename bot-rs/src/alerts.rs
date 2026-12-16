//! Port of `alerts.ts`: when something breaks, the bot DMs its owner (ALERT_USER_ID, production
//! only). The same problem again within 3 hours is counted, not re-sent, and there's a cap of 5 DMs
//! in any 10 minutes. DMs go out one at a time, in order, from one sender task; a failed DM is
//! logged, never thrown at the caller.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tokio::sync::{Notify, mpsc};

use crate::clock::Clock;
use crate::config::AppConfig;
use crate::discord::{DiscordApi, DiscordError};
use crate::metrics::{ALERTS_HELD, ALERTS_SENT, Metrics};

/// The same problem again within this: counted, mentioned next time.
const QUIET_FOR_MS: i64 = 3 * 3_600_000;
/// At most this many DMs…
const BURST: usize = 5;
/// …in any 10 minutes.
const BURST_WINDOW_MS: i64 = 10 * 60_000;
/// Seconds without the gateway before it's worth a DM.
const GATEWAY_GRACE: i64 = 5 * 60;

/// What went wrong, as the DM quotes it (`detailOf`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem(String);

impl Problem {
    /// A JavaScript `Error` with this message: quoted as "Error: {message}" (its stack's frames
    /// aren't part of the behaviour; the recorder strips them).
    #[must_use]
    pub fn error(message: impl std::fmt::Display) -> Self {
        Self(format!("Error: {message}"))
    }

    /// Anything else (`String(value)`): quoted as it is.
    #[must_use]
    pub fn text(text: impl Into<String>) -> Self {
        Self(text.into())
    }

    #[must_use]
    pub fn detail(&self) -> &str {
        &self.0
    }
}

/// A typed error's tag is replaced with "Error" (today's wording).
impl From<&DiscordError> for Problem {
    fn from(e: &DiscordError) -> Self {
        Self::error(e)
    }
}

impl From<&laravel::Error> for Problem {
    fn from(e: &laravel::Error) -> Self {
        Self::error(e)
    }
}

impl From<DiscordError> for Problem {
    fn from(e: DiscordError) -> Self {
        Self::from(&e)
    }
}

impl From<laravel::Error> for Problem {
    fn from(e: laravel::Error) -> Self {
        Self::from(&e)
    }
}

/// The DM itself: what broke, where, the error, and how to read the logs.
#[must_use]
pub fn alert_message(what: &str, detail: &str, context: &[String], again: &str, app: &str, now_ms: i64) -> String {
    let place = if context.is_empty() { String::new() } else { format!(" · {}", context.join(" · ")) };
    let logs = app.strip_suffix("-blue").or_else(|| app.strip_suffix("-green")).unwrap_or(app);
    let lines: String = detail.split('\n').take(6).collect::<Vec<_>>().join("\n");
    // `.slice(0, 1200)` counts UTF-16 code units
    let lines = js_slice(&lines, 1200);
    [
        format!("🚨 **{what}** failed{place}{again}"),
        "```".to_owned(),
        lines,
        "```".to_owned(),
        format!("-# {app} · <t:{}:f> · logs: `ssh vps app-logs {logs} 1h`", now_ms.div_euclid(1000)),
    ]
    .join("\n")
}

/// `s.slice(0, n)` in UTF-16 code units (a split surrogate pair is dropped, not kept half).
fn js_slice(s: &str, n: usize) -> String {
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

struct Job {
    what: String,
    detail: String,
    context: Vec<String>,
    at: i64,
}

#[derive(Default)]
struct State {
    seen: HashMap<String, (i64, u32)>,
    recent: Vec<i64>,
    held_back: u32,
    dm_channels: HashMap<String, String>,
    gateway_down: Option<i64>,
    gateway_reported: bool,
}

/// Queue bookkeeping for [`Alerts::settle`].
#[derive(Default)]
struct Progress {
    queued: u64,
    done: u64,
}

/// The alerts service (one per app).
pub struct Alerts {
    inner: Arc<Inner>,
    queue: Mutex<Option<mpsc::UnboundedSender<Job>>>,
}

struct Inner {
    app_name: String,
    discord: Arc<dyn DiscordApi>,
    clock: Clock,
    metrics: Arc<Metrics>,
    owner: Mutex<Option<String>>,
    state: Mutex<State>,
    progress: Mutex<Progress>,
    settled: Notify,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Alerts {
    #[must_use]
    pub fn new(config: &AppConfig, discord: Arc<dyn DiscordApi>, clock: Clock, metrics: Arc<Metrics>) -> Self {
        Self {
            inner: Arc::new(Inner {
                app_name: config.app_name.clone(),
                discord,
                clock,
                metrics,
                owner: Mutex::new(config.alert_user_id.clone()),
                state: Mutex::new(State::default()),
                progress: Mutex::new(Progress::default()),
                settled: Notify::new(),
            }),
            queue: Mutex::new(None),
        }
    }

    /// Who gets the DMs (from ALERT_USER_ID at startup; tests set one); none on the test bot.
    pub fn set_owner(&self, user_id: Option<String>) {
        *lock(&self.inner.owner) = user_id;
    }

    /// Log a failure the way we always have (`<what> failed …`), and DM the owner about it.
    pub fn failed(&self, what: &str, problem: &Problem, context: &[String]) {
        Self::log_failed(what, problem, context);
        self.report(what, problem, context);
    }

    /// Only the log line of [`Self::failed`], for a failure the owner already knows about.
    pub fn log_failed(what: &str, problem: &Problem, context: &[String]) {
        let place = if context.is_empty() { String::new() } else { format!(" {}", context.join(" ")) };
        tracing::warn!(error = problem.detail(), "{what} failed{place}");
    }

    /// DM the owner about a problem (logged by the caller). Never fails; DMs go out one at a time.
    pub fn report(&self, what: &str, problem: &Problem, context: &[String]) {
        if lock(&self.inner.owner).is_none() {
            return;
        }
        let job = Job { what: what.to_owned(), detail: problem.detail().to_owned(), context: context.to_vec(), at: self.inner.clock.now_ms() };
        lock(&self.inner.progress).queued += 1;
        let mut queue = lock(&self.queue);
        let sender = queue.get_or_insert_with(|| {
            let (tx, rx) = mpsc::unbounded_channel();
            laravel::task::spawn(sender_loop(self.inner.clone(), rx));
            tx
        });
        let _ = sender.send(job);
    }

    /// The admin route's test: proves DMs reach someone (the owner by default).
    ///
    /// # Errors
    ///
    /// The DM failed.
    pub async fn test(&self, to: Option<&str>) -> Result<TestOutcome, DiscordError> {
        let Some(to) = to else {
            return Ok(TestOutcome::Skipped("no ALERT_USER_ID and no user given".into()));
        };
        self.inner
            .dm(to, "🧪 Test alert from Klodas Vandamas: if something breaks, I'll DM you here, like this. Nothing's wrong right now.")
            .await?;
        Ok(TestOutcome::Sent(to.to_owned()))
    }

    /// A minute job: say so if the gateway has been down 5 minutes (once per outage). `ready` is
    /// whether the gateway is connected now (`presence.isReady`). Returns the minutes down when it
    /// reported.
    pub fn watch_gateway(&self, ready: bool) -> Option<i64> {
        let t = self.inner.clock.now_sec();
        let down = {
            let mut s = lock(&self.inner.state);
            if ready {
                s.gateway_down = None;
                s.gateway_reported = false;
                return None;
            }
            let since = *s.gateway_down.get_or_insert(t);
            if s.gateway_reported || t - since < GATEWAY_GRACE {
                return None;
            }
            s.gateway_reported = true;
            since
        };
        let mins = ((t - down) as f64 / 60.0).round() as i64;
        tracing::warn!("gateway down {mins} min");
        self.report(
            "staying connected to Discord",
            &Problem::text(format!(
                "no gateway connection for {mins} min: Lobby pulls, room wrap-ups and voice stats fall back to slower checks until it's back"
            )),
            &[],
        );
        Some(mins)
    }

    /// Wait for the DMs queued so far.
    pub async fn settle(&self) {
        let target = lock(&self.inner.progress).queued;
        loop {
            let notified = self.inner.settled.notified();
            if lock(&self.inner.progress).done >= target {
                return;
            }
            notified.await;
        }
    }
}

/// What the admin test did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TestOutcome {
    Sent(String),
    Skipped(String),
}

async fn sender_loop(inner: Arc<Inner>, mut rx: mpsc::UnboundedReceiver<Job>) {
    while let Some(job) = rx.recv().await {
        if let Err(e) = inner.send(job).await {
            tracing::warn!("alert DM failed {}", e.to_js_string());
        }
        lock(&inner.progress).done += 1;
        inner.settled.notify_waiters();
    }
}

impl Inner {
    async fn dm(&self, to: &str, content: &str) -> Result<(), DiscordError> {
        let known = lock(&self.state).dm_channels.get(to).cloned();
        let channel = match known {
            Some(c) => c,
            None => {
                let opened = self.discord.create_dm(to).await?.id;
                lock(&self.state).dm_channels.insert(to.to_owned(), opened.clone());
                opened
            }
        };
        self.discord
            .create_message(&channel, serde_json::json!({ "content": content, "allowed_mentions": { "parse": [] } }))
            .await?;
        Ok(())
    }

    async fn send(&self, job: Job) -> Result<(), DiscordError> {
        let Some(to) = lock(&self.owner).clone() else { return Ok(()) };
        // the same failure on another day or channel is still the same problem
        let first = job.detail.split('\n').next().unwrap_or("");
        let key = format!("{}|{}", job.what, js_slice(&digits_to_hash(first), 160));
        let now = job.at;
        let content = {
            let mut s = lock(&self.state);
            let prev = s.seen.get(&key).copied();
            if let Some((at, held)) = prev
                && now - at < QUIET_FOR_MS
            {
                s.seen.insert(key, (at, held + 1));
                drop(s);
                self.metrics.count(ALERTS_HELD, &[("why", "repeat")]);
                return Ok(());
            }
            let recent: Vec<i64> = s.recent.iter().copied().filter(|t| now - t < BURST_WINDOW_MS).collect();
            if recent.len() >= BURST {
                s.recent = recent;
                s.held_back += 1;
                drop(s);
                self.metrics.count(ALERTS_HELD, &[("why", "burst")]);
                return Ok(());
            }
            let again = match prev {
                Some((_, held)) if held > 0 => {
                    format!(" ({held} more time{} since the last DM about it)", if held == 1 { "" } else { "s" })
                }
                _ => String::new(),
            };
            let flood = if s.held_back > 0 {
                format!(
                    "\n-# {} other problem{} held back so this doesn't turn into a flood; the logs have them.",
                    s.held_back,
                    if s.held_back == 1 { " was" } else { "s were" }
                )
            } else {
                String::new()
            };
            let mut recent = recent;
            recent.push(now);
            s.recent = recent;
            s.seen.insert(key, (now, 0));
            s.held_back = 0;
            alert_message(&job.what, &job.detail, &job.context, &again, &self.app_name, now) + &flood
        };
        self.dm(&to, &content).await?;
        self.metrics.count(ALERTS_SENT, &[]);
        Ok(())
    }
}

/// `.replace(/\d+/g, "#")`
fn digits_to_hash(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_digits = false;
    for c in s.chars() {
        if c.is_ascii_digit() {
            if !in_digits {
                out.push('#');
            }
            in_digits = true;
        } else {
            in_digits = false;
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_message_reads_as_today() {
        let m = alert_message("posting the card", "Error: boom", &["gn".into()], "", "meme-bot-blue", 1_793_927_100_000);
        assert_eq!(
            m,
            "🚨 **posting the card** failed · gn\n```\nError: boom\n```\n-# meme-bot-blue · <t:1793927100:f> · logs: `ssh vps app-logs meme-bot 1h`"
        );
        assert_eq!(digits_to_hash("GET /channels/123/x 404"), "GET /channels/#/x #");
    }
}
