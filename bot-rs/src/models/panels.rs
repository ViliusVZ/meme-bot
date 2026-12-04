use laravel::model::model;

/// Table `panels` (INVENTORY §3.1).
#[model(table = "panels")]
pub struct Panel {
    #[key]
    pub message_id: String,
    pub card: String,
    pub user_id: String,
    pub token: String,
    pub tapped_at: i64,
}
