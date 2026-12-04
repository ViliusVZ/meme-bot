//! Port of `nights.ts`: reading a game night's row, and whether an unfinished card is past its time.

use crate::clock::Clock;
use crate::localtime::LocalTime;
pub use crate::models::GameNight as Night;

/// The `Nights` service.
#[derive(Clone)]
pub struct Nights {
    time: LocalTime,
    clock: Clock,
}

impl Nights {
    #[must_use]
    pub fn new(time: LocalTime, clock: Clock) -> Self {
        Self { time, clock }
    }

    /// The night of `day`, if there is one.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn get(&self, day: &str) -> laravel::Result<Option<Night>> {
        Night::find(day.to_owned()).await
    }

    /// Is an unfinished card past its time? Asking and game picking end at midnight, but time
    /// picking runs until the small hours, because 🌙 after-midnight starts (up to 06:00) are fair
    /// game.
    #[must_use]
    pub fn is_over(&self, day: &str, stage: &str) -> bool {
        if day >= self.time.now().day.as_str() {
            return false;
        }
        if stage != "time" {
            return true;
        }
        let mut parts = day.split('-').map(|p| p.parse::<i64>().unwrap_or(0));
        let (y, mo, d) = (parts.next().unwrap_or(0), parts.next().unwrap_or(0), parts.next().unwrap_or(0));
        self.clock.now_sec() >= self.time.wall_to_unix(y, mo, d, 0, 0) + 30 * 3600
    }
}
