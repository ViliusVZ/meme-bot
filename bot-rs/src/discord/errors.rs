//! Discord's errors, told apart by status and code, with the Node bot's texts.

use serde_json::Value;

/// What a Discord call can fail with (`DiscordError` in `discord.ts`).
#[derive(Clone, Debug, PartialEq)]
pub enum DiscordError {
    /// Discord answered 404: the thing is gone (code: 10003 channel, 10008 message, 10065 voice
    /// state, 10070 event…).
    NotFound { method: String, path: String, code: Option<i64>, discord_message: String, text: String },
    /// Any other 4xx: permanent. `errors` is Discord's field tree.
    Rejected { method: String, path: String, status: u16, code: Option<i64>, discord_message: String, errors: Option<Value>, text: String },
    /// Gave up after the retries (network, timeout, 5xx, rate limit): a later attempt may work.
    Unavailable { method: String, path: String, last: String },
    /// A 2xx we couldn't read: final (the request went through).
    Unexpected { method: String, path: String, detail: String },
}

impl DiscordError {
    /// The error's tag, as the metrics and logs name it (`DiscordNotFound`…).
    #[must_use]
    pub fn tag(&self) -> &'static str {
        match self {
            Self::NotFound { .. } => "DiscordNotFound",
            Self::Rejected { .. } => "DiscordRejected",
            Self::Unavailable { .. } => "DiscordUnavailable",
            Self::Unexpected { .. } => "DiscordUnexpected",
        }
    }

    /// Discord's error code, when it gave one.
    #[must_use]
    pub fn code(&self) -> Option<i64> {
        match self {
            Self::NotFound { code, .. } | Self::Rejected { code, .. } => *code,
            _ => None,
        }
    }

    /// The HTTP status, for NotFound and Rejected.
    #[must_use]
    pub fn status(&self) -> Option<u16> {
        match self {
            Self::NotFound { .. } => Some(404),
            Self::Rejected { status, .. } => Some(*status),
            _ => None,
        }
    }

    #[must_use]
    pub fn is_not_found(&self) -> bool {
        matches!(self, Self::NotFound { .. })
    }

    /// `isFinished`: an event that's already over (404, or `INVALID_END_BY_STATUS` in the tree).
    #[must_use]
    pub fn is_finished(&self) -> bool {
        match self {
            Self::NotFound { .. } => true,
            Self::Rejected { errors, .. } => {
                crate::json::json_text(errors.as_ref().unwrap_or(&Value::Null)).contains("INVALID_END_BY_STATUS")
            }
            _ => false,
        }
    }

    /// `String(error)` in Node: `"{tag}: {message}"`.
    #[must_use]
    pub fn to_js_string(&self) -> String {
        format!("{}: {self}", self.tag())
    }
}

impl std::fmt::Display for DiscordError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound { method, path, text, .. } => write!(f, "{method} {path} -> 404 {text}"),
            Self::Rejected { method, path, status, text, .. } => write!(f, "{method} {path} -> {status} {text}"),
            Self::Unavailable { method, path, last } => write!(f, "{method} {path} -> gave up: {last}"),
            Self::Unexpected { method, path, detail } => write!(f, "{method} {path} -> unexpected answer: {detail}"),
        }
    }
}

impl std::error::Error for DiscordError {}

/// Discord's error body: `{message, code, errors}`, or the raw text as the message.
pub(crate) fn decode_error_body(text: &str) -> (String, Option<i64>, Option<Value>) {
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(body)) => {
            let message = match body.get("message") {
                Some(Value::String(m)) => Some(m.clone()),
                None => None,
                // a message that isn't a string fails the schema: the whole body is the message
                Some(_) => return (text.to_owned(), None, None),
            };
            let code = match body.get("code") {
                Some(Value::Number(n)) => n.as_i64(),
                None => None,
                Some(_) => return (text.to_owned(), None, None),
            };
            (message.unwrap_or_else(|| text.to_owned()), code, body.get("errors").cloned())
        }
        _ => (text.to_owned(), None, None),
    }
}
