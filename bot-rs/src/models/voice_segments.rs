use laravel::model::model;

/// Table `voice_segments` (INVENTORY §3.1).
#[model(table = "voice_segments")]
pub struct VoiceSegment {
    #[key]
    pub id: i32,
    pub user_id: String,
    pub channel_id: String,
    pub game: Option<String>,
    pub started_at: i64,
    pub last_seen: i64,
    pub ended_at: Option<i64>,
    #[default]
    pub open: bool,
}
