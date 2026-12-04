//! Port of `bot/test/flows.test.ts` (WP5's part): game night from "are we playing?" to the start
//! ping, secret ballots, reopen, split re-votes, latecomers, snoozes and private panels, against
//! the test database with Discord stubbed. The rooms and games scenarios are WP4's; polls, the
//! daily meme and votes, and the meme call-outs' shared bag are WP3's.

mod gamenight_support;

use std::collections::BTreeSet;
use std::sync::Arc;

use app::alerts::Problem;
use app::clock::Clock;
use app::games::Games;
use app::interactions::Interactions;
use app::late::LateSlips;
use app::memes::{Incoming, MemePosts, Memes, VoteResult};
use app::polls::Polls;
use app::presence::Presence;
use app::roasts::Roasts;
use app::snooze::Snoozes;
use app::testing::{ClockMode, Harness, Options, Scenario, Stub, channel_exists, lobby_only, no_voice_state};
use app::voice::{OpenOptions, Voice};
use gamenight_support::{act_on, card, content, full, gn, night, posts, wall};
use laravel::db;
use serde_json::{Value, json};

const DAY: &str = "2026-11-06";

fn options() -> Options {
    Options {
        tables: vec![
            "panels",
            "game_night_votes",
            "night_attendance",
            "rooms",
            "game_nights",
            "chases",
            "poll_votes",
            "polls",
            "votes",
            "memes",
            "games",
            "roast_bags",
            "settings",
        ],
        seed: Some("INSERT INTO games (name, emoji, added_at) VALUES ('R.E.P.O.', '📦', '2026-11-03'), ('Phasmophobia', '👻', '2026-11-03'), ('Palworld', '🐑', '2026-11-03')"),
        discord: Some(Stub { first_id: 1000, routes: vec![no_voice_state(), lobby_only(), channel_exists()], ..Stub::default() }),
        clock: ClockMode::At("2026-11-06T15:00:00Z"), // Friday 17:00 in Vilnius
        ..Options::default()
    }
}

/// `act(user, action, value)` on `DAY`.
async fn act(s: &Scenario, user: &str, action: &str, value: Option<&str>) -> laravel::Result<()> {
    act_on(s, DAY, user, action, value).await.map(|_| ())
}

fn w(s: &Scenario, d: i64, hour: i64, minute: i64) -> i64 {
    wall(s, 2026, 11, d, hour, minute)
}

async fn at(s: &Scenario, sec: i64) {
    s.set_time(&app::clock::iso(sec * 1000)).await;
}

fn bodies_with(s: &Scenario, needle: &str) -> usize {
    posts(s).iter().filter(|p| p.body.as_ref().is_some_and(|b| b.to_string().contains(needle))).count()
}

fn content_with(s: &Scenario, needle: &str) -> usize {
    posts(s).iter().filter(|p| content(p).contains(needle)).count()
}

async fn plays(game: &str) -> laravel::Result<i32> {
    let g = game.to_owned();
    let rows = db::query!("SELECT plays FROM games WHERE name = {g}::citext").select().await?;
    Ok(rows.first().map(|r| r.try_get::<i32>("plays")).transpose()?.unwrap_or(0))
}

async fn count(table: &str) -> laravel::Result<i64> {
    let rows = db::default_connection()?.query(sqlx::AssertSqlSafe(format!("SELECT count(*)::bigint AS n FROM {table}"))).select().await?;
    rows[0].try_get("n")
}

async fn room(start: i64) -> laravel::Result<()> {
    db::query!("INSERT INTO rooms (channel_id, game, day, created_at) VALUES ('room1', 'R.E.P.O.', {DAY}, {start})").insert().await?;
    Ok(())
}

async fn slip(user: &str) -> laravel::Result<app::gamenight::ports::Attendance> {
    let u = user.to_owned();
    let rows = db::query!("SELECT state, eta, message_id FROM night_attendance WHERE day = {DAY} AND user_id = {u}").select().await?;
    let r = rows.first().ok_or_else(|| std::io::Error::other(format!("no slip for {user}")))?;
    Ok(app::gamenight::ports::Attendance { day: DAY.into(), user_id: user.into(), state: r.try_get("state")?, eta: r.try_get("eta")?, message_id: r.try_get("message_id")?, ..Default::default() })
}

fn sorted_users(c: &app::testing::Call) -> Vec<String> {
    let mut u: Vec<String> = c.body.as_ref().and_then(|b| b["allowed_mentions"]["users"].as_array().cloned()).unwrap_or_default().iter().filter_map(|u| u.as_str().map(str::to_owned)).collect();
    u.sort();
    u
}

fn who(n: &app::gamenight::Night) -> Value {
    n.roast.as_ref().map_or(Value::Null, |r| r["who"].clone())
}

fn roast_posts(s: &Scenario) -> Vec<app::testing::Call> {
    posts(s).into_iter().filter(|p| content(p).starts_with('🔥')).collect()
}

async fn vote_rows() -> laravel::Result<Vec<(String, String)>> {
    let rows = db::query!("SELECT user_id, choice FROM game_night_votes").select().await?;
    rows.iter().map(|r| Ok((r.try_get("user_id")?, r.try_get("choice")?))).collect()
}

fn ours<T>(r: Result<T, Problem>) -> laravel::Result<T> {
    r.map_err(|e| laravel::Error::msg(e.detail().to_owned()))
}

/// A card or copy as text (`JSON.stringify`).
async fn rendered(polls: &Polls, id: i64, viewer: Option<&str>) -> laravel::Result<String> {
    Ok(ours(polls.render(id, viewer, None).await)?.to_string())
}

async fn notice(polls: &Polls, id: i64, user: &str, action: &str) -> laravel::Result<String> {
    Ok(polls.act(id, user, action).await?.notice.unwrap_or_default())
}

fn pooled(id: &str, title: &str, published: &str, rank: f64) -> Incoming {
    Incoming { id: Some(id.into()), title: Some(title.into()), image: Some("i".into()), link: Some("l".into()), author: Some("u".into()), published: Some(published.into()), rank: Some(rank) }
}

/// A real tap through the router: from the card, or from your panel (`panel` = its message id).
async fn tap(s: &Scenario, user: &str, action: &str, panel: Option<&str>, value: Option<&str>) -> laravel::Result<Value> {
    let x: Arc<Interactions> = s.service::<Interactions>().await.into();
    let mut data = json!({ "custom_id": format!("gn:{DAY}:{action}"), "component_type": if value.is_some() { 3 } else { 2 } });
    if let Some(v) = value {
        data["values"] = json!([v]);
    }
    let message = match panel {
        Some(id) => json!({ "id": id, "flags": (1 << 15) | 64 }),
        None => json!({ "id": "card", "flags": 1 << 15 }),
    };
    let i = json!({ "type": 3, "token": format!("tok-{user}-{}", panel.unwrap_or("card")), "data": data, "message": message, "member": { "user": { "id": user, "username": user } } });
    let out = ours(x.handle(&i).await)?;
    s.settle().await.map_err(|e| laravel::Error::msg(format!("{e:?}")))?;
    Ok(out)
}

/// The panel edits since call `from`.
fn panel_edits(s: &Scenario, from: usize) -> Vec<app::testing::Call> {
    s.calls().into_iter().skip(from).filter(|c| c.method == "PATCH" && c.path.starts_with("/webhooks/app/")).collect()
}

/// The tracked panels: (user, token, message id).
async fn panel_rows() -> laravel::Result<Vec<(String, String, String)>> {
    let rows = db::query!("SELECT user_id, token, message_id FROM panels").select().await?;
    rows.iter().map(|r| Ok((r.try_get("user_id")?, r.try_get("token")?, r.try_get("message_id")?))).collect()
}

/// roasts.ts's `_pools`, by name.
fn pool_lists() -> std::collections::HashMap<&'static str, Vec<String>> {
    app::roasts::pools().into_iter().collect()
}

/// Every scenario, dumped with `WP5_FULL`.
async fn sc(h: &mut Harness, n: usize, name: &str, test: impl AsyncFnOnce(&Scenario) -> laravel::Result<()>) {
    h.scenario(name, async |s| {
        let r = test(s).await;
        full(s, n).await?;
        r
    })
    .await;
}

#[test]
#[allow(clippy::too_many_lines)]
fn flows() {
    Harness::run("flows.test.json", options(), async |h| {
        sc(h, 0, "17:00 posts one card per day, however many times it runs", async |s| {
            s.race("two daily jobs at once; whether both get as far as posting depends on timing", &[("game_nights", &["message_id"])], true, true);
            let g = gn(s).await;
            let (a, b) = tokio::join!(g.start_night(None, false, None), g.start_night(None, false, None));
            assert_eq!([a?, b?].iter().filter(|r| r.started()).count(), 1);
            let deleted = s.calls().iter().filter(|c| c.method == "DELETE" && c.path.contains("/messages/")).count();
            assert_eq!(posts(s).len() - deleted, 1);
            assert!(night(DAY).await?.message_id.is_some());
            let before = posts(s).len();
            s.set_time("2026-11-06T16:00:00Z").await;
            assert!(!g.start_night(None, false, None).await?.started());
            assert_eq!(posts(s).len(), before);
            Ok(())
        })
        .await;

        sc(h, 1, "three people planning the same day at once: one card, and only whoever claimed it is in", async |s| {
            let day = "2026-11-10";
            s.race(
                "three startNight calls at once; whichever claims the day first wins",
                &[("game_nights", &["started_by", "message_id", "nudge_id"]), ("game_night_votes", &["user_id"])],
                false,
                true,
            );
            let g = gn(s).await;
            let (a, b, c) = tokio::join!(g.start_night(Some("a"), true, Some(day)), g.start_night(Some("b"), true, Some(day)), g.start_night(Some("c"), true, Some(day)));
            assert_eq!([a?, b?, c?].iter().filter(|r| r.started()).count(), 1);
            let n = night(day).await?;
            let yes = db::query!("SELECT user_id, choice FROM game_night_votes").select().await?;
            let yes: Vec<(String, String)> = yes.iter().map(|r| Ok::<_, laravel::Error>((r.try_get("user_id")?, r.try_get("choice")?))).collect::<Result<_, _>>()?;
            assert_eq!(yes, vec![(n.started_by.clone().unwrap_or_default(), "yes".to_owned())]);
            assert_eq!(n.stage, "ask");
            Ok(())
        })
        .await;

        sc(h, 2, "the whole night: secret answers → game → time → locked in → started on the dot", async |s| {
            let g = gn(s).await;
            g.start_night(Some("a"), false, None).await?;
            assert!(card(s, DAY, None).await?.contains("🤫 Secret until all three answer"));
            act(s, "b", "yes", None).await?;
            let mine = g.render_card(DAY, Some("b"), None).await?;
            assert_eq!(mine["flags"].as_i64().unwrap_or(0) & 64, 64);
            assert!(mine.to_string().contains("You're **in**"));
            assert!(!mine.to_string().contains("Game night?"));
            let buttons: Vec<Value> = mine["components"][0]["components"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|c| c["type"] == 1)
                .flat_map(|r| r["components"].as_array().cloned().unwrap_or_default())
                .collect();
            let labels: Vec<&str> = buttons.iter().filter_map(|b| b["label"].as_str()).filter(|l| ["Yes, any time", "Maybe", "No"].contains(l)).collect();
            assert_eq!(labels, ["Yes, any time", "Maybe", "No"]);
            assert_eq!(g.render_card(DAY, None, None).await?["flags"].as_i64().unwrap_or(0) & 64, 0);
            act(s, "c", "yes", None).await?;
            assert_eq!(night(DAY).await?.stage, "game");

            act(s, "a", "game", Some("R.E.P.O.")).await?;
            assert!(!card(s, DAY, None).await?.contains("← <@a>"));
            act(s, "b", "game", Some("R.E.P.O.")).await?;
            assert_eq!(night(DAY).await?.stage, "game");
            let a_copy = g.render_card(DAY, Some("a"), None).await?;
            let select = a_copy["components"][0]["components"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|c| c["type"] == 1 && c["components"][0]["type"] == 3)
                .map(|c| c["components"][0].clone())
                .unwrap_or_default();
            let picked: Vec<&str> = select["options"].as_array().into_iter().flatten().filter(|o| o["default"] == true).filter_map(|o| o["value"].as_str()).collect();
            assert_eq!(picked, ["R.E.P.O."]);
            act(s, "c", "game", Some("Palworld")).await?;
            let n = night(DAY).await?;
            assert_eq!((n.stage.as_str(), n.game.as_deref()), ("time", Some("R.E.P.O.")));
            assert!(card(s, DAY, None).await?.contains("R.E.P.O.** ← <@a> <@b>"));
            assert!(content_with(s, "Everyone's voted") > 0);

            let at19 = w(s, 6, 19, 0);
            let at20 = w(s, 6, 20, 0);
            act(s, "a", "time", Some(&at19.to_string())).await?;
            act(s, "b", "time", Some(&at20.to_string())).await?;
            act(s, "c", "until", Some("23:00")).await?;
            act(s, "c", "time", Some(&at19.to_string())).await?;
            let set = night(DAY).await?;
            assert_eq!((set.stage.as_str(), set.start_at), ("set", Some(at20)));
            assert!(set.event_id.is_some());
            assert_eq!(set.event_end, Some(w(s, 6, 23, 0)));
            assert_eq!(plays("R.E.P.O.").await?, 0);
            assert!(card(s, DAY, None).await?.contains("Slowpoke of the night: <@b>"));

            at(s, at20).await;
            let before = posts(s).len();
            let (x, y) = tokio::join!(g.maintain(), g.maintain());
            assert_eq!([x?, y?].iter().filter(|r| r.get("reminded").is_some_and(|v| !v.is_null() && v != false)).count(), 1);
            let pings = posts(s)[before..].iter().filter(|p| p.body.as_ref().is_some_and(|b| b.to_string().contains("starts now"))).count();
            assert_eq!(pings, 1);
            assert_eq!(count("rooms").await?, 1);
            assert_eq!(plays("R.E.P.O.").await?, 1);
            Ok(())
        })
        .await;

        sc(h, 3, "a clash pings once, and never locks", async |s| {
            gn(s).await.start_night(Some("a"), false, None).await?;
            act(s, "b", "yes", None).await?;
            act(s, "c", "yes", None).await?;
            for u in ["a", "b", "c"] {
                act(s, u, "game", Some("Palworld")).await?;
            }
            act(s, "a", "until", Some("20:30")).await?;
            let at20 = w(s, 6, 20, 0).to_string();
            act(s, "a", "time", Some(&w(s, 6, 19, 0).to_string())).await?;
            act(s, "b", "time", Some(&at20)).await?;
            act(s, "c", "time", Some(&at20)).await?;
            assert_eq!(night(DAY).await?.stage, "time");
            assert_eq!(bodies_with(s, "don't fit"), 1);
            act(s, "c", "time", Some(&at20)).await?;
            act(s, "c", "time", Some(&at20)).await?;
            assert_eq!(bodies_with(s, "don't fit"), 1);
            assert!(card(s, DAY, None).await?.contains("Doesn't fit yet"));
            Ok(())
        })
        .await;

        sc(h, 4, "a three-way split reveals the picks and stays open for a re-vote; two agreeing settles it", async |s| {
            gn(s).await.start_night(Some("a"), false, None).await?;
            act(s, "b", "yes", None).await?;
            act(s, "c", "yes", None).await?;
            act(s, "a", "game", Some("R.E.P.O.")).await?;
            act(s, "b", "game", Some("Phasmophobia")).await?;
            act(s, "c", "game", Some("Palworld")).await?;
            assert_eq!(night(DAY).await?.stage, "game");
            let c = card(s, DAY, None).await?;
            assert!(c.contains("Split vote"));
            assert!(c.contains("R.E.P.O.** ← <@a>"));
            assert_eq!(content_with(s, "Split vote"), 1);
            act(s, "c", "game", Some("Phasmophobia")).await?;
            let n = night(DAY).await?;
            assert_eq!((n.stage.as_str(), n.game.as_deref()), ("time", Some("Phasmophobia")));
            Ok(())
        })
        .await;

        sc(h, 5, "a split that never resolves: last call for everyone, then the night's off (nobody roasted)", async |s| {
            let g = gn(s).await;
            g.start_night(Some("a"), false, None).await?;
            act(s, "b", "yes", None).await?;
            act(s, "c", "yes", None).await?;
            act(s, "a", "game", Some("R.E.P.O.")).await?;
            act(s, "b", "game", Some("Phasmophobia")).await?;
            act(s, "c", "game", Some("Palworld")).await?;
            let opened = night(DAY).await?.stage_at.unwrap_or(0);
            at(s, opened + 3 * 3600 - 20 * 60).await;
            g.maintain().await?;
            assert!(content_with(s, "Still split") > 0);
            at(s, opened + 3 * 3600 + 60).await;
            g.maintain().await?;
            let n = night(DAY).await?;
            assert_eq!((n.stage.as_str(), n.roast.clone()), ("off", None));
            assert!(n.note.unwrap_or_default().contains("couldn't agree"));
            Ok(())
        })
        .await;

        // WP3's
        h.scenario("polls: secret until everyone's voted, then most votes wins; your answer is highlighted on your copy", async |s| {
            let polls = s.service::<Polls>().await;
            let id = polls.create("a", "Pizza?", "Yes\nNo").await?;
            polls.act(id, "a", "0").await?;
            polls.act(id, "b", "0").await?;
            assert!(!rendered(&polls, id, None).await?.contains('█')); // 2 of 3 isn't the end any more
            let mine = ours(polls.render(id, Some("a"), None).await)?;
            assert_eq!(mine["flags"].as_i64().unwrap_or(0) & 64, 64);
            let row = mine["components"][0]["components"].as_array().expect("the copy's parts").iter().find(|c| c["type"] == 1).expect("the buttons").clone();
            let styles: Vec<i64> = row["components"].as_array().unwrap().iter().map(|b| b["style"].as_i64().unwrap()).collect();
            assert_eq!(styles, [3, 2, 2]); // Yes (mine), No, Close
            polls.act(id, "c", "1").await?;
            let card = rendered(&polls, id, None).await?;
            assert!(card.contains("Decided: Yes"), "{card}");
            assert!(card.contains("<@a> <@b>"), "{card}");
            assert!(notice(&polls, id, "c", "0").await?.contains("already decided"));
            Ok(())
        })
        .await;
        // WP3's
        h.scenario("polls: tapping your vote again takes it back; a split stays open until one answer leads", async |s| {
            let polls = s.service::<Polls>().await;
            let id = polls.create("a", "Where?", "A\nB\nC").await?;
            polls.act(id, "a", "0").await?;
            assert!(notice(&polls, id, "a", "0").await?.contains("Took your vote back"));
            polls.act(id, "a", "0").await?;
            polls.act(id, "b", "1").await?;
            polls.act(id, "c", "2").await?;
            let card = rendered(&polls, id, None).await?;
            assert!(card.contains("Split vote"), "{card}");
            assert!(card.contains('█')); // revealed
            assert!(notice(&polls, id, "a", "close").await?.contains("Still split"));
            polls.act(id, "c", "1").await?;
            assert!(rendered(&polls, id, None).await?.contains("Decided: B"));
            Ok(())
        })
        .await;

        sc(h, 8, "reopen starts the day over; reset wipes it", async |s| {
            let g = gn(s).await;
            g.start_night(Some("a"), false, None).await?;
            act(s, "b", "yes", None).await?;
            act(s, "c", "yes", None).await?;
            assert_eq!(night(DAY).await?.stage, "game");
            act(s, "c", "out", None).await?;
            assert_eq!(night(DAY).await?.stage, "off");
            act(s, "b", "reopen", None).await?;
            let n = night(DAY).await?;
            assert_eq!((n.stage.as_str(), n.started_by.as_deref()), ("ask", Some("b")));
            assert_eq!(vote_rows().await?, vec![("b".to_owned(), "yes".to_owned())]);
            assert_eq!(g.wipe_night(DAY).await?, serde_json::json!({ "reset": true }));
            assert!(app::gamenight::store::night(DAY).await?.is_none());
            Ok(())
        })
        .await;

        sc(h, 9, "midnight closes an unfinished card; the roast waits for the morning", async |s| {
            let g = gn(s).await;
            g.start_night(Some("a"), false, None).await?;
            s.set_time("2026-11-06T22:30:00Z").await;
            assert_eq!(g.close_stale().await?, vec![DAY.to_owned()]);
            let n = night(DAY).await?;
            assert_eq!(n.stage, "off");
            assert_eq!(who(&n), serde_json::json!({ "b": "ghost", "c": "ghost" }));
            assert_eq!(n.roast_due, Some(app::clock::parse_ms("2026-11-07T07:30:00Z") / 1000));
            assert!(g.due_roasts().await?.is_empty());
            s.set_time("2026-11-07T07:31:00Z").await;
            assert_eq!(g.due_roasts().await?, vec![DAY.to_owned()]);
            assert!(g.due_roasts().await?.is_empty());
            Ok(())
        })
        .await;

        sc(h, 10, "a no stays secret until everyone's answered, then the night's off and the no-sayer is roasted", async |s| {
            gn(s).await.start_night(Some("a"), false, None).await?;
            act(s, "b", "no", None).await?;
            assert_eq!(night(DAY).await?.stage, "ask");
            let c = card(s, DAY, None).await?;
            assert!(c.contains("🤫 Secret until all three answer"));
            assert!(c.contains("vote by"));
            act(s, "c", "yes", None).await?;
            let n = night(DAY).await?;
            assert_eq!((n.stage.as_str(), who(&n)), ("off", serde_json::json!({ "b": "no" })));
            let r = roast_posts(s);
            let first = content(&r[0]);
            assert!(first.starts_with("🔥 **Tonight's game night is off** · <@b> ❌ said no\n> "), "{first}");
            assert!(first.split_once("\n> ").is_some_and(|(_, l)| l.contains("<@b>")));
            let mut users: Vec<String> = r[0].body.as_ref().and_then(|b| b["allowed_mentions"]["users"].as_array().cloned()).unwrap_or_default().iter().filter_map(|u| u.as_str().map(str::to_owned)).collect();
            users.sort();
            assert_eq!(users, ["a", "b", "c"]);
            let c = card(s, DAY, None).await?;
            assert!(c.contains("How everyone voted"));
            assert!(c.contains("Reopen"));
            Ok(())
        })
        .await;

        sc(h, 11, "3 h after voting opens: last call at 2.5 h, then non-voters (and no-sayers) are roasted", async |s| {
            let g = gn(s).await;
            g.start_night(Some("a"), false, None).await?;
            act(s, "b", "no", None).await?;
            s.set_time("2026-11-06T17:29:00Z").await;
            g.maintain().await?;
            assert_eq!(content_with(s, "Last call"), 0);
            s.set_time("2026-11-06T17:31:00Z").await;
            g.maintain().await?;
            let warn: Vec<String> = posts(s).iter().map(content).filter(|c| c.contains("Last call")).collect();
            assert_eq!(warn.len(), 1);
            assert!(warn[0].starts_with("<@c> ⏳ Last call: 29 min"), "{}", warn[0]);
            g.maintain().await?;
            assert_eq!(content_with(s, "Last call"), 1);
            s.set_time("2026-11-06T18:00:00Z").await;
            g.maintain().await?;
            let n = night(DAY).await?;
            assert_eq!((n.stage.as_str(), who(&n)), ("off", serde_json::json!({ "b": "no", "c": "ghost" })));
            assert!(content(&roast_posts(s)[0]).contains("<@b> ❌ said no · <@c> 👻 didn't vote in time"));
            Ok(())
        })
        .await;

        sc(h, 12, "🤔 a maybe holds it for 2 h once everyone's answered, then the unsure get an hour to answer", async |s| {
            let g = gn(s).await;
            g.start_night(Some("a"), false, None).await?;
            act(s, "c", "maybe", None).await?;
            let n = night(DAY).await?;
            assert_eq!((n.stage.as_str(), n.maybes, n.paused_until), ("ask", 0, None));
            assert!(card(s, DAY, None).await?.contains("🤫 Secret until all three answer"));
            assert!(card(s, DAY, Some("c")).await?.contains("You said **maybe**"));
            act(s, "b", "yes", None).await?;
            let n = night(DAY).await?;
            let at19 = w(s, 6, 19, 0);
            assert_eq!((n.stage.as_str(), n.maybes, n.paused_until), ("ask", 1, Some(at19)));
            let c = card(s, DAY, None).await?;
            assert!(c.contains("✅ <@a> any time · ✅ <@b> · 🤔 <@c>"));
            assert!(c.contains("**On hold**"));
            assert!(!c.contains("Vote by"));
            let held = posts(s).into_iter().find(|p| content(p).contains("isn't sure yet")).expect("the hold");
            assert!(content(&held).starts_with("🤔 <@c> isn't sure yet, so tonight is on hold until"));
            assert_eq!(held.body.as_ref().map(|b| b["allowed_mentions"].clone()), Some(serde_json::json!({ "parse": [] })));

            s.set_time("2026-11-06T16:59:00Z").await;
            g.maintain().await?;
            assert_eq!(night(DAY).await?.paused_until, Some(at19));
            s.set_time("2026-11-06T17:00:00Z").await;
            g.maintain().await?;
            g.maintain().await?;
            let n = night(DAY).await?;
            assert_eq!((n.stage.as_str(), n.maybes, n.paused_until, n.stage_at), ("ask", 1, None, Some(at19)));
            let again: Vec<_> = posts(s).into_iter().filter(|p| content(p).contains("Decision time")).collect();
            assert_eq!(again.len(), 1);
            assert!(content(&again[0]).starts_with("<@c> ⏰ Decision time: are you in tonight?"));
            assert_eq!(again[0].body.as_ref().map(|b| b["allowed_mentions"]["users"].clone()), Some(serde_json::json!(["c"])));
            let c = card(s, DAY, None).await?;
            assert!(c.contains("✅ <@a> any time · ✅ <@b> · ⏳ <@c>"));
            assert!(c.contains(&format!("Vote by <t:{}:t>", at19 + 3600)));
            assert!(c.contains(&format!("gn:{DAY}:maybe")));
            act(s, "c", "yes", None).await?;
            assert_eq!(night(DAY).await?.stage, "game");
            Ok(())
        })
        .await;

        sc(h, 13, "🤔 a second maybe holds it 1 h more; then it's yes or no, and no answer gets you roasted", async |s| {
            let g = gn(s).await;
            g.start_night(Some("a"), false, None).await?;
            act(s, "b", "yes", None).await?;
            act(s, "c", "maybe", None).await?;
            s.set_time("2026-11-06T17:00:00Z").await;
            g.maintain().await?;
            act(s, "c", "maybe", None).await?;
            let n = night(DAY).await?;
            assert_eq!((n.maybes, n.paused_until), (2, Some(w(s, 6, 20, 0))));
            assert!(card(s, DAY, None).await?.contains("This is the last hold"));
            s.set_time("2026-11-06T18:00:00Z").await;
            g.maintain().await?;
            assert!(posts(s).iter().any(|p| content(p).starts_with("<@c> ⏰ Final call")));
            let c = card(s, DAY, None).await?;
            assert!(c.contains("⏰ Final call! Game night?"));
            let maybe = format!("gn:{DAY}:maybe");
            assert!(!c.contains(&maybe));
            assert!(!card(s, DAY, Some("c")).await?.contains(&maybe));
            let r = act_on(s, DAY, "c", "maybe", None).await?;
            assert!(r.notice.unwrap_or_default().contains("No more maybes"));
            assert!(card(s, DAY, Some("c")).await?.contains("Final call: are you in tonight? No more maybes."));
            s.set_time("2026-11-06T18:31:00Z").await;
            g.maintain().await?;
            let lc: Vec<String> = posts(s).iter().map(content).filter(|c| c.contains("Last call")).collect();
            assert_eq!(lc.len(), 1);
            assert!(lc[0].starts_with("<@c> ⏳ Last call: 29 min"));
            s.set_time("2026-11-06T19:00:00Z").await;
            g.maintain().await?;
            let n = night(DAY).await?;
            assert_eq!((n.stage.as_str(), who(&n)), ("off", serde_json::json!({ "c": "ghost" })));
            Ok(())
        })
        .await;

        sc(h, 14, "🤔 a no beats a maybe, also during a hold; reopening starts the holds over", async |s| {
            gn(s).await.start_night(Some("a"), false, None).await?;
            act(s, "c", "maybe", None).await?;
            act(s, "b", "no", None).await?;
            let n = night(DAY).await?;
            assert_eq!((n.stage.as_str(), n.maybes, who(&n)), ("off", 0, serde_json::json!({ "b": "no" })));
            assert!(card(s, DAY, None).await?.contains("🤔 <@c>"));
            act(s, "a", "reopen", None).await?;
            act(s, "b", "yes", None).await?;
            act(s, "c", "maybe", None).await?;
            assert_eq!(night(DAY).await?.maybes, 1);
            act(s, "b", "no", None).await?;
            let n = night(DAY).await?;
            assert_eq!((n.stage.as_str(), n.paused_until, who(&n)), ("off", None, serde_json::json!({ "b": "no" })));
            act(s, "a", "reopen", None).await?;
            let n = night(DAY).await?;
            assert_eq!((n.stage.as_str(), n.maybes, n.paused_until), ("ask", 0, None));
            Ok(())
        })
        .await;

        sc(h, 15, "🤔 a maybe who turns yes during the hold starts it right away; holds never end in the small hours", async |s| {
            let g = gn(s).await;
            g.start_night(Some("a"), false, None).await?;
            act(s, "b", "yes", None).await?;
            act(s, "c", "maybe", None).await?;
            act(s, "c", "yes", None).await?;
            let n = night(DAY).await?;
            assert_eq!((n.stage.as_str(), n.paused_until), ("game", None));
            s.set_time("2026-11-06T20:00:00Z").await;
            let sat = "2026-11-07";
            g.start_night(Some("a"), true, Some(sat)).await?;
            let pending = std::sync::Arc::new(app::gamenight::Pending::default());
            g.act(sat, "b", "yes", None, pending.clone()).await?;
            g.act(sat, "c", "maybe", None, pending.clone()).await?;
            pending.settle().await;
            assert_eq!(night(sat).await?.paused_until, Some(w(s, 7, 9, 30)));
            Ok(())
        })
        .await;

        sc(h, 16, "game and time picks have the same deadline", async |s| {
            let g = gn(s).await;
            g.start_night(Some("a"), false, None).await?;
            act(s, "b", "yes", None).await?;
            act(s, "c", "yes", None).await?;
            act(s, "a", "game", Some("Palworld")).await?;
            s.set_time("2026-11-06T18:01:00Z").await;
            g.maintain().await?;
            assert_eq!(who(&night(DAY).await?), serde_json::json!({ "b": "ghost", "c": "ghost" }));
            Ok(())
        })
        .await;

        sc(h, 17, "all three out: the bot sulks alone", async |s| {
            let g = gn(s).await;
            g.start_night(None, false, None).await?;
            s.set_time("2026-11-06T18:00:00Z").await;
            g.maintain().await?;
            let r = content(&roast_posts(s)[0]);
            assert!(r.starts_with("🔥 **Nobody's in, so tonight's game night is off**\n> "), "{r}");
            let trio: Vec<String> = ["a", "b", "c"].map(String::from).to_vec();
            let pool = app::roasts::pool_for(&trio);
            assert!(pool.lines.iter().any(|l| r.ends_with(&app::roasts::fill(l, &trio))));
            Ok(())
        })
        .await;

        sc(h, 18, "bailing with 🚪 gets you roasted, also after the night was locked in", async |s| {
            gn(s).await.start_night(Some("a"), false, None).await?;
            act(s, "b", "yes", None).await?;
            act(s, "c", "yes", None).await?;
            act(s, "b", "out", None).await?;
            assert_eq!(who(&night(DAY).await?), serde_json::json!({ "b": "out" }));
            assert!(content(&roast_posts(s)[0]).contains("<@b> 🚪 bailed"));
            Ok(())
        })
        .await;

        sc(h, 19, "deadlines: never in the small hours, and planned days get until noon on the day", async |s| {
            let wn = app::gamenight::When { zone: s.config().timezone.clone(), now: gn(s).await.now() };
            let at = |iso: &str| app::clock::parse_ms(iso) / 1000;
            let d = |day: &str, opened: &str| app::gamenight::deadline_for(&wn, day, Some(at(opened)), None, 0);
            assert_eq!(d(DAY, "2026-11-06T21:00:00Z"), at("2026-11-07T07:30:00Z"));
            assert_eq!(d(DAY, "2026-11-06T15:00:00Z"), at("2026-11-06T18:00:00Z"));
            assert_eq!(d(DAY, "2026-11-02T08:00:00Z"), at("2026-11-06T10:00:00Z"));
            assert_eq!(d("2026-11-07", "2026-11-06T20:00:00Z"), at("2026-11-07T10:00:00Z"));
            Ok(())
        })
        .await;

        sc(h, 20, "reopening drops a roast still waiting for the morning", async |s| {
            let g = gn(s).await;
            g.start_night(Some("a"), false, None).await?;
            s.set_time("2026-11-06T21:30:00Z").await;
            g.maintain().await?;
            let due = app::clock::parse_ms("2026-11-07T07:30:00Z") / 1000;
            db::query!("UPDATE game_nights SET roasted_at = NULL, roast_due = {due}").update().await?;
            act(s, "c", "reopen", None).await?;
            let n = night(DAY).await?;
            assert_eq!((n.stage.as_str(), n.roast.clone(), n.roast_due), ("ask", None, None));
            Ok(())
        })
        .await;

        // roasts.ts's bag, through WP3's Roasts
        h.scenario("roast lines rotate: no repeats until the pool is used up", async |s| {
            let bag = s.service::<Roasts>().await;
            let b = ["b".to_owned()];
            let lines = app::roasts::pool_for(&b).lines;
            let mut seen = BTreeSet::new();
            for _ in 0..lines.len() {
                seen.insert(bag.next(&b).await?);
            }
            assert_eq!(seen.len(), lines.len());
            Ok(())
        })
        .await;
        h.scenario("roast rotation is shared: a line used on one person doesn't come up for another in the same cycle", async |s| {
            let bag = s.service::<Roasts>().await;
            let rng = s.service::<app::rng::Rng>().await;
            let (v, k, l) = (app::roasts::V.to_owned(), app::roasts::K.to_owned(), app::roasts::L.to_owned());
            let pools = pool_lists();
            let personal_min = ["personal:V", "personal:L", "personal:K"].iter().map(|n| pools[n].len()).min().unwrap_or(0);
            let pairs_min = ["pair:VK", "pair:VL", "pair:KL"].iter().map(|n| pools[n].len()).min().unwrap_or(0);
            let mut drawn = Vec::new();
            for _ in 0..pools["solo"].len() + personal_min {
                let who = [&v, &k, &l][(rng.next() * 3.0).floor() as usize].clone();
                let p = app::roasts::pool_for(&[who]);
                drawn.push(bag.draw(p.key, &p.all, &p.lines).await?);
            }
            assert_eq!(drawn.iter().collect::<BTreeSet<_>>().len(), drawn.len());
            let pairs = [[v.clone(), k.clone()], [v.clone(), l.clone()], [k.clone(), l.clone()]];
            let mut duo = Vec::new();
            for i in 0..pools["duo"].len() + pairs_min {
                let p = app::roasts::pool_for(&pairs[i % 3]);
                duo.push(bag.draw(p.key, &p.all, &p.lines).await?);
            }
            assert_eq!(duo.iter().collect::<BTreeSet<_>>().len(), duo.len());
            for line in &drawn {
                if !pools["solo"].contains(line) {
                    assert_eq!(["personal:V", "personal:L", "personal:K"].iter().filter(|n| pools[*n].contains(line)).count(), 1);
                }
            }
            Ok(())
        })
        .await;
        h.scenario("roast rotation: a full cycle, then a fresh one that doesn't open with the last line", async |s| {
            let bag = s.service::<Roasts>().await;
            let p = app::roasts::pool_for(&[app::roasts::K.to_owned()]);
            let mut cycle = Vec::new();
            for _ in 0..p.lines.len() {
                cycle.push(bag.draw(p.key, &p.all, &p.lines).await?);
            }
            assert_eq!(cycle.iter().collect::<BTreeSet<_>>().len(), p.lines.len());
            let first = bag.draw(p.key, &p.all, &p.lines).await?;
            assert_ne!(Some(&first), cycle.last());
            Ok(())
        })
        .await;
        h.scenario("roast rotation survives edits: stale queue entries (old indices, removed lines) are dropped", async |s| {
            db::query!("INSERT INTO roast_bags (pool, queue, last_line) VALUES ('trio', '[0, 3, \"a line that was deleted\"]'::jsonb, NULL)").insert().await?;
            let trio = pool_lists()["trio"].clone();
            let line = s.service::<Roasts>().await.draw("trio", &trio, &trio).await?;
            assert!(trio.contains(&line));
            Ok(())
        })
        .await;
        h.scenario("every line is unique within its family (rotation goes by the text)", async |_| {
            for fam in [app::roasts::solo_all(), app::roasts::duo_all(), pool_lists()["trio"].clone(), app::memeshame::all()] {
                assert_eq!(fam.iter().collect::<BTreeSet<_>>().len(), fam.len());
            }
            Ok(())
        })
        .await;
        // WP3's
        h.scenario("meme call-outs share one bag too", async |s| {
            let bag = s.service::<Roasts>().await;
            let trio = ["306836805825593344", "212567787896307713", "747902984003780651"];
            let all = app::memeshame::all();
            let mut drawn = Vec::new();
            for i in 0..app::memeshame::LINES.len() + 3 {
                drawn.push(bag.draw("memes", &all, &app::memeshame::fits_for(trio[i % 3])).await?);
            }
            assert_eq!(drawn.iter().collect::<BTreeSet<_>>().len(), drawn.len());
            Ok(())
        })
        .await;
        h.scenario("roast pools: personal lines join the right pools", async |_| {
            use app::roasts::{K, L, V, fill, pool_for};
            let (v, k, l) = (V.to_owned(), K.to_owned(), L.to_owned());
            assert!(pool_for(std::slice::from_ref(&k)).lines.iter().any(|x| x.contains("fap and nap")));
            assert!(pool_for(std::slice::from_ref(&l)).lines.iter().any(|x| x.contains("Pūkis")));
            assert!(pool_for(std::slice::from_ref(&v)).lines.iter().any(|x| x.contains("merge conflict")));
            assert_eq!(pool_for(&[k.clone(), l.clone()]).key, pool_for(&[l.clone(), k.clone()]).key);
            assert_eq!(pool_for(&[v, k.clone(), l.clone()]).key, "trio");
            let placeholder = regex::Regex::new(r"\{\w+\}").expect("regex");
            for x in pool_for(&[k.clone(), l.clone()]).lines {
                assert!(!placeholder.is_match(&fill(&x, &[k.clone(), l.clone()])));
            }
            Ok(())
        })
        .await;
        // WP4's
        h.scenario("rooms: one room per game even when two open at once; archived after 15 empty minutes", async |s| {
            let voice = s.service::<Voice>().await;
            s.race("two openRoom calls at once; which one's channel is kept depends on timing", &[("rooms", &["channel_id", "game", "created_by"])], true, false);
            s.service::<Presence>().await.snapshot(&[]); // nobody in voice
            let by = |u: &str| OpenOptions { by: Some(u.to_owned()), ..OpenOptions::default() };
            let (a, b) = tokio::join!(voice.open_room("R.E.P.O.", Some("📦"), by("a")), voice.open_room("r.e.p.o.", Some("📦"), by("b")));
            let (a, b) = (a?, b?);
            assert_eq!(a.channel_id, b.channel_id);
            assert_eq!(s.calls().iter().filter(|c| c.method == "POST" && c.path.ends_with("/channels")).count(), 1);
            let now = s.service::<Clock>().await.now_sec();
            voice.left_room(&a.channel_id, Some(now)).await?;
            let r = voice.check_rooms(&BTreeSet::new(), Some(now + 60)).await?;
            assert!(r.archived.is_empty());
            assert_eq!(r.next_due, Some(now + 15 * 60));
            let r = voice.check_rooms(&BTreeSet::new(), Some(now + 15 * 60)).await?;
            assert_eq!(r.archived.iter().map(|g| g.to_lowercase()).collect::<Vec<_>>(), ["r.e.p.o."]);
            // the next game night of that game brings the archived room back
            let again = voice.open_room("R.E.P.O.", Some("📦"), OpenOptions { day: Some(DAY.to_owned()), ..OpenOptions::default() }).await?;
            assert_eq!((again.channel_id.as_str(), again.reused), (a.channel_id.as_str(), true));
            Ok(())
        })
        .await;

        sc(h, 29, "latecomers: pulled in from the Lobby once; a slip after 10 minutes otherwise", async |s| {
            let late = s.service::<LateSlips>().await;
            let start = w(s, 6, 20, 0);
            db::query!("INSERT INTO game_nights (day, stage, game, start_at, reminded, message_id) VALUES ({DAY}, 'set', 'R.E.P.O.', {start}, true, 'card')").insert().await?;
            room(start).await?;
            s.service::<Presence>().await.snapshot(&[("a".into(), Some("lobby".into()))]);
            at(s, start + 60).await;
            assert_eq!(Value::Object(late.watch().await?), json!({ "moved": ["a"] }));
            assert!(s.calls().iter().any(|c| c.method == "PATCH" && c.path.ends_with("/members/a") && c.body.as_ref().is_some_and(|b| b["channel_id"] == "room1")));
            at(s, start + 11 * 60).await;
            s.service::<Presence>().await.update("a", Some("room1"));
            assert_eq!(Value::Object(late.watch().await?), json!({ "slipped": ["b", "c"] }));
            assert_eq!(Value::Object(late.watch().await?), json!({}));
            late.act(DAY, "b", "b", "15").await?;
            assert_eq!(slip("b").await?.state, "eta");
            assert!(late.act(DAY, "b", "c", "out").await?.unwrap_or_default().contains("not your late slip"));
            Ok(())
        })
        .await;

        // WP3's
        h.scenario("memes: one daily per day even when posted twice at once; votes toggle; streaks", async |s| {
            let memes = s.service::<Memes>().await;
            let posts = s.service::<MemePosts>().await;
            s.set_time("2026-11-06T11:00:00Z").await;
            memes.ingest(&[pooled("t3_a", "A", "2026-11-05T08:00:00Z", 2.0), pooled("t3_b", "B", "2026-11-05T09:00:00Z", 1.0)]).await?;
            let (x, y) = tokio::join!(posts.post_daily(), posts.post_daily());
            let posted: Vec<_> = [ours(x)?, ours(y)?].into_iter().filter_map(|r| r.get("posted").cloned()).collect();
            assert_eq!(posted, [serde_json::json!("t3_b")]);
            assert_eq!(memes.cast_vote("t3_b", "a", "fire").await?, VoteResult::New);
            assert_eq!(memes.cast_vote("t3_b", "a", "lol").await?, VoteResult::Changed);
            assert_eq!(memes.tally("t3_b").await?, [0, 1, 0, 0]);
            assert_eq!(memes.voters("t3_b").await?, [vec![], vec!["a".to_owned()], vec![], vec![]]);
            assert_eq!(memes.cast_vote("t3_b", "a", "lol").await?, VoteResult::Removed);
            assert_eq!(memes.bump_streak("a", "A").await?, Some(1));
            assert_eq!(memes.bump_streak("a", "A").await?, None);
            memes.cast_vote("t3_b", "a", "fire").await?;
            memes.cast_vote("t3_b", "b", "fire").await?;
            let top = memes.leaderboard(None, None, 5).await?;
            assert_eq!((top[0].meme.id.as_str(), top[0].score, top[0].votes), ("t3_b", 6, 2));
            let st = memes.user_stats("a").await?;
            assert_eq!((st.kinds[0], st.agree.0, st.agree.1), (1, 1, Some(1)));
            assert!(memes.claim_recap("week:x").await?);
            assert!(!memes.claim_recap("week:x").await?);
            Ok(())
        })
        .await;
        // WP4's
        h.scenario("games are case-insensitive, most played first", async |s| {
            let gs = s.service::<Games>().await;
            assert_eq!(gs.add("  phasmophobia ", "a").await?.as_deref(), Some("Phasmophobia"));
            assert_eq!(gs.add("Lethal Company", "a").await?.as_deref(), Some("Lethal Company"));
            db::query!("UPDATE games SET plays = 5 WHERE name = 'Palworld'").update().await?;
            assert_eq!(gs.list(25).await?.into_iter().map(|g| g.name).collect::<Vec<_>>(), ["Palworld", "R.E.P.O.", "Phasmophobia", "Lethal Company"]);
            gs.remove("lethal company").await?;
            assert_eq!(gs.list(25).await?.len(), 3);
            Ok(())
        })
        .await;

        sc(h, 32, "all of us or none of us: a bail after the start calls the night off for everyone", async |s| {
            let late = s.service::<LateSlips>().await;
            let start = w(s, 6, 20, 0);
            db::query!("INSERT INTO game_nights (day, stage, game, start_at, reminded, message_id, event_id) VALUES ({DAY}, 'set', 'R.E.P.O.', {start}, true, 'card', 'ev1')").insert().await?;
            room(start).await?;
            s.service::<Presence>().await.snapshot(&[]);
            at(s, start + 11 * 60).await;
            late.watch().await?;
            let rows = db::query!("SELECT user_id, message_id FROM night_attendance").select().await?;
            let slips: std::collections::HashMap<String, String> = rows.iter().map(|r| Ok::<_, laravel::Error>((r.try_get("user_id")?, r.try_get::<Option<String>>("message_id")?.unwrap_or_default()))).collect::<Result<_, _>>()?;
            late.act(DAY, "b", "b", "out").await?;
            let n = night(DAY).await?;
            assert_eq!((n.stage.as_str(), who(&n)), ("off", json!({ "b": "out" })));
            assert!(s.calls().iter().any(|c| c.method == "PATCH" && c.path.ends_with("/scheduled-events/ev1") && c.body.as_ref().is_some_and(|b| b["status"] == 3)));
            let roast = roast_posts(s)[0].clone();
            assert!(content(&roast).starts_with("🔥 **📦 R.E.P.O. tonight is off** · <@b> 🚪 bailed\n> "), "{}", content(&roast));
            assert_eq!(sorted_users(&roast), ["a", "b", "c"]);
            let edited = |id: &str| {
                s.calls().into_iter().rfind(|c| c.method == "PATCH" && c.path.ends_with(&format!("/messages/{id}"))).and_then(|c| c.body).map(|b| b["components"][0]["content"].as_str().unwrap_or("").to_owned()).unwrap_or_default()
            };
            assert!(edited(&slips["a"]).contains("game night's off"));
            assert!(edited(&slips["b"]).contains("<@b> bailed"));
            assert!(late.act(DAY, "c", "c", "15").await?.unwrap_or_default().contains("Game night's off"));
            Ok(())
        })
        .await;

        sc(h, 33, "the card's 🚪 after the start does the same", async |s| {
            let start = w(s, 6, 20, 0);
            db::query!("INSERT INTO game_nights (day, stage, game, start_at, reminded, message_id) VALUES ({DAY}, 'set', 'R.E.P.O.', {start}, true, 'card')").insert().await?;
            at(s, start + 5 * 60).await;
            act(s, "c", "out", None).await?;
            assert_eq!(who(&night(DAY).await?), json!({ "c": "out" }));
            assert_eq!(roast_posts(s).len(), 1);
            Ok(())
        })
        .await;

        sc(h, 34, "starting or planning by hand pings the other two; stage changes ping everyone", async |s| {
            gn(s).await.start_night(Some("a"), false, None).await?;
            let start = posts(s).into_iter().map(|p| content(&p)).find(|c| c.contains("wants to play")).unwrap_or_default();
            assert_eq!(start, "<@b> <@c> 🎮 <@a> wants to play tonight! Are you in? ⬆️");
            act(s, "b", "yes", None).await?;
            act(s, "c", "yes", None).await?;
            let next = posts(s).into_iter().map(|p| content(&p)).find(|c| c.contains("Everyone's in")).unwrap_or_default();
            assert!(next.starts_with("<@a> <@b> <@c>"));
            Ok(())
        })
        .await;

        sc(h, 35, "your copy: your own leave-by is 'You', and starts that clash with it are greyed out", async |s| {
            let g = gn(s).await;
            g.start_night(Some("a"), false, None).await?;
            act(s, "b", "yes", None).await?;
            act(s, "c", "yes", None).await?;
            for u in ["a", "b", "c"] {
                act(s, u, "game", Some("Palworld")).await?;
            }
            act(s, "a", "until", Some("20:30")).await?;
            let mine = g.render_card(DAY, Some("a"), None).await?;
            assert!(mine.to_string().contains("You have to leave by **20:30**"));
            assert!(card(s, DAY, Some("b")).await?.contains("Someone has to leave by"));
            let buttons: Vec<Value> = mine["components"][0]["components"].as_array().into_iter().flatten().filter(|c| c["type"] == 1).flat_map(|r| r["components"].as_array().cloned().unwrap_or_default()).collect();
            let t = |hm: &str| buttons.iter().find(|b| b["label"] == hm).cloned().unwrap_or_default();
            assert!(t("19:00").get("disabled").is_none());
            assert_eq!(t("20:00")["disabled"], true);
            Ok(())
        })
        .await;

        // WP3's
        h.scenario("polls: one vote can't be closed into a decision", async |s| {
            let polls = s.service::<Polls>().await;
            let id = polls.create("a", "Q?", "A\nB").await?;
            polls.act(id, "a", "0").await?;
            assert!(notice(&polls, id, "a", "close").await?.contains("One vote isn't a decision"));
            polls.act(id, "b", "0").await?;
            polls.act(id, "a", "close").await?;
            assert!(polls.is_closed(id).await?);
            Ok(())
        })
        .await;

        sc(h, 37, "⏰ running late before the start: we wait, so the start moves to the latest ETA (and back)", async |s| {
            let g = gn(s).await;
            let start = w(s, 6, 20, 0);
            let end = start + 3 * 3600;
            db::query!("INSERT INTO game_nights (day, stage, game, start_at, message_id, event_id, event_end) VALUES ({DAY}, 'set', 'R.E.P.O.', {start}, 'card', 'ev1', {end})").insert().await?;
            let leave = (start + 75 * 60).to_string();
            let now = app::clock::iso(g.now() * 1000);
            db::query!("INSERT INTO game_night_votes (day, stage, user_id, choice, voted_at) VALUES ({DAY}, 'until', 'c', {leave}, {now})").insert().await?;
            at(s, start - 15 * 60).await;
            let c = card(s, DAY, None).await?;
            assert!(c.contains("Running late?"));
            assert!(c.contains(&format!("gn:{DAY}:late:15")));

            let r = act_on(s, DAY, "a", "late", Some("15")).await?;
            assert!(r.notice.unwrap_or_default().contains("start moved to **20:15**"));
            let n = night(DAY).await?;
            assert_eq!((n.start_at, n.planned_start), (Some(start + 15 * 60), Some(start)));
            let moved = posts(s).pop().expect("a post");
            assert!(content(&moved).contains("<@a> is running 15 min late, so we start at **20:15**"));
            assert!(!content(&moved).contains("⚠️"));
            assert_eq!(moved.body.as_ref().map(|b| b["allowed_mentions"]["users"].clone()), Some(json!(["b", "c"])));
            let ev = s.calls().into_iter().rfind(|c| c.method == "PATCH" && c.path.ends_with("/scheduled-events/ev1")).expect("the event");
            assert_eq!(ev.body.as_ref().map(|b| b["scheduled_start_time"].clone()), Some(json!(app::clock::iso((start + 15 * 60) * 1000))));

            act(s, "b", "late", Some("30")).await?;
            assert_eq!(night(DAY).await?.start_at, Some(start + 30 * 60));
            assert!(content(&posts(s).pop().expect("a post")).contains("⚠️ That leaves 45 min before <@c> has to leave"));
            assert!(card(s, DAY, None).await?.contains("⏰ Running late: <@a> +15 min · <@b> +30 min · start moved from 20:00"));

            let before = posts(s).len();
            let r = act_on(s, DAY, "c", "late", Some("5")).await?;
            assert!(r.notice.unwrap_or_default().contains("start stays at **20:30**"));
            assert_eq!(posts(s).len(), before);

            let r = act_on(s, DAY, "b", "late", Some("30")).await?;
            assert!(r.notice.unwrap_or_default().contains("Taken back"));
            assert_eq!(night(DAY).await?.start_at, Some(start + 15 * 60));
            assert!(content(&posts(s).pop().expect("a post")).contains("<@b> will be on time after all"));

            at(s, start).await;
            assert!(g.maintain().await?.get("reminded").is_none());
            at(s, start + 15 * 60).await;
            assert_eq!(g.maintain().await?.get("reminded"), Some(&json!(DAY)));
            Ok(())
        })
        .await;

        sc(h, 38, "⏰ after the start it's an ETA on your slip; said-late people who still don't show get a slip", async |s| {
            let late = s.service::<LateSlips>().await;
            let start = w(s, 6, 20, 0);
            db::query!("INSERT INTO game_nights (day, stage, game, start_at, reminded, message_id) VALUES ({DAY}, 'set', 'R.E.P.O.', {start}, true, 'card')").insert().await?;
            room(start).await?;
            s.service::<Presence>().await.snapshot(&[("a".into(), Some("room1".into()))]);
            at(s, start + 3 * 60).await;
            let r = act_on(s, DAY, "b", "late", Some("15")).await?;
            assert!(r.notice.unwrap_or_default().contains("ETA"));
            let b = slip("b").await?;
            assert_eq!((b.state.as_str(), b.eta, b.message_id.is_some()), ("eta", Some(start + 18 * 60), true));
            assert!(card(s, DAY, None).await?.contains("Tap your ETA"));
            assert!(act_on(s, DAY, "a", "late", Some("5")).await?.notice.unwrap_or_default().contains("already here"));

            let eta = start + 5 * 60;
            db::query!("INSERT INTO night_attendance (day, user_id, state, eta) VALUES ({DAY}, 'c', 'eta', {eta})").insert().await?;
            at(s, start + 14 * 60).await;
            assert_eq!(Value::Object(late.watch().await?), json!({ "arrived": ["a"] }));
            at(s, start + 15 * 60).await;
            assert_eq!(Value::Object(late.watch().await?), json!({ "slipped": ["c"] }));
            assert_eq!(slip("c").await?.state, "late");
            Ok(())
        })
        .await;

        sc(h, 39, "⏰ late only makes sense on a locked-in night", async |s| {
            gn(s).await.start_night(Some("a"), false, None).await?;
            assert!(act_on(s, DAY, "b", "late", Some("15")).await?.notice.unwrap_or_default().contains("Nothing's locked in yet"));
            Ok(())
        })
        .await;

        sc(h, 40, "weekends: the daily card goes out at 14:00 on Saturday and Sunday, 17:00 on weekdays", async |s| {
            let c = s.config().clone();
            let hours: Vec<f64> = ["2026-11-06", "2026-11-07", "2026-11-08", "2026-11-09"].iter().map(|d| app::localtime::poll_hour_of(d, c.game_poll_hour, c.game_poll_hour_weekend)).collect();
            assert_eq!(hours, [17.0, 14.0, 14.0, 17.0]);
            let g = gn(s).await;
            s.set_time("2026-11-07T12:00:00Z").await;
            let r = g.start_night(None, false, None).await?.to_json();
            assert_eq!((r["started"].clone(), r["day"].clone()), (json!(true), json!("2026-11-07")));
            s.set_time("2026-11-09T12:00:00Z").await;
            assert_eq!(g.start_night(None, false, None).await?.to_json(), json!({ "skipped": "not poll hour" }));
            Ok(())
        })
        .await;

        sc(h, 41, "😴 snooze: no automatic cards until it runs out; starting by hand still works; wake ends it early", async |s| {
            let snooze = s.service::<Snoozes>().await;
            let g = gn(s).await;
            s.set_time("2026-11-06T10:00:00Z").await;
            assert!(snooze.snooze("a", "3d").await?.contains("Snoozed for 3 days"));
            assert_eq!(snooze.current().await?.map(|c| c.until).as_deref(), Some("2026-11-09"));
            let note = posts(s).pop().expect("the note");
            assert!(content(&note).contains("<@a> snoozed game night planning for 3 days"));
            assert_eq!(note.body.as_ref().map(|b| b["allowed_mentions"]["users"].clone()), Some(json!(["b", "c"])));
            assert_eq!(snooze.next_card().await?, w(s, 9, 17, 0));

            s.set_time("2026-11-06T15:00:00Z").await;
            assert_eq!(g.start_night(None, false, None).await?.to_json(), json!({ "skipped": "snoozed" }));
            s.set_time("2026-11-08T12:00:00Z").await;
            assert_eq!(g.start_night(None, false, None).await?.to_json(), json!({ "skipped": "snoozed" }));
            assert!(g.start_night(Some("b"), false, None).await?.started());
            s.set_time("2026-11-09T15:00:00Z").await;
            let r = g.start_night(None, false, None).await?.to_json();
            assert_eq!((r["started"].clone(), r["day"].clone()), (json!(true), json!("2026-11-09")));
            assert!(snooze.current().await?.is_none());

            snooze.snooze("c", "month").await?;
            assert_eq!(snooze.current().await?.map(|c| c.until).as_deref(), Some("2026-12-10"));
            let panel = snooze.panel(None).await?;
            assert!(panel.to_string().contains("Planning is snoozed"));
            assert!(panel.to_string().contains("snz:wake"));
            let active = panel["components"][0]["components"].as_array().into_iter().flatten().find(|c| c["type"] == 1).map(|r| r["components"].clone()).unwrap_or_default();
            let styles: Vec<i64> = active.as_array().into_iter().flatten().filter_map(|b| b["style"].as_i64()).collect();
            assert_eq!(styles, [2, 2, 1, 3]);
            assert!(snooze.wake("a").await?.contains("Back on"));
            assert!(content(&posts(s).pop().expect("the note")).contains("<@a> woke game night planning back up"));
            assert!(snooze.current().await?.is_none());
            assert!(!snooze.panel(None).await?.to_string().contains("snz:wake"));
            assert!(snooze.wake("a").await?.contains("isn't snoozed"));
            Ok(())
        })
        .await;

        sc(h, 42, "😴 a week, counted from the next card due", async |s| {
            let snooze = s.service::<Snoozes>().await;
            s.set_time("2026-11-06T18:00:00Z").await;
            snooze.snooze("a", "week").await?;
            assert_eq!(snooze.current().await?.map(|c| c.until).as_deref(), Some("2026-11-14"));
            assert_eq!(snooze.next_card().await?, w(s, 14, 14, 0));
            Ok(())
        })
        .await;

        sc(h, 43, "a tap on an out-of-date copy says what changed; the card follows the start", async |s| {
            let g = gn(s).await;
            g.start_night(Some("a"), false, None).await?;
            for u in ["b", "c"] {
                act(s, u, "yes", None).await?;
            }
            for u in ["a", "b", "c"] {
                act(s, u, "game", Some("Palworld")).await?;
            }
            assert_eq!(act_on(s, DAY, "a", "game", Some("R.E.P.O.")).await?.notice.as_deref(), Some("The game's already picked: **Palworld** 🎮"));
            assert!(act_on(s, DAY, "b", "no", None).await?.notice.unwrap_or_default().contains("past that step"));
            let at20 = w(s, 6, 20, 0);
            for u in ["a", "b", "c"] {
                act(s, u, "time", Some(&at20.to_string())).await?;
            }
            assert!(act_on(s, DAY, "a", "time", Some(&at20.to_string())).await?.notice.unwrap_or_default().contains("The time's already set: **20:00**"));
            assert!(card(s, DAY, None).await?.contains("we wait for you"));
            at(s, at20).await;
            g.maintain().await?;
            let card_id = night(DAY).await?.message_id.unwrap_or_default();
            let last = s.calls().into_iter().rfind(|c| c.method == "PATCH" && c.path.ends_with(&format!("/messages/{card_id}"))).expect("the card");
            assert!(last.body.map(|b| b.to_string()).unwrap_or_default().contains("Tap your ETA"));
            Ok(())
        })
        .await;

        sc(h, 44, "⏰ edge cases: a take-back after the planned time starts it now; late-sayers get the usual grace", async |s| {
            let g = gn(s).await;
            let late = s.service::<LateSlips>().await;
            let start = w(s, 6, 20, 0);
            db::query!("INSERT INTO game_nights (day, stage, game, start_at, message_id) VALUES ({DAY}, 'set', 'R.E.P.O.', {start}, 'card')").insert().await?;
            at(s, start - 5 * 60).await;
            act(s, "a", "late", Some("60")).await?;
            act(s, "b", "late", Some("5")).await?;
            assert_eq!(night(DAY).await?.start_at, Some(start + 3600));
            at(s, start + 40 * 60).await;
            act(s, "a", "late", Some("60")).await?;
            let n = night(DAY).await?;
            let begun = n.start_at.unwrap_or(0);
            assert_eq!(begun, start + 41 * 60);
            at(s, begun).await;
            assert_eq!(g.maintain().await?.get("reminded"), Some(&json!(DAY)));
            db::query!("INSERT INTO rooms (channel_id, game, day, created_at) VALUES ('room1', 'R.E.P.O.', {DAY}, {begun})").insert().await?;
            s.service::<Presence>().await.snapshot(&[]);
            at(s, begun + 5 * 60).await;
            let slipped = |m: &serde_json::Map<String, Value>| m.get("slipped").and_then(Value::as_array).cloned().unwrap_or_default();
            assert!(!slipped(&late.watch().await?).contains(&json!("b")));
            at(s, begun + 10 * 60).await;
            assert!(slipped(&late.watch().await?).contains(&json!("b")));
            Ok(())
        })
        .await;

        sc(h, 45, "⏰ a start moved after the timer looked doesn't get claimed at the old time", async |s| {
            use app::scheduler::{StandDown, Starts, Upcoming};
            let g = gn(s).await;
            let start = w(s, 6, 20, 0);
            db::query!("INSERT INTO game_nights (day, stage, game, start_at, message_id) VALUES ({DAY}, 'set', 'R.E.P.O.', {start}, 'card')").insert().await?;
            let stale = Upcoming { day: DAY.into(), start_at: start, game: "R.E.P.O.".into() };
            let later = start + 900;
            db::query!("UPDATE game_nights SET start_at = {later}").update().await?;
            at(s, start).await;
            g.maintain().await?;
            assert!(!night(DAY).await?.reminded);
            let starts = s.service::<dyn Starts>().await;
            assert!(!starts.start_on_time(stale, StandDown::never()).await.map_err(|e| std::io::Error::other(format!("{e:?}")))?);
            assert!(!night(DAY).await?.reminded);
            Ok(())
        })
        .await;

        sc(h, 46, "😴 during the poll hour, a card not posted yet still counts as today's", async |s| {
            let snooze = s.service::<Snoozes>().await;
            s.set_time("2026-11-06T15:20:00Z").await;
            snooze.snooze("a", "3d").await?;
            assert_eq!(snooze.current().await?.map(|c| c.until).as_deref(), Some("2026-11-09"));
            snooze.wake("a").await?;
            assert_eq!(snooze.next_card().await?, app::clock::parse_ms("2026-11-06T15:21:00Z") / 1000);
            Ok(())
        })
        .await;
        sc(h, 47, "private panels follow the card: one person's vote moves everyone's open panel on", async |s| {
            gn(s).await.start_night(None, false, None).await?;
            assert_eq!(tap(s, "a", "yes", None, None).await?["type"], 4);
            assert_eq!(tap(s, "b", "yes", None, None).await?["type"], 4);
            let tracked = panel_rows().await?;
            let mut users: Vec<(String, String)> = tracked.iter().map(|(u, t, _)| (u.clone(), t.clone())).collect();
            users.sort();
            assert_eq!(users, [("a".to_owned(), "tok-a-card".to_owned()), ("b".to_owned(), "tok-b-card".to_owned())]);
            let from = s.calls().len();
            tap(s, "c", "yes", None, None).await?;
            assert_eq!(night(DAY).await?.stage, "game");
            let edits: Vec<_> = panel_edits(s, from).into_iter().filter(|e| !e.path.contains("tok-c-")).collect();
            let mut paths: Vec<&str> = edits.iter().map(|e| e.path.as_str()).collect();
            paths.sort_unstable();
            assert_eq!(paths, ["/webhooks/app/tok-a-card/messages/@original", "/webhooks/app/tok-b-card/messages/@original"]);
            for e in &edits {
                let body = e.body.clone().unwrap_or_default();
                assert!(body.to_string().contains(&format!("gn:{DAY}:game")));
                assert_eq!(body["flags"].as_i64().unwrap_or(0) & 64, 0);
            }
            let pa = tracked.iter().find(|(u, _, _)| u == "a").map(|(_, _, m)| m.clone()).unwrap_or_default();
            assert_eq!(tap(s, "a", "game", Some(&pa), Some("Palworld")).await?["type"], 7);
            tap(s, "b", "game", None, Some("Palworld")).await?;
            let from = s.calls().len();
            tap(s, "c", "game", None, Some("Palworld")).await?;
            assert_eq!(night(DAY).await?.stage, "time");
            let a_panel: Vec<_> = panel_edits(s, from).into_iter().filter(|e| e.path.contains("tok-a-")).collect();
            assert!(!a_panel.is_empty());
            assert!(a_panel.last().and_then(|e| e.body.clone()).unwrap_or_default().to_string().contains(&format!("gn:{DAY}:custom")));
            Ok(())
        })
        .await;

        sc(h, 48, "a tap on your own panel keeps its note when the panels sync", async |s| {
            gn(s).await.start_night(None, false, None).await?;
            tap(s, "a", "yes", None, None).await?;
            let pa = panel_rows().await?.first().map(|(_, _, m)| m.clone()).unwrap_or_default();
            tap(s, "b", "yes", None, None).await?;
            tap(s, "c", "yes", None, None).await?;
            for u in ["a", "b", "c"] {
                act(s, u, "game", Some("Palworld")).await?;
            }
            let from = s.calls().len();
            let r = tap(s, "a", "game", Some(&pa), Some("R.E.P.O.")).await?;
            assert!(r["data"].to_string().contains("already picked"));
            let synced: Vec<_> = panel_edits(s, from).into_iter().filter(|e| e.path.contains("tok-a-")).collect();
            assert!(!synced.is_empty());
            assert!(synced.last().and_then(|e| e.body.clone()).unwrap_or_default().to_string().contains("already picked"));
            let token = panel_rows().await?.into_iter().find(|(_, _, m)| *m == pa).map(|(_, t, _)| t);
            assert_eq!(token, Some(format!("tok-a-{pa}")));
            Ok(())
        })
        .await;

        sc(h, 49, "panels past Discord's 15 minutes, or dismissed, are let go", async |s| {
            let g = gn(s).await;
            g.start_night(None, false, None).await?;
            tap(s, "a", "yes", None, None).await?;
            tap(s, "b", "yes", None, None).await?;
            s.set_time("2026-11-06T15:15:00Z").await;
            let from = s.calls().len();
            tap(s, "c", "maybe", None, None).await?;
            assert!(panel_edits(s, from).iter().all(|e| e.path.contains("tok-c-")));
            assert_eq!(panel_rows().await?.into_iter().map(|(u, _, _)| u).collect::<Vec<_>>(), ["c"]);
            s.answer_with(|c| (c.path.contains("/webhooks/app/tok-c-") && c.method == "PATCH").then(|| app::testing::Reply::status(404, json!({}))));
            g.refresh(DAY, None).await?;
            assert!(panel_rows().await?.is_empty());
            Ok(())
        })
        .await;
        // WP3's
        h.scenario("private poll copies follow the poll too: once it's decided, everyone's copy shows the result", async |s| {
            let polls = s.service::<Polls>().await;
            let x: Arc<Interactions> = s.service::<Interactions>().await.into();
            let id = polls.create("a", "Pizza?", "Yes\nNo").await?;
            polls.set_message(id, Some("gn"), "poll-msg").await?;
            let vote = async |user: &str, choice: &str| -> laravel::Result<serde_json::Value> {
                let i = serde_json::json!({ "type": 3, "token": format!("ptok-{user}"), "data": { "custom_id": format!("poll:{id}:{choice}"), "component_type": 2 }, "message": { "id": "poll-msg", "flags": 1 << 15 }, "member": { "user": { "id": user, "username": user } } });
                let out = ours(x.handle(&i).await)?;
                s.settle().await.map_err(|e| laravel::Error::msg(format!("{e:?}")))?;
                Ok(out)
            };
            assert_eq!(vote("a", "0").await?["type"], 4); // a's private copy
            vote("b", "0").await?;
            let cards: Vec<String> = db::query!("SELECT card FROM panels").select().await?.iter().map(|r| r.try_get::<String>("card")).collect::<Result<_, _>>()?;
            assert_eq!(cards, [format!("poll:{id}"), format!("poll:{id}")]);
            let before = s.calls().len();
            vote("c", "1").await?; // 2 of 3: Yes wins, and a's and b's copies say so without another tap
            let edits: Vec<_> = s.calls().into_iter().skip(before).filter(|c| c.method == "PATCH" && c.path.starts_with("/webhooks/app/") && !c.path.contains("ptok-c")).collect();
            let mut paths: Vec<&str> = edits.iter().map(|e| e.path.as_str()).collect();
            paths.sort_unstable();
            assert_eq!(paths, ["/webhooks/app/ptok-a/messages/@original", "/webhooks/app/ptok-b/messages/@original"]);
            for e in &edits {
                assert!(e.body.as_ref().expect("a body").to_string().contains("✅ Decided: Yes")); // no stale answer buttons left
            }
            Ok(())
        })
        .await;
        sc(h, 51, "😴 asked ahead: the last snoozed day sleeps, the day it runs out is back", async |s| {
            let snooze = s.service::<Snoozes>().await;
            s.set_time("2026-11-06T10:00:00Z").await;
            snooze.snooze("a", "3d").await?;
            assert!(snooze.is_snoozed("2026-11-06").await?);
            assert!(snooze.is_snoozed("2026-11-08").await?);
            assert!(!snooze.is_snoozed("2026-11-09").await?);
            assert!(!snooze.is_snoozed("2026-11-10").await?);
            Ok(())
        })
        .await;

        sc(h, 52, "a nudge someone deleted by hand doesn't stop the next one", async |s| {
            gn(s).await.start_night(Some("a"), false, None).await?;
            let first = night(DAY).await?.nudge_id.expect("a nudge");
            let gone = format!("/channels/gn/messages/{first}");
            s.answer_with(move |c| (c.method == "DELETE" && c.path == gone).then(|| app::testing::Reply::status(404, json!({ "message": "Unknown Message", "code": 10008 }))));
            for u in ["b", "c"] {
                act(s, u, "yes", None).await?;
            }
            let n = night(DAY).await?;
            assert_eq!(n.stage, "game");
            assert!(n.nudge_id.is_some());
            assert_ne!(n.nudge_id.as_deref(), Some(first.as_str()));
            assert!(content(&posts(s).pop().expect("a post")).contains("Everyone's in! What are we playing?"));
            Ok(())
        })
        .await;

        sc(h, 53, "start times stay secret until everyone has picked", async |s| {
            gn(s).await.start_night(Some("a"), false, None).await?;
            for u in ["b", "c"] {
                act(s, u, "yes", None).await?;
            }
            for u in ["a", "b", "c"] {
                act(s, u, "game", Some("Palworld")).await?;
            }
            assert_eq!(night(DAY).await?.stage, "time");
            act(s, "a", "time", Some(&w(s, 6, 20, 0).to_string())).await?;
            let c = card(s, DAY, None).await?;
            assert!(c.contains("🗳️ <@a>"));
            assert!(!c.contains("from **20:00**"));
            assert!(c.contains("Picks stay secret"));
            Ok(())
        })
        .await;

        sc(h, 54, "🏁 the leave-by box comes filled in with your current one", async |s| {
            let g = gn(s).await;
            g.start_night(Some("a"), false, None).await?;
            for u in ["b", "c"] {
                act(s, u, "yes", None).await?;
            }
            for u in ["a", "b", "c"] {
                act(s, u, "game", Some("Palworld")).await?;
            }
            act(s, "b", "until", Some("22:30")).await?;
            assert!(g.leave_by_modal(DAY, "b").await?.to_string().contains(r#""value":"22:30""#));
            assert!(!g.leave_by_modal(DAY, "c").await?.to_string().contains(r#""value":""#));
            Ok(())
        })
        .await;

        sc(h, 55, "⏰ a later start moves the Discord event, and its new end is remembered", async |s| {
            let start = w(s, 6, 20, 0);
            let end = start + 600;
            db::query!("INSERT INTO game_nights (day, stage, game, start_at, message_id, event_id, event_end) VALUES ({DAY}, 'set', 'R.E.P.O.', {start}, 'card', 'ev1', {end})").insert().await?;
            act(s, "b", "late", Some("30")).await?;
            let moved = start + 1800;
            let ev = s.calls().into_iter().find(|c| c.method == "PATCH" && c.path.ends_with("/scheduled-events/ev1")).expect("the event");
            assert_eq!(ev.body, Some(json!({ "scheduled_start_time": app::clock::iso(moved * 1000), "scheduled_end_time": app::clock::iso((moved + 900) * 1000) })));
            let n = night(DAY).await?;
            assert_eq!((n.start_at, n.event_end), (Some(moved), Some(moved + 900)));
            Ok(())
        })
        .await;
    });
}
