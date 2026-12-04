//! `nudge`, `clearNudge`, `chase`. Stage changes only edit the card (no sound); when a stage needs
//! someone, they're pinged once and the previous nudge is deleted. 🔔 A nudge is loud only when the
//! people named must do something tonight; otherwise it names them without a ping and is SILENT.
//! Someone sitting in voice with the others is never chased: being there is the answer.

use laravel::db;
use serde_json::json;

use super::{GameNight, Night, Result, SILENT, mention, reply_to};
use crate::config::allowed_mentions;

impl GameNight {
    /// Post a nudge (claim → post → its id, never cut short: the caller runs it to the end).
    pub(crate) async fn nudge(&self, day: &str, everyone: &[String], content: &str, loud: bool) -> Result<()> {
        let n = self.night_of(day).await?;
        self.clear_nudge(&n).await?;
        let channel = self.config().game_channel_id.clone();
        // nobody to chase: the line stands on its own (it still makes its sound; it pings nobody)
        if everyone.is_empty() {
            let mut body = json!({ "content": content, "allowed_mentions": { "parse": [] } });
            if let Some(r) = reply_to(n.message_id.as_deref()) {
                body["message_reference"] = r;
            }
            let m = self.discord().create_message(&channel, body).await?;
            let id = m.id;
            db::query!("UPDATE game_nights SET nudge_id = {id} WHERE day = {day}").update().await?;
            return Ok(());
        }
        // 🎧 never chase someone who's sitting in voice with the others
        let sitting = self.with_others();
        let who: Vec<String> = everyone.iter().filter(|p| !sitting.contains(p)).cloned().collect();
        if who.is_empty() {
            return Ok(());
        }
        let text = format!("{} {content}", who.iter().map(|p| mention(p)).collect::<Vec<_>>().join(" "));
        let mut body = json!({ "content": text, "allowed_mentions": if loud { allowed_mentions(&who) } else { json!({ "parse": [] }) } });
        if !loud {
            body["flags"] = json!(SILENT);
        }
        if let Some(r) = reply_to(n.message_id.as_deref()) {
            body["message_reference"] = r;
        }
        let m = self.discord().create_message(&channel, body).await?;
        let id = m.id;
        db::query!("UPDATE game_nights SET nudge_id = {id} WHERE day = {day}").update().await?;
        Ok(())
    }

    /// Delete the night's live nudge, if any (`clearNudge`).
    pub(crate) async fn clear_nudge(&self, n: &Night) -> Result<()> {
        let Some(nudge) = n.nudge_id.clone() else { return Ok(()) };
        let _ = self.discord().delete_message(&self.config().game_channel_id, &nudge).await;
        let day = n.day.clone();
        db::query!("UPDATE game_nights SET nudge_id = NULL WHERE day = {day} AND nudge_id = {nudge}").update().await?;
        Ok(())
    }

    /// 🐌 A reminder to whoever hasn't answered, plus the streak line of a repeat offender on their
    /// first reminder of the card; then they count as chased (`chase`).
    pub(crate) async fn chase(&self, day: &str, who: &[String], content: &str) -> Result<()> {
        let extra = self.streaks().extras(day, who).await?;
        let lines: String = extra.iter().map(|l| format!("\n> {l}")).collect();
        self.nudge(day, who, &format!("{content}{lines}"), true).await?;
        self.streaks().chased(day, who).await?;
        Ok(())
    }
}
