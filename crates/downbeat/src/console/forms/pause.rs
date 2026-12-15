//! The pause form and what it posts: a note, and an end that is a wall time in the definition's
//! zone or "until resumed". Pausing a task or schedule and pausing a queue or everything show and
//! read it the same.

use jiff::Timestamp;
use maud::{Markup, html};

use super::Fields;
use super::action::NOTE_FIELD;
use crate::console::Page;
use crate::console::components::{csrf_field, heading};
use crate::operations::Error;
use crate::rpc::types::{PauseKind, PauseRequest};
use crate::zone::IanaZone;

/// The field holding when a pause ends, a date and time in the definition's zone.
pub(crate) const UNTIL_FIELD: &str = "until";
/// The checkbox that makes a pause last until someone resumes it.
pub(crate) const UNTIL_RESUMED_FIELD: &str = "until_resumed";

/// What resuming `kind` `name` does, which a resume's confirm step shows.
pub(crate) fn resume_effect(kind: PauseKind, name: &str) -> String {
    let target = match kind {
        PauseKind::All => "everything".to_owned(),
        _ => format!("{} {name}", kind.as_str()),
    };
    format!(
        "Would resume {target}; runs it held are claimed as usual, and scheduled runs whose occurrence has expired end as expired."
    )
}

/// The form that starts a pause, posting to `action`: why, and until when. `holds` says what the
/// pause holds; Back goes to `back`.
pub(crate) fn pause_form(page: &Page, title: &str, holds: &str, action: &str, back: &str) -> Markup {
    let ends = format!("Ends at ({})", page.zone().name());
    html! {
        (heading(page.clock(), title, None))
        form.panel method="post" action=(action) data-test="pause-form" {
            (csrf_field(page.session()))
            p.muted { (holds) }
            label for="note" { "Why " span.muted { "kept in the audit" } }
            input id="note" type="text" name=(NOTE_FIELD) required data-test="note";
            label for="until" { (ends) }
            input id="until" type="datetime-local" name=(UNTIL_FIELD) data-test="until";
            label for="until-resumed" {
                input id="until-resumed" type="checkbox" name=(UNTIL_RESUMED_FIELD) value="true" data-test="until-resumed";
                "Until someone resumes it"
            }
            p.hint { "Otherwise the pause ends at the time above." }
            div.actions {
                button.primary data-test="preview" { "Preview" }
                a.button href=(back) data-test="back" { "Back" }
            }
        }
    }
}

/// The pause the posted form asks for. The operation refuses a missing note or end itself.
pub(crate) fn pause_request(fields: &Fields, zone: &IanaZone) -> Result<PauseRequest, Error> {
    let request = PauseRequest::new(fields.get(NOTE_FIELD).unwrap_or_default());
    if fields.get(UNTIL_RESUMED_FIELD).is_some() {
        return Ok(request.until_resumed());
    }
    match fields.get(UNTIL_FIELD).map(str::trim).filter(|text| !text.is_empty()) {
        Some(text) => Ok(request.until(wall_time_in(text, zone)?)),
        None => Ok(request),
    }
}

/// A date and time as a `datetime-local` field posts it (`2026-12-04T18:00`), read in `zone`;
/// as [`super::wall_time_in_zone`] reads it.
fn wall_time_in(text: &str, zone: &IanaZone) -> Result<Timestamp, Error> {
    let wall = super::wall_time(text).ok_or_else(|| Error::BadInput(format!("{text} is not a date and time")))?;
    super::wall_time_in_zone(wall, zone).map_err(|skipped| Error::BadInput(skipped.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pause_end_is_read_in_the_definitions_zone() {
        let kolkata = IanaZone::parse("Asia/Kolkata").unwrap();
        assert_eq!(
            wall_time_in("2026-12-04T18:00", &kolkata).unwrap(),
            "2026-12-04T12:30:00Z".parse::<Timestamp>().unwrap()
        );
        assert_eq!(
            wall_time_in("2026-12-04T18:00:30", &kolkata).unwrap(),
            "2026-12-04T12:30:30Z".parse::<Timestamp>().unwrap()
        );
        let london = IanaZone::parse("Europe/London").unwrap();
        let gap = wall_time_in("2026-03-29T01:30", &london);
        assert!(
            matches!(&gap, Err(Error::BadInput(message)) if message == &super::super::SkippedTime.to_string()),
            "in the spring gap: refused, {gap:?}"
        );
        assert!(matches!(wall_time_in("tomorrow", &kolkata), Err(Error::BadInput(_))));
    }
}
