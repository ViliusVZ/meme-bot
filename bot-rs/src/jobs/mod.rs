use laravel::model::row;
use laravel::queue::{Queueable, job};
use serde_json::json;

use crate::models::Setting;

/// Spike: a job that runs on the database queue and leaves a mark in `settings`.
#[derive(Queueable)]
pub struct MarkSetting {
    pub key: String,
}

#[job]
impl MarkSetting {
    async fn handle(self) -> laravel::Result<()> {
        let value = json!({ "ran_at": laravel::now().to_string() });
        Setting::upsert(row!([Setting { key: self.key, value }]), [Setting::key], [Setting::value]).await?;
        Ok(())
    }
}
