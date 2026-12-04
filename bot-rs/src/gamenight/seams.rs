//! Where WP6 plugs into game night. Game night calls these at the points Node does; until WP6
//! lands they do nothing, which is what the night does without them (no ghost calls, no showing-up
//! starts). WP6 implements [`NightHooks`] and registers it in the ports.
//!
//! The seams, by Node function:
//! - `startCalls` (📞 ghost calls when a night is called off): [`NightHooks::start_calls`], from
//!   `call_night_off`.
//! - `earlyBirds` / `showedUp` (🎧 everyone's here: the night starts): [`NightHooks::early_birds`],
//!   from the minute's upkeep; live.ts's `early` hook is WP6's too.
//! - `calledIn`, `comingGone`, `strikeOutLines`, `strikeRoast`, `callGhosts`, `answerCall`,
//!   `lateYes`, `lateNo`, `testCall`: WP6's own jobs and taps; game night's `coming`, `comingat`,
//!   `nottonight`, `hangout` taps (ported here) read and write the same `gn:*` settings they use.

use async_trait::async_trait;

use super::time::Who;
use super::{GameNight, Night, Result};

/// WP6's half of a night.
#[async_trait]
pub trait NightHooks: Send + Sync {
    /// 📞 A night was just called off with these culprits: ring whoever sank it (`startCalls`).
    async fn start_calls(&self, _gn: &GameNight, _n: &Night, _who: &Who) -> Result<()> {
        Ok(())
    }

    /// ⚔️ Everyone's here early (the minute's look, from Presence): the night it started, if any
    /// (`earlyBirds`).
    async fn early_birds(&self, _gn: &GameNight) -> Result<Option<String>> {
        Ok(None)
    }

    /// 📞 Her answer to a call (`gn:<day>:call:<yes|no>`): what the call becomes (`answerCall`);
    /// `None` until WP6 lands (the tap answers as an older button).
    async fn answer_call(&self, _gn: &GameNight, _day: &str, _user: &str, _yes: bool) -> Result<Option<String>> {
        Ok(None)
    }
}

/// Nothing yet: WP6 fills these in.
pub struct NoHooks;

impl NightHooks for NoHooks {}
