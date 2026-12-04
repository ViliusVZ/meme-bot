use laravel::model::model;

/// Table `lone_birds` (INVENTORY §3.1).
/// Primary key (day, user_id): the model marks `day` only, so look rows up and
/// write them with filters on every key column, never `find` or an instance `update`/`delete`.
#[model(table = "lone_birds")]
pub struct LoneBird {
    #[key]
    pub day: String,
    pub user_id: String,
    pub at: i64,
}
