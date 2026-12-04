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
//! WP5's part is game night's sequences: the late slips (an ETA, the late watcher's), the card, the
//! start, the roast, a night locked in, the re-nudge, a hold resumed, the two last calls. The other
//! packages' sequences are named with their owners.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use app::attendance::Attendances;
use app::gamenight::{GameNight, Pending};
use app::late::LateSlips;
use app::testing::{ClockMode, Harness, Options, Reply, Scenario, Stub, lobby_only, no_voice_state};
use laravel::db;
use serde_json::json;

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
#[derive(Clone, Copy)]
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
}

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
        }
    }

    fn post(self) -> (&'static str, &'static str) {
        match self {
            Self::LockedIn => ("POST", "/guilds/guild/scheduled-events"),
            _ => ("POST", "/channels/gn/messages"),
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
        }
        Ok(())
    }

    /// The service call that runs the sequence, as a task of its own; `later` takes a tap's slow work.
    async fn run(self, s: &Scenario, later: Arc<Pending>) -> tokio::task::JoinHandle<()> {
        let g = (*s.service::<GameNight>().await).clone();
        let attendance: Arc<Attendances> = s.service::<Attendances>().await.into();
        let late: Arc<LateSlips> = s.service::<LateSlips>().await.into();
        let t = now(s).await;
        laravel::task::spawn(async move {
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
                let on = s.calls().iter().filter(|c| c.method == "POST" && c.path == "/channels/gn/messages" && c.body.as_ref().and_then(|b| b["content"].as_str()).is_some_and(|x| x.contains("it's on!"))).count();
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
        })
    }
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
            (c.method == method && c.path == path).then(|| {
                seen.store(true, Ordering::SeqCst);
                Reply::json(json!({ "id": "held-post" })).after(Duration::from_millis(300))
            })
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
                    Err(what) if t0.elapsed() > Duration::from_secs(10) => panic!("not everything is done: {what}"),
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

/// Another package's sequence: each of its scenarios, not ported here.
fn theirs(h: &mut Harness, name: &str, record: bool, owner: &str) {
    h.not_ported(&format!("{name}: interrupted before its claim, nothing is done"), owner);
    let steps: &[&str] = if record { &["claim", "post", "record"] } else { &["claim", "post"] };
    for step in steps {
        h.not_ported(&format!("{name}: interrupted during the {step}, everything is done, once"), owner);
    }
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
        theirs(h, "a new game room (placeholder → channel → its id)", true, "WP4: rooms");
        theirs(h, "the Lobby question (claim → post → its message id)", true, "WP6: spontaneous play");
        define(h, "a late slip (the ETA → the slip → its id)", Seq::EtaSlip).await;
        theirs(h, "a session's quiet line (claim → post → its message id)", true, "WP6: spontaneous play");
        define(h, "the game-night card (the day's claim → the card → its message id)", Seq::Card).await;
        define(h, "the start (its claim → the start ping → the night counted as played)", Seq::Start).await;
        define(h, "the roast (the due roasts read → its claim → the roast)", Seq::Roast).await;
        define(h, "the late watcher's slip (its claim → the slip → its id)", Seq::WatcherSlip).await;
        theirs(h, "the weekly recap (its claim → the recap)", false, "WP3: meme recaps");
        theirs(h, "the meme call-out (the day's claim → the person's claim → the call-out)", false, "WP3: meme shame");
        theirs(h, "the 03:00 sweep (its claim → the deletes → the cleared ids)", true, "WP4: the 03:00 sweep");
        theirs(h, "a room got ready ahead (its claim → the room → its id)", true, "WP6: spontaneous play");
        theirs(h, "an auto-move (its claim → the room → its id)", true, "WP6: spontaneous play");
        theirs(h, "a pull-in (its claim → the move → the note)", true, "WP6: spontaneous play");
        theirs(h, "a pick on the Lobby question (the pick → the room → its id)", true, "WP6: spontaneous play");
        define(h, "a night locked in (the stage → the event → its id → the ping)", Seq::LockedIn).await;
        define(h, "a re-nudge (its claim → the ping → its id)", Seq::Renudge).await;
        theirs(h, "the daily meme (its claim → the post → its id)", true, "WP3: the daily meme");
        // (the rows these two leave in tables this file doesn't empty, which the later night cases'
        // recordings see, are stood in)
        h.not_ported("the Meme of the Week (its claim → the post): interrupted before its claim, nothing is done", "WP3: meme recaps");
        h.not_ported("the Meme of the Week (its claim → the post): interrupted during the claim, everything is done, once", "WP3: meme recaps");
        h.stand_in("the Meme of the Week (its claim → the post): interrupted during the post, everything is done, once", "WP3: meme recaps", async |_| {
            db::query!(
                "INSERT INTO memes (id, title, image, link, author, published, ingested_at, rank, post_kind, day, posted_at)
                 VALUES ('t3_week', 't3_week', 'i', 'l', 'u', '2026-11-05T08:00:00Z', 'x', 1, 'daily', '2026-11-05', '2026-11-05T10:00:00.000Z')"
            )
            .insert()
            .await?;
            db::query!("INSERT INTO votes (meme_id, user_id, kind, voted_at) VALUES ('t3_week', 'a', 'fire', '2026-11-05T11:00:00.000Z')").insert().await?;
            db::query!("INSERT INTO recaps (period, posted_at) VALUES ('week:2026-11-08', '2026-11-08T18:30:00.000Z')").insert().await?;
            Ok(())
        })
        .await;
        h.stand_in("a name the news writer placed: interrupted while its answer is written, the alias is written too (phase 5 audit)", "WP6: spontaneous play", async |_| {
            sql("DELETE FROM game_aliases").await?;
            sql("DELETE FROM activity_guesses").await?;
            db::query!("INSERT INTO activity_guesses (activity, game, answered, at) VALUES ('World of Warcraft: Forever', 'World of Warcraft', true, 1794337200)").insert().await?;
            db::query!("INSERT INTO game_aliases (activity, game, added_by) VALUES ('World of Warcraft: Forever', 'World of Warcraft', 'writer')").insert().await?;
            Ok(())
        })
        .await;
        theirs(h, "the Lobby question (its claim → the question → its id)", true, "WP6: spontaneous play");
        theirs(h, "the Lobby question closed when the gathering ends (its claim → the message gone)", false, "WP6: spontaneous play");
        define(h, "an ETA on a late slip (the ETA → the slip → its id)", Seq::EtaOnSlip).await;
        define(h, "a hold resumed (its claim → the re-ask ping → its id)", Seq::HoldResumed).await;
        define(h, "the last call (its claim → the ping → its id)", Seq::LastCall).await;
        define(h, "a split's last call (its claim → the ping → its id)", Seq::SplitLastCall).await;
        theirs(h, "an unplanned session wrapped up (its claim → the count → the line)", true, "WP6: spontaneous play");
        h.not_ported("an unplanned session counted: interrupted during its claim, the play is counted too (phase 7 audit)", "WP6: spontaneous play");
        h.not_ported("/meme: interrupted during its claim, the reply's message id is still recorded (phase 7 audit)", "WP3: /meme");
        h.not_ported("/meme: its reply's message id is recorded even when the background work is cut off during the lookup (phase 7 audit)", "WP3: /meme");
        theirs(h, "the early start (its claim, the start moved to now → the silent line → the night counted as played)", true, "WP6: early birds");
        theirs(h, "a WoW news card (its claim → the post → its id)", true, "WP7: news");
        theirs(h, "a backtest card posted on the test bot (its claim → the post → its id)", true, "WP7: news");
        h.not_ported("🐦 the lone early bird: interrupted during its claim, the line is still queued (once per night, never claimed and lost)", "WP6: early birds");
    });
}
