//! Port of `config.ts`: the environment as [`AppConfig`] (same names, defaults and required set;
//! every missing variable named at once), and the per-call [`Overrides`] the admin routes use.
//!
//! The variables reach us through the framework's environment ([`EnvSection`], one field per
//! variable, all optional strings), and [`AppConfig::load`] applies the Node rules: an empty value
//! counts as missing, numbers go through `Number(...)` (so they are `f64`, NaN included), lists
//! are split on commas and trimmed.

mod database;
pub use database::session_settings;

use std::future::Future;

use laravel::config::Section;

/// The environment is incomplete: startup fails, naming every missing variable at once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigMissing {
    pub missing: Vec<&'static str>,
}

impl std::fmt::Display for ConfigMissing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "missing environment: {}", self.missing.join(", "))
    }
}

impl std::error::Error for ConfigMissing {}

/// Who the news is written for, unless NEWS_AUDIENCE says otherwise.
pub const NEWS_AUDIENCE: &str = "three friends who play WoW: Forever together on EU realms a few evenings a week";
/// 65 s: Reddit's feeds allow one request a minute from the server, with a margin.
pub const REDDIT_GAP_MS: i64 = 65_000;
/// Reddit's edge now and then answers a 403 block page in short clusters; a few seconds later
/// the same request goes through.
pub const REDDIT_RETRY_403_MS: i64 = 5_000;
/// The mailbox (16 Dec): its answer looked at every 2 s, waited for 4 minutes.
pub const MAILBOX_POLL_MS: i64 = 2_000;
pub const MAILBOX_WAIT_MS: i64 = 240_000;

/// The required variables, in the order the error names them.
pub const REQUIRED: [&str; 12] = [
    "DATABASE_URL",
    "DISCORD_TOKEN",
    "DISCORD_PUBLIC_KEY",
    "DISCORD_APP_ID",
    "INGEST_SECRET",
    "ADMIN_SECRET",
    "GUILD_ID",
    "CHANNEL_ID",
    "GAME_CHANNEL_ID",
    "PLAYERS",
    "LOBBY_CHANNEL_ID",
    "VOICE_CATEGORY_ID",
];

/// Where Reddit comes from (newsfeeds.ts).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RedditSource {
    Feeds,
    Embed,
    Devvit,
    /// 📬 the Devvit app through a Discord mailbox (`mailbox.rs`, 16 Dec).
    Mailbox,
}

/// A secret: never printed (`Redacted`).
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    #[must_use]
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The value, for the one place that sends it.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<redacted>")
    }
}

/// `AppConfigShape`, field for field.
#[derive(Clone, Debug)]
pub struct AppConfig {
    pub database_url: Secret,
    pub port: f64,
    pub discord_token: Secret,
    pub discord_public_key: String,
    pub discord_app_id: String,
    pub ingest_secret: Secret,
    pub admin_secret: Secret,
    pub guild_id: String,
    /// #daily-memes
    pub channel_id: String,
    pub subreddit: String,
    pub post_hour_utc: f64,
    /// #game-night
    pub game_channel_id: String,
    pub players: Vec<String>,
    /// GHOST_CALLS: ids (digits only), or "none" for nobody.
    pub ghost_calls: Vec<String>,
    pub timezone: String,
    pub game_poll_hour: f64,
    pub game_poll_hour_weekend: f64,
    pub lobby_channel_id: String,
    pub voice_category_id: String,
    pub alert_user_id: Option<String>,
    pub presences: bool,
    pub gemini_api_key: Option<Secret>,
    pub news_channel_id: Option<String>,
    pub news_subreddits: Vec<String>,
    pub news_daily_posts: f64,
    pub news_audience: String,
    pub news_writer_key: Option<Secret>,
    pub news_backtest_post: bool,
    /// Not from the environment; the tests set it to 0.
    pub news_reddit_gap_ms: i64,
    /// The pause before the one retry of a Reddit 403 (fix round 5 Dec). Not from the
    /// environment; the tests set it to 0.
    pub news_reddit_retry_ms: i64,
    pub reddit_source: RedditSource,
    pub reddit_api_url: Option<String>,
    pub reddit_api_token: Option<Secret>,
    /// The mailbox's webhook URL (a secret) and this bot's `<request>,<answer>` message ids.
    pub reddit_mailbox_url: Option<Secret>,
    pub reddit_mailbox_messages: Option<String>,
    /// Not from the environment: how often the mailbox's answer is looked at, and how long it's
    /// waited for (the tests make both short).
    pub reddit_mailbox_poll_ms: i64,
    pub reddit_mailbox_wait_ms: i64,
    pub bot_voice: bool,
    pub joke_channel_id: Option<String>,
    pub app_name: String,
    pub revision: String,
    pub otlp_url: Option<String>,
}

impl AppConfig {
    /// `readConfig`: read every variable through `lookup`; an empty value counts as missing.
    ///
    /// # Errors
    ///
    /// [`ConfigMissing`] naming every required variable that's missing or empty.
    pub fn load(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigMissing> {
        let get = |name: &str| lookup(name).filter(|v| !v.is_empty());
        let missing: Vec<&'static str> = REQUIRED.iter().copied().filter(|k| get(k).is_none()).collect();
        if !missing.is_empty() {
            return Err(ConfigMissing { missing });
        }
        let req = |name: &str| get(name).expect("checked above");
        let or = |name: &str, fallback: &str| get(name).unwrap_or_else(|| fallback.to_owned());
        let list = |text: String| -> Vec<String> {
            text.split(',').map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).collect()
        };
        let reddit_source = match or("REDDIT_SOURCE", "feeds").as_str() {
            "devvit" => RedditSource::Devvit,
            "mailbox" => RedditSource::Mailbox,
            "embed" => RedditSource::Embed,
            _ => RedditSource::Feeds,
        };
        Ok(Self {
            database_url: Secret(req("DATABASE_URL")),
            port: js_number(&or("PORT", "3000")),
            discord_token: Secret(req("DISCORD_TOKEN")),
            discord_public_key: req("DISCORD_PUBLIC_KEY"),
            discord_app_id: req("DISCORD_APP_ID"),
            ingest_secret: Secret(req("INGEST_SECRET")),
            admin_secret: Secret(req("ADMIN_SECRET")),
            guild_id: req("GUILD_ID"),
            channel_id: req("CHANNEL_ID"),
            subreddit: or("SUBREDDIT", "ProgrammerHumor"),
            post_hour_utc: js_number(&or("POST_HOUR_UTC", "10")),
            game_channel_id: req("GAME_CHANNEL_ID"),
            players: list(req("PLAYERS")),
            ghost_calls: or("GHOST_CALLS", "747902984003780651")
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
                .map(str::to_owned)
                .collect(),
            timezone: or("TIMEZONE", "Europe/Vilnius"),
            game_poll_hour: js_number(&or("GAME_POLL_HOUR", "17")),
            game_poll_hour_weekend: js_number(&or("GAME_POLL_HOUR_WEEKEND", "14")),
            lobby_channel_id: req("LOBBY_CHANNEL_ID"),
            voice_category_id: req("VOICE_CATEGORY_ID"),
            alert_user_id: get("ALERT_USER_ID"),
            presences: or("PRESENCES", "") == "1",
            gemini_api_key: get("GEMINI_API_KEY").map(Secret),
            news_channel_id: get("NEWS_CHANNEL_ID"),
            news_subreddits: or("NEWS_SUBREDDITS", "wowforever,classicwow,wow")
                .split(',')
                .map(|s| strip_subreddit_prefix(s.trim()).to_owned())
                .filter(|s| !s.is_empty())
                .collect(),
            news_daily_posts: js_number(&or("NEWS_DAILY_POSTS", "3")),
            news_audience: or("NEWS_AUDIENCE", NEWS_AUDIENCE),
            news_writer_key: get("NEWS_WRITER_KEY").map(Secret),
            news_backtest_post: or("NEWS_BACKTEST_POST", "") == "1",
            news_reddit_gap_ms: REDDIT_GAP_MS,
            news_reddit_retry_ms: REDDIT_RETRY_403_MS,
            reddit_source,
            reddit_api_url: get("REDDIT_API_URL"),
            reddit_api_token: get("REDDIT_API_TOKEN").map(Secret),
            reddit_mailbox_url: get("REDDIT_MAILBOX_URL").map(Secret),
            reddit_mailbox_messages: get("REDDIT_MAILBOX_MESSAGES"),
            reddit_mailbox_poll_ms: MAILBOX_POLL_MS,
            reddit_mailbox_wait_ms: MAILBOX_WAIT_MS,
            bot_voice: or("BOT_VOICE", "off") == "on",
            joke_channel_id: get("JOKE_CHANNEL_ID"),
            app_name: or("APP_NAME", "meme-bot"),
            revision: or("REVISION", "dev"),
            otlp_url: get("OTLP_URL"),
        })
    }

    /// From the framework's environment.
    ///
    /// # Errors
    ///
    /// [`ConfigMissing`], as [`AppConfig::load`].
    pub fn from_section(env: &EnvSection) -> Result<Self, ConfigMissing> {
        Self::load(|name| env.get(name))
    }
}

/// `.replace(/^\/?r\//, "")`
fn strip_subreddit_prefix(s: &str) -> &str {
    let rest = s.strip_prefix('/').unwrap_or(s);
    rest.strip_prefix("r/").unwrap_or(s)
}

/// JavaScript's `Number(text)` for the forms an environment variable takes: trimmed decimal (or
/// `0x`/`0o`/`0b`), `""` is 0, anything else is NaN.
#[must_use]
pub fn js_number(text: &str) -> f64 {
    let t = text.trim();
    if t.is_empty() {
        return 0.0;
    }
    for (prefix, radix) in [("0x", 16), ("0X", 16), ("0o", 8), ("0O", 8), ("0b", 2), ("0B", 2)] {
        if let Some(digits) = t.strip_prefix(prefix) {
            return u64::from_str_radix(digits, radix).map_or(f64::NAN, |n| n as f64);
        }
    }
    match t {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    let valid = t.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-'));
    if valid { t.parse().unwrap_or(f64::NAN) } else { f64::NAN }
}

/// Every variable `config.ts` reads (§3.3).
pub const VARIABLES: [&str; 38] = ["DATABASE_URL", "PORT", "DISCORD_TOKEN", "DISCORD_PUBLIC_KEY", "DISCORD_APP_ID", "INGEST_SECRET", "ADMIN_SECRET", "GUILD_ID", "CHANNEL_ID", "SUBREDDIT", "POST_HOUR_UTC", "GAME_CHANNEL_ID", "PLAYERS", "GHOST_CALLS", "TIMEZONE", "GAME_POLL_HOUR", "GAME_POLL_HOUR_WEEKEND", "LOBBY_CHANNEL_ID", "VOICE_CATEGORY_ID", "ALERT_USER_ID", "PRESENCES", "GEMINI_API_KEY", "NEWS_CHANNEL_ID", "NEWS_SUBREDDITS", "NEWS_DAILY_POSTS", "NEWS_AUDIENCE", "NEWS_WRITER_KEY", "NEWS_BACKTEST_POST", "REDDIT_SOURCE", "REDDIT_API_URL", "REDDIT_API_TOKEN", "REDDIT_MAILBOX_URL", "REDDIT_MAILBOX_MESSAGES", "BOT_VOICE", "JOKE_CHANNEL_ID", "APP_NAME", "REVISION", "OTLP_URL"];

/// Every variable `config.ts` reads, as the framework hands it over. Its Debug names the
/// variables that are set, never their values (several are secrets).
#[derive(Clone, Section)]
pub struct EnvSection {
    #[env("DATABASE_URL")]
    pub database_url: Option<String>,
    #[env("PORT")]
    pub port: Option<String>,
    #[env("DISCORD_TOKEN")]
    pub discord_token: Option<String>,
    #[env("DISCORD_PUBLIC_KEY")]
    pub discord_public_key: Option<String>,
    #[env("DISCORD_APP_ID")]
    pub discord_app_id: Option<String>,
    #[env("INGEST_SECRET")]
    pub ingest_secret: Option<String>,
    #[env("ADMIN_SECRET")]
    pub admin_secret: Option<String>,
    #[env("GUILD_ID")]
    pub guild_id: Option<String>,
    #[env("CHANNEL_ID")]
    pub channel_id: Option<String>,
    #[env("SUBREDDIT")]
    pub subreddit: Option<String>,
    #[env("POST_HOUR_UTC")]
    pub post_hour_utc: Option<String>,
    #[env("GAME_CHANNEL_ID")]
    pub game_channel_id: Option<String>,
    #[env("PLAYERS")]
    pub players: Option<String>,
    #[env("GHOST_CALLS")]
    pub ghost_calls: Option<String>,
    #[env("TIMEZONE")]
    pub timezone: Option<String>,
    #[env("GAME_POLL_HOUR")]
    pub game_poll_hour: Option<String>,
    #[env("GAME_POLL_HOUR_WEEKEND")]
    pub game_poll_hour_weekend: Option<String>,
    #[env("LOBBY_CHANNEL_ID")]
    pub lobby_channel_id: Option<String>,
    #[env("VOICE_CATEGORY_ID")]
    pub voice_category_id: Option<String>,
    #[env("ALERT_USER_ID")]
    pub alert_user_id: Option<String>,
    #[env("PRESENCES")]
    pub presences: Option<String>,
    #[env("GEMINI_API_KEY")]
    pub gemini_api_key: Option<String>,
    #[env("NEWS_CHANNEL_ID")]
    pub news_channel_id: Option<String>,
    #[env("NEWS_SUBREDDITS")]
    pub news_subreddits: Option<String>,
    #[env("NEWS_DAILY_POSTS")]
    pub news_daily_posts: Option<String>,
    #[env("NEWS_AUDIENCE")]
    pub news_audience: Option<String>,
    #[env("NEWS_WRITER_KEY")]
    pub news_writer_key: Option<String>,
    #[env("NEWS_BACKTEST_POST")]
    pub news_backtest_post: Option<String>,
    #[env("REDDIT_SOURCE")]
    pub reddit_source: Option<String>,
    #[env("REDDIT_API_URL")]
    pub reddit_api_url: Option<String>,
    #[env("REDDIT_API_TOKEN")]
    pub reddit_api_token: Option<String>,
    #[env("REDDIT_MAILBOX_URL")]
    pub reddit_mailbox_url: Option<String>,
    #[env("REDDIT_MAILBOX_MESSAGES")]
    pub reddit_mailbox_messages: Option<String>,
    #[env("BOT_VOICE")]
    pub bot_voice: Option<String>,
    #[env("JOKE_CHANNEL_ID")]
    pub joke_channel_id: Option<String>,
    #[env("APP_NAME")]
    pub app_name: Option<String>,
    #[env("REVISION")]
    pub revision: Option<String>,
    #[env("OTLP_URL")]
    pub otlp_url: Option<String>,
}

impl EnvSection {
    /// One variable by its name.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<String> {
        let v = match name {
            "DATABASE_URL" => &self.database_url,
            "PORT" => &self.port,
            "DISCORD_TOKEN" => &self.discord_token,
            "DISCORD_PUBLIC_KEY" => &self.discord_public_key,
            "DISCORD_APP_ID" => &self.discord_app_id,
            "INGEST_SECRET" => &self.ingest_secret,
            "ADMIN_SECRET" => &self.admin_secret,
            "GUILD_ID" => &self.guild_id,
            "CHANNEL_ID" => &self.channel_id,
            "SUBREDDIT" => &self.subreddit,
            "POST_HOUR_UTC" => &self.post_hour_utc,
            "GAME_CHANNEL_ID" => &self.game_channel_id,
            "PLAYERS" => &self.players,
            "GHOST_CALLS" => &self.ghost_calls,
            "TIMEZONE" => &self.timezone,
            "GAME_POLL_HOUR" => &self.game_poll_hour,
            "GAME_POLL_HOUR_WEEKEND" => &self.game_poll_hour_weekend,
            "LOBBY_CHANNEL_ID" => &self.lobby_channel_id,
            "VOICE_CATEGORY_ID" => &self.voice_category_id,
            "ALERT_USER_ID" => &self.alert_user_id,
            "PRESENCES" => &self.presences,
            "GEMINI_API_KEY" => &self.gemini_api_key,
            "NEWS_CHANNEL_ID" => &self.news_channel_id,
            "NEWS_SUBREDDITS" => &self.news_subreddits,
            "NEWS_DAILY_POSTS" => &self.news_daily_posts,
            "NEWS_AUDIENCE" => &self.news_audience,
            "NEWS_WRITER_KEY" => &self.news_writer_key,
            "NEWS_BACKTEST_POST" => &self.news_backtest_post,
            "REDDIT_SOURCE" => &self.reddit_source,
            "REDDIT_API_URL" => &self.reddit_api_url,
            "REDDIT_API_TOKEN" => &self.reddit_api_token,
            "REDDIT_MAILBOX_URL" => &self.reddit_mailbox_url,
            "REDDIT_MAILBOX_MESSAGES" => &self.reddit_mailbox_messages,
            "BOT_VOICE" => &self.bot_voice,
            "JOKE_CHANNEL_ID" => &self.joke_channel_id,
            "APP_NAME" => &self.app_name,
            "REVISION" => &self.revision,
            "OTLP_URL" => &self.otlp_url,
            _ => return None,
        };
        v.clone()
    }
}

impl std::fmt::Debug for EnvSection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let set: Vec<&str> = VARIABLES.iter().copied().filter(|name| self.get(name).is_some()).collect();
        f.debug_struct("EnvSection").field("set", &set).finish()
    }
}

// ---------------------------------------------------------------- per-call overrides

/// Per-call overrides (the admin routes): `quiet` sends nothing that notifies anyone, and
/// `players` stands in for the trio. Read at call time through [`Overrides::current`]; work
/// started in the background carries them along (`background` does that for you).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Overrides {
    pub quiet: bool,
    pub players: Option<Vec<String>>,
}

/// A change to the overrides; unset fields keep the outer call's value.
#[derive(Clone, Debug, Default)]
pub struct OverrideChange {
    pub quiet: Option<bool>,
    pub players: Option<Vec<String>>,
}

tokio::task_local! {
    static OVERRIDES: Overrides;
}

impl Overrides {
    /// The overrides of the running call (none outside an admin call).
    #[must_use]
    pub fn current() -> Self {
        OVERRIDES.try_with(Clone::clone).unwrap_or_default()
    }

    /// Run `work` with these overrides.
    pub async fn scope<F: Future>(self, work: F) -> F::Output {
        OVERRIDES.scope(self, work).await
    }
}

/// `laravel::task::spawn` that keeps the caller's overrides (Effect's forked fibers inherited them;
/// a plain spawned task starts without): a quiet admin call stays quiet in everything it starts.
pub fn spawn<F>(work: F) -> tokio::task::JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    laravel::task::spawn(Overrides::current().scope(work))
}

/// `withOverrides`: run `work` with some overrides changed and the rest kept.
pub async fn with_overrides<F: Future>(change: OverrideChange, work: F) -> F::Output {
    let mut o = Overrides::current();
    if let Some(quiet) = change.quiet {
        o.quiet = quiet;
    }
    if let Some(players) = change.players {
        o.players = Some(players);
    }
    o.scope(work).await
}

/// `players`: the stand-ins of an admin call, or the trio.
#[must_use]
pub fn players(config: &AppConfig) -> Vec<String> {
    Overrides::current().players.unwrap_or_else(|| config.players.clone())
}

/// `allowedMentions`: nobody on a quiet call, else these people.
#[must_use]
pub fn allowed_mentions(users: &[String]) -> serde_json::Value {
    if Overrides::current().quiet {
        serde_json::json!({ "parse": [] })
    } else {
        serde_json::json!({ "users": users })
    }
}

/// `quiet`: whether this call must not notify anyone.
#[must_use]
pub fn quiet() -> bool {
    Overrides::current().quiet
}

/// `OtlpLive` (runtime.ts): OTLP_URL is the one switch for exporting, here to the framework's own
/// OpenTelemetry exporter. Set: traces go to `{OTLP_URL}/v1/traces` under APP_NAME and REVISION.
/// Unset: the exporter is off, whatever other OTEL_* variables say.
///
/// The framework exports traces only (log lines become span events), over HTTP with protobuf;
/// the Node bot exported spans, logs and metrics as OTLP JSON. A declared difference.
#[must_use]
pub fn otel_env(lookup: impl Fn(&str) -> Option<String>) -> Vec<(String, String)> {
    let get = |k: &str| lookup(k).filter(|v| !v.is_empty());
    let Some(url) = get("OTLP_URL") else {
        return vec![("OTEL_SDK_DISABLED".into(), "true".into())];
    };
    vec![
        ("OTEL_SDK_DISABLED".into(), "false".into()),
        ("OTEL_EXPORTER_OTLP_ENDPOINT".into(), url),
        ("OTEL_SERVICE_NAME".into(), get("APP_NAME").unwrap_or_else(|| "meme-bot".into())),
        ("OTEL_RESOURCE_ATTRIBUTES".into(), format!("service.version={}", get("REVISION").unwrap_or_else(|| "dev".into()))),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn js_number_matches_node() {
        assert_eq!(js_number(" 17 "), 17.0);
        assert_eq!(js_number("0x10"), 16.0);
        assert!(js_number("abc").is_nan());
        assert!(js_number("1_0").is_nan());
        assert_eq!(js_number("2.5"), 2.5);
    }

    #[test]
    fn subreddit_prefixes_are_stripped() {
        assert_eq!(strip_subreddit_prefix("/r/wow"), "wow");
        assert_eq!(strip_subreddit_prefix("r/wow"), "wow");
        assert_eq!(strip_subreddit_prefix("/wow"), "/wow");
    }
}
