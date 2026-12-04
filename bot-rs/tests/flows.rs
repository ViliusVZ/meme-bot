//! Port of `bot/test/flows.test.ts`: end-to-end flows against a real Postgres. WP4's part: rooms
//! (one per game when two open at once, archived after 15 empty minutes, brought back for the next
//! night) and the game list. WP3's part: polls (secret until all voted, take-backs, splits, private
//! copies following the poll), the daily meme and votes, and the meme call-outs' shared bag. The
//! rest is game night (WP5).

use std::collections::BTreeSet;
use std::sync::Arc;

use app::alerts::Problem;
use app::clock::Clock;
use app::interactions::Interactions;
use app::memes::{Incoming, MemePosts, Memes, VoteResult};
use app::polls::Polls;
use app::roasts::Roasts;
use app::games::Games;
use app::presence::Presence;
use app::testing::{ClockMode, Harness, Options, Stub, channel_exists, lobby_only, no_voice_state};
use app::voice::{OpenOptions, Voice};
use laravel::db;

const DAY: &str = "2026-11-06";

const WP5: &str = "WP5: game night";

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
