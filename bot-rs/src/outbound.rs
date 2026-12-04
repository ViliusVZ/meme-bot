//! Every request the bot sends out (Discord, Reddit, feeds, Blizzard, Edge, Gemini, the Devvit
//! relay) goes through one [`Outbound`] transport. Production sends with the framework's HTTP
//! client; tests swap in the recording fake (`testing::fake`), so the real Discord client, its
//! retries and its URLs run in tests and the recordings compare like for like.
//!
//! The transport sends one attempt and reports what came back. Retries, timeouts and their sleeps
//! belong to the caller, on the bot's [`Clock`](crate::clock::Clock).

use std::sync::Arc;

use async_trait::async_trait;
use laravel::http::Method;
use laravel::http::client::{Attachment, Client};

/// One outbound request.
#[derive(Clone, Debug)]
pub struct Request {
    /// "GET", "POST", "PATCH", "PUT", "DELETE".
    pub method: String,
    /// The full URL.
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Body>,
}

/// A request body.
#[derive(Clone, Debug)]
pub enum Body {
    /// Text with its content type (`JSON.stringify` output and "application/json", mostly).
    Text { text: String, content_type: String },
    /// A multipart form (a voice message: `payload_json` and `files[0]`).
    Form(Vec<Part>),
}

/// One part of a multipart form.
#[derive(Clone, Debug)]
pub enum Part {
    Text { name: String, value: String },
    File { name: String, filename: String, mime: String, bytes: Vec<u8> },
}

impl Request {
    #[must_use]
    pub fn new(method: &str, url: impl Into<String>) -> Self {
        Self { method: method.to_owned(), url: url.into(), headers: Vec::new(), body: None }
    }

    #[must_use]
    pub fn header(mut self, name: &str, value: impl Into<String>) -> Self {
        self.headers.push((name.to_owned(), value.into()));
        self
    }

    /// A JSON body, written as `JSON.stringify` writes it.
    #[must_use]
    pub fn json(mut self, value: &serde_json::Value) -> Self {
        self.body = Some(Body::Text { text: crate::json::json_text(value), content_type: "application/json".into() });
        self
    }

    #[must_use]
    pub fn form(mut self, parts: Vec<Part>) -> Self {
        self.body = Some(Body::Form(parts));
        self
    }
}

/// What came back.
#[derive(Clone, Debug)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    #[must_use]
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    /// The body as JSON, or why not.
    ///
    /// # Errors
    ///
    /// The parse error's text.
    pub fn json(&self) -> Result<serde_json::Value, String> {
        serde_json::from_slice(&self.body).map_err(|e| e.to_string())
    }

    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

/// No answer: the connection failed (fetch's `TypeError: fetch failed`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetworkError(pub String);

impl std::fmt::Display for NetworkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NetworkError {}

/// Sends one request.
#[async_trait]
pub trait Outbound: Send + Sync {
    /// One attempt; no retries, no timeout of its own beyond the transport's.
    async fn send(&self, request: Request) -> Result<Response, NetworkError>;
}

/// The shared transport, as the container hands it out.
pub type SharedOutbound = Arc<dyn Outbound>;

/// Production: the framework's HTTP client (connection pooling, TLS), with no retries.
#[derive(Clone, Debug)]
pub struct Live {
    client: Client,
}

impl Live {
    #[must_use]
    pub fn new() -> Self {
        // the callers time each attempt on the bot's clock; this is only a backstop
        Self { client: Client::new().timeout(std::time::Duration::from_secs(60)) }
    }
}

impl Default for Live {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Outbound for Live {
    async fn send(&self, request: Request) -> Result<Response, NetworkError> {
        let method = Method::from_bytes(request.method.as_bytes()).map_err(|e| NetworkError(e.to_string()))?;
        let mut pending = self.client.request(method, request.url);
        for (name, value) in &request.headers {
            pending = pending.header(name, value);
        }
        match request.body {
            None => {}
            Some(Body::Text { text, content_type }) => pending = pending.body(text, content_type),
            Some(Body::Form(parts)) => {
                let mut fields = Vec::new();
                for part in parts {
                    match part {
                        Part::Text { name, value } => fields.push((name, value)),
                        Part::File { name, filename, mime, bytes } => {
                            pending = pending.attach(&name, Attachment::from_data(bytes, filename).mime(mime));
                        }
                    }
                }
                if !fields.is_empty() {
                    pending = pending.form(fields);
                }
            }
        }
        let response = pending.send().await.map_err(|e| NetworkError(format!("TypeError: fetch failed ({e})")))?;
        Ok(Response {
            status: response.status().as_u16(),
            headers: response
                .headers()
                .iter()
                .map(|(k, v)| (k.as_str().to_owned(), String::from_utf8_lossy(v.as_bytes()).into_owned()))
                .collect(),
            body: response.bytes().to_vec(),
        })
    }
}
