//! A slice of the game-night flow, small enough for the spike: at 17:00 Vilnius time the vote card
//! goes out once a day. It reads the clock with `laravel::now()` so tests can travel.
use laravel::cache;
use laravel::container::Inject;
use laravel::prelude::*;

use crate::discord::DiscordConfig;
use crate::discord::api::DiscordApi;

pub const VOTE_BUTTON: &str = "night:vote";
const HOUR: i8 = 17;

/// Runs every minute (a tick in the server process). Posts at most one card per Vilnius day.
pub async fn post_vote_card(api: Inject<dyn DiscordApi>) -> laravel::Result<()> {
    let Some(channel) = laravel::config().section::<DiscordConfig>().channel_id else {
        return Ok(());
    };
    let now = laravel::now().in_tz("Europe/Vilnius")?;
    if now.hour() < HOUR {
        return Ok(());
    }
    let day = now.date().to_string();
    if !cache::add(&format!("vote-card:{day}"), true, 2.days()).await? {
        return Ok(());
    }
    api.post_card(channel, &format!("Are we playing tonight ({day})?"), VOTE_BUTTON, "I'm in").await?;
    Ok(())
}
