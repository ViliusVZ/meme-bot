//! Port of `localtime.ts`: wall-clock time in the configured timezone (Europe/Vilnius), and the
//! daily poll's hour. The arithmetic is plain functions (pinned by `tests/time.rs`); [`LocalTime`]
//! gives it the configured zone and the current time from [`Clock`].
//!
//! Dates are JavaScript's `Date.UTC` arithmetic (a month or day out of range rolls over), done
//! on day numbers here; zone lookups use the framework's bundled tz database (jiff), as Intl uses
//! ICU's.

use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;

use crate::clock::Clock;
use crate::config::AppConfig;

/// Wall-clock parts (`Local`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Local {
    pub y: i64,
    pub m: i64,
    pub d: i64,
    /// `YYYY-MM-DD`.
    pub day: String,
    pub hour: i64,
    pub minute: i64,
    /// `HH:MM`.
    pub hm: String,
}

/// A calendar date (`calendar()`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CalendarDay {
    pub y: i64,
    pub m: i64,
    pub d: i64,
    /// `YYYY-MM-DD`.
    pub iso: String,
    /// 0 = Monday … 6 = Sunday.
    pub monday_first: i64,
}

/// Days since 1970-01-01 of a proleptic Gregorian date (month 1..=12).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The date of a day number.
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { yoe + era * 400 + 1 } else { yoe + era * 400 }, m, d)
}

/// `Date.UTC(y, month0, d) / 86_400_000`: the month and day may be out of range.
fn utc_days(y: i64, month0: i64, d: i64) -> i64 {
    let y = y + month0.div_euclid(12);
    let m = month0.rem_euclid(12) + 1;
    days_from_civil(y, m, 1) + d - 1
}

/// `Date.UTC(y, month0, d, hour, minute) / 1000`.
fn utc_sec(y: i64, month0: i64, d: i64, hour: i64, minute: i64) -> i64 {
    utc_days(y, month0, d) * 86_400 + hour * 3600 + minute * 60
}

fn iso_day(y: i64, m: i64, d: i64) -> String {
    if (0..=9999).contains(&y) { format!("{y:04}-{m:02}-{d:02}") } else { format!("{y:+07}-{m:02}-{d:02}") }
}

/// `calendar()`: the calendar date `days` after y-m-d (months 1-based; the day may overflow, as
/// `Date.UTC` allows).
#[must_use]
pub fn calendar(y: i64, m: i64, d: i64, days: i64) -> CalendarDay {
    let n = utc_days(y, m - 1, d + days);
    let (y, m, d) = civil_from_days(n);
    // 1970-01-01 was a Thursday (3, counting from Monday = 0)
    CalendarDay { y, m, d, iso: iso_day(y, m, d), monday_first: (n + 3).rem_euclid(7) }
}

/// The zone, as Intl would find it.
///
/// # Panics
///
/// An unknown zone (Intl throws a `RangeError`, a defect in Node too).
fn zone(name: &str) -> TimeZone {
    TimeZone::get(name).unwrap_or_else(|_| panic!("RangeError: Invalid time zone specified: {name}"))
}

fn local_in(tz: &TimeZone, ms: i64) -> Local {
    let ts = Timestamp::from_millisecond(ms).unwrap_or_else(|_| panic!("RangeError: Invalid time value"));
    let dt = tz.to_datetime(ts);
    let (y, m, d) = (i64::from(dt.year()), i64::from(dt.month()), i64::from(dt.day()));
    let (hour, minute) = (i64::from(dt.hour()), i64::from(dt.minute()));
    Local { y, m, d, day: iso_day(y, m, d), hour, minute, hm: format!("{hour:02}:{minute:02}") }
}

/// `localAt()`: wall-clock parts in `time_zone` at `ms` (epoch milliseconds).
#[must_use]
pub fn local_at(time_zone: &str, ms: i64) -> Local {
    local_in(&zone(time_zone), ms)
}

fn wall_to_unix(tz: &TimeZone, y: i64, m: i64, d: i64, hour: i64, minute: i64) -> i64 {
    let guess = utc_sec(y, m - 1, d, hour, minute);
    // shift by the zone's offset at that moment (twice, so DST changeover days land right)
    let mut t = guess;
    for _ in 0..2 {
        let l = local_in(tz, t * 1000);
        t -= utc_sec(l.y, l.m - 1, l.d, l.hour, l.minute) - guess;
    }
    t
}

/// `wallToUnixIn()`: unix seconds for a wall-clock time in `time_zone`.
#[must_use]
pub fn wall_to_unix_in(time_zone: &str, y: i64, m: i64, d: i64, hour: i64, minute: i64) -> i64 {
    wall_to_unix(&zone(time_zone), y, m, d, hour, minute)
}

/// `pollHourOf()`: local hour of the automatic daily card on `day`: 17:00, but 14:00 on
/// Saturdays and Sundays. A day that doesn't read as numbers gets the weekday hour (Node's NaN).
#[must_use]
pub fn poll_hour_of(day: &str, weekday_hour: f64, weekend_hour: f64) -> f64 {
    let parts: Vec<Option<i64>> = day.split('-').map(|p| p.trim().parse::<i64>().ok()).collect();
    let (Some(Some(y)), Some(Some(m)), Some(Some(d))) = (parts.first(), parts.get(1), parts.get(2)) else {
        return weekday_hour;
    };
    let dow = (utc_days(*y, m - 1, *d) + 4).rem_euclid(7); // 1 Jan 1970 was a Thursday
    if dow == 0 || dow == 6 { weekend_hour } else { weekday_hour }
}

/// `weekdayOf()`: "Friday", for cards about a day other than today.
///
/// # Panics
///
/// `day` isn't `YYYY-MM-DD` (Intl throws "Invalid time value" in Node).
#[must_use]
pub fn weekday_of(day: &str) -> &'static str {
    const NAMES: [&str; 7] = ["Thursday", "Friday", "Saturday", "Sunday", "Monday", "Tuesday", "Wednesday"];
    let date: laravel::time::civil::Date = day.parse().unwrap_or_else(|_| panic!("RangeError: Invalid time value"));
    let n = days_from_civil(i64::from(date.year()), i64::from(date.month()), i64::from(date.day()));
    NAMES[usize::try_from(n.rem_euclid(7)).unwrap_or(0)]
}

/// The `LocalTime` service: the configured zone and poll hours, and the clock.
#[derive(Clone)]
pub struct LocalTime {
    zone: TimeZone,
    clock: Clock,
    poll_hour: f64,
    poll_hour_weekend: f64,
}

impl LocalTime {
    /// # Panics
    ///
    /// `TIMEZONE` isn't a zone the tz database knows.
    #[must_use]
    pub fn new(config: &AppConfig, clock: Clock) -> Self {
        Self { zone: zone(&config.timezone), clock, poll_hour: config.game_poll_hour, poll_hour_weekend: config.game_poll_hour_weekend }
    }

    /// The current local time.
    #[must_use]
    pub fn now(&self) -> Local {
        local_in(&self.zone, self.clock.now_ms())
    }

    /// The local time at unix second `sec`.
    #[must_use]
    pub fn at(&self, sec: i64) -> Local {
        local_in(&self.zone, sec * 1000)
    }

    #[must_use]
    pub fn wall_to_unix(&self, y: i64, m: i64, d: i64, hour: i64, minute: i64) -> i64 {
        wall_to_unix(&self.zone, y, m, d, hour, minute)
    }

    #[must_use]
    pub fn poll_hour(&self, day: &str) -> f64 {
        poll_hour_of(day, self.poll_hour, self.poll_hour_weekend)
    }

    #[must_use]
    pub fn weekday(&self, day: &str) -> &'static str {
        weekday_of(day)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calendar_rolls_over_as_date_utc_does() {
        assert_eq!(calendar(2026, 12, 31, 1).iso, "2027-01-01");
        assert_eq!(calendar(2026, 3, 0, 0).iso, "2026-02-28");
        assert_eq!(calendar(2026, 13, 1, 0).iso, "2027-01-01");
        assert_eq!(calendar(2026, 11, 2, 0).monday_first, 0); // a Monday
        assert_eq!(calendar(2026, 11, 8, 0).monday_first, 6);
    }

    #[test]
    fn poll_hours() {
        assert_eq!(poll_hour_of("2026-11-06", 17.0, 14.0), 17.0); // Friday
        assert_eq!(poll_hour_of("2026-11-07", 17.0, 14.0), 14.0);
        assert_eq!(poll_hour_of("2026-11-08", 17.0, 14.0), 14.0);
        assert_eq!(poll_hour_of("nonsense", 17.0, 14.0), 17.0);
    }
}
