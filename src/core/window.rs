//! The time window a report is limited to: which sessions, by when they
//! started. Pure over the clock and the timezone, both injected
//! (`docs/specs/cli.md` "Time window").

use chrono::{DateTime, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime, TimeDelta};

/// Which end of the window a value names. A bare date is a whole day, so it
/// means a different instant at each end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    Since,
    Until,
}

/// A half-open span of UTC epoch seconds, `since <= start < until`; an absent
/// end is unbounded.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Window {
    pub since: Option<i64>,
    pub until: Option<i64>,
}

impl Window {
    /// Whether no instant can satisfy both ends.
    pub fn is_empty(&self) -> bool {
        matches!((self.since, self.until), (Some(since), Some(until)) if since >= until)
    }
}

/// Read one end of the window as UTC epoch seconds:
///
/// - `2026-01-31` — the whole local day: its first instant for `Since`, the end
///   of the day for `Until`, so one date given for both ends selects that day;
/// - `2026-01-31T09:00[:00]` — a local time; with `Z` or an offset, that zone's;
/// - `14d`, `12h`, `2w` — that long before `now_epoch`.
///
/// `None` for anything else. No minute or month age: `m` would read as either.
/// No fraction of a second: the window is whole seconds, and cutting one off
/// would move the edge unannounced.
pub fn parse_edge(value: &str, edge: Edge, now_epoch: i64, tz_offset_secs: i32) -> Option<i64> {
    if let Some(seconds) = parse_age(value) {
        return now_epoch.checked_sub(seconds);
    }
    if let Some(instant) = ["%Y-%m-%dT%H:%M:%S%#z", "%Y-%m-%dT%H:%M%#z"]
        .iter()
        .find_map(|format| DateTime::parse_from_str(value, format).ok())
    {
        return Some(instant.timestamp());
    }
    let local = ["%Y-%m-%dT%H:%M:%S", "%Y-%m-%dT%H:%M"]
        .iter()
        .find_map(|format| NaiveDateTime::parse_from_str(value, format).ok())
        .or_else(|| {
            let day = NaiveDate::parse_from_str(value, "%Y-%m-%d").ok()?;
            let day = match edge {
                Edge::Since => day,
                Edge::Until => day.checked_add_signed(TimeDelta::days(1))?,
            };
            Some(day.and_time(NaiveTime::MIN))
        })?;
    let zone = FixedOffset::east_opt(tz_offset_secs)?;
    Some(local.and_local_timezone(zone).single()?.timestamp())
}

fn parse_age(value: &str) -> Option<i64> {
    let (count, unit) = value.split_at_checked(value.len().checked_sub(1)?)?;
    let unit_secs: i64 = match unit {
        "h" => 3600,
        "d" => 24 * 3600,
        "w" => 7 * 24 * 3600,
        _ => return None,
    };
    if !count.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    count.parse::<i64>().ok()?.checked_mul(unit_secs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::bucket::JST_OFFSET_SECS;

    /// 2026-01-31T00:00:00Z, which is 09:00 on the same day in JST.
    const JAN_31_UTC: i64 = 1_769_817_600;
    const HOUR: i64 = 3600;
    const DAY: i64 = 24 * HOUR;

    fn since(value: &str) -> Option<i64> {
        parse_edge(value, Edge::Since, JAN_31_UTC, JST_OFFSET_SECS)
    }

    fn until(value: &str) -> Option<i64> {
        parse_edge(value, Edge::Until, JAN_31_UTC, JST_OFFSET_SECS)
    }

    #[test]
    fn a_bare_date_covers_its_whole_local_day() {
        assert_eq!(since("2026-01-31"), Some(JAN_31_UTC - 9 * HOUR));
        assert_eq!(until("2026-01-31"), Some(JAN_31_UTC - 9 * HOUR + DAY));
    }

    #[test]
    fn a_time_without_a_zone_is_local_and_one_with_a_zone_is_not() {
        for parse in [since, until] {
            assert_eq!(parse("2026-01-31T09:00"), Some(JAN_31_UTC));
            assert_eq!(parse("2026-01-31T09:00:05"), Some(JAN_31_UTC + 5));
            assert_eq!(parse("2026-01-31T00:00:00Z"), Some(JAN_31_UTC));
            assert_eq!(parse("2026-01-31T01:00:00+01:00"), Some(JAN_31_UTC));
            assert_eq!(parse("2026-01-31T01:00+01:00"), Some(JAN_31_UTC));
            assert_eq!(parse("2026-01-31T00:00Z"), Some(JAN_31_UTC));
        }
    }

    #[test]
    fn an_age_counts_back_from_now() {
        for parse in [since, until] {
            assert_eq!(parse("14d"), Some(JAN_31_UTC - 14 * DAY));
            assert_eq!(parse("12h"), Some(JAN_31_UTC - 12 * HOUR));
            assert_eq!(parse("2w"), Some(JAN_31_UTC - 14 * DAY));
        }
    }

    #[test]
    fn anything_else_is_refused() {
        for value in [
            "",
            "d",
            "-3d",
            "+3d",
            "3m",
            "14",
            "yesterday",
            "2026-02-30",
            "2026-01",
            "99999999999999999d",
            "2026-01-31T00:00:00.500Z",
            "2026-01-31T00:00:00.500",
            "３d",
            "3日",
        ] {
            assert_eq!(since(value), None, "{value:?}");
        }
    }

    #[test]
    fn a_window_is_empty_when_its_ends_meet_or_cross() {
        let window = |since, until| Window { since, until };
        assert!(window(Some(10), Some(10)).is_empty());
        assert!(window(Some(11), Some(10)).is_empty());
        assert!(!window(Some(10), Some(11)).is_empty());
        assert!(!window(Some(10), None).is_empty());
        assert!(!window(None, Some(10)).is_empty());
    }
}
