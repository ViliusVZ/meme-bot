//! Port of `snooze.ts`: WP3. 😴 Snoozing game-night planning: no automatic daily card (17:00,
//! 14:00 on weekends) until the snooze runs out. Anyone in the trio can snooze it for 3 days, a
//! week or a month, or wake it back up early. Only the automatic card sleeps: 🎮 Play today and
//! 📅 Plan a day still work.

use std::sync::Arc;

use laravel::db;
use serde_json::{Value, json};

use crate::alerts::Alerts;
use crate::clock::Clock;
use crate::config::{AppConfig, allowed_mentions, players};
use crate::discord::{DiscordApi, EPHEMERAL, IS_COMPONENTS_V2};
use crate::json::json_text;
use crate::localtime::{LocalTime, calendar};

const KEY: &str = "snooze";

/// The spans: 3 days, a week, a month.
pub const SPANS: [(&str, &str); 3] = [("3d", "3 days"), ("week", "a week"), ("month", "a month")];

/// The snooze in force: `until` is the first local day the daily card is back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snooze {
    pub until: String,
    pub by: String,
    pub span: Option<String>,
}

fn mention(id: &str) -> String {
    format!("<@{id}>")
}

/// A local day shifted by days (and months), as YYYY-MM-DD (as `Date.UTC` rolls over).
#[must_use]
pub fn shift(day: &str, days: i64, months: i64) -> String {
    let mut parts = day.split('-').map(|p| p.parse::<i64>().unwrap_or(0));
    let (y, m, d) = (parts.next().unwrap_or(1970), parts.next().unwrap_or(1), parts.next().unwrap_or(1));
    calendar(y, m + months, d, days).iso
}

fn decode(value: &Value) -> Option<Snooze> {
    let until = value.get("until")?.as_str()?.to_owned();
    let by = value.get("by")?.as_str()?.to_owned();
    let span = match value.get("span") {
        None => None,
        Some(Value::String(s)) if SPANS.iter().any(|(k, _)| k == s) => Some(s.clone()),
        Some(_) => return None,
    };
    Some(Snooze { until, by, span })
}

/// The snoozes.
pub struct Snoozes {
    pub config: AppConfig,
    pub time: LocalTime,
    pub discord: Arc<dyn DiscordApi>,
    pub alerts: Arc<Alerts>,
    pub clock: Clock,
}

impl Snoozes {
    /// The snooze in force, if any (one that has run out doesn't count).
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn current(&self) -> laravel::Result<Option<Snooze>> {
        let s = crate::settings::get(KEY).await?.as_ref().and_then(decode);
        Ok(s.filter(|s| s.until > self.time.now().day))
    }

    /// Is the automatic card for `day` snoozed?
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn is_snoozed(&self, day: &str) -> laravel::Result<bool> {
        Ok(self.current().await?.is_some_and(|s| day < s.until.as_str()))
    }

    /// The first day whose automatic card is still to come: today until its poll hour is over (and
    /// no card yet), else tomorrow.
    async fn next_card_day(&self) -> laravel::Result<String> {
        let l = self.time.now();
        let day = l.day.clone();
        let has_card = db::query!("SELECT day FROM game_nights WHERE day = {day}").select_one().await?.is_some();
        Ok(if (l.hour as f64) <= self.time.poll_hour(&l.day) && !has_card { l.day } else { shift(&l.day, 1, 0) })
    }

    /// When the next automatic card goes out (unix seconds), snooze included.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn next_card(&self) -> laravel::Result<i64> {
        let s = self.current().await?;
        let first = self.next_card_day().await?;
        let day = match s {
            Some(s) if s.until > first => s.until,
            _ => first,
        };
        let mut parts = day.split('-').map(|p| p.parse::<i64>().unwrap_or(0));
        let (y, m, d) = (parts.next().unwrap_or(1970), parts.next().unwrap_or(1), parts.next().unwrap_or(1));
        // in the middle of the poll hour, it's "within a minute"
        Ok(self.time.wall_to_unix(y, m, d, self.time.poll_hour(&day) as i64, 0).max(self.clock.now_sec() + 60))
    }

    async fn announce(&self, user: &str, content: String) {
        let others: Vec<String> = players(&self.config).into_iter().filter(|p| p != user).collect();
        if let Err(e) = self.discord.create_message(&self.config.game_channel_id, json!({ "content": content, "allowed_mentions": allowed_mentions(&others) })).await {
            self.alerts.failed("the snooze announcement", &(&e).into(), &[]);
        }
    }

    /// 😴 Snooze the daily card for 3 days, a week or a month, counted from the next one due.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn snooze(&self, user: &str, span: &str) -> laravel::Result<String> {
        let from = self.next_card_day().await?;
        let until = match span {
            "month" => shift(&from, 0, 1),
            "3d" => shift(&from, 3, 0),
            _ => shift(&from, 7, 0),
        };
        let value = json_text(&json!({ "until": until, "by": user, "span": span }));
        let at = self.clock.now_iso();
        db::query!(
            "INSERT INTO settings (key, value) VALUES ({KEY}, {value}::jsonb)
             ON CONFLICT (key) DO UPDATE SET value = {value}::jsonb, updated_at = {at}::timestamptz"
        )
        .insert()
        .await?;
        let next = self.next_card().await?;
        let label = SPANS.iter().find(|(k, _)| *k == span).map_or("a week", |(_, l)| *l);
        self.announce(
            user,
            format!(
                "😴 {} snoozed game night planning for {label}: no daily poll until <t:{next}:f> (<t:{next}:R>). 🎮 Play today and 📅 Plan a day still work.",
                mention(user)
            ),
        )
        .await;
        Ok(format!("✅ Snoozed for {label}."))
    }

    /// ⏰ Wake planning back up.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn wake(&self, user: &str) -> laravel::Result<String> {
        if self.current().await?.is_none() {
            return Ok("Planning isn't snoozed 🙂".into());
        }
        crate::settings::delete(KEY).await?;
        let next = self.next_card().await?;
        self.announce(user, format!("⏰ {} woke game night planning back up: the next daily poll is <t:{next}:f> (<t:{next}:R>).", mention(user))).await;
        Ok("✅ Back on.".into())
    }

    /// The private 😴 panel: what's on, and the snooze buttons.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn panel(&self, notice: Option<&str>) -> laravel::Result<Value> {
        let s = self.current().await?;
        let next = self.next_card().await?;
        let button = |style: u8, emoji: &str, label: &str, id: &str| json!({ "type": 2, "style": style, "emoji": { "name": emoji }, "label": label, "custom_id": id });
        let status = match &s {
            Some(s) => format!("😴 **Planning is snoozed** (by {}). The next daily poll is <t:{next}:f> (<t:{next}:R>).", mention(&s.by)),
            None => format!("🎮 **Planning is on.** The next daily poll is <t:{next}:f> (<t:{next}:R>). Need a break? Snooze it:"),
        };
        let span = s.as_ref().and_then(|s| s.span.as_deref());
        let mut buttons = vec![
            button(if span == Some("3d") { 1 } else { 2 }, "😴", "3 days", "snz:3d"),
            button(if span == Some("week") { 1 } else { 2 }, "😴", "1 week", "snz:week"),
            button(if span == Some("month") { 1 } else { 2 }, "😴", "1 month", "snz:month"),
        ];
        if s.is_some() {
            buttons.push(button(3, "⏰", "Wake it up", "snz:wake"));
        }
        let title = match notice.filter(|n| !n.is_empty()) {
            Some(n) => format!("## 😴 Snooze game night planning\n{n}"),
            None => "## 😴 Snooze game night planning".to_owned(),
        };
        Ok(json!({
            "flags": IS_COMPONENTS_V2 | EPHEMERAL,
            "allowed_mentions": { "parse": [] },
            "components": [{
                "type": 17,
                "accent_color": if s.is_some() { 0x4f_545c } else { 0x58_65f2 },
                "components": [
                    { "type": 10, "content": title },
                    { "type": 10, "content": status },
                    { "type": 1, "components": buttons },
                    { "type": 10, "content": "-# Only the automatic daily poll sleeps (17:00, 14:00 on weekends). 🎮 Play today and 📅 Plan a day still work. Snoozing again replaces the old snooze." },
                ],
            }],
        }))
    }
}
