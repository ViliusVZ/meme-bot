//! Port of `bot/test/paths.test.ts`: the paths the flow tests don't walk. WP4's part: rooms (open,
//! recreate, events kept alive and ended, upkeep: placeholders, revivals, 3-day deletion, the
//! racing click, the Lobby brought along) and the 🧹 03:00 sweep (keepers, bulk/single deletes,
//! paging, catch-up). WP3's part: HTTP (signatures, admin auth, ingest), /meme, the daily post and
//! the recaps, polls, meme votes, the 19:00 meme-shame call-outs, the admin meme redraw, and one
//! failing job in a minute. The rest is game night (WP5): the
//! re-nudge, exact starts, roasts, cards and private copies, late slips, and upkeep's failures.

use std::collections::BTreeSet;
use std::sync::Arc;

mod gamenight_support;

use app::alerts::Problem;
use app::cleanup::{Cleanup, snowflake_at};
use app::config::AppConfig;
use app::interactions::Interactions;
use app::lifecycle::Lifecycle;
use app::memes::{Incoming, MemePosts, Memes};
use app::memeshame::MemeShame;
use app::polls::Polls;
use app::clock::{Clock, parse_ms};
use app::presence::Presence;
use app::testing::{ClockMode, Harness, Options, Reply, Scenario, Stub, lobby_only, no_voice_state};
use app::voice::{OpenOptions, Voice};
use app::attendance::Attendances;
use app::late::LateSlips;
use gamenight_support::{gn, night};
use laravel::db;
use laravel::testing::prelude::*;
use serde_json::{Map, Value, json};

const DAY: &str = "2026-11-06";

async fn now(s: &Scenario) -> i64 {
    s.service::<Clock>().await.now_sec()
}

async fn at(s: &Scenario, sec: i64) {
    s.set_time(&app::clock::iso(sec * 1000)).await;
}

async fn snapshot(s: &Scenario, list: &[(&str, &str)]) {
    let states: Vec<(String, Option<String>)> = list.iter().map(|(u, c)| ((*u).to_owned(), Some((*c).to_owned()))).collect();
    s.service::<Presence>().await.snapshot(&states);
}

async fn sql(text: &str) -> laravel::Result<()> {
    db::default_connection()?.query(sqlx::AssertSqlSafe(text.to_owned())).statement().await?;
    Ok(())
}

#[derive(Debug, PartialEq, Eq, db::FromRow)]
struct R {
    channel_id: String,
    game: String,
    archived_at: Option<i64>,
}

async fn rooms() -> laravel::Result<Vec<R>> {
    db::query!("SELECT channel_id, game, archived_at FROM rooms").select_as::<R>().await
}

async fn ids() -> laravel::Result<Vec<String>> {
    Ok(rooms().await?.into_iter().map(|r| r.channel_id).collect())
}

async fn event_end() -> laravel::Result<Option<i64>> {
    Ok(db::query!("SELECT event_end FROM game_nights WHERE day = {DAY}").select_as::<Option<i64>>().await?.into_iter().next().flatten())
}

async fn message_ids(day: &str) -> laravel::Result<(Option<String>, Option<String>)> {
    #[derive(db::FromRow)]
    struct N {
        message_id: Option<String>,
        nudge_id: Option<String>,
    }
    let n = db::query!("SELECT message_id, nudge_id FROM game_nights WHERE day = {day}").select_one_as::<N>().await?.expect("the night");
    Ok((n.message_id, n.nudge_id))
}

/// A night with an event ending in 5 minutes, and its busy room.
async fn night_with_event(t0: i64) -> laravel::Result<()> {
    let (start, end, seen) = (t0 - 3600, t0 + 300, t0 - 60);
    db::query!("INSERT INTO game_nights (day, stage, game, start_at, reminded, event_id, event_end) VALUES ({DAY}, 'set', 'R.E.P.O.', {start}, true, 'ev1', {end})").insert().await?;
    db::query!("INSERT INTO rooms (channel_id, game, day, created_at, last_seen) VALUES ('r1', 'R.E.P.O.', {DAY}, {start}, {seen})").insert().await?;
    Ok(())
}

fn set(ids: &[&str]) -> BTreeSet<String> {
    ids.iter().map(|s| (*s).to_owned()).collect()
}

fn ms(at: &str) -> i64 {
    parse_ms(at)
}

/// `{deleted, kept}` (and the rest) as `toEqual` compares it.
fn map(v: Value) -> Map<String, Value> {
    v.as_object().cloned().unwrap_or_default()
}

/// The bot is "bot"; the game channel's history is `page(path)`.
fn history(s: &Scenario, page: impl Fn(&str) -> Reply + Send + Sync + 'static) {
    s.answer_with(move |c| {
        if c.path == "/users/@me" {
            return Some(Reply::json(json!({ "id": "bot" })));
        }
        (c.method == "GET" && c.path.starts_with("/channels/gn/messages")).then(|| page(&c.path))
    });
}

fn bot(id: &str) -> Value {
    json!({ "id": id, "author": { "id": "bot" } })
}

/// A failure of ours as the test's error (`expect(…).rejects`'s counterpart is `expect_err`).
fn ours<T>(r: Result<T, Problem>) -> laravel::Result<T> {
    r.map_err(|e| laravel::Error::msg(e.detail().to_owned()))
}

/// A pool meme as the fetcher sends it.
fn pooled(id: &str, title: &str, published: &str, rank: f64) -> Incoming {
    Incoming {
        id: Some(id.into()),
        title: Some(title.into()),
        image: Some("i".into()),
        link: Some("l".into()),
        author: Some("a".into()),
        published: Some(published.into()),
        rank: Some(rank),
    }
}

async fn ingest(s: &Scenario, list: &[Incoming]) -> laravel::Result<usize> {
    s.service::<Memes>().await.ingest(list).await
}

async fn interaction(s: &Scenario, i: &Value) -> laravel::Result<Value> {
    let x: Arc<Interactions> = s.service::<Interactions>().await.into();
    ours(x.handle(i).await)
}

/// Five daily memes, posted on the five days before Friday (`fiveDailyMemes`).
async fn five_daily_memes() -> laravel::Result<()> {
    for i in 0..5 {
        let (id, day, published, posted_at, message_id) = (format!("t3_d{i}"), format!("2026-11-0{}", 5 - i), format!("2026-11-0{}T08:00:00Z", 5 - i), format!("2026-11-0{}T10:00:00.000Z", 5 - i), format!("msg{i}"));
        db::query!(
            "INSERT INTO memes (id, title, image, link, author, published, ingested_at, post_kind, day, posted_at, channel_id, message_id)
             VALUES ({id}, 'd', 'i', 'l', 'u', {published}, 'x', 'daily', {day}, {posted_at}, 'memes', {message_id})"
        )
        .insert()
        .await?;
    }
    Ok(())
}

async fn vote(s: &Scenario, meme: &str, user: &str, kind: &str) -> laravel::Result<()> {
    s.service::<Memes>().await.cast_vote(meme, user, kind).await?;
    Ok(())
}

async fn shame(s: &Scenario) -> Arc<MemeShame> {
    s.service::<MemeShame>().await.into()
}

async fn slackers(s: &Scenario) -> laravel::Result<Vec<(String, usize)>> {
    Ok(shame(s).await.slackers(None).await?.1.into_iter().map(|x| (x.user, x.missed)).collect())
}

/// The test's signer: the private half of `TEST_PUBLIC_KEY`.
fn sign(body: &str, ts: &str) -> String {
    use ed25519_dalek::{Signer, SigningKey};
    hex::encode(SigningKey::from_bytes(&[7; 32]).sign(format!("{ts}{body}").as_bytes()).to_bytes())
}

fn boom() -> Reply {
    Reply::status(500, json!({ "message": "boom" }))
}

/// A tap on the card (or on b's private copy), `settle`d after each when `settled`.
async fn clicks(s: &Scenario, settled: bool) -> laravel::Result<()> {
    gn(s).await.start_night(Some("a"), false, None).await?;
    let click = |flags: i64, cid: &str| json!({ "type": 3, "token": "tok", "data": { "custom_id": cid, "component_type": 2 }, "message": { "flags": flags }, "member": { "user": { "id": "b", "username": "b" } } });
    let yes = format!("gn:{DAY}:yes");
    let from_card = interaction(s, &click(1 << 15, &yes)).await?;
    if settled {
        let _ = s.settle().await;
    }
    assert_eq!(from_card["type"], json!(4)); // a new message…
    assert_eq!(from_card["data"]["flags"].as_i64().unwrap_or(0) & 64, 64); // …only b sees
    let from_copy = interaction(s, &click((1 << 15) | 64, &yes)).await?;
    if settled {
        let _ = s.settle().await;
    }
    assert_eq!(from_copy["type"], json!(7)); // edits b's copy
    // a refusal on your panel shows in the panel, not as one more message
    let refused = interaction(s, &click((1 << 15) | 64, &format!("gn:{DAY}:late:15"))).await?;
    assert_eq!(refused["type"], json!(7));
    assert!(refused["data"].to_string().contains("⚠️ Nothing's locked in yet"), "{refused}");
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn paths() {
    let options = Options {
        tables: vec!["game_night_votes", "night_attendance", "rooms", "game_nights", "chases", "votes", "memes", "users", "recaps", "roast_bags", "polls", "panels"],
        discord: Some(Stub { first_id: 5000, routes: vec![no_voice_state(), lobby_only()], ..Stub::default() }),
        clock: ClockMode::At("2026-11-06T15:00:00Z"), // Friday 17:00 in Vilnius
        ..Options::default()
    };
    Harness::run("paths.test.json", options, async |h| {
        h.scenario("HTTP: health, signatures, admin auth, ingest", async |s| {
            // the test's key pair, so a correctly signed request gets through and a forged one doesn't
            s.app.swap(AppConfig { discord_public_key: app::testing::TEST_PUBLIC_KEY.into(), ..s.config().clone() });
            let lifecycle = s.service::<Lifecycle>().await;
            lifecycle.set_leader(true);
            let ping = json!({ "type": 1 }).to_string();
            let signed = |ts: &'static str| s.app.post("/interactions").header("content-type", "application/json").header("x-signature-ed25519", sign(&ping, "42")).header("x-signature-timestamp", ts).body(ping.clone());
            signed("42").await.assert_status(200).assert_exact_json(json!({ "type": 1 }));
            signed("43").await.assert_status(401);
            let health = s.app.get("/health").await;
            assert_eq!((health.status().as_u16(), health.json()["ok"].clone()), (200, json!(true)));
            s.app.post("/admin/register").await.assert_status(401);
            s.app.post("/ingest").token("a").await.assert_status(401); // admin secret isn't the ingest secret
            s.app.post("/admin/mark-posted").token("a").json(json!({ "ids": ["t3_old"] })).await.assert_exact_json(json!({ "ok": true }));
            assert_eq!(s.service::<Memes>().await.get("t3_old").await?.expect("marked").post_kind.as_deref(), Some("request"));
            let meme = json!({ "id": "t3_x", "title": "x", "image": "i", "link": "l", "author": "a", "published": "2026-11-05T00:00:00Z", "rank": 1 });
            let dupe = json!({ "id": "t3_x", "title": "dupe", "image": "i", "link": "l", "author": "a", "published": "2026-11-05T00:00:00Z", "rank": 1 });
            let ing = s.app.post("/ingest").token("i").json(json!({ "memes": [meme, dupe] })).await;
            assert_eq!(ing.json()["ingested"], json!(1));
            lifecycle.set_leader(false);
            lifecycle.mark_shutting_down();
            s.app.get("/health").await.assert_status(503);
            Ok(())
        })
        .await;
        h.scenario("/meme summons a pool meme once, and says so when the well is dry", async |s| {
            ingest(s, &[pooled("t3_m", "M", "2026-11-03T08:00:00Z", 3.0)]).await?;
            let i = json!({ "type": 2, "token": "tok", "data": { "name": "meme" }, "member": { "user": { "id": "a", "username": "a" } } });
            let r = interaction(s, &i).await?;
            assert!(r["data"]["components"][0]["components"][0]["content"].as_str().unwrap_or_default().contains("Summoned by <@a>"), "{r}");
            let dry = interaction(s, &i).await?;
            assert!(dry["data"]["content"].as_str().unwrap_or_default().contains("well is dry"), "{dry}");
            Ok(())
        })
        .await;
        h.scenario("the one-hour re-nudge, a card deleted by hand, refreshing open cards, the plan picker", async |s| {
            let g = gn(s).await;
            g.start_night(Some("a"), false, None).await?;
            at(s, now(s).await + 3601).await;
            let done = g.maintain().await?;
            assert_eq!(done.get(&format!("renudged {DAY}")), Some(&json!(["b", "c"])), "{done:?}");
            s.answer_with(|c| (c.method == "PATCH" && c.path.contains("/messages/")).then(|| Reply::status(404, json!({ "message": "Unknown Message" }))));
            g.refresh_open().await?;
            assert_eq!(night(DAY).await?.message_id, None); // forgotten, so it gets reposted
            s.answer_with(|_| None);
            assert_eq!(g.retry_cards().await?, vec![DAY.to_owned()]);
            assert!(night(DAY).await?.message_id.is_some());
            let picker = g.plan_picker_card().await?.to_string();
            assert!(picker.contains("Plan a game night"), "{picker}");
            assert!(picker.contains("🗳️"), "{picker}"); // today already has a poll
            Ok(())
        })
        .await;
        h.scenario("exact starts: a failed start ping releases the claim for a retry", async |s| {
            let g = gn(s).await;
            let start = now(s).await + 30;
            db::query!("INSERT INTO game_nights (day, stage, game, start_at, reminded) VALUES ({DAY}, 'set', 'R.E.P.O.', {start}, false)").insert().await?;
            db::query!("INSERT INTO games (name, emoji, added_at) VALUES ('R.E.P.O.', '📦', 'x') ON CONFLICT DO NOTHING").insert().await?;
            assert_eq!(g.upcoming(start + 10).await?.into_iter().map(|n| n.day).collect::<Vec<_>>(), vec![DAY.to_owned()]);
            at(s, start).await;
            s.answer_with(|c| (c.method == "POST" && c.path.ends_with("/messages")).then(boom));
            assert!(!g.maintain().await?.contains_key("reminded"));
            assert!(!night(DAY).await?.reminded);
            s.answer_with(|_| None);
            assert_eq!(g.maintain().await?.get("reminded"), Some(&json!(DAY)));
            Ok(())
        })
        .await;
        h.scenario("a roast that fails to post is retried", async |s| {
            let g = gn(s).await;
            g.start_night(Some("a"), false, None).await?;
            s.answer_with(|c| {
                let roast = c.body.as_ref().and_then(|b| b.get("content")).and_then(Value::as_str).is_some_and(|t| t.starts_with('🔥'));
                (c.method == "POST" && c.path.ends_with("/messages") && roast).then(boom)
            });
            s.set_time("2026-11-06T18:00:00Z").await;
            let _ = g.maintain().await; // (a failure here is expected and doesn't matter)
            assert_eq!(night(DAY).await?.roasted_at, None);
            s.answer_with(|_| None);
            assert_eq!(g.due_roasts().await?, vec![DAY.to_owned()]);
            Ok(())
        })
        .await;
        h.scenario("late slips: a failed post releases the claim; the slip renders", async |s| {
            let late = s.service::<LateSlips>().await;
            let start = now(s).await - 700;
            db::query!("INSERT INTO game_nights (day, stage, game, start_at, reminded) VALUES ({DAY}, 'set', 'R.E.P.O.', {start}, true)").insert().await?;
            db::query!("INSERT INTO rooms (channel_id, game, day, created_at) VALUES ('room1', 'R.E.P.O.', {DAY}, {start})").insert().await?;
            s.answer_with(|c| (c.method == "POST" && c.path.ends_with("/messages")).then(boom));
            assert!(late.watch().await?.is_empty());
            assert!(db::query!("SELECT user_id FROM night_attendance").select().await?.is_empty());
            s.answer_with(|_| None);
            assert_eq!(late.watch().await?.get("slipped"), Some(&json!(["a", "b", "c"])));
            let slip = s.service::<Attendances>().await.render(DAY, "a").await?.to_string();
            assert!(slip.contains("Running late?"), "{slip}");
            assert!(slip.contains("<#room1>"), "{slip}");
            Ok(())
        })
        .await;
        h.scenario("daily post: a failed post gives the meme back to the pool", async |s| {
            let memes = s.service::<Memes>().await;
            let posts = s.service::<MemePosts>().await;
            s.set_time("2026-11-06T11:00:00Z").await;
            ingest(s, &[pooled("t3_d", "D", "2026-11-05T08:00:00Z", 1.0)]).await?;
            s.answer_with(|c| (c.method == "POST" && c.path.ends_with("/messages")).then(boom));
            posts.post_daily().await.expect_err("the post failed");
            assert_eq!(memes.get("t3_d").await?.expect("t3_d").post_kind, None);
            s.answer_with(|_| None);
            assert_eq!(ours(posts.post_daily().await)?["posted"], json!("t3_d"));
            Ok(())
        })
        .await;
        h.scenario("Meme of the Week: top voter and longest streak, posted once", async |s| {
            let memes = s.service::<Memes>().await;
            let posts = s.service::<MemePosts>().await;
            ingest(s, &[pooled("t3_w", "W", "2026-11-05T08:00:00Z", 1.0)]).await?;
            assert!(memes.claim("t3_w", "daily", Some("2026-11-05"), None).await); // posted Friday
            vote(s, "t3_w", "a", "fire").await?;
            s.set_time("2026-11-07T12:00:00Z").await;
            memes.bump_streak("a", "A").await?;
            s.set_time("2026-11-08T18:05:00Z").await; // Sunday 18:05 UTC
            assert_eq!(ours(posts.weekly_recap().await)?, json!({ "posted": "week:2026-11-08" }));
            let post = s.calls().into_iter().find(|c| c.method == "POST" && c.body.as_ref().is_some_and(|b| b.to_string().contains("Meme of the Week"))).expect("the recap");
            assert!(post.body.as_ref().unwrap().to_string().contains("Most votes: <@a> (1)"));
            assert_eq!(ours(posts.weekly_recap().await)?["skipped"], json!("already posted"));
            assert_eq!(memes.top_voter("2026-11-01", "2026-11-09").await?, Some(("a".to_owned(), 1)));
            assert_eq!(memes.longest_live_streak().await?, Some(("a".to_owned(), 1))); // voted Saturday, still alive Sunday
            Ok(())
        })
        .await;
        h.scenario("polls remember their message", async |s| {
            let polls = s.service::<Polls>().await;
            let id = polls.create("a", "Q?", "").await?;
            polls.set_message(id, Some("ch"), "msg").await?;
            let p = db::query!("SELECT channel_id, message_id, options FROM polls WHERE id = {id}").select_one().await?.expect("the poll");
            let got = (p.try_get::<Option<String>>("channel_id")?, p.try_get::<Option<String>>("message_id")?, p.try_get::<Value>("options")?);
            assert_eq!(got, (Some("ch".to_owned()), Some("msg".to_owned()), json!(["👍 Yes", "👎 No"])));
            Ok(())
        })
        .await;

        h.scenario("rooms: a hand-deleted room is recreated; a failed creation leaves no placeholder", async |s| {
            let voice = s.service::<Voice>().await;
            snapshot(s, &[]).await;
            let first = voice.open_room("R.E.P.O.", Some("📦"), OpenOptions::default()).await?;
            let gone = format!("/channels/{}", first.channel_id);
            s.answer_with(move |c| (c.method == "GET" && c.path == gone).then(|| Reply::status(404, json!({ "message": "Unknown Channel" }))));
            let second = voice.open_room("R.E.P.O.", Some("📦"), OpenOptions::default()).await?;
            assert_ne!(second.channel_id, first.channel_id);
            s.answer_with(|c| (c.method == "POST" && c.path.ends_with("/channels")).then(|| Reply::status(500, json!({ "message": "boom" }))));
            assert!(voice.open_room("Palworld", Some("🐑"), OpenOptions::default()).await.is_err());
            assert_eq!(rooms().await?.into_iter().map(|r| r.game).collect::<Vec<_>>(), ["R.E.P.O."]);
            Ok(())
        })
        .await;

        h.scenario("rooms: busy keeps the event alive, empty wraps it up and ends the event", async |s| {
            let voice = s.service::<Voice>().await;
            let t0 = now(s).await;
            night_with_event(t0).await?;
            voice.check_rooms(&set(&["r1"]), Some(t0)).await?;
            assert_eq!(event_end().await?, Some(t0 + 1800)); // pushed back
            let ev = |c: &app::testing::Call| c.method == "PATCH" && c.path.ends_with("/scheduled-events/ev1");
            assert!(s.calls().iter().any(|c| ev(c) && c.body.as_ref().is_some_and(|b| b.get("scheduled_end_time").is_some_and(|v| !v.is_null()))));
            let r = voice.check_rooms(&set(&[]), Some(t0 + 901)).await?;
            assert_eq!(r.archived, ["R.E.P.O."]);
            assert!(s.calls().iter().any(|c| ev(c) && c.body.as_ref().is_some_and(|b| b.get("status") == Some(&json!(3)))));
            assert_eq!(event_end().await?, None); // ended for good
            // back in the same room the next evening (it's revived): there's no event left to push back
            db::query!("UPDATE rooms SET archived_at = NULL WHERE channel_id = 'r1'").update().await?;
            let before = s.calls().len();
            voice.check_rooms(&set(&["r1"]), Some(t0 + 86400)).await?;
            assert!(!s.calls()[before..].iter().any(|c| c.path.contains("/scheduled-events/")));
            Ok(())
        })
        .await;

        h.scenario("rooms: an event ended by hand (or deleted) is let go quietly; other refusals still alert", async |s| {
            let voice = s.service::<Voice>().await;
            let t0 = now(s).await;
            let finished = json!({ "message": "Invalid Form Body", "code": 50035, "errors": { "scheduled_end_time": { "_errors": [{ "code": "GUILD_SCHEDULED_EVENT_SCHEDULE_INVALID_END_BY_STATUS", "message": "Cannot update end time of finished event." }] } } });
            for (answer, status, alerted) in [
                (finished, 400, false),
                (json!({ "message": "Unknown Guild Scheduled Event", "code": 10070 }), 404, false),
                (json!({ "message": "Missing Permissions", "code": 50013 }), 403, true),
            ] {
                db::query!("DELETE FROM rooms").delete().await?;
                db::query!("DELETE FROM game_nights").delete().await?;
                night_with_event(t0).await?;
                let calls_before = s.calls().len();
                let logs_before = s.logs().len();
                s.answer_with(move |c| (c.method == "PATCH" && c.path.ends_with("/scheduled-events/ev1")).then(|| Reply::status(status, answer.clone())));
                voice.check_rooms(&set(&["r1"]), Some(t0)).await?;
                voice.check_rooms(&set(&["r1"]), Some(t0 + 60)).await?;
                let said = s.logs()[logs_before..].join(" ");
                assert_eq!(said.contains("extending the Discord event failed"), alerted);
                // a finished event is tried once and forgotten; a real failure keeps its end and tries again
                assert_eq!(event_end().await?, if alerted { Some(t0 + 300) } else { None });
                let tries = s.calls()[calls_before..].iter().filter(|c| c.path.ends_with("/scheduled-events/ev1")).count();
                assert_eq!(tries, if alerted { 2 } else { 1 });
            }
            Ok(())
        })
        .await;

        h.scenario("room upkeep: stale placeholders, hand-deleted rooms, revivals, 3-day deletion", async |s| {
            let t0 = now(s).await;
            let (old, busy_c, busy_a, stale_c, stale_a) = (t0 - 600, t0 - 9999, t0 - 100, t0 - 9 * 86400, t0 - 4 * 86400);
            db::query!(
                "INSERT INTO rooms (channel_id, game, created_at, archived_at) VALUES ('pending:old', 'Old', {old}, NULL), ('gone', 'Gone', {t0}, NULL), ('busy', 'Busy', {busy_c}, {busy_a}), ('stale', 'Stale', {stale_c}, {stale_a}), ('vanished', 'Vanished', {stale_c}, {stale_a})"
            )
            .insert()
            .await?;
            s.answer_with(|c| {
                if c.method == "GET" && c.path.ends_with("/channels") {
                    let mut list = vec![json!({ "id": "lobby", "type": 2, "parent_id": "voice", "position": 0, "name": "Lobby" }), json!({ "id": "archive", "type": 4, "position": 9, "name": "🗄️ Recent games" })];
                    for (i, id) in ["busy", "stale", "vanished"].iter().enumerate() {
                        list.push(json!({ "id": id, "type": 2, "parent_id": "archive", "position": i + 1, "name": id }));
                    }
                    return Some(Reply::json(Value::Array(list)));
                }
                (c.method == "DELETE" && c.path == "/channels/vanished").then(|| Reply::status(404, json!({ "message": "Unknown Channel" })))
            });
            snapshot(s, &[("a", "busy")]).await;
            let done = s.service::<Voice>().await.maintain_rooms().await?;
            // (a 404 while deleting means it's already gone, which is what we wanted)
            assert_eq!(done.get("forgotten"), Some(&json!(["Gone"])));
            assert_eq!(done.get("revived"), Some(&json!(["Busy"])));
            assert_eq!(done.get("deleted"), Some(&json!(["Stale", "Vanished"])));
            assert_eq!(rooms().await?.into_iter().map(|r| (r.channel_id, r.archived_at)).collect::<Vec<_>>(), [("busy".to_owned(), None)]);
            Ok(())
        })
        .await;

        h.scenario("rooms: another click finishing the same room between our look and our claim", async |s| {
            // simulate the other click: the moment our placeholder goes in, its finished room appears
            sql("CREATE OR REPLACE FUNCTION qa_racer() RETURNS trigger AS $$
    BEGIN INSERT INTO rooms (channel_id, game, created_at) VALUES ('real-racer', 'Racer', NEW.created_at); RETURN NEW; END $$ LANGUAGE plpgsql")
            .await?;
            sql("CREATE TRIGGER qa_racer AFTER INSERT ON rooms FOR EACH ROW WHEN (NEW.channel_id = 'pending:racer') EXECUTE FUNCTION qa_racer()").await?;
            snapshot(s, &[]).await;
            let r = s.service::<Voice>().await.open_room("Racer", None, OpenOptions::default()).await?;
            assert_eq!((r.channel_id.as_str(), r.reused), ("real-racer", true));
            assert_eq!(ids().await?, ["real-racer"]); // our placeholder is gone
            assert!(!s.calls().iter().any(|c| c.method == "POST" && c.path.ends_with("/channels"))); // and we made no twin
            sql("DROP TRIGGER qa_racer ON rooms").await?;
            Ok(())
        })
        .await;

        h.scenario("room upkeep: reviving a room whose channel vanished just forgets it", async |s| {
            let t = now(s).await;
            let (c, a) = (t - 9999, t - 100);
            db::query!("INSERT INTO rooms (channel_id, game, created_at, archived_at) VALUES ('ghostroom', 'Ghost', {c}, {a})").insert().await?;
            s.answer_with(|c| {
                if c.method == "GET" && c.path.ends_with("/channels") {
                    return Some(Reply::json(json!([{ "id": "ghostroom", "type": 2, "parent_id": "archive", "position": 1, "name": "x" }])));
                }
                (c.method == "PATCH" && c.path == "/channels/ghostroom").then(|| Reply::status(404, json!({ "message": "Unknown Channel" })))
            });
            snapshot(s, &[("a", "ghostroom")]).await;
            let done = s.service::<Voice>().await.maintain_rooms().await?;
            assert_eq!(done.get("forgotten"), Some(&json!(["Ghost"])));
            assert!(rooms().await?.is_empty());
            Ok(())
        })
        .await;

        h.scenario("clicking the card opens your private copy; clicking your copy updates it in place", async |s| {
            s.race("each tap starts its copy's tracking in the background, and the next tap comes before it has landed", &[("panels", &["message_id"])], true, false);
            clicks(s, false).await
        })
        .await;
        h.scenario("clicking the card opens your private copy; clicking your copy updates it in place (each tap done before the next)", async |s| clicks(s, true).await).await;

        h.scenario("🧹 03:00 sweep: old bot messages go; pins, live cards, recaps and people's messages stay", async |s| {
            let cleanup = s.service::<Cleanup>().await;
            s.set_time("2026-11-06T01:05:00Z").await; // 03:05 Friday
            let old = ms("2026-11-05T15:00:00Z"); // yesterday 17:00
            let fresh = ms("2026-11-06T01:02:00Z"); // after 03:00 today
            let too_old = s.service::<Clock>().await.now_ms() - 20 * 86_400_000;
            let id = |at: i64, n: u64| snowflake_at(at, n);
            let msgs = vec![
                bot(&id(fresh, 0)),                                           // after the cutoff
                bot(&id(old, 1)),                                             // yesterday's card
                bot(&id(old, 2)),                                             // yesterday's nudge
                json!({ "id": id(old, 3), "author": { "id": "bot" }, "pinned": true }), // the HQ panel
                json!({ "id": id(old, 4), "author": { "id": "a" } }),         // a person
                json!({ "id": id(old, 5), "author": { "id": "bot" }, "components": [{ "content": "## 📊 Weekly recap · 2 Nov – 8 Nov" }] }),
                bot(&id(old, 6)),     // the card of a night planned for Saturday
                bot(&id(too_old, 0)), // too old to bulk delete
            ];
            let (m1, m2, m6, m7) = (id(old, 1), id(old, 2), id(old, 6), id(too_old, 0));
            db::query!("INSERT INTO game_nights (day, stage, message_id, nudge_id) VALUES ('2026-11-05', 'off', {m1}, {m2}), ('2026-11-07', 'ask', {m6}, NULL)").insert().await?;
            let page = Value::Array(msgs);
            history(s, move |path| Reply::json(if path.contains("before=") { json!([]) } else { page.clone() }));
            assert_eq!(cleanup.nightly().await?, map(json!({ "deleted": 3, "kept": 1 })));
            let calls = s.calls();
            let bulk = calls.iter().find(|c| c.path.ends_with("/bulk-delete")).expect("a bulk delete");
            let mut got: Vec<String> = serde_json::from_value(bulk.body.as_ref().unwrap()["messages"].clone()).unwrap();
            got.sort();
            let mut want = vec![m1.clone(), m2.clone()];
            want.sort();
            assert_eq!(got, want);
            assert!(calls.iter().any(|c| c.method == "DELETE" && c.path == format!("/channels/gn/messages/{m7}")));
            assert_eq!(message_ids("2026-11-05").await?, (None, None));
            assert_eq!(cleanup.nightly().await?, Map::new()); // once a day
            Ok(())
        })
        .await;

        h.scenario("a meme vote shows who voted what under the bar, without pinging", async |s| {
            let memes = s.service::<Memes>().await;
            ingest(s, &[pooled("t3_v", "V", "2026-11-05T08:00:00Z", 1.0)]).await?;
            memes.claim("t3_v", "daily", Some("2026-11-05"), None).await;
            vote(s, "t3_v", "b", "fire").await?;
            let click = json!({ "type": 3, "token": "tok", "data": { "custom_id": "v:t3_v:lol", "component_type": 2 }, "member": { "user": { "id": "a", "username": "a" } } });
            let r = interaction(s, &click).await?;
            assert!(r["data"].to_string().contains("🔥 <@b> · 😂 <@a>"), "{r}");
            assert_eq!(r["data"]["allowed_mentions"], json!({ "parse": [] }));
            Ok(())
        })
        .await;
        h.scenario("😐 meme slackers: called out at 19:00, once a day, at most every 3 days each", async |s| {
            let shame = shame(s).await;
            five_daily_memes().await?;
            for i in 0..5 {
                vote(s, &format!("t3_d{i}"), "a", "lol").await?; // a votes on everything
            }
            vote(s, "t3_d4", "b", "fire").await?; // b only on the oldest
            vote(s, "t3_d0", "c", "fire").await?; // c voted on the latest only
            vote(s, "t3_d1", "c", "fire").await?; // …and the one before: 2 of 5, not 3 in a row
            s.set_time("2026-11-06T16:30:00Z").await; // 18:30: too early
            assert_eq!(ours(shame.evening().await)?, json!({}));
            s.set_time("2026-11-06T17:05:00Z").await; // 19:05
            assert_eq!(slackers(s).await?.into_iter().map(|x| x.0).collect::<Vec<_>>(), ["b"]);
            assert_eq!(ours(shame.evening().await)?, json!({ "called": ["b"] }));
            let post = s.calls().into_iter().find(|c| c.method == "POST" && c.path == "/channels/memes/messages").expect("the call-out");
            let body = post.body.expect("a body");
            let content = body["content"].as_str().unwrap_or_default();
            assert!(regex::Regex::new(r"^😐 .*<@b>").unwrap().is_match(content), "{content}");
            assert!(!regex::Regex::new(r"\{\w+\}").unwrap().is_match(content), "{content}");
            assert_eq!(body["allowed_mentions"], json!({ "users": ["b"] }));
            assert_eq!(ours(shame.evening().await)?, json!({})); // once a day
            s.set_time("2026-11-07T17:05:00Z").await; // next evening: b's still slacking, but cooling down
            assert_eq!(ours(shame.evening().await)?, json!({}));
            s.set_time("2026-11-09T17:05:00Z").await; // 3 days later: fair game again
            assert_eq!(ours(shame.evening().await)?, json!({ "called": ["b"] }));
            Ok(())
        })
        .await;
        h.scenario("admin: redraw every posted meme with its voters", async |s| {
            let memes = s.service::<Memes>().await;
            ingest(s, &[pooled("t3_r", "R", "2026-11-05T08:00:00Z", 1.0)]).await?;
            memes.claim("t3_r", "daily", Some("2026-11-05"), None).await;
            memes.set_message("t3_r", Some("memes"), "m1").await?;
            vote(s, "t3_r", "c", "dead").await?;
            s.app.post("/admin/refresh-memes").token("a").await.assert_exact_json(json!({ "updated": 1, "failed": [] }));
            let patch = s.calls().into_iter().find(|c| c.method == "PATCH" && c.path == "/channels/memes/messages/m1").expect("the redraw");
            assert!(patch.body.expect("a body").to_string().contains("💀 <@c>"));
            Ok(())
        })
        .await;

        h.scenario("rooms: opening a room brings the Lobby along unless told not to", async |s| {
            let voice = s.service::<Voice>().await;
            snapshot(s, &[("a", "lobby"), ("c", "lobby")]).await;
            let r = voice.open_room("R.E.P.O.", Some("📦"), OpenOptions::default()).await?;
            assert_eq!(r.moved, ["a", "c"]);
            let moves = |from: usize| -> Vec<(String, String)> {
                let mut v: Vec<(String, String)> = s.calls()[from..]
                    .iter()
                    .filter(|c| c.method == "PATCH" && c.path.starts_with("/guilds/guild/members/"))
                    .map(|c| (c.path.rsplit('/').next().unwrap_or_default().to_owned(), c.body_str("channel_id").unwrap_or_default().to_owned()))
                    .collect();
                v.sort();
                v
            };
            assert_eq!(moves(0), [("a".to_owned(), r.channel_id.clone()), ("c".to_owned(), r.channel_id.clone())]);
            let before = s.calls().len();
            let again = voice.open_room("R.E.P.O.", Some("📦"), OpenOptions { moved: false, ..OpenOptions::default() }).await?;
            assert_eq!((again.channel_id.as_str(), again.reused, again.moved.len()), (r.channel_id.as_str(), true, 0));
            assert!(moves(before).is_empty());
            Ok(())
        })
        .await;

        h.scenario("room upkeep: an archived room is deleted 3 days after it was archived, not a second sooner", async |s| {
            let t0 = now(s).await;
            let (c, young, due) = (t0 - 9 * 86400, t0 - 3 * 86400 + 1, t0 - 3 * 86400);
            db::query!("INSERT INTO rooms (channel_id, game, created_at, archived_at) VALUES ('young', 'Young', {c}, {young}), ('due', 'Due', {c}, {due})").insert().await?;
            s.answer_with(|c| {
                (c.method == "GET" && c.path.ends_with("/channels")).then(|| {
                    Reply::json(json!([
                        { "id": "archive", "type": 4, "position": 9, "name": "🗄️ Recent games" },
                        { "id": "young", "type": 2, "parent_id": "archive", "position": 1, "name": "young" },
                        { "id": "due", "type": 2, "parent_id": "archive", "position": 2, "name": "due" },
                    ]))
                })
            });
            snapshot(s, &[]).await;
            assert_eq!(s.service::<Voice>().await.maintain_rooms().await?, map(json!({ "deleted": ["Due"] })));
            assert_eq!(s.calls().iter().filter(|c| c.method == "DELETE").map(|c| c.path.clone()).collect::<Vec<_>>(), ["/channels/due"]);
            assert_eq!(ids().await?, ["young"]);
            Ok(())
        })
        .await;

        h.scenario("rooms: a room Discord won't move to Recent games stays open, and the next check tries again", async |s| {
            let voice = s.service::<Voice>().await;
            let t0 = now(s).await;
            let (c, seen) = (t0 - 7200, t0 - 3600);
            db::query!("INSERT INTO rooms (channel_id, game, created_at, last_seen) VALUES ('r1', 'R.E.P.O.', {c}, {seen})").insert().await?;
            s.answer_with(|c| (c.method == "PATCH" && c.path == "/channels/r1").then(|| Reply::status(403, json!({ "message": "Missing Permissions", "code": 50013 }))));
            assert!(voice.check_rooms(&set(&[]), Some(t0)).await?.archived.is_empty());
            assert_eq!(rooms().await?.into_iter().map(|r| (r.channel_id, r.archived_at)).collect::<Vec<_>>(), [("r1".to_owned(), None)]);
            voice.check_rooms(&set(&[]), Some(t0 + 60)).await?;
            assert_eq!(s.calls().iter().filter(|c| c.method == "PATCH" && c.path == "/channels/r1").count(), 2);
            Ok(())
        })
        .await;

        h.scenario("rooms: a new room Discord won't slot under the Lobby is still known, so the next tap makes no twin", async |s| {
            let voice = s.service::<Voice>().await;
            snapshot(s, &[]).await;
            s.answer_with(|c| (c.method == "PATCH" && c.path == "/guilds/guild/channels").then(|| Reply::status(403, json!({ "message": "Missing Permissions", "code": 50013 }))));
            let e = voice.open_room("Palworld", Some("🐑"), OpenOptions::default()).await.expect_err("refused");
            assert!(e.to_string().contains("403") || e.js().contains("403"), "{e}");
            let made = rooms().await?.into_iter().next().expect("a room");
            assert_eq!((made.game.as_str(), made.channel_id.starts_with("pending:")), ("Palworld", false));
            s.answer_with(|_| None);
            let again = voice.open_room("Palworld", Some("🐑"), OpenOptions::default()).await?;
            assert_eq!((again.channel_id.as_str(), again.reused), (made.channel_id.as_str(), true));
            assert_eq!(s.calls().iter().filter(|c| c.method == "POST" && c.path == "/guilds/guild/channels").count(), 1);
            Ok(())
        })
        .await;

        h.scenario("late: a voice lookup that fails isn't \"already here\"; the ETA goes on a slip", async |s| {
            let attendance = s.service::<Attendances>().await;
            let t0 = now(s).await;
            let (start, created) = (t0 - 600, t0 - 900);
            db::query!("INSERT INTO game_nights (day, stage, game, start_at, reminded, message_id) VALUES ({DAY}, 'set', 'R.E.P.O.', {start}, true, 'card')").insert().await?;
            db::query!("INSERT INTO rooms (channel_id, game, day, created_at) VALUES ('r1', 'R.E.P.O.', {DAY}, {created})").insert().await?;
            s.answer_with(|c| c.path.contains("/voice-states/").then(|| Reply::status(403, json!({ "message": "Missing Access", "code": 50001 }))));
            let said = attendance.declare(DAY, "b", 15).await.map_err(|e| laravel::Error::msg(format!("{e:?}")))?;
            assert!(said.contains("Got it 🏃"), "{said}");
            assert_eq!(s.calls().iter().filter(|c| c.method == "POST" && c.path == "/channels/gn/messages").count(), 1);
            assert_eq!(attendance.etas(DAY).await?.get("b"), Some(&(t0 + 900)));
            Ok(())
        })
        .await;
        h.scenario("late: a slip that won't update still takes the ETA", async |s| {
            let attendance = s.service::<Attendances>().await;
            let t0 = now(s).await;
            let start = t0 - 600;
            db::query!("INSERT INTO game_nights (day, stage, game, start_at, reminded, message_id) VALUES ({DAY}, 'set', 'R.E.P.O.', {start}, true, 'card')").insert().await?;
            db::query!("INSERT INTO night_attendance (day, user_id, state, message_id) VALUES ({DAY}, 'b', 'late', 'slip-b')").insert().await?;
            s.answer_with(|c| (c.method == "PATCH" && c.path == "/channels/gn/messages/slip-b").then(|| Reply::status(404, json!({ "message": "Unknown Message", "code": 10008 }))));
            let said = attendance.declare(DAY, "b", 5).await.map_err(|e| laravel::Error::msg(format!("{e:?}")))?;
            assert!(said.contains("Got it 🏃"), "{said}");
            assert_eq!(attendance.etas(DAY).await?.get("b"), Some(&(t0 + 300)));
            assert!(!s.calls().iter().any(|c| c.method == "POST" && c.path == "/channels/gn/messages")); // no second slip
            Ok(())
        })
        .await;
        h.scenario("a called-off night leaves the slips of people who made it alone", async |s| {
            let t = now(s).await;
            let (start, eta) = (t - 600, t + 600);
            db::query!("INSERT INTO game_nights (day, stage, game, start_at, message_id) VALUES ({DAY}, 'set', 'R.E.P.O.', {start}, 'card')").insert().await?;
            db::query!(
                "INSERT INTO night_attendance (day, user_id, state, message_id, arrived_at, eta) VALUES
                 ({DAY}, 'a', 'arrived', 'slip-a', {t}, NULL), ({DAY}, 'b', 'absent', 'slip-b', NULL, NULL), ({DAY}, 'c', 'eta', 'slip-c', NULL, {eta})"
            )
            .insert()
            .await?;
            s.service::<Attendances>().await.retire_slips(DAY).await?;
            let edits: Vec<(String, String)> = s.calls().into_iter().filter(|c| c.method == "PATCH").map(|c| (c.path.clone(), c.body.map(|b| b.to_string()).unwrap_or_default())).collect();
            let mut paths: Vec<&str> = edits.iter().map(|(p, _)| p.as_str()).collect();
            paths.sort_unstable();
            assert_eq!(paths, ["/channels/gn/messages/slip-b", "/channels/gn/messages/slip-c"]);
            assert!(edits.iter().find(|(p, _)| p.ends_with("slip-c")).is_some_and(|(_, b)| b.contains("Never mind <@c>")), "{edits:?}");
            Ok(())
        })
        .await;
        h.scenario("a night another copy already called off isn't touched again", async |s| {
            let stage_at = now(s).await - 86400;
            db::query!("INSERT INTO game_nights (day, stage, stage_at, message_id, nudge_id) VALUES ('2026-11-05', 'ask', {stage_at}, 'old-card', 'old-nudge')").insert().await?;
            // the other copy flips the stage first: ours finds nothing to flip
            sql("CREATE OR REPLACE FUNCTION qa_lost() RETURNS trigger AS $$ BEGIN RETURN NULL; END $$ LANGUAGE plpgsql").await?;
            sql("CREATE TRIGGER qa_lost BEFORE UPDATE ON game_nights FOR EACH ROW WHEN (NEW.stage = 'off') EXECUTE FUNCTION qa_lost()").await?;
            let r = gn(s).await.close_stale().await;
            sql("DROP TRIGGER qa_lost ON game_nights").await?;
            r?;
            assert!(!s.calls().iter().any(|c| c.method == "DELETE"));
            let n = night("2026-11-05").await?;
            assert_eq!((n.stage.as_str(), n.nudge_id.as_deref()), ("ask", Some("old-nudge")));
            Ok(())
        })
        .await;
        h.scenario("a card that won't post is reported, and its claim kept", async |s| {
            s.answer_with(|c| (c.method == "POST" && c.path == "/channels/gn/messages").then(|| Reply::status(403, json!({ "message": "Missing Access", "code": 50001 }))));
            let err = gn(s).await.start_night(None, true, None).await.expect_err("the post fails");
            assert!(format!("{err:?}").contains("403"), "{err:?}");
            let said = s.logs().join(" ");
            assert!(said.contains("posting the game-night card failed"), "{said}");
            let n = night(DAY).await?;
            assert_eq!((n.stage.as_str(), n.message_id), ("ask", None));
            Ok(())
        })
        .await;
        h.scenario("no reminders before 09:00: a waiting card is re-nudged from 09:00 on", async |s| {
            let g = gn(s).await;
            let stage_at = gamenight_support::wall(s, 2026, 11, 6, 20, 0);
            db::query!("INSERT INTO game_nights (day, stage, message_id, stage_at, started_by) VALUES ('2026-11-07', 'ask', 'card-sat', {stage_at}, 'a')").insert().await?;
            db::query!("INSERT INTO game_night_votes (day, stage, user_id, choice, voted_at) VALUES ('2026-11-07', 'ask', 'a', 'yes', '2026-11-06T18:00:00.000Z')").insert().await?;
            s.set_time("2026-11-07T06:30:00Z").await; // Saturday 08:30 in Vilnius
            g.maintain().await?;
            assert!(!s.calls().iter().any(|c| c.method == "POST"));
            s.set_time("2026-11-07T07:00:00Z").await; // 09:00
            g.maintain().await?;
            let ping = s.calls().into_iter().find(|c| c.method == "POST").expect("the re-nudge");
            assert_eq!(gamenight_support::content(&ping), "<@b> <@c> ⏳ still waiting on you: are you in tonight? ⬆️");
            Ok(())
        })
        .await;
        h.scenario("one night's trouble doesn't hold up the other's upkeep", async |s| {
            let t = now(s).await;
            db::query!("INSERT INTO game_nights (day, stage, game, message_id, stage_at) VALUES ({DAY}, 'time', 'R.E.P.O.', 'card-a', {t}), ('2026-11-07', 'time', 'R.E.P.O.', 'card-b', {t})").insert().await?;
            s.answer_with(|c| (c.method == "PATCH" && c.path == "/channels/gn/messages/card-a").then(|| Reply::status(403, json!({ "message": "Missing Access", "code": 50001 }))));
            let done = gn(s).await.maintain().await?; // 17:00: the quarter-hourly refresh of the times
            let failed = done.get(&format!("failed {DAY}")).map(Value::to_string).unwrap_or_default();
            assert!(failed.contains("403"), "{done:?}");
            assert!(s.calls().iter().any(|c| c.method == "PATCH" && c.path == "/channels/gn/messages/card-b"));
            Ok(())
        })
        .await;
        h.scenario("a start the timer missed is caught up within half an hour", async |s| {
            let start = now(s).await - 20 * 60;
            db::query!("INSERT INTO game_nights (day, stage, game, start_at, message_id, reminded) VALUES ({DAY}, 'set', 'R.E.P.O.', {start}, 'card', false)").insert().await?;
            snapshot(s, &[]).await;
            assert_eq!(gn(s).await.maintain().await?.get("reminded"), Some(&json!(DAY)));
            assert!(night(DAY).await?.reminded);
            Ok(())
        })
        .await;
        h.scenario("the start times on an open card are refreshed every quarter hour", async |s| {
            let g = gn(s).await;
            let t = now(s).await;
            db::query!("INSERT INTO game_nights (day, stage, game, message_id, stage_at) VALUES ({DAY}, 'time', 'R.E.P.O.', 'card', {t})").insert().await?;
            let edits = || s.calls().iter().filter(|c| c.method == "PATCH" && c.path == "/channels/gn/messages/card").count();
            s.set_time("2026-11-06T15:10:00Z").await; // 17:10
            g.maintain().await?;
            assert_eq!(edits(), 0);
            s.set_time("2026-11-06T15:15:00Z").await; // 17:15
            g.maintain().await?;
            assert_eq!(edits(), 1);
            Ok(())
        })
        .await;
        h.scenario("the start ping goes out on the start's second, not before", async |s| {
            use app::scheduler::{StandDown, Starts, Upcoming};
            use std::sync::atomic::{AtomicI64, Ordering};
            s.race(
                "runs on the real clock, so its times differ from run to run",
                &[("game_nights", &["start_at", "stage_at"]), ("rooms", &["created_at", "last_seen"]), ("night_attendance", &["arrived_at"])],
                false,
                true,
            );
            // (Node ran this one on the live clock; here the frozen clock, whose sleeps are real: the
            // ping's time is the frozen start plus the real time gone by)
            let (t0, began) = (s.service::<Clock>().await.now_ms(), std::time::Instant::now());
            let start = now(s).await + 1;
            db::query!("INSERT INTO game_nights (day, stage, game, start_at, message_id, reminded) VALUES ({DAY}, 'set', 'R.E.P.O.', {start}, 'card', false)").insert().await?;
            snapshot(s, &[]).await;
            let ping_at = Arc::new(AtomicI64::new(0));
            let seen = ping_at.clone();
            s.answer_with(move |c| {
                let starts_now = c.body.as_ref().and_then(|b| b.get("content")).and_then(Value::as_str).is_some_and(|t| t.contains("starts now"));
                if c.method == "POST" && c.path == "/channels/gn/messages" && starts_now {
                    seen.store(t0 + i64::try_from(began.elapsed().as_millis()).unwrap_or(0), Ordering::SeqCst);
                }
                None
            });
            let starts = s.service::<dyn Starts>().await;
            let n = Upcoming { day: DAY.into(), start_at: start, game: "R.E.P.O.".into() };
            assert!(starts.start_on_time(n, StandDown::never()).await.map_err(|e| laravel::Error::msg(format!("{e:?}")))?);
            assert!(ping_at.load(Ordering::SeqCst) >= start * 1000, "{} < {}", ping_at.load(Ordering::SeqCst), start * 1000);
            Ok(())
        })
        .await;
        // the merge is WP6's (`Spontaneous::absorb`, silent until then): the start itself, and what it writes, here
        h.stand_in("a start whose unplanned session can't be merged still happens", "WP6: spontaneous play (the merge)", async |s| {
            let start = now(s).await - 60;
            db::query!("INSERT INTO game_nights (day, stage, game, start_at, message_id, reminded) VALUES ({DAY}, 'set', 'R.E.P.O.', {start}, 'card', false)").insert().await?;
            sql("CREATE OR REPLACE FUNCTION qa_fail() RETURNS trigger AS $$ BEGIN RAISE EXCEPTION 'sessions are down'; END $$ LANGUAGE plpgsql").await?;
            sql("CREATE TRIGGER qa_fail BEFORE UPDATE ON sessions FOR EACH STATEMENT EXECUTE FUNCTION qa_fail()").await?;
            snapshot(s, &[]).await;
            let done = gn(s).await.maintain().await;
            let said = s.logs().join(" ");
            sql("DROP TRIGGER qa_fail ON sessions").await?;
            assert_eq!(done?.get("reminded"), Some(&json!(DAY)));
            assert!(night(DAY).await?.reminded);
            assert!(!said.contains("the start ping failed"), "{said}");
            Ok(())
        })
        .await;
        h.scenario("late: someone who arrived and wandered back to the Lobby is left there", async |s| {
            let t = now(s).await;
            let (start, created, arrived) = (t - 300, t - 400, t - 200);
            db::query!("INSERT INTO game_nights (day, stage, game, start_at, reminded, message_id) VALUES ({DAY}, 'set', 'R.E.P.O.', {start}, true, 'card')").insert().await?;
            db::query!("INSERT INTO rooms (channel_id, game, day, created_at) VALUES ('r1', 'R.E.P.O.', {DAY}, {created})").insert().await?;
            db::query!("INSERT INTO night_attendance (day, user_id, state, arrived_at) VALUES ({DAY}, 'a', 'arrived', {arrived})").insert().await?;
            snapshot(s, &[("a", "lobby")]).await;
            s.service::<LateSlips>().await.watch().await?;
            assert!(!s.calls().iter().any(|c| c.method == "PATCH" && c.path == "/guilds/guild/members/a"));
            Ok(())
        })
        .await;
        h.scenario("late: a latecomer the bot can't move into the room isn't counted as here", async |s| {
            let t = now(s).await;
            let (start, created) = (t - 300, t - 400);
            db::query!("INSERT INTO game_nights (day, stage, game, start_at, reminded, message_id) VALUES ({DAY}, 'set', 'R.E.P.O.', {start}, true, 'card')").insert().await?;
            db::query!("INSERT INTO rooms (channel_id, game, day, created_at) VALUES ('r1', 'R.E.P.O.', {DAY}, {created})").insert().await?;
            snapshot(s, &[("a", "lobby")]).await;
            s.answer_with(|c| (c.method == "PATCH" && c.path == "/guilds/guild/members/a").then(|| Reply::status(403, json!({ "message": "Missing Permissions", "code": 50013 }))));
            s.service::<LateSlips>().await.watch().await?;
            let said = s.logs().join(" ");
            assert!(said.contains("latecomer upkeep failed"), "{said}");
            assert!(db::query!("SELECT day FROM night_attendance WHERE user_id = 'a'").select().await?.is_empty());
            Ok(())
        })
        .await;
        h.scenario("a poll: tapping your answer again takes your vote back", async |s| {
            let polls = s.service::<Polls>().await;
            let id = polls.create("a", "Pizza?", "").await?;
            polls.act(id, "a", "0").await?;
            let votes = async || db::query!("SELECT count(*)::int FROM poll_votes WHERE poll_id = {id}").scalar::<i32>().await;
            assert_eq!(votes().await?, Some(1));
            let back = polls.act(id, "a", "0").await?;
            assert_eq!((back.notice.as_deref(), back.update), (Some("🗳️ Took your vote back."), true));
            assert_eq!(votes().await?, Some(0));
            Ok(())
        })
        .await;

        h.scenario("🧹 a sweep that fails is tried again the next minute", async |s| {
            let cleanup = s.service::<Cleanup>().await;
            s.set_time("2026-11-06T01:05:00Z").await; // 03:05 Friday
            let old = snowflake_at(ms("2026-11-05T15:00:00Z"), 1);
            let down = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
            let d = down.clone();
            history(s, move |_| {
                if d.load(std::sync::atomic::Ordering::SeqCst) {
                    Reply::status(403, json!({ "message": "Missing Access", "code": 50001 }))
                } else {
                    Reply::json(json!([bot(&old)]))
                }
            });
            let e = cleanup.nightly().await.expect_err("403");
            assert!(e.to_string().contains("403") || e.js().contains("403"), "{e}");
            down.store(false, std::sync::atomic::Ordering::SeqCst);
            s.set_time("2026-11-06T01:06:00Z").await;
            assert_eq!(cleanup.nightly().await?, map(json!({ "deleted": 1, "kept": 0 })));
            Ok(())
        })
        .await;

        h.scenario("🧹 the sweep goes back page by page, 100 at a time", async |s| {
            s.set_time("2026-11-06T01:05:00Z").await;
            let old = ms("2026-11-05T15:00:00Z");
            let first: Vec<Value> = (0..100).map(|i| bot(&snowflake_at(old, 200 - i))).collect(); // newest first
            let second = json!([bot(&snowflake_at(old, 1))]);
            let marker = format!("before={}", snowflake_at(old, 101));
            let first = Value::Array(first);
            history(s, move |path| Reply::json(if path.contains(&marker) { second.clone() } else { first.clone() }));
            let r = s.service::<Cleanup>().await.sweep(ms("2026-11-06T01:00:00Z")).await?;
            assert_eq!((r.deleted, r.kept), (101, 0));
            Ok(())
        })
        .await;

        h.scenario("🧹 a night that ended before 03:00 goes in that sweep, however late it started", async |s| {
            s.set_time("2026-11-06T01:05:00Z").await; // 03:05 Friday
            let card = snowflake_at(ms("2026-11-05T17:00:00Z"), 1);
            // started 01:30, everyone left: its room wrapped up at 02:40
            let (start, archived) = (ms("2026-11-05T23:30:00Z") / 1000, ms("2026-11-06T00:40:00Z") / 1000);
            db::query!("INSERT INTO game_nights (day, stage, game, start_at, reminded, message_id) VALUES ('2026-11-05', 'set', 'R.E.P.O.', {start}, true, {card})").insert().await?;
            db::query!("INSERT INTO rooms (channel_id, game, day, created_at, archived_at) VALUES ('repo', 'R.E.P.O.', '2026-11-05', {start}, {archived})").insert().await?;
            history(s, move |_| Reply::json(json!([bot(&card)])));
            let r = s.service::<Cleanup>().await.sweep(ms("2026-11-06T01:00:00Z")).await?;
            assert_eq!((r.deleted, r.kept), (1, 0));
            Ok(())
        })
        .await;

        h.scenario("🧹 a night still going at 03:00 keeps its card, and a catch-up sweep takes it once it has ended", async |s| {
            let cleanup = s.service::<Cleanup>().await;
            s.set_time("2026-11-06T01:05:00Z").await; // 03:05 Friday
            let card = snowflake_at(ms("2026-11-05T17:00:00Z"), 1);
            let start = ms("2026-11-05T23:30:00Z") / 1000;
            db::query!("INSERT INTO game_nights (day, stage, game, start_at, reminded, message_id) VALUES ('2026-11-05', 'set', 'R.E.P.O.', {start}, true, {card})").insert().await?;
            db::query!("INSERT INTO rooms (channel_id, game, day, created_at) VALUES ('repo', 'R.E.P.O.', '2026-11-05', {start})").insert().await?;
            let gone = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let g = gone.clone();
            let mine = format!("/channels/gn/messages/{card}");
            s.answer_with(move |c| {
                if c.path == "/users/@me" {
                    return Some(Reply::json(json!({ "id": "bot" })));
                }
                if c.method == "GET" && c.path.starts_with("/channels/gn/messages") {
                    return Some(Reply::json(if g.load(std::sync::atomic::Ordering::SeqCst) { json!([]) } else { json!([bot(&card)]) }));
                }
                if c.method == "DELETE" && c.path == mine {
                    g.store(true, std::sync::atomic::Ordering::SeqCst);
                }
                None
            });
            assert_eq!(cleanup.nightly().await?, map(json!({ "deleted": 0, "kept": 1 }))); // still playing: kept
            s.set_time("2026-11-06T01:30:00Z").await;
            assert_eq!(cleanup.nightly().await?, Map::new()); // still going: nothing to catch up
            let ended = ms("2026-11-06T01:40:00Z") / 1000;
            db::query!("UPDATE rooms SET archived_at = {ended} WHERE channel_id = 'repo'").update().await?;
            s.set_time("2026-11-06T01:41:00Z").await;
            assert_eq!(cleanup.nightly().await?, map(json!({ "catchUp": "2026-11-05", "deleted": 1, "kept": 0 }))); // ended: gone
            assert_eq!(message_ids("2026-11-05").await?.0, None);
            assert_eq!(cleanup.nightly().await?, Map::new()); // once
            Ok(())
        })
        .await;

        h.scenario("😐 a call-out that fails is tried again the next minute, for whoever's still due", async |s| {
            let shame = shame(s).await;
            five_daily_memes().await?;
            for i in 0..5 {
                vote(s, &format!("t3_d{i}"), "a", "lol").await?; // only a votes
            }
            s.set_time("2026-11-06T17:05:00Z").await; // 19:05
            s.answer_with(|c| {
                let to_b = c.body.as_ref().and_then(|b| b["content"].as_str()).is_some_and(|t| t.contains("<@b>"));
                (c.method == "POST" && c.path == "/channels/memes/messages" && to_b).then(|| Reply::status(403, json!({ "message": "Missing Access", "code": 50001 })))
            });
            let e = shame.evening().await.expect_err("the call-out failed");
            assert!(e.detail().contains("403"), "{}", e.detail());
            s.answer_with(|_| None);
            s.set_time("2026-11-06T17:06:00Z").await;
            assert_eq!(ours(shame.evening().await)?, json!({ "called": ["c"] })); // b's own claim was taken: once a day each, even on a retry
            Ok(())
        })
        .await;
        h.scenario("😐 skipping the latest three in a row is enough", async |s| {
            five_daily_memes().await?;
            for i in 0..5 {
                vote(s, &format!("t3_d{i}"), "a", "lol").await?;
            }
            for i in [3, 4] {
                vote(s, &format!("t3_d{i}"), "b", "fire").await?; // b voted on the two oldest only
            }
            for i in 0..5 {
                vote(s, &format!("t3_d{i}"), "c", "fire").await?;
            }
            s.set_time("2026-11-06T17:05:00Z").await;
            assert_eq!(slackers(s).await?, [("b".to_owned(), 3)]);
            Ok(())
        })
        .await;
        h.scenario("😐 a meme up for less than 6 hours doesn't count yet", async |s| {
            five_daily_memes().await?;
            for i in 0..3 {
                // three posted this afternoon (unlikely, but the rule only looks at when they went up)
                let (id, day, posted_at, message_id) = (format!("t3_f{i}"), format!("2026-11-0{}", 6 + i), format!("2026-11-06T1{}:00:00.000Z", 3 + i), format!("fresh{i}"));
                db::query!(
                    "INSERT INTO memes (id, title, image, link, author, published, ingested_at, post_kind, day, posted_at, channel_id, message_id)
                     VALUES ({id}, 'f', 'i', 'l', 'u', '2026-11-06T08:00:00Z', 'x', 'daily', {day}, {posted_at}, 'memes', {message_id})"
                )
                .insert()
                .await?;
            }
            for u in ["a", "b", "c"] {
                for i in 0..5 {
                    vote(s, &format!("t3_d{i}"), u, "lol").await?;
                }
            }
            s.set_time("2026-11-06T17:05:00Z").await; // 19:05: the fresh ones are 2 to 4 hours old
            assert_eq!(slackers(s).await?, []);
            Ok(())
        })
        .await;
        h.scenario("a start whose play count fails after the ping keeps its claim: the ping never goes twice", async |s| {
            let g = gn(s).await;
            let start = now(s).await - 60;
            db::query!("INSERT INTO game_nights (day, stage, game, start_at, message_id, reminded) VALUES ({DAY}, 'set', 'R.E.P.O.', {start}, 'card', false)").insert().await?;
            sql("CREATE OR REPLACE FUNCTION qa_fail() RETURNS trigger AS $$ BEGIN RAISE EXCEPTION 'games are down'; END $$ LANGUAGE plpgsql").await?;
            sql("CREATE TRIGGER qa_fail BEFORE UPDATE ON games FOR EACH STATEMENT EXECUTE FUNCTION qa_fail()").await?;
            snapshot(s, &[]).await;
            let first = g.maintain().await;
            let second = g.maintain().await; // the next minute
            let said = s.logs().join(" ");
            sql("DROP TRIGGER qa_fail ON games").await?;
            first?;
            second?;
            assert!(night(DAY).await?.reminded);
            let pings = s.calls().iter().filter(|c| c.method == "POST" && c.path == "/channels/gn/messages" && gamenight_support::content(c).contains("starts now")).count();
            assert_eq!(pings, 1);
            assert!(said.contains("counting the night as played failed"), "{said}");
            assert!(!said.contains("the start ping failed"), "{said}");
            Ok(())
        })
        .await;
        h.scenario("the daily meme waits for POST_HOUR_UTC, to the hour", async |s| {
            let posts = s.service::<MemePosts>().await;
            ingest(s, &[pooled("t3_h", "H", "2026-11-05T08:00:00Z", 1.0)]).await?;
            s.set_time("2026-11-06T09:59:00Z").await;
            assert_eq!(ours(posts.post_daily().await)?, json!({ "skipped": "too early" }));
            s.set_time("2026-11-06T10:00:00Z").await;
            assert_eq!(ours(posts.post_daily().await)?["posted"], json!("t3_h"));
            Ok(())
        })
        .await;
        h.scenario("a daily meme whose comment thread won't open is still posted", async |s| {
            let memes = s.service::<Memes>().await;
            s.set_time("2026-11-06T11:00:00Z").await;
            ingest(s, &[pooled("t3_t", "T", "2026-11-05T08:00:00Z", 1.0)]).await?;
            s.answer_with(|c| (c.method == "POST" && c.path.ends_with("/threads")).then(|| Reply::status(403, json!({ "message": "Missing Permissions", "code": 50013 }))));
            assert_eq!(ours(s.service::<MemePosts>().await.post_daily().await)?["posted"], json!("t3_t"));
            assert!(s.logs().join(" ").contains("opening the meme's comment thread failed"));
            assert!(memes.get("t3_t").await?.expect("t3_t").message_id.is_some());
            Ok(())
        })
        .await;
        h.scenario("one failing job doesn't stop the others in the same minute", async |s| {
            s.set_time("2026-11-06T01:05:00Z").await; // 03:05: the sweep's time
            s.answer_with(|c| {
                if c.path == "/users/@me" {
                    return Some(Reply::json(json!({ "id": "bot" })));
                }
                (c.method == "GET" && c.path.starts_with("/channels/gn/messages")).then(|| Reply::status(403, json!({ "message": "Missing Access", "code": 50001 })))
            });
            let out = s.service::<app::jobs::Jobs>().await.minute().await;
            assert!(out["cleanup"]["error"].to_string().contains("403"), "{:?}", out.get("cleanup"));
            assert!(s.logs().join(" ").contains("the “cleanup” job failed"));
            assert!(out.contains_key("meme-shame")); // the jobs after it still ran
            assert!(out.contains_key("gateway"));
            Ok(())
        })
        .await;
    });
}
