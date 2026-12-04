//! Port of `bot/test/hub.test.ts`: the HQ panel, /help and the 🕹️ game list manager.

use app::hub::Hub;
use app::testing::{Harness, Options};
use laravel::db;
use serde_json::Value;

#[test]
fn hub() {
    let options = Options { tables: vec!["games"], ..Options::default() };
    Harness::run("hub.test.json", options, async |h| {
        h.scenario("🕹️ the game list shows every game; the remove menu offers the least played first", async |s| {
            for i in 0..30i32 {
                let name = format!("Game {i:02}");
                db::query!("INSERT INTO games (name, emoji, added_at, plays) VALUES ({name}, '🎮', '2026-11-03', {i})").insert().await?;
            }
            let m = s.service::<Hub>().await.games_manager(None).await?;
            let parts = m["components"][0]["components"].as_array().unwrap();
            let list = parts[1]["content"].as_str().unwrap();
            for i in 0..30 {
                assert!(list.contains(&format!("**Game {i:02}**")), "{list}");
            }
            let menu = parts.iter().find(|p| p["type"] == 1 && p["components"][0]["options"].is_array()).unwrap()["components"][0]["options"].as_array().unwrap();
            assert_eq!(menu.len(), 25);
            assert_eq!(menu[0]["label"], "Game 00");
            assert_eq!(menu[24]["label"], "Game 24");
            Ok(())
        })
        .await;

        h.scenario("/help and the HQ panel point at the right channels", async |s| {
            let hub = s.service::<Hub>().await;
            let c = s.config().clone();
            let help = hub.help_message();
            let panel = hub.hub_panel().await?;
            for m in [&help, &panel] {
                let all = m.to_string();
                assert!(all.contains(&format!("### 🎮 Game night · <#{}>", c.game_channel_id)));
                assert!(all.contains(&format!("### 🔊 Voice · <#{}>", c.lobby_channel_id)));
                assert!(all.contains(&format!("### 😂 Memes · <#{}>", c.channel_id)));
            }
            let flags = |m: &Value| m["flags"].as_u64().unwrap();
            assert_ne!(flags(&help) & (1 << 6), 0); // /help is private
            assert_eq!(flags(&panel) & (1 << 6), 0); // the panel is for everyone
            Ok(())
        })
        .await;
    });
}
