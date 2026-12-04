use laravel::model::model;

/// Table `streak_breaks` (INVENTORY §3.1).
/// Primary key (user_id, broken_on): the model marks `user_id` only, so look rows up and
/// write them with filters on every key column, never `find` or an instance `update`/`delete`.
#[model(table = "streak_breaks")]
pub struct StreakBreak {
    #[key]
    pub user_id: String,
    pub broken_on: String,
    pub card_day: String,
    pub streak: i32,
    pub line: String,
}
