use laravel::model::model;

/// Table `night_attendance` (INVENTORY §3.1).
/// Primary key (day, user_id): the model marks `day` only, so look rows up and
/// write them with filters on every key column, never `find` or an instance `update`/`delete`.
#[model(table = "night_attendance")]
pub struct NightAttendance {
    #[key]
    pub day: String,
    pub user_id: String,
    pub state: String,
    pub eta: Option<i64>,
    pub message_id: Option<String>,
    pub arrived_at: Option<i64>,
    pub roast: Option<String>,
}
