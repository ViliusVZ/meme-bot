//! Port of `lifecycle.ts`: where this copy stands, leading or not, shutting down or not. /health
//! reads both; the server's watchdog and Caddy act on them.
//!
//! /health also reads what the runtime core (WP2) knows: whether the gateway is ready, who is in
//! voice, when the clock last finished a minute. WP2 hands that over with [`Lifecycle::set_runtime`];
//! until then (and in tests that don't) the answers are "not ready", nobody, never.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

/// What /health asks the runtime core (presence.ts `isReady` / `lastKnown`, scheduler.ts
/// `sinceTick`).
pub trait RuntimeStatus: Send + Sync {
    /// The gateway is connected and has the guild's voice states.
    fn gateway_ready(&self) -> bool;
    /// The voice channel `user` was last seen in, if any.
    fn last_known(&self, user: &str) -> Option<String>;
    /// Seconds since this copy's clock last finished a minute; `None` when it isn't running one.
    fn since_tick(&self) -> Option<i64>;
}

#[derive(Default)]
pub struct Lifecycle {
    leader: AtomicBool,
    shutting_down: AtomicBool,
    started_ms: i64,
    runtime: RwLock<Option<Arc<dyn RuntimeStatus>>>,
}

impl std::fmt::Debug for Lifecycle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Lifecycle").field("leader", &self.leader()).field("shutting_down", &self.shutting_down()).finish_non_exhaustive()
    }
}

impl Lifecycle {
    /// A copy starting now (`now_ms` on the bot's clock): /health's uptime counts from here.
    #[must_use]
    pub fn starting(now_ms: i64) -> Self {
        Self { started_ms: now_ms, ..Self::default() }
    }

    #[must_use]
    pub fn leader(&self) -> bool {
        self.leader.load(Ordering::SeqCst)
    }

    #[must_use]
    pub fn shutting_down(&self) -> bool {
        self.shutting_down.load(Ordering::SeqCst)
    }

    pub fn set_leader(&self, leading: bool) {
        self.leader.store(leading, Ordering::SeqCst);
    }

    /// From now on /health answers 503, so the proxy sends new requests to the other copy.
    pub fn mark_shutting_down(&self) {
        self.shutting_down.store(true, Ordering::SeqCst);
    }

    /// When this copy started (ms on the bot's clock).
    #[must_use]
    pub const fn started_ms(&self) -> i64 {
        self.started_ms
    }

    /// WP2: where /health reads the gateway, voice and the clock from.
    pub fn set_runtime(&self, runtime: Arc<dyn RuntimeStatus>) {
        *self.runtime.write().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(runtime);
    }

    fn runtime(&self) -> Option<Arc<dyn RuntimeStatus>> {
        self.runtime.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    #[must_use]
    pub fn gateway_ready(&self) -> bool {
        self.runtime().is_some_and(|r| r.gateway_ready())
    }

    #[must_use]
    pub fn last_known(&self, user: &str) -> Option<String> {
        self.runtime().and_then(|r| r.last_known(user))
    }

    #[must_use]
    pub fn since_tick(&self) -> Option<i64> {
        self.runtime().and_then(|r| r.since_tick())
    }
}
