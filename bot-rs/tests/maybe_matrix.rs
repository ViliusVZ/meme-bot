//! Port of `bot/test/maybe-matrix.test.ts` (WP5). 🤔 The whole "are we playing?" matrix: every
//! combination of answers in every round, plus every change of mind during each hold, checked
//! against a model of the rules (not the code):
//!   round 1: 3 h to answer · everyone answered, nobody said no, someone said maybe → on hold 2 h
//!   round 2: the maybes are cleared and get 1 h · another maybe → on hold 1 h more
//!   round 3: final call, ✅ or ✖️ only, 1 h · a no always wins · no answer by a deadline = ghost
//! Real Postgres, Discord stubbed, the clock moved by hand. Friday 2026-11-06, 17:00 Vilnius.

use std::collections::BTreeMap;
use std::sync::Arc;

use app::gamenight::{Night, Outcome, Pending};
use app::interactions::Interactions;
use app::testing::{Call, ClockMode, Harness, Options, Scenario, Stub};
use laravel::db;
use serde_json::{Value, json};

mod gamenight_support;

use gamenight_support::{gn, posts};

type Answer = Option<&'static str>;
/// Each player's answer, in `P`'s order.
type Votes = [Answer; 3];

const P: [&str; 3] = ["a", "b", "c"];
const DAY: &str = "2026-11-06";
const OPTS: [Answer; 4] = [Some("yes"), Some("maybe"), Some("no"), None];
const WINDOW: [i64; 4] = [0, 3 * 3600, 3600, 3600];
const HOLD: [i64; 3] = [0, 2 * 3600, 3600];

/// Vilnius wall clock (EET) on the day.
fn t(hm: &str) -> i64 {
    app::clock::parse_ms(&format!("{DAY}T{hm}:00+02:00")) / 1000
}

/// When each round opens on the paths below.
fn opens(round: usize) -> i64 {
    [0, t("17:00"), t("19:00"), t("20:00")][round]
}

async fn set_now(s: &Scenario, sec: i64) {
    s.set_time(&app::clock::iso(sec * 1000)).await;
}

async fn act(s: &Scenario, p: &str, a: &str, later: Arc<Pending>) -> laravel::Result<Outcome> {
    Ok(gn(s).await.act(DAY, p, a, None, later).await?)
}

/// A tap, its slow work waited for.
async fn answer(s: &Scenario, p: &str, a: &str) -> laravel::Result<Outcome> {
    gamenight_support::act_on(s, DAY, p, a, None).await
}

async fn night() -> laravel::Result<Night> {
    gamenight_support::night(DAY).await
}

async fn render(s: &Scenario, viewer: Option<&str>) -> laravel::Result<Value> {
    Ok(gn(s).await.render_card(DAY, viewer, None).await?)
}

async fn maintain(s: &Scenario) -> laravel::Result<()> {
    no_failure(&gn(s).await.maintain().await?);
    Ok(())
}

/// The tick alerts and goes on when a night's upkeep fails; here that's a failure by name, not a
/// missing post three asserts later (fix round 2: the one flake of this test was such a miss).
fn no_failure(done: &serde_json::Map<String, Value>) {
    assert!(!done.keys().any(|k| k.starts_with("failed")), "upkeep failed: {done:?}");
}

async fn start_night(s: &Scenario, by: Option<&str>, any_hour: bool) -> laravel::Result<()> {
    gn(s).await.start_night(by, any_hour, None).await?;
    Ok(())
}

fn text(m: &Value) -> String {
    m.to_string()
}

fn body(c: &Call) -> Value {
    c.body.clone().unwrap_or(Value::Null)
}

fn content(m: &Value) -> &str {
    m.get("content").and_then(Value::as_str).unwrap_or("")
}

fn users(m: &Value) -> Value {
    m["allowed_mentions"]["users"].clone()
}

/// The posts after the first `before`.
fn fresh(s: &Scenario, before: usize) -> Vec<Value> {
    posts(s).iter().skip(before).map(body).collect()
}

fn labels(m: &Value) -> Vec<String> {
    let rows = m["components"][0]["components"].as_array().cloned().unwrap_or_default();
    rows.iter()
        .filter(|r| r["type"] == json!(1))
        .flat_map(|r| r["components"].as_array().cloned().unwrap_or_default())
        .filter(|b| b["type"] == json!(2))
        .map(|b| b["label"].as_str().unwrap_or("").to_owned())
        .collect()
}

/// The one-tap card's answer row (19→20 Nov: the card answers in one tap; these are the yes/maybe/no).
fn ask_row(m: &Value) -> Vec<String> {
    labels(m).into_iter().filter(|l| ["Yes, any time", "Maybe", "No"].contains(&l.as_str())).collect()
}

const THREE: [&str; 3] = ["Yes, any time", "Maybe", "No"];
const TWO: [&str; 2] = ["Yes, any time", "No"];

fn mention(ps: &[&str]) -> String {
    ps.iter().map(|p| format!("<@{p}>")).collect::<Vec<_>>().join(" ")
}

/// Every non-empty group of players.
fn subsets() -> Vec<Vec<&'static str>> {
    (1..8).map(|m| P.iter().enumerate().filter(|(i, _)| m & (1 << i) != 0).map(|(_, p)| *p).collect()).collect()
}

fn combos(n: usize) -> Vec<Vec<Answer>> {
    if n == 0 {
        return vec![Vec::new()];
    }
    combos(n - 1).into_iter().flat_map(|c| OPTS.iter().map(move |o| [c.clone(), vec![*o]].concat())).collect()
}

fn idx(p: &str) -> usize {
    P.iter().position(|x| *x == p).unwrap_or(0)
}

fn show(v: &Votes) -> String {
    P.iter().zip(v).map(|(p, a)| format!("{p}:{}", a.unwrap_or("—"))).collect::<Vec<_>>().join(" ")
}

fn votes(ps: &[&str], as_: &[Answer]) -> Votes {
    let mut v = [None; 3];
    for (p, a) in ps.iter().zip(as_) {
        v[idx(p)] = *a;
    }
    v
}

/// `{ ...base, ...votes(ps, as) }`: the named players' answers over the base (an absent answer too).
fn over(base: &Votes, ps: &[&str], as_: &[Answer]) -> Votes {
    let mut v = *base;
    for (p, a) in ps.iter().zip(as_) {
        v[idx(p)] = *a;
    }
    v
}

fn hold_with(unsure: &[&str]) -> Votes {
    let mut v = [Some("yes"); 3];
    for p in unsure {
        v[idx(p)] = Some("maybe");
    }
    v
}

fn slash(as_: &[Answer]) -> String {
    as_.iter().map(|a| a.unwrap_or("—")).collect::<Vec<_>>().join("/")
}

// ---------------------------------------------------------------- the rules, as a model

enum Out {
    Game,
    Off(Value),
    Hold(Vec<&'static str>),
    Waiting,
}

fn decide(v: &Votes, round: usize) -> Out {
    let all = v.iter().all(Option::is_some);
    if v.iter().all(|a| *a == Some("yes")) {
        return Out::Game;
    }
    if all && v.contains(&Some("no")) {
        let who: serde_json::Map<String, Value> = P.iter().zip(v).filter(|(_, a)| **a == Some("no")).map(|(p, _)| ((*p).to_owned(), json!("no"))).collect();
        return Out::Off(Value::Object(who));
    }
    if all && round < 3 {
        return Out::Hold(P.iter().zip(v).filter(|(_, a)| **a == Some("maybe")).map(|(p, _)| *p).collect());
    }
    Out::Waiting
}

/// At a deadline: no answer = ghost, a no gets roasted too, a maybe doesn't.
fn at_deadline(v: &Votes) -> Value {
    let mut who = BTreeMap::new();
    for (p, a) in P.iter().zip(v) {
        match a {
            None => {
                who.insert(*p, "ghost");
            }
            Some("no") => {
                who.insert(*p, "no");
            }
            _ => {}
        }
    }
    json!(who)
}

fn who(n: &Night) -> Value {
    n.roast.as_ref().and_then(|r| r.get("who")).cloned().unwrap_or(Value::Null)
}

// ---------------------------------------------------------------- checks

/// Everything visible after the answers `v` are in, in `round`, which opened at `opened`; `held` = a hold already running.
async fn check(s: &Scenario, v: &Votes, round: usize, opened: i64, before: usize, held: Option<i64>) -> laravel::Result<()> {
    let n = night().await?;
    let fresh = fresh(s, before);
    let roasts = fresh.iter().filter(|m| content(m).starts_with('🔥')).count();
    match decide(v, round) {
        Out::Game => {
            assert_eq!(n.stage, "game");
            let everyone: Vec<Value> = fresh.iter().filter(|m| content(m).contains("Everyone's in!")).map(users).collect();
            assert_eq!(everyone, vec![json!(P)]);
            assert_eq!(roasts, 0);
        }
        Out::Off(w) => {
            assert_eq!((n.stage.as_str(), who(&n)), ("off", w));
            assert_eq!(roasts, 1);
            assert!(text(&render(s, None).await?).contains("Reopen"));
        }
        Out::Hold(unsure) => {
            let until = held.unwrap_or(opened + HOLD[round]);
            assert_eq!((n.stage.as_str(), i64::from(n.maybes), n.paused_until), ("ask", round as i64, Some(until)));
            let card = render(s, None).await?;
            let c = text(&card);
            for (p, a) in P.iter().zip(v) {
                let mark = if *a == Some("yes") { "✅" } else { "🤔" };
                assert!(c.contains(&format!("{mark} <@{p}>")), "{c}");
            }
            assert!(c.contains("**On hold**"), "{c}");
            assert!(!c.contains("Vote by"), "{c}");
            assert_eq!(ask_row(&card), THREE);
            let told: Vec<&Value> = fresh.iter().filter(|m| content(m).contains("sure yet")).collect();
            if held.is_some() {
                assert!(told.is_empty()); // still the same hold: nobody's told again
            } else {
                // one line, led by whoever isn't sure; it pings nobody (20 Nov)
                assert_eq!(told.len(), 1);
                assert_eq!(told[0]["allowed_mentions"], json!({ "parse": [] }));
                let names = unsure.iter().map(|p| format!("<@{p}>")).collect::<Vec<_>>().join(" & ");
                let verb = if unsure.len() > 1 { "aren't" } else { "isn't" };
                assert_eq!(content(told[0]), format!("🤔 {names} {verb} sure yet, so tonight is on hold until <t:{until}:t> (<t:{until}:R>). Then I'll ask again ⬆️"));
            }
            for p in P {
                assert_eq!(ask_row(&render(s, Some(p)).await?), THREE); // your copy: the same answers, yours coloured
            }
            assert_eq!(roasts, 0);
        }
        Out::Waiting => {
            assert_eq!((n.stage.as_str(), i64::from(n.maybes), n.paused_until), ("ask", round as i64 - 1, None));
            let card = render(s, None).await?;
            let c = text(&card);
            let hidden = round == 1;
            for (p, a) in P.iter().zip(v) {
                let mark = match a {
                    None => "⏳",
                    Some(_) if hidden => "🗳️",
                    Some("yes") => "✅",
                    Some("maybe") => "🤔",
                    Some(_) => "❌",
                };
                assert!(c.contains(&format!("{mark} <@{p}>")), "{c}");
            }
            assert!(c.to_lowercase().contains(&format!("vote by <t:{}:t>", opened + WINDOW[round])), "{c}");
            let row: &[&str] = if round == 3 { &TWO } else { &THREE };
            assert_eq!(ask_row(&card), row);
            if round == 3 {
                assert!(c.contains("⏰ Final call! Game night?"), "{c}");
            }
            for p in P {
                assert_eq!(ask_row(&render(s, Some(p)).await?), row); // your copy: the same answers, yours coloured
            }
            assert_eq!(roasts, 0);
        }
    }
    Ok(())
}

/// A round nobody finished: last call to whoever hasn't answered 30 min before, then it's off.
async fn deadline(s: &Scenario, v: &Votes, round: usize, opened: i64) -> laravel::Result<()> {
    let end = opened + WINDOW[round];
    let missing: Vec<&str> = P.iter().zip(v).filter(|(_, a)| a.is_none()).map(|(p, _)| *p).collect();
    let mut before = posts(s).len();
    set_now(s, end - 31 * 60).await;
    maintain(s).await?;
    assert!(!fresh(s, before).iter().any(|m| content(m).contains("Last call")));
    set_now(s, end - 29 * 60).await;
    maintain(s).await?;
    maintain(s).await?;
    let warned: Vec<(Value, String)> =
        fresh(s, before).iter().filter(|m| content(m).contains("Last call")).map(|m| (users(m), content(m).split(" ⏳").next().unwrap_or("").to_owned())).collect();
    assert_eq!(warned, vec![(json!(missing), mention(&missing))]);
    before = posts(s).len();
    set_now(s, end).await;
    maintain(s).await?;
    let n = night().await?;
    assert_eq!((n.stage.as_str(), who(&n)), ("off", at_deadline(v)));
    assert_eq!(fresh(s, before).iter().filter(|m| content(m).starts_with('🔥')).count(), 1);
    Ok(())
}

/// A hold is up: the maybes are cleared and pinged, the rest stay; returns the votes left.
async fn resume(s: &Scenario, v: &Votes, round: usize) -> laravel::Result<Votes> {
    let unsure: Vec<&str> = P.iter().zip(v).filter(|(_, a)| **a == Some("maybe")).map(|(p, _)| *p).collect();
    let before = posts(s).len();
    set_now(s, opens(round)).await;
    let g = gn(s).await;
    let (x, y) = tokio::join!(g.maintain(), g.maintain()); // two ticks at once still resume once
    no_failure(&x?);
    no_failure(&y?);
    let n = night().await?;
    assert_eq!((n.stage.as_str(), i64::from(n.maybes), n.paused_until, n.stage_at), ("ask", round as i64 - 1, None, Some(opens(round))));
    let needle = if round == 3 { "Final call" } else { "Decision time" };
    let asked: Vec<Value> = fresh(s, before).into_iter().filter(|m| content(m).contains(needle)).collect();
    assert_eq!(asked.iter().map(users).collect::<Vec<_>>(), vec![json!(unsure)]);
    assert!(content(&asked[0]).contains(&format!("Answer by <t:{}:t>", opens(round) + 3600)), "{}", content(&asked[0]));
    Ok(v.map(|a| if a == Some("maybe") { None } else { a }))
}

async fn cast(s: &Scenario, v: &Votes, round: usize) -> laravel::Result<Votes> {
    for (p, a) in P.iter().zip(v) {
        let Some(a) = a else { continue };
        let r = answer(s, p, a).await?;
        if round == 3 && *a == "maybe" {
            assert!(r.notice.as_deref().unwrap_or("").contains("No more maybes"), "{r:?}");
        }
    }
    // on the final call a maybe is refused: that player still hasn't answered
    Ok(if round == 3 { v.map(|a| if a == Some("maybe") { None } else { a }) } else { *v })
}

/// Round 1 → hold → round 2 with everyone cleared → hold with `unsure` → round 3 (the final call).
async fn to_final_call(s: &Scenario, unsure: &[&str]) -> laravel::Result<Votes> {
    start_night(s, None, false).await?;
    cast(s, &hold_with(&P), 1).await?;
    resume(s, &hold_with(&P), 2).await?;
    cast(s, &hold_with(unsure), 2).await?;
    Ok(hold_with(unsure))
}

/// A tap through the router, on the card or on your panel.
async fn handle(s: &Scenario, user: &str, action: &str, panel: bool) -> laravel::Result<Value> {
    let x: Arc<Interactions> = s.service::<Interactions>().await.into();
    let flags = (1 << 15) | if panel { 64 } else { 0 };
    let i = json!({ "type": 3, "token": "tok", "data": { "custom_id": format!("gn:{DAY}:{action}"), "component_type": 2 }, "message": { "flags": flags }, "member": { "user": { "id": user, "username": user } } });
    x.handle(&i).await.map_err(|e| laravel::Error::msg(e.detail().to_owned()))
}

/// Maybe on the card, then on your panel, then on a stale panel; `settled`: each tap's background work lands first.
async fn taps(s: &Scenario, settled: bool) -> laravel::Result<()> {
    start_night(s, None, false).await?;
    let tap = async |user: &str, action: &str, panel: bool| {
        let out = handle(s, user, action, panel).await;
        if settled {
            let _ = s.settle().await;
        }
        out
    };
    let from_card = tap("a", "maybe", false).await?;
    assert_eq!((from_card["type"].clone(), from_card["data"]["flags"].as_i64().unwrap_or(0) & 64), (json!(4), 64)); // a new message only a sees
    assert!(text(&from_card["data"]).contains("You said **maybe**"), "{from_card}");
    assert_eq!(ask_row(&from_card["data"]), THREE);
    let from_panel = tap("a", "yes", true).await?;
    assert_eq!(from_panel["type"], json!(7)); // edits a's panel in place
    assert_eq!(ask_row(&from_panel["data"]), THREE);
    // to the final call, then a's old panel still has a Maybe button
    db::query!("UPDATE game_nights SET maybes = 2").update().await?;
    let stale = tap("a", "maybe", true).await?;
    assert_eq!(stale["type"], json!(7));
    assert!(text(&stale["data"]).contains("No more maybes: this is the final call."), "{stale}");
    assert_eq!(ask_row(&stale["data"]), TWO);
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn maybe_matrix() {
    let options = Options {
        tables: vec!["game_night_votes", "night_attendance", "game_nights", "chases", "roast_bags", "settings"],
        discord: Some(Stub { first_id: 1000, ..Stub::default() }),
        clock: ClockMode::At("2026-11-06T15:00:00Z"),
        ..Options::default()
    };
    Harness::run("maybe-matrix.test.json", options, async |h| {
        // ---------------------------------------------------------------- the matrix
        for c in combos(3) {
            let v = votes(&P, &c);
            h.scenario(&format!("round 1: every combination of answers (and no answer) > {}", show(&v)), async |s| {
                start_night(s, None, false).await?; // the 17:00 card, nobody's answered yet
                let before = posts(s).len();
                cast(s, &v, 1).await?;
                check(s, &v, 1, opens(1), before, None).await?;
                if matches!(decide(&v, 1), Out::Waiting) {
                    deadline(s, &v, 1, opens(1)).await?;
                }
                Ok(())
            })
            .await;
        }

        let mut changes = Vec::new();
        for unsure in subsets() {
            for p in P {
                for a in ["yes", "maybe", "no"] {
                    if Some(a) != hold_with(&unsure)[idx(p)] {
                        changes.push((unsure.clone(), p, a));
                    }
                }
            }
        }

        for (unsure, p, a) in &changes {
            h.scenario(&format!("hold 1: every change of mind while it waits > unsure {} · {p} → {a}", unsure.concat()), async |s| {
                start_night(s, None, false).await?;
                cast(s, &hold_with(unsure), 1).await?;
                set_now(s, t("18:00")).await;
                let before = posts(s).len();
                answer(s, p, a).await?;
                check(s, &over(&hold_with(unsure), &[p], &[Some(a)]), 1, opens(1), before, Some(opens(1) + HOLD[1])).await
            })
            .await;
        }

        let rounds: Vec<(Vec<&str>, Vec<Answer>)> = subsets().into_iter().flat_map(|u| combos(u.len()).into_iter().map(move |as_| (u.clone(), as_))).collect();

        for (unsure, as_) in &rounds {
            h.scenario(&format!("round 2: every way the unsure can answer again > unsure {} → {}", unsure.concat(), slash(as_)), async |s| {
                start_night(s, None, false).await?;
                cast(s, &hold_with(unsure), 1).await?;
                let left = resume(s, &hold_with(unsure), 2).await?;
                // the card after the hold: the yeses stayed, the unsure are back to ⏳ with a fresh hour
                check(s, &left, 2, opens(2), posts(s).len(), None).await?;
                let before = posts(s).len();
                let v = over(&left, unsure, as_);
                cast(s, &votes(unsure, as_), 2).await?;
                check(s, &v, 2, opens(2), before, None).await?;
                if matches!(decide(&v, 2), Out::Waiting) {
                    deadline(s, &v, 2, opens(2)).await?;
                }
                Ok(())
            })
            .await;
        }

        for (unsure, p, a) in &changes {
            h.scenario(&format!("hold 2: every change of mind while it waits > unsure {} · {p} → {a}", unsure.concat()), async |s| {
                let held = to_final_call(s, unsure).await?;
                set_now(s, t("19:30")).await;
                let before = posts(s).len();
                answer(s, p, a).await?;
                check(s, &over(&held, &[p], &[Some(a)]), 2, opens(2), before, Some(opens(2) + HOLD[2])).await
            })
            .await;
        }

        for (unsure, as_) in &rounds {
            h.scenario(&format!("round 3, the final call: every answer, and maybes refused > unsure {} → {}", unsure.concat(), slash(as_)), async |s| {
                let held = to_final_call(s, unsure).await?;
                let left = resume(s, &held, 3).await?;
                check(s, &left, 3, opens(3), posts(s).len(), None).await?;
                let before = posts(s).len();
                let cast_ = cast(s, &votes(unsure, as_), 3).await?;
                let v = over(&left, unsure, &unsure.iter().map(|p| cast_[idx(p)]).collect::<Vec<_>>());
                check(s, &v, 3, opens(3), before, None).await?;
                if matches!(decide(&v, 3), Out::Waiting) {
                    deadline(s, &v, 3, opens(3)).await?;
                }
                Ok(())
            })
            .await;
        }

        // ---------------------------------------------------------------- around the edges

        h.scenario("the last two answers at the same moment put it on hold once", async |s| {
            start_night(s, None, false).await?;
            answer(s, "a", "yes").await?;
            let pending = Arc::new(Pending::default());
            let (x, y) = tokio::join!(act(s, "b", "maybe", pending.clone()), act(s, "c", "maybe", pending.clone()));
            x?;
            y?;
            pending.settle().await;
            let n = night().await?;
            assert_eq!((n.maybes, n.paused_until), (1, Some(t("19:00"))));
            assert!(posts(s).iter().filter(|c| content(&body(c)).contains("sure yet")).count() <= 1);
            Ok(())
        })
        .await;

        h.scenario("reopening after a final-call no starts over: round 1, secret, maybes allowed", async |s| {
            let held = to_final_call(s, &["c"]).await?;
            resume(s, &held, 3).await?;
            answer(s, "c", "no").await?;
            assert_eq!(night().await?.stage, "off");
            answer(s, "a", "reopen").await?;
            let n = night().await?;
            assert_eq!((n.stage.as_str(), n.maybes, n.paused_until), ("ask", 0, None));
            let card = render(s, None).await?;
            assert!(text(&card).contains("🤫 Secret until all three answer"), "{card}");
            assert_eq!(ask_row(&card), THREE);
            Ok(())
        })
        .await;

        h.scenario("midnight during a hold closes the card quietly (nobody to roast)", async |s| {
            set_now(s, t("22:30")).await;
            start_night(s, Some("a"), true).await?;
            answer(s, "b", "yes").await?;
            answer(s, "c", "maybe").await?; // on hold until 00:30, past the day's end
            set_now(s, app::clock::parse_ms("2026-11-07T00:00:00+02:00") / 1000).await;
            gn(s).await.close_stale().await?;
            let n = night().await?;
            assert_eq!((n.stage.as_str(), n.roast, n.paused_until), ("off", None, None));
            Ok(())
        })
        .await;

        h.scenario("midnight with the unsure still to answer after a hold: quiet if their hour only just started, roasted after a full hour", async |s| {
            for (start, w) in [
                ("21:30", Value::Null),         // asked again at 23:30, half an hour before midnight
                ("21:00", json!({ "c": "ghost" })), // asked again at 23:00: a full hour
            ] {
                db::query!("DELETE FROM game_night_votes").delete().await?;
                db::query!("DELETE FROM game_nights").delete().await?;
                set_now(s, t(start)).await;
                start_night(s, Some("a"), true).await?;
                answer(s, "b", "yes").await?;
                answer(s, "c", "maybe").await?;
                set_now(s, night().await?.paused_until.unwrap_or(0)).await;
                maintain(s).await?;
                set_now(s, app::clock::parse_ms("2026-11-07T00:00:00+02:00") / 1000).await;
                gn(s).await.close_stale().await?;
                let n = night().await?;
                assert_eq!((n.stage.as_str(), who(&n)), ("off", w));
            }
            Ok(())
        })
        .await;

        h.scenario("taps: Maybe on the card opens your panel, on your panel updates it, and a stale one says why", async |s| {
            s.race("each tap starts its panel's tracking in the background, and the next tap comes before it has landed", &[("panels", &["message_id"])], true, false);
            taps(s, false).await
        })
        .await;
        h.scenario("taps: Maybe on the card opens your panel, on your panel updates it, and a stale one says why (each tap done before the next)", async |s| taps(s, true).await).await;

        h.scenario("a maybe on any later step, from an outsider, or on a closed card is turned away", async |s| {
            start_night(s, None, false).await?;
            // (an outsider's tap is turned away before any slow work: nothing to wait for)
            assert!(act(s, "zed", "maybe", Arc::new(Pending::default())).await?.notice.unwrap_or_default().contains("trio"));
            for p in P {
                answer(s, p, "yes").await?;
            }
            assert!(answer(s, "a", "maybe").await?.notice.unwrap_or_default().contains("past that step"));
            answer(s, "a", "out").await?;
            assert!(answer(s, "b", "maybe").await?.notice.unwrap_or_default().contains("Game night's off"));
            Ok(())
        })
        .await;
    });
}
