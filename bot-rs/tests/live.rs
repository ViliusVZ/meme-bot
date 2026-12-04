//! Port of `bot/test/live.test.ts`: live voice driven through presence as the gateway feeds it, on
//! the database. Both scenarios need the rooms and the voice stats (voice.rs `checkRooms` and
//! `leftRoom`, activity.rs `track`), which Live calls through `live::LiveHooks`; the loop itself
//! is tested in `live_clock.rs`.

use app::testing::{Harness, Options};

const WP4: &str = "WP4: rooms and voice stats (voice.rs, activity.rs) fill live::LiveHooks";

#[test]
fn live() {
    Harness::run("live.test.json", Options { db: false, ..Options::default() }, async |h| {
        h.not_ported("a room is wrapped up exactly 15 minutes after the last person leaves it", WP4);
        h.not_ported("a voice change that fails is reported, and the next one is still handled", WP4);
    });
}
