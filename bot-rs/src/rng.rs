//! The one random source of PLAN rule 4. It is the Node test harness's generator exactly
//! (`bot/test/recorder.ts` `seeded`: mulberry32, seeded with the first 8 hex digits of the sha1 of
//! the test's name), so every shuffle and pick in a ported scenario replays the Node sequence.
//!
//! The Node bot reads randomness only through `Random.next` (a double in [0, 1)): `roasts.ts`
//! `shuffled` and `botvoice.ts` (the Gemini voice pick, the early-bird wait). Port those calls as
//! [`Rng::next`] and [`Rng::shuffled`], in the same order, and the recordings need no exceptions.
//!
//! In production the seed comes from the system time and the process id; nothing relies on it.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use sha1::{Digest, Sha1};

/// A seeded generator. Clones share one sequence (one `Random` service per app, as in Node).
#[derive(Clone, Debug)]
pub struct Rng {
    state: Arc<AtomicU32>,
}

impl Rng {
    /// The generator for `seed` (mulberry32).
    #[must_use]
    pub fn seeded(seed: u32) -> Self {
        Self { state: Arc::new(AtomicU32::new(seed)) }
    }

    /// The generator a Node test named `name` gets (`seeded(seedOf(name))`).
    #[must_use]
    pub fn for_test(name: &str) -> Self {
        Self::seeded(seed_of(name))
    }

    /// A generator for production, seeded from the system time and the process (entropy only:
    /// the one read of the system clock outside `clock.rs`, and never used as "now").
    #[must_use]
    pub fn live() -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos() ^ (d.as_secs() as u32));
        Self::seeded(nanos ^ std::process::id().rotate_left(16))
    }

    /// The next double in [0, 1) (`Random.next`).
    pub fn next(&self) -> f64 {
        let a = self
            .state
            .fetch_add(0x6d2b_79f5, Ordering::Relaxed)
            .wrapping_add(0x6d2b_79f5);
        let mut t = a;
        t = (t ^ (t >> 15)).wrapping_mul(t | 1);
        t ^= t.wrapping_add((t ^ (t >> 7)).wrapping_mul(t | 61));
        f64::from(t ^ (t >> 14)) / 4_294_967_296.0
    }

    /// `roasts.ts` `shuffled`: Fisher–Yates from the end, `j = floor(next() * (i + 1))`.
    #[must_use]
    pub fn shuffled<T: Clone>(&self, items: &[T]) -> Vec<T> {
        let mut out = items.to_vec();
        for i in (1..out.len()).rev() {
            let j = (self.next() * (i as f64 + 1.0)).floor() as usize;
            out.swap(i, j);
        }
        out
    }

    /// `Math.floor(next() * len)`: one item of a non-empty list.
    pub fn pick<'a, T>(&self, items: &'a [T]) -> &'a T {
        &items[(self.next() * items.len() as f64).floor() as usize]
    }
}

/// `seedOf`: the first 8 hex digits of sha1(name) as a number.
#[must_use]
pub fn seed_of(name: &str) -> u32 {
    let digest = Sha1::digest(name.as_bytes());
    u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Values printed by Node's `seeded` and `seedOf`.
    #[test]
    fn the_node_sequence() {
        let one = Rng::seeded(1);
        assert_eq!(one.next(), 0.627_073_940_588_161_3);
        assert_eq!(one.next(), 0.002_735_721_180_215_478);
        assert_eq!(seed_of("x"), 0x11f6_ad8e);
        let named = Rng::for_test("alerts: one sent, the same problem again held back as a repeat");
        assert_eq!(
            [named.next(), named.next(), named.next()],
            [0.066_398_295_806_720_85, 0.792_778_912_233_188_7, 0.765_865_733_614_191_4]
        );
    }
}
