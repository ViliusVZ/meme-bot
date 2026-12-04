//! Port of `bot/test/activity.test.ts`: 📊 stats maths and voice tracking, against a real Postgres:
//! calls, time together, game time, periods, recaps, and segments opened/extended/closed by live
//! voice changes.

use app::activity::{Activity, Period, When, dur, period_at, segment_end};
use app::clock::{iso, parse_ms};
use app::testing::{ClockMode, Harness, Options, Reply, Scenario, Stub};
use laravel::db;
use serde_json::{Value, json};

const H: i64 = 3600;
/// Friday 19:00 in Vilnius.
const T0: i64 = 1_793_984_400; // 2026-11-06T17:00:00Z
const LOBBY: &str = "lobby";
const REPO: &str = "repo-room";

/// Hours after Friday 19:00.
#[allow(clippy::cast_possible_truncation)]
fn at(h: f64) -> i64 {
    T0 + (h * 3600.0).round() as i64
}

struct Seg {
    user: &'static str,
    channel: &'static str,
    h1: f64,
    h2: f64,
    game: Option<&'static str>,
    unseen: bool,
}

/// A segment from h1 to h2 (hours after 19:00), seen leaving (ended_at) unless `unseen`.
fn seg(user: &'static str, channel: &'static str, h1: f64, h2: f64) -> Seg {
    Seg { user, channel, h1, h2, game: None, unseen: false }
}

fn game(mut s: Seg, g: &'static str) -> Seg {
    s.game = Some(g);
    s
}

fn unseen(mut s: Seg) -> Seg {
    s.unseen = true;
    s
}

async fn put(segs: Vec<Seg>) -> laravel::Result<()> {
    // one statement, as Drizzle's multi-row insert
    let mut values = Vec::new();
    for s in &segs {
        let (start, end) = (at(s.h1), at(s.h2));
        let last_seen = if s.unseen { end - 60 } else { end };
        let ended = if s.unseen { "NULL".to_owned() } else { end.to_string() };
        let game = s.game.map_or_else(|| "NULL".to_owned(), |g| format!("'{g}'"));
        values.push(format!("('{}', '{}', {game}, {start}, {last_seen}, {ended}, false)", s.user, s.channel));
    }
    let sql = format!("INSERT INTO voice_segments (user_id, channel_id, game, started_at, last_seen, ended_at, open) VALUES {}", values.join(", "));
    db::default_connection()?.query(sqlx::AssertSqlSafe(sql)).insert().await?;
    Ok(())
}

async fn crunch(s: &Scenario) -> laravel::Result<app::activity::Crunched> {
    s.service::<Activity>().await.crunch(at(-10.0), at(20.0)).await
}

async fn period(s: &Scenario, kind: &str, offset: i64) -> Period {
    let now = s.service::<app::clock::Clock>().await.now_sec();
    period_at(&When { zone: s.config().timezone.clone(), now }, kind, offset)
}

fn sec(at: &str) -> i64 {
    parse_ms(at) / 1000
}

fn map(v: &[(&str, &str)]) -> serde_json::Map<String, Value> {
    v.iter().map(|(k, x)| ((*k).to_owned(), json!(x))).collect()
}

type Where = Vec<(String, Option<String>)>;

fn place(v: &[(&str, Option<&str>)]) -> Where {
    v.iter().map(|(u, c)| ((*u).to_owned(), c.map(str::to_owned))).collect()
}

#[derive(Debug, PartialEq, Eq, db::FromRow)]
struct Row {
    user_id: String,
    channel_id: String,
    started_at: i64,
    last_seen: i64,
    ended_at: Option<i64>,
    open: bool,
}

async fn segs() -> laravel::Result<Vec<Row>> {
    db::query!("SELECT user_id, channel_id, started_at, last_seen, ended_at, open FROM voice_segments ORDER BY id").select_as::<Row>().await
}

#[test]
fn activity() {
    assert_eq!(T0, sec("2026-11-06T17:00:00Z"));
    let options = Options {
        setup: Some("INSERT INTO games (name, emoji, added_at) VALUES ('R.E.P.O.', '📦', '2026-11-03') ON CONFLICT DO NOTHING"), // also seeded
        tables: vec!["voice_segments", "game_nights", "recaps"],
        // "now" is the next day, so nothing is cut off at now
        clock: ClockMode::At("2026-11-07T17:00:00Z"),
        discord: Some(Stub::default()),
        ..Options::default()
    };
    Harness::run("activity.test.json", options, async |h| {
        h.scenario("Lobby → game room together is one call; game and hangout time split", async |s| {
            put(vec![seg("a", LOBBY, 0.0, 0.5), seg("b", LOBBY, 0.02, 0.5), game(seg("a", REPO, 0.5, 2.0), "R.E.P.O."), game(seg("b", REPO, 0.5, 2.0), "R.E.P.O."), game(seg("c", REPO, 1.0, 2.0), "R.E.P.O.")]).await?;
            let c = crunch(s).await?;
            assert_eq!(c.calls.len(), 1);
            assert_eq!(c.total, at(2.0) - at(0.02)); // together from when b joined
            assert_eq!(c.by_game, vec![("R.E.P.O.".to_owned(), 3 * H / 2)]);
            assert_eq!(c.hangout, at(0.5) - at(0.02));
            assert_eq!(c.per_user, vec![("a".to_owned(), 2 * H), ("b".to_owned(), at(2.0) - at(0.02)), ("c".to_owned(), H)]);
            assert_eq!(c.calls[0].first_in, "a");
            Ok(())
        })
        .await;

        h.scenario("a 10-minute break makes two calls; a 2-minute one doesn't", async |s| {
            put(vec![seg("a", LOBBY, 0.0, 1.0), seg("b", LOBBY, 0.0, 1.0), seg("a", LOBBY, 1.0 + 10.0 / 60.0, 2.0), seg("b", LOBBY, 1.0 + 10.0 / 60.0, 2.0)]).await?;
            assert_eq!(crunch(s).await?.calls.len(), 2);
            db::query!("DELETE FROM voice_segments").delete().await?;
            put(vec![seg("a", LOBBY, 0.0, 1.0), seg("b", LOBBY, 0.0, 1.0), seg("a", LOBBY, 1.0 + 2.0 / 60.0, 2.0), seg("b", LOBBY, 1.0 + 2.0 / 60.0, 2.0)]).await?;
            assert_eq!(crunch(s).await?.calls.len(), 1);
            Ok(())
        })
        .await;

        h.scenario("sitting in voice alone is voice time, not a call", async |s| {
            put(vec![seg("a", LOBBY, 0.0, 1.0)]).await?;
            let c = crunch(s).await?;
            assert_eq!((c.calls.len(), c.total), (0, 0));
            assert_eq!(c.per_user[0], ("a".to_owned(), H));
            Ok(())
        })
        .await;

        h.scenario("two people in different channels aren't together", async |s| {
            put(vec![seg("a", LOBBY, 0.0, 1.0), game(seg("b", REPO, 0.0, 1.0), "R.E.P.O.")]).await?;
            assert_eq!(crunch(s).await?.total, 0);
            Ok(())
        })
        .await;

        h.scenario("a call over the period boundary only counts the part inside", async |s| {
            put(vec![seg("a", LOBBY, 0.0, 4.0), seg("b", LOBBY, 0.0, 4.0)]).await?;
            assert_eq!(s.service::<Activity>().await.crunch(at(-10.0), at(3.0)).await?.total, 3 * H);
            Ok(())
        })
        .await;

        h.scenario("outsiders' voice time is ignored", async |s| {
            put(vec![seg("a", LOBBY, 0.0, 1.0), seg("stranger", LOBBY, 0.0, 1.0)]).await?;
            let c = crunch(s).await?;
            assert_eq!(c.total, 0);
            assert!(!c.per_user.iter().any(|(u, _)| u == "stranger"));
            Ok(())
        })
        .await;

        h.scenario("segments that ended unseen (old checks, or a restart) count a minute past their last sighting", async |s| {
            put(vec![unseen(seg("a", LOBBY, 0.0, 1.0)), unseen(seg("b", LOBBY, 0.0, 1.0))]).await?;
            assert_eq!(crunch(s).await?.total, H);
            Ok(())
        })
        .await;

        h.scenario("game nights are counted by game", async |s| {
            let (start, later) = (at(0.0), at(24.0));
            db::query!(
                "INSERT INTO game_nights (day, stage, game, start_at, reminded) VALUES
                 ('2026-11-06', 'set', 'R.E.P.O.', {start}, true), ('2026-11-05', 'off', NULL, NULL, false), ('2026-11-07', 'set', 'R.E.P.O.', {later}, false)"
            )
            .insert()
            .await?;
            let c = s.service::<Activity>().await.crunch(at(-48.0), at(48.0)).await?; // Thursday to Saturday
            assert_eq!((c.nights.played, c.nights.cancelled, c.nights.upcoming, c.nights.games.clone()), (1, 1, 1, vec![("R.E.P.O.".to_owned(), 1)]));
            Ok(())
        })
        .await;

        h.scenario("the stats card reads right", async |s| {
            put(vec![game(seg("a", REPO, 0.0, 2.5), "R.E.P.O."), game(seg("b", REPO, 0.0, 2.5), "R.E.P.O."), game(seg("c", REPO, 0.5, 2.5), "R.E.P.O.")]).await?;
            let c = crunch(s).await?;
            let text = s.service::<Activity>().await.stats_body("This week", &c, None).await?.join("\n");
            for want in ["Together · **2h 30m**", "📦 R.E.P.O. **2h 30m**", "🥇 <@a> **2h 30m**", "busiest day **Friday**", "usually starting around **19:00**"] {
                assert!(text.contains(want), "{want} in {text}");
            }
            Ok(())
        })
        .await;

        h.scenario("voice time alone: no '0m together' headline; a shared card says who shared it", async |s| {
            put(vec![seg("a", LOBBY, 0.0, 1.0)]).await?;
            db::query!("INSERT INTO game_nights (day, stage, game, start_at, reminded) VALUES ('2026-11-06', 'off', NULL, NULL, false)").insert().await?;
            let activity = s.service::<Activity>().await;
            let text = activity.stats_body("This week", &crunch(s).await?, None).await?.join("\n");
            assert!(!text.contains("Together · "), "{text}");
            assert!(text.contains("No calls with two or more of you yet"), "{text}");
            s.set_time(&iso((T0 + 2 * H) * 1000)).await; // same week
            assert!(app::json::json_text(&activity.stats_panel("week", 0, Some("a")).await?).contains("Shared by <@a>"));
            Ok(())
        })
        .await;

        h.scenario("a quiet period says so", async |s| {
            let text = s.service::<Activity>().await.stats_body("This week", &crunch(s).await?, None).await?.join("\n");
            assert!(text.contains("Nothing yet"), "{text}");
            Ok(())
        })
        .await;

        h.scenario("durations", async |_| {
            assert_eq!([dur(300.0), dur(3725.0), dur(36000.0)], ["5m", "1h 02m", "10h 00m"]);
            Ok(())
        })
        .await;

        h.scenario("weeks run Monday 00:00 to Monday 00:00, local time", async |s| {
            s.set_time("2026-11-06T17:00:00Z").await; // Friday
            let w = period(s, "week", 0).await;
            assert_eq!(w.from, sec("2026-11-01T22:00:00Z")); // Mon 2 Nov 00:00 (UTC+2)
            assert_eq!(w.to - w.from, 7 * 86400);
            assert_eq!(period(s, "week", -1).await.to, w.from);
            Ok(())
        })
        .await;

        h.scenario("months and years, across DST", async |s| {
            s.set_time("2026-11-06T17:00:00Z").await;
            let oct = period(s, "month", -1).await;
            assert_eq!(oct.from, sec("2026-09-30T21:00:00Z")); // 1 Oct 00:00 summer time
            assert_eq!(oct.to, sec("2026-10-31T22:00:00Z")); // 1 Nov 00:00 winter time
            assert_eq!(period(s, "month", 2).await.from, sec("2026-12-31T22:00:00Z")); // month overflow → next year
            assert_eq!(period(s, "year", 0).await.from, sec("2025-12-31T22:00:00Z"));
            Ok(())
        })
        .await;

        h.scenario("Monday 10:00: last week's recap is posted once; quiet weeks are skipped", async |s| {
            let activity = s.service::<Activity>().await;
            s.answer_with(|_| Some(Reply::json(json!({ "id": "1" }))));
            put(vec![game(seg("a", REPO, 0.0, 2.0), "R.E.P.O."), game(seg("b", REPO, 0.0, 2.0), "R.E.P.O.")]).await?;
            s.set_time("2026-11-09T07:30:00Z").await; // Monday 09:30: too early
            assert_eq!(activity.recaps().await?, map(&[]));
            s.set_time("2026-11-09T08:05:00Z").await; // Monday 10:05
            assert_eq!(activity.recaps().await?, map(&[("games-week:2026-11-02", "posted")]));
            let posts = s.calls();
            assert_eq!(posts.len(), 1);
            let body = app::json::json_text(posts[0].body.as_ref().unwrap());
            assert!(body.contains("Weekly recap · 2 Nov – 8 Nov"), "{body}");
            assert!(body.contains("2h 00m"), "{body}");
            assert_eq!(activity.recaps().await?, map(&[])); // the next minute doesn't post it again
            db::query!("DELETE FROM voice_segments").delete().await?;
            s.set_time("2026-11-16T08:05:00Z").await;
            assert_eq!(activity.recaps().await?, map(&[("games-week:2026-11-09", "quiet, skipped")]));
            assert_eq!(s.calls().len(), 1);
            Ok(())
        })
        .await;

        // ---------------------------------------------------------------- live tracking

        h.scenario("joins, moves and leaves are recorded to the second", async |s| {
            let a = s.service::<Activity>().await;
            let t = at(0.0);
            a.track(&place(&[("a", Some(LOBBY))]), Some(t)).await?;
            a.track(&place(&[("a", Some(LOBBY)), ("b", Some(LOBBY))]), Some(t + 7)).await?;
            a.track(&place(&[("a", Some(REPO)), ("b", Some(LOBBY))]), Some(t + 65)).await?; // a hops into the room
            a.track(&place(&[("a", Some(REPO)), ("b", None)]), Some(t + 90)).await?; // b leaves
            let got: Vec<_> = segs().await?.into_iter().map(|x| (x.user_id, x.channel_id, x.started_at - t, x.ended_at.map(|e| e - t), x.open)).collect();
            assert_eq!(
                got,
                vec![
                    ("a".into(), LOBBY.into(), 0, Some(65), false),
                    ("b".into(), LOBBY.into(), 7, Some(90), false),
                    ("a".into(), REPO.into(), 65, None, true)
                ]
            );
            Ok(())
        })
        .await;

        h.scenario("heartbeats extend a segment; a long silence (the bot was away) ends it unseen", async |s| {
            let a = s.service::<Activity>().await;
            let t = at(0.0);
            let w = place(&[("a", Some(LOBBY))]);
            a.track(&w, Some(t)).await?;
            a.track(&w, Some(t + 60)).await?;
            a.track(&w, Some(t + 120)).await?;
            let list = segs().await?;
            assert_eq!((list.len(), list[0].last_seen), (1, t + 120));
            a.track(&w, Some(t + 1000)).await?; // 880 s of nothing
            let list = segs().await?;
            assert_eq!(list.len(), 2);
            assert_eq!((list[0].open, list[0].ended_at, segment_end(list[0].ended_at, list[0].last_seen, list[0].open, at(1.0))), (false, None, t + 180));
            assert!(list[1].open);
            Ok(())
        })
        .await;

        h.scenario("a racing duplicate check doesn't open a second segment", async |s| {
            let a = s.service::<Activity>().await;
            let w = place(&[("a", Some(LOBBY))]);
            let (x, y) = tokio::join!(a.track(&w, Some(at(0.0))), a.track(&w, Some(at(0.0))));
            x?;
            y?;
            assert_eq!(segs().await?.len(), 1);
            // the losing insert may or may not have used up an id (timing): the next test's ids mustn't depend on it
            db::query!("SELECT setval(pg_get_serial_sequence('voice_segments', 'id'), (SELECT max(id) FROM voice_segments))").statement().await?;
            Ok(())
        })
        .await;

        h.scenario("a recap that fails to post is tried again the next minute", async |s| {
            let fail = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
            let f = fail.clone();
            s.answer_with(move |_| {
                Some(if f.load(std::sync::atomic::Ordering::SeqCst) { Reply::status(403, json!({ "message": "Missing Access", "code": 50001 })) } else { Reply::json(json!({ "id": "1" })) })
            });
            put(vec![game(seg("a", REPO, 0.0, 2.0), "R.E.P.O."), game(seg("b", REPO, 0.0, 2.0), "R.E.P.O.")]).await?;
            s.set_time("2026-11-09T08:05:00Z").await; // Monday 10:05
            let activity = s.service::<Activity>().await;
            let e = activity.recaps().await.unwrap_err();
            assert!(e.to_string().contains("403"), "{e}");
            fail.store(false, std::sync::atomic::Ordering::SeqCst);
            s.set_time("2026-11-09T08:06:00Z").await;
            assert_eq!(activity.recaps().await?, map(&[("games-week:2026-11-02", "posted")]));
            assert_eq!(s.calls().len(), 2);
            Ok(())
        })
        .await;

        h.scenario("the monthly recap comes on the 1st, and only then", async |s| {
            s.answer_with(|_| Some(Reply::json(json!({ "id": "1" }))));
            let activity = s.service::<Activity>().await;
            put(vec![game(seg("a", REPO, 0.0, 2.0), "R.E.P.O."), game(seg("b", REPO, 0.0, 2.0), "R.E.P.O.")]).await?;
            s.set_time("2026-12-02T08:05:00Z").await; // Wednesday 2 Dec 10:05
            assert_eq!(activity.recaps().await?, map(&[]));
            s.set_time("2026-12-01T08:05:00Z").await; // Tuesday 1 Dec 10:05
            assert_eq!(activity.recaps().await?, map(&[("games-month:2026-11-01", "posted")]));
            let body = app::json::json_text(s.calls()[0].body.as_ref().unwrap());
            assert!(body.contains("Monthly recap · November 2026"), "{body}");
            Ok(())
        })
        .await;
    });
}
