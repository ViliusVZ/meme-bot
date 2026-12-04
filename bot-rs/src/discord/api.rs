use std::sync::Arc;

use async_trait::async_trait;
use twilight_http::Client;
use twilight_model::channel::message::component::{ActionRow, Button, ButtonStyle, Component};
use twilight_model::http::interaction::{InteractionResponse, InteractionResponseData, InteractionResponseType};
use twilight_model::id::Id;

/// What the bot asks of Discord's REST API. Handlers take `Inject<dyn DiscordApi>`; tests swap in a recorder.
#[async_trait]
pub trait DiscordApi: Send + Sync {
    /// Post `text` with one button; returns the message id.
    async fn post_card(&self, channel_id: u64, text: &str, button_id: &str, label: &str) -> laravel::Result<u64>;
    async fn edit_message(&self, channel_id: u64, message_id: u64, text: &str) -> laravel::Result<()>;
    /// Answer a component click by editing the message it's on (interaction callback type 7).
    async fn answer_update(&self, interaction_id: u64, token: &str, text: &str) -> laravel::Result<()>;
}

pub struct Twilight {
    pub http: Arc<Client>,
    pub app_id: u64,
}

pub fn button_row(button_id: &str, label: &str) -> Component {
    Component::ActionRow(ActionRow {
        id: None,
        components: vec![Component::Button(Button {
            id: None,
            custom_id: Some(button_id.to_owned()),
            disabled: false,
            emoji: None,
            label: Some(label.to_owned()),
            style: ButtonStyle::Primary,
            url: None,
            sku_id: None,
        })],
    })
}

pub fn update_response(text: &str) -> InteractionResponse {
    InteractionResponse {
        kind: InteractionResponseType::UpdateMessage,
        data: Some(InteractionResponseData {
            content: Some(text.to_owned()),
            components: Some(Vec::new()),
            ..Default::default()
        }),
    }
}

#[async_trait]
impl DiscordApi for Twilight {
    async fn post_card(&self, channel_id: u64, text: &str, button_id: &str, label: &str) -> laravel::Result<u64> {
        let message = self
            .http
            .create_message(Id::new(channel_id))
            .content(text)
            .components(&[button_row(button_id, label)])
            .await?
            .model()
            .await?;
        Ok(message.id.get())
    }

    async fn edit_message(&self, channel_id: u64, message_id: u64, text: &str) -> laravel::Result<()> {
        self.http
            .update_message(Id::new(channel_id), Id::new(message_id))
            .content(Some(text))
            .await?;
        Ok(())
    }

    async fn answer_update(&self, interaction_id: u64, token: &str, text: &str) -> laravel::Result<()> {
        self.http
            .interaction(Id::new(self.app_id))
            .create_response(Id::new(interaction_id), token, &update_response(text))
            .await?;
        Ok(())
    }
}
