//! Where a page of the calendar's two reads continues.

use jiff::Timestamp;
use jiff::civil::Date;

use super::super::{Error, bad_cursor};
use crate::schedule::CompiledSchedule;

/// Where a schedule sits in `calendar.schedules`: those that fire by first occurrence, then name,
/// before those that are off, by name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Position {
    Runs(Timestamp, String),
    Off(String),
}

/// Where a page of `calendar.schedules` continues: its date, and after which schedule. Written
/// `2026-12-21_r_{first, in nanoseconds}_{name}` or `2026-12-21_o_{name}`; the name goes last, so
/// one with `_` reads back whole.
pub(super) struct SchedulesCursor {
    pub(super) date: Date,
    pub(super) after: Position,
}

impl SchedulesCursor {
    pub(super) fn parse(text: &str) -> Result<SchedulesCursor, Error> {
        let mut parts = text.splitn(3, '_');
        let (Some(date), Some(kind), Some(rest)) = (parts.next(), parts.next(), parts.next()) else {
            return Err(bad_cursor());
        };
        let date = date.parse().map_err(|_| bad_cursor())?;
        let after = match kind {
            "r" => {
                let (first, name) = rest.split_once('_').ok_or_else(bad_cursor)?;
                Position::Runs(instant(first)?, name.to_owned())
            }
            "o" => Position::Off(rest.to_owned()),
            _ => return Err(bad_cursor()),
        };
        Ok(SchedulesCursor { date, after })
    }

    pub(super) fn text(date: Date, after: &Position) -> String {
        match after {
            Position::Runs(first, name) => format!("{date}_r_{}_{name}", first.as_nanosecond()),
            Position::Off(name) => format!("{date}_o_{name}"),
        }
    }
}

/// Where a page of `calendar.occurrences` continues: its date, the `from` and whether the one
/// `schedule` it was made with, and after which occurrence. Written
/// `2026-12-21_{from, in nanoseconds, or nothing}_{a for all schedules, s for one}_{at, in
/// nanoseconds}_{schedule}`; with one schedule, the occurrence's is that one.
pub(super) struct OccurrencesCursor {
    pub(super) date: Date,
    pub(super) from: Option<Timestamp>,
    pub(super) only: bool,
    pub(super) at: Timestamp,
    pub(super) schedule: String,
}

impl OccurrencesCursor {
    pub(super) fn parse(text: &str) -> Result<OccurrencesCursor, Error> {
        let mut parts = text.splitn(5, '_');
        let (Some(date), Some(from), Some(only), Some(at), Some(schedule)) =
            (parts.next(), parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(bad_cursor());
        };
        Ok(OccurrencesCursor {
            date: date.parse().map_err(|_| bad_cursor())?,
            from: Some(from).filter(|from| !from.is_empty()).map(instant).transpose()?,
            only: match only {
                "a" => false,
                "s" => true,
                _ => return Err(bad_cursor()),
            },
            at: instant(at)?,
            schedule: schedule.to_owned(),
        })
    }

    pub(super) fn text(
        date: Date,
        from: Option<Timestamp>,
        only: bool,
        at: Timestamp,
        schedule: &CompiledSchedule,
    ) -> String {
        let from = from.map_or_else(String::new, |from| from.as_nanosecond().to_string());
        let only = if only { "s" } else { "a" };
        format!("{date}_{from}_{only}_{}_{}", at.as_nanosecond(), schedule.name)
    }
}

/// An instant a cursor holds, in nanoseconds.
fn instant(text: &str) -> Result<Timestamp, Error> {
    Timestamp::from_nanosecond(text.parse().map_err(|_| bad_cursor())?).map_err(|_| bad_cursor())
}
