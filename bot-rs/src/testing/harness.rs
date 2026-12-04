//! The harness of `bot/test/fx.ts`, for Rust tests that replay a Node test file.
//!
//! One [`Harness`] per Node test file. Like the Node harness, it gives the file one database
//! (a throwaway Postgres database with the migrations applied; scenarios share it, and only the
//! tables the file names are emptied before each scenario, so a scenario sees what the earlier
//! ones left), and every scenario fresh services: a new application with the file's clock (reset
//! to the file's time), a random source seeded from the scenario's name, the outbound stub with
//! the scenario's own answers, and log capture. After each scenario it waits for background work
//! (10 s, as `h.settle`), records the calls and the database, and at the end compares the whole
//! file with the Node recording ([`super::compare`]).
//!
//! Scenarios run in the Node file's order, inside one `#[test]` per file:
//!
//! ```ignore
//! #[test]
//! fn alerts() {
//!     Harness::run("alerts.test.json", Options { .. }, async |h| {
//!         h.scenario("a failure DMs the owner: …", async |s| { …; Ok(()) }).await;
//!         h.not_ported("a burst is capped …", "WP2: needs the gateway");
//!     });
//! }
//! ```

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use laravel::Application;
use sqlx::{Connection, Row};

use super::compare::{self, Outcome, Recording};
use super::fake::{Answer, Call, Fake, Reply, Route};
use super::logs::Logs;
use super::recorder::{mask_now, race_calls, settle_order, table_digest};
use crate::background::Background;
use crate::clock::{Clock, TestClock, parse_ms};
use crate::config::AppConfig;
use crate::outbound::Outbound;
use crate::rng::Rng;

/// The clock a file runs on (`clock` in fx.ts).
#[derive(Clone, Copy, Debug)]
pub enum ClockMode {
    /// The system's time.
    Live,
    /// Frozen at this ISO time for each scenario, moved only by [`Scenario::set_time`]; sleeps
    /// take real time.
    At(&'static str),
    /// Effect's TestClock: starts at 0 (1970), moved only by [`Scenario::advance`].
    Test,
}

/// The file's Discord stub (`discord` in fx.ts).
#[derive(Clone, Default)]
pub struct Stub {
    pub first_id: u64,
    pub routes: Vec<Route>,
    pub answer: Option<Answer>,
}

/// A file's options (`harness({...})`).
#[derive(Clone)]
pub struct Options {
    /// `db: false`: the file has no database.
    pub db: bool,
    /// Its own variables on top of `testEnv`.
    pub env: Vec<(&'static str, &'static str)>,
    /// `None`: no stub (every outbound call fails).
    pub discord: Option<Stub>,
    pub clock: ClockMode,
    /// Emptied before each scenario.
    pub tables: Vec<&'static str>,
    /// SQL run once, after the migrations (`setup`).
    pub setup: Option<&'static str>,
    /// SQL run before each scenario, after the tables are emptied (`seed`). A scenario that isn't
    /// replayed still empties and seeds when the next one starts, as Node's `beforeEach` did for
    /// it, so identity columns (`games.seq`) count the same.
    pub seed: Option<&'static str>,
}

impl Default for Options {
    fn default() -> Self {
        Self { db: true, env: Vec::new(), discord: None, clock: ClockMode::Live, tables: Vec::new(), setup: None, seed: None }
    }
}

/// Background work still running 10 s after a scenario.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StillRunning {
    pub left: usize,
}

impl std::fmt::Display for StillRunning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "background work still running 10 s after the test ({} left)", self.left)
    }
}

impl std::error::Error for StillRunning {}

/// A declared race (`h.race`).
#[derive(Clone, Debug)]
struct Race {
    mask: BTreeMap<String, Vec<String>>,
    bodies: bool,
    calls: bool,
}

/// One running scenario: its application and the harness's handles.
pub struct Scenario {
    pub name: String,
    pub app: Application,
    fake: Arc<Fake>,
    clock: Option<TestClock>,
    logs: Logs,
    config: AppConfig,
    race: std::sync::Mutex<Option<Race>>,
}

impl Scenario {
    /// A service from this scenario's application (it panics when the service can't be built).
    pub async fn service<T: ?Sized + Send + Sync + 'static>(&self) -> laravel::container::Inject<T> {
        self.app.resolve::<T>().await
    }

    /// Every outbound call so far (`h.calls`).
    #[must_use]
    pub fn calls(&self) -> Vec<Call> {
        self.fake.calls()
    }

    /// This scenario's own answers (`h.override`), tried before the file's.
    pub fn answer_with(&self, route: impl Fn(&Call) -> Option<Reply> + Send + Sync + 'static) {
        self.fake.answer_with(route);
    }

    /// The file's configuration as this scenario's app has it (`h.config`).
    #[must_use]
    pub fn config(&self) -> &AppConfig {
        &self.config
    }

    /// This scenario's log lines (`h.logs`).
    #[must_use]
    pub fn logs(&self) -> Vec<String> {
        self.logs.lines()
    }

    /// Move the frozen or test clock to an ISO time (`h.setTime`).
    ///
    /// # Panics
    ///
    /// The file runs on the live clock.
    pub async fn set_time(&self, at: &str) {
        self.test_clock().set_iso(at).await;
    }

    /// Move the test clock forward (`TestClock.adjust`).
    ///
    /// # Panics
    ///
    /// The file runs on the live clock.
    pub async fn advance(&self, by: Duration) {
        self.test_clock().advance(by).await;
    }

    /// How many sleeps wait for the test clock to move (a timer counts once its task waits).
    ///
    /// # Panics
    ///
    /// The file runs on the live clock.
    #[must_use]
    pub fn sleepers(&self) -> usize {
        self.test_clock().sleepers()
    }

    fn test_clock(&self) -> &TestClock {
        self.clock.as_ref().expect("this file runs on the live clock")
    }

    /// Wait for background work, as a real user's next tap would (`h.settle`).
    ///
    /// # Errors
    ///
    /// Work still running after 10 s.
    pub async fn settle(&self) -> Result<(), StillRunning> {
        let background = self.service::<Background>().await;
        match background.drain(Duration::from_secs(10)).await {
            0 => Ok(()),
            left => Err(StillRunning { left }),
        }
    }

    /// Declare a race (`h.race`): the calls are recorded sorted, with ids masked.
    ///
    /// # Panics
    ///
    /// No reason given.
    pub fn race(&self, reason: &str, mask: &[(&str, &[&str])], bodies: bool, calls: bool) {
        assert!(!reason.is_empty(), "race() needs a reason");
        let mask = mask.iter().map(|(t, cols)| ((*t).to_owned(), cols.iter().map(|c| (*c).to_owned()).collect())).collect();
        *self.race.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Race { mask, bodies, calls });
    }
}

/// A Node test file being replayed.
pub struct Harness {
    file: String,
    options: Options,
    fake: Arc<Fake>,
    db_url: Option<String>,
    logs: Logs,
    outcomes: Vec<(String, Outcome)>,
    recordings: Vec<(String, Recording)>,
    /// Scenarios skipped since the last one that ran: their `beforeEach` (empty, seed) is owed.
    owed: usize,
}

impl Harness {
    /// Replay `file` ("alerts.test.json"): build its database, run `body`, compare with the Node
    /// recording, drop the database. Panics with the file's report when a scenario differs.
    pub fn run(file: &str, options: Options, body: impl AsyncFnOnce(&mut Harness)) {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
        let report = runtime.block_on(async {
            let stub = options.discord.clone();
            let fake = Arc::new(match &stub {
                Some(s) => Fake::new(true, s.first_id, s.routes.clone(), s.answer.clone()),
                None => Fake::new(false, 0, Vec::new(), None),
            });
            let db = if options.db { Some(super::db::FileDb::create(file).await) } else { None };
            let mut h = Harness {
                file: file.to_owned(),
                options,
                fake,
                db_url: db.as_ref().map(|d| d.url.clone()),
                logs: Logs::default(),
                outcomes: Vec::new(),
                recordings: Vec::new(),
                owed: 0,
            };
            if let Some(url) = &h.db_url {
                super::db::migrate(url).await;
                if let Some(sql) = h.options.setup {
                    super::db::run_sql(url, sql).await;
                }
            }
            body(&mut h).await;
            if let Some(db) = db {
                db.drop().await;
            }
            h.finish()
        });
        let (text, ok) = report;
        println!("{text}");
        assert!(ok, "{text}");
    }

    /// An application for one scenario, with the harness's clock, random source and stub.
    fn app(&self, name: &str) -> (Application, Option<TestClock>, AppConfig) {
        let env = super::test_env(self.db_url.as_deref(), &self.options.env);
        let config = super::config_from_env(&env);
        let app = super::configure_with(&env).create();
        let (clock, test) = match self.options.clock {
            ClockMode::Live => (Clock::live(), None),
            ClockMode::At(at) => {
                let (c, t) = Clock::frozen(parse_ms(at));
                (c, Some(t))
            }
            ClockMode::Test => {
                let (c, t) = Clock::manual(0);
                (c, Some(t))
            }
        };
        app.swap(clock);
        app.swap(Rng::for_test(name));
        app.swap(config.clone());
        app.swap_as::<dyn Outbound>(self.fake.clone() as Arc<dyn Outbound>);
        (app, test, config)
    }

    fn key(&self, name: &str) -> String {
        let mut key = name.to_owned();
        let mut i = 2;
        while self.recordings.iter().any(|(k, _)| *k == key) {
            key = format!("{name} #{i}");
            i += 1;
        }
        key
    }

    /// Run one scenario, named exactly as the Node test (with its `describe` prefix, " > ").
    pub async fn scenario(&mut self, name: &str, test: impl AsyncFnOnce(&Scenario) -> laravel::Result<()>) {
        let key = self.key(name);
        self.fake.reset();
        self.logs.clear();
        let (app, clock, config) = self.app(name);
        self.before_each().await;
        let s = Scenario { name: key.clone(), app: app.clone(), fake: self.fake.clone(), clock, logs: self.logs.clone(), config, race: std::sync::Mutex::new(None) };
        let guard = self.logs.capture();
        let result = app
            .scope(async || {
                test(&s).await?;
                s.settle().await.map_err(laravel::Error::from)?;
                Ok::<(), laravel::Error>(())
            })
            .await;
        drop(guard);
        // the recording is of a finished scenario: what it started lands first
        let left = app.scope(async || s.service::<Background>().await.drain(Duration::from_secs(10)).await).await;
        if let Err(e) = result {
            self.recordings.push((key.clone(), self.record(&s).await));
            self.outcomes.push((key, Outcome::Failed { error: format!("{e:?}") }));
            return;
        }
        if left > 0 {
            self.outcomes.push((key, Outcome::Failed { error: StillRunning { left }.to_string() }));
            return;
        }
        let rust = self.record(&s).await;
        self.recordings.push((key.clone(), rust.clone()));
        self.outcomes.push((key, Outcome::Different { node: Recording { calls: Vec::new(), db: BTreeMap::new() }, rust }));
    }

    /// Node's `beforeEach` on the database: the tables emptied and the seed, for each scenario
    /// skipped since the last one that ran, then for this one.
    async fn before_each(&mut self) {
        let Some(url) = self.db_url.clone() else { return };
        for _ in 0..=std::mem::take(&mut self.owed) {
            super::db::empty(&url, &self.options.tables).await;
            if let Some(sql) = self.options.seed {
                super::db::run_sql(&url, sql).await;
            }
        }
    }

    /// A Node scenario this file doesn't replay yet, and who will (or why not).
    pub fn not_ported(&mut self, name: &str, why: &str) {
        self.owed += 1;
        self.skip(name, why);
    }

    fn skip(&mut self, name: &str, why: &str) {
        let key = self.key(name);
        self.recordings.push((key.clone(), Recording { calls: vec!["-- not ported --".into()], db: BTreeMap::new() }));
        self.outcomes.push((key, Outcome::NotPorted { why: why.to_owned() }));
    }

    fn skip_stood_in(&mut self, name: &str, why: &str) {
        let key = self.key(name);
        self.recordings.push((key.clone(), Recording { calls: vec!["-- not ported --".into()], db: BTreeMap::new() }));
        self.outcomes.push((key, Outcome::StandIn { why: why.to_owned() }));
    }

    /// A Node scenario that isn't replayed yet, but whose database writes the later scenarios
    /// depend on: `effect` writes them directly (SQL through the scenario's app), and the scenario
    /// is listed as not ported.
    pub async fn stand_in(&mut self, name: &str, why: &str, effect: impl AsyncFnOnce(&Scenario) -> laravel::Result<()>) {
        let (app, clock, config) = self.app(name);
        self.before_each().await;
        let s = Scenario { name: name.to_owned(), app: app.clone(), fake: self.fake.clone(), clock, logs: self.logs.clone(), config, race: std::sync::Mutex::new(None) };
        app.scope(async || effect(&s).await).await.unwrap_or_else(|e| panic!("stand-in for {name}: {e:?}"));
        self.skip_stood_in(name, &format!("{why}; its database writes are stood in"));
    }

    async fn record(&self, s: &Scenario) -> Recording {
        let entries = self.fake.entries();
        let race = s.race.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        let calls = match &race {
            Some(r) if r.calls => race_calls(&entries, r.bodies),
            Some(_) => Vec::new(),
            None => settle_order(&entries.iter().map(super::recorder::Entry::line).collect::<Vec<_>>()),
        };
        let db = match &self.db_url {
            Some(url) => dump(url, race.as_ref().map(|r| &r.mask)).await,
            None => BTreeMap::new(),
        };
        Recording { calls, db }
    }

    fn finish(self) -> (String, bool) {
        let node = compare::node_recordings(&self.file);
        let allowed = compare::allowed().remove(&self.file).unwrap_or_default();
        compare::write_rust_recordings(&self.file, &self.recordings);
        let mut outcomes: Vec<(String, Outcome)> = Vec::new();
        for (name, outcome) in self.outcomes {
            let outcome = match outcome {
                Outcome::Different { rust, .. } => match node.iter().find(|(k, _)| *k == name) {
                    None => Outcome::Unknown,
                    Some((_, n)) if *n == rust => Outcome::Same,
                    Some((_, n)) => match allowed.get(&name) {
                        Some(reason) => Outcome::Declared { reason: reason.clone() },
                        None => Outcome::Different { node: n.clone(), rust },
                    },
                },
                other => other,
            };
            outcomes.push((name, outcome));
        }
        // every Node scenario is accounted for, by name
        for (name, _) in &node {
            if !outcomes.iter().any(|(k, _)| k == name) {
                outcomes.push((name.clone(), Outcome::NotPorted { why: "not listed in the Rust file".into() }));
            }
        }
        compare::write_outcomes(&self.file, &outcomes);
        compare::report(&self.file, &outcomes)
    }
}

/// The database when a scenario ends, as the Node recorder dumps it.
async fn dump(url: &str, mask: Option<&BTreeMap<String, Vec<String>>>) -> BTreeMap<String, String> {
    let mut conn = sqlx::PgConnection::connect(url).await.expect("the test database");
    let masked = |t: &str| mask.and_then(|m| m.get(t)).map(|cols| cols.iter().map(|c| format!(" - '{c}'")).collect::<String>()).unwrap_or_default();
    let union = crate::models::TABLES
        .iter()
        .map(|t| format!("SELECT '{t}' AS tbl, (to_jsonb(r){})::text AS row FROM \"{t}\" r", masked(t)))
        .collect::<Vec<_>>()
        .join(" UNION ALL ");
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!("SELECT tbl, row FROM ({union}) x ORDER BY tbl COLLATE \"C\", row COLLATE \"C\"")))
        .fetch_all(&mut conn)
        .await
        .expect("dumping the test database");
    let _ = conn.close().await;
    let real_now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
    let mut by_table: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for row in rows {
        let table: String = row.get("tbl");
        let text: String = row.get("row");
        by_table.entry(table.clone()).or_default().push(mask_now(&table, &text, real_now));
    }
    by_table.into_iter().map(|(t, mut rows)| (t, table_digest(&mut rows))).collect()
}
