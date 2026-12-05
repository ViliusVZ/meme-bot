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

/// Production: the framework's HTTP client (connection pooling, TLS), with no retries. Reddit
/// gets a client of its own that looks like the Node bot's fetch on the wire (see [`reddit_transport`]).
#[derive(Clone, Debug)]
pub struct Live {
    client: Client,
    reddit: Client,
}

/// Everything but Reddit: rustls, as before. Picked by name, because compiling in `native-tls` (for
/// Reddit) makes it reqwest's default backend; and no response decompression, as before (the
/// gzip/brotli/deflate features are there for Reddit only).
pub fn general_transport(b: laravel::http::client::reqwest::ClientBuilder) -> laravel::http::client::reqwest::ClientBuilder {
    b.tls_backend_rustls().no_gzip().no_brotli().no_deflate()
}

/// Reddit (fix round, 6 Dec): its edge answers the Rust bot, and never the Node bot, a 403 block
/// page in short clusters. The Node bot's fetch (undici, `node:24-alpine`) spoke TLS through
/// OpenSSL and offered ALPN `http/1.1` only; reqwest spoke rustls and offered `h2`. So OpenSSL
/// (`native-tls`) and HTTP/1.1 here, and undici's request headers in [`NODE_FETCH_HEADERS`].
pub fn reddit_transport(b: laravel::http::client::reqwest::ClientBuilder) -> laravel::http::client::reqwest::ClientBuilder {
    b.tls_backend_native().http1_only()
}

/// What undici's fetch added to the Node bot's Reddit requests, in its order (captured from
/// `node:24-alpine` on 6 Dec: `host`, `connection`, the caller's `User-Agent`, then these).
pub const NODE_FETCH_HEADERS: [(&str, &str); 4] = [("accept", "*/*"), ("accept-language", "*"), ("sec-fetch-mode", "cors"), ("accept-encoding", "br, gzip, deflate")];

/// Reddit's hosts (the listings, the embeds, the threads, the old feeds).
#[must_use]
pub fn is_reddit(url: &str) -> bool {
    let host = url.split("://").nth(1).unwrap_or("").split(['/', '?', ':']).next().unwrap_or("");
    host == "reddit.com" || host.ends_with(".reddit.com")
}

impl Live {
    #[must_use]
    pub fn new() -> Self {
        // the callers time each attempt on the bot's clock; this is only a backstop
        let backstop = std::time::Duration::from_secs(60);
        Self {
            client: Client::new().timeout(backstop).configure_transport(general_transport),
            reddit: Client::new().timeout(backstop).configure_transport(reddit_transport),
        }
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
        let reddit = is_reddit(&request.url);
        // undici's order: host, connection, then the caller's (hyper would put host last)
        let host = request.url.split("://").nth(1).unwrap_or("").split(['/', '?']).next().unwrap_or("").to_owned();
        let mut pending = if reddit { self.reddit.request(method, request.url) } else { self.client.request(method, request.url) };
        if reddit {
            pending = pending.header("host", host).header("connection", "keep-alive");
        }
        for (name, value) in &request.headers {
            pending = pending.header(name, value);
        }
        if reddit {
            for (name, value) in NODE_FETCH_HEADERS {
                if !request.headers.iter().any(|(n, _)| n.eq_ignore_ascii_case(name)) {
                    pending = pending.header(name, value);
                }
            }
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

// ---------------------------------------------------------------- WebSockets (WP8a: Edge TTS)

/// One WebSocket message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WsMessage {
    Text(String),
    Binary(Vec<u8>),
}

/// An open WebSocket (one Edge synthesis). Dropping it closes it.
#[async_trait]
pub trait WebSocket: Send {
    /// Send one message.
    async fn send(&mut self, message: WsMessage) -> Result<(), NetworkError>;
    /// The next message; `None` once the socket has closed cleanly, an error when it broke or was
    /// closed by the other side with a code (Edge refuses a changed protocol with 1007).
    async fn next(&mut self) -> Option<Result<WsMessage, NetworkError>>;
}

/// Opens WebSockets: the one boundary for them, as [`Outbound`] is for HTTP. Tests swap in a fake.
#[async_trait]
pub trait WebSockets: Send + Sync {
    /// Connect to `url` with these handshake headers (no timeout of its own: the caller's clock).
    async fn connect(&self, url: &str, headers: &[(String, String)]) -> Result<Box<dyn WebSocket>, NetworkError>;
}

/// Production: tokio-tungstenite over rustls (webpki roots).
#[derive(Clone, Debug, Default)]
pub struct LiveWebSockets;

struct LiveSocket(tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>);

#[async_trait]
impl WebSockets for LiveWebSockets {
    async fn connect(&self, url: &str, headers: &[(String, String)]) -> Result<Box<dyn WebSocket>, NetworkError> {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
        let fail = |e: &dyn std::fmt::Display| NetworkError(e.to_string());
        let mut request = url.into_client_request().map_err(|e| fail(&e))?;
        for (name, value) in headers {
            let name = tokio_tungstenite::tungstenite::http::HeaderName::from_bytes(name.as_bytes()).map_err(|e| fail(&e))?;
            let value = tokio_tungstenite::tungstenite::http::HeaderValue::from_str(value).map_err(|e| fail(&e))?;
            request.headers_mut().insert(name, value);
        }
        let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
        // ring without the post-quantum key exchange (deprecated for that alone): Edge doesn't need it
        #[allow(deprecated)]
        let provider = rustls::crypto::ring::default_provider();
        let tls = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
            .with_safe_default_protocol_versions()
            .map_err(|e| fail(&e))?
            .with_root_certificates(roots)
            .with_no_client_auth();
        let connector = tokio_tungstenite::Connector::Rustls(Arc::new(tls));
        let (stream, _) = tokio_tungstenite::connect_async_tls_with_config(request, None, false, Some(connector))
            .await
            .map_err(|e| fail(&e))?;
        Ok(Box::new(LiveSocket(stream)))
    }
}

#[async_trait]
impl WebSocket for LiveSocket {
    async fn send(&mut self, message: WsMessage) -> Result<(), NetworkError> {
        use futures_util::SinkExt as _;
        use tokio_tungstenite::tungstenite::Message;
        let m = match message {
            WsMessage::Text(t) => Message::text(t),
            WsMessage::Binary(b) => Message::binary(b),
        };
        self.0.send(m).await.map_err(|e| NetworkError(e.to_string()))
    }

    async fn next(&mut self) -> Option<Result<WsMessage, NetworkError>> {
        use futures_util::StreamExt as _;
        use tokio_tungstenite::tungstenite::Message;
        loop {
            return match self.0.next().await? {
                Err(e) => Some(Err(NetworkError(e.to_string()))),
                Ok(Message::Text(t)) => Some(Ok(WsMessage::Text(t.as_str().to_owned()))),
                Ok(Message::Binary(b)) => Some(Ok(WsMessage::Binary(b.to_vec()))),
                Ok(Message::Close(frame)) => match frame {
                    Some(f) if u16::from(f.code) != 1000 => Some(Err(NetworkError(format!("the socket closed with {}", u16::from(f.code))))),
                    _ => None,
                },
                Ok(_) => continue,
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::is_reddit;

    #[test]
    fn only_reddit_goes_through_the_reddit_client() {
        for url in ["https://www.reddit.com/r/wow/hot/.embed?limit=25", "https://reddit.com/r/wow", "https://old.reddit.com/x", "https://www.reddit.com:443/r"] {
            assert!(is_reddit(url), "{url}");
        }
        for url in ["https://discord.com/api/v10/x", "https://notreddit.com/r", "https://www.reddit.com.evil.example/r", "https://example.com/?u=https://www.reddit.com/"] {
            assert!(!is_reddit(url), "{url}");
        }
    }
}
