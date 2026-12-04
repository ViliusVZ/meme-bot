//! What the game-night test files share (WP5): a tap that waits for its slow work (`act`: `later` +
//! `settle`), the card, the posts, and a `RECORD=full`-style dump for debugging.
#![allow(dead_code)]

use std::sync::Arc;

use app::gamenight::{GameNight, Night, Outcome, Pending};
use app::testing::{Call, Scenario};
use laravel::db;
use serde_json::{Value, json};

/// `RECORD=full` for one scenario (debugging only): with `WP5_FULL=<dir>`, its calls and every
/// table's rows go to `<dir>/<n>.json`.
pub async fn full(s: &Scenario, n: usize) -> laravel::Result<()> {
    let Ok(dir) = std::env::var("WP5_FULL") else { return Ok(()) };
    let calls: Vec<Value> = s.calls().into_iter().map(|c| json!({ "method": c.method, "path": c.path, "body": c.body })).collect();
    let mut tables = serde_json::Map::new();
    for t in app::models::TABLES {
        let rows = db::default_connection()?
            .query(sqlx::AssertSqlSafe(format!("SELECT (to_jsonb(r))::text AS row FROM \"{t}\" r ORDER BY 1")))
            .select()
            .await?;
        let rows: Vec<Value> = rows.iter().map(|r| r.try_get::<String>("row").map(|x| serde_json::from_str(&x).unwrap_or(Value::Null))).collect::<Result<_, _>>()?;
        if !rows.is_empty() {
            tables.insert((*t).to_owned(), Value::Array(rows));
        }
    }
    let _ = std::fs::write(format!("{dir}/{n}.json"), serde_json::to_string_pretty(&json!({ "calls": calls, "db": tables })).unwrap_or_default());
    Ok(())
}

/// The planner.
pub async fn gn(s: &Scenario) -> GameNight {
    (*s.service::<GameNight>().await).clone()
}

/// A tap, its slow work started at once and waited for before it returns (`act`).
pub async fn act_on(s: &Scenario, day: &str, user: &str, action: &str, value: Option<&str>) -> laravel::Result<Outcome> {
    let g = gn(s).await;
    let pending = Arc::new(Pending::default());
    let r = g.act(day, user, action, value, pending.clone()).await?;
    pending.settle().await;
    Ok(r)
}

/// The day's night row.
pub async fn night(day: &str) -> laravel::Result<Night> {
    Ok(app::gamenight::store::night(day).await?.unwrap_or_default())
}

/// The card as JSON text (`text(m)`).
pub async fn card(s: &Scenario, day: &str, viewer: Option<&str>) -> laravel::Result<String> {
    Ok(gn(s).await.render_card(day, viewer, None).await?.to_string())
}

/// `posts()`: the messages posted.
#[must_use]
pub fn posts(s: &Scenario) -> Vec<Call> {
    s.calls().into_iter().filter(|c| c.method == "POST" && c.path.ends_with("/messages")).collect()
}

/// A post's content.
#[must_use]
pub fn content(c: &Call) -> String {
    c.body.as_ref().and_then(|b| b.get("content")).and_then(Value::as_str).unwrap_or("").to_owned()
}

/// Every button (and select) in a message's rows.
#[must_use]
pub fn buttons(m: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    let mut walk = vec![m.clone()];
    while let Some(v) = walk.pop() {
        match &v {
            Value::Object(o) => {
                if o.get("type") == Some(&json!(1)) {
                    if let Some(cs) = o.get("components").and_then(Value::as_array) {
                        out.extend(cs.iter().cloned());
                    }
                    continue;
                }
                walk.extend(o.values().cloned());
            }
            Value::Array(a) => walk.extend(a.iter().rev().cloned()),
            _ => {}
        }
    }
    out
}

/// `wall(y, m, d, hour, minute)` in the bot's zone.
#[must_use]
pub fn wall(s: &Scenario, y: i64, m: i64, d: i64, hour: i64, minute: i64) -> i64 {
    app::localtime::wall_to_unix_in(&s.config().timezone, y, m, d, hour, minute)
}
