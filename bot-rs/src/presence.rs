//! Port of `presence.ts`: who's in which voice channel, live. The gateway ([`crate::gateway`])
//! feeds it from GUILD_CREATE (a full snapshot on every connect) and VOICE_STATE_UPDATE (every
//! join, leave and move), so lookups are instant and free. Until a snapshot has arrived (startup,
//! or a copy that isn't the leader) it's "not ready" and callers fall back to asking Discord over
//! REST.
//!
//! 🎮 What people are playing: only with the presence intent (PRESENCES=1). Kept in memory only,
//! never stored: "Playing …" activity names per user, straight from Discord.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tokio::sync::mpsc;

use crate::clock::Clock;

/// What changed, as Live hears it: a voice move (with when we saw it, unix seconds) or what
/// someone's playing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PresenceEvent {
    Moved { user: String, from: Option<String>, to: Option<String>, at: i64 },
    Playing { user: String, names: Vec<String> },
}

impl PresenceEvent {
    #[must_use]
    pub fn user(&self) -> &str {
        match self {
            Self::Moved { user, .. } | Self::Playing { user, .. } => user,
        }
    }
}

/// A voice-change listener (`onChange`). An `Err` is logged, and the others still hear about it.
pub type Listener = Arc<dyn Fn(&str, Option<&str>, Option<&str>) -> Result<(), String> + Send + Sync>;
/// A "Playing …" listener (`onPlaying`).
pub type PlayingListener = Arc<dyn Fn(&str, &[String]) -> Result<(), String> + Send + Sync>;

/// One activity from a presence: `{type, name}`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Activity {
    pub kind: i64,
    pub name: String,
}

impl Activity {
    #[must_use]
    pub fn playing(name: &str) -> Self {
        Self { kind: 0, name: name.to_owned() }
    }

    /// From Discord's JSON (`{"type": 0, "name": "…"}`); anything else is skipped.
    #[must_use]
    pub fn list(raw: Option<&serde_json::Value>) -> Vec<Self> {
        raw.and_then(serde_json::Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|a| Self { kind: a["type"].as_i64().unwrap_or(-1), name: a["name"].as_str().unwrap_or_default().to_owned() })
                    .collect()
            })
            .unwrap_or_default()
    }
}

#[derive(Default)]
struct State {
    /// user → voice channel (absent: not in voice), in insertion order as a JS `Map`.
    states: Vec<(String, String)>,
    /// Connected and up to date.
    ready: bool,
    /// We've had a snapshot (changes are meaningful even mid-resume).
    known: bool,
    games: HashMap<String, Vec<String>>,
}

impl State {
    fn get(&self, user: &str) -> Option<String> {
        self.states.iter().find(|(u, _)| u == user).map(|(_, c)| c.clone())
    }

    fn set(&mut self, user: &str, channel: Option<&str>) {
        match channel {
            Some(c) => match self.states.iter_mut().find(|(u, _)| u == user) {
                Some(slot) => c.clone_into(&mut slot.1),
                None => self.states.push((user.to_owned(), c.to_owned())),
            },
            None => self.states.retain(|(u, _)| u != user),
        }
    }
}

/// The live voice picture (one per app).
pub struct Presence {
    clock: Clock,
    state: Mutex<State>,
    subscribers: Mutex<Vec<mpsc::UnboundedSender<PresenceEvent>>>,
    listeners: Mutex<Vec<(u64, Listener)>>,
    playing_listeners: Mutex<Vec<(u64, PlayingListener)>>,
    next: Mutex<u64>,
}

/// Gives back a subscription (`onChange` / `onPlaying` return the unsubscribe).
pub struct Unsubscribe {
    presence: Arc<Presence>,
    id: u64,
}

impl Unsubscribe {
    pub fn unsubscribe(self) {
        lock(&self.presence.listeners).retain(|(i, _)| *i != self.id);
        lock(&self.presence.playing_listeners).retain(|(i, _)| *i != self.id);
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Presence {
    #[must_use]
    pub fn new(clock: Clock) -> Self {
        Self {
            clock,
            state: Mutex::new(State::default()),
            subscribers: Mutex::new(Vec::new()),
            listeners: Mutex::new(Vec::new()),
            playing_listeners: Mutex::new(Vec::new()),
            next: Mutex::new(0),
        }
    }

    fn publish(&self, event: &PresenceEvent) {
        lock(&self.subscribers).retain(|s| s.send(event.clone()).is_ok());
    }

    fn emit(&self, user: &str, from: Option<&str>, to: Option<&str>) {
        let at = self.clock.now_sec();
        self.publish(&PresenceEvent::Moved { user: user.to_owned(), from: from.map(str::to_owned), to: to.map(str::to_owned), at });
        let listeners: Vec<Listener> = lock(&self.listeners).iter().map(|(_, l)| l.clone()).collect();
        for l in listeners {
            if let Err(e) = l(user, from, to) {
                tracing::warn!("presence listener failed {e}");
            }
        }
    }

    /// A full snapshot of the guild's voice states (on connect / reconnect): `(user, channel)`.
    pub fn snapshot(&self, voice_states: &[(String, Option<String>)]) {
        let (before, after) = {
            let mut s = lock(&self.state);
            let before = std::mem::take(&mut s.states);
            for (user, channel) in voice_states {
                if let Some(c) = channel.as_deref().filter(|c| !c.is_empty()) {
                    s.set(user, Some(c));
                }
            }
            s.ready = true;
            s.known = true;
            (before, s.states.clone())
        };
        // anything that changed while we weren't looking is reported like a live change (in the
        // order of `new Set([...before.keys(), ...states.keys()])`)
        let mut users: Vec<&str> = Vec::new();
        for (u, _) in before.iter().chain(after.iter()) {
            if !users.contains(&u.as_str()) {
                users.push(u);
            }
        }
        let get = |list: &[(String, String)], u: &str| list.iter().find(|(x, _)| x == u).map(|(_, c)| c.clone());
        for u in users {
            let (from, to) = (get(&before, u), get(&after, u));
            if from != to {
                self.emit(u, from.as_deref(), to.as_deref());
            }
        }
    }

    /// One VOICE_STATE_UPDATE.
    pub fn update(&self, user: &str, channel: Option<&str>) {
        let channel = channel.filter(|c| !c.is_empty());
        let (known, from) = {
            let mut s = lock(&self.state);
            let from = s.get(user);
            s.set(user, channel);
            (s.known, from)
        };
        // a resume replays missed events in order, so changes count even before it completes
        if known && from.as_deref() != channel {
            self.emit(user, from.as_deref(), channel);
        }
    }

    /// The gateway dropped: stop trusting lookups until it resumes or sends a new snapshot.
    pub fn invalidate(&self) {
        lock(&self.state).ready = false;
    }

    /// The gateway resumed (missed events replayed): lookups are good again.
    pub fn revalidate(&self) {
        let mut s = lock(&self.state);
        if s.known {
            s.ready = true;
        }
    }

    #[must_use]
    pub fn is_ready(&self) -> bool {
        lock(&self.state).ready
    }

    #[must_use]
    pub fn has_snapshot(&self) -> bool {
        lock(&self.state).known
    }

    /// The user's voice channel (`Some(None)`: not in voice), or `None` when we can't know right now.
    #[must_use]
    pub fn channel_of(&self, user: &str) -> Option<Option<String>> {
        let s = lock(&self.state);
        s.ready.then(|| s.get(user))
    }

    /// The last known channel, even mid-resume (live, which only acts once there's a snapshot).
    #[must_use]
    pub fn last_known(&self, user: &str) -> Option<String> {
        lock(&self.state).get(user)
    }

    /// Subscribe to changes; gives back the unsubscribe.
    pub fn on_change(self: &Arc<Self>, listener: Listener) -> Unsubscribe {
        let id = self.next_id();
        lock(&self.listeners).push((id, listener));
        Unsubscribe { presence: self.clone(), id }
    }

    /// Every change from now on, until the receiver is dropped (Live, within the leader's term).
    pub fn changes(&self) -> mpsc::UnboundedReceiver<PresenceEvent> {
        let (tx, rx) = mpsc::unbounded_channel();
        lock(&self.subscribers).push(tx);
        rx
    }

    /// One presence (GUILD_CREATE's list or a PRESENCE_UPDATE): their "Playing …" names.
    pub fn set_activities(&self, user: &str, activities: &[Activity]) {
        let names: Vec<String> = activities.iter().filter(|a| a.kind == 0 && !a.name.is_empty()).map(|a| a.name.clone()).collect();
        let before = {
            let mut s = lock(&self.state);
            let before = s.games.get(user).cloned().unwrap_or_default();
            if names.is_empty() {
                s.games.remove(user);
            } else {
                s.games.insert(user.to_owned(), names.clone());
            }
            before
        };
        if before.join("|") == names.join("|") {
            return;
        }
        self.publish(&PresenceEvent::Playing { user: user.to_owned(), names: names.clone() });
        let listeners: Vec<PlayingListener> = lock(&self.playing_listeners).iter().map(|(_, l)| l.clone()).collect();
        for l in listeners {
            if let Err(e) = l(user, &names) {
                tracing::warn!("playing listener failed {e}");
            }
        }
    }

    /// What they're playing right now (empty: nothing we can see).
    #[must_use]
    pub fn playing(&self, user: &str) -> Vec<String> {
        lock(&self.state).games.get(user).cloned().unwrap_or_default()
    }

    pub fn on_playing(self: &Arc<Self>, listener: PlayingListener) -> Unsubscribe {
        let id = self.next_id();
        lock(&self.playing_listeners).push((id, listener));
        Unsubscribe { presence: self.clone(), id }
    }

    fn next_id(&self) -> u64 {
        let mut n = lock(&self.next);
        *n += 1;
        *n
    }
}
