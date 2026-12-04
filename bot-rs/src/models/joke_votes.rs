use laravel::model::model;

/// Table `joke_votes` (INVENTORY §3.1).
/// Primary key (joke_id, user_id): the model marks `joke_id` only, so look rows up and
/// write them with filters on every key column, never `find` or an instance `update`/`delete`.
#[model(table = "joke_votes")]
pub struct JokeVote {
    #[key]
    pub joke_id: i32,
    pub user_id: String,
    pub kind: String,
    pub voted_at: String,
}
