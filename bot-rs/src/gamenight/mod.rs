//! Port of `gamenight.ts` (WP5): the daily game-night planner. One card per local day that walks
//! through `ask → game → time → set` (or `off`), with secret votes, holds and maybes, deadlines,
//! reminders, call-offs and roasts, reopen, ⚡ ready now, running late, split re-votes, step close,
//! the Discord event and the start on the dot. The Node file's header says the rules; each
//! submodule's header says which part it holds.
//!
//! ## The split (Node's sections → submodules)
//!
//! | Submodule | Node (`gamenight.ts`) |
//! |---|---|
//! | `mod.rs` | constants, `Night`, `Outcome`, the service ([`GameNight`]) and its error ([`Fault`]) |
//! | [`time`] | "time": `When`, `timeOptionsFor`, `parseTimeFor`, `fit`, `deadlineFor`, `awakeTime`, `blame` (pure) |
//! | [`store`] | "storage": votes, `advance`, `culprits`, `nightOf`, the `gn:*` settings, any-time |
//! | [`nudges`] | `nudge`, `clearNudge`, `chase` (loudness rules) |
//! | [`secrecy`] | "🤫 secret ballots": `secret`, the revealed vote lines, `revealOff` |
//! | [`flow`] | "flow": `openNight`, `retryCards`, `refreshCards`, `closeStaleCards`, `closeCard`, `callNightOff`, `refreshCard`, `syncCopies` |
//! | [`act`] | `actOn` (every tap), `whatHappened`, `runningLate`, `startMoved`, `switchGame` |
//! | [`settle`] | `settle`, `settleStep`, "🤔 maybe" `hold`, `lockIn`, `startNow`, `createEvent`, `closeStep` |
//! | [`roast`] | "🔥 bails and roasts": `afterBail`, `bailOn`, `postRoastOf`, `dueRoastsNow`, `strikeRoast`, `strikeOutLines` |
//! | [`upkeep`] | `resumeNight`, `nightOver`, `settleCards`, `maintainAll`, `maintainNight` |
//! | [`starts`] | `upcoming`, `startsDue`, `startAt`, `claimStart`, `startReminder`; the scheduler's [`crate::scheduler::Starts`] |
//! | [`usual`] | `usualGame`, `usualTimes`, `assumedGame`, `commitYes`, `inVoiceNow`, `withOthers` |
//! | [`render`] | "rendering": `renderCard`, `yourVote`, `planPickerCard`, the modals |
//! | [`ports`] | what game night uses from other packages (WP3, WP4, WP6, WP8), as traits |
//! | [`interim`] | stand-in implementations of those ports until their packages land (see its header) |
//! | [`seams`] | **WP6**'s parts, as hooks: showing up (`showedUp`, `earlyBirds`), "Coming?" (`calledIn`, `comingGone`, the `coming`/`comingat`/`nottonight` taps), 🛋️ `hangout`, ghost calls (`startCalls`, the `calls` job, `answerCall`) |
//!
//! The jobs `close`, `start`, `retry`, `maintain`, `roasts` (and `late`, from `late.rs`) are
//! registered with the job runner in `app.rs`, in the Node order (`jobs::ORDER`).

pub mod act;
pub mod flow;
pub mod interim;
pub mod nudges;
pub mod ports;
pub mod render;
pub mod roast;
pub mod seams;
pub mod secrecy;
pub mod settle;
pub mod starts;
pub mod store;
pub mod time;
pub mod upkeep;
pub mod usual;

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use serde_json::Value;

use crate::alerts::{Alerts, Problem};
use crate::background::Background;
use crate::clock::Clock;
use crate::config::{AppConfig, players};
use crate::discord::{DiscordApi, DiscordError};
use crate::presence::Presence;
use crate::streaks::Streaks;

pub use self::time::{Fit, MIN_TOGETHER, When, deadline_for, fit, parse_time_for, time_options_for};

// ---------------------------------------------------------------- constants (gamenight.ts top)

pub const OPEN: [&str; 3] = ["ask", "game", "time"];
pub const HALF_HOUR: i64 = 1800;
/// The first suggested start is at least this far out.
pub const LEAD: i64 = 45 * 60;
pub const RENUDGE_AFTER: i64 = 3600;
/// 🎧 Everyone who hasn't said no in one voice room this long → the night is on (WP6).
pub const SETTLE: i64 = 30;
/// A game or time step that has had this long, with at least one pick, closes with the picks it has.
pub const STEP_WAIT: i64 = 15 * 60;
/// A vote that isn't complete this long after it opened calls the night off.
pub const VOTE_WINDOW: i64 = 3 * 3600;
/// "Last call" to whoever hasn't voted.
pub const WARN_BEFORE: i64 = 30 * 60;
/// 🤔 How long each maybe puts "are we playing?" on hold; after the last, it's yes or no.
pub const HOLDS: [i64; 2] = [2 * 3600, 3600];
/// Once a hold is up, the unsure get this long to answer.
pub const AFTER_HOLD: i64 = 3600;
/// Nothing gets decided or posted between midnight and this (hour, minute).
pub const MORNING: (i64, i64) = (9, 30);
/// A night's room opens this many seconds before the start, so the moves land on the dot.
pub const ROOM_EARLY: i64 = 10;
/// SUPPRESS_NOTIFICATIONS: no sound, no badge.
pub const SILENT: u64 = crate::discord::SILENT;

/// The card's accent colour per stage (`COLORS`).
#[must_use]
pub fn color(stage: &str) -> u32 {
    match stage {
        "ask" => 0x5865f2,
        "game" => 0x57f287,
        "time" => 0xfee75c,
        "set" => 0xeb459e,
        _ => 0x4f545c,
    }
}

#[must_use]
pub fn is_open(stage: &str) -> bool {
    OPEN.contains(&stage)
}

#[must_use]
pub fn mention(id: &str) -> String {
    format!("<@{id}>")
}

/// A Discord timestamp `<t:{sec}:{style}>`.
#[must_use]
pub fn ts(sec: i64, style: &str) -> String {
    format!("<t:{sec}:{style}>")
}

/// `message_reference` to the card, when it has one.
#[must_use]
pub fn reply_to(message_id: Option<&str>) -> Option<Value> {
    message_id.map(|id| serde_json::json!({ "message_id": id, "fail_if_not_exists": false }))
}

// ---------------------------------------------------------------- the night row

/// A `game_nights` row (`Night`, nights.ts).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Night {
    pub day: String,
    pub stage: String,
    pub message_id: Option<String>,
    pub game: Option<String>,
    pub start_at: Option<i64>,
    pub event_id: Option<String>,
    pub reminded: bool,
    pub note: Option<String>,
    pub nudge_id: Option<String>,
    pub started_by: Option<String>,
    pub stage_at: Option<i64>,
    pub renudged: Option<String>,
    pub conflict: Option<String>,
    pub event_end: Option<i64>,
    pub warned: Option<String>,
    pub roast: Option<Value>,
    pub roast_due: Option<i64>,
    pub roasted_at: Option<i64>,
    pub planned_start: Option<i64>,
    pub maybes: i32,
    pub paused_until: Option<i64>,
}

/// What a tap tells the clicker privately, and whether the card is drawn again (`Outcome`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    pub notice: Option<String>,
    pub update: bool,
    pub clear: bool,
    pub settle: bool,
}

impl Outcome {
    /// `ok`: the card is drawn again, nothing said.
    #[must_use]
    pub fn ok() -> Self {
        Self { update: true, ..Self::default() }
    }

    /// `say(notice, update)`.
    #[must_use]
    pub fn say(notice: impl Into<String>, update: bool) -> Self {
        Self { notice: Some(notice.into()), update, ..Self::default() }
    }
}

// ---------------------------------------------------------------- errors

/// What game night's work can fail with: the database, Discord, or the night's row gone
/// (`NightGone`: reset by hand, say; that night's work stops, the others go on).
#[derive(Debug)]
pub enum Fault {
    Db(laravel::Error),
    Discord(DiscordError),
    Gone(String),
    Other(Problem),
}

impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Db(e) => write!(f, "{e}"),
            Self::Discord(e) => write!(f, "{e}"),
            Self::Gone(day) => write!(f, "no game night for {day}"),
            Self::Other(p) => f.write_str(p.detail()),
        }
    }
}

impl std::error::Error for Fault {}

impl Fault {
    #[must_use]
    pub fn is_not_found(&self) -> bool {
        matches!(self, Self::Discord(e) if e.is_not_found())
    }

    /// `errorText`: how the minute job's result names a failure (`String(e)`, "Error: …" for
    /// Discord's).
    #[must_use]
    pub fn text(&self) -> String {
        match self {
            Self::Discord(e) => format!("Error: {e}"),
            Self::Gone(day) => format!("NightGone: no game night for {day}"),
            Self::Db(e) => format!("Error: {e}"),
            Self::Other(p) => p.detail().to_owned(),
        }
    }
}

impl From<laravel::Error> for Fault {
    fn from(e: laravel::Error) -> Self {
        Self::Db(e)
    }
}

impl From<DiscordError> for Fault {
    fn from(e: DiscordError) -> Self {
        Self::Discord(e)
    }
}

impl From<serde_json::Error> for Fault {
    fn from(e: serde_json::Error) -> Self {
        Self::Other(Problem::error(e))
    }
}

impl From<Problem> for Fault {
    fn from(p: Problem) -> Self {
        Self::Other(p)
    }
}

impl From<Fault> for Problem {
    fn from(f: Fault) -> Self {
        match f {
            Fault::Discord(e) => Problem::from(&e),
            Fault::Db(e) => Problem::from(&e),
            Fault::Gone(day) => Problem::error(format!("no game night for {day}")),
            Fault::Other(p) => p,
        }
    }
}

impl From<&Fault> for Problem {
    fn from(f: &Fault) -> Self {
        match f {
            Fault::Discord(e) => Problem::from(e),
            Fault::Db(e) => Problem::from(e),
            Fault::Gone(day) => Problem::error(format!("no game night for {day}")),
            Fault::Other(p) => p.clone(),
        }
    }
}

pub type Result<T> = std::result::Result<T, Fault>;

// ---------------------------------------------------------------- later

/// Slow work a tap hands on (pings, the event), to run after the tap is answered (`Later`).
pub type Work = Pin<Box<dyn Future<Output = Result<()>> + Send>>;

/// Whoever answers a tap runs its slow side effects (`later`).
pub trait Later: Send + Sync {
    fn defer(&self, work: Work);
}

/// In production: the tap's slow work goes to [`Background`] (reported under the label on failure).
pub struct InBackground(pub Arc<Background>);

impl Later for InBackground {
    fn defer(&self, work: Work) {
        self.0.run("game night", work);
    }
}

/// Run each piece of slow work at once, side by side with the caller, and wait for all of it in
/// [`Pending::settle`] (the Node tests' `later` + `settle`, and the minute's own work).
#[derive(Default)]
pub struct Pending {
    tasks: Mutex<Vec<tokio::task::JoinHandle<Result<()>>>>,
}

impl Later for Pending {
    fn defer(&self, work: Work) {
        let task = laravel::task::spawn(crate::config::Overrides::current().scope(work));
        self.tasks.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(task);
    }
}

impl Pending {
    /// Wait for every piece of work handed on (and what it handed on); failures are ignored
    /// (`Effect.ignore`), as a tap's later work reports its own.
    pub async fn settle(&self) {
        loop {
            let tasks: Vec<_> = std::mem::take(&mut *self.tasks.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
            if tasks.is_empty() {
                return;
            }
            for t in tasks {
                let _ = t.await;
            }
        }
    }
}

// ---------------------------------------------------------------- the service

/// The game-night planner (one per app).
#[derive(Clone)]
pub struct GameNight {
    pub(crate) inner: Arc<Inner>,
}

pub(crate) struct Inner {
    pub config: AppConfig,
    pub clock: Clock,
    pub discord: Arc<dyn DiscordApi>,
    pub alerts: Arc<Alerts>,
    pub presence: Arc<Presence>,
    pub ports: ports::Ports,
    pub streaks: Streaks,
}

impl GameNight {
    #[must_use]
    pub fn new(config: AppConfig, clock: Clock, discord: Arc<dyn DiscordApi>, alerts: Arc<Alerts>, presence: Arc<Presence>, ports: ports::Ports) -> Self {
        let streaks = Streaks::new(config.clone(), clock.clone(), ports.roasts.clone());
        Self { inner: Arc::new(Inner { config, clock, discord, alerts, presence, ports, streaks }) }
    }

    pub(crate) fn config(&self) -> &AppConfig {
        &self.inner.config
    }

    pub(crate) fn discord(&self) -> &dyn DiscordApi {
        &*self.inner.discord
    }

    pub(crate) fn inner_discord(&self) -> Arc<dyn DiscordApi> {
        self.inner.discord.clone()
    }

    pub(crate) fn ports(&self) -> &ports::Ports {
        &self.inner.ports
    }

    /// The streak counter this planner uses (streaks.ts).
    #[must_use]
    pub fn streaks(&self) -> &Streaks {
        &self.inner.streaks
    }

    /// The trio, or an admin call's stand-ins (`players`).
    #[must_use]
    pub fn trio(&self) -> Vec<String> {
        players(&self.inner.config)
    }

    /// Now, in the bot's zone (`when`).
    #[must_use]
    pub fn when(&self) -> When {
        When { zone: self.inner.config.timezone.clone(), now: self.inner.clock.now_sec() }
    }

    #[must_use]
    pub fn now(&self) -> i64 {
        self.inner.clock.now_sec()
    }

    /// `alerts.failed(what, e, day)`.
    pub(crate) fn failed(&self, what: &str, e: &Fault, context: &[&str]) {
        let context: Vec<String> = context.iter().map(|s| (*s).to_owned()).collect();
        self.inner.alerts.failed(what, &Problem::from(e), &context);
    }

    /// `Effect.logInfo` for a failure the night shrugs off.
    pub(crate) fn log_info(&self, line: &str) {
        tracing::info!("{line}");
    }
}

/// Run these side by side and give back each one's result in order (`Effect.all` with unbounded
/// concurrency; the crate has no `futures` dependency).
pub(crate) async fn join_all<F: Future>(futs: Vec<F>) -> Vec<F::Output> {
    let mut futs: Vec<Pin<Box<F>>> = futs.into_iter().map(Box::pin).collect();
    let mut out: Vec<Option<F::Output>> = futs.iter().map(|_| None).collect();
    std::future::poll_fn(|cx| {
        let mut pending = false;
        for (f, slot) in futs.iter_mut().zip(out.iter_mut()) {
            if slot.is_none() {
                match f.as_mut().poll(cx) {
                    std::task::Poll::Ready(v) => *slot = Some(v),
                    std::task::Poll::Pending => pending = true,
                }
            }
        }
        if pending { std::task::Poll::Pending } else { std::task::Poll::Ready(()) }
    })
    .await;
    out.into_iter().flatten().collect()
}

// ---------------------------------------------------------------- wiring

/// Game night's services (`app.rs`, WP5's section): the planner on the interim ports, the late
/// slips, and the exact starts for WP2's clock (in place of `NoStarts`).
pub fn services(app: &mut laravel::container::Registrar) {
    use crate::late::LateSlips;
    use crate::scheduler::Starts;

    app.singleton(async |app| {
        let config = (*app.resolve::<AppConfig>().await?).clone();
        let clock = (*app.resolve::<Clock>().await?).clone();
        let discord = app.resolve::<dyn DiscordApi>().await?;
        let alerts = app.resolve::<Alerts>().await?;
        let presence = app.resolve::<Presence>().await?;
        let rooms: Arc<dyn ports::Rooms> = Arc::new(interim::InterimRooms {
            config: config.clone(),
            clock: clock.clone(),
            discord: discord.clone(),
            presence: presence.clone(),
            alerts: alerts.clone(),
        });
        let ports = ports::Ports {
            games: Arc::new(interim::InterimGames { clock: clock.clone() }),
            attendances: Arc::new(interim::InterimAttendances { config: config.clone(), clock: clock.clone(), discord: discord.clone(), rooms: rooms.clone() }),
            rooms,
            panels: Arc::new(interim::InterimPanels::new(clock.clone(), discord.clone())),
            roasts: Arc::new(interim::InterimRoasts { rng: (*app.resolve::<crate::rng::Rng>().await?).clone() }),
            snoozes: Arc::new(interim::InterimSnoozes { config: config.clone(), clock: clock.clone() }),
            spontaneous: Arc::new(ports::Silent),
            bot_voice: Arc::new(ports::Silent),
            hooks: Arc::new(seams::NoHooks),
        };
        Ok(GameNight::new(config, clock, discord, alerts, presence, ports))
    });
    app.singleton(async |app| Ok(LateSlips::from(app.resolve::<GameNight>().await?)));
    app.singleton_as(async |app| Ok(Arc::new(starts::NightStarts::from(app.resolve::<GameNight>().await?)) as Arc<dyn Starts>));
}

/// Game night's minute jobs (`jobs.ts`): `close`, `start`, `retry`, `maintain`, `roasts`, `late`
/// (the runner runs them in `jobs::ORDER`).
pub fn register_jobs(jobs: &crate::jobs::Jobs, gn: &Arc<GameNight>, late: &Arc<crate::late::LateSlips>) {
    use serde_json::json;
    let out = |r: Result<Value>| r.map_err(Problem::from);
    let g = gn.clone();
    jobs.register("close", move || {
        let g = g.clone();
        async move { out(g.close_stale().await.map(|d| json!(d))) }
    });
    let g = gn.clone();
    jobs.register("start", move || {
        let g = g.clone();
        async move { out(g.start_night(None, false, None).await.map(|s| s.to_json())) }
    });
    let g = gn.clone();
    jobs.register("retry", move || {
        let g = g.clone();
        async move { out(g.retry_cards().await.map(|d| json!(d))) }
    });
    let g = gn.clone();
    jobs.register("maintain", move || {
        let g = g.clone();
        async move { out(g.maintain().await.map(Value::Object)) }
    });
    let g = gn.clone();
    jobs.register("roasts", move || {
        let g = g.clone();
        async move { out(g.due_roasts().await.map(|d| json!(d))) }
    });
    let l = late.clone();
    jobs.register("late", move || {
        let l = l.clone();
        async move { out(l.watch().await.map(Value::Object)) }
    });
}
