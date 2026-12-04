use laravel::model::model;

/// Table `games` (INVENTORY §3.1).
/// citext: name (compare with `::citext`).
#[model(table = "games")]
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
