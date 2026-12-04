use laravel::model::model;

/// Table `rooms` (INVENTORY §3.1).
/// citext: game (compare with `::citext`).
#[model(table = "rooms")]
pub struct Room {
    #[key]
    pub channel_id: String,
    pub game: String,
    pub day: Option<String>,
    pub created_by: Option<String>,
    #[column("created_at")]
    pub created: i64,
    pub last_seen: Option<i64>,
    pub archived_at: Option<i64>,
    #[default]
    pub pulled: serde_json::Value,
}
