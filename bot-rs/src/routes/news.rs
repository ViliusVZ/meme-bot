//! The news routes of `app.ts` (WP7): the outside writer's `GET /news/queue` and
//! `POST /news/article` (behind NEWS_WRITER_KEY; no key configured: neither route is there), and
//! `POST /admin/news` (a run now, a backtest, its sheet, or the test bot's downtime stand-ins).

use std::sync::Arc;

use laravel::axum::body::Body;
use laravel::http::{Request, Response, StatusCode, header};
use laravel::routing::Router;
use serde_json::{Value, json};

use super::shell::{RouteError, authorized, body_text, boundary, json_response, nope, not_found};
use crate::config::AppConfig;
use crate::downtime::{Downtime, ReplayInput};
use crate::news::{ArticleInput, News, NewsError};

fn path_and_query(parts: &laravel::axum::http::request::Parts) -> String {
    parts.uri.path_and_query().map_or_else(|| parts.uri.path().to_owned(), |p| p.as_str().to_owned())
}

fn is_day(day: &str) -> bool {
    let b = day.as_bytes();
    b.len() == 10 && b[4] == b'-' && b[7] == b'-' && b.iter().enumerate().all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
}

/// A refusal answers its status with `{ error }`; the database's failure is the boundary's.
fn answered(result: Result<Value, NewsError>) -> Result<Response, RouteError> {
    match result {
        Ok(v) => Ok(json_response(&v, 200)),
        Err(NewsError::Refused { status, reason }) => Ok(json_response(&json!({ "error": reason }), status)),
        Err(NewsError::Db(e)) => Err(e.into()),
    }
}

fn authorization(parts: &laravel::axum::http::request::Parts) -> Option<String> {
    parts.headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).map(str::to_owned)
}

/// `?day=` of a URL (`URLSearchParams.get`: the first, percent-decoded).
fn day_param(parts: &laravel::axum::http::request::Parts) -> Option<String> {
    let query = parts.uri.query()?;
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        (k == "day").then(|| percent_decode(&v.replace('+', " ")))
    })
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(n) = u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("zz"), 16)
        {
            out.push(n);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

async fn queue(request: Request) -> Response {
    let url = request.uri().path_and_query().map_or_else(|| request.path().to_owned(), |p| p.as_str().to_owned());
    let result = async {
        let (parts, _) = request.into_http().into_parts();
        let config = laravel::resolve::<AppConfig>().await?;
        let Some(key) = &config.news_writer_key else { return Ok(not_found("GET", &path_and_query(&parts))) };
        if !authorized(authorization(&parts).as_deref(), key.expose()) {
            return Ok(nope());
        }
        let day = day_param(&parts);
        if let Some(d) = &day
            && !is_day(d)
        {
            return Ok(json_response(&json!({ "error": "day: YYYY-MM-DD" }), 400));
        }
        let news = laravel::resolve::<News>().await?;
        answered(news.queue(day.as_deref()).await)
    }
    .await;
    boundary("GET", &url, result).await
}

async fn article(request: Request) -> Response {
    let url = request.uri().path_and_query().map_or_else(|| request.path().to_owned(), |p| p.as_str().to_owned());
    let result = async {
        let (parts, body) = body_text(request).await?;
        let config = laravel::resolve::<AppConfig>().await?;
        let Some(key) = &config.news_writer_key else { return Ok(not_found("POST", &path_and_query(&parts))) };
        if !authorized(authorization(&parts).as_deref(), key.expose()) {
            return Ok(nope());
        }
        let value: Value = serde_json::from_str(&body).map_err(|e| RouteError::BadRequest(e.to_string()))?;
        let input = ArticleInput::decode(&value).map_err(RouteError::BadRequest)?;
        if let Some(d) = &input.day
            && !is_day(d)
        {
            return Ok(json_response(&json!({ "error": "day: YYYY-MM-DD" }), 400));
        }
        let news = laravel::resolve::<News>().await?;
        answered(news.article_for(&input).await)
    }
    .await;
    boundary("POST", &url, result).await
}

/// What /admin/news reads of the admin routes' input.
enum Backtest {
    Sheet,
    Other,
    Days(Option<f64>),
}

fn admin_input(body: &str) -> Result<(Option<Backtest>, Option<ReplayInput>), RouteError> {
    if body.is_empty() {
        return Ok((None, None));
    }
    let value: Value = serde_json::from_str(body).map_err(|e| RouteError::BadRequest(e.to_string()))?;
    let obj = value.as_object().ok_or_else(|| RouteError::BadRequest("Expected an object".into()))?;
    let backtest = match obj.get("backtest") {
        None => None,
        Some(Value::String(s)) if s == "sheet" => Some(Backtest::Sheet),
        Some(Value::String(_)) => Some(Backtest::Other),
        Some(Value::Object(o)) => match o.get("days") {
            None => Some(Backtest::Days(None)),
            Some(Value::Number(n)) => Some(Backtest::Days(n.as_f64())),
            Some(_) => return Err(RouteError::BadRequest("backtest.days: Expected number".into())),
        },
        Some(_) => return Err(RouteError::BadRequest("backtest: Expected string or object".into())),
    };
    let downtime = match obj.get("downtime") {
        None => None,
        Some(v) => Some(serde_json::from_value::<ReplayInput>(v.clone()).map_err(|e| RouteError::BadRequest(format!("downtime: {e}")))?),
    };
    Ok((backtest, downtime))
}

fn markdown(text: &str) -> Response {
    let response = laravel::axum::http::Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/markdown; charset=utf-8")
        .body(Body::from(text.to_owned()))
        .unwrap_or_default();
    Response::new(response)
}

async fn admin_news(request: Request) -> Response {
    let url = request.uri().path_and_query().map_or_else(|| request.path().to_owned(), |p| p.as_str().to_owned());
    let result = async {
        let (parts, body) = body_text(request).await?;
        let config = laravel::resolve::<AppConfig>().await?;
        if !authorized(authorization(&parts).as_deref(), config.admin_secret.expose()) {
            return Ok(nope());
        }
        let (backtest, downtime) = admin_input(&body)?;
        if let Some(input) = downtime {
            let downtime = laravel::resolve::<Downtime>().await?;
            return Ok(match downtime.replay(&input).await? {
                None => json_response(&json!({ "error": "no downtime replay here (NEWS_BACKTEST_POST is the test bot's)" }), 404),
                Some(r) => json_response(&r.to_json(), 200),
            });
        }
        let news: Arc<News> = laravel::resolve::<News>().await?.into();
        match backtest {
            Some(Backtest::Sheet) => Ok(match news.sheet().await? {
                None => json_response(&json!({ "sheet": null }), 200),
                Some(sheet) => markdown(&sheet),
            }),
            Some(Backtest::Other) => Ok(json_response(&news.start_backtest(None), 200)),
            Some(Backtest::Days(days)) => Ok(json_response(&news.start_backtest(days), 200)),
            None => Ok(json_response(&Value::Object(news.run(None).await?), 200)),
        }
    }
    .await;
    boundary("POST", &url, result).await
}

/// `/admin/news` runs as long as its work does (a news run, a backtest), as under Fastify, which had
/// no time limit on a handler; the framework's default would answer 503 after 30 s.
pub fn routes(route: &mut Router) {
    use laravel::http::middleware::Timeout;
    route.get("/news/queue", queue);
    route.post("/news/article", article);
    route.post("/admin/news", admin_news).middleware(Timeout::none());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_and_percent() {
        assert!(is_day("2026-11-12"));
        assert!(!is_day("2026-1-12"));
        assert_eq!(percent_decode("2026%2D11"), "2026-11");
    }
}
