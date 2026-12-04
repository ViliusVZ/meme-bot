//! gamenight.ts "flow": posting a day's card (`openNight`: the 17:00 job, /playtoday and 📅 plans;
//! the day's PRIMARY KEY decides who posts), reposting failed ones (`retryCards`), closing stale
//! ones (`closeStaleCards`, `closeCard`), calling a night off (`callNightOff`), and drawing a card
//! again with everyone's private copies (`refreshCard`, `syncCopies`).

use std::sync::Arc;

use laravel::db;
use serde_json::{Value, json};

use super::ports::{Mine, RenderCopy};
use super::store::{Bind, nights_where};
use super::time::{Who, awake_time, blame, close_note, local_of, today};
use super::{Fault, GameNight, Night, OPEN, RENUDGE_AFTER, Result, mention};
use crate::localtime::{poll_hour_of, weekday_of};

/// What posting a day's card did (`StartResult`, or `{skipped}`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Started {
    Skipped(&'static str),
    Card { started: bool, day: String, message_id: Option<String>, stage: String },
}

impl Started {
    #[must_use]
    pub fn started(&self) -> bool {
        matches!(self, Self::Card { started: true, .. })
    }

    /// As the job's result (`{skipped}` or the StartResult).
    #[must_use]
    pub fn to_json(&self) -> Value {
        match self {
            Self::Skipped(why) => json!({ "skipped": why }),
            Self::Card { started, day, message_id, stage } => json!({ "started": started, "day": day, "message_id": message_id, "stage": stage }),
        }
    }
}

impl GameNight {
    /// Post the card for a day (today by default) if there isn't one yet (`openNight`). `by` is the
    /// player who ran /playtoday or planned it (their yes counts at once); without it this is the
    /// 17:00 job, which acts only in the poll hour and not on a snoozed day.
    ///
    /// # Errors
    ///
    /// The database, or Discord when the card can't be posted (the claim is kept: the retry job
    /// posts it).
    pub async fn start_night(&self, by: Option<&str>, any_hour: bool, for_day: Option<&str>) -> Result<Started> {
        use tracing::Instrument as _;
        // one trace per card (architecture §14)
        let span = tracing::info_span!("GameNight.startNight", by = by.unwrap_or("the clock"), day = for_day.unwrap_or("today"));
        self.open_night(by, any_hour, for_day).instrument(span).await
    }

    async fn open_night(&self, by: Option<&str>, any_hour: bool, for_day: Option<&str>) -> Result<Started> {
        let w = self.when();
        let l = local_of(&w, w.now);
        let today_is = l.day.clone();
        let day = for_day.map_or_else(|| today_is.clone(), str::to_owned);
        if day < today_is {
            return Ok(Started::Skipped("that day is over"));
        }
        let found = self.night(&day).await?;
        if found.is_none() && by.is_none() && !any_hour {
            let c = self.config();
            if l.hour as f64 != poll_hour_of(&day, c.game_poll_hour, c.game_poll_hour_weekend) {
                return Ok(Started::Skipped("not poll hour"));
            }
            // 😴 someone snoozed planning: no automatic card (starting one by hand still works)
            if self.ports().snoozes.is_snoozed(&day).await? {
                return Ok(Started::Skipped("snoozed"));
            }
        }
        // claim → post → record runs to the end in its own task (architecture §15)
        let me = self.clone();
        let (d, b) = (day.clone(), by.map(str::to_owned));
        let posted = whole(async move { me.claim_and_post(&d, b.as_deref(), found).await }).await?;
        if posted.started()
            && let Some(by) = by
        {
            // someone kicked it off by hand: the other two hear about it (the daily card is expected)
            let tonight = if day == today_is { "tonight".to_owned() } else { format!("on {}", weekday_of(&day)) };
            let others: Vec<String> = self.trio().into_iter().filter(|p| p != by).collect();
            let me = self.clone();
            let content = format!("🎮 {} wants to play {tonight}! Are you in? ⬆️", mention(by));
            let d = day.clone();
            if let Err(e) = whole(async move { me.nudge(&d, &others, &content, true).await }).await {
                self.failed("the “wants to play” ping", &e, &[&day]);
            }
        }
        Ok(posted)
    }

    async fn claim_and_post(&self, day: &str, by: Option<&str>, found: Option<Night>) -> Result<Started> {
        let n = match found {
            Some(n) => n,
            None => {
                let at = self.now();
                db::query!("INSERT INTO game_nights (day, stage, reminded, started_by, stage_at) VALUES ({day}, 'ask', false, {by}, {at}) ON CONFLICT DO NOTHING")
                    .insert()
                    .await?;
                self.night_of(day).await?
            }
        };
        // whoever starts or plans the night is in (also when retrying a claim whose post failed); only
        // the one who claimed it
        if let Some(by) = by
            && n.started_by.as_deref() == Some(by)
            && n.stage == "ask"
            && n.message_id.is_none()
        {
            self.commit_yes(&n, by).await?;
            self.set_any_time(day, by, true).await?;
        }
        // already posted, or someone else's card: just point at it
        if n.message_id.is_some() || n.stage != "ask" {
            return Ok(Started::Card { started: false, day: day.to_owned(), message_id: n.message_id, stage: n.stage });
        }
        // the day is claimed but not posted yet: post it
        let posted = async {
            // 🏅 a streak the last card broke is said once, on this one
            self.streaks().claim_breaks(day).await?;
            let card = self.render_card(day, None, None).await?;
            let msg = self.discord().create_message(&self.config().game_channel_id, card).await?;
            let id = msg.id.clone();
            // only the first writer stores its message; a racing duplicate deletes itself
            let set = db::query!("UPDATE game_nights SET message_id = {id} WHERE day = {day} AND message_id IS NULL RETURNING day").update_returning_all().await?;
            if set.is_empty() {
                let _ = self.discord().delete_message(&self.config().game_channel_id, &msg.id).await;
                let again = self.night_of(day).await?;
                return Ok(Started::Card { started: false, day: day.to_owned(), message_id: again.message_id, stage: again.stage });
            }
            Ok::<_, Fault>(Started::Card { started: true, day: day.to_owned(), message_id: Some(msg.id), stage: "ask".into() })
        }
        .await;
        if let Err(e) = &posted {
            // keep the claim (so the daily job can't post a second poll); the retry job tries again
            self.failed("posting the game-night card", e, &[day]);
        }
        posted
    }

    /// `Nights.get`.
    pub(crate) async fn night(&self, day: &str) -> Result<Option<Night>> {
        Ok(super::store::night(day).await?)
    }

    /// A claimed day whose card failed to post: try again (`retryCards`).
    ///
    /// # Errors
    ///
    /// The database or Discord.
    pub async fn retry_cards(&self) -> Result<Vec<String>> {
        let today_is = today(&self.when());
        let rows = db::query!("SELECT day FROM game_nights WHERE message_id IS NULL AND stage = 'ask' AND day >= {today_is}").select().await?;
        let mut days = Vec::new();
        for r in rows {
            days.push(r.try_get::<String>("day")?);
        }
        for day in &days {
            self.start_night(None, true, Some(day)).await?;
        }
        Ok(days)
    }

    /// Draw every open card again (after the game list changes) (`refreshCards`).
    ///
    /// # Errors
    ///
    /// The database or Discord.
    pub async fn refresh_open(&self) -> Result<()> {
        let today_is = today(&self.when());
        let rows = db::query!("SELECT day FROM game_nights WHERE day >= {today_is} AND stage IN ('ask', 'game', 'time')").select().await?;
        for r in rows {
            self.refresh(&r.try_get::<String>("day")?, None).await?;
        }
        Ok(())
    }

    /// Cards left open past their time get closed so their buttons stop working (`closeStaleCards`).
    ///
    /// # Errors
    ///
    /// The database or Discord.
    pub async fn close_stale(&self) -> Result<Vec<String>> {
        let today_is = today(&self.when());
        let open = nights_where("day < $1 AND stage IN ('ask', 'game', 'time')", vec![Bind::Text(today_is)]).await?;
        let mut stale = Vec::new();
        for n in &open {
            if self.is_over(&n.day, &n.stage) {
                stale.push(n.day.clone());
            }
        }
        for day in &stale {
            self.close_card(day, true).await?;
        }
        Ok(stale)
    }

    /// `Nights.isOver`: asking and game picking end at midnight; time picking runs until 06:00.
    #[must_use]
    pub fn is_over(&self, day: &str, stage: &str) -> bool {
        let w = self.when();
        if day >= today(&w).as_str() {
            return false;
        }
        if stage != "time" {
            return true;
        }
        let (y, m, d) = super::time::ymd(day);
        w.now >= crate::localtime::wall_to_unix_in(&w.zone, y, m, d, 0, 0) + 30 * 3600
    }

    /// Close a card that's past its time (`closeCard`). From the minute job it draws the card again;
    /// from a tap (`rerender` false) the stage is already flipped, so it only tidies the nudge.
    pub(crate) async fn close_card(&self, day: &str, rerender: bool) -> Result<()> {
        let Some(n) = self.night(day).await? else { return Ok(()) };
        if rerender {
            if !OPEN.contains(&n.stage.as_str()) {
                return Ok(());
            }
            // the day ran out: anyone who had an hour to vote and didn't (or said no) still gets
            // roasted, in the morning; a vote that only just opened closes quietly
            let (who, _) = self.culprits(&n).await?;
            let fair = self.now() - n.stage_at.unwrap_or(0) >= RENUDGE_AFTER;
            let blamed: Who = if fair { who.clone() } else { Vec::new() };
            let note = if fair && !who.is_empty() { None } else { Some(close_note(&n.stage)) };
            if !self.call_night_off(&n, &blamed, note).await? {
                return Ok(());
            }
            self.refresh(day, None).await?;
            return Ok(());
        }
        self.clear_nudge(&n).await
    }

    /// Call the night off, once (compare-and-set on the stage), with the culprits for the roast
    /// (`callNightOff`). The roast posts now, or at 09:30 if it's the small hours.
    pub(crate) async fn call_night_off(&self, n: &Night, who: &Who, note: Option<&str>) -> Result<bool> {
        let anyone = !who.is_empty();
        let line = match note {
            Some(note) => note.to_owned(),
            None if anyone => format!("🔥 Called off: {}.", blame(who)),
            None => close_note(&n.stage).to_owned(),
        };
        if !self.advance(&n.day, &n.stage, "off", None, None, Some(&line)).await? {
            return Ok(false);
        }
        if anyone {
            let w = self.when();
            self.set_roast(&n.day, who, &n.stage, awake_time(&w, w.now)).await?;
        }
        let fresh = self.night_of(&n.day).await?;
        self.clear_nudge(&fresh).await?;
        // an early-bird card for this night in the Lobby goes with it
        if let Err(e) = self.ports().spontaneous.night_changed(&n.day).await {
            self.log_info(&format!("early-bird card after call-off {}", e.text()));
        }
        // 📞 whoever sank it by not voting (and is on the list) starts getting called (WP6)
        if let Err(e) = self.ports().hooks.start_calls(self, n, who).await {
            tracing::warn!("📞 calls not started {}", e.text());
        }
        Ok(true)
    }

    /// Draw a card again in place, and everyone's private copies (`refreshCard`). A card deleted by
    /// hand is forgotten (an ask card gets reposted by the retry job).
    ///
    /// # Errors
    ///
    /// The database or Discord.
    pub async fn refresh(&self, day: &str, mine: Option<Mine>) -> Result<()> {
        if !self.refresh_card(day).await? {
            return Ok(());
        }
        self.sync_panels(day, mine).await
    }

    /// [`Self::refresh`]'s first half: the card itself; `false` when the day has no night.
    ///
    /// # Errors
    ///
    /// The database or Discord.
    pub async fn refresh_card(&self, day: &str) -> Result<bool> {
        let Some(n) = self.night(day).await? else { return Ok(false) };
        if let Some(id) = n.message_id.clone() {
            let card = self.render_card(day, None, None).await?;
            match self.discord().edit_message(&self.config().game_channel_id, &id, card).await {
                Ok(_) => {}
                Err(e) if e.is_not_found() => {
                    db::query!("UPDATE game_nights SET message_id = NULL WHERE day = {day} AND message_id = {id}").update().await?;
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(true)
    }

    /// Bring everyone's private copies of a day's card up to date (`syncCopies`).
    ///
    /// # Errors
    ///
    /// The database, or rendering a copy.
    pub async fn sync_panels(&self, day: &str, mine: Option<Mine>) -> Result<()> {
        let me = self.clone();
        let d = day.to_owned();
        let render: RenderCopy = Arc::new(move |user: String, notice: Option<String>| {
            let (me, d) = (me.clone(), d.clone());
            Box::pin(async move { me.render_card(&d, Some(&user), notice.as_deref()).await })
        });
        self.ports().panels.sync(&format!("gn:{day}"), render, mine).await
    }
}

/// Run `work` to its end even if the caller stops waiting (`Effect.uninterruptible`): it runs in a
/// task of its own and the caller waits for it.
pub(crate) async fn whole<T: Send + 'static>(work: impl Future<Output = Result<T>> + Send + 'static) -> Result<T> {
    let overrides = crate::config::Overrides::current();
    match laravel::task::spawn(overrides.scope(work)).await {
        Ok(r) => r,
        Err(join) => Err(Fault::Other(crate::alerts::Problem::error(crate::jobs::panic_text(join)))),
    }
}

use std::future::Future;
