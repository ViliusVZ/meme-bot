//! Port of `cleanup.ts`: 🧹 every night at 03:00 (Vilnius) #game-night is swept: the bot's messages
//! from before then go (yesterday's cards, nudges, pings, late slips, roasts), so the channel only
//! ever shows what's current. Kept: pinned messages (the HQ panel), stats recaps, and anything
//! belonging to a night that's still going (a card still taking votes, a planned day ahead, a
//! started night whose room is still open). People's own messages are never touched. A night still
//! going at 03:00 doesn't wait for the next sweep: once it has ended (its rooms wrapped up), a
//! catch-up sweep takes it, once.

use std::collections::BTreeSet;
use std::sync::Arc;

use laravel::db;
use serde_json::{Map, Value, json};

use crate::activity::{claim_recap, unclaim_recap};
use crate::clock::Clock;
use crate::config::AppConfig;
use crate::discord::DiscordApi;
use crate::json::json_text;
use crate::localtime::{Local, LocalTime};
use crate::nights::Nights;
use crate::voice::{Result, uninterruptible};

/// Local hour of the sweep.
pub const HOUR: i64 = 3;
/// A night this fresh counts as going even before its room shows up.
pub const JUST_STARTED: i64 = 30 * 60;
pub const DISCORD_EPOCH: i64 = 1_420_070_400_000;

/// When a snowflake was made (ms).
#[must_use]
pub fn created_ms(id: &str) -> i64 {
    // BigInt(id): a non-number id is a defect in Node too
    let n: u64 = id.parse().unwrap_or_else(|_| panic!("SyntaxError: Cannot convert {id} to a BigInt"));
    i64::try_from(n >> 22).unwrap_or(i64::MAX) + DISCORD_EPOCH
}

/// A snowflake for a given time (tests).
#[must_use]
pub fn snowflake_at(ms: i64, n: u64) -> String {
    let base = u64::try_from(ms - DISCORD_EPOCH).unwrap_or(0) << 22;
    (base + n).to_string()
}

/// The night columns the sweep reads.
#[derive(Clone, Debug, db::FromRow)]
struct N {
    day: String,
    stage: String,
    message_id: Option<String>,
    nudge_id: Option<String>,
    start_at: Option<i64>,
    reminded: bool,
}

/// `{deleted, kept}`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Swept {
    pub deleted: usize,
    pub kept: usize,
}

impl Swept {
    fn into_map(self) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("deleted".into(), json!(self.deleted));
        m.insert("kept".into(), json!(self.kept));
        m
    }
}

/// The `Cleanup` service.
#[derive(Clone)]
pub struct Cleanup {
    config: AppConfig,
    discord: Arc<dyn DiscordApi>,
    nights: Arc<Nights>,
    time: LocalTime,
    clock: Clock,
}

impl Cleanup {
    #[must_use]
    pub fn new(config: AppConfig, discord: Arc<dyn DiscordApi>, nights: Arc<Nights>, time: LocalTime, clock: Clock) -> Self {
        Self { config, discord, nights, time, clock }
    }

    /// A started (or planned) night that's still going: not started yet, started in the last 30
    /// min, or a room of its still open (voice.rs archives a room once everyone has left a while).
    async fn going(n: &N, t: i64) -> laravel::Result<bool> {
        let start = n.start_at.unwrap_or(0);
        if !n.reminded {
            return Ok(start > t); // planned and still ahead (a start that never happened: not going)
        }
        if start > t - JUST_STARTED {
            return Ok(true);
        }
        let day = &n.day;
        let open = db::query!("SELECT channel_id FROM rooms WHERE day = {day} AND archived_at IS NULL").select_as::<String>().await?;
        Ok(!open.is_empty())
    }

    /// Message ids still in use: cards, nudges and late slips of nights that aren't over.
    async fn keepers(&self) -> laravel::Result<BTreeSet<String>> {
        let t = self.clock.now_ms().div_euclid(1000);
        let today = self.time.now().day;
        let all = db::query!(
            "SELECT day, stage, message_id, nudge_id, start_at, reminded FROM game_nights WHERE day >= {today} OR stage IN ('ask', 'game', 'time', 'set')"
        )
        .select_as::<N>()
        .await?;
        let mut live: Vec<N> = Vec::new();
        for n in all {
            let keep = n.day >= today
                || (["ask", "game", "time"].contains(&n.stage.as_str()) && !self.nights.is_over(&n.day, &n.stage))
                || (n.stage == "set" && Self::going(&n, t).await?);
            if keep {
                live.push(n);
            }
        }
        let mut ids = BTreeSet::new();
        for n in &live {
            for id in [&n.message_id, &n.nudge_id].into_iter().flatten() {
                if !id.is_empty() {
                    ids.insert(id.clone());
                }
            }
        }
        if !live.is_empty() {
            let days: Vec<String> = live.iter().map(|n| n.day.clone()).collect();
            let slips = db::query!("SELECT message_id FROM night_attendance WHERE day IN ({...days}) AND message_id IS NOT NULL").select_as::<String>().await?;
            ids.extend(slips);
        }
        Ok(ids)
    }

    /// Sweep #game-night: the bot's messages from before `cutoff_ms`, except the keepers.
    ///
    /// # Errors
    ///
    /// The database or Discord.
    pub async fn sweep(&self, cutoff_ms: i64) -> Result<Swept> {
        let me = self.discord.current_user().await?.id;
        let keep = self.keepers().await?;
        let channel = &self.config.game_channel_id;
        let mut doomed: Vec<String> = Vec::new();
        let mut before: Option<String> = None;
        // newest first, 100 at a time, back to the start of the channel
        loop {
            let query = format!("?limit=100{}", before.as_ref().map(|b| format!("&before={b}")).unwrap_or_default());
            let page = self.discord.list_messages(channel, &query).await?;
            let Some(last) = page.last() else { break };
            for m in &page {
                if m.author.id != me || m.pinned == Some(true) || keep.contains(&m.id) || created_ms(&m.id) >= cutoff_ms {
                    continue;
                }
                // 📊 weekly/monthly/yearly recaps stay
                let components = Value::Array(m.components.clone().unwrap_or_default());
                if json_text(&components).contains("recap ·") {
                    continue;
                }
                doomed.push(m.id.clone());
            }
            before = Some(last.id.clone());
            if page.len() < 100 {
                break;
            }
        }
        // bulk delete takes 2–100 messages younger than 14 days; anything else goes one by one
        let now = self.clock.now_ms();
        #[allow(clippy::cast_possible_truncation)]
        let young_ms = (13.5 * 86_400_000.0) as i64;
        let young: Vec<String> = doomed.iter().filter(|id| now - created_ms(id) < young_ms).cloned().collect();
        let mut old: Vec<String> = doomed.iter().filter(|id| !young.contains(id)).cloned().collect();
        for batch in young.chunks(100) {
            if batch.len() == 1 {
                old.push(batch[0].clone());
            } else {
                self.discord.bulk_delete(channel, batch).await?;
            }
        }
        for id in &old {
            let _ = self.discord.delete_message(channel, id).await;
        }
        // whatever we deleted is no longer a card or a nudge
        if !doomed.is_empty() {
            db::query!("UPDATE game_nights SET message_id = NULL WHERE message_id IN ({...doomed})").update().await?;
            db::query!("UPDATE game_nights SET nudge_id = NULL WHERE nudge_id IN ({...doomed})").update().await?;
        }
        Ok(Swept { deleted: doomed.len(), kept: keep.len() })
    }

    /// After today's sweep: a night from an earlier day that was still going at 03:00 and has ended
    /// since gets the sweep again (once per night), so no finished night's card lives into the day.
    async fn catch_up(&self, l: &Local) -> Result<Map<String, Value>> {
        let t = self.clock.now_ms().div_euclid(1000);
        let today = &l.day;
        let left = db::query!(
            "SELECT day, stage, message_id, nudge_id, start_at, reminded FROM game_nights WHERE day < {today} AND stage = 'set' AND message_id IS NOT NULL"
        )
        .select_as::<N>()
        .await?;
        for n in left {
            if Self::going(&n, t).await? {
                continue;
            }
            let key = format!("cleanup:after:{}", n.day);
            if !claim_recap(&self.clock, &key).await? {
                continue;
            }
            let r = match self.sweep(self.time.wall_to_unix(l.y, l.m, l.d, HOUR, 0) * 1000).await {
                Ok(r) => r,
                Err(e) => {
                    unclaim_recap(&key).await?;
                    return Err(e);
                }
            };
            let mut out = Map::new();
            out.insert("catchUp".into(), Value::String(n.day.clone()));
            out.extend(r.into_map());
            return Ok(out);
        }
        Ok(Map::new())
    }

    /// Minute job: the 03:00 sweep, once a day (claimed in the database, so it can't run twice).
    ///
    /// # Errors
    ///
    /// The database or Discord (the claim is given back).
    pub async fn nightly(&self) -> Result<Map<String, Value>> {
        let l = self.time.now();
        if l.hour < HOUR {
            return Ok(Map::new());
        }
        let key = format!("cleanup:{}", l.day);
        // the claim → the deletes → the cleared ids is never cut short: cut after the deletes, the
        // nights would keep ids of messages that no sweep lists again
        let me = self.clone();
        uninterruptible(async move {
            if !claim_recap(&me.clock, &key).await? {
                return me.catch_up(&l).await; // swept today already: only the catch-up
            }
            // a failure gives the claim back: the next minute tries again
            match me.sweep(me.time.wall_to_unix(l.y, l.m, l.d, HOUR, 0) * 1000).await {
                Ok(r) => Ok(r.into_map()),
                Err(e) => {
                    unclaim_recap(&key).await?;
                    Err(e)
                }
            }
        })
        .await
    }
}
