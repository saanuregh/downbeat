//! A task's dates and window: a run's window for its date, read from the entry's time functions,
//! helpers that ask a `dates` rule about dates the way the engine does, and
//! [`date!`](crate::date), a date checked when the code is built.

use std::time::Duration;

use jiff::{Timestamp, ZonedDateTime, civil};

use crate::zone::IanaZone;

/// How many days before a date the latest of a task's dates is looked for.
pub(crate) const LOOK_BACK_DAYS: usize = 31;

/// A time a time function gives: an instant, from a [`Timestamp`] or [`ZonedDateTime`], or a local
/// date-time, [`civil::DateTime`], read in the definition's zone. A local time is read by the rule
/// of [`time::at`](crate::time::at) for clock changes: one that does not exist (clocks moved
/// forward) is the next valid instant, and one that happens twice (clocks moved back) is the first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct At(Moment);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Moment {
    Instant(Timestamp),
    Local(civil::DateTime),
}

impl From<Timestamp> for At {
    fn from(at: Timestamp) -> At {
        At(Moment::Instant(at))
    }
}

impl From<ZonedDateTime> for At {
    fn from(at: ZonedDateTime) -> At {
        At(Moment::Instant(at.timestamp()))
    }
}

impl From<civil::DateTime> for At {
    fn from(at: civil::DateTime) -> At {
        At(Moment::Local(at))
    }
}

impl At {
    /// The instant, with a local time read in `zone`.
    pub(crate) fn resolve(self, zone: &IanaZone) -> Timestamp {
        match self.0 {
            Moment::Instant(at) => at,
            Moment::Local(local) => crate::schedule::times::resolve(zone, local),
        }
    }
}

/// A time one of a task's time functions gave for a date, read in the definition's zone, with the
/// function's name, which the reasons show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Bound {
    pub(crate) at: Timestamp,
    pub(crate) function: &'static str,
}

/// A run's window for its date: what the entry's `not_before`, `start_by` and `finish_by` gave for
/// it, each `None` without the setting or when its function set no bound for the date, and the
/// run's own `start_within`, `None` until [`Window::with_start_within`] adds it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Window {
    pub(crate) not_before: Option<Bound>,
    pub(crate) start_by: Option<Bound>,
    pub(crate) finish_by: Option<Bound>,
    pub(crate) start_within: Option<StartWithin>,
}

impl Window {
    /// The window of a run that became due at `from`, with its task's `start_within`, `within`.
    #[must_use]
    pub(crate) fn with_start_within(self, from: Timestamp, within: Duration) -> Window {
        Window { start_within: Some(StartWithin { from, within }), ..self }
    }

    /// The latest time a call of a run for the date may start, if it has one: the earliest of its
    /// `start_by`, its `finish_by` less `longest_call`, the call's timeout and time to stop (`None`
    /// for a call with no timeout, which must start by the `finish_by` itself), and its
    /// `start_within` after it became due. On a tie, the first of them in that order.
    pub(crate) fn latest_start(&self, longest_call: Option<Duration>) -> Option<LatestStart> {
        let start_by = self.start_by.map(|bound| LatestStart { at: bound.at, set_by: SetBy::StartBy(bound.function) });
        let finishing = self.finish_by.map(|bound| {
            let at = longest_call.map_or(bound.at, |call| crate::time::minus(bound.at, call));
            let finishing = Finishing { by: bound.at, longest_call };
            LatestStart { at, set_by: SetBy::FinishBy { function: bound.function, finishing } }
        });
        let start_within = self.start_within.map(|start_within| {
            let at = crate::time::plus(start_within.from, start_within.within);
            LatestStart { at, set_by: SetBy::StartWithin(start_within) }
        });
        // `min_by_key` keeps the first of equal keys.
        [start_by, finishing, start_within].into_iter().flatten().min_by_key(|latest| latest.at)
    }

    /// What the window allows a call of a run at `now`, in the order a run acts on it (spec 6.9): a
    /// latest start that has passed, then a `not_before` still to come. `longest_call` is as
    /// [`Window::latest_start`] takes it.
    pub(crate) fn call_at(&self, now: Timestamp, longest_call: Option<Duration>) -> CallAt {
        match self.latest_start(longest_call) {
            Some(latest) if now > latest.at => CallAt::PastLatestStart(latest),
            _ => match self.not_before {
                Some(not_before) if not_before.at > now => CallAt::NotReadyUntil(not_before),
                _ => CallAt::Go,
            },
        }
    }
}

/// The latest time a call of a run for a date may start, and what set it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LatestStart {
    pub(crate) at: Timestamp,
    pub(crate) set_by: SetBy,
}

/// What set a latest start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SetBy {
    /// The date's `start_by`, from the function of this name.
    StartBy(&'static str),
    /// The date's `finish_by`, from the function of this name, less a call.
    FinishBy { function: &'static str, finishing: Finishing },
    /// The task's `start_within`, after the run became due.
    StartWithin(StartWithin),
}

/// A run's `start_within`: from when it became due, the later of its due time and when it was
/// created, as the server's sweep counts it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StartWithin {
    pub(crate) from: Timestamp,
    pub(crate) within: Duration,
}

/// A latest start from a date's `finish_by`: the deadline, and the longest a call may last (its
/// timeout and time to stop), or `None` for a call with no timeout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Finishing {
    pub(crate) by: Timestamp,
    pub(crate) longest_call: Option<Duration>,
}

/// What a run's window allows a call, from [`Window::call_at`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CallAt {
    /// The date's latest start has passed.
    PastLatestStart(LatestStart),
    /// The date's `not_before` has not come.
    NotReadyUntil(Bound),
    /// The call may start.
    Go,
}

/// The latest date before `date` that `rule` is true for, looking back at most 31 days, as the
/// engine does for a task's dates; `None` when it is true for none of them. A rule that takes the
/// task's input is passed as a closure: `|date| sessions(date, &market)`.
pub fn latest_open_before(rule: impl Fn(civil::Date) -> bool, date: civil::Date) -> Option<civil::Date> {
    let Ok(found) = latest_on_or_before(date.yesterday().ok()?, |date| Ok::<_, std::convert::Infallible>(rule(date)));
    found
}

/// Every calendar date from `start` onwards, stopping at `Date::MAX`.
pub(crate) fn days_from(start: civil::Date) -> impl Iterator<Item = civil::Date> {
    std::iter::successors(Some(start), |date| date.tomorrow().ok())
}

/// Every calendar date from `first` through `last` inclusive; empty when `first > last`.
pub(crate) fn days_through(first: civil::Date, last: civil::Date) -> impl Iterator<Item = civil::Date> {
    days_from(first).take_while(move |date| *date <= last)
}

/// The latest date on or before `from` that `wanted` accepts, looking back [`LOOK_BACK_DAYS`] days;
/// `None` when none of them is. An error from `wanted` stops the search.
pub(crate) fn latest_on_or_before<E>(
    from: civil::Date,
    mut wanted: impl FnMut(civil::Date) -> Result<bool, E>,
) -> Result<Option<civil::Date>, E> {
    for date in std::iter::successors(Some(from), |d| d.yesterday().ok()).take(LOOK_BACK_DAYS + 1) {
        if wanted(date)? {
            return Ok(Some(date));
        }
    }
    Ok(None)
}

/// A [`jiff::civil::Date`] from a `"YYYY-MM-DD"` literal, checked when the code is built: a
/// malformed or impossible date, such as `date!("2030-02-30")`, fails `cargo check`.
///
/// ```
/// let date = downbeat::date!("2030-01-07");
/// assert_eq!(date.to_string(), "2030-01-07");
/// ```
#[macro_export]
macro_rules! date {
    ($text:literal) => {{
        // No bindings here: a binding's name could be a unit struct at the call site, such as a task.
        const PARTS: (i16, i8, i8) = $crate::__private::parse_date($text);
        const DATE: $crate::__private::Date = $crate::__private::Date::constant(PARTS.0, PARTS.1, PARTS.2);
        DATE
    }};
}

/// The year, month and day of a `"YYYY-MM-DD"` text, for [`date!`](crate::date), evaluated when the
/// code is built.
#[doc(hidden)]
pub const fn parse_date(text: &str) -> (i16, i8, i8) {
    let bytes = text.as_bytes();
    assert!(bytes.len() == 10 && bytes[4] == b'-' && bytes[7] == b'-', "date! takes a date written YYYY-MM-DD");
    let year = digit(bytes, 0) * 1000 + digit(bytes, 1) * 100 + digit(bytes, 2) * 10 + digit(bytes, 3);
    let month = digit(bytes, 5) * 10 + digit(bytes, 6);
    let day = digit(bytes, 8) * 10 + digit(bytes, 9);
    #[expect(clippy::cast_possible_truncation, reason = "two ASCII digits are 0..=99, which fits in i8")]
    (year, month as i8, day as i8)
}

const fn digit(bytes: &[u8], index: usize) -> i16 {
    let byte = bytes[index];
    assert!(byte.is_ascii_digit(), "date! takes a date written YYYY-MM-DD, with digits only");
    (byte - b'0') as i16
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
        assert_eq!(crate::date!("2030-01-07"), jiff::civil::date(2030, 1, 7));
    }

    use super::*;
    use jiff::civil::Weekday;

    fn weekdays(date: civil::Date) -> bool {
        !matches!(date.weekday(), Weekday::Saturday | Weekday::Sunday)
    }

    fn utc(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    fn bound(at: Timestamp, function: &'static str) -> Bound {
        Bound { at, function }
    }

    #[test]
    fn a_local_time_is_read_in_the_zone() {
        let date = crate::date!("2030-01-07");
        let at = At::from(date.to_datetime(crate::time!("18:00")));
        assert_eq!(at.resolve(&IanaZone::parse("Asia/Kolkata").unwrap()), utc("2030-01-07T12:30:00Z"));
    }

    #[test]
    fn a_local_time_the_clocks_skip_is_read_as_time_at_reads_it() {
        // 2030-03-31 01:00 GMT becomes 02:00 BST in London, so 01:30 does not exist.
        let (date, time) = (crate::date!("2030-03-31"), crate::time!("01:30"));
        let zone = IanaZone::parse("Europe/London").unwrap();
        let at = At::from(date.to_datetime(time)).resolve(&zone);
        assert_eq!(at, crate::time::at(date, time, "Europe/London"));
        assert_eq!(at, utc("2030-03-31T01:00:00Z"), "the next valid instant");
    }

    #[test]
    fn an_instant_in_any_zone_is_the_same_instant_in_every_zone() {
        let instant: Timestamp = "2030-01-07T18:00:00+05:30".parse().unwrap();
        assert_eq!(
            At::from(instant).resolve(&IanaZone::parse("America/New_York").unwrap()),
            utc("2030-01-07T12:30:00Z")
        );
        let zoned: ZonedDateTime = "2030-01-07T18:00:00+05:30[Asia/Kolkata]".parse().unwrap();
        assert_eq!(At::from(zoned).resolve(&IanaZone::parse("America/New_York").unwrap()), utc("2030-01-07T12:30:00Z"));
    }

    #[test]
    fn a_window_waits_for_its_not_before_after_checking_its_latest_start() {
        let (opens, closes) = (utc("2030-01-07T09:00:00Z"), utc("2030-01-07T17:00:00Z"));
        let window = Window {
            not_before: Some(bound(opens, "opens")),
            start_by: Some(bound(closes, "closes")),
            finish_by: None,
            start_within: None,
        };
        let before = crate::time::minus(opens, Duration::from_secs(1));
        assert_eq!(window.call_at(before, None), CallAt::NotReadyUntil(bound(opens, "opens")));
        assert_eq!(window.call_at(opens, None), CallAt::Go);
        let late = window.call_at(crate::time::plus(closes, Duration::from_secs(1)), None);
        assert_eq!(late, CallAt::PastLatestStart(LatestStart { at: closes, set_by: SetBy::StartBy("closes") }));
        let backwards =
            Window { start_by: Some(bound(crate::time::minus(opens, Duration::from_hours(1)), "closes")), ..window };
        assert!(matches!(backwards.call_at(before, None), CallAt::PastLatestStart(_)), "the latest start comes first");
        assert_eq!(Window::default().call_at(before, None), CallAt::Go);
    }

    #[test]
    fn finish_by_less_the_longest_call_is_the_latest_start_unless_start_by_is_earlier() {
        let by = utc("2030-01-07T18:00:00Z");
        let call = Some(Duration::from_secs(600));
        let finishing =
            |longest_call| SetBy::FinishBy { function: "deadline", finishing: Finishing { by, longest_call } };

        let window = Window { finish_by: Some(bound(by, "deadline")), ..Window::default() };
        let latest = window.latest_start(call).unwrap();
        assert_eq!((latest.at, latest.set_by), (utc("2030-01-07T17:50:00Z"), finishing(call)));
        let latest = window.latest_start(None).unwrap();
        assert_eq!((latest.at, latest.set_by), (by, finishing(None)), "no timeout: the deadline itself");

        let earlier = Window { start_by: Some(bound(utc("2030-01-07T17:00:00Z"), "start")), ..window.clone() };
        let latest = earlier.latest_start(call).unwrap();
        assert_eq!((latest.at, latest.set_by), (utc("2030-01-07T17:00:00Z"), SetBy::StartBy("start")));
        let tie = Window { start_by: Some(bound(utc("2030-01-07T17:50:00Z"), "start")), ..window.clone() };
        assert_eq!(tie.latest_start(call).unwrap().set_by, SetBy::StartBy("start"), "on a tie, the start_by");

        assert_eq!(
            window.call_at(utc("2030-01-07T17:50:01Z"), call),
            CallAt::PastLatestStart(window.latest_start(call).unwrap())
        );
        assert_eq!(window.call_at(utc("2030-01-07T17:50:01Z"), None), CallAt::Go);
    }

    #[test]
    fn start_within_after_the_run_became_due_is_the_latest_start_when_it_is_the_earliest() {
        let due = utc("2030-01-07T09:00:00Z");
        let within = Duration::from_hours(6);
        let start_within = SetBy::StartWithin(StartWithin { from: due, within });
        let alone = Window::default().with_start_within(due, within);
        assert_eq!(
            alone.latest_start(None),
            Some(LatestStart { at: utc("2030-01-07T15:00:00Z"), set_by: start_within })
        );
        assert_eq!(alone.call_at(utc("2030-01-07T15:00:00Z"), None), CallAt::Go);
        assert!(matches!(alone.call_at(utc("2030-01-07T15:00:01Z"), None), CallAt::PastLatestStart(_)));

        let start_by = Window { start_by: Some(bound(utc("2030-01-07T12:00:00Z"), "noon")), ..alone.clone() };
        assert_eq!(start_by.latest_start(None).unwrap().set_by, SetBy::StartBy("noon"), "the earlier start_by");
        let tie = Window { start_by: Some(bound(utc("2030-01-07T15:00:00Z"), "three")), ..alone.clone() };
        assert_eq!(tie.latest_start(None).unwrap().set_by, SetBy::StartBy("three"), "on a tie, the start_by");
        let later = Window { start_by: Some(bound(utc("2030-01-07T18:00:00Z"), "six")), ..alone };
        assert_eq!(later.latest_start(None).unwrap().set_by, start_within, "the earlier start_within");
    }

    #[test]
    fn latest_open_before_looks_back_from_the_day_before_for_at_most_31_days() {
        assert_eq!(latest_open_before(weekdays, crate::date!("2030-01-08")), Some(crate::date!("2030-01-07")));
        assert_eq!(
            latest_open_before(weekdays, crate::date!("2030-01-07")),
            Some(crate::date!("2030-01-04")),
            "a Monday's is the Friday before"
        );
        let new_year = |date: civil::Date| date == crate::date!("2030-01-01");
        assert_eq!(latest_open_before(new_year, crate::date!("2030-02-02")), Some(crate::date!("2030-01-01")));
        assert_eq!(latest_open_before(new_year, crate::date!("2030-02-03")), None, "32 days back is not looked at");
        assert_eq!(latest_open_before(new_year, crate::date!("2030-01-01")), None, "the date itself is not before it");
    }

    #[test]
    fn date_reads_the_literal() {
        assert_eq!(crate::date!("2030-12-31"), jiff::civil::date(2030, 12, 31));
        assert_eq!(parse_date("0001-02-03"), (1, 2, 3));
    }
}
