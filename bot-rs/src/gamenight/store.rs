//! gamenight.ts "storage": the night row, the vote buckets, the stage's compare-and-set
//! (`advance`), who sinks the night (`culprits`), and the `gn:*` settings the night keeps.

use laravel::db;
use serde_json::{Value, json};

use super::time::{READY_FOR, Votes, Who, final_call, num};
use super::{Fault, GameNight, Night, Result};
use crate::json::json_text;
use crate::settings;

/// Every column of `game_nights`, as [`night_from`] reads them.
pub const NIGHT_COLS: &str = "day, stage, message_id, game, start_at, event_id, reminded, note, nudge_id, started_by, stage_at, renudged, conflict, event_end, warned, roast::text AS roast, roast_due, roasted_at, planned_start, maybes, paused_until";

/// A night from a row with [`NIGHT_COLS`].
///
/// # Errors
///
/// A column that doesn't decode.
pub fn night_from(row: &db::AnyRow) -> laravel::Result<Night> {
    let roast: Option<String> = row.try_get("roast")?;
    Ok(Night {
        day: row.try_get("day")?,
        stage: row.try_get("stage")?,
        message_id: row.try_get("message_id")?,
        game: row.try_get("game")?,
        start_at: row.try_get("start_at")?,
        event_id: row.try_get("event_id")?,
        reminded: row.try_get("reminded")?,
        note: row.try_get("note")?,
        nudge_id: row.try_get("nudge_id")?,
        started_by: row.try_get("started_by")?,
        stage_at: row.try_get("stage_at")?,
        renudged: row.try_get("renudged")?,
        conflict: row.try_get("conflict")?,
        event_end: row.try_get("event_end")?,
        warned: row.try_get("warned")?,
        roast: roast.as_deref().map(serde_json::from_str).transpose()?,
        roast_due: row.try_get("roast_due")?,
        roasted_at: row.try_get("roasted_at")?,
        planned_start: row.try_get("planned_start")?,
        maybes: row.try_get("maybes")?,
        paused_until: row.try_get("paused_until")?,
    })
}

/// Nights matching a `WHERE` clause (its values bound in order).
///
/// # Errors
///
/// A database error.
pub async fn nights_where(clause: &str, binds: Vec<Bind>) -> laravel::Result<Vec<Night>> {
    let sql = format!("SELECT {NIGHT_COLS} FROM game_nights WHERE {clause}");
    let rows = bound(db::default_connection()?.query(sqlx::AssertSqlSafe(sql)), binds).select().await?;
    rows.iter().map(night_from).collect()
}

/// The nights an `UPDATE … ` statement changed (`RETURNING` every column is added).
///
/// # Errors
///
/// A database error.
pub async fn nights_returning(statement: &str, binds: Vec<Bind>) -> laravel::Result<Vec<Night>> {
    let sql = format!("{statement} RETURNING {NIGHT_COLS}");
    let rows = bound(db::default_connection()?.query(sqlx::AssertSqlSafe(sql)), binds).update_returning_all().await?;
    rows.iter().map(night_from).collect()
}

/// A value bound into a dynamic query.
#[derive(Clone, Debug)]
pub enum Bind {
    Text(String),
    Int(i64),
}

pub(crate) fn bound(mut q: db::AnyQuery, binds: Vec<Bind>) -> db::AnyQuery {
    for b in binds {
        q = match b {
            Bind::Text(s) => q.bind(s),
            Bind::Int(n) => q.bind(n),
        };
    }
    q
}

/// The night row of `day` (`Nights.get`).
///
/// # Errors
///
/// A database error.
pub async fn night(day: &str) -> laravel::Result<Option<Night>> {
    Ok(nights_where("day = $1", vec![Bind::Text(day.to_owned())]).await?.into_iter().next())
}

/// `voteStage`: a stage, or "until" (🏁 leave-by) or "ready" (⚡ Ready now).
pub async fn votes(day: &str, stage: &str) -> laravel::Result<Votes> {
    let rows = db::query!("SELECT user_id, choice FROM game_night_votes WHERE day = {day} AND stage = {stage}").select().await?;
    let mut out = Vec::new();
    for r in rows {
        out.push((r.try_get::<String>("user_id")?, r.try_get::<String>("choice")?));
    }
    Ok(Votes(out))
}

impl GameNight {
    /// The day's night, which must be there (`nightOf`).
    ///
    /// # Errors
    ///
    /// The row is gone ([`Fault::Gone`]), or the database.
    pub async fn night_of(&self, day: &str) -> Result<Night> {
        night(day).await?.ok_or_else(|| Fault::Gone(day.to_owned()))
    }

    pub(crate) async fn votes(&self, day: &str, stage: &str) -> Result<Votes> {
        Ok(votes(day, stage).await?)
    }

    /// Upsert one vote (`vote`).
    pub(crate) async fn vote(&self, day: &str, stage: &str, user: &str, choice: &str) -> Result<()> {
        let at = self.inner.clock.now_iso();
        db::query!(
            "INSERT INTO game_night_votes (day, stage, user_id, choice, voted_at) VALUES ({day}, {stage}, {user}, {choice}, {at})
             ON CONFLICT (day, stage, user_id) DO UPDATE SET choice = excluded.choice, voted_at = excluded.voted_at"
        )
        .insert()
        .await?;
        Ok(())
    }

    pub(crate) async fn unvote(&self, day: &str, stage: &str, user: &str) -> Result<()> {
        db::query!("DELETE FROM game_night_votes WHERE day = {day} AND stage = {stage} AND user_id = {user}").delete().await?;
        Ok(())
    }

    /// Who tapped ⚡ Ready now (or ⚡ Now) in the last [`READY_FOR`] (`readyTaps`).
    pub(crate) async fn ready_taps(&self, day: &str) -> Result<Vec<String>> {
        let t = self.now();
        let rows = db::query!("SELECT user_id, voted_at FROM game_night_votes WHERE day = {day} AND stage = 'ready'").select().await?;
        let mut out = Vec::new();
        for r in rows {
            let at: String = r.try_get("voted_at")?;
            if crate::clock::parse_ms(&at) as f64 / 1000.0 > (t - READY_FOR) as f64 {
                out.push(r.try_get("user_id")?);
            }
        }
        Ok(out)
    }

    /// Who's ready now: a fresh ⚡ tap, or sitting in voice, in the trio's order (`readyNow`).
    pub(crate) async fn ready_now(&self, day: &str) -> Result<Vec<String>> {
        let fresh = self.ready_taps(day).await?;
        let here = self.in_voice_now();
        Ok(self.trio().into_iter().filter(|p| fresh.contains(p) || here.contains(p)).collect())
    }

    /// Compare-and-set on the stage, so concurrent taps advance a night once (`advance`).
    pub(crate) async fn advance(&self, day: &str, from: &str, to: &str, game: Option<&str>, start_at: Option<i64>, note: Option<&str>) -> Result<bool> {
        let now = self.now();
        let mut sets = vec!["stage = $1".to_owned(), "stage_at = $2".to_owned()];
        let mut binds = vec![Bind::Text(to.to_owned()), Bind::Int(now)];
        if let Some(g) = game {
            binds.push(Bind::Text(g.to_owned()));
            sets.push(format!("game = ${}", binds.len()));
        }
        if let Some(s) = start_at {
            binds.push(Bind::Int(s));
            sets.push(format!("start_at = ${}", binds.len()));
        }
        if let Some(n) = note {
            binds.push(Bind::Text(n.to_owned()));
            sets.push(format!("note = ${}", binds.len()));
        }
        if from == "ask" {
            sets.push("paused_until = NULL".into());
        }
        binds.push(Bind::Text(day.to_owned()));
        let d = binds.len();
        binds.push(Bind::Text(from.to_owned()));
        let f = binds.len();
        let sql = format!("UPDATE game_nights SET {} WHERE day = ${d} AND stage = ${f} RETURNING day", sets.join(", "));
        let rows = bound(db::default_connection()?.query(sqlx::AssertSqlSafe(sql)), binds).update_returning_all().await?;
        Ok(!rows.is_empty())
    }

    /// Who sinks the night if the vote closed now (`culprits`): no-votes (asking) and anyone who
    /// hasn't voted; `missing` are the ghosts.
    pub(crate) async fn culprits(&self, n: &Night) -> Result<(Who, Vec<String>)> {
        let v = self.votes(&n.day, &n.stage).await?;
        let ps = self.trio();
        let any = if n.stage == "time" { self.any_time(&n.day).await? } else { Vec::new() };
        let mut who: Who = Vec::new();
        for p in &ps {
            if any.contains(p) {
                continue; // ✅ any time: answered
            }
            // on the final call a maybe that slipped in isn't an answer
            if !v.has(p) || (v.is(p, "maybe") && final_call(n)) {
                who.push((p.clone(), "ghost".into()));
            } else if n.stage == "ask" && v.is(p, "no") {
                who.push((p.clone(), "no".into()));
            }
        }
        let missing = ps.iter().filter(|p| who.iter().any(|(u, r)| u == *p && r == "ghost")).cloned().collect();
        Ok((who, missing))
    }

    // ------------------------------------------------------------ settings (gn:*)

    pub(crate) async fn get_setting(&self, key: &str) -> Result<Option<Value>> {
        Ok(settings::get(key).await?)
    }

    /// `putSetting`: a new key gets the column's `now()`, a replaced one the bot's clock (unlike
    /// `settings::put`, which stamps both with the clock).
    pub(crate) async fn put_setting(&self, key: &str, value: &Value) -> Result<()> {
        let text = json_text(value);
        let at = self.inner.clock.now_iso();
        db::query!(
            "INSERT INTO settings (key, value) VALUES ({key}, {text}::jsonb)
             ON CONFLICT (key) DO UPDATE SET value = {text}::jsonb, updated_at = {at}::timestamptz"
        )
        .insert()
        .await?;
        Ok(())
    }

    pub(crate) async fn claim_setting(&self, key: &str, value: &Value) -> Result<bool> {
        Ok(settings::claim(key, value).await?)
    }

    /// A setting holding a list of user ids (`?? []`).
    pub(crate) async fn id_list(&self, key: &str) -> Result<Vec<String>> {
        Ok(self
            .get_setting(key)
            .await?
            .and_then(|v| v.as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect()))
            .unwrap_or_default())
    }

    /// Who said "✅ Yes, any time" (`anyTime`).
    pub(crate) async fn any_time(&self, day: &str) -> Result<Vec<String>> {
        self.id_list(&any_key(day)).await
    }

    pub(crate) async fn set_any_time(&self, day: &str, user: &str, on: bool) -> Result<()> {
        let now = self.any_time(day).await?;
        let mut next = now.clone();
        if on {
            if !next.iter().any(|u| u == user) {
                next.push(user.to_owned());
            }
        } else {
            next.retain(|u| u != user);
        }
        if next.len() != now.len() {
            self.put_setting(&any_key(day), &json!(next)).await?;
        }
        Ok(())
    }

    /// A day's votes and attendance (`clearDay`), in a transaction.
    pub(crate) async fn clear_day(&self, day: &str) -> Result<()> {
        let day = day.to_owned();
        db::transaction(async |tx| {
            db::query!(tx, "DELETE FROM game_night_votes WHERE day = {day}").delete().await?;
            db::query!(tx, "DELETE FROM night_attendance WHERE day = {day}").delete().await?;
            Ok(())
        })
        .await?;
        Ok(())
    }

    /// Write `roast` jsonb as the JS text.
    pub(crate) async fn set_roast(&self, day: &str, who: &Who, stage: &str, due: i64) -> Result<()> {
        let roast = json_text(&json!({ "who": super::time::who_json(who), "stage": stage }));
        db::query!("UPDATE game_nights SET roast = {roast}::jsonb, roast_due = {due}, roasted_at = NULL WHERE day = {day}").update().await?;
        Ok(())
    }
}

/// `Number(x)` of a stored time choice.
#[must_use]
pub fn time_of(choice: &str) -> Option<i64> {
    num(choice)
}

pub fn showed_key(day: &str) -> String {
    format!("gn:showed:{day}")
}
pub fn any_key(day: &str) -> String {
    format!("gn:any:{day}")
}
pub fn game_row_key(day: &str) -> String {
    format!("gn:gamerow:{day}")
}
pub fn hangout_key(day: &str) -> String {
    format!("gn:hangout:{day}")
}
pub fn called_key(day: &str, user: &str) -> String {
    format!("gn:called:{day}:{user}")
}
pub fn with_group_key(day: &str) -> String {
    format!("gn:group:{day}")
}
pub fn in_voice_key(day: &str) -> String {
    format!("gn:invoice:{day}")
}
pub fn roast_msg_key(day: &str) -> String {
    format!("gn:roastmsg:{day}")
}
pub fn was_maybe_key(day: &str) -> String {
    format!("gn:wasmaybe:{day}")
}
pub fn not_tonight_key(day: &str) -> String {
    format!("gn:nottonight:{day}")
}
pub fn answered_key(day: &str, user: &str) -> String {
    format!("gn:answered:{day}:{user}")
}
pub fn out_lines_key(day: &str) -> String {
    format!("gn:outlines:{day}")
}
pub fn grace_key(day: &str) -> String {
    format!("gn:grace:{day}")
}
pub fn settled_key(day: &str) -> String {
    format!("gn:settled:{day}")
}
