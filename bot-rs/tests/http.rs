//! Port of `bot/test/http.test.ts`, the shell's part (app.ts): /health, /, the 404, HEAD, paths
//! and content types as Fastify had them. The routes themselves (/interactions, /ingest,
//! /admin/*, /news/*) are their packages' to port.

use app::lifecycle::Lifecycle;
use app::testing::{ClockMode, Harness, Options, Stub};
use laravel::testing::prelude::*;
use serde_json::json;

const WP3: &str = "WP3: the /interactions, /ingest and /admin routes";

fn not_found(method: &str, url: &str) -> serde_json::Value {
    json!({ "message": format!("Route {method}:{url} not found"), "error": "Not Found", "statusCode": 404 })
}

#[test]
fn http() {
    let options = Options {
        discord: Some(Stub { first_id: 40000, ..Stub::default() }),
        clock: ClockMode::At("2026-11-06T15:00:00Z"),
        ..Options::default()
    };
    Harness::run("http.test.json", options, async |h| {
        h.scenario("GET /health: the good case, and 503 while shutting down", async |s| {
            let lifecycle = s.service::<Lifecycle>().await;
            lifecycle.set_leader(true);
            let ok = s.app.get("/health").await;
            ok.assert_status(200);
            let body = ok.json();
            assert_eq!((&body["ok"], &body["leader"], &body["gateway"], &body["background"]), (&json!(true), &json!(true), &json!(false), &json!(0)));
            assert_eq!((&body["clock"], &body["version"], &body["busy"]), (&json!(null), &json!("dev"), &json!(false)));
            assert!(body["uptime"].as_f64().is_some_and(|u| (0.0..5.0).contains(&u)), "{body}");
            lifecycle.set_leader(false);
            lifecycle.mark_shutting_down();
            let down = s.app.get("/health").await;
            down.assert_status(503).assert_exact_json(json!({ "ok": false, "shuttingDown": true }));
            Ok(())
        })
        .await;

        h.scenario("GET /: the greeting", async |s| {
            let r = s.app.get("/").await;
            r.assert_status(200);
            assert_eq!(r.text(), "Klodas Vandamas 🥋");
            Ok(())
        })
        .await;

        h.not_ported("POST /interactions: a ping, a bad signature, a body that isn't JSON, a body over 1 MB", WP3);
        h.not_ported("POST /ingest: a bad token, then the good case", WP3);
        h.not_ported("admin routes: a bad token, an unknown action, an internal failure", WP3);

        h.scenario("an unknown route answers like Fastify's 404", async |s| {
            s.app.get("/nope").await.assert_status(404).assert_exact_json(not_found("GET", "/nope"));
            // a known route with a method it doesn't take, too (the framework alone would say 405)
            s.app.post("/health").await.assert_status(404).assert_exact_json(not_found("POST", "/health"));
            s.app.get("/nope?x=1").await.assert_status(404).assert_exact_json(not_found("GET", "/nope?x=1"));
            Ok(())
        })
        .await;

        h.not_ported("a tap whose handling breaks gets a private apology, not Discord's failure", WP3);
        h.not_ported("a failure of ours is reported to the owner; a request that's too large isn't", WP3);

        h.scenario("paths match as Fastify's did: HEAD for a GET route, case and a trailing slash count", async |s| {
            s.app.request(laravel::http::Method::HEAD, "/health").await.assert_status(200);
            for url in ["/HEALTH", "/health/"] {
                s.app.get(url).await.assert_status(404).assert_exact_json(not_found("GET", url));
            }
            Ok(())
        })
        .await;

        h.scenario("answers carry Fastify's content types, charset included", async |s| {
            s.app.get("/health").await.assert_header("content-type", "application/json; charset=utf-8");
            s.app.get("/").await.assert_header("content-type", "text/plain; charset=utf-8");
            Ok(())
        })
        .await;

        for name in [
            "an admin body that isn't JSON is a 400 with the reason, not an empty object",
            "a body over 1 MB is answered before the token is looked at, as Fastify read bodies first",
            "the alert test goes to the owner when no user is given",
            "a public key that can't be read answers 500 with the reason, as before",
            "the admin schema takes what the QA scripts send, null for none included",
            "a tap is counted and timed (architecture §14 metrics)",
        ] {
            h.not_ported(name, WP3);
        }
        // WP7
        h.scenario("POST /admin/news: a bad token, and with no news channel configured an empty answer and nothing fetched", async |s| {
            let bad = s.app.post("/admin/news").token("i").json(json!({})).await;
            bad.assert_status(401);
            assert_eq!(bad.text(), "nope");
            s.app.post("/admin/news").token("a").json(json!({ "fallback": true })).await.assert_status(200).assert_exact_json(json!({}));
            assert!(s.calls().is_empty());
            Ok(())
        })
        .await;
        h.not_ported("the admin lobby action runs the early birds too, as live.ts does (plan 07's QA)", WP3);
    });
}

/// Not a Node scenario: production checks the Host, and the bot answers any (Caddy and the
/// deploy's health check call it by its container or site name).
#[test]
fn any_host_is_served_in_production() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let env = app::testing::test_env(None, &[("APP_ENV", "production"), ("APP_URL", "http://localhost")]);
        let app = app::testing::configure_with(&env).create();
        app.get("/").header("host", "meme-bot-dev-green:3000").await.assert_status(200);
    });
}

/// Not a Node scenario: the shell's pieces the route packages build on, on a route of the test's
/// own: the body is read first (1 MiB), then the token; a failure of ours is a reported 500.
#[test]
fn the_shell_reads_the_body_then_the_token() {
    use app::routes::shell::{RouteError, TOO_LARGE, authorized, body_text, boundary, json_response, nope};

    async fn guarded(request: laravel::http::Request) -> laravel::http::Response {
        let result = async {
            let (parts, body) = body_text(request).await?;
            let header = parts.headers.get("authorization").and_then(|v| v.to_str().ok());
            if !authorized(header, "a") {
                return Ok(nope());
            }
            if body == "break" {
                return Err(RouteError::from(app::alerts::Problem::error("it broke")));
            }
            Ok(json_response(&json!({ "len": body.len() }), 200))
        }
        .await;
        boundary("POST", "/t", result).await
    }

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let app = app::testing::configure().with_routing(|routing, _| {
            routing.routes(|r| {
                r.post("/t", guarded);
            });
        }).create();
        let big = "x".repeat(1_100_000);
        app.post("/t").header("authorization", "Bearer nope").body(big.clone()).await.assert_status(500).assert_exact_json(json!({ "error": TOO_LARGE }));
        let huge = "x".repeat(3_000_000); // above the framework's own 2 MB default too
        app.post("/t").header("authorization", "Bearer a").body(huge).await.assert_status(500).assert_exact_json(json!({ "error": TOO_LARGE }));
        let r = app.post("/t").header("authorization", "Bearer b").body("hi").await;
        r.assert_status(401);
        assert_eq!(r.text(), "nope");
        app.post("/t").header("authorization", "Bearer a").body("hi").await.assert_status(200).assert_exact_json(json!({ "len": 2 }));
        app.post("/t").header("authorization", "Bearer a").body("break").await.assert_status(500).assert_exact_json(json!({ "error": "Error: it broke" }));
        assert!(!authorized(Some("Bearer ab"), "a") && !authorized(None, "a") && authorized(Some("Bearer a"), "a"));
    });
}
