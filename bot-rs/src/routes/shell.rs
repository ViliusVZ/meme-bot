//! The HTTP shell of `app.ts`, as Fastify answered: its content types, its 404 (for every unknown
//! route and wrong method), the 1 MiB body limit read before anything else, the constant-time
//! bearer check, and the route boundary (a failure answers 500 `{ error }` and is reported when it's
//! ours). WP3 and WP7 build their routes from these.

use laravel::axum::body::Body;
use laravel::http::{Middleware, Next, Request, Response, StatusCode, header};
use laravel::routing::Router;
use serde_json::{Value, json};

use crate::alerts::{Alerts, Problem};

/// Request bodies above this are refused (Fastify's default, which app.ts kept).
pub const BODY_LIMIT: usize = 1024 * 1024;

/// What a body over the limit answers (500 `{ error }`, as Fastify's error handler printed it).
pub const TOO_LARGE: &str = "FastifyError [FST_ERR_CTP_BODY_TOO_LARGE]: Request body is too large";

fn respond(status: u16, content_type: &str, body: impl Into<Body>) -> Response {
    let response = laravel::axum::http::Response::builder()
        .status(StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR))
        .header(header::CONTENT_TYPE, content_type)
        .body(body.into())
        .unwrap_or_default();
    Response::new(response)
}

/// A JSON answer (`application/json; charset=utf-8`), the text `JSON.stringify` writes.
pub fn json_response(body: &Value, status: u16) -> Response {
    respond(status, "application/json; charset=utf-8", crate::json::json_text(body))
}

/// A text answer (`text/plain; charset=utf-8`).
pub fn text_response(body: &str, status: u16) -> Response {
    respond(status, "text/plain; charset=utf-8", body.to_owned())
}

/// A wrong token: 401 "nope".
pub fn nope() -> Response {
    text_response("nope", 401)
}

/// Fastify's 404, word for word (`url` with its query).
pub fn not_found(method: &str, url: &str) -> Response {
    json_response(&json!({ "message": format!("Route {method}:{url} not found"), "error": "Not Found", "statusCode": 404 }), 404)
}

fn path_and_query(request: &Request) -> String {
    request.uri().path_and_query().map_or_else(|| request.path().to_owned(), |p| p.as_str().to_owned())
}

/// Constant-time bearer check (`authorized`): the header must be exactly `Bearer <secret>`.
#[must_use]
pub fn authorized(header: Option<&str>, secret: &str) -> bool {
    let want = format!("Bearer {secret}");
    let got = header.unwrap_or_default();
    if got.len() != want.len() {
        return false;
    }
    got.bytes().zip(want.bytes()).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
}

/// Why a route failed, and how it answers.
#[derive(Debug)]
pub enum RouteError {
    /// The request didn't get as far as our code (too large, unreadable): 500, not reported.
    NotOurs(String),
    /// The body isn't what the route takes: 400 `{ error }`, not reported.
    BadRequest(String),
    /// Ours: 500 `{ error }`, reported to the owner.
    Ours(Problem),
}

impl<E: Into<Problem>> From<E> for RouteError {
    fn from(e: E) -> Self {
        Self::Ours(e.into())
    }
}

/// The request's body as text, within [`BODY_LIMIT`] (read before the token is looked at, as
/// Fastify read bodies before its handlers).
///
/// # Errors
///
/// Too large or unreadable: [`RouteError::NotOurs`].
pub async fn body_text(request: Request) -> Result<(laravel::axum::http::request::Parts, String), RouteError> {
    let (parts, body) = request.into_http().into_parts();
    let bytes = laravel::axum::body::to_bytes(body, BODY_LIMIT).await.map_err(|_| RouteError::NotOurs(TOO_LARGE.to_owned()))?;
    Ok((parts, String::from_utf8_lossy(&bytes).into_owned()))
}

/// [`body_text`] for a handler that takes the raw request (`axum::extract::Request`): the
/// framework's `Request` parses a JSON body before the handler runs and answers its own 400 for
/// one that isn't JSON, where app.ts's routes answered for it (/interactions: a reported 500;
/// the admin routes: 400 `{ error }`).
///
/// # Errors
///
/// Too large or unreadable: [`RouteError::NotOurs`].
pub async fn raw_body_text(request: laravel::axum::extract::Request) -> Result<(laravel::axum::http::request::Parts, String), RouteError> {
    let (parts, body) = request.into_parts();
    let bytes = laravel::axum::body::to_bytes(body, BODY_LIMIT).await.map_err(|_| RouteError::NotOurs(TOO_LARGE.to_owned()))?;
    Ok((parts, String::from_utf8_lossy(&bytes).into_owned()))
}

/// The route boundary: a handler's failure answers as app.ts's `route` did.
pub async fn boundary(method: &str, url: &str, result: Result<Response, RouteError>) -> Response {
    let error = match result {
        Ok(response) => return response,
        Err(RouteError::BadRequest(message)) => return json_response(&json!({ "error": message }), 400),
        Err(e) => e,
    };
    let (text, ours) = match error {
        RouteError::NotOurs(text) => (text, None),
        RouteError::Ours(problem) => (problem.detail().to_owned(), Some(problem)),
        RouteError::BadRequest(_) => unreachable!(),
    };
    tracing::info!("http error {method} {url} {text}");
    if let Some(problem) = ours
        && let Ok(alerts) = laravel::resolve::<Alerts>().await
    {
        alerts.report(&format!("{method} {}", url.split('?').next().unwrap_or(url)), &problem, &[]);
    }
    json_response(&json!({ "error": text }), 500)
}

/// Fastify's answers where the framework's differ: every unknown route, and a known one asked
/// with a method it doesn't take, answers Fastify's 404 (the framework: 405); a trailing slash is
/// another path (the framework serves `/health/` as `/health`); a body over the limit is the 500
/// `{ error }` Fastify's error handler gave (the framework: a 413 page). The limit itself is the
/// framework's `LimitBody`, set to [`BODY_LIMIT`] in app.rs, and [`body_text`] for bodies sent
/// without a length.
pub struct FastifyShape;

impl Middleware for FastifyShape {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let method = request.method().as_str().to_owned();
        let url = path_and_query(&request);
        if request.path().len() > 1 && request.path().ends_with('/') {
            return Ok(not_found(&method, &url));
        }
        let response = next.run(request).await;
        Ok(match response.status() {
            StatusCode::METHOD_NOT_ALLOWED => not_found(&method, &url),
            StatusCode::PAYLOAD_TOO_LARGE => {
                tracing::info!("http error {method} {url} {TOO_LARGE}");
                json_response(&json!({ "error": TOO_LARGE }), 500)
            }
            _ => response,
        })
    }
}

async fn fallback(request: Request) -> Response {
    not_found(request.method().as_str(), &path_and_query(&request))
}

pub fn routes(route: &mut Router) {
    route.fallback(fallback);
}
