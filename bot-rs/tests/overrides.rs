//! Port of `bot/test/overrides.test.ts`: stand-in players through an admin route (verification.md
//! §7 test 2). The Node scenario drives the admin "stats" action, which is WP4's.

use app::config::{OverrideChange, players, quiet, with_overrides};
use app::testing::{ClockMode, Harness, Options, Stub};

#[test]
fn overrides() {
    let options = Options { tables: vec!["voice_segments"], discord: Some(Stub { first_id: 100, ..Stub::default() }), clock: ClockMode::At("2026-11-06T15:00:00Z"), ..Options::default() };
    Harness::run("overrides.test.json", options, async |h| {
        h.not_ported(
            "an admin stats call with stand-ins tracks only the stand-ins, though the real players are in voice too",
            "WP4: the admin \"stats\" action (activity.rs)",
        );
    });
}

/// Not a Node scenario: an admin call's quiet mode and stand-ins reach the work it starts through
/// `config::spawn` and `Background::run` (Effect's forked fibers inherited them; a plain
/// `laravel::task::spawn` doesn't, which is why the bot never uses one for such work).
#[test]
fn quiet_and_stand_ins_reach_spawned_work() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let app = app::testing::configure().create();
    rt.block_on(app.scope(async || {
        let config = app::testing::config_from_env(&app::testing::test_env(None, &[]));
        let change = OverrideChange { quiet: Some(true), players: Some(vec!["qa-1".into()]) };
        let (inside, spawned, plain) = with_overrides(change, async {
            let c = config.clone();
            let spawned = app::config::spawn(async move { (quiet(), players(&c)) }).await.unwrap();
            let plain = laravel::task::spawn(async { quiet() }).await.unwrap();
            ((quiet(), players(&config)), spawned, plain)
        })
        .await;
        assert_eq!(inside, (true, vec!["qa-1".to_owned()]));
        assert_eq!(spawned, inside);
        assert!(!plain);
        assert!(!quiet());
    }));
}
