//! Port of `lifecycle.ts`: where this copy stands, leading or not, shutting down or not. /health
//! reads both; the server's watchdog and Caddy act on them.

use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Default)]
pub struct Lifecycle {
    leader: AtomicBool,
    shutting_down: AtomicBool,
}

impl Lifecycle {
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
}
