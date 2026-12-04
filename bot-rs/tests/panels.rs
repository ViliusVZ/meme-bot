//! Port of `bot/test/panels.test.ts` (verification.md §7 test 7): two syncs of one card run one
//! after the other (an older state never lands on a newer one); syncs of two cards run side by side.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use app::clock::Clock;
use app::panels::{Panels, Render};
use app::testing::{ClockMode, Harness, Options, Stub};
use laravel::db;
use serde_json::json;

#[test]
fn panels() {
    let options = Options { tables: vec!["panels"], discord: Some(Stub { first_id: 100, ..Stub::default() }), clock: ClockMode::At("2026-11-06T15:00:00Z"), ..Options::default() };
    Harness::run("panels.test.json", options, async |h| {
        h.scenario("two syncs of one card run one after the other; syncs of two cards run together", async |s| {
            let t = s.service::<Clock>().await.now_sec();
            db::query!(
                "INSERT INTO panels (message_id, card, user_id, token, tapped_at) VALUES ('m1', 'gn:2026-11-06', 'a', 'ta', {t}), ('m2', 'poll:7', 'b', 'tb', {t})"
            )
            .insert()
            .await?;
            let log = Arc::new(Mutex::new(Vec::<String>::new()));
            let render = |name: &'static str| -> Render {
                let log = log.clone();
                Arc::new(move |user: String, _notice: Option<String>| {
                    let log = log.clone();
                    Box::pin(async move {
                        log.lock().unwrap().push(format!("{name} start {user}"));
                        tokio::time::sleep(Duration::from_millis(60)).await;
                        log.lock().unwrap().push(format!("{name} end {user}"));
                        Ok(json!({ "flags": 1 << 15, "components": [{ "type": 10, "content": name }] }))
                    })
                })
            };
            // (the database is across a tunnel here: open the connections the three syncs use first,
            // so a new connection's handshake doesn't hold one of them back)
            let warm = || db::query!("SELECT pg_sleep(0.05)").statement();
            let (w1, w2, w3) = tokio::join!(warm(), warm(), warm());
            w1.and(w2).and(w3)?;
            let panels = s.service::<Panels>().await;
            let (r1, r2, r3) = tokio::join!(
                panels.sync("gn:2026-11-06", render("card-1"), None),
                panels.sync("gn:2026-11-06", render("card-2"), None),
                panels.sync("poll:7", render("poll"), None)
            );
            r1.and(r2).and(r3).map_err(|e| laravel::Error::msg(e.detail().to_owned()))?;
            let log = log.lock().unwrap().clone();
            let at = |x: &str| log.iter().position(|l| l == x).unwrap();
            // the card's two syncs never overlap, and the first one's state is the first to land
            assert!(at("card-1 end a") < at("card-2 start a"), "{log:?}");
            let edits: Vec<_> = s.calls().into_iter().filter(|c| c.method == "PATCH" && c.path.contains("/webhooks/app/ta/")).collect();
            let contents: Vec<_> = edits.iter().map(|c| c.body.as_ref().unwrap()["components"][0]["content"].clone()).collect();
            assert_eq!(contents, vec![json!("card-1"), json!("card-2")]);
            // the poll's sync ran alongside the card's first one
            assert!(at("poll start b") < at("card-1 end a"), "{log:?}");
            Ok(())
        })
        .await;
    });
}
