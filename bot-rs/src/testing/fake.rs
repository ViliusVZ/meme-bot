//! The outbound stub of `fx.ts`: every request is recorded (method, full URL, canonical body
//! hash, what a POST created) and answered by, in order, the test's own answer
//! ([`Fake::answer_with`], reset per scenario), the file's routes, the file's `answer`, and
//! otherwise `{id}` with ids counting up from `first_id` (a GET of an interaction's `@original`
//! takes its id from `first_id + 700000` instead).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};

use super::recorder::{Entry, body_text, canonical, hash};
use crate::discord::API;
use crate::outbound::{Outbound, Request, Response};

/// A call as a test sees it (`Call` in recorder.ts): the path without Discord's base URL.
#[derive(Clone, Debug, PartialEq)]
pub struct Call {
    pub method: String,
    /// The URL without `https://discord.com/api/v10`.
    pub path: String,
    /// The body, parsed (`None`: no body).
    pub body: Option<Value>,
}

impl Call {
    /// A string field of the body (`c.body.recipient_id`).
    #[must_use]
    pub fn body_str(&self, field: &str) -> Option<&str> {
        self.body.as_ref()?.get(field)?.as_str()
    }
}

/// How the stub answers.
#[derive(Clone, Debug)]
pub enum Reply {
    /// A status and a body.
    Answer { status: u16, body: Vec<u8>, delay: Duration },
    /// No answer: the connection failed.
    Network(String),
    /// No answer, ever (a timeout test).
    Hang,
    /// A status, a body and response headers (`new Response(body, { status, headers })`).
    Headers { status: u16, body: Vec<u8>, headers: Vec<(String, String)> },
}

impl Reply {
    /// `json(body)`: 200 with this JSON.
    #[must_use]
    pub fn json(body: Value) -> Self {
        Self::status(200, body)
    }

    /// `json(body, status)`.
    #[must_use]
    pub fn status(status: u16, body: Value) -> Self {
        Self::Answer { status, body: crate::json::json_text(&body).into_bytes(), delay: Duration::ZERO }
    }

    /// A status with a raw text body.
    #[must_use]
    pub fn text(status: u16, body: &str) -> Self {
        Self::Answer { status, body: body.as_bytes().to_vec(), delay: Duration::ZERO }
    }

    /// The same answer, `delay` later (real time).
    #[must_use]
    pub fn after(self, delay: Duration) -> Self {
        match self {
            Self::Answer { status, body, .. } => Self::Answer { status, body, delay },
            other => other,
        }
    }
}

/// A route: an answer for some calls, `None` for the rest.
pub type Route = Arc<dyn Fn(&Call) -> Option<Reply> + Send + Sync>;
/// The file's `answer`: every call not routed, with the next id at hand.
pub type Answer = Arc<dyn Fn(&Call, &mut dyn FnMut() -> String) -> Reply + Send + Sync>;

/// `routes.noVoiceState`: nobody is in voice (Discord's Unknown Voice State).
#[must_use]
pub fn no_voice_state() -> Route {
    Arc::new(|c: &Call| {
        (c.method == "GET" && c.path.contains("/voice-states/"))
            .then(|| Reply::status(404, json!({ "message": "Unknown Voice State", "code": 10065 })))
    })
}

/// `routes.lobbyOnly`: the guild's channels are only the Lobby.
#[must_use]
pub fn lobby_only() -> Route {
    Arc::new(|c: &Call| {
        (c.path.ends_with("/channels") && c.method == "GET").then(|| Reply::json(json!([{ "id": "lobby", "type": 2, "parent_id": "voice", "position": 0, "name": "Lobby" }])))
    })
}

/// `routes.channelExists`: GET /channels/<id> finds the channel.
#[must_use]
pub fn channel_exists() -> Route {
    Arc::new(|c: &Call| {
        let id = c.path.strip_prefix("/channels/")?;
        (c.method == "GET" && !id.is_empty() && id.chars().all(|ch| ch.is_ascii_digit())).then(|| Reply::json(json!({ "id": id })))
    })
}

#[derive(Default)]
struct State {
    calls: Vec<Call>,
    entries: Vec<Entry>,
    next_id: u64,
    next_copy_id: u64,
    own: Option<Route>,
}

/// The stub transport (one per test file; [`Fake::reset`] before each scenario).
pub struct Fake {
    state: Mutex<State>,
    first_id: u64,
    routes: Vec<Route>,
    answer: Option<Answer>,
    /// Without a Discord stub every call fails (`no answer for …`).
    stubbed: bool,
}

fn lock(m: &Mutex<State>) -> std::sync::MutexGuard<'_, State> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Fake {
    #[must_use]
    pub fn new(stubbed: bool, first_id: u64, routes: Vec<Route>, answer: Option<Answer>) -> Self {
        let fake = Self { state: Mutex::new(State::default()), first_id, routes, answer, stubbed };
        fake.reset();
        fake
    }

    /// A new scenario: no calls, ids from the start, no answer of its own.
    pub fn reset(&self) {
        *lock(&self.state) = State { next_id: self.first_id, next_copy_id: self.first_id + 700_000, ..State::default() };
    }

    /// This scenario's own answers (`h.override`).
    pub fn answer_with(&self, route: impl Fn(&Call) -> Option<Reply> + Send + Sync + 'static) {
        lock(&self.state).own = Some(Arc::new(route));
    }

    /// Every call so far (`h.calls`).
    #[must_use]
    pub fn calls(&self) -> Vec<Call> {
        lock(&self.state).calls.clone()
    }

    /// The recorded entries.
    #[must_use]
    pub fn entries(&self) -> Vec<Entry> {
        lock(&self.state).entries.clone()
    }

    fn reply(&self, call: &Call) -> Reply {
        let own = lock(&self.state).own.clone();
        if let Some(reply) = own.and_then(|r| r(call)) {
            return reply;
        }
        for route in &self.routes {
            if let Some(reply) = route(call) {
                return reply;
            }
        }
        if let Some(answer) = &self.answer {
            let mut id = || {
                let mut s = lock(&self.state);
                let n = s.next_id;
                s.next_id += 1;
                n.to_string()
            };
            return answer(call, &mut id);
        }
        let mut s = lock(&self.state);
        let original = call.method == "GET" && is_original(&call.path);
        let n = if original { &mut s.next_copy_id } else { &mut s.next_id };
        let id = *n;
        *n += 1;
        Reply::json(json!({ "id": id.to_string() }))
    }
}

/// `ORIGINAL`: `/webhooks/{app}/{token}/messages/@original`.
fn is_original(path: &str) -> bool {
    let parts: Vec<&str> = path.split('/').collect();
    parts.len() == 6 && parts[0].is_empty() && parts[1] == "webhooks" && !parts[2].is_empty() && !parts[3].is_empty() && parts[4] == "messages" && parts[5] == "@original"
}

#[async_trait]
impl Outbound for Fake {
    async fn send(&self, request: Request) -> Result<Response, crate::outbound::NetworkError> {
        let text = body_text(request.body.as_ref());
        let index = {
            let mut s = lock(&self.state);
            s.entries.push(Entry {
                method: request.method.clone(),
                url: request.url.clone(),
                hash: text.as_deref().map_or_else(|| "-".to_owned(), |t| hash(&canonical(t))),
                created: None,
            });
            s.entries.len() - 1
        };
        if !self.stubbed {
            return Err(crate::outbound::NetworkError(format!("no answer for {} (this file has no Discord stub)", request.url)));
        }
        let call = Call {
            method: request.method.clone(),
            path: request.url.strip_prefix(API).unwrap_or(&request.url).to_owned(),
            body: text.as_deref().filter(|t| !t.is_empty()).and_then(|t| serde_json::from_str(t).ok()),
        };
        lock(&self.state).calls.push(call.clone());
        match self.reply(&call) {
            Reply::Network(e) => Err(crate::outbound::NetworkError(e)),
            Reply::Hang => std::future::pending().await,
            Reply::Headers { status, body, headers } => Ok(Response { status, headers, body }),
            Reply::Answer { status, body, delay } => {
                if !delay.is_zero() {
                    // real time, as the Node stub's setTimeout
                    tokio::time::sleep(delay).await;
                }
                if request.method == "POST"
                    && let Ok(Value::Object(answer)) = serde_json::from_slice::<Value>(&body)
                    && let Some(Value::String(id)) = answer.get("id")
                {
                    lock(&self.state).entries[index].created = Some(id.clone());
                }
                Ok(Response { status, headers: Vec::new(), body })
            }
        }
    }
}
