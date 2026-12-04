//! Port of `bot/test/time.test.ts`: the local-time arithmetic (localtime.ts) and game night's times
//! (`timeOptionsFor`, `parseTimeFor`, `fit`, WP5); `Nights.isOver` is WP4's (nights.rs).

use app::gamenight::time::{Conflict, Votes, When};
use app::gamenight::{Night, fit, parse_time_for, time_options_for};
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

fn w(iso: &str) -> When {
    When { zone: ZONE.into(), now: sec(iso) }
}

fn hm(t: i64) -> String {
    local_at(ZONE, t * 1000).hm
}

/// `presets(stageIso, nowIso, votes)`: the time options, as local "HH:MM".
fn presets(stage_iso: &str, now_iso: &str, votes: &[(&str, &str)]) -> Vec<String> {
    let w = w(now_iso);
    let n = Night { day: local_at(ZONE, w.now * 1000).day, stage_at: Some(sec(stage_iso)), ..Night::default() };
    time_options_for(&w, &n, &Votes::from_pairs(votes)).into_iter().map(hm).collect()
}

/// `parse(input, nowIso)`: "HH:MM" or the message.
fn parse(input: &str, now_iso: &str) -> String {
    parse_time_for(&w(now_iso), input, None).map_or_else(|e| e, hm)
}

/// Hours as unix strings (`T`).
fn t(h: f64) -> String {
    (sec("2026-11-03T00:00:00Z") + (h * 3600.0) as i64).to_string()
}

fn tn(h: f64) -> i64 {
    sec("2026-11-03T00:00:00Z") + (h * 3600.0) as i64
}

fn votes(pairs: &[(&str, String)]) -> Votes {
    Votes(pairs.iter().map(|(u, v)| ((*u).to_owned(), v.clone())).collect())
}

fn ps() -> Vec<String> {
    ["a", "b", "c"].map(String::from).to_vec()
}

fn fit_at(starts: &[(&str, String)], untils: &[(&str, String)]) -> app::gamenight::Fit {
    fit(&ps(), &votes(starts), &votes(untils), 0)
}

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| (*x).to_owned()).collect()
}

fn utc16(t: i64) -> String {
    app::clock::iso(t * 1000)[..16].to_owned()
}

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
        h.scenario("time stage at 14:00 → afternoon presets", async |_| {
            assert_eq!(presets("2026-11-03T12:00:00Z", "2026-11-03T12:00:00Z", &[]), s(&["15:00", "15:30", "16:00", "17:00", "18:00"]));
            Ok(())
        })
        .await;
        h.scenario("time stage at 17:00 → evening presets", async |_| {
            assert_eq!(presets("2026-11-03T15:00:00Z", "2026-11-03T15:00:00Z", &[]), s(&["18:00", "18:30", "19:00", "20:00", "21:00"]));
            Ok(())
        })
        .await;
        h.scenario("time stage at 17:20 → starts at 18:30", async |_| {
            assert_eq!(presets("2026-11-03T15:20:00Z", "2026-11-03T15:20:00Z", &[])[0], "18:30");
            Ok(())
        })
        .await;
        h.scenario("passed presets disappear", async |_| {
            assert_eq!(presets("2026-11-03T15:00:00Z", "2026-11-03T16:40:00Z", &[]), s(&["19:00", "20:00", "21:00"]));
            Ok(())
        })
        .await;
        h.scenario("too few left → regenerated from now", async |_| {
            assert_eq!(presets("2026-11-03T12:00:00Z", "2026-11-03T15:10:00Z", &[]), s(&["18:00", "18:30", "19:00", "20:00", "21:00"]));
            Ok(())
        })
        .await;
        h.scenario("custom votes are offered as buttons", async |_| {
            let custom = sec("2026-11-03T18:15:00Z").to_string();
            assert_eq!(
                presets("2026-11-03T15:00:00Z", "2026-11-03T15:00:00Z", &[("a", &custom)]),
                s(&["18:00", "18:30", "19:00", "20:00", "20:15", "21:00"])
            );
            Ok(())
        })
        .await;
        h.scenario("late night → after-midnight presets", async |_| {
            assert_eq!(presets("2026-11-03T21:00:00Z", "2026-11-03T21:00:00Z", &[]), s(&["00:00", "00:30", "01:00", "02:00", "03:00"]));
            Ok(())
        })
        .await;
        h.scenario("parse 20:30 / 2030 / 20.30 / 20h30 / 20", async |_| {
            for input in ["20:30", "2030", "20.30", "20h30", " 20 : 30 "] {
                assert_eq!(parse(input, "2026-11-03T15:00:00Z"), "20:30", "{input}");
            }
            assert_eq!(parse("20", "2026-11-03T15:00:00Z"), "20:00");
            Ok(())
        })
        .await;
        h.scenario("parse rejects nonsense and past", async |_| {
            assert!(parse("25:00", "2026-11-03T15:00:00Z").contains("Couldn't read"));
            assert!(parse("abc", "2026-11-03T15:00:00Z").contains("Couldn't read"));
            assert!(parse("10:00", "2026-11-03T15:00:00Z").contains("already passed"));
            Ok(())
        })
        .await;
        h.scenario("parse 01:00 late at night means after midnight", async |_| {
            // 23:30 local
            assert_eq!(parse_time_for(&w("2026-11-03T21:30:00Z"), "01:00", None), Ok(sec("2026-11-03T23:00:00Z")));
            Ok(())
        })
        .await;
        h.scenario("parse respects summer time", async |_| {
            assert_eq!(parse_time_for(&w("2026-07-01T10:00:00Z"), "20:00", None), Ok(sec("2026-07-01T17:00:00Z")));
            Ok(())
        })
        .await;
        h.scenario("planned day → that day's 16:00-21:00", async |_| {
            let w = w("2026-11-03T10:00:00Z");
            let n = Night { day: "2026-11-06".into(), stage_at: Some(w.now), ..Night::default() };
            assert_eq!(
                time_options_for(&w, &n, &Votes::default()).into_iter().map(utc16).collect::<Vec<_>>(),
                s(&["2026-11-06T14:00", "2026-11-06T15:00", "2026-11-06T16:00", "2026-11-06T17:00", "2026-11-06T18:00", "2026-11-06T19:00"])
            );
            Ok(())
        })
        .await;
        h.scenario("custom time on a planned day", async |_| {
            // 22:00 today: 19:30 has passed today but not on Friday
            let w = w("2026-11-03T20:00:00Z");
            assert_eq!(parse_time_for(&w, "19:30", Some("2026-11-06")), Ok(sec("2026-11-06T17:30:00Z")));
            assert_eq!(parse_time_for(&w, "01:00", Some("2026-11-06")), Ok(sec("2026-11-06T23:00:00Z")));
            Ok(())
        })
        .await;
        h.scenario("weekday names", async |_| {
            assert_eq!(weekday_of("2026-11-06"), "Friday");
            Ok(())
        })
        .await;
        h.scenario("every voted time keeps a button, even with many custom picks", async |_| {
            let w = w("2026-11-03T10:00:00Z");
            let fri = |h: i64, m: i64| sec(&format!("2026-11-06T{:02}:{m:02}:00Z", h - 2)).to_string();
            // 3 customs + 6 presets = 9
            let picks = [("a", fri(16, 45)), ("b", fri(20, 15)), ("c", fri(22, 30))];
            let n = Night { day: "2026-11-06".into(), stage_at: Some(w.now), ..Night::default() };
            let opts: Vec<String> = time_options_for(&w, &n, &votes(&picks)).iter().map(ToString::to_string).collect();
            assert!(opts.len() <= 8, "at most 8 buttons, got {}", opts.len());
            for (_, v) in &picks {
                assert!(opts.contains(v), "voted {v} missing");
            }
            Ok(())
        })
        .await;
        // ---- 🏁 leave-by: does everyone get at least an hour together?
        h.scenario("no leave-by: start at the latest pick", async |_| {
            let f = fit_at(&[("a", t(17.0)), ("b", t(18.0)), ("c", t(20.0))], &[]);
            assert_eq!((f.ready, f.start, f.end, f.conflict), (true, Some(tn(20.0)), None, None));
            Ok(())
        })
        .await;
        h.scenario("leave-by with room to play: fits, ends at the earliest leave-by", async |_| {
            let f = fit_at(&[("a", t(17.0)), ("b", t(18.0)), ("c", t(19.0))], &[("a", t(22.0)), ("b", t(23.0))]);
            assert_eq!((f.ready, f.start, f.end, f.conflict), (true, Some(tn(19.0)), Some(tn(22.0)), None));
            Ok(())
        })
        .await;
        h.scenario("exactly one hour together is enough", async |_| {
            assert_eq!(fit_at(&[("a", t(17.0)), ("b", t(18.0)), ("c", t(20.0))], &[("a", t(21.0))]).conflict, None);
            Ok(())
        })
        .await;
        h.scenario("under an hour together is a clash naming who and when", async |_| {
            let f = fit_at(&[("a", t(17.0)), ("b", t(18.0)), ("c", t(20.0))], &[("a", t(20.5))]);
            assert_eq!(f.conflict, Some(Conflict { leaver: "a".into(), leave_by: tn(20.5), late: s(&["c"]), late_from: tn(20.0), bumped: false }));
            Ok(())
        })
        .await;
        h.scenario("leaving before the start is a clash", async |_| {
            assert!(fit_at(&[("a", t(17.0)), ("b", t(18.0)), ("c", t(20.0))], &[("a", t(19.0))]).conflict.is_some());
            Ok(())
        })
        .await;
        h.scenario("the earliest leave-by is the one that matters", async |_| {
            let f = fit_at(&[("a", t(17.0)), ("b", t(17.0)), ("c", t(18.0))], &[("a", t(23.0)), ("b", t(18.5))]);
            let c = f.conflict.unwrap_or_else(|| panic!("a clash"));
            assert_eq!((c.leaver.as_str(), c.late), ("b", s(&["c"])));
            Ok(())
        })
        .await;
        h.scenario("several late starters are all named", async |_| {
            let f = fit_at(&[("a", t(17.0)), ("b", t(20.0)), ("c", t(20.0))], &[("a", t(20.0))]);
            assert_eq!(f.conflict.map(|c| c.late), Some(s(&["b", "c"])));
            Ok(())
        })
        .await;
        h.scenario("partial picks: not ready, but an early clash warning shows", async |_| {
            let f = fit_at(&[("a", t(20.0))], &[("b", t(20.5))]);
            assert!(!f.ready);
            assert_eq!(f.conflict.map(|c| c.leaver), Some("b".into()));
            Ok(())
        })
        .await;
        h.scenario("no picks yet: nothing to clash", async |_| {
            let f = fit_at(&[], &[("a", t(19.0))]);
            assert_eq!((f.ready, f.start, f.end, f.conflict), (false, None, Some(tn(19.0)), None));
            Ok(())
        })
        .await;
        h.scenario("passed picks are bumped to `soonest`, and that can clash", async |_| {
            let f = fit(&ps(), &votes(&[("a", t(17.0)), ("b", t(17.0)), ("c", t(17.0))]), &votes(&[("a", t(18.5))]), tn(18.0));
            assert_eq!(f.start, Some(tn(18.0)));
            assert!(f.conflict.is_some_and(|c| c.bumped));
            Ok(())
        })
        .await;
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
        h.scenario("after-midnight custom time on DST-end night stays a wall-clock time", async |_| {
            // Sat 22:00 local, the night clocks go back
            let at = parse_time_for(&w("2026-10-24T19:00:00Z"), "01:30", Some("2026-10-24")).unwrap_or(0);
            assert_eq!(hm(at), "01:30");
            Ok(())
        })
        .await;
    });
}
