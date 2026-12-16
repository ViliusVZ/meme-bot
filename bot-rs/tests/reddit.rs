//! Port of `bot/test/reddit.test.ts`: the Reddit feed parser, on a real copy of the feed (the Node
//! file's fixture), and how often the pool is refilled from it.

use std::sync::Arc;
use std::time::Duration;

use app::alerts::Alerts;
use app::clock::{Clock, parse_ms};
use app::config::{AppConfig, RedditSource, Secret};
use app::newsfeeds::RedditNews;
use app::outbound::Outbound;
use app::reddit::{Incoming, MemePool, Reddit, parse_feed};
use app::settings;
use app::testing::{Call, ClockMode, Harness, Options, Reply, Scenario, Stub};
use regex::Regex;
use serde_json::{Value, json};

fn feed() -> String {
    std::fs::read_to_string("../bot/test/fixtures/feed.xml").expect("the Node fixture")
}

/// A deploy: a Reddit with no state of its own (what it remembers is in the database).
async fn deploy(s: &Scenario) -> Reddit {
    let config: AppConfig = (*s.service::<AppConfig>().await).clone();
    let clock: Clock = (*s.service::<Clock>().await).clone();
    let outbound: Arc<dyn Outbound> = s.service::<dyn Outbound>().await.into();
    let news = Arc::new(RedditNews::new(&config, outbound.clone(), clock.clone()));
    Reddit::new(config, clock, outbound, news, s.service::<Alerts>().await.into(), None)
}

/// A deploy whose refill stores what it finds in the meme pool (WP3's memes.rs), as the app wires it.
async fn deploy_pooled(s: &Scenario) -> Reddit {
    let config: AppConfig = (*s.service::<AppConfig>().await).clone();
    let clock: Clock = (*s.service::<Clock>().await).clone();
    let outbound: Arc<dyn Outbound> = s.service::<dyn Outbound>().await.into();
    let news = Arc::new(RedditNews::new(&config, outbound.clone(), clock.clone()));
    let pool: Arc<dyn MemePool> = s.service::<dyn MemePool>().await.into();
    Reddit::new(config, clock, outbound, news, s.service::<Alerts>().await.into(), Some(pool))
}

/// A deploy reading the week from our Devvit app's API (`REDDIT_SOURCE=devvit`).
async fn deploy_devvit(s: &Scenario) -> Reddit {
    let mut config: AppConfig = (*s.service::<AppConfig>().await).clone();
    config.reddit_source = RedditSource::Devvit;
    config.reddit_api_url = Some("https://devvit.test/external/read".into());
    config.reddit_api_token = Some(Secret::new("t"));
    let clock: Clock = (*s.service::<Clock>().await).clone();
    let outbound: Arc<dyn Outbound> = s.service::<dyn Outbound>().await.into();
    let news = Arc::new(RedditNews::new(&config, outbound.clone(), clock.clone()));
    Reddit::new(config, clock, outbound, news, s.service::<Alerts>().await.into(), None)
}

fn reddit_calls(s: &Scenario) -> usize {
    s.calls().iter().filter(|c| c.path.contains("reddit.com")).count()
}

/// `vi.waitFor` under the old fake Date: the clock creeps 50 ms before every check, checks every
/// 50 ms (real), for up to a second.
async fn wait_for(s: &Scenario, check: impl AsyncFn() -> bool) {
    // a forked fiber starts before the test's next step (Effect's scheduler): the refill's first
    // save reads the clock before it creeps
    tokio::task::yield_now().await;
    for i in 0.. {
        let now = s.service::<Clock>().await.now_ms();
        s.set_time(&app::clock::iso(now + 50)).await;
        if check().await || i >= 20 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn refill_value() -> Option<Value> {
    settings::get("reddit_refill").await.ok().flatten()
}

fn options() -> Options {
    Options {
        discord: Some(Stub {
            answer: Some(Arc::new(|c: &Call, _id: &mut dyn FnMut() -> String| {
                if c.path.contains("reddit.com") {
                    Reply::text(403, "blocked")
                } else if c.path.ends_with("/users/@me/channels") {
                    Reply::json(json!({ "id": "dm" }))
                } else {
                    Reply::json(json!({ "id": "m" }))
                }
            })),
            ..Stub::default()
        }),
        clock: ClockMode::At("2026-11-09T12:00:00Z"),
        ..Options::default()
    }
}

#[test]
fn reddit() {
    Harness::run("reddit.test.json", options(), async |h| {
        h.scenario("image posts come out ranked, with titles decoded", async |_| {
            let memes = parse_feed(&feed());
            assert!(memes.len() > 20, "{}", memes.len());
            let id = Regex::new(r"^t3_\w+$").unwrap();
            let image = Regex::new(r"^https://i\.redd\.it/.+\.(png|jpe?g|gif|webp)$").unwrap();
            let link = Regex::new(r"^https://www\.reddit\.com/r/ProgrammerHumor/comments/").unwrap();
            let published = Regex::new(r"^[0-9]{4}-[0-9][0-9]-[0-9][0-9]T").unwrap();
            let raw = Regex::new(r"&(amp|quot|#[0-9]+);").unwrap();
            for m in &memes {
                assert!(id.is_match(&m.id), "{}", m.id);
                assert!(image.is_match(&m.image), "{}", m.image);
                assert!(link.is_match(&m.link), "{}", m.link);
                assert!(m.author.starts_with("/u/"), "{}", m.author);
                assert!(published.is_match(&m.published), "{}", m.published);
                assert!(!raw.is_match(&m.title), "{}", m.title);
            }
            let ranks: Vec<i64> = memes.iter().map(|m| m.rank).collect();
            let mut sorted = ranks.clone();
            sorted.sort_unstable();
            assert_eq!(ranks, sorted); // feed order kept; videos etc. leave gaps
            Ok(())
        })
        .await;

        h.scenario("a feed with a single entry still parses", async |_| {
            let xml = r#"<?xml version="1.0"?><feed xmlns="http://www.w3.org/2005/Atom"><entry><author><name>/u/x</name></author>
    <content type="html">&lt;a href=&quot;https://i.redd.it/abc.png&quot;&gt;[link]&lt;/a&gt;</content>
    <id>t3_abc</id><link href="https://www.reddit.com/r/ProgrammerHumor/comments/abc/x/" /><published>2026-11-04T10:00:00+00:00</published>
    <title>Tom &amp;amp; Jerry &amp;#39;s code</title></entry></feed>"#;
            assert_eq!(
                parse_feed(xml),
                vec![Incoming {
                    id: "t3_abc".into(),
                    title: "Tom & Jerry 's code".into(),
                    image: "https://i.redd.it/abc.png".into(),
                    link: "https://www.reddit.com/r/ProgrammerHumor/comments/abc/x/".into(),
                    author: "/u/x".into(),
                    published: "2026-11-04T10:00:00+00:00".into(),
                    rank: 1,
                }]
            );
            Ok(())
        })
        .await;

        // WP3
        h.scenario("a restart doesn't fetch again: the last refill's time is in the database", async |s| {
            let feed = feed();
            s.answer_with(move |c| c.path.contains("reddit.com").then(|| Reply::text(200, &feed)));
            let t = parse_ms("2026-11-09T12:00:00Z");
            s.set_time("2026-11-09T12:00:00Z").await;
            let mut reddit = deploy_pooled(s).await;
            assert_eq!(reddit.maybe_refill().await?.to_json(), json!({ "refilling": true }));
            wait_for(s, async || !reddit.refilling()).await;
            let ok = async || refill_value().await.and_then(|v| v["ok"].as_i64()).unwrap_or(0);
            wait_for(s, async || ok().await > 0).await;
            assert!(ok().await - t < 1000, "{}", ok().await - t); // (fake time creeps while waiting)
            assert_eq!(reddit_calls(s), 1);
            assert_eq!(reddit.maybe_refill().await?.to_json(), json!({})); // not due again for 6 hours
            reddit = deploy_pooled(s).await; // a deploy
            assert_eq!(reddit.maybe_refill().await?.to_json(), json!({}));
            assert_eq!(reddit_calls(s), 1);
            // 6 hours on, it's due (restarted or not)
            s.set_time("2026-11-09T18:00:01Z").await;
            reddit = deploy_pooled(s).await;
            assert_eq!(reddit.maybe_refill().await?.to_json(), json!({ "refilling": true }));
            wait_for(s, async || !reddit.refilling()).await;
            assert_eq!(reddit_calls(s), 2);
            Ok(())
        })
        .await;

        h.scenario("a failed refill waits 10 minutes before trying again, also across a restart", async |s| {
            settings::delete("reddit_refill").await?;
            let start = "2026-11-10T12:00:00Z";
            s.set_time(start).await;
            let mut reddit = deploy(s).await;
            assert_eq!(reddit.maybe_refill().await?.to_json(), json!({ "refilling": true }));
            wait_for(s, async || !reddit.refilling()).await;
            wait_for(s, async || refill_value().await.is_some_and(|v| v["ok"] == json!(0) && v["tried"] == json!(parse_ms(start)))).await;
            assert_eq!(refill_value().await.map(|v| (v["ok"].clone(), v["tried"].clone())), Some((json!(0), json!(parse_ms(start)))));
            reddit = deploy(s).await;
            s.set_time("2026-11-10T12:05:00Z").await;
            assert_eq!(reddit.maybe_refill().await?.to_json(), json!({}));
            s.set_time("2026-11-10T12:10:01Z").await;
            assert_eq!(reddit.maybe_refill().await?.to_json(), json!({ "refilling": true }));
            wait_for(s, async || !reddit.refilling()).await;
            let fetches = s.calls().iter().filter(|c| c.path.contains("reddit.com")).count();
            assert_eq!(fetches, 2);
            Ok(())
        })
        .await;

        h.scenario("a failed refill DMs only once the pool has gone 12 hours without fresh memes", async |s| {
            let alerts = s.service::<Alerts>().await;
            alerts.set_owner(Some("owner".into()));
            let ok = parse_ms("2026-11-11T01:00:00Z");
            let refill_from = async |now: &str, devvit: bool| -> laravel::Result<()> {
                let value = json!({ "ok": ok, "tried": ok });
                if !settings::replace("reddit_refill", &value).await? {
                    settings::claim("reddit_refill", &value).await?;
                }
                s.set_time(now).await;
                let reddit = if devvit { deploy_devvit(s).await } else { deploy(s).await };
                assert_eq!(reddit.maybe_refill().await?.to_json(), json!({ "refilling": true }));
                wait_for(s, async || !reddit.refilling()).await;
                alerts.settle().await;
                Ok(())
            };
            let dms = || s.calls().into_iter().filter(|c| c.path == "/channels/dm/messages").map(|c| c.body_str("content").unwrap_or_default().to_owned()).collect::<Vec<_>>();
            refill_from("2026-11-11T08:00:00Z", false).await?; // 7 h since the last good one: only logged
            assert_eq!(dms(), Vec::<String>::new());
            // 16 Dec, deliberate: Reddit refusing us with 403 (every logged-out request since 15 Dec;
            // the owner knows) is logged as a failure at 12 h, never DMed, also after a restart
            refill_from("2026-11-11T13:00:01Z", false).await?;
            refill_from("2026-11-11T13:10:02Z", false).await?;
            assert_eq!(dms(), Vec::<String>::new());
            let logs = s.logs().join("\n");
            assert_eq!(logs.matches("fetching memes from Reddit failed").count(), 2, "{logs}");
            assert!(logs.contains("Error: reddit 403"), "{logs}");
            // any other refusal is worth a DM at 12 h
            s.answer_with(|c| c.path.contains("reddit.com").then(|| Reply::text(404, "gone")));
            refill_from("2026-11-11T13:20:03Z", false).await?;
            let sent = dms();
            assert_eq!(sent.len(), 1);
            assert!(sent[0].contains("**fetching memes from Reddit** failed"), "{}", sent[0]);
            assert!(sent[0].contains("Error: reddit 404"), "{}", sent[0]);
            assert!(sent[0].contains(&format!("no fresh memes since <t:{}:R>", ok / 1000)), "{}", sent[0]);
            // the Devvit API's own 403 isn't Reddit refusing us: it DMs
            s.answer_with(|c| c.path.contains("devvit.test").then(|| Reply::text(403, "no")));
            refill_from("2026-11-11T16:30:04Z", true).await?;
            let sent = dms();
            assert_eq!(sent.len(), 2, "{sent:?}");
            assert!(sent[1].contains("Error: reddit 403"), "{}", sent[1]);
            Ok(())
        })
        .await;

        // WP3
        h.scenario("Reddit's busy answers are tried again: 1 s after a 503, then the 429's reset plus 2 s; a 404 is final", async |s| {
            let feed = feed();
            let at = Arc::new(std::sync::Mutex::new(Vec::<std::time::Instant>::new()));
            let answers = Arc::new(std::sync::Mutex::new(std::collections::VecDeque::from([
                Reply::text(503, "busy"),
                Reply::Headers { status: 429, body: b"slow down".to_vec(), headers: vec![("x-ratelimit-reset".into(), "1".into())] },
                Reply::text(200, &feed),
            ])));
            let (at2, answers2) = (at.clone(), answers.clone());
            s.answer_with(move |c| {
                if !c.path.contains("reddit.com") {
                    return None;
                }
                at2.lock().unwrap().push(std::time::Instant::now());
                answers2.lock().unwrap().pop_front()
            });
            s.set_time("2026-11-12T12:00:00Z").await;
            settings::delete("reddit_refill").await?;
            let reddit = deploy_pooled(s).await;
            // waits on real timers (the frozen clock's sleeps are real: the stored refill time stays put)
            let idle = async || {
                for _ in 0..500 {
                    if !reddit.refilling() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                assert!(!reddit.refilling());
            };
            assert_eq!(reddit.maybe_refill().await?.to_json(), json!({ "refilling": true }));
            idle().await;
            let times = at.lock().unwrap().clone();
            assert_eq!(times.len(), 3);
            let gaps = [times[1] - times[0], times[2] - times[1]];
            assert!(gaps[0] >= Duration::from_millis(990) && gaps[0] < Duration::from_millis(1500), "{gaps:?}");
            assert!(gaps[1] >= Duration::from_millis(2990) && gaps[1] < Duration::from_millis(3500), "{gaps:?}");
            // a refusal Reddit means is final: one try, and the next one is 10 minutes away
            at.lock().unwrap().clear();
            answers.lock().unwrap().push_back(Reply::text(404, "gone"));
            s.set_time("2026-11-12T18:00:01Z").await;
            assert_eq!(reddit.maybe_refill().await?.to_json(), json!({ "refilling": true }));
            idle().await;
            assert_eq!(at.lock().unwrap().len(), 1);
            Ok(())
        })
        .await;
    });
}
