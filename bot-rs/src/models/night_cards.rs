use laravel::model::model;

/// Table `night_cards` (INVENTORY §3.1).
#[model(table = "night_cards")]
pub struct NightCard {
    #[key]
    pub prompt_id: i32,
    pub day: String,
    pub start_at: i64,
}
