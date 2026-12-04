use laravel::model::model;

/// Table `votes` (INVENTORY §3.1).
/// Primary key (meme_id, user_id): the model marks `meme_id` only, so look rows up and
/// write them with filters on every key column, never `find` or an instance `update`/`delete`.
#[model(table = "votes")]
pub struct Vote {
    #[key]
    pub meme_id: String,
    pub user_id: String,
    pub kind: String,
    pub voted_at: String,
}
