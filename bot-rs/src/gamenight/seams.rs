//! Where WP6 plugs into game night. Game night calls these at the points Node does; [`NoHooks`]
//! does nothing (no ghost calls, no showing-up starts), [`Wp6`] is the real thing.
//!
//! The seams, by Node function:
//! - `startCalls` (📞 ghost calls when a night is called off): [`NightHooks::start_calls`], from
//!   `call_night_off`.
//! - `earlyBirds` / `showedUp` (🎧 everyone's here: the night starts): [`NightHooks::early_birds`],
//!   from the minute's upkeep; live's `early` calls [`GameNight::early_birds`] directly.
//! - `answerCall` (her tap on a call): [`NightHooks::answer_call`]; `callGhosts` (the `calls` job):
//!   [`NightHooks::calls`]; `testCall` (the admin action): [`NightHooks::test_call`].
//! - `calledIn`, `comingGone`, `strikeOutLines`, `strikeRoast` are game night's own
//!   ([`super::showing`]); the `coming`, `comingat`, `nottonight`, `hangout` taps (WP5) read and
//!   write the same `gn:*` settings.

use async_trait::async_trait;
use serde_json::{Map, Value};

use super::calls::{AfterAnswer, Rounds};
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

    /// 📞 Her answer to a call (`gn:<day>:call:<yes|no>`): what the call becomes (`answerCall`), and
    /// the work left for after the reply; `None`: the tap answers as an older button.
    async fn answer_call(&self, _gn: &GameNight, _day: &str, _user: &str, _yes: bool) -> Result<Option<(String, Option<AfterAnswer>)>> {
        Ok(None)
    }

    /// ⏱️ The `calls` job (`callGhosts`).
    async fn calls(&self, _gn: &GameNight) -> Result<Map<String, Value>> {
        Ok(Map::new())
    }

    /// 🧪 `/admin/gamenight ghostcall` (`testCall`).
    async fn test_call(&self, _gn: &GameNight, _user: &str, _channel: Option<&str>) -> Result<Value> {
        Ok(Value::Null)
    }
}

/// Nothing: no calls, no showing-up starts.
pub struct NoHooks;

impl NightHooks for NoHooks {}

/// WP6: showing up, and the ghost calls (with this copy's running rounds).
#[derive(Default)]
pub struct Wp6 {
    rounds: Rounds,
}

#[async_trait]
impl NightHooks for Wp6 {
    async fn start_calls(&self, gn: &GameNight, n: &Night, who: &Who) -> Result<()> {
        gn.start_calls(n, who).await
    }

    async fn early_birds(&self, gn: &GameNight) -> Result<Option<String>> {
        Ok(gn.early_birds(None, None).await?.started)
    }

    async fn answer_call(&self, gn: &GameNight, day: &str, user: &str, yes: bool) -> Result<Option<(String, Option<AfterAnswer>)>> {
        Ok(Some(gn.answer_call(day, user, yes).await?))
    }

    async fn calls(&self, gn: &GameNight) -> Result<Map<String, Value>> {
        gn.call_ghosts(&self.rounds).await
    }

    async fn test_call(&self, gn: &GameNight, user: &str, channel: Option<&str>) -> Result<Value> {
        gn.test_call(user, channel).await
    }
}
