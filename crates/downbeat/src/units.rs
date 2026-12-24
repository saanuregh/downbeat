//! `30.minutes()`: the one notation for durations in limits and schedules.

use std::time::Duration;

/// Durations written as `30.seconds()`, `5.minutes()`, `2.hours()` or `30.days()`. One too long for a
/// `Duration` is the longest it holds.
pub trait DurationExt {
    /// This many seconds.
    fn seconds(self) -> Duration;
    /// This many minutes.
    fn minutes(self) -> Duration;
    /// This many hours.
    fn hours(self) -> Duration;
    /// This many days of 24 hours.
    fn days(self) -> Duration;
}

impl DurationExt for u64 {
    fn seconds(self) -> Duration {
        Duration::from_secs(self)
    }
    fn minutes(self) -> Duration {
        Duration::from_secs(self.saturating_mul(60))
    }
    fn hours(self) -> Duration {
        Duration::from_secs(self.saturating_mul(3600))
    }
    fn days(self) -> Duration {
        Duration::from_secs(self.saturating_mul(86_400))
    }
}

/// Short human form used in `check`, descriptions and reasons: `500ms`, `90s`, `30m`, `2h`, `1d`,
/// `1h30m`.
pub(crate) fn format_duration(duration: Duration) -> String {
    if duration.is_zero() {
        return "0s".to_owned();
    }
    let mut seconds = duration.as_secs();
    if seconds == 0 {
        let millis = duration.subsec_millis();
        return if millis > 0 { format!("{millis}ms") } else { "<1ms".to_owned() };
    }
    let mut out = String::new();
    for (unit, size) in [("d", 86_400), ("h", 3600), ("m", 60), ("s", 1)] {
        if seconds >= size {
            out += &(seconds / size).to_string();
            out += unit;
            seconds %= size;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_durations_compactly() {
        assert_eq!(format_duration(90.seconds()), "1m30s");
        assert_eq!(format_duration(2.hours()), "2h");
        assert_eq!(format_duration(26.hours()), "1d2h");
        assert_eq!(format_duration(Duration::ZERO), "0s");
        assert_eq!(format_duration(Duration::from_millis(500)), "500ms");
        assert_eq!(format_duration(Duration::from_millis(1)), "1ms");
        assert_eq!(format_duration(Duration::from_micros(500)), "<1ms");
    }

    #[test]
    fn a_duration_too_long_is_the_longest() {
        for longest in [u64::MAX.minutes(), u64::MAX.hours(), u64::MAX.days()] {
            assert_eq!(longest, Duration::from_secs(u64::MAX));
        }
    }
}
