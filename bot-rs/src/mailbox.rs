//! 📬 The Reddit mailbox (16 Dec, new: no Node counterpart). Reddit never granted our Devvit app
//! external endpoints, so the bot can't call it; the app polls Discord instead (`discord.com` is on
//! Devvit's global fetch allowlist). One webhook in a private channel of the test server holds, per
//! bot, a request message and an answer message (`REDDIT_MAILBOX_MESSAGES=<request>,<answer>`):
//!
//! - the bot edits its request message to `{id, answer, listings, threads}`: the Devvit API's
//!   question, with a fresh id and the answer message's id, at most [`CONTENT_MAX`] characters (a
//!   bigger question goes as several requests, one after the other);
//! - the app (`trio-relay`, a cron job every 15 s that polls for 13 s) reads Reddit and edits the
//!   answer message: `{id, done, have, of}` as its content, the Devvit API's answer as `answer.json`;
//! - the bot polls the answer message until it carries the id and `done`, then downloads the file.
//!
//! The webhook URL (`REDDIT_MAILBOX_URL`) is a secret: it never goes into an error, a log line or
//! a failure's text (`redact`).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use crate::clock::Clock;
use crate::config::AppConfig;
use crate::newsfeeds::FeedFailure;
use crate::outbound::{Outbound, Request, Response};

/// Discord's content limit is 2000; a little room for the id.
pub const CONTENT_MAX: usize = 1900;
const UA: &str = "DiscordBot (https://github.com/ViliusVZ/meme-bot, 3) meme-bot mailbox";
const TIMEOUT: Duration = Duration::from_secs(20);

/// One bot's two messages of the mailbox webhook.
pub struct Mailbox {
    outbound: Arc<dyn Outbound>,
    clock: Clock,
    /// `https://discord.com/api/v10/webhooks/<id>/<token>`: secret.
    hook: String,
    request: String,
    answer: String,
    poll_ms: i64,
    wait_ms: i64,
    asked: AtomicU64,
    /// One question at a time: the meme refill and the news share the two messages.
    one: tokio::sync::Mutex<()>,
}

/// What the mailbox can't do without (`REDDIT_MAILBOX_URL`, `REDDIT_MAILBOX_MESSAGES`).
fn parts(config: &AppConfig) -> Option<(String, String, String)> {
    let url = config.reddit_mailbox_url.as_ref()?.expose().trim().trim_end_matches('/').to_owned();
    let tail = url.split("/webhooks/").nth(1)?.to_owned();
    let mut ids = config.reddit_mailbox_messages.as_deref()?.split(',').map(str::trim).filter(|s| !s.is_empty());
    let (request, answer) = (ids.next()?.to_owned(), ids.next()?.to_owned());
    Some((format!("https://discord.com/api/v10/webhooks/{tail}"), request, answer))
}

impl Mailbox {
    /// `None` without the webhook URL or the two message ids.
    #[must_use]
    pub fn new(config: &AppConfig, outbound: Arc<dyn Outbound>, clock: Clock) -> Option<Self> {
        let (hook, request, answer) = parts(config)?;
        Some(Self {
            outbound,
            clock,
            hook,
            request,
            answer,
            poll_ms: config.reddit_mailbox_poll_ms,
            wait_ms: config.reddit_mailbox_wait_ms,
            asked: AtomicU64::new(0),
            one: tokio::sync::Mutex::new(()),
        })
    }

    /// The webhook's URL never leaves this module.
    fn redact(&self, text: &str) -> String {
        let token_part = self.hook.split("/webhooks/").nth(1).unwrap_or_default();
        if token_part.is_empty() { text.to_owned() } else { text.replace(token_part, "<mailbox>") }
    }

    async fn send(&self, request: Request, what: &str) -> Result<Response, FeedFailure> {
        for _ in 0..4 {
            let res = match self.clock.timeout(TIMEOUT, self.outbound.send(request.clone())).await {
                Err(_) => return Err(FeedFailure::Timeout),
                Ok(Err(e)) => return Err(FeedFailure::Network(self.redact(&format!("mailbox {what}: {}", e.0)))),
                Ok(Ok(res)) => res,
            };
            if res.status != 429 {
                return Ok(res);
            }
            // Discord's rate limit on the webhook: wait it out (a few seconds at most)
            let after = res.json().ok().and_then(|v| v["retry_after"].as_f64()).unwrap_or(1.0).clamp(0.0, 10.0);
            self.clock.sleep(Duration::from_millis((after * 1000.0) as u64)).await;
        }
        Err(FeedFailure::Status { url: format!("mailbox {what}"), status: 429 })
    }

    /// The Devvit API's question (`{listings, threads}`) through the mailbox: its answer,
    /// `{listings, threads, failed}`, the parts of a split question put together.
    ///
    /// # Errors
    ///
    /// Discord refused, the answer didn't come within the wait, or it wasn't JSON.
    pub async fn ask(&self, body: &Value) -> Result<Value, FeedFailure> {
        let _one = self.one.lock().await;
        let mut out = json!({ "listings": [], "threads": [], "failed": [] });
        for chunk in split(body) {
            let got = self.one_request(&chunk).await?;
            for key in ["listings", "threads", "failed"] {
                if let (Some(all), Some(more)) = (out[key].as_array_mut(), got[key].as_array()) {
                    all.extend(more.iter().cloned());
                }
            }
        }
        Ok(out)
    }

    async fn one_request(&self, chunk: &Value) -> Result<Value, FeedFailure> {
        let started = self.clock.now_ms();
        let n = self.asked.fetch_add(1, Ordering::Relaxed);
        let id = format!("{started:x}-{n}");
        let mut ask = json!({ "id": id, "answer": self.answer });
        for key in ["listings", "threads"] {
            if let Some(v) = chunk.get(key) {
                ask[key] = v.clone();
            }
        }
        let content = ask.to_string();
        let items = chunk["listings"].as_array().map_or(0, Vec::len) + chunk["threads"].as_array().map_or(0, Vec::len);
        let patch = Request::new("PATCH", format!("{}/messages/{}", self.hook, self.request))
            .header("User-Agent", UA)
            .json(&json!({ "content": content, "allowed_mentions": { "parse": [] } }));
        let res = self.send(patch, "request").await?;
        if res.status != 200 {
            return Err(FeedFailure::Status { url: gone("mailbox request message", res.status), status: res.status });
        }
        let mut waited = 0;
        loop {
            if waited >= self.wait_ms.max(1) || self.clock.now_ms() - started >= self.wait_ms.max(1) {
                return Err(FeedFailure::Network(format!("mailbox: no answer to {id} in {} s", self.wait_ms / 1000)));
            }
            self.clock.sleep(Duration::from_millis(self.poll_ms.max(0) as u64)).await;
            waited += self.poll_ms.max(1);
            let get = Request::new("GET", format!("{}/messages/{}", self.hook, self.answer)).header("User-Agent", UA);
            let res = self.send(get, "answer").await?;
            if res.status != 200 {
                return Err(FeedFailure::Status { url: gone("mailbox answer message", res.status), status: res.status });
            }
            let msg = res.json().map_err(|e| FeedFailure::Shape(format!("mailbox answer: {e}")))?;
            let head: Value = msg["content"].as_str().and_then(|c| serde_json::from_str(c).ok()).unwrap_or(Value::Null);
            if head["id"].as_str() != Some(id.as_str()) || head["done"] != json!(true) {
                continue; // an older answer, or this one still in parts
            }
            let Some(file) = msg["attachments"].as_array().and_then(|a| a.iter().find(|f| f["filename"] == json!("answer.json"))).and_then(|f| f["url"].as_str()) else {
                return Err(FeedFailure::Shape(format!("mailbox: the answer to {id} has no answer.json")));
            };
            let res = self.send(Request::new("GET", file).header("User-Agent", UA), "answer.json").await?;
            if res.status != 200 {
                return Err(FeedFailure::Status { url: "mailbox answer.json".into(), status: res.status });
            }
            let answer = res.json().map_err(|e| FeedFailure::Shape(format!("mailbox answer.json: {e}")))?;
            tracing::info!("reddit mailbox: {id} answered in {} ms ({items} items, {} bytes)", self.clock.now_ms() - started, res.body.len());
            return Ok(answer);
        }
    }
}

/// What failed, and for a 404 what's missing: Discord's 404 here means the message, the webhook or
/// its channel was deleted (REDDIT_MAILBOX_MESSAGES or REDDIT_MAILBOX_URL must be made again).
fn gone(what: &str, status: u16) -> String {
    if status == 404 { format!("{what} is gone (deleted message, webhook or channel?)") } else { what.to_owned() }
}

/// The question as requests that each fit a message: items in order, as many per request as fit.
#[must_use]
pub fn split(body: &Value) -> Vec<Value> {
    let mut items: Vec<(&str, Value)> = Vec::new();
    for key in ["listings", "threads"] {
        for it in body[key].as_array().into_iter().flatten() {
            items.push((key, it.clone()));
        }
    }
    // the room the envelope takes: {"id":"<16+ chars>","answer":"<20 digits>","listings":[],"threads":[]}
    let envelope = 100;
    let mut out: Vec<Value> = Vec::new();
    let mut current = json!({});
    let mut size = envelope;
    for (key, it) in items {
        let len = it.to_string().len() + 1;
        if size + len > CONTENT_MAX && current.as_object().is_some_and(|o| !o.is_empty()) {
            out.push(std::mem::replace(&mut current, json!({})));
            size = envelope;
        }
        match current[key].as_array_mut() {
            Some(a) => a.push(it),
            None => current[key] = json!([it]),
        }
        size += len;
    }
    if current.as_object().is_some_and(|o| !o.is_empty()) || out.is_empty() {
        out.push(current);
    }
    out
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use async_trait::async_trait;

    use super::*;
    use crate::config::{RedditSource, Secret};
    use crate::newsfeeds::{Listing, RedditNews};
    use crate::outbound::NetworkError;

    const HOOK: &str = "https://discord.com/api/webhooks/111/s3cr3t-t0ken";
    const FILE: &str = "https://cdn.discordapp.com/attachments/1/2/answer.json";

    /// How the fake app answers: given the request's content and how many times the bot has
    /// looked at the answer message since, the answer message (None: unchanged) and the file.
    type Script = Box<dyn Fn(&Value, usize) -> Option<(Value, Value)> + Send + Sync>;

    #[derive(Default)]
    struct State {
        request: Option<Value>,
        looks: usize,
        answer_msg: Value,
        file: Value,
        calls: Vec<String>,
        patches: Vec<Value>,
        limited: usize,
    }

    struct FakeDiscord {
        state: Mutex<State>,
        script: Script,
    }

    fn reply(status: u16, body: &Value) -> Response {
        Response { status, headers: vec![], body: body.to_string().into_bytes() }
    }

    #[async_trait]
    impl Outbound for FakeDiscord {
        async fn send(&self, request: Request) -> Result<Response, NetworkError> {
            let mut s = self.state.lock().unwrap();
            s.calls.push(format!("{} {}", request.method, request.url));
            let body: Value = match &request.body {
                Some(crate::outbound::Body::Text { text, .. }) => serde_json::from_str(text).unwrap_or(Value::Null),
                _ => Value::Null,
            };
            if request.method == "PATCH" && request.url == "https://discord.com/api/v10/webhooks/111/s3cr3t-t0ken/messages/1000" {
                let content: Value = serde_json::from_str(body["content"].as_str().unwrap()).unwrap();
                assert!(body["content"].as_str().unwrap().len() <= 2000);
                s.patches.push(content.clone());
                s.request = Some(content);
                s.looks = 0;
                return Ok(reply(200, &json!({ "id": "1000" })));
            }
            if request.method == "GET" && request.url == "https://discord.com/api/v10/webhooks/111/s3cr3t-t0ken/messages/2000" {
                if s.limited > 0 {
                    s.limited -= 1;
                    return Ok(reply(429, &json!({ "retry_after": 0.01 })));
                }
                s.looks += 1;
                if let Some(req) = s.request.clone()
                    && let Some((msg, file)) = (self.script)(&req, s.looks)
                {
                    s.answer_msg = msg;
                    s.file = file;
                }
                return Ok(reply(200, &s.answer_msg));
            }
            if request.method == "GET" && request.url == FILE {
                return Ok(reply(200, &s.file));
            }
            Ok(reply(404, &json!({ "message": "Unknown" })))
        }
    }

    fn fake(script: Script) -> Arc<FakeDiscord> {
        let state = State { answer_msg: json!({ "id": "2000", "content": "mailbox: dev-answer (empty)", "attachments": [] }), ..State::default() };
        Arc::new(FakeDiscord { state: Mutex::new(state), script })
    }

    fn news(fake: &Arc<FakeDiscord>) -> RedditNews {
        let mut config = crate::testing::config_from_env(&crate::testing::test_env(None, &[]));
        config.reddit_source = RedditSource::Mailbox;
        config.reddit_mailbox_url = Some(Secret::new(HOOK));
        config.reddit_mailbox_messages = Some("1000,2000".into());
        let (clock, _) = Clock::frozen(1_765_000_000_000);
        RedditNews::new(&config, fake.clone(), clock)
    }

    fn post(id: &str) -> Value {
        json!({ "id": id, "title": format!("post {id}"), "link": format!("https://www.reddit.com/r/wow/comments/{id}/x/"), "url": "https://i.redd.it/x.png",
                "body": "", "created": 1_765_000_000, "score": 10, "comments": 3, "removed": false, "author": "u", "nsfw": false, "images": [] })
    }

    /// The app's answer to whatever was asked: each listing with one post named after its sub.
    fn answer_to(req: &Value) -> Value {
        let listings: Vec<Value> = req["listings"].as_array().into_iter().flatten().map(|l| json!({ "sub": l["sub"], "kind": l["kind"], "posts": [post(&format!("t3_{}", l["sub"].as_str().unwrap()))] })).collect();
        let threads: Vec<Value> = req["threads"].as_array().into_iter().flatten().map(|t| json!({ "sub": t["sub"], "id": t["id"], "post": post(t["id"].as_str().unwrap()), "comments": [{ "body": "nice", "created": 1_765_000_000, "score": 1 }] })).collect();
        json!({ "listings": listings, "threads": threads, "failed": [] })
    }

    fn done(req: &Value) -> (Value, Value) {
        let head = json!({ "id": req["id"], "done": true, "have": 1, "of": 1 }).to_string();
        (json!({ "id": "2000", "content": head, "attachments": [{ "filename": "answer.json", "url": FILE }] }), answer_to(req))
    }

    #[tokio::test]
    async fn ask_and_answer_in_one_part() {
        let f = fake(Box::new(|req, looks| (looks >= 2).then(|| done(req))));
        let posts = news(&f).listing("wow", Listing::Week).await.unwrap();
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0].title, "post t3_wow");
        let s = f.state.lock().unwrap();
        assert_eq!(s.patches.len(), 1);
        let asked = &s.patches[0];
        assert_eq!(asked["answer"], json!("2000"));
        assert_eq!(asked["listings"], json!([{ "sub": "wow", "kind": "week", "limit": 100 }]));
        assert!(asked["id"].as_str().is_some_and(|id| !id.is_empty()));
        assert_eq!(s.looks, 2);
        assert_eq!(s.calls.last().unwrap(), &format!("GET {FILE}"));
    }

    #[tokio::test]
    async fn an_answer_in_parts_is_waited_for_until_done() {
        let f = fake(Box::new(|req, looks| {
            let part = |have: i64| (json!({ "id": "2000", "content": json!({ "id": req["id"], "done": false, "have": have, "of": 3 }).to_string(), "attachments": [] }), Value::Null);
            match looks {
                1 => Some(part(1)),
                2 | 3 => Some(part(2)),
                _ => Some(done(req)),
            }
        }));
        let thread = news(&f).thread("wow", "t3_abc").await.unwrap();
        assert_eq!(thread.post.unwrap().title, "post t3_abc");
        assert_eq!(thread.comments, vec!["nice".to_owned()]);
        assert_eq!(f.state.lock().unwrap().looks, 4);
    }

    #[tokio::test]
    async fn a_question_too_big_for_a_message_goes_as_several_requests() {
        let f = fake(Box::new(|req, _| Some(done(req))));
        let n = news(&f);
        let mailbox = n.mailbox_for_tests().unwrap();
        let listings: Vec<Value> = (0..40).map(|i| json!({ "sub": format!("subreddit_number_{i:03}"), "kind": "hot", "limit": 25 })).collect();
        let got = mailbox.ask(&json!({ "listings": listings })).await.unwrap();
        assert_eq!(got["listings"].as_array().unwrap().len(), 40);
        assert_eq!(got["listings"][39]["sub"], json!("subreddit_number_039"));
        let s = f.state.lock().unwrap();
        assert!(s.patches.len() > 1, "{}", s.patches.len());
        let ids: std::collections::HashSet<&str> = s.patches.iter().map(|p| p["id"].as_str().unwrap()).collect();
        assert_eq!(ids.len(), s.patches.len()); // a fresh id each
    }

    #[tokio::test]
    async fn no_answer_in_time_is_a_failure_that_never_shows_the_webhook() {
        let f = fake(Box::new(|_, _| None));
        let e = news(&f).listing("wow", Listing::Week).await.unwrap_err();
        let text = e.to_string();
        assert!(text.starts_with("mailbox: no answer to "), "{text}");
        assert!(!text.contains("s3cr3t") && !text.contains("/webhooks/"), "{text}");
        assert!(!e.refused_by_reddit()); // it DMs like any other failure
        assert!(f.state.lock().unwrap().looks > 10);
    }

    #[tokio::test]
    async fn a_stale_answer_with_an_old_request_id_is_ignored() {
        let f = fake(Box::new(|req, looks| {
            if looks < 3 {
                // the last request's answer, still on the message
                let old = json!({ "id": "old-1", "done": true, "have": 1, "of": 1 }).to_string();
                let stale = json!({ "listings": [{ "sub": "wow", "kind": "week", "posts": [post("t3_stale")] }], "threads": [], "failed": [] });
                return Some((json!({ "id": "2000", "content": old, "attachments": [{ "filename": "answer.json", "url": FILE }] }), stale));
            }
            Some(done(req))
        }));
        let posts = news(&f).listing("wow", Listing::Week).await.unwrap();
        assert_eq!(posts[0].title, "post t3_wow");
        let s = f.state.lock().unwrap();
        assert_eq!(s.calls.iter().filter(|c| c.as_str() == format!("GET {FILE}")).count(), 1); // the stale file was never fetched
    }

    #[tokio::test]
    async fn discords_rate_limit_is_waited_out_and_a_network_error_is_redacted() {
        let f = fake(Box::new(|req, _| Some(done(req))));
        f.state.lock().unwrap().limited = 2;
        assert_eq!(news(&f).listing("wow", Listing::Hot).await.unwrap().len(), 1);
        let m = Mailbox::new(
            &{
                let mut c = crate::testing::config_from_env(&crate::testing::test_env(None, &[]));
                c.reddit_mailbox_url = Some(Secret::new(HOOK));
                c.reddit_mailbox_messages = Some("1000,2000".into());
                c
            },
            f.clone(),
            Clock::frozen(0).0,
        )
        .unwrap();
        assert_eq!(m.redact("error sending request for url (https://discord.com/api/v10/webhooks/111/s3cr3t-t0ken/messages/2000)"), "error sending request for url (https://discord.com/api/v10/webhooks/<mailbox>/messages/2000)");
    }

    #[tokio::test]
    async fn a_deleted_mailbox_fails_at_once_and_says_so() {
        let f = fake(Box::new(|_, _| None));
        let mut config = crate::testing::config_from_env(&crate::testing::test_env(None, &[]));
        config.reddit_source = RedditSource::Mailbox;
        config.reddit_mailbox_url = Some(Secret::new(HOOK));
        config.reddit_mailbox_messages = Some("999,2000".into()); // no such request message
        let n = RedditNews::new(&config, f.clone(), Clock::frozen(0).0);
        let e = n.listing("wow", Listing::Week).await.unwrap_err();
        assert_eq!(e.to_string(), "mailbox request message is gone (deleted message, webhook or channel?) -> 404");
        assert_eq!(f.state.lock().unwrap().calls.len(), 1); // no waiting
    }

    #[test]
    fn without_its_url_or_message_ids_there_is_no_mailbox() {
        let mut c = crate::testing::config_from_env(&crate::testing::test_env(None, &[]));
        let (clock, _) = Clock::frozen(0);
        let f = fake(Box::new(|_, _| None));
        assert!(Mailbox::new(&c, f.clone(), clock.clone()).is_none());
        c.reddit_mailbox_url = Some(Secret::new(HOOK));
        assert!(Mailbox::new(&c, f.clone(), clock.clone()).is_none());
        c.reddit_mailbox_messages = Some("1000,2000".into());
        assert!(Mailbox::new(&c, f, clock).is_some());
    }

    #[test]
    fn a_big_question_is_split_into_requests_that_fit() {
        let threads: Vec<Value> = (0..60).map(|i| json!({ "sub": "classicwow", "id": format!("t3_{i:07}"), "limit": 60 })).collect();
        let body = json!({ "listings": [{ "sub": "wow", "kind": "hot", "limit": 25 }], "threads": threads });
        let parts = split(&body);
        assert!(parts.len() > 1);
        let mut seen = 0;
        for p in &parts {
            let content = json!({ "id": "18d2f3a9b10-12345", "answer": "1582734917199077568", "listings": p["listings"], "threads": p["threads"] }).to_string();
            assert!(content.len() <= 2000, "{}", content.len());
            seen += p["listings"].as_array().map_or(0, Vec::len) + p["threads"].as_array().map_or(0, Vec::len);
        }
        assert_eq!(seen, 61);
        assert_eq!(parts[0]["listings"][0]["sub"], json!("wow")); // in order
        assert_eq!(split(&json!({ "listings": [{ "sub": "x", "kind": "week", "limit": 100 }] })).len(), 1);
    }
}
