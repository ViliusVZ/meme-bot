//! Port of `bot/test/live-clock.test.ts` (no recording), under TestClock: voice events are handled
//! one at a time, in order; one failing event alerts and the next is still handled; a replaced
//! timer never fires; a room's wrap-up fires exactly at its grace period; the heartbeat runs every
//! minute while anyone's in voice. Real Presence, stand-ins for what Live calls (its hooks).
//! Scenario names are the Node `it()`s, under `describe("Live (TestClock)")`.

mod runtime_support;

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use app::alerts::{Alerts, Problem};
use app::background::Background;
use app::clock::{Clock, parse_ms};
use app::config::AppConfig;
use app::live::{Live, LiveHooks, RoomCheck, Watching, Where};
use app::presence::Presence;
use app::testing::logs::Logs;
use async_trait::async_trait;
use runtime_support::{Notes, adjust, app_at, failed, flush, set_time};

const T0: &str = "2026-11-10T19:00:00Z";

fn t0() -> i64 {
    parse_ms(T0)
}

fn sec(ms: i64) -> i64 {
    ms.div_euclid(1000)
}

type BirdFn = Arc<dyn Fn(i64) -> Option<i64> + Send + Sync>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Leave {
    Quick,
    /// Takes 2 s to record (to see whether the next event waits for it).
    Slow,
    /// Dies (a bug).
    Dies,
}

#[derive(Default)]
struct Stand {
    /// How a's leave goes (everyone else's is quick).
    leave_a: Option<Leave>,
    /// The wrap-up due after each room check, in turn (unix seconds; None: none).
    due: Vec<Option<i64>>,
    bird: Option<BirdFn>,
}

struct Hooks {
    stand: Stand,
    clock: Clock,
    log: Notes<String>,
    checks: Notes<i64>,
    tracks: Notes<i64>,
}

#[async_trait]
impl LiveHooks for Hooks {
    async fn left_room(&self, room: &str, _at: i64) -> Result<(), Problem> {
        let user = &room[5..]; // rooms are named "room-<user>"
        self.log.push(format!("leave {user}"));
        if user == "a" {
            match self.stand.leave_a.unwrap_or(Leave::Quick) {
                Leave::Quick => {}
                Leave::Slow => self.clock.sleep(Duration::from_secs(2)).await,
                Leave::Dies => panic!("a bug"),
            }
        }
        self.log.push(format!("left {user}"));
        Ok(())
    }

    async fn track(&self, _where: &Where, _at: i64) -> Result<(), Problem> {
        self.tracks.push(self.clock.now_ms());
        Ok(())
    }

    async fn check_rooms(&self, _occupied: &BTreeSet<String>) -> Result<RoomCheck, Problem> {
        self.checks.push(self.clock.now_ms());
        let n = self.checks.len();
        let due = &self.stand.due;
        let next_due = if due.is_empty() { None } else { due[n.min(due.len()) - 1] };
        Ok(RoomCheck { archived: vec![], next_due })
    }

    async fn early_bird(&self, _where: &Where, t: i64) -> Result<Option<i64>, Problem> {
        Ok(self.stand.bird.as_ref().and_then(|f| f(t)))
    }
}

struct Setup {
    live: Live,
    presence: Arc<Presence>,
    hooks: Arc<Hooks>,
}

async fn setup(app: &laravel::Application, stand: Stand) -> Setup {
    let clock = (*app.resolve::<Clock>().await).clone();
    let mut config = (*app.resolve::<AppConfig>().await).clone();
    config.players = vec!["a".into(), "b".into(), "c".into()];
    config.lobby_channel_id = "lobby".into();
    let presence = Arc::new(Presence::new(clock.clone()));
    let hooks = Arc::new(Hooks { stand, clock: clock.clone(), log: Notes::default(), checks: Notes::default(), tracks: Notes::default() });
    let alerts: Arc<Alerts> = app.resolve::<Alerts>().await.into();
    let background: Arc<Background> = app.resolve::<Background>().await.into();
    let live = Live::new(config, presence.clone(), hooks.clone(), alerts, background, clock);
    Setup { live, presence, hooks }
}

fn states(list: &[(&str, &str)]) -> Vec<(String, Option<String>)> {
    list.iter().map(|(u, c)| ((*u).to_owned(), Some((*c).to_owned()))).collect()
}

/// Live watching (subscribed before anything moves); the snapshot says who's where to begin with.
async fn watching(s: &Setup, start: &[(&str, &str)]) -> Watching {
    let w = s.live.watch();
    s.presence.snapshot(&states(start));
    flush().await;
    w
}

/// "voice events are handled one at a time, in order"
#[tokio::test]
async fn voice_events_are_handled_one_at_a_time_in_order() {
    let (app, test) = app_at(T0);
    app.scope(async || {
        let s = setup(&app, Stand { leave_a: Some(Leave::Slow), ..Stand::default() }).await;
        let w = watching(&s, &[("a", "room-a"), ("b", "room-b")]).await;
        s.presence.update("a", None); // takes 2 s to record
        s.presence.update("b", None);
        s.presence.update("a", Some("room-a"));
        s.presence.update("a", None);
        adjust(&test, Duration::from_secs(10)).await;
        assert_eq!(s.hooks.log.get(), ["leave a", "left a", "leave b", "left b", "leave a", "left a"]);
        w.close().await;
    })
    .await;
}

/// "one failing event alerts, and the next one is still handled"
#[tokio::test]
async fn one_failing_event_alerts_and_the_next_one_is_still_handled() {
    let (app, test) = app_at(T0);
    let logs = Logs::default();
    let _guard = logs.capture();
    app.scope(async || {
        let s = setup(&app, Stand { leave_a: Some(Leave::Dies), ..Stand::default() }).await;
        let w = watching(&s, &[("a", "room-a"), ("b", "room-b")]).await;
        s.presence.update("a", None);
        s.presence.update("b", None);
        adjust(&test, Duration::from_secs(1)).await;
        assert_eq!(failed(&logs), ["live voice (voice change)"]);
        assert_eq!(s.hooks.log.get(), ["leave a", "leave b", "left b"]);
        w.close().await;
    })
    .await;
}

/// "a room's wrap-up fires exactly at its grace period, never before"
#[tokio::test]
async fn a_rooms_wrap_up_fires_exactly_at_its_grace_period_never_before() {
    let (app, test) = app_at(T0);
    app.scope(async || {
        let s = setup(&app, Stand { due: vec![Some(sec(t0()) + 900)], ..Stand::default() }).await;
        let w = watching(&s, &[("a", "room-a")]).await;
        s.presence.update("a", None);
        flush().await;
        let before = s.hooks.checks.len();
        set_time(&test, t0() + 900_499).await;
        assert_eq!(s.hooks.checks.len(), before);
        set_time(&test, t0() + 900_500).await; // the timer aims half a second past, so it's never early
        assert_eq!(s.hooks.checks.get()[before..], [t0() + 900_500]);
        w.close().await;
    })
    .await;
}

/// "a replaced wrap-up timer never fires"
#[tokio::test]
async fn a_replaced_wrap_up_timer_never_fires() {
    let (app, test) = app_at(T0);
    app.scope(async || {
        // the first checks see a wrap-up due at +15 min; once b leaves too, the next is due at +30 min
        let first = Some(sec(t0()) + 900);
        let s = setup(&app, Stand { due: vec![first, first, first, Some(sec(t0()) + 1800)], ..Stand::default() }).await;
        let w = watching(&s, &[("a", "room-a"), ("b", "room-b")]).await;
        s.presence.update("a", None);
        adjust(&test, Duration::from_secs(5 * 60)).await;
        s.presence.update("b", None); // its check replaces the timer
        flush().await;
        let before = s.hooks.checks.len();
        set_time(&test, t0() + 1_000_000).await; // past the first timer's time
        let after = s.hooks.checks.get();
        assert!(after[before..].iter().all(|t| *t >= t0() + 1_800_500), "checks at {:?}", after[before..].iter().map(|t| (t - t0()) / 1000).collect::<Vec<_>>());
        set_time(&test, t0() + 1_800_500).await;
        assert_eq!(s.hooks.checks.get()[before..], [t0() + 1_800_500]);
        w.close().await;
    })
    .await;
}

/// "the heartbeat runs every minute while anyone's in voice, and stops when nobody is"
#[tokio::test]
async fn the_heartbeat_runs_every_minute_while_anyones_in_voice_and_stops_when_nobody_is() {
    let (app, test) = app_at(T0);
    app.scope(async || {
        let s = setup(&app, Stand::default()).await;
        let w = watching(&s, &[("a", "room-a")]).await;
        let start = s.hooks.tracks.len();
        adjust(&test, Duration::from_secs(3 * 60)).await;
        let beats = s.hooks.tracks.len() - start;
        assert!(beats >= 3, "{beats} tracks in 3 minutes");
        s.presence.update("a", None);
        flush().await;
        let after = s.hooks.tracks.len();
        adjust(&test, Duration::from_secs(5 * 60)).await;
        assert_eq!(s.hooks.tracks.len(), after); // nobody's here: no beats
        w.close().await;
    })
    .await;
}

/// "only the players' moves are handled"
#[tokio::test]
async fn only_the_players_moves_are_handled() {
    let (app, test) = app_at(T0);
    app.scope(async || {
        let s = setup(&app, Stand::default()).await;
        let w = watching(&s, &[("x", "room-x")]).await;
        s.presence.update("x", None); // someone else on the server
        adjust(&test, Duration::from_secs(1)).await;
        assert_eq!(s.hooks.log.get(), Vec::<String>::new());
        w.close().await;
    })
    .await;
}

/// "when the term ends, what's queued is still handled"
#[tokio::test]
async fn when_the_term_ends_whats_queued_is_still_handled() {
    let (app, test) = app_at(T0);
    app.scope(async || {
        let s = setup(&app, Stand { leave_a: Some(Leave::Slow), ..Stand::default() }).await;
        let term = s.live.watch();
        s.presence.snapshot(&states(&[("a", "room-a"), ("b", "room-b")]));
        flush().await;
        s.presence.update("a", None); // takes 2 s
        s.presence.update("b", None); // queued behind it
        flush().await;
        let ending = laravel::task::spawn(term.close());
        adjust(&test, Duration::from_secs(5)).await;
        ending.await.unwrap();
        assert_eq!(s.hooks.log.get(), ["leave a", "left a", "leave b", "left b"]);
    })
    .await;
}

/// "🐦 the early bird is asked on every change, and again exactly when it said it's due"
#[tokio::test]
async fn the_early_bird_is_asked_on_every_change_and_again_exactly_when_it_said_its_due() {
    let (app, test) = app_at(T0);
    let logs = Logs::default();
    let _guard = logs.capture();
    app.scope(async || {
        let asked: Arc<Mutex<Vec<i64>>> = Arc::default();
        let due = sec(t0()) + 6 * 60 + 20; // 6 min 20 s alone (off the minute heartbeats)
        let a = asked.clone();
        let bird: BirdFn = Arc::new(move |t| {
            a.lock().unwrap().push(t - sec(t0()));
            (t < due).then_some(due)
        });
        let s = setup(&app, Stand { bird: Some(bird), ..Stand::default() }).await;
        let _w = watching(&s, &[("a", "lobby")]).await;
        assert!(asked.lock().unwrap().contains(&0)); // asked as soon as a's there
        let before = asked.lock().unwrap().len();
        adjust(&test, Duration::from_secs(6 * 60)).await; // the minute heartbeats ask too
        assert!(asked.lock().unwrap().len() > before);
        assert!(!asked.lock().unwrap().contains(&(6 * 60 + 20)));
        adjust(&test, Duration::from_secs(21)).await;
        assert!(asked.lock().unwrap().contains(&(6 * 60 + 20))); // the timer, at the due second (it aims half a second past it)
        assert_eq!(failed(&logs), Vec::<String>::new());
    })
    .await;
}
