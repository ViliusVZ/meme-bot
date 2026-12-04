use std::sync::{Arc, Mutex};

use app::discord::api::DiscordApi;
use app::discord::interactions::verify;
use async_trait::async_trait;
use ed25519_dalek::{Signer, SigningKey};
use laravel::testing::prelude::*;
use laravel::time::Timestamp;

/// Records every call, like the Node bot's `recorder.ts`.
#[derive(Default)]
struct FakeDiscord {
    calls: Mutex<Vec<String>>,
}

#[async_trait]
impl DiscordApi for FakeDiscord {
    async fn post_card(&self, channel_id: u64, text: &str, button_id: &str, _label: &str) -> laravel::Result<u64> {
        self.calls.lock().unwrap().push(format!("post {channel_id} {button_id} {text}"));
        Ok(42)
    }
    async fn edit_message(&self, channel_id: u64, message_id: u64, text: &str) -> laravel::Result<()> {
        self.calls.lock().unwrap().push(format!("edit {channel_id}/{message_id} {text}"));
        Ok(())
    }
    async fn answer_update(&self, interaction_id: u64, _token: &str, text: &str) -> laravel::Result<()> {
        self.calls.lock().unwrap().push(format!("answer {interaction_id} {text}"));
        Ok(())
    }
}

#[laravel::test]
async fn the_vote_card_goes_out_once_at_five_in_vilnius(app: Application) -> laravel::Result<()> {
    let discord = Arc::new(FakeDiscord::default());
    app.swap_as(Arc::clone(&discord) as Arc<dyn DiscordApi>);

    // 16:59 in Vilnius (UTC+2 in December): too early.
    app.travel_to("2026-12-04T14:59:00Z".parse::<Timestamp>()?);
    app.tick("vote-card").await?;
    assert!(discord.calls.lock().unwrap().is_empty());

    app.travel(1.minutes());
    app.tick("vote-card").await?;
    app.travel(1.minutes());
    app.tick("vote-card").await?;

    assert_eq!(
        *discord.calls.lock().unwrap(),
        ["post 100 night:vote Are we playing tonight (2026-12-04)?"]
    );
    Ok(())
}

fn signed(body: &str) -> (String, String) {
    let key = SigningKey::from_bytes(&[7; 32]);
    let timestamp = "1764856800".to_owned();
    let signature = key.sign(format!("{timestamp}{body}").as_bytes());
    (hex::encode(signature.to_bytes()), timestamp)
}

#[test]
fn the_test_public_key_matches_the_signing_key() {
    let key = SigningKey::from_bytes(&[7; 32]);
    assert_eq!(hex::encode(key.verifying_key().to_bytes()), app::testing::TEST_PUBLIC_KEY);
    let (signature, timestamp) = signed("{}");
    assert!(verify(app::testing::TEST_PUBLIC_KEY, &signature, &timestamp, b"{}"));
    assert!(!verify(app::testing::TEST_PUBLIC_KEY, &signature, &timestamp, b"{ }"));
}

#[laravel::test]
async fn a_signed_click_is_answered_by_editing_the_card(app: Application) {
    let body = r#"{"type":3,"id":"1","token":"t","data":{"custom_id":"spike:click","component_type":2},"member":{"user":{"id":"555"}}}"#;
    let (signature, timestamp) = signed(body);

    app.post("/interactions")
        .header("content-type", "application/json")
        .header("x-signature-ed25519", &signature)
        .header("x-signature-timestamp", &timestamp)
        .body(body)
        .await
        .assert_ok()
        .assert_json(json!({ "type": 7, "data": { "content": "Clicked by <@555>: answered from Rust.", "components": [] } }));
}

#[laravel::test]
async fn an_unsigned_interaction_is_refused(app: Application) {
    app.post("/interactions")
        .header("content-type", "application/json")
        .header("x-signature-ed25519", "00")
        .header("x-signature-timestamp", "1")
        .body(r#"{"type":1}"#)
        .await
        .assert_status(401);
}
