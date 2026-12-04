use laravel::model::model;

/// Table `jokes` (INVENTORY §3.1).
#[model(table = "jokes")]
pub struct Joke {
    #[key]
    pub id: i32,
    pub text: String,
    pub norm: String,
    pub lang: String,
    pub theme: String,
    pub form: String,
    pub added_at: String,
    pub day: Option<String>,
    pub posted_at: Option<String>,
    pub channel_id: Option<String>,
    pub message_id: Option<String>,
}
