use laravel::model::model;

/// Table `fleeting` (INVENTORY §3.1).
#[model(table = "fleeting")]
pub struct Fleeting {
    #[key]
    pub message_id: String,
    pub channel_id: String,
    pub delete_at: i64,
}
