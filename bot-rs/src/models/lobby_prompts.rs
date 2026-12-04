use laravel::model::model;

/// Table `lobby_prompts` (INVENTORY §3.1).
/// citext: game (compare with `::citext`).
#[model(table = "lobby_prompts")]
pub struct LobbyPrompt {
    #[key]
    pub id: i32,
    #[default]
    pub current: bool,
    #[column("created_at")]
    pub created: i64,
    pub state: String,
    pub message_id: Option<String>,
    pub posted_at: Option<i64>,
    pub by: Option<String>,
    pub game: Option<String>,
    pub ended_at: Option<i64>,
    pub activity: Option<String>,
}
