//! Port of `bot/test/jokes.test.ts`: 🌅 the morning joke: when it's due (09:00 on weekdays, 10:30
//! at weekends, Vilnius time, either side of the clock change), one joke a day however often the
//! minute asks or the bot restarts, none when it's over two hours late or the stock is empty (a log
//! line, nothing else), the vote buttons, and the writer's routes on the news key.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use app::clock::{Clock, iso, parse_ms};
use app::config::AppConfig;
use app::discord::DiscordApi;
use app::interactions::Interactions;
use app::jokes::{JokeInput, Jokes, STOCK_TARGET, joke_due, normalized};
use app::testing::{Call, ClockMode, Harness, Options, Reply, Scenario, Stub};
use laravel::db;
use laravel::testing::prelude::*;
use serde_json::{Value, json};

fn posts(s: &Scenario) -> Vec<Call> {
    s.calls().into_iter().filter(|c| c.method == "POST" && c.path == "/channels/jokes/messages").collect()
}

async fn add(s: &Scenario, text: &str) -> laravel::Result<()> {
    let input = JokeInput { text: text.into(), lang: "en".into(), theme: "work".into(), form: "one-liner".into() };
    s.service::<Jokes>().await.add(&input).await?;
    Ok(())
}

fn problem(e: app::alerts::Problem) -> laravel::Error {
    laravel::Error::msg(e.detail().to_owned())
}

async fn post_due(s: &Scenario) -> laravel::Result<Value> {
    let jokes: Arc<Jokes> = s.service::<Jokes>().await.into();
    jokes.post_due().await.map_err(problem)
}

/// The same call on a freshly built Jokes service: what a restarted bot would run.
async fn fresh(s: &Scenario, config: AppConfig) -> Arc<Jokes> {
    let discord: Arc<dyn DiscordApi> = s.service::<dyn DiscordApi>().await.into();
    Arc::new(Jokes::new(config, discord, (*s.service::<Clock>().await).clone()))
}

async fn after_restart(s: &Scenario) -> laravel::Result<Value> {
    fresh(s, s.config().clone()).await.post_due().await.map_err(problem)
}

async fn joke_id(text: &str) -> laravel::Result<i64> {
    Ok(i64::from(db::query!("SELECT id FROM jokes WHERE text = {text}").scalar::<i32>().await?.expect("the joke")))
}

/// A request to the app with the writer's key (or `token`).
async fn http(s: &Scenario, method: &str, path: &str, payload: Option<Value>, raw: Option<&str>, token: &str) -> (u16, String) {
    let auth = format!("Bearer {token}");
    let body = raw.map(str::to_owned).or_else(|| payload.map(|p| p.to_string()));
    let r = if method == "GET" {
        s.app.get(path).header("content-type", "application/json").header("authorization", &auth).await
    } else {
        let req = s.app.post(path).header("content-type", "application/json").header("authorization", &auth);
        match body {
            Some(b) => req.body(b).await,
            None => req.await,
        }
    };
    (r.status().as_u16(), r.text())
}

fn stock_of(body: &str) -> Value {
    serde_json::from_str(body).unwrap()
}

#[test]
fn jokes() {
    let options = Options {
        tables: vec!["joke_votes", "jokes"],
        discord: Some(Stub { first_id: 500, ..Stub::default() }),
        clock: ClockMode::At("2026-11-19T06:00:00Z"), // Thursday 08:00 in Vilnius
        env: vec![("NEWS_WRITER_KEY", "w"), ("JOKE_CHANNEL_ID", "jokes")],
        ..Options::default()
    };
    Harness::run("jokes.test.json", options, async |h| {
        h.scenario("due at 09:00 on weekdays and 10:30 at weekends, Vilnius time, on both sides of the clock change", async |_| {
            let due = |local_noon_utc: &str| iso(joke_due("Europe/Vilnius", parse_ms(local_noon_utc)).1);
            assert_eq!(due("2026-07-15T10:00:00Z"), "2026-07-15T06:00:00.000Z"); // Wednesday, summer time (UTC+3)
            assert_eq!(due("2026-07-18T10:00:00Z"), "2026-07-18T07:30:00.000Z"); // Saturday, summer
            assert_eq!(due("2026-11-19T10:00:00Z"), "2026-11-19T07:00:00.000Z"); // Thursday, winter time (UTC+2)
            assert_eq!(due("2026-11-22T10:00:00Z"), "2026-11-22T08:30:00.000Z"); // Sunday, winter
            assert_eq!(due("2026-03-29T10:00:00Z"), "2026-03-29T07:30:00.000Z"); // the Sunday summer time starts
            assert_eq!(due("2026-03-30T10:00:00Z"), "2026-03-30T06:00:00.000Z"); // the Monday after
            assert_eq!(due("2026-10-25T10:00:00Z"), "2026-10-25T08:30:00.000Z"); // the Sunday it ends
            assert_eq!(due("2026-10-23T10:00:00Z"), "2026-10-23T06:00:00.000Z"); // the Friday before
            // just after local midnight is already the new day (still the previous one in UTC)
            assert_eq!(joke_due("Europe/Vilnius", parse_ms("2026-11-20T22:30:00Z")).0, "2026-11-21");
            Ok(())
        })
        .await;

        h.scenario("a repeat is the same text without case, accents, punctuation or spacing", async |_| {
            assert_eq!(normalized("  Šiemet vasara buvo   GRAŽI!"), normalized("siemet vasara, buvo graži"));
            assert_ne!(normalized("It's right behind you."), normalized("It's right in front of you."));
            Ok(())
        })
        .await;

        h.scenario("the oldest joke goes out at 09:00, once, silent and with the vote buttons; again or after a restart, nothing", async |s| {
            add(s, "First joke in.").await?;
            s.set_time("2026-11-19T06:01:00Z").await;
            add(s, "Second joke in.").await?;
            s.set_time("2026-11-19T06:59:00Z").await; // 08:59
            assert_eq!(post_due(s).await?, json!({ "skipped": "too early" }));
            s.set_time("2026-11-19T07:00:00Z").await; // 09:00
            let first = joke_id("First joke in.").await?;
            assert_eq!(post_due(s).await?, json!({ "posted": first, "day": "2026-11-19" }));
            assert_eq!(post_due(s).await?, json!({ "skipped": "already posted", "day": "2026-11-19" }));
            s.set_time("2026-11-19T07:30:00Z").await;
            assert_eq!(after_restart(s).await?, json!({ "skipped": "already posted", "day": "2026-11-19" }));
            let posts = posts(s);
            assert_eq!(posts.len(), 1);
            let body = posts[0].body.clone().unwrap();
            assert_eq!(body["flags"], json!(1 << 15)); // with sound (the owner, 20 Nov)
            assert_eq!(body["allowed_mentions"], json!({ "parse": [] }));
            let parts = body["components"][0]["components"].as_array().unwrap();
            assert_eq!(parts[0]["content"], "## 🌅 Morning joke");
            assert_eq!(parts[1]["content"], "First joke in.");
            assert_eq!(parts.len(), 3); // no votes yet: nothing between the joke and the buttons
            let ids: Vec<Value> = parts.last().unwrap()["components"].as_array().unwrap().iter().map(|b| b["custom_id"].clone()).collect();
            assert_eq!(ids, ["fire", "lol", "dead", "mid"].iter().map(|k| json!(format!("joke:{first}:{k}"))).collect::<Vec<_>>());
            let row = db::query!("SELECT day, channel_id, message_id FROM jokes WHERE id = {first}").select_one().await?.unwrap();
            assert_eq!(
                (row.try_get::<String>("day")?, row.try_get::<String>("channel_id")?, row.try_get::<String>("message_id")?),
                ("2026-11-19".to_owned(), "jokes".to_owned(), "500".to_owned())
            );
            Ok(())
        })
        .await;

        h.scenario("two copies asking at once post one joke", async |s| {
            add(s, "One.").await?;
            add(s, "Two.").await?;
            s.set_time("2026-11-19T07:00:00Z").await;
            let (a, b) = tokio::join!(post_due(s), after_restart(s));
            let both = [a?, b?];
            assert_eq!(both.iter().filter(|r| r.get("posted").is_some()).count(), 1, "{both:?}");
            assert_eq!(both.iter().filter(|r| r["skipped"] == "already posted").count(), 1, "{both:?}");
            assert_eq!(posts(s).len(), 1);
            Ok(())
        })
        .await;

        h.scenario("late after a restart: posted under two hours late, skipped at two hours (the weekend's 10:30)", async |s| {
            add(s, "Saturday's.").await?;
            add(s, "Sunday's.").await?;
            s.set_time("2026-11-21T10:29:00Z").await; // Saturday 12:29, 1 h 59 min late
            let sat = after_restart(s).await?;
            assert_eq!(sat["day"], "2026-11-21");
            assert!(sat["posted"].is_number(), "{sat}");
            s.set_time("2026-11-22T10:30:00Z").await; // Sunday 12:30, two hours late
            assert_eq!(after_restart(s).await?, json!({ "skipped": "too late", "day": "2026-11-22" }));
            s.set_time("2026-11-22T21:00:00Z").await;
            assert_eq!(post_due(s).await?, json!({ "skipped": "too late", "day": "2026-11-22" }));
            assert_eq!(posts(s).len(), 1);
            assert!(!s.logs().join("\n").contains("none in stock"));
            Ok(())
        })
        .await;

        h.scenario("an empty stock posts nothing and logs it once, at info, with no alert", async |s| {
            s.set_time("2026-11-19T07:00:00Z").await;
            assert_eq!(post_due(s).await?, json!({ "skipped": "no joke in stock", "day": "2026-11-19" }));
            s.set_time("2026-11-19T07:01:00Z").await;
            assert_eq!(post_due(s).await?, json!({ "skipped": "no joke in stock", "day": "2026-11-19" }));
            let said: Vec<String> = s.logs().into_iter().filter(|l| l.contains("none in stock")).collect();
            assert_eq!(said.len(), 1, "{said:?}");
            assert!(said[0].contains("level=INFO"), "{said:?}");
            assert!(s.calls().is_empty()); // no post, no DM
            Ok(())
        })
        .await;

        h.scenario("a post that fails gives the joke back, and the next minute posts it", async |s| {
            add(s, "Back in stock.").await?;
            s.set_time("2026-11-19T07:00:00Z").await;
            let failing = Arc::new(AtomicBool::new(true));
            let f = failing.clone();
            s.answer_with(move |c| (f.load(Ordering::SeqCst) && c.method == "POST").then(|| Reply::status(500, json!({ "message": "boom" }))));
            let err = post_due(s).await.expect_err("the post fails");
            assert!(err.to_string().contains("500"), "{err}");
            let days = db::query!("SELECT day FROM jokes").select().await?;
            assert_eq!(days.iter().map(|r| r.try_get::<Option<String>>("day")).collect::<laravel::Result<Vec<_>>>()?, vec![None]);
            failing.store(false, Ordering::SeqCst);
            s.set_time("2026-11-19T07:01:00Z").await;
            let r = post_due(s).await?;
            assert!(r["posted"].is_number() && r["day"] == "2026-11-19", "{r}");
            Ok(())
        })
        .await;

        h.scenario("no JOKE_CHANNEL_ID: the feature is off", async |s| {
            add(s, "Never posted.").await?;
            s.set_time("2026-11-19T07:00:00Z").await;
            let off = AppConfig { joke_channel_id: None, ..s.config().clone() };
            assert_eq!(fresh(s, off).await.post_due().await.map_err(problem)?, json!({ "skipped": "off" }));
            assert!(s.calls().is_empty());
            Ok(())
        })
        .await;

        h.scenario("the vote buttons count, toggle and show who voted", async |s| {
            add(s, "Vote on me.").await?;
            s.set_time("2026-11-19T07:00:00Z").await;
            let posted = post_due(s).await?["posted"].clone();
            let ix: Arc<Interactions> = s.service::<Interactions>().await.into();
            let tap = async |custom_id: String, id: &str| {
                ix.handle(&json!({ "type": 3, "token": "tok", "member": { "user": { "id": id, "username": id } }, "message": { "id": "500", "flags": 0 }, "data": { "custom_id": custom_id } })).await.unwrap()
            };
            let labels = |r: &Value| -> Vec<Value> { r["data"]["components"][0]["components"].as_array().unwrap().last().unwrap()["components"].as_array().unwrap().iter().map(|b| b["label"].clone()).collect() };
            let l = |xs: [&str; 4]| xs.iter().map(|x| json!(x)).collect::<Vec<_>>();
            let one = tap(format!("joke:{posted}:lol"), "a").await;
            assert_eq!(one["type"], 7);
            assert_eq!(labels(&one), l(["0", "1", "0", "0"]));
            let two = tap(format!("joke:{posted}:lol"), "b").await;
            assert_eq!(labels(&two), l(["0", "2", "0", "0"]));
            assert_eq!(two["data"]["components"][0]["components"][3]["content"], "😂 <@a>, <@b>");
            let again = tap(format!("joke:{posted}:lol"), "a").await; // the same button again takes the vote back
            assert_eq!(labels(&again), l(["0", "1", "0", "0"]));
            let changed = tap(format!("joke:{posted}:fire"), "b").await;
            assert_eq!(labels(&changed), l(["1", "0", "0", "0"]));
            assert_eq!(changed["data"]["components"][0]["components"][3]["content"], "🔥 <@b>");
            let gone = tap("joke:99999:lol".into(), "a").await;
            assert_eq!(gone["data"]["content"], "That joke has left the building 🫥");
            Ok(())
        })
        .await;

        h.scenario(
            "GET /jokes/stock and POST /jokes: the news writer's key, the stock it tops up, 400 for the shape or length, 409 for a repeat",
            async |s| {
                let joke = json!({ "text": "I changed my password to \"incorrect\".", "lang": "en", "theme": "technology", "form": "one-liner" });
                let with = |change: Value| {
                    let mut j = joke.clone();
                    j.as_object_mut().unwrap().extend(change.as_object().unwrap().clone());
                    Some(j)
                };
                assert_eq!(http(s, "GET", "/jokes/stock", None, None, "x").await.0, 401);
                assert_eq!(http(s, "POST", "/jokes", Some(joke.clone()), None, "x").await.0, 401);
                let empty = http(s, "GET", "/jokes/stock", None, None, "w").await;
                assert_eq!((empty.0, stock_of(&empty.1)), (200, json!({ "in_stock": 0, "target": STOCK_TARGET, "need": STOCK_TARGET, "recent": [] })));
                let ok = http(s, "POST", "/jokes", Some(joke.clone()), None, "w").await;
                let okj = stock_of(&ok.1);
                assert_eq!((ok.0, &okj["ok"]), (200, &json!(true)));
                assert!(okj["id"].is_number());
                let repeat = http(s, "POST", "/jokes", with(json!({ "text": "i changed my PASSWORD to incorrect!!", "theme": "work" })), None, "w").await;
                assert_eq!((repeat.0, stock_of(&repeat.1)), (409, json!({ "error": "that joke is already in the stock or was posted" })));
                assert_eq!(http(s, "POST", "/jokes", with(json!({ "text": "x".repeat(601) })), None, "w").await.0, 400);
                assert_eq!(http(s, "POST", "/jokes", with(json!({ "text": "   " })), None, "w").await.0, 400);
                assert_eq!(http(s, "POST", "/jokes", with(json!({ "text": "Another.", "lang": "de" })), None, "w").await.0, 400);
                assert_eq!(http(s, "POST", "/jokes", with(json!({ "text": "Another.", "theme": "" })), None, "w").await.0, 400);
                assert_eq!(http(s, "POST", "/jokes", Some(json!({ "text": "No theme." })), None, "w").await.0, 400);
                assert_eq!(http(s, "POST", "/jokes", None, Some("not json"), "w").await.0, 400);
                let lt = http(s, "POST", "/jokes", Some(json!({ "text": "Šiemet vasara buvo graži. Gaila, kad tą dieną dirbau.", "lang": "lt", "theme": "weather", "form": "one-liner" })), None, "w").await;
                assert_eq!(lt.0, 200);
                let stock = stock_of(&http(s, "GET", "/jokes/stock", None, None, "w").await.1);
                assert_eq!(
                    stock,
                    json!({
                        "in_stock": 2,
                        "target": STOCK_TARGET,
                        "need": STOCK_TARGET - 2,
                        "recent": [
                            { "text": "Šiemet vasara buvo graži. Gaila, kad tą dieną dirbau.", "lang": "lt", "theme": "weather", "form": "one-liner", "posted": null },
                            { "text": joke["text"], "lang": "en", "theme": "technology", "form": "one-liner", "posted": null },
                        ],
                    })
                );
                Ok(())
            },
        )
        .await;

        h.scenario("the stock shows the writer how each posted joke landed: its day and its votes", async |s| {
            let a: i32 = db::query!(
                "INSERT INTO jokes (text, norm, lang, theme, form, added_at, day, posted_at)
                 VALUES ('A posted one.', 'a posted one', 'en', 'work', 'one-liner', '2026-11-18T10:00:00Z', '2026-11-19', '2026-11-19T07:00:00Z') RETURNING id"
            )
            .scalar()
            .await?
            .expect("its id");
            db::query!("INSERT INTO jokes (text, norm, lang, theme, form, added_at) VALUES ('Not yet.', 'not yet', 'en', 'food', 'story', '2026-11-19T10:00:00Z')").insert().await?;
            db::query!(
                "INSERT INTO joke_votes (joke_id, user_id, kind, voted_at) VALUES
                 ({a}, 'x', 'fire', '2026-11-19T07:05:00Z'), ({a}, 'y', 'fire', '2026-11-19T07:06:00Z'), ({a}, 'z', 'mid', '2026-11-19T07:07:00Z')"
            )
            .insert()
            .await?;
            let stock = stock_of(&http(s, "GET", "/jokes/stock", None, None, "w").await.1);
            assert_eq!(
                stock["recent"],
                json!([
                    { "text": "Not yet.", "lang": "en", "theme": "food", "form": "story", "posted": null },
                    { "text": "A posted one.", "lang": "en", "theme": "work", "form": "one-liner", "posted": "2026-11-19", "votes": { "fire": 2, "mid": 1 } },
                ])
            );
            Ok(())
        })
        .await;

        h.scenario("no writer key configured: the joke routes are 404", async |s| {
            s.app.swap(AppConfig { news_writer_key: None, ..s.config().clone() });
            assert_eq!(http(s, "GET", "/jokes/stock", None, None, "w").await.0, 404);
            assert_eq!(http(s, "POST", "/jokes", Some(json!({ "text": "a", "lang": "en", "theme": "t", "form": "f" })), None, "w").await.0, 404);
            Ok(())
        })
        .await;
    });
}
