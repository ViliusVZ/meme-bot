//! Port of `bot/test/streaks.test.ts` (WP5). 🐌 Late answerers (streaks.rs): late cards counted in
//! a row and over the window, the stand-in for cards from before the bot kept track (production's
//! real history), the tier an extra roast comes from, one slip getting the plain reminder, and a
//! broken streak said once on the next card.

use app::gamenight::GameNight;
use app::roasts::{K, L, V};
use app::streaks::{Card, Standing, Tier, broken_streak, late_on, late_pools, standing_of, tier_for};
use app::testing::{Call, ClockMode, Harness, Options, Scenario, Stub, lobby_only, no_voice_state};
use laravel::db;
use regex::Regex;
use serde_json::{Value, json};

/// A pattern of the test's own (it compiles).
fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a valid pattern")
}

fn posts(s: &Scenario) -> Vec<Call> {
    s.calls().into_iter().filter(|c| c.method == "POST" && c.path == "/channels/gn/messages").collect()
}

fn body(c: &Call) -> Value {
    c.body.clone().unwrap_or(Value::Null)
}

async fn gn(s: &Scenario) -> GameNight {
    (*s.service::<GameNight>().await).clone()
}

/// A tracked card (from TRACKED_FROM on): who was chased on it.
fn card(day: &str, chased: &[&str], ghost: Option<&str>) -> Card {
    Card {
        day: day.to_owned(),
        started_by: None,
        roast: ghost.map(|g| json!({ "who": { g: "ghost" }, "stage": "ask" })),
        chased: chased.iter().map(|c| (*c).to_owned()).collect(),
        votes: Vec::new(),
        posted: 0,
    }
}

fn st(streak: usize, late: usize, of: usize) -> Standing {
    Standing { streak, late, of }
}

/// Production's game nights 2026-11-08 to 11-14, as they are (before the bot kept track).
async fn production() -> laravel::Result<()> {
    let nights: [(&str, &str, bool, i32, Option<Value>); 7] = [
        ("2026-11-08", "off", false, 1, Some(json!({ "who": { L: "ghost" }, "stage": "ask" }))),
        ("2026-11-09", "set", true, 0, None),
        ("2026-11-10", "off", false, 0, Some(json!({ "who": { L: "no" }, "stage": "ask" }))),
        ("2026-11-11", "off", false, 0, Some(json!({ "who": { K: "no", V: "no" }, "stage": "ask" }))),
        ("2026-11-12", "set", true, 0, None),
        ("2026-11-13", "off", false, 0, Some(json!({ "who": { K: "no", L: "no" }, "stage": "ask" }))),
        ("2026-11-14", "set", true, 1, None),
    ];
    for (day, stage, reminded, maybes, roast) in nights {
        let roast = roast.map(|r| r.to_string());
        db::query!("INSERT INTO game_nights (day, stage, reminded, maybes, roast) VALUES ({day}, {stage}, {reminded}, {maybes}, {roast}::jsonb)").insert().await?;
    }
    let votes: &[(&str, &str, &str, &str, &str)] = &[
        ("2026-11-08", "ask", K, "yes", "2026-11-08T14:56:11.368Z"),
        ("2026-11-08", "ask", V, "maybe", "2026-11-08T17:19:42.500Z"),
        ("2026-11-09", "ask", V, "yes", "2026-11-09T15:00:14.909Z"),
        ("2026-11-09", "ask", K, "yes", "2026-11-09T15:09:17.573Z"),
        ("2026-11-09", "ask", L, "yes", "2026-11-09T16:00:07.791Z"),
        ("2026-11-09", "game", V, "World of Warcraft", "2026-11-09T16:00:22.524Z"),
        ("2026-11-09", "game", L, "World of Warcraft", "2026-11-09T16:00:23.972Z"),
        ("2026-11-09", "game", K, "World of Warcraft", "2026-11-09T16:00:25.619Z"),
        ("2026-11-09", "time", V, "1794243600", "2026-11-09T16:00:33.787Z"),
        ("2026-11-09", "time", K, "1794247200", "2026-11-09T16:00:35.223Z"),
        ("2026-11-09", "time", L, "1794249000", "2026-11-09T16:00:37.483Z"),
        ("2026-11-10", "ask", K, "yes", "2026-11-10T15:00:18.773Z"),
        ("2026-11-10", "ask", V, "yes", "2026-11-10T15:37:03.620Z"),
        ("2026-11-10", "ask", L, "no", "2026-11-10T15:37:26.457Z"),
        ("2026-11-11", "ask", V, "no", "2026-11-11T15:01:05.075Z"),
        ("2026-11-11", "ask", L, "yes", "2026-11-11T15:59:25.026Z"),
        ("2026-11-11", "ask", K, "no", "2026-11-11T16:00:34.197Z"),
        ("2026-11-12", "ask", V, "yes", "2026-11-12T15:00:16.224Z"),
        ("2026-11-12", "ask", K, "yes", "2026-11-12T15:00:54.903Z"),
        ("2026-11-12", "ask", L, "yes", "2026-11-12T15:42:33.004Z"),
        ("2026-11-12", "game", L, "World of Warcraft", "2026-11-12T15:42:36.976Z"),
        ("2026-11-12", "game", V, "World of Warcraft", "2026-11-12T15:45:22.108Z"),
        ("2026-11-12", "game", K, "World of Warcraft", "2026-11-12T16:13:32.065Z"),
        ("2026-11-12", "time", K, "1794502800", "2026-11-12T16:13:45.401Z"),
        ("2026-11-12", "time", V, "1794502800", "2026-11-12T16:13:52.288Z"),
        ("2026-11-12", "time", L, "1794501000", "2026-11-12T16:14:43.555Z"),
        ("2026-11-13", "ask", V, "yes", "2026-11-13T15:00:07.773Z"),
        ("2026-11-13", "ask", K, "no", "2026-11-13T15:00:22.537Z"),
        ("2026-11-13", "ask", L, "no", "2026-11-13T15:31:12.999Z"),
        ("2026-11-14", "ask", K, "yes", "2026-11-14T12:00:14.344Z"),
        ("2026-11-14", "ask", V, "yes", "2026-11-14T13:00:16.409Z"),
        ("2026-11-14", "ask", L, "yes", "2026-11-14T17:03:59.955Z"),
        ("2026-11-14", "game", L, "World of Warcraft", "2026-11-14T17:04:03.959Z"),
        ("2026-11-14", "game", V, "World of Warcraft", "2026-11-14T17:04:07.181Z"),
        ("2026-11-14", "game", K, "World of Warcraft", "2026-11-14T17:04:08.944Z"),
        ("2026-11-14", "time", L, "1794679200", "2026-11-14T17:04:12.850Z"),
        ("2026-11-14", "time", V, "1794676500", "2026-11-14T17:04:22.165Z"),
        ("2026-11-14", "time", K, "1794676200", "2026-11-14T17:04:51.448Z"),
    ];
    for &(day, stage, user, choice, voted_at) in votes {
        db::query!("INSERT INTO game_night_votes (day, stage, user_id, choice, voted_at) VALUES ({day}, {stage}, {user}, {choice}, {voted_at})").insert().await?;
    }
    Ok(())
}

/// Finished cards on these days with whoever was chased.
async fn history(days: &[(&str, &[&str])]) -> laravel::Result<()> {
    for &(day, _) in days {
        db::query!("INSERT INTO game_nights (day, stage, reminded) VALUES ({day}, 'off', false)").insert().await?;
    }
    for &(day, who) in days {
        for &user in who {
            db::query!("INSERT INTO chases (day, user_id, at) VALUES ({day}, {user}, 0)").insert().await?;
        }
    }
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn streaks() {
    let players: &'static str = Box::leak([V, K, L].join(",").into_boxed_str());
    let options = Options {
        tables: vec!["chases", "streak_breaks", "game_night_votes", "game_nights", "roast_bags"],
        discord: Some(Stub { first_id: 5000, routes: vec![no_voice_state(), lobby_only()], ..Stub::default() }),
        env: vec![("PLAYERS", players)],
        clock: ClockMode::At("2026-11-23T16:30:00Z"), // Monday 18:30 in Vilnius
        ..Options::default()
    };
    Harness::run("streaks.test.json", options, async |h| {
        h.scenario("🎧 showing up is answering on time unless the bot reminded you first (20 Nov)", async |_| {
            // a night started because everyone showed up: locked in, no roast; only who was chased counts as late
            let showed = card("2026-11-19", &[], None);
            assert!(!late_on(&showed, V)); // showed up, never reminded: on time
            assert!(late_on(&card("2026-11-19", &[L], None), L)); // reminded first, then showed up: late
            assert!(late_on(&card("2026-11-19", &[], Some(K)), K)); // never answered, never showed up: late
            // and on time breaks a streak like any on-time answer
            assert_eq!(broken_streak(&[showed, card("2026-11-18", &[V], None), card("2026-11-17", &[V], None)], V), 2);
            Ok(())
        })
        .await;

        h.scenario("the streak is late cards in a row, the window the late ones among the last 14; a reminder counts its own card", async |_| {
            // newest first: late, late, late (a 👻, never chased), on time, late, late, on time, on time, late, then on time
            let late = [1, 1, 0, 0, 1, 1, 0, 0, 1, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1];
            let cards: Vec<Card> = late.iter().enumerate().map(|(i, l)| card(&format!("2026-12-{:02}", 31 - i), if *l == 1 { &[V] } else { &[] }, (i == 2).then_some(V))).collect();
            assert_eq!(standing_of(&cards, V, false), st(3, 6, 14));
            assert_eq!(standing_of(&cards, V, true), st(4, 7, 14));
            assert_eq!(standing_of(&cards, K, true), st(1, 1, 14));
            assert_eq!(standing_of(&[], K, true), st(1, 1, 1));
            Ok(())
        })
        .await;

        h.scenario("the tier: 2–3, 4–6, 7+ in a row, or late at least every other time; one slip gets nothing", async |_| {
            let tier = |streak, late, of| tier_for(st(streak, late, of));
            assert_eq!([tier(1, 1, 14), tier(1, 1, 1), tier(1, 6, 14), tier(1, 2, 5)], [None; 4]);
            assert_eq!([tier(1, 7, 14), tier(1, 3, 6)], [Some(Tier::Habit); 2]);
            assert_eq!(
                [tier(2, 2, 14), tier(3, 3, 3), tier(4, 4, 14), tier(6, 9, 14), tier(7, 7, 14), tier(15, 14, 14)],
                [Some(Tier::Two), Some(Tier::Two), Some(Tier::Four), Some(Tier::Four), Some(Tier::Seven), Some(Tier::Seven)]
            );
            // every line names them and carries their numbers
            let numbers = re(r"\{(n|nth|late)\}");
            let bad: Vec<&str> = late_pools().into_iter().flat_map(|(_, lines)| lines).filter(|l| !numbers.is_match(l) || !l.contains("{who}")).collect();
            assert!(bad.is_empty(), "{bad:?}");
            Ok(())
        })
        .await;

        h.scenario("the backfill: before tracking, a 👻 or a vote over an hour after its step opened is late (production's real week)", async |s| {
            production().await?;
            // 11-08: Koral answered at 16:56 (card at 14:00), Ieva a 👻, Vithis's 🤔 isn't timed · 11-09: Ieva
            // 1 h 0 min 7 s after the card · 11-11: Koral 1 h 0 min 34 s (Ieva's 59 min is on time) · 11-14:
            // Vithis 1 h 0 min 16 s, Ieva 5 h after. The game and time votes were all quick.
            let mut got = gn(s).await.streaks().standings("2026-11-15").await?;
            got.sort_by(|a, b| a.0.cmp(&b.0));
            let mut want = vec![(V.to_owned(), st(1, 1, 7)), (K.to_owned(), st(0, 2, 7)), (L.to_owned(), st(1, 3, 7))];
            want.sort_by(|a, b| a.0.cmp(&b.0));
            assert_eq!(got, want);
            Ok(())
        })
        .await;

        h.scenario("a reminder roasts the repeat offender extra (first reminder of the card only); one slip gets the plain one, pings unchanged", async |s| {
            history(&[("2026-11-21", &[L]), ("2026-11-22", &[L])]).await?;
            let stage_at = app::clock::parse_ms("2026-11-23T15:00:00Z") / 1000;
            db::query!("INSERT INTO game_nights (day, stage, reminded, message_id, stage_at) VALUES ('2026-11-23', 'ask', false, 'card', {stage_at})").insert().await?;
            db::query!("INSERT INTO game_night_votes (day, stage, user_id, choice, voted_at) VALUES ('2026-11-23', 'ask', {K}, 'yes', '2026-11-23T15:01:00Z')").insert().await?;
            gn(s).await.maintain().await?; // 18:30: Vithis (on time both times before) and Ieva (late both) still haven't answered
            let nudge = body(&posts(s)[0]);
            let text = nudge["content"].as_str().unwrap_or("").to_owned();
            let mut lines = text.split('\n');
            let ping = lines.next().unwrap_or("");
            let extra: Vec<&str> = lines.collect();
            assert_eq!(ping, format!("<@{V}> <@{L}> ⏳ still waiting on you: are you in tonight? ⬆️"));
            assert_eq!(extra.len(), 1, "{text}"); // Ieva's third card running; nothing for Vithis
            assert!(extra[0].starts_with("> "));
            assert!(extra[0].contains(&format!("<@{L}>")));
            assert!(!extra[0].contains(&format!("<@{V}>")));
            let bare = re(r"<@\d+>").replace_all(extra[0], "").into_owned();
            assert!(re(r"third|\b3\b").is_match(&bare), "{bare}");
            assert_eq!(nudge["allowed_mentions"], json!({ "users": [V, L] }));
            let mut chased = db::query!("SELECT user_id FROM chases WHERE day = '2026-11-23'").select_as::<String>().await?;
            chased.sort();
            let mut want = vec![V.to_owned(), L.to_owned()];
            want.sort();
            assert_eq!(chased, want);
            // the last call on the same card: the plain one
            s.set_time("2026-11-23T17:31:00Z").await;
            gn(s).await.maintain().await?;
            let last = body(posts(s).last().expect("the last call"))["content"].as_str().unwrap_or("").to_owned();
            assert!(re(r"^<@\d+> <@\d+> ⏳ Last call: 29 min").is_match(&last), "{last}");
            assert!(!last.contains('\n'));
            Ok(())
        })
        .await;

        h.scenario("answering on time ends the streak: the next card says so once", async |s| {
            // Ieva late on 11-20 and 11-21, on time on 11-22
            history(&[("2026-11-20", &[L]), ("2026-11-21", &[L]), ("2026-11-22", &[])]).await?;
            let g = gn(s).await;
            g.start_night(None, true, Some("2026-11-23")).await?;
            let posted = body(&posts(s)[0]).to_string();
            let broke: Vec<String> = re(r#"-# 🏅 [^"]*"#).find_iter(&posted).map(|m| m.as_str().to_owned()).collect();
            assert_eq!(broke.len(), 1, "{posted}"); // Ieva's only
            assert!(broke[0].contains(&format!("<@{L}>")));
            let bare = re(r"<@\d+>").replace_all(&broke[0], "").into_owned();
            assert!(re(r"\b2\b").is_match(&bare), "{bare}"); // the streak that ended
            // re-rendered, the card still says it; a card planned for later doesn't say it again
            assert!(g.render_card("2026-11-23", None, None).await?.to_string().contains("🏅"));
            g.start_night(None, true, Some("2026-11-25")).await?;
            assert!(!body(&posts(s)[1]).to_string().contains("🏅"));
            #[derive(Debug, PartialEq, Eq, db::FromRow)]
            struct B {
                user_id: Option<String>,
                broken_on: Option<String>,
                card_day: String,
                streak: i32,
            }
            let rows = db::query!("SELECT user_id, broken_on, card_day, streak FROM streak_breaks").select_as::<B>().await?;
            assert_eq!(rows, [B { user_id: Some(L.to_owned()), broken_on: Some("2026-11-22".to_owned()), card_day: "2026-11-23".to_owned(), streak: 2 }]);
            Ok(())
        })
        .await;
    });
}
