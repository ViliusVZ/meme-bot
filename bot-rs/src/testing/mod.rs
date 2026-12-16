//! The test harness (`bot/test`): the Node test environment, the test application, and the
//! pieces of `fx.ts` and `recorder.ts` ([`harness`], [`fake`], [`recorder`], [`compare`],
//! [`logs`], [`db`]). Test code may read the system time here (the recorder masks the database's
//! own `now()` against it); the bot's code may not.

pub mod compare;
pub mod db;
pub mod fake;
pub mod harness;
pub mod logs;
pub mod recorder;

use laravel::Application;
use laravel::foundation::ApplicationBuilder;

pub use self::fake::{Call, Reply, Route, channel_exists, lobby_only, no_voice_state};
pub use self::harness::{ClockMode, Harness, Options, Scenario, StillRunning, Stub};
use crate::config::{AppConfig, NEWS_AUDIENCE, RedditSource, Secret};

/// The public half of `ed25519_dalek::SigningKey::from_bytes(&[7; 32])`, for tests that sign.
pub const TEST_PUBLIC_KEY: &str = "ea4a6c63e29c520abef5507b132ec5f9954776aebebe7b92421eea691446d22c";

/// A database URL for files without a database (nothing connects to it).
const NO_DATABASE: &str = "postgres://none@127.0.0.1:1/none";

/// `testEnv` (bot/test/pg.ts) with a file's own variables, plus the framework's test settings.
#[must_use]
pub fn test_env(database_url: Option<&str>, over: &[(&str, &str)]) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = [
        ("APP_ENV", "testing"),
        ("APP_DEBUG", "true"),
        ("CACHE_STORE", "memory"),
        ("OTEL_SDK_DISABLED", "true"),
        ("QUEUE_CONNECTION", "sync"),
        ("WORKFLOW_STORE", "memory"),
        ("DB_CONNECTION", "postgres"),
        ("DISCORD_TOKEN", "x"),
        ("DISCORD_PUBLIC_KEY", "00"),
        ("DISCORD_APP_ID", "app"),
        ("INGEST_SECRET", "i"),
        ("ADMIN_SECRET", "a"),
        ("GUILD_ID", "guild"),
        ("CHANNEL_ID", "memes"),
        ("SUBREDDIT", "ProgrammerHumor"),
        ("POST_HOUR_UTC", "10"),
        ("GAME_CHANNEL_ID", "gn"),
        ("PLAYERS", "a,b,c"),
        ("TIMEZONE", "Europe/Vilnius"),
        ("GAME_POLL_HOUR", "17"),
        ("GAME_POLL_HOUR_WEEKEND", "14"),
        ("LOBBY_CHANNEL_ID", "lobby"),
        ("VOICE_CATEGORY_ID", "voice"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .collect();
    env.push(("DATABASE_URL".into(), database_url.unwrap_or(NO_DATABASE).to_owned()));
    for (k, v) in over {
        match env.iter_mut().find(|(x, _)| x == k) {
            Some(slot) => slot.1 = (*v).to_owned(),
            None => env.push(((*k).to_owned(), (*v).to_owned())),
        }
    }
    env
}

/// `configFromEnv` (bot/test/env.ts): the configuration the Node tests run with. It differs
/// from what the environment would give in a few places, on purpose: GHOST_CALLS defaults to
/// nobody, PRESENCES and BOT_VOICE are booleans ("true"), Reddit is never waited for, and the
/// app is always "meme-bot".
#[must_use]
pub fn config_from_env(env: &[(String, String)]) -> AppConfig {
    let get = |k: &str| env.iter().find(|(x, _)| x == k).map(|(_, v)| v.clone());
    let req = |k: &str| get(k).unwrap_or_default();
    let list = |text: String| -> Vec<String> { text.split(',').map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).collect() };
    let num = |k: &str| crate::config::js_number(&req(k));
    let flag = |k: &str| get(k).is_some_and(|v| v == "true" || v == "1" || v == "on");
    AppConfig {
        database_url: Secret::new(req("DATABASE_URL")),
        port: 3000.0,
        discord_token: Secret::new(req("DISCORD_TOKEN")),
        discord_public_key: req("DISCORD_PUBLIC_KEY"),
        discord_app_id: req("DISCORD_APP_ID"),
        ingest_secret: Secret::new(req("INGEST_SECRET")),
        admin_secret: Secret::new(req("ADMIN_SECRET")),
        guild_id: req("GUILD_ID"),
        channel_id: req("CHANNEL_ID"),
        subreddit: req("SUBREDDIT"),
        post_hour_utc: num("POST_HOUR_UTC"),
        game_channel_id: req("GAME_CHANNEL_ID"),
        players: list(req("PLAYERS")),
        ghost_calls: list(get("GHOST_CALLS").unwrap_or_default()),
        timezone: req("TIMEZONE"),
        game_poll_hour: num("GAME_POLL_HOUR"),
        game_poll_hour_weekend: num("GAME_POLL_HOUR_WEEKEND"),
        lobby_channel_id: req("LOBBY_CHANNEL_ID"),
        voice_category_id: req("VOICE_CATEGORY_ID"),
        alert_user_id: get("ALERT_USER_ID"),
        presences: flag("PRESENCES"),
        gemini_api_key: get("GEMINI_API_KEY").map(Secret::new),
        news_channel_id: get("NEWS_CHANNEL_ID"),
        news_subreddits: list(get("NEWS_SUBREDDITS").unwrap_or_else(|| "wowforever,classicwow,wow".into())),
        news_daily_posts: crate::config::js_number(&get("NEWS_DAILY_POSTS").unwrap_or_else(|| "3".into())),
        news_audience: NEWS_AUDIENCE.to_owned(),
        news_writer_key: get("NEWS_WRITER_KEY").map(Secret::new),
        news_backtest_post: get("NEWS_BACKTEST_POST").is_some_and(|v| v == "1"),
        news_reddit_gap_ms: 0,
        news_reddit_retry_ms: 0,
        reddit_source: RedditSource::Feeds,
        reddit_api_url: None,
        reddit_api_token: None,
        reddit_mailbox_url: None,
        reddit_mailbox_messages: None,
        reddit_mailbox_poll_ms: 1,
        reddit_mailbox_wait_ms: 200,
        bot_voice: flag("BOT_VOICE"),
        joke_channel_id: get("JOKE_CHANNEL_ID"),
        app_name: "meme-bot".into(),
        revision: "dev".into(),
        otlp_url: None,
    }
}

/// The application with this environment (and only it: `.env` isn't read).
pub fn configure_with(env: &[(String, String)]) -> ApplicationBuilder {
    crate::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .replace_env(laravel::config::Env::from_iter(env.iter().cloned()))
}

/// The test application for `#[laravel::test]`: the Node test environment, no database.
pub fn configure() -> ApplicationBuilder {
    configure_with(&test_env(None, &[("DISCORD_PUBLIC_KEY", TEST_PUBLIC_KEY)]))
}

/// A fresh test application.
#[must_use]
pub fn create() -> Application {
    configure().create()
}
