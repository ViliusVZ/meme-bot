//! Port of `jokes.ts`: WP3. 🌅 The morning joke: a small stock the outside writer keeps topped up
//! (GET /jokes/stock, POST /jokes), one joke posted each morning (09:00 on weekdays, 10:30 at
//! weekends, local time) with the meme vote buttons, so we learn what lands. The claim is the
//! database's: one joke a day, ever.

use std::sync::{Arc, LazyLock, Mutex};

use laravel::db;
use regex::Regex;
use serde_json::{Map, Value, json};
use unicode_normalization::UnicodeNormalization;

use crate::alerts::Problem;
use crate::clock::Clock;
use crate::config::AppConfig;
use crate::discord::DiscordApi;
use crate::localtime::{local_at, wall_to_unix_in};
use crate::memes::{Tally, VOTES, VoteResult, Voters, vote_index};
use crate::models::Joke;
use crate::ui::{js_len, joke_message};

/// The stock the writer tops up to.
pub const STOCK_TARGET: i64 = 6;
/// How many of the latest jokes the writer sees, so it doesn't repeat a joke or a theme.
pub const RECENT: i64 = 60;
/// The longest joke, in characters.
pub const MAX_TEXT: usize = 600;
/// A morning whose joke is this late (a restart, an outage) goes without one.
pub const LATE_MS: i64 = 2 * 3_600_000;
pub const LANGS: [&str; 2] = ["en", "lt"];

/// The local time of `day`'s joke: 09:00 Monday to Friday, 10:30 on Saturdays and Sundays.
#[must_use]
pub fn joke_time_of(day: &str) -> (i64, i64) {
    let dow = (crate::clock::parse_ms(&format!("{day}T00:00:00Z")).div_euclid(86_400_000) + 4).rem_euclid(7); // 1 Jan 1970 was a Thursday
    if dow == 0 || dow == 6 { (10, 30) } else { (9, 0) }
}

/// Today's joke in `time_zone` at `ms`: its local day and when it's due (epoch ms).
#[must_use]
pub fn joke_due(time_zone: &str, ms: i64) -> (String, i64) {
    let l = local_at(time_zone, ms);
    let (hour, minute) = joke_time_of(&l.day);
    let at = wall_to_unix_in(time_zone, l.y, l.m, l.d, hour, minute) * 1000;
    (l.day, at)
}

/// The text as the repeat check sees it: no case, accents, punctuation or extra spaces.
#[must_use]
pub fn normalized(text: &str) -> String {
    static NOT_WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^\p{L}\p{N}]+").expect("a valid regex"));
    let bare: String = text.nfkd().filter(|c| !unicode_normalization::char::is_combining_mark(*c)).collect();
    NOT_WORD.replace_all(&bare.to_lowercase(), " ").trim().to_owned()
}

/// One joke for the stock (POST /jokes).
#[derive(Clone, Debug, serde::Deserialize)]
pub struct JokeInput {
    pub text: String,
    pub lang: String,
    pub theme: String,
    pub form: String,
}

/// `{ ok: true, id }`, or a refusal with its status.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Added {
    Ok(i64),
    Refused(u16, String),
}

/// The morning joke.
pub struct Jokes {
    config: AppConfig,
    discord: Arc<dyn DiscordApi>,
    clock: Clock,
    /// The day an empty stock was last logged.
    empty_logged: Mutex<Option<String>>,
}

impl Jokes {
    #[must_use]
    pub fn new(config: AppConfig, discord: Arc<dyn DiscordApi>, clock: Clock) -> Self {
        Self { config, discord, clock, empty_logged: Mutex::new(None) }
    }

    /// Take the oldest joke in stock for `day`; none when there's none (or another copy took the day).
    async fn claim(&self, day: &str) -> Option<Joke> {
        let at = self.clock.now_iso();
        let r = db::query!(
            "UPDATE jokes SET day = {day}, posted_at = {at}
             WHERE day IS NULL AND id = (SELECT id FROM jokes WHERE day IS NULL ORDER BY added_at, id LIMIT 1 FOR UPDATE SKIP LOCKED)
             RETURNING id, text, norm, lang, theme, form, added_at, day, posted_at, channel_id, message_id"
        )
        .update_returning_all_as::<Joke>()
        .await;
        // a unique index violation: the day's joke is already claimed (any refusal counts as none)
        r.ok().and_then(|rows| rows.into_iter().next())
    }

    /// The joke posted for `day`, if there is one.
    async fn posted_on(&self, day: &str) -> laravel::Result<Option<i32>> {
        db::query!("SELECT id FROM jokes WHERE day = {day}").scalar::<i32>().await
    }

    /// Every minute: post this morning's joke once it's due, the oldest in stock first. More than
    /// [`LATE_MS`] late, the morning goes without; an empty stock posts nothing and only logs it.
    ///
    /// # Errors
    ///
    /// A database error, or the post failed (the joke goes back in stock).
    pub async fn post_due(self: &Arc<Self>) -> Result<Value, Problem> {
        self.post_at(self.clock.now_ms()).await
    }

    /// The same, as if it were `now` (epoch ms): QA on the test bot (`/admin/gamenight {action: "joke", t}`).
    ///
    /// # Errors
    ///
    /// A database error, or the post failed (the joke goes back in stock).
    pub async fn post_at(self: &Arc<Self>, now: i64) -> Result<Value, Problem> {
        let Some(channel) = self.config.joke_channel_id.clone() else {
            return Ok(json!({ "skipped": "off" }));
        };
        let (day, at) = joke_due(&self.config.timezone, now);
        if now < at {
            return Ok(json!({ "skipped": "too early" }));
        }
        if self.posted_on(&day).await?.is_some() {
            return Ok(json!({ "skipped": "already posted", "day": day }));
        }
        if now >= at + LATE_MS {
            return Ok(json!({ "skipped": "too late", "day": day }));
        }
        // claim → post → its id is never cut short (architecture §15): a task of its own; a failed
        // post gives the joke back
        let me = self.clone();
        crate::config::spawn(async move {
            let Some(joke) = me.claim(&day).await else {
                if me.posted_on(&day).await?.is_some() {
                    return Ok(json!({ "skipped": "already posted", "day": day })); // another copy took the day just now
                }
                let first = me.empty_logged.lock().unwrap_or_else(std::sync::PoisonError::into_inner).replace(day.clone()).as_deref() != Some(day.as_str());
                if first {
                    tracing::info!("morning joke: none in stock, nothing posted on {day}");
                }
                return Ok(json!({ "skipped": "no joke in stock", "day": day }));
            };
            let posted = match me.discord.create_message(&channel, joke_message(&joke, &[0; 4], &Voters::default())).await {
                Ok(p) => p,
                Err(e) => {
                    let id = joke.id;
                    db::query!("UPDATE jokes SET day = NULL, posted_at = NULL WHERE id = {id}").update().await?;
                    return Err(e.into());
                }
            };
            let (id, message) = (joke.id, posted.id);
            db::query!("UPDATE jokes SET channel_id = {channel}, message_id = {message} WHERE id = {id}").update().await?;
            Ok::<_, Problem>(json!({ "posted": joke.id, "day": day }))
        })
        .await
        .map_err(|e| Problem::error(crate::jobs::panic_text(e)))?
    }

    /// What the writer needs: how many are in stock, the target, and the latest jokes (newest first).
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn stock(&self) -> laravel::Result<Value> {
        let n = i64::from(db::query!("SELECT count(*)::int FROM jokes WHERE day IS NULL").scalar::<i32>().await?.unwrap_or(0));
        let rows = db::query!("SELECT id, text, lang, theme, form, day FROM jokes ORDER BY id DESC LIMIT {RECENT}").select().await?;
        let mut list = Vec::new();
        for r in &rows {
            let id: i32 = r.try_get("id")?;
            let day: Option<String> = r.try_get("day")?;
            list.push((id, r.try_get::<String>("text")?, r.try_get::<String>("lang")?, r.try_get::<String>("theme")?, r.try_get::<String>("form")?, day));
        }
        // 🔥😂💀🗑️ how each posted joke landed, so the writer leans toward what works (and away from what doesn't)
        let posted: Vec<i32> = list.iter().filter(|j| j.5.is_some()).map(|j| j.0).collect();
        let mut tallies: Vec<(i32, String, i64)> = Vec::new();
        if !posted.is_empty() {
            let placeholders: Vec<String> = (1..=posted.len()).map(|i| format!("${i}")).collect();
            let sql = format!("SELECT joke_id, kind, count(*)::int AS n FROM joke_votes WHERE joke_id IN ({}) GROUP BY joke_id, kind", placeholders.join(", "));
            let mut q = db::default_connection()?.query(sqlx::AssertSqlSafe(sql));
            for id in &posted {
                q = q.bind(*id);
            }
            for r in q.select().await? {
                tallies.push((r.try_get("joke_id")?, r.try_get("kind")?, i64::from(r.try_get::<i32>("n")?)));
            }
        }
        let recent: Vec<Value> = list
            .into_iter()
            .map(|(id, text, lang, theme, form, day)| match day {
                None => json!({ "text": text, "lang": lang, "theme": theme, "form": form, "posted": null }),
                Some(day) => {
                    let votes: Map<String, Value> = tallies.iter().filter(|t| t.0 == id).map(|t| (t.1.clone(), json!(t.2))).collect();
                    json!({ "text": text, "lang": lang, "theme": theme, "form": form, "posted": day, "votes": votes })
                }
            })
            .collect();
        Ok(json!({ "in_stock": n, "target": STOCK_TARGET, "need": (STOCK_TARGET - n).max(0), "recent": recent }))
    }

    /// One joke for the stock: 400 for a bad shape or length, 409 for a repeat.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn add(&self, input: &JokeInput) -> laravel::Result<Added> {
        let text = input.text.trim();
        let theme = input.theme.trim();
        let form = input.form.trim();
        let bad = |e: String| Ok(Added::Refused(400, e));
        if text.is_empty() {
            return bad("text: empty".into());
        }
        if js_len(text) > MAX_TEXT {
            return bad(format!("text: {} characters, at most {MAX_TEXT}", js_len(text)));
        }
        if !LANGS.contains(&input.lang.as_str()) {
            return bad("lang: \"en\" or \"lt\"".into());
        }
        if theme.is_empty() || js_len(theme) > 40 {
            return bad("theme: 1 to 40 characters".into());
        }
        if form.is_empty() || js_len(form) > 40 {
            return bad("form: 1 to 40 characters".into());
        }
        let norm = normalized(text);
        if norm.is_empty() {
            return bad("text: no words in it".into());
        }
        let (lang, at) = (input.lang.as_str(), self.clock.now_iso());
        let id: Option<i32> = db::query!(
            "INSERT INTO jokes (text, norm, lang, theme, form, added_at) VALUES ({text}, {norm}, {lang}, {theme}, {form}, {at})
             ON CONFLICT (norm) DO NOTHING RETURNING id"
        )
        .insert_returning()
        .await?
        .map(|r| r.try_get("id"))
        .transpose()?;
        let Some(id) = id else {
            return Ok(Added::Refused(409, "that joke is already in the stock or was posted".into()));
        };
        tracing::info!("joke added #{id} {} {theme} / {form}", input.lang);
        Ok(Added::Ok(i64::from(id)))
    }

    /// One joke.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn get(&self, id: i64) -> laravel::Result<Option<Joke>> {
        db::query!("SELECT id, text, norm, lang, theme, form, added_at, day, posted_at, channel_id, message_id FROM jokes WHERE id = {id}").select_one_as::<Joke>().await
    }

    /// Who voted what on a joke, in voting order, and the counts.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn votes(&self, id: i64) -> laravel::Result<(Tally, Voters)> {
        let rows = db::query!("SELECT kind, user_id FROM joke_votes WHERE joke_id = {id} ORDER BY voted_at").select().await?;
        let mut by: Voters = Default::default();
        for r in rows {
            let kind: String = r.try_get("kind")?;
            if let Some(i) = vote_index(&kind) {
                by[i].push(r.try_get("user_id")?);
            }
        }
        let mut tally: Tally = [0; 4];
        for (i, _) in VOTES.iter().enumerate() {
            tally[i] = by[i].len() as i64;
        }
        Ok((tally, by))
    }

    /// Toggle semantics, as the memes': the same button again removes the vote, another switches it.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn cast_vote(&self, id: i64, user_id: &str, kind: &str) -> laravel::Result<VoteResult> {
        let prev: Option<String> = db::query!("SELECT kind FROM joke_votes WHERE joke_id = {id} AND user_id = {user_id}").scalar().await?;
        if prev.as_deref() == Some(kind) {
            db::query!("DELETE FROM joke_votes WHERE joke_id = {id} AND user_id = {user_id}").delete().await?;
            return Ok(VoteResult::Removed);
        }
        let at = self.clock.now_iso();
        db::query!(
            "INSERT INTO joke_votes (joke_id, user_id, kind, voted_at) VALUES ({id}, {user_id}, {kind}, {at})
             ON CONFLICT (joke_id, user_id) DO UPDATE SET kind = excluded.kind, voted_at = excluded.voted_at"
        )
        .insert()
        .await?;
        Ok(if prev.is_some() { VoteResult::Changed } else { VoteResult::New })
    }
}
