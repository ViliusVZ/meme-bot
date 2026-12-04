//! Port of `bot/test/leadership.test.ts` (no recording): of two copies on one database exactly one
//! leads; when its lock connection is killed its term ends, everything in the term stops, and the
//! other copy takes over. A real database and clock (the lock is Postgres's); stand-ins for what a
//! term runs, so each copy's term can be watched starting and stopping.
//!
//! The database is this file's own (`testing::db`), and every `pg_locks` lookup is limited to it:
//! the test server is shared, and other databases on it hold the same lock number.

mod runtime_support;

use std::sync::Arc;
use std::time::{Duration, Instant};

use app::clock::Clock;
use app::config::AppConfig;
use app::db::LEADER_LOCK;
use app::leadership::{LeadOptions, Leadership, Part, Stop, TermParts};
use app::lifecycle::Lifecycle;
use app::live::Resync;
use app::scheduler::OnStall;
use app::testing::db::FileDb;
use async_trait::async_trait;
use runtime_support::Notes;
use sqlx::Connection as _;

/// What a term runs, as stand-ins that note when each part starts and stops.
struct Stands {
    name: String,
    log: Notes<String>,
    lifecycle: Arc<Lifecycle>,
    /// Note "<part> off, leader <bool>" (the order tests) instead of "<name> <part> on|off".
    order: bool,
    speech: bool,
}

impl Stands {
    fn part(&self, what: &'static str) -> Part {
        if !self.order {
            self.log.push(format!("{} {what} on", self.name));
        }
        let (log, name, lifecycle, order) = (self.log.clone(), self.name.clone(), self.lifecycle.clone(), self.order);
        Part::new(move || async move {
            if order {
                log.push(format!("{what} off, leader {}", lifecycle.leader()));
            } else {
                log.push(format!("{name} {what} off"));
            }
        })
    }
}

#[async_trait]
impl TermParts for Stands {
    async fn live(&self) -> (Part, Resync) {
        (self.part("live"), Arc::new(|| {}))
    }

    async fn speech(&self) -> Part {
        if self.speech { self.part("speech") } else { Part::none() }
    }

    async fn clock(&self, _on_stall: Option<OnStall>) -> Part {
        self.part("clock")
    }

    async fn gateway(&self, _resync: Resync) -> Part {
        self.part("gateway")
    }
}

/// One copy of the bot, as far as leadership goes.
struct Copy {
    lifecycle: Arc<Lifecycle>,
    stop: Stop,
    task: tokio::task::JoinHandle<()>,
}

impl Copy {
    fn start(url: &str, name: &str, log: &Notes<String>, order: bool, speech: bool) -> Self {
        let lifecycle = Arc::new(Lifecycle::default());
        let mut config: AppConfig = app::testing::config_from_env(&app::testing::test_env(Some(url), &[]));
        config.app_name = format!("qa-leader-{name}");
        let parts = Arc::new(Stands { name: name.into(), log: log.clone(), lifecycle: lifecycle.clone(), order, speech });
        let leadership = Leadership::new(&config, lifecycle.clone(), parts, Clock::live());
        let stop = Stop::default();
        let s = stop.clone();
        let task = laravel::task::spawn(async move { leadership.lead(LeadOptions::default(), s).await });
        Self { lifecycle, stop, task }
    }

    fn leads(&self) -> bool {
        self.lifecycle.leader()
    }

    async fn stop(self) {
        self.stop.request();
        let _ = self.task.await;
    }
}

async fn until(cond: impl Fn() -> bool, ms: u64) -> bool {
    let end = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < end {
        if cond() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

const HELD: &str = "FROM pg_locks WHERE locktype = 'advisory' AND objid = $1 AND granted AND database = (SELECT oid FROM pg_database WHERE datname = current_database())";

/// Kill the leader's lock connection (as when its database connection is cut): how many it killed.
async fn kill_the_lock(url: &str) -> usize {
    let mut admin = sqlx::PgConnection::connect(url).await.unwrap();
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!("SELECT pg_terminate_backend(pid) {HELD}"))).bind(LEADER_LOCK).fetch_all(&mut admin).await.unwrap();
    let _ = admin.close().await;
    rows.len()
}

async fn holders(url: &str) -> i64 {
    let mut check = sqlx::PgConnection::connect(url).await.unwrap();
    let n: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) {HELD}"))).bind(LEADER_LOCK).fetch_one(&mut check).await.unwrap();
    let _ = check.close().await;
    n
}

fn sorted(mut v: Vec<String>) -> Vec<String> {
    v.sort();
    v
}

/// "exactly one copy leads; a killed lock connection ends its term, and the other takes over"
async fn exactly_one_copy_leads_a_killed_lock_connection_ends_its_term_and_the_other_takes_over(url: &str) {
    let url = url.to_owned();
    {
        let log: Notes<String> = Notes::default();
        let a = Copy::start(&url, "a", &log, false, false);
        let b = Copy::start(&url, "b", &log, false, false);
        assert!(until(|| a.leads() || b.leads(), 5000).await);
        tokio::time::sleep(Duration::from_millis(1500)).await; // the other has asked again in the meantime
        let (first, second, first_name, second_name) = if a.leads() { (&a, &b, "a", "b") } else { (&b, &a, "b", "a") };
        assert_eq!([first.leads(), second.leads()], [true, false]);
        let of = |n: &str| log.get().into_iter().filter(|l| l.starts_with(n)).collect::<Vec<_>>();
        assert_eq!(of(second_name), Vec::<String>::new()); // the other copy runs nothing
        assert_eq!(sorted(of(first_name)), [format!("{first_name} clock on"), format!("{first_name} gateway on"), format!("{first_name} live on")]);

        // the leader's lock connection dies (as when its database connection is cut)
        assert_eq!(kill_the_lock(&url).await, 1);
        assert!(until(|| !first.leads(), 8000).await); // noticed within one ping
        let offs: Vec<String> = of(first_name).into_iter().filter(|l| l.ends_with("off")).collect();
        assert_eq!(sorted(offs), [format!("{first_name} clock off"), format!("{first_name} gateway off"), format!("{first_name} live off")]);
        assert!(until(|| second.leads(), 5000).await);
        assert_eq!(sorted(of(second_name)), [format!("{second_name} clock on"), format!("{second_name} gateway on"), format!("{second_name} live on")]);
        a.stop().await;
        b.stop().await;
        // stopped: nobody holds the lock
        assert_eq!(holders(&url).await, 0);
    }
}

/// "a term ends in today's order: /health stops saying leader, then the gateway closes, then the clock and live voice stop"
async fn a_term_ends_in_todays_order(url: &str) {
    let url = url.to_owned();
    {
        let log: Notes<String> = Notes::default();
        let copy = Copy::start(&url, "order", &log, true, false);
        assert!(until(|| copy.leads(), 5000).await);
        tokio::time::sleep(Duration::from_millis(300)).await; // the clock has started
        kill_the_lock(&url).await;
        assert!(until(|| log.len() == 3, 8000).await);
        let l = log.get();
        assert_eq!(l[0], "gateway off, leader false");
        assert_eq!(sorted(l[1..].to_vec()), ["clock off, leader false", "live off, leader false"]);
        copy.stop().await;
    }
}

/// "the bot leaves voice first: its speech stops before the gateway closes (it needs the gateway to leave)"
async fn the_bot_leaves_voice_first_its_speech_stops_before_the_gateway_closes(url: &str) {
    let url = url.to_owned();
    {
        let log: Notes<String> = Notes::default();
        let copy = Copy::start(&url, "speech", &log, true, true);
        assert!(until(|| copy.leads(), 5000).await);
        tokio::time::sleep(Duration::from_millis(300)).await;
        copy.stop().await; // shutdown
        let l = log.get();
        assert_eq!(l[..2], ["speech off, leader false", "gateway off, leader false"]);
        assert_eq!(sorted(l[2..].to_vec()), ["clock off, leader false", "live off, leader false"]);
    }
}

/// The file: its scenarios in the Node order, on one database (as the Node file shares one).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn leadership() {
    let db = FileDb::create("leadership.test.json").await;
    let app = app::testing::create();
    let url = db.url.clone();
    app.scope(async || {
        exactly_one_copy_leads_a_killed_lock_connection_ends_its_term_and_the_other_takes_over(&url).await;
        a_term_ends_in_todays_order(&url).await;
        the_bot_leaves_voice_first_its_speech_stops_before_the_gateway_closes(&url).await;
    })
    .await;
    db.drop().await;
}
