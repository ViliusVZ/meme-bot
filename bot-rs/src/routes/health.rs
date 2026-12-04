//! `GET /health` and `GET /` (app.ts).

use laravel::db;
use laravel::http::Request;
use laravel::routing::Router;
use serde_json::json;

use super::shell::{RouteError, boundary, json_response, text_response};
use crate::background::Background;
use crate::clock::Clock;
use crate::config::AppConfig;
use crate::lifecycle::Lifecycle;

/// Someone's playing (or about to): a restart now would cut into it. Any failure is "no".
async fn busy(config: &AppConfig, lifecycle: &Lifecycle, clock: &Clock) -> bool {
    if !lifecycle.gateway_ready() {
        return false;
    }
    if config.players.iter().any(|p| lifecycle.last_known(p).is_some()) {
        return true;
    }
    let t = clock.now_sec();
    let since = t - 900;
    db::query!("SELECT day FROM game_nights WHERE reminded = true AND start_at <= {t} AND start_at > {since}")
        .select()
        .await
        .is_ok_and(|rows| !rows.is_empty())
}

async fn health(request: Request) -> laravel::http::Response {
    let url = request.uri().to_string();
    let result = async {
        let lifecycle = laravel::resolve::<Lifecycle>().await?;
        // ready to serve clicks: the database answers. (Leadership is separate: a follower serves too.)
        if lifecycle.shutting_down() {
            return Ok(json_response(&json!({ "ok": false, "shuttingDown": true }), 503));
        }
        if let Err(e) = db::query!("SELECT 1").statement().await {
            return Ok(json_response(&json!({ "ok": false, "db": e.to_string() }), 503));
        }
        let config = laravel::resolve::<AppConfig>().await?;
        let clock = laravel::resolve::<Clock>().await?;
        let background = laravel::resolve::<Background>().await?;
        // the server's watchdog reads the rest: one copy should lead, and its clock should keep ticking
        let uptime = ((clock.now_ms() - lifecycle.started_ms()) as f64 / 1000.0).round();
        Ok::<_, RouteError>(json_response(
            &json!({
                "ok": true,
                "leader": lifecycle.leader(),
                "clock": lifecycle.since_tick(),
                "gateway": lifecycle.gateway_ready(),
                "background": background.in_flight(),
                "uptime": uptime,
                "version": config.revision,
                // the deploy waits while this is true: one of us in voice, or a night that started in the last 15 min
                "busy": busy(&config, &lifecycle, &clock).await,
            }),
            200,
        ))
    }
    .await;
    boundary("GET", &url, result).await
}

pub fn routes(route: &mut Router) {
    route.get("/health", health);
    route.get("/", || async { text_response("Klodas Vandamas 🥋", 200) });
}
