//! Port of `bot/test/spontaneous.test.ts` (WP6): 🎮 spontaneous play against a real Postgres,
//! Discord stubbed: the Lobby question, unplanned sessions (the quiet line, counting, wrapping up),
//! pulling people in, ↩ back to the Lobby, game detection, and the news writer's names.

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use app::activity::Activity;
use app::clock::iso;
use app::config::AppConfig;
use app::interactions::Interactions;
use app::live::{Change, Where};
use app::presence::{Activity as Playing, Presence};
use app::spontaneous::{self as spontaneous, END_GRACE, NOTE_TTL, Notice, PROMPT_TTL, Placed, Spontaneous};
use app::testing::{Call, ClockMode, Harness, Options, Reply, Scenario, Stub, lobby_only};
use laravel::db;
use laravel::testing::prelude::MakesHttpRequests;
use serde_json::{Value, json};

const DAY: &str = "2026-11-10";
const SILENT: i64 = 1 << 12;
const WOW: &str = "World of Warcraft";

fn options() -> Options {
    Options {
        tables: vec!["lobby_prompts", "sessions", "fleeting", "voice_segments", "rooms", "game_nights", "game_night_votes", "games", "game_aliases", "ready_rooms", "activity_guesses", "settings"],
        seed: Some("INSERT INTO games (name, emoji, added_at, plays) VALUES ('World of Warcraft', '🐉', 'x', 3), ('R.E.P.O.', '📦', 'x', 5)"),
        discord: Some(Stub { first_id: 9000, routes: vec![lobby_only()], ..Stub::default() }),
        clock: ClockMode::At("2026-11-10T19:00:00Z"), // Tuesday 21:00 in Vilnius
        env: vec![("NEWS_WRITER_KEY", "w")],          // the news writer places names Discord uses
        ..Options::default()
    }
}

fn e(err: app::voice::Error) -> laravel::Error {
    laravel::Error::msg(err.js())
}

async fn real(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

async fn now(s: &Scenario) -> i64 {
    s.service::<app::clock::Clock>().await.now_sec()
}

async fn set_time(s: &Scenario, sec: i64) {
    s.set_time(&iso(sec * 1000)).await;
}

async fn sql(text: &str) -> laravel::Result<()> {
    db::default_connection()?.query(sqlx::AssertSqlSafe(text.to_owned())).statement().await?;
    Ok(())
}

/// Every row of a query, as JSON.
async fn rows(query: &str) -> laravel::Result<Vec<Value>> {
    let rows = db::default_connection()?.query(sqlx::AssertSqlSafe(format!("SELECT (to_jsonb(r))::text AS row FROM ({query}) r"))).select().await?;
    rows.iter().map(|r| Ok(serde_json::from_str(&r.try_get::<String>("row")?).unwrap_or(Value::Null))).collect()
}

async fn first(query: &str) -> laravel::Result<Option<Value>> {
    Ok(rows(query).await?.into_iter().next())
}

async fn prompt() -> laravel::Result<Option<Value>> {
    first("SELECT * FROM lobby_prompts WHERE current").await
}

async fn prompt_field(k: &str) -> laravel::Result<Value> {
    Ok(prompt().await?.map(|p| p[k].clone()).unwrap_or(Value::Null))
}

async fn prompt_id() -> laravel::Result<i32> {
    Ok(prompt_field("id").await?.as_i64().and_then(|i| i32::try_from(i).ok()).unwrap_or(0))
}

async fn session(game: &str) -> laravel::Result<Option<Value>> {
    first(&format!("SELECT * FROM sessions WHERE game = '{game}'")).await
}

async fn plays(name: &str) -> laravel::Result<i64> {
    Ok(db::query!("SELECT plays::bigint FROM games WHERE name = {name}").select_as::<i64>().await?.into_iter().next().unwrap_or(0))
}

async fn count(table: &str) -> laravel::Result<usize> {
    Ok(rows(&format!("SELECT * FROM {table}")).await?.len())
}

/// `toMatchObject`: every field of `want` is the row's.
fn matches(row: &Option<Value>, want: &Value) -> bool {
    let Some(row) = row else { return false };
    want.as_object().is_some_and(|w| w.iter().all(|(k, v)| row.get(k) == Some(v)))
}

/// Who's where, as the gateway would say (`where`, a Map: insertion order).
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

    fn delete(&self, user: &str) {
        self.0.lock().unwrap().retain(|(u, _)| u != user);
    }

    fn get(&self) -> Where {
        self.0.lock().unwrap().clone()
    }
}

fn change(user: &str, from: Option<&str>, to: Option<&str>) -> Change {
    Change { user: user.into(), from: from.map(str::to_owned), to: to.map(str::to_owned) }
}

async fn sp(s: &Scenario) -> Arc<Spontaneous> {
    s.service::<Spontaneous>().await.into()
}

/// Game detection on (`h.withConfig({ presences: true })`).
async fn detecting(s: &Scenario) -> Spontaneous {
    sp(s).await.with_presences(true)
}

/// Put people somewhere at `sec` (as the gateway would) and let the bot react like live.rs does.
async fn at(s: &Scenario, place: &Place, sec: i64, moves: &[(&str, Option<&str>)], ch: Option<Change>) -> laravel::Result<Option<i64>> {
    set_time(s, sec).await;
    for (u, c) in moves {
        place.set(u, *c);
    }
    let w = place.get();
    let seats: Vec<(String, Option<String>)> = w.iter().filter(|(_, c)| c.is_some()).cloned().collect();
    s.service::<Presence>().await.snapshot(&seats);
    s.service::<Activity>().await.track(&w, Some(sec)).await?;
    sp(s).await.react(&w, Some(sec), ch.as_ref()).await.map_err(e)
}

fn body(c: &Call) -> Value {
    c.body.clone().unwrap_or(Value::Null)
}

fn posted(s: &Scenario, channel: &str) -> Vec<Call> {
    let path = format!("/channels/{channel}/messages");
    s.calls().into_iter().filter(|c| c.method == "POST" && c.path == path).collect()
}

fn since(s: &Scenario, from: usize) -> Vec<Call> {
    s.calls().into_iter().skip(from).collect()
}

fn member_moves(calls: &[Call]) -> Vec<Value> {
    calls.iter().filter(|c| c.method == "PATCH" && c.path.starts_with("/guilds/guild/members/")).map(|c| body(c)["channel_id"].clone()).collect()
}

fn deleted(s: &Scenario, prefix: &str) -> usize {
    s.calls().iter().filter(|c| c.method == "DELETE" && c.path.starts_with(prefix)).count()
}

fn last_gn_edit(s: &Scenario) -> String {
    s.calls().into_iter().filter(|c| c.method == "PATCH" && c.path.starts_with("/channels/gn/messages/")).next_back().map(|c| body(&c)["content"].as_str().unwrap_or("").to_owned()).unwrap_or_default()
}

async fn tap(s: &Scenario, custom_id: &str, user: &str, channel: &str) -> laravel::Result<Value> {
    let x: Arc<Interactions> = s.service::<Interactions>().await.into();
    let i =
        json!({ "type": 3, "token": "tok", "channel_id": channel, "member": { "user": { "id": user, "username": user } }, "message": { "id": "q1", "flags": 0 }, "data": { "custom_id": custom_id } });
    x.handle(&i).await.map_err(|err| laravel::Error::msg(err.detail().to_owned()))
}

/// `vi.waitFor`: again every 50 ms until it holds, for up to a second.
async fn wait_for(what: &str, mut check: impl AsyncFnMut() -> laravel::Result<bool>) -> laravel::Result<()> {
    for _ in 0..=20 {
        if check().await? {
            return Ok(());
        }
        real(50).await;
    }
    Err(laravel::Error::msg(format!("never: {what}")))
}

fn line(n: Option<Notice>) -> Option<String> {
    match n {
        Some(Notice::Line(l)) => Some(l),
        Some(Notice::Message(m)) => Some(m.to_string()),
        None => None,
    }
}

async fn room(channel: &str, game: &str, created_at: i64, archived_at: Option<i64>) -> laravel::Result<()> {
    db::query!("INSERT INTO rooms (channel_id, game, created_at, archived_at) VALUES ({channel}, {game}::citext, {created_at}, {archived_at})").insert().await?;
    Ok(())
}

async fn playing(s: &Scenario, user: &str, names: &[&str]) {
    let list: Vec<Playing> = names.iter().map(|n| Playing::playing(n)).collect();
    s.service::<Presence>().await.set_activities(user, &list);
}

fn names_of(v: &Value) -> Vec<String> {
    v["names"].as_array().map(|a| a.iter().filter_map(|n| n["name"].as_str().map(str::to_owned)).collect()).unwrap_or_default()
}

fn to_gemini(s: &Scenario) -> usize {
    s.calls().iter().filter(|c| c.path.contains("generativelanguage.googleapis.com")).count()
}

fn refuse(s: &Scenario, method: &'static str, path: &'static str, status: u16, answer: Value) {
    s.answer_with(move |c| (c.method == method && c.path == path).then(|| Reply::status(status, answer.clone())));
}

fn plain(s: &Scenario) {
    s.answer_with(|_| None);
}

#[test]
#[allow(clippy::too_many_lines)]
fn spontaneous() {
    Harness::run("spontaneous.test.json", options(), async |h| {
        // ------------------------------------------------------------ the Lobby question
        h.scenario("two of us in the Lobby for 30 s get one silent question; a 29-second visit gets none", async |s| {
            let w = Place::default();
            let t0 = now(s).await;
            assert_eq!(at(s, &w, t0, &[("a", Some("lobby"))], None).await?, None); // one person is just one person
            assert_eq!(at(s, &w, t0 + 5, &[("b", Some("lobby"))], None).await?, Some(t0 + 35)); // look again when the 30 s are up
            at(s, &w, t0 + 34, &[("b", None)], None).await?; // b leaves at 29 s
            assert_eq!(at(s, &w, t0 + 40, &[("b", Some("lobby"))], None).await?, Some(t0 + 70)); // and back: the 30 s start over
            assert!(posted(s, "gn").is_empty());
            at(s, &w, t0 + 70, &[], None).await?;
            let q = body(&posted(s, "gn")[0]);
            assert_ne!(q["flags"].as_i64().unwrap_or(0) & SILENT, 0); // no sound, no badge
            assert_eq!(q["allowed_mentions"], json!({ "parse": [] }));
            let ids = q["components"].to_string();
            assert!(ids.contains("Playing something?"));
            assert!(ids.contains(":g:R.E.P.O.")); // the most played first, when nothing was played lately
            assert!(ids.contains(":chill"));
            // the third joins, the clock ticks, a restart re-checks: still exactly one question
            at(s, &w, t0 + 80, &[("c", Some("lobby"))], None).await?;
            at(s, &w, t0 + 140, &[], None).await?;
            at(s, &w, t0 + 141, &[], None).await?;
            assert_eq!(posted(s, "gn").len(), 1);
            assert_eq!(prompt_field("state").await?, "open");
            Ok(())
        })
        .await;

        h.scenario("recent games come first on the question", async |s| {
            let t = now(s).await;
            room("wow", WOW, t - 86400, Some(t - 80000)).await?;
            assert_eq!(sp(s).await.recent_games(3).await.map_err(e)?, [WOW, "R.E.P.O."]);
            Ok(())
        })
        .await;

        h.scenario("first tap wins: the room opens, the Lobby comes along, the question turns into the result; a late tap hears who won", async |s| {
            let w = Place::default();
            let t0 = now(s).await;
            at(s, &w, t0, &[("a", Some("lobby")), ("b", Some("lobby"))], None).await?;
            at(s, &w, t0 + 30, &[], None).await?;
            let id = prompt_id().await?;
            let message_id = prompt_field("message_id").await?.as_str().unwrap_or("").to_owned();
            let from = s.calls().len();
            tap(s, &format!("lob:{id}:g:World of Warcraft"), "a", "lobby").await?;
            let path = format!("/channels/gn/messages/{message_id}");
            let edited = |s: &Scenario| since(s, from).into_iter().find(|c| c.method == "PATCH" && c.path == path);
            wait_for("the question's edit", async || Ok(edited(s).is_some())).await?;
            let r = first("SELECT * FROM rooms").await?.unwrap_or(Value::Null);
            let channel = r["channel_id"].as_str().unwrap_or("").to_owned();
            // the result, on the question itself (21 Nov): who's in, who picked, and ↩ for those moved
            let result = body(&edited(s).expect("the edit")).to_string();
            assert!(result.contains(&format!("**World of Warcraft**: room's open (<#{channel}>)")));
            assert!(result.contains("are in. (picked by"));
            assert!(result.contains(&format!("lob:back:a,b:{channel}")));
            assert!(!since(s, from).iter().any(|c| c.method == "DELETE" && c.path == path));
            assert_eq!(r["game"], WOW);
            assert_eq!(member_moves(&since(s, from)), [json!(channel), json!(channel)]);
            assert!(matches(&prompt().await?, &json!({ "state": "picked", "by": "a", "game": WOW })));
            // b tapped R.E.P.O. a moment too late
            assert_eq!(line(sp(s).await.answer(id, "b", "g", Some("R.E.P.O.")).await.map_err(e)?).as_deref(), Some("<@a> already picked **World of Warcraft** 🙂"));
            assert_eq!(count("rooms").await?, 1);
            // they've moved: the gathering is over
            at(s, &w, t0 + 40, &[("a", Some(&channel)), ("b", Some(&channel))], None).await?;
            assert!(prompt().await?.is_none());
            Ok(())
        })
        .await;

        h.scenario("two taps at the same moment open one room", async |s| {
            s.race(
                "two taps on the Lobby question at once; whichever claims it opens the room",
                &[("lobby_prompts", &["id", "message_id", "by", "game"]), ("rooms", &["channel_id", "created_by", "game"])],
                false,
                true,
            );
            let w = Place::default();
            let t0 = now(s).await;
            at(s, &w, t0, &[("a", Some("lobby")), ("b", Some("lobby"))], None).await?;
            at(s, &w, t0 + 30, &[], None).await?;
            let id = prompt_id().await?;
            let svc = sp(s).await;
            let (x, y) = tokio::join!(svc.answer(id, "a", "g", Some(WOW)), svc.answer(id, "b", "g", Some("R.E.P.O.")));
            let said = [line(x.map_err(e)?), line(y.map_err(e)?)];
            assert_eq!(said.iter().filter(|l| l.as_deref().is_some_and(|l| l.contains("already picked"))).count(), 1);
            assert_eq!(count("rooms").await?, 1);
            Ok(())
        })
        .await;

        h.scenario("a room that won't open gives the question back", async |s| {
            let w = Place::default();
            let t0 = now(s).await;
            at(s, &w, t0, &[("a", Some("lobby")), ("b", Some("lobby"))], None).await?;
            at(s, &w, t0 + 30, &[], None).await?;
            let id = prompt_id().await?;
            refuse(s, "POST", "/guilds/guild/channels", 400, json!({ "message": "boom" }));
            assert!(line(sp(s).await.answer(id, "a", "g", Some(WOW)).await.map_err(e)?).unwrap_or_default().contains("Couldn't open the room"));
            assert_eq!(prompt_field("state").await?, "open");
            Ok(())
        })
        .await;

        h.scenario("“Just hanging out” clears the question and keeps the Lobby quiet until the gathering breaks up", async |s| {
            let w = Place::default();
            let t0 = now(s).await;
            at(s, &w, t0, &[("a", Some("lobby")), ("b", Some("lobby"))], None).await?;
            at(s, &w, t0 + 30, &[], None).await?;
            tap(s, &format!("lob:{}:chill", prompt_id().await?), "b", "lobby").await?;
            wait_for("dismissed", async || Ok(prompt_field("state").await? == "dismissed")).await?;
            assert!(deleted(s, "/channels/gn/messages/") > 0);
            at(s, &w, t0 + 600, &[], None).await?;
            at(s, &w, t0 + 1200, &[("c", Some("lobby"))], None).await?;
            assert_eq!(posted(s, "gn").len(), 1);
            // later: everyone leaves, then two come back → a new gathering, a new question
            at(s, &w, t0 + 1300, &[("a", None), ("b", None), ("c", None)], None).await?;
            assert!(prompt().await?.is_none());
            at(s, &w, t0 + 2000, &[("a", Some("lobby")), ("b", Some("lobby"))], None).await?;
            at(s, &w, t0 + 2030, &[], None).await?;
            assert_eq!(posted(s, "gn").len(), 2);
            Ok(())
        })
        .await;

        h.scenario("“Other…” opens the full room picker", async |s| {
            let w = Place::default();
            let t0 = now(s).await;
            at(s, &w, t0, &[("a", Some("lobby")), ("b", Some("lobby"))], None).await?;
            at(s, &w, t0 + 30, &[], None).await?;
            let r = tap(s, &format!("lob:{}:other", prompt_id().await?), "a", "lobby").await?;
            assert!(r.to_string().contains("room:open"));
            let r = tap(s, &format!("lob:{}:other", prompt_id().await?), "stranger", "lobby").await?;
            assert!(r["data"]["content"].as_str().unwrap_or("").contains("trio"));
            Ok(())
        })
        .await;

        h.scenario("an unanswered question goes after 10 minutes and isn't asked again that gathering", async |s| {
            let w = Place::default();
            let t0 = now(s).await;
            at(s, &w, t0, &[("a", Some("lobby")), ("b", Some("lobby"))], None).await?;
            assert_eq!(at(s, &w, t0 + 30, &[], None).await?, Some(t0 + 30 + PROMPT_TTL));
            // the minute job does it even without a voice change
            set_time(s, t0 + 30 + PROMPT_TTL).await;
            assert!(sp(s).await.minute(None).await.map_err(e)?.get("expired").is_some_and(Value::is_number));
            assert_eq!(prompt_field("state").await?, "expired");
            assert_eq!(deleted(s, "/channels/gn/messages/"), 1);
            at(s, &w, t0 + 2000, &[], None).await?;
            assert_eq!(posted(s, "gn").len(), 1);
            Ok(())
        })
        .await;

        h.scenario("a question that fails to post leaves the gathering quiet; the next gathering can ask", async |s| {
            let w = Place::default();
            let t0 = now(s).await;
            refuse(s, "POST", "/channels/gn/messages", 403, json!({ "message": "Missing Access" }));
            at(s, &w, t0, &[("a", Some("lobby")), ("b", Some("lobby"))], None).await?;
            at(s, &w, t0 + 30, &[], None).await?;
            at(s, &w, t0 + 90, &[], None).await?;
            assert_eq!(posted(s, "gn").len(), 1);
            assert_eq!(prompt_field("state").await?, "failed");
            plain(s);
            at(s, &w, t0 + 100, &[("b", None)], None).await?;
            at(s, &w, t0 + 200, &[("b", Some("lobby"))], None).await?;
            at(s, &w, t0 + 230, &[], None).await?;
            assert_eq!(prompt_field("state").await?, "open");
            Ok(())
        })
        .await;

        h.scenario("a planned night owns the Lobby: none while one starts within 15 min or is on", async |s| {
            let w = Place::default();
            let t0 = now(s).await;
            // (plan 07: a night ahead gets its own card instead; in its last minute, not even that)
            let soon = t0 + 90;
            db::query!("INSERT INTO game_nights (day, stage, game, start_at, reminded) VALUES ({DAY}, 'set', 'R.E.P.O.', {soon}, false)").insert().await?;
            at(s, &w, t0, &[("a", Some("lobby")), ("b", Some("lobby"))], None).await?;
            assert_eq!(at(s, &w, t0 + 60, &[], None).await?, None);
            // it started, its room is open
            let began = t0 - 60;
            db::query!("UPDATE game_nights SET start_at = {began}, reminded = true WHERE day = {DAY}").update().await?;
            db::query!("INSERT INTO rooms (channel_id, game, day, created_at) VALUES ('repo', 'R.E.P.O.', {DAY}, {began})").insert().await?;
            assert_eq!(at(s, &w, t0 + 120, &[], None).await?, None);
            // its room failed to open: the night is still on, so still no question
            sql("DELETE FROM rooms").await?;
            assert_eq!(at(s, &w, t0 + 150, &[], None).await?, None);
            assert!(posted(s, "gn").is_empty());
            // voting still in progress, but the card already names the game: no question, its room (19 Nov)
            sql("DELETE FROM rooms").await?;
            db::query!("UPDATE game_nights SET stage = 'time', start_at = NULL, reminded = false WHERE day = {DAY}").update().await?;
            at(s, &w, t0 + 180, &[], None).await?;
            assert!(posted(s, "gn").is_empty());
            assert_eq!(db::query!("SELECT game::text FROM rooms").select_as::<String>().await?, ["R.E.P.O."]);
            Ok(())
        })
        .await;

        h.scenario("an ask-stage card nobody voted a game on still names the usual game: no question, and nobody is moved (20 Nov)", async |s| {
            let w = Place::default();
            let t0 = now(s).await;
            // WoW on both recent nights: the card assumes it
            let (d5, d7) = (t0 - 5 * 86400, t0 - 3 * 86400);
            db::query!("INSERT INTO game_nights (day, stage, game, start_at, reminded) VALUES ('2026-11-05', 'set', {WOW}, {d5}, true), ('2026-11-07', 'set', {WOW}, {d7}, true)").insert().await?;
            db::query!("INSERT INTO game_nights (day, stage) VALUES ({DAY}, 'ask')").insert().await?;
            at(s, &w, t0, &[("a", Some("lobby")), ("b", Some("lobby"))], None).await?;
            at(s, &w, t0 + 30, &[], None).await?;
            assert!(posted(s, "gn").is_empty());
            assert_eq!(count("rooms").await?, 0);
            Ok(())
        })
        .await;

        h.scenario("someone voted a different game than the usual one, tied with another: the question still comes", async |s| {
            let w = Place::default();
            let t0 = now(s).await;
            let (d5, d7) = (t0 - 5 * 86400, t0 - 3 * 86400);
            db::query!("INSERT INTO game_nights (day, stage, game, start_at, reminded) VALUES ('2026-11-05', 'set', {WOW}, {d5}, true), ('2026-11-07', 'set', {WOW}, {d7}, true)").insert().await?;
            db::query!("INSERT INTO game_nights (day, stage) VALUES ({DAY}, 'game')").insert().await?;
            db::query!("INSERT INTO game_night_votes (day, stage, user_id, choice, voted_at) VALUES ({DAY}, 'game', 'a', 'R.E.P.O.', '1'), ({DAY}, 'game', 'b', {WOW}, '2')").insert().await?;
            at(s, &w, t0, &[("a", Some("lobby")), ("b", Some("lobby"))], None).await?;
            at(s, &w, t0 + 30, &[], None).await?;
            assert!(posted(s, "gn").first().map(|c| body(c).to_string()).unwrap_or_default().contains("move everyone in the Lobby there"));
            Ok(())
        })
        .await;

        h.scenario("someone already in a game room: no question (joiners get pulled there instead)", async |s| {
            let w = Place::default();
            let t0 = now(s).await;
            room("wow", WOW, t0 - 600, None).await?;
            at(s, &w, t0, &[("c", Some("wow")), ("a", Some("lobby")), ("b", Some("lobby"))], None).await?;
            at(s, &w, t0 + 60, &[], None).await?;
            assert!(posted(s, "gn").is_empty());
            Ok(())
        })
        .await;

        h.scenario("no snapshot from the gateway: live.ts doesn't react at all", async |s| {
            // react() is only ever called once presence is ready; this pins what live.rs relies on
            assert!(!s.service::<Presence>().await.is_ready());
            Ok(())
        })
        .await;

        // ------------------------------------------------------------ pulling people in
        h.scenario("joining the Lobby while one game room is in use pulls you in once, with a way back", async |s| {
            let w = Place::default();
            let t0 = now(s).await;
            room("wow", WOW, t0 - 600, None).await?;
            at(s, &w, t0, &[("b", Some("wow"))], None).await?;
            at(s, &w, t0 + 10, &[("a", Some("lobby"))], Some(change("a", None, Some("lobby")))).await?;
            let mv = s.calls().into_iter().find(|c| c.method == "PATCH" && c.path == "/guilds/guild/members/a").expect("the move");
            assert_eq!(body(&mv), json!({ "channel_id": "wow" }));
            let note = body(&posted(s, "wow")[0]);
            assert_eq!(note["content"], "👋 Pulled <@a> in from the Lobby: <@b> is here.");
            assert_eq!(note["flags"], SILENT);
            assert!(note["components"].to_string().contains("lob:back:a"));
            // back in the Lobby on their own later: not pulled again
            let from = s.calls().len();
            at(s, &w, t0 + 60, &[("a", Some("lobby"))], Some(change("a", None, Some("lobby")))).await?;
            assert!(!since(s, from).iter().any(|c| c.path == "/guilds/guild/members/a"));
            // the note removes itself after two minutes
            let kept = first("SELECT * FROM fleeting").await?.unwrap_or(Value::Null);
            assert_eq!((kept["channel_id"].clone(), kept["delete_at"].clone()), (json!("wow"), json!(t0 + 10 + NOTE_TTL)));
            set_time(s, t0 + 9 + NOTE_TTL).await;
            assert!(!sp(s).await.minute(None).await.map_err(e)?.contains_key("notes"));
            set_time(s, t0 + 10 + NOTE_TTL).await;
            assert_eq!(sp(s).await.minute(None).await.map_err(e)?.get("notes"), Some(&json!(1)));
            let gone = format!("/channels/wow/messages/{}", kept["message_id"].as_str().unwrap_or(""));
            assert!(s.calls().iter().any(|c| c.method == "DELETE" && c.path == gone));
            assert_eq!(count("fleeting").await?, 0);
            Ok(())
        })
        .await;

        h.scenario("no pull when you came out of that room, when two rooms are in use, or during a planned night", async |s| {
            let w = Place::default();
            let t0 = now(s).await;
            room("wow", WOW, t0 - 600, None).await?;
            room("repo", "R.E.P.O.", t0 - 600, None).await?;
            at(s, &w, t0, &[("b", Some("wow")), ("a", Some("wow"))], None).await?;
            at(s, &w, t0 + 10, &[("a", Some("lobby"))], Some(change("a", Some("wow"), Some("lobby")))).await?;
            at(s, &w, t0 + 20, &[("c", Some("repo"))], None).await?;
            at(s, &w, t0 + 30, &[("a", None)], None).await?;
            at(s, &w, t0 + 40, &[("a", Some("lobby"))], Some(change("a", None, Some("lobby")))).await?;
            assert!(member_moves(&s.calls()).is_empty());
            Ok(())
        })
        .await;

        h.scenario("↩ Back to the Lobby moves them back and keeps the Lobby quiet", async |s| {
            let w = Place::default();
            let t0 = now(s).await;
            room("wow", WOW, t0 - 600, None).await?;
            at(s, &w, t0, &[("a", Some("wow")), ("b", Some("wow"))], None).await?;
            let due = t0 + 120;
            db::query!("INSERT INTO fleeting (message_id, channel_id, delete_at) VALUES ('n1', 'wow', {due})").insert().await?;
            assert_eq!(sp(s).await.go_back("wow", &["a".into(), "b".into()], Some("n1"), Some(t0), None).await.map_err(e)?, None);
            assert_eq!(member_moves(&s.calls()), [json!("lobby"), json!("lobby")]);
            assert!(s.calls().iter().any(|c| c.method == "DELETE" && c.path == "/channels/wow/messages/n1"));
            // they trickle into the Lobby one by one: no question for this gathering
            at(s, &w, t0 + 2, &[("a", Some("lobby"))], None).await?;
            at(s, &w, t0 + 3, &[("b", Some("lobby"))], None).await?;
            at(s, &w, t0 + 60, &[], None).await?;
            assert!(posted(s, "gn").is_empty());
            assert_eq!(prompt_field("state").await?, "undone");
            // nobody left in the room to move back
            assert!(sp(s).await.go_back("wow", &["a".into()], None, Some(t0 + 70), None).await.map_err(e)?.unwrap_or_default().contains("Nobody to move back"));
            Ok(())
        })
        .await;

        h.scenario("the ↩ button is the trio's, and goes through the interaction", async |s| {
            let w = Place::default();
            let t0 = now(s).await;
            room("wow", WOW, t0 - 600, None).await?;
            at(s, &w, t0, &[("a", Some("wow"))], None).await?;
            assert_eq!(tap(s, "lob:back:a", "a", "wow").await?["type"], 6);
            wait_for("the move back", async || Ok(s.calls().iter().any(|c| c.method == "PATCH" && c.path == "/guilds/guild/members/a"))).await?;
            Ok(())
        })
        .await;

        // ------------------------------------------------------------ sessions
        h.scenario("an unplanned session: quiet line at 2 min, a game night at 10, wrapped up 15 min after it drops below two", async |s| {
            let w = Place::default();
            let t0 = now(s).await;
            room("wow", WOW, t0 - 86400, None).await?;
            at(s, &w, t0, &[("a", Some("wow"))], None).await?;
            assert!(session(WOW).await?.is_none()); // one person isn't a session
            at(s, &w, t0 + 10, &[("b", Some("wow"))], None).await?;
            assert!(matches(&session(WOW).await?, &json!({ "day": DAY, "started_at": t0 + 10, "who": ["a", "b"] })));
            at(s, &w, t0 + 60, &[], None).await?;
            assert!(posted(s, "gn").is_empty());
            at(s, &w, t0 + 130, &[], None).await?;
            let l = body(&posted(s, "gn")[0]);
            assert_eq!(
                (l["content"].clone(), l["flags"].clone(), l["allowed_mentions"].clone()),
                (json!("🎮 <@a> and <@b> are in **World of Warcraft** → <#wow>"), json!(SILENT), json!({ "parse": [] }))
            );
            assert_eq!(plays(WOW).await?, 3);
            at(s, &w, t0 + 10 + 600, &[], None).await?;
            assert!(matches(&session(WOW).await?, &json!({ "counted": true })));
            assert_eq!(plays(WOW).await?, 4);
            // the third joins: the line follows
            at(s, &w, t0 + 700, &[("c", Some("wow"))], None).await?;
            assert_eq!(last_gn_edit(s), "🎮 <@a>, <@b> and <@c> are in **World of Warcraft** → <#wow>");
            // down to one at +2810 (2800 s together), and nobody back for 15 min
            at(s, &w, t0 + 2810, &[("a", None), ("b", None)], None).await?;
            set_time(s, t0 + 2810 + END_GRACE).await;
            assert_eq!(sp(s).await.minute(None).await.map_err(e)?.get("finished"), Some(&json!([WOW])));
            assert_eq!(last_gn_edit(s), "🎮 <@a>, <@b> and <@c> played **World of Warcraft** for 47 min");
            assert!(matches(&session(WOW).await?, &json!({ "finished": true, "counted": true, "together_secs": 2800 })));
            assert_eq!(plays(WOW).await?, 4); // counted once
            // and the stats know
            let a = s.service::<Activity>().await;
            let c = a.crunch(t0 - 3600, t0 + 7200).await?;
            assert_eq!((c.nights.played, c.nights.unplanned), (1, 1));
            assert_eq!(c.nights.games.iter().find(|(g, _)| g == WOW).map(|(_, n)| *n), Some(1));
            assert!(a.stats_body("Week", &c, None).await?.join("\n").contains("🎉 1 game night played (1 unplanned)"));
            Ok(())
        })
        .await;

        h.scenario("a short session doesn't count, and its line goes", async |s| {
            let w = Place::default();
            let t0 = now(s).await;
            room("wow", WOW, t0, None).await?;
            at(s, &w, t0, &[("a", Some("wow")), ("b", Some("wow"))], None).await?;
            at(s, &w, t0 + 180, &[], None).await?;
            assert_eq!(posted(s, "gn").len(), 1);
            at(s, &w, t0 + 300, &[("b", None)], None).await?;
            set_time(s, t0 + 300 + END_GRACE).await;
            sp(s).await.minute(None).await.map_err(e)?;
            assert!(deleted(s, "/channels/gn/messages/") > 0);
            assert!(matches(&session(WOW).await?, &json!({ "counted": false, "finished": true, "message_id": null })));
            assert_eq!(plays(WOW).await?, 3);
            Ok(())
        })
        .await;

        h.scenario("all three of us there: no line (nobody's missing), still a game night", async |s| {
            let w = Place::default();
            let t0 = now(s).await;
            room("wow", WOW, t0, None).await?;
            at(s, &w, t0, &[("a", Some("wow")), ("b", Some("wow")), ("c", Some("wow"))], None).await?;
            at(s, &w, t0 + 700, &[], None).await?;
            assert!(posted(s, "gn").is_empty());
            assert!(matches(&session(WOW).await?, &json!({ "counted": true })));
            Ok(())
        })
        .await;

        h.scenario("a short break doesn't end it; back within 15 min is the same session", async |s| {
            let w = Place::default();
            let t0 = now(s).await;
            room("wow", WOW, t0, None).await?;
            at(s, &w, t0, &[("a", Some("wow")), ("b", Some("wow"))], None).await?;
            at(s, &w, t0 + 300, &[("b", None)], None).await?;
            at(s, &w, t0 + 600, &[("b", Some("wow"))], None).await?;
            set_time(s, t0 + 1300).await;
            sp(s).await.minute(None).await.map_err(e)?;
            at(s, &w, t0 + 1300, &[], None).await?;
            assert!(matches(&session(WOW).await?, &json!({ "finished": false, "together_secs": 300, "counted": true }))); // 300 + 700 live
            Ok(())
        })
        .await;

        h.scenario("the room vanishing mid-session wraps it up without an alert", async |s| {
            let w = Place::default();
            let t0 = now(s).await;
            room("wow", WOW, t0, None).await?;
            at(s, &w, t0, &[("a", Some("wow")), ("b", Some("wow"))], None).await?;
            at(s, &w, t0 + 900, &[], None).await?;
            sql("DELETE FROM rooms").await?;
            let from = s.logs().len(); // what's logged from here on
            assert_eq!(sp(s).await.minute(None).await.map_err(e)?.get("finished"), Some(&json!([WOW])));
            assert!(!s.logs()[from..].join(" ").contains("failed"));
            Ok(())
        })
        .await;

        h.scenario("a failed line is tried again; a line swept away at 03:00 doesn't upset anything", async |s| {
            let w = Place::default();
            let t0 = now(s).await;
            room("wow", WOW, t0, None).await?;
            let mode = Arc::new(AtomicU8::new(1));
            let m = mode.clone();
            s.answer_with(move |c| match m.load(Ordering::SeqCst) {
                1 if c.method == "POST" && c.path == "/channels/gn/messages" => Some(Reply::status(403, json!({ "message": "boom" }))),
                2 if c.method == "PATCH" && c.path.starts_with("/channels/gn/messages/") => Some(Reply::status(404, json!({ "message": "Unknown Message" }))),
                _ => None,
            });
            at(s, &w, t0, &[("a", Some("wow")), ("b", Some("wow"))], None).await?;
            at(s, &w, t0 + 130, &[], None).await?;
            assert_eq!(session(WOW).await?.map(|r| r["message_id"].clone()), Some(Value::Null));
            mode.store(2, Ordering::SeqCst);
            at(s, &w, t0 + 190, &[], None).await?;
            assert_ne!(session(WOW).await?.map(|r| r["message_id"].clone()), Some(Value::Null));
            at(s, &w, t0 + 700, &[("b", None)], None).await?;
            set_time(s, t0 + 700 + END_GRACE).await;
            sp(s).await.minute(None).await.map_err(e)?;
            assert!(matches(&session(WOW).await?, &json!({ "finished": true, "counted": true })));
            Ok(())
        })
        .await;

        h.scenario("the day's planned night starting with the same game takes the session over: one night, not two", async |s| {
            let w = Place::default();
            s.set_time("2026-11-10T07:00:00Z").await; // 09:00 in Vilnius: a long day ahead
            let t0 = now(s).await;
            room("wow", WOW, t0, None).await?;
            at(s, &w, t0, &[("a", Some("wow")), ("b", Some("wow"))], None).await?;
            at(s, &w, t0 + 700, &[], None).await?;
            assert_eq!(plays(WOW).await?, 4);
            // the night (planned for WoW, starting now) claims its start: plays +1, the session -1
            let st = t0 + 700;
            db::query!("INSERT INTO game_nights (day, stage, game, start_at, reminded) VALUES ({DAY}, 'set', {WOW}, {st}, true)").insert().await?;
            db::query!("UPDATE games SET plays = 5 WHERE name = {WOW}").update().await?;
            sp(s).await.absorb(DAY, WOW).await.map_err(e)?;
            assert_eq!(plays(WOW).await?, 4);
            assert!(matches(&session(WOW).await?, &json!({ "absorbed": true, "counted": false, "finished": true })));
            assert!(deleted(s, "/channels/gn/messages/") > 0);
            // the room's the night's now; hours later (the night's long over) that day it's still the one night
            db::query!("UPDATE rooms SET day = {DAY} WHERE channel_id = 'wow'").update().await?;
            at(s, &w, t0 + 8 * 3600, &[], None).await?;
            at(s, &w, t0 + 9 * 3600, &[], None).await?;
            assert_eq!(count("sessions").await?, 1);
            assert!(matches(&session(WOW).await?, &json!({ "day": DAY, "absorbed": true, "counted": false })));
            assert_eq!(plays(WOW).await?, 4);
            Ok(())
        })
        .await;

        h.scenario("after the day's planned night, playing that game again the same day isn't a second night", async |s| {
            let w = Place::default();
            let t0 = now(s).await;
            let st = t0 - 8 * 3600;
            db::query!("INSERT INTO game_nights (day, stage, game, start_at, reminded) VALUES ({DAY}, 'set', 'R.E.P.O.', {st}, true)").insert().await?;
            room("repo", "R.E.P.O.", t0, None).await?;
            at(s, &w, t0, &[("a", Some("repo")), ("b", Some("repo"))], None).await?;
            at(s, &w, t0 + 700, &[], None).await?;
            assert!(matches(&session("R.E.P.O.").await?, &json!({ "counted": false })));
            assert_eq!(plays("R.E.P.O.").await?, 5);
            Ok(())
        })
        .await;

        h.scenario("absorbing with nothing to absorb is a no-op", async |s| {
            sp(s).await.absorb(DAY, WOW).await.map_err(e)?;
            assert!(s.calls().is_empty());
            Ok(())
        })
        .await;

        h.scenario("words", async |_s| {
            assert_eq!(spontaneous::names(&["a".into()]), "<@a>");
            assert_eq!(spontaneous::minutes(30), "1 min");
            assert_eq!(spontaneous::minutes(3600 + 20 * 60), "1 h 20 min");
            assert_eq!(spontaneous::minutes(7200), "2 h");
            Ok(())
        })
        .await;

        // ------------------------------------------------------------ 🎮 game detection (PRESENCES=1)
        h.scenario("two in the Lobby playing the same game skip the question: straight to its room, with ↩", async |s| {
            let w = Place::default();
            let on = detecting(s).await;
            let t0 = now(s).await;
            playing(s, "a", &[WOW]).await;
            playing(s, "b", &["world of warcraft"]).await; // Discord's spelling may differ in case
            at(s, &w, t0, &[("a", Some("lobby")), ("b", Some("lobby"))], None).await?;
            set_time(s, t0 + 30).await;
            assert_eq!(on.react(&w.get(), Some(t0 + 30), None).await.map_err(e)?, None);
            assert!(posted(s, "gn").is_empty());
            let r = first("SELECT * FROM rooms").await?.unwrap_or(Value::Null);
            assert_eq!(r["game"], WOW);
            assert_eq!(member_moves(&s.calls()).len(), 2);
            let n = body(&posted(s, r["channel_id"].as_str().unwrap_or(""))[0]);
            assert_eq!(n["content"], "🎮 Saw <@a> and <@b> in **World of Warcraft**, so I brought you over.");
            assert!(n["components"].to_string().contains("lob:back:a,b"));
            assert_eq!(prompt_field("state").await?, "moved");
            // without game detection the same moment just asks
            sql("DELETE FROM lobby_prompts").await?;
            sql("DELETE FROM rooms").await?;
            sp(s).await.react(&w.get(), Some(t0 + 31), None).await.map_err(e)?;
            assert_eq!(posted(s, "gn").len(), 1);
            Ok(())
        })
        .await;

        h.scenario("different games, or only one of us in a known game: ask, that game first", async |s| {
            let w = Place::default();
            let on = detecting(s).await;
            let t0 = now(s).await;
            playing(s, "a", &[WOW]).await;
            playing(s, "b", &["R.E.P.O."]).await;
            at(s, &w, t0, &[("a", Some("lobby")), ("b", Some("lobby"))], None).await?;
            on.react(&w.get(), Some(t0 + 30), None).await.map_err(e)?;
            assert_eq!(posted(s, "gn").len(), 1);
            // b stops; only a plays something we know → asked, with WoW first (R.E.P.O. is otherwise first)
            sql("DELETE FROM lobby_prompts").await?;
            playing(s, "b", &[]).await;
            on.react(&w.get(), Some(t0 + 31), None).await.map_err(e)?;
            let q = body(&posted(s, "gn")[1]);
            let labels: Vec<Value> = q["components"][0]["components"][1]["components"].as_array().cloned().unwrap_or_default().into_iter().map(|b| b["label"].clone()).collect();
            assert_eq!(labels, [json!(WOW), json!("R.E.P.O.")]);
            Ok(())
        })
        .await;

        h.scenario("a name Discord uses that we don't know is learned with one tap, never silently", async |s| {
            let w = Place::default();
            let on = detecting(s).await;
            let t0 = now(s).await;
            playing(s, "a", &["World of Warcraft: Forever", "Visual Studio Code"]).await;
            playing(s, "b", &["World of Warcraft: Forever"]).await;
            at(s, &w, t0, &[("a", Some("lobby")), ("b", Some("lobby"))], None).await?;
            on.react(&w.get(), Some(t0 + 30), None).await.map_err(e)?;
            assert!(matches(&prompt().await?, &json!({ "state": "open", "activity": "World of Warcraft: Forever" })));
            let id = prompt_id().await?;
            let Some(Notice::Message(r)) = on.answer(id, "a", "g", Some(WOW)).await.map_err(e)? else { panic!("the offer") };
            assert_eq!(r["content"], "Discord says you were playing *World of Warcraft: Forever*. Is that **World of Warcraft**?");
            assert!(r["components"].to_string().contains(&format!("lob:{id}:alias")));
            assert_eq!(line(on.answer(id, "a", "alias", None).await.map_err(e)?).as_deref(), Some("👍 From now on, two of you in *World of Warcraft: Forever* go straight to **World of Warcraft**."));
            // next evening: straight there
            at(s, &w, t0 + 60, &[("a", None), ("b", None)], None).await?;
            sql("DELETE FROM rooms").await?;
            at(s, &w, t0 + 3600, &[("a", Some("lobby")), ("b", Some("lobby"))], None).await?;
            set_time(s, t0 + 3630).await;
            on.react(&w.get(), Some(t0 + 3630), None).await.map_err(e)?;
            assert_eq!(prompt_field("state").await?, "moved");
            // a tap on the offer with nothing to learn is harmless
            assert_eq!(line(on.answer(prompt_id().await?, "a", "alias", None).await.map_err(e)?).as_deref(), Some("🤷"));
            Ok(())
        })
        .await;

        h.scenario("two of us playing the same game before anyone's in voice: its room is ready under the Lobby, once a day", async |s| {
            let w = Place::default();
            let on = detecting(s).await;
            let t0 = now(s).await;
            room("wow", WOW, t0 - 86400, Some(t0 - 80000)).await?;
            playing(s, "a", &[WOW]).await;
            on.react(&w.get(), Some(t0), None).await.map_err(e)?;
            assert!(s.calls().is_empty()); // one person isn't enough
            playing(s, "b", &[WOW]).await;
            w.set("c", Some("lobby"));
            on.react(&w.get(), Some(t0 + 5), None).await.map_err(e)?;
            assert!(s.calls().iter().any(|c| c.method == "PATCH" && c.path == "/channels/wow" && body(c)["parent_id"] == "voice")); // out of the archive
            assert!(!s.calls().iter().any(|c| c.path.starts_with("/guilds/guild/members/"))); // nobody's moved, nothing's posted
            assert!(!s.calls().iter().any(|c| c.method == "POST" && c.path.ends_with("/messages")));
            assert!(matches(&first("SELECT * FROM rooms").await?, &json!({ "archived_at": null, "last_seen": null })));
            // nobody came: it archives itself after an hour like any never-joined room, and isn't brought back again today
            let gone = t0 + 3600;
            db::query!("UPDATE rooms SET archived_at = {gone}").update().await?;
            let from = s.calls().len();
            on.react(&w.get(), Some(t0 + 3700), None).await.map_err(e)?;
            assert!(since(s, from).is_empty());
            Ok(())
        })
        .await;

        h.scenario("no ready room when one of the players is already in voice, a night is on its way, or detection is off", async |s| {
            let w = Place::default();
            let on = detecting(s).await;
            let t0 = now(s).await;
            playing(s, "a", &[WOW]).await;
            playing(s, "b", &[WOW]).await;
            sp(s).await.react(&w.get(), Some(t0), None).await.map_err(e)?; // detection off
            w.set("a", Some("lobby"));
            on.react(&w.get(), Some(t0), None).await.map_err(e)?; // a's in the Lobby: that flow has them
            w.delete("a");
            let st = t0 + 300;
            db::query!("INSERT INTO game_nights (day, stage, game, start_at, reminded) VALUES ({DAY}, 'set', 'R.E.P.O.', {st}, false)").insert().await?;
            on.react(&w.get(), Some(t0), None).await.map_err(e)?;
            assert_eq!(count("rooms").await?, 0);
            Ok(())
        })
        .await;

        h.scenario("a room that can't be got ready gives the day's claim back", async |s| {
            let w = Place::default();
            let on = detecting(s).await;
            playing(s, "a", &[WOW]).await;
            playing(s, "b", &[WOW]).await;
            refuse(s, "POST", "/guilds/guild/channels", 400, json!({ "message": "boom" }));
            on.react(&w.get(), Some(now(s).await), None).await.map_err(e)?;
            assert_eq!(count("ready_rooms").await?, 0);
            Ok(())
        })
        .await;

        h.scenario("what someone's playing: only “Playing …”, and a listener hears only real changes", async |s| {
            let presence: Arc<Presence> = s.service::<Presence>().await.into();
            let heard = Arc::new(Mutex::new(Vec::<Vec<String>>::new()));
            let into = heard.clone();
            let _listening = presence.on_playing(Arc::new(move |_u: &str, names: &[String]| {
                into.lock().unwrap().push(names.to_vec());
                Ok(())
            }));
            presence.set_activities("a", &[Playing { kind: 0, name: WOW.into() }, Playing { kind: 2, name: "Spotify".into() }, Playing { kind: 4, name: "Custom Status".into() }]);
            presence.set_activities("a", &[Playing { kind: 0, name: WOW.into() }]);
            presence.set_activities("a", &[]);
            assert_eq!(*heard.lock().unwrap(), [vec![WOW.to_owned()], vec![]]);
            assert!(presence.playing("a").is_empty());
            Ok(())
        })
        .await;

        h.scenario("game detection is off unless PRESENCES=1", async |_s| {
            let base = [
                "DATABASE_URL",
                "DISCORD_TOKEN",
                "DISCORD_PUBLIC_KEY",
                "DISCORD_APP_ID",
                "INGEST_SECRET",
                "ADMIN_SECRET",
                "GUILD_ID",
                "CHANNEL_ID",
                "GAME_CHANNEL_ID",
                "PLAYERS",
                "LOBBY_CHANNEL_ID",
                "VOICE_CATEGORY_ID",
            ];
            let load = |presences: Option<&str>| {
                AppConfig::load(|k| {
                    if base.contains(&k) {
                        Some("x".to_owned())
                    } else if k == "PRESENCES" {
                        presences.map(str::to_owned)
                    } else {
                        None
                    }
                })
                .map_err(|err| laravel::Error::msg(format!("{err:?}")))
            };
            assert!(!load(None)?.presences);
            assert!(load(Some("1"))?.presences);
            Ok(())
        })
        .await;

        h.scenario("an auto-move whose room won't open keeps the gathering quiet and says so", async |s| {
            let w = Place::default();
            let on = detecting(s).await;
            let t0 = now(s).await;
            playing(s, "a", &[WOW]).await;
            playing(s, "b", &[WOW]).await;
            at(s, &w, t0, &[("a", Some("lobby")), ("b", Some("lobby"))], None).await?;
            refuse(s, "POST", "/guilds/guild/channels", 400, json!({ "message": "boom" }));
            let from = s.logs().len(); // what's logged from here on
            on.react(&w.get(), Some(t0 + 30), None).await.map_err(e)?;
            assert!(s.logs()[from..].join(" ").contains("moving the Lobby into the game we're playing failed"));
            assert_eq!(prompt_field("state").await?, "failed");
            assert!(posted(s, "gn").is_empty());
            Ok(())
        })
        .await;

        // ------------------------------------------------------------ 🧠 the news writer places names Discord uses
        h.scenario("a new name Discord uses waits for the writer once; its yes becomes an alias, so two of us in it go straight to the room", async |s| {
            let w = Place::default();
            let on = detecting(s).await;
            let t0 = now(s).await;
            let names = |list: &[&str]| list.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
            assert_eq!(on.learn(&names(&["World of Warcraft: Forever", WOW]), Some(t0)).await.map_err(e)?, ["World of Warcraft: Forever"]);
            // seen again: still once, first seen when it was
            assert!(on.learn(&names(&["World of Warcraft: Forever"]), Some(t0 + 7200)).await.map_err(e)?.is_empty());
            assert_eq!(
                on.names_waiting().await.map_err(e)?,
                json!({
                    "games": [{ "name": "R.E.P.O.", "emoji": "📦" }, { "name": WOW, "emoji": "🐉" }],
                    "names": [{ "name": "World of Warcraft: Forever", "first_seen": "2026-11-10T19:00:00.000Z" }],
                })
            );
            assert_eq!(on.place("World of Warcraft: Forever", Some("world of warcraft"), None).await.map_err(e)?, Placed::Ok { name: "World of Warcraft: Forever".into(), game: Some(WOW.into()) });
            let aliases = db::query!("SELECT activity || '|' || game || '|' || added_by FROM game_aliases").select_as::<String>().await?;
            assert_eq!(aliases, [format!("World of Warcraft: Forever|{WOW}|writer")]);
            assert!(names_of(&on.names_waiting().await.map_err(e)?).is_empty());
            // once per name: a second answer changes nothing
            assert_eq!(
                on.place("World of Warcraft: Forever", None, None).await.map_err(e)?,
                Placed::Refused { status: 409, error: "\"World of Warcraft: Forever\" isn't waiting any more (answered: World of Warcraft)".into() }
            );
            assert!(on.learn(&names(&["World of Warcraft: Forever"]), None).await.map_err(e)?.is_empty());
            playing(s, "a", &["World of Warcraft: Forever"]).await;
            playing(s, "b", &["World of Warcraft: Forever"]).await;
            at(s, &w, t0, &[("a", Some("lobby")), ("b", Some("lobby"))], None).await?;
            on.react(&w.get(), Some(t0 + 30), None).await.map_err(e)?;
            assert_eq!(prompt_field("state").await?, "moved");
            assert_eq!(to_gemini(s), 0);
            Ok(())
        })
        .await;

        h.scenario("the writer says it's not one of ours: no alias, and no “is that …?” offer for it either", async |s| {
            let w = Place::default();
            let on = detecting(s).await;
            on.learn(&["Visual Studio Code".to_owned()], None).await.map_err(e)?;
            assert_eq!(on.place("visual studio code", None, None).await.map_err(e)?, Placed::Ok { name: "Visual Studio Code".into(), game: None });
            assert_eq!(count("game_aliases").await?, 0);
            playing(s, "a", &["Visual Studio Code"]).await;
            playing(s, "b", &["Visual Studio Code"]).await;
            let t = now(s).await;
            at(s, &w, t, &[("a", Some("lobby")), ("b", Some("lobby"))], None).await?;
            let t = now(s).await;
            on.react(&w.get(), Some(t + 30), None).await.map_err(e)?;
            assert_eq!(prompt_field("activity").await?, Value::Null);
            Ok(())
        })
        .await;

        h.scenario("an answer that isn't one of our games is refused and the name keeps waiting; a name nobody saw is 404", async |s| {
            let svc = sp(s).await;
            svc.learn(&["Peak".to_owned()], None).await.map_err(e)?;
            assert!(matches!(svc.place("Peak", Some("Some Game We Never Added"), None).await.map_err(e)?, Placed::Refused { status: 400, .. }));
            assert_eq!(names_of(&svc.names_waiting().await.map_err(e)?), ["Peak"]);
            assert_eq!(svc.place("Lethal Company", None, None).await.map_err(e)?, Placed::Refused { status: 404, error: "no name \"Lethal Company\" is waiting".into() });
            Ok(())
        })
        .await;

        h.scenario("no word from the writer yet: the Lobby question still teaches it with one tap, and then it's off the writer's list", async |s| {
            let w = Place::default();
            let on = detecting(s).await;
            let t0 = now(s).await;
            on.learn(&["World of Warcraft: Forever".to_owned()], Some(t0)).await.map_err(e)?;
            playing(s, "a", &["World of Warcraft: Forever"]).await;
            playing(s, "b", &["World of Warcraft: Forever"]).await;
            at(s, &w, t0, &[("a", Some("lobby")), ("b", Some("lobby"))], None).await?;
            on.react(&w.get(), Some(t0 + 30), None).await.map_err(e)?;
            assert!(matches(&prompt().await?, &json!({ "state": "open", "activity": "World of Warcraft: Forever" })));
            let id = prompt_id().await?;
            on.answer(id, "a", "g", Some(WOW)).await.map_err(e)?;
            assert_eq!(line(on.answer(id, "a", "alias", None).await.map_err(e)?).as_deref(), Some("👍 From now on, two of you in *World of Warcraft: Forever* go straight to **World of Warcraft**."));
            assert!(names_of(&on.names_waiting().await.map_err(e)?).is_empty());
            // the writer's late answer keeps the tap's alias
            assert_eq!(
                on.place("World of Warcraft: Forever", None, None).await.map_err(e)?,
                Placed::Refused { status: 409, error: "\"World of Warcraft: Forever\" isn't waiting any more (known already)".into() }
            );
            assert_eq!(db::query!("SELECT game || '|' || added_by FROM game_aliases").select_as::<String>().await?, [format!("{WOW}|a")]);
            Ok(())
        })
        .await;

        h.scenario("GET /news/names and POST /news/name: the news writer's key, JSON both ways, a refusal's status with its reason", async |s| {
            let get = async |path: &str, token: &str| s.app.get(path).header("authorization", format!("Bearer {token}")).await;
            let post = async |path: &str, body: String, token: &str| s.app.post(path).header("content-type", "application/json").header("authorization", format!("Bearer {token}")).body(body).await;
            let t = now(s).await;
            sp(s).await.learn(&["Peak".to_owned(), "Lethal Company".to_owned()], Some(t - 60)).await.map_err(e)?;
            get("/news/names", "x").await.assert_status(401);
            post("/news/name", json!({ "name": "Peak", "game": null }).to_string(), "x").await.assert_status(401);
            let q = get("/news/names", "w").await;
            q.assert_status(200);
            assert_eq!(
                q.json(),
                json!({
                    "games": [{ "name": "R.E.P.O.", "emoji": "📦" }, { "name": WOW, "emoji": "🐉" }],
                    "names": [{ "name": "Lethal Company", "first_seen": "2026-11-10T18:59:00.000Z" }, { "name": "Peak", "first_seen": "2026-11-10T18:59:00.000Z" }],
                })
            );
            post("/news/name", "not json".into(), "w").await.assert_status(400);
            post("/news/name", json!({ "name": "Peak" }).to_string(), "w").await.assert_status(400);
            let ok = post("/news/name", json!({ "name": "Peak", "game": "R.E.P.O.", "reason": "a test" }).to_string(), "w").await;
            ok.assert_status(200);
            assert_eq!(ok.json(), json!({ "ok": true, "name": "Peak", "game": "R.E.P.O." }));
            let again = post("/news/name", json!({ "name": "Peak", "game": null }).to_string(), "w").await;
            again.assert_status(409);
            assert_eq!(again.json(), json!({ "error": "\"Peak\" isn't waiting any more (answered: R.E.P.O.)" }));
            assert_eq!(names_of(&get("/news/names", "w").await.json()), ["Lethal Company"]);
            // no writer key configured: both routes are 404
            s.app.swap(AppConfig { news_writer_key: None, ..s.config().clone() });
            get("/news/names", "w").await.assert_status(404);
            post("/news/name", json!({ "name": "Lethal Company", "game": null }).to_string(), "w").await.assert_status(404);
            assert_eq!(to_gemini(s), 0);
            Ok(())
        })
        .await;

        h.scenario("nothing asks Gemini for text any more: only the voice's spare speech engine calls it", async |_s| {
            let mut callers = Vec::new();
            let mut dirs = vec![std::path::PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/src"))];
            while let Some(dir) = dirs.pop() {
                for entry in std::fs::read_dir(&dir)?.flatten() {
                    let p = entry.path();
                    if p.is_dir() {
                        dirs.push(p);
                    } else if p.extension().is_some_and(|x| x == "rs") && std::fs::read_to_string(&p)?.contains("generativelanguage.googleapis.com") {
                        callers.push(p.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default());
                    }
                }
            }
            assert_eq!(callers, ["tts.rs"]);
            Ok(())
        })
        .await;

        h.scenario("a pull-in another copy makes at the same moment moves you once", async |s| {
            let w = Place::default();
            let t0 = now(s).await;
            room("wow", WOW, t0 - 600, None).await?;
            at(s, &w, t0, &[("b", Some("wow"))], None).await?;
            let ch = change("a", None, Some("lobby"));
            // while our move is on its way (held 300 ms), the other copy reacts to the same join
            let held = Arc::new(AtomicU8::new(0));
            let first_move = held.clone();
            s.answer_with(move |c| {
                (c.method == "PATCH" && c.path == "/guilds/guild/members/a" && first_move.fetch_add(1, Ordering::SeqCst) == 0).then(|| Reply::json(json!({})).after(Duration::from_millis(300)))
            });
            let other = async {
                wait_for("our move on its way", async || Ok(s.calls().iter().any(|c| c.method == "PATCH" && c.path == "/guilds/guild/members/a"))).await?;
                sp(s).await.react(&w.get(), Some(t0 + 10), Some(&ch)).await.map_err(e)
            };
            let (ours, theirs) = tokio::join!(at(s, &w, t0 + 10, &[("a", Some("lobby"))], Some(ch.clone())), other);
            ours?;
            theirs?;
            assert_eq!(s.calls().iter().filter(|c| c.method == "PATCH" && c.path == "/guilds/guild/members/a").count(), 1);
            assert_eq!(first("SELECT pulled FROM rooms").await?.map(|r| r["pulled"].clone()), Some(json!(["a"])));
            Ok(())
        })
        .await;

        h.scenario("a session another copy already counted isn't counted again", async |s| {
            let w = Place::default();
            let t0 = now(s).await;
            room("wow", WOW, t0 - 86400, None).await?;
            let st = t0 - 700;
            let who = r#"["a"]"#;
            db::query!("INSERT INTO sessions (day, game, channel_id, started_at, active_since, who) VALUES ({DAY}, {WOW}, 'wow', {st}, {st}, {who}::jsonb)").insert().await?;
            // the other copy counts it between our look at the session and our count
            sql("CREATE OR REPLACE FUNCTION qa_counted() RETURNS trigger AS $$ BEGIN NEW.counted := true; RETURN NEW; END $$ LANGUAGE plpgsql").await?;
            sql("CREATE TRIGGER qa_counted BEFORE UPDATE ON sessions FOR EACH ROW WHEN (OLD.who IS DISTINCT FROM NEW.who) EXECUTE FUNCTION qa_counted()").await?;
            let r = at(s, &w, t0, &[("a", Some("wow")), ("b", Some("wow"))], None).await;
            sql("DROP TRIGGER qa_counted ON sessions").await?;
            r?;
            assert!(matches(&session(WOW).await?, &json!({ "counted": true, "who": ["a", "b"] })));
            assert_eq!(plays(WOW).await?, 3); // the other copy's count, not ours
            Ok(())
        })
        .await;

        h.scenario("a pull-in whose note won't post still pulls you in", async |s| {
            let w = Place::default();
            let t0 = now(s).await;
            room("wow", WOW, t0 - 600, None).await?;
            at(s, &w, t0, &[("b", Some("wow"))], None).await?;
            refuse(s, "POST", "/channels/wow/messages", 403, json!({ "message": "Missing Access", "code": 50001 }));
            at(s, &w, t0 + 10, &[("a", Some("lobby"))], Some(change("a", None, Some("lobby")))).await?;
            let mv = s.calls().into_iter().find(|c| c.method == "PATCH" && c.path == "/guilds/guild/members/a").expect("the move");
            assert_eq!(body(&mv), json!({ "channel_id": "wow" }));
            assert_eq!(first("SELECT pulled FROM rooms").await?.map(|r| r["pulled"].clone()), Some(json!(["a"])));
            assert_eq!(count("fleeting").await?, 0);
            Ok(())
        })
        .await;

        h.scenario("↩ moves back whoever it can when one move fails", async |s| {
            let w = Place::default();
            let t0 = now(s).await;
            room("wow", WOW, t0 - 600, None).await?;
            at(s, &w, t0, &[("a", Some("wow")), ("c", Some("wow"))], None).await?;
            refuse(s, "PATCH", "/guilds/guild/members/a", 403, json!({ "message": "Missing Permissions", "code": 50013 }));
            assert_eq!(sp(s).await.go_back("wow", &["a".into(), "c".into()], None, Some(t0), None).await.map_err(e)?, None);
            let mv = s.calls().into_iter().find(|c| c.method == "PATCH" && c.path == "/guilds/guild/members/c").expect("c's move");
            assert_eq!(body(&mv), json!({ "channel_id": "lobby" }));
            assert_eq!(prompt_field("state").await?, "undone");
            Ok(())
        })
        .await;
    });
}
