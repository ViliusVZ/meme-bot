use laravel::model::model;

/// Table `poll_votes` (INVENTORY §3.1).
/// Primary key (poll_id, user_id): the model marks `poll_id` only, so look rows up and
/// write them with filters on every key column, never `find` or an instance `update`/`delete`.
#[model(table = "poll_votes")]
pub struct PollVote {
    #[key]
    pub poll_id: i32,
    pub user_id: String,
    pub choice: i32,
    pub voted_at: String,
}
