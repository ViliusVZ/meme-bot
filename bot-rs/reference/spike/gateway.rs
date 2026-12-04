//! The gateway connection, run as a tick in the server process only: it lives until the shard
//! closes or a shutdown signal arrives, and the tick reruns it 5 s after it returns.
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use laravel::container::Inject;
use songbird::Songbird;
use songbird::shards::TwilightMap;
use twilight_gateway::{CloseFrame, Event, EventTypeFlags, Intents, Shard, ShardId, StreamExt as _};
use twilight_model::application::interaction::InteractionData;

use super::DiscordConfig;
use super::api::DiscordApi;
use super::voice::Voice;

pub const CARD_BUTTON: &str = "spike:click";

/// Ctrl+C everywhere, SIGTERM on Unix. The framework can't tell app code that shutdown began
/// (its `Shutdown` handle is crate-private), so the gateway listens for the same signals itself.
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
}

pub async fn run(voice: Inject<Voice>, api: Inject<dyn DiscordApi>) -> laravel::Result<()> {
    let config = laravel::config().section::<DiscordConfig>().clone();
    let (Some(token), Some(app_id)) = (config.token.clone(), config.app_id) else {
        return Ok(());
    };
    let intents = Intents::GUILDS | Intents::GUILD_VOICE_STATES | Intents::GUILD_MESSAGES;
    let mut shard = Shard::new(ShardId::ONE, token, intents);
    let songbird = Arc::new(Songbird::twilight(
        Arc::new(TwilightMap::new(HashMap::from([(0, shard.sender())]))),
        std::num::NonZeroU64::new(app_id).expect("app id"),
    ));
    voice.attach(Some(Arc::clone(&songbird)));
    tracing::info!("gateway: connecting");

    let stop = shutdown_signal();
    tokio::pin!(stop);
    loop {
        let event = tokio::select! {
            () = &mut stop => {
                tracing::info!("gateway: shutdown signal, leaving voice and closing the shard");
                if let Some(guild) = config.guild_id {
                    voice.leave_all(guild).await;
                }
                shard.close(CloseFrame::NORMAL);
                // Drain until Discord acknowledges the close, at most 3 s.
                let _ = tokio::time::timeout(Duration::from_secs(3), async {
                    while let Some(item) = shard.next_event(EventTypeFlags::all()).await {
                        if let Ok(Event::GatewayClose(_)) = item { break; }
                    }
                }).await;
                break;
            }
            event = shard.next_event(EventTypeFlags::all()) => event,
        };
        let event = match event {
            None => break,
            Some(Ok(event)) => event,
            Some(Err(error)) => {
                tracing::warn!(?error, "gateway: receive error");
                continue;
            }
        };
        songbird.process(&event).await;
        handle(&event, &*api).await;
    }
    voice.attach(None);
    tracing::info!("gateway: closed");
    Ok(())
}

async fn handle(event: &Event, api: &dyn DiscordApi) {
    match event {
        Event::Ready(ready) => tracing::info!(user = %ready.user.name, guilds = ready.guilds.len(), "gateway: ready"),
        Event::VoiceStateUpdate(state) => tracing::info!(
            user = state.0.user_id.get(),
            channel = ?state.0.channel_id.map(|c| c.get()),
            "gateway: voice state update"
        ),
        Event::InteractionCreate(interaction) => {
            let Some(InteractionData::MessageComponent(data)) = &interaction.data else { return };
            if data.custom_id != CARD_BUTTON {
                return;
            }
            let created_ms = (interaction.id.get() >> 22) + 1_420_070_400_000;
            let who = interaction.author_id().map_or(0, |id| id.get());
            let answer = format!("Clicked by <@{who}>: answered from Rust.");
            let result = api.answer_update(interaction.id.get(), &interaction.token, &answer).await;
            let now_ms = u64::try_from(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis()).unwrap();
            tracing::info!(ok = result.is_ok(), ms_since_click = now_ms.saturating_sub(created_ms), "gateway: answered a click");
            if let Err(error) = result {
                tracing::warn!(%error, "gateway: answering the click failed");
                return;
            }
            if let (Some(channel), Some(message)) = (interaction.channel.as_ref().map(|c| c.id.get()), interaction.message.as_ref().map(|m| m.id.get())) {
                tokio::time::sleep(Duration::from_secs(2)).await;
                let edited = api.edit_message(channel, message, &format!("{answer} Then edited over REST.")).await;
                tracing::info!(ok = edited.is_ok(), "gateway: edited the message over REST");
            }
        }
        _ => {}
    }
}
