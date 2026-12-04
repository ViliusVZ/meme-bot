use laravel::model::model;

/// Table `users` (INVENTORY §3.1).
#[model(table = "users")]
pub struct User {
    #[key]
    pub user_id: String,
    pub name: Option<String>,
    #[default]
    pub streak: i32,
    #[default]
    pub best_streak: i32,
    pub last_vote_day: Option<String>,
}
