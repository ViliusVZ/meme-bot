use laravel::model::model;

/// Table `news_stories` (INVENTORY §3.1).
#[model(table = "news_stories")]
pub struct NewsStory {
    #[key]
    pub id: String,
    pub source: String,
    pub sub: String,
    pub title: String,
    pub link: String,
    #[default]
    pub url: String,
    #[default]
    pub body: String,
    #[column("created_at")]
    pub created: i64,
    pub first_seen: i64,
    pub last_seen: i64,
    pub top_rank: Option<i32>,
    pub best_rank: Option<i32>,
    pub hot_rank: Option<i32>,
    pub prev_hot_rank: Option<i32>,
    pub prev_at: Option<i64>,
    pub state: String,
    pub reason: Option<String>,
    pub verdict: Option<serde_json::Value>,
    pub score: Option<i32>,
    pub same_as: Option<String>,
    pub official: Option<String>,
    pub comments: Option<i32>,
    pub writeup: Option<serde_json::Value>,
    #[default]
    pub write_tries: i32,
    pub write_first: Option<i64>,
    pub message_id: Option<String>,
    pub posted_at: Option<i64>,
    pub material: Option<serde_json::Value>,
}
