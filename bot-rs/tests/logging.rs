//! Port of `bot/test/logging.test.ts`: one line per entry, the phrases the owner greps for whole,
//! annotations as key=value, secrets redacted (plan 05, architecture §14).
//!
//! Checked on the harness's capture (`h.logs`), which keeps each event as the `level=… message=…
//! key=value` line Node's logger wrote. The container itself logs through the framework's
//! formatter (`2026-…Z  INFO target: message key=value`): the same phrase whole on one line with its
//! fields as key=value, in a different frame (PARITY.md, SWITCH.md).

use app::config::Secret;
use app::testing::{Harness, Options};

#[test]
fn logging() {
    Harness::run("logging.test.json", Options { db: false, ..Options::default() }, async |h| {
        h.scenario("one line per entry, logfmt, phrases whole, secrets redacted", async |s| {
            tracing::info!("leader: took over");
            tracing::info!(what = "gn:2026-11-11:yes", who = "vithis", "interaction 412 ms");
            tracing::info!("token {:?}", Secret::new("discord-secret-token"));
            // below Info is not kept: Node logs from Info up (Effect's default minimum)
            tracing::debug!("reddit refused something");
            let lines = s.logs();
            assert_eq!(lines.len(), 3, "{lines:?}");
            assert!(lines[0].starts_with("level=INFO ") && lines[0].contains(r#"message="leader: took over""#), "{}", lines[0]);
            assert!(lines[1].contains(r#"message="interaction 412 ms""#), "{}", lines[1]);
            assert!(lines[1].contains("what=gn:2026-11-11:yes who=vithis"), "{}", lines[1]);
            assert!(!lines.join("\n").contains("discord-secret-token"));
            assert!(lines.iter().all(|l| !l.contains('\n')));
            Ok(())
        })
        .await;
    });
}
