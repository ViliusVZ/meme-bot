//! Port of `memes.ts` (the pool, posting claims, votes, streaks, leaderboards) and the meme half
//! of `jobs.ts` (the daily post, Meme of the Week, the monthly Hall of Fame): WP3.
//!
//! The pool's refill is reddit.rs's (WP7): it hands what it found to [`Memes::ingest`], and the
//! daily post waits while it's running ([`PoolRefill`], which WP7 registers).

use std::sync::Arc;

use laravel::db;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::alerts::{Alerts, Problem};
use crate::clock::{Clock, iso};
use crate::config::AppConfig;
use crate::discord::DiscordApi;
use crate::models::Meme;
use crate::ui;

/// A reaction: its key, its button, its weight in the score, and the persona of whoever uses it most.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VoteKind {
    pub key: &'static str,
    pub emoji: &'static str,
    pub weight: i64,
    pub persona: &'static str,
}

/// 🔥 😂 💀 🗑️, in button order.
pub const VOTES: [VoteKind; 4] = [
    VoteKind { key: "fire", emoji: "🔥", weight: 3, persona: "🔥 Hype Machine" },
    VoteKind { key: "lol", emoji: "😂", weight: 2, persona: "😂 Easy Laugh" },
    VoteKind { key: "dead", emoji: "💀", weight: 2, persona: "💀 Professionally Deceased" },
    VoteKind { key: "mid", emoji: "🗑️", weight: -1, persona: "🗑️ Certified Hater" },
];

/// The index of a reaction's key in [`VOTES`].
#[must_use]
pub fn vote_index(key: &str) -> Option<usize> {
    VOTES.iter().position(|v| v.key == key)
}

/// How many of each reaction (in [`VOTES`] order; a missing kind is 0, as `t[k] ?? 0`).
pub type Tally = [i64; 4];
/// Who voted what, in voting order (in [`VOTES`] order).
pub type Voters = [Vec<String>; 4];

/// The weighted score.
#[must_use]
pub fn score(t: &Tally) -> i64 {
    VOTES.iter().zip(t).map(|(v, n)| v.weight * n).sum()
}

/// The UTC day `offset_days` from `ms`: "2026-11-06".
#[must_use]
pub fn utc_day_at(ms: i64, offset_days: i64) -> String {
    iso(ms + offset_days * 86_400_000)[..10].to_owned()
}

/// A meme for the pool, as the fetcher sends it (`Incoming`); a missing field is stored as NULL,
/// which the table refuses where it's required (as `as Incoming` let it through to the insert).
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Incoming {
    pub id: Option<String>,
    pub title: Option<String>,
    pub image: Option<String>,
    pub link: Option<String>,
    pub author: Option<String>,
    pub published: Option<String>,
    pub rank: Option<f64>,
}

/// A posted meme on a leaderboard, with its score and how many voted.
#[derive(Clone, Debug)]
pub struct Ranked {
    pub meme: Meme,
    pub score: i64,
    pub votes: i64,
}

/// A voting streak's row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreakRow {
    pub streak: i64,
    pub best_streak: i64,
    pub last_vote_day: Option<String>,
}

/// What /stats shows.
#[derive(Clone, Debug)]
pub struct UserStats {
    pub kinds: Tally,
    /// Votes cast, and how many matched the meme's winning reaction.
    pub agree: (i64, Option<i64>),
    pub user: Option<StreakRow>,
    pub summoned: i64,
}

/// What a vote did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoteResult {
    Removed,
    Changed,
    New,
}

/// A daily meme or a recap: what the post did (`{ posted, skipped, day | period }`).
pub type Posted = Value;

/// Whether the pool's refill is running (reddit.rs, WP7): the daily post waits for it.
pub trait PoolRefill: Send + Sync {
    fn refilling(&self) -> bool {
        false
    }
}

/// No refill yet (until WP7 registers its own).
pub struct NoRefill;
impl PoolRefill for NoRefill {}

/// The meme pool.
pub struct Memes {
    clock: Clock,
}

pub(crate) fn meme_from(row: &laravel::db::AnyRow) -> laravel::Result<Meme> {
    <Meme as laravel::db::FromRow>::from_row(row)
}

const MEME_COLUMNS: &str = "memes.id, memes.title, memes.image, memes.link, memes.author, memes.published, memes.rank, memes.ingested_at, memes.post_kind, memes.day, memes.posted_at, memes.requested_by, memes.channel_id, memes.message_id";

fn score_sql() -> String {
    let cases: Vec<String> = VOTES.iter().map(|v| format!("WHEN '{}' THEN {}", v.key, v.weight)).collect();
    format!("COALESCE(SUM(CASE votes.kind {} END), 0)::int", cases.join(" "))
}

impl Memes {
    #[must_use]
    pub fn new(clock: Clock) -> Self {
        Self { clock }
    }

    fn day(&self, offset: i64) -> String {
        utc_day_at(self.clock.now_ms(), offset)
    }

    /// Store a batch (an upsert: a meme seen again gets its new rank and title). How many.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn ingest(&self, incoming: &[Incoming]) -> laravel::Result<usize> {
        // one row per id (Postgres won't upsert the same row twice in one statement): the first
        // place an id came in, its last copy
        let mut list: Vec<Incoming> = Vec::new();
        for m in incoming {
            match list.iter_mut().find(|x| x.id == m.id) {
                Some(slot) => *slot = m.clone(),
                None => list.push(m.clone()),
            }
        }
        if list.is_empty() {
            return Ok(0);
        }
        let at = self.clock.now_iso();
        let mut sql = String::from("INSERT INTO memes (id, title, image, link, author, published, rank, ingested_at) VALUES ");
        let mut n = 0;
        for (i, _) in list.iter().enumerate() {
            if i > 0 {
                sql.push_str(", ");
            }
            sql.push_str(&format!("(${}, ${}, ${}, ${}, ${}, ${}, ${}::int, ${})", n + 1, n + 2, n + 3, n + 4, n + 5, n + 6, n + 7, n + 8));
            n += 8;
        }
        sql.push_str(" ON CONFLICT (id) DO UPDATE SET rank = excluded.rank, title = excluded.title");
        let mut q = db::default_connection()?.query(sqlx::AssertSqlSafe(sql));
        for m in &list {
            // a rank arrives as a JSON number; the column is an int
            let rank = m.rank.map(|r| r.trunc() as i64);
            q = q.bind(m.id.clone()).bind(m.title.clone()).bind(m.image.clone()).bind(m.link.clone()).bind(m.author.clone()).bind(m.published.clone()).bind(rank).bind(at.clone());
        }
        q.insert().await?;
        Ok(list.len())
    }

    /// One meme.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn get(&self, id: &str) -> laravel::Result<Option<Meme>> {
        let sql = format!("SELECT {MEME_COLUMNS} FROM memes WHERE id = $1");
        let row = db::default_connection()?.query(sqlx::AssertSqlSafe(sql)).bind(id.to_owned()).select_one().await?;
        row.as_ref().map(meme_from).transpose()
    }

    /// The reactions on a meme.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn tally(&self, meme_id: &str) -> laravel::Result<Tally> {
        let rows = db::query!("SELECT kind, count(*)::int AS n FROM votes WHERE meme_id = {meme_id} GROUP BY kind").select().await?;
        let mut t = [0; 4];
        for r in rows {
            let kind: String = r.try_get("kind")?;
            let n: i32 = r.try_get("n")?;
            if let Some(i) = vote_index(&kind) {
                t[i] = i64::from(n);
            }
        }
        Ok(t)
    }

    /// Who voted what on a meme, in voting order.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn voters(&self, meme_id: &str) -> laravel::Result<Voters> {
        let rows = db::query!("SELECT kind, user_id FROM votes WHERE meme_id = {meme_id} ORDER BY voted_at").select().await?;
        let mut out: Voters = Default::default();
        for r in rows {
            let kind: String = r.try_get("kind")?;
            if let Some(i) = vote_index(&kind) {
                out[i].push(r.try_get("user_id")?);
            }
        }
        Ok(out)
    }

    /// Claim a pool meme for posting. The UPDATE only succeeds for an unclaimed meme, and the
    /// `one_daily_per_day` index rejects a second daily for the same day, so two racing callers
    /// can never both post. False when it's taken (or the database refused: any refusal counts as
    /// not claimed, as always).
    pub async fn claim(&self, id: &str, kind: &str, day: Option<&str>, requested_by: Option<&str>) -> bool {
        let at = self.clock.now_iso();
        let r = db::query!(
            "UPDATE memes SET post_kind = {kind}, day = {day}, requested_by = {requested_by}, posted_at = {at}
             WHERE id = {id} AND post_kind IS NULL RETURNING id"
        )
        .update_returning_all()
        .await;
        matches!(r, Ok(rows) if rows.len() == 1)
    }

    /// Give a claim back.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn unclaim(&self, id: &str) -> laravel::Result<()> {
        db::query!("UPDATE memes SET post_kind = NULL, day = NULL, requested_by = NULL, posted_at = NULL WHERE id = {id}").update().await?;
        Ok(())
    }

    /// Where the meme was posted.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn set_message(&self, id: &str, channel_id: Option<&str>, message_id: &str) -> laravel::Result<()> {
        db::query!("UPDATE memes SET channel_id = {channel_id}, message_id = {message_id} WHERE id = {id}").update().await?;
        Ok(())
    }

    /// Toggle semantics: the same button again removes the vote, a different one switches it.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn cast_vote(&self, meme_id: &str, user_id: &str, kind: &str) -> laravel::Result<VoteResult> {
        let prev: Option<String> = db::query!("SELECT kind FROM votes WHERE meme_id = {meme_id} AND user_id = {user_id}").scalar().await?;
        if prev.as_deref() == Some(kind) {
            db::query!("DELETE FROM votes WHERE meme_id = {meme_id} AND user_id = {user_id}").delete().await?;
            return Ok(VoteResult::Removed);
        }
        let at = self.clock.now_iso();
        db::query!(
            "INSERT INTO votes (meme_id, user_id, kind, voted_at) VALUES ({meme_id}, {user_id}, {kind}, {at})
             ON CONFLICT (meme_id, user_id) DO UPDATE SET kind = excluded.kind, voted_at = excluded.voted_at"
        )
        .insert()
        .await?;
        Ok(if prev.is_some() { VoteResult::Changed } else { VoteResult::New })
    }

    /// Bump the voting streak once per UTC day: the new streak, or `None` if already counted today.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn bump_streak(&self, user_id: &str, name: &str) -> laravel::Result<Option<i64>> {
        let today = self.day(0);
        let u = self.streak_row(user_id).await?;
        if u.as_ref().and_then(|u| u.last_vote_day.as_deref()) == Some(today.as_str()) {
            db::query!("UPDATE users SET name = {name} WHERE user_id = {user_id}").update().await?;
            return Ok(None);
        }
        let yesterday = self.day(-1);
        let streak = match &u {
            Some(u) if u.last_vote_day.as_deref() == Some(yesterday.as_str()) => u.streak + 1,
            _ => 1,
        };
        let best = u.as_ref().map_or(0, |u| u.best_streak).max(streak);
        let (s, b) = (i32::try_from(streak).unwrap_or(i32::MAX), i32::try_from(best).unwrap_or(i32::MAX));
        db::query!(
            "INSERT INTO users (user_id, name, streak, best_streak, last_vote_day) VALUES ({user_id}, {name}, {s}, {b}, {today})
             ON CONFLICT (user_id) DO UPDATE SET name = {name}, streak = {s}, best_streak = {b}, last_vote_day = {today}"
        )
        .insert()
        .await?;
        Ok(Some(streak))
    }

    async fn streak_row(&self, user_id: &str) -> laravel::Result<Option<StreakRow>> {
        let row = db::query!("SELECT streak, best_streak, last_vote_day FROM users WHERE user_id = {user_id}").select_one().await?;
        row.map(|r| {
            Ok(StreakRow {
                streak: i64::from(r.try_get::<i32>("streak")?),
                best_streak: i64::from(r.try_get::<i32>("best_streak")?),
                last_vote_day: r.try_get("last_vote_day")?,
            })
        })
        .transpose()
    }

    /// A streak only counts while it's alive (voted today or yesterday).
    #[must_use]
    pub fn live_streak(&self, u: Option<(i64, Option<&str>)>) -> i64 {
        match u {
            Some((streak, Some(last))) if last == self.day(0) || last == self.day(-1) => streak,
            _ => 0,
        }
    }

    /// Posted memes by score (then votes, then the earliest), posted in `[since, until)`.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn leaderboard(&self, since_iso: Option<&str>, until_iso: Option<&str>, limit: i64) -> laravel::Result<Vec<Ranked>> {
        let score = score_sql();
        let sql = format!(
            "SELECT {MEME_COLUMNS}, {score} AS score, COUNT(votes.user_id)::int AS votes FROM memes INNER JOIN votes ON votes.meme_id = memes.id
             WHERE memes.post_kind IS NOT NULL AND memes.posted_at >= $1 AND memes.posted_at < $2
             GROUP BY memes.id ORDER BY {score} DESC, COUNT(votes.user_id) DESC, memes.posted_at LIMIT $3"
        );
        let rows = db::default_connection()?
            .query(sqlx::AssertSqlSafe(sql))
            .bind(since_iso.unwrap_or("0000").to_owned())
            .bind(until_iso.unwrap_or("9999").to_owned())
            .bind(limit)
            .select()
            .await?;
        rows.iter()
            .map(|r| Ok(Ranked { meme: meme_from(r)?, score: i64::from(r.try_get::<i32>("score")?), votes: i64::from(r.try_get::<i32>("votes")?) }))
            .collect()
    }

    /// Who voted most in `[since, until)`.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn top_voter(&self, since_iso: &str, until_iso: &str) -> laravel::Result<Option<(String, i64)>> {
        let row = db::query!(
            "SELECT user_id, count(*)::int AS n FROM votes WHERE voted_at >= {since_iso} AND voted_at < {until_iso} GROUP BY user_id ORDER BY count(*) DESC LIMIT 1"
        )
        .select_one()
        .await?;
        row.map(|r| Ok((r.try_get("user_id")?, i64::from(r.try_get::<i32>("n")?)))).transpose()
    }

    /// The longest streak still alive.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn longest_live_streak(&self) -> laravel::Result<Option<(String, i64)>> {
        let yesterday = self.day(-1);
        let row = db::query!("SELECT user_id, streak FROM users WHERE last_vote_day >= {yesterday} ORDER BY streak DESC LIMIT 1").select_one().await?;
        row.map(|r| Ok((r.try_get("user_id")?, i64::from(r.try_get::<i32>("streak")?)))).transpose()
    }

    /// /stats: reactions, agreement with the crowd, the streak, memes summoned.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn user_stats(&self, user_id: &str) -> laravel::Result<UserStats> {
        let kinds_q = async {
            let rows = db::query!("SELECT kind, count(*)::int AS n FROM votes WHERE user_id = {user_id} GROUP BY kind").select().await?;
            let mut t = [0; 4];
            for r in rows {
                let kind: String = r.try_get("kind")?;
                if let Some(i) = vote_index(&kind) {
                    t[i] = i64::from(r.try_get::<i32>("n")?);
                }
            }
            Ok::<_, laravel::Error>(t)
        };
        // share of this user's votes that matched the meme's winning reaction (ties count)
        let agree_q = async {
            let row = db::query!(
                "WITH t AS (SELECT meme_id, kind, COUNT(*) AS c FROM votes GROUP BY meme_id, kind),
                      w AS (SELECT meme_id, kind FROM t WHERE c = (SELECT MAX(c) FROM t t2 WHERE t2.meme_id = t.meme_id))
                 SELECT COUNT(*)::int AS total,
                        SUM(CASE WHEN EXISTS (SELECT 1 FROM w WHERE w.meme_id = v.meme_id AND w.kind = v.kind) THEN 1 ELSE 0 END)::int AS agreed
                 FROM votes v WHERE v.user_id = {user_id}"
            )
            .select_one()
            .await?;
            let r = row.ok_or_else(|| laravel::Error::msg("no agreement row"))?;
            Ok::<_, laravel::Error>((i64::from(r.try_get::<i32>("total")?), r.try_get::<Option<i32>>("agreed")?.map(i64::from)))
        };
        let user_q = self.streak_row(user_id);
        let summoned_q = async { Ok::<_, laravel::Error>(db::query!("SELECT count(*)::int FROM memes WHERE requested_by = {user_id}").scalar::<i32>().await?.map_or(0, i64::from)) };
        let (kinds, agree, user, summoned) = tokio::join!(kinds_q, agree_q, user_q, summoned_q);
        Ok(UserStats { kinds: kinds?, agree: agree?, user: user?, summoned: summoned? })
    }

    /// Record a recap period; false if it was already posted.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn claim_recap(&self, period: &str) -> laravel::Result<bool> {
        claim_recap(&self.clock, period).await
    }

    /// Give a recap's claim back.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn unclaim_recap(&self, period: &str) -> laravel::Result<()> {
        unclaim_recap(period).await
    }
}

/// `memes.claimRecap`: the once-per-period claim in `recaps` (the meme recaps here, and the stats
/// recaps and cleanup's weekly runs in activity.rs and cleanup.rs); false if it was already taken.
///
/// # Errors
///
/// A database error.
pub async fn claim_recap(clock: &Clock, period: &str) -> laravel::Result<bool> {
    let at = clock.now_iso();
    let row = db::query!("INSERT INTO recaps (period, posted_at) VALUES ({period}, {at}) ON CONFLICT DO NOTHING RETURNING period").insert_returning().await?;
    Ok(row.is_some())
}

/// `memes.unclaimRecap`: give a claim back.
///
/// # Errors
///
/// A database error.
pub async fn unclaim_recap(period: &str) -> laravel::Result<()> {
    db::query!("DELETE FROM recaps WHERE period = {period}").delete().await?;
    Ok(())
}

// ---------------------------------------------------------------- the meme jobs (jobs.ts)

const DAY_MS: i64 = 86_400_000;

/// The daily post and the recaps (jobs.ts's meme half).
pub struct MemePosts {
    pub memes: Arc<Memes>,
    pub config: AppConfig,
    pub discord: Arc<dyn DiscordApi>,
    pub alerts: Arc<Alerts>,
    pub refill: Arc<dyn PoolRefill>,
    pub clock: Clock,
}

fn utc_hour(ms: i64) -> i64 {
    ms.rem_euclid(DAY_MS) / 3_600_000
}

impl MemePosts {
    /// Post the top meme published yesterday (UTC). Safe to call any number of times: the database
    /// allows exactly one daily per day, so the fetcher and the schedule can't double-post.
    ///
    /// # Errors
    ///
    /// A database error, or the post failed (the claim is given back).
    pub async fn post_daily(&self) -> Result<Posted, Problem> {
        let now = self.clock.now_ms();
        if (utc_hour(now) as f64) < self.config.post_hour_utc {
            return Ok(json!({ "skipped": "too early" }));
        }
        if self.refill.refilling() {
            return Ok(json!({ "skipped": "waiting for the refill" }));
        }
        let day = utc_day_at(now, -1);
        let existing = db::query!("SELECT id FROM memes WHERE post_kind = 'daily' AND day = {day}").select_one().await?;
        if existing.is_some() {
            return Ok(json!({ "skipped": "already posted", "day": day }));
        }
        let sql = format!("SELECT {MEME_COLUMNS} FROM memes WHERE post_kind IS NULL AND substr(published, 1, 10) = $1 ORDER BY rank ASC NULLS LAST LIMIT 5");
        let rows = db::default_connection()?.query(sqlx::AssertSqlSafe(sql)).bind(day.clone()).select().await?;
        let candidates: Vec<Meme> = rows.iter().map(meme_from).collect::<laravel::Result<_>>()?;
        for cand in candidates {
            // claim → post → its id is never cut short (architecture §15): a task of its own, so
            // a shutdown can't drop it halfway; a failed post gives the claim back
            let (memes, discord, config, c) = (self.memes.clone(), self.discord.clone(), self.config.clone(), cand.clone());
            let d = day.clone();
            let msg = crate::config::spawn(async move {
                if !memes.claim(&c.id, "daily", Some(&d), None).await {
                    return Ok::<_, Problem>(None);
                }
                let meme = Meme { post_kind: Some("daily".into()), day: Some(d.clone()), ..c.clone() };
                let posted = match discord.create_message(&config.channel_id, ui::meme_message(&meme, &[0; 4], &config.subreddit, &Voters::default())).await {
                    Ok(p) => p,
                    Err(e) => {
                        memes.unclaim(&c.id).await?;
                        return Err(e.into());
                    }
                };
                memes.set_message(&c.id, Some(&config.channel_id), &posted.id).await?;
                Ok(Some(posted))
            })
            .await
            .map_err(|e| Problem::error(crate::jobs::panic_text(e)))??;
            let Some(msg) = msg else { continue };
            let name = ui::js_slice(&format!("💬 {}", cand.title), 100);
            if let Err(e) = self.discord.create_thread(&self.config.channel_id, &msg.id, json!({ "name": name, "auto_archive_duration": 1440 })).await {
                self.alerts.failed("opening the meme's comment thread", &(&e).into(), &[]);
            }
            return Ok(json!({ "posted": cand.id, "day": day }));
        }
        Ok(json!({ "skipped": "no candidate", "day": day }))
    }

    async fn recap(&self, period: String, title: &str, since: i64, until: i64, accent: Option<u32>) -> Result<Posted, Problem> {
        // claim → post is never cut short (§15); a failure, or nothing to show, gives the claim back
        let memes = self.memes.clone();
        let (discord, guild, channel) = (self.discord.clone(), self.config.guild_id.clone(), self.config.channel_id.clone());
        let title = title.to_owned();
        crate::config::spawn(async move {
            if !memes.claim_recap(&period).await? {
                return Ok(json!({ "skipped": "already posted", "period": period }));
            }
            let run = async {
                let rows = memes.leaderboard(Some(&iso(since)), Some(&iso(until)), 5).await?;
                if rows.is_empty() {
                    memes.unclaim_recap(&period).await?;
                    return Ok::<_, Problem>(json!({ "skipped": "no votes", "period": period }));
                }
                let voter = memes.top_voter(&iso(since), &iso(until)).await?;
                let streak = memes.longest_live_streak().await?;
                let mut extras = Vec::new();
                if let Some((user, n)) = voter {
                    extras.push(format!("🗳️ Most votes: <@{user}> ({n})"));
                }
                if let Some((user, s)) = streak.filter(|(_, s)| *s > 1) {
                    extras.push(format!("🔥 Longest streak: <@{user}> ({s} days)"));
                }
                discord.create_message(&channel, ui::leaderboard_message(&title, &rows, &guild, &extras, accent.unwrap_or(ui::GOLD))).await?;
                Ok(json!({ "posted": period }))
            };
            match run.await {
                Ok(v) => Ok(v),
                Err(e) => {
                    memes.unclaim_recap(&period).await?;
                    Err(e)
                }
            }
        })
        .await
        .map_err(|e| Problem::error(crate::jobs::panic_text(e)))?
    }

    /// 🏆 Meme of the Week: the last 7 days' top 5.
    ///
    /// # Errors
    ///
    /// A database error, or the post failed (the claim is given back).
    pub async fn weekly_recap(&self) -> Result<Posted, Problem> {
        let until = self.clock.now_ms();
        self.recap(format!("week:{}", utc_day_at(until, 0)), "## 🏆 Meme of the Week\n-# The server has spoken. Top 5 by votes:", until - 7 * DAY_MS, until, None).await
    }

    /// 👑 Hall of Fame: last month's top 5.
    ///
    /// # Errors
    ///
    /// A database error, or the post failed (the claim is given back).
    pub async fn monthly_recap(&self) -> Result<Posted, Problem> {
        let now = iso(self.clock.now_ms());
        let (y, m): (i64, i64) = (now[..4].parse().unwrap_or(1970), now[5..7].parse().unwrap_or(1));
        let until = crate::clock::parse_ms(&format!("{y:04}-{m:02}-01T00:00:00Z"));
        let (py, pm) = if m == 1 { (y - 1, 12) } else { (y, m - 1) };
        let since = crate::clock::parse_ms(&format!("{py:04}-{pm:02}-01T00:00:00Z"));
        const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
        let label = format!("{} {py}", MONTHS[(pm - 1) as usize]);
        self.recap(format!("month:{}", &iso(since)[..7]), &format!("## 👑 Hall of Fame · {label}"), since, until, Some(0xe9_1e63)).await
    }

    /// Minute job: 🏆 weekly on Sunday from 18:00 UTC, 👑 monthly on the 1st from 09:00 UTC.
    ///
    /// # Errors
    ///
    /// As the recaps.
    pub async fn meme_recaps(&self) -> Result<Posted, Problem> {
        let now = self.clock.now_ms();
        let weekday = (now.div_euclid(DAY_MS) + 4).rem_euclid(7); // 1 Jan 1970 was a Thursday
        let hour = utc_hour(now);
        let day_of_month: i64 = iso(now)[8..10].parse().unwrap_or(0);
        let mut out = serde_json::Map::new();
        if weekday == 0 && hour >= 18 {
            out.insert("week".into(), self.weekly_recap().await?);
        }
        if day_of_month == 1 && hour >= 9 {
            out.insert("month".into(), self.monthly_recap().await?);
        }
        Ok(Value::Object(out))
    }
}

/// The refill (reddit.rs) hands what it found to the pool.
#[async_trait::async_trait]
impl crate::reddit::MemePool for Memes {
    async fn ingest(&self, memes: Vec<crate::reddit::Incoming>) -> laravel::Result<usize> {
        let incoming: Vec<Incoming> = memes
            .into_iter()
            .map(|m| Incoming { id: Some(m.id), title: Some(m.title), image: Some(m.image), link: Some(m.link), author: Some(m.author), published: Some(m.published), rank: Some(m.rank as f64) })
            .collect();
        Memes::ingest(self, &incoming).await
    }
}

/// The daily post waits while the refill runs.
impl PoolRefill for crate::reddit::Reddit {
    fn refilling(&self) -> bool {
        crate::reddit::Reddit::refilling(self)
    }
}
