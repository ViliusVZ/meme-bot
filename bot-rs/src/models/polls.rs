use laravel::model::model;

/// Table `polls` (INVENTORY §3.1).
#[model(table = "polls")]
pub struct Poll {
    #[key]
    pub id: i32,
    pub question: String,
    pub options: serde_json::Value,
    pub created_by: String,
    #[column("created_at")]
    pub created: String,
    pub closed_at: Option<String>,
    pub result: Option<String>,
    pub channel_id: Option<String>,
    pub message_id: Option<String>,
}
