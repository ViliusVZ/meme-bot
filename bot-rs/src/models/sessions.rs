use laravel::model::model;

/// Table `sessions` (INVENTORY §3.1).
/// Primary key (day, game): the model marks `day` only, so look rows up and
/// write them with filters on every key column, never `find` or an instance `update`/`delete`.
/// citext: game (compare with `::citext`).
#[model(table = "sessions")]
pub struct Session {
    #[key]
    pub day: String,
    pub game: String,
    pub channel_id: String,
    pub started_at: i64,
    pub active_since: Option<i64>,
    pub idle_since: Option<i64>,
    #[default]
    pub together_secs: i32,
    #[default]
    pub who: serde_json::Value,
    pub message_id: Option<String>,
    pub line: Option<String>,
    #[default]
    pub counted: bool,
    #[default]
    pub finished: bool,
    #[default]
    pub absorbed: bool,
}
