use laravel::model::model;

/// Table `game_nights` (INVENTORY §3.1).
#[model(table = "game_nights")]
pub struct GameNight {
    #[key]
    pub day: String,
    pub stage: String,
    pub message_id: Option<String>,
    pub game: Option<String>,
    pub start_at: Option<i64>,
    pub event_id: Option<String>,
    #[default]
    pub reminded: bool,
    pub note: Option<String>,
    pub nudge_id: Option<String>,
    pub started_by: Option<String>,
    pub stage_at: Option<i64>,
    pub renudged: Option<String>,
    pub conflict: Option<String>,
    pub event_end: Option<i64>,
    pub warned: Option<String>,
    pub roast: Option<serde_json::Value>,
    pub roast_due: Option<i64>,
    pub roasted_at: Option<i64>,
    pub planned_start: Option<i64>,
    #[default]
    pub maybes: i32,
    pub paused_until: Option<i64>,
}
