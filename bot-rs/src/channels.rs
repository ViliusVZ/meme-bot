//! Port of `channels.ts`: the server's channel list, kept live from the gateway (GUILD_CREATE has
//! them all; CHANNEL_CREATE, UPDATE and DELETE keep it current) and from our own channel calls
//! (the Discord client reports them, so a channel we just made is known before its event arrives).
//!
//! Ported in WP1 because the Discord client needs it; the gateway (WP2) feeds it.

use std::sync::Mutex;

use serde::{Deserialize, Serialize};

/// A channel, slimmed to the fields the bot reads.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Channel {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(rename = "type")]
    pub kind: f64,
    #[serde(default)]
    pub position: f64,
    #[serde(default)]
    pub parent_id: Option<String>,
}

#[derive(Default)]
struct State {
    /// In insertion order, as a JavaScript `Map` keeps it.
    cache: Vec<Channel>,
    ready: bool,
}

/// The channel cache (one per app).
#[derive(Default)]
pub struct Channels {
    state: Mutex<State>,
}

impl Channels {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The full list (gateway GUILD_CREATE): from now on the cache is the truth.
    pub fn snapshot(&self, list: Vec<Channel>) {
        let mut cache: Vec<Channel> = Vec::new();
        for c in list {
            match cache.iter_mut().find(|x| x.id == c.id) {
                Some(slot) => *slot = c,
                None => cache.push(c),
            }
        }
        *self.state() = State { cache, ready: true };
    }

    /// One channel created or changed (ignored until there's a snapshot). `raw` is what Discord
    /// sent: a value without an id or a numeric type is ignored.
    pub fn upsert(&self, raw: &serde_json::Value) {
        let mut s = self.state();
        let usable = s.ready && raw["id"].as_str().is_some_and(|id| !id.is_empty()) && raw["type"].is_number();
        if !usable {
            return;
        }
        let Ok(c) = serde_json::from_value::<Channel>(raw.clone()) else { return };
        match s.cache.iter_mut().find(|x| x.id == c.id) {
            Some(slot) => *slot = c,
            None => s.cache.push(c),
        }
    }

    /// A bulk position change (PATCH /guilds/{id}/channels).
    pub fn reposition(&self, moves: &[(String, f64)]) {
        let mut s = self.state();
        for (id, position) in moves {
            if let Some(c) = s.cache.iter_mut().find(|c| &c.id == id) {
                c.position = *position;
            }
        }
    }

    pub fn remove(&self, id: &str) {
        self.state().cache.retain(|c| c.id != id);
    }

    /// The gateway dropped: the cache can't be trusted until the next snapshot.
    pub fn invalidate(&self) {
        self.state().ready = false;
    }

    /// The cached list, or `None` before the gateway has sent one.
    #[must_use]
    pub fn cached(&self) -> Option<Vec<Channel>> {
        let s = self.state();
        s.ready.then(|| s.cache.clone())
    }
}
