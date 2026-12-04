use laravel::model::model;

/// Table `game_aliases` (INVENTORY §3.1).
/// citext: activity, game (compare with `::citext`).
#[model(table = "game_aliases")]
pub struct GameAlias {
    #[key]
    pub activity: String,
    pub game: String,
    pub added_by: Option<String>,
}
