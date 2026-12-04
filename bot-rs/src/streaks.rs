//! Port of `streaks.ts`. 🐌 Late answerers: who keeps answering the game-night card only after the
//! bot came looking for them (a "⏳ still waiting on you" or a last call), or not at all, and an
//! extra roast for them.
//!
//! Per card and person, LATE means: chased on that card (`chases`), or a 👻 in its roast. Cards from
//! before the bot kept track ([`TRACKED_FROM`]) count a vote more than an hour after its step opened
//! instead, or the 👻 ([`late_on`]). Counted over the finished cards, newest first: the streak and the
//! window. The extra roast goes with someone's first reminder on a card, from the tier their numbers
//! put them in ([`tier_for`]). Answering on time after a streak of 2 or more ends it, and the next
//! card says so once (`streak_breaks`).

use std::sync::Arc;

use laravel::db;
use serde_json::Value;

use crate::clock::{Clock, parse_ms};
use crate::config::{AppConfig, players};
use crate::gamenight::ports::Roasts;
use crate::gamenight::{Fault, Result};
use crate::localtime::{poll_hour_of, wall_to_unix_in};

/// The window: how many of the latest cards the "{late} of the last {of}" counts.
pub const WINDOW: usize = 14;
/// From this card on the bot records who it chased; before it, the vote times stand in.
pub const TRACKED_FROM: &str = "2026-11-16";
/// A vote this long after its step opened would have had its "still waiting" ping.
const SLOW: f64 = 3600.0;
/// How far back a streak is followed.
const HISTORY: i64 = 60;

const V: &str = "306836805825593344";
const K: &str = "212567787896307713";
const L: &str = "747902984003780651";

// Placeholders: {who} the late one, {n} the streak (cards in a row), {nth} the same as a word
// ("third"), {late} {of} the window ("reminded {late} of the last {of} times").
// (Generated from streaks.ts: the lines are Node's, byte for byte.)

pub const TWO: &[&str] = &[
    "{who}: {nth} card in a row you needed a reminder. Pradedam pastebėt.",
    "{nth} time running, {who}. Čia jau ne atsitiktinumas, čia tradicija.",
    "{who}, {n} nights straight on the reminder list. Mano cron'as jau žino tavo vardą.",
    "Again, {who}? That's the {nth} card running. Aš tik botas, bet atmintį turiu.",
    "{who} answers game night like an email from HR: eventually, after a reminder. ×{n}",
    "{nth} night in a row I had to come find you, {who}. Slėpynių čempionas 🏆",
    "{who}: {n} in a row. Dar vienas, ir tai jau charakterio bruožas.",
    "Reminder #{n} in a row for {who}. Kolekcionuoji juos ar ką?",
    "{who}, tas mygtukas nekanda. {nth} night running.",
    "Statistika: {who} needed a nudge {late} of the last {of} times. Statistika neguli.",
    "{who} has a {n}-card streak going. Ne tas streak'as, kuriuo giriamasi 🔥",
];

pub const TWO_OF: &[(&str, &[&str])] = &[
    (V, &[
        "{who} built the reminder and is now its most loyal user. {nth} night running.",
        "{who} muted notifications \"just for this deploy\". {nth} card running.",
    ]),
    (K, &[
        "{who}, tavo atsakymas vėluoja kaip Venipak siunta. {n} iš eilės 📦",
        "Venipak tracking: {who}'s answer, delayed for the {nth} night running. Nauja pristatymo data: kada nors.",
    ]),
    (L, &[
        "{who} is answering after \"just one more episode\". {nth} night running 📺",
        "Pūkis answered on time. {who} didn't, {nth} card running 🐈",
    ]),
];

pub const FOUR: &[&str] = &[
    "{who}: {n} cards running without answering on time. Mes jau nebeklausiam, mes tiesiog laukiam.",
    "{nth} night in a row I'm chasing {who}. Aš jau ne botas, aš tavo sekretorė.",
    "{who} has been reminded {late} of the last {of} times. Tai jau ne vėlavimas, tai gyvenimo būdas.",
    "{n} nights straight, {who}. Pradedu galvoti, kad tu mane ignoruoji. Asmeniškai.",
    "{who}, {nth} night running. Jei būtum serveris, jau seniai būtum restartintas.",
    "Daily reminder for {who}, now in its {nth} straight edition. Prenumeratos atsisakyti negalima.",
    "{who}, {n} in a row. Even the card is starting to take it personally.",
    "{who} treats game night like Terms of Service: scroll, ignore, get reminded. ×{n}",
];

pub const FOUR_OF: &[(&str, &[&str])] = &[
    (V, &[
        "{who}, {n} nights running. You wrote the code that pings you and you STILL ignore it. Įspūdinga.",
        "{who}'s answer is in the backlog, priority: low. {nth} sprint running.",
    ]),
    (K, &[
        "{who}: {nth} failed delivery attempt in a row. Siunta grąžinama siuntėjui 📦",
        "{who} is on his {nth} straight \"fap and nap\" before answering. Respect the consistency.",
    ]),
    (L, &[
        "{who} answered Pūkis, Netflix and the nail lady first. Us: {nth} night running in the queue 💅",
        "Netflix asks {who} \"Are you still watching?\" and gets an answer. Aš klausiu jau {n} vakarus iš eilės.",
    ]),
];

pub const SEVEN: &[&str] = &[
    "{n} in a row, {who}. Šitas priminimas jau turi savo priminimą.",
    "{who}, {nth} night running. {late} of the last {of}. Gal tiesiog pasakyk, kad mūsų nemyli.",
    "{n}-card streak for {who}. Achievement unlocked 🏆 *Professional Ghost*",
    "{who}, at {n} nights running you're not late, you're a scheduled event.",
    "{nth} straight night of me chasing {who}. Kviečiu policiją, paieškos skelbimas jau rašomas 🚨",
    "{who}: only after a reminder, {late} of the last {of} times. Ieškom naujo trečio. Kandidatų nėra, todėl tu dar čia.",
];

pub const SEVEN_OF: &[(&str, &[&str])] = &[
    (V, &[
        "{who}, {n} nights running. The bot you built now roasts you on its own. Tai ne bug'as, tai feature.",
    ]),
    (K, &[
        "{who}: {nth} undelivered night in a row. Venipak'e už tokį pristatymą jau būtų atleidę 📦",
    ]),
    (L, &[
        "{n} nights running, {who}. Pūkis has started answering for you. Pūkis says yes 🐈",
    ]),
];

pub const HABIT: &[&str] = &[
    "{who} needed a reminder {late} of the last {of} times. Ne streak'as, bet ir ne garbė.",
    "{late} of the last {of}, {who}. Bent kas antrą kartą tave reikia vytis.",
    "{who}: reminded {late} of the last {of} times. Consistency is key, and you found the wrong one.",
    "Fun fact: {who} answers on time only when nobody expects it. {late} of the last {of} late.",
    "{who}, {late} reminders in the last {of} cards. Aš jau turiu tau atskirą aplanką 📁",
    "{who} is on time just often enough to make the other {late} of {of} look like an accident. Nėra.",
];

pub const HABIT_OF: &[(&str, &[&str])] = &[
    (V, &[
        "{who}: {late} of the last {of} cards answered only after a ping. Works on his machine, only when pinged.",
    ]),
    (K, &[
        "{who} answers like Venipak delivers: {late} of the last {of} times late, the rest by accident.",
    ]),
    (L, &[
        "{who}: late {late} of the last {of} times. Netflix autoplay strikes again 📺",
    ]),
];

pub const BROKEN: &[&str] = &[
    "{who} answered the last card on time. Streak over at {n}. Niekas neplojo.",
    "{who} broke a {n}-card reminder streak. Sveikinu, turbūt.",
    "Last card, {who} answered without a reminder. Streak {n} → 0. Neįprasta. Įtartina.",
    "{who} answered on time, after {n} in a row. Pažymėjau kalendoriuje 📅",
    "{n}-card streak over: {who} was on time. Don't get used to it, we won't.",
    "Credit where it's due: {who} answered on time after {n} late ones. Kreditas mažas, kaip ir pastangos.",
    "{who}'s reminder streak ended at {n}. Mano cron'as net pasiilgo.",
];

pub const BROKEN_OF: &[(&str, &[&str])] = &[
    (V, &[
        "{who} answered on time, streak of {n} over. Probably just testing the bot.",
    ]),
    (K, &[
        "{who} delivered an answer on time. Streak of {n} over. Venipak'ui tai būtų rekordas 📦",
    ]),
    (L, &[
        "{who} answered on time, streak of {n} over. Turbūt Pūkis paspaudė už ją 🐈",
    ]),
];

/// The extra roast's tier (`Tier`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tier {
    Two,
    Four,
    Seven,
    Habit,
    Broken,
}

impl Tier {
    fn key(self) -> &'static str {
        match self {
            Self::Two => "two",
            Self::Four => "four",
            Self::Seven => "seven",
            Self::Habit => "habit",
            Self::Broken => "broken",
        }
    }

    fn pool(self) -> (&'static [&'static str], &'static [(&'static str, &'static [&'static str])]) {
        match self {
            Self::Two => (TWO, TWO_OF),
            Self::Four => (FOUR, FOUR_OF),
            Self::Seven => (SEVEN, SEVEN_OF),
            Self::Habit => (HABIT, HABIT_OF),
            Self::Broken => (BROKEN, BROKEN_OF),
        }
    }
}

/// Someone's numbers: the streak (in a row, newest first), and late cards among the last `of`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Standing {
    pub streak: usize,
    pub late: usize,
    pub of: usize,
}

/// Which extra roast, if any: by the streak, or a window at least half late (`tierFor`).
#[must_use]
pub fn tier_for(s: Standing) -> Option<Tier> {
    if s.streak >= 7 {
        Some(Tier::Seven)
    } else if s.streak >= 4 {
        Some(Tier::Four)
    } else if s.streak >= 2 {
        Some(Tier::Two)
    } else if s.of >= 6 && s.late * 2 >= s.of {
        Some(Tier::Habit)
    } else {
        None
    }
}

/// One vote on a finished card.
#[derive(Clone, Debug)]
pub struct CardVote {
    pub stage: String,
    pub user_id: String,
    pub choice: String,
    pub voted_at: String,
}

/// A finished card, as much of it as the counting needs (`Card`).
#[derive(Clone, Debug, Default)]
pub struct Card {
    pub day: String,
    pub started_by: Option<String>,
    pub roast: Option<Value>,
    /// Who the bot chased on it (from TRACKED_FROM on).
    pub chased: Vec<String>,
    pub votes: Vec<CardVote>,
    /// When the daily card goes up that day (unix seconds), for cards before TRACKED_FROM.
    pub posted: i64,
}

fn sec_of(iso: &str) -> f64 {
    parse_ms(iso) as f64 / 1000.0
}

/// Was `p` late on this card (`lateOn`)?
#[must_use]
pub fn late_on(c: &Card, p: &str) -> bool {
    if c.roast.as_ref().and_then(|r| r.get("who")).and_then(|w| w.get(p)).and_then(Value::as_str) == Some("ghost") {
        return true;
    }
    if c.day.as_str() >= TRACKED_FROM {
        return c.chased.iter().any(|u| u == p);
    }
    let times = |stage: &str| c.votes.iter().filter(|v| v.stage == stage).map(|v| sec_of(&v.voted_at)).collect::<Vec<f64>>();
    let ask = times("ask");
    let game = times("game");
    let first = if c.started_by.is_some() { f64::INFINITY } else { c.posted as f64 };
    let opened = |stage: &str| -> Option<f64> {
        match stage {
            "ask" => Some(ask.iter().copied().fold(first, f64::min)),
            "game" if !ask.is_empty() => Some(ask.iter().copied().fold(f64::NEG_INFINITY, f64::max)),
            "time" if !game.is_empty() => Some(game.iter().copied().fold(f64::NEG_INFINITY, f64::max)),
            _ => None,
        }
    };
    c.votes
        .iter()
        .any(|v| v.user_id == p && v.choice != "maybe" && opened(&v.stage).is_some_and(|o| sec_of(&v.voted_at) - o > SLOW))
}

/// `p`'s numbers over these cards (newest first); `now`: being reminded on the card after them
/// (`standingOf`).
#[must_use]
pub fn standing_of(cards: &[Card], p: &str, now: bool) -> Standing {
    let seq: Vec<bool> = now.then_some(true).into_iter().chain(cards.iter().map(|c| late_on(c, p))).collect();
    let streak = seq.iter().take_while(|l| **l).count();
    let win = &seq[..seq.len().min(WINDOW)];
    Standing { streak, late: win.iter().filter(|l| **l).count(), of: win.len() }
}

/// The streak `p` ended by answering the newest of these cards on time (2 or more), else 0
/// (`brokenStreak`).
#[must_use]
pub fn broken_streak(cards: &[Card], p: &str) -> usize {
    if cards.is_empty() || late_on(&cards[0], p) {
        return 0;
    }
    let mut n = 0;
    while n + 1 < cards.len() && late_on(&cards[n + 1], p) {
        n += 1;
    }
    if n >= 2 { n } else { 0 }
}

const WORDS: [&str; 14] = [
    "zeroth", "first", "second", "third", "fourth", "fifth", "sixth", "seventh", "eighth", "ninth", "tenth", "eleventh", "twelfth", "thirteenth",
];

/// "third", "21st" (`nth`).
#[must_use]
pub fn nth(n: usize) -> String {
    if n < WORDS.len() {
        return WORDS[n].to_owned();
    }
    let teen = (11..=13).contains(&(n % 100));
    let suffix = if teen {
        "th"
    } else {
        match n % 10 {
            1 => "st",
            2 => "nd",
            3 => "rd",
            _ => "th",
        }
    };
    format!("{n}{suffix}")
}

/// Fill in a line's placeholders; a line opening with "{nth}" gets its capital (`fillLate`).
#[must_use]
pub fn fill_late(line: &str, who: &str, s: Standing) -> String {
    let out = line
        .replace("{who}", &format!("<@{who}>"))
        .replace("{nth}", &nth(s.streak))
        .replace("{n}", &s.streak.to_string())
        .replace("{late}", &s.late.to_string())
        .replace("{of}", &s.of.to_string());
    // JS toUpperCase of the first UTF-16 unit; every line opens with an ASCII or BMP letter
    let mut cs = out.chars();
    cs.next().map(|c| c.to_uppercase().collect::<String>() + cs.as_str()).unwrap_or_default()
}

/// The streak counter (`Streaks`).
#[derive(Clone)]
pub struct Streaks {
    config: AppConfig,
    clock: Clock,
    roasts: Arc<dyn Roasts>,
}

impl Streaks {
    #[must_use]
    pub fn new(config: AppConfig, clock: Clock, roasts: Arc<dyn Roasts>) -> Self {
        Self { config, clock, roasts }
    }

    /// The finished cards before `day`, newest first (`history`).
    async fn history(&self, day: &str) -> Result<Vec<Card>> {
        let nights = db::query!(
            "SELECT day, started_by, roast::text AS roast FROM game_nights WHERE day < {day} AND stage IN ('set', 'off') ORDER BY day DESC LIMIT {HISTORY}"
        )
        .select()
        .await?;
        if nights.is_empty() {
            return Ok(Vec::new());
        }
        let mut cards = Vec::new();
        for n in &nights {
            let roast: Option<String> = n.try_get("roast")?;
            cards.push(Card {
                day: n.try_get("day")?,
                started_by: n.try_get("started_by")?,
                roast: roast.as_deref().map(serde_json::from_str).transpose()?,
                ..Card::default()
            });
        }
        let days = serde_json::to_string(&cards.iter().map(|c| c.day.clone()).collect::<Vec<_>>())?;
        let votes = db::query!(
            "SELECT day, stage, user_id, choice, voted_at FROM game_night_votes WHERE day IN (SELECT jsonb_array_elements_text({days}::jsonb))"
        )
        .select()
        .await?;
        let chased = db::query!("SELECT day, user_id FROM chases WHERE day IN (SELECT jsonb_array_elements_text({days}::jsonb))").select().await?;
        for c in &mut cards {
            for v in &votes {
                if v.try_get::<String>("day")? == c.day {
                    c.votes.push(CardVote {
                        stage: v.try_get("stage")?,
                        user_id: v.try_get("user_id")?,
                        choice: v.try_get("choice")?,
                        voted_at: v.try_get("voted_at")?,
                    });
                }
            }
            for r in &chased {
                if r.try_get::<String>("day")? == c.day {
                    c.chased.push(r.try_get("user_id")?);
                }
            }
            let (y, m, d) = crate::gamenight::time::ymd(&c.day);
            let hour = poll_hour_of(&c.day, self.config.game_poll_hour, self.config.game_poll_hour_weekend);
            // Date.UTC truncates a fractional hour
            c.posted = wall_to_unix_in(&self.config.timezone, y, m, d, hour.trunc() as i64, 0);
        }
        Ok(cards)
    }

    /// A line from a tier's shared bag: no repeats until the tier's had its turn (`lineFor`).
    async fn line_for(&self, tier: Tier, who: &str) -> Result<String> {
        let (lines, of) = tier.pool();
        let all: Vec<String> = lines.iter().chain(of.iter().flat_map(|(_, ls)| ls.iter())).map(|s| (*s).to_owned()).collect();
        let fits: Vec<String> = lines
            .iter()
            .chain(of.iter().filter(|(k, _)| *k == who).flat_map(|(_, ls)| ls.iter()))
            .map(|s| (*s).to_owned())
            .collect();
        self.roasts.draw(&format!("late:{}", tier.key()), &all, &fits).await
    }

    /// Everyone's numbers over the finished cards before `day` (`standings`).
    pub async fn standings(&self, day: &str) -> Result<Vec<(String, Standing)>> {
        let cards = self.history(day).await?;
        Ok(players(&self.config).into_iter().map(|p| {
            let s = standing_of(&cards, &p, false);
            (p, s)
        }).collect())
    }

    /// The extra roasts for a reminder on `day`'s card, one per repeat offender not chased on it
    /// yet (`extras`).
    pub async fn extras(&self, day: &str, who: &[String]) -> Result<Vec<String>> {
        if who.is_empty() {
            return Ok(Vec::new());
        }
        let list = serde_json::to_string(who)?;
        let already = db::query!("SELECT user_id FROM chases WHERE day = {day} AND user_id IN (SELECT jsonb_array_elements_text({list}::jsonb))")
            .select()
            .await?;
        let already: Vec<String> = already.iter().map(|r| r.try_get::<String>("user_id")).collect::<laravel::Result<_>>()?;
        let fresh: Vec<&String> = who.iter().filter(|p| !already.contains(p)).collect();
        if fresh.is_empty() {
            return Ok(Vec::new());
        }
        let cards = self.history(day).await?;
        let mut out = Vec::new();
        for p in fresh {
            let s = standing_of(&cards, p, true);
            if let Some(tier) = tier_for(s) {
                out.push(fill_late(&self.line_for(tier, p).await?, p, s));
            }
        }
        Ok(out)
    }

    /// They were just chased on `day`'s card (`chased`).
    pub async fn chased(&self, day: &str, who: &[String]) -> Result<()> {
        if who.is_empty() {
            return Ok(());
        }
        let at = self.clock.now_sec();
        let list = serde_json::to_string(who)?;
        db::query!(
            "INSERT INTO chases (day, user_id, at) SELECT {day}, u, {at} FROM jsonb_array_elements_text({list}::jsonb) WITH ORDINALITY AS t(u, i) ORDER BY i ON CONFLICT DO NOTHING"
        )
        .insert()
        .await?;
        Ok(())
    }

    /// A new card for `day`: claims the streaks the card before it broke, once each
    /// (`claimBreaks`).
    pub async fn claim_breaks(&self, day: &str) -> Result<()> {
        let cards = self.history(day).await?;
        for p in players(&self.config) {
            let n = broken_streak(&cards, &p);
            if n == 0 {
                continue;
            }
            let broken_on = cards[0].day.clone();
            let said = db::query!("SELECT user_id FROM streak_breaks WHERE user_id = {p} AND broken_on = {broken_on}").select().await?;
            if !said.is_empty() {
                continue; // said already
            }
            let line = fill_late(&self.line_for(Tier::Broken, &p).await?, &p, Standing { streak: n, late: 0, of: 0 });
            let streak = i32::try_from(n).map_err(|e| Fault::Other(crate::alerts::Problem::text(e.to_string())))?;
            db::query!(
                "INSERT INTO streak_breaks (user_id, broken_on, card_day, streak, line) VALUES ({p}, {broken_on}, {day}, {streak}, {line}) ON CONFLICT DO NOTHING"
            )
            .insert()
            .await?;
        }
        Ok(())
    }

    /// The "streak over" lines `day`'s card shows (`breaksOn`).
    pub async fn breaks_on(&self, day: &str) -> Result<Vec<String>> {
        let rows = db::query!("SELECT line FROM streak_breaks WHERE card_day = {day} ORDER BY user_id").select().await?;
        Ok(rows.iter().map(|r| r.try_get::<String>("line")).collect::<laravel::Result<_>>()?)
    }
}

/// Every pool's lines, for the tests (`_latePools`).
#[must_use]
pub fn late_pools() -> Vec<(&'static str, Vec<&'static str>)> {
    [Tier::Two, Tier::Four, Tier::Seven, Tier::Habit, Tier::Broken]
        .iter()
        .map(|t| {
            let (lines, of) = t.pool();
            (t.key(), lines.iter().chain(of.iter().flat_map(|(_, ls)| ls.iter())).copied().collect())
        })
        .collect()
}
