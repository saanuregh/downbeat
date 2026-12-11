//! Wall-clock times: [`time!`](crate::time!), a time checked when the code is built, and times on
//! dates, read the way the engine reads a schedule's times.

use std::ops::RangeInclusive;
use std::time::Duration;

use chrono::{DateTime, NaiveDate, NaiveTime, Timelike, Utc};

/// The instant `time` on `date` in `zone`, by the engine's own rule for clock changes: a local time
/// that does not exist (clocks moved forward) is the next valid instant, and one that happens twice
/// (clocks moved back) is the first. Use it in a time function, such as a `not_before`, for a time in
/// a zone other than the definition's; one in the definition's zone returns the local date-time
/// itself.
pub fn at(date: NaiveDate, time: NaiveTime, zone: chrono_tz::Tz) -> DateTime<Utc> {
    crate::schedule::times::resolve(zone, date.and_time(time))
}

/// Every wall-clock time from the start of `range` through its end, stepping by `step`. Pass the
/// result straight to [`daily_at`](crate::daily_at), such as
/// `daily_at(time::every(15.minutes(), time!("17:00")..=time!("23:45")))`.
///
/// Returns an empty list when the start is after the end.
///
/// # Panics
///
/// When `step` is zero or has sub-second nanoseconds.
pub fn every(step: Duration, range: RangeInclusive<NaiveTime>) -> Vec<NaiveTime> {
    assert!(!step.is_zero(), "time::every needs a step longer than zero");
    assert!(step.subsec_nanos() == 0, "time::every steps in whole seconds");
    let step_secs = step.as_secs();
    let start = u64::from(range.start().num_seconds_from_midnight());
    let end = u64::from(range.end().num_seconds_from_midnight());
    let mut times = Vec::new();
    let mut at = start;
    while at <= end {
        if let Ok(secs) = u32::try_from(at)
            && let Some(time) = NaiveTime::from_num_seconds_from_midnight_opt(secs, 0)
        {
            times.push(time);
        }
        let Some(next) = at.checked_add(step_secs) else {
            break;
        };
        at = next;
    }
    times
}

/// [`time!`](crate::time!), under its own name: `#[macro_export]` puts a macro at the crate root,
/// where the name `time` would be the `time` module's, and the prelude takes only the macro.
#[doc(hidden)]
#[macro_export]
macro_rules! __time {
    ($text:literal) => {{
        // No bindings here: a binding's name could be a unit struct at the call site, such as a task.
        const PARTS: (u32, u32, u32) = $crate::__private::parse_time($text);
        const TIME: $crate::__private::NaiveTime =
            $crate::__private::NaiveTime::from_hms_opt(PARTS.0, PARTS.1, PARTS.2)
                .expect("time! names a time that does not exist");
        TIME
    }};
}

/// The hour, minute and second of an `"HH:MM"` or `"HH:MM:SS"` text, for [`time!`](crate::time!),
/// evaluated when the code is built.
#[doc(hidden)]
pub const fn parse_time(text: &str) -> (u32, u32, u32) {
    let bytes = text.as_bytes();
    assert!(
        (bytes.len() == 5 || bytes.len() == 8 && bytes[5] == b':') && bytes[2] == b':',
        "time! takes a time written HH:MM or HH:MM:SS"
    );
    let hour = digit(bytes, 0) * 10 + digit(bytes, 1);
    let minute = digit(bytes, 3) * 10 + digit(bytes, 4);
    let second = if bytes.len() == 8 { digit(bytes, 6) * 10 + digit(bytes, 7) } else { 0 };
    (hour, minute, second)
}

const fn digit(bytes: &[u8], index: usize) -> u32 {
    let byte = bytes[index];
    assert!(byte.is_ascii_digit(), "time! takes a time written HH:MM or HH:MM:SS, with digits only");
    (byte - b'0') as u32
}

#[cfg(test)]
mod tests {
    use super::{at, parse_time};
    use chrono::{DateTime, NaiveTime, Utc};
    use chrono_tz::America::New_York;

    fn time(hour: u32, minute: u32) -> NaiveTime {
        NaiveTime::from_hms_opt(hour, minute, 0).unwrap()
    }

    fn utc(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text).unwrap().to_utc()
    }

    #[test]
    fn time_reads_the_literal_with_or_without_seconds() {
        assert_eq!(crate::time!("17:00"), time(17, 0));
        assert_eq!(crate::time!("23:59:58"), NaiveTime::from_hms_opt(23, 59, 58).unwrap());
        assert_eq!(parse_time("00:00"), (0, 0, 0));
        assert_eq!(parse_time("24:00"), (24, 0, 0), "parsed; the macro then refuses it as no time");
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

    #[test]
    fn every_steps_across_an_inclusive_range() {
        use crate::DurationExt;
        let times = super::every(15.minutes(), crate::time!("17:00")..=crate::time!("17:45"));
        assert_eq!(
            times,
            vec![crate::time!("17:00"), crate::time!("17:15"), crate::time!("17:30"), crate::time!("17:45")]
        );
        assert!(super::every(15.minutes(), crate::time!("18:00")..=crate::time!("17:00")).is_empty());
        assert_eq!(super::every(1.hours(), crate::time!("23:30")..=crate::time!("23:59")), vec![crate::time!("23:30")]);
    }
}
