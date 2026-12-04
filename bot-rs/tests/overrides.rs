//! Port of `bot/test/overrides.test.ts`: stand-in players through an admin route (verification.md
//! §7 test 2): the players deep code sees are the stand-ins, and the real trio's rows are untouched.

use app::config::{OverrideChange, players, quiet, with_overrides};
use app::testing::{ClockMode, Harness, Options, Stub};
use laravel::db;
use laravel::testing::MakesHttpRequests;
use serde_json::json;

#[test]
fn overrides() {
    let options = Options { tables: vec!["voice_segments"], discord: Some(Stub { first_id: 100, ..Stub::default() }), clock: ClockMode::At("2026-11-06T15:00:00Z"), ..Options::default() };
    Harness::run("overrides.test.json", options, async |h| {
        h.scenario("an admin stats call with stand-ins tracks only the stand-ins, though the real players are in voice too", async |s| {
            let t = s.service::<app::clock::Clock>().await.now_sec();
            let body = json!({ "action": "stats", "players": "qa-1,qa-2", "track": { "qa-1": "room", "qa-2": "room", "a": "room", "b": "room" }, "t": t });
            let res = s.app.post("/admin/gamenight").header("authorization", "Bearer a").header("content-type", "application/json").body(body.to_string()).await;
            assert_eq!(res.json(), json!({ "tracked": true }), "{}", res.text());
            let mut rows = db::query!("SELECT user_id FROM voice_segments").select_as::<String>().await?;
            rows.sort();
            assert_eq!(rows, ["qa-1", "qa-2"]);
            Ok(())
        })
        .await;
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
