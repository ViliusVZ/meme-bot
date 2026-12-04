//! `POST /admin/voicedrill` (app.ts), 🧪 on the test bot only: a night start or a latecomer, built
//! as the real moment builds it, said in a channel even with nobody there. Elsewhere it answers
//! 403 `{ error: "test bot only" }`. WP8's own admin route; WP3 brings the rest of `/admin/*`.

use laravel::http::Request;
use laravel::routing::Router;
use serde_json::{Value, json};

use super::shell::{RouteError, authorized, body_text, boundary, json_response, nope};
use crate::botvoice::{BotVoice, DrillKind};
use crate::config::AppConfig;

pub fn routes(route: &mut Router) {
    route.post("/admin/voicedrill", voicedrill);
}

/// A field that must be text when it's there (`Schema.optional(Text)`).
fn text(input: &Value, field: &str) -> Result<Option<String>, RouteError> {
    match input.get(field) {
        None => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(other) => Err(RouteError::BadRequest(format!("{field}: expected a string, got {other}"))),
    }
}

/// `mins`: a number or a string, read with `Number()` (whole minutes here).
fn mins(input: &Value) -> Result<i64, RouteError> {
    let n = match input.get("mins") {
        None => 12.0,
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(s)) => {
            let s = s.trim();
            if s.is_empty() { 0.0 } else { s.parse::<f64>().unwrap_or(f64::NAN) }
        }
        Some(other) => return Err(RouteError::BadRequest(format!("mins: expected a number or a string, got {other}"))),
    };
    Ok(if n.is_finite() { n as i64 } else { 0 })
}

async fn voicedrill(request: Request) -> laravel::http::Response {
    let url = request.uri().path_and_query().map_or_else(|| request.uri().path().to_owned(), |p| p.as_str().to_owned());
    let result = async {
        let (parts, body) = body_text(request).await?;
        let config = laravel::resolve::<AppConfig>().await?;
        let header = parts.headers.get("authorization").and_then(|h| h.to_str().ok());
        if !authorized(header, config.admin_secret.expose()) {
            return Ok(nope());
        }
        let input: Value = if body.is_empty() { json!({}) } else { serde_json::from_str(&body).map_err(|e| RouteError::BadRequest(e.to_string()))? };
        if !input.is_object() {
            return Err(RouteError::BadRequest(format!("expected an object, got {input}")));
        }
        let kind = text(&input, "kind")?;
        let channel = text(&input, "channel")?;
        let game = text(&input, "game")?;
        let user = text(&input, "user")?;
        let mins = mins(&input)?;
        if !config.app_name.starts_with("meme-bot-dev") {
            return Ok(json_response(&json!({ "error": "test bot only" }), 403));
        }
        let voice = laravel::resolve::<BotVoice>().await?;
        let kind = if kind.as_deref() == Some("late") { DrillKind::Late } else { DrillKind::Start };
        let channel = channel.unwrap_or_else(|| config.lobby_channel_id.clone());
        let queued = voice.drill(kind, &channel, game.as_deref().unwrap_or("World of Warcraft"), user.as_deref().unwrap_or(""), mins).await?;
        Ok::<_, RouteError>(json_response(&json!({ "queued": queued }), 200))
    }
    .await;
    boundary("POST", &url, result).await
}
