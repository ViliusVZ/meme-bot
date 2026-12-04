//! WP6's routes. 🧠 The news's outside writer, on its own key (NEWS_WRITER_KEY): Discord game names
//! we don't know (spontaneous.rs). `GET /news/names` answers our games and the names waiting;
//! `POST /news/name` `{name, game, reason?}` places one, once (game: one of ours, or null: not one
//! of ours). No key configured: neither route is there. And 🧪 `POST /admin/ghostcall` (the test bot
//! only): one real call to `user`, and no series after it.

use laravel::axum::extract::Request as RawRequest;
use laravel::http::{Request, Response};
use laravel::routing::Router;
use serde_json::{Value, json};

use super::shell::{RouteError, authorized, boundary, json_response, nope, not_found, raw_body_text};
use crate::config::AppConfig;
use crate::spontaneous::{Placed, Spontaneous};

async fn names(request: Request) -> Response {
    let url = request.uri().to_string();
    let result = async {
        let config = laravel::resolve::<AppConfig>().await?;
        let Some(key) = &config.news_writer_key else { return Ok(not_found("GET", &url)) };
        let header = request.headers().get("authorization").and_then(|v| v.to_str().ok());
        if !authorized(header, key.expose()) {
            return Ok(nope());
        }
        let sp = laravel::resolve::<Spontaneous>().await?;
        Ok::<_, RouteError>(json_response(&sp.names_waiting().await?, 200))
    }
    .await;
    boundary("GET", &url, result).await
}

/// `{ name: string, game: string | null, reason?: string }`, or why not.
fn name_input(body: &str) -> Result<(String, Option<String>, Option<String>), String> {
    let v: Value = serde_json::from_str(body).map_err(|e| format!("ParseError: {e}"))?;
    let o = v.as_object().ok_or_else(|| "ParseError: Expected an object".to_owned())?;
    let name = o.get("name").and_then(Value::as_str).ok_or_else(|| "ParseError: name: Expected string".to_owned())?;
    let game = match o.get("game") {
        Some(Value::Null) => None,
        Some(Value::String(g)) => Some(g.clone()),
        _ => return Err("ParseError: game: Expected string | null".into()),
    };
    let reason = match o.get("reason") {
        None => None,
        Some(Value::String(r)) => Some(r.clone()),
        Some(_) => return Err("ParseError: reason: Expected string".into()),
    };
    Ok((name.to_owned(), game, reason))
}

async fn name(request: RawRequest) -> Response {
    let url = request.uri().to_string();
    let result = async {
        let (parts, body) = raw_body_text(request).await?;
        let config = laravel::resolve::<AppConfig>().await?;
        let Some(key) = &config.news_writer_key else { return Ok(not_found("POST", &url)) };
        let header = parts.headers.get("authorization").and_then(|v| v.to_str().ok());
        if !authorized(header, key.expose()) {
            return Ok(nope());
        }
        let (name, game, reason) = name_input(&body).map_err(RouteError::BadRequest)?;
        let sp = laravel::resolve::<Spontaneous>().await?;
        let placed = crate::config::spawn(async move { sp.place(&name, game.as_deref(), reason.as_deref()).await })
            .await
            .map_err(|e| RouteError::Ours(crate::alerts::Problem::error(crate::jobs::panic_text(e))))??;
        Ok(match placed {
            Placed::Ok { name, game } => json_response(&json!({ "ok": true, "name": name, "game": game }), 200),
            Placed::Refused { status, error } => json_response(&json!({ "error": error }), status),
        })
    }
    .await;
    boundary("POST", &url, result).await
}

async fn ghost_call(request: RawRequest) -> Response {
    super::admin::with_token(request, super::admin::admin_secret, async |input| {
        let config = laravel::resolve::<AppConfig>().await?;
        let Some(user) = input.user.filter(|u| !u.is_empty() && config.app_name.starts_with("meme-bot-dev")) else {
            return Ok(json_response(&json!({ "error": "test bot only, with a user" }), 403));
        };
        let gn = laravel::resolve::<crate::gamenight::GameNight>().await?;
        let hooks = gn.ports().hooks.clone();
        let r = hooks.test_call(&gn, &user, input.channel.as_deref()).await.map_err(crate::alerts::Problem::from)?;
        Ok(super::admin::answer(Some(r)))
    })
    .await
}

pub fn routes(route: &mut Router) {
    use laravel::http::middleware::Timeout;
    route.get("/news/names", names);
    route.post("/news/name", name);
    route.post("/admin/ghostcall", ghost_call).middleware(Timeout::none());
}
