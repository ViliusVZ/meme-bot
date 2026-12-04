//! Port of `bot/test/interruption.test.ts` (Test 6, architecture §15): a claim → post → record
//! sequence that is interrupted at any step leaves either nothing done and no claim, or everything
//! done. Never a claim given back with its post sent, never a post without its record. Each
//! sequence runs in a task that is aborted before its claim, during the claim, while its post is
//! out, and during the record (a statement held in the database by a trigger, or the Discord call
//! held by the stub).
//!
//! An abort here is Node's `Fiber.interrupt`: the protected region (`flow::whole`, voice's
//! `uninterruptible`) runs in a task of its own and goes on. Node's interrupt waited for that region
//! to end; an aborted task's handle doesn't, so "everything is done" is waited for (up to 10 s).
//!
//! Every sequence of the Node file is here: game night's (WP5), spontaneous play's (WP6), the rooms
//! and the 03:00 sweep (WP4), the meme jobs, the meme call-out and /meme (WP3), and the news cards
//! (WP7).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use app::activity::Activity;
use app::alerts::Alerts;
use app::attendance::Attendances;
use app::background::Background;
use app::cleanup::{Cleanup, snowflake_at};
use app::config::AppConfig;
use app::discord::DiscordApi;
use app::interactions::Interactions;
use app::localtime::LocalTime;
use app::memes::MemePosts;
use app::memeshame::MemeShame;
use app::news::{ArticleInput, News};
use app::newsfeeds::RedditNews;
use app::outbound::Outbound;
use app::voice::{OpenOptions, Voice};
use app::botvoice::BotVoice;
use app::gamenight::{GameNight, Pending};
use app::late::LateSlips;
use app::leadership::Speech;
use app::live::{Change, Where};
use app::presence::{Activity as Playing, Presence};
use app::spontaneous::Spontaneous;
use app::testing::{Call, ClockMode, Harness, Options, Reply, Scenario, Stub, lobby_only, no_voice_state};
use laravel::db;
use serde_json::{Value, json};

const DAY: &str = "2026-11-10";

async fn sql(text: &str) -> laravel::Result<()> {
    db::default_connection()?.query(sqlx::AssertSqlSafe(text.to_owned())).statement().await?;
    Ok(())
}

async fn now(s: &Scenario) -> i64 {
    s.service::<app::clock::Clock>().await.now_sec()
}

/// A statement the trigger holds: `BEFORE <op> ON <table> … WHEN (<when>)`.
#[derive(Clone, Copy)]
struct Trig {
    table: &'static str,
    op: &'static str,
    when: Option<&'static str>,
}

const fn trig(table: &'static str, op: &'static str, when: Option<&'static str>) -> Trig {
    Trig { table, op, when }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Before,
    Claim,
    Post,
    Record,
}

impl Step {
    fn name(self) -> &'static str {
        match self {
            Self::Before => "before",
            Self::Claim => "claim",
            Self::Post => "post",
            Self::Record => "record",
        }
    }
}

/// Game night's sequences.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Seq {
    EtaSlip,
    Card,
    Start,
    Roast,
    WatcherSlip,
    LockedIn,
    Renudge,
    EtaOnSlip,
    HoldResumed,
    LastCall,
    SplitLastCall,
    // WP6: spontaneous play and the early birds
    LobbyQuestion,
    QuietLine,
    ReadyRoom,
    AutoMove,
    PullIn,
    Pick,
    LobbyAsk,
    LobbyClosed,
    SessionWrapped,
    EarlyStart,
    // WP4: a new room, the 03:00 sweep
    Room,
    Sweep,
    // WP3: the weekly games recap, the meme call-out, the daily meme, the Meme of the Week
    WeeklyRecap,
    MemeCallOut,
    DailyMeme,
    MemeOfTheWeek,
    // WP7: a WoW news card, a backtest card posted on the test bot
    NewsCard,
    BacktestCard,
}

/// The sweep's card: yesterday's, 15:00 UTC.
static SWEEP_CARD: LazyLock<String> = LazyLock::new(|| snowflake_at(app::clock::parse_ms("2026-11-05T15:00:00Z"), 1));
static SWEEP_DELETE: LazyLock<String> = LazyLock::new(|| format!("/channels/gn/messages/{}", *SWEEP_CARD));

impl Seq {
    fn claim(self) -> Trig {
        match self {
            Self::EtaSlip | Self::WatcherSlip | Self::EtaOnSlip => trig("night_attendance", "INSERT", None),
            Self::Card => trig("game_nights", "INSERT", None),
            Self::Start => trig("game_nights", "UPDATE", Some("NEW.reminded AND NOT OLD.reminded")),
            Self::Roast => trig("game_nights", "UPDATE", Some("OLD.roasted_at IS NULL AND NEW.roasted_at IS NOT NULL")),
            Self::LockedIn => trig("game_nights", "UPDATE", Some("NEW.stage = 'set' AND OLD.stage = 'time'")),
            Self::Renudge => trig("game_nights", "UPDATE", Some("NEW.renudged IS NOT NULL AND OLD.renudged IS NULL")),
            Self::HoldResumed => trig("game_nights", "UPDATE", Some("NEW.paused_until IS NULL AND OLD.paused_until IS NOT NULL")),
            Self::LastCall | Self::SplitLastCall => trig("game_nights", "UPDATE", Some("NEW.warned IS NOT NULL AND OLD.warned IS NULL")),
            Self::LobbyQuestion | Self::LobbyAsk | Self::AutoMove => trig("lobby_prompts", "INSERT", None),
            Self::QuietLine => trig("sessions", "UPDATE", Some("NEW.message_id = 'posting'")),
            Self::ReadyRoom => trig("ready_rooms", "INSERT", None),
            Self::PullIn => trig("rooms", "UPDATE", Some("NEW.pulled IS DISTINCT FROM OLD.pulled")),
            Self::Pick => trig("lobby_prompts", "UPDATE", Some("NEW.state = 'picked'")),
            Self::LobbyClosed => trig("lobby_prompts", "UPDATE", Some("NEW.state = 'expired'")),
            Self::SessionWrapped => trig("sessions", "UPDATE", Some("NEW.finished AND NOT OLD.finished")),
            Self::EarlyStart => trig("game_nights", "UPDATE", Some("NEW.reminded AND NOT OLD.reminded")),
            Self::Room => trig("rooms", "INSERT", None),
            Self::Sweep | Self::WeeklyRecap | Self::MemeOfTheWeek => trig("recaps", "INSERT", None),
            Self::MemeCallOut => trig("recaps", "INSERT", Some("NEW.period LIKE 'meme-shame:%'")),
            Self::DailyMeme => trig("memes", "UPDATE", Some("OLD.post_kind IS NULL AND NEW.post_kind IS NOT NULL")),
            Self::NewsCard => trig("news_stories", "UPDATE", Some("NEW.state = 'posted' AND OLD.state = 'ready'")),
            Self::BacktestCard => trig("news_cache", "INSERT", Some("NEW.key LIKE 'bt:posted:%'")),
        }
    }

    /// (none: the post is the last step)
    fn record(self) -> Option<Trig> {
        match self {
            Self::EtaSlip | Self::WatcherSlip | Self::EtaOnSlip => Some(trig("night_attendance", "UPDATE", Some("NEW.message_id IS NOT NULL"))),
            Self::Card => Some(trig("game_nights", "UPDATE", Some("OLD.message_id IS NULL AND NEW.message_id IS NOT NULL"))),
            Self::Start => Some(trig("games", "UPDATE", None)),
            Self::Roast => None,
            Self::LockedIn => Some(trig("game_nights", "UPDATE", Some("NEW.event_id IS NOT NULL AND OLD.event_id IS NULL"))),
            Self::Renudge | Self::HoldResumed | Self::LastCall | Self::SplitLastCall => Some(trig("game_nights", "UPDATE", Some("NEW.nudge_id IS NOT NULL"))),
            Self::LobbyQuestion | Self::LobbyAsk => Some(trig("lobby_prompts", "UPDATE", Some("NEW.message_id IS NOT NULL"))),
            Self::QuietLine => Some(trig("sessions", "UPDATE", Some("OLD.message_id = 'posting' AND NEW.message_id IS DISTINCT FROM 'posting'"))),
            Self::ReadyRoom | Self::AutoMove | Self::Pick => Some(trig("rooms", "UPDATE", Some("OLD.channel_id LIKE 'pending:%'"))),
            Self::PullIn => Some(trig("fleeting", "INSERT", None)),
            Self::LobbyClosed => None,
            Self::SessionWrapped => Some(trig("sessions", "UPDATE", Some("NEW.line IS DISTINCT FROM OLD.line"))),
            Self::EarlyStart => Some(trig("games", "UPDATE", None)),
            Self::Room => Some(trig("rooms", "UPDATE", Some("OLD.channel_id LIKE 'pending:%'"))),
            Self::Sweep => Some(trig("game_nights", "UPDATE", Some("OLD.message_id IS NOT NULL AND NEW.message_id IS NULL"))),
            Self::WeeklyRecap | Self::MemeCallOut | Self::MemeOfTheWeek => None,
            Self::DailyMeme => Some(trig("memes", "UPDATE", Some("OLD.message_id IS NULL AND NEW.message_id IS NOT NULL"))),
            Self::NewsCard => Some(trig("news_stories", "UPDATE", Some("OLD.message_id = 'posting' AND NEW.message_id <> 'posting'"))),
            Self::BacktestCard => Some(trig("news_cache", "UPDATE", Some("NEW.key LIKE 'bt:posted:%'"))),
        }
    }

    fn post(self) -> (&'static str, &'static str) {
        match self {
            Self::LockedIn => ("POST", "/guilds/guild/scheduled-events"),
            Self::ReadyRoom | Self::AutoMove | Self::Pick | Self::Room => ("POST", "/guilds/guild/channels"),
            Self::Sweep => ("DELETE", SWEEP_DELETE.as_str()),
            Self::MemeCallOut | Self::DailyMeme | Self::MemeOfTheWeek => ("POST", "/channels/memes/messages"),
            Self::NewsCard | Self::BacktestCard => ("POST", "/channels/news/messages"),
            Self::PullIn => ("PATCH", "/guilds/guild/members/a"),
            Self::LobbyClosed => ("DELETE", "/channels/gn/messages/q1"),
            Self::SessionWrapped => ("PATCH", "/channels/gn/messages/line-v"),
            _ => ("POST", "/channels/gn/messages"),
        }
    }

    /// The sequence's own answers (set in its setup), which still answer while its post is held.
    fn answer(self, c: &Call) -> Option<Reply> {
        match self {
            // the gn channel's history: the bot, and yesterday's card by it
            Self::Sweep if c.path == "/users/@me" => Some(Reply::json(json!({ "id": "bot" }))),
            Self::Sweep if c.method == "GET" && c.path.starts_with("/channels/gn/messages") => Some(Reply::json(json!([{ "id": *SWEEP_CARD, "author": { "id": "bot" } }]))),
            _ => None,
        }
    }

    async fn setup(self, s: &Scenario) -> laravel::Result<()> {
        let t = now(s).await;
        match self {
            Self::EtaSlip => {
                let start = t - 600;
                db::query!("INSERT INTO game_nights (day, stage, game, start_at, reminded, message_id) VALUES ({DAY}, 'set', 'R.E.P.O.', {start}, true, 'card')").insert().await?;
            }
            Self::Card => {}
            Self::Start => {
                // (games and roast_bags aren't emptied between this file's tests: the cases set their own rows)
                db::query!("INSERT INTO games (name, emoji, added_at, plays) VALUES ('R.E.P.O.', '📦', '2026-11-03', 2) ON CONFLICT (name) DO UPDATE SET plays = 2").insert().await?;
                db::query!("INSERT INTO game_nights (day, stage, game, start_at, message_id) VALUES ({DAY}, 'set', 'R.E.P.O.', {t}, 'card')").insert().await?;
            }
            Self::Roast => {
                sql("DELETE FROM roast_bags").await?;
                let due = t - 60;
                let roast = json!({ "who": { "a": "no" }, "stage": "ask" }).to_string();
                db::query!("INSERT INTO game_nights (day, stage, message_id, roast, roast_due) VALUES ({DAY}, 'off', 'card', {roast}::jsonb, {due})").insert().await?;
            }
            Self::WatcherSlip => {
                let (start, created) = (t - 900, t - 1000);
                db::query!("INSERT INTO game_nights (day, stage, game, start_at, reminded, message_id) VALUES ({DAY}, 'set', 'R.E.P.O.', {start}, true, 'card')").insert().await?;
                db::query!("INSERT INTO rooms (channel_id, game, day, created_at) VALUES ('r1', 'R.E.P.O.', {DAY}, {created})").insert().await?;
            }
            Self::LockedIn => {
                fresh().await?;
                db::query!("INSERT INTO games (name, emoji, added_at) VALUES ('R.E.P.O.', '📦', '2026-11-03') ON CONFLICT DO NOTHING").insert().await?;
                let stage_at = t - 600;
                db::query!("INSERT INTO game_nights (day, stage, game, message_id, stage_at) VALUES ({DAY}, 'time', 'R.E.P.O.', 'card', {stage_at})").insert().await?;
                let at = locked_at().to_string();
                for u in ["a", "b"] {
                    db::query!("INSERT INTO game_night_votes (day, stage, user_id, choice, voted_at) VALUES ({DAY}, 'time', {u}, {at}, 'x')").insert().await?;
                }
            }
            Self::Renudge => {
                fresh().await?;
                let stage_at = t - 7200;
                db::query!("INSERT INTO game_nights (day, stage, message_id, stage_at, started_by) VALUES ({DAY}, 'ask', 'card', {stage_at}, 'a')").insert().await?;
                db::query!("INSERT INTO game_night_votes (day, stage, user_id, choice, voted_at) VALUES ({DAY}, 'ask', 'a', 'yes', 'x')").insert().await?;
            }
            Self::EtaOnSlip => {
                let start = t - 900;
                db::query!("INSERT INTO game_nights (day, stage, game, start_at, reminded, message_id) VALUES ({DAY}, 'set', 'R.E.P.O.', {start}, true, 'card')").insert().await?;
            }
            Self::HoldResumed => {
                sql("DELETE FROM game_night_votes").await?; // (not emptied between this file's tests)
                let (stage_at, paused) = (t - 3 * 3600, t - 60);
                db::query!("INSERT INTO game_nights (day, stage, message_id, stage_at, maybes, paused_until) VALUES ({DAY}, 'ask', 'card', {stage_at}, 1, {paused})").insert().await?;
                for (u, c) in [("a", "yes"), ("b", "yes"), ("c", "maybe")] {
                    db::query!("INSERT INTO game_night_votes (day, stage, user_id, choice, voted_at) VALUES ({DAY}, 'ask', {u}, {c}, 'x')").insert().await?;
                }
            }
            Self::LastCall => warning_night(t, "ask", &[("a", "yes"), ("b", "yes")]).await?,
            Self::SplitLastCall => warning_night(t, "game", &[("a", "R.E.P.O."), ("b", "Phasmophobia"), ("c", "Palworld")]).await?,
            Self::LobbyQuestion => {
                let (a, b) = (t - 60, t - 50);
                db::query!("INSERT INTO voice_segments (user_id, channel_id, started_at, last_seen) VALUES ('a', 'lobby', {a}, {t}), ('b', 'lobby', {b}, {t})").insert().await?;
            }
            Self::QuietLine => {
                let (made, began, who) = (t - 86400, t - 200, r#"["a","b"]"#);
                db::query!("INSERT INTO rooms (channel_id, game, created_at) VALUES ('wow', 'World of Warcraft', {made})").insert().await?;
                db::query!("INSERT INTO sessions (day, game, channel_id, started_at, active_since, who) VALUES ({DAY}, 'World of Warcraft', 'wow', {began}, {began}, {who}::jsonb)").insert().await?;
            }
            Self::ReadyRoom | Self::AutoMove => {
                fresh().await?;
                wow().await?;
                for u in ["b", "c"] {
                    s.service::<Presence>().await.set_activities(u, &[Playing::playing("World of Warcraft")]);
                }
                if self == Self::AutoMove {
                    let (b, c) = (t - 60, t - 50);
                    db::query!("INSERT INTO voice_segments (user_id, channel_id, started_at, last_seen) VALUES ('b', 'lobby', {b}, {t}), ('c', 'lobby', {c}, {t})").insert().await?;
                }
            }
            Self::PullIn => {
                fresh().await?;
                let made = t - 600;
                db::query!("INSERT INTO rooms (channel_id, game, created_at) VALUES ('wow', 'World of Warcraft', {made})").insert().await?;
            }
            Self::Pick => {
                fresh().await?;
                let at = t - 60;
                db::query!("INSERT INTO lobby_prompts (created_at, state, message_id, posted_at) VALUES ({at}, 'open', 'q1', {at})").insert().await?;
            }
            Self::LobbyAsk => {
                let at = t - 60;
                db::query!("INSERT INTO voice_segments (user_id, channel_id, game, started_at, last_seen, open) VALUES ('a', 'lobby', NULL, {at}, {t}, true), ('b', 'lobby', NULL, {at}, {t}, true)")
                    .insert()
                    .await?;
            }
            Self::LobbyClosed => {
                let at = t - 120;
                db::query!("INSERT INTO lobby_prompts (created_at, state, message_id, posted_at, current) VALUES ({at}, 'open', 'q1', {at}, true)").insert().await?;
            }
            Self::SessionWrapped => {
                sql("DELETE FROM sessions").await?;
                db::query!("INSERT INTO games (name, emoji, added_at, plays) VALUES ('Valheim', '🪓', '2026-11-03', 0) ON CONFLICT DO NOTHING").insert().await?;
                db::query!("UPDATE games SET plays = 0 WHERE name = 'Valheim'::citext").update().await?;
                // its room is gone, and the two of us were together for 15 minutes
                let (began, active, who) = (t - 1200, t - 900, r#"["a","b"]"#);
                db::query!(
                    "INSERT INTO sessions (day, game, channel_id, started_at, active_since, who, message_id, line) VALUES ({DAY}, 'Valheim', 'gone', {began}, {active}, {who}::jsonb, 'line-v', '🎮 <@a> and <@b> are in **Valheim**')"
                )
                .insert()
                .await?;
            }
            Self::EarlyStart => {
                db::query!("INSERT INTO games (name, emoji, added_at, plays) VALUES ('R.E.P.O.', '📦', '2026-11-03', 2) ON CONFLICT (name) DO UPDATE SET plays = 2").insert().await?;
                let start = t + 3600;
                db::query!("INSERT INTO game_nights (day, stage, game, start_at, message_id) VALUES ({DAY}, 'set', 'R.E.P.O.', {start}, 'card')").insert().await?;
                let at = t - 60;
                for u in TRIO {
                    db::query!("INSERT INTO voice_segments (user_id, channel_id, started_at, last_seen) VALUES ({u}, 'lobby', {at}, {t})").insert().await?;
                }
                s.service::<Presence>().await.snapshot(&seats(&TRIO.map(|u| (u, Some("lobby")))));
            }
            Self::Room => {}
            Self::WeeklyRecap => {
                fresh().await?;
                s.set_time("2026-11-09T08:05:00Z").await; // Monday 10:05
                let at = app::clock::parse_ms("2026-11-06T17:00:00Z") / 1000;
                let end = at + 7200;
                for u in ["a", "b"] {
                    db::query!("INSERT INTO voice_segments (user_id, channel_id, game, started_at, last_seen, ended_at, open) VALUES ({u}, 'r1', 'R.E.P.O.', {at}, {end}, {end}, false)").insert().await?;
                }
            }
            Self::MemeCallOut => {
                fresh().await?;
                for i in 0..5 {
                    let (id, day, msg) = (format!("t3_d{i}"), format!("2026-11-0{}", 5 - i), format!("msg{i}"));
                    let (published, posted_at, voted_at) = (format!("{day}T08:00:00Z"), format!("{day}T10:00:00.000Z"), format!("{day}T11:00:00.000Z"));
                    db::query!(
                        "INSERT INTO memes (id, title, image, link, author, published, ingested_at, post_kind, day, posted_at, channel_id, message_id)
                         VALUES ({id}, 'd', 'i', 'l', 'u', {published}, 'x', 'daily', {day}, {posted_at}, 'memes', {msg})"
                    )
                    .insert()
                    .await?;
                    for u in ["a", "c"] {
                        db::query!("INSERT INTO votes (meme_id, user_id, kind, voted_at) VALUES ({id}, {u}, 'lol', {voted_at})").insert().await?;
                    }
                }
                s.set_time("2026-11-06T17:05:00Z").await; // Friday 19:05: b hasn't voted on any
            }
            Self::Sweep => {
                fresh().await?;
                s.set_time("2026-11-06T01:05:00Z").await; // Friday 03:05
                let card = SWEEP_CARD.as_str();
                db::query!("INSERT INTO game_nights (day, stage, message_id) VALUES ('2026-11-05', 'off', {card})").insert().await?;
                s.answer_with(move |c| self.answer(c));
            }
            Self::DailyMeme => {
                fresh_memes().await?;
                s.set_time("2026-11-10T11:00:00Z").await; // after POST_HOUR_UTC
                db::query!("INSERT INTO memes (id, title, image, link, author, published, ingested_at, rank) VALUES ('t3_daily', 't3_daily', 'i', 'l', 'u', '2026-11-09T08:00:00Z', 'x', 1)").insert().await?;
            }
            Self::MemeOfTheWeek => {
                fresh_memes().await?;
                s.set_time("2026-11-08T18:30:00Z").await; // Sunday after 18:00 UTC
                db::query!(
                    "INSERT INTO memes (id, title, image, link, author, published, ingested_at, rank, post_kind, day, posted_at)
                     VALUES ('t3_week', 't3_week', 'i', 'l', 'u', '2026-11-05T08:00:00Z', 'x', 1, 'daily', '2026-11-05', '2026-11-05T10:00:00.000Z')"
                )
                .insert()
                .await?;
                db::query!("INSERT INTO votes (meme_id, user_id, kind, voted_at) VALUES ('t3_week', 'a', 'fire', '2026-11-05T11:00:00.000Z')").insert().await?;
            }
            Self::NewsCard => {
                sql("DELETE FROM news_stories").await?;
                sql("DELETE FROM settings").await?;
                // a story waiting for the writer, with its material read
                let material = app::json::json_text(&json!({ "text": "", "article": null, "official_post": null, "comments": [], "comment_count": 12 }));
                let (created, seen) = (t - 4 * 3600, t - 3600);
                db::query!(
                    "INSERT INTO news_stories (id, source, sub, title, link, created_at, first_seen, last_seen, state, material)
                     VALUES ('reddit:t3_5', 'reddit', 'classicwow', 'XP cut', 'https://www.reddit.com/r/classicwow/comments/5/xp/', {created}, {seen}, {seen}, 'ready', {material}::jsonb)"
                )
                .insert()
                .await?;
            }
            Self::BacktestCard => {
                sql("DELETE FROM news_cache").await?;
                // a backtest day's queue, as the backtest leaves it
                let story = json!({ "id": "reddit:t3_7", "source": "reddit", "subreddit": "r/classicwow", "title": "XP cut", "link": "https://www.reddit.com/r/classicwow/comments/7/xp/", "points_to": "", "posted_hours_ago": 5, "text": "", "article": null, "official_post": null, "comments": [], "comment_count": 12, "sub": "classicwow", "created_at": t - 30 * 3600, "official": null });
                let day = json!({ "day": "2026-11-09", "at": t - 3600, "posts": 1, "over": 1, "stories": [story], "missing": [] });
                let sheet = app::json::json_text(&json!({ "at": t, "today": "2026-11-10", "levels": {}, "days": [day] }));
                db::query!("INSERT INTO news_cache (key, value, at) VALUES ('backtest:sheet', {sheet}::jsonb, {t})").insert().await?;
            }
        }
        Ok(())
    }

    /// The service call that runs the sequence, as a task of its own; `later` takes a tap's slow work.
    async fn run(self, s: &Scenario, later: Arc<Pending>) -> tokio::task::JoinHandle<()> {
        let g = (*s.service::<GameNight>().await).clone();
        let attendance: Arc<Attendances> = s.service::<Attendances>().await.into();
        let late: Arc<LateSlips> = s.service::<LateSlips>().await.into();
        let sp: Arc<Spontaneous> = s.service::<Spontaneous>().await.into();
        let t = now(s).await;
        let voice: Arc<Voice> = s.service::<Voice>().await.into();
        let activity: Arc<Activity> = s.service::<Activity>().await.into();
        let shame: Arc<MemeShame> = s.service::<MemeShame>().await.into();
        let cleanup: Arc<Cleanup> = s.service::<Cleanup>().await.into();
        let posts: Arc<MemePosts> = s.service::<MemePosts>().await.into();
        // the news channel configured for this call (this file's configuration has none)
        let news = match self {
            Self::NewsCard => Some(news_with(s, |c| c.news_channel_id = Some("news".into())).await),
            Self::BacktestCard => Some(news_with(s, |c| (c.news_channel_id, c.news_backtest_post) = (Some("news".into()), true)).await),
            _ => None,
        };
        laravel::task::spawn(async move {
            // (the jobs' own start, a moment before their claim: Node's quickOne)
            if matches!(self, Self::WeeklyRecap | Self::MemeCallOut | Self::Sweep | Self::MemeOfTheWeek) {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            // (a failure is the test's to see in what's done, as Node's fiber's failure was)
            let _ = match self {
                Self::EtaSlip => attendance.declare(DAY, "b", 15).await.map(|_| ()).map_err(|e| format!("{e:?}")),
                Self::EtaOnSlip => attendance.declare(DAY, "a", 15).await.map(|_| ()).map_err(|e| format!("{e:?}")),
                Self::Card => g.start_night(None, true, None).await.map(|_| ()).map_err(|e| e.text()),
                Self::Start => match g.upcoming(t + 60).await {
                    Ok(_) => g.maintain().await.map(|_| ()).map_err(|e| e.text()),
                    Err(e) => Err(e.text()),
                },
                Self::Roast => g.due_roasts().await.map(|_| ()).map_err(|e| e.text()),
                Self::WatcherSlip => late.watch().await.map(|_| ()).map_err(|e| e.text()),
                // (the tap's slow work is part of what's interrupted: it's waited for below)
                Self::LockedIn => g.act(DAY, "c", "time", Some(&locked_at().to_string()), later).await.map(|_| ()).map_err(|e| e.text()),
                Self::Renudge | Self::HoldResumed | Self::LastCall | Self::SplitLastCall => g.maintain().await.map(|_| ()).map_err(|e| e.text()),
                Self::LobbyQuestion => sp.react(&seats(&[("a", Some("lobby")), ("b", Some("lobby"))]), Some(t), None).await.map(|_| ()).map_err(|e| e.js()),
                Self::QuietLine => sp.react(&seats(&[("a", Some("wow")), ("b", Some("wow"))]), Some(t), None).await.map(|_| ()).map_err(|e| e.js()),
                Self::ReadyRoom => sp.with_presences(true).react(&Vec::new(), Some(t), None).await.map(|_| ()).map_err(|e| e.js()),
                Self::AutoMove => sp.with_presences(true).react(&seats(&[("b", Some("lobby")), ("c", Some("lobby"))]), Some(t), None).await.map(|_| ()).map_err(|e| e.js()),
                Self::PullIn => {
                    let ch = Change { user: "a".into(), from: None, to: Some("lobby".into()) };
                    sp.react(&seats(&[("a", Some("lobby")), ("b", Some("wow"))]), Some(t), Some(&ch)).await.map(|_| ()).map_err(|e| e.js())
                }
                Self::Pick => match db::query!("SELECT id FROM lobby_prompts LIMIT 1").select_as::<i32>().await {
                    Ok(ids) => sp.answer(ids.first().copied().unwrap_or(0), "a", "g", Some("World of Warcraft")).await.map(|_| ()).map_err(|e| e.js()),
                    Err(e) => Err(e.to_string()),
                },
                Self::LobbyAsk => sp.react(&seats(&[("a", Some("lobby")), ("b", Some("lobby")), ("c", None)]), Some(t), None).await.map(|_| ()).map_err(|e| e.js()),
                // everyone left the Lobby
                Self::LobbyClosed => sp.react(&seats(&[("a", None), ("b", None), ("c", None)]), Some(t), None).await.map(|_| ()).map_err(|e| e.js()),
                Self::SessionWrapped => sp.minute(Some(t)).await.map(|_| ()).map_err(|e| e.js()),
                Self::EarlyStart => g.early_birds(Some(&seats(&TRIO.map(|u| (u, Some("lobby"))))), Some(t)).await.map(|_| ()).map_err(|e| e.text()),
                Self::Room => voice.open_room("Palworld", Some("🐑"), OpenOptions::default()).await.map(|_| ()).map_err(|e| e.to_string()),
                Self::WeeklyRecap => activity.recaps().await.map(|_| ()).map_err(|e| e.to_string()),
                Self::MemeCallOut => shame.evening().await.map(|_| ()).map_err(|e| e.detail().to_owned()),
                Self::Sweep => cleanup.nightly().await.map(|_| ()).map_err(|e| e.to_string()),
                Self::DailyMeme => posts.post_daily().await.map(|_| ()).map_err(|e| e.detail().to_owned()),
                Self::MemeOfTheWeek => posts.weekly_recap().await.map(|_| ()).map_err(|e| e.detail().to_owned()),
                // (a refusal is an answer, as Node's catchTag("NewsRefused"))
                Self::NewsCard => article(news.as_deref(), json!({ "id": "reddit:t3_5" })).await,
                Self::BacktestCard => article(news.as_deref(), json!({ "id": "reddit:t3_7", "day": "2026-11-09" })).await,
            };
        })
    }

    /// Nothing done, no claim.
    async fn nothing(self, s: &Scenario) -> laravel::Result<()> {
        let posts = |path: Option<&str>| s.calls().iter().filter(|c| c.method == "POST" && path.is_none_or(|p| c.path == p)).count();
        match self {
            Self::EtaSlip | Self::WatcherSlip | Self::EtaOnSlip => {
                assert!(db::query!("SELECT user_id FROM night_attendance").select().await?.is_empty());
                assert_eq!(posts(None), 0);
            }
            Self::Card => {
                assert!(db::query!("SELECT day FROM game_nights").select().await?.is_empty());
                assert_eq!(posts(None), 0);
            }
            Self::Start => {
                assert!(!night().await?.reminded);
                assert_eq!(posts(Some("/channels/gn/messages")), 0);
            }
            Self::Roast => {
                assert_eq!(night().await?.roasted_at, None);
                assert_eq!(posts(None), 0);
            }
            Self::LockedIn => {
                assert_eq!(night().await?.stage, "time");
                assert_eq!(posts(None), 0);
            }
            Self::Renudge => {
                let n = night().await?;
                assert_eq!((n.renudged, n.nudge_id), (None, None));
                assert_eq!(posts(None), 0);
            }
            Self::HoldResumed => {
                assert!(night().await?.paused_until.is_some());
                assert_eq!(posts(None), 0);
            }
            Self::LastCall | Self::SplitLastCall => {
                let n = night().await?;
                assert_eq!((n.warned, n.nudge_id), (None, None));
                assert_eq!(posts(None), 0);
            }
            Self::LobbyQuestion | Self::LobbyAsk => {
                assert_eq!(count("lobby_prompts").await?, 0);
                assert_eq!(posts(None), 0);
            }
            Self::QuietLine => {
                let r = one("SELECT message_id, line FROM sessions").await?;
                assert_eq!((r["message_id"].clone(), r["line"].clone()), (Value::Null, Value::Null));
                assert_eq!(posts(None), 0);
            }
            Self::ReadyRoom => {
                assert_eq!(count("ready_rooms").await?, 0);
                assert_eq!(count("rooms").await?, 0);
            }
            Self::AutoMove => {
                assert_eq!(count("lobby_prompts").await?, 0);
                assert_eq!(count("rooms").await?, 0);
            }
            Self::PullIn => {
                assert_eq!(one("SELECT pulled FROM rooms").await?["pulled"], json!([]));
                assert!(s.calls().iter().all(|c| c.method != "PATCH"));
            }
            Self::Pick => {
                assert_eq!(one("SELECT state FROM lobby_prompts").await?["state"], "open");
                assert_eq!(count("rooms").await?, 0);
            }
            Self::LobbyClosed => {
                assert_eq!(one("SELECT state FROM lobby_prompts").await?["state"], "open");
                assert!(s.calls().iter().all(|c| c.method != "DELETE"));
            }
            Self::SessionWrapped => {
                let r = one("SELECT finished, counted FROM sessions").await?;
                assert_eq!((r["finished"].clone(), r["counted"].clone()), (json!(false), json!(false)));
                assert!(s.calls().iter().all(|c| c.method != "PATCH"));
            }
            Self::EarlyStart => {
                let n = night().await?;
                assert_eq!((n.reminded, n.start_at), (false, Some(now(s).await + 3600)));
                assert_eq!(posts(Some("/channels/gn/messages")), 0);
            }
            Self::Room => {
                assert_eq!(count("rooms").await?, 0);
                assert_eq!(posts(None), 0);
            }
            Self::WeeklyRecap | Self::MemeCallOut | Self::MemeOfTheWeek => {
                assert_eq!(count("recaps").await?, 0);
                assert_eq!(posts(None), 0);
            }
            Self::Sweep => {
                assert_eq!(count("recaps").await?, 0);
                assert!(s.calls().iter().all(|c| c.method != "DELETE"));
            }
            Self::DailyMeme => {
                let r = one("SELECT post_kind, message_id FROM memes").await?;
                assert_eq!((r["post_kind"].clone(), r["message_id"].clone()), (Value::Null, Value::Null));
                assert_eq!(posts(None), 0);
            }
            Self::NewsCard => {
                let r: Vec<Value> = rows("SELECT state, message_id FROM news_stories").await?.into_iter().map(|r| json!([r["state"], r["message_id"]])).collect();
                assert_eq!(r, [json!(["ready", null])]);
                assert_eq!(posts(None), 0);
            }
            Self::BacktestCard => {
                let keys: Vec<Value> = rows("SELECT key FROM news_cache").await?.into_iter().map(|r| r["key"].clone()).collect();
                assert_eq!(keys, [json!("backtest:sheet")]);
                assert_eq!(posts(None), 0);
            }
        }
        Ok(())
    }

    /// Everything done: `Err` says what isn't (yet).
    async fn everything(self, s: &Scenario) -> laravel::Result<Result<(), String>> {
        let t = now(s).await;
        let n = night().await?;
        Ok(match self {
            Self::EtaSlip => {
                let r = attendance().await?;
                check(r == [("eta".to_owned(), Some(t + 900), true)], format!("{r:?}"))
            }
            Self::EtaOnSlip => {
                let r: Vec<(String, bool)> = attendance().await?.into_iter().map(|(s, _, m)| (s, m)).collect();
                check(r == [("eta".to_owned(), true)], format!("{r:?}"))
            }
            Self::WatcherSlip => {
                let r: Vec<String> = attendance().await?.into_iter().filter(|(_, _, m)| *m).map(|(s, _, _)| s).collect();
                check(r == ["late"], format!("{r:?}"))
            }
            Self::Card => check(n.day == DAY && n.stage == "ask" && n.message_id.is_some(), format!("{n:?}")),
            Self::Start => {
                let plays = db::query!("SELECT plays FROM games WHERE name = 'R.E.P.O.'::citext").select_as::<i32>().await?;
                check(n.reminded && plays == [3], format!("{n:?} {plays:?}"))
            }
            Self::Roast => check(n.roasted_at == Some(t), format!("{n:?}")),
            Self::LockedIn => {
                let on = s
                    .calls()
                    .iter()
                    .filter(|c| c.method == "POST" && c.path == "/channels/gn/messages" && c.body.as_ref().and_then(|b| b["content"].as_str()).is_some_and(|x| x.contains("it's on!")))
                    .count();
                check(n.stage == "set" && n.event_id.is_some() && on == 1, format!("{n:?} {on}"))
            }
            Self::Renudge => check(n.renudged.as_deref() == Some("ask") && n.nudge_id.is_some(), format!("{n:?}")),
            Self::HoldResumed => {
                let mut v = db::query!("SELECT choice FROM game_night_votes").select_as::<String>().await?;
                v.sort();
                check(n.paused_until.is_none() && n.nudge_id.is_some() && v == ["yes", "yes"], format!("{n:?} {v:?}"))
            }
            Self::LastCall => check(n.warned.as_deref() == Some("ask") && n.nudge_id.is_some(), format!("{n:?}")),
            Self::SplitLastCall => check(n.warned.as_deref() == Some("game") && n.nudge_id.is_some(), format!("{n:?}")),
            Self::LobbyQuestion => {
                let p = one("SELECT state, message_id, posted_at FROM lobby_prompts").await?;
                check(p["state"] == "open" && p["message_id"].is_string() && p["posted_at"] == json!(t), format!("{p}"))
            }
            Self::LobbyAsk => {
                let p = rows("SELECT state, message_id FROM lobby_prompts").await?;
                check(p.len() == 1 && p[0]["state"] == "open" && p[0]["message_id"].is_string(), format!("{p:?}"))
            }
            Self::QuietLine => {
                let r = one("SELECT message_id, line FROM sessions WHERE game = 'World of Warcraft'").await?;
                let posted = r["message_id"].as_str().is_some_and(|m| m != "posting");
                check(posted && r["line"] == "🎮 <@a> and <@b> are in **World of Warcraft** → <#wow>", format!("{r}"))
            }
            Self::ReadyRoom => room_made().await?,
            Self::AutoMove => {
                let p: Vec<Value> = rows("SELECT state FROM lobby_prompts").await?.into_iter().map(|r| r["state"].clone()).collect();
                if p == [json!("moved")] { room_made().await? } else { Err(format!("{p:?}")) }
            }
            Self::Pick => {
                let p = one("SELECT state FROM lobby_prompts").await?;
                if p["state"] == "picked" { room_made().await? } else { Err(format!("{p}")) }
            }
            Self::PullIn => {
                let pulled = one("SELECT pulled FROM rooms").await?["pulled"].clone();
                let notes = count("fleeting").await?;
                check(pulled == json!(["a"]) && notes == 1, format!("{pulled} {notes}"))
            }
            Self::LobbyClosed => {
                let p = one("SELECT state FROM lobby_prompts").await?;
                check(p["state"] == "expired", format!("{p}"))
            }
            Self::SessionWrapped => {
                let r = one("SELECT finished, counted, line FROM sessions").await?;
                let plays = db::query!("SELECT plays FROM games WHERE name = 'Valheim'::citext").select_as::<i32>().await?;
                let ok = r["finished"] == json!(true) && r["counted"] == json!(true) && r["line"] == "🎮 <@a> and <@b> played **Valheim** for 15 min" && plays == [1];
                check(ok, format!("{r} {plays:?}"))
            }
            Self::EarlyStart => {
                let plays = db::query!("SELECT plays FROM games WHERE name = 'R.E.P.O.'::citext").select_as::<i32>().await?;
                check(n.reminded && n.start_at == Some(t) && plays == [3], format!("{n:?} {plays:?}"))
            }
            Self::Room => {
                let r = rows("SELECT game, channel_id FROM rooms").await?;
                let made = r.len() == 1 && r[0]["game"] == "Palworld" && r[0]["channel_id"].as_str().is_some_and(|c| !c.starts_with("pending:"));
                check(made, format!("{r:?}"))
            }
            Self::WeeklyRecap => periods(&["games-week:2026-11-02"]).await?,
            Self::MemeCallOut => periods(&["meme-shame:2026-11-06", "meme-shamed:b:2026-11-06"]).await?,
            Self::MemeOfTheWeek => periods(&["week:2026-11-08"]).await?,
            Self::Sweep => {
                let r = one("SELECT message_id FROM game_nights").await?;
                check(r.is_object() && r["message_id"].is_null(), format!("{r}"))
            }
            Self::DailyMeme => {
                let r = one("SELECT post_kind, message_id FROM memes").await?;
                check(r["post_kind"] == "daily" && r["message_id"].is_string(), format!("{r}"))
            }
            Self::NewsCard => {
                let r = one("SELECT state, message_id FROM news_stories").await?;
                check(r["state"] == "posted" && r["message_id"].as_str().is_some_and(|m| m != "posting"), format!("{r}"))
            }
            Self::BacktestCard => {
                let claims: Vec<Value> = rows("SELECT value->>'message_id' AS message_id FROM news_cache WHERE key LIKE 'bt:posted:%'").await?.into_iter().map(|r| json!(r["message_id"] == "posting")).collect();
                check(claims == [json!(false)], format!("{claims:?}"))
            }
        })
    }
}

const TRIO: [&str; 3] = ["a", "b", "c"];

/// Who's where, as live.rs hands it over.
fn seats(list: &[(&str, Option<&str>)]) -> Where {
    list.iter().map(|(u, c)| ((*u).to_owned(), c.map(str::to_owned))).collect()
}

/// Every row of a query, as JSON.
async fn rows(query: &str) -> laravel::Result<Vec<Value>> {
    let rows = db::default_connection()?.query(sqlx::AssertSqlSafe(format!("SELECT (to_jsonb(r))::text AS row FROM ({query}) r"))).select().await?;
    rows.iter().map(|r| Ok(serde_json::from_str(&r.try_get::<String>("row")?).unwrap_or(Value::Null))).collect()
}

/// The first row (`Null`: none).
async fn one(query: &str) -> laravel::Result<Value> {
    Ok(rows(query).await?.into_iter().next().unwrap_or(Value::Null))
}

async fn count(table: &str) -> laravel::Result<usize> {
    Ok(rows(&format!("SELECT * FROM {table}")).await?.len())
}

/// World of Warcraft on the list (games isn't emptied between this file's tests).
async fn wow() -> laravel::Result<()> {
    db::query!("INSERT INTO games (name, emoji, added_at) VALUES ('World of Warcraft', '🐉', '2026-11-03') ON CONFLICT DO NOTHING").insert().await?;
    Ok(())
}

/// World of Warcraft's room made, its placeholder replaced (`roomMade`).
async fn room_made() -> laravel::Result<Result<(), String>> {
    let r = rows("SELECT channel_id FROM rooms WHERE game = 'World of Warcraft'::citext").await?;
    let made = r.first().and_then(|r| r["channel_id"].as_str()).is_some_and(|c| !c.starts_with("pending:"));
    Ok(check(made, format!("{r:?}")))
}

fn check(ok: bool, what: String) -> Result<(), String> {
    if ok { Ok(()) } else { Err(what) }
}

/// 22:30 that night, a time pick.
fn locked_at() -> i64 {
    app::clock::parse_ms("2026-11-10T20:30:00Z") / 1000
}

async fn night() -> laravel::Result<app::gamenight::Night> {
    Ok(app::gamenight::store::night(DAY).await?.unwrap_or_default())
}

/// `night_attendance` as (state, eta, has a slip).
async fn attendance() -> laravel::Result<Vec<(String, Option<i64>, bool)>> {
    #[derive(db::FromRow)]
    struct A {
        state: String,
        eta: Option<i64>,
        message_id: Option<String>,
    }
    Ok(db::query!("SELECT state, eta, message_id FROM night_attendance").select_as::<A>().await?.into_iter().map(|a| (a.state, a.eta, a.message_id.is_some())).collect())
}

/// (these tables aren't emptied between this file's tests: each case clears what it uses)
async fn fresh() -> laravel::Result<()> {
    for t in ["recaps", "votes", "memes", "roast_bags", "ready_rooms", "fleeting", "game_night_votes"] {
        sql(&format!("DELETE FROM {t}")).await?;
    }
    Ok(())
}

/// Voting opened 2 h 40 min ago: 20 minutes to the 3-hour deadline, inside the last 30.
async fn warning_night(t: i64, stage: &str, votes: &[(&str, &str)]) -> laravel::Result<()> {
    sql("DELETE FROM game_night_votes").await?; // (not emptied between this file's tests)
    let stage_at = t - 9600;
    db::query!("INSERT INTO game_nights (day, stage, message_id, stage_at, started_by) VALUES ({DAY}, {stage}, 'card', {stage_at}, 'a')").insert().await?;
    for &(u, c) in votes {
        db::query!("INSERT INTO game_night_votes (day, stage, user_id, choice, voted_at) VALUES ({DAY}, {stage}, {u}, {c}, 'x')").insert().await?;
    }
    Ok(())
}

/// A statement held in the database (`hold`): returned once it's in flight.
async fn hold_db(on: Trig) -> laravel::Result<()> {
    sql("CREATE OR REPLACE FUNCTION qa_hold() RETURNS trigger AS $$ BEGIN PERFORM set_config('application_name', 'qa_hold ' || current_schema(), true); PERFORM pg_sleep(0.3); RETURN NEW; END $$ LANGUAGE plpgsql").await?;
    let when = on.when.map(|w| format!("WHEN ({w})")).unwrap_or_default();
    sql(&format!("CREATE TRIGGER qa_hold BEFORE {} ON {} FOR EACH ROW {when} EXECUTE FUNCTION qa_hold()", on.op, on.table)).await
}

async fn in_flight_db(on: Trig) -> laravel::Result<()> {
    let schema = db::query!("SELECT current_schema()::text").select_as::<String>().await?.into_iter().next().unwrap_or_default();
    let app_name = format!("qa_hold {schema}");
    let like = format!("%{}%", on.table);
    for _ in 0..300 {
        let n = db::query!("SELECT count(*)::int FROM pg_stat_activity WHERE wait_event = 'PgSleep' AND application_name = {app_name} AND query ILIKE {like}").scalar::<i32>().await?;
        if n.unwrap_or(0) > 0 {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Err(laravel::Error::msg(format!("the {} on {} never ran", on.op, on.table)))
}

/// Run the sequence, interrupt it at `step`, let the step finish, and wait for its task to end.
async fn interrupt_at(s: &Scenario, seq: Seq, step: Step) -> laravel::Result<Arc<Pending>> {
    seq.setup(s).await?;
    let held = match step {
        Step::Claim => Some(seq.claim()),
        Step::Record => seq.record(),
        _ => None,
    };
    if let Some(on) = held {
        hold_db(on).await?;
    }
    // the post held by the stub: it answers 300 ms after it arrives
    let arrived = Arc::new(AtomicBool::new(false));
    if step == Step::Post {
        let (method, path) = seq.post();
        let seen = arrived.clone();
        s.answer_with(move |c| {
            if c.method != method || c.path != path {
                return seq.answer(c); // (its own answers still answer everything else)
            }
            seen.store(true, Ordering::SeqCst);
            Some(Reply::json(json!({ "id": "held-post" })).after(Duration::from_millis(300)))
        });
    }
    let later = Arc::new(Pending::default());
    let task = seq.run(s, later.clone()).await;
    let waited = match (held, step) {
        (Some(on), _) => in_flight_db(on).await,
        (None, Step::Post) => {
            let t0 = Instant::now();
            while !arrived.load(Ordering::SeqCst) && t0.elapsed() < Duration::from_secs(3) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            if arrived.load(Ordering::SeqCst) { Ok(()) } else { Err(laravel::Error::msg("the post never went out")) }
        }
        _ => Ok(()),
    };
    task.abort();
    let _ = task.await;
    if let Some(on) = held {
        sql(&format!("DROP TRIGGER IF EXISTS qa_hold ON {}", on.table)).await?;
    }
    waited?;
    Ok(later)
}

/// Hold `on` in the database, let `task` reach it, abort the task there, and drop the hold.
async fn held_through(on: Trig, start: impl FnOnce() -> tokio::task::JoinHandle<()>) -> laravel::Result<()> {
    hold_db(on).await?;
    let task = start();
    let waited = in_flight_db(on).await;
    task.abort();
    let _ = task.await;
    sql(&format!("DROP TRIGGER IF EXISTS qa_hold ON {}", on.table)).await?;
    waited
}

/// Node's interrupt waited for the protected region; here it's waited for (up to 10 s).
async fn until_done(mut done: impl AsyncFnMut() -> laravel::Result<Result<(), String>>) -> laravel::Result<()> {
    let t0 = Instant::now();
    loop {
        match done().await? {
            Ok(()) => return Ok(()),
            Err(what) if t0.elapsed() > Duration::from_secs(10) => {
                panic!("not everything is done: {what}")
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
        }
    }
}

/// The four (or three) scenarios of one sequence (`define`).
async fn define(h: &mut Harness, name: &str, seq: Seq) {
    h.scenario(&format!("{name}: interrupted before its claim, nothing is done"), async |s| {
        interrupt_at(s, seq, Step::Before).await?;
        seq.nothing(s).await
    })
    .await;
    let steps: &[Step] = if seq.record().is_some() { &[Step::Claim, Step::Post, Step::Record] } else { &[Step::Claim, Step::Post] };
    for &step in steps {
        h.scenario(&format!("{name}: interrupted during the {}, everything is done, once", step.name()), async |s| {
            let later = interrupt_at(s, seq, step).await?;
            // the protected region goes on in its own task: wait for it to land (its post out too),
            // then a moment more, for a second post that shouldn't come
            let (method, path) = seq.post();
            let posted = || s.calls().iter().filter(|c| c.method == method && c.path == path).count();
            let t0 = Instant::now();
            loop {
                later.settle().await;
                match seq.everything(s).await? {
                    Ok(()) if posted() > 0 => break,
                    Ok(()) if t0.elapsed() > Duration::from_secs(10) => break,
                    Err(what) if t0.elapsed() > Duration::from_secs(10) => {
                        panic!("not everything is done: {what}")
                    }
                    _ => tokio::time::sleep(Duration::from_millis(50)).await,
                }
            }
            tokio::time::sleep(Duration::from_millis(400)).await;
            later.settle().await;
            let calls: Vec<String> = s.calls().iter().map(|c| format!("{} {}", c.method, c.path)).collect();
            assert_eq!(calls.iter().filter(|c| **c == format!("{method} {path}")).count(), 1, "{name} {}: {calls:?}", step.name());
            Ok(())
        })
        .await;
    }
}

/// The recaps claimed, sorted.
async fn periods(want: &[&str]) -> laravel::Result<Result<(), String>> {
    let mut got: Vec<String> = db::query!("SELECT period FROM recaps").select_as::<String>().await?;
    got.sort();
    Ok(check(got == want, format!("{got:?}")))
}

/// (the meme jobs' tables: each case clears what it uses)
async fn fresh_memes() -> laravel::Result<()> {
    for t in ["recaps", "votes", "memes"] {
        sql(&format!("DELETE FROM {t}")).await?;
    }
    Ok(())
}

/// The bot's News with its configuration changed for one call (`Layer.fresh(News.layer)`).
async fn news_with(s: &Scenario, change: impl FnOnce(&mut AppConfig)) -> Arc<News> {
    let mut config: AppConfig = (*s.service::<AppConfig>().await).clone();
    change(&mut config);
    let clock: app::clock::Clock = (*s.service::<app::clock::Clock>().await).clone();
    let outbound: Arc<dyn Outbound> = s.service::<dyn Outbound>().await.into();
    let reddit = Arc::new(RedditNews::new(&config, outbound.clone(), clock.clone()));
    Arc::new(News::new(
        config,
        clock,
        outbound,
        s.service::<dyn DiscordApi>().await.into(),
        reddit,
        s.service::<Alerts>().await.into(),
        s.service::<Background>().await.into(),
        s.service::<LocalTime>().await.into(),
    ))
}

/// The outside writer's write-up of `story` (`{id, day?}`), posted as its card.
async fn article(news: Option<&News>, story: Value) -> Result<(), String> {
    let mut v = json!({
        "headline": "Dungeon XP cut for boosted runs",
        "what": "Blizzard lowered XP from boosted dungeon runs.",
        "mood": { "label": "mostly against", "line": "Most are against it.", "takes": ["It hits friends levelling together.", "Some say it was overdue."] },
        "why": "Dungeons together pay less if one of us runs ahead.",
    });
    if let (Some(o), Some(extra)) = (v.as_object_mut(), story.as_object()) {
        o.extend(extra.clone());
    }
    let input = ArticleInput::decode(&v)?;
    news.expect("its News").article_for(&input).await.map(|_| ()).map_err(|e| format!("{e:?}"))
}

/// /meme, from a.
fn meme_command() -> Value {
    json!({ "type": 2, "token": "tok", "data": { "name": "meme" }, "member": { "user": { "id": "a", "username": "a" } } })
}

#[test]
#[allow(clippy::too_many_lines)]
fn interruption() {
    let options = Options {
        tables: vec!["lobby_prompts", "sessions", "night_attendance", "voice_segments", "rooms", "game_nights", "chases"],
        discord: Some(Stub { first_id: 20000, routes: vec![no_voice_state(), lobby_only()], ..Stub::default() }),
        clock: ClockMode::At("2026-11-10T19:00:00Z"), // Tuesday 21:00 in Vilnius
        ..Options::default()
    };
    Harness::run("interruption.test.json", options, async |h| {
        define(h, "a new game room (placeholder → channel → its id)", Seq::Room).await;
        define(h, "the Lobby question (claim → post → its message id)", Seq::LobbyQuestion).await;
        define(h, "a late slip (the ETA → the slip → its id)", Seq::EtaSlip).await;
        define(h, "a session's quiet line (claim → post → its message id)", Seq::QuietLine).await;
        define(h, "the game-night card (the day's claim → the card → its message id)", Seq::Card).await;
        define(h, "the start (its claim → the start ping → the night counted as played)", Seq::Start).await;
        define(h, "the roast (the due roasts read → its claim → the roast)", Seq::Roast).await;
        define(h, "the late watcher's slip (its claim → the slip → its id)", Seq::WatcherSlip).await;
        define(h, "the weekly recap (its claim → the recap)", Seq::WeeklyRecap).await;
        define(h, "the meme call-out (the day's claim → the person's claim → the call-out)", Seq::MemeCallOut).await;
        define(h, "the 03:00 sweep (its claim → the deletes → the cleared ids)", Seq::Sweep).await;
        define(h, "a room got ready ahead (its claim → the room → its id)", Seq::ReadyRoom).await;
        define(h, "an auto-move (its claim → the room → its id)", Seq::AutoMove).await;
        define(h, "a pull-in (its claim → the move → the note)", Seq::PullIn).await;
        define(h, "a pick on the Lobby question (the pick → the room → its id)", Seq::Pick).await;
        define(h, "a night locked in (the stage → the event → its id → the ping)", Seq::LockedIn).await;
        define(h, "a re-nudge (its claim → the ping → its id)", Seq::Renudge).await;
        define(h, "the daily meme (its claim → the post → its id)", Seq::DailyMeme).await;
        define(h, "the Meme of the Week (its claim → the post)", Seq::MemeOfTheWeek).await;
        h.scenario("a name the news writer placed: interrupted while its answer is written, the alias is written too (phase 5 audit)", async |s| {
            sql("DELETE FROM game_aliases").await?;
            sql("DELETE FROM activity_guesses").await?;
            wow().await?;
            let sp: Arc<Spontaneous> = s.service::<Spontaneous>().await.into();
            let t = now(s).await;
            assert_eq!(sp.learn(&["World of Warcraft: Forever".to_owned()], Some(t)).await.map_err(|e| laravel::Error::msg(e.js()))?, ["World of Warcraft: Forever"]);
            held_through(trig("activity_guesses", "UPDATE", Some("NEW.answered")), move || {
                laravel::task::spawn(async move {
                    let _ = sp.place("World of Warcraft: Forever", Some("World of Warcraft"), None).await;
                })
            })
            .await?;
            until_done(async || {
                let g: Vec<Value> = rows("SELECT activity, answered FROM activity_guesses").await?.into_iter().map(|r| json!([r["activity"], r["answered"]])).collect();
                let a: Vec<Value> = rows("SELECT activity, game FROM game_aliases").await?.into_iter().map(|r| json!([r["activity"], r["game"]])).collect();
                Ok(check(g == [json!(["World of Warcraft: Forever", true])] && a == [json!(["World of Warcraft: Forever", "World of Warcraft"])], format!("{g:?} {a:?}")))
            })
            .await
        })
        .await;
        define(h, "the Lobby question (its claim → the question → its id)", Seq::LobbyAsk).await;
        define(h, "the Lobby question closed when the gathering ends (its claim → the message gone)", Seq::LobbyClosed).await;
        define(h, "an ETA on a late slip (the ETA → the slip → its id)", Seq::EtaOnSlip).await;
        define(h, "a hold resumed (its claim → the re-ask ping → its id)", Seq::HoldResumed).await;
        define(h, "the last call (its claim → the ping → its id)", Seq::LastCall).await;
        define(h, "a split's last call (its claim → the ping → its id)", Seq::SplitLastCall).await;
        define(h, "an unplanned session wrapped up (its claim → the count → the line)", Seq::SessionWrapped).await;
        h.scenario("an unplanned session counted: interrupted during its claim, the play is counted too (phase 7 audit)", async |s| {
            sql("DELETE FROM sessions").await?;
            db::query!("INSERT INTO games (name, emoji, added_at, plays) VALUES ('Valheim', '🪓', '2026-11-03', 0) ON CONFLICT DO NOTHING").insert().await?;
            let plays = || async { Ok::<_, laravel::Error>(db::query!("SELECT plays FROM games WHERE name = 'Valheim'::citext").select_as::<i32>().await?.first().copied().unwrap_or(-1)) };
            let before = plays().await?;
            let t = now(s).await;
            let made = t - 86400;
            db::query!("INSERT INTO rooms (channel_id, game, created_at) VALUES ('val', 'Valheim', {made}) ON CONFLICT DO NOTHING").insert().await?;
            // together for 11 minutes already, its line posted: the next look counts it
            let (began, active, who) = (t - 700, t - 660, r#"["a","b"]"#);
            db::query!(
                "INSERT INTO sessions (day, game, channel_id, started_at, active_since, who, message_id, line) VALUES ({DAY}, 'Valheim', 'val', {began}, {active}, {who}::jsonb, 'line-c', 'x')"
            )
            .insert()
            .await?;
            let sp: Arc<Spontaneous> = s.service::<Spontaneous>().await.into();
            held_through(trig("sessions", "UPDATE", Some("NEW.counted AND NOT OLD.counted")), move || {
                laravel::task::spawn(async move {
                    let _ = sp.react(&seats(&[("a", Some("val")), ("b", Some("val"))]), Some(t), None).await;
                })
            })
            .await?;
            until_done(async || {
                let counted = one("SELECT counted FROM sessions").await?["counted"].clone();
                let now_plays = plays().await?;
                Ok(check(counted == json!(true) && now_plays == before + 1, format!("{counted} {now_plays}")))
            })
            .await
        })
        .await;
        h.scenario("/meme: interrupted during its claim, the reply's message id is still recorded (phase 7 audit)", async |s| {
            fresh_memes().await?;
            db::query!("INSERT INTO memes (id, title, image, link, author, published, ingested_at, rank) VALUES ('t3_ask', 't3_ask', 'i', 'l', 'u', '2026-11-07T08:00:00Z', 'x', 1)").insert().await?;
            let x: Arc<Interactions> = s.service::<Interactions>().await.into();
            held_through(trig("memes", "UPDATE", Some("OLD.post_kind IS NULL AND NEW.post_kind IS NOT NULL")), move || {
                laravel::task::spawn(async move {
                    let _ = x.handle(&meme_command()).await;
                })
            })
            .await?;
            // the record runs after the reply
            until_done(async || {
                let _ = s.settle().await;
                let r = one("SELECT post_kind, requested_by, message_id FROM memes").await?;
                Ok(check(r["post_kind"] == "request" && r["requested_by"] == "a" && r["message_id"].is_string(), format!("{r}")))
            })
            .await
        })
        .await;
        h.scenario("/meme: its reply's message id is recorded even when the background work is cut off during the lookup (phase 7 audit)", async |s| {
            fresh_memes().await?;
            db::query!("INSERT INTO memes (id, title, image, link, author, published, ingested_at, rank) VALUES ('t3_bg', 't3_bg', 'i', 'l', 'u', '2026-11-07T08:00:00Z', 'x', 1)").insert().await?;
            // the reply's message is looked up in the background, after the reply: hold that lookup
            let arrived = Arc::new(AtomicBool::new(false));
            let seen = arrived.clone();
            s.answer_with(move |c| {
                (c.method == "GET" && c.path.ends_with("/messages/@original")).then(|| {
                    seen.store(true, Ordering::SeqCst);
                    Reply::json(json!({ "id": "meme-msg", "channel_id": "c" })).after(Duration::from_millis(50))
                })
            });
            let x: Arc<Interactions> = s.service::<Interactions>().await.into();
            let _ = x.handle(&meme_command()).await;
            let t0 = Instant::now();
            while !arrived.load(Ordering::SeqCst) && t0.elapsed() < Duration::from_secs(3) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            assert!(arrived.load(Ordering::SeqCst), "the lookup never went out");
            // shutdown's drain runs out of time: what's left in the background is cut off
            s.service::<Background>().await.drain(Duration::from_millis(1)).await;
            until_done(async || {
                let _ = s.settle().await;
                let r = one("SELECT post_kind, message_id FROM memes").await?;
                Ok(check(r["post_kind"] == "request" && r["message_id"] == "meme-msg", format!("{r}")))
            })
            .await?;
            s.answer_with(|_| None);
            Ok(())
        })
        .await;
        define(h, "the early start (its claim, the start moved to now → the silent line → the night counted as played)", Seq::EarlyStart).await;
        define(h, "a WoW news card (its claim → the post → its id)", Seq::NewsCard).await;
        define(h, "a backtest card posted on the test bot (its claim → the post → its id)", Seq::BacktestCard).await;
        h.scenario("🐦 the lone early bird: interrupted during its claim, the line is still queued (once per night, never claimed and lost)", async |s| {
            let v: Arc<BotVoice> = s.service::<BotVoice>().await.into();
            let t = now(s).await;
            let result = async {
                v.toggle("a").await?; // on (this file has no BOT_VOICE)
                let start = t + 2 * 3600;
                db::query!("INSERT INTO game_nights (day, stage, game, start_at, message_id) VALUES ({DAY}, 'set', 'R.E.P.O.', {start}, 'card')").insert().await?;
                let since = t - 3600;
                db::query!("INSERT INTO voice_segments (user_id, channel_id, started_at, last_seen) VALUES ('a', 'lobby', {since}, {t})").insert().await?;
                let term = Speech::run(&*v).await;
                let bird = v.clone();
                let held = held_through(trig("lone_birds", "INSERT", None), move || {
                    laravel::task::spawn(async move {
                        let _ = bird.early_bird(&seats(&[("a", Some("lobby"))]), t).await;
                    })
                })
                .await;
                let checked = async {
                    held?;
                    until_done(async || {
                        let birds: Vec<Value> = rows("SELECT day, user_id FROM lone_birds").await?.into_iter().map(|r| json!([r["day"], r["user_id"]])).collect();
                        let queued = s.logs().iter().any(|l| l.contains("voice: queued early bird for lobby"));
                        Ok(check(birds == [json!([DAY, "a"])] && queued, format!("{birds:?} {queued}")))
                    })
                    .await?;
                    assert_eq!(v.early_bird(&seats(&[("a", Some("lobby"))]), t + 60).await?, None); // and not again
                    Ok::<(), laravel::Error>(())
                }
                .await;
                term.close().await;
                checked
            }
            .await;
            // this file's later tests see none of it
            let _ = sql("DELETE FROM lone_birds").await;
            let _ = sql("DELETE FROM roast_bags WHERE pool = 'voice:early'").await;
            let _ = sql("DELETE FROM settings WHERE key = 'bot_voice'").await;
            result
        })
        .await;
    });
}
