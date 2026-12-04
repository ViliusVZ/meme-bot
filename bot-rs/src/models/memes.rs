use laravel::model::model;

/// Table `memes` (INVENTORY §3.1).
#[model(table = "memes")]
pub struct Meme {
    #[key]
    pub id: String,
    pub title: String,
    pub image: String,
    pub link: String,
    pub author: String,
    pub published: String,
    pub rank: Option<i32>,
    pub ingested_at: String,
    pub post_kind: Option<String>,
    pub day: Option<String>,
    pub posted_at: Option<String>,
    pub requested_by: Option<String>,
    pub channel_id: Option<String>,
    pub message_id: Option<String>,
}
