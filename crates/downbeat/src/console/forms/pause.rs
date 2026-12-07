//! The pause form and what it posts: a note, and an end that is a wall time in the definition's
//! zone or "until resumed". Pausing a task or schedule and pausing a queue or everything show and
//! read it the same.

use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use topcoat::context::Cx;
use topcoat::view::{View, component, view};

use super::Fields;
use super::action::NOTE_FIELD;
use crate::console::components::{csrf_field, heading};
use crate::console::zone;
use crate::operations::Error;
use crate::rpc::types::{PauseKind, PauseRequest};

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
#[component]
pub(crate) async fn pause_form(
    cx: &Cx,
    title: &str,
    holds: &str,
    action: &str,
    back: &str,
) -> topcoat::Result<impl View> {
    let ends = format!("Ends at ({})", zone(cx).name());
    Ok(view! {
        heading(title: title)
        <form class="panel" method="post" action=(action) data-test="pause-form">
            csrf_field()
            <p class="muted">(holds)</p>
            <label for="note">"Why " <span class="muted">"kept in the audit"</span></label>
            <input id="note" type="text" name=(NOTE_FIELD) required=(true) data-test="note">
            <label for="until">(ends)</label>
            <input id="until" type="datetime-local" name=(UNTIL_FIELD) data-test="until">
            <label for="until-resumed">
                <input id="until-resumed" type="checkbox" name=(UNTIL_RESUMED_FIELD) value="true" data-test="until-resumed">
                "Until someone resumes it"
            </label>
            <p class="hint">"Otherwise the pause ends at the time above."</p>
            <div class="actions">
                <button class="primary" data-test="preview">"Preview"</button>
                <a class="button" href=(back) data-test="back">"Back"</a>
            </div>
        </form>
    })
}

/// The pause the posted form asks for. The operation refuses a missing note or end itself.
pub(crate) fn pause_request(fields: &Fields, zone: Tz) -> Result<PauseRequest, Error> {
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
fn wall_time_in(text: &str, zone: Tz) -> Result<DateTime<Utc>, Error> {
    let wall = super::wall_time(text).ok_or_else(|| Error::BadInput(format!("{text} is not a date and time")))?;
    super::wall_time_in_zone(wall, zone).map_err(|skipped| Error::BadInput(skipped.to_string()))
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    #[test]
    fn a_pause_end_is_read_in_the_definitions_zone() {
        let kolkata = chrono_tz::Asia::Kolkata;
        assert_eq!(
            wall_time_in("2026-12-04T18:00", kolkata).unwrap(),
            Utc.with_ymd_and_hms(2026, 12, 4, 12, 30, 0).unwrap()
        );
        assert_eq!(
            wall_time_in("2026-12-04T18:00:30", kolkata).unwrap(),
            Utc.with_ymd_and_hms(2026, 12, 4, 12, 30, 30).unwrap()
        );
        let gap = wall_time_in("2026-03-29T01:30", chrono_tz::Europe::London);
        assert!(
            matches!(&gap, Err(Error::BadInput(message)) if message == &super::super::SkippedTime.to_string()),
            "in the spring gap: refused, {gap:?}"
        );
        assert!(matches!(wall_time_in("tomorrow", kolkata), Err(Error::BadInput(_))));
    }
}
