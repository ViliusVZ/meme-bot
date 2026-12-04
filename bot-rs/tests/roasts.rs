//! Port of `bot/test/roasts.test.ts`: the roast shuffle-bag across cycles: a new cycle never opens
//! with the line the chat saw last, so no line ever shows up twice in a row.

use std::collections::HashSet;

use app::roasts::Roasts;
use app::testing::{Harness, Options};

#[test]
fn roasts() {
    let options = Options { tables: vec!["roast_bags"], ..Options::default() };
    Harness::run("roasts.test.json", options, async |h| {
        h.scenario("across cycles, no line comes twice in a row", async |s| {
            let roasts = s.service::<Roasts>().await;
            let lines = vec!["x".to_owned(), "y".to_owned()];
            let mut drawn = Vec::new();
            for _ in 0..20 {
                drawn.push(roasts.draw("test-family", &lines, &lines).await?);
            }
            for w in drawn.windows(2) {
                assert_ne!(w[0], w[1]);
            }
            assert_eq!(drawn.iter().cloned().collect::<HashSet<_>>(), lines.into_iter().collect());
            Ok(())
        })
        .await;
    });
}
