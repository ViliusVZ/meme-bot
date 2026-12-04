//! Discord: the gateway (a tick that lives as long as the server), REST behind a trait that tests
//! swap for a fake, voice through songbird, and the signed `/interactions` endpoint.
pub mod api;
pub mod gateway;
pub mod interactions;
pub mod opusogg;
pub mod voice;

use laravel::config::Section;

#[derive(Clone, Debug, Section)]
pub struct DiscordConfig {
    #[env("DISCORD_TOKEN")]
    pub token: Option<String>,
    #[env("DISCORD_APP_ID")]
    pub app_id: Option<u64>,
    #[env("DISCORD_PUBLIC_KEY")]
    pub public_key: Option<String>,
    #[env("GUILD_ID")]
    pub guild_id: Option<u64>,
    #[env("CHANNEL_ID")]
    pub channel_id: Option<u64>,
    #[env("LOBBY_CHANNEL_ID")]
    pub lobby_channel_id: Option<u64>,
    /// The live-check routes under /spike.
    #[env("SPIKE_ROUTES", default = false)]
    pub spike_routes: bool,
}
