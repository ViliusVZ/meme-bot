//! `POST /interactions`: Discord's HTTP interactions endpoint (what the Node bot uses), with the
//! Ed25519 signature check Discord requires.
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use laravel::prelude::*;
use serde_json::{Value, json};

use super::DiscordConfig;
use super::gateway::CARD_BUTTON;

pub fn verify(public_key_hex: &str, signature_hex: &str, timestamp: &str, body: &[u8]) -> bool {
    let (Ok(key), Ok(signature)) = (hex::decode(public_key_hex), hex::decode(signature_hex)) else {
        return false;
    };
    let (Ok(key), Ok(signature)) = (<[u8; 32]>::try_from(key), <[u8; 64]>::try_from(signature)) else {
        return false;
    };
    let Ok(key) = VerifyingKey::from_bytes(&key) else { return false };
    let mut message = timestamp.as_bytes().to_vec();
    message.extend_from_slice(body);
    key.verify(&message, &Signature::from_bytes(&signature)).is_ok()
}

pub async fn store(request: Request) -> laravel::Result<Json<Value>> {
    let config = laravel::config().section::<DiscordConfig>().clone();
    let public_key = config.public_key.or_abort(404)?;
    let body = request.content().or_abort(400)?;
    let signature = request.header("x-signature-ed25519").or_abort(401)?;
    let timestamp = request.header("x-signature-timestamp").or_abort(401)?;
    if !verify(&public_key, signature, timestamp, body.as_ref()) {
        return Err(laravel::abort_with(401, "invalid request signature"));
    }
    let interaction: Value = serde_json::from_slice(body.as_ref()).map_err(|_| laravel::abort(400))?;
    Ok(Json(match interaction["type"].as_u64() {
        Some(1) => json!({ "type": 1 }),
        Some(3) if interaction["data"]["custom_id"] == CARD_BUTTON => {
            let who = interaction["member"]["user"]["id"].as_str().unwrap_or("someone");
            json!({ "type": 7, "data": { "content": format!("Clicked by <@{who}>: answered from Rust."), "components": [] } })
        }
        _ => json!({ "type": 4, "data": { "content": "Not something this spike handles.", "flags": 64 } }),
    }))
}
