//! Wall-clock times on dates, read the way the engine reads a schedule's times.

use chrono::{DateTime, NaiveDate, NaiveTime, Utc};

/// The instant `time` on `date` in `zone`, by the engine's own rule for clock changes: a local time
/// that does not exist (clocks moved forward) is the next valid instant, and one that happens twice
/// (clocks moved back) is the first. Use it to build a `dates` rule's `from` and `until`.
pub fn at(date: NaiveDate, time: NaiveTime, zone: chrono_tz::Tz) -> DateTime<Utc> {
    crate::schedule::times::resolve(zone, date.and_time(time))
}

#[cfg(test)]
mod tests {
    use super::at;
    use chrono::{DateTime, NaiveTime, Utc};
    use chrono_tz::America::New_York;

    fn time(hour: u32, minute: u32) -> NaiveTime {
        NaiveTime::from_hms_opt(hour, minute, 0).unwrap()
    }

    fn utc(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text).unwrap().to_utc()
    }

    #[test]
    fn a_time_is_read_in_the_zone() {
        assert_eq!(at(crate::date!("2030-01-07"), time(9, 15), New_York), utc("2030-01-07T14:15:00Z"));
    }

    #[test]
    fn a_time_the_clocks_skip_is_the_next_valid_instant() {
        // 2030-03-10 02:00 EST becomes 03:00 EDT, so 02:30 does not exist.
        assert_eq!(at(crate::date!("2030-03-10"), time(2, 30), New_York), utc("2030-03-10T07:00:00Z"));
    }

    #[test]
    fn a_time_that_happens_twice_is_the_first() {
        // 2030-11-03 02:00 EDT becomes 01:00 EST, so 01:30 happens at 05:30 and again at 06:30 UTC.
        assert_eq!(at(crate::date!("2030-11-03"), time(1, 30), New_York), utc("2030-11-03T05:30:00Z"));
    }
}
