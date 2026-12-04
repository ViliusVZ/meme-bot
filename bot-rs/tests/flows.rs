//! Port of `bot/test/flows.test.ts`: end-to-end flows against a real Postgres. WP4's part: rooms
//! (one per game when two open at once, archived after 15 empty minutes, brought back for the next
//! night) and the game list. The rest is game night (WP5) and memes/polls (WP3); scenario 30's
//! `users` and `recaps` rows (tables this file doesn't empty) are stood in for the games scenario.

use std::collections::BTreeSet;

use app::clock::Clock;
use app::games::Games;
use app::presence::Presence;
use app::testing::{ClockMode, Harness, Options, Stub, channel_exists, lobby_only, no_voice_state};
use app::voice::{OpenOptions, Voice};
use laravel::db;

const DAY: &str = "2026-11-06";

const WP5: &str = "WP5: game night";

#[test]
#[allow(clippy::too_many_lines)]
fn flows() {
    let options = Options {
        tables: vec!["panels", "game_night_votes", "night_attendance", "rooms", "game_nights", "chases", "poll_votes", "polls", "votes", "memes", "games", "roast_bags", "settings"],
        seed: Some("INSERT INTO games (name, emoji, added_at) VALUES ('R.E.P.O.', '📦', '2026-11-03'), ('Phasmophobia', '👻', '2026-11-03'), ('Palworld', '🐑', '2026-11-03')"),
        discord: Some(Stub { first_id: 1000, routes: vec![no_voice_state(), lobby_only(), channel_exists()], ..Stub::default() }),
        clock: ClockMode::At("2026-11-06T15:00:00Z"), // Friday 17:00 in Vilnius
        ..Options::default()
    };
    Harness::run("flows.test.json", options, async |h| {
        for name in [
            "17:00 posts one card per day, however many times it runs",
            "three people planning the same day at once: one card, and only whoever claimed it is in",
            "the whole night: secret answers → game → time → locked in → started on the dot",
            "a clash pings once, and never locks",
            "a three-way split reveals the picks and stays open for a re-vote; two agreeing settles it",
            "a split that never resolves: last call for everyone, then the night's off (nobody roasted)",
        ] {
            h.not_ported(name, WP5);
        }
        h.not_ported("polls: secret until everyone's voted, then most votes wins; your answer is highlighted on your copy", "WP3: polls");
        h.not_ported("polls: tapping your vote again takes it back; a split stays open until one answer leads", "WP3: polls");
        for name in [
            "reopen starts the day over; reset wipes it",
            "midnight closes an unfinished card; the roast waits for the morning",
            "a no stays secret until everyone's answered, then the night's off and the no-sayer is roasted",
            "3 h after voting opens: last call at 2.5 h, then non-voters (and no-sayers) are roasted",
            "🤔 a maybe holds it for 2 h once everyone's answered, then the unsure get an hour to answer",
            "🤔 a second maybe holds it 1 h more; then it's yes or no, and no answer gets you roasted",
            "🤔 a no beats a maybe, also during a hold; reopening starts the holds over",
            "🤔 a maybe who turns yes during the hold starts it right away; holds never end in the small hours",
            "game and time picks have the same deadline",
            "all three out: the bot sulks alone",
            "bailing with 🚪 gets you roasted, also after the night was locked in",
            "deadlines: never in the small hours, and planned days get until noon on the day",
            "reopening drops a roast still waiting for the morning",
            "roast lines rotate: no repeats until the pool is used up",
            "roast rotation is shared: a line used on one person doesn't come up for another in the same cycle",
            "roast rotation: a full cycle, then a fresh one that doesn't open with the last line",
            "roast rotation survives edits: stale queue entries (old indices, removed lines) are dropped",
            "every line is unique within its family (rotation goes by the text)",
        ] {
            h.not_ported(name, WP5);
        }
        h.not_ported("meme call-outs share one bag too", "WP3: meme-shame");
        h.not_ported("roast pools: personal lines join the right pools", WP5);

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

        h.not_ported("latecomers: pulled in from the Lobby once; a slip after 10 minutes otherwise", "WP5: late slips");
        h.stand_in("memes: one daily per day even when posted twice at once; votes toggle; streaks", "WP3: memes", async |_| {
            // its recap claim and A's vote streak (users and recaps aren't emptied here)
            db::query!("INSERT INTO recaps (period, posted_at) VALUES ('week:x', '2026-11-06T11:00:00.000Z')").insert().await?;
            db::query!("INSERT INTO users (user_id, name, streak, best_streak, last_vote_day) VALUES ('a', 'A', 1, 1, '2026-11-06')").insert().await?;
            Ok(())
        })
        .await;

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

        for name in [
            "all of us or none of us: a bail after the start calls the night off for everyone",
            "the card's 🚪 after the start does the same",
            "starting or planning by hand pings the other two; stage changes ping everyone",
            "your copy: your own leave-by is 'You', and starts that clash with it are greyed out",
        ] {
            h.not_ported(name, WP5);
        }
        h.not_ported("polls: one vote can't be closed into a decision", "WP3: polls");
        for name in [
            "⏰ running late before the start: we wait, so the start moves to the latest ETA (and back)",
            "⏰ after the start it's an ETA on your slip; said-late people who still don't show get a slip",
            "⏰ late only makes sense on a locked-in night",
            "weekends: the daily card goes out at 14:00 on Saturday and Sunday, 17:00 on weekdays",
            "😴 snooze: no automatic cards until it runs out; starting by hand still works; wake ends it early",
            "😴 a week, counted from the next card due",
            "a tap on an out-of-date copy says what changed; the card follows the start",
            "⏰ edge cases: a take-back after the planned time starts it now; late-sayers get the usual grace",
            "⏰ a start moved after the timer looked doesn't get claimed at the old time",
            "😴 during the poll hour, a card not posted yet still counts as today's",
            "private panels follow the card: one person's vote moves everyone's open panel on",
            "a tap on your own panel keeps its note when the panels sync",
            "panels past Discord's 15 minutes, or dismissed, are let go",
        ] {
            h.not_ported(name, WP5);
        }
        h.not_ported("private poll copies follow the poll too: once it's decided, everyone's copy shows the result", "WP3: polls");
        for name in [
            "😴 asked ahead: the last snoozed day sleeps, the day it runs out is back",
            "a nudge someone deleted by hand doesn't stop the next one",
            "start times stay secret until everyone has picked",
            "🏁 the leave-by box comes filled in with your current one",
            "⏰ a later start moves the Discord event, and its new end is remembered",
        ] {
            h.not_ported(name, WP5);
        }
    });
}
