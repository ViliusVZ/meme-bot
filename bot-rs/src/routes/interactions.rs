//! `POST /interactions` (app.ts): Discord's signature is checked on the exact bytes, then the tap is
//! handled within Discord's 3 seconds. A tap is a boundary: whatever its handler lets through is
//! reported, and the tapper gets a private apology instead of Discord's "This interaction failed".

use std::sync::{Arc, OnceLock};

use ed25519_dalek::VerifyingKey;
use laravel::axum::extract::Request as RawRequest;
use laravel::http::Response;
use laravel::routing::Router;
use serde_json::{Value, json};

use super::shell::{RouteError, raw_body_text, boundary, json_response, text_response};
use crate::alerts::{Alerts, Problem};
use crate::clock::Clock;
use crate::config::AppConfig;
use crate::discord::EPHEMERAL;
use crate::interactions::{APOLOGY, Interactions};
use crate::metrics::{Metrics, TAP_TIME, TAPS};
use crate::verify::{SignatureUnreadable, import_public_key, verify_signature};

/// The public key, imported on the first signed request, then kept (a key that can't be read stays
/// unreadable).
#[derive(Default)]
pub struct PublicKey(OnceLock<Result<VerifyingKey, SignatureUnreadable>>);

impl PublicKey {
    fn get(&self, hex: &str) -> Result<VerifyingKey, SignatureUnreadable> {
        self.0.get_or_init(|| import_public_key(hex)).clone()
    }
}

/// `String(x)` for what the log line shows (`type ${raw.type}`).
fn js_shown(v: Option<&Value>) -> String {
    match v {
        None => "undefined".into(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) => "null".into(),
        Some(v) => v.to_string(),
    }
}

async fn tap(request: RawRequest) -> Response {
    let url = request.uri().to_string();
    let result = async {
        let (parts, body) = raw_body_text(request).await?;
        let config = laravel::resolve::<AppConfig>().await?;
        let key = laravel::resolve::<PublicKey>().await?;
        // Discord's signature covers the exact bytes, so the raw text is what's checked (and then parsed)
        let header = |name: &str| parts.headers.get(name).and_then(|v| v.to_str().ok());
        let ok = verify_signature(header("x-signature-ed25519"), header("x-signature-timestamp"), body.as_bytes(), || key.get(&config.discord_public_key))
            .map_err(|e| RouteError::Ours(Problem::text(e.detail)))?;
        if !ok {
            return Ok(text_response("bad signature", 401));
        }
        let i: Value = serde_json::from_str(&body).map_err(|e| RouteError::Ours(Problem::text(format!("SyntaxError: {e}"))))?;
        let interactions: Arc<Interactions> = laravel::resolve::<Interactions>().await?.into();
        let alerts = laravel::resolve::<Alerts>().await?;
        let metrics = laravel::resolve::<Metrics>().await?;
        let clock = laravel::resolve::<Clock>().await?;
        // a request runs to the end even when the caller hangs up: a tap's timing line and its 3 s
        // alert are for exactly the slow ones
        crate::config::spawn(async move { answer(&interactions, &alerts, &metrics, &clock, &i).await })
            .await
            .map_err(|e| RouteError::Ours(Problem::error(crate::jobs::panic_text(e))))
    }
    .await;
    boundary("POST", &url, result).await
}

async fn answer(interactions: &Arc<Interactions>, alerts: &Alerts, metrics: &Metrics, clock: &Clock, i: &Value) -> Response {
    let data = i.get("data");
    let what = match data.and_then(|d| d.get("custom_id")).filter(|v| !v.is_null()) {
        Some(cid) => js_shown(Some(cid)),
        None => match data.and_then(|d| d.get("name")).and_then(Value::as_str).filter(|n| !n.is_empty()) {
            Some(name) => format!("/{name}"),
            None => format!("type {}", js_shown(i.get("type"))),
        },
    };
    let user = i.get("member").and_then(|m| m.get("user")).filter(|u| !u.is_null()).or_else(|| i.get("user").filter(|u| !u.is_null()));
    let who = js_shown(user.and_then(|u| u.get("username")));
    let t0 = clock.now_ms();
    match interactions.handle(i).await {
        Ok(out) => {
            let ms = clock.now_ms() - t0;
            // every tap/command with its handling time, who and where, slow ones flagged
            let message = i.get("message").filter(|m| !m.is_null() && *m != &json!(false));
            let flags = message.and_then(|m| m.get("flags")).and_then(Value::as_f64).unwrap_or(0.0) as i64 as u64;
            let place = if flags & EPHEMERAL != 0 {
                "panel"
            } else if message.is_some() {
                "public"
            } else {
                ""
            };
            tracing::info!("{} {ms} ms {what} {who} {place}", if ms > 1500 { "slow interaction" } else { "interaction" });
            metrics.count(TAPS, &[("outcome", "ok")]);
            metrics.time(TAP_TIME, std::time::Duration::from_millis(ms.max(0) as u64), &[]);
            // past 3 s Discord has already shown them "This interaction failed"
            if ms > 3000 {
                alerts.report(&format!("a tap ({what})"), &Problem::text(format!("took {ms} ms, past Discord's 3-second limit, so {who} saw \"This interaction failed\"")), &[]);
            }
            json_response(&out, 200)
        }
        Err(e) => {
            // a private apology beats Discord's generic "This interaction failed"
            metrics.count(TAPS, &[("outcome", "failed")]);
            alerts.failed(&format!("a tap ({what})"), &e, &[who]);
            json_response(&json!({ "type": 4, "data": { "content": APOLOGY, "flags": EPHEMERAL } }), 200)
        }
    }
}

pub fn routes(route: &mut Router) {
    route.post("/interactions", tap);
}
