//! Port of `memeshame.ts`: WP3. 😐 Meme slackers: every evening (19:00 Vilnius) the bot looks at
//! the last few daily memes, and whoever stopped voting on them (skipped the last 3 in a row, or
//! voted on 1 or fewer of the last 5) gets called out in #daily-memes. Lines rotate like the
//! roasts (roasts.rs shared bags), and nobody gets it more than once every 3 days.

use std::sync::Arc;

use laravel::db;
use serde_json::{Value, json};

use crate::alerts::Problem;
use crate::clock::{Clock, iso};
use crate::config::{AppConfig, allowed_mentions, players};
use crate::discord::DiscordApi;
use crate::localtime::LocalTime;
use crate::memes::Memes;
use crate::roasts::{K, L, Roasts, V};

const HOUR: i64 = 19; // local
const WINDOW: i64 = 5; // daily memes looked at
const IN_A_ROW: usize = 3; // skipped this many latest ones → called out
const AT_MOST: usize = 1; // or voted on this many or fewer of the WINDOW
const SETTLE: i64 = 6 * 3600; // a meme counts once it's been up this long
const COOLDOWN: i64 = 3 * 86400;

// {who} the slacker · {n} how many of the last few they skipped · {since} when they last voted
pub const LINES: &[&str] = &[
    "{who}, so you don't like fun? {n} memes in a row without a single vote 😐",
    "{who} has seen the memes. {who} has chosen silence. Respect? No.",
    "Too busy for memes, {who}? The rest of us have lives too and still found 2 seconds to tap 😂",
    "{who}, it's one button. One. Tap. That's all we ask.",
    "Memai liūdi be tavęs, {who} 😢 Paspausk bent 🗑️, jei nepatinka.",
    "{who} is apparently reading the memes in incognito mode.",
    "Breaking: {who} hasn't laughed since {since}. Doctors are concerned.",
    "{who}, tu šitos grupės narys ar ne? Memai patys už save nebalsuoja.",
    "Even 🗑️ counts, {who}. Hating is participation.",
    "{who} treats #daily-memes like a museum: look, don't touch.",
    "{n} memes without your vote, {who}. Pradedam galvot, kad tu mūsų nemyli 💔",
    "{who} is too busy being an adult to vote on a cat in a tie. Sad.",
    "Ar tu gyvas, {who}? Paspausk 💀, kad žinotume.",
    "The algorithm misses you, {who}. So do we. Mostly the algorithm.",
    "{who}, your voting streak called. It's dead 💀",
    "{who} has left the meme channel on read. Again.",
    "Imagine scrolling past {n} memes and feeling nothing. {who} doesn't have to imagine.",
    "{who}, tu per rimtas memams? Nuo kada?",
    "Friendly reminder from your bot: humour is mandatory here, {who} 😂🔫",
    "Missing: {who}'s sense of humour. Last seen {since}. If found, tap 🔥.",
    "{who}, viena sekundė per dieną. Tiek kainuoja draugystė.",
    "Not voting on memes is how it starts, {who}. Next thing you know you're skipping game night.",
    "{who}, we can see you were online. We can see everything 👀",
    "Too busy, {who}? Too important? Too cool for 😂? Choose one.",
];

const PERSONAL_V: &[&str] = &[
    "{who}, you BUILT the meme bot and you don't even vote on the memes. Ironija.",
    "{who} is too busy pushing commits to push a 😂 button.",
    "{who}, tavo botas tave matė. Tavo botas nusivylęs.",
];

const PERSONAL_L: &[&str] = &[
    "{who}, nails drying? Tap 😂 with your nose, we'll allow it 💅",
    "{who} is watching Netflix instead of our memes. Ours are shorter, promise.",
    "Pūkis would've tapped 😂 by now, {who}. Just saying 🐈",
];

const PERSONAL_K: &[&str] = &[
    "{who}, you deliver 200 parcels a day but can't deliver one 🔥?",
    "{who}'s kurjeriai friends probably have better memes. Ouch.",
    "{who}, siunta \"vienas paspaudimas\" laukia atsiėmimo jau {n} dienas 📦",
];

/// Every call-out line (generic, then the personal ones: V, L, K).
#[must_use]
pub fn all() -> Vec<String> {
    [LINES, PERSONAL_V, PERSONAL_L, PERSONAL_K].iter().flat_map(|l| l.iter().map(|s| (*s).to_owned())).collect()
}

/// The lines that fit `user`.
#[must_use]
pub fn fits_for(user: &str) -> Vec<String> {
    let own: &[&str] = match user {
        V => PERSONAL_V,
        L => PERSONAL_L,
        K => PERSONAL_K,
        _ => &[],
    };
    LINES.iter().chain(own).map(|s| (*s).to_owned()).collect()
}

fn fmt_day(iso_time: &str) -> String {
    format!("<t:{}:D>", crate::clock::parse_ms(iso_time).div_euclid(1000))
}

/// A recent daily meme.
#[derive(Clone, Debug)]
pub struct Recent {
    pub id: String,
    pub posted_at: Option<String>,
    pub message_id: Option<String>,
    pub channel_id: Option<String>,
}

/// Someone who stopped voting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Slacker {
    pub user: String,
    pub missed: usize,
    pub since: Option<String>,
}

/// The 19:00 call-out.
pub struct MemeShame {
    pub config: AppConfig,
    pub discord: Arc<dyn DiscordApi>,
    pub memes: Arc<Memes>,
    pub roasts: Arc<Roasts>,
    pub time: LocalTime,
    pub clock: Clock,
}

impl MemeShame {
    /// Who stopped voting on the daily memes, and how badly (as of unix second `at`, or now).
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn slackers(&self, at: Option<i64>) -> laravel::Result<(Vec<Recent>, Vec<Slacker>)> {
        let t = at.unwrap_or_else(|| self.clock.now_sec());
        let settled = iso((t - SETTLE) * 1000);
        let rows = db::query!(
            "SELECT id, posted_at, message_id, channel_id FROM memes
             WHERE post_kind = 'daily' AND message_id IS NOT NULL AND posted_at <= {settled}
             ORDER BY posted_at DESC LIMIT {WINDOW}"
        )
        .select()
        .await?;
        let recent: Vec<Recent> = rows
            .iter()
            .map(|r| Ok(Recent { id: r.try_get("id")?, posted_at: r.try_get("posted_at")?, message_id: r.try_get("message_id")?, channel_id: r.try_get("channel_id")? }))
            .collect::<laravel::Result<_>>()?;
        if recent.len() < IN_A_ROW {
            return Ok((recent, Vec::new()));
        }
        let placeholders: Vec<String> = (1..=recent.len()).map(|i| format!("${i}")).collect();
        let sql = format!("SELECT meme_id, user_id FROM votes WHERE meme_id IN ({})", placeholders.join(", "));
        let mut q = db::default_connection()?.query(sqlx::AssertSqlSafe(sql));
        for m in &recent {
            q = q.bind(m.id.clone());
        }
        let vs: Vec<(String, String)> = q.select().await?.iter().map(|r| Ok((r.try_get("meme_id")?, r.try_get("user_id")?))).collect::<laravel::Result<_>>()?;
        let mut who = Vec::new();
        for p in players(&self.config) {
            let mine: std::collections::HashSet<&str> = vs.iter().filter(|(_, u)| *u == p).map(|(m, _)| m.as_str()).collect();
            // how many of the latest in a row they skipped
            let in_a_row = recent.iter().position(|m| mine.contains(m.id.as_str())).unwrap_or(recent.len());
            let voted = mine.len();
            if in_a_row >= IN_A_ROW || (recent.len() as i64 >= WINDOW && voted <= AT_MOST) {
                let last: Option<String> = db::query!("SELECT voted_at FROM votes WHERE user_id = {p} ORDER BY voted_at DESC LIMIT 1").scalar().await?;
                who.push(Slacker { user: p.clone(), missed: recent.len() - voted, since: last });
            }
        }
        Ok((recent, who))
    }

    /// Minute job: the 19:00 call-out, once a day; each person at most once every 3 days.
    ///
    /// # Errors
    ///
    /// A database error, or a post failed (the day's claim is given back).
    pub async fn evening(self: &Arc<Self>) -> Result<Value, Problem> {
        let l = self.time.now();
        if l.hour < HOUR {
            return Ok(json!({}));
        }
        let today = format!("meme-shame:{}", l.day);
        // the day's claim → each call-out (its own claim → its post) is never cut short (§15): a
        // task of its own; a failure gives the day's claim back and the next minute tries again
        let me = self.clone();
        crate::config::spawn(async move {
            if !me.memes.claim_recap(&today).await? {
                return Ok(json!({}));
            }
            match me.call_out(&l.day).await {
                Ok(v) => Ok(v),
                Err(e) => {
                    me.memes.unclaim_recap(&today).await?;
                    Err(e)
                }
            }
        })
        .await
        .map_err(|e| Problem::error(crate::jobs::panic_text(e)))?
    }

    async fn call_out(&self, day: &str) -> Result<Value, Problem> {
        let (recent, who) = self.slackers(None).await?;
        let mut called = Vec::new();
        let cooldown_since = iso(self.clock.now_ms() - COOLDOWN * 1000);
        for s in who {
            let pattern = format!("meme-shamed:{}:%", s.user);
            let recently = db::query!("SELECT period FROM recaps WHERE period LIKE {pattern} AND posted_at > {cooldown_since}").select_one().await?;
            if recently.is_some() {
                continue;
            }
            if !self.memes.claim_recap(&format!("meme-shamed:{}:{day}", s.user)).await? {
                continue;
            }
            // one bag for everybody's call-outs: no line repeats in the channel until all have been used
            let line = self
                .roasts
                .draw("memes", &all(), &fits_for(&s.user))
                .await?
                .replace("{who}", &format!("<@{}>", s.user))
                .replace("{n}", &s.missed.to_string())
                .replace("{since}", &s.since.as_deref().map_or_else(|| "forever".to_owned(), fmt_day));
            let latest = &recent[0];
            let mut body = json!({ "content": format!("😐 {line}"), "allowed_mentions": allowed_mentions(std::slice::from_ref(&s.user)) });
            if let Some(m) = &latest.message_id {
                body["message_reference"] = json!({ "message_id": m, "fail_if_not_exists": false });
            }
            self.discord.create_message(&self.config.channel_id, body).await?;
            called.push(s.user);
        }
        Ok(if called.is_empty() { json!({}) } else { json!({ "called": called }) })
    }
}
