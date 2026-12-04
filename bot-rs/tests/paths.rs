//! Port of `bot/test/paths.test.ts`: the paths the flow tests don't walk. WP4's part: rooms (open,
//! recreate, events kept alive and ended, upkeep: placeholders, revivals, 3-day deletion, the
//! racing click, the Lobby brought along) and the 🧹 03:00 sweep (keepers, bulk/single deletes,
//! paging, catch-up). The other scenarios belong to WP3 (HTTP, memes, polls, meme-shame) and WP5
//! (game night); the ones whose database writes later scenarios see (the `settings` and `games`
//! tables aren't emptied between scenarios) are stood in.

use std::collections::BTreeSet;

use app::cleanup::{Cleanup, snowflake_at};
use app::clock::{Clock, parse_ms};
use app::presence::Presence;
use app::testing::{ClockMode, Harness, Options, Reply, Scenario, Stub, lobby_only, no_voice_state};
use app::voice::{OpenOptions, Voice};
use laravel::db;
use serde_json::{Map, Value, json};

const DAY: &str = "2026-11-06";

async fn now(s: &Scenario) -> i64 {
    s.service::<Clock>().await.now_sec()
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

/// The game played once more (`games.plays`), as a start does.
async fn played() -> laravel::Result<()> {
    db::query!("UPDATE games SET plays = plays + 1 WHERE name = 'R.E.P.O.'::citext").update().await?;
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
        h.not_ported("HTTP: health, signatures, admin auth, ingest", "WP3: HTTP routes");
        h.not_ported("/meme summons a pool meme once, and says so when the well is dry", "WP3: memes");
        h.stand_in("the one-hour re-nudge, a card deleted by hand, refreshing open cards, the plan picker", "WP5: game night", async |_| {
            // starting the night noted who's been asked today
            app::settings::put_db_now(&format!("gn:any:{DAY}"), &json!(["a"])).await
        })
        .await;
        h.stand_in("exact starts: a failed start ping releases the claim for a retry", "WP5: game night", async |_| played().await).await;
        h.stand_in("a roast that fails to post is retried", "WP5: game night", async |_| {
            let content = "🔥 **Tonight's game night is off** · <@b> 👻 didn't vote in time · <@c> 👻 didn't vote in time\n> <@b> and <@c> ghosted harder than anything in Phasmophobia 👻";
            app::settings::put_db_now(&format!("gn:roastmsg:{DAY}"), &json!({ "id": "5004", "content": content })).await
        })
        .await;
        h.not_ported("late slips: a failed post releases the claim; the slip renders", "WP5: late slips");
        h.not_ported("daily post: a failed post gives the meme back to the pool", "WP3: memes");
        h.not_ported("Meme of the Week: top voter and longest streak, posted once", "WP3: memes");
        h.not_ported("polls remember their message", "WP3: polls");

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

        h.not_ported("clicking the card opens your private copy; clicking your copy updates it in place", "WP5: game night cards");
        h.not_ported("clicking the card opens your private copy; clicking your copy updates it in place (each tap done before the next)", "WP5: game night cards");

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

        h.not_ported("a meme vote shows who voted what under the bar, without pinging", "WP3: memes");
        h.not_ported("😐 meme slackers: called out at 19:00, once a day, at most every 3 days each", "WP3: meme-shame");
        h.not_ported("admin: redraw every posted meme with its voters", "WP3: admin routes");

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

        h.not_ported("late: a voice lookup that fails isn't \"already here\"; the ETA goes on a slip", "WP5: late slips");
        h.not_ported("late: a slip that won't update still takes the ETA", "WP5: late slips");
        h.not_ported("a called-off night leaves the slips of people who made it alone", "WP5: game night");
        h.not_ported("a night another copy already called off isn't touched again", "WP5: game night");
        h.not_ported("a card that won't post is reported, and its claim kept", "WP5: game night");
        h.not_ported("no reminders before 09:00: a waiting card is re-nudged from 09:00 on", "WP5: game night");
        h.not_ported("one night's trouble doesn't hold up the other's upkeep", "WP5: game night");
        h.stand_in("a start the timer missed is caught up within half an hour", "WP5: game night", async |_| played().await).await;
        h.not_ported("the start times on an open card are refreshed every quarter hour", "WP5: game night");
        h.stand_in("the start ping goes out on the start's second, not before", "WP5: game night", async |_| played().await).await;
        h.stand_in("a start whose unplanned session can't be merged still happens", "WP5: game night", async |_| played().await).await;
        h.not_ported("late: someone who arrived and wandered back to the Lobby is left there", "WP5: late slips");
        h.not_ported("late: a latecomer the bot can't move into the room isn't counted as here", "WP5: late slips");
        h.not_ported("a poll: tapping your answer again takes your vote back", "WP3: polls");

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

        h.not_ported("😐 a call-out that fails is tried again the next minute, for whoever's still due", "WP3: meme-shame");
        h.not_ported("😐 skipping the latest three in a row is enough", "WP3: meme-shame");
        h.not_ported("😐 a meme up for less than 6 hours doesn't count yet", "WP3: meme-shame");
        h.not_ported("a start whose play count fails after the ping keeps its claim: the ping never goes twice", "WP5: game night");
        h.not_ported("the daily meme waits for POST_HOUR_UTC, to the hour", "WP3: memes");
        h.not_ported("a daily meme whose comment thread won't open is still posted", "WP3: memes");
        h.not_ported("one failing job doesn't stop the others in the same minute", "WP3/WP5: the minute runs the meme-shame and game-night jobs");
    });
}
