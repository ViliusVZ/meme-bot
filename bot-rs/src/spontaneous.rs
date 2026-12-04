//! Port of `spontaneous.ts` (WP6): 🎮 spontaneous play, when nothing's planned and we end up
//! playing anyway. The Node file's header says the rules; in short:
//!
//! - Two or more of us in the 🛋️ Lobby for 30 s with no game night on: "🎮 Playing something?"
//!   (in #game-night). One tap opens that game's room and brings the Lobby along. "Just hanging
//!   out" (or no answer) keeps it quiet until that gathering breaks up.
//! - Two or more of us in a game room that isn't a started planned night is a session: a quiet line
//!   after two minutes if someone's missing, a game night (stats, a play) after ten, and the line
//!   says how long it went when it's over.
//! - Anyone joining the Lobby while exactly one game room has any of us in it is pulled in, once.
//! - With game detection (PRESENCES=1): two of us playing the same game skip the question; a name
//!   Discord uses that isn't one of ours waits for the news writer (`/news/names`, `/news/name`);
//!   two playing before anyone's in voice get its room ready.
//! - ⚔️ A locked-in night starting within three hours owns the Lobby (early birds): its own card,
//!   and all three here for 30 s starts it (game night runs that start).
//!
//! Nothing here pings anyone, and everything it posts it tidies away again.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use laravel::db;
use serde_json::{Map, Value, json};

use crate::alerts::{Alerts, Problem};
use crate::botvoice::Moments;
use crate::clock::{Clock, iso};
use crate::config::{AppConfig, players};
use crate::discord::{DiscordApi, IS_COMPONENTS_V2, SILENT};
use crate::games::{Games, js_slice};
use crate::json::json_text;
use crate::lines::{coming_line, spoken_name};
use crate::localtime::LocalTime;
use crate::presence::Presence;
use crate::voice::{Error, OpenOptions, Result, Room, Voice, uninterruptible};

/// Two of us in the Lobby this long → ask.
pub const GATHER_AFTER: i64 = 30;
/// An unanswered question stays while we're gathered (the gathering ending takes it away).
pub const PROMPT_TTL: i64 = 6 * 3600;
/// A locked-in night starting within this owns the Lobby (its own rules, right up to the start).
pub const WINDOW: i64 = 3 * 3600;
/// All three of us here this long → the night starts now.
pub const EARLY_AFTER: i64 = 30;
/// The night's card isn't posted this close to the start.
const CARD_LAST: i64 = 60;
/// A started night's room is the night's for this long (while it's open).
const NIGHT_LIVE: i64 = 6 * 3600;
/// A night this recently started is on, room or no room (late.rs watches this long).
const NIGHT_ON: i64 = 3 * 3600;
/// A session this old with someone missing gets its quiet line.
pub const LINE_AFTER: i64 = 2 * 60;
/// Together this long → it counts as a game night.
pub const COUNT_AFTER: i64 = 10 * 60;
/// Fewer than two for this long → the session's over.
pub const END_GRACE: i64 = 15 * 60;
/// The "pulled you in" note removes itself after this.
pub const NOTE_TTL: i64 = 2 * 60;
/// A ↩ undo keeps the Lobby quiet even while people trickle back in.
const UNDO_QUIET: i64 = 60;
/// Names the writer is handed at once (oldest first).
pub const NAMES_WAITING: i64 = 10;

/// Who is where: user → channel (none: not in voice), in the order given.
pub type Where = crate::live::Where;

/// The move that set a reaction off.
pub type Change = crate::live::Change;

/// The locked-in night that hasn't started and starts within [`WINDOW`] (or is due).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ahead {
    pub day: String,
    pub game: String,
    pub start_at: i64,
}

/// What the night's own rules say about who's here: start it now, or look again then.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Early {
    pub start: Option<Ahead>,
    pub due: Option<i64>,
}

/// What to tell the tapper privately: a line, or a whole message (with buttons).
#[derive(Clone, Debug, PartialEq)]
pub enum Notice {
    Line(String),
    Message(Value),
}

impl Notice {
    /// The JSON a script sees (`/admin/gamenight lobby`'s `notice`).
    #[must_use]
    pub fn to_json(&self) -> Value {
        match self {
            Self::Line(s) => json!(s),
            Self::Message(m) => m.clone(),
        }
    }

    /// The followup body: `{ content }` or the message, ephemeral.
    #[must_use]
    pub fn followup(&self) -> Value {
        let mut body = match self {
            Self::Line(s) => json!({ "content": s }),
            Self::Message(m) => m.clone(),
        };
        body["flags"] = json!(crate::discord::EPHEMERAL);
        body
    }
}

/// POST /news/name: what came of the writer's answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Placed {
    Ok { name: String, game: Option<String> },
    Refused { status: u16, error: String },
}

struct Planned {
    night: Option<Ahead>,
    on: bool,
    rooms: BTreeSet<String>,
}

/// A `lobby_prompts` row.
#[derive(Clone, Debug, db::FromRow)]
pub struct Prompt {
    pub id: i32,
    pub created_at: i64,
    pub state: String,
    pub message_id: Option<String>,
    pub posted_at: Option<i64>,
    pub by: Option<String>,
    pub game: Option<String>,
    pub activity: Option<String>,
}

const PROMPT_COLUMNS: &str = "id, created_at, state, message_id, posted_at, by, game::text AS game, activity";

/// A `sessions` row.
#[derive(Clone, Debug)]
struct Session {
    day: String,
    game: String,
    channel_id: String,
    started_at: i64,
    active_since: Option<i64>,
    idle_since: Option<i64>,
    together_secs: i64,
    who: Vec<String>,
    message_id: Option<String>,
    line: Option<String>,
    counted: bool,
    absorbed: bool,
}

const SESSION_COLUMNS: &str =
    "day, game::text AS game, channel_id, started_at, active_since, idle_since, together_secs, who::text AS who, message_id, line, counted, finished, absorbed";

fn session_from(row: &db::AnyRow) -> laravel::Result<Session> {
    let who: String = row.try_get("who")?;
    let together: i32 = row.try_get("together_secs")?;
    Ok(Session {
        day: row.try_get("day")?,
        game: row.try_get("game")?,
        channel_id: row.try_get("channel_id")?,
        started_at: row.try_get("started_at")?,
        active_since: row.try_get("active_since")?,
        idle_since: row.try_get("idle_since")?,
        together_secs: i64::from(together),
        who: serde_json::from_str(&who).unwrap_or_default(),
        message_id: row.try_get("message_id")?,
        line: row.try_get("line")?,
        counted: row.try_get("counted")?,
        absorbed: row.try_get("absorbed")?,
    })
}

async fn sessions_where(clause: &str, day: Option<&str>, game: Option<&str>) -> laravel::Result<Vec<Session>> {
    let sql = format!("SELECT {SESSION_COLUMNS} FROM sessions WHERE {clause}");
    let mut q = db::default_connection()?.query(sqlx::AssertSqlSafe(sql));
    if let Some(d) = day {
        q = q.bind(d.to_owned());
    }
    if let Some(g) = game {
        q = q.bind(g.to_owned());
    }
    q.select().await?.iter().map(session_from).collect()
}

/// "A", "A and B", "A, B and C".
#[must_use]
pub fn names(users: &[String]) -> String {
    let m: Vec<String> = users.iter().map(|u| format!("<@{u}>")).collect();
    match m.len() {
        0 => String::new(),
        1 => m[0].clone(),
        n => format!("{} and {}", m[..n - 1].join(", "), m[n - 1]),
    }
}

/// Minutes, said plainly: "46 min", "1 h 20 min".
#[must_use]
pub fn minutes(sec: i64) -> String {
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    let m = crate::gamenight::usual::js_round(sec as f64 / 60.0).max(1);
    if m < 60 {
        format!("{m} min")
    } else if m % 60 == 0 {
        format!("{} h", m / 60)
    } else {
        format!("{} h {} min", m / 60, m % 60)
    }
}

/// The one game everyone who's playing something we know is playing (`None`: none, or a mix).
fn one_game(of: &[(String, String)]) -> Option<(String, Vec<String>)> {
    let mut lower: Vec<String> = Vec::new();
    for (_, g) in of {
        let l = g.to_lowercase();
        if !lower.contains(&l) {
            lower.push(l);
        }
    }
    if lower.len() != 1 {
        return None;
    }
    let g = of[0].1.clone();
    let by = of.iter().filter(|(_, x)| x.to_lowercase() == lower[0]).map(|(u, _)| u.clone()).collect();
    Some((g, by))
}

fn together(s: &Session, t: i64) -> i64 {
    s.together_secs + s.active_since.map_or(0, |a| t - a)
}

fn live_line(s: &Session, here: &[String]) -> String {
    format!("🎮 {} {} in **{}** → <#{}>", names(here), if here.len() == 1 { "is" } else { "are" }, s.game, s.channel_id)
}

fn done_line(s: &Session, t: i64) -> String {
    format!("🎮 {} played **{}** for {}", names(&s.who), s.game, minutes(together(s, t)))
}

fn place_of<'a>(place: &'a Where, user: &str) -> Option<&'a str> {
    place.iter().find(|(u, _)| u == user).and_then(|(_, c)| c.as_deref())
}

/// A JSON list for SQL (`jsonb_array_elements_text`): lists go to Postgres as one JSON text.
fn list(items: &[String]) -> String {
    json_text(&json!(items))
}

/// The game-night planner, looked up when it's needed (it is built with this service's port).
async fn assumed_game() -> Result<Option<String>> {
    let gn = laravel::resolve::<crate::gamenight::GameNight>().await?;
    gn.assumed_game().await.map_err(fault)
}

fn fault(f: crate::gamenight::Fault) -> Error {
    match f {
        crate::gamenight::Fault::Db(e) => Error::Db(e),
        crate::gamenight::Fault::Discord(e) => Error::Discord(e),
        other => Error::Db(laravel::Error::from(std::io::Error::other(other.text()))),
    }
}

/// The `Spontaneous` service.
#[derive(Clone)]
pub struct Spontaneous {
    config: AppConfig,
    discord: Arc<dyn DiscordApi>,
    time: LocalTime,
    games: Arc<Games>,
    voice: Arc<Voice>,
    presence: Arc<Presence>,
    alerts: Arc<Alerts>,
    moments: Arc<dyn Moments>,
    clock: Clock,
}

impl Spontaneous {
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn new(
        config: AppConfig,
        discord: Arc<dyn DiscordApi>,
        time: LocalTime,
        games: Arc<Games>,
        voice: Arc<Voice>,
        presence: Arc<Presence>,
        alerts: Arc<Alerts>,
        moments: Arc<dyn Moments>,
        clock: Clock,
    ) -> Self {
        Self { config, discord, time, games, voice, presence, alerts, moments, clock }
    }

    /// This service with game detection on or off (`h.withConfig({ presences })` in the tests).
    #[must_use]
    pub fn with_presences(&self, on: bool) -> Self {
        let mut s = self.clone();
        s.config.presences = on;
        s
    }

    fn trio(&self) -> Vec<String> {
        players(&self.config)
    }

    fn lobby(&self) -> &str {
        &self.config.lobby_channel_id
    }

    /// 🎮 the question and the early-bird card go where the night's card is (#game-night).
    fn ask_in(&self) -> &str {
        &self.config.game_channel_id
    }

    fn presences_on(&self) -> bool {
        self.config.presences
    }

    fn failed(&self, what: &str, e: &Error, context: &[&str]) {
        let context: Vec<String> = context.iter().map(|s| (*s).to_owned()).collect();
        self.alerts.failed(what, &Problem::from(e), &context);
    }

    // ---------------------------------------------------------------- what's planned

    /// The planned night that owns voice right now: `rooms` are open rooms of nights that started
    /// (for [`NIGHT_LIVE`]), `on` means one started lately, `night` the one ahead within [`WINDOW`].
    async fn planned(&self, t: i64) -> Result<Planned> {
        #[derive(db::FromRow)]
        struct N {
            day: String,
            start_at: Option<i64>,
            reminded: bool,
            game: Option<String>,
        }
        let (from, to) = (t - NIGHT_LIVE, t + WINDOW);
        let nights = db::query!("SELECT day, start_at, reminded, game::text AS game FROM game_nights WHERE stage = 'set' AND start_at > {from} AND start_at <= {to}")
            .select_as::<N>()
            .await?;
        let mut ahead: Vec<&N> = nights.iter().filter(|n| !n.reminded && n.game.is_some()).collect();
        ahead.sort_by_key(|n| n.start_at.unwrap_or(0));
        let night = ahead.first().map(|n| Ahead { day: n.day.clone(), game: n.game.clone().unwrap_or_default(), start_at: n.start_at.unwrap_or(0) });
        let started: Vec<String> = nights.iter().filter(|n| n.reminded && n.start_at.unwrap_or(0) <= t).map(|n| n.day.clone()).collect();
        let mut rooms = BTreeSet::new();
        if !started.is_empty() {
            let days = list(&started);
            let open = db::query!(
                "SELECT channel_id FROM rooms WHERE day IN (SELECT jsonb_array_elements_text({days}::jsonb)) AND archived_at IS NULL AND channel_id NOT LIKE 'pending:%'"
            )
            .select_as::<String>()
            .await?;
            rooms.extend(open);
        }
        let on = nights.iter().any(|n| n.reminded && n.start_at.unwrap_or(0) <= t && n.start_at.unwrap_or(0) > t - NIGHT_ON);
        Ok(Planned { night, on, rooms })
    }

    // ---------------------------------------------------------------- 🎮 what we're playing

    /// What each of `users` is playing, as our games, in their order; and a name two or more share
    /// that matches nothing of ours.
    async fn playing_games(&self, users: &[String]) -> Result<(Vec<(String, String)>, Option<String>)> {
        let seen: Vec<(String, Vec<String>)> = users.iter().map(|u| (u.clone(), self.presence.playing(u))).collect();
        let mut all: Vec<String> = Vec::new();
        for (_, names) in &seen {
            for n in names {
                if !all.contains(n) {
                    all.push(n.clone());
                }
            }
        }
        let mut game: HashMap<String, String> = HashMap::new();
        let mut not_ours: BTreeSet<String> = BTreeSet::new();
        if !all.is_empty() {
            let l = list(&all);
            for g in db::query!("SELECT name::text FROM games WHERE name IN (SELECT value::citext FROM jsonb_array_elements_text({l}::jsonb))").select_as::<String>().await? {
                game.insert(g.to_lowercase(), g);
            }
            #[derive(db::FromRow)]
            struct A {
                activity: String,
                game: String,
            }
            for a in db::query!(
                "SELECT activity::text AS activity, game::text AS game FROM game_aliases WHERE activity IN (SELECT value::citext FROM jsonb_array_elements_text({l}::jsonb))"
            )
            .select_as::<A>()
            .await?
            {
                game.insert(a.activity.to_lowercase(), a.game);
            }
            for a in db::query!(
                "SELECT activity::text FROM activity_guesses WHERE activity IN (SELECT value::citext FROM jsonb_array_elements_text({l}::jsonb)) AND answered = true"
            )
            .select_as::<String>()
            .await?
            {
                not_ours.insert(a.to_lowercase());
            }
        }
        let mut of = Vec::new();
        for (u, names) in &seen {
            if let Some(g) = names.iter().find_map(|n| game.get(&n.to_lowercase())) {
                of.push((u.clone(), g.clone()));
            }
        }
        // a name two of them share that we can't place (and the writer didn't already rule out): worth a tap
        let shared = all.iter().find(|n| {
            let l = n.to_lowercase();
            !game.contains_key(&l) && !not_ours.contains(&l) && users.iter().filter(|u| seen.iter().any(|(x, names)| x == *u && names.contains(n))).count() >= 2
        });
        Ok((of, shared.cloned()))
    }

    /// Someone's playing something new to us: the name waits for the news writer (once per name).
    /// The names newly waiting.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn learn(&self, names: &[String], at: Option<i64>) -> Result<Vec<String>> {
        let t = at.unwrap_or_else(|| self.clock.now_sec());
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let l = list(names);
        let mut known: BTreeSet<String> = db::query!("SELECT name::text FROM games WHERE name IN (SELECT value::citext FROM jsonb_array_elements_text({l}::jsonb))")
            .select_as::<String>()
            .await?
            .into_iter()
            .map(|g| g.to_lowercase())
            .collect();
        for a in db::query!("SELECT activity::text FROM game_aliases WHERE activity IN (SELECT value::citext FROM jsonb_array_elements_text({l}::jsonb))")
            .select_as::<String>()
            .await?
        {
            known.insert(a.to_lowercase());
        }
        let mut fresh: Vec<String> = Vec::new();
        for n in names {
            if !known.contains(&n.to_lowercase()) && !fresh.contains(n) {
                fresh.push(n.clone());
            }
        }
        if fresh.is_empty() {
            return Ok(Vec::new());
        }
        // once per name: a name already waiting (or answered) stays as it is
        let f = list(&fresh);
        let rows = db::query!(
            "INSERT INTO activity_guesses (activity, at) SELECT value, {t} FROM jsonb_array_elements_text({f}::jsonb) WITH ORDINALITY AS x(value, i) ORDER BY i ON CONFLICT DO NOTHING RETURNING activity::text AS a"
        )
        .update_returning_all()
        .await?;
        Ok(rows.iter().filter_map(|r| r.try_get::<String>("a").ok()).collect())
    }

    const WAITING: &'static str = "answered = false AND NOT EXISTS (SELECT 1 FROM game_aliases WHERE game_aliases.activity = activity_guesses.activity) AND NOT EXISTS (SELECT 1 FROM games WHERE games.name = activity_guesses.activity)";

    /// GET /news/names: our games and the names waiting for the writer's word.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn names_waiting(&self) -> Result<Value> {
        let games: Vec<Value> = self.games.list(200).await?.into_iter().map(|g| json!({ "name": g.name, "emoji": g.emoji })).collect();
        let sql = format!("SELECT activity::text AS activity, at FROM activity_guesses WHERE {} ORDER BY at, activity LIMIT {NAMES_WAITING}", Self::WAITING);
        let rows = db::default_connection()?.query(sqlx::AssertSqlSafe(sql)).select().await?;
        let mut names = Vec::new();
        for r in &rows {
            let name: String = r.try_get("activity")?;
            let at: i64 = r.try_get("at")?;
            names.push(json!({ "name": name, "first_seen": iso(at * 1000) }));
        }
        Ok(json!({ "games": games, "names": names }))
    }

    /// POST /news/name: the writer's word on one waiting name, once.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn place(&self, name: &str, given: Option<&str>, reason: Option<&str>) -> Result<Placed> {
        let list: Vec<String> = self.games.list(200).await?.into_iter().map(|g| g.name).collect();
        let game: Option<String> = match given {
            None => None,
            Some(g) => match list.iter().find(|x| x.to_lowercase() == g.trim().to_lowercase()) {
                Some(found) => Some(found.clone()),
                None => {
                    return Ok(Placed::Refused { status: 400, error: format!("\"{g}\" isn't one of our games: {} (or null: not one of ours)", list.join(", ")) });
                }
            },
        };
        let (name, reason) = (name.to_owned(), reason.map(str::to_owned));
        uninterruptible(async move {
            let sql = format!("UPDATE activity_guesses SET game = $1, answered = true WHERE activity = $2::citext AND {} RETURNING activity::text AS a", Self::WAITING);
            let won = db::default_connection()?.query(sqlx::AssertSqlSafe(sql)).bind(game.clone()).bind(name.clone()).update_returning_all().await?;
            let Some(won) = won.first().and_then(|r| r.try_get::<String>("a").ok()) else {
                #[derive(db::FromRow)]
                struct G {
                    activity: String,
                    game: Option<String>,
                    answered: bool,
                }
                let row = db::query!("SELECT activity::text AS activity, game::text AS game, answered FROM activity_guesses WHERE activity = {name}::citext")
                    .select_one_as::<G>()
                    .await?;
                let Some(row) = row else {
                    return Ok(Placed::Refused { status: 404, error: format!("no name \"{name}\" is waiting") });
                };
                let why = if row.answered { format!("answered: {}", row.game.as_deref().unwrap_or("not one of ours")) } else { "known already".to_owned() };
                return Ok(Placed::Refused { status: 409, error: format!("\"{}\" isn't waiting any more ({why})", row.activity) });
            };
            // (a tap teaching it at this very moment: that one stays)
            if let Some(g) = &game {
                db::query!("INSERT INTO game_aliases (activity, game, added_by) VALUES ({won}, {g}, 'writer') ON CONFLICT DO NOTHING").insert().await?;
            }
            tracing::info!("name placed {won} → {}{}", game.as_deref().unwrap_or("not ours"), reason.filter(|r| !r.is_empty()).map(|r| format!(" ({r})")).unwrap_or_default());
            Ok(Placed::Ok { name: won, game })
        })
        .await
    }
}

// ---------------------------------------------------------------- posting and tidying

impl Spontaneous {
    async fn delete_message(&self, channel: &str, id: &str) {
        if let Err(e) = self.discord.delete_message(channel, id).await
            && !e.is_not_found()
        {
            tracing::info!("couldn't delete {channel} {id} {}", e.to_js_string());
        }
    }

    /// A question or card goes: from #game-night, or from the Lobby's chat where older ones were posted.
    async fn gone_everywhere(&self, id: &str) {
        self.delete_message(self.ask_in(), id).await;
        self.delete_message(self.lobby(), id).await;
    }

    /// A self-removing note in a room's chat, with ↩ Back to the Lobby for `moved`.
    async fn note_at(&self, channel: &str, content: &str, moved: &[String], t: i64) {
        let sent: Result<()> = async {
            let custom_id = js_slice(&format!("lob:back:{}", moved.join(",")), 100);
            let msg = self
                .discord
                .create_message(
                    channel,
                    json!({
                        "content": content,
                        "flags": SILENT,
                        "allowed_mentions": { "parse": [] },
                        "components": [{ "type": 1, "components": [{ "type": 2, "style": 2, "label": "Back to the Lobby", "emoji": { "name": "↩️" }, "custom_id": custom_id }] }],
                    }),
                )
                .await?;
            let (id, due) = (msg.id, t + NOTE_TTL);
            db::query!("INSERT INTO fleeting (message_id, channel_id, delete_at) VALUES ({id}, {channel}, {due}) ON CONFLICT DO NOTHING").insert().await?;
            Ok(())
        }
        .await;
        // the move itself happened; the note is a nicety
        if let Err(e) = sent {
            tracing::info!("room note failed {channel} {}", e.js());
        }
    }

    /// A self-removing note in a room's chat (`note`, for game night).
    pub async fn note(&self, channel: &str, content: &str, moved: &[String], at: Option<i64>) {
        let t = at.unwrap_or_else(|| self.clock.now_sec());
        self.note_at(channel, content, moved, t).await;
    }

    /// Two of us playing the same game and nobody in voice yet: have its room waiting under the
    /// Lobby, once per game per day, silently.
    async fn ready_room(&self, place: &Where, open: &[Room], plan: &Planned, t: i64) -> Result<()> {
        if !self.presences_on() || plan.night.is_some() || plan.on || !plan.rooms.is_empty() {
            return Ok(());
        }
        // only those not in voice yet (in voice, the Lobby flow has them)
        let away: Vec<String> = self.trio().into_iter().filter(|p| place_of(place, p).is_none()).collect();
        if away.len() < 2 {
            return Ok(());
        }
        let (of, _) = self.playing_games(&away).await?;
        let mut counts: Vec<(String, Vec<String>)> = Vec::new();
        for (u, g) in &of {
            let l = g.to_lowercase();
            match counts.iter_mut().find(|(k, _)| *k == l) {
                Some((_, us)) => us.push(u.clone()),
                None => counts.push((l, vec![u.clone()])),
            }
        }
        let Some((_, hit)) = counts.into_iter().find(|(_, us)| us.len() >= 2) else { return Ok(()) };
        let game = of.iter().find(|(u, _)| *u == hit[0]).map(|(_, g)| g.clone()).unwrap_or_default();
        if open.iter().any(|r| r.game.to_lowercase() == game.to_lowercase()) {
            return Ok(());
        }
        let day = self.time.at(t).day;
        // claim → room, never cut short; the claim goes back only on a failure
        let me = self.clone();
        uninterruptible(async move {
            let claim = db::query!("INSERT INTO ready_rooms (day, game, at) VALUES ({day}, {game}, {t}) ON CONFLICT DO NOTHING RETURNING day").insert_returning().await?;
            if claim.is_none() {
                return Ok(());
            }
            let opened: Result<()> = async {
                let emoji = me.games.emoji_for(&game).await?;
                let r = me.voice.open_room(&game, Some(&emoji), OpenOptions { moved: false, ..OpenOptions::default() }).await?;
                tracing::info!("room ready ahead {game} {}", r.channel_id);
                Ok(())
            }
            .await;
            if let Err(e) = opened {
                db::query!("DELETE FROM ready_rooms WHERE day = {day} AND game = {game}::citext").delete().await?;
                me.failed("getting a game room ready", &e, &[&game]);
            }
            Ok(())
        })
        .await
    }

    /// 🎧 A room opened for us: tonight's "coming?" message says where we actually are now.
    async fn point_coming(&self, room: &str) -> Result<()> {
        let day = self.time.at(self.clock.now_sec()).day;
        for c in crate::settings::like(&format!("gn:called:{day}:%")).await? {
            let v = &c.value;
            let (Some(message_id), Some(two)) = (v.get("message_id").and_then(Value::as_str), v.get("two").and_then(Value::as_array)) else { continue };
            let third = c.key.rsplit(':').next().unwrap_or_default().to_owned();
            // the room's own name says the game, so no "for <game>" after it
            if v.get("gone").is_some_and(|g| crate::routes::admin::truthy(Some(g))) {
                continue;
            }
            let two: Vec<&str> = two.iter().filter_map(Value::as_str).collect();
            let content = coming_line(&third, &two, room, "");
            if let Err(e) = self.discord.edit_message(self.ask_in(), message_id, json!({ "content": content, "allowed_mentions": { "parse": [] } })).await {
                tracing::info!("coming? edit {}", e.to_js_string());
            }
            let mut next = v.clone();
            next["channel"] = json!(room);
            crate::settings::replace(&c.key, &next).await?;
        }
        Ok(())
    }

    /// Two of us in the Lobby playing the same game: straight to its room, with ↩ in case we're
    /// wrong (claim → move → note, never cut short).
    async fn auto_move(&self, game: &str, by: &[String], t: i64, why: Option<String>) -> Result<()> {
        let me = self.clone();
        let (game, by) = (game.to_owned(), by.to_vec());
        uninterruptible(async move {
            let claim = db::query!("INSERT INTO lobby_prompts (created_at, state, game) VALUES ({t}, 'moved', {game}) ON CONFLICT DO NOTHING RETURNING id").insert_returning().await?;
            let Some(claim) = claim else { return Ok(()) };
            let id: i32 = claim.try_get("id")?;
            let moved: Result<()> = async {
                let emoji = me.games.emoji_for(&game).await?;
                let r = me.voice.open_room(&game, Some(&emoji), OpenOptions::default()).await?;
                if !r.moved.is_empty() {
                    let line = why.clone().unwrap_or_else(|| format!("🎮 Saw {} in **{game}**, so I brought you over.", names(&by)));
                    me.note_at(&r.channel_id, &line, &r.moved, t).await;
                }
                me.point_coming(&r.channel_id).await
            }
            .await;
            if let Err(e) = moved {
                db::query!("UPDATE lobby_prompts SET state = 'failed' WHERE id = {id}").update().await?;
                me.failed("moving the Lobby into the game we're playing", &e, &[&game]);
            }
            Ok(())
        })
        .await
    }

    // ---------------------------------------------------------------- the Lobby question

    async fn game_tally(day: &str) -> Result<Vec<(String, i32)>> {
        #[derive(db::FromRow)]
        struct T {
            choice: String,
            n: i32,
        }
        let rows = db::query!("SELECT choice, count(*)::int AS n FROM game_night_votes WHERE day = {day} AND stage = 'game' GROUP BY choice ORDER BY n DESC, min(voted_at)")
            .select_as::<T>()
            .await?;
        Ok(rows.into_iter().map(|r| (r.choice, r.n)).collect())
    }

    async fn stage_and_game(day: &str) -> Result<Option<(String, Option<String>)>> {
        #[derive(db::FromRow)]
        struct N {
            stage: String,
            game: Option<String>,
        }
        Ok(db::query!("SELECT stage, game::text AS game FROM game_nights WHERE day = {day}").select_one_as::<N>().await?.map(|n| (n.stage, n.game)))
    }

    /// Tonight's card's game: picked, or (still voting) the one with the most votes so far.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn card_game(&self, day: &str) -> Result<Option<String>> {
        let Some((stage, game)) = Self::stage_and_game(day).await? else { return Ok(None) };
        if game.is_some() {
            return Ok(game);
        }
        if stage != "game" {
            return Ok(None);
        }
        let rows = Self::game_tally(day).await?;
        if rows.is_empty() || rows.get(1).is_some_and(|r| r.1 == rows[0].1) {
            return Ok(None);
        }
        Ok(Some(rows[0].0.clone()))
    }

    /// The game tonight's card names, for the Lobby (and whether it's only the assumed usual one).
    async fn tonights_game(&self, day: &str) -> Result<Option<(String, bool)>> {
        let Some((stage, game)) = Self::stage_and_game(day).await? else { return Ok(None) };
        if stage == "off" {
            return Ok(None);
        }
        if let Some(g) = game {
            return Ok(Some((g, false)));
        }
        let rows = Self::game_tally(day).await?;
        if !rows.is_empty() {
            return Ok(if rows.get(1).is_some_and(|r| r.1 == rows[0].1) { None } else { Some((rows[0].0.clone(), false)) });
        }
        Ok(assumed_game().await?.map(|g| (g, true)))
    }

    /// Up to `n` games, the ones we played most recently first, then the most played.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn recent_games(&self, n: usize) -> Result<Vec<String>> {
        let limit = i64::try_from(n).unwrap_or(3);
        let mut out = db::query!(
            "SELECT game::text AS game FROM (
      SELECT game, created_at AS t FROM rooms WHERE channel_id NOT LIKE 'pending:%'
      UNION ALL SELECT game, started_at FROM sessions
      UNION ALL SELECT game, start_at FROM game_nights WHERE stage = 'set' AND reminded AND game IS NOT NULL
    ) x GROUP BY game ORDER BY max(t) DESC LIMIT {limit}"
        )
        .select_as::<String>()
        .await?;
        let more = i64::try_from(n + out.len()).unwrap_or(3);
        for g in self.games.list(more).await? {
            if out.len() >= n {
                break;
            }
            if !out.iter().any(|x| x.to_lowercase() == g.name.to_lowercase()) {
                out.push(g.name);
            }
        }
        Ok(out)
    }

    async fn question_message(&self, id: i32, first: Option<&str>) -> Result<Value> {
        let recent = self.recent_games(3).await?;
        // someone's playing it: that game first
        let list: Vec<String> = match first {
            Some(f) => std::iter::once(f.to_owned()).chain(recent.into_iter().filter(|g| g.to_lowercase() != f.to_lowercase())).take(3).collect(),
            None => recent,
        };
        let emoji: HashMap<String, String> = self.games.list(100).await?.into_iter().map(|g| (g.name.to_lowercase(), g.emoji.unwrap_or_else(|| "🎮".into()))).collect();
        let btn = |label: &str, custom_id: String, e: &str, style: u8| json!({ "type": 2, "style": style, "label": js_slice(label, 80), "custom_id": custom_id, "emoji": { "name": e } });
        let mut inner = vec![json!({ "type": 10, "content": "### 🎮 Playing something?\n-# Tap the game: I'll open its room and move everyone in the Lobby there." })];
        if !list.is_empty() {
            let buttons: Vec<Value> = list
                .iter()
                .map(|g| btn(g, js_slice(&format!("lob:{id}:g:{g}"), 100), emoji.get(&g.to_lowercase()).map_or("🎮", String::as_str), 1))
                .collect();
            inner.push(json!({ "type": 1, "components": buttons }));
        }
        inner.push(json!({ "type": 1, "components": [btn("Other…", format!("lob:{id}:other"), "✏️", 2), btn("Just hanging out", format!("lob:{id}:chill"), "🛋️", 2)] }));
        Ok(json!({
            "flags": IS_COMPONENTS_V2 | SILENT,
            "allowed_mentions": { "parse": [] },
            "components": [{ "type": 17, "accent_color": 0x57_f287, "components": inner }],
        }))
    }

    /// Claim this gathering's question, then post it; a failed post leaves the gathering quiet
    /// (claim → post → record, never cut short).
    async fn ask(&self, t: i64, first: Option<String>, activity: Option<String>) -> Result<()> {
        let me = self.clone();
        uninterruptible(async move {
            let claim = db::query!("INSERT INTO lobby_prompts (created_at, state, activity) VALUES ({t}, 'open', {activity}) ON CONFLICT DO NOTHING RETURNING id").insert_returning().await?;
            let Some(claim) = claim else { return Ok(()) };
            let id: i32 = claim.try_get("id")?;
            let posted: Result<()> = async {
                let body = me.question_message(id, first.as_deref()).await?;
                let msg = me.discord.create_message(me.ask_in(), body).await?;
                let mid = msg.id;
                db::query!("UPDATE lobby_prompts SET message_id = {mid}, posted_at = {t} WHERE id = {id}").update().await?;
                // 🔊 and aloud (queued, never waited on; not on auto-move, where the bot stays silent)
                me.moments.lobby_asked().await;
                Ok(())
            }
            .await;
            if let Err(e) = posted {
                db::query!("UPDATE lobby_prompts SET state = 'failed' WHERE id = {id}").update().await?;
                me.failed("asking the Lobby what we're playing", &e, &[]);
            }
            Ok(())
        })
        .await
    }

    async fn close_prompt(&self, p: &Prompt, state: &'static str) -> Result<()> {
        let me = self.clone();
        let p = p.clone();
        uninterruptible(async move {
            let id = p.id;
            let done = db::query!("UPDATE lobby_prompts SET state = {state} WHERE id = {id} AND state = 'open' RETURNING id").update_returning_all().await?;
            if !done.is_empty()
                && let Some(m) = &p.message_id
            {
                me.gone_everywhere(m).await;
            }
            Ok(())
        })
        .await
    }

    async fn end_gathering(&self, p: &Prompt, t: i64) -> Result<()> {
        if p.state == "open" {
            self.close_prompt(p, "expired").await?;
        }
        let id = p.id;
        db::query!("UPDATE lobby_prompts SET current = false, ended_at = {t} WHERE id = {id}").update().await?;
        Ok(())
    }

    async fn current_prompt() -> Result<Option<Prompt>> {
        let sql = format!("SELECT {PROMPT_COLUMNS} FROM lobby_prompts WHERE current = true");
        Ok(db::default_connection()?.query(sqlx::AssertSqlSafe(sql)).select_as::<Prompt>().await?.into_iter().next())
    }

    async fn prompt(id: i32) -> Result<Option<Prompt>> {
        let sql = format!("SELECT {PROMPT_COLUMNS} FROM lobby_prompts WHERE id = $1");
        Ok(db::default_connection()?.query(sqlx::AssertSqlSafe(sql)).bind(id).select_as::<Prompt>().await?.into_iter().next())
    }

    async fn gathering(&self, place: &Where, open: &[Room], in_room: &(dyn Fn(&Room) -> Vec<String> + Sync), plan: &Planned, t: i64) -> Result<Option<i64>> {
        let lobby: Vec<String> = self.trio().into_iter().filter(|p| place_of(place, p) == Some(self.lobby())).collect();
        let cur = Self::current_prompt().await?;
        if lobby.len() < 2 {
            // the gathering broke up (an undo stays in force while people trickle back)
            if let Some(cur) = &cur
                && !(cur.state == "undone" && t - cur.created_at < UNDO_QUIET)
            {
                self.end_gathering(cur, t).await?;
            }
            return Ok(None);
        }
        if let Some(cur) = &cur {
            let Some(posted) = cur.posted_at.filter(|_| cur.state == "open") else { return Ok(None) };
            if self.is_card(cur.id).await? {
                return Ok(None); // the night's card stays until it's answered or its night moves on
            }
            if t - posted < PROMPT_TTL {
                return Ok(Some(posted + PROMPT_TTL));
            }
            self.close_prompt(cur, "expired").await?;
            return Ok(None);
        }
        // a started night owns the Lobby; and with someone already in a game room, joiners get pulled there
        if plan.on || !plan.rooms.is_empty() || open.iter().any(|r| !in_room(r).is_empty()) {
            return Ok(None);
        }
        // the gathering started when the second of us got here (their Lobby stretch, as tracked for stats)
        let (lobby_id, l) = (self.lobby().to_owned(), list(&lobby));
        let mut starts = db::query!(
            "SELECT started_at FROM voice_segments WHERE open = true AND channel_id = {lobby_id} AND user_id IN (SELECT jsonb_array_elements_text({l}::jsonb))"
        )
        .select_as::<i64>()
        .await?;
        starts.sort_unstable();
        let since = if starts.len() >= 2 { starts[1] } else { t };
        if t < since + GATHER_AFTER {
            return Ok(Some(since + GATHER_AFTER));
        }
        if let Some(night) = &plan.night {
            // a locked-in night ahead: its own rules, never the question
            self.night_card(place, &lobby, open, night, t).await?;
            return Ok(None);
        }
        // tonight's card already names a game: that's the answer
        match self.tonights_game(&self.time.at(t).day).await? {
            // only assumed (nobody has picked it yet): no question, and nobody is moved either
            Some((_, true)) => return Ok(None),
            Some((game, false)) => {
                self.auto_move(&game, &lobby, t, Some(format!("🎮 Tonight's card says **{game}**, so I brought you over."))).await?;
                return Ok(None);
            }
            None => {}
        }
        // game detection: two playing the same game and nobody playing another → no need to ask
        let (of, unknown) = if self.presences_on() { self.playing_games(&lobby).await? } else { (Vec::new(), None) };
        let one = one_game(&of);
        if let Some((game, by)) = &one
            && by.len() >= 2
        {
            self.auto_move(game, by, t, None).await?;
            return Ok(None);
        }
        self.ask(t, one.map(|(g, _)| g), unknown).await?;
        Ok(Some(t + PROMPT_TTL))
    }
}

// ---------------------------------------------------------------- ⚔️ early birds (a locked-in night ahead)

impl Spontaneous {
    /// Open rooms of the night's game: being there counts as here.
    fn night_rooms(night: &Ahead, open: &[Room]) -> BTreeSet<String> {
        open.iter().filter(|r| r.game.to_lowercase() == night.game.to_lowercase()).map(|r| r.channel_id.clone()).collect()
    }

    /// Who's here for the night (the Lobby, or a room of its game) and who isn't.
    fn here_for(&self, place: &Where, night: &Ahead, open: &[Room]) -> (Vec<String>, Vec<String>) {
        let mut ids = Self::night_rooms(night, open);
        ids.insert(self.lobby().to_owned());
        self.trio().into_iter().partition(|p| ids.contains(place_of(place, p).unwrap_or("")))
    }

    /// Two or more of `users` shown in one of our games that isn't the night's: don't start the wrong game.
    async fn wrong_game(&self, users: &[String], night: &Ahead) -> Result<bool> {
        if !self.presences_on() {
            return Ok(false);
        }
        let (of, _) = self.playing_games(users).await?;
        Ok(of.iter().filter(|(_, g)| g.to_lowercase() != night.game.to_lowercase()).count() >= 2)
    }

    /// Whether a gathering's row is the night's card (not the question).
    async fn is_card(&self, id: i32) -> Result<bool> {
        Ok(!db::query!("SELECT prompt_id FROM night_cards WHERE prompt_id = {id}").select_as::<i32>().await?.is_empty())
    }

    /// "Just hanging out" (or ↩ back to the Lobby) on this gathering: the bot leaves it alone.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn left_alone(&self) -> Result<bool> {
        let cur = db::query!("SELECT state FROM lobby_prompts WHERE current = true").select_as::<String>().await?;
        Ok(cur.first().is_some_and(|s| s == "dismissed" || s == "undone"))
    }

    async fn card_message(&self, id: i32, night: &Ahead, missing: &[String]) -> Result<Value> {
        let emoji = self.games.emoji_for(&night.game).await?;
        let btn = |label: &str, custom_id: String, e: &str, style: u8| json!({ "type": 2, "style": style, "label": label, "custom_id": js_slice(&custom_id, 100), "emoji": { "name": e } });
        let waiting = if missing.is_empty() { String::new() } else { format!("Still waiting on {}. ", names(missing)) };
        Ok(json!({
            "flags": IS_COMPONENTS_V2 | SILENT,
            "allowed_mentions": { "parse": [] },
            "components": [{
                "type": 17,
                "accent_color": 0x00eb_459e,
                "components": [
                    { "type": 10, "content": format!("### {emoji} {} at <t:{}:t> · you're early\n-# {waiting}Want the room already?", night.game, night.start_at) },
                    { "type": 1, "components": [btn("Open the room", format!("lob:{id}:g:{}", night.game), &emoji, 1), btn("Just hanging out", format!("lob:{id}:chill"), "🛋️", 2)] },
                ],
            }],
        }))
    }

    /// Two or more of us in the Lobby, the night ahead: both shown in the night's game → straight
    /// in (↩ to undo); everyone here and the right game → nothing (`early` starts it); else the card.
    async fn night_card(&self, place: &Where, lobby: &[String], open: &[Room], night: &Ahead, t: i64) -> Result<()> {
        if night.start_at - t <= CARD_LAST {
            return Ok(());
        }
        let (here, missing) = self.here_for(place, night, open);
        if self.presences_on() {
            let (of, _) = self.playing_games(lobby).await?;
            if let Some((game, by)) = one_game(&of)
                && by.len() >= 2
                && game.to_lowercase() == night.game.to_lowercase()
            {
                return self.auto_move(&night.game, &by, t, None).await;
            }
        }
        if missing.is_empty() && !self.wrong_game(&here, night).await? {
            return Ok(());
        }
        // claim → post → record, never cut short; a failed post leaves the gathering quiet
        let me = self.clone();
        let night = night.clone();
        uninterruptible(async move {
            let claim = db::query!("INSERT INTO lobby_prompts (created_at, state) VALUES ({t}, 'open') ON CONFLICT DO NOTHING RETURNING id").insert_returning().await?;
            let Some(claim) = claim else { return Ok(()) };
            let id: i32 = claim.try_get("id")?;
            let (day, start) = (night.day.clone(), night.start_at);
            db::query!("INSERT INTO night_cards (prompt_id, day, start_at) VALUES ({id}, {day}, {start})").insert().await?;
            let posted: Result<()> = async {
                let body = me.card_message(id, &night, &missing).await?;
                let msg = me.discord.create_message(me.ask_in(), body).await?;
                let mid = msg.id;
                db::query!("UPDATE lobby_prompts SET message_id = {mid}, posted_at = {t} WHERE id = {id}").update().await?;
                Ok(())
            }
            .await;
            if let Err(e) = posted {
                db::query!("UPDATE lobby_prompts SET state = 'failed' WHERE id = {id}").update().await?;
                me.failed("posting the early-bird card", &e, &[]);
            }
            Ok(())
        })
        .await
    }

    /// ⚔️ Early birds: all three of us here (the Lobby, or an open room of the night's game) for
    /// [`EARLY_AFTER`], before a locked-in night inside [`WINDOW`]: the night to start now.
    /// Otherwise when to look again.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn early(&self, place: &Where, at: Option<i64>) -> Result<Early> {
        let t = at.unwrap_or_else(|| self.clock.now_sec());
        let plan = self.planned(t).await?;
        let Some(night) = plan.night.filter(|n| n.start_at > t && !plan.on) else { return Ok(Early::default()) };
        let open = self.voice.open_rooms().await?;
        let (here, missing) = self.here_for(place, &night, &open);
        if !missing.is_empty() || self.left_alone().await? || self.wrong_game(&here, &night).await? {
            return Ok(Early::default());
        }
        // here since the last of us got here (their current stretch, as tracked for stats)
        let mut ids = Self::night_rooms(&night, &open);
        ids.insert(self.lobby().to_owned());
        #[derive(db::FromRow)]
        struct S {
            user_id: String,
            channel_id: String,
            started_at: i64,
        }
        let l = list(&here);
        let segs = db::query!(
            "SELECT user_id, channel_id, started_at FROM voice_segments WHERE open = true AND user_id IN (SELECT jsonb_array_elements_text({l}::jsonb))"
        )
        .select_as::<S>()
        .await?;
        let since = here
            .iter()
            .map(|p| segs.iter().find(|s| s.user_id == *p && ids.contains(&s.channel_id)).map_or(t, |s| s.started_at))
            .max()
            .unwrap_or(i64::MIN);
        if t < since + EARLY_AFTER {
            return Ok(Early { start: None, due: Some(since + EARLY_AFTER) });
        }
        Ok(Early { start: Some(night), due: None })
    }

    /// One card, held to its night: gone once the night isn't ahead any more, else showing its start.
    async fn reconcile(&self, p: &Prompt, card_day: &str, card_start: i64) -> Result<()> {
        #[derive(db::FromRow)]
        struct N {
            day: String,
            stage: String,
            reminded: bool,
            game: Option<String>,
            start_at: Option<i64>,
        }
        let n = db::query!("SELECT day, stage, reminded, game::text AS game, start_at FROM game_nights WHERE day = {card_day}").select_one_as::<N>().await?;
        let Some(n) = n.filter(|n| n.stage == "set" && !n.reminded && n.game.is_some() && n.start_at.is_some_and(|s| s != 0)) else {
            return self.close_prompt(p, "expired").await;
        };
        let start = n.start_at.unwrap_or(0);
        if start == card_start {
            return Ok(());
        }
        let Some(message_id) = p.message_id.as_deref() else { return Ok(()) };
        let night = Ahead { day: n.day, game: n.game.unwrap_or_default(), start_at: start };
        let place: Where = self
            .trio()
            .into_iter()
            .map(|u| {
                let c = self.presence.last_known(&u);
                (u, c)
            })
            .collect();
        let open = self.voice.open_rooms().await?;
        let (_, missing) = self.here_for(&place, &night, &open);
        let mut body = self.card_message(p.id, &night, &missing).await?;
        if let Some(o) = body.as_object_mut() {
            o.remove("flags");
        }
        // (deleted by hand: then there's nothing to follow; the row still closes with the gathering)
        if let Err(e) = self.discord.edit_message(self.ask_in(), message_id, body).await {
            tracing::info!("early-bird card edit failed {}", e.to_js_string());
        }
        let id = p.id;
        db::query!("UPDATE night_cards SET start_at = {start} WHERE prompt_id = {id}").update().await?;
        Ok(())
    }

    /// The night of `day` changed (started, called off, its start moved); with no day every open
    /// card is checked (the minute).
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn night_changed(&self, day: Option<&str>) -> Result<()> {
        #[derive(db::FromRow)]
        struct C {
            prompt_id: i32,
            day: String,
            start_at: i64,
        }
        let all = day.is_none();
        let d = day.unwrap_or_default();
        let cards = db::query!(
            "SELECT c.prompt_id, c.day, c.start_at FROM lobby_prompts p INNER JOIN night_cards c ON c.prompt_id = p.id
             WHERE p.current = true AND p.state = 'open' AND ({all} OR c.day = {d}) ORDER BY p.id"
        )
        .select_as::<C>()
        .await?;
        for c in cards {
            if let Some(p) = Self::prompt(c.prompt_id).await? {
                self.reconcile(&p, &c.day, c.start_at).await?;
            }
        }
        Ok(())
    }

    /// A tap on the question: `g` (a game), `chill`, or the follow-up `alias`. What to tell the
    /// tapper privately, if anything.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn answer(&self, id: i32, user: &str, what: &str, game: Option<&str>) -> Result<Option<Notice>> {
        let Some(p) = Self::prompt(id).await? else { return Ok(Some(Notice::Line("That question's gone 🫥".into()))) };
        match what {
            "alias" => {
                let (Some(activity), Some(game)) = (&p.activity, &p.game) else { return Ok(Some(Notice::Line("🤷".into()))) };
                db::query!(
                    "INSERT INTO game_aliases (activity, game, added_by) VALUES ({activity}, {game}, {user}) ON CONFLICT (activity) DO UPDATE SET game = {game}, added_by = {user}"
                )
                .insert()
                .await?;
                Ok(Some(Notice::Line(format!("👍 From now on, two of you in *{activity}* go straight to **{game}**."))))
            }
            "chill" => {
                if p.state != "open" {
                    return Ok(None);
                }
                db::query!("UPDATE lobby_prompts SET by = {user} WHERE id = {id}").update().await?;
                self.close_prompt(&p, "dismissed").await?;
                Ok(None)
            }
            // a game: first tap wins; the pick → the room → the question gone is never cut short
            _ => {
                let me = self.clone();
                let (user, game) = (user.to_owned(), game.unwrap_or_default().to_owned());
                uninterruptible(async move { me.pick(p, &user, &game).await }).await
            }
        }
    }

    async fn pick(&self, p: Prompt, user: &str, game: &str) -> Result<Option<Notice>> {
        let id = p.id;
        let won = db::query!("UPDATE lobby_prompts SET state = 'picked', by = {user}, game = {game} WHERE id = {id} AND state = 'open' RETURNING id")
            .update_returning_all()
            .await?;
        if won.is_empty() {
            let now = Self::prompt(id).await?;
            return Ok(Some(Notice::Line(match now {
                Some(Prompt { state, game: Some(g), by, .. }) if state == "picked" => format!("<@{}> already picked **{g}** 🙂", by.unwrap_or_default()),
                _ => "That question's closed.".into(),
            })));
        }
        let opened: Result<Option<Notice>> = async {
            let emoji = self.games.emoji_for(game).await?;
            let r = self.voice.open_room(game, Some(&emoji), OpenOptions { by: Some(user.to_owned()), ..OpenOptions::default() }).await?;
            // the early-bird card goes as before (the night takes over from it); the question turns into its result
            if let Some(m) = &p.message_id {
                if self.is_card(id).await? {
                    self.gone_everywhere(m).await;
                } else {
                    let who: Vec<String> = r.moved.iter().map(|u| spoken_name(u).to_owned()).collect();
                    let said = if who.is_empty() {
                        format!("{emoji} **{game}**: room's open (<#{}>). Nobody was in the Lobby to bring along. (picked by {})", r.channel_id, spoken_name(user))
                    } else {
                        let them = if who.len() > 1 { format!("{} and {} are", who[..who.len() - 1].join(", "), who[who.len() - 1]) } else { format!("{} is", who[0]) };
                        format!("{emoji} **{game}**: room's open (<#{}>), {them} in. (picked by {})", r.channel_id, spoken_name(user))
                    };
                    let mut inner = vec![json!({ "type": 10, "content": said })];
                    if !r.moved.is_empty() {
                        let custom_id = js_slice(&format!("lob:back:{}:{}", r.moved.join(","), r.channel_id), 100);
                        inner.push(json!({ "type": 1, "components": [{ "type": 2, "style": 2, "label": "Back to the Lobby", "emoji": { "name": "↩️" }, "custom_id": custom_id }] }));
                    }
                    let body = json!({ "flags": IS_COMPONENTS_V2, "allowed_mentions": { "parse": [] }, "components": [{ "type": 17, "accent_color": 0x0057_f287, "components": inner }] });
                    if let Err(e) = self.discord.edit_message(self.ask_in(), m, body).await {
                        tracing::info!("question result edit {}", e.to_js_string());
                        self.gone_everywhere(m).await;
                    }
                }
            }
            self.point_coming(&r.channel_id).await?;
            if let Some(activity) = &p.activity {
                // they were all in a game Discord calls something we don't know: offer to remember it (never silently)
                return Ok(Some(Notice::Message(json!({
                    "content": format!("Discord says you were playing *{activity}*. Is that **{game}**?"),
                    "components": [{ "type": 1, "components": [{ "type": 2, "style": 1, "label": js_slice(&format!("Yes, always open {game}"), 80), "custom_id": format!("lob:{id}:alias"), "emoji": { "name": "🧠" } }] }],
                }))));
            }
            // the result is on the question itself, for everyone
            Ok(None)
        }
        .await;
        match opened {
            Ok(n) => Ok(n),
            Err(e) => {
                // give the question back, so someone can try again
                db::query!("UPDATE lobby_prompts SET state = 'open', by = NULL, game = NULL WHERE id = {id}").update().await?;
                self.failed("opening a room from the Lobby question", &e, &[]);
                Ok(Some(Notice::Line("😵 Couldn't open the room just now. Try again in a moment.".into())))
            }
        }
    }

    // ---------------------------------------------------------------- pulling latecomers in

    /// Someone joined the Lobby: with exactly one game room in use (not a planned night's), bring
    /// them in, once.
    async fn pull_in(&self, change: &Change, open: &[Room], in_room: &(dyn Fn(&Room) -> Vec<String> + Sync), plan: &Planned, t: i64) -> Result<()> {
        if plan.on || !plan.rooms.is_empty() {
            return Ok(()); // a planned night's latecomers are late.rs's
        }
        let busy: Vec<&Room> = open.iter().filter(|r| !in_room(r).is_empty()).collect();
        if busy.len() != 1 {
            return Ok(());
        }
        let r = busy[0];
        let user = change.user.clone();
        // came out of that very room (to chat in the Lobby, say): that's on purpose
        let pulled: Vec<String> = serde_json::from_value(r.pulled.clone()).unwrap_or_default();
        if pulled.contains(&user) || change.from.as_deref() == Some(r.channel_id.as_str()) {
            return Ok(());
        }
        // claim first, so a quick out-and-back can't pull twice; claim → move → note is never cut short
        let me = self.clone();
        let (room, here) = (r.channel_id.clone(), in_room(r));
        uninterruptible(async move {
            let one = list(std::slice::from_ref(&user));
            let claimed = db::query!(
                "UPDATE rooms SET pulled = pulled || {one}::jsonb WHERE channel_id = {room} AND NOT jsonb_exists(pulled, {user}) RETURNING channel_id"
            )
            .update_returning_all()
            .await?;
            if claimed.is_empty() {
                return Ok(());
            }
            me.discord.move_member(&user, Some(&room)).await?;
            let line = format!("👋 Pulled <@{user}> in from the Lobby: {} {} here.", names(&here), if here.len() == 1 { "is" } else { "are" });
            me.note_at(&room, &line, std::slice::from_ref(&user), t).await;
            Ok(())
        })
        .await
    }

    /// ↩ Back to the Lobby (from a note or the question's result): whoever was moved goes back if
    /// they're still in that room, and the Lobby stays quiet for this gathering. What to tell the tapper.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn go_back(&self, channel: &str, users: &[String], message_id: Option<&str>, at: Option<i64>, message_channel: Option<&str>) -> Result<Option<String>> {
        let t = at.unwrap_or_else(|| self.clock.now_sec());
        let mut back = Vec::new();
        for u in users {
            if self.voice.voice_channel(u).await.ok().flatten().as_deref() != Some(channel) {
                continue;
            }
            match self.discord.move_member(u, Some(self.lobby())).await {
                Ok(()) => back.push(u.clone()),
                Err(e) => tracing::info!("move back failed {u} {}", e.to_js_string()),
            }
        }
        // quiet for this gathering: a current row that isn't asking
        match Self::current_prompt().await? {
            Some(cur) => {
                if cur.state == "open" {
                    self.close_prompt(&cur, "dismissed").await?;
                }
                let id = cur.id;
                db::query!("UPDATE lobby_prompts SET state = 'undone', created_at = {t} WHERE id = {id}").update().await?;
            }
            None => {
                db::query!("INSERT INTO lobby_prompts (created_at, state) VALUES ({t}, 'undone') ON CONFLICT DO NOTHING").insert().await?;
            }
        }
        if let Some(m) = message_id {
            self.delete_message(message_channel.unwrap_or(channel), m).await;
            db::query!("DELETE FROM fleeting WHERE message_id = {m}").delete().await?;
        }
        Ok(if back.is_empty() { Some("Nobody to move back: they've already left that room.".into()) } else { None })
    }
}

// ---------------------------------------------------------------- sessions

impl Spontaneous {
    /// It counts as a game night, unless the day's planned night was this same game (then it's that
    /// one). The claim → the play counted, never cut short.
    async fn count(&self, s: &mut Session) -> Result<()> {
        let (day, game) = (s.day.clone(), s.game.clone());
        let counted = uninterruptible(async move {
            let night = db::query!("SELECT day FROM game_nights WHERE day = {day} AND stage = 'set' AND reminded = true AND game = {game}::citext")
                .select_as::<String>()
                .await?;
            if !night.is_empty() {
                return Ok::<bool, Error>(false);
            }
            let claimed = db::query!("UPDATE sessions SET counted = true WHERE day = {day} AND game = {game}::citext AND counted = false RETURNING day")
                .update_returning_all()
                .await?;
            if !claimed.is_empty() {
                db::query!("UPDATE games SET plays = plays + 1 WHERE name = {game}::citext").update().await?;
            }
            Ok(true)
        })
        .await?;
        if counted {
            s.counted = true;
        }
        Ok(())
    }

    async fn edit_line(&self, s: &Session, line: &str) -> Result<()> {
        if s.line.as_deref() == Some(line) {
            return Ok(());
        }
        let Some(m) = s.message_id.as_deref().filter(|m| *m != "posting") else { return Ok(()) };
        // swept away at 03:00, or deleted by hand: fine
        match self.discord.edit_message(&self.config.game_channel_id, m, json!({ "content": line, "allowed_mentions": { "parse": [] } })).await {
            Ok(_) => {}
            Err(e) if e.is_not_found() => {}
            Err(e) => return Err(e.into()),
        }
        let (day, game) = (&s.day, &s.game);
        db::query!("UPDATE sessions SET line = {line} WHERE day = {day} AND game = {game}::citext").update().await?;
        Ok(())
    }

    /// Claim → post → record, never cut short.
    async fn post_line(&self, s: &Session, here: &[String]) -> Result<()> {
        let me = self.clone();
        let (s, here) = (s.clone(), here.to_vec());
        uninterruptible(async move {
            let (day, game) = (s.day.clone(), s.game.clone());
            let claimed = db::query!("UPDATE sessions SET message_id = 'posting' WHERE day = {day} AND game = {game}::citext AND message_id IS NULL RETURNING day")
                .update_returning_all()
                .await?;
            if claimed.is_empty() {
                return Ok(());
            }
            let line = live_line(&s, &here);
            let posted: Result<()> = async {
                let msg = me.discord.create_message(&me.config.game_channel_id, json!({ "content": line, "flags": SILENT, "allowed_mentions": { "parse": [] } })).await?;
                let mid = msg.id;
                db::query!("UPDATE sessions SET message_id = {mid}, line = {line} WHERE day = {day} AND game = {game}::citext").update().await?;
                Ok(())
            }
            .await;
            if let Err(e) = posted {
                // tried again next time
                db::query!("UPDATE sessions SET message_id = NULL WHERE day = {day} AND game = {game}::citext").update().await?;
                tracing::info!("session line failed {game} {}", e.js());
            }
            Ok(())
        })
        .await
    }

    /// A session for this room's game today, new or resumed (same game, same day = same session).
    async fn start_session(&self, r: &Room, t: i64) -> Result<Option<Session>> {
        let day = self.time.at(t).day;
        let sql = format!(
            "INSERT INTO sessions (day, game, channel_id, started_at) VALUES ($1, $2, $3, $4) ON CONFLICT (day, game) DO UPDATE SET channel_id = $3, finished = false, idle_since = NULL WHERE sessions.absorbed = false RETURNING {SESSION_COLUMNS}"
        );
        let rows = db::default_connection()?
            .query(sqlx::AssertSqlSafe(sql))
            .bind(day.clone())
            .bind(r.game.clone())
            .bind(r.channel_id.clone())
            .bind(t)
            .select()
            .await?;
        if let Some(row) = rows.first() {
            return Ok(Some(session_from(row)?));
        }
        // absorbed into the day's planned night: it stays the night's, nothing more to track
        Ok(sessions_where("day = $1 AND game = $2::citext", Some(&day), Some(&r.game)).await?.into_iter().next())
    }

    async fn step_session(&self, s: &Session, here: &[String], t: i64) -> Result<()> {
        if s.absorbed {
            return Ok(());
        }
        let mut cur = s.clone();
        let mut who = s.who.clone();
        for u in here {
            if !who.contains(u) {
                who.push(u.clone());
            }
        }
        let who_changed = who.len() != s.who.len();
        cur.who = who;
        let start = here.len() >= 2 && s.active_since.is_none();
        let stop = here.len() < 2 && s.active_since.is_some();
        if start {
            cur.active_since = Some(t);
            cur.idle_since = None;
        }
        if let (true, Some(a)) = (stop, s.active_since) {
            cur.active_since = None;
            cur.idle_since = Some(t);
            cur.together_secs = s.together_secs + (t - a);
        }
        if who_changed || start || stop {
            // only the fields that changed are written
            let mut sets = Vec::new();
            if who_changed {
                sets.push("who = $3::jsonb");
            }
            if start || stop {
                sets.extend(["active_since = $4", "idle_since = $5", "together_secs = $6"]);
            }
            let sql = format!("UPDATE sessions SET {} WHERE day = $1 AND game = $2::citext", sets.join(", "));
            #[allow(clippy::cast_possible_truncation)]
            let secs = cur.together_secs as i32;
            db::default_connection()?
                .query(sqlx::AssertSqlSafe(sql))
                .bind(s.day.clone())
                .bind(s.game.clone())
                .bind(json_text(&json!(cur.who)))
                .bind(cur.active_since)
                .bind(cur.idle_since)
                .bind(secs)
                .update()
                .await?;
        }
        if !cur.counted && together(&cur, t) >= COUNT_AFTER {
            self.count(&mut cur).await?;
        }
        // the quiet line: two minutes in, only if one of us isn't there
        let missing = self.trio().iter().any(|p| !here.contains(p));
        if cur.message_id.is_none() && here.len() >= 2 && missing && t - cur.started_at >= LINE_AFTER {
            self.post_line(&cur, here).await?;
        } else if cur.message_id.as_deref().is_some_and(|m| m != "posting") && here.len() >= 2 {
            self.edit_line(&cur, &live_line(&cur, here)).await?;
        }
        Ok(())
    }

    /// Over: the line says how long it went (or goes, if it never counted). The claim → the count
    /// → the line, never cut short.
    async fn finish_session(&self, s: &Session, t: i64) -> Result<()> {
        let me = self.clone();
        let s = s.clone();
        uninterruptible(async move {
            let end = if s.active_since.is_some() { t } else { s.idle_since.unwrap_or(t) };
            let mut fin = s.clone();
            fin.together_secs = s.together_secs + s.active_since.map_or(0, |a| t - a);
            fin.active_since = None;
            #[allow(clippy::cast_possible_truncation)]
            let secs = fin.together_secs as i32;
            let (day, game, idle) = (s.day.clone(), s.game.clone(), s.idle_since.unwrap_or(end));
            let done = db::query!(
                "UPDATE sessions SET finished = true, active_since = NULL, idle_since = {idle}, together_secs = {secs} WHERE day = {day} AND game = {game}::citext AND finished = false RETURNING day"
            )
            .update_returning_all()
            .await?;
            if done.is_empty() {
                return Ok(());
            }
            if !fin.counted && fin.together_secs >= COUNT_AFTER {
                me.count(&mut fin).await?;
            }
            let Some(m) = s.message_id.as_deref().filter(|m| *m != "posting") else { return Ok(()) };
            if fin.counted {
                me.edit_line(&fin, &done_line(&fin, t)).await?;
            } else {
                me.delete_message(&me.config.game_channel_id, m).await;
                db::query!("UPDATE sessions SET message_id = NULL, line = NULL WHERE day = {day} AND game = {game}::citext").update().await?;
            }
            Ok(())
        })
        .await
    }

    /// Sessions whose room went (archived, deleted) or that sat below two for [`END_GRACE`] wrap up.
    async fn finish_due(&self, open: &[Room], t: i64) -> Result<Vec<String>> {
        let mut done = Vec::new();
        for s in sessions_where("finished = false", None, None).await? {
            let room_open = open.iter().any(|r| r.channel_id == s.channel_id);
            if room_open && !s.idle_since.is_some_and(|i| t - i >= END_GRACE) {
                continue;
            }
            match self.finish_session(&s, t).await {
                Ok(()) => done.push(s.game.clone()),
                Err(e) => self.failed("wrapping up an unplanned session", &e, &[&s.game]),
            }
        }
        Ok(done)
    }

    async fn track_sessions(&self, open: &[Room], in_room: &(dyn Fn(&Room) -> Vec<String> + Sync), plan: &Planned, t: i64) -> Result<()> {
        let live = sessions_where("finished = false", None, None).await?;
        for r in open {
            if plan.rooms.contains(&r.channel_id) {
                continue; // a planned night: late.rs and the night's own count have it
            }
            let here = in_room(r);
            let found = live.iter().find(|x| x.channel_id == r.channel_id).cloned();
            if found.is_none() && here.len() < 2 {
                continue;
            }
            let stepped: Result<()> = async {
                let s = match found {
                    Some(s) => Some(s),
                    None => self.start_session(r, t).await?,
                };
                match s {
                    Some(s) => self.step_session(&s, &here, t).await,
                    None => Ok(()),
                }
            }
            .await;
            if let Err(e) = stepped {
                self.failed("keeping track of an unplanned session", &e, &[&r.game]);
            }
        }
        self.finish_due(open, t).await?;
        Ok(())
    }
}

// ---------------------------------------------------------------- the service's calls

impl Spontaneous {
    /// React to where everyone is (live.rs calls this after every voice change, on the heartbeat
    /// and on reconnect). `change` is the move that set it off, if any. When to look again.
    ///
    /// # Errors
    ///
    /// The database or Discord.
    pub async fn react(&self, place: &Where, at: Option<i64>, change: Option<&Change>) -> Result<Option<i64>> {
        let t = at.unwrap_or_else(|| self.clock.now_sec());
        let plan = self.planned(t).await?;
        let open = self.voice.open_rooms().await?;
        let ps = self.trio();
        let in_room = |r: &Room| -> Vec<String> { ps.iter().filter(|p| place_of(place, p) == Some(r.channel_id.as_str())).cloned().collect() };
        self.track_sessions(&open, &in_room, &plan, t).await?;
        if let Some(c) = change
            && c.to.as_deref() == Some(self.lobby())
            && ps.contains(&c.user)
        {
            self.pull_in(c, &open, &in_room, &plan, t).await?;
        }
        self.ready_room(place, &open, &plan, t).await?;
        self.gathering(place, &open, &in_room, &plan, t).await
    }

    /// The one game `users` are shown playing (and who), if there is one.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn detect(&self, users: &[String]) -> Result<Option<(String, Vec<String>)>> {
        if !self.presences_on() || users.is_empty() {
            return Ok(None);
        }
        Ok(one_game(&self.playing_games(users).await?.0))
    }

    /// The day's planned night just started with this game: a session of the same game that day is
    /// the night now.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn absorb(&self, day: &str, game: &str) -> Result<()> {
        let sql = format!(
            "UPDATE sessions SET absorbed = true, finished = true, active_since = NULL WHERE day = $1 AND game = $2::citext AND absorbed = false RETURNING {SESSION_COLUMNS}"
        );
        let rows = db::default_connection()?.query(sqlx::AssertSqlSafe(sql)).bind(day.to_owned()).bind(game.to_owned()).select().await?;
        let Some(row) = rows.first() else { return Ok(()) };
        let s = session_from(row)?;
        if s.counted {
            db::query!("UPDATE sessions SET counted = false WHERE day = {day} AND game = {game}::citext").update().await?;
            db::query!("UPDATE games SET plays = GREATEST(plays - 1, 0) WHERE name = {game}::citext").update().await?;
        }
        if let Some(m) = s.message_id.as_deref().filter(|m| *m != "posting") {
            self.delete_message(&self.config.game_channel_id, m).await;
        }
        Ok(())
    }

    /// Every minute (the leader's clock): notes and questions past their time go, sessions that
    /// have sat below two long enough (or whose room went) wrap up.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn minute(&self, at: Option<i64>) -> Result<Map<String, Value>> {
        let t = at.unwrap_or_else(|| self.clock.now_sec());
        let mut out = Map::new();
        #[derive(db::FromRow)]
        struct F {
            message_id: String,
            channel_id: String,
        }
        let due = db::query!("SELECT message_id, channel_id FROM fleeting WHERE delete_at <= {t}").select_as::<F>().await?;
        for n in &due {
            self.delete_message(&n.channel_id, &n.message_id).await;
            let m = &n.message_id;
            db::query!("DELETE FROM fleeting WHERE message_id = {m}").delete().await?;
        }
        if !due.is_empty() {
            out.insert("notes".into(), json!(due.len()));
        }
        let sql = format!("SELECT {PROMPT_COLUMNS} FROM lobby_prompts WHERE current = true AND state = 'open'");
        let cur = db::default_connection()?.query(sqlx::AssertSqlSafe(sql)).select_as::<Prompt>().await?.into_iter().next();
        if let Some(cur) = cur {
            if self.is_card(cur.id).await? {
                self.night_changed(None).await?;
            } else if cur.posted_at.is_some_and(|p| t - p >= PROMPT_TTL) {
                self.close_prompt(&cur, "expired").await?;
                out.insert("expired".into(), json!(cur.id));
            }
        }
        let finished = self.finish_due(&self.voice.open_rooms().await?, t).await?;
        if !finished.is_empty() {
            out.insert("finished".into(), json!(finished));
        }
        Ok(out)
    }
}

/// Unplanned nights that counted, by day (stats): `(day, game)`, newest first. The one copy
/// (`activity` reads it from here).
///
/// # Errors
///
/// A database error.
pub async fn counted(from_day: &str, to_day: &str) -> laravel::Result<Vec<(String, String)>> {
    #[derive(db::FromRow)]
    struct C {
        day: String,
        game: String,
    }
    let rows = db::query!("SELECT day, game::text AS game FROM sessions WHERE counted = true AND day BETWEEN {from_day} AND {to_day} ORDER BY day DESC")
        .select_as::<C>()
        .await?;
    Ok(rows.into_iter().map(|c| (c.day, c.game)).collect())
}

// ---------------------------------------------------------------- wiring (app.rs, interactions.rs, gamenight)

/// What game night tells spontaneous play and asks it ([`crate::gamenight::ports::Spontaneous`]).
pub struct NightPort(pub Arc<Spontaneous>);

fn to_fault(e: Error) -> crate::gamenight::Fault {
    match e {
        Error::Db(e) => crate::gamenight::Fault::Db(e),
        Error::Discord(e) => crate::gamenight::Fault::Discord(e),
        other => crate::gamenight::Fault::Other(Problem::from(other)),
    }
}

#[async_trait::async_trait]
impl crate::gamenight::ports::Spontaneous for NightPort {
    async fn night_changed(&self, day: &str) -> crate::gamenight::Result<()> {
        self.0.night_changed(Some(day)).await.map_err(to_fault)
    }
    async fn absorb(&self, day: &str, game: &str) -> crate::gamenight::Result<()> {
        self.0.absorb(day, game).await.map_err(to_fault)
    }
    async fn go_back(&self, channel: &str, users: &[String]) -> crate::gamenight::Result<()> {
        self.0.go_back(channel, users, None, None, None).await.map(|_| ()).map_err(to_fault)
    }
    async fn note(&self, channel: &str, text: &str, users: &[String]) -> crate::gamenight::Result<()> {
        self.0.note(channel, text, users, None).await;
        Ok(())
    }
    async fn left_alone(&self) -> crate::gamenight::Result<bool> {
        self.0.left_alone().await.map_err(to_fault)
    }
    async fn detect(&self, users: &[String]) -> crate::gamenight::Result<Option<(String, Vec<String>)>> {
        self.0.detect(users).await.map_err(to_fault)
    }
    async fn card_game(&self, day: &str) -> crate::gamenight::Result<Option<String>> {
        self.0.card_game(day).await.map_err(to_fault)
    }
    async fn recent_games(&self, n: usize) -> crate::gamenight::Result<Vec<String>> {
        self.0.recent_games(n).await.map_err(to_fault)
    }
}

/// WP6's services: the service itself.
pub fn services(app: &mut laravel::container::Registrar) {
    app.singleton(async |app| {
        Ok(Spontaneous::new(
            (*app.resolve::<AppConfig>().await?).clone(),
            app.resolve::<dyn DiscordApi>().await?,
            (*app.resolve::<LocalTime>().await?).clone(),
            app.resolve::<Games>().await?,
            app.resolve::<Voice>().await?,
            app.resolve::<Presence>().await?,
            app.resolve::<Alerts>().await?,
            app.resolve::<dyn Moments>().await?,
            (*app.resolve::<Clock>().await?).clone(),
        ))
    });
}

/// WP6's minute jobs: `calls` (📞 whoever sank tonight by not voting) and `spontaneous` (🎮
/// sessions wrap up, stale Lobby questions and notes go).
///
/// # Errors
///
/// A service couldn't be built.
pub async fn register_jobs(jobs: &crate::jobs::Jobs, app: &laravel::container::Container) -> laravel::Result<()> {
    let gn: Arc<crate::gamenight::GameNight> = app.resolve::<crate::gamenight::GameNight>().await?;
    let sp: Arc<Spontaneous> = app.resolve::<Spontaneous>().await?;
    jobs.register("calls", move || {
        let gn = gn.clone();
        async move {
            let hooks = gn.ports().hooks.clone();
            hooks.calls(&gn).await.map(Value::Object).map_err(Problem::from)
        }
    });
    jobs.register("spontaneous", move || {
        let sp = sp.clone();
        async move { sp.minute(None).await.map(Value::Object).map_err(Problem::from) }
    });
    Ok(())
}

impl crate::interactions::Interactions {
    /// WP6's taps: 🎮 the Lobby question (`lob:<id>:g:<game>`, `lob:<id>:other`,
    /// `lob:<id>:chill`, `lob:<id>:alias`) and ↩ (`lob:back:<users>[:<room>]`).
    #[must_use]
    pub fn with_wp6(self) -> Self {
        use crate::discord::response as R;
        use crate::interactions::{TRIO_ONLY, ephemeral, message};

        self.on_tap("lob", async |ix, tap| {
            if !tap.is_player {
                return Ok(ephemeral(TRIO_ONLY));
            }
            let id = tap.part(1).unwrap_or_default().to_owned();
            let what = tap.part(2).unwrap_or_default().to_owned();
            let rest = tap.parts.get(3..).map(|r| r.join(":")).unwrap_or_default();
            let tell = {
                let (ix, token) = (ix.clone(), tap.token.clone());
                move |n: Option<Notice>| {
                    if let Some(n) = n {
                        ix.followup(&token, n.followup());
                    }
                }
            };
            if id == "back" {
                // lob:back:<users>[:<room>]: a note in the room's chat, or the Lobby question's result in #game-night
                let channel = tap.i.channel_id.clone();
                let room = tap.part(3).filter(|r| !r.is_empty()).map(str::to_owned).or_else(|| channel.clone()).unwrap_or_default();
                let users: Vec<String> = what.split(',').map(str::to_owned).collect();
                let message_id = tap.i.message.as_ref().and_then(|m| m.id.clone());
                ix.later(Some("moving people back to the Lobby"), async move {
                    let sp = laravel::resolve::<Spontaneous>().await.map_err(Problem::from)?;
                    let said = sp.go_back(&room, &users, message_id.as_deref(), None, channel.as_deref()).await?;
                    tell(said.map(Notice::Line));
                    Ok::<_, Problem>(())
                });
                return Ok(json!({ "type": R::DEFERRED_UPDATE }));
            }
            if what == "other" {
                return Ok(message(laravel::resolve::<Voice>().await?.room_picker().await?));
            }
            let user = tap.user.id.clone();
            ix.later(Some("answering the Lobby question"), async move {
                let sp = laravel::resolve::<Spontaneous>().await.map_err(Problem::from)?;
                // Number(id): not a number → no such question
                let n = id.trim().parse::<i32>().unwrap_or(-1);
                let said = sp.answer(n, &user, &what, Some(&rest)).await?;
                tell(said);
                Ok::<_, Problem>(())
            });
            Ok(json!({ "type": R::DEFERRED_UPDATE }))
        });
        self
    }
}

/// WP6's actions of `/admin/gamenight`: `lobby` (🎮 where everyone is at `t`, then the bot's
/// reaction; or `answer`, or `minute`).
pub fn admin_actions(actions: &crate::routes::admin::AdminActions) {
    use crate::routes::admin::{answer, stand_ins, truthy};

    actions.on("lobby", async |input| {
        let sp: Arc<Spontaneous> = laravel::resolve::<Spontaneous>().await?.into();
        let gn: Arc<crate::gamenight::GameNight> = laravel::resolve::<crate::gamenight::GameNight>().await?.into();
        let activity: Arc<crate::activity::Activity> = laravel::resolve::<crate::activity::Activity>().await?.into();
        let config: Arc<AppConfig> = laravel::resolve::<AppConfig>().await?.into();
        stand_ins(input.players.as_deref(), async {
            if let Some(a) = &input.answer {
                let id = a.id.number();
                #[allow(clippy::cast_possible_truncation)]
                let id = if id.is_finite() { id.trunc() as i32 } else { -1 };
                let notice = sp.answer(id, &a.user, &a.what, a.game.as_deref()).await?;
                return Ok(answer(Some(json!({ "notice": notice.map(|n| n.to_json()) }))));
            }
            // 🎮 where everyone is at `t`, then the bot's reaction to it
            let t = match input.t.as_ref() {
                Some(v) => {
                    let n = v.number();
                    if !n.is_finite() {
                        return Err(Problem::text(format!("DbError: invalid input syntax for type bigint: \"{}\"", if n.is_nan() { "NaN" } else { "Infinity" })).into());
                    }
                    #[allow(clippy::cast_possible_truncation)]
                    let t = n.trunc() as i64;
                    t
                }
                None => sp.clock.now_sec(),
            };
            if truthy(input.minute.as_ref()) {
                return Ok(answer(Some(Value::Object(sp.minute(Some(t)).await?))));
            }
            // "LOBBY" stands for the configured Lobby, so a script needn't know its id
            let place: Where = input
                .r#where
                .clone()
                .unwrap_or_default()
                .into_iter()
                .map(|(u, c)| (u, c.map(|c| if c == "LOBBY" { config.lobby_channel_id.clone() } else { c })))
                .collect();
            activity.track(&place, Some(t)).await?;
            // as live does: the early birds first (⚔️ all three here before a locked-in night), then spontaneous play
            let early = gn.early_birds(Some(&place), Some(t)).await.map_err(Problem::from)?;
            let change = input.change.as_ref().map(|c| Change { user: c.user.clone(), from: c.from.clone(), to: c.to.clone() });
            let due = sp.react(&place, Some(t), change.as_ref()).await?;
            Ok(answer(Some(json!({ "due": due, "early": { "started": early.started, "due": early.due } }))))
        })
        .await
    });
}
