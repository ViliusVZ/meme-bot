use laravel::model::model;
use laravel::time::Timestamp;

/// Small app-wide settings, key -> JSON.
#[model]
pub struct Setting {
    #[key]
    pub key: String,
    pub value: serde_json::Value,
    #[default]
    pub updated_at: Timestamp,
}
