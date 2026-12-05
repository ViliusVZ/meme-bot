//! Port of `bot/test/coming.test.ts` (WP6): 🎧 "coming?" (21 Nov). Only the one it asks can answer
//! it, every tap gets an answer the tapper sees (on a called-off night too: never the card aimed at
//! a plain message), and it names a game only when one is known.

mod gamenight_support;

use std::sync::Arc;

use app::interactions::Interactions;
use app::presence::Presence;
use app::spontaneous::Spontaneous;
use app::testing::{ClockMode, Harness, Options, Scenario, Stub, lobby_only, no_voice_state};
use gamenight_support::{gn, night};
use laravel::db;
use serde_json::{Value, json};

const DAY: &str = "2026-11-06";
const IS_V2: i64 = 1 << 15;
const CALLED: &str = r#"{"at":1,"message_id":"coming","two":["a","b"]}"#;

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
            "panels",
        ],
        seed: Some("INSERT INTO games (name, emoji, added_at, plays) VALUES ('World of Warcraft', '⚔️', 'x', 3)"),
        discord: Some(Stub { first_id: 90000, routes: vec![no_voice_state(), lobby_only()], ..Stub::default() }),
        clock: ClockMode::At("2026-11-06T19:00:00Z"), // Friday 21:00 in Vilnius
        ..Options::default()
    }
}

fn sec(iso: &str) -> i64 {
    app::clock::parse_ms(iso) / 1000
}

/// `new Date().toISOString()` (here the frozen test time, as Node's faked Date).
fn now_iso() -> &'static str {
    "2026-11-06T19:00:00.000Z"
}

async fn tap(s: &Scenario, custom_id: &str, user: &str) -> laravel::Result<Value> {
    let x: Arc<Interactions> = s.service::<Interactions>().await.into();
    let i =
        json!({ "type": 3, "token": "tok", "channel_id": "gn", "member": { "user": { "id": user, "username": user } }, "message": { "id": "coming", "flags": 0 }, "data": { "custom_id": custom_id } });
    let r = x.handle(&i).await.map_err(|e| laravel::Error::msg(e.detail().to_owned()))?;
    // the line and the call-off now go after the answer (N2, 5 Dec): what the scenarios check is
    // the state once they've landed, as Node's (which did them first) had it on return
    s.settle().await.map_err(laravel::Error::from)?;
    Ok(r)
}

/// Tonight's card at `stage`, and the one "coming?" to c (a and b are in voice).
async fn set_up(stage: &str) -> laravel::Result<()> {
    let opened = sec("2026-11-06T15:00:00Z");
    let note: Option<&str> = (stage == "off").then_some("🔥 Called off");
    db::query!("INSERT INTO game_nights (day, stage, message_id, stage_at, note) VALUES ({DAY}, {stage}, 'card', {opened}, {note})").insert().await?;
    let key = format!("gn:called:{DAY}:c");
    let value = CALLED;
    db::query!("INSERT INTO settings (key, value) VALUES ({key}, {value}::jsonb)").insert().await?;
    Ok(())
}

fn clears(s: &Scenario) -> Vec<Value> {
    s.calls().into_iter().filter(|c| c.method == "PATCH" && c.path == "/channels/gn/messages/coming").map(|c| c.body.unwrap_or(Value::Null)).collect()
}

async fn ask_of(user: &str) -> laravel::Result<Option<String>> {
    Ok(db::query!("SELECT choice FROM game_night_votes WHERE user_id = {user} AND stage = 'ask'").select_as::<String>().await?.into_iter().next())
}

fn notice(r: &Value) -> (i64, i64, String) {
    (r["type"].as_i64().unwrap_or(0), r["data"]["flags"].as_i64().unwrap_or(0) & 64, r["data"]["content"].as_str().unwrap_or_default().to_owned())
}

#[test]
fn coming() {
    Harness::run("coming.test.json", options(), async |h| {
        for stage in ["off", "ask"] {
            for (button, said) in [("coming:0:c", "🏃 Told them you're on the way."), ("coming:15:c", "⏰ Told them: there by 21:15."), ("nottonight:c", "😴 Got it. Have a good night.")] {
                h.scenario(&format!("{stage} night, {button}: the one asked gets a private answer, the buttons come off"), async |s| {
                    set_up(stage).await?;
                    let r = tap(s, &format!("gn:{DAY}:{button}"), "c").await?;
                    // a new private message, never an update of the plain "coming?" message with the card
                    assert_eq!(r["type"], 4);
                    let flags = r["data"]["flags"].as_i64().unwrap_or(0);
                    assert_eq!(flags & 64, 64);
                    assert_eq!(flags & IS_V2, 0);
                    assert_eq!(r["data"]["content"], said);
                    s.settle().await.ok();
                    assert_eq!(clears(s), vec![json!({ "components": [] })]);
                    assert_eq!(ask_of("c").await?.as_deref(), Some(if button.starts_with("nottonight") { "no" } else { "yes" }));
                    Ok(())
                })
                .await;
            }
        }

        for button in ["coming:0:c", "coming:15:c", "nottonight:c"] {
            h.scenario(&format!("someone else taps {button}: \"that one's for\" them, and nothing changes"), async |s| {
                set_up("off").await?;
                let _ = gn(s).await; // the service is up
                let before = s.calls().iter().filter(|c| c.method == "POST").count();
                let r = tap(s, &format!("gn:{DAY}:{button}"), "a").await?;
                assert_eq!(notice(&r), (4, 64, "That one's for <@c> 🙂".to_owned()));
                s.settle().await.ok();
                assert!(clears(s).is_empty());
                assert_eq!(s.calls().iter().filter(|c| c.method == "POST").count(), before); // no public line
                assert_eq!(ask_of("a").await?, None);
                Ok(())
            })
            .await;
        }

        h.scenario("an older message (no name on its buttons) still knows who it asked", async |s| {
            set_up("off").await?;
            let r = tap(s, &format!("gn:{DAY}:nottonight"), "a").await?;
            assert_eq!(r["data"]["content"], "That one's for <@c> 🙂");
            assert_eq!(ask_of("a").await?, None);
            Ok(())
        })
        .await;

        h.scenario("a called-off night names no game; an open card names its usual one", async |s| {
            // WoW on recent nights: an open card assumes it
            for d in ["2026-11-01", "2026-11-03"] {
                let start = sec(&format!("{d}T19:00:00Z"));
                db::query!("INSERT INTO game_nights (day, stage, game, start_at, reminded) VALUES ({d}, 'set', 'World of Warcraft', {start}, true)").insert().await?;
            }
            let opened = sec("2026-11-06T15:00:00Z");
            db::query!("INSERT INTO game_nights (day, stage, message_id, stage_at) VALUES ({DAY}, 'off', 'card', {opened})").insert().await?;
            let t = sec("2026-11-06T19:00:00Z");
            let place = vec![("a".to_owned(), Some("lobby".to_owned())), ("b".to_owned(), Some("lobby".to_owned())), ("c".to_owned(), None)];
            s.service::<Presence>().await.snapshot(&[("a".to_owned(), Some("lobby".to_owned())), ("b".to_owned(), Some("lobby".to_owned()))]);
            for u in ["a", "b"] {
                db::query!("INSERT INTO voice_segments (user_id, channel_id, started_at, last_seen, open) VALUES ({u}, 'lobby', {t}, {t}, true)").insert().await?;
            }
            gn(s).await.early_birds(Some(&place), Some(t + 31)).await?;
            let off = s.calls().into_iter().find(|c| c.method == "POST" && c.body.as_ref().is_some_and(|b| b.to_string().contains("Coming?"))).expect("coming?");
            let body = off.body.unwrap_or(Value::Null);
            let content = body["content"].as_str().unwrap_or_default();
            assert!(content.starts_with("🎧 <@c>, ") && content.ends_with(" are in <#lobby>. Coming?"), "{content}");
            assert!(!content.contains("World of Warcraft"));
            let ids: Vec<Value> = body["components"].as_array().into_iter().flatten().flat_map(|r| r["components"].as_array().cloned().unwrap_or_default()).map(|b| b["custom_id"].clone()).collect();
            assert_eq!(ids, ["coming:0:c", "coming:15:c", "coming:30:c", "coming:60:c", "comingat:c", "nottonight:c"].iter().map(|a| json!(format!("gn:{DAY}:{a}"))).collect::<Vec<_>>());
            let key = format!("gn:called:{DAY}:c");
            let saved = app::settings::get(&key).await?.unwrap_or(Value::Null);
            assert_eq!(saved["two"], json!(["a", "b"]));
            Ok(())
        })
        .await;

        h.scenario("the two pick a game on the Lobby question: “coming?” now points at their room and names the game", async |s| {
            set_up("off").await?;
            let q = db::query!("INSERT INTO lobby_prompts (created_at, state, message_id, posted_at, current) VALUES (1, 'open', 'q', 1, true) RETURNING id")
                .insert_returning()
                .await?
                .expect("the question");
            let id: i32 = q.try_get("id")?;
            s.service::<Spontaneous>().await.answer(id, "a", "g", Some("World of Warcraft")).await.map_err(|e| laravel::Error::msg(e.js()))?;
            let room = db::query!("SELECT channel_id FROM rooms").select_as::<String>().await?.into_iter().next().unwrap_or_default();
            let edit = s.calls().into_iter().find(|c| c.method == "PATCH" && c.path == "/channels/gn/messages/coming").expect("the coming? edit").body.unwrap_or(Value::Null);
            let content = edit["content"].as_str().unwrap_or_default();
            assert!(content.starts_with("🎧 <@c>, "));
            assert!(content.ends_with(&format!(" are in <#{room}>. Coming?"))); // the room's name says the game
            assert!(edit.get("components").is_none()); // its buttons stay while it's unanswered
            Ok(())
        })
        .await;

        h.scenario("her own “Not tonight” shows on the called-off card as what she said", async |s| {
            set_up("off").await?;
            let eight = sec("2026-11-06T20:00:00Z").to_string();
            let stamp = now_iso();
            db::query!("INSERT INTO game_night_votes (day, stage, user_id, choice, voted_at) VALUES ({DAY}, 'time', 'a', {eight}, {stamp})").insert().await?;
            tap(s, &format!("gn:{DAY}:nottonight:c"), "c").await?;
            let card = gn(s).await.render_card(DAY, None, None).await?.to_string();
            assert!(card.contains("<@c> 😴 not tonight"));
            // and the card in the channel is redrawn with it
            s.settle().await.ok();
            let edits: Vec<_> = s.calls().into_iter().filter(|c| c.method == "PATCH" && c.path == "/channels/gn/messages/card").collect();
            assert!(edits.last().and_then(|c| c.body.as_ref()).is_some_and(|b| b.to_string().contains("<@c> 😴 not tonight")));
            Ok(())
        })
        .await;

        for (first, second) in [("nottonight:c", "nottonight:c"), ("coming:0:c", "coming:15:c"), ("coming:0:c", "nottonight:c")] {
            h.scenario(&format!("answered once means answered: {first} then {second} posts one line"), async |s| {
                set_up("off").await?;
                tap(s, &format!("gn:{DAY}:{first}"), "c").await?;
                let lines = || {
                    s.calls()
                        .into_iter()
                        .filter(|c| c.method == "POST" && c.path == "/channels/gn/messages")
                        .filter(|c| {
                            let t = c.body.as_ref().and_then(|b| b["content"].as_str()).unwrap_or_default().to_owned();
                            t.contains("is out tonight") || t.contains("on the way") || (t.contains(" in ") && t.contains(" min"))
                        })
                        .count()
                };
                assert_eq!(lines(), 1);
                let r = tap(s, &format!("gn:{DAY}:{second}"), "c").await?;
                assert_eq!(notice(&r), (4, 64, "You've already answered that one 🙂".to_owned()));
                assert_eq!(lines(), 1);
                assert_eq!(ask_of("c").await?.as_deref(), Some(if first.starts_with("nottonight") { "no" } else { "yes" }));
                Ok(())
            })
            .await;
        }

        h.scenario("“1 h” on an open card on hold is a full yes at that time: the hold ends and the card moves on", async |s| {
            let t = sec("2026-11-06T19:00:00Z");
            let (opened, paused) = (t - 3600, t + 3600);
            db::query!("INSERT INTO game_nights (day, stage, message_id, stage_at, maybes, paused_until) VALUES ({DAY}, 'ask', 'card', {opened}, 1, {paused})").insert().await?;
            let stamp = now_iso();
            db::query!(
                "INSERT INTO game_night_votes (day, stage, user_id, choice, voted_at) VALUES ({DAY}, 'ask', 'a', 'yes', {stamp}), ({DAY}, 'ask', 'b', 'yes', {stamp}), ({DAY}, 'ask', 'c', 'maybe', {stamp})"
            )
            .insert()
            .await?;
            let (any, called) = (format!("gn:any:{DAY}"), format!("gn:called:{DAY}:c"));
            db::query!(r#"INSERT INTO settings (key, value) VALUES ({any}, '["a","b"]'::jsonb)"#).insert().await?;
            let value = CALLED;
            db::query!("INSERT INTO settings (key, value) VALUES ({called}, {value}::jsonb)").insert().await?;
            s.service::<Presence>().await.snapshot(&[("a".to_owned(), Some("room".to_owned())), ("b".to_owned(), Some("room".to_owned()))]);
            let r = tap(s, &format!("gn:{DAY}:coming:60:c"), "c").await?;
            assert_eq!(notice(&r), (4, 64, "⏰ Told them: there by 22:00.".to_owned()));
            s.settle().await.ok();
            let n = night(DAY).await?;
            assert_eq!((n.stage.as_str(), n.paused_until), ("game", None)); // all three in: on to the game pick, no hold
            let ask = db::query!("SELECT choice FROM game_night_votes WHERE user_id = 'c' AND stage = 'ask'").select_as::<String>().await?;
            let time = db::query!("SELECT choice FROM game_night_votes WHERE user_id = 'c' AND stage = 'time'").select_as::<String>().await?;
            assert_eq!(ask, vec!["yes".to_owned()]);
            assert_eq!(time, vec![(t + 3600).to_string()]); // her time waits for the time step
            assert!(s.calls().iter().any(|c| c.method == "POST" && c.body.as_ref().is_some_and(|b| b["content"] == "⏰ <@c>: there by 22:00.")));
            Ok(())
        })
        .await;

        h.scenario("“Not tonight” on an open card calls the night off, no roast, nothing left waiting", async |s| {
            set_up("ask").await?;
            tap(s, &format!("gn:{DAY}:nottonight:c"), "c").await?;
            let n = night(DAY).await?;
            assert_eq!((n.stage.as_str(), n.note.as_deref(), n.roast.clone()), ("off", Some("😴 <@c> is out tonight."), None));
            Ok(())
        })
        .await;

        h.scenario("the two leave before the answer: “Coming?” turns to the past, its buttons gone", async |s| {
            set_up("ask").await?;
            let t = sec("2026-11-06T19:00:00Z");
            s.service::<Presence>().await.snapshot(&[]);
            let place = vec![("a".to_owned(), None), ("b".to_owned(), None), ("c".to_owned(), None)];
            gn(s).await.early_birds(Some(&place), Some(t)).await?;
            let edit = s.calls().into_iter().find(|c| c.method == "PATCH" && c.path == "/channels/gn/messages/coming").expect("the edit").body.unwrap_or(Value::Null);
            assert_eq!(edit["components"], json!([]));
            let content = edit["content"].as_str().unwrap_or_default();
            assert!(content.starts_with("🎧 <@c>, ") && content.contains(" were in <#") && content.ends_with("> until 21:00."), "{content}");
            Ok(())
        })
        .await;
    });
}
