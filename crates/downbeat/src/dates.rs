//! A task's dates: what its `dates` rule says about one date ([`DateIs`]), helpers that ask a rule
//! about dates the way the engine does, and [`date!`](crate::date), a date checked when the code is
//! built.

use chrono::{DateTime, NaiveDate, NaiveDateTime, TimeZone, Utc};
use chrono_tz::Tz;

/// How many days before a date the latest of a task's dates is looked for.
pub(crate) const LOOK_BACK_DAYS: usize = 31;

/// What a task's `dates` rule says about one date: off, with the reason shown wherever the gap is
/// shown, or open, with the time a run for it may start from and the time by which each of its
/// calls must start, each optional.
///
/// ```
/// use downbeat::prelude::*;
///
/// fn sessions(date: NaiveDate) -> DateIs {
///     use chrono::Datelike as _;
///     DateIs::open_if(!matches!(date.weekday(), Weekday::Sat | Weekday::Sun), "weekend")
///         .from(date.and_time(time!("15:30")))
///         .until(date.and_time(time!("23:00")))
/// }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DateIs(Verdict<At>);

/// A time given to [`DateIs::from`] or [`DateIs::until`]: an instant, a `DateTime` in any zone, or a
/// local date-time, a `NaiveDateTime`, read in the definition's zone. A local time is read by the
/// rule of [`time::at`](crate::time::at) for clock changes: one that does not exist (clocks moved
/// forward) is the next valid instant, and one that happens twice (clocks moved back) is the first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct At(Moment);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Moment {
    Instant(DateTime<Utc>),
    Local(NaiveDateTime),
}

impl<Z: TimeZone> From<DateTime<Z>> for At {
    fn from(at: DateTime<Z>) -> At {
        At(Moment::Instant(at.to_utc()))
    }
}

impl From<NaiveDateTime> for At {
    fn from(at: NaiveDateTime) -> At {
        At(Moment::Local(at))
    }
}

impl At {
    /// The instant, with a local time read in `zone`.
    fn resolve(self, zone: Tz) -> DateTime<Utc> {
        match self.0 {
            Moment::Instant(at) => at,
            Moment::Local(local) => crate::schedule::times::resolve(zone, local),
        }
    }
}

/// What a rule says about a date, with its times as `T`: [`At`] as the rule gives them, or instants
/// once read in the definition's zone.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Verdict<T> {
    Off(String),
    Open { from: Option<T>, until: Option<T> },
}

impl<T> Verdict<T> {
    fn off_reason(&self) -> Option<&str> {
        match self {
            Verdict::Off(reason) => Some(reason),
            Verdict::Open { .. } => None,
        }
    }
}

impl DateIs {
    /// The date is not one of the task's: a run for it is skipped, and the calendar shows the
    /// reason.
    pub fn off(reason: impl Into<String>) -> DateIs {
        DateIs(Verdict::Off(reason.into()))
    }

    /// The date is one of the task's, and a run for it may start at any time.
    pub fn open() -> DateIs {
        DateIs(Verdict::Open { from: None, until: None })
    }

    /// Open when `condition` holds, otherwise off for `reason`.
    pub fn open_if(condition: bool, reason: impl Into<String>) -> DateIs {
        if condition { DateIs::open() } else { DateIs::off(reason) }
    }

    /// A run for the date waits until `at` before its first call; `at` is an instant or a local
    /// date-time in the definition's zone, as [`At`] says. Default date choices pass over a date
    /// whose `from` has not come. Does nothing to an off date.
    #[must_use]
    pub fn from(self, at: impl Into<At>) -> DateIs {
        match self.0 {
            Verdict::Open { until, .. } => DateIs(Verdict::Open { from: Some(at.into()), until }),
            off @ Verdict::Off(_) => DateIs(off),
        }
    }

    /// No call of a run for the date may start after `at`, an instant or a local date-time in the
    /// definition's zone, as [`At`] says: a run that would ends as expired. Does nothing to an off
    /// date.
    #[must_use]
    pub fn until(self, at: impl Into<At>) -> DateIs {
        match self.0 {
            Verdict::Open { from, .. } => DateIs(Verdict::Open { from, until: Some(at.into()) }),
            off @ Verdict::Off(_) => DateIs(off),
        }
    }

    /// The reason the date is off; `None` when it is open.
    pub(crate) fn off_reason(&self) -> Option<&str> {
        self.0.off_reason()
    }

    /// The answer with its times read in `zone`, the definition's.
    pub(crate) fn resolve(self, zone: Tz) -> ResolvedDate {
        ResolvedDate(match self.0 {
            Verdict::Off(reason) => Verdict::Off(reason),
            Verdict::Open { from, until } => {
                Verdict::Open { from: from.map(|at| at.resolve(zone)), until: until.map(|at| at.resolve(zone)) }
            }
        })
    }
}

/// What a task's `dates` rule says about one date, with its times read in the definition's zone:
/// the only form the engine reads a rule's times in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedDate(Verdict<DateTime<Utc>>);

impl ResolvedDate {
    /// The reason the date is off; `None` when it is open.
    pub(crate) fn off_reason(&self) -> Option<&str> {
        self.0.off_reason()
    }

    /// The time a run for an open date may start from, if it must wait.
    pub(crate) fn ready_at(&self) -> Option<DateTime<Utc>> {
        match self.0 {
            Verdict::Open { from, .. } => from,
            Verdict::Off(_) => None,
        }
    }

    /// The latest time a call of a run for an open date may start, if it has one.
    pub(crate) fn latest_start(&self) -> Option<DateTime<Utc>> {
        match self.0 {
            Verdict::Open { until, .. } => until,
            Verdict::Off(_) => None,
        }
    }

    /// What the date allows a run's first call at `now`, in the order a run acts on it (spec 6.9):
    /// an off date, then a latest start that has passed, then a ready time still to come.
    pub(crate) fn call_at(&self, now: DateTime<Utc>) -> CallAt<'_> {
        match &self.0 {
            Verdict::Off(reason) => CallAt::Off(reason),
            Verdict::Open { until: Some(until), .. } if now > *until => CallAt::PastLatestStart(*until),
            Verdict::Open { from: Some(from), .. } if *from > now => CallAt::NotReadyUntil(*from),
            Verdict::Open { .. } => CallAt::Go,
        }
    }

    /// Whether the date is open and its `from`, if any, is not after `now`.
    pub(crate) fn is_ready_by(&self, now: DateTime<Utc>) -> bool {
        self.off_reason().is_none() && self.ready_at().is_none_or(|ready| ready <= now)
    }
}

/// What a task's `dates` rule allows a run's first call, from [`ResolvedDate::call_at`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum CallAt<'a> {
    /// The date is off, for this reason.
    Off(&'a str),
    /// The date's latest start, this time, has passed.
    PastLatestStart(DateTime<Utc>),
    /// The date is not ready until this time.
    NotReadyUntil(DateTime<Utc>),
    /// The call may start.
    Go,
}

/// Whether `rule` says `date` is one of the task's dates, whatever its `from` and `until`. A rule
/// that takes the task's input is passed as a closure: `|date| sessions(date, &market)`.
pub fn is_open(rule: impl Fn(NaiveDate) -> DateIs, date: NaiveDate) -> bool {
    rule(date).off_reason().is_none()
}

/// The latest date before `date` that `rule` says is open, looking back at most 31 days, as the
/// engine does for a task's dates; `None` when none of them is. A rule that takes the task's input
/// is passed as a closure: `|date| sessions(date, &market)`.
pub fn latest_open_before(rule: impl Fn(NaiveDate) -> DateIs, date: NaiveDate) -> Option<NaiveDate> {
    let Ok(found) =
        latest_on_or_before(date.pred_opt()?, |date| Ok::<_, std::convert::Infallible>(is_open(&rule, date)));
    found
}

/// The latest date on or before `from` that `wanted` accepts, looking back [`LOOK_BACK_DAYS`] days;
/// `None` when none of them is. An error from `wanted` stops the search.
pub(crate) fn latest_on_or_before<E>(
    from: NaiveDate,
    mut wanted: impl FnMut(NaiveDate) -> Result<bool, E>,
) -> Result<Option<NaiveDate>, E> {
    for date in from.iter_days().rev().take(LOOK_BACK_DAYS + 1) {
        if wanted(date)? {
            return Ok(Some(date));
        }
    }
    Ok(None)
}

/// A `NaiveDate` from a `"YYYY-MM-DD"` literal, checked when the code is built: a malformed or
/// impossible date, such as `date!("2030-02-30")`, fails `cargo check`.
///
/// ```
/// let date = downbeat::date!("2030-01-07");
/// assert_eq!(date.to_string(), "2030-01-07");
/// ```
#[macro_export]
macro_rules! date {
    ($text:literal) => {{
        // No bindings here: a binding's name could be a unit struct at the call site, such as a task.
        const PARTS: (i32, u32, u32) = $crate::__private::parse_date($text);
        const DATE: $crate::__private::NaiveDate =
            $crate::__private::NaiveDate::from_ymd_opt(PARTS.0, PARTS.1, PARTS.2)
                .expect("date! names a day that does not exist");
        DATE
    }};
}

/// The year, month and day of a `"YYYY-MM-DD"` text, for [`date!`](crate::date), evaluated when the
/// code is built.
#[doc(hidden)]
pub const fn parse_date(text: &str) -> (i32, u32, u32) {
    let bytes = text.as_bytes();
    assert!(bytes.len() == 10 && bytes[4] == b'-' && bytes[7] == b'-', "date! takes a date written YYYY-MM-DD");
    let year = digit(bytes, 0) * 1000 + digit(bytes, 1) * 100 + digit(bytes, 2) * 10 + digit(bytes, 3);
    let month = digit(bytes, 5) * 10 + digit(bytes, 6);
    let day = digit(bytes, 8) * 10 + digit(bytes, 9);
    #[expect(clippy::cast_possible_wrap, reason = "four digits fit an i32")]
    (year as i32, month, day)
}

const fn digit(bytes: &[u8], index: usize) -> u32 {
    let byte = bytes[index];
    assert!(byte.is_ascii_digit(), "date! takes a date written YYYY-MM-DD, with digits only");
    (byte - b'0') as u32
}

#[cfg(test)]
mod tests {

    /// A task is a unit struct, so a name the macro used at the call site could be one.
    #[test]
    fn date_works_beside_unit_structs_named_like_its_parts() {
        #[expect(non_camel_case_types, reason = "named like a task, which is a unit struct")]
        struct year;
        #[expect(non_camel_case_types, reason = "named like a task, which is a unit struct")]
        struct day;
        let _ = (year, day);
        assert_eq!(crate::date!("2030-01-07"), chrono::NaiveDate::from_ymd_opt(2030, 1, 7).unwrap());
    }

    use super::*;
    use chrono::{Datelike as _, Weekday};

    fn weekdays(date: NaiveDate) -> DateIs {
        DateIs::open_if(!matches!(date.weekday(), Weekday::Sat | Weekday::Sun), "weekend")
    }

    #[test]
    fn open_if_is_open_when_the_condition_holds_and_off_with_the_reason_otherwise() {
        assert_eq!(DateIs::open_if(true, "weekend"), DateIs::open());
        assert_eq!(DateIs::open_if(false, "weekend"), DateIs::off("weekend"));
        assert_eq!(DateIs::open_if(false, "weekend").off_reason(), Some("weekend"));
    }

    #[test]
    fn from_and_until_set_an_open_date_s_times_and_do_nothing_to_an_off_one() {
        let (from, until) = (crate::date!("2030-01-07").and_hms_opt(9, 0, 0).unwrap().and_utc(), DateTime::UNIX_EPOCH);
        let open = DateIs::open().from(from).until(until).resolve(chrono_tz::UTC);
        assert_eq!((open.ready_at(), open.latest_start()), (Some(from), Some(until)));
        let off = DateIs::off("holiday").from(from).until(until);
        assert_eq!(off, DateIs::off("holiday"));
        let off = off.resolve(chrono_tz::UTC);
        assert_eq!(off.off_reason(), Some("holiday"));
        assert!(!off.is_ready_by(from));
        assert!(open.is_ready_by(from) && !open.is_ready_by(from - chrono::TimeDelta::seconds(1)));
    }

    fn utc(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text).unwrap().to_utc()
    }

    #[test]
    fn a_local_time_is_read_in_the_zone() {
        let date = crate::date!("2030-01-07");
        let is = DateIs::open()
            .from(date.and_time(crate::time!("18:00")))
            .until(date.and_time(crate::time!("23:00")))
            .resolve(chrono_tz::Asia::Kolkata);
        assert_eq!(is.ready_at(), Some(utc("2030-01-07T12:30:00Z")));
        assert_eq!(is.latest_start(), Some(utc("2030-01-07T17:30:00Z")));
    }

    #[test]
    fn a_local_time_the_clocks_skip_is_read_as_time_at_reads_it() {
        // 2030-03-31 01:00 GMT becomes 02:00 BST in London, so 01:30 does not exist.
        let (date, time) = (crate::date!("2030-03-31"), crate::time!("01:30"));
        let zone = chrono_tz::Europe::London;
        let is = DateIs::open().from(date.and_time(time)).resolve(zone);
        assert_eq!(is.ready_at(), Some(crate::time::at(date, time, zone)));
        assert_eq!(is.ready_at(), Some(utc("2030-03-31T01:00:00Z")), "the next valid instant");
    }

    #[test]
    fn an_instant_in_any_zone_is_the_same_instant_in_every_zone() {
        let instant = DateTime::parse_from_rfc3339("2030-01-07T18:00:00+05:30").unwrap();
        let is = DateIs::open().from(instant).until(instant).resolve(chrono_tz::America::New_York);
        assert_eq!(is.ready_at(), Some(utc("2030-01-07T12:30:00Z")));
        assert_eq!(is.latest_start(), Some(utc("2030-01-07T12:30:00Z")));
    }

    #[test]
    fn an_off_date_ignores_local_times() {
        let local = crate::date!("2030-01-07").and_time(crate::time!("18:00"));
        let off = DateIs::off("holiday").from(local).until(local);
        assert_eq!(off, DateIs::off("holiday"));
        let resolved = off.resolve(chrono_tz::Asia::Kolkata);
        assert_eq!((resolved.ready_at(), resolved.latest_start()), (None, None));
        assert_eq!(resolved.call_at(DateTime::UNIX_EPOCH), CallAt::Off("holiday"));
    }

    #[test]
    fn latest_open_before_looks_back_from_the_day_before_for_at_most_31_days() {
        assert_eq!(latest_open_before(weekdays, crate::date!("2030-01-08")), Some(crate::date!("2030-01-07")));
        assert_eq!(
            latest_open_before(weekdays, crate::date!("2030-01-07")),
            Some(crate::date!("2030-01-04")),
            "a Monday's is the Friday before"
        );
        let new_year = |date: NaiveDate| DateIs::open_if(date == crate::date!("2030-01-01"), "not new year");
        assert_eq!(latest_open_before(new_year, crate::date!("2030-02-02")), Some(crate::date!("2030-01-01")));
        assert_eq!(latest_open_before(new_year, crate::date!("2030-02-03")), None, "32 days back is not looked at");
        assert_eq!(latest_open_before(new_year, crate::date!("2030-01-01")), None, "the date itself is not before it");
        assert!(is_open(weekdays, crate::date!("2030-01-07")) && !is_open(weekdays, crate::date!("2030-01-05")));
    }

    #[test]
    fn date_reads_the_literal() {
        assert_eq!(crate::date!("2030-12-31"), NaiveDate::from_ymd_opt(2030, 12, 31).unwrap());
        assert_eq!(parse_date("0001-02-03"), (1, 2, 3));
    }
}
