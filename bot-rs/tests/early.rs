//! Port of `bot/test/early.test.ts` (WP6): ⚔️ early birds (plan 07) on the test clock. A locked-in
//! night knows when people show up early: all three here for 30 s starts it now, quietly; two get
//! the night's card instead of "Playing something?"; the start pings only who isn't in the room yet.

mod gamenight_support;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use app::activity::Activity;
use app::clock::iso;
use app::gamenight::showing::Showed;
use app::interactions::Interactions;
use app::late::LateSlips;
use app::live::{Change, Live, Where};
use app::presence::{Activity as Playing, Presence};
use app::spontaneous::Spontaneous;
use app::testing::{Call, ClockMode, Harness, Options, Reply, Scenario, Stub, lobby_only, no_voice_state};
use gamenight_support::{act_on, gn, night};
use laravel::db;
use serde_json::{Value, json};

const DAY: &str = "2026-11-12";
const SILENT: i64 = 1 << 12;
const V2: i64 = 1 << 15;
const WOW: &str = "World of Warcraft";

/// A Vilnius wall time that day, as unix seconds.
fn at(local: &str) -> i64 {
    app::clock::parse_ms(&format!("{DAY}T{local}+02:00")) / 1000
}

fn start() -> i64 {
    at("19:00:00")
}

fn options() -> Options {
    Options {
        tables: vec![
            "lobby_prompts",
            "night_cards",
            "sessions",
            "fleeting",
            "voice_segments",
            "rooms",
            "night_attendance",
            "game_nights",
            "games",
            "game_aliases",
            "ready_rooms",
            "activity_guesses",
            "settings",
        ],
        seed: Some("INSERT INTO games (name, emoji, added_at, plays) VALUES ('World of Warcraft', '⚔️', 'x', 3), ('R.E.P.O.', '📦', 'x', 5)"),
        discord: Some(Stub { first_id: 70000, routes: vec![no_voice_state(), lobby_only()], ..Stub::default() }),
        env: vec![("PRESENCES", "true")], // game detection on, as in production
        clock: ClockMode::Test,
        ..Options::default()
    }
}

fn err_gn(e: app::gamenight::Fault) -> laravel::Error {
    laravel::Error::msg(e.text())
}

fn err_voice(e: app::voice::Error) -> laravel::Error {
    laravel::Error::msg(e.js())
}

/// Wait on the real clock (the database and the stub answer).
async fn real(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

/// Node's 150 ms of real time for the Live loop to catch up, made sure of: on a busy machine
/// 150 ms isn't always enough, and a heartbeat that hasn't gone back to sleep when the clock
/// moves on misses its minute. Waits until the timers waiting on the test clock, the calls and
/// the tracked voice stop changing (three looks in a row).
async fn quiet(s: &Scenario) {
    real(150).await;
    let look = async || {
        let tracked = db::query!("SELECT count(*)::text || ':' || coalesce(sum(last_seen), 0)::text FROM voice_segments").select_as::<String>().await.unwrap_or_default();
        (s.sleepers(), s.calls().len(), tracked)
    };
    let (mut last, mut same) = (look().await, 0);
    for _ in 0..100 {
        real(50).await;
        let now = look().await;
        same = if now == last { same + 1 } else { 0 };
        if same >= 3 {
            return;
        }
        last = now;
    }
}

async fn now(s: &Scenario, t: i64) {
    s.set_time(&iso(t * 1000)).await;
}

/// The calls since `from` (Node's `calls.length = 0`).
fn since(s: &Scenario, from: usize) -> Vec<Call> {
    s.calls().into_iter().skip(from).collect()
}

fn body(c: &Call) -> Value {
    c.body.clone().unwrap_or(Value::Null)
}

fn text(c: &Call) -> String {
    body(c).to_string()
}

fn content(c: &Call) -> String {
    body(c)["content"].as_str().unwrap_or("").to_owned()
}

fn posts(s: &Scenario, from: usize, path: &str) -> Vec<Call> {
    since(s, from).into_iter().filter(|c| c.method == "POST" && c.path == path).collect()
}

/// `gn()`: what went to #game-night.
fn gn_posts(s: &Scenario, from: usize) -> Vec<Call> {
    posts(s, from, "/channels/gn/messages")
}

/// The early-bird cards (in #game-night since 20 Nov, where they get seen).
fn lobby_posts(s: &Scenario, from: usize) -> Vec<Call> {
    gn_posts(s, from).into_iter().filter(|m| text(m).contains("you're early")).collect()
}

fn flags(c: &Call) -> i64 {
    body(c)["flags"].as_i64().unwrap_or(0)
}

async fn plays() -> laravel::Result<i64> {
    Ok(db::query!("SELECT plays::bigint FROM games WHERE name = {WOW}").select_as::<i64>().await?.into_iter().next().unwrap_or(0))
}

/// The Lobby's current prompt: `(id, state, message_id, game)`.
async fn prompt() -> laravel::Result<Option<(i64, String, Option<String>, Option<String>)>> {
    let rows = db::default_connection()?.query(sqlx::AssertSqlSafe("SELECT id::bigint AS id, state, message_id, game FROM lobby_prompts WHERE current".to_owned())).select().await?;
    Ok(match rows.first() {
        None => None,
        Some(r) => Some((r.try_get::<i64>("id")?, r.try_get::<String>("state")?, r.try_get::<Option<String>>("message_id")?, r.try_get::<Option<String>>("game")?)),
    })
}

async fn prompt_state() -> laravel::Result<String> {
    Ok(prompt().await?.map(|p| p.1).unwrap_or_default())
}

async fn room_id() -> laravel::Result<Option<String>> {
    Ok(db::query!("SELECT channel_id FROM rooms WHERE game = {WOW}").select_as::<String>().await?.into_iter().next())
}

async fn count(table: &str) -> laravel::Result<i64> {
    let rows = db::default_connection()?.query(sqlx::AssertSqlSafe(format!("SELECT count(*)::bigint AS n FROM {table}"))).select().await?;
    Ok(rows.first().map(|r| r.try_get::<i64>("n")).transpose()?.unwrap_or(0))
}

/// The night, locked in at 18:14 for `start`.
async fn lock_in(start: i64) -> laravel::Result<()> {
    let locked = at("18:14:00");
    db::query!("INSERT INTO game_nights (day, stage, game, start_at, message_id, stage_at) VALUES ({DAY}, 'set', {WOW}, {start}, 'card', {locked})").insert().await?;
    Ok(())
}

/// Who's where, as the gateway would say (`where`).
#[derive(Default)]
struct Place(Mutex<Where>);

impl Place {
    fn set(&self, user: &str, channel: Option<&str>) {
        let mut w = self.0.lock().unwrap();
        match w.iter_mut().find(|(u, _)| u == user) {
            Some(slot) => slot.1 = channel.map(str::to_owned),
            None => w.push((user.to_owned(), channel.map(str::to_owned))),
        }
    }

    fn get(&self) -> Where {
        self.0.lock().unwrap().clone()
    }
}

/// Put people somewhere at `t` (as the gateway would), then let the bot react exactly as live.rs
/// does: the stats track, the early birds, then spontaneous play.
async fn step(s: &Scenario, place: &Place, t: i64, moves: &[(&str, Option<&str>)], change: Option<Change>) -> laravel::Result<(Showed, Option<i64>)> {
    now(s, t).await;
    for (u, ch) in moves {
        place.set(u, *ch);
    }
    let w = place.get();
    let seats: Vec<(String, Option<String>)> = w.iter().filter(|(_, c)| c.is_some()).cloned().collect();
    s.service::<Presence>().await.snapshot(&seats);
    s.service::<Activity>().await.track(&w, Some(t)).await?;
    let early = gn(s).await.early_birds(Some(&w), Some(t)).await.map_err(err_gn)?;
    let due = s.service::<Spontaneous>().await.react(&w, Some(t), change.as_ref()).await.map_err(err_voice)?;
    Ok((early, due))
}

async fn playing(s: &Scenario, user: &str, names: &[&str]) {
    let list: Vec<Playing> = names.iter().map(|n| Playing::playing(n)).collect();
    s.service::<Presence>().await.set_activities(user, &list);
}

async fn tap(s: &Scenario, custom_id: &str, user: &str) -> laravel::Result<()> {
    let x: Arc<Interactions> = s.service::<Interactions>().await.into();
    let i =
        json!({ "type": 3, "token": "tok", "channel_id": "lobby", "member": { "user": { "id": user, "username": user } }, "message": { "id": "q1", "flags": 0 }, "data": { "custom_id": custom_id } });
    x.handle(&i).await.map_err(|e| laravel::Error::msg(e.detail().to_owned()))?;
    s.settle().await.map_err(|e| laravel::Error::msg(e.to_string()))
}

/// The card's buttons, by what they do: (open, chill).
fn buttons(card: &Call) -> (String, String) {
    let mut ids = Vec::new();
    let mut walk = vec![body(card)];
    while let Some(v) = walk.pop() {
        match v {
            Value::Object(o) => {
                if let Some(Value::String(id)) = o.get("custom_id") {
                    ids.push(id.clone());
                }
                walk.extend(o.into_iter().map(|(_, v)| v));
            }
            Value::Array(a) => walk.extend(a),
            _ => {}
        }
    }
    let open = ids.iter().find(|i| i.contains(":g:")).cloned().unwrap_or_default();
    let chill = ids.iter().find(|i| i.ends_with(":chill")).cloned().unwrap_or_default();
    (open, chill)
}

fn showed(started: Option<&str>, due: Option<i64>) -> (Option<String>, Option<i64>) {
    (started.map(str::to_owned), due)
}

fn pair(e: &Showed) -> (Option<String>, Option<i64>) {
    (e.started.clone(), e.due)
}

async fn sql(text: &str) -> laravel::Result<()> {
    db::default_connection()?.query(sqlx::AssertSqlSafe(text.to_owned())).statement().await?;
    Ok(())
}

fn alias_migration() -> String {
    std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/database/drizzle/20261113064937_wow_forever_alias/migration.sql")).expect("the alias migration")
}

#[test]
fn early() {
    Harness::run("early.test.json", options(), async |h| {
        // ------------------------------------------------------------ 1. the replay of 2026-11-12
        h.scenario("2026-11-12 again: the third joins at 18:43:45, the night starts at 18:44:15 with one silent line, and 19:00 brings nothing", async |s| {
            let to = async |t_ms: i64| {
                s.set_time(&iso(t_ms)).await;
                quiet(s).await;
            };
            now(s, at("18:14:00")).await;
            lock_in(start()).await?;
            let live = s.service::<Live>().await;
            let watching = live.watch();
            let p = s.service::<Presence>().await;
            p.snapshot(&[]);
            quiet(s).await;
            let join = async |user: &str, local: &str| {
                to(at(local) * 1000).await;
                p.update(user, Some("lobby"));
                quiet(s).await;
            };
            join("a", "18:29:00").await;
            // Koral alone for 14 minutes: nothing (the heartbeat looks every minute)
            for m in 1..=14 {
                to((at("18:29:00") + m * 60) * 1000).await;
            }
            join("b", "18:43:31").await;
            join("c", "18:43:45").await;
            to(at("18:44:01") * 1000 + 500).await; // the gathering's 30 s: no "Playing something?", no card either
            assert!(lobby_posts(s, 0).is_empty());
            assert!(!night(DAY).await?.reminded);
            to(at("18:44:15") * 1000 + 500).await; // all three here for 30 s
            for _ in 0..40 {
                if !gn_posts(s, 0).is_empty() {
                    break;
                }
                real(150).await;
            }
            let n = night(DAY).await?;
            assert_eq!((n.reminded, n.start_at), (true, Some(at("18:44:15"))));
            let lines = gn_posts(s, 0);
            assert_eq!(lines.len(), 1);
            let line = &lines[0];
            let room = room_id().await?.unwrap_or_default();
            assert_eq!(content(line), format!("⚔️ Everyone's here early, so **World of Warcraft** is on now (was 19:00) → <#{room}>"));
            assert_eq!(flags(line) & SILENT, SILENT);
            assert_eq!(body(line)["allowed_mentions"], json!({ "parse": [] }));
            assert!(!content(line).contains("<@"));
            assert_eq!(posts(s, 0, "/guilds/guild/channels").len(), 1); // the room, opened once
            assert!(lobby_posts(s, 0).is_empty());
            let arrived = db::query!("SELECT user_id || ':' || state || ':' || arrived_at::text FROM night_attendance ORDER BY user_id").select_as::<String>().await?;
            let t = at("18:44:15");
            assert_eq!(arrived, [format!("a:arrived:{t}"), format!("b:arrived:{t}"), format!("c:arrived:{t}")]);
            // the moves land (the gateway says so), and the evening goes on to 19:00
            for u in ["a", "b", "c"] {
                p.update(u, Some(&room));
            }
            quiet(s).await;
            for m in 45..=58 {
                to(at(&format!("18:{m}:00")) * 1000).await;
            }
            let before = s.calls().len();
            assert!(gn(s).await.starts_due(at("18:58:00") + 120).await.map_err(err_gn)?.is_empty()); // the 19:00 timer: nothing to arm
            to(at("19:00:00") * 1000).await;
            gn(s).await.maintain().await.map_err(err_gn)?;
            s.service::<LateSlips>().await.watch().await.map_err(err_gn)?;
            to(at("19:00:30") * 1000).await;
            assert!(since(s, before).iter().all(|c| c.method != "POST"));
            watching.close().await;
            Ok(())
        })
        .await;

        // ------------------------------------------------------------ 2. two early
        h.scenario("two early: the night's card, not the question; Open the room; the line for the third; the third pulled in and 30 s later it starts, counted once", async |s| {
            let place = Place::default();
            lock_in(start()).await?;
            step(s, &place, at("18:20:00"), &[("a", Some("lobby"))], None).await?;
            assert_eq!(step(s, &place, at("18:20:10"), &[("b", Some("lobby"))], None).await?.1, Some(at("18:20:40")));
            step(s, &place, at("18:20:40"), &[], None).await?;
            let cards = lobby_posts(s, 0);
            assert_eq!(cards.len(), 1);
            let card = &cards[0];
            assert!(!text(card).contains("Playing something?"));
            assert!(text(card).contains(&format!("### ⚔️ World of Warcraft at <t:{}:t> · you're early", start())));
            assert!(text(card).contains("-# Still waiting on <@c>. Want the room already?"));
            assert_eq!(flags(card), V2 | SILENT);
            assert_eq!(body(card)["allowed_mentions"], json!({ "parse": [] }));
            let (open, chill) = buttons(card);
            assert_eq!((open.ends_with(":g:World of Warcraft"), !chill.is_empty()), (true, true));
            // ⚔️ Open the room: the room opens and the Lobby comes along; the card goes
            let from = s.calls().len();
            tap(s, &open, "a").await?;
            let room = room_id().await?.unwrap_or_default();
            let moved: Vec<(String, Value)> = since(s, from)
                .into_iter()
                .filter(|c| c.method == "PATCH" && c.path.starts_with("/guilds/guild/members/"))
                .map(|c| (c.path.rsplit('/').next().unwrap_or("").to_owned(), body(&c)["channel_id"].clone()))
                .collect();
            assert_eq!(moved, [("a".to_owned(), json!(room)), ("b".to_owned(), json!(room))]);
            assert!(since(s, from).iter().any(|c| c.method == "DELETE" && c.path.starts_with("/channels/gn/messages/")));
            assert!(!night(DAY).await?.reminded); // the night itself hasn't started
            step(s, &place, at("18:20:45"), &[("a", Some(&room)), ("b", Some(&room))], None).await?;
            // two minutes in, the quiet line tells the third where we are
            step(s, &place, at("18:22:45"), &[], None).await?;
            assert_eq!(gn_posts(s, from).iter().map(content).collect::<Vec<_>>(), [format!("🎮 <@a> and <@b> are in **World of Warcraft** → <#{room}>")]);
            step(s, &place, at("18:31:00"), &[], None).await?;
            assert_eq!(plays().await?, 4); // ten minutes together: it counts
            // the third joins the Lobby and is pulled in
            step(s, &place, at("18:35:00"), &[("c", Some("lobby"))], Some(Change { user: "c".into(), from: None, to: Some("lobby".into()) })).await?;
            let pulled: Vec<Value> = since(s, from).into_iter().filter(|c| c.method == "PATCH" && c.path == "/guilds/guild/members/c").map(|c| body(&c)["channel_id"].clone()).collect();
            assert_eq!(pulled, [json!(room)]);
            step(s, &place, at("18:35:01"), &[("c", Some(&room))], None).await?;
            step(s, &place, at("18:35:30"), &[], None).await?;
            assert!(!night(DAY).await?.reminded);
            step(s, &place, at("18:35:31"), &[], None).await?;
            let n = night(DAY).await?;
            assert_eq!((n.reminded, n.start_at), (true, Some(at("18:35:31"))));
            let lines = gn_posts(s, from);
            let started = &lines[1];
            assert_eq!(content(started), format!("⚔️ Everyone's here early, so **World of Warcraft** is on now (was 19:00) → <#{room}>"));
            assert_eq!((flags(started) & SILENT, body(started)["allowed_mentions"].clone()), (SILENT, json!({ "parse": [] })));
            assert_eq!(lines.len(), 2);
            // the warm-up was the night: absorbed, its line gone, the play counted once
            let sess = db::query!("SELECT absorbed::text || ':' || counted::text FROM sessions").select_as::<String>().await?;
            assert_eq!(sess, ["true:false"]);
            assert!(since(s, from).iter().any(|c| c.method == "DELETE" && c.path.starts_with("/channels/gn/messages/")));
            assert_eq!(plays().await?, 4);
            assert!(lobby_posts(s, from).is_empty()); // after the card, nothing more in the Lobby's chat
            Ok(())
        })
        .await;

        // ------------------------------------------------------------ 3. and 4. the start pings only who isn't in the room
        h.scenario("two early in the room, the third never comes: at 19:00 one message pinging only the third, their late slip at 19:10", async |s| {
            let place = Place::default();
            lock_in(start()).await?;
            let made = at("18:30:00");
            db::query!("INSERT INTO rooms (channel_id, game, created_at) VALUES ('wow', {WOW}, {made})").insert().await?;
            step(s, &place, at("18:40:00"), &[("a", Some("wow")), ("b", Some("wow"))], None).await?;
            step(s, &place, at("18:50:00"), &[], None).await?;
            assert_eq!(gn_posts(s, 0).len(), 1); // the session's quiet line (c's missing)
            now(s, start()).await;
            gn(s).await.maintain().await.map_err(err_gn)?;
            let lines = gn_posts(s, 0);
            assert_eq!(lines.len(), 2);
            assert_eq!(content(&lines[1]), "⏰ <@c> ⚔️ **World of Warcraft** starts now! <@a> and <@b> are already in → <#wow>");
            assert_eq!(body(&lines[1])["allowed_mentions"], json!({ "users": ["c"] }));
            now(s, start() + 600).await;
            s.service::<LateSlips>().await.watch().await.map_err(err_gn)?;
            let lines = gn_posts(s, 0);
            assert_eq!(lines.len(), 3);
            assert!(text(&lines[2]).contains("⏰ <@c> we've started **World of Warcraft** in <#wow>. Running late?"));
            assert_eq!(body(&lines[2])["allowed_mentions"], json!({ "users": ["c"] }));
            Ok(())
        })
        .await;

        h.scenario("the start pings exactly the people not in the room, for all eight combinations of who is", async |s| {
            let trio = ["a", "b", "c"];
            for mask in 0..8 {
                for t in ["game_nights", "rooms", "night_attendance", "sessions", "lobby_prompts", "voice_segments"] {
                    sql(&format!("DELETE FROM {t}")).await?;
                }
                let in_room: Vec<&str> = trio.iter().enumerate().filter(|(i, _)| mask & (1 << i) != 0).map(|(_, p)| *p).collect();
                let pinged: Vec<&str> = trio.iter().filter(|p| !in_room.contains(p)).copied().collect();
                now(s, start()).await;
                lock_in(start()).await?;
                let made = start() - 600;
                db::query!("INSERT INTO rooms (channel_id, game, created_at) VALUES ('wow', {WOW}, {made})").insert().await?;
                let seats: Vec<(String, Option<String>)> = in_room.iter().map(|u| ((*u).to_owned(), Some("wow".to_owned()))).collect();
                s.service::<Presence>().await.snapshot(&seats);
                let from = s.calls().len();
                gn(s).await.maintain().await.map_err(err_gn)?;
                let lines = gn_posts(s, from);
                assert_eq!(lines.len(), 1);
                let m = &lines[0];
                if pinged.is_empty() {
                    assert_eq!(
                        (content(m), flags(m) & SILENT, body(m)["allowed_mentions"].clone()),
                        ("⚔️ Everyone's here, so **World of Warcraft** is on → <#wow>".to_owned(), SILENT, json!({ "parse": [] }))
                    );
                } else {
                    assert_eq!(body(m)["allowed_mentions"], json!({ "users": pinged }));
                    let head = pinged.iter().map(|p| format!("<@{p}>")).collect::<Vec<_>>().join(" ");
                    assert!(content(m).starts_with(&format!("⏰ {head} ⚔️")));
                    assert_eq!(content(m).contains("already in"), !in_room.is_empty());
                }
                let arrived = db::query!("SELECT user_id FROM night_attendance ORDER BY user_id").select_as::<String>().await?;
                assert_eq!(arrived, in_room);
            }
            Ok(())
        })
        .await;

        // ------------------------------------------------------------ 5. to 7. game detection and "Just hanging out"
        h.scenario("two early, both shown in the night's game: moved straight in, with ↩, and no card", async |s| {
            let place = Place::default();
            lock_in(start()).await?;
            playing(s, "a", &[WOW]).await;
            playing(s, "b", &[WOW]).await;
            step(s, &place, at("18:20:00"), &[("a", Some("lobby"))], None).await?;
            step(s, &place, at("18:20:10"), &[("b", Some("lobby"))], None).await?;
            step(s, &place, at("18:20:40"), &[], None).await?;
            assert!(lobby_posts(s, 0).is_empty());
            let room = room_id().await?.unwrap_or_default();
            let moved: Vec<Value> = s.calls().into_iter().filter(|c| c.method == "PATCH" && c.path.starts_with("/guilds/guild/members/")).map(|c| body(&c)["channel_id"].clone()).collect();
            assert_eq!(moved, [json!(room), json!(room)]);
            assert_eq!(prompt_state().await?, "moved");
            let notes = posts(s, 0, &format!("/channels/{room}/messages"));
            assert!(text(&notes[0]).contains("Saw <@a> and <@b> in **World of Warcraft**"));
            assert!(text(&notes[0]).contains("lob:back:a,b"));
            assert!(!night(DAY).await?.reminded);
            Ok(())
        })
        .await;

        h.scenario("“Just hanging out”, then the third arrives: no early start; the planned start runs as usual", async |s| {
            let place = Place::default();
            lock_in(start()).await?;
            step(s, &place, at("18:20:00"), &[("a", Some("lobby"))], None).await?;
            step(s, &place, at("18:20:10"), &[("b", Some("lobby"))], None).await?;
            step(s, &place, at("18:20:40"), &[], None).await?;
            let (_, chill) = buttons(&lobby_posts(s, 0)[0]);
            tap(s, &chill, "b").await?;
            assert_eq!(prompt_state().await?, "dismissed");
            assert!(s.calls().iter().any(|c| c.method == "DELETE" && c.path.starts_with("/channels/gn/messages/")));
            step(s, &place, at("18:30:00"), &[("c", Some("lobby"))], Some(Change { user: "c".into(), from: None, to: Some("lobby".into()) })).await?;
            assert_eq!(pair(&step(s, &place, at("18:30:30"), &[], None).await?.0), showed(None, None));
            step(s, &place, at("18:45:00"), &[], None).await?;
            assert!(!night(DAY).await?.reminded);
            let others = |s: &Scenario| gn_posts(s, 0).into_iter().filter(|m| !text(m).contains("you're early")).collect::<Vec<_>>();
            assert!(others(s).is_empty()); // nothing but the card
            assert_eq!(lobby_posts(s, 0).len(), 1);
            now(s, start()).await;
            gn(s).await.maintain().await.map_err(err_gn)?;
            let n = night(DAY).await?;
            assert_eq!((n.reminded, n.start_at), (true, Some(start())));
            let room = room_id().await?.unwrap_or_default();
            assert_eq!(others(s).iter().map(content).collect::<Vec<_>>(), [format!("⏰ <@a> <@b> <@c> ⚔️ **World of Warcraft** starts now! Room: <#{room}> (moved <@a> <@b> <@c> from the Lobby)")]);
            Ok(())
        })
        .await;

        h.scenario("all three here, two shown in another of our games: no early start, the card instead", async |s| {
            let place = Place::default();
            lock_in(start()).await?;
            playing(s, "a", &["R.E.P.O."]).await;
            playing(s, "b", &["R.E.P.O."]).await;
            step(s, &place, at("18:20:00"), &[("a", Some("lobby")), ("b", Some("lobby")), ("c", Some("lobby"))], None).await?;
            assert_eq!(pair(&step(s, &place, at("18:20:30"), &[], None).await?.0), showed(None, None));
            let cards = lobby_posts(s, 0);
            assert_eq!(cards.len(), 1);
            assert!(text(&cards[0]).contains("you're early\\n-# Want the room already?"));
            assert!(!text(&cards[0]).contains("Still waiting on"));
            step(s, &place, at("18:25:00"), &[], None).await?;
            assert!(!night(DAY).await?.reminded);
            assert_eq!(count("rooms").await?, 0);
            assert_eq!(lobby_posts(s, 0).len(), 1);
            Ok(())
        })
        .await;

        // ------------------------------------------------------------ 8. the card's life
        h.scenario("the card goes when the gathering breaks up and when the night is called off, and follows a moved start", async |s| {
            let place = Place::default();
            lock_in(start()).await?;
            let deleted = |s: &Scenario, id: &Option<String>| s.calls().iter().any(|c| c.method == "DELETE" && Some(c.path.clone()) == id.as_ref().map(|i| format!("/channels/gn/messages/{i}")));
            step(s, &place, at("18:20:00"), &[("a", Some("lobby")), ("b", Some("lobby"))], None).await?;
            step(s, &place, at("18:20:30"), &[], None).await?;
            let first = prompt().await?.expect("the first card's prompt");
            assert_eq!(lobby_posts(s, 0).len(), 1);
            // b steps out: the gathering broke up, the card goes
            step(s, &place, at("18:22:00"), &[("b", None)], None).await?;
            assert!(deleted(s, &first.2));
            assert!(prompt().await?.is_none());
            // back together: a new card
            step(s, &place, at("18:23:00"), &[("b", Some("lobby"))], None).await?;
            step(s, &place, at("18:23:30"), &[], None).await?;
            assert_eq!(lobby_posts(s, 0).len(), 2);
            let second = prompt().await?.expect("the second card's prompt");
            // ⏰ c is running 15 min late: the start moves, the card follows
            act_on(s, DAY, "c", "late", Some("15")).await?;
            assert_eq!(night(DAY).await?.start_at, Some(start() + 900));
            let path = format!("/channels/gn/messages/{}", second.2.clone().unwrap_or_default());
            let edit = s.calls().into_iter().find(|c| c.method == "PATCH" && c.path == path).expect("the card's edit");
            assert!(text(&edit).contains(&format!("at <t:{}:t> · you're early", start() + 900)));
            let id = second.0;
            let card_start = db::query!("SELECT start_at::bigint FROM night_cards WHERE prompt_id = {id}").select_as::<i64>().await?;
            assert_eq!(card_start.first().copied(), Some(start() + 900));
            // c can't make it after all: the night's off, and the card goes
            now(s, at("18:40:00")).await;
            gn(s).await.bail_from_slip(DAY, "c").await.map_err(err_gn)?;
            assert_eq!(night(DAY).await?.stage, "off");
            assert!(deleted(s, &second.2));
            let state = db::query!("SELECT state FROM lobby_prompts WHERE id = {id}").select_as::<String>().await?;
            assert_eq!(state, ["expired"]);
            Ok(())
        })
        .await;

        // ------------------------------------------------------------ 9. to 11. what stays as it was, guesses, races
        h.scenario("outside the window, and while the vote is still open: plan 01's question, unchanged", async |s| {
            let place = Place::default();
            lock_in(start()).await?;
            // 15:50: the night is 3 h 10 min away
            step(s, &place, at("15:50:00"), &[("a", Some("lobby")), ("b", Some("lobby"))], None).await?;
            step(s, &place, at("15:50:30"), &[], None).await?;
            // the card already names tonight's game: no question, its room (19 Nov: "use it")
            let questions = |s: &Scenario| {
                let mut all = gn_posts(s, 0);
                all.extend(lobby_posts(s, 0));
                all.into_iter().filter(|m| text(m).contains("Playing something?")).count()
            };
            assert_eq!(questions(s), 0);
            // later, the vote still running (no start yet) and all three of us show up: that's the
            // answer, the night starts in the card's game, no question (19 Nov)
            step(s, &place, at("15:55:00"), &[("a", None), ("b", None)], None).await?;
            db::query!("UPDATE game_nights SET stage = 'time', start_at = NULL WHERE day = {DAY}").update().await?;
            step(s, &place, at("18:20:00"), &[("a", Some("lobby")), ("b", Some("lobby")), ("c", Some("lobby"))], None).await?;
            assert_eq!(pair(&step(s, &place, at("18:20:30"), &[], None).await?.0), showed(Some(DAY), None));
            assert_eq!(questions(s), 0);
            assert_eq!(night(DAY).await?.stage, "set");
            assert_eq!(count("night_cards").await?, 0);
            Ok(())
        })
        .await;

        h.scenario("no voice snapshot: no early start and no card", async |s| {
            lock_in(start()).await?;
            now(s, at("18:20:00")).await;
            let t = at("18:20:00");
            for u in ["a", "b", "c"] {
                db::query!("INSERT INTO voice_segments (user_id, channel_id, started_at, last_seen) VALUES ({u}, 'lobby', {t}, {t})").insert().await?;
            }
            // the gateway had them all in the Lobby, then dropped: what it last said is a guess now
            let p = s.service::<Presence>().await;
            p.snapshot(&["a", "b", "c"].map(|u| (u.to_owned(), Some("lobby".to_owned()))));
            p.invalidate();
            now(s, at("18:30:00")).await;
            assert_eq!(pair(&gn(s).await.early_birds(None, None).await.map_err(err_gn)?), showed(None, None));
            gn(s).await.maintain().await.map_err(err_gn)?;
            assert!(!night(DAY).await?.reminded);
            assert!(s.calls().iter().all(|c| c.method != "POST"));
            Ok(())
        })
        .await;

        h.scenario("a voice change and the minute tick both see “everyone's here” at once: one start", async |s| {
            let place = Place::default();
            lock_in(start()).await?;
            step(s, &place, at("18:20:00"), &[("a", Some("lobby")), ("b", Some("lobby")), ("c", Some("lobby"))], None).await?;
            now(s, at("18:20:30")).await;
            // the first claim is held in the database for 0.3 s, so both have decided to start before either has claimed
            sql("CREATE OR REPLACE FUNCTION qa_hold_claim() RETURNS trigger AS $$ BEGIN PERFORM pg_sleep(0.3); RETURN NEW; END $$ LANGUAGE plpgsql").await?;
            sql("CREATE TRIGGER qa_hold_claim BEFORE UPDATE ON game_nights FOR EACH ROW WHEN (NEW.reminded AND NOT OLD.reminded) EXECUTE FUNCTION qa_hold_claim()").await?;
            let g = gn(s).await;
            let w = place.get();
            let (from_voice, from_minute) = tokio::join!(g.early_birds(Some(&w), Some(at("18:20:30"))), g.maintain());
            sql("DROP TRIGGER IF EXISTS qa_hold_claim ON game_nights").await?;
            let from_voice = from_voice.map_err(err_gn)?;
            let from_minute = from_minute.map_err(err_gn)?;
            let mut started: Vec<String> = Vec::new();
            started.extend(from_voice.started);
            started.extend(from_minute.get("early").and_then(Value::as_str).map(str::to_owned));
            assert_eq!(started, [DAY]);
            assert_eq!(gn_posts(s, 0).len(), 1);
            assert_eq!(posts(s, 0, "/guilds/guild/channels").len(), 1);
            assert_eq!(plays().await?, 4);
            let n = night(DAY).await?;
            assert_eq!((n.reminded, n.start_at), (true, Some(at("18:20:30"))));
            Ok(())
        })
        .await;

        // ------------------------------------------------------------ 13. the name fix
        h.scenario("“World of Warcraft: Forever” is World of Warcraft (a migration); a name we don't know waits for the news writer, once", async |s| {
            let place = Place::default();
            let migration = alias_migration();
            sql(&migration).await?; // a fresh database: nothing to learn from yet
            assert_eq!(count("game_aliases").await?, 0);
            db::query!("INSERT INTO game_nights (day, stage) VALUES ('2026-11-11', 'off')").insert().await?;
            sql(&migration).await?;
            sql(&migration).await?; // (twice is once)
            let aliases = db::query!("SELECT activity || '|' || game FROM game_aliases").select_as::<String>().await?;
            assert_eq!(aliases, [format!("World of Warcraft: Forever|{WOW}")]);
            // two of us playing it in the Lobby, nothing planned: straight to World of Warcraft's room
            playing(s, "a", &["World of Warcraft: Forever"]).await;
            playing(s, "b", &["World of Warcraft: Forever", "CurseForge"]).await;
            step(s, &place, at("18:20:00"), &[("a", Some("lobby")), ("b", Some("lobby"))], None).await?;
            step(s, &place, at("18:20:30"), &[], None).await?;
            let p = prompt().await?.expect("the prompt");
            assert_eq!((p.1.as_str(), p.3.as_deref(), room_id().await?.is_some()), ("moved", Some(WOW), true));
            // "CurseForge" waits for the news writer: once, however often it's seen
            let sp = s.service::<Spontaneous>().await;
            let names = ["CurseForge".to_owned(), "World of Warcraft: Forever".to_owned()];
            let t0 = at("18:21:00");
            assert_eq!(sp.learn(&names, Some(t0)).await.map_err(err_voice)?, ["CurseForge"]);
            assert!(sp.learn(&names, Some(t0 + 3601)).await.map_err(err_voice)?.is_empty());
            let waiting = sp.names_waiting().await.map_err(err_voice)?;
            let waiting: Vec<&str> = waiting["names"].as_array().map(|a| a.iter().filter_map(|n| n["name"].as_str()).collect()).unwrap_or_default();
            assert_eq!(waiting, ["CurseForge"]);
            Ok(())
        })
        .await;

        h.scenario("a card that won't post leaves the gathering quiet (and says so); the next gathering gets one", async |s| {
            let place = Place::default();
            lock_in(start()).await?;
            let refusing = Arc::new(AtomicBool::new(true));
            let r = refusing.clone();
            s.answer_with(move |c| {
                let early = c.method == "POST" && c.path == "/channels/gn/messages" && c.body.as_ref().is_some_and(|b| b.to_string().contains("you're early"));
                (early && r.load(Ordering::SeqCst)).then(|| Reply::status(400, json!({ "message": "boom" })))
            });
            step(s, &place, at("18:20:00"), &[("a", Some("lobby")), ("b", Some("lobby"))], None).await?;
            step(s, &place, at("18:20:30"), &[], None).await?;
            assert_eq!(prompt_state().await?, "failed");
            assert!(s.logs().join("\n").contains("posting the early-bird card"));
            step(s, &place, at("18:25:00"), &[], None).await?;
            assert_eq!(lobby_posts(s, 0).len(), 1); // tried once
            refusing.store(false, Ordering::SeqCst);
            step(s, &place, at("18:26:00"), &[("a", None), ("b", None)], None).await?;
            step(s, &place, at("18:27:00"), &[("a", Some("lobby")), ("b", Some("lobby"))], None).await?;
            step(s, &place, at("18:27:30"), &[], None).await?;
            assert_eq!(prompt_state().await?, "open");
            assert_eq!(lobby_posts(s, 0).len(), 2);
            Ok(())
        })
        .await;
    });
}
