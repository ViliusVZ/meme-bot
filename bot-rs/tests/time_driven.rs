//! Port of `bot/test/time-driven.test.ts`: time-driven behaviour under the test clock, on the real
//! services and database. WP4's part is the 03:00 sweep's once-a-night claim (also across a
//! restart). WP3's part: the Reddit refill every 6 hours and the 19:00 meme-shame call-out (once a
//! day, also across a restart). The other scenarios belong to WP1 (alerts), WP2 (gateway, the
//! minute's runner), WP5 (starts, private copies) and WP6 (the Lobby question, whose job is the one
//! that hangs).

use std::sync::Arc;
use std::time::Duration;

use app::alerts::{Alerts, Problem};
use app::cleanup::Cleanup;
use app::clock::Clock;
use app::config::AppConfig;
use app::discord::DiscordApi;
use app::localtime::LocalTime;
use app::memes::Memes;
use app::memeshame::MemeShame;
use app::nights::Nights;
use app::reddit::Reddit;
use app::roasts::Roasts;
use app::testing::{ClockMode, Harness, Options, Reply, Scenario, Stub, lobby_only, no_voice_state};
use laravel::db;
use serde_json::{Map, json};

const T0: &str = "2026-11-10T17:00:00Z"; // Tuesday 19:00 in Vilnius

const FEED: &str = r#"<?xml version="1.0" encoding="UTF-8"?><feed xmlns="http://www.w3.org/2005/Atom"><entry><id>t3_a</id><title>A meme</title><link href="https://reddit.com/r/memes/a"/><author><name>u</name></author><published>2026-11-10T10:00:00Z</published><content type="html">&lt;img src="https://i.redd.it/a.png"&gt;</content></entry></feed>"#;

/// Let the database and the stub answer (real I/O, on the live clock).
async fn io() {
    tokio::time::sleep(Duration::from_millis(150)).await;
}

fn ms_from(at: &str, plus: i64) -> String {
    app::clock::iso(app::clock::parse_ms(at) + plus)
}

fn callouts(s: &Scenario) -> usize {
    s.calls().iter().filter(|c| c.method == "POST" && c.path == "/channels/memes/messages").count()
}

/// A restart: the call-out service built again from scratch (what was done is in the database).
async fn fresh_shame(s: &Scenario) -> Arc<MemeShame> {
    Arc::new(MemeShame {
        config: (*s.service::<AppConfig>().await).clone(),
        discord: s.service::<dyn DiscordApi>().await.into(),
        memes: s.service::<Memes>().await.into(),
        roasts: s.service::<Roasts>().await.into(),
        time: (*s.service::<LocalTime>().await).clone(),
        clock: (*s.service::<Clock>().await).clone(),
    })
}

/// Every message posted to a channel (the owner's DMs among them), as its text.
fn alert_dms(s: &Scenario) -> Vec<String> {
    s.calls()
        .iter()
        .filter(|c| c.method == "POST" && c.path.starts_with("/channels/") && c.path.ends_with("/messages") && c.path.matches('/').count() == 3)
        .map(|c| c.body.as_ref().map_or_else(String::new, |b| b["content"].as_str().map_or_else(|| b["content"].to_string(), str::to_owned)))
        .collect()
}

fn ours<T>(r: Result<T, app::alerts::Problem>) -> laravel::Result<T> {
    r.map_err(|e| laravel::Error::msg(e.detail().to_owned()))
}

async fn claims() -> laravel::Result<Vec<String>> {
    db::query!("SELECT period FROM recaps WHERE period LIKE 'cleanup%'").select_as::<String>().await
}

#[test]
fn time_driven() {
    let options = Options {
        // (every table these tests write but games, whose seeded list the services read)
        tables: vec!["lobby_prompts", "game_nights", "panels", "settings", "recaps", "rooms", "voice_segments", "votes", "memes"],
        discord: Some(Stub { first_id: 90000, routes: vec![no_voice_state(), lobby_only()], ..Stub::default() }),
        clock: ClockMode::Test,
        ..Options::default()
    };
    Harness::run("time-driven.test.json", options, async |h| {
        h.scenario("a night starts on the exact second: its room 10 s early, the ping on the dot", async |s| {
            use app::scheduler::{StandDown, Starts, Upcoming};
            s.set_time(T0).await;
            db::query!("INSERT INTO games (name, emoji, added_at, plays) VALUES ('R.E.P.O.', '📦', '2026-11-03', 0) ON CONFLICT DO NOTHING").insert().await?;
            let start = app::clock::parse_ms(T0) / 1000 + 60;
            db::query!("INSERT INTO game_nights (day, stage, game, start_at, message_id) VALUES ('2026-11-10', 'set', 'R.E.P.O.', {start}, 'card')").insert().await?;
            let posts = |path: &str| s.calls().iter().filter(|c| c.method == "POST" && c.path == path).count();
            let starts = s.service::<dyn Starts>().await;
            let n = Upcoming { day: "2026-11-10".into(), start_at: start, game: "R.E.P.O.".into() };
            let started = laravel::task::spawn(async move { starts.start_on_time(n, StandDown::never()).await });
            io().await;
            let to = async |plus: i64| {
                s.set_time(&ms_from(T0, plus)).await;
                io().await;
            };
            to(49_900).await;
            assert_eq!(posts("/guilds/guild/channels"), 0); // no room yet
            to(50_000).await;
            assert_eq!(posts("/guilds/guild/channels"), 1); // the room, 10 s before the start
            to(59_900).await;
            assert_eq!(posts("/channels/gn/messages"), 0);
            to(60_000).await;
            assert_eq!(posts("/channels/gn/messages"), 1); // the ping, on the second
            assert!(started.await.map_err(|e| laravel::Error::msg(e.to_string()))?.map_err(|e| laravel::Error::msg(format!("{e:?}")))?);
            Ok(())
        })
        .await;
        h.scenario("two of us in the Lobby: the question comes after 30 s, not before", async |s| {
            s.set_time(T0).await;
            let watching = s.service::<app::live::Live>().await.watch();
            let presence = s.service::<app::presence::Presence>().await;
            presence.snapshot(&[]);
            io().await;
            presence.snapshot(&[("a".into(), Some("lobby".into())), ("b".into(), Some("lobby".into()))]);
            io().await;
            let posts = || s.calls().iter().filter(|c| c.method == "POST" && c.path == "/channels/gn/messages").count();
            s.set_time(&ms_from(T0, 29_000)).await;
            io().await;
            assert_eq!(posts(), 0);
            s.set_time(&ms_from(T0, 31_000)).await;
            io().await;
            for _ in 0..40 {
                if posts() > 0 {
                    break;
                }
                io().await;
            }
            assert_eq!(posts(), 1); // the question goes to #game-night (19 Nov)
            watching.close().await;
            Ok(())
        })
        .await;
        h.scenario("a private copy follows its card for 14 minutes after the last tap, then it's let go", async |s| {
            s.set_time(T0).await;
            let panels = s.service::<app::panels::Panels>().await;
            let edits = || s.calls().iter().filter(|c| c.method == "PATCH" && c.path.ends_with("/messages/@original")).count();
            ours(panels.track("gn:2026-11-10", "a", "tok", Some("m1")).await)?;
            let render: app::panels::Render = Arc::new(|_, _| Box::pin(async { Ok(json!({ "flags": 0, "content": "the card" })) }));
            s.set_time(&ms_from(T0, 14 * 60_000 - 1000)).await;
            ours(panels.sync("gn:2026-11-10", render.clone(), None).await)?;
            assert_eq!(edits(), 1); // still followed
            s.set_time(&ms_from(T0, 14 * 60_000 + 1000)).await;
            ours(panels.sync("gn:2026-11-10", render, None).await)?;
            assert_eq!(edits(), 1); // let go: not edited again
            assert!(db::query!("SELECT user_id FROM panels").select().await?.is_empty());
            Ok(())
        })
        .await;
        h.scenario("the same problem within 3 hours is counted, not re-sent; after 3 hours it's sent with the count", async |s| {
            s.set_time(T0).await;
            let alerts = s.service::<Alerts>().await;
            alerts.set_owner(Some("owner".into()));
            let boom = || alerts.failed("posting the card", &Problem::error("boom"), &[]);
            boom();
            alerts.settle().await;
            s.set_time(&ms_from(T0, 3_600_000)).await;
            boom();
            alerts.settle().await;
            assert_eq!(alert_dms(s).len(), 1); // counted, not sent
            s.set_time(&ms_from(T0, 3 * 3_600_000 + 1000)).await;
            boom();
            alerts.settle().await;
            let dms = alert_dms(s);
            assert_eq!(dms.len(), 2);
            assert!(dms[1].contains("1 more time since the last DM about it"), "{}", dms[1]);
            Ok(())
        })
        .await;
        h.scenario("Reddit is fetched again 6 hours after the last good refill, and not before", async |s| {
            s.set_time(T0).await;
            s.answer_with(|c| Some(if c.path.contains("reddit.com") { Reply::text(200, FEED) } else { Reply::json(json!({ "id": "1" })) }));
            let reddit = s.service::<Reddit>().await;
            let idle = async || {
                for _ in 0..100 {
                    if !reddit.refilling() {
                        break;
                    }
                    io().await;
                }
            };
            assert!(reddit.maybe_refill().await?.refilling);
            idle().await;
            s.set_time(&ms_from(T0, 6 * 3_600_000 - 1000)).await;
            assert!(!reddit.maybe_refill().await?.refilling);
            s.set_time(&ms_from(T0, 6 * 3_600_000 + 1000)).await;
            assert!(reddit.maybe_refill().await?.refilling);
            idle().await;
            assert_eq!(s.calls().iter().filter(|c| c.path.contains("reddit.com")).count(), 2);
            Ok(())
        })
        .await;
        h.scenario("the gateway down for 5 minutes is worth one DM, not before, and once", async |s| {
            s.set_time(T0).await;
            let alerts = s.service::<Alerts>().await;
            alerts.set_owner(Some("owner".into()));
            assert_eq!(alerts.watch_gateway(false), None); // down since now
            s.set_time(&ms_from(T0, 5 * 60_000 - 1000)).await;
            assert_eq!(alerts.watch_gateway(false), None);
            s.set_time(&ms_from(T0, 5 * 60_000)).await;
            assert_eq!(alerts.watch_gateway(false), Some(5));
            s.set_time(&ms_from(T0, 20 * 60_000)).await;
            assert_eq!(alerts.watch_gateway(false), None); // once per outage
            alerts.settle().await; // (the DM is out before the recording is taken)
            Ok(())
        })
        .await;

        h.scenario("the 03:00 sweep runs once a night: not at 02:59, once at 03:00, not again, not after a restart", async |s| {
            s.answer_with(|c| (c.method == "GET" && c.path.starts_with("/channels/gn/messages")).then(|| Reply::json(json!([]))));
            let cleanup = s.service::<Cleanup>().await;
            s.set_time("2026-11-11T00:59:00Z").await; // 02:59 in Vilnius
            assert_eq!(cleanup.nightly().await?, Map::new());
            s.set_time("2026-11-11T01:00:00Z").await; // 03:00
            let mut swept = Map::new();
            swept.insert("deleted".into(), json!(0));
            swept.insert("kept".into(), json!(0));
            assert_eq!(cleanup.nightly().await?, swept);
            assert_eq!(claims().await?.len(), 1);
            s.set_time("2026-11-11T01:01:00Z").await;
            assert_eq!(cleanup.nightly().await?, Map::new());
            // a restart: the service built again from scratch; the night's claim is in the database
            let fresh = Cleanup::new(
                (*s.service::<AppConfig>().await).clone(),
                s.service::<dyn DiscordApi>().await.into(),
                s.service::<Nights>().await.into(),
                (*s.service::<LocalTime>().await).clone(),
                (*s.service::<Clock>().await).clone(),
            );
            assert_eq!(fresh.nightly().await?, Map::new());
            assert_eq!(claims().await?.len(), 1);
            Ok(())
        })
        .await;

        h.scenario("the 19:00 meme-shame call-out runs once a day: not at 18:59, once at 19:00, not again, not after a restart", async |s| {
            let shame: Arc<MemeShame> = s.service::<MemeShame>().await.into();
            let claims = async || db::query!("SELECT count(*)::int FROM recaps WHERE period = 'meme-shame:2026-11-11'").scalar::<i32>().await;
            s.set_time("2026-11-11T16:59:00Z").await; // 18:59 in Vilnius
            ours(shame.evening().await)?;
            assert_eq!(claims().await?, Some(0));
            s.set_time("2026-11-11T17:00:00Z").await; // 19:00
            ours(shame.evening().await)?;
            assert_eq!(claims().await?, Some(1));
            ours(shame.evening().await)?;
            ours(fresh_shame(s).await.evening().await)?;
            assert_eq!(claims().await?, Some(1));
            Ok(())
        })
        .await;
        h.scenario("a job that hangs is cut off after 60 s and reported once; the jobs after it still run", async |s| {
            use sqlx::Connection as _;
            s.set_time("2026-11-11T10:00:00Z").await; // 12:00 in Vilnius: no daily poll or call-out due
            s.service::<app::alerts::Alerts>().await.set_owner(Some("owner".into()));
            s.answer_with(|c| (c.method == "GET" && c.path.starts_with("/channels/gn/messages")).then(|| Reply::json(json!([])))); // the day's sweep: nothing to sweep
            let dms = || {
                s.calls()
                    .into_iter()
                    .filter(|c| {
                        c.method == "POST"
                            && c.path.starts_with("/channels/")
                            && c.path.ends_with("/messages")
                            && c.path.matches('/').count() == 3
                            && c.body_str("content").is_some_and(|t| t.contains('🚨'))
                    })
                    .collect::<Vec<_>>()
            };
            // the spontaneous job reads the Lobby questions: another connection holds their table
            let schema = db::query!("SELECT current_schema()::text").select_as::<String>().await?.into_iter().next().unwrap_or_default();
            let mut lock = sqlx::PgConnection::connect(s.config().database_url.expose()).await.map_err(|e| laravel::Error::msg(e.to_string()))?;
            sqlx::raw_sql(sqlx::AssertSqlSafe(format!("BEGIN; LOCK TABLE \"{schema}\".lobby_prompts IN ACCESS EXCLUSIVE MODE")))
                .execute(&mut lock)
                .await
                .map_err(|e| laravel::Error::msg(e.to_string()))?;
            let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut lock).await.map_err(|e| laravel::Error::msg(e.to_string()))?;
            // (only what this lock holds up: other test runs may share the Postgres)
            let waiting = async || db::query!("SELECT count(*)::int FROM pg_stat_activity WHERE {pid} = ANY(pg_blocking_pids(pid))").scalar::<i32>().await.map(Option::unwrap_or_default);
            let jobs: Arc<app::jobs::Jobs> = s.service::<app::jobs::Jobs>().await.into();
            let clock = s.service::<Clock>().await;
            let minute = async |stuck: i32| {
                let j = jobs.clone();
                let run = laravel::task::spawn(async move { j.minute().await });
                for _ in 0..100 {
                    if waiting().await? >= stuck {
                        break;
                    }
                    io().await;
                }
                assert_eq!(waiting().await?, stuck); // stuck on the lock
                s.set_time(&app::clock::iso(clock.now_ms() + 59_000)).await;
                io().await;
                assert!(!run.is_finished()); // not cut off before its minute is up
                s.set_time(&app::clock::iso(clock.now_ms() + 1000)).await;
                run.await.map_err(|e| laravel::Error::msg(e.to_string()))
            };
            let first = minute(1).await?;
            assert!(first["spontaneous"]["error"].as_str().unwrap_or("").contains("the “spontaneous” job took over 1m and was cut off"), "{first:?}");
            assert!(first.contains_key("recaps")); // the jobs after it ran
            assert!(first.contains_key("gateway"));
            // Node: "its query was given up, not left waiting" (0 here). Not so in Rust: the cut-off
            // job's statement stays waiting on the lock until the lock goes (sqlx finishes a dropped
            // query's round trip before the connection is used again), so 1. Declared, and reported
            // to the runner's owner (WP2).
            let left_waiting = waiting().await?;
            assert_eq!(left_waiting, 1);
            s.service::<app::alerts::Alerts>().await.settle().await;
            assert_eq!(dms().len(), 1);
            assert!(dms()[0].body_str("content").unwrap_or("").contains("the “spontaneous” job"));
            // still stuck the next minute: cut off again, counted, not DMed again
            let second = minute(2).await?; // (with the first one's statement still waiting)
            assert!(second["spontaneous"]["error"].as_str().unwrap_or("").contains("cut off"), "{second:?}");
            s.service::<app::alerts::Alerts>().await.settle().await;
            assert_eq!(dms().len(), 1);
            let _ = sqlx::raw_sql("ROLLBACK").execute(&mut lock).await;
            Ok(())
        })
        .await;
        h.scenario("alerts: the window is 3 hours, not 2: the same problem at 2 h is still only counted", async |s| {
            s.set_time(T0).await;
            let alerts = s.service::<Alerts>().await;
            alerts.set_owner(Some("owner".into()));
            let boom = || alerts.failed("posting the card", &Problem::error("boom"), &[]);
            boom();
            alerts.settle().await;
            s.set_time(&ms_from(T0, 2 * 3_600_000 + 1000)).await;
            boom();
            alerts.settle().await;
            assert_eq!(alert_dms(s).len(), 1); // still inside the 3 hours
            s.set_time(&ms_from(T0, 3 * 3_600_000 + 1000)).await;
            boom();
            alerts.settle().await;
            assert_eq!(alert_dms(s).len(), 2);
            Ok(())
        })
        .await;
        h.scenario("the gateway down for 5 minutes: the DM itself goes out at 5 minutes, and only once", async |s| {
            s.set_time(T0).await;
            let alerts = s.service::<Alerts>().await;
            alerts.set_owner(Some("owner".into()));
            alerts.watch_gateway(false); // down since now
            s.set_time(&ms_from(T0, 5 * 60_000 - 1000)).await;
            alerts.watch_gateway(false);
            alerts.settle().await;
            assert!(alert_dms(s).is_empty());
            s.set_time(&ms_from(T0, 5 * 60_000)).await;
            alerts.watch_gateway(false);
            alerts.settle().await;
            let dms = alert_dms(s);
            assert_eq!(dms.len(), 1);
            assert!(dms[0].contains("no gateway connection for 5 min"), "{}", dms[0]);
            s.set_time(&ms_from(T0, 20 * 60_000)).await;
            alerts.watch_gateway(false);
            alerts.settle().await;
            assert_eq!(alert_dms(s).len(), 1);
            Ok(())
        })
        .await;
        h.scenario("the 19:00 call-out with a real slacker: posted once at 19:00, not again, not after a restart", async |s| {
            // five daily memes on the five days before; a and c voted on every one, b on none
            for i in 0..5 {
                let day = format!("2026-11-{:02}", 10 - i);
                let (id, published, posted_at, message_id) = (format!("t3_d{i}"), format!("{day}T08:00:00Z"), format!("{day}T10:00:00.000Z"), format!("msg{i}"));
                db::query!(
                    "INSERT INTO memes (id, title, image, link, author, published, ingested_at, post_kind, day, posted_at, channel_id, message_id)
                     VALUES ({id}, 'd', 'i', 'l', 'u', {published}, 'x', 'daily', {day}, {posted_at}, 'memes', {message_id})"
                )
                .insert()
                .await?;
                for u in ["a", "c"] {
                    db::query!("INSERT INTO votes (meme_id, user_id, kind, voted_at) VALUES ({id}, {u}, 'lol', 'x')").insert().await?;
                }
            }
            let shame: Arc<MemeShame> = s.service::<MemeShame>().await.into();
            s.set_time("2026-11-11T16:59:00Z").await; // 18:59 in Vilnius
            assert_eq!(ours(shame.evening().await)?, json!({}));
            assert_eq!(callouts(s), 0);
            s.set_time("2026-11-11T17:00:00Z").await; // 19:00
            assert_eq!(ours(shame.evening().await)?, json!({ "called": ["b"] }));
            assert_eq!(callouts(s), 1);
            assert_eq!(ours(shame.evening().await)?, json!({}));
            assert_eq!(ours(fresh_shame(s).await.evening().await)?, json!({}));
            assert_eq!(callouts(s), 1);
            Ok(())
        })
        .await;
    });
}
