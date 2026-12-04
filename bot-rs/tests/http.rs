//! Port of `bot/test/http.test.ts`, the shell's part (app.ts): /health, /, the 404, HEAD, paths
//! and content types as Fastify had them. The routes themselves (/interactions, /ingest,
//! /admin/*, /news/*) are their packages' to port.

use app::alerts::Alerts;
use app::config::AppConfig;
use app::lifecycle::Lifecycle;
use app::metrics::{Metrics, TAP_TIME, TAPS};
use app::testing::{ClockMode, Harness, Options, Scenario, Stub};
use laravel::testing::prelude::*;
use serde_json::json;

/// A private copy of a card that doesn't exist: the admin route's failure of ours.
const COPY_MISSING: &str = r#"{"action":"copy","day":"2026-01-01","user":"a"}"#;
const TOO_LARGE: &str = "FastifyError [FST_ERR_CTP_BODY_TOO_LARGE]: Request body is too large";

/// The test's signer: the private half of `TEST_PUBLIC_KEY`.
fn sign(body: &str, ts: &str) -> String {
    use ed25519_dalek::{Signer, SigningKey};
    let key = SigningKey::from_bytes(&[7; 32]);
    hex::encode(key.sign(format!("{ts}{body}").as_bytes()).to_bytes())
}

/// A signed POST /interactions (`sig`: a signature of something else).
async fn interaction(s: &Scenario, payload: &str, sig: Option<String>) -> laravel::testing::TestResponse {
    let sig = sig.unwrap_or_else(|| sign(payload, "42"));
    s.app.post("/interactions").header("content-type", "application/json").header("x-signature-ed25519", &sig).header("x-signature-timestamp", "42").body(payload.to_owned()).await
}

/// The app with the test's public key (and any other change to the configuration).
fn signed(s: &Scenario) {
    s.app.swap(AppConfig { discord_public_key: app::testing::TEST_PUBLIC_KEY.into(), ..s.config().clone() });
}

fn dms(s: &Scenario) -> Vec<app::testing::Call> {
    s.calls().into_iter().filter(|c| c.method == "POST" && c.path == "/users/@me/channels").collect()
}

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

        h.scenario("POST /interactions: a ping, a bad signature, a body that isn't JSON, a body over 1 MB", async |s| {
            signed(s);
            let ping = interaction(s, r#"{"type":1}"#, None).await;
            ping.assert_status(200).assert_exact_json(json!({ "type": 1 }));
            let forged = interaction(s, r#"{"type":1}"#, Some(sign("something else", "42"))).await;
            forged.assert_status(401);
            assert_eq!(forged.text(), "bad signature");
            let garbage = interaction(s, "{not json", None).await;
            garbage.assert_status(500);
            assert!(garbage.json().get("error").is_some());
            let huge = json!({ "type": 1, "pad": "x".repeat(1_100_000) }).to_string();
            interaction(s, &huge, None).await.assert_status(500).assert_exact_json(json!({ "error": TOO_LARGE }));
            Ok(())
        })
        .await;

        h.scenario("POST /ingest: a bad token, then the good case", async |s| {
            let bad = s.app.post("/ingest").header("authorization", "Bearer nope").body(json!({ "memes": [] }).to_string()).await;
            bad.assert_status(401);
            assert_eq!(bad.text(), "nope");
            let good = s.app.post("/ingest").header("authorization", "Bearer i").body(json!({ "memes": [] }).to_string()).await;
            good.assert_status(200).assert_exact_json(json!({ "ingested": 0, "daily": null }));
            Ok(())
        })
        .await;

        h.scenario("admin routes: a bad token, an unknown action, an internal failure", async |s| {
            let bad = s.app.post("/admin/gamenight").header("authorization", "Bearer i").body(json!({ "action": "reset" }).to_string()).await;
            bad.assert_status(401);
            assert_eq!(bad.text(), "nope");
            let unknown = s.app.post("/admin/gamenight").header("authorization", "Bearer a").body(json!({ "action": "dance" }).to_string()).await;
            unknown.assert_status(400).assert_exact_json(json!({ "error": "action?" }));
            // a private copy of a card that doesn't exist: our failure, answered 500 with what went wrong
            let broken = s.app.post("/admin/gamenight").header("authorization", "Bearer a").body(COPY_MISSING.to_owned()).await;
            broken.assert_status(500);
            assert!(broken.json().get("error").is_some(), "{}", broken.text());
            Ok(())
        })
        .await;

        h.scenario("an unknown route answers like Fastify's 404", async |s| {
            s.app.get("/nope").await.assert_status(404).assert_exact_json(not_found("GET", "/nope"));
            // a known route with a method it doesn't take, too (the framework alone would say 405)
            s.app.post("/health").await.assert_status(404).assert_exact_json(not_found("POST", "/health"));
            s.app.get("/nope?x=1").await.assert_status(404).assert_exact_json(not_found("GET", "/nope?x=1"));
            Ok(())
        })
        .await;

        h.scenario("a tap whose handling breaks gets a private apology, not Discord's failure", async |s| {
            signed(s);
            let payload = json!({ "type": 3, "token": "tok", "data": { "custom_id": "v:t3_x:fire" } }).to_string(); // no user: the handler can't go on
            interaction(s, &payload, None).await.assert_status(200).assert_exact_json(json!({ "type": 4, "data": { "content": "Something went wrong on my end 🤕 Try again in a moment.", "flags": 64 } }));
            Ok(())
        })
        .await;

        h.scenario("a failure of ours is reported to the owner; a request that's too large isn't", async |s| {
            let alerts = s.service::<Alerts>().await;
            alerts.set_owner(Some("owner".into()));
            signed(s);
            let huge = json!({ "type": 1, "pad": "x".repeat(1_100_000) }).to_string();
            interaction(s, &huge, None).await;
            alerts.settle().await;
            assert!(dms(s).is_empty());
            s.app.post("/admin/gamenight").header("authorization", "Bearer a").body(COPY_MISSING.to_owned()).await;
            alerts.settle().await;
            assert_eq!(dms(s).len(), 1);
            // (the DM quotes Node's stack trace there: declared in recordings.allowed.json; the subject and error match)
            let sent: Vec<String> = s.calls().iter().filter(|c| c.path == "/channels/40000/messages").filter_map(|c| c.body_str("content").map(str::to_owned)).collect();
            assert_eq!(sent.len(), 1);
            // (the test client sends an absolute URI, which admin.rs quotes whole; behind Caddy it's the path, as in Node)
            assert!(sent[0].starts_with("🚨 **POST ") && sent[0].contains("/admin/gamenight** failed
```
") && sent[0].contains("no game night for 2026-01-01"), "{}", sent[0]);
            Ok(())
        })
        .await;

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

        h.scenario("an admin body that isn't JSON is a 400 with the reason, not an empty object", async |s| {
            let r = s.app.post("/admin/gamenight").header("authorization", "Bearer a").header("content-type", "application/json").body("{not json").await;
            r.assert_status(400);
            let error = r.json()["error"].clone();
            assert!(error.is_string(), "{error}");
            assert_ne!(error, "action?"); // the body's own problem, not an empty body's missing action
            Ok(())
        })
        .await;

        h.scenario("a body over 1 MB is answered before the token is looked at, as Fastify read bodies first", async |s| {
            let body = json!({ "memes": [], "pad": "x".repeat(1_100_000) }).to_string();
            s.app.post("/ingest").header("authorization", "Bearer nope").body(body).await.assert_status(500).assert_exact_json(json!({ "error": TOO_LARGE }));
            Ok(())
        })
        .await;

        h.scenario("the alert test goes to the owner when no user is given", async |s| {
            // the owner in the configuration, as production has it (Alerts reads it at startup, the route per call)
            let alerts = s.service::<Alerts>().await;
            alerts.set_owner(Some("owner".into()));
            s.app.swap(AppConfig { alert_user_id: Some("owner".into()), ..s.config().clone() });
            let r = s.app.post("/admin/gamenight").header("authorization", "Bearer a").body(json!({ "action": "alert-test" }).to_string()).await;
            alerts.settle().await;
            assert!(r.json().get("sent").is_some(), "{}", r.text());
            assert_eq!(dms(s).iter().map(|c| c.body_str("recipient_id").unwrap_or_default().to_owned()).collect::<Vec<_>>(), vec!["owner".to_owned()]);
            Ok(())
        })
        .await;

        h.scenario("a public key that can't be read answers 500 with the reason, as before", async |s| {
            s.app.swap(AppConfig { discord_public_key: "zz".into(), ..s.config().clone() });
            let r = interaction(s, "{}", Some("a".repeat(128))).await;
            r.assert_status(500);
            let error = r.json()["error"].as_str().unwrap_or_default().to_owned();
            assert!(!error.contains("SignatureUnreadable") && error.contains("Error"), "{error}");
            Ok(())
        })
        .await;

        h.scenario("the admin schema takes what the QA scripts send, null for none included", async |s| {
            let body = json!({ "action": "lobby", "players": "qa_s1,qa_s2", "where": {}, "t": 1_794_000_000, "change": null });
            s.app.post("/admin/gamenight").token("a").json(body).await.assert_status(200);
            Ok(())
        })
        .await;

        h.scenario("a tap is counted and timed (architecture §14 metrics)", async |s| {
            signed(s);
            let metrics = s.service::<Metrics>().await;
            let before = (metrics.counted(TAPS, &[("outcome", "ok")]), metrics.timed(TAP_TIME, &[]));
            interaction(s, r#"{"type":1}"#, None).await.assert_status(200);
            assert_eq!((metrics.counted(TAPS, &[("outcome", "ok")]), metrics.timed(TAP_TIME, &[])), (before.0 + 1, before.1 + 1));
            Ok(())
        })
        .await;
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
        h.scenario("the admin lobby action runs the early birds too, as live.ts does (plan 07's QA)", async |s| {
            let t0 = app::clock::parse_ms("2026-11-06T15:00:00Z") / 1000; // 17:00 in Vilnius
            let start = t0 + 3600;
            laravel::db::query!("INSERT INTO game_nights (day, stage, game, start_at) VALUES ('2026-11-06', 'set', 'World of Warcraft', {start})").insert().await?;
            let lobby = async |t: i64| {
                let body = json!({ "action": "lobby", "players": "qa_e1,qa_e2,qa_e3", "where": { "qa_e1": "LOBBY", "qa_e2": "LOBBY", "qa_e3": "LOBBY" }, "t": t });
                s.app.post("/admin/gamenight").token("a").json(body).await.json()
            };
            assert_eq!(lobby(t0).await, json!({ "due": t0 + 30, "early": { "started": null, "due": t0 + 30 } })); // (the gathering's 30 s, and the early start's)
            assert_eq!(lobby(t0 + 30).await, json!({ "due": null, "early": { "started": "2026-11-06", "due": null } }));
            let rows = laravel::db::query!("SELECT reminded::text || ':' || start_at::text FROM game_nights WHERE day = '2026-11-06'").select_as::<String>().await?;
            assert_eq!(rows, [format!("true:{}", t0 + 30)]);
            Ok(())
        })
        .await;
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
