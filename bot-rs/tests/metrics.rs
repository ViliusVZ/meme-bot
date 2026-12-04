//! Port of `bot/test/metrics.test.ts`: jobs, Discord calls, alerts and background work are
//! counted, and OTLP_URL switches the export on.

use app::alerts::{Alerts, Problem};
use app::discord::DiscordApi;
use std::io::{BufRead, BufReader, Write};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use app::background::Background;
use app::metrics::{ALERTS_HELD, ALERTS_SENT, BACKGROUND_IN_FLIGHT, DISCORD_CALLS, JOB_TIME, JOBS_FAILED, JOBS_RUN, Metrics};
use app::testing::{ClockMode, Harness, Options, Reply, Stub};
use serde_json::json;

/// A collector on a free local port: answers every request 200 and keeps its request line.
fn collector() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let sent = Arc::new(Mutex::new(Vec::new()));
    let keep = sent.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            let _ = reader.read_line(&mut line);
            let (mut length, mut header) = (0usize, String::new());
            while reader.read_line(&mut header).is_ok_and(|n| n > 2) {
                if let Some(v) = header.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = v.trim().parse().unwrap_or(0);
                }
                header.clear();
            }
            let mut body = vec![0; length];
            let _ = std::io::Read::read_exact(&mut reader, &mut body);
            let parts: Vec<&str> = line.split_whitespace().take(2).collect();
            keep.lock().unwrap().push(parts.join(" "));
            let mut out = stream;
            let _ = out.write_all(b"HTTP/1.1 200 OK
content-type: application/x-protobuf
content-length: 0
connection: close

");
        }
    });
    (url, sent)
}

/// The application as production configures it, with this OTLP_URL.
fn otlp_app(otlp_url: Option<&str>) -> laravel::Application {
    let mut over = vec![("APP_NAME", "meme-bot")];
    if let Some(url) = otlp_url {
        over.push(("OTLP_URL", url));
    }
    let env = app::testing::test_env(None, &over);
    let vars = app::config::otel_env(|k| env.iter().find(|(x, _)| x == k).map(|(_, v)| v.clone()));
    app::testing::configure_with(&env).with_envs(vars).create()
}

#[test]
fn metrics() {
    let options = Options {
        discord: Some(Stub { first_id: 70000, ..Stub::default() }),
        clock: ClockMode::At("2026-11-06T01:05:00Z"),
        ..Options::default()
    };
    Harness::run("metrics.test.json", options, async |h| {
        h.scenario("a minute counts each job run and how long it took; a failing job is counted as failed", async |s| {
            s.answer_with(|c| {
                if c.path == "/users/@me" {
                    return Some(Reply::json(json!({ "id": "bot" })));
                }
                (c.method == "GET" && c.path.starts_with("/channels/gn/messages")).then(|| Reply::status(403, json!({ "message": "Missing Access", "code": 50001 })))
            });
            let metrics = s.service::<Metrics>().await;
            let (run, failed, ok) = (metrics.counted(JOBS_RUN, &[("job", "gateway")]), metrics.counted(JOBS_FAILED, &[("job", "cleanup")]), metrics.counted(JOBS_FAILED, &[("job", "gateway")]));
            let timed = metrics.timed(JOB_TIME, &[("job", "gateway")]);
            s.service::<app::jobs::Jobs>().await.minute().await;
            assert_eq!(metrics.counted(JOBS_RUN, &[("job", "gateway")]), run + 1);
            assert_eq!(metrics.timed(JOB_TIME, &[("job", "gateway")]), timed + 1);
            assert_eq!(metrics.counted(JOBS_FAILED, &[("job", "cleanup")]), failed + 1);
            assert_eq!(metrics.counted(JOBS_FAILED, &[("job", "gateway")]), ok); // one that worked isn't
            Ok(())
        })
        .await;

        h.scenario("Discord calls are counted by outcome: ok, or the error's name", async |s| {
            s.answer_with(|c| {
                (c.path == "/channels/gone/messages/1").then(|| Reply::status(404, json!({ "message": "Unknown Message", "code": 10008 })))
            });
            let metrics = s.service::<Metrics>().await;
            let ok = metrics.counted(DISCORD_CALLS, &[("outcome", "ok")]);
            let gone = metrics.counted(DISCORD_CALLS, &[("outcome", "DiscordNotFound")]);
            let discord = s.service::<dyn DiscordApi>().await;
            discord.request("GET", "/channels/here/messages/1", None).await.unwrap();
            let e = discord.request("GET", "/channels/gone/messages/1", None).await.unwrap_err();
            assert!(e.is_not_found());
            assert_eq!(metrics.counted(DISCORD_CALLS, &[("outcome", "ok")]), ok + 1);
            assert_eq!(metrics.counted(DISCORD_CALLS, &[("outcome", "DiscordNotFound")]), gone + 1);
            Ok(())
        })
        .await;

        h.scenario("alerts: one sent, the same problem again held back as a repeat", async |s| {
            let alerts = s.service::<Alerts>().await;
            alerts.set_owner(Some("owner".into()));
            let metrics = s.service::<Metrics>().await;
            let sent = metrics.counted(ALERTS_SENT, &[]);
            let held = metrics.counted(ALERTS_HELD, &[("why", "repeat")]);
            alerts.failed("posting the card", &Problem::error("boom"), &[]);
            alerts.failed("posting the card", &Problem::error("boom"), &[]);
            alerts.settle().await;
            assert_eq!(metrics.counted(ALERTS_SENT, &[]), sent + 1);
            assert_eq!(metrics.counted(ALERTS_HELD, &[("why", "repeat")]), held + 1);
            Ok(())
        })
        .await;

        h.scenario("background work in flight: up while a task runs, back down when it's done", async |s| {
            let (open, gate) = tokio::sync::oneshot::channel::<()>();
            let background = s.service::<Background>().await;
            let metrics = s.service::<Metrics>().await;
            background.run("background work", async move {
                let _ = gate.await;
                Ok::<(), Problem>(())
            });
            assert_eq!(metrics.gauge_value(BACKGROUND_IN_FLIGHT), 1);
            let _ = open.send(());
            s.settle().await?;
            assert_eq!(metrics.gauge_value(BACKGROUND_IN_FLIGHT), 0);
            Ok(())
        })
        .await;

        h.scenario("OTLP_URL set: spans go to the collector (sent on shutdown at the latest)", async |_| {
            let (url, sent) = collector();
            let app = otlp_app(Some(&url));
            assert_eq!(app.config().opentelemetry.endpoint.as_deref(), Some(format!("{url}/v1/traces").as_str()));
            // the logger (and with it the exporter) is the process's; this test file installs it once
            std::thread::spawn(move || {
                let guard = app.init_logging().expect("installing the logger");
                tracing::info_span!("a job").in_scope(|| {});
                drop(guard); // shutdown exports what's waiting
            })
            .join()
            .unwrap();
            let got = sent.lock().unwrap().clone();
            assert!(got.contains(&"POST /v1/traces".to_owned()), "{got:?}");
            Ok(())
        })
        .await;

        h.scenario("OTLP_URL unset: no exporter at all, and nothing is sent anywhere", async |_| {
            let (_url, sent) = collector();
            let app = otlp_app(None);
            assert_eq!(app.config().opentelemetry.endpoint, None);
            // stray OTEL_* variables don't switch it on either: OTLP_URL is the one switch
            let stray = app::config::otel_env(|k| (k == "OTEL_EXPORTER_OTLP_ENDPOINT").then(|| "http://elsewhere".into()));
            assert_eq!(stray, vec![("OTEL_SDK_DISABLED".to_owned(), "true".to_owned())]);
            tracing::info_span!("a job").in_scope(|| {});
            std::thread::sleep(Duration::from_millis(50));
            assert!(sent.lock().unwrap().is_empty());
            Ok(())
        })
        .await;

        h.scenario("background work in flight: a task interrupted (drain out of time) is counted down too", async |s| {
            let background = s.service::<Background>().await;
            let metrics = s.service::<Metrics>().await;
            let clock = s.service::<app::clock::Clock>().await;
            let before = metrics.gauge_value(BACKGROUND_IN_FLIGHT);
            background.run("background work", std::future::pending::<Result<(), Problem>>());
            assert_eq!(metrics.gauge_value(BACKGROUND_IN_FLIGHT), before + 1);
            assert_eq!(background.drain(Duration::from_millis(20)).await, 1);
            clock.sleep(Duration::from_millis(50)).await;
            assert_eq!(metrics.gauge_value(BACKGROUND_IN_FLIGHT), before);
            Ok(())
        })
        .await;
    });
}
