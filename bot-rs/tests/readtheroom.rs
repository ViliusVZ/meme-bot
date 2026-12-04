//! Port of `bot/test/readtheroom.test.ts` (WP6): 🎧 reading the room (19 Nov). Nobody is chased
//! while they sit in voice with the others, the game and time steps send no reminders of their
//! own, a step with a pick closes on its own; all three of us, or it isn't a game night (21 Nov).
//! On the test clock, as Node's.

mod gamenight_support;

use std::sync::Arc;

use app::clock::iso;
use app::gamenight::Pending;
use app::presence::Presence;
use app::testing::{ClockMode, Harness, Options, Scenario, Stub, lobby_only, no_voice_state};
use gamenight_support::{gn, night};
use laravel::db;
use serde_json::Value;

const DAY: &str = "2026-11-12";

/// `at("18:00:00")`: that local time on DAY (Vilnius, +02:00), unix seconds.
fn at(local: &str) -> i64 {
    app::clock::parse_ms(&format!("{DAY}T{local}+02:00")) / 1000
}

async fn set(s: &Scenario, sec: i64) {
    s.set_time(&iso(sec * 1000)).await;
}

/// `new Date().toISOString()`: the wall clock (Node's tests seed some votes with it).
fn wall_now() -> String {
    iso(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(0)))
}

fn gn_posts(s: &Scenario) -> Vec<Value> {
    s.calls().into_iter().filter(|c| c.method == "POST" && c.path == "/channels/gn/messages").map(|c| c.body.unwrap_or(Value::Null)).collect()
}

fn says(v: &Value, what: &str) -> bool {
    v.to_string().contains(what)
}

async fn set_up(stage: &str, opened: i64) -> laravel::Result<()> {
    let game: Option<&str> = (stage == "time").then_some("World of Warcraft");
    db::query!("INSERT INTO game_nights (day, stage, game, message_id, stage_at) VALUES ({DAY}, {stage}, {game}, 'card', {opened})").insert().await?;
    let stamp = iso(opened * 1000);
    db::query!("INSERT INTO game_night_votes (day, stage, user_id, choice, voted_at) VALUES ({DAY}, 'ask', 'a', 'yes', {stamp}), ({DAY}, 'ask', 'b', 'yes', {stamp})").insert().await?;
    if stage == "time" {
        db::query!("INSERT INTO game_night_votes (day, stage, user_id, choice, voted_at) VALUES ({DAY}, 'ask', 'c', 'yes', {stamp})").insert().await?;
    }
    Ok(())
}

async fn presence(s: &Scenario, seats: &[(&str, &str)]) {
    let states: Vec<(String, Option<String>)> = seats.iter().map(|(u, c)| ((*u).to_owned(), Some((*c).to_owned()))).collect();
    s.service::<Presence>().await.snapshot(&states);
}

/// a and b (and c, when `all`) in one room for SETTLE, as the gateway and the stats would have it.
async fn in_room(s: &Scenario, t: i64, all: bool) -> laravel::Result<Option<String>> {
    let who: &[&str] = if all { &["a", "b", "c"] } else { &["a", "b"] };
    presence(s, &who.iter().map(|u| (*u, "room1")).collect::<Vec<_>>()).await;
    for &u in who {
        db::query!("INSERT INTO voice_segments (user_id, channel_id, started_at, last_seen, open) VALUES ({u}, 'room1', {t}, {t}, true)").insert().await?;
    }
    let place = vec![("a".to_owned(), Some("room1".to_owned())), ("b".to_owned(), Some("room1".to_owned())), ("c".to_owned(), all.then(|| "room1".to_owned()))];
    Ok(gn(s).await.early_birds(Some(&place), Some(t + 31)).await?.started)
}

fn options() -> Options {
    Options {
        tables: vec![
            "game_nights",
            "game_night_votes",
            "games",
            "settings",
            "voice_segments",
            "lobby_prompts",
            "rooms",
            "sessions",
            "fleeting",
            "night_cards",
            "night_attendance",
            "ready_rooms",
            "game_aliases",
            "activity_guesses",
        ],
        seed: Some("INSERT INTO games (name, emoji, added_at, plays) VALUES ('World of Warcraft', '⚔️', 'x', 3)"),
        discord: Some(Stub { first_id: 80000, routes: vec![no_voice_state(), lobby_only()], ..Stub::default() }),
        clock: ClockMode::Test,
        ..Options::default()
    }
}

#[test]
fn readtheroom() {
    Harness::run("readtheroom.test.json", options(), async |h| {
        h.scenario("the hour's reminder skips whoever sits in voice with the others, and still reaches whoever doesn't", async |s| {
            set(s, at("18:00:00")).await;
            set_up("ask", at("18:00:00")).await?;
            // c hasn't answered, but sits in the Lobby with a: being there is the answer
            presence(s, &[("a", "lobby"), ("c", "lobby")]).await;
            set(s, at("19:01:00")).await;
            gn(s).await.maintain().await?;
            assert!(gn_posts(s).iter().all(|m| !says(m, "still waiting")));
            Ok(())
        })
        .await;

        h.scenario("not in voice: the hour's reminder goes out, loud, to them", async |s| {
            set(s, at("18:00:00")).await;
            set_up("ask", at("18:00:00")).await?;
            presence(s, &[]).await;
            set(s, at("19:01:00")).await;
            gn(s).await.maintain().await?;
            let posts = gn_posts(s);
            let r = posts.iter().find(|m| says(m, "still waiting")).expect("the reminder");
            assert_eq!(r["allowed_mentions"], serde_json::json!({ "users": ["c"] }));
            assert_eq!(r.get("flags").and_then(Value::as_i64).unwrap_or(0), 0);
            Ok(())
        })
        .await;

        h.scenario("the time step sends no reminder; after 15 min with one pick it closes, the others going with the group", async |s| {
            set(s, at("18:00:00")).await;
            set_up("time", at("18:00:00")).await?;
            presence(s, &[]).await;
            let (choice, stamp) = (at("20:00:00").to_string(), wall_now());
            db::query!("INSERT INTO game_night_votes (day, stage, user_id, choice, voted_at) VALUES ({DAY}, 'time', 'a', {choice}, {stamp})").insert().await?;
            set(s, at("18:10:00")).await;
            gn(s).await.maintain().await?;
            assert_eq!(night(DAY).await?.stage, "time"); // not yet
            set(s, at("18:16:00")).await;
            gn(s).await.maintain().await?;
            let n = night(DAY).await?;
            assert_eq!((n.stage.as_str(), n.start_at), ("set", Some(at("20:00:00"))));
            let posts = gn_posts(s);
            let on = posts.iter().find(|m| says(m, "it's on")).expect("the it's-on line");
            assert!(on["content"].as_str().unwrap_or_default().contains("didn't pick, so they go with the group"));
            assert!(posts.iter().all(|m| !says(m, "still waiting") && !says(m, "Last call")));
            Ok(())
        })
        .await;

        h.scenario("⚡ one tap each: a time, Now and any time lock the night in the usual game, with no game or time question", async |s| {
            set(s, at("17:00:00")).await;
            // three World of Warcraft nights lately: it's the usual game
            for (d, t) in [("2026-11-05", "20:30"), ("2026-11-08", "20:30"), ("2026-11-10", "21:00")] {
                let start = app::clock::parse_ms(&format!("{d}T{t}:00+02:00")) / 1000;
                db::query!("INSERT INTO game_nights (day, stage, game, start_at, reminded) VALUES ({d}, 'set', 'World of Warcraft', {start}, true)").insert().await?;
            }
            let opened = at("17:00:00");
            db::query!("INSERT INTO game_nights (day, stage, message_id, stage_at) VALUES ({DAY}, 'ask', 'card', {opened})").insert().await?;
            presence(s, &[]).await;
            let tap = async |u: &str, a: &str, v: &str| -> laravel::Result<()> {
                let later = Arc::new(Pending::default());
                gn(s).await.act(DAY, u, a, Some(v), later.clone()).await?;
                later.settle().await;
                Ok(())
            };
            tap("a", "pick", &at("20:30:00").to_string()).await?;
            tap("b", "pick", "any").await?;
            set(s, at("18:00:00")).await;
            tap("c", "pick", &at("21:00:00").to_string()).await?;
            let n = night(DAY).await?;
            assert_eq!((n.stage.as_str(), n.game.as_deref(), n.start_at), ("set", Some("World of Warcraft"), Some(at("21:00:00"))));
            let said = gn_posts(s);
            assert!(said.iter().all(|t| !says(t, "What are we playing") && !says(t, "When can you start")));
            assert!(said.iter().any(|t| says(t, "it's on")));
            Ok(())
        })
        .await;

        // ---------------------------------------------------------------- 21 Nov: all three, or it isn't a game night

        h.scenario("two in a room after the third said not tonight: no game night, the card stays off", async |s| {
            set(s, at("21:57:00")).await;
            let opened = at("18:00:00");
            db::query!("INSERT INTO game_nights (day, stage, message_id, stage_at, note) VALUES ({DAY}, 'off', 'card', {opened}, '🔥 Called off')").insert().await?;
            let stamp = wall_now();
            db::query!(
                "INSERT INTO game_night_votes (day, stage, user_id, choice, voted_at) VALUES ({DAY}, 'ask', 'a', 'yes', {stamp}), ({DAY}, 'ask', 'b', 'yes', {stamp}), ({DAY}, 'ask', 'c', 'no', {stamp})"
            )
            .insert()
            .await?;
            assert_eq!(in_room(s, at("21:57:00"), false).await?, None);
            assert_eq!(night(DAY).await?.stage, "off");
            assert!(gn_posts(s).iter().all(|m| !says(m, "game night is on")));
            Ok(())
        })
        .await;

        h.scenario("two in a room: still no start; all three: the called-off night starts, and the roast's claim is struck", async |s| {
            set(s, at("21:57:00")).await;
            let opened = at("18:00:00");
            db::query!("INSERT INTO game_nights (day, stage, message_id, stage_at, note, game) VALUES ({DAY}, 'off', 'card', {opened}, '🔥 Called off', NULL)").insert().await?;
            for d in ["2026-11-05", "2026-11-08"] {
                let start = app::clock::parse_ms(&format!("{d}T20:30:00+02:00")) / 1000;
                db::query!("INSERT INTO game_nights (day, stage, game, start_at, reminded) VALUES ({d}, 'set', 'World of Warcraft', {start}, true)").insert().await?;
            }
            let key = format!("gn:roastmsg:{DAY}");
            let value = app::json::json_text(&serde_json::json!({ "id": "roast", "content": "🔥 **Tonight's game night is off** · <@c> 👻 didn't vote in time\n> a line" }));
            db::query!("INSERT INTO settings (key, value) VALUES ({key}, {value}::jsonb)").insert().await?;
            assert_eq!(in_room(s, at("21:57:00"), false).await?, None);
            db::query!("DELETE FROM voice_segments").delete().await?;
            assert_eq!(in_room(s, at("21:58:00"), true).await?.as_deref(), Some(DAY));
            let struck = s.calls().into_iter().find(|c| c.method == "PATCH" && c.path == "/channels/gn/messages/roast").expect("the roast struck");
            assert_eq!(struck.body.unwrap_or(Value::Null)["content"], "🔥 ~~Tonight's game night is off~~ · <@c> 👻 didn't vote in time\n> a line");
            Ok(())
        })
        .await;

        h.scenario("a maybe asked again after the hold who never answers shows as “🤔 Maybe, then no answer”", async |s| {
            set(s, at("20:02:00")).await;
            let (opened, paused) = (at("17:00:00"), at("20:01:00"));
            db::query!("INSERT INTO game_nights (day, stage, message_id, stage_at, maybes, paused_until) VALUES ({DAY}, 'ask', 'card', {opened}, 1, {paused})").insert().await?;
            let (stamp, nine) = (wall_now(), at("21:00:00").to_string());
            db::query!(
                "INSERT INTO game_night_votes (day, stage, user_id, choice, voted_at) VALUES ({DAY}, 'ask', 'a', 'yes', {stamp}), ({DAY}, 'ask', 'b', 'yes', {stamp}), ({DAY}, 'time', 'a', {nine}, {stamp}), ({DAY}, 'ask', 'c', 'maybe', {stamp})"
            )
            .insert()
            .await?;
            presence(s, &[]).await;
            gn(s).await.maintain().await?; // the hold is up: c is asked again
            db::query!("UPDATE game_nights SET stage = 'off', note = '🔥 Called off' WHERE day = {DAY}").update().await?;
            let card = gn(s).await.render_card(DAY, None, None).await?.to_string();
            assert!(card.contains("<@c> 🤔 Maybe, then no answer"), "{card}");
            Ok(())
        })
        .await;
    });
}
