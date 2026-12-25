use chrono::{DateTime, Datelike, Days, NaiveDate, NaiveTime, Timelike, Utc, Weekday};
use chrono_tz::America::New_York;

use crate::errors::{NamiError, Result};

/// Earliest historical market date supported by nami analytics and market-data windows.
/// Rejects extreme ISO-8601 extended dates (e.g. `-262143-01-01`) before any date arithmetic runs.
pub fn min_market_date() -> NaiveDate {
    NaiveDate::from_ymd_opt(1990, 1, 1).expect("valid constant 1990-01-01")
}

/// Validate a caller-supplied `as_of_date` / `market_date` against `[1990-01-01, latest_close]`.
pub fn validate_market_date(date: NaiveDate, latest_close: NaiveDate) -> Result<NaiveDate> {
    let min_date = min_market_date();
    if date < min_date {
        return Err(NamiError::Validation(format!(
            "as_of_date ({date}) is earlier than the minimum supported market date ({min_date})."
        )));
    }
    if date > latest_close {
        return Err(NamiError::Validation(format!(
            "as_of_date ({date}) cannot be later than the latest closed market date ({latest_close})."
        )));
    }
    Ok(date)
}

/// Hand-curated NYSE full-day closures (2020-2030).
/// Half-days (1pm close) are NOT included because daily closes still occur.
pub fn is_nyse_holiday(d: NaiveDate) -> bool {
    matches!(
        (d.year(), d.month(), d.day()),
        // 2020
        (2020, 1, 1)
            | (2020, 1, 20)
            | (2020, 2, 17)
            | (2020, 4, 10)
            | (2020, 5, 25)
            | (2020, 7, 3)
            | (2020, 9, 7)
            | (2020, 11, 26)
            | (2020, 12, 25)
            // 2021
            | (2021, 1, 1)
            | (2021, 1, 18)
            | (2021, 2, 15)
            | (2021, 4, 2)
            | (2021, 5, 31)
            | (2021, 7, 5)
            | (2021, 9, 6)
            | (2021, 11, 25)
            | (2021, 12, 24)
            // 2022
            | (2022, 1, 17)
            | (2022, 2, 21)
            | (2022, 4, 15)
            | (2022, 5, 30)
            | (2022, 6, 20)
            | (2022, 7, 4)
            | (2022, 9, 5)
            | (2022, 11, 24)
            | (2022, 12, 26)
            // 2023
            | (2023, 1, 2)
            | (2023, 1, 16)
            | (2023, 2, 20)
            | (2023, 4, 7)
            | (2023, 5, 29)
            | (2023, 6, 19)
            | (2023, 7, 4)
            | (2023, 9, 4)
            | (2023, 11, 23)
            | (2023, 12, 25)
            // 2024
            | (2024, 1, 1)
            | (2024, 1, 15)
            | (2024, 2, 19)
            | (2024, 3, 29)
            | (2024, 5, 27)
            | (2024, 6, 19)
            | (2024, 7, 4)
            | (2024, 9, 2)
            | (2024, 11, 28)
            | (2024, 12, 25)
            // 2025
            | (2025, 1, 1)
            | (2025, 1, 9) // National Day of Mourning, Jimmy Carter
            | (2025, 1, 20)
            | (2025, 2, 17)
            | (2025, 4, 18)
            | (2025, 5, 26)
            | (2025, 6, 19)
            | (2025, 7, 4)
            | (2025, 9, 1)
            | (2025, 11, 27)
            | (2025, 12, 25)
            // 2026
            | (2026, 1, 1)
            | (2026, 1, 19)
            | (2026, 2, 16)
            | (2026, 4, 3)
            | (2026, 5, 25)
            | (2026, 6, 19)
            | (2026, 7, 3)
            | (2026, 9, 7)
            | (2026, 11, 26)
            | (2026, 12, 25)
            // 2027
            | (2027, 1, 1)
            | (2027, 1, 18)
            | (2027, 2, 15)
            | (2027, 3, 26)
            | (2027, 5, 31)
            | (2027, 6, 18)
            | (2027, 7, 5)
            | (2027, 9, 6)
            | (2027, 11, 25)
            | (2027, 12, 24)
            // 2028
            | (2028, 1, 17)
            | (2028, 2, 21)
            | (2028, 4, 14)
            | (2028, 5, 29)
            | (2028, 6, 19)
            | (2028, 7, 4)
            | (2028, 9, 4)
            | (2028, 11, 23)
            | (2028, 12, 25)
            // 2029
            | (2029, 1, 1)
            | (2029, 1, 15)
            | (2029, 2, 19)
            | (2029, 3, 30)
            | (2029, 5, 28)
            | (2029, 6, 19)
            | (2029, 7, 4)
            | (2029, 9, 3)
            | (2029, 11, 22)
            | (2029, 12, 25)
            // 2030
            | (2030, 1, 1)
            | (2030, 1, 21)
            | (2030, 2, 18)
            | (2030, 4, 19)
            | (2030, 5, 27)
            | (2030, 6, 19)
            | (2030, 7, 4)
            | (2030, 9, 2)
            | (2030, 11, 28)
            | (2030, 12, 25)
    )
}

/// True when NYSE is open for regular trading on `d` (Mon-Fri, non-holiday).
pub fn is_trading_day(d: NaiveDate) -> bool {
    if matches!(d.weekday(), Weekday::Sat | Weekday::Sun) {
        return false;
    }
    !is_nyse_holiday(d)
}

/// True when the weekly bar containing `bar_date` had finished trading by the close of
/// `as_of`. Bars are labeled with the week's Monday but hold returns through its last
/// session, so comparing the label alone lets a mid-week date see the rest of the week.
pub fn weekly_bar_is_complete(bar_date: NaiveDate, as_of: NaiveDate) -> bool {
    let monday = bar_date - Days::new(u64::from(bar_date.weekday().num_days_from_monday()));
    let last_session = (0..5)
        .rev()
        .map(|offset| monday + Days::new(offset))
        .find(|d| is_trading_day(*d))
        .unwrap_or(monday);
    last_session <= as_of
}

/// Resolve a user-requested as-of date to the last NYSE trading day on or before it.
/// Current-day or future requests pass through unchanged relative to `today`.
pub fn resolve_effective_market_date(requested: NaiveDate, today: NaiveDate) -> NaiveDate {
    if requested >= today {
        return requested;
    }
    let mut candidate = requested;
    while !is_trading_day(candidate) {
        let Some(prev) = candidate.checked_sub_days(Days::new(1)) else {
            return candidate;
        };
        candidate = prev;
    }
    candidate
}

/// Latest NYSE regular-close clock date (`America/New_York`, 16:00 ET).
pub fn latest_market_date_at(now_utc: DateTime<Utc>) -> NaiveDate {
    let now_et = now_utc.with_timezone(&New_York);
    let today = now_et.date_naive();
    let regular_close = NaiveTime::from_hms_opt(16, 0, 0).expect("valid 16:00:00");
    let now_time = NaiveTime::from_hms_opt(now_et.hour(), now_et.minute(), now_et.second())
        .expect("valid time");
    let closed_today = is_trading_day(today) && now_time >= regular_close;
    let mut candidate = if closed_today {
        today
    } else {
        today.checked_sub_days(Days::new(1)).unwrap_or(today)
    };
    while !is_trading_day(candidate) {
        let Some(prev) = candidate.checked_sub_days(Days::new(1)) else {
            break;
        };
        candidate = prev;
    }
    candidate
}

pub fn latest_market_date() -> NaiveDate {
    latest_market_date_at(Utc::now())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn resolves_weekend_and_holiday_backwards() {
        let today = NaiveDate::from_ymd_opt(2026, 6, 1).unwrap();
        // Memorial Day 2026-05-25 -> prior Friday 2026-05-22
        let mem = NaiveDate::from_ymd_opt(2026, 5, 25).unwrap();
        assert_eq!(
            resolve_effective_market_date(mem, today),
            NaiveDate::from_ymd_opt(2026, 5, 22).unwrap()
        );
        // Live / future passes through unchanged
        assert_eq!(resolve_effective_market_date(today, today), today);
    }

    #[test]
    fn latest_market_date_rolls_at_1600_et() {
        // 2026-06-01 (Monday) 15:59 EDT = 19:59 UTC -> prior Friday 2026-05-29
        let before = Utc.with_ymd_and_hms(2026, 6, 1, 19, 59, 0).unwrap();
        assert_eq!(
            latest_market_date_at(before),
            NaiveDate::from_ymd_opt(2026, 5, 29).unwrap()
        );
        // 2026-06-01 (Monday) 16:00 EDT = 20:00 UTC -> 2026-06-01
        let after = Utc.with_ymd_and_hms(2026, 6, 1, 20, 0, 0).unwrap();
        assert_eq!(
            latest_market_date_at(after),
            NaiveDate::from_ymd_opt(2026, 6, 1).unwrap()
        );
    }

    #[test]
    fn weekly_bars_wait_for_the_last_session_of_their_week() {
        let day = |m, d| NaiveDate::from_ymd_opt(2026, m, d).unwrap();
        assert!(!weekly_bar_is_complete(day(9, 14), day(9, 16)));
        assert!(!weekly_bar_is_complete(day(9, 14), day(9, 17)));
        assert!(weekly_bar_is_complete(day(9, 14), day(9, 18)));
        assert!(weekly_bar_is_complete(day(9, 7), day(9, 14)));
        // Good Friday: the week ends on Thursday.
        assert!(weekly_bar_is_complete(day(3, 30), day(4, 2)));
        assert!(!weekly_bar_is_complete(day(3, 30), day(4, 1)));
    }
}
