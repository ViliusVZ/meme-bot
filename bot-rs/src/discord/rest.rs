//! The real [`DiscordApi`]: the Node client's rules, request for request.
//!
//! - Each attempt gives up after 10 s (reading the answer included).
//! - At most 4 attempts. A 429 is always retried after `retry_after` (1 s when Discord gives none,
//!   at most 10 s) plus 100 ms. 5xx and network errors are retried 300 ms × 2ⁿ apart, except on
//!   POST: a POST that failed may still have landed, and a retry would duplicate it.
//! - A 4xx is final: 404 is [`DiscordError::NotFound`], the rest [`DiscordError::Rejected`]. A
//!   2xx we can't read is [`DiscordError::Unexpected`]. 204 is `null`.
//! - Webhooks go without the token: up to 4 attempts, 400 ms × n apart, while the answer is
//!   missing, 404, 429 or 5xx.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tracing::Instrument as _;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::errors::decode_error_body;
use super::{API, Channel, ChannelMove, DiscordApi, DiscordError, Listed, Message, Result, USER_AGENT, VoiceState, WebhookResult, WithId};
use crate::channels::Channels;
use crate::clock::Clock;
use crate::config::{AppConfig, Secret};
use crate::metrics::{DISCORD_CALLS, Metrics};
use crate::outbound::{Body, Outbound, Part, Request};

/// Each attempt gives up after this; then the retry rules decide.
pub const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(10);
pub const MAX_ATTEMPTS: u32 = 4;
/// 5xx and network errors (not on POST): 300 ms, 600 ms, 1.2 s.
pub const BACKOFF_MS: u64 = 300;
const RATE_LIMIT_DEFAULT: Duration = Duration::from_secs(1);
const RATE_LIMIT_CAP: Duration = Duration::from_secs(10);
const RATE_LIMIT_MARGIN: Duration = Duration::from_millis(100);
/// Interaction webhooks: 400 ms, 800 ms, 1.2 s.
pub const WEBHOOK_STEP_MS: u64 = 400;

/// The Discord client.
pub struct Rest {
    pub http: Arc<dyn Outbound>,
    pub clock: Clock,
    pub channels: Arc<Channels>,
    pub metrics: Arc<Metrics>,
    pub token: Secret,
    pub app_id: String,
    pub guild_id: String,
}

impl Rest {
    #[must_use]
    pub fn new(config: &AppConfig, http: Arc<dyn Outbound>, clock: Clock, channels: Arc<Channels>, metrics: Arc<Metrics>) -> Self {
        Self {
            http,
            clock,
            channels,
            metrics,
            token: config.discord_token.clone(),
            app_id: config.discord_app_id.clone(),
            guild_id: config.guild_id.clone(),
        }
    }
}

/// One attempt failed in a way a retry may fix.
enum Attempt {
    Final(DiscordError),
    Network(String),
    Rate(Duration),
    Server(String),
}

impl Rest {
    async fn attempt(&self, method: &str, path: &str, body: Option<&Body>) -> std::result::Result<Value, Attempt> {
        let mut req = Request::new(method, format!("{API}{path}")).header("Authorization", format!("Bot {}", self.token.expose()));
        if !matches!(body, Some(Body::Form(_))) {
            req = req.header("Content-Type", "application/json");
        }
        req = req.header("User-Agent", USER_AGENT);
        req.body = body.cloned();
        let sent = self.clock.timeout(ATTEMPT_TIMEOUT, self.http.send(req)).await;
        let res = match sent {
            Err(timeout) => return Err(Attempt::Network(timeout.to_string())),
            Ok(Err(e)) => return Err(Attempt::Network(e.to_string())),
            Ok(Ok(res)) => res,
        };
        if res.status == 429 {
            let retry_after = res
                .json()
                .ok()
                .and_then(|j| j.get("retry_after").and_then(Value::as_f64))
                .map_or(RATE_LIMIT_DEFAULT, |s| Duration::from_secs_f64(s.max(0.0)));
            return Err(Attempt::Rate(retry_after.min(RATE_LIMIT_CAP) + RATE_LIMIT_MARGIN));
        }
        if res.status >= 500 {
            return Err(Attempt::Server(res.status.to_string()));
        }
        if res.status >= 400 {
            let text = res.text();
            let (discord_message, code, errors) = decode_error_body(&text);
            let (method, path) = (method.to_owned(), path.to_owned());
            return Err(Attempt::Final(if res.status == 404 {
                DiscordError::NotFound { method, path, code, discord_message, text }
            } else {
                DiscordError::Rejected { method, path, status: res.status, code, discord_message, errors, text }
            }));
        }
        if res.status == 204 {
            return Ok(Value::Null);
        }
        res.json().map_err(|e| {
            Attempt::Final(DiscordError::Unexpected { method: method.to_owned(), path: path.to_owned(), detail: truncate(&format!("SyntaxError: {e}"), 300) })
        })
    }

    /// One call with the retries, counted by outcome, and our channel changes noted.
    pub async fn call(&self, method: &str, path: &str, body: Option<Body>) -> Result<Value> {
        let mut n = 0;
        let outcome = loop {
            n += 1;
            match self.attempt(method, path, body.as_ref()).await {
                Ok(data) => break Ok(data),
                Err(Attempt::Final(e)) => break Err(e),
                Err(transient) => {
                    let (last, delay) = match transient {
                        Attempt::Rate(wait) => ("rate limited".to_owned(), Some(wait)),
                        Attempt::Server(status) => (status, (method != "POST").then(|| backoff(n))),
                        Attempt::Network(e) => (e, (method != "POST").then(|| backoff(n))),
                        Attempt::Final(_) => unreachable!(),
                    };
                    match delay {
                        Some(wait) if n < MAX_ATTEMPTS => self.clock.sleep(wait).await,
                        _ => break Err(DiscordError::Unavailable { method: method.to_owned(), path: path.to_owned(), last }),
                    }
                }
            }
        };
        let tag = match &outcome {
            Ok(_) => "ok",
            Err(e) => e.tag(),
        };
        self.metrics.count(DISCORD_CALLS, &[("outcome", tag)]);
        let data = outcome?;
        self.note_channels(method, path, body.as_ref(), &data);
        Ok(data)
    }

    async fn call_json(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
        let body = body.map(|v| Body::Text { text: crate::json::json_text(v), content_type: "application/json".into() });
        self.call(method, path, body).await
    }

    /// A response we read fields from.
    async fn read<T: DeserializeOwned>(&self, method: &str, path: &str, body: Option<&Value>) -> Result<T> {
        let data = self.call_json(method, path, body).await?;
        decode(method, path, data)
    }

    /// Our own channel changes go straight into the channel cache.
    fn note_channels(&self, method: &str, path: &str, body: Option<&Body>, data: &Value) {
        if path == format!("/guilds/{}/channels", self.guild_id) {
            if method == "POST" {
                self.channels.upsert(data);
            }
            if method == "PATCH"
                && let Some(Body::Text { text, .. }) = body
                && let Ok(Value::Array(moves)) = serde_json::from_str::<Value>(text)
            {
                let moves: Vec<(String, f64)> = moves
                    .iter()
                    .filter_map(|m| Some((m["id"].as_str()?.to_owned(), m["position"].as_f64().unwrap_or(f64::NAN))))
                    .collect();
                self.channels.reposition(&moves);
            }
            return;
        }
        let Some(id) = path.strip_prefix("/channels/") else { return };
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
            return;
        }
        if method == "PATCH" {
            self.channels.upsert(data);
        }
        if method == "DELETE" {
            self.channels.remove(id);
        }
    }

    async fn webhook(&self, method: &str, url: String, body: Option<&Value>) -> Option<WebhookResult> {
        let mut n = 0;
        let result = loop {
            n += 1;
            let mut req = Request::new(method, url.clone());
            if let Some(body) = body {
                req = req.json(body);
            }
            let got = match self.clock.timeout(ATTEMPT_TIMEOUT, self.http.send(req)).await {
                Ok(Ok(res)) => Some(WebhookResult { status: res.status, ok: (200..300).contains(&res.status), text: res.text() }),
                _ => None,
            };
            let not_yet = got.as_ref().is_none_or(|r| r.status == 404 || r.status == 429 || r.status >= 500);
            if !not_yet || n >= MAX_ATTEMPTS {
                break got;
            }
            self.clock.sleep(Duration::from_millis(WEBHOOK_STEP_MS * u64::from(n))).await;
        };
        if let Some(r) = &result
            && !r.ok
        {
            let tail: String = url.split_once("/webhooks/").map(|(_, t)| t.chars().take(30).collect()).unwrap_or_default();
            tracing::warn!("webhook failed {method} {tail} {}", r.status);
        }
        result
    }

    fn hook(&self, token: &str) -> String {
        format!("{API}/webhooks/{}/{token}", self.app_id)
    }

    fn guild(&self) -> String {
        format!("/guilds/{}", self.guild_id)
    }
}

fn backoff(n: u32) -> Duration {
    Duration::from_millis(BACKOFF_MS * 2u64.pow(n - 1))
}

fn truncate(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

fn decode<T: DeserializeOwned>(method: &str, path: &str, data: Value) -> Result<T> {
    serde_json::from_value(data).map_err(|e| DiscordError::Unexpected {
        method: method.to_owned(),
        path: path.to_owned(),
        detail: truncate(&e.to_string(), 300),
    })
}

#[async_trait]
impl DiscordApi for Rest {
    async fn request(&self, method: &str, path: &str, body: Option<Value>) -> Result<Value> {
        let method = method.to_uppercase();
        if !matches!(method.as_str(), "GET" | "POST" | "PATCH" | "PUT" | "DELETE") {
            return Err(DiscordError::Rejected {
                method,
                path: path.to_owned(),
                status: 405,
                code: None,
                discord_message: "method?".into(),
                errors: None,
                text: String::new(),
            });
        }
        self.call_json(&method, path, body.as_ref()).await
    }

    async fn create_message(&self, channel_id: &str, body: Value) -> Result<Message> {
        self.read("POST", &format!("/channels/{channel_id}/messages"), Some(&body)).await
    }

    async fn create_voice_message(&self, channel_id: &str, ogg: Vec<u8>, duration_secs: f64, waveform: &str) -> Result<Message> {
        let payload = json!({
            "flags": super::VOICE_MESSAGE,
            "attachments": [{ "id": "0", "filename": "voice-message.ogg", "duration_secs": duration_secs, "waveform": waveform }],
        });
        let form = Body::Form(vec![
            Part::Text { name: "payload_json".into(), value: crate::json::json_text(&payload) },
            Part::File { name: "files[0]".into(), filename: "voice-message.ogg".into(), mime: "audio/ogg".into(), bytes: ogg },
        ]);
        let path = format!("/channels/{channel_id}/messages");
        let data = self.call("POST", &path, Some(form)).await?;
        decode("POST", &path, data)
    }

    async fn edit_message(&self, channel_id: &str, message_id: &str, body: Value) -> Result<Message> {
        self.read("PATCH", &format!("/channels/{channel_id}/messages/{message_id}"), Some(&body)).await
    }

    async fn delete_message(&self, channel_id: &str, message_id: &str) -> Result<()> {
        self.call_json("DELETE", &format!("/channels/{channel_id}/messages/{message_id}"), None).await.map(drop)
    }

    async fn bulk_delete(&self, channel_id: &str, messages: &[String]) -> Result<()> {
        let body = json!({ "messages": messages });
        self.call_json("POST", &format!("/channels/{channel_id}/messages/bulk-delete"), Some(&body)).await.map(drop)
    }

    async fn list_messages(&self, channel_id: &str, query: &str) -> Result<Vec<Listed>> {
        self.read("GET", &format!("/channels/{channel_id}/messages{query}"), None).await
    }

    async fn create_thread(&self, channel_id: &str, message_id: &str, body: Value) -> Result<WithId> {
        self.read("POST", &format!("/channels/{channel_id}/messages/{message_id}/threads"), Some(&body)).await
    }

    async fn pins(&self, channel_id: &str) -> Result<Value> {
        self.call_json("GET", &format!("/channels/{channel_id}/pins"), None).await
    }

    async fn pin(&self, channel_id: &str, message_id: &str) -> Result<()> {
        self.call_json("PUT", &format!("/channels/{channel_id}/pins/{message_id}"), None).await.map(drop)
    }

    async fn get_channel(&self, channel_id: &str) -> Result<WithId> {
        self.read("GET", &format!("/channels/{channel_id}"), None).await
    }

    async fn channel_name(&self, channel_id: &str) -> Result<Option<String>> {
        #[derive(serde::Deserialize)]
        struct Named {
            #[allow(dead_code)]
            id: String,
            #[serde(default)]
            name: Option<String>,
        }
        let c: Named = self.read("GET", &format!("/channels/{channel_id}"), None).await?;
        Ok(c.name)
    }

    async fn edit_channel(&self, channel_id: &str, body: Value) -> Result<()> {
        self.call_json("PATCH", &format!("/channels/{channel_id}"), Some(&body)).await.map(drop)
    }

    async fn delete_channel(&self, channel_id: &str) -> Result<()> {
        self.call_json("DELETE", &format!("/channels/{channel_id}"), None).await.map(drop)
    }

    async fn create_channel(&self, body: Value) -> Result<WithId> {
        self.read("POST", &format!("{}/channels", self.guild()), Some(&body)).await
    }

    async fn reorder_channels(&self, moves: &[ChannelMove]) -> Result<()> {
        let body = serde_json::to_value(moves).unwrap_or(Value::Null);
        self.call_json("PATCH", &format!("{}/channels", self.guild()), Some(&body)).await.map(drop)
    }

    async fn list_channels(&self) -> Result<Vec<Channel>> {
        if let Some(cached) = self.channels.cached() {
            return Ok(cached);
        }
        self.read("GET", &format!("{}/channels", self.guild()), None).await
    }

    async fn move_member(&self, user_id: &str, channel_id: Option<&str>) -> Result<()> {
        let body = json!({ "channel_id": channel_id });
        self.call_json("PATCH", &format!("{}/members/{user_id}", self.guild()), Some(&body)).await.map(drop)
    }

    async fn create_event(&self, body: Value) -> Result<WithId> {
        self.read("POST", &format!("{}/scheduled-events", self.guild()), Some(&body)).await
    }

    async fn edit_event(&self, event_id: &str, body: Value) -> Result<Value> {
        self.call_json("PATCH", &format!("{}/scheduled-events/{event_id}", self.guild()), Some(&body)).await
    }

    async fn delete_event(&self, event_id: &str) -> Result<()> {
        self.call_json("DELETE", &format!("{}/scheduled-events/{event_id}", self.guild()), None).await.map(drop)
    }

    async fn voice_state(&self, user_id: &str) -> Result<VoiceState> {
        self.read("GET", &format!("{}/voice-states/{user_id}", self.guild()), None).await
    }

    async fn register_commands(&self, commands: Value) -> Result<Value> {
        self.call_json("PUT", &format!("/applications/{}{}/commands", self.app_id, self.guild()), Some(&commands)).await
    }

    async fn create_dm(&self, user_id: &str) -> Result<WithId> {
        self.read("POST", "/users/@me/channels", Some(&json!({ "recipient_id": user_id }))).await
    }

    async fn current_user(&self) -> Result<WithId> {
        self.read("GET", "/users/@me", None).await
    }

    async fn followup(&self, token: &str, body: Value) -> Option<WebhookResult> {
        // (spans name the call, never its token: the token is in the URL)
        self.webhook("POST", self.hook(token), Some(&body)).instrument(tracing::info_span!("Discord.followup")).await
    }

    async fn edit_original(&self, token: &str, body: Value) -> Option<WebhookResult> {
        self.webhook("PATCH", format!("{}/messages/@original", self.hook(token)), Some(&body)).instrument(tracing::info_span!("Discord.editOriginal")).await
    }

    async fn original_message(&self, token: &str) -> Option<WebhookResult> {
        self.webhook("GET", format!("{}/messages/@original", self.hook(token)), None).instrument(tracing::info_span!("Discord.originalMessage")).await
    }
}
