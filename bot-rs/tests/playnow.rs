//! Port of `bot/test/playnow.test.ts` (WP5). ⚡ Play now: today's time card has a quick row (Now ·
//! In 15 min · In 30 min · In 1 h), a quick tap is an ordinary pick worked out at the tap, and
//! everyone on picks that are now or past starts the night on the spot (pinging only who isn't in
//! voice). A locked-in night starts early when all three tap ⚡ Ready now. Real Postgres, Discord
//! stubbed, the clock frozen and moved by hand.

use app::gamenight::{Night, Outcome};
use app::presence::Presence;
use app::testing::{Call, ClockMode, Harness, Options, Scenario, Stub, channel_exists, lobby_only, no_voice_state};
use laravel::db;
use serde_json::{Value, json};

mod gamenight_support;

use gamenight_support::{act_on, gn};

const DAY: &str = "2026-11-06";

/// A Vilnius wall time that day, as unix seconds.
fn at(local: &str) -> i64 {
    app::clock::parse_ms(&format!("{DAY}T{local}+02:00")) / 1000
}

/// A tap, its slow side effects (the start) waited for, as the admin vote route does.
async fn act(s: &Scenario, user: &str, action: &str, value: Option<&str>) -> laravel::Result<Outcome> {
    act_on(s, DAY, user, action, value).await
}

async fn night() -> laravel::Result<Night> {
    gamenight_support::night(DAY).await
}

async fn card(s: &Scenario, viewer: Option<&str>, day: &str) -> laravel::Result<String> {
    Ok(gn(s).await.render_card(day, viewer, None).await?.to_string())
}

async fn my_pick(user: &str) -> laravel::Result<Option<i64>> {
    let r = db::query!("SELECT choice FROM game_night_votes WHERE day = {DAY} AND stage = 'time' AND user_id = {user}").select_as::<String>().await?;
    Ok(r.first().map(|c| c.parse::<f64>().map_or(0, |x| x as i64)))
}

async fn room_id() -> laravel::Result<String> {
    Ok(db::query!("SELECT channel_id FROM rooms").select_as::<String>().await?.into_iter().next().unwrap_or_default())
}

fn gn_posts(s: &Scenario) -> Vec<Call> {
    s.calls().into_iter().filter(|c| c.method == "POST" && c.path == "/channels/gn/messages").collect()
}

fn body(c: &Call) -> Value {
    c.body.clone().unwrap_or(Value::Null)
}

fn contents(s: &Scenario) -> Vec<String> {
    gn_posts(s).iter().map(|c| body(c)["content"].as_str().unwrap_or("").to_owned()).collect()
}

async fn now(s: &Scenario, local: &str) {
    s.set_time(&app::clock::iso(at(local) * 1000)).await;
}

/// Today's night, R.E.P.O. picked, waiting on start times (the card went up an hour ago).
async fn time_stage(day: &str) -> laravel::Result<()> {
    let stage_at = at("17:05:00");
    db::query!("INSERT INTO game_nights (day, stage, game, message_id, stage_at) VALUES ({day}, 'time', 'R.E.P.O.', 'card', {stage_at})").insert().await?;
    Ok(())
}

/// Who's in which voice channel (the gateway's snapshot).
async fn voice(s: &Scenario, wh: &[(&str, &str)]) {
    let states: Vec<(String, Option<String>)> = wh.iter().map(|(u, c)| ((*u).to_owned(), Some((*c).to_owned()))).collect();
    s.service::<Presence>().await.snapshot(&states);
}

fn notice(r: &Outcome) -> &str {
    r.notice.as_deref().unwrap_or("")
}

/// Every component, nested ones too (Discord's limit of 40 counts them all).
fn count(c: &Value) -> usize {
    1 + c.get("components").and_then(Value::as_array).map_or(0, |cs| cs.iter().map(count).sum())
}

#[test]
#[allow(clippy::too_many_lines)]
fn playnow() {
    let options = Options {
        tables: vec!["panels", "game_night_votes", "night_attendance", "rooms", "game_nights", "games"],
        seed: Some("INSERT INTO games (name, emoji, added_at) VALUES ('R.E.P.O.', '📦', '2026-11-03')"),
        discord: Some(Stub { first_id: 5000, routes: vec![no_voice_state(), lobby_only(), channel_exists()], ..Stub::default() }),
        clock: ClockMode::At("2026-11-06T16:05:00Z"), // Friday 18:05 in Vilnius
        ..Options::default()
    };
    Harness::run("playnow.test.json", options, async |h| {
        h.scenario("everyone taps ⚡ Now: it starts at once, the Lobby is moved in, and only who isn't in voice is pinged", async |s| {
            time_stage(DAY).await?;
            voice(s, &[("a", "lobby"), ("b", "lobby")]).await;
            act(s, "a", "soon", Some("0")).await?;
            act(s, "b", "soon", Some("0")).await?;
            assert_eq!(night().await?.stage, "time"); // waiting on c
            now(s, "18:05:20").await;
            act(s, "c", "soon", Some("0")).await?;
            let n = night().await?;
            assert_eq!((n.stage.as_str(), n.start_at, n.reminded), ("set", Some(at("18:05:20")), true));
            let room = room_id().await?;
            let moves: Vec<(String, Value)> = s
                .calls()
                .into_iter()
                .filter(|c| c.method == "PATCH" && c.path.starts_with("/guilds/guild/members/"))
                .map(|c| (c.path.rsplit('/').next().unwrap_or("").to_owned(), body(&c)["channel_id"].clone()))
                .collect();
            assert_eq!(moves, vec![("a".to_owned(), json!(room)), ("b".to_owned(), json!(room))]);
            // no "it's on at…" ping: just the start, for the one who isn't in voice
            assert_eq!(contents(s), vec![format!("⏰ <@c> 📦 **R.E.P.O.** starts now! <@a> and <@b> are already in → <#{room}>")]);
            assert_eq!(body(&gn_posts(s)[0])["allowed_mentions"], json!({ "parse": [] })); // c's own tap started it: named, not pinged (27 Nov)
            assert_eq!(s.calls().iter().filter(|c| c.method == "POST" && c.path.ends_with("/scheduled-events")).count(), 1); // the event, as on any night
            assert!(!card(s, None, DAY).await?.contains("Slowpoke")); // three taps seconds apart
            Ok(())
        })
        .await;

        // the room's "brought you over" note is WP6's (`Spontaneous::note`, silent until then): the
        // scenario is theirs; the fleeting row its note leaves (this file doesn't empty `fleeting`)
        // is stood in
        h.stand_in("everyone on ⚡ Now and all in voice: one silent line", "WP6: spontaneous play (the pulled-in note)", async |s| {
            let clock = s.service::<app::clock::Clock>().await;
            // its start on the spot: ten minutes' grace
            app::settings::put(&clock, &format!("gn:grace:{DAY}"), &json!({ "until": clock.now_sec() + 600 })).await?;
            let delete_at = clock.now_sec() + 2 * 60;
            db::query!("INSERT INTO fleeting (message_id, channel_id, delete_at) VALUES ('5009', '5002', {delete_at})").insert().await?;
            Ok(())
        })
        .await;

        h.scenario("mixed quick picks: rounded up to the next 5 minutes, and the night locks in at the latest", async |s| {
            time_stage(DAY).await?;
            now(s, "18:07:30").await;
            act(s, "a", "soon", Some("0")).await?;
            act(s, "b", "soon", Some("15")).await?;
            act(s, "c", "soon", Some("30")).await?;
            assert_eq!([my_pick("a").await?, my_pick("b").await?, my_pick("c").await?], [Some(at("18:07:30")), Some(at("18:25:00")), Some(at("18:40:00"))]);
            let n = night().await?;
            assert_eq!((n.stage.as_str(), n.start_at, n.reminded), ("set", Some(at("18:40:00")), false));
            // c's tap locked it: c isn't pinged about it
            let t = at("18:40:00");
            assert_eq!(contents(s), vec![format!("🎉 <@a> <@b> it's on! 📦 **R.E.P.O.** at <t:{t}:t> (<t:{t}:R>)")]);
            Ok(())
        })
        .await;

        h.scenario("one on a fixed slot and two on ⚡ Now: it starts at the slot", async |s| {
            time_stage(DAY).await?;
            act(s, "a", "time", Some(&at("20:00:00").to_string())).await?;
            act(s, "b", "soon", Some("0")).await?;
            act(s, "c", "soon", Some("0")).await?;
            let n = night().await?;
            assert_eq!((n.stage.as_str(), n.start_at, n.reminded), ("set", Some(at("20:00:00")), false));
            Ok(())
        })
        .await;

        h.scenario("changing your mind: another quick button replaces your pick; tapping your pick's button takes it back, also once it has passed", async |s| {
            time_stage(DAY).await?;
            act(s, "a", "soon", Some("0")).await?;
            assert_eq!(my_pick("a").await?, Some(at("18:05:00")));
            // a's own copy offers the pick as a button (highlighted), in its own row after the quick row
            let mine = card(s, Some("a"), DAY).await?;
            assert!(mine.contains(&format!("\"style\":3,\"label\":\"18:05\",\"custom_id\":\"gn:{DAY}:time:{}\"", at("18:05:00"))), "{mine}");
            act(s, "a", "soon", Some("60")).await?;
            assert_eq!(my_pick("a").await?, Some(at("19:05:00")));
            act(s, "a", "soon", Some("0")).await?;
            now(s, "18:15:00").await; // ten minutes on, the Now pick has passed: still a button, still one tap to take back
            assert!(card(s, Some("a"), DAY).await?.contains(&format!("gn:{DAY}:time:{}", at("18:05:00"))));
            act(s, "a", "time", Some(&at("18:05:00").to_string())).await?;
            assert_eq!(my_pick("a").await?, None);
            // a passed time nobody picked can't be picked
            assert!(notice(&act(s, "b", "time", Some(&at("18:10:00").to_string())).await?).contains("already passed"));
            Ok(())
        })
        .await;

        h.scenario("a ⚡ Now pick 40 minutes old when the last one taps: it starts now", async |s| {
            time_stage(DAY).await?;
            voice(s, &[]).await;
            act(s, "a", "soon", Some("0")).await?;
            now(s, "18:10:00").await;
            act(s, "b", "soon", Some("0")).await?;
            now(s, "18:45:00").await;
            act(s, "c", "soon", Some("0")).await?;
            let n = night().await?;
            assert_eq!((n.stage.as_str(), n.start_at, n.reminded), ("set", Some(at("18:45:00")), true));
            let room = room_id().await?;
            assert_eq!(contents(s), vec![format!("⏰ <@a> <@b> <@c> 📦 **R.E.P.O.** starts now! Room: <#{room}>")]);
            Ok(())
        })
        .await;

        h.scenario("the quick row is on today's time card only", async |s| {
            let later = "2026-11-08";
            time_stage(DAY).await?;
            time_stage(later).await?;
            let today = card(s, None, DAY).await?;
            for m in ["0", "15", "30", "60"] {
                assert!(today.contains(&format!("gn:{DAY}:soon:{m}")), "{today}");
            }
            assert!(today.contains("\"label\":\"Now\""));
            assert!(today.contains("\"label\":\"In 1 h\""));
            assert!(!card(s, None, later).await?.contains(":soon:"));
            assert!(notice(&act_on(s, later, "a", "soon", Some("0")).await?).contains("tonight's card"));
            // components: today's card stays within Discord's 40 (container, texts, rows and buttons)
            let parsed: Value = serde_json::from_str(&today)?;
            let n: usize = parsed["components"].as_array().map_or(0, |cs| cs.iter().map(count).sum());
            assert!(n <= 40, "{n}");
            Ok(())
        })
        .await;

        h.scenario("⚡ Ready now on a locked-in night: two aren't enough, a tap goes stale after 30 min, all three start it now", async |s| {
            let (start, stage_at) = (at("20:00:00"), at("17:30:00"));
            db::query!("INSERT INTO game_nights (day, stage, game, start_at, message_id, stage_at) VALUES ({DAY}, 'set', 'R.E.P.O.', {start}, 'card', {stage_at})").insert().await?;
            voice(s, &[]).await; // nobody in voice: only taps make anyone ready here (sitting in voice is its own test)
            assert!(card(s, None, DAY).await?.contains(&format!("gn:{DAY}:readynow")));
            act(s, "a", "readynow", None).await?;
            now(s, "18:10:00").await;
            assert!(notice(&act(s, "b", "readynow", None).await?).contains("When <@c> taps it too"));
            assert!(card(s, None, DAY).await?.contains("⚡ Ready now: <@a> <@b>"));
            assert!(!night().await?.reminded);
            // tap again: taken back
            act(s, "b", "readynow", None).await?;
            assert!(card(s, None, DAY).await?.contains("⚡ Ready now: <@a> ·"));
            now(s, "18:20:00").await;
            act(s, "b", "readynow", None).await?;
            // 18:40: a's tap is 35 minutes old, so c's makes two, not three
            now(s, "18:40:00").await;
            act(s, "c", "readynow", None).await?;
            assert!(!night().await?.reminded);
            assert!(card(s, None, DAY).await?.contains("⚡ Ready now: <@b> <@c>"));
            act(s, "a", "readynow", None).await?;
            let n = night().await?;
            assert_eq!((n.reminded, n.start_at), (true, Some(at("18:40:00"))));
            let room = room_id().await?;
            assert_eq!(contents(s), vec![format!("⏰ <@a> <@b> <@c> 📦 Everyone's ready, so **R.E.P.O.** is on now (was 20:00)! Room: <#{room}>")]);
            assert_eq!(body(&gn_posts(s)[0])["allowed_mentions"], json!({ "users": ["b", "c"] })); // a's tap started it
            // the 20:00 timer finds it started and moved: nothing more
            now(s, "20:00:00").await;
            let before = s.calls().len();
            gn(s).await.maintain().await?;
            assert!(!s.calls().iter().skip(before).any(|c| c.method == "POST"));
            Ok(())
        })
        .await;

        h.scenario("sitting in voice counts as ready; a ⚡ Ready tap then names only who's still missing", async |s| {
            let (start, stage_at) = (at("20:00:00"), at("17:30:00"));
            db::query!("INSERT INTO game_nights (day, stage, game, start_at, message_id, stage_at) VALUES ({DAY}, 'set', 'R.E.P.O.', {start}, 'card', {stage_at})").insert().await?;
            voice(s, &[("a", "lobby")]).await;
            assert!(notice(&act(s, "b", "readynow", None).await?).contains("When <@c> taps it too")); // a is in voice: ready
            voice(s, &[("a", "lobby"), ("c", "lobby")]).await;
            assert!(notice(&act(s, "b", "readynow", None).await?).contains("Taken back")); // b's own tap, taken back
            assert!(notice(&act(s, "b", "readynow", None).await?).contains("starting now"));
            Ok(())
        })
        .await;
    });
}
