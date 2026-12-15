//! A validated IANA time zone, such as `"Asia/Kolkata"` or `"UTC"`.
//!
//! `Definition` takes a zone name as `&str` and `Registry::build` parses it once into an
//! [`IanaZone`], so engine code, Postgres `AT TIME ZONE` queries, and stored `times_hash` strings
//! always see a canonical IANA identifier.

use std::fmt;

use jiff::Timestamp;
use jiff::civil::{Date, DateTime};
use jiff::tz::TimeZone;

/// A validated IANA time zone with a guaranteed canonical name (`"UTC"`, `"Asia/Kolkata"`, …).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct IanaZone(TimeZone);

impl IanaZone {
    /// Coordinated Universal Time (`"UTC"`).
    pub(crate) const UTC: IanaZone = IanaZone(TimeZone::UTC);

    /// Parses an IANA time zone identifier, rejecting unknown names and `"Etc/Unknown"`.
    pub(crate) fn parse(name: &str) -> Result<IanaZone, String> {
        let tz = TimeZone::get(name).map_err(|_| format!("unknown IANA time zone {name:?}"))?;
        // `TimeZone::get("Etc/Unknown")` succeeds with `iana_name() == None`, which Postgres
        // `AT TIME ZONE` and `times_hash` cannot accept.
        if tz.iana_name().is_none() {
            return Err(format!("{name:?} is not an IANA time zone"));
        }
        Ok(IanaZone(tz))
    }

    /// The canonical IANA identifier, such as `"UTC"` or `"Asia/Kolkata"`.
    pub(crate) fn name(&self) -> &str {
        self.0.iana_name().expect("IanaZone always holds a named IANA time zone")
    }

    /// The underlying Jiff time zone.
    pub(crate) fn tz(&self) -> &TimeZone {
        &self.0
    }

    /// The local civil date `at` falls on in this zone.
    pub(crate) fn date(&self, at: Timestamp) -> Date {
        self.0.to_datetime(at).date()
    }

    /// The local civil date and time `at` falls on in this zone.
    pub(crate) fn local(&self, at: Timestamp) -> DateTime {
        self.0.to_datetime(at)
    }
}

impl fmt::Display for IanaZone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

#[cfg(test)]
mod tests {
    use super::IanaZone;

    #[test]
    fn parses_canonical_iana_names_and_rejects_invalid_or_unknown() {
        assert_eq!(IanaZone::UTC.name(), "UTC");
        assert_eq!(IanaZone::parse("utc").unwrap().name(), "UTC");
        assert_eq!(IanaZone::parse("asia/kolkata").unwrap().name(), "Asia/Kolkata");
        assert_eq!(IanaZone::parse("America/New_York").unwrap().to_string(), "America/New_York");
        assert!(IanaZone::parse("Mars/Olympus_Mons").is_err());
        assert!(IanaZone::parse("Etc/Unknown").is_err());
        assert!(IanaZone::parse("+05:30").is_err());
    }
}
