use laravel::model::model;

/// Table `ready_rooms` (INVENTORY §3.1).
/// Primary key (day, game): the model marks `day` only, so look rows up and
/// write them with filters on every key column, never `find` or an instance `update`/`delete`.
/// citext: game (compare with `::citext`).
#[model(table = "ready_rooms")]
pub struct ReadyRoom {
    #[key]
    pub day: String,
    pub game: String,
    pub at: i64,
}
