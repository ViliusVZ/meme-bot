//! The shared shuffle bags (`roasts.ts` `draw`), ported by WP8 because the bot's voice draws every
//! line and every voice from them. `roasts.ts` itself (the roast pools, `poolFor`, `fill`, `next`) is
//! WP3's `roasts.rs`; once it lands, this can move there.

use laravel::db;
use serde_json::Value;

use crate::json::json_text;
use crate::rng::Rng;

/// The shared shuffle bags (`Roasts.draw`). Cheap to clone.
#[derive(Clone, Debug)]
pub struct Bags {
    rng: Rng,
}

impl Bags {
    #[must_use]
    pub fn new(rng: Rng) -> Self {
        Self { rng }
    }

    /// Draw from a family's shared shuffle-bag: the first line still in the bag that's in `fits`.
    /// Once none of the lines that fit are left, the whole family starts a fresh cycle (and doesn't
    /// open with the line the chat saw last). The bag holds the lines themselves, so editing a pool
    /// can't shift what's queued: removed lines drop out, new ones join at the next cycle.
    ///
    /// # Errors
    ///
    /// A database error.
    ///
    /// # Panics
    ///
    /// Nothing fits (a pool with nothing for them: a bug, a defect in Node too).
    pub async fn draw(&self, family: &str, all: &[String], fits: &[String]) -> laravel::Result<String> {
        assert!(!fits.is_empty(), "no lines fit in {family}");
        let rng = self.rng.clone();
        db::transaction(async |_tx| {
            // the row lock keeps two draws at once from taking the same line
            db::query!("INSERT INTO roast_bags (pool, queue, last_line) VALUES ({family}, '[]'::jsonb, NULL) ON CONFLICT DO NOTHING").insert().await?;
            let row = db::query!("SELECT queue::text AS queue, last_line FROM roast_bags WHERE pool = {family} FOR UPDATE").select_one().await?;
            let row = row.ok_or_else(|| laravel::abort_with(500, format!("roast bag {family} vanished")))?;
            let text: String = row.try_get("queue")?;
            let last: Option<String> = row.try_get("last_line")?;
            let stored: Value = serde_json::from_str(&text)?;
            let mut queue: Vec<String> = stored
                .as_array()
                .map(|q| q.iter().filter_map(|l| l.as_str().filter(|l| all.iter().any(|a| a == l)).map(str::to_owned)).collect())
                .unwrap_or_default();
            let ok = |l: &String| fits.contains(l);
            let mut at = queue.iter().position(ok);
            if at.is_none() {
                // cycle done (for this culprit): refill, and don't open with the line the chat saw last
                queue = rng.shuffled(all);
                at = queue.iter().position(|l| ok(l) && Some(l) != last.as_ref()).or_else(|| queue.iter().position(ok));
            }
            let line = queue.remove(at.unwrap_or(0));
            let text = json_text(&Value::from(queue));
            db::query!("UPDATE roast_bags SET queue = {text}::jsonb, last_line = {line}, updated_at = now() WHERE pool = {family}").update().await?;
            Ok(line)
        })
        .await
    }
}

#[async_trait::async_trait]
impl crate::voices::Draw for Bags {
    async fn draw(&self, family: &str, all: &[String], fits: &[String]) -> laravel::Result<String> {
        Bags::draw(self, family, all, fits).await
    }
}
