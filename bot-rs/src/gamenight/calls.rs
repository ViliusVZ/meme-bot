//! gamenight.ts "📞 calling a ghost" (WP6): `startCalls`, the `calls` job (`callGhosts`),
//! `runRound`, `sendStep`, `claimStep`, `newRound`, `endCalls`, `answerCall`, `lateYes`, `lateNo`,
//! `testCall`.
//!
//! 30 Nov, the owner: "lionixity just for the love of god can't vote in time. can bot start calling
//! her on discord directly, whenever she fails to vote in time? once every 15 minutes until she
//! votes". A bot can't ring anyone, so every 15 minutes it fakes a phone call in her DMs: five
//! ringing messages 5 s apart, a voicemail (a real Discord voice message, WP8's `send_voicemail`),
//! then the question with ✅ / ❌. A new round clears the last one's rings and question; the
//! voicemails pile up. It starts when the night is called off with her as a ghost (and she is on
//! `GHOST_CALLS`; `none` turns it off) and stops when she answers, joins the other two in voice, or
//! at midnight. DMs closed: one call per round in #game-night instead (no rings, no voicemail).
//!
//! Every step of a round is claimed in the database before it's sent (compare-and-set on `step`),
//! so a restart or a second copy never sends a step twice; a round whose runner died is picked up
//! where it stopped by the next minute.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use laravel::db;
use serde_json::{Map, Value, json};

use super::time::{Who, today};
use super::{Fault, GameNight, Night, OPEN, Pending, Result, mention};
use crate::config::allowed_mentions;
use crate::json::json_text;
use crate::lines::spoken_name;

const CALL_EVERY: i64 = 15 * 60;
const RING_GAP: Duration = Duration::from_secs(5);
/// A round's steps: rings 0-4, the voicemail (5), the question (6).
const RINGS: i64 = 5;
const VOICEMAIL: i64 = 5;
const QUESTION: i64 = 6;
const STEPS: i64 = 7;
/// A round whose last step is older than this has lost its runner (a restart): the minute picks it up.
const STALE: i64 = 20;

/// The ringing: five short messages, so her phone buzzes like a call.
pub const RING_LINES: [&str; 5] = ["📞 Klodas is calling…", "📞 ring… ring…", "📳 bzzz… bzzz…", "📞 Incoming call: GAME NIGHT", "📞 ring… ring… ring…"];

/// What each round's question says, more desperate as it goes ({others}: the other two, by name).
pub const CALL_LINES: [&str; 7] = [
    "Game night got called off: you didn't vote in time. {others} are still up for it. Are you in?",
    "It's me again. {others} are waiting. Are you in?",
    "Hello? This is the game night bot. {others} miss you. In or out?",
    "One button. That's all it takes. In or out?",
    "This is getting awkward for both of us. Just tap something.",
    "I will keep calling until midnight. I have nothing else to do.",
    "Still here. Still calling. Please, for the love of god, tap a button.",
];

/// 🎙️ The voicemails, said by Klodas in a clear English voice; more desperate with each round.
pub const VOICEMAIL_LINES: [&str; 10] = [
    "Hi {name}, it's Klodas. Game night is waiting on your vote. Open Discord and tap a button.",
    "{name}, Klodas again. {others} are sitting in voice, staring at the wall. Just tap I'm in.",
    "Hello, this is Klodas from game night. Your vote is very important to us. Please tap a button.",
    "{name}. It's me, the game night bot. I'm not angry. I'm just disappointed. Tap something.",
    "This is your fifth missed call from Klodas. Game night is still waiting, {name}.",
    "{name}, I told {others} you were coming. Please don't make me a liar. Tap I'm in.",
    "Breaking news. Local legend {name} ignores the game night bot for over an hour. More at eleven.",
    "{name}, I've started talking to myself. Please come back. One tap.",
    "It's Klodas. I will keep calling until midnight. I have no other hobbies, {name}.",
    "{name}. Please. One tap. That's all. For the love of god.",
];

/// The test round's day prefix (`/admin/ghostcall`): `gn:calls:test-<day>:<user>`.
const TEST: &str = "test-";
/// What a test round's card says once pressed.
const TEST_OVER: &str = "📞 That was a test call.";

/// `CALLS`: one call series per person and night.
#[must_use]
pub fn calls_key(day: &str, user: &str) -> String {
    format!("gn:calls:{day}:{user}")
}

fn pick(pool: &[&'static str], round: i64) -> &'static str {
    let i = usize::try_from(round.max(1)).unwrap_or(1).min(pool.len());
    pool[i - 1]
}

/// The voicemail's words for round `n`.
#[must_use]
pub fn voicemail_line(n: i64, name: &str, others: &str) -> String {
    pick(&VOICEMAIL_LINES, n).replace("{name}", name).replace("{others}", others)
}

fn call_buttons(day: &str) -> Value {
    json!([{
        "type": 1,
        "components": [
            { "type": 2, "style": 3, "label": "I'm in", "emoji": { "name": "✅" }, "custom_id": format!("gn:{day}:call:yes") },
            { "type": 2, "style": 4, "label": "Not tonight", "emoji": { "name": "❌" }, "custom_id": format!("gn:{day}:call:no") },
        ],
    }])
}

/// A call series: `n` rounds started, the next due at `next`; `step` steps of the current round
/// done (claimed at `stepAt`); `ch` the DM (or #game-night once DMs are refused); `rings` and `q`
/// the current round's messages, `oldQ` the last round's question, `vm` the voicemails.
#[derive(Clone, Debug, Default)]
struct Calls {
    n: i64,
    next: i64,
    step: Option<i64>,
    step_at: Option<i64>,
    via: Option<String>,
    ch: Option<String>,
    rings: Vec<String>,
    q: Option<String>,
    old_q: Option<String>,
    done: Option<String>,
}

impl Calls {
    fn from(v: &Value) -> Self {
        let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
        let i = |k: &str| v.get(k).and_then(Value::as_f64).map(|x| x as i64);
        Self {
            n: i("n").unwrap_or(0),
            next: i("next").unwrap_or(0),
            step: i("step"),
            step_at: i("stepAt"),
            via: s("via"),
            ch: s("ch"),
            rings: v.get("rings").and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect()).unwrap_or_default(),
            q: s("q"),
            old_q: s("oldQ"),
            done: s("done"),
        }
    }

    fn in_channel(&self) -> bool {
        self.via.as_deref() == Some("channel")
    }
}

/// Rounds being worked by this copy (so the minute doesn't start a second runner for one).
#[derive(Clone, Default)]
pub struct Rounds(Arc<Mutex<HashSet<String>>>);

impl Rounds {
    fn has(&self, key: &str) -> bool {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).contains(key)
    }
    fn add(&self, key: &str) -> bool {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).insert(key.to_owned())
    }
    fn remove(&self, key: &str) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).remove(key);
    }
}

/// What a late answer did (`lateYes` / `lateNo`).
enum Late {
    On,
    Off(String),
    No,
    Moved,
}

/// What a late answer still has to do once it's decided: all of it talks to Discord.
enum Finish {
    Nothing,
    /// the card shows her answer (her ❌, or her ✅ on a night that stays off)
    Refresh,
    /// the night is back on: strike the roast, carry her yes into the step it sank at, settle,
    /// redraw the card, and say so in #game-night
    BackOn { stage: String, others: Vec<String> },
}

/// What the call says once answered.
fn late_said(r: &Late, voice: bool) -> String {
    match r {
        Late::On if voice => "🎧 You joined them in voice: that counts as I'm in. Game night is back on!".to_owned(),
        Late::On => "✅ You're in! Game night is back on: see #game-night.".to_owned(),
        Late::Off(why) => format!("✅ Noted, you're in. But the night stays off: {why}."),
        Late::No => "😴 Noted: not tonight. The roast stands.".to_owned(),
        Late::Moved => "📞 Game night has already moved on.".to_owned(),
    }
}

/// The rest of a tapped answer, run after Discord has the reply (N2: the tap used to wait for all
/// of it, ~2.5 s on the test bot, against Discord's 3 s).
pub type AfterAnswer = super::Work;

impl GameNight {
    /// ⏱️ The `calls` job, through this night's hooks (the job and the tests).
    pub async fn calls(&self) -> Result<Map<String, Value>> {
        let hooks = self.ports().hooks.clone();
        hooks.calls(self).await
    }

    async fn others_of(&self, user: &str) -> String {
        let names: Vec<&str> = self.trio().iter().filter(|p| *p != user).map(|p| spoken_name(p)).collect();
        if names.is_empty() { "the others".into() } else { names.join(" and ") }
    }

    /// Round `n`'s question ("📞 Call 3 · …"); in #game-night it names her first.
    async fn call_text(&self, user: &str, n: i64, in_channel: bool) -> String {
        let line = pick(&CALL_LINES, n).replacen("{others}", &self.others_of(user).await, 1);
        format!("📞 **Call {n}** · {}{line}\n-# A new call every 15 minutes until you answer, or midnight.", if in_channel { format!("{} ", mention(user)) } else { String::new() })
    }

    /// 🎙️ Round `n`'s voicemail in the DM: a voice message (WP8), or the line as text.
    async fn send_voicemail(&self, ch: &str, user: &str, n: i64) -> Result<String> {
        let line = voicemail_line(n, spoken_name(user), &self.others_of(user).await);
        let tts = laravel::resolve::<dyn crate::tts::Tts>().await?;
        Ok(crate::botvoice::send_voicemail(self.discord(), &*tts, ch, &line, n).await?)
    }

    async fn set_question(key: &str, id: &str) -> Result<()> {
        let path = "{q}";
        db::query!("UPDATE settings SET value = jsonb_set(value, {path}::text[], to_jsonb({id}::text)) - 'oldQ' WHERE key = {key}").update().await?;
        Ok(())
    }

    /// One step of round `n`, sent: the message id (none: a step #game-night skips).
    async fn send_step(&self, key: &str, day: &str, user: &str, c: &Calls, step: i64, prefix: &str) -> Result<Option<String>> {
        let n = c.n;
        let game_channel = self.config().game_channel_id.clone();
        // #game-night (DMs closed): only the question, naming her
        if c.in_channel() {
            if step != QUESTION {
                return Ok(None);
            }
            let body = json!({ "content": self.call_text(user, n, true).await, "components": call_buttons(day), "allowed_mentions": allowed_mentions(&[user.to_owned()]) });
            let m = self.discord().create_message(&game_channel, body).await?;
            Self::set_question(key, &m.id).await?;
            if let Some(old) = &c.old_q
                && let Err(e) = self.discord().delete_message(&game_channel, old).await
            {
                self.log_info(&format!("📞 old call delete {}", Fault::from(e).text()));
            }
            return Ok(Some(m.id));
        }
        let ch = match &c.ch {
            Some(ch) => ch.clone(),
            None => {
                let opened = self.discord().create_dm(user).await?;
                let ch = opened.id;
                let path = "{ch}";
                db::query!("UPDATE settings SET value = jsonb_set(value, {path}::text[], to_jsonb({ch}::text)) WHERE key = {key}").update().await?;
                ch
            }
        };
        if step < RINGS {
            let content = format!("{}{}", if step == 0 { prefix } else { "" }, RING_LINES[usize::try_from(step).unwrap_or(0)]);
            let m = self.discord().create_message(&ch, json!({ "content": content, "allowed_mentions": { "parse": [] } })).await?;
            crate::settings::append_id(key, "rings", &m.id).await?;
            return Ok(Some(m.id));
        }
        if step == VOICEMAIL {
            let id = self.send_voicemail(&ch, user, n).await?;
            crate::settings::append_id(key, "vm", &id).await?;
            return Ok(Some(id));
        }
        let body = json!({ "content": self.call_text(user, n, false).await, "components": call_buttons(day), "allowed_mentions": { "parse": [] } });
        let m = self.discord().create_message(&ch, body).await?;
        Self::set_question(key, &m.id).await?;
        // a newer card replaces the day's test card too: its buttons come off (fix round 2)
        if !day.starts_with(TEST) {
            self.retire_test_card(&calls_key(&format!("{TEST}{day}"), user)).await;
        }
        if let Some(old) = &c.old_q
            && let Err(e) = self.discord().delete_message(&ch, old).await
        {
            self.log_info(&format!("📞 old question delete {}", Fault::from(e).text()));
        }
        Ok(Some(m.id))
    }

    /// Claim the next step of the current round (compare-and-set): the step, or none if it isn't ours.
    async fn claim_step(key: &str, c: &Calls, t: i64) -> Result<Option<i64>> {
        let s = c.step.unwrap_or(0);
        if s >= STEPS {
            return Ok(None);
        }
        let patch = json_text(&json!({ "step": s + 1, "stepAt": t }));
        let n = c.n;
        let r = db::query!(
            "UPDATE settings SET value = value || {patch}::jsonb WHERE key = {key} AND (value->>'n')::int = {n} AND coalesce((value->>'step')::int, 0) = {s} AND value->>'done' IS NULL RETURNING key"
        )
        .update_returning_all()
        .await?;
        Ok(if r.is_empty() { None } else { Some(s) })
    }

    async fn calls_of(&self, key: &str) -> Result<Option<Calls>> {
        Ok(self.get_setting(key).await?.filter(|v| !v.is_null()).map(|v| Calls::from(&v)))
    }

    /// Work a round's steps until it's done, she answers, or a step isn't ours (`runRound`).
    async fn run_round(&self, key: &str, day: &str, user: &str, prefix: &str) -> Result<()> {
        loop {
            let Some(c) = self.calls_of(key).await? else { return Ok(()) };
            if c.done.is_some() {
                return Ok(());
            }
            let t = self.now();
            let Some(s) = Self::claim_step(key, &c, t).await? else { return Ok(()) };
            match self.send_step(key, day, user, &c, s, prefix).await {
                Err(e) => {
                    // DMs closed (Discord refuses): the series moves to #game-night, starting with this round's question
                    if let Fault::Discord(d) = &e
                        && d.tag() == "DiscordRejected"
                        && !c.in_channel()
                    {
                        tracing::info!("📞 can't DM {user} ({}): calling in game night instead", d.status().map(|s| s.to_string()).unwrap_or_default());
                        let patch = json_text(&json!({ "via": "channel", "step": QUESTION }));
                        db::query!("UPDATE settings SET value = value || {patch}::jsonb WHERE key = {key}").update().await?;
                        continue;
                    }
                    tracing::warn!("📞 call {} step {s} to {user} not sent {}", c.n, e.text());
                }
                Ok(sent) => {
                    // she answered while this step was on its way: a ring (or a question) sent after the answer goes too
                    if let Some(after) = self.calls_of(key).await?
                        && after.done.is_some()
                        && (s < RINGS || s == QUESTION)
                        && let Some(id) = sent
                    {
                        let ch = if after.in_channel() { self.config().game_channel_id.clone() } else { after.ch.clone().unwrap_or_default() };
                        let _ = self.discord().delete_message(&ch, &id).await;
                    }
                }
            }
            if s < RINGS - 1 {
                self.inner.clock.sleep(RING_GAP).await;
            }
        }
    }

    /// Start (or pick up) a round's runner in the background, once per copy (`workRound`).
    fn work_round(&self, rounds: &Rounds, key: &str, day: &str, user: &str) {
        if !rounds.add(key) {
            return;
        }
        let (me, rounds, key, day, user) = (self.clone(), rounds.clone(), key.to_owned(), day.to_owned(), user.to_owned());
        laravel::task::spawn(crate::config::Overrides::current().scope(async move {
            if let Err(e) = me.run_round(&key, &day, &user, "").await {
                tracing::warn!("📞 round for {user} stopped {}", e.text());
            }
            rounds.remove(&key);
        }));
    }

    /// A new round: claimed first (one per 15 minutes, whoever asks), the last round's rings and
    /// question deleted, then worked (`newRound`).
    #[allow(clippy::too_many_arguments)]
    async fn new_round(&self, rounds: &Rounds, key: &str, day: &str, user: &str, raw: &Value, c: &Calls, t: i64) -> Result<bool> {
        let mut fresh = raw.as_object().cloned().unwrap_or_default();
        fresh.insert("n".into(), json!(c.n + 1));
        fresh.insert("next".into(), json!(t + CALL_EVERY));
        fresh.insert("step".into(), json!(if c.in_channel() { QUESTION } else { 0 }));
        fresh.insert("stepAt".into(), json!(t));
        fresh.insert("rings".into(), json!([]));
        fresh.remove("q");
        if let Some(q) = &c.q {
            fresh.insert("oldQ".into(), json!(q));
        }
        let text = json_text(&Value::Object(fresh));
        let n = c.n;
        let claimed = db::query!("UPDATE settings SET value = {text}::jsonb WHERE key = {key} AND (value->>'n')::int = {n} AND value->>'done' IS NULL RETURNING key").update_returning_all().await?;
        if claimed.is_empty() {
            return Ok(false);
        }
        let ch = if c.in_channel() { self.config().game_channel_id.clone() } else { c.ch.clone().unwrap_or_default() };
        for id in &c.rings {
            if let Err(e) = self.discord().delete_message(&ch, id).await {
                self.log_info(&format!("📞 old call delete {}", Fault::from(e).text()));
            }
        }
        self.work_round(rounds, key, day, user);
        Ok(true)
    }

    /// Start calling the listed ghosts of a night just called off (today only; once per person and
    /// night) (`startCalls`).
    pub(crate) async fn start_calls(&self, n: &Night, who: &Who) -> Result<()> {
        let w = self.when();
        if n.day != today(&w) {
            return Ok(());
        }
        for (p, why) in who {
            if why == "ghost" && self.config().ghost_calls.contains(p) && self.claim_setting(&calls_key(&n.day, p), &json!({ "n": 0, "next": w.now })).await? {
                tracing::info!("📞 calling {p} for {}", n.day);
            }
        }
        Ok(())
    }

    /// A test round's card loses its buttons, once (fix round 2: before, they stayed live for good
    /// and answered the real night's series).
    async fn retire_test_card(&self, key: &str) {
        let Ok(Some(c)) = self.calls_of(key).await else { return };
        let (Some(q), Some(ch)) = (c.q.clone(), c.ch.clone()) else { return };
        let patch = json_text(&json!({ "done": "test-over" }));
        let claimed = db::query!("UPDATE settings SET value = value || {patch}::jsonb WHERE key = {key} AND COALESCE(value->>'done', '') <> 'test-over' RETURNING key").update_returning_all().await;
        if !claimed.is_ok_and(|r| !r.is_empty()) {
            return;
        }
        if let Err(e) = self.discord().edit_message(&ch, &q, json!({ "components": [] })).await {
            self.log_info(&format!("📞 test card edit {}", Fault::from(e).text()));
        }
    }

    /// The series ends: the rings go, the question loses its buttons and says why (a tap already
    /// did that) (`endCalls`).
    async fn end_calls(&self, key: &str, done: &str, said: Option<&str>) -> Result<bool> {
        let Some(c) = self.mark_calls_done(key, done).await? else { return Ok(false) };
        self.clear_calls(&c, said).await;
        Ok(true)
    }

    /// The series is over (the database half of [`Self::end_calls`]): the series as it was, if this
    /// call ended it.
    async fn mark_calls_done(&self, key: &str, done: &str) -> Result<Option<Calls>> {
        let patch = json_text(&json!({ "done": done }));
        let r = db::query!("UPDATE settings SET value = value || {patch}::jsonb WHERE key = {key} AND value->>'done' IS NULL RETURNING value::text AS value").update_returning_all().await?;
        let Some(row) = r.first() else { return Ok(None) };
        let text: String = row.try_get("value")?;
        Ok(Some(Calls::from(&serde_json::from_str::<Value>(&text)?)))
    }

    /// The Discord half of [`Self::end_calls`]: the rings go, and (`said`) the question says how it ended.
    async fn clear_calls(&self, c: &Calls, said: Option<&str>) {
        let ch = if c.in_channel() { self.config().game_channel_id.clone() } else { c.ch.clone().unwrap_or_default() };
        for id in &c.rings {
            if let Err(e) = self.discord().delete_message(&ch, id).await {
                self.log_info(&format!("📞 ring delete {}", Fault::from(e).text()));
            }
        }
        if let (Some(said), Some(q)) = (said, c.q.as_ref().or(c.old_q.as_ref()))
            && let Err(e) = self.discord().edit_message(&ch, q, json!({ "content": said, "components": [], "allowed_mentions": { "parse": [] } })).await
        {
            self.log_info(&format!("📞 last call edit {}", Fault::from(e).text()));
        }
    }

    /// ⏱️ Minute job: rounds that are due, rounds that lost their runner, and series that end
    /// (voice with the others, midnight) (`callGhosts`).
    pub(crate) async fn call_ghosts(&self, rounds: &Rounds) -> Result<Map<String, Value>> {
        let w = self.when();
        let day = today(&w);
        let mut done = Map::new();
        for row in crate::settings::like("gn:calls:%").await? {
            let c = Calls::from(&row.value);
            // a past day's test card: its buttons come off (fix round 2)
            if c.done.as_deref() == Some("test")
                && row.key.split(':').nth(2).and_then(|d| d.strip_prefix(TEST)).is_some_and(|d| d < day.as_str())
            {
                self.retire_test_card(&row.key).await;
                continue;
            }
            if c.done.is_some() {
                continue;
            }
            let parts: Vec<&str> = row.key.split(':').collect();
            let (Some(d), Some(user)) = (parts.get(2).filter(|s| !s.is_empty()), parts.get(3).filter(|s| !s.is_empty())) else { continue };
            let (d, user) = ((*d).to_owned(), (*user).to_owned());
            // it never carries into the next day
            if d < day {
                let said = format!("📞 {} missed call{}. Game night is over for today.", c.n, if c.n == 1 { "" } else { "s" });
                if self.end_calls(&row.key, "midnight", Some(&said)).await? {
                    done.insert(user, json!("midnight"));
                }
                continue;
            }
            if d > day {
                continue;
            }
            // in voice with one of the other two: that's an "I'm in"
            if let Some(at) = self.inner.presence.last_known(&user)
                && self.trio().iter().any(|p| *p != user && self.inner.presence.last_known(p).as_deref() == Some(at.as_str()))
            {
                let said = self.answer_call_how(&d, &user, true, true).await?;
                done.insert(user, json!(format!("voice: {said}")));
                continue;
            }
            if w.now >= c.next {
                if self.new_round(rounds, &row.key, &d, &user, &row.value, &c, w.now).await? {
                    done.insert(user, json!(format!("call {}", c.n + 1)));
                }
            } else if c.step.unwrap_or(STEPS) < STEPS && w.now - c.step_at.unwrap_or(0) > STALE && !rounds.has(&row.key) {
                // a round left half-done (a restart): on from where it stopped
                self.work_round(rounds, &row.key, &d, &user);
                done.insert(user, json!(format!("call {}, from step {}", c.n, c.step.unwrap_or(0))));
            }
        }
        Ok(done)
    }

    /// Her answer to a call (a tap): what her question now says (`answerCall`).
    ///
    /// The reply is decided from the database alone; the card, the roast, #game-night and the rings
    /// are the returned after-work, for the caller to run once Discord has the reply (N2, a
    /// deliberate difference from Node, which did all of it first).
    pub(crate) async fn answer_call(&self, day: &str, user: &str, yes: bool) -> Result<(String, Option<AfterAnswer>)> {
        let key = calls_key(day, user);
        // a test round's card (fix round 2): it never touches the real night
        if day.starts_with(TEST) {
            let _ = self.mark_calls_done(&key, "test").await?;
            return Ok((TEST_OVER.into(), None));
        }
        let Some(c) = self.calls_of(&key).await? else { return Ok(("📞 This call has ended.".into(), None)) };
        if c.done.is_some() {
            return Ok(("📞 This call has ended.".into(), None));
        }
        let w = self.when();
        if day != today(&w) {
            self.end_calls(&key, "midnight", Some("📞 Game night is over for today.")).await?;
            return Ok(("📞 Game night is over for today.".into(), None));
        }
        let (late, finish) = if yes { self.late_yes_decide(day, user).await? } else { self.late_no_decide(day, user).await? };
        let said = late_said(&late, false);
        // the round stops here, before anything else happens
        let ended = self.mark_calls_done(&key, if yes { "yes" } else { "no" }).await?;
        let (me, d, u) = (self.clone(), day.to_owned(), user.to_owned());
        let after: AfterAnswer = Box::pin(async move {
            me.finish_late(&d, &u, finish).await?;
            if let Some(c) = ended {
                me.clear_calls(&c, None).await;
            }
            Ok(())
        });
        Ok((said, Some(after)))
    }

    /// Her answer to a call (a tap, or joining the others in voice): "I'm in" puts the night back
    /// on if the other two said yes, else it's noted and the night stays off; "Not tonight" is
    /// noted and the roast stays. The series ends either way.
    async fn answer_call_how(&self, day: &str, user: &str, yes: bool, voice: bool) -> Result<String> {
        let key = calls_key(day, user);
        let Some(c) = self.calls_of(&key).await? else { return Ok("📞 This call has ended.".into()) };
        if c.done.is_some() {
            return Ok("📞 This call has ended.".into());
        }
        let w = self.when();
        if day != today(&w) {
            self.end_calls(&key, "midnight", Some("📞 Game night is over for today.")).await?;
            return Ok("📞 Game night is over for today.".into());
        }
        // the round stops here, before anything else happens
        let said0 = if voice {
            "voice"
        } else if yes {
            "yes"
        } else {
            "no"
        };
        let r = if yes { self.late_yes(day, user).await? } else { self.late_no(day, user).await? };
        let said = late_said(&r, voice);
        // a tap edits its own message (the interaction answer); joining voice edits the question here
        self.end_calls(&key, said0, if voice { Some(&said) } else { None }).await?;
        Ok(said)
    }

    /// "I'm in", late: back on if nothing else sank the night (`lateYes`), all of it at once (joining
    /// the others in voice).
    async fn late_yes(&self, day: &str, user: &str) -> Result<Late> {
        let (late, finish) = self.late_yes_decide(day, user).await?;
        self.finish_late(day, user, finish).await?;
        Ok(late)
    }

    /// [`Self::late_yes`]'s decision, in the database only: her yes, and the night back at the step
    /// she sank (or not, and why); the rest is the [`Finish`].
    async fn late_yes_decide(&self, day: &str, user: &str) -> Result<(Late, Finish)> {
        let w = self.when();
        let n = self.night_of(day).await?;
        if n.stage != "off" {
            return Ok((Late::Moved, Finish::Nothing));
        }
        let roast = n.roast.clone().unwrap_or(Value::Null);
        let stage = roast.get("stage").and_then(Value::as_str).filter(|s| OPEN.contains(s)).unwrap_or("ask").to_owned();
        let sank = |p: &str| roast.get("who").and_then(|w| w.get(p)).and_then(Value::as_str).map(str::to_owned);
        let ps = self.trio();
        let others: Vec<String> = ps.iter().filter(|p| *p != user).cloned().collect();
        // what else sank it: anyone else on the roast, or a no on the first question
        let ask = self.votes(day, "ask").await?;
        let blockers: Vec<String> = others.iter().filter(|p| sank(p).is_some_and(|s| !s.is_empty()) || ask.is(p, "no")).cloned().collect();
        if stage == "ask" || !ask.has(user) {
            self.vote(day, "ask", user, "yes").await?;
        }
        if !blockers.is_empty() {
            let why = blockers
                .iter()
                .map(|p| {
                    let s = sank(p);
                    let what = if ask.is(p, "no") || s.as_deref() == Some("no") {
                        "said no"
                    } else if s.as_deref() == Some("out") {
                        "bailed"
                    } else {
                        "didn't answer either"
                    };
                    format!("{} {what}", spoken_name(p))
                })
                .collect::<Vec<_>>()
                .join(", ");
            return Ok((Late::Off(why), Finish::Refresh));
        }
        // back at the step she sank (compare-and-set: only from off)
        let t = w.now;
        let back = if n.roasted_at.is_some() {
            db::query!("UPDATE game_nights SET stage = {stage}, stage_at = {t}, note = NULL, paused_until = NULL WHERE day = {day} AND stage = 'off' RETURNING day").update_returning_all().await?
        } else {
            db::query!("UPDATE game_nights SET stage = {stage}, stage_at = {t}, note = NULL, paused_until = NULL, roast = NULL, roast_due = NULL WHERE day = {day} AND stage = 'off' RETURNING day")
                .update_returning_all()
                .await?
        };
        if back.is_empty() {
            return Ok((Late::Moved, Finish::Nothing));
        }
        Ok((Late::On, Finish::BackOn { stage, others }))
    }

    /// "Not tonight", late: noted (her ❌ on the card), the night and the roast stay (`lateNo`).
    async fn late_no(&self, day: &str, user: &str) -> Result<Late> {
        let (late, finish) = self.late_no_decide(day, user).await?;
        self.finish_late(day, user, finish).await?;
        Ok(late)
    }

    async fn late_no_decide(&self, day: &str, user: &str) -> Result<(Late, Finish)> {
        let n = self.night_of(day).await?;
        if n.stage != "off" {
            return Ok((Late::Moved, Finish::Nothing));
        }
        self.vote(day, "ask", user, "no").await?;
        Ok((Late::No, Finish::Refresh))
    }

    /// A late answer's Discord side, in Node's order.
    async fn finish_late(&self, day: &str, user: &str, finish: Finish) -> Result<()> {
        let (stage, others) = match finish {
            Finish::Nothing => return Ok(()),
            Finish::Refresh => return self.refresh(day, None).await,
            Finish::BackOn { stage, others } => (stage, others),
        };
        self.strike_roast(day).await?;
        if stage == "game" {
            // she goes with the others' pick
            if !self.close_step(&self.night_of(day).await?, &[user.to_owned()]).await? {
                self.commit_yes(&self.night_of(day).await?, user).await?;
            }
        } else if stage == "time" {
            self.set_any_time(day, user, true).await?;
        }
        // its slow work runs now, its failures ignored (`now`)
        let now = Arc::new(Pending::default());
        self.settle(day, user, now.clone()).await?;
        now.settle().await;
        self.refresh(day, None).await?;
        let content = format!("📞 {} finally answered: in! Game night is back on. {} ⬆️", mention(user), others.iter().map(|p| mention(p)).collect::<Vec<_>>().join(" "));
        if let Err(e) = self.discord().create_message(&self.config().game_channel_id, json!({ "content": content, "allowed_mentions": allowed_mentions(&others) })).await {
            self.log_info(&format!("📞 back-on line {}", Fault::from(e).text()));
        }
        Ok(())
    }

    /// 🧪 The test bot only: one full round to `user` ("[test, ignore]" on its first ring), then the
    /// series stops; with `channel`, only round 1's voicemail, posted there (`testCall`).
    pub(crate) async fn test_call(&self, user: &str, channel: Option<&str>) -> Result<Value> {
        if let Some(ch) = channel {
            return Ok(json!({ "voicemail": self.send_voicemail(ch, user, 1).await? }));
        }
        let w = self.when();
        let day = today(&w);
        let key = calls_key(&format!("test-{day}"), user);
        db::query!("DELETE FROM settings WHERE key = {key}").delete().await?;
        self.put_setting(&key, &json!({ "n": 1, "next": w.now + 24 * 3600, "step": 0, "stepAt": w.now, "rings": [] })).await?;
        let (me, key2, user) = (self.clone(), key.clone(), user.to_owned());
        laravel::task::spawn(crate::config::Overrides::current().scope(async move {
            // its buttons answer the test round, never the real night's series (fix round 2)
            if let Err(e) = me.run_round(&key2, &format!("{TEST}{day}"), &user, "[test, ignore] ").await {
                tracing::warn!("📞 round for {user} stopped {}", e.text());
            }
            let patch = r#"{"done":"test"}"#;
            let _ = db::query!("UPDATE settings SET value = value || {patch}::jsonb WHERE key = {key2}").update().await;
        }));
        Ok(json!({ "started": key }))
    }
}
