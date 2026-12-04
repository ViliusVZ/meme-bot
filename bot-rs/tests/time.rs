//! Port of `bot/test/time.test.ts`: the local-time arithmetic (localtime.ts). The scenarios about
//! game-night times (`timeOptionsFor`, `parseTimeFor`, `fit`) belong to WP5; `Nights.isOver` is
//! WP4's (nights.rs).

use app::localtime::{LocalTime, local_at, wall_to_unix_in, weekday_of};
use app::nights::Nights;
use app::testing::{ClockMode, Harness, Options};

const ZONE: &str = "Europe/Vilnius";

fn sec(iso: &str) -> i64 {
    app::clock::parse_ms(iso) / 1000
}

fn local(iso: &str) -> app::localtime::Local {
    local_at(ZONE, app::clock::parse_ms(iso))
}

const GAMENIGHT: &str = "WP5: gamenight.ts (timeOptionsFor, parseTimeFor, fit)";

#[test]
fn time() {
    let options = Options { db: false, clock: ClockMode::Test, env: vec![("TIMEZONE", ZONE), ("PLAYERS", "a,b,c")], ..Options::default() };
    Harness::run("time.test.json", options, async |h| {
        h.scenario("winter offset is UTC+2", async |_| {
            assert_eq!(wall_to_unix_in(ZONE, 2026, 11, 3, 17, 0), sec("2026-11-03T15:00:00Z"));
            Ok(())
        })
        .await;
        h.scenario("summer offset is UTC+3", async |_| {
            assert_eq!(wall_to_unix_in(ZONE, 2026, 7, 1, 17, 0), sec("2026-07-01T14:00:00Z"));
            Ok(())
        })
        .await;
        h.scenario("DST start day (29 Mar 2026), evening", async |_| {
            assert_eq!(wall_to_unix_in(ZONE, 2026, 3, 29, 20, 0), sec("2026-03-29T17:00:00Z"));
            Ok(())
        })
        .await;
        h.scenario("DST end day (25 Oct 2026), evening", async |_| {
            assert_eq!(wall_to_unix_in(ZONE, 2026, 10, 25, 20, 0), sec("2026-10-25T18:00:00Z"));
            Ok(())
        })
        .await;
        h.scenario("local day/hour across DST", async |s| {
            assert_eq!(local("2026-03-29T14:00:00Z").hour, 17); // already summer time
            assert_eq!(local("2026-10-25T15:00:00Z").hour, 17); // back to winter time
            assert_eq!(local("2026-11-03T22:30:00Z").day, "2026-11-04"); // 00:30 local
            // and the service, on the scenario's clock
            s.set_time("2026-11-03T22:30:00Z").await;
            let lt = s.service::<LocalTime>().await;
            assert_eq!((lt.now().day.as_str(), lt.now().hm.as_str()), ("2026-11-04", "00:30"));
            assert_eq!(lt.at(sec("2026-07-01T14:00:00Z")).hm, "17:00");
            assert_eq!(lt.wall_to_unix(2026, 11, 3, 17, 0), sec("2026-11-03T15:00:00Z"));
            assert_eq!((lt.poll_hour("2026-11-06"), lt.poll_hour("2026-11-07")), (17.0, 14.0));
            Ok(())
        })
        .await;
        for name in [
            "time stage at 14:00 → afternoon presets",
            "time stage at 17:00 → evening presets",
            "time stage at 17:20 → starts at 18:30",
            "passed presets disappear",
            "too few left → regenerated from now",
            "custom votes are offered as buttons",
            "late night → after-midnight presets",
            "parse 20:30 / 2030 / 20.30 / 20h30 / 20",
            "parse rejects nonsense and past",
            "parse 01:00 late at night means after midnight",
            "parse respects summer time",
            "planned day → that day's 16:00-21:00",
            "custom time on a planned day",
        ] {
            h.not_ported(name, GAMENIGHT);
        }
        h.scenario("weekday names", async |_| {
            assert_eq!(weekday_of("2026-11-06"), "Friday");
            Ok(())
        })
        .await;
        for name in [
            "every voted time keeps a button, even with many custom picks",
            "no leave-by: start at the latest pick",
            "leave-by with room to play: fits, ends at the earliest leave-by",
            "exactly one hour together is enough",
            "under an hour together is a clash naming who and when",
            "leaving before the start is a clash",
            "the earliest leave-by is the one that matters",
            "several late starters are all named",
            "partial picks: not ready, but an early clash warning shows",
            "no picks yet: nothing to clash",
            "passed picks are bumped to `soonest`, and that can clash",
        ] {
            h.not_ported(name, GAMENIGHT);
        }
        h.scenario("ask/game cards close at midnight", async |s| {
            s.set_time("2026-11-03T22:05:00Z").await; // 00:05 local on the 4th
            let n = s.service::<Nights>().await;
            assert!(n.is_over("2026-11-03", "ask"));
            assert!(n.is_over("2026-11-03", "game"));
            Ok(())
        })
        .await;
        h.scenario("time cards stay open after midnight for 🌙 starts", async |s| {
            let n = s.service::<Nights>().await;
            s.set_time("2026-11-03T22:05:00Z").await; // 00:05 local
            assert!(!n.is_over("2026-11-03", "time"));
            s.set_time("2026-11-04T03:59:00Z").await; // 05:59 local
            assert!(!n.is_over("2026-11-03", "time"));
            s.set_time("2026-11-04T04:00:00Z").await; // 06:00 local
            assert!(n.is_over("2026-11-03", "time"));
            Ok(())
        })
        .await;
        h.scenario("today's and future cards are never over", async |s| {
            s.set_time("2026-11-03T21:59:00Z").await; // 23:59 local
            let n = s.service::<Nights>().await;
            assert!(!n.is_over("2026-11-03", "ask"));
            assert!(!n.is_over("2026-11-09", "time"));
            Ok(())
        })
        .await;
        h.not_ported("after-midnight custom time on DST-end night stays a wall-clock time", GAMENIGHT);
    });
}
