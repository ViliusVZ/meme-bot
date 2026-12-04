//! Port of `bot/test/downtime.test.ts`: WoW Forever downtime alerts, against a real Postgres, with
//! Blizzard's launcher notice, the EU Forever forum's listing, its threads, the realm status page
//! and Discord stubbed (the harness's one outbound stub). The night it's built from: 2026-11-13,
//! maintenance 20:00–21:00 CET (19:00–20:00 UTC). The lines said aloud are WP8's (botvoice, lines).

use std::sync::{Arc, LazyLock, Mutex};

use app::background::Background;
use app::clock::{Clock, parse_ms};
use app::config::AppConfig;
use app::discord::{DiscordApi, IS_COMPONENTS_V2};
use app::downtime::{Downtime, FORUM, FORUM_LATEST, ForumTopic, Incident, LAUNCHER, REALMS, ReplayInput, Window, burst_of, is_downtime_notice, notice_window, quoted_notice, spoken_for};
use app::localtime::LocalTime;
use app::newscard::SILENT;
use app::outbound::Outbound;
use app::presence::Presence;
use app::testing::{Call, ClockMode, Harness, Options, Reply, Route, Scenario, Stub};
use laravel::db;
use serde_json::{Value, json};

const EN_GB: &str = "We will be performing maintenance beginning on Friday, 13 November, 20:00 (CET) and we expect the service to be available again at approximately 21:00 (CET). During this time the game will be unavailable for play.";
const EN_US: &str = "We will be performing maintenance beginning on Friday, November 13th, 11:00 AM (PST) and we expect the service to be available again at approximately 12:00 PM (PST). During this time the game will be unavailable for play.";
const WEDNESDAY: &str = "We will be performing maintenance beginning on Wednesday, 18 November, 03:00 (CET) and we expect the service to be available again at approximately 04:00 (CET). During this time the game will be unavailable for play.";
const QUOTE_POST: &str = "<p>Got this in game just now: <blockquote>we've discovered an urgent server crash that we need to fix with restarts. All realms will come down in 30 minutes and be back quickly</blockquote> on a friday night, really?</p>";
const STATUS: &str = "[server status](https://worldofwarcraft.blizzard.com/en-gb/game/status/eu)";

fn sec(iso: &str) -> i64 {
    parse_ms(iso) / 1000
}

fn extended() -> String {
    EN_GB.replace("21:00 (CET)", "21:30 (CET)")
}

fn topic(id: i64, title: &str, at: &str, posts_count: i64, slug: &str) -> ForumTopic {
    ForumTopic { id, title: title.into(), created_at: sec(at), posts_count, slug: slug.into(), text: None }
}

/// Tonight's real threads in the Forever forum (category 359).
fn tonight() -> Vec<ForumTopic> {
    vec![
        topic(101, "Maintenance 11am pst = 8pm gmt+1, on a friday", "2026-11-13T18:42:00Z", 12, "maintenance-11am-pst"),
        topic(102, "Maintenance on a friday night?", "2026-11-13T18:59:00Z", 30, "maintenance-on-a-friday-night"),
        topic(103, "Server down in EU prime time", "2026-11-13T19:04:00Z", 8, "server-down-in-eu-prime-time"),
        topic(104, "Server maintenance on EU server on friday night", "2026-11-13T19:05:00Z", 4, "server-maintenance-on-eu"),
        topic(105, "EU Server Maintenance to address Faction Balance", "2026-11-13T19:06:00Z", 3, "eu-server-maintenance"),
    ]
}

// ---------------------------------------------------------------- what the outside world answers, per test

enum Answer<T> {
    Ok(T),
    Status(u16),
}

struct World {
    notice: Answer<String>,
    topics: Vec<ForumTopic>,
    opening: Vec<(i64, String)>,
    realms: Answer<Vec<(String, bool)>>,
}

fn online() -> Vec<(String, bool)> {
    ["Normal", "PvP", "Roleplay", "Roleplay PvP"].iter().map(|n| ((*n).to_owned(), true)).collect()
}

fn pvp_down() -> Vec<(String, bool)> {
    online().into_iter().map(|(n, _)| (n.clone(), n != "PvP")).collect()
}

fn calm() -> World {
    World { notice: Answer::Ok(String::new()), topics: Vec::new(), opening: Vec::new(), realms: Answer::Ok(online()) }
}

static WORLD: LazyLock<Mutex<World>> = LazyLock::new(|| Mutex::new(calm()));

fn world() -> std::sync::MutexGuard<'static, World> {
    WORLD.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// `beforeEach`: nothing said, all realms up.
fn reset() {
    *world() = calm();
}

fn outside() -> Route {
    Arc::new(|c: &Call| {
        let w = world();
        if c.path == LAUNCHER {
            return Some(match &w.notice {
                Answer::Status(n) => Reply::text(*n, "nope"),
                Answer::Ok(text) => Reply::text(200, text),
            });
        }
        if c.path == FORUM_LATEST {
            let topics: Vec<Value> =
                w.topics.iter().map(|x| json!({ "id": x.id, "title": x.title, "created_at": app::clock::iso(x.created_at * 1000), "posts_count": x.posts_count, "slug": x.slug })).collect();
            return Some(Reply::json(json!({ "topic_list": { "topics": topics } })));
        }
        if let Some(id) = c.path.strip_prefix(&format!("{FORUM}/t/")).and_then(|r| r.strip_suffix(".json")).and_then(|n| n.parse::<i64>().ok()) {
            return Some(match w.opening.iter().find(|(i, _)| *i == id) {
                Some((_, cooked)) => Reply::json(json!({ "post_stream": { "posts": [{ "cooked": cooked }] } })),
                None => Reply::text(404, "no"),
            });
        }
        if c.path == REALMS {
            return Some(match &w.realms {
                Answer::Status(n) => Reply::text(*n, "no"),
                Answer::Ok(r) => Reply::json(json!({ "data": { "Realms": r.iter().map(|(name, online)| json!({ "name": name, "online": online })).collect::<Vec<_>>() } })),
            });
        }
        None
    })
}

fn options() -> Options {
    Options {
        tables: vec!["downtimes", "news_stories", "settings", "voice_clips"],
        discord: Some(Stub { first_id: 500, routes: vec![outside()], answer: None }),
        clock: ClockMode::At("2026-11-13T17:00:00Z"),
        env: vec![("NEWS_CHANNEL_ID", "news"), ("BOT_VOICE", "true")],
        ..Options::default()
    }
}

async fn poll(s: &Scenario, at: i64) -> laravel::Result<Value> {
    s.set_time(&app::clock::iso(at * 1000)).await;
    Ok(s.service::<Downtime>().await.poll(Some(at), true).await?.to_json())
}

fn posts(s: &Scenario) -> Vec<Call> {
    s.calls().into_iter().filter(|c| c.method == "POST" && c.path == "/channels/news/messages").collect()
}

fn edits(s: &Scenario) -> Vec<Call> {
    s.calls().into_iter().filter(|c| c.method == "PATCH" && c.path.starts_with("/channels/news/messages/")).collect()
}

fn text_of(c: &Call) -> String {
    let body = c.body.as_ref().expect("a body");
    body.pointer("/components/0/components/0/content").or_else(|| body.get("content")).and_then(Value::as_str).unwrap_or_default().to_owned()
}

fn head(c: &Call, n: usize) -> Vec<String> {
    text_of(c).split('\n').take(n).map(str::to_owned).collect()
}

fn replied(c: &Call) -> bool {
    c.body.as_ref().is_some_and(|b| b.get("message_reference").is_some())
}

/// The `downtimes` rows: key, state, closed_by, end_at, source.
async fn rows() -> laravel::Result<Vec<(String, String, Option<String>, Option<i64>, String)>> {
    let rows = db::query!("SELECT key, state, closed_by, end_at, source FROM downtimes").select().await?;
    rows.iter().map(|r| Ok((r.try_get("key")?, r.try_get("state")?, r.try_get("closed_by")?, r.try_get("end_at")?, r.try_get("source")?))).collect()
}

/// A Downtime with nothing in memory (a restart, or the other copy), its configuration changed.
async fn fresh(s: &Scenario, change: impl FnOnce(&mut AppConfig)) -> Downtime {
    let mut config: AppConfig = (*s.service::<AppConfig>().await).clone();
    change(&mut config);
    Downtime::new(
        config,
        (*s.service::<Clock>().await).clone(),
        s.service::<dyn Outbound>().await.into(),
        s.service::<dyn DiscordApi>().await.into(),
        s.service::<Background>().await.into(),
        s.service::<Presence>().await.into(),
        s.service::<LocalTime>().await.into(),
        None,
    )
}

async fn in_voice(s: &Scenario, states: &[(&str, &str)]) {
    let seats: Vec<(String, Option<String>)> = states.iter().map(|(u, c)| ((*u).to_owned(), Some((*c).to_owned()))).collect();
    s.service::<Presence>().await.snapshot(&seats);
}

#[test]
fn downtime() {
    let (s_, e_) = (sec("2026-11-13T19:00:00Z"), sec("2026-11-13T20:00:00Z"));
    Harness::run("downtime.test.json", options(), async |h| {
        // ---------------------------------------------------------------- the rules
        h.scenario("tonight's launcher notice, en-gb and en-us, reads as 19:00–20:00 UTC; other shapes too", async |_| {
            reset();
            let now = sec("2026-11-13T17:00:00Z");
            let w = |start: i64, end: i64| Some(Window { start, end: Some(end) });
            assert_eq!(notice_window(EN_GB, now), w(s_, e_));
            assert_eq!(notice_window(EN_US, now), w(s_, e_));
            // summer time, an end with its own date, a December notice read in December for January
            assert_eq!(notice_window("Maintenance on 2 July, 06:00 (CEST) until 3 July, 01:00 (CEST).", sec("2026-06-30T12:00:00Z")), w(sec("2026-07-02T04:00:00Z"), sec("2026-07-02T23:00:00Z")));
            assert_eq!(notice_window("Maintenance beginning on 2 January, 07:00 (CET) until 09:00 (CET).", sec("2026-12-30T12:00:00Z")), w(sec("2027-01-02T06:00:00Z"), sec("2027-01-02T08:00:00Z")));
            // an end past midnight without its own date is the next day's
            assert_eq!(notice_window("Starting 13 November, 23:00 (CET), back at approximately 01:00 (CET).", now), w(sec("2026-11-13T22:00:00Z"), sec("2026-11-14T00:00:00Z")));
            // no time with a zone: no window
            assert_eq!(notice_window("We are investigating connection issues.", now), None);
            assert_eq!(notice_window("Rolling restarts at 20:00 tonight.", now), None);
            Ok(())
        })
        .await;

        h.scenario("the players' burst: tonight's five threads fire by 19:05, not before; one grumble, two threads or threads spread over hours never do", async |_| {
            let up_to = |iso: &str| tonight().into_iter().filter(|x| x.created_at <= sec(iso)).collect::<Vec<_>>();
            assert_eq!(burst_of(&up_to("2026-11-13T19:04:30Z"), sec("2026-11-13T19:04:30Z")), None);
            let b = burst_of(&up_to("2026-11-13T19:05:00Z"), sec("2026-11-13T19:05:00Z")).expect("a burst");
            assert_eq!((b.count, b.first, b.busiest.id), (3, sec("2026-11-13T18:59:00Z"), 102));
            assert_eq!(burst_of(&tonight(), sec("2026-11-13T19:10:00Z")).map(|b| b.count), Some(4));
            // two hours on, it's over
            assert_eq!(burst_of(&tonight(), sec("2026-11-13T21:10:00Z")), None);
            let quiet = |titles: &[&str], minutes_apart: i64| -> Vec<ForumTopic> {
                titles
                    .iter()
                    .enumerate()
                    .map(|(i, t)| ForumTopic { id: i as i64 + 1, title: (*t).into(), created_at: sec("2026-11-13T19:00:00Z") + i as i64 * minutes_apart * 60, posts_count: 1, slug: "x".into(), text: None })
                    .collect()
            };
            let at = sec("2026-11-13T19:30:00Z");
            assert_eq!(burst_of(&quiet(&["So much lag tonight", "Forced to level as Shadow Priest", "Lag in Orgrimmar again"], 2), at), None);
            assert_eq!(burst_of(&quiet(&["Disconnected again", "Forced to level as Shadow Priest"], 1), at), None);
            assert_eq!(burst_of(&quiet(&["Maintenance on Tuesday?", "Maintenance length", "Why maintenance at all"], 40), sec("2026-11-13T20:30:00Z")), None);
            for t in ["Servers down?", "server crashed", "Can't log in", "Login issues EU", "Downtime again", "Rolling restarts"] {
                assert_eq!(burst_of(&quiet(&[t, t, t], 1), at).map(|b| b.count), Some(3), "{t}");
            }
            Ok(())
        })
        .await;

        h.scenario("the in-game notice players quote; Blizzard's titles that are downtime notices", async |_| {
            assert_eq!(
                quoted_notice("Got this in game just now: we've discovered an urgent server crash that we need to fix with restarts. All realms will come down in 30 minutes and be back quickly. on a friday night").as_deref(),
                Some("we've discovered an urgent server crash that we need to fix with restarts. All realms will come down in 30 minutes and be back quickly.")
            );
            assert_eq!(quoted_notice("lag is terrible, servers are bad"), None);
            assert!(is_downtime_notice("Scheduled Maintenance - 17 November"));
            assert!(is_downtime_notice("Realm Restarts Tonight"));
            assert!(!is_downtime_notice("PvP Faction Balance Updates - 11 November"));
            Ok(())
        })
        .await;

        // ---------------------------------------------------------------- the card
        h.scenario("the launcher's notice: one card that pings the three of us, edited as it changes (running, extended, back), never posted twice, a restart included", async |s| {
            reset();
            world().notice = Answer::Ok(EN_GB.into());
            poll(s, sec("2026-11-13T17:00:00Z")).await?;
            assert_eq!(posts(s).len(), 1);
            let card = posts(s)[0].body.clone().unwrap();
            assert_eq!(card["flags"], json!(IS_COMPONENTS_V2));
            assert_eq!(card["allowed_mentions"], json!({ "parse": [], "users": ["a", "b", "c"] }));
            assert_eq!(
                text_of(&posts(s)[0]),
                [
                    "### 🛠️ WoW Forever: servers down for maintenance".to_owned(),
                    format!("**When** (your time) <t:{s_}:F> (<t:{s_}:R>) until about <t:{e_}:t>, roughly 1 hour"),
                    format!("**Blizzard says** (their time zone) \"{EN_GB}\""),
                    format!("-# Blizzard's launcher notice · {STATUS}"),
                    "<@a> <@b> <@c>".to_owned(),
                ]
                .join("\n")
            );
            // the same notice again, and a restart (or the other copy) seeing it: nothing new
            poll(s, sec("2026-11-13T17:01:00Z")).await?;
            let other = fresh(s, |_| {}).await;
            s.set_time("2026-11-13T17:02:00Z").await;
            other.poll(Some(sec("2026-11-13T17:02:00Z")), true).await?;
            assert_eq!(posts(s).len(), 1);
            assert_eq!(edits(s).len(), 0);
            // 20:00 CET: down now (an edit, notifying nobody)
            poll(s, s_).await?;
            assert_eq!(edits(s).len(), 1);
            let edit = edits(s)[0].body.clone().unwrap();
            assert_eq!(edit["flags"], json!(IS_COMPONENTS_V2));
            assert_eq!(edit["allowed_mentions"], json!({ "parse": [] }));
            assert!(text_of(&edits(s)[0]).contains(&format!("**Down now** (your time), since <t:{s_}:t>, back about <t:{e_}:R>")));
            // Blizzard extends it: the same card, the new end
            world().notice = Answer::Ok(extended());
            poll(s, s_ + 600).await?;
            assert!(text_of(&edits(s)[1]).contains(&format!("back about <t:{}:R>", e_ + 1800)));
            assert!(text_of(&edits(s)[1]).contains(&format!("\"{}\"", extended())));
            // the notice goes: servers are back (an edit, no fresh message)
            world().notice = Answer::Ok(String::new());
            poll(s, s_ + 4000).await?;
            assert_eq!(head(&edits(s)[2], 2), vec!["### ✅ WoW Forever: servers are back".to_owned(), format!("**Down** <t:{s_}:t>–<t:{}:t>", s_ + 4000)]);
            assert_eq!(posts(s).iter().filter(|c| !replied(c)).count(), 1);
            let r = rows().await?;
            assert_eq!((r[0].0.clone(), r[0].1.clone(), r[0].2.clone(), r[0].3), (format!("notice:{s_}"), "back".into(), Some("notice".into()), Some(e_ + 1800)));
            // a minute later, nothing more
            poll(s, s_ + 4060).await?;
            assert_eq!(edits(s).len(), 3);
            assert_eq!(posts(s).len(), 1);
            Ok(())
        })
        .await;

        h.scenario("a notice whose announced end has already passed never makes a card or a ping (Blizzard leaves notices up after the end)", async |s| {
            reset();
            world().notice = Answer::Ok(EN_GB.into());
            poll(s, e_ + 60).await?;
            poll(s, e_ + 3600).await?;
            assert_eq!((posts(s).len(), edits(s).len()), (0, 0));
            // still running when first seen: that one is news
            poll(s, s_ + 600).await?;
            assert_eq!(posts(s).len(), 1);
            Ok(())
        })
        .await;

        h.scenario("Blizzard leaves its notice up after the end: 15 minutes past it, with no realm offline, the card says they should be back (an edit, no ping); the same text later changes nothing, a later end opens it again", async |s| {
            reset();
            world().notice = Answer::Ok(EN_GB.into());
            poll(s, s_ - 600).await?;
            poll(s, e_ + 14 * 60).await?;
            assert_eq!(edits(s).len(), 1); // down now
            poll(s, e_ + 15 * 60 + 1).await?;
            assert_eq!(edits(s).len(), 2);
            assert_eq!(head(&edits(s)[1], 2), vec!["### ✅ WoW Forever: servers should be back".to_owned(), format!("**Down** <t:{s_}:t>–about <t:{e_}:t> (Blizzard's estimate)")]);
            assert_eq!(posts(s).len(), 1);
            // the same notice still up an hour later: nothing
            poll(s, e_ + 3600).await?;
            assert_eq!(edits(s).len(), 2);
            // Blizzard extends it to 21:30 CET: the card is down again
            world().notice = Answer::Ok(extended());
            poll(s, e_ + 20 * 60).await?;
            assert!(text_of(&edits(s)[2]).contains(&format!("**Down now** (your time), since <t:{s_}:t>, back about <t:{}:R>", e_ + 1800)));
            assert_eq!(posts(s).len(), 1);
            Ok(())
        })
        .await;

        h.scenario("15 minutes past the end with a realm still offline: still down until the status page says otherwise", async |s| {
            reset();
            world().notice = Answer::Ok(EN_GB.into());
            world().realms = Answer::Ok(pvp_down());
            poll(s, s_).await?;
            poll(s, e_ + 30 * 60).await?;
            assert_eq!(rows().await?.into_iter().map(|r| r.1).collect::<Vec<_>>(), vec!["open".to_owned()]);
            world().realms = Answer::Ok(online());
            poll(s, e_ + 31 * 60).await?;
            assert_eq!(head(edits(s).last().unwrap(), 1), vec!["### ✅ WoW Forever: servers are back".to_owned()]);
            Ok(())
        })
        .await;

        h.scenario("the reminder: an hour before a start the card announced well ahead, once (a restart included), pinging the three of us; none for a card posted late", async |s| {
            reset();
            world().notice = Answer::Ok(EN_GB.into());
            poll(s, sec("2026-11-13T16:30:00Z")).await?; // 2.5 hours ahead
            poll(s, s_ - 3601).await?;
            assert_eq!(posts(s).len(), 1);
            poll(s, s_ - 3600).await?;
            poll(s, s_ - 3500).await?;
            let other = fresh(s, |_| {}).await;
            other.poll(Some(s_ - 3400), true).await?;
            let reminders: Vec<Call> = posts(s).into_iter().filter(replied).collect();
            assert_eq!(reminders.len(), 1);
            assert_eq!(
                reminders[0].body,
                Some(json!({
                    "content": format!("⏰ WoW Forever goes down <t:{s_}:R> (<t:{s_}:t>) for about 1 hour. <@a> <@b> <@c>"),
                    "allowed_mentions": { "parse": [], "users": ["a", "b", "c"] },
                    "message_reference": { "message_id": "500", "fail_if_not_exists": false },
                }))
            );
            Ok(())
        })
        .await;

        h.scenario("a reminder that falls between 00:00 and 08:00 here goes out silent with no mentions, unless one of us is in voice; the card itself still pings", async |s| {
            reset();
            world().notice = Answer::Ok(WEDNESDAY.into());
            let start = sec("2026-11-18T02:00:00Z");
            in_voice(s, &[]).await;
            poll(s, sec("2026-11-17T22:41:00Z")).await?; // posted 00:41 Vilnius
            assert_eq!(posts(s)[0].body.as_ref().unwrap()["allowed_mentions"], json!({ "parse": [], "users": ["a", "b", "c"] }));
            poll(s, start - 3600).await?;
            let quiet = posts(s).into_iter().find(replied).expect("the reminder");
            assert_eq!(
                quiet.body,
                Some(json!({
                    "content": format!("⏰ WoW Forever goes down <t:{start}:R> (<t:{start}:t>) for about 1 hour."),
                    "allowed_mentions": { "parse": [], "users": [] },
                    "flags": SILENT,
                    "message_reference": { "message_id": "500", "fail_if_not_exists": false },
                }))
            );
            Ok(())
        })
        .await;

        h.scenario("someone in voice at 03:00: the night reminder pings as usual", async |s| {
            reset();
            world().notice = Answer::Ok(WEDNESDAY.into());
            let start = sec("2026-11-18T02:00:00Z");
            poll(s, sec("2026-11-17T22:41:00Z")).await?;
            in_voice(s, &[("a", "lobby")]).await;
            poll(s, start - 3600).await?;
            let loud = posts(s).into_iter().find(replied).expect("the reminder").body.unwrap();
            assert_eq!((loud["allowed_mentions"].clone(), loud.get("flags").cloned()), (json!({ "parse": [], "users": ["a", "b", "c"] }), None));
            Ok(())
        })
        .await;

        h.scenario("no reminder for a card that went out under 75 minutes before the start", async |s| {
            reset();
            world().notice = Answer::Ok(EN_GB.into());
            poll(s, s_ - 70 * 60).await?;
            poll(s, s_ - 30 * 60).await?;
            assert_eq!(posts(s).len(), 1);
            Ok(())
        })
        .await;

        h.scenario("players report it first: one card from their burst (busiest thread, the in-game notice they quote), pinging once; Blizzard's notice then edits it, never a second card", async |s| {
            reset();
            world().topics = tonight().into_iter().filter(|x| x.created_at <= sec("2026-11-13T19:05:00Z")).collect();
            world().opening = vec![(102, QUOTE_POST.into())];
            poll(s, sec("2026-11-13T19:05:00Z")).await?;
            assert_eq!(posts(s).len(), 1);
            assert_eq!(posts(s)[0].body.as_ref().unwrap()["allowed_mentions"], json!({ "parse": [], "users": ["a", "b", "c"] }));
            assert_eq!(
                text_of(&posts(s)[0]),
                [
                    "### ⚠️ WoW Forever: players report the servers going down".to_owned(),
                    format!("From player reports, not from Blizzard: 3 threads on the EU forum since <t:{}:t>.", sec("2026-11-13T18:59:00Z")),
                    "**Players quote the in-game notice** \"we've discovered an urgent server crash that we need to fix with restarts. All realms will come down in 30 minutes and be back quickly\"".to_owned(),
                    format!("-# [players' thread]({FORUM}/t/maintenance-on-a-friday-night/102) · {STATUS}"),
                    "<@a> <@b> <@c>".to_owned(),
                ]
                .join("\n")
            );
            // only the busiest thread's opening post was read
            assert_eq!(s.calls().into_iter().filter(|c| c.path.contains("/t/")).map(|c| c.path).collect::<Vec<_>>(), vec![format!("{FORUM}/t/102.json")]);
            // more threads, then Blizzard's notice: the same card, edited
            world().topics = tonight();
            poll(s, sec("2026-11-13T19:07:00Z")).await?;
            world().notice = Answer::Ok(EN_GB.into());
            poll(s, sec("2026-11-13T19:08:00Z")).await?;
            assert_eq!(posts(s).len(), 1);
            let last = edits(s).last().cloned().unwrap();
            assert_eq!(head(&last, 1), vec!["### 🛠️ WoW Forever: servers down for maintenance".to_owned()]);
            assert!(text_of(&last).contains("[players' thread]"));
            assert_eq!(rows().await?.into_iter().map(|r| (r.0, r.4)).collect::<Vec<_>>(), vec![("forum:102".to_owned(), "launcher".to_owned())]);
            Ok(())
        })
        .await;

        h.scenario("a maintenance planned for next week doesn't swallow tonight's trouble: the players' burst gets its own card", async |s| {
            reset();
            world().notice = Answer::Ok(EN_GB.replace("13 November", "17 November").replace("Friday", "Tuesday"));
            poll(s, sec("2026-11-13T18:00:00Z")).await?;
            world().topics = tonight();
            poll(s, sec("2026-11-13T19:10:00Z")).await?;
            assert_eq!(
                posts(s).iter().map(|c| head(c, 1).remove(0)).collect::<Vec<_>>(),
                vec!["### 🛠️ WoW Forever: servers down for maintenance".to_owned(), "### ⚠️ WoW Forever: players report the servers going down".to_owned()]
            );
            Ok(())
        })
        .await;

        h.scenario("the realm status page: a realm offline makes a card; all back online ends it", async |s| {
            reset();
            world().realms = Answer::Ok(pvp_down());
            poll(s, sec("2026-11-13T21:00:00Z")).await?;
            assert_eq!(posts(s).len(), 1);
            assert_eq!(head(&posts(s)[0], 2), vec!["### ⚠️ WoW Forever: realms offline".to_owned(), format!("**Offline** PvP, since <t:{}:t>", sec("2026-11-13T21:00:00Z"))]);
            world().realms = Answer::Ok(online());
            poll(s, sec("2026-11-13T21:10:00Z")).await?;
            assert_eq!(head(&edits(s)[0], 1), vec!["### ✅ WoW Forever: realms are back online".to_owned()]);
            // the status page's query stops working: carry on without it
            world().realms = Answer::Status(500);
            poll(s, sec("2026-11-13T21:12:00Z")).await?;
            assert_eq!(posts(s).len(), 1);
            Ok(())
        })
        .await;

        h.scenario("Blizzard's forum post about maintenance (kept from the news) makes the card; the launcher's notice for the same window is the same card", async |s| {
            reset();
            let link = "https://eu.forums.blizzard.com/en/wow/t/scheduled-maintenance/700/1";
            let body = "Maintenance beginning on Friday, 13 November, 20:00 (CET) until approximately 21:00 (CET).";
            let at = sec("2026-11-13T12:00:00Z");
            db::query!(
                "INSERT INTO news_stories (id, source, sub, title, link, body, created_at, first_seen, last_seen, state, reason)
                 VALUES ('blizzard:700', 'blizzard', 'blizzard', 'Scheduled Maintenance', {link}, {body}, {at}, {at}, {at}, 'skip', 'downtime notice')"
            )
            .insert()
            .await?;
            poll(s, sec("2026-11-13T13:00:00Z")).await?;
            assert_eq!(posts(s).len(), 1);
            assert!(text_of(&posts(s)[0]).contains(&format!("-# [Blizzard's forum post]({link})")));
            assert!(text_of(&posts(s)[0]).contains(&format!("**When** (your time) <t:{s_}:F>")));
            world().notice = Answer::Ok(EN_GB.into());
            poll(s, sec("2026-11-13T13:01:00Z")).await?;
            assert_eq!(posts(s).len(), 1);
            assert!(text_of(&edits(s)[0]).contains("-# Blizzard's launcher notice"));
            Ok(())
        })
        .await;

        h.scenario("a notice we can't read times from still makes the card, without a When line", async |s| {
            reset();
            let notice = "We are aware of players disconnecting from realms and are investigating.";
            world().notice = Answer::Ok(notice.into());
            poll(s, sec("2026-11-13T19:30:00Z")).await?;
            assert_eq!(head(&posts(s)[0], 2), vec!["### 🛠️ WoW Forever: servers down for maintenance".to_owned(), format!("**Blizzard says** (their time zone) \"{notice}\"")]);
            Ok(())
        })
        .await;

        // ---------------------------------------------------------------- aloud
        h.scenario("said aloud where we are when the card goes out, only with someone in voice and the 🔇 toggle on", async |s| {
            reset();
            aloud::fakes(s);
            world().notice = Answer::Ok(EN_GB.into());
            // nobody in voice: no line
            let quiet = aloud::speaking(s, &[], poll(s, s_ - 40 * 60)).await?;
            assert_eq!(quiet.get("spoken"), None);
            // the next downtime, two of us in the Lobby: the line, there
            world().notice = Answer::Ok(EN_GB.replace("13 November", "14 November"));
            let next = sec("2026-11-14T19:00:00Z");
            let said = aloud::speaking(s, &[("a", "lobby"), ("b", "lobby"), ("c", "room")], poll(s, next - 30 * 60)).await?;
            assert_eq!(said["spoken"], json!([format!("notice:{next}")]));
            assert!(s.logs().iter().any(|l| l.contains(&format!("voice: queued downtime notice:{next} for lobby"))));
            // toggled off: none
            s.service::<app::botvoice::BotVoice>().await.toggle("a").await?;
            world().notice = Answer::Ok(EN_GB.replace("13 November", "15 November"));
            let off = aloud::speaking(s, &[("a", "lobby")], poll(s, sec("2026-11-15T18:30:00Z"))).await?;
            assert_eq!(off["posted"].as_array().map(Vec::len), Some(1));
            assert_eq!(off.get("spoken"), None);
            Ok(())
        })
        .await;
        h.scenario("the spoken lines: plain, no emoji or markdown", async |_| {
            let base = Incident { source: "launcher".into(), state: "open".into(), notice: Some(EN_GB.into()), start_at: Some(s_), end_at: Some(e_), last_seen: s_, ..Incident::default() };
            assert_eq!(spoken_for(&base, s_ - 30 * 60), "Heads up: WoW servers go down for maintenance in about 30 minutes.");
            assert_eq!(spoken_for(&base, s_ - 60 * 60), "Heads up: WoW servers go down for maintenance in about 1 hour.");
            assert_eq!(spoken_for(&base, s_ + 60), "Heads up: WoW servers are down for maintenance right now.");
            assert_eq!(spoken_for(&base, s_ - 5 * 3600), "Heads up: Blizzard announced WoW server maintenance. Details in the news channel.");
            assert_eq!(spoken_for(&Incident { notice: None, source: "forum".into(), ..base.clone() }, s_), "Heads up: players say the WoW servers are going down.");
            for at in [s_ - 30 * 60, s_ + 60, s_ - 5 * 3600] {
                let line = spoken_for(&base, at);
                // no markdown, and no emoji (every character is plain ASCII)
                assert!(line.is_ascii() && !line.contains(['*', '_', '#', '<', '>', '`']), "{line}");
            }
            Ok(())
        })
        .await;

        // ---------------------------------------------------------------- the test bot's replay
        h.scenario("the replay (test bot only): the notice, then gone; elsewhere it isn't there", async |s| {
            reset();
            let input = |v: Value| serde_json::from_value::<ReplayInput>(v).unwrap();
            assert_eq!(s.service::<Downtime>().await.replay(&input(json!({ "notice": EN_GB }))).await?, None);
            let test_bot = fresh(s, |c| c.news_backtest_post = true).await;
            s.set_time("2026-11-13T18:00:00Z").await;
            world().notice = Answer::Status(503); // the real launcher isn't asked while a stand-in is given
            let r = test_bot.replay(&input(json!({ "notice": EN_GB, "topics": [{ "id": 9, "title": "Servers down?", "minutes_ago": 1 }] }))).await?.unwrap();
            assert_eq!(r.list("posted"), vec![format!("notice:{s_}")]);
            assert!(!s.calls().iter().any(|c| c.path == LAUNCHER || c.path == FORUM_LATEST));
            s.set_time(&app::clock::iso((s_ + 600) * 1000)).await;
            let gone = test_bot.replay(&input(json!({ "notice": "" }))).await?.unwrap();
            assert_eq!(gone.to_json()["notice"], json!(""));
            assert_eq!(head(edits(s).last().unwrap(), 1), vec!["### ✅ WoW Forever: servers are back".to_owned()]);
            test_bot.replay(&input(json!({ "live": true }))).await?;
            assert_eq!(app::settings::get("downtime_replay").await?, None);
            Ok(())
        })
        .await;
    });
}

/// The bot's voice for the "said aloud" scenario (WP8): Node's FakeVoice (ready at once, every
/// clip played at once) and FakeTts (the audio is the text), and its term around a poll.
mod aloud {
    use std::sync::Arc;

    use app::botvoice::BotVoice;
    use app::leadership::Speech;
    use app::presence::Presence;
    use app::testing::Scenario;
    use app::tts::{Engine, Speech as Spoken, SynthOptions, Tts, TtsUnavailable};
    use app::voiceconn::{VoiceConnection, VoiceConnector, VoiceFailed};
    use async_trait::async_trait;

    struct Voice;
    struct Conn;

    #[async_trait]
    impl VoiceConnector for Voice {
        async fn join(&self, _: &str) -> Result<Box<dyn VoiceConnection>, VoiceFailed> {
            Ok(Box::new(Conn))
        }
    }

    #[async_trait]
    impl VoiceConnection for Conn {
        async fn ready(&self) -> Result<(), VoiceFailed> {
            Ok(())
        }
        async fn play(&self, _: &[u8]) -> Result<(), VoiceFailed> {
            Ok(())
        }
        async fn leave(&self) {}
    }

    struct Speaks;

    #[async_trait]
    impl Tts for Speaks {
        async fn synth(&self, text: &str, _: &str, _: &SynthOptions) -> Result<Spoken, TtsUnavailable> {
            Ok(Spoken { audio: text.as_bytes().to_vec(), engine: Engine::Edge })
        }
        async fn pcm(&self, _: &str, _: &str) -> Result<Vec<i16>, TtsUnavailable> {
            Ok(vec![0; 2400])
        }
    }

    pub fn fakes(s: &Scenario) {
        s.app.swap_as::<dyn VoiceConnector>(Arc::new(Voice) as Arc<dyn VoiceConnector>);
        s.app.swap_as::<dyn Tts>(Arc::new(Speaks) as Arc<dyn Tts>);
    }

    /// `speaking(Effect.andThen(inVoice(states), body))`: a leader's term around `body`.
    pub async fn speaking<T>(s: &Scenario, states: &[(&str, &str)], body: impl Future<Output = T>) -> T {
        let voice: Arc<BotVoice> = s.service::<BotVoice>().await.into();
        let part = Speech::run(&*voice).await;
        let states: Vec<(String, Option<String>)> = states.iter().map(|(u, c)| ((*u).to_owned(), Some((*c).to_owned()))).collect();
        s.service::<Presence>().await.snapshot(&states);
        let out = body.await;
        part.close().await;
        out
    }
}
