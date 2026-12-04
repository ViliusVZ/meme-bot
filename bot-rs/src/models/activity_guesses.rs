use laravel::model::model;

/// Table `activity_guesses` (INVENTORY §3.1).
/// citext: activity, game (compare with `::citext`).
#[model(table = "activity_guesses")]
pub struct ActivityGuess {
    #[key]
    pub activity: String,
    pub game: Option<String>,
    #[default]
    pub answered: bool,
    pub at: i64,
}
