use laravel::model::model;

/// Table `recaps` (INVENTORY §3.1).
#[model(table = "recaps")]
pub struct Recap {
    #[key]
    pub period: String,
    pub posted_at: String,
}
