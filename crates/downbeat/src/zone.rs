//! A validated IANA time zone, such as `"Asia/Kolkata"` or `"UTC"`.
//!
//! `Definition` takes a zone name as `&str` and `Registry::build` parses it once into an
//! [`IanaZone`], so engine code, Postgres `AT TIME ZONE` queries, and stored `times_hash` strings
//! always see a canonical IANA identifier.

use std::fmt;

use jiff::Timestamp;
use jiff::civil::{Date, DateTime};
use jiff::tz::{AmbiguousOffset, TimeZone};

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
    #[cfg(any(feature = "console", test))]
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

    /// A local wall-clock time as an instant in this zone. Where the time does not exist (clocks
    /// moved forward), returns the next valid instant (the exact transition, e.g.
    /// `02:30:45 -> 03:00:00`); where it happens twice (clocks moved back), returns the first.
    pub(crate) fn resolve(&self, local: DateTime) -> Timestamp {
        let tz = &self.0;
        match tz.to_ambiguous_timestamp(local).offset() {
            AmbiguousOffset::Unambiguous { offset } | AmbiguousOffset::Fold { before: offset, .. } => {
                offset.to_timestamp(local).unwrap_or_else(|_| clamp_timestamp(local))
            }
            AmbiguousOffset::Gap { before, after } => {
                if let (Ok(lower), Ok(upper)) = (after.to_timestamp(local), before.to_timestamp(local))
                    && let Some(transition) =
                        tz.following(lower).take_while(|t| t.timestamp() <= upper).find(|t| t.offset() == after)
                {
                    return transition.timestamp();
                }
                before.to_timestamp(local).unwrap_or_else(|_| clamp_timestamp(local))
            }
        }
    }
}

fn clamp_timestamp(local: DateTime) -> Timestamp {
    if local.year() < 0 { Timestamp::MIN } else { Timestamp::MAX }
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

    #[test]
    fn spring_forward_gap_with_seconds_resolves_to_exact_transition() {
        let ny = IanaZone::parse("America/New_York").unwrap();
        let resolved = ny.local(ny.resolve(jiff::civil::date(2026, 3, 8).at(2, 30, 45, 0)));
        assert_eq!(resolved.strftime("%Y-%m-%d %H:%M:%S").to_string(), "2026-03-08 03:00:00");

        // Post-2038 POSIX TZ rule transition.
        let resolved_future = ny.local(ny.resolve(jiff::civil::date(2040, 3, 11).at(2, 30, 45, 0)));
        assert_eq!(resolved_future.strftime("%Y-%m-%d %H:%M:%S").to_string(), "2040-03-11 03:00:00");

        // 30-minute spring-forward gap in Australia/Lord_Howe (02:00 -> 02:30).
        let lh = IanaZone::parse("Australia/Lord_Howe").unwrap();
        let resolved_lh = lh.local(lh.resolve(jiff::civil::date(2026, 10, 4).at(2, 15, 30, 0)));
        assert_eq!(resolved_lh.strftime("%Y-%m-%d %H:%M:%S").to_string(), "2026-10-04 02:30:00");

        // Full skipped day in Pacific/Apia (2011-12-30 did not exist; clocks jumped from 12-29 24:00 to 12-31 00:00).
        let apia = IanaZone::parse("Pacific/Apia").unwrap();
        let resolved_apia = apia.local(apia.resolve(jiff::civil::date(2011, 12, 30).at(12, 0, 0, 0)));
        assert_eq!(resolved_apia.strftime("%Y-%m-%d %H:%M:%S").to_string(), "2011-12-31 00:00:00");
    }
}
