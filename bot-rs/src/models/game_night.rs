use std::collections::BTreeMap;

use laravel::db;
use laravel::model::model;
use serde::{Deserialize, Serialize};

/// Who sank the night and how (roasts.ts), set when it's called off.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, db::Json)]
pub struct Roast {
    pub who: BTreeMap<String, String>,
    pub stage: String,
}

/// One row per local (Europe/Vilnius) day. Times are unix seconds in `bigint` columns.
#[model]
pub struct GameNight {
    #[key]
    pub day: String,
    pub stage: String,
    pub message_id: Option<String>,
    pub game: Option<String>,
    pub start_at: Option<i64>,
    pub event_id: Option<String>,
    #[default]
    pub reminded: bool,
    pub note: Option<String>,
    pub nudge_id: Option<String>,
    pub started_by: Option<String>,
    pub stage_at: Option<i64>,
    pub renudged: Option<String>,
    pub conflict: Option<String>,
    pub event_end: Option<i64>,
    pub warned: Option<String>,
    pub roast: Option<Roast>,
    pub roast_due: Option<i64>,
    pub roasted_at: Option<i64>,
    pub planned_start: Option<i64>,
    #[default]
    pub maybes: i32,
    pub paused_until: Option<i64>,
}
