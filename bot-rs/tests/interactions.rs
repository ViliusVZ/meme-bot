//! Port of `bot/test/interactions.test.ts`: taps and commands at the edges: who may tap what, what
//! a changed vote doesn't do, retired and half-filled buttons.

use app::interactions::Interactions;
use app::memes::{Incoming, Memes};
use app::polls::Polls;
use app::testing::{ClockMode, Harness, Options, Scenario, Stub};
use laravel::db;
use serde_json::{Value, json};

async fn tap(s: &Scenario, custom_id: &str, user: Value, kind: u8, extra: Value) -> Value {
    let ix: std::sync::Arc<Interactions> = s.service::<Interactions>().await.into();
    let mut data = json!({ "custom_id": custom_id });
    if let Value::Object(extra) = extra {
        data.as_object_mut().unwrap().extend(extra);
    }
    ix.handle(&json!({ "type": kind, "token": "tok", "member": { "user": user }, "message": { "id": "m1", "flags": 0 }, "data": data })).await.unwrap()
}

/// Every custom_id in a reply (buttons and selects, however deep).
fn custom_ids(v: &Value) -> Vec<String> {
    match v {
        Value::Object(o) => o.iter().flat_map(|(k, x)| if k == "custom_id" { x.as_str().map(str::to_owned).into_iter().collect() } else { custom_ids(x) }).collect(),
        Value::Array(a) => a.iter().flat_map(custom_ids).collect(),
        _ => Vec::new(),
    }
}

/// The custom_id of the button labelled `label`.
fn button_id(v: &Value, label: &str) -> Option<String> {
    match v {
        Value::Object(o) if o.get("label").and_then(Value::as_str) == Some(label) => o.get("custom_id").and_then(Value::as_str).map(str::to_owned),
        Value::Object(o) => o.values().find_map(|x| button_id(x, label)),
        Value::Array(a) => a.iter().find_map(|x| button_id(x, label)),
        _ => None,
    }
}

fn a() -> Value {
    json!({ "id": "a", "username": "a" })
}

#[test]
fn interactions() {
    let options = Options {
        tables: vec!["poll_votes", "polls", "votes", "memes", "users"],
        discord: Some(Stub { first_id: 30000, ..Stub::default() }),
        clock: ClockMode::At("2026-11-06T15:00:00Z"), // Friday 17:00 in Vilnius
        ..Options::default()
    };
    Harness::run("interactions.test.json", options, async |h| {
        h.scenario("a poll is the trio's: someone else's tap is turned away and counts for nothing", async |s| {
            let id = s.service::<Polls>().await.create("a", "Pizza?", "").await?;
            let r = tap(s, &format!("poll:{id}:0"), json!({ "id": "stranger", "username": "s" }), 3, json!({})).await;
            assert_eq!(r["data"]["content"], "This one's for the trio 😅");
            let votes = db::query!("SELECT * FROM poll_votes WHERE poll_id = {id}").select().await?;
            assert!(votes.is_empty());
            Ok(())
        })
        .await;

        h.scenario("changing a vote on the daily meme doesn't count as another day's vote", async |s| {
            let memes = s.service::<Memes>().await;
            let one = Incoming { id: Some("t3_s".into()), title: Some("S".into()), image: Some("i".into()), link: Some("l".into()), author: Some("a".into()), published: Some("2026-11-05T08:00:00Z".into()), rank: Some(1.0) };
            memes.ingest(&[one]).await?;
            memes.claim("t3_s", "daily", Some("2026-11-05"), None).await;
            tap(s, "v:t3_s:fire", json!({ "id": "b", "username": "b", "global_name": "Bee" }), 3, json!({})).await;
            // a changed vote, under a new display name
            tap(s, "v:t3_s:lol", json!({ "id": "b", "username": "b", "global_name": "Bee 2.0" }), 3, json!({})).await;
            let u = db::query!("SELECT streak, name FROM users WHERE user_id = 'b'").select_one().await?.unwrap();
            // the streak isn't touched by a changed vote
            assert_eq!((u.try_get::<i32>("streak")?, u.try_get::<String>("name")?), (1, "Bee".to_owned()));
            Ok(())
        })
        .await;

        h.scenario("the stats panel only goes back in time, and at most ten years", async |s| {
            let future = tap(s, "st:week:5", a(), 3, json!({})).await;
            assert!(future["data"].to_string().contains("This week ·"));
            let far = tap(s, "st:week:-9999", a(), 3, json!({})).await;
            assert!(far["data"].to_string().contains("st:week:-521:prev")); // ◀️ from -520
            // N1 (fixed 5 Dec, Node had it): no reply may carry one custom_id twice (Discord refuses
            // the whole message), on any tab at any offset; panels from before still use st:<kind>:<n>
            for kind in ["week", "month", "year", "all"] {
                for offset in -3..=0 {
                    for form in ["", ":prev", ":next"] {
                        let r = tap(s, &format!("st:{kind}:{offset}{form}"), a(), 3, json!({})).await;
                        assert_eq!(r["type"], 7, "st:{kind}:{offset}{form} updates the panel");
                        let ids = custom_ids(&r["data"]);
                        let mut unique = ids.clone();
                        unique.sort();
                        unique.dedup();
                        assert_eq!(ids.len(), unique.len(), "st:{kind}:{offset}{form}: duplicate custom_id in {ids:?}");
                    }
                }
            }
            // ◀️ three steps back, then ▶️ three steps forward, each time pressing the id the last reply gave
            let mut r = tap(s, "st:month:0", a(), 3, json!({})).await;
            for (label, want) in [("Earlier", -1), ("Earlier", -2), ("Earlier", -3), ("Later", -2), ("Later", -1), ("Later", 0)] {
                let id = button_id(&r["data"], label).expect("the arrow is there");
                assert!(id.ends_with(if label == "Earlier" { ":prev" } else { ":next" }), "{id}");
                r = tap(s, &id, a(), 3, json!({})).await;
                let back = button_id(&r["data"], "Earlier").expect("◀️");
                assert_eq!(back, format!("st:month:{}:prev", want - 1), "after {label}");
            }
            assert!(r["data"].to_string().contains("This month ·"));
            Ok(())
        })
        .await;

        h.scenario("a retired tiebreaker button says so", async |s| {
            let r = tap(s, "tb:2026-11-01:a", a(), 3, json!({})).await;
            assert_eq!(r["data"]["content"], "Tiebreakers are retired 🔁 A split means a re-vote now: pick again on the card.");
            Ok(())
        })
        .await;

        h.scenario("a game room form left blank asks for a name", async |s| {
            let r = tap(s, "room:other", a(), 5, json!({ "components": [{ "components": [{ "custom_id": "value", "value": "   " }] }] })).await;
            assert_eq!(r["data"]["content"], "Give the room a name 🙃");
            Ok(())
        })
        .await;
    });
}

/// Not a Node scenario: every `custom_id` pattern goes where `tapOf` sent it (INVENTORY §3.2),
/// retired ones included, and a pattern nobody handles answers as an older version's button.
#[test]
fn custom_ids_route_as_tap_of_did() {
    use app::interactions::{Interaction, Route, route_of};
    let route = |kind: u8, cid: &str| route_of(&serde_json::from_value::<Interaction>(json!({ "type": kind, "data": { "custom_id": cid, "name": "meme" } })).unwrap());
    let cases: &[(u8, &str, Route)] = &[
        (3, "v:t3_x:fire", Route::Tap("v")),
        (3, "joke:12:lol", Route::Tap("joke")),
        (3, "joke:12:meh", Route::Older),
        (3, "joke:x1:lol", Route::Older),
        (3, "gn:2026-11-03:time:1793736000", Route::Tap("gn")),
        (5, "gn:2026-11-03:suggest", Route::Tap("gn")),
        (3, "hub:play", Route::Tap("hub")),
        (3, "snz:week", Route::Tap("snz")),
        (3, "st:week:0", Route::Tap("st")),
        (3, "late:2026-11-03:a:5", Route::Tap("late")),
        (3, "lob:7:g:WoW", Route::Tap("lob")),
        (3, "room:other", Route::Tap("room:form")),
        (5, "room:other", Route::Tap("room")),
        (3, "room:open", Route::Tap("room")),
        (5, "room:open", Route::Older),
        (3, "plan:2026-11-04", Route::Tap("plan")),
        (3, "games:add", Route::Tap("games")),
        (5, "games:add", Route::Tap("games")),
        (3, "tb:2026-11-01:a", Route::Tap("tb")),
        (5, "tb:2026-11-01:a", Route::Older),
        (5, "poll:new", Route::Tap("poll:new")),
        (3, "poll:new", Route::Tap("poll")),
        (3, "poll:7:0", Route::Tap("poll")),
        (5, "hub:play", Route::Older),
        (3, "something:else", Route::Older),
        (2, "", Route::Command(Some("meme".into()))),
    ];
    for (kind, cid, want) in cases {
        assert_eq!(&route(*kind, cid), want, "{kind} {cid}");
    }
}
