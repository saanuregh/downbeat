//! Wall-clock times: [`time!`](crate::time!), a time checked when the code is built, and times on
//! dates, read the way the engine reads a schedule's times.

use std::ops::RangeInclusive;
use std::time::Duration;

use jiff::Timestamp;
use jiff::civil::{Date, Time};

use crate::zone::IanaZone;

/// Adds a `std::time::Duration` to a timestamp, clamping at `Timestamp::MAX`.
pub(crate) fn plus(at: Timestamp, duration: Duration) -> Timestamp {
    at.saturating_add(duration).expect("std::time::Duration has no calendar units")
}

/// Subtracts a `std::time::Duration` from a timestamp, clamping at `Timestamp::MIN`.
pub(crate) fn minus(at: Timestamp, duration: Duration) -> Timestamp {
    at.saturating_sub(duration).expect("std::time::Duration has no calendar units")
}

/// Elapsed time from `from` to `to`, clamped to zero when `to` is before `from`.
pub(crate) fn elapsed(from: Timestamp, to: Timestamp) -> Duration {
    Duration::try_from(to.duration_since(from)).unwrap_or_default()
}

/// The instant `time` on `date` in the IANA time zone `zone` (such as `"America/New_York"` or
/// `"Asia/Kolkata"`), by the engine's own rule for clock changes: a local time that does not exist
/// (clocks moved forward) is the next valid instant, and one that happens twice (clocks moved back)
/// is the first. Use it in a time function, such as a `not_before`, for a time in a zone other than
/// the definition's; one in the definition's zone returns the local `civil::DateTime` itself.
///
/// # Panics
///
/// When `zone` is not a known IANA time zone name.
pub fn at(date: Date, time: Time, zone: &str) -> Timestamp {
    let zone = IanaZone::parse(zone).unwrap_or_else(|error| panic!("time::at: {error}"));
    crate::schedule::times::resolve(&zone, date.to_datetime(time))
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
pub fn every(step: Duration, range: RangeInclusive<Time>) -> Vec<Time> {
    assert!(!step.is_zero(), "time::every needs a step longer than zero");
    assert!(step.subsec_nanos() == 0, "time::every steps in whole seconds");
    let whole_seconds = |t: Time| Time::new(t.hour(), t.minute(), t.second(), 0).expect("valid time");
    let (start, end) = (whole_seconds(*range.start()), whole_seconds(*range.end()));
    std::iter::successors(Some(start), |t| t.checked_add(step).ok()).take_while(|t| *t <= end).collect()
}

/// [`time!`](crate::time!), under its own name: `#[macro_export]` puts a macro at the crate root,
/// where the name `time` would be the `time` module's, and the prelude takes only the macro.
#[doc(hidden)]
#[macro_export]
macro_rules! __time {
    ($text:literal) => {{
        // No bindings here: a binding's name could be a unit struct at the call site, such as a task.
        const PARTS: (i8, i8, i8) = $crate::__private::parse_time($text);
        const TIME: $crate::__private::Time = $crate::__private::Time::constant(PARTS.0, PARTS.1, PARTS.2, 0);
        TIME
    }};
}

/// The hour, minute and second of an `"HH:MM"` or `"HH:MM:SS"` text, for [`time!`](crate::time!),
/// evaluated when the code is built.
#[doc(hidden)]
pub const fn parse_time(text: &str) -> (i8, i8, i8) {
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

const fn digit(bytes: &[u8], index: usize) -> i8 {
    let byte = bytes[index];
    assert!(byte.is_ascii_digit(), "time! takes a time written HH:MM or HH:MM:SS, with digits only");
    #[expect(clippy::cast_possible_wrap, reason = "ASCII digit 0..=9 fits in i8")]
    {
        (byte - b'0') as i8
    }
}

#[cfg(test)]
mod tests {
    use super::{at, parse_time};
    use jiff::Timestamp;
    use jiff::civil::Time;

    fn time(hour: i8, minute: i8) -> Time {
        Time::new(hour, minute, 0, 0).unwrap()
    }

    fn utc(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    #[test]
    fn time_reads_the_literal_with_or_without_seconds() {
        assert_eq!(crate::time!("17:00"), time(17, 0));
        assert_eq!(crate::time!("23:59:58"), Time::new(23, 59, 58, 0).unwrap());
        assert_eq!(parse_time("00:00"), (0, 0, 0));
        assert_eq!(parse_time("24:00"), (24, 0, 0), "parsed; the macro then refuses it as no time");
    }

    #[test]
    fn a_time_is_read_in_the_zone() {
        assert_eq!(at(crate::date!("2030-01-07"), time(9, 15), "America/New_York"), utc("2030-01-07T14:15:00Z"));
    }

    #[test]
    fn a_time_the_clocks_skip_is_the_next_valid_instant() {
        // 2030-03-10 02:00 EST becomes 03:00 EDT, so 02:30 does not exist.
        assert_eq!(at(crate::date!("2030-03-10"), time(2, 30), "America/New_York"), utc("2030-03-10T07:00:00Z"));
    }

    #[test]
    fn a_time_that_happens_twice_is_the_first() {
        // 2030-11-03 02:00 EDT becomes 01:00 EST, so 01:30 happens at 05:30 and again at 06:30 UTC.
        assert_eq!(at(crate::date!("2030-11-03"), time(1, 30), "America/New_York"), utc("2030-11-03T05:30:00Z"));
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
