use laravel::model::model;
use laravel::time::Timestamp;

/// Table `settings` (INVENTORY §3.1).
#[model(table = "settings")]
pub struct Setting {
    #[key]
    pub key: String,
    pub value: serde_json::Value,
    #[default]
    #[column("updated_at")]
    pub updated: Timestamp,
}
