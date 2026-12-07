//! Posted HTML forms: their fields, the shared preview-then-confirm flow of every action
//! ([`action`]), a form built from a task's input or output shape ([`input`], [`shape_form`]), and
//! the pause form and what it posts ([`pause`]).

pub(crate) mod action;
pub(crate) mod input;
pub(crate) mod pause;
pub(crate) mod shape_form;

use chrono::{DateTime, NaiveDateTime, Utc};
use chrono_tz::Tz;

use topcoat::context::Cx;
use topcoat::router::Body;
use topcoat::router::content::RawForm;
use topcoat::router::request::FromRequest;
use url::form_urlencoded;

/// A posted form's fields, in order, a name repeated once per value (as a group of checkboxes
/// posts). A page takes it as its body parameter: `async fn page(cx: &Cx, fields: Fields)`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Fields(Vec<(String, String)>);

impl Fields {
    pub(crate) fn parse(bytes: &[u8]) -> Fields {
        Fields(form_urlencoded::parse(bytes).map(|(name, value)| (name.into_owned(), value.into_owned())).collect())
    }

    /// The first value of the field `name`.
    pub(crate) fn get(&self, name: &str) -> Option<&str> {
        self.0.iter().find(|(field, _)| field == name).map(|(_, value)| value.as_str())
    }

    /// Every value of the field `name`, in order.
    pub(crate) fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.0.iter().filter(move |(field, _)| field == name).map(|(_, value)| value.as_str())
    }

    /// Every field, in order.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0.iter().map(|(name, value)| (name.as_str(), value.as_str()))
    }
}

/// A wall time as a `datetime-local` field writes it, `YYYY-MM-DDTHH:MM[:SS]`, in no zone yet.
pub(crate) fn wall_time(text: &str) -> Option<NaiveDateTime> {
    NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M")
        .or_else(|_| NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S"))
        .ok()
}

/// A wall time skipped by a clock change in the console's zone, so it names no instant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("That time does not exist in the console's zone: the clocks skip it.")]
pub(crate) struct SkippedTime;

/// `wall` read in `zone`. A time the clocks repeat takes the earlier instant; one they skip is
/// refused.
pub(crate) fn wall_time_in_zone(wall: NaiveDateTime, zone: Tz) -> Result<DateTime<Utc>, SkippedTime> {
    wall.and_local_timezone(zone).earliest().map(|at| at.with_timezone(&Utc)).ok_or(SkippedTime)
}

impl FromRequest for Fields {
    async fn from_request(cx: &Cx, body: Body) -> topcoat::Result<Fields> {
        let RawForm(bytes) = RawForm::from_request(cx, body).await?;
        Ok(Fields::parse(&bytes))
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::{Fields, SkippedTime, wall_time, wall_time_in_zone};

    #[test]
    fn a_wall_time_is_read_in_the_zone_refusing_a_skipped_one_and_taking_the_earlier_repeated_one() {
        let london = chrono_tz::Europe::London;
        let read = |text: &str| wall_time_in_zone(wall_time(text).unwrap(), london);
        assert_eq!(read("2030-03-31T01:30"), Err(SkippedTime), "the clocks go forward at 01:00");
        assert_eq!(read("2030-10-27T01:30"), Ok(chrono::Utc.with_ymd_and_hms(2030, 10, 27, 0, 30, 0).unwrap()));
        assert_eq!(read("2030-07-01T12:00"), Ok(chrono::Utc.with_ymd_and_hms(2030, 7, 1, 11, 0, 0).unwrap()));
    }

    #[test]
    fn fields_keep_their_order_and_every_value() {
        let fields = Fields::parse(b"task=daily+prices&tag=a&csrf=x%2By&tag=b&empty=");
        assert_eq!(fields.get("task"), Some("daily prices"));
        assert_eq!(fields.get("csrf"), Some("x+y"));
        assert_eq!(fields.all("tag").collect::<Vec<_>>(), ["a", "b"]);
        assert_eq!(fields.get("empty"), Some(""));
        assert_eq!(fields.get("missing"), None);
        assert_eq!(fields.iter().count(), 5);
    }
}
