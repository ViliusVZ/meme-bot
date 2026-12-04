//! Port of `panels.ts`: WP3. 🔒 Private copies of a card: the "only you can see this" reply a tap
//! on a game-night card or a poll gets. Discord lets us edit one for 15 minutes after the tap that
//! made or last updated it, so every copy follows its card for that long instead of staying on
//! whatever it showed when you tapped.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use laravel::db;
use serde_json::Value;

use crate::alerts::Problem;
use crate::clock::Clock;
use crate::discord::{DiscordApi, EPHEMERAL};

/// Discord takes edits to a tap's reply for 15 minutes; stop a little before that.
const LIFE: i64 = 14 * 60;

/// The copy a tap just answered: the sync keeps its notice ("already picked…") instead of wiping it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Mine {
    pub message_id: String,
    pub notice: Option<String>,
}

/// Someone's private copy of the card, as of now (the message, with its flags).
pub type Render = Arc<dyn Fn(String, Option<String>) -> Pin<Box<dyn Future<Output = Result<Value, Problem>> + Send>> + Send + Sync>;

/// Discord wouldn't show us the copy a tap made (not posted yet after the retries, or gone).
#[must_use]
pub fn copy_not_found(status: Option<u16>) -> Problem {
    Problem::text(format!("CopyNotFound: @original -> {}", status.map_or_else(|| "undefined".into(), |s| s.to_string())))
}

struct Entry {
    lock: Arc<tokio::sync::Mutex<()>>,
    users: usize,
}

/// The private copies.
pub struct Panels {
    discord: Arc<dyn DiscordApi>,
    clock: Clock,
    // one permit per card: a sync waits for the one before it (waiters are served in order); a
    // card's entry goes once nobody is syncing or waiting on it
    locks: Mutex<HashMap<String, Entry>>,
}

impl Panels {
    #[must_use]
    pub fn new(discord: Arc<dyn DiscordApi>, clock: Clock) -> Self {
        Self { discord, clock, locks: Mutex::new(HashMap::new()) }
    }

    /// Remember a private copy someone got or tapped. A tap on the copy names it; a fresh one from
    /// the card is looked up once Discord has posted it. Each tap renews the 15 minutes. `card` is
    /// what it's a copy of: `gn:<day>` or `poll:<id>`.
    ///
    /// # Errors
    ///
    /// A database error, or the copy couldn't be found.
    pub async fn track(&self, card: &str, user: &str, token: &str, message_id: Option<&str>) -> Result<(), Problem> {
        let id = match message_id {
            Some(id) => id.to_owned(),
            None => {
                let r = self.discord.original_message(token).await;
                let status = r.as_ref().map(|r| r.status);
                let Some(r) = r.filter(|r| r.ok) else {
                    return Err(copy_not_found(status));
                };
                // the copy's message: its id (a body that isn't one can't be tracked either)
                let body: Value = serde_json::from_str(&r.text).map_err(|_| copy_not_found(Some(r.status)))?;
                body.get("id").and_then(Value::as_str).map(str::to_owned).ok_or_else(|| copy_not_found(Some(r.status)))?
            }
        };
        let t = self.clock.now_sec();
        db::query!(
            "INSERT INTO panels (message_id, card, user_id, token, tapped_at) VALUES ({id}, {card}, {user}, {token}, {t})
             ON CONFLICT (message_id) DO UPDATE SET token = {token}, tapped_at = {t}"
        )
        .insert()
        .await?;
        Ok(())
    }

    /// Bring every live private copy of a card up to date. Syncs for one card run one after
    /// another, so an older state never lands on top of a newer one; syncs of different cards run
    /// side by side.
    ///
    /// # Errors
    ///
    /// A database error, or a copy's render failed (the other copies are still edited).
    pub async fn sync(&self, card: &str, render: Render, mine: Option<Mine>) -> Result<(), Problem> {
        let lock = {
            let mut locks = self.locks.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let entry = locks.entry(card.to_owned()).or_insert_with(|| Entry { lock: Arc::new(tokio::sync::Mutex::new(())), users: 0 });
            entry.users += 1;
            entry.lock.clone()
        };
        let result = {
            let _permit = lock.lock().await;
            self.push(card, render, mine).await
        };
        let mut locks = self.locks.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = locks.get_mut(card) {
            entry.users -= 1;
            if entry.users == 0 {
                locks.remove(card);
            }
        }
        result
    }

    async fn push(&self, card: &str, render: Render, mine: Option<Mine>) -> Result<(), Problem> {
        let stale = self.clock.now_sec() - LIFE;
        db::query!("DELETE FROM panels WHERE tapped_at < {stale}").delete().await?;
        let live = db::query!("SELECT message_id, user_id, token FROM panels WHERE card = {card}").select().await?;
        let mut copies = Vec::new();
        for r in &live {
            copies.push((r.try_get::<String>("message_id")?, r.try_get::<String>("user_id")?, r.try_get::<String>("token")?));
        }
        // every copy at once; one copy's failure doesn't stop the others' edits
        let edits = copies.into_iter().map(|(message_id, user, token)| {
            let render = render.clone();
            let notice = mine.as_ref().filter(|m| m.message_id == message_id).and_then(|m| m.notice.clone());
            async move {
                let mut copy = render(user, notice).await?;
                // an edit can't set "ephemeral" again (and needn't: it stays only theirs)
                if let Some(obj) = copy.as_object_mut() {
                    let flags = obj.remove("flags").and_then(|f| f.as_u64()).unwrap_or(0);
                    obj.insert("flags".into(), Value::from(flags & !EPHEMERAL));
                }
                let r = self.discord.edit_original(&token, copy).await;
                // dismissed, or the token ran out: let it go (unless a newer tap renewed it meanwhile)
                if !r.is_some_and(|r| r.ok) {
                    db::query!("DELETE FROM panels WHERE message_id = {message_id} AND token = {token}").delete().await?;
                }
                Ok::<(), Problem>(())
            }
        });
        let results = futures_util::future::join_all(edits).await;
        results.into_iter().find_map(Result::err).map_or(Ok(()), Err)
    }
}
