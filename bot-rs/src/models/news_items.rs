use laravel::model::model;

/// Table `news_items` (INVENTORY §3.1).
#[model(table = "news_items")]
pub struct NewsItem {
    #[key]
    pub topic_id: i32,
    pub title: String,
    pub link: String,
    #[default]
    pub excerpt: String,
    pub section: Option<String>,
    pub published_at: i64,
    pub seen_at: i64,
    pub state: String,
    pub summary: Option<String>,
    #[default]
    pub last_post: i32,
    #[default]
    pub told_post: i32,
    pub message_id: Option<String>,
    pub posted_at: Option<i64>,
    pub updated_day: Option<String>,
}
