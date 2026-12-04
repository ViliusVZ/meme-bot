use laravel::model::model;

/// Table `news_cache` (INVENTORY §3.1).
#[model(table = "news_cache")]
pub struct NewsCache {
    #[key]
    pub key: String,
    pub value: serde_json::Value,
    pub at: i64,
}
