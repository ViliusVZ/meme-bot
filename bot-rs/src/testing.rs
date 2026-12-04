use laravel::Application;
use laravel::foundation::ApplicationBuilder;

/// The public half of `ed25519_dalek::SigningKey::from_bytes(&[7; 32])`, which tests sign with.
pub const TEST_PUBLIC_KEY: &str = "ea4a6c63e29c520abef5507b132ec5f9954776aebebe7b92421eea691446d22c";

/// A fresh application for tests: `.env.testing` or `.env`, with the overrides below.
pub fn create() -> Application {
    configure().create()
}

pub fn configure() -> ApplicationBuilder {
    crate::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_ENV", "testing"),
            ("APP_DEBUG", "true"),
            ("CACHE_STORE", "memory"),
            ("OTEL_SDK_DISABLED", "true"),
            ("QUEUE_CONNECTION", "sync"),
            ("WORKFLOW_STORE", "memory"),
            ("DISCORD_TOKEN", ""),
            ("CHANNEL_ID", "100"),
            ("DISCORD_PUBLIC_KEY", TEST_PUBLIC_KEY),
        ])
}
