//! Port of `bot/test/config.test.ts`: every missing variable named at once, secrets that can't be
//! printed, and the per-call overrides of the admin routes reaching deep code and background work.
//!
//! `loadConfig` (the old `Env` bridge of the Node tests) has no Rust counterpart: its halves of
//! the first two scenarios are left out.

use std::time::Duration;

use app::background::Background;
use app::config::{AppConfig, EnvSection, OverrideChange, Overrides, allowed_mentions, players, quiet, with_overrides};
use app::discord::DiscordApi;
use app::testing::{Harness, Options, Stub};
use serde_json::json;

const FULL: [(&str, &str); 13] = [
    ("DATABASE_URL", "postgres://bot:pg-secret-pw@db/meme_bot"),
    ("DISCORD_TOKEN", "discord-secret-token"),
    ("DISCORD_PUBLIC_KEY", "ab12"),
    ("DISCORD_APP_ID", "app"),
    ("INGEST_SECRET", "ingest-secret"),
    ("ADMIN_SECRET", "admin-secret"),
    ("GUILD_ID", "g"),
    ("CHANNEL_ID", "c"),
    ("GAME_CHANNEL_ID", "gn"),
    ("PLAYERS", "a, b,c"),
    ("LOBBY_CHANNEL_ID", "l"),
    ("VOICE_CATEGORY_ID", "v"),
    ("GEMINI_API_KEY", "gemini-secret"),
];

fn from(env: &[(&str, &str)]) -> Result<AppConfig, app::config::ConfigMissing> {
    AppConfig::load(|k| env.iter().find(|(x, _)| *x == k).map(|(_, v)| (*v).to_owned()))
}

fn strings(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| (*s).to_owned()).collect()
}

#[test]
fn config() {
    let options = Options { db: false, discord: Some(Stub { first_id: 100, ..Stub::default() }), ..Options::default() };
    Harness::run("config.test.json", options, async |h| {
        h.scenario("every missing variable is named in one message, as before", async |_| {
            let e = from(&[("GUILD_ID", "g"), ("PLAYERS", "")]).unwrap_err();
            assert_eq!(
                e.to_string(),
                "missing environment: DATABASE_URL, DISCORD_TOKEN, DISCORD_PUBLIC_KEY, DISCORD_APP_ID, INGEST_SECRET, ADMIN_SECRET, CHANNEL_ID, GAME_CHANNEL_ID, PLAYERS, LOBBY_CHANNEL_ID, VOICE_CATEGORY_ID"
            );
            // and through the framework's environment, as startup reads it
            let env: Vec<(String, String)> = vec![("GUILD_ID".into(), "g".into())];
            let app = laravel::Application::configure().for_testing(env!("CARGO_MANIFEST_DIR")).replace_env(laravel::config::Env::from_iter(env)).create();
            let e = AppConfig::from_section(app.config().section::<EnvSection>()).unwrap_err();
            assert!(e.to_string().starts_with("missing environment: DATABASE_URL, DISCORD_TOKEN"), "{e}");
            Ok(())
        })
        .await;

        h.scenario("defaults, numbers and the player list; the old Env keeps its strings", async |_| {
            let c = from(&FULL).unwrap();
            assert_eq!((c.port, c.post_hour_utc, c.game_poll_hour, c.game_poll_hour_weekend), (3000.0, 10.0, 17.0, 14.0));
            assert_eq!((c.timezone.as_str(), c.subreddit.as_str()), ("Europe/Vilnius", "ProgrammerHumor"));
            assert_eq!(c.players, strings(&["a", "b", "c"]));
            assert_eq!((c.alert_user_id.clone(), c.presences), (None, false));
            let mut on = FULL.to_vec();
            on.extend([("PRESENCES", "1"), ("ALERT_USER_ID", "")]);
            let c = from(&on).unwrap();
            assert_eq!((c.presences, c.alert_user_id), (true, None));
            Ok(())
        })
        .await;

        h.scenario("a secret never appears in logs or when the config is printed", async |s| {
            let c = from(&FULL).unwrap();
            tracing::info!(config = ?c, token = ?c.discord_token, "config");
            let env: Vec<(String, String)> = FULL.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
            let app = laravel::Application::configure().for_testing(env!("CARGO_MANIFEST_DIR")).replace_env(laravel::config::Env::from_iter(env)).create();
            let section = format!("{:?}", app.config().section::<EnvSection>());
            let lines = s.logs().join("\n");
            let printed = [format!("{c:?}"), format!("{c:#?}"), format!("{:?}", c.database_url), format!("{:?}", c.ingest_secret), section, lines.clone()].join("\n");
            for secret in ["pg-secret-pw", "discord-secret-token", "ingest-secret", "admin-secret", "gemini-secret"] {
                assert!(!printed.contains(secret), "{secret} printed");
            }
            assert!(lines.contains("<redacted>"), "{lines}");
            assert_eq!(c.discord_token.expose(), "discord-secret-token"); // still usable where it's needed
            Ok(())
        })
        .await;

        h.scenario("overrides reach background work: a quiet call's deferred ping is quiet too", async |s| {
            // what an admin route does: the override around the call; the call defers work
            let background = s.service::<Background>().await;
            let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let clock = s.service::<app::clock::Clock>().await;
            let deferred = |seen: std::sync::Arc<std::sync::Mutex<Vec<bool>>>, clock: app::clock::Clock| async move {
                clock.sleep(Duration::from_millis(20)).await;
                seen.lock().unwrap().push(quiet());
                Ok::<(), app::alerts::Problem>(())
            };
            with_overrides(OverrideChange { quiet: Some(true), ..Default::default() }, async {
                background.run("deferred", deferred(seen.clone(), (*clock).clone()));
            })
            .await;
            background.run("outside the call", deferred(seen.clone(), (*clock).clone()));
            assert_eq!(background.drain(Duration::from_secs(5)).await, 0);
            let mut seen = seen.lock().unwrap().clone();
            seen.sort_unstable();
            assert_eq!(seen, vec![false, true]);
            Ok(())
        })
        .await;

        h.scenario("overrides reach background work: a quiet call's deferred ping goes out with no mentions", async |s| {
            let background = s.service::<Background>().await;
            let defer = async || {
                let discord = s.service::<dyn DiscordApi>().await;
                let clock = (*s.service::<app::clock::Clock>().await).clone();
                background.run("the ping", async move {
                    clock.sleep(Duration::from_millis(20)).await;
                    let body = json!({ "content": "<@a> it's on!", "allowed_mentions": allowed_mentions(&["a".into()]) });
                    discord.create_message("gn", body).await.map(|_| ())
                });
            };
            with_overrides(OverrideChange { quiet: Some(true), ..Default::default() }, defer()).await;
            defer().await; // the same, not quiet
            background.drain(Duration::from_secs(5)).await;
            let pings: Vec<_> = s
                .calls()
                .into_iter()
                .filter(|c| c.method == "POST" && c.path == "/channels/gn/messages")
                .map(|c| c.body.unwrap()["allowed_mentions"].clone())
                .collect();
            assert_eq!(pings, vec![json!({ "parse": [] }), json!({ "users": ["a"] })]);
            Ok(())
        })
        .await;

        h.scenario("an inner override keeps the outer one's other fields", async |s| {
            let config = s.config().clone();
            let seen = with_overrides(
                OverrideChange { players: Some(strings(&["qa-1", "qa-2"])), ..Default::default() },
                with_overrides(OverrideChange { quiet: Some(true), ..Default::default() }, async { (players(&config), quiet()) }),
            )
            .await;
            assert_eq!(seen, (strings(&["qa-1", "qa-2"]), true));
            Ok(())
        })
        .await;

        h.scenario("stand-in players given to an admin call are the players deep code sees", async |s| {
            let config = s.config().clone();
            let stand_ins = with_overrides(OverrideChange { players: Some(strings(&["qa-1", "qa-2"])), ..Default::default() }, async { players(&config) }).await;
            assert_eq!(stand_ins, strings(&["qa-1", "qa-2"]));
            assert_eq!(players(&config), strings(&["a", "b", "c"]));
            let o = with_overrides(OverrideChange { players: Some(strings(&["qa-1"])), quiet: Some(true) }, async { Overrides::current() }).await;
            assert_eq!((o.players.map(|p| p.join(",")), o.quiet), (Some("qa-1".into()), true));
            assert_eq!(s.service::<AppConfig>().await.players, strings(&["a", "b", "c"]));
            Ok(())
        })
        .await;
    });
}
