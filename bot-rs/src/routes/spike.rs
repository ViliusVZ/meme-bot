//! Routes for the spike's live checks, only when SPIKE_ROUTES=true.
use laravel::container::Inject;
use laravel::prelude::*;
use serde_json::json;

use crate::discord::DiscordConfig;
use crate::discord::api::DiscordApi;
use crate::discord::gateway::CARD_BUTTON;
use crate::discord::opusogg::{chime, encode_ogg_opus};
use crate::discord::voice::Voice;

pub fn routes(route: &mut Router) {
    route.post("/spike/card", card);
    route.post("/spike/voice", speak);
}

async fn card(api: Inject<dyn DiscordApi>) -> laravel::Result<Json<serde_json::Value>> {
    let config = laravel::config().section::<DiscordConfig>().clone();
    let channel = config.channel_id.or_abort(404)?;
    let text = "Spike: a card from the Rust bot (Laravel for Rust). Press the button.";
    let id = api.post_card(channel, text, CARD_BUTTON, "Press me").await?;
    laravel::task::sleep(1.seconds()).await;
    api.edit_message(channel, id, &format!("{text} (edited over REST)")).await?;
    Ok(Json(json!({ "message_id": id.to_string(), "edited": true })))
}

async fn speak(voice: Inject<Voice>) -> laravel::Result<Json<serde_json::Value>> {
    let config = laravel::config().section::<DiscordConfig>().clone();
    let (guild, channel) = (config.guild_id.or_abort(404)?, config.lobby_channel_id.or_abort(404)?);
    let clip = encode_ogg_opus(&chime(), 48_000)?;
    let bytes = clip.len();
    let outcome = voice.play_once(guild, channel, clip).await?;
    Ok(Json(json!({ "clip_bytes": bytes, "outcome": outcome })))
}
