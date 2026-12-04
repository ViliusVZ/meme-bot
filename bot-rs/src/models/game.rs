use laravel::model::model;

/// `name` is `citext` in Postgres.
#[model]
pub struct Game {
    #[key]
    pub name: String,
    pub emoji: Option<String>,
    pub added_by: Option<String>,
    pub added_at: String,
    #[default]
    pub plays: i32,
    #[default]
    pub seq: i32,
}
