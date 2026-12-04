//! Port of `bot/test/memes.test.ts`: meme voting streaks across days: consecutive UTC days grow the
//! streak, the same day counts once, a missed day starts over, and a streak shows only while it's
//! alive; a recap gives its claim back when there's nothing to post or its post fails.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use app::memes::{MemePosts, Memes};
use app::testing::{ClockMode, Harness, Options, Reply, Stub};
use laravel::db;
use serde_json::json;

async fn recaps() -> laravel::Result<Vec<String>> {
    let rows = db::query!("SELECT period FROM recaps").select().await?;
    rows.iter().map(|r| r.try_get::<String>("period")).collect()
}

#[test]
fn memes() {
    let options = Options {
        tables: vec!["votes", "memes", "recaps", "users"],
        clock: ClockMode::At("2026-11-06T10:00:00Z"),
        discord: Some(Stub { first_id: 100, ..Stub::default() }),
        ..Options::default()
    };
    Harness::run("memes.test.json", options, async |h| {
        h.scenario("a voting streak grows day by day, counts once a day, and starts over after a missed day", async |s| {
            let memes = s.service::<Memes>().await;
            assert_eq!(memes.bump_streak("a", "Vithis").await?, Some(1));
            assert_eq!(memes.bump_streak("a", "Vithis").await?, None); // the same day again
            s.set_time("2026-11-07T23:59:00Z").await;
            assert_eq!(memes.bump_streak("a", "Vithis").await?, Some(2));
            s.set_time("2026-11-08T00:01:00Z").await;
            assert_eq!(memes.bump_streak("a", "Vithis").await?, Some(3));
            s.set_time("2026-11-10T12:00:00Z").await; // missed the 9th
            assert_eq!(memes.bump_streak("a", "Vithis").await?, Some(1));
            let u = db::query!("SELECT streak, best_streak, last_vote_day FROM users").select_one().await?.unwrap();
            assert_eq!((u.try_get::<i32>("streak")?, u.try_get::<i32>("best_streak")?, u.try_get::<String>("last_vote_day")?), (1, 3, "2026-11-10".to_owned()));
            Ok(())
        })
        .await;

        h.scenario("a streak shows while it's alive: voted today or yesterday", async |s| {
            let memes = s.service::<Memes>().await;
            let u = Some((4, Some("2026-11-05")));
            assert_eq!(memes.live_streak(u), 4); // yesterday (it's the 6th)
            s.set_time("2026-11-07T10:00:00Z").await;
            assert_eq!(memes.live_streak(u), 0);
            assert_eq!(memes.live_streak(None), 0);
            Ok(())
        })
        .await;

        h.scenario("a recap with no votes gives its claim back, and so does one whose post fails", async |s| {
            let posts = s.service::<MemePosts>().await;
            // nothing voted this week: skipped, and the week isn't marked posted
            assert_eq!(posts.weekly_recap().await.map_err(|e| laravel::Error::msg(e.detail().to_owned()))?, json!({ "skipped": "no votes", "period": "week:2026-11-06" }));
            assert!(recaps().await?.is_empty());
            db::query!(
                "INSERT INTO memes (id, title, image, link, author, published, ingested_at, post_kind, day, posted_at)
                 VALUES ('t3_a', 'a', '', '', '', '', 'x', 'daily', '2026-11-05', '2026-11-05T10:00:00.000Z')"
            )
            .insert()
            .await?;
            db::query!("INSERT INTO votes (meme_id, user_id, kind, voted_at) VALUES ('t3_a', 'b', 'fire', '2026-11-05T11:00:00.000Z')").insert().await?;
            // the post fails: the claim is given back, so the next run posts it
            let failing = Arc::new(AtomicBool::new(true));
            let f = failing.clone();
            s.answer_with(move |c| (f.load(Ordering::SeqCst) && c.method == "POST").then(|| Reply::status(500, json!({ "message": "boom" }))));
            let err = posts.weekly_recap().await.expect_err("the post fails");
            assert!(err.detail().contains("gave up: 500"), "{}", err.detail());
            assert!(recaps().await?.is_empty());
            failing.store(false, Ordering::SeqCst);
            assert_eq!(posts.weekly_recap().await.map_err(|e| laravel::Error::msg(e.detail().to_owned()))?, json!({ "posted": "week:2026-11-06" }));
            assert_eq!(recaps().await?, vec!["week:2026-11-06".to_owned()]);
            Ok(())
        })
        .await;
    });
}
