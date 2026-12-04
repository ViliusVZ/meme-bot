use laravel::model::model;

/// Table `downtimes` (INVENTORY §3.1).
#[model(table = "downtimes")]
pub struct Downtime {
    #[key]
    pub key: String,
    pub source: String,
    pub state: String,
    pub closed_by: Option<String>,
    pub notice: Option<String>,
    pub link: Option<String>,
    pub thread: Option<String>,
    pub reports: Option<i32>,
    pub quote: Option<String>,
    pub realms: Option<String>,
    #[default]
    pub realms_down: bool,
    pub start_at: Option<i64>,
    pub end_at: Option<i64>,
    pub back_at: Option<i64>,
    #[column("created_at")]
    pub created: i64,
    pub last_seen: i64,
    pub message_id: Option<String>,
    pub posted_at: Option<i64>,
    pub rendered: Option<String>,
    pub reminder_id: Option<String>,
}
