use laravel::model::model;

/// Table `game_night_votes` (INVENTORY §3.1).
/// Primary key (day, stage, user_id): the model marks `day` only, so look rows up and
/// write them with filters on every key column, never `find` or an instance `update`/`delete`.
#[model(table = "game_night_votes")]
pub struct GameNightVote {
    #[key]
    pub day: String,
    pub stage: String,
    pub user_id: String,
    pub choice: String,
    pub voted_at: String,
}
