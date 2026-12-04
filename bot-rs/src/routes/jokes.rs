//! 🌅 The news's outside writer, on its own key (NEWS_WRITER_KEY): the morning joke's stock.
//! `GET /jokes/stock` answers how many are in stock, the target and the latest jokes; `POST /jokes`
//! `{text, lang, theme, form}` adds one (400: its shape or length, 409: a repeat). No key
//! configured: neither route is there.

use laravel::axum::extract::Request as RawRequest;
use laravel::http::{Request, Response};
use laravel::routing::Router;
use serde_json::json;

use super::shell::{RouteError, authorized, raw_body_text, boundary, json_response, nope, not_found};
use crate::config::AppConfig;
use crate::jokes::{Added, JokeInput, Jokes};

async fn stock(request: Request) -> Response {
    let url = request.uri().to_string();
    let result = async {
        let config = laravel::resolve::<AppConfig>().await?;
        let Some(key) = &config.news_writer_key else { return Ok(not_found("GET", &url)) };
        let header = request.headers().get("authorization").and_then(|v| v.to_str().ok());
        if !authorized(header, key.expose()) {
            return Ok(nope());
        }
        let jokes = laravel::resolve::<Jokes>().await?;
        Ok::<_, RouteError>(json_response(&jokes.stock().await?, 200))
    }
    .await;
    boundary("GET", &url, result).await
}

async fn add(request: RawRequest) -> Response {
    let url = request.uri().to_string();
    let result = async {
        let (parts, body) = raw_body_text(request).await?;
        let config = laravel::resolve::<AppConfig>().await?;
        let Some(key) = &config.news_writer_key else { return Ok(not_found("POST", &url)) };
        let header = parts.headers.get("authorization").and_then(|v| v.to_str().ok());
        if !authorized(header, key.expose()) {
            return Ok(nope());
        }
        let input: JokeInput = serde_json::from_str(&body).map_err(|e| RouteError::BadRequest(format!("ParseError: {e}")))?;
        let jokes = laravel::resolve::<Jokes>().await?;
        let added = crate::config::spawn(async move { jokes.add(&input).await })
            .await
            .map_err(|e| RouteError::Ours(crate::alerts::Problem::error(crate::jobs::panic_text(e))))??;
        Ok(match added {
            Added::Ok(id) => json_response(&json!({ "ok": true, "id": id }), 200),
            Added::Refused(status, error) => json_response(&json!({ "error": error }), status),
        })
    }
    .await;
    boundary("POST", &url, result).await
}

pub fn routes(route: &mut Router) {
    route.get("/jokes/stock", stock);
    route.post("/jokes", add);
}
