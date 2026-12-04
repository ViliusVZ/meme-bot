use laravel::model::model;
use laravel::time::Timestamp;

/// Table `roast_bags` (INVENTORY §3.1).
#[model(table = "roast_bags")]
pub struct RoastBag {
    #[key]
    pub pool: String,
    pub queue: serde_json::Value,
    #[default]
    #[column("updated_at")]
    pub updated: Timestamp,
    pub last_line: Option<String>,
}
