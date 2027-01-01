//! Pausing and resuming a schedule, a task, a queue or everything, the same way for each.
//!
//! `GET /pauses/{kind}/{name}` asks why and until when, in the definition's zone or until resumed, and
//! posts to the same address, which previews and, confirmed, pauses. `POST /pauses/{kind}/{name}/resume`
//! says what resuming does and, confirmed, resumes. Each goes back to the page of what it is on.

use std::sync::Arc;

use axum::Router;
use axum::extract::Path;
use axum::routing::{get, post};
use jiff::Timestamp;
use maud::{Html, html};

use super::queues::QUEUES;
use super::task::task_path;
use crate::access::Action as AccessAction;
use crate::console::components::{Clock, badge, csrf_field, path_segment};
use crate::console::forms::action::{Action, NOTE_FIELD, Note, Tone, act_or_form, confirm_then_act, refusal};
use crate::console::forms::{self, Fields};
use crate::console::page_header::Header;
use crate::console::{Console, Page, PageCtx, PageError, PageResult, Section};
use crate::operations::{Error, pauses};
use crate::rpc::types::{PauseKind, PauseRequest, PauseView};
use crate::zone::IanaZone;

/// The field holding when a pause ends, a date and time in the definition's zone.
const UNTIL_FIELD: &str = "until";
/// The checkbox that makes a pause last until someone resumes it.
const UNTIL_RESUMED_FIELD: &str = "until_resumed";

pub(super) fn register(router: Router<Arc<Console>>) -> Router<Arc<Console>> {
    router.route("/pauses/{kind}/{name}", get(form).post(pause)).route("/pauses/{kind}/{name}/resume", post(resume))
}

/// The address of the pause of `name`, which is [`PauseKind::EVERYTHING`] for everything.
pub(super) fn pause_path(kind: PauseKind, name: &str) -> String {
    format!("/pauses/{}/{}", kind.as_str(), path_segment(name))
}

/// The word a header gives a pause.
pub(super) fn paused_badge() -> Html {
    badge("wait", "paused")
}

/// What a header says of a pause: "Until 18:00, by asha@example.com: disk maintenance".
pub(super) fn pause_says(pause: &PauseView, clock: Clock<'_>, now: Timestamp) -> String {
    let until = pause.until.map_or_else(|| "resumed".to_owned(), |at| clock.short(at, now));
    format!("Until {until}, by {}: {}", pause.paused_by, pause.note)
}

/// What is paused or resumed, as the address names it.
struct Target {
    kind: PauseKind,
    name: String,
}

impl Target {
    /// The target and its page, requiring it to exist in this build (for creating a pause).
    fn of(ctx: PageCtx, named: (String, String)) -> Result<(Page, Target), PageError> {
        Self::resolve(ctx, named, AccessAction::Pause, false)
    }

    /// The target and its page for resuming: allows a removed schedule so a pause left behind by a
    /// removed schedule can still be cleared from the console (matching `operations::pauses::resume`).
    fn for_resume(ctx: PageCtx, named: (String, String)) -> Result<(Page, Target), PageError> {
        Self::resolve(ctx, named, AccessAction::Resume, true)
    }

    fn resolve(
        ctx: PageCtx,
        (kind, name): (String, String),
        action: AccessAction,
        allow_removed_schedule: bool,
    ) -> Result<(Page, Target), PageError> {
        let kind = kind.parse().unwrap_or(PauseKind::Unknown);
        let section = match kind {
            PauseKind::Schedule | PauseKind::Task => Section::Tasks,
            _ => Section::Queues,
        };
        let page = ctx.section(section);
        let permit = page.session().permit();
        permit.require_any(action).map_err(|error| page.err(error))?;
        match kind {
            PauseKind::All | PauseKind::Unknown => {
                permit.allowed_on_pause(page.ops().registry(), action, kind, &name).map_err(|error| page.err(error))?;
                pauses::known_target(page.ops(), kind, &name).map_err(|error| page.err(error))?;
            }
            PauseKind::Task | PauseKind::Schedule | PauseKind::Queue => {
                if !(allow_removed_schedule && kind == PauseKind::Schedule) {
                    pauses::known_target(page.ops(), kind, &name).map_err(|error| page.err(error))?;
                }
                permit.allowed_on_pause(page.ops().registry(), action, kind, &name).map_err(|error| page.err(error))?;
            }
        }
        let target = Target { kind, name };
        Ok((page.titled(target.pause_title()), target))
    }

    fn words(&self) -> String {
        match self.kind {
            PauseKind::All => "everything".to_owned(),
            kind => format!("{} {}", kind.as_str(), self.name),
        }
    }

    fn pause_title(&self) -> String {
        format!("Pause {}", self.words())
    }

    /// What its pause holds.
    fn holds(&self) -> String {
        let name = &self.name;
        let held = match self.kind {
            PauseKind::Schedule => {
                return format!("Stops schedule {name} creating runs; the task can still be started by hand.");
            }
            PauseKind::Task => format!("every run of {name}, however it was started,"),
            PauseKind::Queue => format!("every run on queue {name}"),
            PauseKind::All | PauseKind::Unknown => "every run of every task".to_owned(),
        };
        format!("Holds {held} until the pause ends or someone resumes it. Running ones continue.")
    }

    /// The page about it, where each of its actions goes back to.
    fn page(&self, page: &Page) -> String {
        match self.kind {
            PauseKind::Task => task_path(&self.name),
            PauseKind::Schedule => page
                .ops()
                .registry()
                .schedules
                .get(&self.name)
                .map_or_else(|| QUEUES.to_owned(), |found| task_path(found.task)),
            _ => QUEUES.to_owned(),
        }
    }
}

async fn form(ctx: PageCtx, Path(named): Path<(String, String)>) -> PageResult {
    let (page, target) = Target::of(ctx, named)?;
    page.ok(pause_form(&page, &target, &Fields::default(), None))
}

/// Previews, then on confirm applies, the pause the posted form asks for. A refusal shows the form
/// again with what was typed.
async fn pause(ctx: PageCtx, Path(named): Path<(String, String)>, fields: Fields) -> PageResult {
    let (page, target) = Target::of(ctx, named)?;
    let (title, back) = (format!("Pause {}?", target.words()), target.page(&page));
    let action = Action { title: &title, facts: &[], confirm: "Pause", tone: Tone::Danger, note: Note::Required };
    let (ops, permit) = (page.ops(), page.session().permit());
    let request = pause_request(&fields, page.zone());
    let (kind, name) = (target.kind, target.name.as_str());
    let run = |mode| async move { pauses::pause(ops, permit, mode, kind, name, request?).await };
    let refill = |status, refused: Option<String>| {
        std::future::ready(page.render(status, pause_form(&page, &target, &fields, refused.as_deref())))
    };
    Ok(act_or_form(&page, &action, &fields, run, |_| back.clone(), refill).await)
}

/// Says what resuming does, then on confirm resumes.
async fn resume(ctx: PageCtx, Path(named): Path<(String, String)>, fields: Fields) -> PageResult {
    let (page, target) = Target::for_resume(ctx, named)?;
    let (title, back) = (format!("Resume {}?", target.words()), target.page(&page));
    let action = Action { title: &title, facts: &[], confirm: "Resume", tone: Tone::Primary, note: Note::Absent };
    let effect = format!(
        "Would resume {}; runs it held are claimed as usual, and scheduled runs whose occurrence has expired end as expired.",
        target.words()
    );
    let (ops, permit) = (page.ops(), page.session().permit());
    let run = || async { pauses::resume(ops, permit, target.kind, &target.name).await };
    Ok(confirm_then_act(&page, &action, &back, &fields, effect, run, |_| back.clone()).await)
}

/// The form that starts a pause: why, and until when, filled with what `typed` posted, under why it
/// was `refused` when it was.
fn pause_form(page: &Page, target: &Target, typed: &Fields, refused: Option<&str>) -> Html {
    let ends = format!("Ends at ({})", page.zone().name());
    let until_resumed = typed.get(UNTIL_RESUMED_FIELD).is_some();
    html! {
        (Header::new(target.pause_title()))
        (refusal(refused))
        form.panel method="post" action=(pause_path(target.kind, &target.name)) data-test="pause-form" {
            (csrf_field(page.session()))
            p.muted { (target.holds()) }
            label for="note" { "Why " span.muted { "kept in the audit" } }
            input id="note" type="text" name=(NOTE_FIELD) value=[typed.get(NOTE_FIELD)] required data-test="note";
            label for="until" { (ends) }
            input id="until" type="datetime-local" name=(UNTIL_FIELD) value=[typed.get(UNTIL_FIELD)] data-test="until";
            label for="until-resumed" {
                input
                    id="until-resumed"
                    type="checkbox"
                    name=(UNTIL_RESUMED_FIELD)
                    value="true"
                    checked[until_resumed];
                "Until someone resumes it"
            }
            p.hint { "Otherwise the pause ends at the time above." }
            div.actions {
                button.primary data-test="preview" { "Preview" }
                a.button href=(target.page(page)) data-test="back" { "Back" }
            }
        }
    }
}

/// The pause the posted form asks for. The operation refuses a missing note or end itself.
fn pause_request(fields: &Fields, zone: &IanaZone) -> Result<PauseRequest, Error> {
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
/// as [`forms::wall_time_in_zone`] reads it.
fn wall_time_in(text: &str, zone: &IanaZone) -> Result<Timestamp, Error> {
    let wall = forms::wall_time(text).ok_or_else(|| Error::BadInput(format!("{text} is not a date and time")))?;
    forms::wall_time_in_zone(wall, zone).map_err(|skipped| Error::BadInput(skipped.to_string()))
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
            matches!(&gap, Err(Error::BadInput(message)) if message == &crate::console::forms::SkippedTime.to_string()),
            "in the spring gap: refused, {gap:?}"
        );
        assert!(matches!(wall_time_in("tomorrow", &kolkata), Err(Error::BadInput(_))));
    }
}
