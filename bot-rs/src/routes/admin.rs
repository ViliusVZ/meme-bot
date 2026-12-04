//! The bearer routes of app.ts: `/ingest` (the meme fetcher), and the admin routes for
//! maintenance and the QA scripts: `/admin/discord`, `/admin/register`, `/admin/refresh-memes`,
//! `/admin/recap`, `/admin/mark-posted` and `/admin/gamenight`, whose actions are a registry
//! ([`AdminActions`]): each package adds its own, one line each, in app.rs.
//!
//! The body is read first (a body over the limit is answered before the token is looked at), then
//! the token, then the body's shape ([`Input`]: a field of the wrong type is a 400 with the
//! reason). The work runs to the end even when the caller hangs up.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use futures_util::future::BoxFuture;
use laravel::axum::body::Body;
use laravel::db;
use laravel::axum::extract::Request as RawRequest;
use laravel::http::Response;
use laravel::routing::Router;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::shell::{RouteError, authorized, raw_body_text, boundary, json_response, nope};
use crate::alerts::{Alerts, Problem};
use crate::clock::Clock;
use crate::config::{AppConfig, OverrideChange, js_number, with_overrides};
use crate::discord::DiscordApi;
use crate::hub::Hub;
use crate::interactions::Interactions;
use crate::jobs::Jobs;
use crate::jokes::Jokes;
use crate::memes::{Incoming, MemePosts, Memes, meme_from};
use crate::polls::Polls;
use crate::ui;

// ---------------------------------------------------------------- the body

/// A text or a number (`Schema.Union([Text, Number])`), read with `Number()` or `String()`.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum TextOrNum {
    Num(f64),
    Text(String),
}

impl TextOrNum {
    /// `Number(x)`.
    #[must_use]
    pub fn number(&self) -> f64 {
        match self {
            Self::Num(n) => *n,
            Self::Text(s) => js_number(s),
        }
    }

    /// `String(x)`.
    #[must_use]
    pub fn text(&self) -> String {
        match self {
            Self::Num(n) => crate::json::js_number_text(*n),
            Self::Text(s) => s.clone(),
        }
    }
}

/// `Number(x)` of an optional field (`Number(undefined)` is NaN).
#[must_use]
pub fn number(v: Option<&TextOrNum>) -> f64 {
    v.map_or(f64::NAN, TextOrNum::number)
}

/// `String(x)` of an optional field (`String(undefined)` is "undefined").
#[must_use]
pub fn shown(v: Option<&TextOrNum>) -> String {
    v.map_or_else(|| "undefined".to_owned(), TextOrNum::text)
}

/// The Lobby question's answer (`/admin/gamenight` lobby).
#[derive(Clone, Debug, Deserialize)]
pub struct LobbyAnswer {
    pub id: TextOrNum,
    pub user: String,
    pub what: String,
    #[serde(default)]
    pub game: Option<String>,
}

/// Someone moving (`/admin/gamenight` lobby; QA sends null for none).
#[derive(Clone, Debug, Deserialize)]
pub struct Change {
    pub user: String,
    pub from: Option<String>,
    pub to: Option<String>,
}

/// A news backtest: "sheet", or `{ days }`.
#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
pub enum Backtest {
    Text(String),
    Days {
        #[serde(default)]
        days: Option<f64>,
    },
}

/// What the admin and ingest routes read, every field optional (each action takes what it needs).
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Input {
    #[serde(default)]
    pub action: Option<String>,
    #[serde(default)]
    pub user: Option<String>,
    #[serde(default)]
    pub clicker: Option<String>,
    #[serde(default)]
    pub day: Option<String>,
    #[serde(default)]
    pub choice: Option<TextOrNum>,
    #[serde(default)]
    pub value: Option<String>,
    #[serde(default)]
    pub players: Option<String>,
    #[serde(default)]
    pub t: Option<TextOrNum>,
    #[serde(default)]
    pub offset: Option<TextOrNum>,
    #[serde(default)]
    pub mins: Option<TextOrNum>,
    #[serde(default)]
    pub within: Option<TextOrNum>,
    #[serde(default)]
    pub poll: Option<TextOrNum>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub recaps: Option<Value>,
    #[serde(default)]
    pub minute: Option<Value>,
    /// user → channel (null: not in voice), in the order sent
    #[serde(default)]
    pub track: Option<Seats>,
    #[serde(default)]
    pub r#where: Option<Seats>,
    #[serde(default)]
    pub answer: Option<LobbyAnswer>,
    #[serde(default)]
    pub change: Option<Change>,
    #[serde(default)]
    pub game: Option<String>,
    #[serde(default)]
    pub emoji: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
    /// "tap": the button pressed
    #[serde(default)]
    pub custom_id: Option<String>,
    /// "tap": where its message is
    #[serde(default)]
    pub channel: Option<String>,
    #[serde(default)]
    pub period: Option<String>,
    #[serde(default)]
    pub ids: Option<Vec<String>>,
    /// the meme fetcher's batch: passed on as it comes (its shape is the fetcher's)
    #[serde(default)]
    pub memes: Option<Vec<Value>>,
    #[serde(default)]
    pub post_daily: Option<Value>,
    #[serde(default)]
    pub backtest: Option<Backtest>,
    #[serde(default)]
    pub downtime: Option<Value>,
    #[serde(default)]
    pub method: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub body: Option<Value>,
}

/// JS truthiness of a JSON value.
#[must_use]
pub fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null | Value::Bool(false)) => false,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

/// Who is where: user → channel (none: not in voice), in the order sent.
pub type Seats = Vec<(String, Option<String>)>;

fn seats<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Seats>, D::Error> {
    let m: Option<Map<String, Value>> = Option::deserialize(d)?;
    m.map(|m| {
        m.into_iter()
            .map(|(k, v)| match v {
                Value::Null => Ok((k, None)),
                Value::String(s) => Ok((k, Some(s))),
                other => Err(serde::de::Error::custom(format!("{k}: expected string or null, got {other}"))),
            })
            .collect()
    })
    .transpose()
}

#[derive(Deserialize)]
struct SeatsOnly {
    #[serde(default, deserialize_with = "seats")]
    track: Option<Seats>,
    #[serde(default, deserialize_with = "seats", rename = "where")]
    r#where: Option<Seats>,
}

/// The body as the routes read it: none is `{}`; anything else must be an [`Input`].
///
/// # Errors
///
/// It isn't one: a 400 with the reason.
pub fn decode(body: &str) -> Result<Input, RouteError> {
    if body.is_empty() {
        return Ok(Input::default());
    }
    let bad = |e: serde_json::Error| RouteError::BadRequest(format!("ParseError: {e}"));
    let value: Value = serde_json::from_str(body).map_err(bad)?;
    // the seats keep the order they were sent in (a map would sort them)
    let seats: SeatsOnly = serde_json::from_value(value.clone()).map_err(bad)?;
    let mut rest = value;
    if let Some(o) = rest.as_object_mut() {
        o.remove("track");
        o.remove("where");
    }
    let mut input: Input = serde_json::from_value(rest).map_err(bad)?;
    input.track = seats.track;
    input.r#where = seats.r#where;
    Ok(input)
}

// ---------------------------------------------------------------- answers

/// An action's answer: its value as JSON, or nothing (204).
pub fn answer(value: Option<Value>) -> Response {
    match value {
        Some(v) => json_response(&v, 200),
        None => {
            let response = laravel::axum::http::Response::builder().status(204).body(Body::empty()).unwrap_or_default();
            Response::new(response)
        }
    }
}

/// Run quietly: nothing notifies anyone.
pub async fn quiet<F: Future>(work: F) -> F::Output {
    with_overrides(OverrideChange { quiet: Some(true), players: None }, work).await
}

/// Run quietly, with stand-in players when given (QA never touches real voice time).
pub async fn stand_ins<F: Future>(players: Option<&str>, work: F) -> F::Output {
    let players = players.map(|p| p.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect());
    with_overrides(OverrideChange { quiet: Some(true), players }, work).await
}

async fn resolve<T: Send + Sync + 'static + ?Sized>() -> Result<Arc<T>, RouteError> {
    Ok(laravel::resolve::<T>().await?.into())
}

/// A route that takes a bearer token (the secret from the configuration; none: 404) and a body.
pub(crate) async fn with_token<F, Fut>(request: RawRequest, secret: fn(&AppConfig) -> Option<String>, handler: F) -> Response
where
    F: FnOnce(Input) -> Fut + Send + 'static,
    Fut: Future<Output = Result<Response, RouteError>> + Send + 'static,
{
    let method = request.method().as_str().to_owned();
    // the path and query, as Fastify's request.url (behind Caddy: never a scheme or host)
    let url = request.uri().path_and_query().map_or_else(|| request.uri().path().to_owned(), |p| p.as_str().to_owned());
    let result = async {
        let (parts, body) = raw_body_text(request).await?;
        let config = resolve::<AppConfig>().await?;
        let Some(secret) = secret(&config) else {
            return Ok(super::shell::not_found(&method, &url));
        };
        let header = parts.headers.get("authorization").and_then(|v| v.to_str().ok());
        if !authorized(header, &secret) {
            return Ok(nope());
        }
        let input = decode(&body)?;
        crate::config::spawn(handler(input)).await.map_err(|e| RouteError::Ours(Problem::error(crate::jobs::panic_text(e))))?
    }
    .await;
    boundary(&method, &url, result).await
}

pub(crate) fn admin_secret(c: &AppConfig) -> Option<String> {
    Some(c.admin_secret.expose().to_owned())
}

fn ingest_secret(c: &AppConfig) -> Option<String> {
    Some(c.ingest_secret.expose().to_owned())
}

// ---------------------------------------------------------------- the actions of /admin/gamenight

pub type AdminAction = Arc<dyn Fn(Input) -> BoxFuture<'static, Result<Response, RouteError>> + Send + Sync>;

/// The actions of `/admin/gamenight`, by name.
#[derive(Default)]
pub struct AdminActions {
    actions: RwLock<HashMap<String, AdminAction>>,
}

impl AdminActions {
    /// Answer this action.
    pub fn on<F, Fut>(&self, name: &str, f: F) -> &Self
    where
        F: Fn(Input) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Response, RouteError>> + Send + 'static,
    {
        let f: AdminAction = Arc::new(move |input| Box::pin(f(input)));
        self.actions.write().unwrap_or_else(std::sync::PoisonError::into_inner).insert(name.to_owned(), f);
        self
    }

    fn get(&self, name: &str) -> Option<AdminAction> {
        self.actions.read().unwrap_or_else(std::sync::PoisonError::into_inner).get(name).cloned()
    }

    /// This package's actions.
    pub fn wp3(&self) -> &Self {
        self.on("tick", async |_| {
            let jobs = resolve::<Jobs>().await?;
            Ok(answer(Some(Value::Object(quiet(jobs.minute()).await))))
        })
        // 🌅 the morning joke's check, as if it were `t` (unix s): QA without waiting for 09:00
        .on("joke", async |input| {
            let jokes = resolve::<Jokes>().await?;
            let t = number(input.t.as_ref()) * 1000.0;
            if !t.is_finite() {
                return Err(RouteError::Ours(Problem::text("RangeError: Invalid time value")));
            }
            Ok(answer(Some(jokes.post_at(t as i64).await?)))
        })
        // 👆 a button press as Discord would send it (QA on the test bot): the same handler, and an
        // "update the message" answer applied to the message, as Discord applies it
        .on("tap", async |input| {
            let config = resolve::<AppConfig>().await?;
            let interactions = resolve::<Interactions>().await?;
            let discord = resolve::<dyn DiscordApi>().await?;
            let mut raw = json!({
                "type": 3,
                "id": "qa",
                "token": "qa",
                "application_id": config.discord_app_id,
                "guild_id": config.guild_id,
                "member": { "user": { "id": input.user, "username": "qa" } },
                "message": { "id": input.message, "flags": 0 },
                "data": { "custom_id": input.custom_id, "component_type": 2 },
            });
            // (a field that wasn't given isn't there, as JSON drops undefined)
            if let Some(c) = &input.channel {
                raw["channel_id"] = json!(c);
            }
            for (path, given) in [("/member/user/id", input.user.is_some()), ("/message/id", input.message.is_some()), ("/data/custom_id", input.custom_id.is_some())] {
                if !given {
                    let (parent, key) = path.rsplit_once('/').unwrap_or_default();
                    if let Some(o) = raw.pointer_mut(parent).and_then(Value::as_object_mut) {
                        o.remove(key);
                    }
                }
            }
            let r = interactions.handle(&raw).await?;
            if r.get("type") == Some(&json!(7))
                && let (Some(data), Some(channel), Some(message)) = (r.get("data").filter(|d| d.is_object()), &input.channel, &input.message)
                && !channel.is_empty()
                && !message.is_empty()
            {
                discord.edit_message(channel, message, data.clone()).await?;
            }
            Ok(answer(Some(r)))
        })
        .on("poll-vote", async |input| {
            let polls = resolve::<Polls>().await?;
            quiet(async {
                let id = poll_number(input.poll.as_ref())?;
                let r = polls.act(id, input.user.as_deref().unwrap_or("undefined"), &shown(input.choice.as_ref())).await?;
                polls.refresh(id, None).await?;
                Ok(answer(Some(r.to_json())))
            })
            .await
        })
        // 🚨 proves alert DMs arrive: to the owner, or to `user` (the test bot has no owner set)
        .on("alert-test", async |input| {
            let config = resolve::<AppConfig>().await?;
            let alerts = resolve::<Alerts>().await?;
            let to = input.user.clone().or_else(|| config.alert_user_id.clone()).filter(|t| !t.is_empty());
            Ok(answer(Some(match alerts.test(to.as_deref()).await? {
                crate::alerts::TestOutcome::Sent(to) => json!({ "sent": to }),
                crate::alerts::TestOutcome::Skipped(why) => json!({ "skipped": why }),
            })))
        })
        .on("poll-render", async |input| {
            let polls = resolve::<Polls>().await?;
            let id = poll_number(input.poll.as_ref())?;
            Ok(answer(Some(polls.render(id, input.user.as_deref(), None).await?)))
        })
        .on("hub", async |input| {
            // update the pinned panel in place (the given one, or ours that's already pinned); only
            // post and pin a new one when there's none
            let config = resolve::<AppConfig>().await?;
            let discord = resolve::<dyn DiscordApi>().await?;
            let hub = resolve::<Hub>().await?;
            let mut existing = input.message.clone().filter(|m| !m.is_empty());
            if existing.is_none() {
                let pins = discord.pins(&config.game_channel_id).await?;
                let list: Vec<Value> = match pins {
                    Value::Array(a) => a,
                    other => other.get("items").and_then(Value::as_array).map(|items| items.iter().map(|p| p.get("message").cloned().unwrap_or(Value::Null)).collect()).unwrap_or_default(),
                };
                existing = list
                    .iter()
                    .find(|m| {
                        m.pointer("/author/id").and_then(Value::as_str) == Some(config.discord_app_id.as_str())
                            && m.get("components").and_then(Value::as_array).is_some_and(|c| !c.is_empty())
                    })
                    .and_then(|m| m.get("id").and_then(Value::as_str))
                    .map(str::to_owned);
            }
            let panel = hub.hub_panel().await?;
            if let Some(existing) = existing {
                // Discord's whole answer, as before
                let path = format!("/channels/{}/messages/{existing}", config.game_channel_id);
                return Ok(answer(Some(discord.request("PATCH", &path, Some(panel)).await?)));
            }
            let msg = discord.create_message(&config.game_channel_id, panel).await?;
            discord.pin(&config.game_channel_id, &msg.id).await?;
            Ok(answer(Some(json!({ "hub": msg.id }))))
        })
    }
}

/// A poll's id as `Number(input.poll)` reads it.
fn poll_number(v: Option<&TextOrNum>) -> Result<i64, Problem> {
    let n = number(v);
    if n.fract() == 0.0 && n.abs() < 9e15 {
        Ok(n as i64)
    } else {
        Err(Problem::text(format!("DbError: invalid input syntax for type integer: \"{}\"", if n.is_nan() { "NaN".into() } else { shown(v) })))
    }
}

async fn gamenight(request: RawRequest) -> Response {
    with_token(request, admin_secret, async |input| {
        let actions = resolve::<AdminActions>().await?;
        let action = input.action.clone().unwrap_or_else(|| "undefined".into());
        match actions.get(&action) {
            Some(f) => f(input).await,
            None => Ok(json_response(&json!({ "error": "action?" }), 400)),
        }
    })
    .await
}

// ---------------------------------------------------------------- the other routes

/// The slash commands (`/admin/register`).
#[must_use]
pub fn commands() -> Value {
    json!([
        { "name": "meme", "description": "Summon a fresh top meme right now" },
        {
            "name": "top",
            "description": "The server's favourite memes",
            "options": [{
                "type": 3,
                "name": "period",
                "description": "Time range (default: this week)",
                "choices": [
                    { "name": "This week", "value": "week" },
                    { "name": "This month", "value": "month" },
                    { "name": "All time", "value": "all" },
                ],
            }],
        },
        { "name": "stats", "description": "Meme voting stats, streak and persona", "options": [{ "type": 6, "name": "user", "description": "Whose stats (default: yours)" }] },
        { "name": "hall-of-fame", "description": "The 10 greatest memes this server has ever voted on" },
        { "name": "playtoday", "description": "Start today's game-night poll right now (counts as your yes)" },
        { "name": "plan", "description": "Plan a game night for any day this week" },
        { "name": "snooze", "description": "Pause the daily game-night poll for 3 days, a week or a month" },
        { "name": "poll", "description": "Ask the trio a question and let democracy decide" },
        { "name": "games", "description": "See, add or remove games in the game-night list" },
        { "name": "room", "description": "Open a voice room for a game and bring everyone from the Lobby" },
        { "name": "gamestats", "description": "Voice time, calls and games played: this week, month, year or all time" },
        { "name": "help", "description": "How to use Klodas Vandamas" },
    ])
}

async fn ingest(request: RawRequest) -> Response {
    with_token(request, ingest_secret, async |input| {
        let memes = resolve::<Memes>().await?;
        let incoming: Vec<Incoming> = input
            .memes
            .unwrap_or_default()
            .into_iter()
            .map(serde_json::from_value)
            .collect::<Result<_, _>>()
            .map_err(|e| RouteError::Ours(Problem::text(format!("TypeError: {e}"))))?;
        let ingested = memes.ingest(&incoming).await?;
        let daily = if truthy(input.post_daily.as_ref()) { resolve::<MemePosts>().await?.post_daily().await? } else { Value::Null };
        Ok(json_response(&json!({ "ingested": ingested, "daily": daily }), 200))
    })
    .await
}

/// Raw bot-token passthrough for maintenance scripts.
async fn discord_passthrough(request: RawRequest) -> Response {
    with_token(request, admin_secret, async |input| {
        let discord = resolve::<dyn DiscordApi>().await?;
        let method = input.method.unwrap_or_else(|| "GET".into());
        let r = discord.request(&method, input.path.as_deref().unwrap_or_default(), input.body.filter(|b| !b.is_null())).await;
        Ok(answer(Some(r.unwrap_or_else(|e| json!({ "error": Problem::from(e).detail() })))))
    })
    .await
}

async fn register(request: RawRequest) -> Response {
    with_token(request, admin_secret, async |_| {
        let discord = resolve::<dyn DiscordApi>().await?;
        Ok(answer(Some(discord.register_commands(commands()).await?)))
    })
    .await
}

/// Redraw every posted meme with its current votes and who cast them (after a card change).
async fn refresh_memes(request: RawRequest) -> Response {
    with_token(request, admin_secret, async |_| {
        let config = resolve::<AppConfig>().await?;
        let discord = resolve::<dyn DiscordApi>().await?;
        let memes = resolve::<Memes>().await?;
        let rows = db::query!("SELECT * FROM memes WHERE message_id IS NOT NULL AND channel_id IS NOT NULL").select().await?;
        let (mut updated, mut failed) = (0, Vec::<String>::new());
        for row in rows {
            let m = meme_from(&row)?;
            let done: Result<(), Problem> = async {
                let tally = memes.tally(&m.id).await?;
                let voters = memes.voters(&m.id).await?;
                let (channel, message) = (m.channel_id.clone().unwrap_or_default(), m.message_id.clone().unwrap_or_default());
                discord.edit_message(&channel, &message, ui::meme_message(&m, &tally, &config.subreddit, &voters)).await?;
                Ok(())
            }
            .await;
            match done {
                Ok(()) => updated += 1,
                Err(e) => failed.push(format!("{}: {}", m.id, ui::js_slice(e.detail(), 80))),
            }
        }
        Ok(json_response(&json!({ "updated": updated, "failed": failed }), 200))
    })
    .await
}

async fn recap(request: RawRequest) -> Response {
    with_token(request, admin_secret, async |input| {
        let posts = resolve::<MemePosts>().await?;
        let r = if input.period.as_deref() == Some("month") { posts.monthly_recap().await? } else { posts.weekly_recap().await? };
        Ok(answer(Some(r)))
    })
    .await
}

/// Seed ids that were posted before the bot had a database.
async fn mark_posted(request: RawRequest) -> Response {
    with_token(request, admin_secret, async |input| {
        let ids = input.ids.unwrap_or_default();
        let at = resolve::<Clock>().await?.now_iso();
        // (a list goes to Postgres as JSON text, unpacked in SQL)
        let ids_json = crate::json::json_text(&json!(ids));
        if !ids.is_empty() {
            db::query!(
                "INSERT INTO memes (id, title, image, link, author, published, ingested_at, post_kind, posted_at)
                 SELECT id, '(posted before DB)', '', '', '', '', {at}, 'request', {at} FROM jsonb_array_elements_text({ids_json}::jsonb) WITH ORDINALITY AS t(id, n) ORDER BY n
                 ON CONFLICT (id) DO UPDATE SET post_kind = COALESCE(memes.post_kind, 'request'), posted_at = COALESCE(memes.posted_at, excluded.posted_at)"
            )
            .insert()
            .await?;
        }
        Ok(json_response(&json!({ "ok": true }), 200))
    })
    .await
}

/// Fastify had no time limit on a handler, and these run as long as their work does: a redraw of
/// every posted meme, a QA run's slow actions, the fetcher's ingest with its daily post (the QA
/// scripts wait up to 150 s). The framework's default would answer 503 after 30 s.
pub fn routes(route: &mut Router) {
    use laravel::http::middleware::Timeout;
    route.post("/ingest", ingest).middleware(Timeout::none());
    route.post("/admin/discord", discord_passthrough).middleware(Timeout::none());
    route.post("/admin/register", register).middleware(Timeout::none());
    route.post("/admin/refresh-memes", refresh_memes).middleware(Timeout::none());
    route.post("/admin/recap", recap).middleware(Timeout::none());
    route.post("/admin/mark-posted", mark_posted).middleware(Timeout::none());
    route.post("/admin/gamenight", gamenight).middleware(Timeout::none());
}
